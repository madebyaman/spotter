//! The one Spotter window: the current phase, a countdown while working or on break, and
//! the phase's questions as a form. At cycle prep, the target sharpener's note sits under
//! the target; on breaks (and when idle or debriefing), the distraction inbox.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use gpui_kit::component::accordion::Accordion;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::label::Label;
use gpui_kit::component::select::{SearchableVec, Select, SelectState};
use gpui_kit::component::{ActiveTheme as _, IndexPath, StyledExt as _, h_flex, v_flex};
use spotter_core::sharpen::TargetCheckView;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use native_theme_gpui::{ActiveNativeTheme as _, geometry};
use spotter_client::{Followed, Live, Request, Snapshot};
use spotter_core::config::{QuestionKind, QuestionSet};
use spotter_core::judge::{JudgeView, Status};
use spotter_core::protocol::{QuestionView, SessionView, TimerView};
use spotter_core::state::{Phase, TimerKind};

use crate::{inbox, link, settings, widgets};

type Choices = SearchableVec<SharedString>;

enum Field {
    Text(Entity<TextareaState>),
    Choice(Entity<SelectState<Choices>>),
}

struct FormField {
    question: QuestionView,
    field: Field,
}

impl FormField {
    fn new(question: QuestionView, window: &mut Window, cx: &mut App) -> FormField {
        let answer = question.answer.clone().unwrap_or_default();
        let field = match question.kind {
            QuestionKind::Choice => {
                let options: Vec<SharedString> = question.options.iter().cloned().map(Into::into).collect();
                let selected = options.iter().position(|o| o.as_ref() == answer).map(IndexPath::new);
                Field::Choice(cx.new(|cx| SelectState::new(SearchableVec::new(options), selected, window, cx)))
            }
            // Starts one line tall and grows as it's typed.
            QuestionKind::Text => {
                Field::Text(cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 8).default_value(answer)))
            }
        };
        FormField { question, field }
    }

    fn value(&self, cx: &App) -> String {
        match &self.field {
            Field::Text(state) => state.read(cx).value().trim().to_string(),
            Field::Choice(state) => state.read(cx).selected_value().map(|v| v.to_string()).unwrap_or_default(),
        }
    }

    /// The request to send for this field, if it has an answer the daemon doesn't have yet.
    fn request(&self, cx: &App) -> Option<Request> {
        let value = self.value(cx);
        let unchanged = self.question.answer.as_deref().map(str::trim) == Some(value.as_str());
        (!value.is_empty() && !unchanged)
            .then(|| Request::Answer { question_id: self.question.id.clone(), value })
    }
}

/// Session prep's settings: how many cycles, and (under "Advanced settings") how long.
struct Settings {
    cycles: Entity<InputState>,
    work_min: Entity<InputState>,
    break_min: Entity<InputState>,
    advanced_open: bool,
}

impl Settings {
    fn new(session: &SessionView, window: &mut Window, cx: &mut App) -> Settings {
        let field = |value: String, placeholder: &'static str, window: &mut Window, cx: &mut App| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(value))
        };
        Settings {
            cycles: field(session.planned_cycles.map(|n| n.to_string()).unwrap_or_default(), "Open-ended", window, cx),
            work_min: field(minutes(session.work_secs), "Minutes", window, cx),
            break_min: field(minutes(session.break_secs), "Minutes", window, cx),
            advanced_open: false,
        }
    }

    /// The requests that apply what's typed, or a message saying what's wrong with it.
    fn requests(&self, session: &SessionView, cx: &App) -> Result<Vec<Request>, String> {
        let text = |state: &Entity<InputState>| state.read(cx).value().trim().to_string();
        let cycles = match text(&self.cycles).as_str() {
            "" => None,
            n => Some(n.parse::<u32>().ok().filter(|n| *n >= 1).ok_or_else(|| {
                "Cycles must be a whole number of at least 1, or empty for open-ended.".to_string()
            })?),
        };
        let mins = |state: &Entity<InputState>, what: &str| -> Result<u64, String> {
            text(state)
                .parse::<u64>()
                .ok()
                .filter(|m| *m >= 1)
                .map(|m| m * 60)
                .ok_or_else(|| format!("{what} length must be a whole number of minutes, at least 1."))
        };
        let work = mins(&self.work_min, "Work")?;
        let break_ = mins(&self.break_min, "Break")?;

        let mut requests = vec![];
        if cycles != session.planned_cycles {
            requests.push(Request::SetCycles { cycles });
        }
        if work != session.work_secs || break_ != session.break_secs {
            requests.push(Request::SetDurations {
                work_secs: (work != session.work_secs).then_some(work),
                break_secs: (break_ != session.break_secs).then_some(break_),
            });
        }
        Ok(requests)
    }
}

