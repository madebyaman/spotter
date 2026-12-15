//! What a status bar shows: one short line, a tooltip and state classes. Shared by
//! `spot bar` (Waybar) and `spotter-tray` (the macOS menu bar), so both always agree.

use spotter_core::protocol::SessionView;
use spotter_core::state::{Phase, TimerKind};

use crate::follow::Live;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BarStatus {
    /// e.g. `12:34 · 2/6`, `+03:12 · 2/6`, `Break 04:10`, `Review · 2/6`.
    pub text: String,
    pub tooltip: String,
    /// The phase (`idle`, `session_prep`, `working`, ...) or `offline`.
    pub phase: &'static str,
    /// The work or break time has run out: the cue to wrap up (or to get back to work).
    pub overtime: bool,
    pub paused: bool,
    /// A form is waiting (prep, review, debrief): clicks open the window.
    pub needs_window: bool,
}

impl BarStatus {
    /// Classes for CSS: the phase, plus `overtime`, `paused` and `needs-input` as they apply.
    pub fn classes(&self) -> Vec<&'static str> {
        let mut classes = vec![self.phase];
        if self.overtime {
            classes.push("overtime");
        }
        if self.paused {
            classes.push("paused");
        }
        if self.needs_window && self.phase != "offline" {
            classes.push("needs-input");
        }
        classes
    }
}

/// Phases whose next step is a form (or starting a session): one-click controls open the
/// window there instead of acting blind.
pub fn needs_window(phase: Phase) -> bool {
    !matches!(phase, Phase::Working | Phase::Break)
}

pub fn offline(reason: &str) -> BarStatus {
    BarStatus {
        text: "Spotter offline".into(),
        tooltip: format!("Not connected to spotterd: {reason}"),
        phase: "offline",
        overtime: false,
        paused: false,
        needs_window: true,
    }
}

pub fn status(live: &Live) -> BarStatus {
    let snapshot = &live.snapshot;
    let phase = snapshot.phase;
    let Some(s) = &snapshot.session else {
        return BarStatus {
            text: "Idle".into(),
            tooltip: "No session running. Click to open Spotter.".into(),
            phase: "idle",
            overtime: false,
            paused: false,
            needs_window: true,
        };
    };
    let progress = progress(s);
    let remaining = live.remaining_secs();
    let overtime = remaining.is_some_and(|r| r < 0);
    let paused = s.timer.as_ref().is_some_and(|t| t.paused);
    let clock = remaining.map(clock).unwrap_or_default();
    let pause_mark = if paused { "⏸ " } else { "" };

    let text = match phase {
        Phase::Idle => "Idle".to_string(),
        Phase::SessionPrep => "Session prep".to_string(),
        Phase::CyclePrep => format!("Prep{progress}"),
        Phase::Working => format!("{pause_mark}{clock}{progress}"),
        Phase::CycleReview => format!("Review{progress}"),
        Phase::Break => format!("{pause_mark}Break {clock}"),
        Phase::SessionDebrief => "Debrief".to_string(),
    };

    let mut tooltip = vec![headline(phase, s)];
    if let Some(timer) = &s.timer {
        let what = match timer.kind {
            TimerKind::Work => "Work",
            TimerKind::Break => "Break",
        };
        tooltip.push(match (paused, overtime) {
            (true, _) => format!("{what} paused, {clock} left"),
            (false, true) => format!("{what} time is up ({} over)", self::clock(-remaining.unwrap_or(0))),
            (false, false) => format!("{what} ends {}", timer.ends_at.with_timezone(&chrono::Local).format("%H:%M")),
        });
    }
    let pending = s.questions.iter().filter(|q| q.answer.is_none()).count();
    if pending > 0 {
        tooltip.push(format!("{pending} question{} to answer", if pending == 1 { "" } else { "s" }));
    }
    tooltip.push(if needs_window(phase) {
        "Click to open Spotter".to_string()
    } else {
        format!("Next: {}", s.next_phase)
    });

    BarStatus {
        text,
        tooltip: tooltip.join("\n"),
        phase: phase_class(phase),
        overtime,
        paused,
        needs_window: needs_window(phase),
    }
}

