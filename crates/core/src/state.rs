//! The work-cycle state machine.
//!
//! ```text
//! Idle ─start─▶ SessionPrep ─next─▶ CyclePrep ─next─▶ Working ─next─▶ CycleReview
//!                                       ▲                                 │ next
//!                                       │ next                            ▼
//!                                     Break ◀──── (more cycles) ──────────┤
//!                                       │                                 │ (planned cycles done,
//!                                       │ next (planned cycles done,      │  or `end` was requested)
//!                                       │       or `end`)                 ▼
//!                                       └──────────────────────────▶ SessionDebrief ─next─▶ Idle
//! ```
//!
//! Rules:
//! - **Nothing moves on its own.** When the work or break timer runs out, [`tick`] emits a
//!   [`EventKind::TimeUp`] (once) and the phase keeps running in overtime until `next`.
//! - Only Working and Break are timed. Prep, review and debrief are untimed, so the break
//!   timer starts only after the review is done.
//! - `end` is allowed anywhere in a session. Ending while working still goes through that
//!   cycle's review, then the debrief. Ending during session prep, or in cycle prep before any
//!   cycle was completed, abandons the session (there is nothing to debrief).
//! - Answers can be given (and revised) any time during the phase that asks them; `next`
//!   never requires them, so a client may enforce whatever it likes.
//! - The planned cycles and the work/break durations can be changed any time in a session
//!   (normally during session prep). A new duration applies from the next timer started; a
//!   running timer keeps its length.

use std::collections::BTreeMap;
use std::fmt;

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

use crate::config::{Config, QuestionKind, QuestionSet};

pub type Timestamp = DateTime<Utc>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Idle,
    SessionPrep,
    CyclePrep,
    Working,
    CycleReview,
    Break,
    SessionDebrief,
}

impl Phase {
    /// The questions asked during this phase, if any.
    pub fn question_set(self) -> Option<QuestionSet> {
        match self {
            Phase::SessionPrep => Some(QuestionSet::SessionPrep),
            Phase::CyclePrep => Some(QuestionSet::CyclePrep),
            Phase::CycleReview => Some(QuestionSet::CycleReview),
            Phase::SessionDebrief => Some(QuestionSet::SessionDebrief),
            Phase::Idle | Phase::Working | Phase::Break => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Phase::Idle => "idle",
            Phase::SessionPrep => "session prep",
            Phase::CyclePrep => "cycle prep",
            Phase::Working => "working",
            Phase::CycleReview => "cycle review",
            Phase::Break => "break",
            Phase::SessionDebrief => "session debrief",
        }
    }
}

impl fmt::Display for Phase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimerKind {
    Work,
    Break,
}

/// A running (or paused) countdown. All arithmetic is wall-clock based, so a laptop that
/// sleeps mid-cycle comes back with the right remaining time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timer {
    pub kind: TimerKind,
    pub started_at: Timestamp,
    pub planned: TimeDelta,
    /// Total of completed pauses.
    pub paused: TimeDelta,
    /// Set while paused.
    pub paused_at: Option<Timestamp>,
    /// Whether the time-up event has already been emitted.
    pub time_up: bool,
}

impl Timer {
    fn new(kind: TimerKind, started_at: Timestamp, planned_secs: u64) -> Timer {
        Timer {
            kind,
            started_at,
            planned: TimeDelta::seconds(planned_secs as i64),
            paused: TimeDelta::zero(),
            paused_at: None,
            time_up: false,
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused_at.is_some()
    }

    pub fn paused_total(&self, now: Timestamp) -> TimeDelta {
        self.paused + self.paused_at.map_or(TimeDelta::zero(), |p| now - p)
    }

    /// Time actually spent running (excludes pauses; includes overtime).
    pub fn elapsed(&self, now: Timestamp) -> TimeDelta {
        now - self.started_at - self.paused_total(now)
    }

    /// Negative once in overtime.
    pub fn remaining(&self, now: Timestamp) -> TimeDelta {
        self.planned - self.elapsed(now)
    }

    /// When the timer will run out (moves forward while paused).
    pub fn ends_at(&self, now: Timestamp) -> Timestamp {
        self.started_at + self.planned + self.paused_total(now)
    }
}

/// Answers keyed by (question set, cycle, question id). Session-level sets use cycle 0.
pub type AnswerKey = (QuestionSet, u32, String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub id: String,
    pub started_at: Timestamp,
    /// Config captured when the session started; later config edits don't affect it.
    pub config: Config,
    pub planned_cycles: Option<u32>,
    pub phase: Phase,
    /// Current cycle number (1-based); 0 before the first cycle prep.
    pub cycle: u32,
    pub completed_cycles: u32,
    /// `end` was requested; the session goes to the debrief after the current review.
    pub ending: bool,
    pub timer: Option<Timer>,
    pub answers: BTreeMap<AnswerKey, String>,
}

impl Session {
    pub fn answer_cycle(&self, set: QuestionSet) -> u32 {
        if set.is_per_cycle() { self.cycle } else { 0 }
    }

