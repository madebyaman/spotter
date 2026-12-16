//! Reports: what got done, per session, per day and over a range. The daemon reads them
//! out of SQLite ([`SessionReport`]); everything here is pure aggregation over those, with
//! the local calendar passed in (`day_of`) so it stays clock- and timezone-free.
//!
//! Question roles follow the config by position, as [`crate::state::Session::target`]
//! does: the first session prep question is the goal, the first cycle prep question the
//! target, the first cycle review question the outcome (when it's a choice) and the first
//! debrief question the summary.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::judge::Status;
use crate::state::Timestamp;

/// How a cycle's target went, from the review's first (choice) question: its first option
/// is a hit, its last a miss, anything between partial ("yes" / "half" / "no").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Hit,
    Partial,
    Miss,
}

impl Outcome {
    pub fn of(options: &[String], answer: &str) -> Option<Outcome> {
        let ix = options.iter().position(|o| o.eq_ignore_ascii_case(answer.trim()))?;
        Some(match ix {
            0 => Outcome::Hit,
            ix if ix + 1 == options.len() => Outcome::Miss,
            _ => Outcome::Partial,
        })
    }

    /// Counts toward a hit rate: a partial is half.
    pub fn score(self) -> f32 {
        match self {
            Outcome::Hit => 1.0,
            Outcome::Partial => 0.5,
            Outcome::Miss => 0.0,
        }
    }
}

/// A question as asked and its answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub prompt: String,
    pub value: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerdictCounts {
    pub on_track: u32,
    pub stuck: u32,
    pub distracted: u32,
}

impl VerdictCounts {
    pub fn add(&mut self, status: Status) {
        match status {
            Status::OnTrack => self.on_track += 1,
            Status::Stuck => self.stuck += 1,
            Status::Distracted => self.distracted += 1,
        }
    }

    pub fn total(&self) -> u32 {
        self.on_track + self.stuck + self.distracted
    }

