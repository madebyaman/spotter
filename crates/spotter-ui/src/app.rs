//! The one Spotter window: a sidebar (Now, Today, History, Inbox) and the page picked in
//! it, under a header bar. Narrow, the sidebar folds away behind a button, which leaves the
//! small focused window to keep beside your work. The pages themselves live in `now.rs`
//! (the current session), `reports.rs` (Today, History, a session's report) and
//! `inbox.rs`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::sidebar::{Sidebar, SidebarMenu, SidebarMenuItem};
use gpui_kit::component::{ActiveTheme as _, IconName, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use spotter_client::{Followed, Live, Request};
use spotter_core::report;
use spotter_core::state::Phase;

use crate::now::{FormField, FormKey, Durations};
use crate::reports::Reports;
use crate::{link, widgets};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Now,
    Today,
    History,
    Inbox,
}

/// Below this width the sidebar folds away.
const COMPACT: f32 = 640.;

pub struct SpotterWindow {
    pub(crate) socket: Arc<PathBuf>,
    pub(crate) live: Option<Live>,
    pub(crate) down: Option<String>,
    pub(crate) form_key: Option<FormKey>,
    pub(crate) fields: Vec<FormField>,
    /// Sends the cycle target as soon as it's left, so the sharpener can check it.
    pub(crate) _form_subscriptions: Vec<Subscription>,
    /// Session prep's cycles and lengths.
    pub(crate) durations: Option<Durations>,
    /// The idle page's start form, filled from the config's defaults.
    pub(crate) start: Option<Durations>,
    /// A target picked from "carry over", put in the next cycle prep's target.
    pub(crate) carry: Option<String>,
    pub(crate) busy: bool,
    pub(crate) error: Option<String>,
    pub(crate) page: Page,
    sidebar_open: bool,
    pub(crate) reports: Reports,
    pub(crate) note_input: Entity<InputState>,
    /// What the reports were last loaded for: refreshed when the session moves on.
    progress: Option<(Option<String>, Phase, u32)>,
    _tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
    _theme_watch: Option<native_theme_gpui::ThemeSubscription>,
}

