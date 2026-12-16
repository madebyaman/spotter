//! Desktop notifications: the freedesktop notification service on Linux (mako, dunst,
//! swaync, GNOME, KDE...), Notification Center on macOS.

use spotter_core::state::{Session, TimerKind};

/// The notification for a timer running out. Timers never move you on, so it says what
/// to do next.
pub fn time_up(session: &Session, timer: TimerKind) -> (String, String) {
    let of = session.planned_cycles.map_or(String::new(), |n| format!("/{n}"));
    match timer {
        TimerKind::Work => (
            format!("Time's up · cycle {}{of}", session.cycle),
            "Wrap up, then review the cycle (spot next, or middle-click Spotter in the bar).".into(),
        ),
        TimerKind::Break => (
            "Break's over".into(),
            "Back to it: prep the next cycle (spot next, or middle-click Spotter in the bar).".into(),
        ),
    }
}

/// Show a notification without blocking the caller.
pub fn spawn(title: String, body: String) {
    tokio::task::spawn_blocking(move || show(&title, &body));
}

/// Show a notification. Blocking (it talks D-Bus or runs osascript): call it from
/// `spawn_blocking`. Failures are logged, never fatal.
pub fn show(title: &str, body: &str) {
    if let Err(e) = platform::show(title, body) {
        tracing::warn!("could not show a notification: {e}");
    }
}

#[cfg(target_os = "linux")]
mod platform {
    pub fn show(title: &str, body: &str) -> Result<(), String> {
        notify_rust::Notification::new()
            .appname("Spotter")
            .summary(title)
            .body(body)
            .show()
            .map(drop)
            .map_err(|e| e.to_string())
    }
}

#[cfg(target_os = "macos")]
mod platform {
    /// The text goes in as arguments, never into the script, so quotes in it are harmless.
    const SCRIPT: &str = "on run argv\n\
        display notification (item 2 of argv) with title \"Spotter\" subtitle (item 1 of argv)\n\
        end run";

    pub fn show(title: &str, body: &str) -> Result<(), String> {
        let out = std::process::Command::new("osascript")
            .args(["-e", SCRIPT, title, body])
            .output()
            .map_err(|e| e.to_string())?;
        if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod platform {
    pub fn show(_: &str, _: &str) -> Result<(), String> {
        Err("notifications aren't supported on this platform".into())
    }
}
