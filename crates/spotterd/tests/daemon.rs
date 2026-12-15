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

/// A one-route-per-path fake of an OpenAI-compatible server. Returns its base URL.
fn fake_openai(routes: Vec<(&'static str, &'static str)>) -> String {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            let path = first.split_whitespace().nth(1).unwrap_or_default().to_string();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let (status, reply) = routes
                .iter()
                .find(|(p, _)| *p == path)
                .map_or(("404 Not Found", "{}"), |(_, reply)| ("200 OK", *reply));
            write!(
                stream,
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
        }
    });
    format!("http://{addr}")
}

#[test]
fn settings_round_trip_and_judge_check() {
    use spotter_core::judge::JudgeConfig;

    let d = TestDaemon::new();
    std::fs::write(&d.config, "# mine\n[durations]\nwork = \"25m\"\n").unwrap();
    let _rt = d.spawn();
    let mut c = d.client();

    let (mut settings, path) = c.settings().unwrap();
    assert_eq!(path, d.config.display().to_string());
    assert_eq!(settings.work_secs, 25 * 60);
    assert!(!settings.judge.enabled);

    // A judge that can't be reached is refused when checked, but saving doesn't need it.
    let server = fake_openai(vec![("/v1/models", r#"{"data":[{"id":"llama3.2:latest"},{"id":"qwen3:8b"}]}"#)]);
    let judge = JudgeConfig { enabled: true, endpoint: server.clone(), ..JudgeConfig::default() };
    let (ok, message) = c.check_judge(judge.clone()).unwrap();
    assert!(ok, "{message}");
    assert!(message.contains("llama3.2 is available"), "{message}");
    let (ok, message) = c.check_judge(JudgeConfig { model: "mistral".into(), ..judge.clone() }).unwrap();
    assert!(!ok && message.contains("Available: llama3.2:latest, qwen3:8b"), "{message}");
    let (ok, message) =
        c.check_judge(JudgeConfig { endpoint: "http://127.0.0.1:9".into(), ..judge.clone() }).unwrap();
    assert!(!ok && message.contains("can't reach"), "{message}");

    settings.judge = JudgeConfig { api_key: Some("sk-test".into()), ..judge };
    settings.default_cycles = Some(4);
    let (saved, _) = c.set_settings(settings.clone()).unwrap();
    assert_eq!(saved, settings);
    let text = std::fs::read_to_string(&d.config).unwrap();
    assert!(text.starts_with("# mine"), "{text}");
    assert!(text.contains("api_key = \"sk-test\""), "{text}");
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&d.config).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "a file with a key is private");
    }
    assert_eq!(c.settings().unwrap().0, settings);
    assert_eq!(c.start(None).unwrap().session.unwrap().planned_cycles, Some(4), "next session uses them");

    // Invalid settings are refused and the file is left alone.
    settings.judge.endpoint = "localhost".into();
    assert!(matches!(c.set_settings(settings), Err(ClientError::Daemon(m)) if m.contains("endpoint")));
    assert_eq!(std::fs::read_to_string(&d.config).unwrap(), text);
}
