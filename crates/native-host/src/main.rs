//! `spotter-native-host`: the bridge between the Spotter browser extension and spotterd.
//!
//! Chrome starts it when the extension calls `connectNative("dev.spotter.native")` and talks
//! to it over stdin/stdout with native messaging (a 4-byte native-endian length, then JSON).
//! A browser can't open a Unix socket, and this keeps spotterd off TCP.
//!
//! To the extension:
//! - `{"type":"state","snapshot":{...}}`: on connect and on every change (a subscription).
//! - `{"type":"offline","message":"..."}`: spotterd isn't reachable; retried every few seconds.
//! - `{"type":"reply","id":N,"ok":true}` or `{..., "ok":false,"message":"..."}`: to a request.
//!
//! From the extension:
//! - `{"id":N,"request":{"cmd":"browser_tab",...}}`: any daemon request (see the protocol).
//! - `{"id":N,"open":"window"}` or `"settings"`: start spotter-ui.
//!
//! `spotter-native-host install` registers it with Chrome, Chromium, Brave, Edge and Vivaldi.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use spotter_client::{Client, ClientError, Request};

/// The name the extension connects to.
const HOST_NAME: &str = "dev.spotter.native";
/// The extension's ID, fixed by the `key` in `extension/manifest.json`.
const EXTENSION_ID: &str = "gnhgfeaaifdcagafcmigonbejdmgcjio";
/// How long to wait before trying spotterd again.
const RETRY: Duration = Duration::from_secs(3);
/// Chrome refuses bigger messages from a host.
const MAX_OUT: usize = 1024 * 1024;

static STDOUT: Mutex<()> = Mutex::new(());

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("install") => install(&args[1..]),
        Some("uninstall") => uninstall(),
        Some("-h" | "--help" | "help") => {
            println!(
                "spotter-native-host: connects the Spotter browser extension to spotterd.\n\n\
                 Usage:\n  spotter-native-host install [--extension-id ID]   register with your browsers\n  \
                 spotter-native-host uninstall                     remove the registrations\n\n\
                 Browsers start it themselves (with the extension's origin as the argument)."
            );
            Ok(())
        }
        // Started by the browser: `chrome-extension://<id>/` (and, on Windows, a window handle).
        _ => {
            init_logging();
            tracing::info!(origin = args.first().map(String::as_str).unwrap_or_default(), "browser extension connected");
            let result = serve();
            tracing::info!("browser extension disconnected");
            result
        }
    };
    if let Err(e) = result {
        tracing::error!("{e:#}");
        eprintln!("spotter-native-host: {e:#}");
        std::process::exit(1);
    }
}

/// Log to a daily file beside spotterd's (the browser keeps a host's stderr to itself), in
/// the same JSON lines, so the Logs window shows both. Best effort: no file, no log.
fn init_logging() {
    use tracing_subscriber::prelude::*;
    let dir = spotter_core::paths::log_dir();
    let Ok(file) = std::fs::create_dir_all(&dir).map_err(drop).and_then(|()| {
        tracing_appender::rolling::RollingFileAppender::builder()
            .rotation(tracing_appender::rolling::Rotation::DAILY)
            .filename_prefix("native-host")
            .filename_suffix("log")
            .max_log_files(7)
            .build(&dir)
            .map_err(drop)
    }) else {
        return;
    };
    let level = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let layer = tracing_subscriber::fmt::layer()
        .json()
        .flatten_event(true)
        .with_current_span(false)
        .with_span_list(true)
        .with_target(false)
        .with_writer(file)
        .with_filter(level);
    tracing_subscriber::registry().with(layer).init();
}

// ---------- the bridge ----------

fn socket() -> PathBuf {
    spotter_core::paths::socket_file()
}

