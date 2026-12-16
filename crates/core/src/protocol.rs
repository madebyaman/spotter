//! Wire protocol between `spotterd` and its clients (the `spot` CLI, later the GPUI app).
//!
//! Transport: a Unix socket carrying newline-delimited JSON. Each line a client sends is
//! one [`Request`]; the daemon answers each with exactly one [`Response`], in order.
//!
//! `{"cmd":"subscribe"}` turns the connection into a stream: the daemon answers with
//! `ok` (the current snapshot) and then pushes an `update` for every change: commands
//! from any client and timer events. A UI needs nothing else: it renders the latest
//! snapshot and counts down locally from `timer.ends_at`, with no polling.

use serde::{Deserialize, Serialize};

use crate::browser::BrowserView;
use crate::config::{QuestionKind, QuestionSet, Settings};
use crate::judge::{JudgeConfig, JudgeView};
use crate::report::{Outcome, SessionReport};
use crate::sharpen::TargetCheckView;
use crate::state::{Event, Phase, State, TimerKind, Timestamp};

/// Bumped on breaking changes to the wire format. Sent in every snapshot.
pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Status,
    /// `cycles` overrides `default_cycles` from the config; omit both for open-ended.
    Start {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cycles: Option<u32>,
    },
    /// Answer (or revise the answer to) a question of the current phase.
    Answer { question_id: String, value: String },
    Next,
    Pause,
    Resume,
    /// Change the planned number of cycles; `null` makes the session open-ended.
    SetCycles { cycles: Option<u32> },
    /// Change this session's work and/or break length (seconds); an omitted one is kept.
    /// Applies from the next timer started.
    SetDurations {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_secs: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        break_secs: Option<u64>,
    },
    End,
    Subscribe,
    /// The config file's settings (session defaults and the judge). Answered with `settings`.
    GetSettings,
    /// Write these settings into the config file, keeping the rest of it. Answered with
    /// `settings`. Session defaults apply to the next session, the judge to its next check.
    SetSettings { settings: Settings },
    /// Try a judge config without saving it: reach the server and look for the model.
    /// Answered with `judge_check`.
    CheckJudge { judge: JudgeConfig },
    /// From the browser extension: the active tab of the browser window last in front.
    /// While the judge watches, it replaces a browser window's title. Answered with `ok`.
    BrowserTab { url: String, title: String },
    /// Park a thought in the distraction inbox. Answered with `ok`.
    Note { text: String },
    /// Clear one parked thought (`id`), or all of them (`id` omitted). Answered with `ok`.
    ClearNotes {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<i64>,
    },
    /// Sessions started in `[from, to)`, oldest first, with their cycles and answers.
    /// Answered with `history`.
    History { from: Timestamp, to: Timestamp },
    /// Delete a finished session and everything recorded in it (its parked thoughts stay).
    /// Answered with `ok`.
    DeleteSession { id: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    /// The request succeeded; `snapshot` is the state afterwards.
    Ok { snapshot: Snapshot },
    Error { message: String },
    /// Pushed to subscribers: what happened and the state afterwards.
    Update { events: Vec<Event>, snapshot: Snapshot },
    /// To `get_settings` and `set_settings`. `config_path` is the file they live in.
    Settings { settings: Settings, config_path: String },
    /// To `check_judge`: whether the server answered and has the model, in words.
    JudgeCheck { ok: bool, message: String },
    /// To `history`.
    History { sessions: Vec<SessionReport> },
}

/// Everything a client needs to render the current state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub protocol: u32,
    /// Daemon clock when the snapshot was taken, for clients to correct clock skew.
    pub now: Timestamp,
    pub phase: Phase,
    pub session: Option<SessionView>,
    /// The AI judge on the current cycle: while working and during its review, when the
    /// judge is on or has said something. Filled in by the daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge: Option<Box<JudgeView>>,
    /// Sites the browser extension blocks right now (while working). Filled in by the
    /// daemon from `[browser]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser: Option<Box<BrowserView>>,
    /// The target sharpener on this cycle's target, during cycle prep. Filled in by the daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_check: Option<Box<TargetCheckView>>,
    /// The distraction inbox: parked thoughts, oldest first, until cleared. Filled in by the
    /// daemon, in every phase.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<Note>,
}

