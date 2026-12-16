//! The AI judge's pure half: its settings, the activity table it is shown, the prompt, and
//! the verdict it must answer with. The daemon does the sampling, the HTTP call and the
//! notification.
//!
//! Every `interval` of work, the daemon takes the windows that were in front during the
//! last stretch, folds them into a short table (app, title, minutes) and sends it with the
//! session's and the cycle's answers to any OpenAI-compatible `/chat/completions` endpoint,
//! asking for a [`Verdict`] that matches [`schema`].
//!
//! ```toml
//! [judge]
//! enabled = true
//! endpoint = "http://localhost:11434/v1"   # Ollama; any OpenAI-compatible server works
//! model = "llama3.2"
//! # api_key = "..."                        # sent as a bearer token, if set
//! interval = "5m"
//! notify = true
//! think = false                            # let reasoning models think first (slow)
//! sharpen = true                           # check cycle targets at cycle prep (see `sharpen`)
//! ```

use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::{ConfigError, QuestionSet};
use crate::state::{Session, Timestamp};

/// `[judge]` in the config file. Read live by the daemon (not captured per session), so it
/// never lands in the event log, and an API key with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct JudgeConfig {
    pub enabled: bool,
    /// Base URL of an OpenAI-compatible API, e.g. `http://localhost:11434/v1`.
    pub endpoint: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Working time between checks.
    #[serde(with = "humantime_serde")]
    pub interval: Duration,
    /// Show each verdict as a desktop notification.
    pub notify: bool,
    /// Let reasoning models (qwen3, deepseek-r1, ...) think before answering. Off, requests
    /// carry `reasoning_effort: "none"`: a verdict in well under a second instead of a
    /// minute on a local model, and it's a simple call.
    pub think: bool,
    /// At cycle prep, ask the same model whether the cycle's target says when it's done
    /// ([`crate::sharpen`]). Only while the judge is on.
    pub sharpen: bool,
}

impl Default for JudgeConfig {
    fn default() -> Self {
        JudgeConfig {
            enabled: false,
            endpoint: "http://localhost:11434/v1".into(),
            model: "llama3.2".into(),
            api_key: None,
            interval: Duration::from_secs(5 * 60),
            notify: true,
            think: false,
            sharpen: true,
        }
    }
}

pub const MIN_INTERVAL: Duration = Duration::from_secs(60);

impl JudgeConfig {
    /// The `[judge]` table of a config file; a missing file or table gives the defaults.
    pub fn load(path: &Path) -> Result<JudgeConfig, ConfigError> {
        match std::fs::read_to_string(path) {
            Ok(text) => JudgeConfig::parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(JudgeConfig::default()),
            Err(source) => Err(ConfigError::Read { path: path.display().to_string(), source }),
        }
    }

    pub fn parse(text: &str) -> Result<JudgeConfig, ConfigError> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct File {
            judge: JudgeConfig,
        }
        let file: File =
            toml::from_str(text).map_err(|source| ConfigError::Parse { path: "<judge>".into(), source })?;
        file.judge.validate()?;
        Ok(file.judge)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        let invalid = |msg: &str| Err(ConfigError::Invalid(msg.into()));
        if self.interval < MIN_INTERVAL {
            return invalid("judge.interval must be at least 1 minute");
        }
        if self.enabled {
            let url = self.endpoint.trim();
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                return invalid("judge.endpoint must be an http:// or https:// URL");
            }
            if self.model.trim().is_empty() {
                return invalid("judge.model is empty");
            }
        }
        Ok(())
    }

    /// The API base to append `/chat/completions` and `/models` to. Accepts what people
    /// paste: a bare host (`http://localhost:11434`, which gets `/v1`), a trailing slash, or
    /// the full `/chat/completions` URL.
    pub fn base_url(&self) -> String {
        let mut url = self.endpoint.trim().trim_end_matches('/').to_string();
        if let Some(stripped) = url.strip_suffix("/chat/completions") {
            url = stripped.to_string();
        }
        let path_start = url.find("://").map(|i| i + 3).unwrap_or(0);
        if !url[path_start..].contains('/') {
            url.push_str("/v1");
        }
        url
    }

    pub fn api_key(&self) -> Option<&str> {
        self.api_key.as_deref().map(str::trim).filter(|k| !k.is_empty())
    }

    /// Whether to check cycle targets at cycle prep.
    pub fn sharpens(&self) -> bool {
        self.enabled && self.sharpen
    }
}

/// The focused window at one moment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveWindow {
    /// Application name or window class, e.g. `firefox`, `Code`.
    pub app: String,
    pub title: String,
}

