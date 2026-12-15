use std::time::Duration;

use chrono::{TimeDelta, TimeZone, Utc};
use spotter_core::config::{Config, Settings};
use spotter_core::judge::{self, Brief, JudgeConfig, Span, Status, VerdictView};
use spotter_core::state::Timestamp;

fn t(min: i64, sec: i64) -> Timestamp {
    Utc.with_ymd_and_hms(2026, 12, 15, 10, 0, 0).unwrap() + TimeDelta::minutes(min) + TimeDelta::seconds(sec)
}

fn span(app: &str, title: &str, from: (i64, i64), to: (i64, i64)) -> Span {
    Span { app: app.into(), title: title.into(), start: t(from.0, from.1), end: t(to.0, to.1) }
}

#[test]
fn summarize_groups_clips_and_sorts() {
    let spans = vec![
        span("Code", "state.rs — spotter", (0, 0), (2, 0)),
        span("firefox", "YouTube", (2, 0), (3, 0)),
        span("Code", "state.rs — spotter", (3, 0), (6, 0)),
    ];
    // Window starts at 1:00, so the first span counts for one minute.
    let rows = judge::summarize(&spans, t(1, 0), t(6, 0), 10);
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].app.as_str(), rows[0].secs), ("Code", 4 * 60));
    assert_eq!((rows[1].app.as_str(), rows[1].secs), ("firefox", 60));

    let table = judge::table(&rows);
    assert!(table.contains("| Code | state.rs — spotter | 4.0 |"), "{table}");
    assert!(table.contains("| firefox | YouTube | 1.0 |"), "{table}");
}

#[test]
fn summarize_folds_the_tail_into_other() {
    let spans: Vec<Span> =
        (0..6).map(|i| span("firefox", &format!("tab {i}"), (i, 0), (i, 30 + i))).collect();
    let rows = judge::summarize(&spans, t(0, 0), t(10, 0), 3);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2].app, "(other)");
    assert_eq!(rows[2].title, "4 more windows");
    assert_eq!(rows.iter().map(|r| r.secs).sum::<i64>(), (0..6).map(|i| 30 + i).sum::<i64>());
}

#[test]
fn titles_are_cleaned_for_the_table() {
    let long = "x".repeat(200);
    let spans = vec![span("a|b", &format!("one\ntwo | {long}"), (0, 0), (1, 0))];
    let rows = judge::summarize(&spans, t(0, 0), t(1, 0), 10);
    assert_eq!(rows[0].app, "a b");
    assert!(rows[0].title.starts_with("one two x"));
    assert!(rows[0].title.ends_with('…'));
    assert_eq!(rows[0].title.chars().count(), 80);
}

#[test]
fn by_app_adds_up_per_app() {
    let spans = vec![
        span("Code", "a", (0, 0), (2, 0)),
        span("firefox", "b", (2, 0), (3, 0)),
        span("Code", "c", (3, 0), (4, 0)),
    ];
    assert_eq!(judge::by_app(&spans, t(0, 0), t(4, 0)), vec![("Code".into(), 180), ("firefox".into(), 60)]);
}

