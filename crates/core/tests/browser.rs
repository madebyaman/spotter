use chrono::{TimeDelta, TimeZone, Utc};
use spotter_core::browser::{self, BrowserConfig, Tab};
use spotter_core::judge::ActiveWindow;
use spotter_core::state::Phase;

#[test]
fn defaults_block_youtube_and_reddit() {
    assert_eq!(BrowserConfig::parse("").unwrap().block, ["youtube.com", "reddit.com"]);
    assert_eq!(BrowserConfig::parse("[judge]\nenabled = false\n").unwrap(), BrowserConfig::default());
}

#[test]
fn block_list_is_normalized_and_checked() {
    let c = BrowserConfig::parse(
        "[browser]\nblock = [\"https://www.YouTube.com/feed\", \"*.reddit.com\", \"x.com:443\", \"reddit.com\"]\n",
    )
    .unwrap();
    assert_eq!(c.block, ["www.youtube.com", "reddit.com", "x.com"]);
    assert!(BrowserConfig::parse("[browser]\nblock = []\n").unwrap().block.is_empty());
    assert!(BrowserConfig::parse("[browser]\nblock = [\"not a domain\"]\n").is_err());
    assert!(BrowserConfig::parse("[browser]\nblock = [\"localhost\"]\n").is_err());
}

#[test]
fn blocks_only_while_working() {
    let c = BrowserConfig::default();
    for phase in [Phase::Idle, Phase::SessionPrep, Phase::CyclePrep, Phase::CycleReview, Phase::Break, Phase::SessionDebrief]
    {
        assert_eq!(c.view(phase, None), None, "{phase}");
    }
    let view = c.view(Phase::Working, Some("ship it".into())).unwrap();
    assert_eq!(view.block, ["youtube.com", "reddit.com"]);
    assert_eq!(view.target.as_deref(), Some("ship it"));
    assert_eq!(BrowserConfig { block: vec![] }.view(Phase::Working, None), None);
}

#[test]
fn host_of_urls() {
    assert_eq!(browser::host("https://www.youtube.com/watch?v=1"), Some("youtube.com"));
    assert_eq!(browser::host("http://user@localhost:8080/x"), Some("localhost"));
    assert_eq!(browser::host("https://docs.rs"), Some("docs.rs"));
    assert_eq!(browser::host("chrome://extensions"), None);
    assert_eq!(browser::host("file:///home"), None);
}

#[test]
fn tab_refines_browser_windows_only() {
    let now = Utc.with_ymd_and_hms(2026, 12, 16, 10, 0, 0).unwrap();
    let tab = Tab { url: "https://www.reddit.com/r/rust/".into(), title: "r/rust".into(), at: now };
    let chrome = ActiveWindow { app: "google-chrome".into(), title: "r/rust - Google Chrome".into() };
    let code = ActiveWindow { app: "Code".into(), title: "main.rs".into() };

    assert_eq!(browser::refine(chrome.clone(), Some(&tab), now).title, "r/rust · reddit.com");
    assert_eq!(browser::refine(code.clone(), Some(&tab), now), code);
    assert_eq!(browser::refine(chrome.clone(), None, now), chrome);
    // A stale report (Chrome closed, extension gone) is ignored.
    let later = now + browser::tab_ttl() + TimeDelta::seconds(1);
    assert_eq!(browser::refine(chrome.clone(), Some(&tab), later), chrome);

    assert!(browser::is_browser("Google Chrome"));
    assert!(browser::is_browser("Brave-browser"));
    assert!(!browser::is_browser("firefox"));
}