    pub fn answer(&self, set: QuestionSet, question_id: &str) -> Option<&str> {
        self.answers
            .get(&(set, self.answer_cycle(set), question_id.to_string()))
            .map(String::as_str)
    }

    /// This cycle's target: the answer to the first cycle prep question, if given.
    pub fn target(&self) -> Option<&str> {
        let first = self.config.questions.get(QuestionSet::CyclePrep).first()?;
        self.answer(QuestionSet::CyclePrep, &first.id).map(str::trim).filter(|t| !t.is_empty())
    }

    fn planned_cycles_done(&self) -> bool {
        self.planned_cycles.is_some_and(|p| self.completed_cycles >= p)
    }

    fn wraps_up(&self) -> bool {
        self.ending || self.planned_cycles_done()
    }

    /// Where `next` would go from here.
    pub fn next_phase(&self) -> Phase {
        match self.phase {
            Phase::Idle => Phase::Idle,
            Phase::SessionPrep => Phase::CyclePrep,
            Phase::CyclePrep => Phase::Working,
            Phase::Working => Phase::CycleReview,
            Phase::CycleReview | Phase::Break if self.wraps_up() => Phase::SessionDebrief,
            Phase::CycleReview => Phase::Break,
            Phase::Break => Phase::CyclePrep,
            Phase::SessionDebrief => Phase::Idle,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    pub session: Option<Session>,
}

impl State {
    pub fn phase(&self) -> Phase {
        self.session.as_ref().map_or(Phase::Idle, |s| s.phase)
    }

    /// Rebuild a state from an event log.
    pub fn replay<'a>(events: impl IntoIterator<Item = &'a Event>) -> State {
        let mut state = State::default();
        for e in events {
            apply(&mut state, e);
        }
        state
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// `session_id` and `config` are supplied by the caller (the daemon generates the id
    /// and loads the config), keeping this crate free of randomness and I/O.
    Start { session_id: String, config: Config, planned_cycles: Option<u32> },
    Answer { question_id: String, value: String },
    Next,
    Pause,
    Resume,
    SetPlannedCycles(Option<u32>),
    /// `None` keeps that duration as it is.
    SetDurations { work_secs: Option<u64>, break_secs: Option<u64> },
    End,
}

impl Command {
    pub fn name(&self) -> &'static str {
        match self {
            Command::Start { .. } => "start",
            Command::Answer { .. } => "answer",
            Command::Next => "next",
            Command::Pause => "pause",
            Command::Resume => "resume",
            Command::SetPlannedCycles(_) => "set cycles",
            Command::SetDurations { .. } => "set durations",
            Command::End => "end",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub at: Timestamp,
    #[serde(flatten)]
    pub kind: EventKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventKind {
    SessionStarted { session_id: String, config: Config, planned_cycles: Option<u32> },
    PlannedCyclesSet { planned_cycles: Option<u32> },
    /// This session's durations from now on (both, after the change).
    DurationsSet { work_secs: u64, break_secs: u64 },
    AnswerRecorded {
        set: QuestionSet,
        /// `None` for session-level questions.
        cycle: Option<u32>,
        question_id: String,
        /// The prompt as asked, kept so history survives config edits.
        prompt: String,
        value: String,
    },
    CyclePrepStarted { cycle: u32 },
    WorkStarted { cycle: u32, planned_secs: u64 },
    Paused { timer: TimerKind },
    Resumed { timer: TimerKind, paused_secs: u64 },
    TimeUp { timer: TimerKind },
    WorkEnded { cycle: u32, worked_secs: u64, paused_secs: u64 },
    EndRequested,
    BreakStarted { cycle: u32, planned_secs: u64 },
    BreakEnded { cycle: u32, break_secs: u64, paused_secs: u64 },
    /// `end` during cycle prep: the cycle never started.
    CycleAbandoned { cycle: u32 },
    DebriefStarted,
    SessionEnded { completed_cycles: u32, abandoned: bool },
}

impl EventKind {
    /// The serialized `type` tag, e.g. `"work_started"`.
    pub fn name(&self) -> &'static str {
        match self {
            EventKind::SessionStarted { .. } => "session_started",
            EventKind::PlannedCyclesSet { .. } => "planned_cycles_set",
            EventKind::DurationsSet { .. } => "durations_set",
            EventKind::AnswerRecorded { .. } => "answer_recorded",
            EventKind::CyclePrepStarted { .. } => "cycle_prep_started",
            EventKind::WorkStarted { .. } => "work_started",
            EventKind::Paused { .. } => "paused",
            EventKind::Resumed { .. } => "resumed",
            EventKind::TimeUp { .. } => "time_up",
            EventKind::WorkEnded { .. } => "work_ended",
            EventKind::EndRequested => "end_requested",
            EventKind::BreakStarted { .. } => "break_started",
            EventKind::BreakEnded { .. } => "break_ended",
            EventKind::CycleAbandoned { .. } => "cycle_abandoned",
            EventKind::DebriefStarted => "debrief_started",
            EventKind::SessionEnded { .. } => "session_ended",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TransitionError {
    #[error("a session is already running; `end` it first")]
    SessionActive,
    #[error("no session is running; `start` one first")]
    NoSession,
    #[error("`{command}` isn't possible during {phase}")]
    NotAllowed { command: &'static str, phase: Phase },
    #[error("{phase} has no question `{question_id}`")]
    UnknownQuestion { phase: Phase, question_id: String },
    #[error("`{value}` isn't a valid answer to `{question_id}`; expected one of: {}", options.join(", "))]
    InvalidChoice { question_id: String, value: String, options: Vec<String> },
    #[error("answer to `{0}` is empty")]
    EmptyAnswer(String),
    #[error("the timer is already paused")]
    AlreadyPaused,
    #[error("the timer isn't paused")]
    NotPaused,
    #[error("planned cycles must be at least 1")]
    InvalidPlannedCycles,
    #[error("durations must be longer than zero")]
    InvalidDuration,
}

fn secs(d: TimeDelta) -> u64 {
    d.num_seconds().max(0) as u64
}

/// Validate `cmd` against `state` and return the resulting events, stamped with `now`.
/// Does not modify `state`; feed the events to [`apply`] (after persisting them).
pub fn handle(state: &State, cmd: &Command, now: Timestamp) -> Result<Vec<Event>, TransitionError> {
    Ok(decide(state, cmd, now)?.into_iter().map(|kind| Event { at: now, kind }).collect())
}

fn decide(state: &State, cmd: &Command, now: Timestamp) -> Result<Vec<EventKind>, TransitionError> {
    use EventKind as E;

    let session = match (cmd, &state.session) {
        (Command::Start { session_id, config, planned_cycles }, None) => {
            if *planned_cycles == Some(0) {
                return Err(TransitionError::InvalidPlannedCycles);
            }
            return Ok(vec![E::SessionStarted {
                session_id: session_id.clone(),
                config: config.clone(),
                planned_cycles: *planned_cycles,
            }]);
        }
        (Command::Start { .. }, Some(_)) => return Err(TransitionError::SessionActive),
        (_, None) => return Err(TransitionError::NoSession),
        (_, Some(s)) => s,
    };
    let phase = session.phase;
    let not_allowed = || TransitionError::NotAllowed { command: cmd.name(), phase };

    match cmd {
        Command::Start { .. } => unreachable!("handled above"),

        Command::Answer { question_id, value } => {
            let set = phase.question_set().ok_or_else(not_allowed)?;
            let question = session
                .config
                .questions
                .get(set)
                .iter()
                .find(|q| q.id == *question_id)
                .ok_or_else(|| TransitionError::UnknownQuestion { phase, question_id: question_id.clone() })?;
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Err(TransitionError::EmptyAnswer(question_id.clone()));
            }
            let value = match question.kind {
                QuestionKind::Text => trimmed.to_string(),
                QuestionKind::Choice => question
                    .options
                    .iter()
                    .find(|o| o.eq_ignore_ascii_case(trimmed))
                    .cloned()
                    .ok_or_else(|| TransitionError::InvalidChoice {
                        question_id: question_id.clone(),
                        value: trimmed.to_string(),
                        options: question.options.clone(),
                    })?,
            };
            Ok(vec![E::AnswerRecorded {
                set,
                cycle: set.is_per_cycle().then_some(session.cycle),
                question_id: question_id.clone(),
                prompt: question.prompt.clone(),
                value,
            }])
        }

        Command::Next => Ok(match phase {
            Phase::Idle => unreachable!("sessions are never idle"),
            Phase::SessionPrep => vec![E::CyclePrepStarted { cycle: session.cycle + 1 }],
            Phase::CyclePrep => vec![E::WorkStarted {
                cycle: session.cycle,
                planned_secs: session.config.durations.work.as_secs(),
            }],
            Phase::Working => vec![work_ended(session, now)],
            Phase::CycleReview => {
                if session.wraps_up() {
                    vec![E::DebriefStarted]
                } else {
                    vec![E::BreakStarted {
                        cycle: session.cycle,
                        planned_secs: session.config.durations.break_.as_secs(),
                    }]
                }
            }
            Phase::Break => {
                let next = if session.wraps_up() {
                    E::DebriefStarted
                } else {
                    E::CyclePrepStarted { cycle: session.cycle + 1 }
                };
                vec![break_ended(session, now), next]
            }
            Phase::SessionDebrief => {
                vec![E::SessionEnded { completed_cycles: session.completed_cycles, abandoned: false }]
            }
        }),

        Command::End => Ok(match phase {
            Phase::Idle => unreachable!("sessions are never idle"),
            Phase::SessionPrep => {
                vec![E::SessionEnded { completed_cycles: 0, abandoned: true }]
            }
            Phase::CyclePrep => {
                let mut events = vec![E::CycleAbandoned { cycle: session.cycle }];
                if session.completed_cycles == 0 {
                    events.push(E::SessionEnded { completed_cycles: 0, abandoned: true });
                } else {
                    events.push(E::DebriefStarted);
                }
                events
            }
            // Stop working now, but still review this cycle.
            Phase::Working => {
                let mut events = vec![];
                if !session.ending {
                    events.push(E::EndRequested);
                }
                events.push(work_ended(session, now));
                events
            }
            // First `end` marks the session as ending (review, then debrief);
            // a second `end` skips the rest of the review.
            Phase::CycleReview if !session.ending => vec![E::EndRequested],
            Phase::CycleReview => vec![E::DebriefStarted],
            Phase::Break => vec![break_ended(session, now), E::DebriefStarted],
            Phase::SessionDebrief => {
                vec![E::SessionEnded { completed_cycles: session.completed_cycles, abandoned: false }]
            }
        }),

        Command::Pause => {
            let timer = session.timer.as_ref().ok_or_else(not_allowed)?;
            if timer.is_paused() {
                return Err(TransitionError::AlreadyPaused);
            }
            Ok(vec![E::Paused { timer: timer.kind }])
        }

        Command::Resume => {
            let timer = session.timer.as_ref().ok_or_else(not_allowed)?;
            let paused_at = timer.paused_at.ok_or(TransitionError::NotPaused)?;
            Ok(vec![E::Resumed { timer: timer.kind, paused_secs: secs(now - paused_at) }])
        }

        Command::SetPlannedCycles(planned) => {
            if *planned == Some(0) {
                return Err(TransitionError::InvalidPlannedCycles);
            }
            Ok(vec![E::PlannedCyclesSet { planned_cycles: *planned }])
        }

        Command::SetDurations { work_secs, break_secs } => {
            if *work_secs == Some(0) || *break_secs == Some(0) {
                return Err(TransitionError::InvalidDuration);
            }
            let current = &session.config.durations;
            Ok(vec![E::DurationsSet {
                work_secs: work_secs.unwrap_or(current.work.as_secs()),
                break_secs: break_secs.unwrap_or(current.break_.as_secs()),
            }])
        }
    }
}

fn work_ended(session: &Session, now: Timestamp) -> EventKind {
    let timer = session.timer.as_ref().expect("working always has a timer");
    EventKind::WorkEnded {
        cycle: session.cycle,
        worked_secs: secs(timer.elapsed(now)),
        paused_secs: secs(timer.paused_total(now)),
    }
}

fn break_ended(session: &Session, now: Timestamp) -> EventKind {
    let timer = session.timer.as_ref().expect("break always has a timer");
    EventKind::BreakEnded {
        cycle: session.cycle,
        break_secs: secs(timer.elapsed(now)),
        paused_secs: secs(timer.paused_total(now)),
    }
}

/// Timer events due at `now`. Call this periodically; it emits each time-up once and
/// never changes the phase.
pub fn tick(state: &State, now: Timestamp) -> Vec<Event> {
    let Some(timer) = state.session.as_ref().and_then(|s| s.timer.as_ref()) else {
        return vec![];
    };
    if timer.time_up || timer.is_paused() || timer.remaining(now) > TimeDelta::zero() {
        return vec![];
    }
    vec![Event { at: now, kind: EventKind::TimeUp { timer: timer.kind } }]
}

/// Fold one event into the state. Events are assumed valid (produced by [`handle`] or
/// [`tick`]); this never fails.
pub fn apply(state: &mut State, event: &Event) {
    use EventKind as E;
    let at = event.at;

    if let E::SessionStarted { session_id, config, planned_cycles } = &event.kind {
        state.session = Some(Session {
            id: session_id.clone(),
            started_at: at,
            config: config.clone(),
            planned_cycles: *planned_cycles,
            phase: Phase::SessionPrep,
            cycle: 0,
            completed_cycles: 0,
            ending: false,
            timer: None,
            answers: BTreeMap::new(),
        });
        return;
    }
    let Some(s) = state.session.as_mut() else { return };

    match &event.kind {
        E::SessionStarted { .. } => unreachable!(),
        E::PlannedCyclesSet { planned_cycles } => s.planned_cycles = *planned_cycles,
        E::DurationsSet { work_secs, break_secs } => {
            s.config.durations.work = std::time::Duration::from_secs(*work_secs);
            s.config.durations.break_ = std::time::Duration::from_secs(*break_secs);
        }
        E::AnswerRecorded { set, cycle, question_id, value, .. } => {
            s.answers.insert((*set, cycle.unwrap_or(0), question_id.clone()), value.clone());
        }
        E::CyclePrepStarted { cycle } => {
            s.cycle = *cycle;
            s.phase = Phase::CyclePrep;
        }
        E::WorkStarted { planned_secs, .. } => {
            s.phase = Phase::Working;
            s.timer = Some(Timer::new(TimerKind::Work, at, *planned_secs));
        }
        E::BreakStarted { planned_secs, .. } => {
            s.phase = Phase::Break;
            s.timer = Some(Timer::new(TimerKind::Break, at, *planned_secs));
        }
        E::Paused { .. } => {
            if let Some(t) = s.timer.as_mut() {
                t.paused_at = Some(at);
            }
        }
        E::Resumed { .. } => {
            if let Some(t) = s.timer.as_mut()
                && let Some(p) = t.paused_at.take()
            {
                t.paused += at - p;
            }
        }
        E::TimeUp { .. } => {
            if let Some(t) = s.timer.as_mut() {
                t.time_up = true;
            }
        }
        E::WorkEnded { .. } => {
            s.timer = None;
            s.completed_cycles += 1;
            s.phase = Phase::CycleReview;
        }
        E::EndRequested => s.ending = true,
        E::BreakEnded { .. } => s.timer = None,
        E::CycleAbandoned { .. } => {}
        E::DebriefStarted => {
            s.timer = None;
            s.phase = Phase::SessionDebrief;
        }
        E::SessionEnded { .. } => state.session = None,
    }
}