impl ActiveWindow {
    /// The app name for time with no keyboard or mouse input.
    pub const AWAY: &str = "(away)";

    /// What's "in front" while nobody is at the keyboard.
    pub fn away() -> ActiveWindow {
        ActiveWindow { app: Self::AWAY.into(), title: "no keyboard or mouse input".into() }
    }

    /// Without the spinners and status dots that terminals and CLIs animate at the start of
    /// their titles (`◐ build`, `⠋ npm`, `✳ task`), so one window stays one span.
    pub fn normalized(mut self) -> ActiveWindow {
        let animated = |c: char| {
            c.is_whitespace()
                || ('\u{25A0}'..='\u{25FF}').contains(&c) // geometric shapes: ◐ ◑ ● ○ ■
                || ('\u{2800}'..='\u{28FF}').contains(&c) // braille spinners: ⠋ ⠙ ⠹
                || ('\u{2730}'..='\u{273F}').contains(&c) // stars: ✳ ✶ ✻ ✽
                || c == '\u{00B7}' // ·
        };
        let trimmed = self.title.trim_start_matches(animated);
        if trimmed.len() != self.title.len() && !trimmed.is_empty() {
            self.title = trimmed.to_string();
        }
        self
    }
}

/// A stretch of time with the same window in front.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub app: String,
    pub title: String,
    pub start: Timestamp,
    pub end: Timestamp,
}

impl Span {
    /// Seconds of this span inside `[from, to]`.
    fn secs_within(&self, from: Timestamp, to: Timestamp) -> i64 {
        let start = self.start.max(from);
        let end = self.end.min(to);
        (end - start).num_seconds().max(0)
    }
}

/// A row of the table the judge sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub app: String,
    pub title: String,
    pub secs: i64,
}

/// Longest title shown; window titles can be whole URLs or file paths.
const TITLE_MAX: usize = 80;

/// Fold `spans` within `[from, to]` into one row per (app, title), most time first. Past
/// `max_rows`, the rest are added up into a final "other windows" row, so a tab-hopping
/// stretch still shows how much time went where.
pub fn summarize(spans: &[Span], from: Timestamp, to: Timestamp, max_rows: usize) -> Vec<Row> {
    let mut order: Vec<(String, String)> = vec![];
    let mut secs: HashMap<(String, String), i64> = HashMap::new();
    for span in spans {
        let s = span.secs_within(from, to);
        if s == 0 {
            continue;
        }
        let key = (clean(&span.app, 40), clean(&span.title, TITLE_MAX));
        if !secs.contains_key(&key) {
            order.push(key.clone());
        }
        *secs.entry(key).or_default() += s;
    }
    // Stable sort: ties keep first-seen order.
    let mut rows: Vec<Row> = order
        .into_iter()
        .map(|key| {
            let s = secs[&key];
            Row { app: key.0, title: key.1, secs: s }
        })
        .collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.secs));
    if rows.len() > max_rows && max_rows > 0 {
        let rest: Vec<Row> = rows.drain(max_rows - 1..).collect();
        let secs = rest.iter().map(|r| r.secs).sum();
        rows.push(Row { app: "(other)".into(), title: format!("{} more windows", rest.len()), secs });
    }
    rows
}

/// Minutes per app within `[from, to]`, most first.
pub fn by_app(spans: &[Span], from: Timestamp, to: Timestamp) -> Vec<(String, i64)> {
    let mut apps: Vec<(String, i64)> = vec![];
    for span in spans {
        let s = span.secs_within(from, to);
        if s == 0 {
            continue;
        }
        let app = clean(&span.app, 40);
        match apps.iter_mut().find(|(a, _)| *a == app) {
            Some((_, total)) => *total += s,
            None => apps.push((app, s)),
        }
    }
    apps.sort_by_key(|(_, secs)| std::cmp::Reverse(*secs));
    apps
}

/// One line, no table pipes, at most `max` characters.
fn clean(text: &str, max: usize) -> String {
    let one_line: String =
        text.chars().map(|c| if c.is_control() || c == '|' { ' ' } else { c }).collect();
    let squeezed = one_line.split_whitespace().collect::<Vec<_>>().join(" ");
    if squeezed.chars().count() <= max {
        return if squeezed.is_empty() { "(untitled)".into() } else { squeezed };
    }
    let mut cut: String = squeezed.chars().take(max - 1).collect();
    cut.push('…');
    cut
}

fn minutes(secs: i64) -> String {
    format!("{:.1}", secs as f64 / 60.0)
}

