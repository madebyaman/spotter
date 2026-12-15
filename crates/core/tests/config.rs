use std::time::Duration;

use spotter_core::config::{Config, QuestionKind, QuestionSet};

#[test]
fn defaults_are_ultraworking() {
    let c = Config::default();
    assert_eq!(c.durations.work, Duration::from_secs(30 * 60));
    assert_eq!(c.durations.break_, Duration::from_secs(10 * 60));
    assert_eq!(c.default_cycles, None);
    for set in QuestionSet::ALL {
        assert!(!c.questions.get(set).is_empty(), "{set} has questions");
    }
    let energy = c.questions.cycle_prep.iter().find(|q| q.id == "energy").unwrap();
    assert_eq!(energy.kind, QuestionKind::Choice);
    c.validate().unwrap();
}

#[test]
fn empty_file_is_all_defaults() {
    assert_eq!(Config::parse("").unwrap(), Config::default());
}

#[test]
fn partial_config_overrides_only_what_it_sets() {
    let c = Config::parse(
        r#"
        default_cycles = 4
        [durations]
        work = "50m"

        [[questions.cycle_review]]
        id = "done"
        prompt = "Done?"
        kind = "choice"
        options = ["yes", "no"]
        "#,
    )
    .unwrap();
    assert_eq!(c.default_cycles, Some(4));
    assert_eq!(c.durations.work, Duration::from_secs(50 * 60));
    assert_eq!(c.durations.break_, Duration::from_secs(10 * 60));
    assert_eq!(c.questions.cycle_review.len(), 1);
    assert_eq!(c.questions.session_prep, Config::default().questions.session_prep);
}

#[test]
fn default_config_round_trips_through_toml() {
    let text = Config::default().to_toml();
    assert_eq!(Config::parse(&text).unwrap(), Config::default());
}

#[test]
fn invalid_configs_are_rejected() {
    let bad = [
        ("[durations]\nwork = \"0s\"", "work"),
        ("default_cycles = 0", "default_cycles"),
        ("[[questions.session_prep]]\nid = \"a\"\nprompt = \"A\"\nkind = \"choice\"", "no options"),
        ("[[questions.session_prep]]\nid = \"a\"\nprompt = \"A\"\n[[questions.session_prep]]\nid = \"a\"\nprompt = \"B\"", "duplicate"),
        ("[[questions.session_prep]]\nid = \"a\"\nprompt = \"A\"\noptions = [\"x\"]", "kind = \"choice\""),
        ("[durations]\nwork = \"soon\"", "invalid"),
    ];
    for (text, needle) in bad {
        let err = Config::parse(text).expect_err(text).to_string();
        assert!(err.contains(needle), "{text:?}: {err}");
    }
}
