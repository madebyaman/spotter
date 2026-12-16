//! `spotter-ui`: the Spotter window. Connects to spotterd's socket (`SPOTTER_SOCKET` or the
//! default path), shows the current phase's questions as a form and a countdown while working
//! or on break. Usually launched with `spot open`; `spotter-ui --settings` (`spot settings`)
//! opens the settings window instead, `spotter-ui --logs` (`spot logs`) the logs window, and
//! `spotter-ui --capture` (`spot capture`) the floating capturer for the distraction inbox.
//!
//! Settings open the platform's way: Spotter → Settings… (⌘,) in the macOS menu bar; on
//! Linux, Preferences in the window's sidebar, or Ctrl+,. Logs likewise: Spotter → Logs
//! (⇧⌘L), or Logs in the sidebar (Ctrl+Shift+L).

mod app;
mod capture;
mod inbox;
mod link;
mod logs;
mod now;
mod reports;
mod settings;
mod theme;
mod widgets;

use std::path::PathBuf;

use gpui_kit::*;
use native_theme_gpui::icons::WidgetIcons;

/// Wayland app_id (and X11 WM_CLASS), for compositor rules such as Hyprland's `windowrule`.
pub const APP_ID: &str = "spotter";

gpui_kit::actions!(spotter, [OpenSettings, OpenLogs, Quit]);

#[cfg(target_os = "macos")]
const KEYS: (&str, &str, &str) = ("cmd-,", "cmd-shift-l", "cmd-q");
#[cfg(not(target_os = "macos"))]
const KEYS: (&str, &str, &str) = ("ctrl-,", "ctrl-shift-l", "ctrl-q");

fn main() {
    let socket = spotter_core::paths::socket_file();
    let settings_only = std::env::args().skip(1).any(|a| a == "--settings");
    let capture = std::env::args().skip(1).any(|a| a == "--capture");
    let logs_only = std::env::args().skip(1).any(|a| a == "--logs");
    // A second press of the capture key while it's open does nothing.
    let _capturing = if capture {
        match capture_lock(&socket) {
            Some(lock) => Some(lock),
            None => return,
        }
    } else {
        None
    };
    let icons = WidgetIcons::new();
    gpui_kit::application().with_assets(icons.assets(gpui_kit::assets::Assets)).run(move |cx| {
        gpui_kit::init(cx);
        theme::install_icons(icons, cx);
        theme::install(cx);

        cx.bind_keys([
            KeyBinding::new(KEYS.0, OpenSettings, None),
            KeyBinding::new(KEYS.1, OpenLogs, None),
            KeyBinding::new(KEYS.2, Quit, None),
        ]);
        cx.on_action(|_: &OpenLogs, cx| logs::open(cx));
        cx.on_action({
            let socket = socket.clone();
            move |_: &OpenSettings, cx| settings::open(socket.clone(), cx)
        });
        cx.on_action(|_: &Quit, cx| cx.quit());
        #[cfg(target_os = "macos")]
        cx.set_menus([Menu {
            name: "Spotter".into(),
            items: vec![
                MenuItem::action("Settings…", OpenSettings),
                MenuItem::action("Logs", OpenLogs),
                MenuItem::separator(),
                MenuItem::action("Quit Spotter", Quit),
            ],
            disabled: false,
        }]);

        if capture {
            capture::open(socket.clone(), cx);
        } else if logs_only {
            logs::open(cx);
        } else if settings_only {
            settings::open(socket.clone(), cx);
        } else {
            open_main(socket.clone(), cx);
        }
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
    });
}

/// Held while the capturer is open: `None` if another one already is. Linux only (an
/// abstract socket, gone with the process); elsewhere there's no guard.
#[cfg(target_os = "linux")]
fn capture_lock(socket: &std::path::Path) -> Option<std::os::unix::net::UnixListener> {
    use std::os::linux::net::SocketAddrExt as _;
    let name = format!("spotter-capture:{}", socket.display());
    let addr = std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes()).ok()?;
    std::os::unix::net::UnixListener::bind_addr(&addr).ok()
}

#[cfg(not(target_os = "linux"))]
fn capture_lock(_: &std::path::Path) -> Option<()> {
    Some(())
}

fn open_main(socket: PathBuf, cx: &mut App) {
    let options = WindowOptions {
        app_id: Some(APP_ID.into()),
        titlebar: Some(TitlebarOptions { title: Some("Spotter".into()), ..Default::default() }),
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(900.), px(640.)), cx))),
        window_min_size: Some(size(px(360.), px(320.))),
        ..Default::default()
    };
    let opening =
        gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| app::SpotterWindow::new(socket, window, cx)));
    cx.spawn(async move |cx| match opening.await {
        // `spot open` runs from a terminal: come to the front rather than behind it.
        Ok(_) => cx.update(|cx| cx.activate(true)),
        Err(e) => {
            eprintln!("spotter-ui: could not open the window: {e:#}");
            cx.update(|cx| cx.quit());
        }
    })
    .detach();
}