/// A Markdown table: `| app | window title | minutes |`.
pub fn table(rows: &[Row]) -> String {
    let mut out = String::from("| app | window title | minutes |\n|---|---|---|\n");
    for r in rows {
        out.push_str(&format!("| {} | {} | {} |\n", r.app, r.title, minutes(r.secs)));
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    OnTrack,
    Stuck,
    Distracted,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::OnTrack => "On track",
            Status::Stuck => "Stuck",
            Status::Distracted => "Distracted",
        }
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// What the model answers with. `reason` comes first so a model that writes in order
/// looks at the evidence before it rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    pub reason: String,
    pub status: Status,
    pub message: String,
}

/// The JSON schema the reply must match (OpenAI `response_format: json_schema`, which
/// Ollama also honours).
pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "reason": {
                "type": "string",
                "description": "One sentence: what the activity shows, compared with the target."
            },
            "status": { "type": "string", "enum": ["on_track", "stuck", "distracted"] },
            "message": {
                "type": "string",
                "description": "The note to the person: one or two short sentences, under 200 characters."
            }
        },
        "required": ["reason", "status", "message"],
        "additionalProperties": false
    })
}

/// Read a verdict out of a model's reply. Tolerates what models wrap JSON in (code fences,
/// a sentence before or after), but not a reply that doesn't match the schema.
pub fn parse_verdict(content: &str) -> Result<Verdict, String> {
    let mut verdict: Verdict = parse_json(content, "verdict")?;
    verdict.message = verdict.message.trim().trim_matches('"').trim().to_string();
    verdict.reason = verdict.reason.trim().to_string();
    if verdict.message.is_empty() {
        return Err("the reply's message is empty".into());
    }
    Ok(verdict)
}

/// The JSON object in a model's reply, read as a `T`. Skips what reasoning models think out
/// loud first and what models wrap JSON in (code fences, a sentence before or after).
pub(crate) fn parse_json<T: serde::de::DeserializeOwned>(content: &str, what: &str) -> Result<T, String> {
    let content = content.rsplit_once("</think>").map_or(content, |(_, answer)| answer);
    let start = content.find('{');
    let end = content.rfind('}');
    let json = match (start, end) {
        (Some(s), Some(e)) if s < e => &content[s..=e],
        _ => return Err(format!("the reply has no JSON object: {}", preview(content))),
    };
    serde_json::from_str(json)
        .map_err(|e| format!("the reply doesn't match the {what} schema ({e}): {}", preview(content)))
}

/// A `/chat/completions` request body. `with_schema` asks for structured output (drop it
/// for servers that reject `response_format: json_schema`); `think: false` asks reasoning
/// models not to think (`reasoning_effort: "none"`).
pub(crate) fn chat_body(
    model: &str,
    system: &str,
    user: String,
    schema: (&str, Value),
    with_schema: bool,
    think: bool,
) -> Value {
    let mut body = json!({
        "model": model,
        "messages": [
            { "role": "system", "content": system },
            { "role": "user", "content": user },
        ],
        "temperature": 0.4,
        "stream": false,
    });
    if !think {
        body["reasoning_effort"] = json!("none");
    }
    if with_schema {
        body["response_format"] = json!({
            "type": "json_schema",
            "json_schema": { "name": schema.0, "strict": true, "schema": schema.1 },
        });
    }
    body
}

fn preview(text: &str) -> String {
    let t: String = text.trim().chars().take(160).collect();
    if text.trim().chars().count() > 160 { format!("{t}…") } else { t }
}

pub const SYSTEM_PROMPT: &str = r#"You are the judge in Spotter, an app for focused, timed work cycles. Every few minutes during a cycle you see what the person said they would do and a table of the windows they had in front of them. Decide whether they are on track, stuck or distracted, then write them a short note.

How to decide:
- on_track: most of the time went to windows that plausibly serve the cycle's target: editors, terminals, design tools, documents, or sites and docs about the topic. Switching between related windows is normal work.
- stuck: still on the task, but the activity suggests no progress: a long time on one unchanging window, circling through searches, docs, Q&A sites or AI chats about the same problem, or hopping between task windows without settling on any. Being stuck is not a failure; it calls for a smaller next step.
- distracted: a real share of the time (roughly a quarter or more, or one long sustained stretch) went to windows unrelated to the target: social media, video, news, shopping, games, or chat and email that isn't about the task. Judge a browser by its window title, not its name: it can be work or not. If a hazard they listed shows up, say so.
- (away) rows are time with no keyboard or mouse input: reading, thinking, a call or a short step away. That alone is not distraction; if it's most of the stretch, mention it gently.
When the evidence is thin or ambiguous, choose on_track. Never accuse without a reason in the table.

