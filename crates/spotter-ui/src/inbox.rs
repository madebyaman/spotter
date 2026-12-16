//! The distraction inbox as a list of parked thoughts, each with a clear button. Shown in
//! the capturer and, on breaks, in the main window.

use chrono::Local;
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, IconName, StyledExt as _, h_flex, v_flex};
use gpui_kit::*;
use native_theme_gpui::widgets::Separator;
use spotter_core::protocol::Note;

use crate::app::SpotterWindow;
use crate::widgets;

impl SpotterWindow {
    /// The Inbox page: park a thought, see and clear what's parked.
    pub(crate) fn render_inbox_page(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let notes = self.live.as_ref().map(|l| l.snapshot.notes.clone()).unwrap_or_default();
        let input = gpui_kit::component::h_flex()
            .gap_2()
            .child(div().flex_1().child(widgets::input(&self.note_input, cx)))
            .child(self.button("park-note", "Park", true, cx, |this, cx| {
                let text = this.note_input.read(cx).value().trim().to_string();
                if !text.is_empty() {
                    this.send(vec![spotter_client::Request::Note { text }], cx);
                }
            }));
        let page = widgets::page(560., cx).child(input);
        if notes.is_empty() {
            return page.child(
                v_flex()
                    .pt_6()
                    .gap_1()
                    .items_center()
                    .child(div().font_semibold().child("Nothing parked"))
                    .child(
                        Label::new("When a stray thought comes up mid-cycle, park it here or with `spot capture`, and get back to work.")
                            .text_color(muted),
                    ),
            );
        }
        page.child(self.render_inbox(&notes, cx))
    }
}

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
                    widgets::tool_button(("clear-note", id as u64), IconName::Close, "Clear", cx)
                        .on_click(cx.listener(move |this, _, _, cx| clear(this, id, cx))),
                ),
        );
    }
    card
}