impl SpotterWindow {
    pub fn new(socket: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let listen = cx.spawn_in(window, {
            let (tx, mut events) = futures::channel::mpsc::unbounded();
            spotter_client::follow(socket.clone(), move |event| tx.unbounded_send(event).is_ok());
            async move |this, cx| {
                while let Some(event) = events.next().await {
                    let alive = this.update_in(cx, |this, window, cx| this.on_link(event, window, cx));
                    if alive.is_err() {
                        break;
                    }
                }
            }
        });
        // Repaint for the countdown. Cheap when nothing is counting: render is all it does.
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                let counting = this.update(cx, |this, cx| {
                    if this.timer().is_some_and(|t| !t.paused) {
                        cx.notify();
                    }
                });
                if counting.is_err() {
                    break;
                }
            }
        });
        // Follow the OS theme (light/dark, accent, KDE colour scheme...) while the window is open.
        let theme_watch = native_theme_gpui::on_theme_change(window, cx, |_, window, cx| {
            crate::theme::install(cx);
            window.refresh();
        })
        .ok();

        let note_input = cx.new(|cx| InputState::new(window, cx).placeholder("Park a thought…"));
        let on_enter = cx.subscribe_in(&note_input, window, |this: &mut Self, _, event: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.park_note(window, cx);
            }
        });

        SpotterWindow {
            socket: Arc::new(socket),
            live: None,
            down: None,
            form_key: None,
            fields: Vec::new(),
            _form_subscriptions: Vec::new(),
            durations: None,
            start: None,
            carry: None,
            busy: false,
            error: None,
            page: Page::Now,
            sidebar_open: false,
            reports: Reports::new(),
            note_input,
            progress: None,
            _tasks: vec![listen, tick],
            _subscriptions: vec![on_enter],
            _theme_watch: theme_watch,
        }
    }

    fn on_link(&mut self, event: Followed, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Followed::Snapshot(live) => {
                self.down = None;
                self.sync_form(&live.snapshot, window, cx);
                let snapshot = &live.snapshot;
                let progress = Some((
                    snapshot.session.as_ref().map(|s| s.id.clone()),
                    snapshot.phase,
                    snapshot.session.as_ref().map_or(0, |s| s.cycle),
                ));
                if snapshot.phase == Phase::Idle && self.start.is_none() {
                    self.load_start_defaults(window, cx);
                }
                self.live = Some(live);
                if progress != self.progress {
                    self.progress = progress;
                    self.load_reports(cx);
                }
            }
            // The form stays, so a daemon restart doesn't lose what's been typed.
            Followed::Down(reason) => {
                self.down = Some(reason);
                self.live = None;
            }
        }
        cx.notify();
    }

    pub(crate) fn timer(&self) -> Option<&spotter_core::protocol::TimerView> {
        self.live.as_ref()?.timer()
    }

    /// Send requests off the UI thread. The subscription brings the new state back.
    pub(crate) fn send(&mut self, requests: Vec<Request>, cx: &mut Context<Self>) {
        if requests.is_empty() || self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        let socket = self.socket.clone();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { link::send(&socket, &requests) }).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                this.error = result.err();
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Send in the background, without marking the window busy or reporting failures: for
    /// sends the person didn't ask for (the target, as it's left), which must not block a
    /// button clicked at the same moment.
    pub(crate) fn send_quietly(&self, requests: Vec<Request>, cx: &mut Context<Self>) {
        let socket = self.socket.clone();
        cx.background_spawn(async move {
            let _ = link::send(&socket, &requests);
        })
        .detach();
    }

    /// (Re)load what the report pages show, in the background.
    pub(crate) fn load_reports(&mut self, cx: &mut Context<Self>) {
        let ranges = self.reports.ranges();
        let socket = self.socket.clone();
        let asked = ranges.clone();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { link::history(&socket, &asked) }).await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(lists) => this.reports.loaded(ranges, lists),
                    Err(e) => this.reports.error = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_start_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let socket = self.socket.clone();
        cx.spawn_in(window, async move |this, cx| {
            let Ok((settings, _)) = cx.background_spawn(async move { link::settings(&socket) }).await else { return };
            let _ = this.update_in(cx, |this, window, cx| {
                this.start = Some(Durations::new(settings.default_cycles, settings.work_secs, settings.break_secs, window, cx));
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn go(&mut self, page: Page, cx: &mut Context<Self>) {
        self.page = page;
        self.reports.close();
        self.sidebar_open = false;
        cx.notify();
    }

    fn park_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.note_input.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        self.note_input.update(cx, |input, cx| input.set_value("", window, cx));
        self.send(vec![Request::Note { text }], cx);
    }
}

impl Render for SpotterWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let compact = window.viewport_size().width < px(COMPACT);
        let (title, controls, body) = match self.reports.open.clone() {
            Some(session) => {
                let (title, controls) = self.session_bar(&session, cx);
                (title, controls, self.render_session(&session, cx).into_any_element())
            }
            None => match self.page {
                Page::Now => {
                    let (title, body) = self.render_now(cx);
                    (title, div().into_any_element(), body)
                }
                Page::Today => {
                    let (title, controls) = self.today_bar(cx);
                    (title, controls, self.render_today(cx).into_any_element())
                }
                Page::History => {
                    let (title, controls) = self.history_bar(cx);
                    (title, controls, self.render_history(cx).into_any_element())
                }
                Page::Inbox => ("Inbox".into(), div().into_any_element(), self.render_inbox_page(cx).into_any_element()),
            },
        };
        let main = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(self.render_header(title, controls, compact, cx))
            .child(
                div()
                    .id(SharedString::from(format!("page-{:?}", self.page)))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body)
                    .when_some(self.error.clone(), |this, error| {
                        this.child(widgets::page(560., cx).pt_0().child(Label::new(error).text_color(cx.theme().danger)))
                    }),
            );
        h_flex()
            .size_full()
            .bg(cx.theme().background)
            .when(!compact || self.sidebar_open, |this| this.child(self.render_sidebar(cx)))
            .child(main)
    }
}

