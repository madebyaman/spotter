use std::path::PathBuf;

use chrono::{TimeDelta, TimeZone, Utc};
use spotter_client::{Client, ClientError};
use spotter_core::config::Config;
use spotter_core::state::{self, Command, Event, EventKind, Phase, State};
use spotterd::server::{self, Daemon};
use spotterd::store::Store;

fn run(state: &mut State, log: &mut Vec<Event>, cmd: Command, at: chrono::DateTime<Utc>) {
    let events = state::handle(state, &cmd, at).unwrap();
    for e in &events {
        state::apply(state, e);
    }
    log.extend(events);
}

#[test]
fn store_restores_open_session_and_projects_tables() {
    let mut store = Store::open_in_memory().unwrap();
    let mut state = State::default();
    let mut log = vec![];
    let t0 = Utc.with_ymd_and_hms(2026, 1, 5, 9, 0, 0).unwrap();
    let start = Command::Start { session_id: "s1".into(), config: Config::default(), planned_cycles: Some(2) };
    run(&mut state, &mut log, start, t0);
    run(&mut state, &mut log, Command::Answer { question_id: "goal".into(), value: "ship".into() }, t0);
    run(&mut state, &mut log, Command::Next, t0);
    run(&mut state, &mut log, Command::Next, t0);
    run(&mut state, &mut log, Command::Next, t0 + TimeDelta::minutes(33));
    run(&mut state, &mut log, Command::Answer { question_id: "completed".into(), value: "yes".into() }, t0);
    run(&mut state, &mut log, Command::Answer { question_id: "completed".into(), value: "half".into() }, t0);
    run(&mut state, &mut log, Command::Next, t0 + TimeDelta::minutes(35));
    store.append("s1", &log).unwrap();

    let restored = State::replay(&store.open_session_events().unwrap());
    assert_eq!(restored, state);
    assert_eq!(restored.phase(), Phase::Break);

    let conn = store.connection();
    let (status, worked): (String, i64) = conn
        .query_row("SELECT status, worked_secs FROM cycles WHERE session_id='s1' AND idx=1", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!((status.as_str(), worked), ("break", 33 * 60));
    let (value, n): (String, i64) = conn
        .query_row("SELECT value, (SELECT count(*) FROM answers) FROM answers WHERE question_id='completed'", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!((value.as_str(), n), ("half", 2), "revisions update in place");

    // Finish the session: nothing left to restore.
    let mut more = vec![];
    run(&mut state, &mut more, Command::End, t0 + TimeDelta::minutes(40));
    run(&mut state, &mut more, Command::Next, t0 + TimeDelta::minutes(45));
    store.append("s1", &more).unwrap();
    assert!(store.open_session_events().unwrap().is_empty());
    let (status, done): (String, i64) = store
        .connection()
        .query_row("SELECT status, completed_cycles FROM sessions WHERE id='s1'", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    assert_eq!((status.as_str(), done), ("completed", 1));
}

#[test]
fn store_survives_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested/spotter.db");
    let start = Command::Start { session_id: "s1".into(), config: Config::default(), planned_cycles: None };
    let events = state::handle(&State::default(), &start, Utc::now()).unwrap();
    Store::open(&path).unwrap().append("s1", &events).unwrap();
    assert_eq!(Store::open(&path).unwrap().open_session_events().unwrap(), events);
}

struct TestDaemon {
    _dir: tempfile::TempDir,
    socket: PathBuf,
    db: PathBuf,
    config: PathBuf,
}

impl TestDaemon {
    fn new() -> TestDaemon {
        let dir = tempfile::tempdir().unwrap();
        TestDaemon {
            socket: dir.path().join("s.sock"),
            db: dir.path().join("spotter.db"),
            config: dir.path().join("config.toml"),
            _dir: dir,
        }
    }

    /// Starts a daemon on its own runtime thread; returns the runtime to stop it.
    fn spawn(&self) -> tokio::runtime::Runtime {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (socket, db, config) = (self.socket.clone(), self.db.clone(), self.config.clone());
        rt.block_on(async {
            let daemon = Daemon::new(Store::open(&db).unwrap(), config).unwrap();
            let listener = server::bind(&socket).unwrap();
            let handle = server::spawn(daemon);
            tokio::spawn(server::serve(listener, handle));
        });
        rt
    }

    fn client(&self) -> Client {
        Client::connect_to(&self.socket).unwrap()
    }
}

#[test]
fn end_to_end_over_the_socket() {
    let d = TestDaemon::new();
    std::fs::write(&d.config, "[durations]\nwork = \"25m\"\n").unwrap();
    let rt = d.spawn();
    let mut c = d.client();

    assert_eq!(c.status().unwrap().phase, Phase::Idle);
    assert!(matches!(c.next(), Err(ClientError::Daemon(m)) if m.contains("no session")));

    // A second client subscribes and sees the first client's changes.
    let (snap, mut updates) = d.client().subscribe().unwrap();
    assert_eq!(snap.phase, Phase::Idle);

    let snap = c.start(Some(1)).unwrap();
    assert_eq!(snap.phase, Phase::SessionPrep);
    assert_eq!(snap.session.as_ref().unwrap().planned_cycles, Some(1));
    let update = updates.next().unwrap().unwrap();
    assert!(matches!(update.events[0].kind, EventKind::SessionStarted { .. }));

    c.answer("goal", "test the daemon").unwrap();
    c.next().unwrap();
    let snap = c.next().unwrap();
    assert_eq!(snap.phase, Phase::Working);
    let timer = snap.session.unwrap().timer.unwrap();
    assert_eq!(timer.planned_secs, 25 * 60, "config file is honored");

    // Raw protocol errors don't kill the connection.
    {
        use std::io::{BufRead, BufReader, Write};
        let mut raw = std::os::unix::net::UnixStream::connect(&d.socket).unwrap();
        raw.write_all(b"not json\n{\"cmd\":\"status\"}\n").unwrap();
        let mut lines = BufReader::new(raw).lines();
        assert!(lines.next().unwrap().unwrap().contains("\"type\":\"error\""));
        assert!(lines.next().unwrap().unwrap().contains("\"phase\":\"working\""));
    }

    // Restart the daemon mid-cycle: the session is restored from SQLite.
    drop(c);
    drop(updates);
    drop(rt);
    let rt = d.spawn();
    let mut c = d.client();
    let snap = c.status().unwrap();
    assert_eq!(snap.phase, Phase::Working);
    assert_eq!(snap.session.as_ref().unwrap().timer.as_ref().unwrap().started_at, timer.started_at);

    c.next().unwrap();
    assert_eq!(c.next().unwrap().phase, Phase::SessionDebrief);
    assert_eq!(c.next().unwrap().phase, Phase::Idle);
    drop(rt);
}

#[test]
fn refuses_to_start_twice_on_the_same_socket() {
    let d = TestDaemon::new();
    let _rt = d.spawn();
    let err = server::bind(&d.socket).unwrap_err().to_string();
    assert!(err.contains("already running"), "{err}");
}

#[test]
fn replaces_a_stale_socket() {
    let d = TestDaemon::new();
    drop(std::os::unix::net::UnixListener::bind(&d.socket).unwrap()); // leaves the file behind
    assert!(d.socket.exists());
    let _rt = d.spawn();
    assert_eq!(d.client().status().unwrap().phase, Phase::Idle);
}

#[test]
fn bad_config_fails_start_without_breaking_the_daemon() {
    let d = TestDaemon::new();
    std::fs::write(&d.config, "[durations]\nwork = \"0s\"\n").unwrap();
    let _rt = d.spawn();
    let mut c = d.client();
    assert!(matches!(c.start(None), Err(ClientError::Daemon(m)) if m.contains("durations.work")));
    std::fs::write(&d.config, "").unwrap();
    assert_eq!(c.start(None).unwrap().phase, Phase::SessionPrep);
}
