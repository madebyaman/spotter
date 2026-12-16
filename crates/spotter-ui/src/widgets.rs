//! Controls sized, spaced and painted like the platform's, from the installed native theme
//! (each falls back to gpui-component's own look when the theme doesn't say).

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, IconName, Sizable as _, Size, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use native_theme_gpui::{ActiveNativeTheme as _, geometry};
use spotter_core::report::Outcome;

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

/// A flat button showing only an icon, as tall as the platform's push buttons so it's easy
/// to hit. `label` is its tooltip and accessible name. Only for icons whose meaning is plain
/// where they sit (arrows beside a date); anything else gets a [`tool_button`].
pub fn icon_button(id: impl Into<ElementId>, icon: IconName, label: &str, cx: &App) -> Button {
    let label = SharedString::from(label.to_string());
    // A square as tall as a push button (gpui-component's own 32px where the theme doesn't
    // say). An icon-only button is a fixed square, so it takes no padding.
    let rest = cx.native_theme().and_then(|t| t.resolved(cx)).and_then(|r| geometry::ghost_button_rest(r).ok());
    Button::new(id)
        .icon(icon)
        .custom(native_theme_gpui::toolkit::variants::ghost_button(cx))
        .when_some(rest, |b, s| b.refine_style(&s))
        .when_some(control_height(cx), |b, h| b.with_size(Size::Size(h)))
        .tooltip(label.clone())
        .accessibility_label(label)
}

/// The platform's push button height, where the theme states it.
fn control_height(cx: &App) -> Option<Pixels> {
    let body = cx.native_theme().and_then(|t| t.resolved(cx)).and_then(|r| geometry::button(r).ok())?;
    match body.size.height? {
        Length::Definite(DefiniteLength::Absolute(AbsoluteLength::Pixels(h))) => Some(h),
        _ => None,
    }
}

/// A flat button with an icon and its label, as tall as the platform's push buttons.
pub fn tool_button(id: impl Into<ElementId>, icon: IconName, label: &str, cx: &App) -> Button {
    let label = SharedString::from(label.to_string());
    let text = cx.native_theme().and_then(|t| t.resolved(cx)).and_then(|r| geometry::button_label(r).ok());
    let button = flat(Button::new(id).icon(icon), cx).accessibility_label(label.clone());
    match text {
        Some(text) => button.child(div().whitespace_nowrap().refine_style(&text).child(label)),
        None => button.label(label),
    }
}

/// A button without a fill at rest, sized like the platform's push buttons, with its hover
/// and press colours.
fn flat(button: Button, cx: &App) -> Button {
    let body = cx.native_theme().and_then(|t| t.resolved(cx)).and_then(|r| geometry::button(r).ok());
    let rest = cx.native_theme().and_then(|t| t.resolved(cx)).and_then(|r| geometry::ghost_button_rest(r).ok());
    button
        .custom(native_theme_gpui::toolkit::variants::ghost_button(cx))
        .when_some(body, |b, s| b.refine_style(&s))
        .when_some(rest, |b, s| b.refine_style(&s))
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

/// The bar across the top of a page: its title on the left, its controls after, the
/// window's buttons on the right. Painted like the platform's toolbar where it says how.
pub fn header_bar(cx: &App) -> Div {
    let native = cx.native_theme().and_then(|t| t.resolved(cx)).and_then(|r| geometry::toolbar(r).ok());
    h_flex()
        .when_some(native, |bar, style| bar.refine_style(&style))
        .flex_none()
        .w_full()
        .h(px(48.))
        .px_3()
        .gap_2()
        .items_center()
        .border_b_1()
        .border_color(cx.theme().border)
}

/// A page's content: a centred column, at most `max` wide, with the platform's margins.
pub fn page(max: f32, cx: &App) -> Div {
    let margin = window_margin(cx);
    v_flex().w_full().max_w(px(max)).mx_auto().px(margin).py(margin).gap(section_gap(cx))
}

/// A small heading over a group ("CARRY OVER", "INBOX").
pub fn section_label(text: impl Into<SharedString>, cx: &App) -> Div {
    div().text_xs().font_semibold().text_color(cx.theme().muted_foreground).child(text.into().to_uppercase())
}

/// A rounded tag in `color`, e.g. a cycle's outcome.
pub fn chip(text: impl Into<SharedString>, color: Hsla) -> Div {
    div()
        .flex_none()
        .px_2()
        .rounded_full()
        .bg(color.opacity(0.15))
        .text_color(color)
        .text_xs()
        .font_semibold()
        .child(text.into())
}

/// A number with a caption under it, in the grouped box.
pub fn stat(value: impl Into<SharedString>, caption: impl Into<SharedString>, cx: &App) -> Div {
    card(cx)
        .flex_1()
        .min_w_0()
        .px_3()
        .py_2()
        .child(div().text_xl().font_semibold().child(value.into()))
        .child(div().text_sm().text_color(cx.theme().muted_foreground).child(caption.into()))
}

/// The colour of a cycle's outcome.
pub fn outcome_color(outcome: Option<Outcome>, cx: &App) -> Hsla {
    match outcome {
        Some(Outcome::Hit) => cx.theme().success,
        Some(Outcome::Partial) => cx.theme().warning,
        Some(Outcome::Miss) => cx.theme().danger,
        None => cx.theme().muted_foreground,
    }
}

/// One short bar per cycle, coloured by its outcome; the current one (`current`) in the
/// accent, the planned ones still to come empty.
pub fn pips(outcomes: &[Option<Outcome>], planned: Option<u32>, current: Option<u32>, cx: &App) -> Div {
    let count = (outcomes.len() as u32).max(planned.unwrap_or(0)).max(current.unwrap_or(0));
    h_flex().flex_none().gap_1().children((1..=count).map(|n| {
        let outcome = outcomes.get(n as usize - 1).copied().flatten();
        let color = match outcome {
            Some(_) => outcome_color(outcome, cx),
            None if current == Some(n) => cx.theme().primary,
            None if (n as usize) <= outcomes.len() => cx.theme().muted_foreground.opacity(0.5),
            None => cx.theme().border,
        };
        div().w(px(16.)).h(px(5.)).rounded(px(3.)).bg(color)
    }))
}
