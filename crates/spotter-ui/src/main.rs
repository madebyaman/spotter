//! `spotter-ui`: the Spotter window. Connects to spotterd's socket (`SPOTTER_SOCKET` or the
//! default path), shows the current phase's questions as a form and a countdown while working
//! or on break. Usually launched with `spot open`.

mod app;
mod link;
mod theme;

use gpui_kit::*;
use native_theme_gpui::icons::WidgetIcons;

/// Wayland app_id (and X11 WM_CLASS), for compositor rules such as Hyprland's `windowrule`.
const APP_ID: &str = "spotter";

fn main() {
    let socket = spotter_core::paths::socket_file();
    let icons = WidgetIcons::new();
    gpui_kit::application().with_assets(icons.assets(gpui_kit::assets::Assets)).run(move |cx| {
        gpui_kit::init(cx);
        theme::install_icons(icons, cx);
        theme::install(cx);

        let options = WindowOptions {
            app_id: Some(APP_ID.into()),
            titlebar: Some(TitlebarOptions { title: Some("Spotter".into()), ..Default::default() }),
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(520.), px(640.)), cx))),
            window_min_size: Some(size(px(360.), px(320.))),
            ..Default::default()
        };
        let opening = gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| app::SpotterWindow::new(socket, window, cx))
        });
        cx.spawn(async move |cx| match opening.await {
            // `spot open` runs from a terminal: come to the front rather than behind it.
            Ok(_) => cx.update(|cx| cx.activate(true)),
            Err(e) => {
                eprintln!("spotter-ui: could not open the window: {e:#}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
    });
}
