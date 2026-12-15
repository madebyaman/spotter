//! Desktop notifications: the freedesktop notification service on Linux (mako, dunst,
//! swaync, GNOME, KDE...), Notification Center on macOS.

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
