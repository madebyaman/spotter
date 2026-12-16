//! The capturer (`spot capture`, `spotter-ui --capture`): a small floating box, like a
//! launcher, to park a thought in the distraction inbox without leaving what you're doing.
//! Enter parks it and closes; Esc closes. The parked thoughts are listed under the input,
//! each with a clear button.
//!
//! On Wayland it's a layer-shell overlay (namespace `spotter-capture`), so it floats over
//! everything with the keyboard to itself and needs no window rules; elsewhere (X11, a
//! compositor without layer shell) it's an ordinary window with app_id `spotter-capture`,
//! and on macOS a floating panel. It also closes when it loses focus.

use std::path::PathBuf;
use std::sync::Arc;

use futures::StreamExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use spotter_client::{Followed, Request};
use spotter_core::protocol::Note;

use crate::{inbox, link, widgets};

pub const APP_ID: &str = "spotter-capture";
const SIZE: (f32, f32) = (600., 440.);

pub fn open(socket: PathBuf, cx: &mut App) {
    let bounds = Bounds::centered(None, size(px(SIZE.0), px(SIZE.1)), cx);
    let options = move |kind: WindowKind| WindowOptions {
        app_id: Some(APP_ID.into()),
        titlebar: Some(TitlebarOptions { title: Some("Park a thought".into()), ..Default::default() }),
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        kind,
        is_resizable: false,
        ..Default::default()
    };
    #[cfg(target_os = "linux")]
    let first = {
        use gpui_kit::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
        WindowKind::LayerShell(LayerShellOptions {
            namespace: APP_ID.into(),
            layer: Layer::Overlay,
            // Up in the top third, like a launcher.
            anchor: Anchor::TOP,
            margin: Some((px(160.), px(0.), px(0.), px(0.))),
            keyboard_interactivity: KeyboardInteractivity::Exclusive,
            ..Default::default()
        })
    };
    #[cfg(not(target_os = "linux"))]
    let first = WindowKind::PopUp;

    let build = |socket: PathBuf| move |window: &mut Window, cx: &mut App| cx.new(|cx| CaptureWindow::new(socket, window, cx));
    let opening = gpui_kit::open_window(options(first), cx, build(socket.clone()));
    cx.spawn(async move |cx| {
        let opened = match opening.await {
            Ok(_) => Ok(()),
            // No layer shell (X11, or a compositor without it): an ordinary window.
            Err(e) if cfg!(target_os = "linux") => {
                eprintln!("spotter-ui: no overlay ({e:#}); opening a window instead");
                let retry = cx.update(|cx| gpui_kit::open_window(options(WindowKind::Normal), cx, build(socket)));
                retry.await.map(drop)
            }
            Err(e) => Err(e),
        };
        cx.update(|cx| match opened {
            Ok(()) => cx.activate(true),
            Err(e) => {
                eprintln!("spotter-ui: could not open the capturer: {e:#}");
                cx.quit();
            }
        })
    })
    .detach();
}

pub struct CaptureWindow {
    socket: Arc<PathBuf>,
    input: Entity<InputState>,
    notes: Vec<Note>,
    down: Option<String>,
    error: Option<String>,
    sending: bool,
    was_active: bool,
    _subscriptions: Vec<Subscription>,
    _tasks: Vec<Task<()>>,
    _theme_watch: Option<native_theme_gpui::ThemeSubscription>,
}

impl CaptureWindow {
    fn new(socket: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Park a thought…"));
        input.update(cx, |state, cx| state.focus(window, cx));
        let on_enter = cx.subscribe_in(&input, window, |this: &mut Self, _, event: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.park(window, cx);
            }
        });
        // Like a launcher: gone once you click elsewhere.
        let on_focus = cx.observe_window_activation(window, |this: &mut Self, window, _| {
            if window.is_window_active() {
                this.was_active = true;
            } else if this.was_active {
                window.remove_window();
            }
        });
        let listen = cx.spawn_in(window, {
            let (tx, mut events) = futures::channel::mpsc::unbounded();
            spotter_client::follow(socket.clone(), move |event| tx.unbounded_send(event).is_ok());
            async move |this, cx| {
                while let Some(event) = events.next().await {
                    let alive = this.update(cx, |this, cx| {
                        match event {
                            Followed::Snapshot(live) => {
                                this.notes = live.snapshot.notes;
                                this.down = None;
                            }
                            Followed::Down(reason) => this.down = Some(reason),
                        }
                        cx.notify();
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            }
        });
        let theme_watch = native_theme_gpui::on_theme_change(window, cx, |_, window, cx| {
            crate::theme::install(cx);
            window.refresh();
        })
        .ok();
        CaptureWindow {
            socket: Arc::new(socket),
            input,
            notes: vec![],
            down: None,
            error: None,
            sending: false,
            was_active: false,
            _subscriptions: vec![on_enter, on_focus],
            _tasks: vec![listen],
            _theme_watch: theme_watch,
        }
    }

    /// Park what's typed and close; with nothing typed, just close.
    fn park(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().trim().to_string();
        if text.is_empty() {
            window.remove_window();
            return;
        }
        if self.sending {
            return;
        }
        self.sending = true;
        let socket = self.socket.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let result =
                cx.background_spawn(async move { link::send(&socket, &[Request::Note { text }]) }).await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(()) => window.remove_window(),
                Err(e) => {
                    this.sending = false;
                    this.error = Some(e);
                    cx.notify();
                }
            });
        });
        self._tasks.push(task);
    }

    fn clear(&mut self, id: Option<i64>, cx: &mut Context<Self>) {
        let socket = self.socket.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { link::send(&socket, &[Request::ClearNotes { id }]) }).await;
            let _ = this.update(cx, |this, cx| {
                this.error = result.err();
                cx.notify();
            });
        });
        self._tasks.push(task);
    }
}

impl Render for CaptureWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let margin = widgets::window_margin(cx);
        let count = self.notes.len();
        let header = h_flex()
            .gap_2()
            .child(Label::new(match count {
                0 => "Nothing parked".to_string(),
                1 => "1 parked thought".to_string(),
                n => format!("{n} parked thoughts"),
            }).font_semibold().text_color(muted))
            .when(count > 1, |row| {
                row.child(div().flex_1()).child(
                    widgets::button("clear-all", "Clear all", false, false, cx)
                        .on_click(cx.listener(|this, _, _, cx| this.clear(None, cx))),
                )
            });
        let list = div().id("notes").flex_1().min_h_0().overflow_y_scroll().when(count > 0, |this| {
            this.child(inbox::list(&self.notes, cx, |this: &mut Self, id, cx| this.clear(Some(id), cx)))
        });
        let status = match (&self.error, &self.down) {
            (Some(e), _) => Some(Label::new(e.clone()).text_sm().text_color(cx.theme().danger)),
            (None, Some(reason)) => Some(Label::new(format!("Not connected: {reason}")).text_sm().text_color(cx.theme().warning)),
            _ => None,
        };
        v_flex()
            .id("capture")
            .size_full()
            .p(margin)
            .gap_3()
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border)
            .capture_key_down(cx.listener(|_, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    window.remove_window();
                }
            }))
            .child(widgets::input(&self.input, cx))
            .child(header)
            .child(list)
            .when_some(status, |this, s| this.child(s))
            .child(Label::new("Enter to park · Esc to close").text_sm().text_color(muted))
    }
}
