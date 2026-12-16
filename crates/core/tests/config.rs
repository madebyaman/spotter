use std::time::Duration;

use spotter_core::config::Config;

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