impl SpotterWindow {
    fn render_header(&self, title: SharedString, controls: AnyElement, compact: bool, cx: &mut Context<Self>) -> Div {
        widgets::header_bar(cx)
            .when(compact, |bar| {
                bar.child(
                    widgets::tool_button("sidebar", IconName::Menu, "Menu", cx)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sidebar_open = !this.sidebar_open;
                            cx.notify();
                        })),
                )
            })
            .child(div().pl_1().font_semibold().whitespace_nowrap().text_ellipsis().overflow_hidden().child(title))
            .child(h_flex().flex_1().min_w_0().gap_2().items_center().child(controls))
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let muted = cx.theme().muted_foreground;
        let snapshot = self.live.as_ref().map(|l| &l.snapshot);
        let now_suffix = snapshot.and_then(|s| {
            let timer = self.live.as_ref()?.remaining_secs()?;
            (s.phase == Phase::Working || s.phase == Phase::Break).then(|| crate::now::clock(timer))
        });
        let today = self.reports.today_totals();
        let notes = snapshot.map_or(0, |s| s.notes.len());
        let item = |page: Page, label: &'static str, icon: IconName, suffix: Option<String>, cx: &mut Context<Self>| {
            SidebarMenuItem::new(label)
                .icon(icon)
                .active(self.page == page && self.reports.open.is_none())
                .on_click(cx.listener(move |this, _, _, cx| this.go(page, cx)))
                .when_some(suffix, |item, suffix| {
                    item.suffix(move |_, cx| {
                        let _ = cx;
                        div().text_xs().opacity(0.7).child(suffix.clone())
                    })
                })
        };
        let menu = SidebarMenu::new()
            .child(item(Page::Now, "Now", IconName::Play, now_suffix, cx))
            .child(item(Page::Today, "Today", IconName::Sun, (today.cycles > 0).then(|| today.cycles.to_string()), cx))
            .child(item(Page::History, "History", IconName::Calendar, None, cx))
            .child(item(Page::Inbox, "Inbox", IconName::Inbox, (notes > 0).then(|| notes.to_string()), cx));

        let week = self.reports.week_totals();
        let connected = self.live.is_some();
        let footer = v_flex()
            .w_full()
            .gap_1()
            .pb_1()
            .when(week.cycles > 0, |this| {
                this.child(widgets::section_label("Last 7 days", cx))
                    .child(div().text_sm().child(format!("{} focused", report::duration(week.worked_secs))))
                    .when_some(week.hit_rate(), |this, rate| {
                        this.child(div().text_sm().child(format!("{:.0}% of targets hit", rate * 100.0)))
                    })
            })
            .child(
                h_flex()
                    .gap_1p5()
                    .pt_2()
                    .items_center()
                    .child(div().size(px(7.)).rounded_full().bg(if connected { cx.theme().success } else { cx.theme().danger }))
                    .child(div().text_xs().text_color(muted).child(if connected { "spotterd" } else { "spotterd offline" })),
            );
        Sidebar::new("nav")
            .w(px(210.))
            .collapsible(false)
            .header(div().px_2().py_1().font_semibold().child("Spotter"))
            .child(menu)
            // On macOS these live in the menu bar (Spotter → Settings…, ⌘,).
            .when(cfg!(not(target_os = "macos")), |sidebar| sidebar.child(app_menu(cx)))
            .footer(footer)
    }
}

/// Preferences and Logs, labelled and with their shortcuts, under the pages. The sidebar
/// puts no gap between its menus, so this one keeps its own: a group apart from the pages.
fn app_menu(cx: &App) -> SidebarMenu {
    let muted = cx.theme().muted_foreground;
    let item = |label: &'static str, icon: IconName, keys: &'static str, open: fn(&mut Window, &mut App)| {
        SidebarMenuItem::new(label)
            .icon(icon)
            .on_click(move |_, window, cx| open(window, cx))
            .suffix(move |_, _| div().text_xs().text_color(muted).child(keys))
    };
    SidebarMenu::new()
        .pt_5()
        .child(item("Preferences", IconName::Settings, "Ctrl+,", |window, cx| {
            window.dispatch_action(Box::new(crate::OpenSettings), cx)
        }))
        .child(item("Logs", IconName::SquareTerminal, "Ctrl+Shift+L", |window, cx| {
            window.dispatch_action(Box::new(crate::OpenLogs), cx)
        }))
}
