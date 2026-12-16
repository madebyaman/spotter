//! The tray icon on Linux: a StatusNotifierItem, shown by Waybar's `tray` module and other
//! panels' trays. Runs in `spotter daemon`, so it's there from login, and talks to the
//! daemon over its socket like any other client.
//!
//! The icon is the app's mark in plain white and never changes. The tooltip has the status
//! (`12:34 · 2/6`, the phase, when it ends) and the menu the controls (the same as the macOS
//! menu bar item). Left click opens the window; middle click moves on (or opens the window
//! when the next step is a form).

use std::path::{Path, PathBuf};
use std::time::Duration;

use ksni::blocking::TrayMethods as _;
use ksni::menu::{MenuItem, StandardItem};
use spotter_client::bar::{self, BarStatus};
use spotter_client::{Client, Followed, Live};
use spotter_core::state::Phase;

/// Start the tray on its own thread. It only logs if there's no D-Bus session.
pub fn spawn(socket: &Path) {
    let socket = socket.to_path_buf();
    let started = std::thread::Builder::new().name("tray".into()).spawn(move || run(socket));
    if let Err(e) = started {
        tracing::warn!("no tray icon: {e}");
    }
}

fn run(socket: PathBuf) {
    // `assume_sni_available`: register even if no panel is up yet; it shows when one is.
    let tray = SpotterTray { socket: socket.clone(), latest: None };
    let handle = match tray.assume_sni_available(true).spawn() {
        Ok(handle) => handle,
        Err(e) => {
            tracing::warn!("no tray icon: {e}");
            return;
        }
    };
    let followed = handle.clone();
    spotter_client::follow(socket, move |event| {
        followed.update(|tray| tray.latest = Some(event));
        !followed.is_closed()
    });
    // The countdown: ksni sends only what changed, so most seconds just the tooltip.
    while !handle.is_closed() {
        std::thread::sleep(Duration::from_secs(1));
        handle.update(|_| ());
    }
}

struct SpotterTray {
    socket: PathBuf,
    latest: Option<Followed>,
}

#[derive(Clone, Copy)]
enum Action {
    Primary,
    Pause,
    End,
}

impl SpotterTray {
    fn live(&self) -> Option<&Live> {
        match &self.latest {
            Some(Followed::Snapshot(live)) => Some(live),
            _ => None,
        }
    }

    fn status(&self) -> BarStatus {
        match &self.latest {
            Some(Followed::Snapshot(live)) => bar::status(live),
            Some(Followed::Down(reason)) => bar::offline(reason),
            None => bar::offline("connecting"),
        }
    }

    /// Run an action off the D-Bus thread; the subscription brings the result back.
    fn perform(&self, action: Action) {
        let phase = self.live().map_or(Phase::Idle, |l| l.snapshot.phase);
        let paused = self.status().paused;
        let open_instead = bar::needs_window(phase) || self.live().is_none();
        let socket = self.socket.clone();
        std::thread::spawn(move || {
            let result = match action {
                Action::Primary | Action::Pause if open_instead => open(&socket),
                Action::Primary => request(&socket, |c| c.next()),
                Action::Pause if paused => request(&socket, |c| c.resume()),
                Action::Pause => request(&socket, |c| c.pause()),
                Action::End => request(&socket, |c| c.end()),
            };
            if let Err(e) = result {
                tracing::warn!("tray: {e}");
            }
        });
    }
}

impl ksni::Tray for SpotterTray {
    fn id(&self) -> String {
        crate::APP_ID.into()
    }

    fn title(&self) -> String {
        "Spotter".into()
    }

    fn category(&self) -> ksni::Category {
        ksni::Category::ApplicationStatus
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        [32, 64].into_iter().map(draw).collect()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let status = self.status();
        ksni::ToolTip { title: status.text, description: status.tooltip, ..Default::default() }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let socket = self.socket.clone();
        std::thread::spawn(move || {
            if let Err(e) = open(&socket) {
                tracing::warn!("tray: {e}");
            }
        });
    }

    fn secondary_activate(&mut self, _x: i32, _y: i32) {
        self.perform(Action::Primary);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let status = self.status();
        let session = self.live().and_then(|l| l.snapshot.session.as_ref());
        let acts = session.is_some() && !status.needs_window;
        let primary = match session {
            Some(s) if acts => format!("Next: {}", s.next_phase),
            _ => match status.phase {
                "idle" => "Start a Session…".into(),
                "offline" => "Open Spotter…".into(),
                _ => "Answer in Spotter…".into(),
            },
        };
        let headline = status.tooltip.lines().next().unwrap_or("Spotter").to_string();
        let launch = |label: &str, f: fn(Option<&Path>) -> Result<(), String>| {
            StandardItem {
                label: label.into(),
                activate: Box::new(move |tray: &mut Self| {
                    if let Err(e) = f(Some(&tray.socket)) {
                        tracing::warn!("tray: {e}");
                    }
                }),
                ..Default::default()
            }
            .into()
        };
        vec![
            StandardItem { label: headline, enabled: false, ..Default::default() }.into(),
            MenuItem::Separator,
            StandardItem {
                label: primary,
                activate: Box::new(|tray: &mut Self| tray.perform(Action::Primary)),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: if status.paused { "Resume" } else { "Pause" }.into(),
                enabled: acts,
                activate: Box::new(|tray: &mut Self| tray.perform(Action::Pause)),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "End Session".into(),
                enabled: session.is_some(),
                activate: Box::new(|tray: &mut Self| tray.perform(Action::End)),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            launch("Open Spotter", spotter_client::open_window),
            launch("Park a Thought…", spotter_client::open_capture),
            launch("Settings…", spotter_client::open_settings),
            launch("Logs", spotter_client::open_logs),
        ]
    }
}

fn open(socket: &Path) -> Result<(), String> {
    spotter_client::open_window(Some(socket))
}

fn request(
    socket: &Path,
    f: impl FnOnce(&mut Client) -> spotter_client::Result<spotter_client::Snapshot>,
) -> Result<(), String> {
    let mut client = Client::connect_to(socket).map_err(|e| e.to_string())?;
    f(&mut client).map(drop).map_err(|e| e.to_string())
}

/// The app's mark at `size` px in white, ARGB32: three quarters of a ring and a dot.
fn draw(size: i32) -> ksni::Icon {
    let s = size as f32;
    let c = s / 2.0;
    let (ring, width, dot) = (s * 0.37, s * 0.15, s * 0.13);
    let mut data = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let d = (px - c).hypot(py - c);
            // Clockwise from 12 o'clock, 0..1; the ring stops at 9.
            let angle = ((px - c).atan2(c - py) / std::f32::consts::TAU).rem_euclid(1.0);
            let on_ring = if angle < 0.75 { cover(width / 2.0 - (d - ring).abs()) } else { 0.0 };
            let alpha = on_ring.max(cover(dot - d));
            data.extend_from_slice(&[(alpha * 255.0) as u8, 0xff, 0xff, 0xff]);
        }
    }
    ksni::Icon { width: size, height: size, data }
}

/// Coverage of a pixel by an edge `distance` px inside it: one pixel of anti-aliasing.
fn cover(distance: f32) -> f32 {
    (distance + 0.5).clamp(0.0, 1.0)
}
