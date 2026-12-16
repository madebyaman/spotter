use std::time::Duration;

use chrono::{TimeDelta, TimeZone, Utc};
use spotter_core::config::{Config, Settings};
use spotter_core::judge::{self, JudgeConfig, Span, Status};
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