    fn merge(&mut self, other: &VerdictCounts) {
        self.on_track += other.on_track;
        self.stuck += other.stuck;
        self.distracted += other.distracted;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CycleReport {
    pub idx: u32,
    /// prep | working | review | break | done | abandoned
    pub status: String,
    pub prep_started_at: Timestamp,
    #[serde(default)]
    pub work_started_at: Option<Timestamp>,
    /// Excludes pauses, includes overtime. `None` until the work ends.
    #[serde(default)]
    pub worked_secs: Option<u64>,
    #[serde(default)]
    pub planned_secs: Option<u64>,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub outcome: Option<Outcome>,
    /// The outcome as answered ("half").
    #[serde(default)]
    pub outcome_label: Option<String>,
    #[serde(default)]
    pub prep: Vec<Answer>,
    #[serde(default)]
    pub review: Vec<Answer>,
    #[serde(default)]
    pub verdicts: VerdictCounts,
}

impl CycleReport {
    /// When it counts as happening: the start of its work, else of its prep.
    pub fn at(&self) -> Timestamp {
        self.work_started_at.unwrap_or(self.prep_started_at)
    }

    pub fn overtime_secs(&self) -> u64 {
        match (self.worked_secs, self.planned_secs) {
            (Some(w), Some(p)) => w.saturating_sub(p),
            _ => 0,
        }
    }

    fn worked(&self) -> bool {
        self.worked_secs.is_some_and(|s| s > 0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionReport {
    pub id: String,
    pub started_at: Timestamp,
    #[serde(default)]
    pub ended_at: Option<Timestamp>,
    /// active | completed | abandoned
    pub status: String,
    #[serde(default)]
    pub planned_cycles: Option<u32>,
    #[serde(default)]
    pub goal: Option<String>,
    /// The debrief's first answer ("What did I get done this session?").
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub prep: Vec<Answer>,
    #[serde(default)]
    pub debrief: Vec<Answer>,
    #[serde(default)]
    pub cycles: Vec<CycleReport>,
}

impl SessionReport {
    pub fn totals(&self) -> Totals {
        let mut t = Totals::default();
        t.add_session(self);
        t
    }

    pub fn is_active(&self) -> bool {
        self.ended_at.is_none()
    }

    /// The session as Markdown, for a standup or a journal.
    pub fn markdown(&self, day_label: &str) -> String {
        let mut out = String::new();
        let goal = self.goal.as_deref().unwrap_or("Session");
        let t = self.totals();
        let _ = writeln!(out, "## {goal}");
        let cycles = if t.cycles == 1 { "1 cycle".to_string() } else { format!("{} cycles", t.cycles) };
        let _ = writeln!(out, "{day_label} · {} focused · {cycles}{}", duration(t.worked_secs), t.hit_rate().map(|r| format!(" · {:.0}% of targets hit", r * 100.0)).unwrap_or_default());
        out.push('\n');
        for c in &self.cycles {
            let mark = match c.outcome {
                Some(Outcome::Hit) => "[x]",
                Some(Outcome::Partial) => "[~]",
                _ => "[ ]",
            };
            let target = c.target.as_deref().unwrap_or("(no target)");
            let mins = c.worked_secs.map(|s| format!(" ({})", duration(s))).unwrap_or_default();
            let _ = writeln!(out, "- {mark} {target}{mins}");
        }
        for a in &self.debrief {
            let _ = write!(out, "\n**{}**\n{}\n", a.prompt, a.value);
        }
        out
    }
}

/// Totals over any set of cycles.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Totals {
    pub worked_secs: u64,
    pub overtime_secs: u64,
    /// Cycles with work done.
    pub cycles: u32,
    pub sessions: u32,
    pub hits: u32,
    pub partials: u32,
    pub misses: u32,
    pub verdicts: VerdictCounts,
}

impl Totals {
    fn add_cycle(&mut self, c: &CycleReport) {
        if !c.worked() {
            return;
        }
        self.cycles += 1;
        self.worked_secs += c.worked_secs.unwrap_or(0);
        self.overtime_secs += c.overtime_secs();
        match c.outcome {
            Some(Outcome::Hit) => self.hits += 1,
            Some(Outcome::Partial) => self.partials += 1,
            Some(Outcome::Miss) => self.misses += 1,
            None => {}
        }
        self.verdicts.merge(&c.verdicts);
    }

    fn add_session(&mut self, s: &SessionReport) {
        let before = self.cycles;
        s.cycles.iter().for_each(|c| self.add_cycle(c));
        if self.cycles > before {
            self.sessions += 1;
        }
    }

    pub fn rated(&self) -> u32 {
        self.hits + self.partials + self.misses
    }

    /// Share of targets hit, a partial counting half. `None` with nothing rated.
    pub fn hit_rate(&self) -> Option<f32> {
        let rated = self.rated();
        (rated > 0).then(|| (self.hits as f32 + self.partials as f32 * 0.5) / rated as f32)
    }

    /// Share of judge check-ins that were on track.
    pub fn on_track_rate(&self) -> Option<f32> {
        let total = self.verdicts.total();
        (total > 0).then(|| self.verdicts.on_track as f32 / total as f32)
    }
}

/// Totals over many sessions, each cycle on the local day `day_of` puts it.
pub fn by_day(sessions: &[SessionReport], day_of: impl Fn(Timestamp) -> NaiveDate) -> BTreeMap<NaiveDate, Totals> {
    let mut days: BTreeMap<NaiveDate, Totals> = BTreeMap::new();
    for s in sessions {
        let mut seen = std::collections::BTreeSet::new();
        for c in s.cycles.iter().filter(|c| c.worked()) {
            let day = day_of(c.at());
            let t = days.entry(day).or_default();
            t.add_cycle(c);
            if seen.insert(day) {
                t.sessions += 1;
            }
        }
    }
    days
}

/// Totals over everything in `sessions`.
pub fn totals(sessions: &[SessionReport]) -> Totals {
    let mut t = Totals::default();
    sessions.iter().for_each(|s| t.add_session(s));
    t
}

/// Days in a row with work done, ending today (or yesterday, if today has none yet).
pub fn streak(days: &BTreeMap<NaiveDate, Totals>, today: NaiveDate) -> u32 {
    let worked = |d: NaiveDate| days.get(&d).is_some_and(|t| t.cycles > 0);
    let mut day = if worked(today) { today } else { today.pred_opt().unwrap_or(today) };
    let mut n = 0;
    while worked(day) {
        n += 1;
        day = match day.pred_opt() {
            Some(d) => d,
            None => break,
        };
    }
    n
}

/// Targets from the latest finished session that weren't fully hit, to pick up again.
pub fn carry_over(sessions: &[SessionReport]) -> Vec<&CycleReport> {
    let Some(last) = sessions.iter().filter(|s| !s.is_active() && s.totals().cycles > 0).max_by_key(|s| s.started_at)
    else {
        return vec![];
    };
    last.cycles
        .iter()
        .filter(|c| c.target.is_some() && matches!(c.outcome, Some(Outcome::Partial | Outcome::Miss)))
        .collect()
}

/// "1 h 05" / "25 min".
pub fn duration(secs: u64) -> String {
    let mins = (secs + 30) / 60;
    if mins >= 60 { format!("{} h {:02}", mins / 60, mins % 60) } else { format!("{mins} min") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    fn cycle(day: u32, worked_mins: u64, outcome: Option<Outcome>) -> CycleReport {
        let at = Utc.with_ymd_and_hms(2026, 12, day, 10, 0, 0).unwrap();
        CycleReport {
            idx: 1,
            status: "done".into(),
            prep_started_at: at,
            work_started_at: Some(at),
            worked_secs: Some(worked_mins * 60),
            planned_secs: Some(30 * 60),
            target: Some("t".into()),
            outcome,
            outcome_label: None,
            prep: vec![],
            review: vec![],
            verdicts: VerdictCounts::default(),
        }
    }

    fn session(cycles: Vec<CycleReport>) -> SessionReport {
        SessionReport {
            id: "s".into(),
            started_at: cycles[0].prep_started_at,
            ended_at: Some(cycles[0].prep_started_at),
            status: "completed".into(),
            planned_cycles: None,
            goal: None,
            summary: None,
            prep: vec![],
            debrief: vec![],
            cycles,
        }
    }

    #[test]
    fn totals_days_streak_and_carry_over() {
        let options: Vec<String> = ["yes", "half", "no"].map(String::from).to_vec();
        assert_eq!(Outcome::of(&options, "Half"), Some(Outcome::Partial));
        assert_eq!(Outcome::of(&options, "no"), Some(Outcome::Miss));

        let sessions = vec![
            session(vec![cycle(14, 30, Some(Outcome::Hit)), cycle(14, 40, Some(Outcome::Partial))]),
            session(vec![cycle(15, 30, Some(Outcome::Miss)), cycle(15, 0, None)]),
        ];
        let t = totals(&sessions);
        assert_eq!((t.cycles, t.sessions, t.worked_secs, t.overtime_secs), (3, 2, 100 * 60, 10 * 60));
        assert_eq!(t.hit_rate(), Some(0.5));

        let days = by_day(&sessions, |at| at.date_naive());
        assert_eq!(days.len(), 2);
        let day = |d| NaiveDate::from_ymd_opt(2026, 12, d).unwrap();
        assert_eq!(streak(&days, day(16)), 2);
        assert_eq!(streak(&days, day(17)), 0);

        assert_eq!(carry_over(&sessions).len(), 1);
    }
}
