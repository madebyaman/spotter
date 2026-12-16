//! The Now page: the current session. Idle, a start page (start form, targets to carry
//! over, the inbox). Working or on break, the cycle's target over a countdown. In prep,
//! review and debrief, that phase's questions as a form; at cycle prep the target
//! sharpener's note sits under the target.

use chrono::{Local, Timelike as _};
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::label::Label;
use gpui_kit::component::select::{SearchableVec, Select, SelectState};
use gpui_kit::component::{ActiveTheme as _, IndexPath, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use native_theme_gpui::widgets::ProgressBar;
use native_theme_gpui::{ActiveNativeTheme as _, geometry};
use spotter_client::{Live, Request, Snapshot};
use spotter_core::config::{QuestionKind, QuestionSet};
use spotter_core::judge::{JudgeView, Status};
use spotter_core::protocol::{Note, QuestionView, SessionView, TimerView};
use spotter_core::report;
use spotter_core::sharpen::TargetCheckView;
use spotter_core::state::{Phase, TimerKind};

use crate::app::{Page, SpotterWindow};
use crate::{inbox, widgets};

type Choices = SearchableVec<SharedString>;

/// The column width of the Now page's forms.
const COLUMN: f32 = 560.;

pub(crate) enum Field {
    Text(Entity<TextareaState>),
    Choice(Entity<SelectState<Choices>>),
}

pub(crate) struct FormField {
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

/// How many cycles and how long: on the start form and at session prep.
pub(crate) struct Durations {
    cycles: Entity<InputState>,
    work_min: Entity<InputState>,
    break_min: Entity<InputState>,
}

impl Durations {
    pub(crate) fn new(cycles: Option<u32>, work_secs: u64, break_secs: u64, window: &mut Window, cx: &mut App) -> Durations {
        let field = |value: String, placeholder: &'static str, window: &mut Window, cx: &mut App| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(value))
        };
        Durations {
            cycles: field(cycles.map(|n| n.to_string()).unwrap_or_default(), "Open-ended", window, cx),
            work_min: field(minutes(work_secs), "Minutes", window, cx),
            break_min: field(minutes(break_secs), "Minutes", window, cx),
        }
    }

    /// `(cycles, work secs, break secs)` as typed, or what's wrong with it.
    fn parse(&self, cx: &App) -> Result<(Option<u32>, u64, u64), String> {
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
        Ok((cycles, mins(&self.work_min, "Work")?, mins(&self.break_min, "Break")?))
    }

    /// The requests that apply what's typed to `session`.
    fn requests(&self, session: &SessionView, cx: &App) -> Result<Vec<Request>, String> {
        let (cycles, work, break_) = self.parse(cx)?;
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

    fn render(&self, cx: &App) -> Div {
        let field = |label: &'static str, state: &Entity<InputState>| {
            v_flex().flex_1().min_w_0().gap_1p5().child(Label::new(label).text_sm()).child(widgets::input(state, cx))
        };
        h_flex()
            .gap_3()
            .child(field("Cycles", &self.cycles))
            .child(field("Work (min)", &self.work_min))
            .child(field("Break (min)", &self.break_min))
    }
}

/// Whole minutes for the fields (durations set elsewhere may have seconds; round).
fn minutes(secs: u64) -> String {
    ((secs + 30) / 60).max(1).to_string()
}

/// Which form is on screen: rebuilt when this changes, kept (with any unsent edits) when it
/// doesn't.
#[derive(PartialEq, Eq, Clone)]
pub(crate) struct FormKey {
    session: String,
    cycle: u32,
    set: QuestionSet,
}

impl SpotterWindow {
    pub(crate) fn sync_form(&mut self, snapshot: &Snapshot, window: &mut Window, cx: &mut Context<Self>) {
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
        self.durations = (snapshot.phase == Phase::SessionPrep)
            .then(|| Durations::new(session.planned_cycles, session.work_secs, session.break_secs, window, cx));
        self.form_key = key;
        self.fields = session.questions.iter().map(|q| FormField::new(q.clone(), window, cx)).collect();
        self._form_subscriptions.clear();
        if snapshot.phase == Phase::CyclePrep
            && let Some(Field::Text(target)) = self.fields.first().map(|f| &f.field)
        {
            // A target picked from "carry over" goes into an empty target.
            if let Some(carried) = self.carry.take()
                && target.read(cx).value().trim().is_empty()
            {
                target.update(cx, |state, cx| state.set_value(carried, window, cx));
            }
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
        self.durations = None;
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
        if let (Some(durations), Some(session)) =
            (&self.durations, self.live.as_ref().and_then(|l| l.snapshot.session.as_ref()))
        {
            match durations.requests(session, cx) {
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

    fn start_session(&mut self, cx: &mut Context<Self>) {
        let Some(start) = &self.start else {
            return self.send(vec![Request::Start { cycles: None }], cx);
        };
        match start.parse(cx) {
            Ok((cycles, work, break_)) => self.send(
                vec![
                    Request::Start { cycles },
                    Request::SetDurations { work_secs: Some(work), break_secs: Some(break_) },
                ],
                cx,
            ),
            Err(message) => {
                self.error = Some(message);
                cx.notify();
            }
        }
    }

    /// The page's title and body.
    pub(crate) fn render_now(&self, cx: &mut Context<Self>) -> (SharedString, AnyElement) {
        let muted = cx.theme().muted_foreground;
        match (&self.live, &self.down) {
            (Some(live), _) => match &live.snapshot.session {
                None => ("Now".into(), self.render_idle(live, cx).into_any_element()),
                Some(session) => {
                    (headline(live.snapshot.phase, session).into(), self.render_session_now(live, session, cx).into_any_element())
                }
            },
            (None, Some(reason)) => (
                "Now".into(),
                widgets::page(COLUMN, cx)
                    .child(Label::new("Not connected to spotterd").text_lg().font_semibold())
                    .child(Label::new(reason.clone()).text_color(muted))
                    .child(Label::new("Retrying…").text_color(muted))
                    .into_any_element(),
            ),
            (None, None) => ("Now".into(), widgets::page(COLUMN, cx).child(Label::new("Connecting…")).into_any_element()),
        }
    }

    fn render_idle(&self, live: &Live, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let now = Local::now();
        let greeting = match now.hour() {
            5..12 => "Good morning",
            12..18 => "Good afternoon",
            _ => "Good evening",
        };
        let today = self.reports.today_totals();
        let mut sub = now.format("%A, %-d %B").to_string();
        if today.cycles > 0 {
            sub.push_str(&format!(" · {} done today, {} focused", cycles(today.cycles), report::duration(today.worked_secs)));
        }

        // When the session would end, if started now.
        let ends = self.start.as_ref().and_then(|s| s.parse(cx).ok()).and_then(|(cycles, work, break_)| {
            let n = cycles? as u64;
            let secs = n * work + n.saturating_sub(1) * break_;
            Some(format!("Ends around {} if you start now", (now + chrono::Duration::seconds(secs as i64)).format("%H:%M")))
        });
        let start_card = widgets::card(cx)
            .p_4()
            .gap_4()
            .child(Label::new("Start a session").font_semibold())
            .when_some(self.start.as_ref(), |card, start| card.child(start.render(cx)))
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(div().flex_1().text_sm().text_color(muted).children(ends))
                    .child(self.button("start", "Start session", true, cx, |this, cx| this.start_session(cx))),
            );

        let carry = report::carry_over(&self.reports.recent);
        let mut page = widgets::page(COLUMN, cx)
            .child(
                v_flex()
                    .gap_0p5()
                    .child(div().text_2xl().font_semibold().child(greeting))
                    .child(Label::new(sub).text_color(muted)),
            )
            .child(start_card);

        if !carry.is_empty() {
            let mut card = widgets::card(cx);
            for (ix, c) in carry.iter().enumerate() {
                let target = c.target.clone().unwrap_or_default();
                let picked = self.carry.as_deref() == Some(target.as_str());
                let label = c.outcome_label.clone().unwrap_or_else(|| "missed".into());
                card = card.child(
                    h_flex()
                        .id(("carry", ix))
                        .gap_3()
                        .px_3()
                        .py_2()
                        .items_center()
                        .when(ix > 0, |row| row.border_t_1().border_color(cx.theme().border))
                        .cursor_pointer()
                        .hover(|row| row.bg(cx.theme().list_hover))
                        .child(widgets::chip(label, widgets::outcome_color(c.outcome, cx)))
                        .child(div().flex_1().min_w_0().text_ellipsis().overflow_hidden().whitespace_nowrap().child(target.clone()))
                        .child(
                            div()
                                .text_sm()
                                .text_color(if picked { cx.theme().primary } else { muted })
                                .child(if picked { "Picked for the next cycle" } else { "Pick" }),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.carry = if picked { None } else { Some(target.clone()) };
                            cx.notify();
                        })),
                );
            }
            page = page.child(v_flex().gap_2().child(widgets::section_label("Carry over from last session", cx)).child(card));
        }

        let notes = &live.snapshot.notes;
        if !notes.is_empty() {
            page = page.child(self.render_inbox(notes, cx));
        }
        page
    }

    fn render_session_now(&self, live: &Live, session: &SessionView, cx: &mut Context<Self>) -> Div {
        let snapshot = &live.snapshot;
        let muted = cx.theme().muted_foreground;
        let current = matches!(snapshot.phase, Phase::CyclePrep | Phase::Working | Phase::CycleReview).then_some(session.cycle);
        let pips = (session.cycle > 0).then(|| widgets::pips(&session.outcomes, session.planned_cycles, current, cx));

        let mut page = widgets::page(COLUMN, cx);
        if session.ending && snapshot.phase == Phase::CycleReview {
            page = page.child(Label::new("Ending: the debrief comes after this review.").text_color(muted));
        }

        if let Some(timer) = &session.timer {
            // The countdown, centred, with the target under it.
            let target = session.target.clone().filter(|_| timer.kind == TimerKind::Work);
            page = page.child(
                v_flex()
                    .items_center()
                    .gap_4()
                    .pt_4()
                    .children(pips)
                    .child(self.render_timer(live, timer, cx))
                    .when_some(target, |this, target| {
                        this.child(
                            v_flex()
                                .items_center()
                                .gap_1()
                                .max_w(px(420.))
                                .child(widgets::section_label("Target", cx))
                                .child(div().text_lg().font_semibold().text_center().child(target)),
                        )
                    }),
            );
        } else if let Some(pips) = pips {
            page = page.child(pips);
        }

        if let Some(judge) = &snapshot.judge {
            page = page.child(render_judge(judge, snapshot.now, cx));
        }

        // At review, what the cycle was for.
        if snapshot.phase == Phase::CycleReview
            && let Some(target) = &session.target
        {
            page = page.child(
                widgets::card(cx)
                    .px_3()
                    .py_2p5()
                    .gap_0p5()
                    .child(widgets::section_label("This cycle's target", cx))
                    .child(Label::new(target.clone())),
            );
        }

        if let Some(durations) = &self.durations {
            page = page.child(durations.render(cx));
        }

        if !self.fields.is_empty() {
            let mut form = v_flex().gap_4();
            for (ix, f) in self.fields.iter().enumerate() {
                let check = snapshot.target_check.as_deref().filter(|_| ix == 0);
                form = form.child(
                    v_flex()
                        .gap_1p5()
                        .child(Label::new(f.question.prompt.clone()).when(ix == 0, |l| l.font_semibold()))
                        .child(self.render_field(ix, f, cx))
                        .when_some(check, |this, check| this.child(self.render_target_check(check, cx))),
                );
            }
            page = page.child(form);
        }

        if matches!(snapshot.phase, Phase::Break | Phase::SessionDebrief) && !snapshot.notes.is_empty() {
            page = page.child(self.render_inbox(&snapshot.notes, cx));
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
                    .justify_center()
                    .gap_2()
                    .child(self.button("next", &next, true, cx, |this, cx| this.send(vec![Request::Next], cx)))
                    .child(self.button(id, label, false, cx, move |this, cx| this.send(vec![request.clone()], cx)))
                    .when(snapshot.phase == Phase::Working, |row| {
                        row.child(self.button("park", "Park a thought", false, cx, |this, cx| this.go(Page::Inbox, cx)))
                    })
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
        page.child(actions).when_some(end_label(snapshot.phase, session), |page, label| {
            // Ending early, kept apart from the buttons that move on.
            page.child(
                h_flex()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(div().flex_1())
                    .child(self.button("end", label, false, cx, |this, cx| this.send(vec![Request::End], cx))),
            )
        })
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

    /// The parked thoughts under a heading, with "Clear all".
    pub(crate) fn render_inbox(&self, notes: &[Note], cx: &mut Context<Self>) -> Div {
        let title = match notes.len() {
            1 => "Inbox · 1 parked".to_string(),
            n => format!("Inbox · {n} parked"),
        };
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(widgets::section_label(title, cx))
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

    fn render_timer(&self, live: &Live, timer: &TimerView, cx: &App) -> Div {
        let remaining = live.remaining_secs().unwrap_or(timer.remaining_secs);
        let what = match timer.kind {
            TimerKind::Work => "work",
            TimerKind::Break => "break",
        };
        let planned = timer.planned_secs.max(1) as f32;
        let caption = match (timer.paused, remaining >= 0) {
            (true, _) => "paused".to_string(),
            (false, true) => format!("of {} min {what}", (timer.planned_secs + 30) / 60),
            (false, false) => format!("over {what} time: carry on, then Next when you're done"),
        };
        v_flex()
            .items_center()
            .w_full()
            .max_w(px(320.))
            .gap_1()
            .child(
                div()
                    .text_size(rems(3.5))
                    .line_height(rems(4.))
                    .font_semibold()
                    .child(clock(remaining))
                    .when(remaining < 0, |l| l.text_color(cx.theme().warning)),
            )
            .child(Label::new(caption).text_color(cx.theme().muted_foreground))
            .child(
                div()
                    .w_full()
                    .pt_2()
                    .child(ProgressBar::new("timer").value((1. - remaining.max(0) as f32 / planned) * 100.)),
            )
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
    pub(crate) fn button(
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
fn render_judge(judge: &JudgeView, now: chrono::DateTime<chrono::Utc>, cx: &App) -> Div {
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
        Phase::SessionDebrief => format!("Session debrief · {}", cycles(s.completed_cycles)),
        _ => format!("{} · cycle {}{of}", capitalize(phase.label()), s.cycle),
    }
}

/// "1 cycle" / "3 cycles".
pub(crate) fn cycles(n: u32) -> String {
    format!("{n} cycle{}", if n == 1 { "" } else { "s" })
}

/// A countdown: "25:00", "1:02:03", "+3:10" in overtime.
pub(crate) fn clock(remaining: i64) -> String {
    let secs = remaining.abs();
    let (h, m, s) = (secs / 3600, secs % 3600 / 60, secs % 60);
    let t = if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m:02}:{s:02}") };
    if remaining < 0 { format!("+{t}") } else { t }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}