/// Whole minutes for the settings fields (durations set elsewhere may have seconds; round).
fn minutes(secs: u64) -> String {
    ((secs + 30) / 60).max(1).to_string()
}

/// Which form is on screen: rebuilt when this changes, kept (with any unsent edits) when it
/// doesn't.
#[derive(PartialEq, Eq, Clone)]
struct FormKey {
    session: String,
    cycle: u32,
    set: QuestionSet,
}

pub struct SpotterWindow {
    socket: Arc<PathBuf>,
    live: Option<Live>,
    down: Option<String>,
    form_key: Option<FormKey>,
    fields: Vec<FormField>,
    /// Sends the cycle target as soon as it's left, so the sharpener can check it.
    _form_subscriptions: Vec<Subscription>,
    /// Only during session prep.
    settings: Option<Settings>,
    busy: bool,
    error: Option<String>,
    _tasks: Vec<Task<()>>,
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

        SpotterWindow {
            socket: Arc::new(socket),
            live: None,
            down: None,
            form_key: None,
            fields: Vec::new(),
            _form_subscriptions: Vec::new(),
            settings: None,
            busy: false,
            error: None,
            _tasks: vec![listen, tick],
            _theme_watch: theme_watch,
        }
    }

    fn on_link(&mut self, event: Followed, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Followed::Snapshot(live) => {
                self.down = None;
                self.sync_form(&live.snapshot, window, cx);
                self.live = Some(live);
            }
            // The form stays, so a daemon restart doesn't lose what's been typed.
            Followed::Down(reason) => {
                self.down = Some(reason);
                self.live = None;
            }
        }
        cx.notify();
    }

    fn sync_form(&mut self, snapshot: &Snapshot, window: &mut Window, cx: &mut Context<Self>) {
        let key = snapshot.session.as_ref().and_then(|s| {
            Some(FormKey { session: s.id.clone(), cycle: s.cycle, set: s.question_set? })
        });
        let Some(session) = snapshot.session.as_ref().filter(|_| key.is_some()) else {
            return self.sync_form_empty();
        };
        if key == self.form_key {
            // Same form: keep what's typed, but track the daemon's answers so "unchanged" is
            // judged against what it has now (e.g. after `spot answer` in a terminal).
            for field in &mut self.fields {
                if let Some(q) = session.questions.iter().find(|q| q.id == field.question.id) {
                    field.question = q.clone();
                }
            }
            return;
        }
        self.settings = (snapshot.phase == Phase::SessionPrep).then(|| Settings::new(session, window, cx));
        self.form_key = key;
        self.fields = session.questions.iter().map(|q| FormField::new(q.clone(), window, cx)).collect();
        self._form_subscriptions.clear();
        if snapshot.phase == Phase::CyclePrep
            && let Some(Field::Text(target)) = self.fields.first().map(|f| &f.field)
        {
            let sub = cx.subscribe_in(target, window, |this: &mut Self, _, event: &InputEvent, _, cx| {
                if let InputEvent::Blur = event
                    && let Some(request) = this.fields.first().and_then(|f| f.request(cx))
                {
                    this.send_quietly(vec![request], cx);
                }
            });
            self._form_subscriptions.push(sub);
        }
        self.error = None;
    }

    fn sync_form_empty(&mut self) {
        self.form_key = None;
        self.fields.clear();
        self._form_subscriptions.clear();
        self.settings = None;
    }

    fn timer(&self) -> Option<&TimerView> {
        self.live.as_ref()?.timer()
    }

    /// Send requests off the UI thread. The subscription brings the new state back.
    fn send(&mut self, requests: Vec<Request>, cx: &mut Context<Self>) {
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
    fn send_quietly(&self, requests: Vec<Request>, cx: &mut Context<Self>) {
        let socket = self.socket.clone();
        cx.background_spawn(async move {
            let _ = link::send(&socket, &requests);
        })
        .detach();
    }

    /// Put the sharpener's suggestion in the target field and send it.
    fn use_suggestion(&mut self, suggestion: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(FormField { question, field: Field::Text(state) }) = self.fields.first() else { return };
        state.update(cx, |state, cx| state.set_value(suggestion.clone(), window, cx));
        let request = Request::Answer { question_id: question.id.clone(), value: suggestion };
        self.send(vec![request], cx);
    }

    fn submit(&mut self, then_next: bool, cx: &mut Context<Self>) {
        let mut requests = vec![];
        if let (Some(settings), Some(session)) =
            (&self.settings, self.live.as_ref().and_then(|l| l.snapshot.session.as_ref()))
        {
            match settings.requests(session, cx) {
                Ok(r) => requests.extend(r),
                Err(message) => {
                    self.error = Some(message);
                    cx.notify();
                    return;
                }
            }
        }
        requests.extend(self.fields.iter().filter_map(|f| f.request(cx)));
        if then_next {
            requests.push(Request::Next);
        }
        self.send(requests, cx);
    }
}

