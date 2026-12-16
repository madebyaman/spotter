use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use spotter_core::config::{Config, QuestionSet};
use spotter_core::state::{self, Command, Event, EventKind, Phase, State, TimerKind, TransitionError};

/// Drives the pure state machine with a fake clock, keeping the full event log.
struct Harness {
    state: State,
    now: DateTime<Utc>,
    log: Vec<Event>,
}

impl Harness {
    fn new() -> Harness {
        Harness { state: State::default(), now: Utc.with_ymd_and_hms(2026, 1, 5, 9, 0, 0).unwrap(), log: vec![] }
    }

    /// 30m work, 10m break, default questions.
    fn started(cycles: Option<u32>) -> Harness {
        let mut h = Harness::new();
        h.ok(Command::Start { session_id: "s1".into(), config: Config::default(), planned_cycles: cycles });
        h
    }

    fn try_cmd(&mut self, cmd: Command) -> Result<Vec<EventKind>, TransitionError> {
        let events = state::handle(&self.state, &cmd, self.now)?;
        for e in &events {
            state::apply(&mut self.state, e);
        }
        self.log.extend(events.iter().cloned());
        Ok(events.into_iter().map(|e| e.kind).collect())
    }

    fn ok(&mut self, cmd: Command) -> Vec<EventKind> {
        let name = cmd.name();
        self.try_cmd(cmd).unwrap_or_else(|e| panic!("`{name}` failed in {}: {e}", self.state.phase()))
    }

    fn next(&mut self) -> Vec<EventKind> {
        self.ok(Command::Next)
    }

    fn advance(&mut self, minutes: i64) {
        self.now += TimeDelta::minutes(minutes);
    }

    fn tick(&mut self) -> Vec<EventKind> {
        let events = state::tick(&self.state, self.now);
        for e in &events {
            state::apply(&mut self.state, e);
        }
        self.log.extend(events.iter().cloned());
        events.into_iter().map(|e| e.kind).collect()
    }

    fn phase(&self) -> Phase {
        self.state.phase()
    }

    fn session(&self) -> &state::Session {
        self.state.session.as_ref().expect("session")
    }

    fn remaining_secs(&self) -> i64 {
        self.session().timer.as_ref().expect("timer").remaining(self.now).num_seconds()
    }

    /// From session prep to working on the next cycle.
    fn start_working(&mut self) {
        while self.phase() != Phase::Working {
            self.next();
        }
    }
}

// ------------------------------------------------------------------ the main loop

#[test]
fn planned_session_runs_cycles_then_debriefs_without_a_final_break() {
    let mut h = Harness::started(Some(2));
    assert_eq!(h.phase(), Phase::SessionPrep);
    assert_eq!(h.session().cycle, 0);

    let expected = [
        (Phase::CyclePrep, 1),
        (Phase::Working, 1),
        (Phase::CycleReview, 1),
        (Phase::Break, 1),
        (Phase::CyclePrep, 2),
        (Phase::Working, 2),
        (Phase::CycleReview, 2),
        (Phase::SessionDebrief, 2), // planned cycles done: no break
    ];
    for (phase, cycle) in expected {
        h.next();
        assert_eq!((h.phase(), h.session().cycle), (phase, cycle));
    }
    assert_eq!(h.session().completed_cycles, 2);

    let events = h.next();
    assert_eq!(events, vec![EventKind::SessionEnded { completed_cycles: 2, abandoned: false }]);
    assert_eq!(h.phase(), Phase::Idle);
    assert!(h.state.session.is_none());
}

#[test]
fn open_ended_session_keeps_cycling_until_end() {
    let mut h = Harness::started(None);
    for cycle in 1..=5 {
        h.start_working();
        assert_eq!(h.session().cycle, cycle);
        h.next(); // review
        assert_eq!(h.session().next_phase(), Phase::Break);
        h.next(); // break
        assert_eq!(h.phase(), Phase::Break);
    }
    let events = h.ok(Command::End);
    assert!(matches!(events[..], [EventKind::BreakEnded { cycle: 5, .. }, EventKind::DebriefStarted]));
    assert_eq!(h.phase(), Phase::SessionDebrief);
}

// ------------------------------------------------------------------ timers never move on their own

#[test]
fn work_timer_running_out_does_not_end_the_cycle() {
    let mut h = Harness::started(None);
    h.start_working();
    h.advance(29);
    assert_eq!(h.tick(), vec![]);
    assert_eq!(h.remaining_secs(), 60);

    h.advance(1);
    assert_eq!(h.tick(), vec![EventKind::TimeUp { timer: TimerKind::Work }]);
    assert_eq!(h.phase(), Phase::Working, "still working: flow is never interrupted");

    h.advance(15);
    assert_eq!(h.tick(), vec![], "time-up fires only once");
    assert_eq!(h.phase(), Phase::Working);
    assert_eq!(h.remaining_secs(), -15 * 60, "overtime is negative remaining");

    let events = h.next();
    assert_eq!(events, vec![EventKind::WorkEnded { cycle: 1, worked_secs: 45 * 60, paused_secs: 0 }]);
    assert_eq!(h.phase(), Phase::CycleReview);
}

