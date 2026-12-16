//! SQLite persistence.
//!
//! `events` is the append-only source of truth: the open session is restored by replaying
//! it. `sessions`, `cycles` and `answers` are projections kept up to date in the same
//! transaction, so they're easy to query (stats, history, the future AI features).
//!
//! `activity` (which window was in front while working, when the judge is on) and
//! `verdicts` (what the judge said) sit beside them; they aren't events, so replay never
//! touches them. Nor is `notes` (the distraction inbox): parked thoughts belong to no
//! session and stay until cleared.

use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use spotter_core::judge::{Span, VerdictView};
use spotter_core::config::{Config, QuestionSet};
use spotter_core::protocol::Note;
use spotter_core::report::{Answer, CycleReport, Outcome, SessionReport};
use spotter_core::state::{Event, EventKind, Timestamp};

const SCHEMA_VERSION: i32 = 3;

const SCHEMA_V1: &str = r#"
CREATE TABLE sessions (
    id               TEXT PRIMARY KEY,
    started_at       TEXT NOT NULL,
    ended_at         TEXT,
    status           TEXT NOT NULL DEFAULT 'active',   -- active | completed | abandoned
    planned_cycles   INTEGER,
    completed_cycles INTEGER NOT NULL DEFAULT 0,
    config           TEXT NOT NULL                     -- config snapshot (JSON) used by this session
);

CREATE TABLE cycles (
    session_id        TEXT NOT NULL REFERENCES sessions(id),
    idx               INTEGER NOT NULL,                -- 1-based
    status            TEXT NOT NULL DEFAULT 'prep',    -- prep | working | review | break | done | abandoned
    prep_started_at   TEXT NOT NULL,
    work_started_at   TEXT,
    work_ended_at     TEXT,
    planned_work_secs INTEGER,
    worked_secs       INTEGER,                         -- excludes pauses, includes overtime
    work_paused_secs  INTEGER,
    break_started_at  TEXT,
    break_ended_at    TEXT,
    planned_break_secs INTEGER,
    break_secs        INTEGER,
    PRIMARY KEY (session_id, idx)
);

CREATE TABLE answers (
    session_id   TEXT NOT NULL REFERENCES sessions(id),
    question_set TEXT NOT NULL,                        -- session_prep | cycle_prep | cycle_review | session_debrief
    cycle        INTEGER NOT NULL DEFAULT 0,           -- 0 for session-level questions
    question_id  TEXT NOT NULL,
    prompt       TEXT NOT NULL,                        -- as asked
    value        TEXT NOT NULL,
    answered_at  TEXT NOT NULL,                        -- last revision
    PRIMARY KEY (session_id, question_set, cycle, question_id)
);

CREATE TABLE events (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    at         TEXT NOT NULL,
    kind       TEXT NOT NULL,
    payload    TEXT NOT NULL                           -- full event JSON
);
CREATE INDEX events_by_session ON events(session_id, id);
"#;

const SCHEMA_V2: &str = r#"
CREATE TABLE activity (
    session_id TEXT NOT NULL REFERENCES sessions(id),
    cycle      INTEGER NOT NULL,
    app        TEXT NOT NULL,
    title      TEXT NOT NULL,
    started_at TEXT NOT NULL,
    ended_at   TEXT NOT NULL
);
CREATE INDEX activity_by_cycle ON activity(session_id, cycle, started_at);

CREATE TABLE verdicts (
    session_id TEXT NOT NULL REFERENCES sessions(id),
    cycle      INTEGER NOT NULL,
    at         TEXT NOT NULL,
    status     TEXT NOT NULL,                          -- on_track | stuck | distracted
    message    TEXT NOT NULL,
    reason     TEXT NOT NULL
);
CREATE INDEX verdicts_by_cycle ON verdicts(session_id, cycle, at);
"#;

