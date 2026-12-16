//! Which window is in front, sampled every few seconds while working with the judge on.
//!
//! - **Hyprland**: asks the compositor's socket (`j/activewindow`) for the window's class
//!   and title. Found through `HYPRLAND_INSTANCE_SIGNATURE`, or, when spotterd runs as a
//!   systemd user service without it, the most recent instance under
//!   `$XDG_RUNTIME_DIR/hypr`.
//! - **macOS**: asks System Events for the frontmost app and its front window's name. The
//!   first time, macOS asks to let spotterd (or the terminal running it) control System
//!   Events; the window title also needs Accessibility access, and without it only the app
//!   is known.

use std::time::Duration;

use chrono::Utc;
use spotter_core::judge::ActiveWindow;
use spotter_core::state::Timestamp;
use tokio::sync::{mpsc, watch};

/// How often the front window is sampled.
pub const SAMPLE: Duration = Duration::from_secs(5);

/// One look at the screen: the front window (`None`: no window has focus), or why it
/// couldn't be seen.
#[derive(Debug, Clone)]
pub struct Sample {
    pub at: Timestamp,
    pub window: Result<Option<ActiveWindow>, String>,
}

/// Sample every [`SAMPLE`] while `tracking` is true, sending each to `samples`. While
/// `idle` reads true (see [`crate::idle`]), samples say [`ActiveWindow::away`] instead of
/// the window. Stops when either end goes away.
pub fn spawn_sampler(
    mut tracking: watch::Receiver<bool>,
    idle: watch::Receiver<bool>,
    samples: mpsc::UnboundedSender<Sample>,
) {
    tokio::spawn(async move {
        loop {
            if tracking.wait_for(|on| *on).await.is_err() {
                return;
            }
            let window = if *idle.borrow() { Ok(Some(ActiveWindow::away())) } else { active_window().await };
            if samples.send(Sample { at: Utc::now(), window }).is_err() {
                return;
            }
            // Sleep, but wake early if tracking stops (pause, end of work).
            tokio::select! {
                _ = tokio::time::sleep(SAMPLE) => {}
                changed = tracking.changed() => if changed.is_err() { return },
            }
        }
    });
}

pub async fn active_window() -> Result<Option<ActiveWindow>, String> {
    platform::active_window().await
}

#[cfg(target_os = "linux")]
mod platform {
    use std::path::PathBuf;

    use spotter_core::judge::ActiveWindow;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixStream;

    pub async fn active_window() -> Result<Option<ActiveWindow>, String> {
        let socket = hyprland_socket().ok_or_else(|| {
            "can't see the active window: activity tracking supports Hyprland and macOS, \
             and no Hyprland instance was found"
                .to_string()
        })?;
        let mut stream = UnixStream::connect(&socket)
            .await
            .map_err(|e| format!("can't reach Hyprland at {}: {e}", socket.display()))?;
        stream.write_all(b"j/activewindow").await.map_err(|e| format!("asking Hyprland: {e}"))?;
        let mut reply = String::new();
        stream.read_to_string(&mut reply).await.map_err(|e| format!("reading Hyprland's reply: {e}"))?;
        parse_hyprland(&reply)
    }

    pub(super) fn parse_hyprland(reply: &str) -> Result<Option<ActiveWindow>, String> {
        let json: serde_json::Value =
            serde_json::from_str(reply).map_err(|e| format!("unexpected reply from Hyprland ({e})"))?;
        let field = |name: &str| json.get(name).and_then(|v| v.as_str()).unwrap_or_default().to_string();
        let app = match field("class") {
            c if c.is_empty() => field("initialClass"),
            c => c,
        };
        let title = field("title");
        if app.is_empty() && title.is_empty() {
            return Ok(None);
        }
        Ok(Some(ActiveWindow { app, title }))
    }

    fn hyprland_socket() -> Option<PathBuf> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        let roots: Vec<PathBuf> =
            runtime.iter().map(|r| r.join("hypr")).chain([PathBuf::from("/tmp/hypr")]).collect();
        if let Some(sig) = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE") {
            return roots.iter().map(|root| root.join(&sig).join(".socket.sock")).find(|p| p.exists());
        }
        // No signature in our environment (a systemd service): take the newest instance.
        roots
            .iter()
            .filter_map(|root| std::fs::read_dir(root).ok())
            .flatten()
            .filter_map(|entry| {
                let socket = entry.ok()?.path().join(".socket.sock");
                let modified = std::fs::metadata(&socket).ok()?.modified().ok()?;
                Some((modified, socket))
            })
            .max_by_key(|(modified, _)| *modified)
            .map(|(_, socket)| socket)
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use spotter_core::judge::ActiveWindow;

    const SCRIPT: &str = r#"
tell application "System Events"
    set p to first application process whose frontmost is true
    set appName to name of p
    set winName to ""
    try
        set winName to name of front window of p
    end try
end tell
return appName & linefeed & winName
"#;

    pub async fn active_window() -> Result<Option<ActiveWindow>, String> {
        let out = tokio::process::Command::new("osascript")
            .args(["-e", SCRIPT])
            .output()
            .await
            .map_err(|e| format!("can't run osascript: {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(format!(
                "can't see the active window (allow spotterd to control System Events in \
                 System Settings → Privacy & Security → Automation): {}",
                err.trim()
            ));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut lines = text.trim_end_matches('\n').splitn(2, '\n');
        let app = lines.next().unwrap_or_default().trim().to_string();
        let title = lines.next().unwrap_or_default().trim().to_string();
        if app.is_empty() {
            return Ok(None);
        }
        Ok(Some(ActiveWindow { app, title }))
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod platform {
    use spotter_core::judge::ActiveWindow;

    pub async fn active_window() -> Result<Option<ActiveWindow>, String> {
        Err("activity tracking supports Hyprland and macOS only".into())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::platform::parse_hyprland;

    #[test]
    fn reads_hyprland_activewindow() {
        let w = parse_hyprland(r#"{"class":"firefox","title":"Rust docs — Mozilla Firefox","initialClass":"firefox"}"#)
            .unwrap()
            .unwrap();
        assert_eq!((w.app.as_str(), w.title.as_str()), ("firefox", "Rust docs — Mozilla Firefox"));
        assert_eq!(parse_hyprland("{}").unwrap(), None);
    }
}
