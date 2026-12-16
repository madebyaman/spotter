//! Controls sized, spaced and painted like the platform's, from the installed native theme
//! (each falls back to gpui-component's own look when the theme doesn't say).

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, IconName, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use native_theme_gpui::{ActiveNativeTheme as _, geometry};

/// A push button lettered like the platform's.
pub fn button(id: impl Into<ElementId>, label: &str, primary: bool, disabled: bool, cx: &App) -> Button {
    let label = SharedString::from(label.to_string());
    let native = cx
        .native_theme()
        .and_then(|t| t.resolved(cx))
        .and_then(|r| Some((geometry::button(r).ok()?, geometry::button_label(r).ok()?)));
    let button = Button::new(id).when(primary, |b| b.primary()).disabled(disabled);
    match native {
        Some((body, text)) => button
            .refine_style(&body)
            .child(div().whitespace_nowrap().refine_style(&text).child(label.clone()))
            .accessibility_label(label),
        None => button.label(label),
    }
}

/// A small flat button showing only an icon, with the platform's hover and press colours.
pub fn icon_button(id: impl Into<ElementId>, icon: IconName, label: &str, cx: &App) -> Button {
    Button::new(id)
        .icon(icon)
        .small()
        .custom(native_theme_gpui::toolkit::variants::ghost_button(cx))
        .tooltip(label.to_string())
        .accessibility_label(SharedString::from(label.to_string()))
}

/// A one-line text field at the platform's height.
pub fn input(state: &Entity<InputState>, cx: &App) -> Input {
    let native = cx.native_theme().and_then(|t| t.resolved(cx));
    Input::new(state).when_some(native.and_then(|r| geometry::input(r).ok()), |i, s| i.refine_style(&s))
}

/// The platform's grouped box: macOS's inset grouped form, GNOME's boxed list, KDE's frame.
/// No padding of its own; rows bring theirs.
pub fn card(cx: &App) -> Div {
    let native = cx.native_theme().and_then(|t| t.resolved(cx)).and_then(|r| geometry::group_box_content(r).ok());
    let card = v_flex_overflow_hidden();
    match native {
        Some(style) => card.refine_style(&style).p_0(),
        None => card.bg(cx.theme().group_box).border_1().border_color(cx.theme().border).rounded(cx.theme().radius),
    }
}

fn v_flex_overflow_hidden() -> Div {
    div().flex().flex_col().w_full().overflow_hidden()
}

/// The space the platform puts around a window's content, and between sections.
pub fn window_margin(cx: &App) -> Pixels {
    cx.native_theme()
        .and_then(|t| t.resolved(cx))
        .and_then(|r| geometry::window_margin(r).ok().flatten())
        .unwrap_or(px(20.))
}

pub fn section_gap(cx: &App) -> Pixels {
    cx.native_theme()
        .and_then(|t| t.resolved(cx))
        .and_then(|r| geometry::section_gap(r).ok().flatten())
        .unwrap_or(px(18.))
}