impl Render for SpotterWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match (&self.live, &self.down) {
            (Some(live), _) => self.render_snapshot(live, cx).into_any_element(),
            (None, Some(reason)) => v_flex()
                .gap_2()
                .child(Label::new("Not connected to spotterd").text_lg().font_semibold())
                .child(Label::new(reason.clone()).text_color(cx.theme().muted_foreground))
                .child(Label::new("Retrying…").text_color(cx.theme().muted_foreground))
                .into_any_element(),
            (None, None) => Label::new("Connecting…").into_any_element(),
        };
        v_flex()
            .id("spotter")
            .size_full()
            .p_5()
            .gap_4()
            .overflow_y_scroll()
            .when(cfg!(not(target_os = "macos")), |this| this.child(self.render_toolbar(cx)))
            .child(body)
            .when_some(self.error.clone(), |this, error| {
                this.child(Label::new(error).text_color(cx.theme().danger))
            })
    }
}

impl SpotterWindow {
    /// Linux only: on macOS, settings live in the menu bar (Spotter → Settings…, ⌘,).
    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        h_flex()
            .justify_end()
            .gap_2()
            .child(
                widgets::button("logs", crate::logs::TITLE, false, false, cx)
                    .tooltip("Ctrl+Shift+L")
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(crate::OpenLogs), cx)),
            )
            .child(
                widgets::button("preferences", settings::TITLE, false, false, cx)
                    .tooltip("Ctrl+,")
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(crate::OpenSettings), cx)),
            )
    }

    fn render_snapshot(&self, live: &Live, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let snapshot = &live.snapshot;
        let Some(session) = &snapshot.session else {
            return v_flex()
                .gap_3()
                .child(Label::new("Idle").text_xl().font_semibold())
                .child(Label::new("No session is running.").text_color(cx.theme().muted_foreground))
                .child(h_flex().child(self.button("start", "Start session", true, cx, |this, cx| {
                    this.send(vec![Request::Start { cycles: None }], cx)
                })))
                .when(!snapshot.notes.is_empty(), |this| this.child(self.render_inbox(&snapshot.notes, cx)));
        };

        let mut page = v_flex().gap_4().child(
            v_flex()
                .gap_1()
                .child(Label::new(headline(snapshot.phase, session)).text_xl().font_semibold())
                .when(session.ending && snapshot.phase == Phase::CycleReview, |this| {
                    this.child(
                        Label::new("Ending: the debrief comes after this review.")
                            .text_color(cx.theme().muted_foreground),
                    )
                }),
        );

        if let Some(timer) = &session.timer {
            page = page.child(self.render_timer(live, timer, cx));
        }

        if let Some(judge) = &snapshot.judge {
            page = page.child(render_judge(judge, snapshot.now, cx));
        }

        if let Some(settings) = &self.settings {
            page = page.child(self.render_cycles(settings, cx));
        }

        if !self.fields.is_empty() {
            let mut form = v_flex().gap_4();
            for (ix, f) in self.fields.iter().enumerate() {
                let check = snapshot.target_check.as_deref().filter(|_| ix == 0);
                form = form.child(
                    v_flex()
                        .gap_1p5()
                        .child(Label::new(f.question.prompt.clone()))
                        .child(self.render_field(ix, f, cx))
                        .when_some(check, |this, check| this.child(self.render_target_check(check, cx))),
                );
            }
            page = page.child(form);
        }

        if matches!(snapshot.phase, Phase::Break | Phase::SessionDebrief) && !snapshot.notes.is_empty() {
            page = page.child(self.render_inbox(&snapshot.notes, cx));
        }

        if let Some(settings) = &self.settings {
            page = page.child(self.render_advanced(settings, cx));
        }

        let next = match session.next_phase {
            Phase::Idle => "Finish session".to_string(),
            phase => format!("Next: {}", capitalize(phase.label())),
        };
        let actions = match snapshot.phase {
            Phase::Working | Phase::Break => {
                let paused = session.timer.as_ref().is_some_and(|t| t.paused);
                let (id, label, request) =
                    if paused { ("resume", "Resume", Request::Resume) } else { ("pause", "Pause", Request::Pause) };
                h_flex()
                    .gap_2()
                    .child(self.button("next", &next, true, cx, |this, cx| this.send(vec![Request::Next], cx)))
                    .child(self.button(id, label, false, cx, move |this, cx| this.send(vec![request.clone()], cx)))
            }
            _ => h_flex()
                .gap_2()
                .child(self.button("submit-next", &format!("Submit · {next}"), true, cx, |this, cx| {
                    this.submit(true, cx)
                }))
                .when(!self.fields.is_empty(), |this| {
                    this.child(self.button("submit", "Submit", false, cx, |this, cx| this.submit(false, cx)))
                }),
        };
        // Ending early, kept apart from the buttons that move on.
        let actions = actions.when_some(end_label(snapshot.phase, session), |row, label| {
            row.child(div().flex_1())
                .child(self.button("end", label, false, cx, |this, cx| this.send(vec![Request::End], cx)))
        });
        page.child(actions)
    }

    /// The sharpener's note on the target: checking, fine, or vague with a suggestion.
    fn render_target_check(&self, check: &TargetCheckView, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        // Edited since the check: the note is about an older target.
        let typed = self.fields.first().map(|f| f.value(cx)).unwrap_or_default();
        if typed != check.target {
            return div().into_any_element();
        }
        if check.checking {
            return Label::new("Checking the target…").text_sm().text_color(muted).into_any_element();
        }
        if let Some(error) = &check.error {
            return Label::new(format!("Target check: {error}")).text_sm().text_color(cx.theme().warning).into_any_element();
        }
        let Some(v) = &check.verdict else { return div().into_any_element() };
        if v.concrete {
            return Label::new("Clear done-condition.").text_sm().text_color(cx.theme().success).into_any_element();
        }
        let suggestion = v.suggestion.clone();
        widgets::card(cx)
            .px_3()
            .py_2p5()
            .gap_1p5()
            .child(Label::new("Vague target").font_semibold().text_color(cx.theme().warning))
            .when(!v.message.is_empty(), |this| this.child(Label::new(v.message.clone())))
            .when(!suggestion.is_empty(), |this| {
                this.child(Label::new(format!("Try: {suggestion}")).text_color(muted)).child(
                    h_flex().child(
                        widgets::button("use-suggestion", "Use suggestion", false, self.busy, cx).on_click(
                            cx.listener(move |this, _, window, cx| this.use_suggestion(suggestion.clone(), window, cx)),
                        ),
                    ),
                )
            })
            .into_any_element()
    }

    fn render_inbox(&self, notes: &[spotter_core::protocol::Note], cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let title = match notes.len() {
            1 => "1 parked thought".to_string(),
            n => format!("{n} parked thoughts"),
        };
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(Label::new(title).font_semibold())
                    .child(div().flex_1())
                    .when(notes.len() > 1, |row| {
                        row.child(self.button("clear-all", "Clear all", false, cx, |this, cx| {
                            this.send(vec![Request::ClearNotes { id: None }], cx)
                        }))
                    }),
            )
            .child(inbox::list(notes, cx, |this: &mut Self, id, cx| {
                this.send(vec![Request::ClearNotes { id: Some(id) }], cx)
            }))
    }

    /// A labelled one-line field, sized like the platform's.
    fn labelled_input(label: &'static str, state: &Entity<InputState>, cx: &App) -> Div {
        v_flex().gap_1p5().child(Label::new(label)).child(widgets::input(state, cx))
    }

    fn render_cycles(&self, settings: &Settings, cx: &App) -> impl IntoElement + use<> {
        Self::labelled_input("How many cycles?", &settings.cycles, cx)
    }

    /// Work and break lengths, folded away at the end of the form.
    fn render_advanced(&self, settings: &Settings, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let open = settings.advanced_open;
        let (work, break_) = (
            Self::labelled_input("Work (minutes)", &settings.work_min, cx).flex_1(),
            Self::labelled_input("Break (minutes)", &settings.break_min, cx).flex_1(),
        );
        Accordion::new("advanced")
            .bordered(false)
            .item(|item| {
                item.title(Label::new("Advanced settings"))
                    .open(open)
                    .child(h_flex().gap_3().py_2().child(work).child(break_))
            })
            .on_toggle_click(cx.listener(|this, open: &[usize], _, cx| {
                if let Some(settings) = &mut this.settings {
                    settings.advanced_open = !open.is_empty();
                    cx.notify();
                }
            }))
    }

    fn render_timer(&self, live: &Live, timer: &TimerView, cx: &App) -> impl IntoElement + use<> {
        let remaining = live.remaining_secs().unwrap_or(timer.remaining_secs);
        let what = match timer.kind {
            TimerKind::Work => "work",
            TimerKind::Break => "break",
        };
        let caption = match (timer.paused, remaining >= 0) {
            (true, _) => "paused".to_string(),
            (false, true) => format!("{what} left"),
            (false, false) => format!("over {what} time: carry on, then Next when you're done"),
        };
        let clock = if remaining >= 0 { hms(remaining) } else { format!("+{}", hms(-remaining)) };
        v_flex()
            .child(
                div()
                    .text_size(rems(3.))
                    .line_height(rems(3.5))
                    .font_semibold()
                    .child(clock)
                    .when(remaining < 0, |l| l.text_color(cx.theme().warning)),
            )
            .child(Label::new(caption).text_color(cx.theme().muted_foreground))
    }

    fn render_field(&self, ix: usize, f: &FormField, cx: &App) -> AnyElement {
        let native = cx.native_theme().and_then(|t| t.resolved(cx));
        match &f.field {
            Field::Text(state) => Textarea::new(state)
                .when_some(native.and_then(|r| geometry::text_area(r).ok()), |t, s| t.refine_style(&s))
                .into_any_element(),
            Field::Choice(state) => Select::new(state)
                .id(("field", ix))
                .placeholder("Choose…")
                .when_some(native.and_then(|r| geometry::select(r).ok()), |s, r| s.refine_style(&r))
                .into_any_element(),
        }
    }

    /// A button sized and lettered like the platform's (where the theme says how).
    fn button(
        &self,
        id: &'static str,
        label: &str,
        primary: bool,
        cx: &Context<Self>,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> Button {
        widgets::button(id, label, primary, self.busy, cx)
            .on_click(cx.listener(move |this, _, _, cx| on_click(this, cx)))
    }
}

