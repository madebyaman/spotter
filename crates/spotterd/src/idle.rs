//! Whether you're at the keyboard: the compositor says when there's been no input for
//! [`AFTER`], and again when input comes back.
//!
//! - **Linux (Wayland)**: the `ext-idle-notify-v1` protocol (Hyprland, Sway, niri, KDE,
//!   ...). Idle inhibitors count, so a fullscreen video with `idle_inhibit` isn't "away".
//!   The socket comes from `WAYLAND_DISPLAY`, or, when spotterd runs as a systemd user
//!   service without it, the newest `wayland-N` socket in `$XDG_RUNTIME_DIR`. If the
//!   compositor isn't up yet or restarts, it reconnects.
//! - **Elsewhere**: never idle.
//!
//! It only reads idle state; it never locks the screen or changes the session.

use std::time::Duration;

use tokio::sync::watch;

/// No input for this long counts as away.
pub const AFTER: Duration = Duration::from_secs(60);

/// Watch idle state in the background. The receiver reads `true` while away.
pub fn spawn() -> watch::Receiver<bool> {
    let (tx, rx) = watch::channel(false);
    platform::spawn(tx);
    rx
}

#[cfg(target_os = "linux")]
mod platform {
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;
    use std::time::Duration;

    use tokio::sync::watch;
    use wayland_client::globals::{GlobalListContents, registry_queue_init};
    use wayland_client::protocol::{wl_registry, wl_seat};
    use wayland_client::{Connection, Dispatch, QueueHandle};
    use wayland_protocols::ext::idle_notify::v1::client::ext_idle_notification_v1::{self, ExtIdleNotificationV1};
    use wayland_protocols::ext::idle_notify::v1::client::ext_idle_notifier_v1::ExtIdleNotifierV1;

    /// Between attempts to reach the compositor.
    const RETRY: Duration = Duration::from_secs(10);

    pub fn spawn(idle: watch::Sender<bool>) {
        let spawned = std::thread::Builder::new().name("idle".into()).spawn(move || {
            let mut last_error = None;
            while !idle.is_closed() {
                let error = watch_once(&idle);
                // Can't see input any more: don't leave it stuck on "away".
                idle.send_replace(false);
                if last_error.as_ref() != Some(&error) {
                    tracing::warn!("idle detection: {error}; retrying every {}s", RETRY.as_secs());
                    last_error = Some(error);
                }
                std::thread::sleep(RETRY);
            }
        });
        if let Err(e) = spawned {
            tracing::warn!("idle detection: can't start its thread: {e}");
        }
    }

    struct State {
        idle: watch::Sender<bool>,
    }

    /// Connect and follow idle events until the connection fails; returns why.
    fn watch_once(idle: &watch::Sender<bool>) -> String {
        let run = || -> Result<(), String> {
            let path = socket().ok_or("no Wayland compositor found")?;
            let stream = UnixStream::connect(&path).map_err(|e| format!("can't reach {}: {e}", path.display()))?;
            let conn = Connection::from_socket(stream).map_err(|e| format!("Wayland: {e}"))?;
            let (globals, mut queue) =
                registry_queue_init::<State>(&conn).map_err(|e| format!("Wayland registry: {e}"))?;
            let qh = queue.handle();
            let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=1, ()).map_err(|_| "the compositor has no seat")?;
            let notifier: ExtIdleNotifierV1 = globals
                .bind(&qh, 1..=1, ())
                .map_err(|_| "the compositor doesn't support ext-idle-notify-v1")?;
            let timeout = u32::try_from(super::AFTER.as_millis()).unwrap_or(u32::MAX);
            let _notification = notifier.get_idle_notification(timeout, &seat, &qh, ());
            tracing::info!(socket = %path.display(), after = ?super::AFTER, "watching for idle");
            let mut state = State { idle: idle.clone() };
            loop {
                queue.blocking_dispatch(&mut state).map_err(|e| format!("Wayland connection lost: {e}"))?;
                if idle.is_closed() {
                    return Ok(());
                }
            }
        };
        match run() {
            Ok(()) => "stopped".into(),
            Err(e) => e,
        }
    }

    /// `$WAYLAND_DISPLAY` (a name in `$XDG_RUNTIME_DIR`, or a path), else the newest
    /// `wayland-N` socket there.
    fn socket() -> Option<PathBuf> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)?;
        if let Some(display) = std::env::var_os("WAYLAND_DISPLAY").filter(|d| !d.is_empty()) {
            let path = runtime.join(display);
            if path.exists() {
                return Some(path);
            }
        }
        std::fs::read_dir(&runtime)
            .ok()?
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let name = entry.file_name();
                is_display_name(name.to_str()?).then_some(())?;
                Some((entry.metadata().ok()?.modified().ok()?, entry.path()))
            })
            .max_by_key(|(modified, _)| *modified)
            .map(|(_, path)| path)
    }

    /// `wayland-0`, `wayland-1`, ...: not `wayland-1.lock` or another program's socket.
    fn is_display_name(name: &str) -> bool {
        name.strip_prefix("wayland-").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    }

    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
        fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<wl_seat::WlSeat, ()> for State {
        fn event(_: &mut Self, _: &wl_seat::WlSeat, _: wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<ExtIdleNotifierV1, ()> for State {
        fn event(_: &mut Self, _: &ExtIdleNotifierV1, _: <ExtIdleNotifierV1 as wayland_client::Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<ExtIdleNotificationV1, ()> for State {
        fn event(
            state: &mut Self,
            _: &ExtIdleNotificationV1,
            event: ext_idle_notification_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            let away = match event {
                ext_idle_notification_v1::Event::Idled => true,
                ext_idle_notification_v1::Event::Resumed => false,
                _ => return,
            };
            tracing::debug!(away, "idle state");
            state.idle.send_replace(away);
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod platform {
    use tokio::sync::watch;

    pub fn spawn(_idle: watch::Sender<bool>) {}
}