fn progress(s: &SessionView) -> String {
    match s.planned_cycles {
        Some(n) => format!(" · {}/{n}", s.cycle),
        None if s.cycle > 0 => format!(" · {}", s.cycle),
        None => String::new(),
    }
}

fn headline(phase: Phase, s: &SessionView) -> String {
    let of = s.planned_cycles.map(|p| format!(" of {p}")).unwrap_or_default();
    match phase {
        Phase::Idle | Phase::SessionPrep | Phase::SessionDebrief => capitalize(phase.label()),
        _ => format!("{} · cycle {}{of}", capitalize(phase.label()), s.cycle),
    }
}

fn phase_class(phase: Phase) -> &'static str {
    match phase {
        Phase::Idle => "idle",
        Phase::SessionPrep => "session_prep",
        Phase::CyclePrep => "cycle_prep",
        Phase::Working => "working",
        Phase::CycleReview => "cycle_review",
        Phase::Break => "break",
        Phase::SessionDebrief => "session_debrief",
    }
}

/// `12:34`, `1:02:03`, or `+03:12` in overtime.
pub fn clock(secs: i64) -> String {
    let sign = if secs < 0 { "+" } else { "" };
    let secs = secs.abs();
    let (h, m, s) = (secs / 3600, secs % 3600 / 60, secs % 60);
    if h > 0 { format!("{sign}{h}:{m:02}:{s:02}") } else { format!("{sign}{m:02}:{s:02}") }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use spotter_core::config::Config;
    use spotter_core::protocol::Snapshot;
    use spotter_core::state::{self, Command, State};

    fn at(mins: i64) -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 5, 9, 0, 0).unwrap() + chrono::TimeDelta::minutes(mins)
    }

    fn run(state: &mut State, cmd: Command, now: chrono::DateTime<Utc>) {
        for e in state::handle(state, &cmd, now).unwrap() {
            state::apply(state, &e);
        }
    }

    fn working(cycles: Option<u32>) -> State {
        let mut s = State::default();
        let config = Config::default();
        run(&mut s, Command::Start { session_id: "s".into(), config, planned_cycles: cycles }, at(0));
        run(&mut s, Command::Next, at(0)); // cycle prep
        run(&mut s, Command::Next, at(0)); // working, 30m
        s
    }

    fn status_at(state: &State, mins: i64) -> BarStatus {
        status(&Live::now(Snapshot::of(state, at(mins))))
    }

    #[test]
    fn working_shows_the_clock_and_progress() {
        let st = status_at(&working(Some(6)), 10);
        assert_eq!(st.text, "20:00 · 1/6");
        assert_eq!(st.classes(), vec!["working"]);
        assert!(!st.needs_window);
    }

    #[test]
    fn overtime_is_flagged() {
        let st = status_at(&working(None), 33);
        assert_eq!(st.text, "+03:00 · 1");
        assert!(st.overtime);
        assert_eq!(st.classes(), vec!["working", "overtime"]);
    }

    #[test]
    fn forms_need_the_window() {
        let mut s = working(Some(2));
        run(&mut s, Command::Next, at(30)); // review
        let st = status_at(&s, 30);
        assert_eq!(st.text, "Review · 1/2");
        assert!(st.needs_window);
        assert_eq!(st.classes(), vec!["cycle_review", "needs-input"]);
    }

    #[test]
    fn paused_break() {
        let mut s = working(Some(2));
        run(&mut s, Command::Next, at(30)); // review
        run(&mut s, Command::Next, at(30)); // break, 10m
        run(&mut s, Command::Pause, at(32));
        let st = status_at(&s, 40);
        assert_eq!(st.text, "⏸ Break 08:00");
        assert_eq!(st.classes(), vec!["break", "paused"]);
    }
}
