//! Talking to the judge's OpenAI-compatible server.

use std::sync::OnceLock;
use std::time::Duration;

use reqwest::StatusCode;
use serde_json::Value;
use spotter_core::judge::{Brief, JudgeConfig, Verdict, parse_verdict};
use spotter_core::sharpen::{self, TargetBrief, TargetVerdict};

/// Local models can take a while on a cold start (Ollama loads the model on first use).
const ASK_TIMEOUT: Duration = Duration::from_secs(180);
const CHECK_TIMEOUT: Duration = Duration::from_secs(10);

fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        // reqwest's rustls uses the process-wide crypto provider; ring is "deprecated" only
        // for lacking post-quantum key exchange. Fails harmlessly if one is installed.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .user_agent(concat!("spotter/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("the HTTP client builds")
    })
}

fn with_auth(request: reqwest::RequestBuilder, judge: &JudgeConfig) -> reqwest::RequestBuilder {
    match judge.api_key() {
        Some(key) => request.bearer_auth(key),
        None => request,
    }
}

fn unreachable(url: &str, e: &reqwest::Error) -> String {
    if e.is_timeout() {
        format!("{url} took too long to answer")
    } else if e.is_connect() {
        format!("can't reach {url}: is the server running? (for Ollama: `ollama serve`)")
    } else {
        format!("request to {url} failed: {e}")
    }
}

/// Ask for a verdict on `brief`.
pub async fn ask(judge: &JudgeConfig, brief: &Brief) -> Result<Verdict, String> {
    let content =
        chat(judge, "judge", |with_schema, think| brief.request(judge.model.trim(), with_schema, think)).await?;
    parse_verdict(&content)
}

/// Ask whether a cycle target is concrete.
pub async fn sharpen(judge: &JudgeConfig, brief: &TargetBrief) -> Result<TargetVerdict, String> {
    let content =
        chat(judge, "target check", |with_schema, think| brief.request(judge.model.trim(), with_schema, think)).await?;
    sharpen::parse(&content)
}

/// One `/chat/completions` call; `body(with_schema, think)` builds the request. Returns the
/// reply's message text. Logs both prompts and the reply (never the API key) as `what`.
async fn chat(judge: &JudgeConfig, what: &str, body: impl Fn(bool, bool) -> Value) -> Result<String, String> {
    let url = format!("{}/chat/completions", judge.base_url());
    let mut with_schema = true;
    let mut think = judge.think;
    let started = std::time::Instant::now();
    let first = body(with_schema, think);
    tracing::info!(
        model = %judge.model.trim(),
        url = %url,
        system = first["messages"][0]["content"].as_str().unwrap_or_default(),
        prompt = first["messages"][1]["content"].as_str().unwrap_or_default(),
        "{what}: request",
    );
    loop {
        let body = body(with_schema, think);
        let response = with_auth(client().post(&url).json(&body), judge)
            .timeout(ASK_TIMEOUT)
            .send()
            .await
            .map_err(|e| unreachable(&url, &e))?;
        let status = response.status();
        let text = response.text().await.map_err(|e| format!("reading the reply from {url}: {e}"))?;
        let refused = matches!(status, StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY);
        // Non-reasoning hosted models may refuse `reasoning_effort`: drop it first.
        if refused && !think {
            tracing::info!(%status, "the judge's server refused reasoning_effort; retrying without it");
            think = true;
            continue;
        }
        // Some servers don't take `response_format: json_schema`; the prompt asks for the
        // same JSON, so try once more without it.
        if with_schema && refused {
            tracing::info!(%status, "the judge's server refused structured output; retrying without it");
            with_schema = false;
            continue;
        }
        if !status.is_success() {
            return Err(format!("{url} answered {status}: {}", error_detail(&text)));
        }
        let json: Value =
            serde_json::from_str(&text).map_err(|e| format!("{url} didn't answer with JSON ({e})"))?;
        let content = json["choices"][0]["message"]["content"]
            .as_str()
            .ok_or_else(|| format!("{url}'s reply has no message: {}", error_detail(&text)))?;
        tracing::info!(ms = started.elapsed().as_millis() as u64, reply = content, "{what}: reply");
        return Ok(content.to_string());
    }
}

/// Reach the server and look for the model, without saving anything: `(ok, what happened)`.
pub async fn check(judge: &JudgeConfig) -> (bool, String) {
    if let Err(e) = judge.validate() {
        return (false, e.to_string());
    }
    let url = format!("{}/models", judge.base_url());
    let response = match with_auth(client().get(&url), judge).timeout(CHECK_TIMEOUT).send().await {
        Ok(r) => r,
        Err(e) => return (false, unreachable(&url, &e)),
    };
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        return (false, format!("the server refused the API key ({status})"));
    }
    if !status.is_success() {
        return (false, format!("{url} answered {status}: {}", error_detail(&text)));
    }
    let ids: Vec<String> = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|j| j["data"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|m| m["id"].as_str().map(str::to_string))
        .collect();
    let model = judge.model.trim();
    if ids.is_empty() {
        return (true, "Connected. The server lists no models, so the model name couldn't be checked.".into());
    }
    if ids.iter().any(|id| same_model(id, model)) {
        return (true, format!("Connected. {model} is available."));
    }
    let shown: Vec<&str> = ids.iter().take(8).map(String::as_str).collect();
    let more = if ids.len() > shown.len() { format!(" and {} more", ids.len() - shown.len()) } else { String::new() };
    (false, format!("Connected, but there's no model \"{model}\". Available: {}{more}.", shown.join(", ")))
}

/// Ollama lists `llama3.2:latest` for what people call `llama3.2`.
fn same_model(id: &str, wanted: &str) -> bool {
    let bare = |s: &str| s.strip_suffix(":latest").unwrap_or(s).to_string();
    bare(id) == bare(wanted)
}

/// The useful part of an error body: OpenAI's `error.message` (or Ollama's `error`), else
/// the start of the text.
fn error_detail(text: &str) -> String {
    let json: Option<Value> = serde_json::from_str(text).ok();
    let message = json.as_ref().and_then(|j| {
        j["error"]["message"].as_str().or_else(|| j["error"].as_str()).map(str::to_string)
    });
    let detail = message.unwrap_or_else(|| text.trim().to_string());
    let short: String = detail.chars().take(200).collect();
    if short.is_empty() { "(no details)".into() } else { short }
}