fn serve() -> Result<()> {
    std::thread::spawn(follow);
    let mut stdin = io::stdin().lock();
    let mut requests: Option<Client> = None;
    // The browser closes stdin when the extension disconnects (or the browser quits).
    while let Some(message) = read_message(&mut stdin)? {
        let value: Value = serde_json::from_slice(&message).unwrap_or(Value::Null);
        let reply = match serde_json::from_value::<Incoming>(value.clone()) {
            Ok(incoming) => handle(incoming, &mut requests),
            // Answer with the id anyway, so the extension isn't left waiting.
            Err(e) => json!({"type": "reply", "id": value.get("id"), "ok": false, "message": format!("bad message: {e}")}),
        };
        write_message(&reply)?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct Incoming {
    id: Option<Value>,
    #[serde(default)]
    request: Option<Request>,
    #[serde(default)]
    open: Option<String>,
}

fn handle(incoming: Incoming, client: &mut Option<Client>) -> Value {
    let result = match (incoming.request, incoming.open.as_deref()) {
        (Some(request), _) => {
            tracing::debug!(?request, "request");
            call(client, &request)
        }
        (None, Some("window")) => spotter_client::open_window(None),
        (None, Some("settings")) => spotter_client::open_settings(None),
        (None, Some(other)) => Err(format!("can't open `{other}`")),
        (None, None) => Err("nothing to do: expected `request` or `open`".into()),
    };
    match result {
        Ok(()) => json!({"type": "reply", "id": incoming.id, "ok": true}),
        Err(message) => {
            tracing::warn!("request failed: {message}");
            json!({"type": "reply", "id": incoming.id, "ok": false, "message": message})
        }
    }
}

/// Send `request` on the request connection, reconnecting once if spotterd restarted.
fn call(client: &mut Option<Client>, request: &Request) -> Result<(), String> {
    for attempt in 0..2 {
        if client.is_none() {
            *client = Some(Client::connect_to(&socket()).map_err(|e| e.to_string())?);
        }
        match client.as_mut().expect("connected above").call(request) {
            Ok(_) => return Ok(()),
            Err(ClientError::Daemon(message)) => return Err(message),
            Err(ClientError::Io(_) | ClientError::Closed) if attempt == 0 => *client = None,
            Err(e) => {
                *client = None;
                return Err(e.to_string());
            }
        }
    }
    unreachable!("the second attempt returns")
}

/// Forward every snapshot to the extension, reconnecting whenever spotterd goes away.
fn follow() {
    let mut last_offline = None;
    loop {
        let error = match Client::connect_to(&socket()).and_then(Client::subscribe) {
            Ok((snapshot, updates)) => {
                if last_offline.is_some() {
                    tracing::info!("spotterd is back");
                }
                last_offline = None;
                if write_message(&json!({"type": "state", "snapshot": snapshot})).is_err() {
                    return;
                }
                let mut error = "spotterd stopped".to_string();
                for update in updates {
                    match update {
                        Ok(update) => {
                            if write_message(&json!({"type": "state", "snapshot": update.snapshot})).is_err() {
                                return;
                            }
                        }
                        Err(e) => {
                            error = e.to_string();
                            break;
                        }
                    }
                }
                error
            }
            Err(e) => e.to_string(),
        };
        if last_offline.as_ref() != Some(&error) {
            tracing::warn!("spotterd unreachable: {error}");
            if write_message(&json!({"type": "offline", "message": error})).is_err() {
                return;
            }
            last_offline = Some(error);
        }
        std::thread::sleep(RETRY);
    }
}

fn read_message(input: &mut impl Read) -> Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    match input.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_ne_bytes(len) as usize;
    if len > 64 * 1024 * 1024 {
        bail!("message of {len} bytes is too big");
    }
    let mut buf = vec![0; len];
    input.read_exact(&mut buf).context("reading a message")?;
    Ok(Some(buf))
}

fn write_message(value: &Value) -> Result<()> {
    let body = serde_json::to_vec(value)?;
    if body.len() > MAX_OUT {
        bail!("message of {} bytes is too big for the browser", body.len());
    }
    let _guard = STDOUT.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = io::stdout().lock();
    out.write_all(&(body.len() as u32).to_ne_bytes())?;
    out.write_all(&body)?;
    out.flush()?;
    Ok(())
}

// ---------- install ----------

/// Per-user `NativeMessagingHosts` directories, for each browser's config directory.
fn browser_dirs() -> Vec<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    if cfg!(target_os = "macos") {
        let base = home.join("Library/Application Support");
        ["Google/Chrome", "Google/Chrome Beta", "Chromium", "BraveSoftware/Brave-Browser", "Microsoft Edge", "Vivaldi"]
            .iter()
            .map(|d| base.join(d))
            .collect()
    } else {
        let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
        [
            "google-chrome",
            "google-chrome-beta",
            "google-chrome-unstable",
            "chromium",
            "BraveSoftware/Brave-Browser",
            "microsoft-edge",
            "vivaldi",
        ]
        .iter()
        .map(|d| base.join(d))
        .collect()
    }
}

fn manifest_path(browser: &Path) -> PathBuf {
    browser.join("NativeMessagingHosts").join(format!("{HOST_NAME}.json"))
}

fn install(args: &[String]) -> Result<()> {
    let id = match args {
        [] => EXTENSION_ID.to_string(),
        [flag, id] if flag == "--extension-id" => id.clone(),
        _ => bail!("usage: spotter-native-host install [--extension-id ID]"),
    };
    let exe = std::env::current_exe()?.canonicalize().context("finding this program")?;
    let manifest = json!({
        "name": HOST_NAME,
        "description": "Spotter: connects the browser extension to spotterd",
        "path": exe,
        "type": "stdio",
        "allowed_origins": [format!("chrome-extension://{id}/")],
    });
    let text = serde_json::to_string_pretty(&manifest)? + "\n";
    let mut dirs: Vec<PathBuf> = browser_dirs().into_iter().filter(|d| d.is_dir()).collect();
    if dirs.is_empty() {
        // No browser has run yet: register with Chrome, which reads it when it starts.
        dirs.extend(browser_dirs().into_iter().take(1));
    }
    for dir in dirs {
        let path = manifest_path(&dir);
        std::fs::create_dir_all(path.parent().expect("has a parent"))?;
        std::fs::write(&path, &text).with_context(|| format!("writing {}", path.display()))?;
        println!("registered with {}", path.display());
    }
    println!("host: {}\nextension: chrome-extension://{id}/", exe.display());
    Ok(())
}

fn uninstall() -> Result<()> {
    for dir in browser_dirs() {
        let path = manifest_path(&dir);
        if path.exists() {
            std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
            println!("removed {}", path.display());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        let mut buf = Vec::new();
        let body = br#"{"id":1,"request":{"cmd":"status"}}"#;
        buf.extend((body.len() as u32).to_ne_bytes());
        buf.extend(body);
        let mut input = &buf[..];
        let message = read_message(&mut input).unwrap().unwrap();
        let incoming: Incoming = serde_json::from_slice(&message).unwrap();
        assert_eq!(incoming.request, Some(Request::Status));
        assert!(read_message(&mut input).unwrap().is_none(), "EOF ends the stream");
    }

}