#[test]
fn parses_verdicts_in_wrappers() {
    let plain = r#"{"reason":"All Code.","status":"on_track","message":"Nice, keep going."}"#;
    assert_eq!(judge::parse_verdict(plain).unwrap().status, Status::OnTrack);

    let fenced = format!("Here you go:\n```json\n{plain}\n```");
    assert_eq!(judge::parse_verdict(&fenced).unwrap().message, "Nice, keep going.");

    let thinking = format!("<think>maybe {{\"status\": 1}}</think>\n{plain}");
    assert_eq!(judge::parse_verdict(&thinking).unwrap().reason, "All Code.");

    assert!(judge::parse_verdict(r#"{"status":"bored","message":"x","reason":"y"}"#).is_err());
    assert!(judge::parse_verdict("no json here").is_err());
    assert!(judge::parse_verdict(r#"{"status":"stuck","message":"  ","reason":"y"}"#).is_err());
}

#[test]
fn base_url_accepts_what_people_paste() {
    let at = |endpoint: &str| JudgeConfig { endpoint: endpoint.into(), ..JudgeConfig::default() }.base_url();
    assert_eq!(at("http://localhost:11434"), "http://localhost:11434/v1");
    assert_eq!(at("http://localhost:11434/"), "http://localhost:11434/v1");
    assert_eq!(at("http://localhost:11434/v1/"), "http://localhost:11434/v1");
    assert_eq!(at("https://api.openai.com/v1/chat/completions"), "https://api.openai.com/v1");
    assert_eq!(at("https://openrouter.ai/api/v1"), "https://openrouter.ai/api/v1");
}

#[test]
fn judge_config_validates_when_enabled() {
    let mut judge = JudgeConfig { enabled: true, ..JudgeConfig::default() };
    assert!(judge.validate().is_ok());
    judge.endpoint = "localhost:11434".into();
    assert!(judge.validate().is_err());
    judge.endpoint = "http://localhost:11434".into();
    judge.interval = Duration::from_secs(30);
    assert!(judge.validate().is_err());
    // Off: a half-typed endpoint is fine.
    let off = JudgeConfig { endpoint: "local".into(), ..JudgeConfig::default() };
    assert!(off.validate().is_ok());
}

#[test]
fn settings_are_written_into_the_file_keeping_the_rest() {
    let original = r#"default_cycles = 4

# my notes
[durations]
work = "25m"   # pomodoro-ish
break = "5m"

[[questions.cycle_prep]]
id = "target"
prompt = "Target?"
"#;
    let mut settings = Settings::parse(original).unwrap();
    assert_eq!(settings.default_cycles, Some(4));
    assert_eq!(settings.work_secs, 25 * 60);
    assert!(!settings.judge.enabled);

    settings.default_cycles = None;
    settings.work_secs = 50 * 60;
    settings.judge = JudgeConfig {
        enabled: true,
        model: "qwen3:8b".into(),
        api_key: Some("  ".into()),
        interval: Duration::from_secs(10 * 60),
        ..JudgeConfig::default()
    };
    let text = settings.write_into(original).unwrap();
    assert!(text.contains("# my notes"), "{text}");
    assert!(text.contains("# pomodoro-ish"), "{text}");
    assert!(text.contains(r#"prompt = "Target?""#), "{text}");
    assert!(!text.contains("default_cycles"), "{text}");
    assert!(!text.contains("api_key"), "a blank key isn't written: {text}");

    let back = Settings::parse(&text).unwrap();
    assert_eq!(back.default_cycles, None);
    assert_eq!(back.work_secs, 50 * 60);
    assert_eq!(back.break_secs, 5 * 60);
    assert!(back.judge.enabled);
    assert_eq!(back.judge.model, "qwen3:8b");
    assert_eq!(back.judge.interval, Duration::from_secs(600));
    // The session config still loads, questions intact.
    assert_eq!(Config::parse(&text).unwrap().questions.cycle_prep[0].prompt, "Target?");
}

#[test]
fn settings_write_into_an_empty_file() {
    let settings = Settings::parse("").unwrap();
    let text = settings.write_into("").unwrap();
    assert_eq!(Settings::parse(&text).unwrap(), settings);
}

#[test]
fn brief_lists_plan_activity_and_earlier_notes() {
    let brief = Brief {
        session: vec![("What am I trying to accomplish?".into(), "Ship the judge".into())],
        cycle: vec![("What am I trying to accomplish this cycle?".into(), "Write the prompt".into())],
        cycle_no: 2,
        planned_cycles: Some(6),
        worked_secs: 10 * 60,
        planned_secs: 30 * 60,
        window_secs: 5 * 60,
        recent: judge::summarize(&[span("Code", "judge.rs", (0, 0), (5, 0))], t(0, 0), t(5, 0), 12),
        earlier: vec![("Code".into(), 300)],
        previous: vec![VerdictView {
            at: t(0, 0),
            status: Status::OnTrack,
            message: "Good start.".into(),
            reason: "r".into(),
        }],
    };
    let prompt = brief.prompt();
    for needle in [
        "- What am I trying to accomplish? Ship the judge",
        "Cycle 2 of 6 plan:",
        "- What am I trying to accomplish this cycle? Write the prompt",
        "Time: 10 of 30 minutes worked.",
        "during the last 5 minutes",
        "| Code | judge.rs | 5.0 |",
        "Earlier this cycle, by app: Code 5.0 min.",
        "- On track: Good start.",
    ] {
        assert!(prompt.contains(needle), "missing {needle:?} in:\n{prompt}");
    }
    let body = brief.request("llama3.2", true);
    assert_eq!(body["response_format"]["json_schema"]["schema"], judge::schema());
    assert!(brief.request("llama3.2", false).get("response_format").is_none());
}