#[test]
fn break_timer_running_out_waits_for_next() {
    let mut h = Harness::started(None);
    h.start_working();
    h.next(); // review
    h.advance(5); // reviewing doesn't eat the break
    h.next(); // break
    assert_eq!(h.remaining_secs(), 10 * 60, "break starts after the review");

    h.advance(12);
    assert_eq!(h.tick(), vec![EventKind::TimeUp { timer: TimerKind::Break }]);
    assert_eq!(h.phase(), Phase::Break);

    let events = h.next();
    assert_eq!(
        events,
        vec![
            EventKind::BreakEnded { cycle: 1, break_secs: 12 * 60, paused_secs: 0 },
            EventKind::CyclePrepStarted { cycle: 2 },
        ]
    );
}

// ------------------------------------------------------------------ pause / resume

#[test]
fn pause_extends_the_timer_and_suppresses_time_up() {
    let mut h = Harness::started(None);
    h.start_working();
    h.advance(10);
    h.ok(Command::Pause);
    assert_eq!(h.try_cmd(Command::Pause), Err(TransitionError::AlreadyPaused));

    h.advance(60);
    assert_eq!(h.tick(), vec![], "no time-up while paused");
    assert_eq!(h.remaining_secs(), 20 * 60, "remaining is frozen while paused");

    let events = h.ok(Command::Resume);
    assert_eq!(events, vec![EventKind::Resumed { timer: TimerKind::Work, paused_secs: 3600 }]);
    assert_eq!(h.try_cmd(Command::Resume), Err(TransitionError::NotPaused));

    h.advance(19);
    assert_eq!(h.tick(), vec![]);
    h.advance(1);
    assert_eq!(h.tick(), vec![EventKind::TimeUp { timer: TimerKind::Work }]);

    let events = h.next();
    assert_eq!(events, vec![EventKind::WorkEnded { cycle: 1, worked_secs: 30 * 60, paused_secs: 3600 }]);
}

// ------------------------------------------------------------------ end

#[test]
fn end_while_working_still_reviews_the_cycle() {
    let mut h = Harness::started(None);
    h.start_working();
    h.advance(20);
    let events = h.ok(Command::End);
    assert!(matches!(events[..], [EventKind::EndRequested, EventKind::WorkEnded { worked_secs: 1200, .. }]));
    assert_eq!(h.phase(), Phase::CycleReview);
    assert!(h.session().ending);
    assert_eq!(h.session().next_phase(), Phase::SessionDebrief);

    h.next();
    assert_eq!(h.phase(), Phase::SessionDebrief, "no break when ending");
}

// ------------------------------------------------------------------ planned cycles

#[test]
fn reducing_planned_cycles_mid_session_wraps_up_after_this_cycle() {
    let mut h = Harness::started(Some(6));
    h.start_working();
    h.next(); // review 1
    h.next(); // break
    h.next(); // prep 2
    h.ok(Command::SetPlannedCycles(Some(2)));
    h.next(); // work 2
    h.next(); // review 2
    assert_eq!(h.session().next_phase(), Phase::SessionDebrief);
    h.next();
    assert_eq!(h.phase(), Phase::SessionDebrief);
}

// ------------------------------------------------------------------ answers

#[test]
fn answers_are_scoped_to_the_phase_and_cycle() {
    let mut h = Harness::started(None);
    h.ok(Command::Answer { question_id: "goal".into(), value: "  ship the daemon  ".into() });
    assert_eq!(h.session().answer(QuestionSet::SessionPrep, "goal"), Some("ship the daemon"));

    h.next(); // cycle prep 1
    h.ok(Command::Answer { question_id: "target".into(), value: "state machine".into() });
    h.start_working();
    h.next();
    h.next();
    h.next(); // cycle prep 2
    assert_eq!(h.session().answer(QuestionSet::CyclePrep, "target"), None, "new cycle, new answers");
    h.ok(Command::Answer { question_id: "target".into(), value: "store".into() });

    let answers = &h.session().answers;
    assert_eq!(answers.get(&(QuestionSet::CyclePrep, 1, "target".into())).map(String::as_str), Some("state machine"));
    assert_eq!(answers.get(&(QuestionSet::CyclePrep, 2, "target".into())).map(String::as_str), Some("store"));
}

// ------------------------------------------------------------------ invalid commands

#[test]
fn rejected_commands_leave_state_untouched() {
    let mut h = Harness::started(None);
    let before = h.state.clone();
    let _ = h.try_cmd(Command::Pause);
    let _ = h.try_cmd(Command::Answer { question_id: "nope".into(), value: "x".into() });
    assert_eq!(h.state, before);
}

// ------------------------------------------------------------------ replay & serialization

#[test]
fn replaying_the_event_log_rebuilds_the_exact_state() {
    let mut h = Harness::started(Some(3));
    h.ok(Command::Answer { question_id: "goal".into(), value: "x".into() });
    h.start_working();
    h.advance(10);
    h.ok(Command::Pause);
    h.advance(3);
    h.ok(Command::Resume);
    h.advance(25);
    h.tick();
    h.next(); // review
    h.ok(Command::Answer { question_id: "completed".into(), value: "half".into() });
    h.next(); // break
    h.advance(4);
    h.ok(Command::Pause);

    // Round-trip through JSON, as the daemon does via SQLite.
    let json: Vec<String> = h.log.iter().map(|e| serde_json::to_string(e).unwrap()).collect();
    let decoded: Vec<Event> = json.iter().map(|j| serde_json::from_str(j).unwrap()).collect();
    assert_eq!(decoded, h.log);
    assert_eq!(State::replay(&decoded), h.state);
}
