use std::time::{Duration, Instant};

use spotter_client::bar::{self, BarStatus};
use spotter_client::{Client, Followed, Live};
use spotter_core::state::Phase;
use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS as _};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

enum UserEvent {
    Daemon(Followed),
    Menu(MenuEvent),
}

#[derive(Clone, Copy)]
enum Action {
    Primary,
    Pause,
    Open,
    Settings,
    Logs,
    End,
    Quit,
}

struct Tray {
    icon: TrayIcon,
    headline: MenuItem,
    primary: MenuItem,
    pause: MenuItem,
    open: MenuItem,
    settings: MenuItem,
    logs: MenuItem,
    end: MenuItem,
    quit: MenuItem,
    latest: Option<Followed>,
    shown: Option<BarStatus>,
}

pub fn run() {
    let mut event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    // A menu bar item only: no Dock icon, no app menu.
    event_loop.set_activation_policy(ActivationPolicy::Accessory);

    let proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event| {
        let _ = proxy.send_event(UserEvent::Menu(event));
    })));
    let proxy = event_loop.create_proxy();
    spotter_client::follow(spotter_core::paths::socket_file(), move |event| {
        proxy.send_event(UserEvent::Daemon(event)).is_ok()
    });

    let mut tray: Option<Tray> = None;
    event_loop.run(move |event, _, control_flow| {
        // Once a second for the countdown; events wake it sooner.
        *control_flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_secs(1));
        match event {
            // The status item must be made once the app is running.
            Event::NewEvents(StartCause::Init) => tray = Some(Tray::new()),
            Event::UserEvent(UserEvent::Daemon(followed)) => {
                if let Some(tray) = &mut tray {
                    tray.latest = Some(followed);
                }
            }
            Event::UserEvent(UserEvent::Menu(event)) => {
                if let Some(tray) = &tray {
                    match tray.action(&event) {
                        Some(Action::Quit) => *control_flow = ControlFlow::Exit,
                        Some(action) => tray.perform(action),
                        None => {}
                    }
                }
            }
            _ => {}
        }
        if let Some(tray) = &mut tray {
            tray.refresh();
        }
    });
}

impl Tray {
    fn new() -> Tray {
        let headline = MenuItem::new("Connecting…", false, None);
        let primary = MenuItem::new("Open Spotter…", true, None);
        let pause = MenuItem::new("Pause", false, None);
        let open = MenuItem::new("Open Spotter", true, None);
        let settings = MenuItem::new("Settings…", true, None);
        let logs = MenuItem::new("Logs…", true, None);
        let end = MenuItem::new("End session", false, None);
        let quit = MenuItem::new("Quit menu bar item", true, None);
        let menu = Menu::new();
        menu.append_items(&[
            &headline,
            &PredefinedMenuItem::separator(),
            &primary,
            &pause,
            &PredefinedMenuItem::separator(),
            &open,
            &settings,
            &logs,
            &end,
            &PredefinedMenuItem::separator(),
            &quit,
        ])
        .expect("build the tray menu");
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_icon_templated(dot([0, 0, 0]))
            .with_title("Spotter")
            .build()
            .expect("create the menu bar item");
        Tray { icon, headline, primary, pause, open, settings, logs, end, quit, latest: None, shown: None }
    }

    fn live(&self) -> Option<&Live> {
        match &self.latest {
            Some(Followed::Snapshot(live)) => Some(live),
            _ => None,
        }
    }

    fn refresh(&mut self) {
        let status = match &self.latest {
            None => return,
            Some(Followed::Snapshot(live)) => bar::status(live),
            Some(Followed::Down(reason)) => bar::offline(reason),
        };
        if self.shown.as_ref() == Some(&status) {
            return;
        }
        let old_overtime = self.shown.as_ref().is_some_and(|s| s.overtime);
        if self.shown.is_none() || old_overtime != status.overtime {
            // Template icons follow the menu bar's colour; the overtime dot is orange.
            let result = if status.overtime {
                self.icon.set_icon(Some(dot([255, 149, 0])))
            } else {
                self.icon.set_icon_templated(Some(dot([0, 0, 0])))
            };
            if let Err(e) = result {
                eprintln!("spotter-tray: could not set the icon: {e}");
            }
        }
        self.icon.set_title(Some(&status.text));
        let _ = self.icon.set_tooltip(Some(&status.tooltip));

        self.headline.set_text(status.tooltip.lines().next().unwrap_or("Spotter"));
        let session = self.live().and_then(|l| l.snapshot.session.as_ref());
        match session {
            Some(s) if !status.needs_window => {
                self.primary.set_text(format!("Next: {}", s.next_phase));
                self.pause.set_text(if status.paused { "Resume" } else { "Pause" });
                self.pause.set_enabled(true);
            }
            _ => {
                self.primary.set_text(match status.phase {
                    "idle" => "Start a session…",
                    "offline" => "Open Spotter…",
                    _ => "Answer in Spotter…",
                });
                self.pause.set_text("Pause");
                self.pause.set_enabled(false);
            }
        }
        self.end.set_enabled(session.is_some());
        self.shown = Some(status);
    }

    fn action(&self, event: &MenuEvent) -> Option<Action> {
        let id = &event.id;
        [
            (&self.primary, Action::Primary),
            (&self.pause, Action::Pause),
            (&self.open, Action::Open),
            (&self.settings, Action::Settings),
            (&self.logs, Action::Logs),
            (&self.end, Action::End),
            (&self.quit, Action::Quit),
        ]
        .into_iter()
        .find(|(item, _)| item.id() == id)
        .map(|(_, action)| action)
    }

    /// Run an action off the UI thread; the subscription brings the result back.
    fn perform(&self, action: Action) {
        let phase = self.live().map_or(Phase::Idle, |l| l.snapshot.phase);
        let paused = self.shown.as_ref().is_some_and(|s| s.paused);
        let open_instead = bar::needs_window(phase) || self.live().is_none();
        std::thread::spawn(move || {
            let result = match action {
                Action::Open => spotter_client::open_window(None),
                Action::Settings => spotter_client::open_settings(None),
                Action::Logs => spotter_client::open_logs(None),
                Action::Primary | Action::Pause if open_instead => spotter_client::open_window(None),
                Action::Primary => request(|c| c.next()),
                Action::Pause if paused => request(|c| c.resume()),
                Action::Pause => request(|c| c.pause()),
                Action::End => request(|c| c.end()),
                Action::Quit => Ok(()),
            };
            if let Err(e) = result {
                eprintln!("spotter-tray: {e}");
            }
        });
    }
}

fn request(
    f: impl FnOnce(&mut Client) -> spotter_client::Result<spotter_client::Snapshot>,
) -> Result<(), String> {
    let mut client = Client::connect().map_err(|e| e.to_string())?;
    f(&mut client).map(drop).map_err(|e| e.to_string())
}

/// A filled circle for the menu bar, drawn at 2× for Retina.
fn dot(rgb: [u8; 3]) -> Icon {
    const SIZE: u32 = 36;
    const RADIUS: f32 = 9.0;
    let center = SIZE as f32 / 2.0;
    let mut rgba = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let d = ((x as f32 + 0.5 - center).powi(2) + (y as f32 + 0.5 - center).powi(2)).sqrt();
            // One pixel of anti-aliasing at the edge.
            let alpha = (RADIUS + 0.5 - d).clamp(0.0, 1.0);
            rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], (alpha * 255.0) as u8]);
        }
    }
    Icon::from_rgba(rgba, SIZE, SIZE).expect("valid icon")
}