/// The judge's latest word on this cycle, in the platform's grouped box.
fn render_judge(judge: &JudgeView, now: chrono::DateTime<chrono::Utc>, cx: &App) -> impl IntoElement + use<> {
    let muted = cx.theme().muted_foreground;
    let mut card = widgets::card(cx).px_3().py_2p5().gap_1();
    match &judge.verdict {
        Some(v) => {
            let color = match v.status {
                Status::OnTrack => cx.theme().success,
                Status::Stuck => cx.theme().warning,
                Status::Distracted => cx.theme().danger,
            };
            let mins = (now - v.at).num_minutes();
            let ago = if mins < 1 { "just now".to_string() } else { format!("{mins} min ago") };
            card = card
                .child(
                    h_flex()
                        .gap_2()
                        .child(Label::new(v.status.label()).font_semibold().text_color(color))
                        .child(Label::new(ago).text_sm().text_color(muted)),
                )
                .child(Label::new(v.message.clone()));
        }
        None if judge.checking => card = card.child(Label::new("Checking in…").text_color(muted)),
        None if judge.error.is_none() => {
            card = card.child(Label::new("The AI judge will check in during this cycle.").text_color(muted))
        }
        None => {}
    }
    if let Some(error) = &judge.error {
        card = card.child(Label::new(format!("AI judge: {error}")).text_sm().text_color(cx.theme().warning));
    }
    card
}

