//! The distraction inbox as a list of parked thoughts, each with a clear button. Shown in
//! the capturer and, on breaks, in the main window.

use chrono::Local;
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, IconName, h_flex, v_flex};
use gpui_kit::*;
use native_theme_gpui::widgets::Separator;
use spotter_core::protocol::Note;

use crate::widgets;

/// The notes in the platform's grouped box. `clear(view, id, cx)` clears one note.
pub fn list<V: 'static>(
    notes: &[Note],
    cx: &mut Context<V>,
    clear: impl Fn(&mut V, i64, &mut Context<V>) + Clone + 'static,
) -> Div {
    let muted = cx.theme().muted_foreground;
    let today = Local::now().date_naive();
    let mut card = widgets::card(cx);
    for (ix, note) in notes.iter().enumerate() {
        if ix > 0 {
            card = card.child(div().px_3().child(Separator::horizontal()));
        }
        let at = note.at.with_timezone(&Local);
        let when = if at.date_naive() == today { at.format("%H:%M") } else { at.format("%a %H:%M") };
        let meta = match note.cycle {
            Some(c) => format!("{when} · cycle {c}"),
            None => when.to_string(),
        };
        let (id, clear) = (note.id, clear.clone());
        card = card.child(
            h_flex()
                .gap_3()
                .px_3()
                .py_2()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(Label::new(note.text.clone()))
                        .child(Label::new(meta).text_sm().text_color(muted)),
                )
                .child(
                    widgets::icon_button(("clear-note", id as u64), IconName::Close, "Clear", cx)
                        .on_click(cx.listener(move |this, _, _, cx| clear(this, id, cx))),
                ),
        );
    }
    card
}
