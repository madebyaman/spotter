use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use spotter_core::config::{Config, QuestionSet};
use spotter_core::protocol::Snapshot;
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

#[test]
fn start_records_config_and_cycles() {
    let mut h = Harness::new();
    let mut config = Config::default();
    config.durations.work = std::time::Duration::from_secs(25 * 60);
    h.ok(Command::Start { session_id: "abc".into(), config: config.clone(), planned_cycles: Some(4) });
    let s = h.session();
    assert_eq!((s.id.as_str(), s.planned_cycles, &s.config), ("abc", Some(4), &config));
    assert_eq!(s.started_at, h.now);

    h.start_working();
    assert_eq!(h.remaining_secs(), 25 * 60, "uses the session's config");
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

#[test]
fn prep_review_and_debrief_are_untimed() {
    let mut h = Harness::started(Some(1));
    for _ in 0..6 {
        assert!(h.session().timer.is_none() || h.phase() == Phase::Working, "{}", h.phase());
        h.advance(120);
        if h.phase() != Phase::Working {
            assert_eq!(h.tick(), vec![]);
        }
        if h.phase() == Phase::SessionDebrief {
            break;
        }
        h.next();
    }
    assert_eq!(h.phase(), Phase::SessionDebrief);
}

#[test]
fn finishing_early_is_allowed() {
    let mut h = Harness::started(None);
    h.start_working();
    h.advance(12);
    let events = h.next();
    assert_eq!(events, vec![EventKind::WorkEnded { cycle: 1, worked_secs: 12 * 60, paused_secs: 0 }]);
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

#[test]
fn ending_work_while_paused_excludes_the_pause() {
    let mut h = Harness::started(None);
    h.start_working();
    h.advance(10);
    h.ok(Command::Pause);
    h.advance(5);
    let events = h.next();
    assert_eq!(events, vec![EventKind::WorkEnded { cycle: 1, worked_secs: 10 * 60, paused_secs: 5 * 60 }]);
}

#[test]
fn pause_is_only_for_timed_phases() {
    let mut h = Harness::started(None);
    for _ in 0..2 {
        // session prep, cycle prep
        assert!(matches!(h.try_cmd(Command::Pause), Err(TransitionError::NotAllowed { command: "pause", .. })));
        h.next();
    }
    h.ok(Command::Pause); // working
    h.ok(Command::Resume);
    h.next(); // review
    assert!(matches!(h.try_cmd(Command::Pause), Err(TransitionError::NotAllowed { .. })));
    h.next(); // break
    h.ok(Command::Pause);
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

#[test]
fn end_during_review_marks_ending_then_skips_on_second_end() {
    let mut h = Harness::started(None);
    h.start_working();
    h.next();
    assert_eq!(h.ok(Command::End), vec![EventKind::EndRequested]);
    assert_eq!(h.phase(), Phase::CycleReview, "you still get to review");
    assert_eq!(h.ok(Command::End), vec![EventKind::DebriefStarted]);
    assert_eq!(h.phase(), Phase::SessionDebrief);
}

#[test]
fn end_during_session_prep_abandons() {
    let mut h = Harness::started(None);
    assert_eq!(h.ok(Command::End), vec![EventKind::SessionEnded { completed_cycles: 0, abandoned: true }]);
    assert_eq!(h.phase(), Phase::Idle);
}

#[test]
fn end_during_first_cycle_prep_abandons() {
    let mut h = Harness::started(None);
    h.next();
    assert_eq!(
        h.ok(Command::End),
        vec![EventKind::CycleAbandoned { cycle: 1 }, EventKind::SessionEnded { completed_cycles: 0, abandoned: true }]
    );
    assert_eq!(h.phase(), Phase::Idle);
}

#[test]
fn end_during_later_cycle_prep_goes_to_debrief() {
    let mut h = Harness::started(None);
    h.start_working();
    h.next(); // review
    h.next(); // break
    h.next(); // cycle prep 2
    assert_eq!(h.ok(Command::End), vec![EventKind::CycleAbandoned { cycle: 2 }, EventKind::DebriefStarted]);
    assert_eq!(h.phase(), Phase::SessionDebrief);
    assert_eq!(h.session().completed_cycles, 1);
}

#[test]
fn end_during_debrief_finishes() {
    let mut h = Harness::started(Some(1));
    while h.phase() != Phase::SessionDebrief {
        h.next();
    }
    assert_eq!(h.ok(Command::End), vec![EventKind::SessionEnded { completed_cycles: 1, abandoned: false }]);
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

#[test]
fn reaching_planned_cycles_during_break_goes_to_debrief() {
    let mut h = Harness::started(None);
    h.start_working();
    h.next(); // review
    h.next(); // break
    h.ok(Command::SetPlannedCycles(Some(1)));
    h.next();
    assert_eq!(h.phase(), Phase::SessionDebrief);
}

#[test]
fn making_a_session_open_ended_keeps_it_going() {
    let mut h = Harness::started(Some(1));
    h.start_working();
    h.ok(Command::SetPlannedCycles(None));
    h.next(); // review
    h.next();
    assert_eq!(h.phase(), Phase::Break);
}

#[test]
fn zero_planned_cycles_is_rejected() {
    let mut h = Harness::new();
    let start = Command::Start { session_id: "s".into(), config: Config::default(), planned_cycles: Some(0) };
    assert_eq!(h.try_cmd(start), Err(TransitionError::InvalidPlannedCycles));
    let mut h = Harness::started(None);
    assert_eq!(h.try_cmd(Command::SetPlannedCycles(Some(0))), Err(TransitionError::InvalidPlannedCycles));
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

#[test]
fn answers_can_be_revised() {
    let mut h = Harness::started(None);
    h.ok(Command::Answer { question_id: "goal".into(), value: "a".into() });
    h.ok(Command::Answer { question_id: "goal".into(), value: "b".into() });
    assert_eq!(h.session().answer(QuestionSet::SessionPrep, "goal"), Some("b"));
}

#[test]
fn answer_validation() {
    let mut h = Harness::started(None);
    let answer = |id: &str, v: &str| Command::Answer { question_id: id.into(), value: v.into() };

    assert!(matches!(h.try_cmd(answer("target", "x")), Err(TransitionError::UnknownQuestion { .. })));
    assert_eq!(h.try_cmd(answer("goal", "   ")), Err(TransitionError::EmptyAnswer("goal".into())));

    h.next(); // cycle prep
    assert!(matches!(h.try_cmd(answer("energy", "meh")), Err(TransitionError::InvalidChoice { .. })));
    let events = h.ok(answer("energy", "HIGH"));
    assert!(
        matches!(&events[0], EventKind::AnswerRecorded { value, cycle: Some(1), prompt, .. } if value == "high" && prompt == "Energy?"),
        "choices are normalized to the configured option: {events:?}"
    );

    h.next(); // working
    assert!(matches!(
        h.try_cmd(answer("energy", "low")),
        Err(TransitionError::NotAllowed { command: "answer", phase: Phase::Working })
    ));
}

#[test]
fn next_does_not_require_answers() {
    let mut h = Harness::started(None);
    h.next();
    assert_eq!(h.phase(), Phase::CyclePrep);
}

// ------------------------------------------------------------------ invalid commands

#[test]
fn idle_rejects_everything_but_start() {
    let mut h = Harness::new();
    for cmd in [
        Command::Next,
        Command::End,
        Command::Pause,
        Command::Resume,
        Command::SetPlannedCycles(Some(3)),
        Command::Answer { question_id: "goal".into(), value: "x".into() },
    ] {
        assert_eq!(h.try_cmd(cmd), Err(TransitionError::NoSession));
    }
    assert_eq!(h.tick(), vec![]);
}

#[test]
fn cannot_start_twice() {
    let mut h = Harness::started(None);
    let again = Command::Start { session_id: "s2".into(), config: Config::default(), planned_cycles: None };
    assert_eq!(h.try_cmd(again), Err(TransitionError::SessionActive));
}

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

#[test]
fn event_wire_format_is_flat_and_tagged() {
    let e = Event { at: Utc.with_ymd_and_hms(2026, 1, 5, 9, 0, 0).unwrap(), kind: EventKind::TimeUp { timer: TimerKind::Work } };
    assert_eq!(serde_json::to_string(&e).unwrap(), r#"{"at":"2026-01-05T09:00:00Z","type":"time_up","timer":"work"}"#);
}

#[test]
fn snapshot_reflects_phase_timer_and_questions() {
    let mut h = Harness::started(Some(2));
    h.ok(Command::Answer { question_id: "goal".into(), value: "x".into() });
    let snap = Snapshot::of(&h.state, h.now);
    let s = snap.session.as_ref().unwrap();
    assert_eq!(snap.phase, Phase::SessionPrep);
    assert_eq!(s.question_set, Some(QuestionSet::SessionPrep));
    assert_eq!(s.questions[0].answer.as_deref(), Some("x"));
    assert_eq!(s.questions[1].answer, None);
    assert_eq!(s.next_phase, Phase::CyclePrep);
    assert!(s.timer.is_none());

    h.start_working();
    h.advance(31);
    let snap = Snapshot::of(&h.state, h.now);
    let t = snap.session.as_ref().unwrap().timer.as_ref().unwrap();
    assert!(snap.session.as_ref().unwrap().questions.is_empty());
    assert_eq!(t.remaining_secs, -60);
    assert_eq!(t.ends_at, h.now - TimeDelta::minutes(1));

    assert_eq!(Snapshot::of(&State::default(), h.now).phase, Phase::Idle);
}

#[test]
fn durations_set_in_session_prep_apply_to_the_timers() {
    let mut h = Harness::started(Some(2));
    let events = h.ok(Command::SetDurations { work_secs: Some(50 * 60), break_secs: None });
    assert_eq!(events, vec![EventKind::DurationsSet { work_secs: 50 * 60, break_secs: 10 * 60 }]);
    assert_eq!(Snapshot::of(&h.state, h.now).session.unwrap().work_secs, 50 * 60);

    h.start_working();
    assert_eq!(h.remaining_secs(), 50 * 60);
    // A change mid-cycle leaves the running timer alone and applies to the next one.
    h.ok(Command::SetDurations { work_secs: Some(25 * 60), break_secs: Some(5 * 60) });
    assert_eq!(h.remaining_secs(), 50 * 60);
    h.next(); // review
    h.next(); // break
    assert_eq!(h.remaining_secs(), 5 * 60);
    h.next(); // cycle prep
    h.next(); // working
    assert_eq!(h.remaining_secs(), 25 * 60);
}

#[test]
fn durations_must_be_positive_and_survive_replay() {
    let mut h = Harness::started(None);
    assert_eq!(
        h.try_cmd(Command::SetDurations { work_secs: Some(0), break_secs: None }),
        Err(TransitionError::InvalidDuration)
    );
    h.ok(Command::SetDurations { work_secs: None, break_secs: Some(15 * 60) });
    assert_eq!(State::replay(&h.log), h.state);
}
