//! Make the window look like the desktop it runs on.
//!
//! `native-theme` reads the live OS theme (macOS system colours and fonts; GNOME/Adwaita or
//! KDE/Breeze on Linux, through the desktop portal or kdeglobals) and `native-theme-gpui`
//! maps it onto gpui-component. Both light and dark are installed so gpui-component can
//! switch between them, the current one last.

use gpui_kit::App;
use native_theme_gpui::icons::{ThemeIcons, WidgetIcons};
use native_theme_gpui::native_theme::{Scheme, Theme};

thread_local! {
    static ICONS: std::cell::OnceCell<WidgetIcons> = const { std::cell::OnceCell::new() };
}

/// Install the widget icon handle. Call once, after `gpui_kit::init` and before [`install`].
pub fn install_icons(icons: WidgetIcons, cx: &mut App) {
    icons.install(cx);
    ICONS.with(|cell| {
        let _ = cell.set(icons);
    });
}

/// (Re)read the OS theme and install it. Called at startup and whenever the OS theme
/// changes. On failure the window keeps gpui-component's own theme.
pub fn install(cx: &mut App) {
    let theme = Theme::from_system_or_default();
    let os = theme.context().clone();
    let light = theme.resolve(&os.clone().with_scheme(Scheme::Light));
    let dark = theme.resolve(&os.clone().with_scheme(Scheme::Dark));
    let (other, shown) = if os.scheme == Scheme::Dark { (&light, &dark) } else { (&dark, &light) };
    if let Err(e) = native_theme_gpui::apply(other, cx).and_then(|()| native_theme_gpui::apply(shown, cx)) {
        eprintln!("spotter-ui: the OS theme was not installed: {e}");
        return;
    }
    ICONS.with(|cell| {
        if let Some(icons) = cell.get() {
            icons.set_theme_icons(
                ThemeIcons::new(light.icons.set, light.icons.theme.as_deref(), dark.icons.theme.as_deref()),
                cx,
            );
        }
    });
}