/// A thought parked in the distraction inbox (`spot note`, the capturer).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub id: i64,
    pub text: String,
    pub at: Timestamp,
    /// The cycle it was parked in, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionView {
    pub id: String,
    pub started_at: Timestamp,
    pub planned_cycles: Option<u32>,
    /// Current cycle number, 1-based; 0 during session prep.
    pub cycle: u32,
    pub completed_cycles: u32,
    /// `end` was requested: after this review the session goes to the debrief.
    pub ending: bool,
    /// Where `next` goes from here (e.g. to label a button).
    pub next_phase: Phase,
    /// This session's work and break lengths, for timers not yet started.
    pub work_secs: u64,
    pub break_secs: u64,
    pub timer: Option<TimerView>,
    /// The questions for the current phase (empty while working or on break).
    pub question_set: Option<QuestionSet>,
    pub questions: Vec<QuestionView>,
    /// This cycle's target, once given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// How each cycle so far went, by its review (`None` until reviewed), cycle 1 first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outcomes: Vec<Option<Outcome>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimerView {
    pub kind: TimerKind,
    pub started_at: Timestamp,
    pub planned_secs: u64,
    /// Moves forward while paused.
    pub ends_at: Timestamp,
    /// Negative in overtime.
    pub remaining_secs: i64,
    pub paused: bool,
    pub time_up: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionView {
    pub id: String,
    pub prompt: String,
    pub kind: QuestionKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    pub answer: Option<String>,
}

/// Each cycle's outcome, from the first cycle review question's answer.
fn outcomes(s: &crate::state::Session) -> Vec<Option<Outcome>> {
    let Some(q) = s.config.questions.get(QuestionSet::CycleReview).first() else { return vec![] };
    (1..=s.cycle)
        .map(|c| {
            let answer = s.answers.get(&(QuestionSet::CycleReview, c, q.id.clone()))?;
            Outcome::of(&q.options, answer)
        })
        .collect()
}

impl Snapshot {
    pub fn of(state: &State, now: Timestamp) -> Snapshot {
        let session = state.session.as_ref().map(|s| {
            let question_set = s.phase.question_set();
            let questions = question_set
                .map(|set| {
                    s.config
                        .questions
                        .get(set)
                        .iter()
                        .map(|q| QuestionView {
                            id: q.id.clone(),
                            prompt: q.prompt.clone(),
                            kind: q.kind,
                            options: q.options.clone(),
                            answer: s.answer(set, &q.id).map(str::to_string),
                        })
                        .collect()
                })
                .unwrap_or_default();
            SessionView {
                id: s.id.clone(),
                started_at: s.started_at,
                planned_cycles: s.planned_cycles,
                cycle: s.cycle,
                completed_cycles: s.completed_cycles,
                ending: s.ending,
                next_phase: s.next_phase(),
                work_secs: s.config.durations.work.as_secs(),
                break_secs: s.config.durations.break_.as_secs(),
                timer: s.timer.as_ref().map(|t| TimerView {
                    kind: t.kind,
                    started_at: t.started_at,
                    planned_secs: t.planned.num_seconds() as u64,
                    ends_at: t.ends_at(now),
                    remaining_secs: t.remaining(now).num_seconds(),
                    paused: t.is_paused(),
                    time_up: t.time_up,
                }),
                question_set,
                questions,
                target: s.target().map(str::to_string),
                outcomes: outcomes(s),
            }
        });
        Snapshot { protocol: PROTOCOL_VERSION, now, phase: state.phase(), session, judge: None, browser: None, target_check: None, notes: vec![] }
    }
}