/// What the end button does here, as its label (`None` where it isn't offered). Follows the
/// state machine's rules for `end`.
fn end_label(phase: Phase, s: &SessionView) -> Option<&'static str> {
    Some(match phase {
        Phase::Idle | Phase::SessionDebrief => return None,
        // Nothing done yet: no debrief, the session is dropped.
        Phase::SessionPrep => "Abandon session",
        Phase::CyclePrep if s.completed_cycles == 0 => "Abandon session",
        Phase::CycleReview if s.ending => "Skip to debrief",
        Phase::CycleReview => "End after this review",
        Phase::Working => "End session (review first)",
        Phase::CyclePrep | Phase::Break => "End session",
    })
}

fn headline(phase: Phase, s: &SessionView) -> String {
    let of = s.planned_cycles.map(|p| format!(" of {p}")).unwrap_or_default();
    match phase {
        Phase::SessionPrep => "Session prep".to_string(),
        Phase::SessionDebrief => {
            let n = s.completed_cycles;
            format!("Session debrief ({n} cycle{})", if n == 1 { "" } else { "s" })
        }
        _ => format!("{} · cycle {}{of}", capitalize(phase.label()), s.cycle),
    }
}

fn hms(secs: i64) -> String {
    let (h, m, s) = (secs / 3600, secs % 3600 / 60, secs % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m:02}:{s:02}") }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}