The message is shown as a desktop notification:
- Speak to them as "you". One or two short sentences, under 200 characters.
- on_track: cheer them on, specific to what they are doing. Don't repeat your earlier notes.
- stuck: acknowledge it and suggest one concrete way to get moving: write down exactly what's blocking, take the smallest next step, timebox the problem, or ask someone.
- distracted: call it out plainly and kindly, name the distraction, and point them back to the target.
No greetings, no emoji, no quotation marks around the message.

reason: one sentence on what the activity shows compared with the target, for the log.

Reply with JSON only: {"reason": "...", "status": "on_track" | "stuck" | "distracted", "message": "..."}"#;

/// A verdict as kept and shown: when it was given, and on what.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerdictView {
    pub at: Timestamp,
    pub status: Status,
    pub message: String,
    pub reason: String,
}

/// The judge's state for the current cycle, in snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct JudgeView {
    /// The latest verdict this cycle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<VerdictView>,
    /// Why the last check failed, if it did (cleared by the next verdict).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// A check is in flight.
    #[serde(default)]
    pub checking: bool,
}

/// Everything the judge is told for one check.
#[derive(Debug, Clone)]
pub struct Brief {
    /// (question, answer) from session prep.
    pub session: Vec<(String, String)>,
    /// (question, answer) from this cycle's prep.
    pub cycle: Vec<(String, String)>,
    pub cycle_no: u32,
    pub planned_cycles: Option<u32>,
    pub worked_secs: i64,
    pub planned_secs: i64,
    /// Length of the stretch `recent` covers.
    pub window_secs: i64,
    pub recent: Vec<Row>,
    /// Minutes per app earlier in this cycle (before `recent`).
    pub earlier: Vec<(String, i64)>,
    /// Earlier verdicts this cycle, oldest first.
    pub previous: Vec<VerdictView>,
}

impl Brief {
    /// Answered questions of `set` in `session` (this cycle's, for per-cycle sets).
    pub fn answers(session: &Session, set: QuestionSet) -> Vec<(String, String)> {
        session
            .config
            .questions
            .get(set)
            .iter()
            .filter_map(|q| Some((q.prompt.clone(), session.answer(set, &q.id)?.to_string())))
            .collect()
    }

    pub fn prompt(&self) -> String {
        let mut out = String::new();
        let qa = |out: &mut String, title: &str, answers: &[(String, String)]| {
            out.push_str(title);
            out.push('\n');
            if answers.is_empty() {
                out.push_str("(not answered)\n");
            }
            for (q, a) in answers {
                out.push_str(&format!("- {q} {a}\n"));
            }
            out.push('\n');
        };
        qa(&mut out, "Session plan:", &self.session);
        let of = self.planned_cycles.map(|p| format!(" of {p}")).unwrap_or_default();
        qa(&mut out, &format!("Cycle {}{of} plan:", self.cycle_no), &self.cycle);

        let worked = self.worked_secs / 60;
        let planned = self.planned_secs / 60;
        if self.worked_secs > self.planned_secs {
            out.push_str(&format!(
                "Time: {worked} minutes worked, past the planned {planned} (in overtime).\n\n"
            ));
        } else {
            out.push_str(&format!("Time: {worked} of {planned} minutes worked.\n\n"));
        }

        let stretch = match (self.window_secs + 30) / 60 {
            0 | 1 => "minute".to_string(),
            n => format!("{n} minutes"),
        };
        out.push_str(&format!("Windows in front during the last {stretch}:\n"));
        if self.recent.is_empty() {
            out.push_str("(no activity recorded: the screen may be locked or the person away)\n");
        } else {
            out.push_str(&table(&self.recent));
        }
        if !self.earlier.is_empty() {
            let apps: Vec<String> =
                self.earlier.iter().map(|(app, s)| format!("{app} {} min", minutes(*s))).collect();
            out.push_str(&format!("\nEarlier this cycle, by app: {}.\n", apps.join(", ")));
        }
        if !self.previous.is_empty() {
            out.push_str("\nYour earlier notes this cycle:\n");
            for v in &self.previous {
                out.push_str(&format!("- {}: {}\n", v.status, v.message));
            }
        }
        out
    }

    /// The `/chat/completions` request body. `with_schema` asks for structured output; drop
    /// it for servers that reject `response_format: json_schema`.
    /// `think: false` asks reasoning models not to think (`reasoning_effort: "none"`).
    pub fn request(&self, model: &str, with_schema: bool, think: bool) -> Value {
        chat_body(model, SYSTEM_PROMPT, self.prompt(), ("verdict", schema()), with_schema, think)
    }
}