const SCHEMA_V3: &str = r#"
CREATE TABLE notes (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    text       TEXT NOT NULL,
    created_at TEXT NOT NULL,
    session_id TEXT,                                   -- where it was parked, if in a session
    cycle      INTEGER
);
"#;

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        Store::init(conn)
    }

    pub fn open_in_memory() -> Result<Store> {
        Store::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Store> {
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let version: i32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version > SCHEMA_VERSION {
            anyhow::bail!("database schema v{version} is newer than this spotterd (v{SCHEMA_VERSION})");
        }
        if version < 1 {
            conn.execute_batch(SCHEMA_V1)?;
            conn.pragma_update(None, "user_version", 1)?;
        }
        if version < 2 {
            conn.execute_batch(SCHEMA_V2)?;
            conn.pragma_update(None, "user_version", 2)?;
        }
        if version < 3 {
            conn.execute_batch(SCHEMA_V3)?;
            conn.pragma_update(None, "user_version", 3)?;
        }
        Ok(Store { conn })
    }

    /// Append events for `session_id` and update the projections, atomically.
    pub fn append(&mut self, session_id: &str, events: &[Event]) -> Result<()> {
        let tx = self.conn.transaction()?;
        for event in events {
            project(&tx, session_id, event)?;
            tx.execute(
                "INSERT INTO events (session_id, at, kind, payload) VALUES (?1, ?2, ?3, ?4)",
                params![session_id, ts(event), event.kind.name(), serde_json::to_string(event)?],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Events of the most recent session that hasn't ended, for replay on startup.
    pub fn open_session_events(&self) -> Result<Vec<Event>> {
        let Some(id): Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM sessions WHERE ended_at IS NULL ORDER BY started_at DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?
        else {
            return Ok(vec![]);
        };
        let mut stmt = self.conn.prepare("SELECT payload FROM events WHERE session_id = ?1 ORDER BY id")?;
        let rows = stmt.query_map([&id], |r| r.get::<_, String>(0))?;
        rows.map(|payload| Ok(serde_json::from_str(&payload?)?)).collect()
    }

    /// Record a stretch of time with one window in front.
    pub fn add_span(&self, session_id: &str, cycle: u32, span: &Span) -> Result<()> {
        self.conn.execute(
            "INSERT INTO activity (session_id, cycle, app, title, started_at, ended_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![session_id, cycle, span.app, span.title, span.start.to_rfc3339(), span.end.to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn spans(&self, session_id: &str, cycle: u32) -> Result<Vec<Span>> {
        let mut stmt = self.conn.prepare(
            "SELECT app, title, started_at, ended_at FROM activity
             WHERE session_id = ?1 AND cycle = ?2 ORDER BY started_at",
        )?;
        let rows = stmt.query_map(params![session_id, cycle], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
        })?;
        rows.map(|row| {
            let (app, title, start, end) = row?;
            Ok(Span { app, title, start: parse_ts(&start)?, end: parse_ts(&end)? })
        })
        .collect()
    }

    pub fn add_verdict(&self, session_id: &str, cycle: u32, verdict: &VerdictView) -> Result<()> {
        self.conn.execute(
            "INSERT INTO verdicts (session_id, cycle, at, status, message, reason) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                session_id,
                cycle,
                verdict.at.to_rfc3339(),
                serde_json::to_value(verdict.status)?.as_str().unwrap_or_default(),
                verdict.message,
                verdict.reason
            ],
        )?;
        Ok(())
    }

    pub fn verdicts(&self, session_id: &str, cycle: u32) -> Result<Vec<VerdictView>> {
        let mut stmt = self.conn.prepare(
            "SELECT at, status, message, reason FROM verdicts WHERE session_id = ?1 AND cycle = ?2 ORDER BY at",
        )?;
        let rows = stmt.query_map(params![session_id, cycle], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
        })?;
        rows.map(|row| {
            let (at, status, message, reason) = row?;
            Ok(VerdictView {
                at: parse_ts(&at)?,
                status: serde_json::from_value(serde_json::Value::String(status))?,
                message,
                reason,
            })
        })
        .collect()
    }

    pub fn add_note(&self, text: &str, at: Timestamp, session_id: Option<&str>, cycle: Option<u32>) -> Result<()> {
        self.conn.execute(
            "INSERT INTO notes (text, created_at, session_id, cycle) VALUES (?1, ?2, ?3, ?4)",
            params![text, at.to_rfc3339(), session_id, cycle],
        )?;
        Ok(())
    }

    /// The parked thoughts, oldest first.
    pub fn notes(&self) -> Result<Vec<Note>> {
        let mut stmt = self.conn.prepare("SELECT id, text, created_at, cycle FROM notes ORDER BY id")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<u32>>(3)?))
        })?;
        rows.map(|row| {
            let (id, text, at, cycle) = row?;
            Ok(Note { id, text, at: parse_ts(&at)?, cycle })
        })
        .collect()
    }

    /// Clear one note, or all of them.
    pub fn clear_notes(&self, id: Option<i64>) -> Result<()> {
        match id {
            Some(id) => self.conn.execute("DELETE FROM notes WHERE id = ?1", [id])?,
            None => self.conn.execute("DELETE FROM notes", [])?,
        };
        Ok(())
    }

    /// Sessions started in `[from, to)`, oldest first, with their cycles, answers and
    /// verdict counts.
    pub fn history(&self, from: Timestamp, to: Timestamp) -> Result<Vec<SessionReport>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, started_at, ended_at, status, planned_cycles, config FROM sessions
             WHERE started_at >= ?1 AND started_at < ?2 ORDER BY started_at",
        )?;
        let rows = stmt
            .query_map(params![from.to_rfc3339(), to.to_rfc3339()], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<u32>>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter()
            .map(|(id, started, ended, status, planned_cycles, config)| {
                let config: Option<Config> = serde_json::from_str(&config).ok();
                self.session_report(id, &started, ended.as_deref(), status, planned_cycles, config.as_ref())
            })
            .collect()
    }

    fn session_report(
        &self,
        id: String,
        started: &str,
        ended: Option<&str>,
        status: String,
        planned_cycles: Option<u32>,
        config: Option<&Config>,
    ) -> Result<SessionReport> {
        let first = |set: QuestionSet| config.and_then(|c| c.questions.get(set).first().cloned());
        // Answers by (set, cycle), in the config's question order.
        let order = |set: QuestionSet, qid: &str| {
            config.and_then(|c| c.questions.get(set).iter().position(|q| q.id == qid)).unwrap_or(usize::MAX)
        };
        let mut stmt = self.conn.prepare(
            "SELECT question_set, cycle, question_id, prompt, value FROM answers WHERE session_id = ?1",
        )?;
        let mut answers: Vec<(QuestionSet, u32, usize, String, Answer)> = stmt
            .query_map([&id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?))
            })?
            .filter_map(|row| {
                let (set, cycle, qid, prompt, value) = row.ok()?;
                let set: QuestionSet = serde_json::from_value(serde_json::Value::String(set)).ok()?;
                let value = value.trim().to_string();
                (!value.is_empty()).then(|| (set, cycle, order(set, &qid), qid, Answer { prompt, value }))
            })
            .collect();
        answers.sort_by_key(|(set, cycle, ix, ..)| (*set, *cycle, *ix));
        let of = |set: QuestionSet, cycle: u32| -> Vec<Answer> {
            answers.iter().filter(|a| a.0 == set && a.1 == cycle).map(|a| a.4.clone()).collect()
        };
        let value_of = |set: QuestionSet, cycle: u32| -> Option<String> {
            let q = first(set)?;
            answers.iter().find(|a| a.0 == set && a.1 == cycle && a.3 == q.id).map(|a| a.4.value.clone())
        };

        let mut stmt = self.conn.prepare(
            "SELECT idx, status, prep_started_at, work_started_at, worked_secs, planned_work_secs
             FROM cycles WHERE session_id = ?1 ORDER BY idx",
        )?;
        let cycles = stmt
            .query_map([&id], |r| {
                Ok((
                    r.get::<_, u32>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<u64>>(4)?,
                    r.get::<_, Option<u64>>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let review_q = first(QuestionSet::CycleReview);
        let cycles = cycles
            .into_iter()
            .map(|(idx, status, prep, work, worked_secs, planned_secs)| {
                let outcome_label = value_of(QuestionSet::CycleReview, idx);
                let outcome = review_q.as_ref().zip(outcome_label.as_deref()).and_then(|(q, a)| Outcome::of(&q.options, a));
                let mut verdicts = spotter_core::report::VerdictCounts::default();
                for v in self.verdicts(&id, idx)? {
                    verdicts.add(v.status);
                }
                Ok(CycleReport {
                    idx,
                    status,
                    prep_started_at: parse_ts(&prep)?,
                    work_started_at: work.as_deref().map(parse_ts).transpose()?,
                    worked_secs,
                    planned_secs,
                    target: value_of(QuestionSet::CyclePrep, idx),
                    outcome,
                    outcome_label,
                    prep: of(QuestionSet::CyclePrep, idx),
                    review: of(QuestionSet::CycleReview, idx),
                    verdicts,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(SessionReport {
            goal: value_of(QuestionSet::SessionPrep, 0),
            summary: value_of(QuestionSet::SessionDebrief, 0),
            prep: of(QuestionSet::SessionPrep, 0),
            debrief: of(QuestionSet::SessionDebrief, 0),
            id,
            started_at: parse_ts(started)?,
            ended_at: ended.map(parse_ts).transpose()?,
            status,
            planned_cycles,
            cycles,
        })
    }

    /// Delete a session and everything recorded in it; its parked thoughts stay, unlinked.
    pub fn delete_session(&mut self, id: &str) -> Result<()> {
        let tx = self.conn.transaction()?;
        for table in ["activity", "verdicts", "answers", "cycles", "events"] {
            tx.execute(&format!("DELETE FROM {table} WHERE session_id = ?1"), [id])?;
        }
        tx.execute("UPDATE notes SET session_id = NULL, cycle = NULL WHERE session_id = ?1", [id])?;
        tx.execute("DELETE FROM sessions WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }
}

fn parse_ts(text: &str) -> Result<Timestamp> {
    Ok(chrono::DateTime::parse_from_rfc3339(text)?.with_timezone(&chrono::Utc))
}

fn ts(event: &Event) -> String {
    event.at.to_rfc3339()
}

fn project(tx: &Transaction, session: &str, event: &Event) -> Result<()> {
    use EventKind as E;
    let at = ts(event);
    let cycle_status = |idx: u32, status: &str| -> rusqlite::Result<usize> {
        tx.execute(
            "UPDATE cycles SET status = ?3 WHERE session_id = ?1 AND idx = ?2",
            params![session, idx, status],
        )
    };
    match &event.kind {
        E::SessionStarted { session_id, config, planned_cycles } => {
            tx.execute(
                "INSERT INTO sessions (id, started_at, planned_cycles, config) VALUES (?1, ?2, ?3, ?4)",
                params![session_id, at, planned_cycles, serde_json::to_string(config)?],
            )?;
        }
        E::PlannedCyclesSet { planned_cycles } => {
            tx.execute("UPDATE sessions SET planned_cycles = ?2 WHERE id = ?1", params![session, planned_cycles])?;
        }
        // Keep the session's config snapshot current; the config stores durations in
        // humantime form ("25m"), so write them the same way.
        E::DurationsSet { work_secs, break_secs } => {
            let fmt = |secs: u64| humantime::format_duration(std::time::Duration::from_secs(secs)).to_string();
            tx.execute(
                "UPDATE sessions SET config = json_set(config, '$.durations.work', ?2, '$.durations.break', ?3)
                 WHERE id = ?1",
                params![session, fmt(*work_secs), fmt(*break_secs)],
            )?;
        }
        E::AnswerRecorded { set, cycle, question_id, prompt, value } => {
            tx.execute(
                "INSERT INTO answers (session_id, question_set, cycle, question_id, prompt, value, answered_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT (session_id, question_set, cycle, question_id)
                 DO UPDATE SET prompt = excluded.prompt, value = excluded.value, answered_at = excluded.answered_at",
                params![session, set.as_str(), cycle.unwrap_or(0), question_id, prompt, value, at],
            )?;
        }
        E::CyclePrepStarted { cycle } => {
            tx.execute(
                "INSERT INTO cycles (session_id, idx, prep_started_at) VALUES (?1, ?2, ?3)",
                params![session, cycle, at],
            )?;
        }
        E::WorkStarted { cycle, planned_secs } => {
            tx.execute(
                "UPDATE cycles SET status = 'working', work_started_at = ?3, planned_work_secs = ?4
                 WHERE session_id = ?1 AND idx = ?2",
                params![session, cycle, at, planned_secs],
            )?;
        }
        E::WorkEnded { cycle, worked_secs, paused_secs } => {
            tx.execute(
                "UPDATE cycles SET status = 'review', work_ended_at = ?3, worked_secs = ?4, work_paused_secs = ?5
                 WHERE session_id = ?1 AND idx = ?2",
                params![session, cycle, at, worked_secs, paused_secs],
            )?;
            tx.execute(
                "UPDATE sessions SET completed_cycles = completed_cycles + 1 WHERE id = ?1",
                params![session],
            )?;
        }
        E::BreakStarted { cycle, planned_secs } => {
            tx.execute(
                "UPDATE cycles SET status = 'break', break_started_at = ?3, planned_break_secs = ?4
                 WHERE session_id = ?1 AND idx = ?2",
                params![session, cycle, at, planned_secs],
            )?;
        }
        E::BreakEnded { cycle, break_secs, .. } => {
            tx.execute(
                "UPDATE cycles SET status = 'done', break_ended_at = ?3, break_secs = ?4
                 WHERE session_id = ?1 AND idx = ?2",
                params![session, cycle, at, break_secs],
            )?;
        }
        E::CycleAbandoned { cycle } => {
            cycle_status(*cycle, "abandoned")?;
        }
        E::DebriefStarted => {
            // A cycle reviewed without a break afterwards is complete.
            tx.execute(
                "UPDATE cycles SET status = 'done' WHERE session_id = ?1 AND status = 'review'",
                params![session],
            )?;
        }
        E::SessionEnded { abandoned, .. } => {
            tx.execute(
                "UPDATE sessions SET ended_at = ?2, status = ?3 WHERE id = ?1",
                params![session, at, if *abandoned { "abandoned" } else { "completed" }],
            )?;
        }
        E::Paused { .. } | E::Resumed { .. } | E::TimeUp { .. } | E::EndRequested => {}
    }
    Ok(())
}
