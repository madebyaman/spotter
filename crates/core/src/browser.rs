//! The browser extension's pure half: which sites to block while working, and how the
//! tab it reports refines the window the judge sees.
//!
//! The extension (`extension/`) reaches spotterd through `spotter-native-host`. It reports
//! the active tab ([`Tab`]) and blocks whatever the snapshot's [`BrowserView`] lists.
//!
//! ```toml
//! [browser]
//! block = ["youtube.com", "reddit.com"]   # subdomains included; [] blocks nothing
//! ```

use std::path::Path;

use chrono::TimeDelta;
use serde::{Deserialize, Serialize};

use crate::config::ConfigError;
use crate::judge::ActiveWindow;
use crate::state::{Phase, Timestamp};

/// `[browser]` in the config file. Read live by the daemon (like `[judge]`), so an edit
/// applies from the next work cycle, not the next session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrowserConfig {
    /// Sites blocked while working. Each covers its subdomains.
    pub block: Vec<String>,
}

impl Default for BrowserConfig {
    fn default() -> Self {
        BrowserConfig { block: vec!["youtube.com".into(), "reddit.com".into()] }
    }
}

impl BrowserConfig {
    /// The `[browser]` table of a config file; a missing file or table gives the defaults.
    pub fn load(path: &Path) -> Result<BrowserConfig, ConfigError> {
        match std::fs::read_to_string(path) {
            Ok(text) => BrowserConfig::parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BrowserConfig::default()),
            Err(source) => Err(ConfigError::Read { path: path.display().to_string(), source }),
        }
    }

    pub fn parse(text: &str) -> Result<BrowserConfig, ConfigError> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct File {
            browser: BrowserConfig,
        }
        let file: File =
            toml::from_str(text).map_err(|source| ConfigError::Parse { path: "<browser>".into(), source })?;
        let mut block = Vec::new();
        for entry in &file.browser.block {
            let domain = normalize_domain(entry)
                .ok_or_else(|| ConfigError::Invalid(format!("browser.block: `{entry}` isn't a domain")))?;
            if !block.contains(&domain) {
                block.push(domain);
            }
        }
        Ok(BrowserConfig { block })
    }

    /// What the extension should do now: block the listed sites while working (paused
    /// too: a pause is for stepping away), nothing otherwise.
    pub fn view(&self, phase: Phase, target: Option<String>) -> Option<BrowserView> {
        (phase == Phase::Working && !self.block.is_empty())
            .then(|| BrowserView { block: self.block.clone(), target })
    }
}

/// In snapshots while sites are blocked: the sites, and the cycle's target to show on the
/// page that replaces them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserView {
    pub block: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

/// `youtube.com` from `YouTube.com`, `https://www.youtube.com/watch`, `*.youtube.com` or
/// `youtube.com:443`; `None` if what's left isn't a host name.
pub fn normalize_domain(raw: &str) -> Option<String> {
    let mut s = raw.trim().to_ascii_lowercase();
    if let Some(i) = s.find("://") {
        s.drain(..i + 3);
    }
    if let Some(i) = s.find(['/', '?', '#']) {
        s.truncate(i);
    }
    if let Some(i) = s.rfind(':')
        && s[i + 1..].bytes().all(|b| b.is_ascii_digit())
    {
        s.truncate(i);
    }
    let s = s.trim_start_matches("*.").trim_matches('.');
    let valid = s.contains('.')
        && s.split('.').all(|label| {
            !label.is_empty() && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
    valid.then(|| s.to_string())
}

/// The host of an `http(s)` URL, without `www.`.
pub fn host(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?;
    let host = match host.rfind(':') {
        Some(i) if !host.ends_with(']') => &host[..i],
        _ => host,
    };
    let host = host.strip_prefix("www.").unwrap_or(host);
    (!host.is_empty()).then_some(host)
}

/// The active tab of the browser window last in front, as the extension reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tab {
    pub url: String,
    pub title: String,
    pub at: Timestamp,
}

/// A report older than this is ignored. The extension re-reports every 30 seconds.
pub fn tab_ttl() -> TimeDelta {
    TimeDelta::seconds(90)
}

/// Whether an app name or window class (Hyprland, macOS) is a Chromium browser, the ones
/// the extension runs in.
pub fn is_browser(app: &str) -> bool {
    let app = app.to_ascii_lowercase();
    ["chrome", "chromium", "brave", "vivaldi", "microsoft-edge", "microsoft edge", "opera"]
        .iter()
        .any(|name| app.contains(name))
}

/// The window the judge sees: a browser window in front gets the reported tab's title
/// and site in place of the window title (which has neither the site nor, for
/// some pages, anything telling).
pub fn refine(window: ActiveWindow, tab: Option<&Tab>, now: Timestamp) -> ActiveWindow {
    let Some(tab) = tab.filter(|t| now - t.at <= tab_ttl() && is_browser(&window.app)) else {
        return window;
    };
    let Some(site) = host(&tab.url) else { return window };
    let title = match tab.title.trim() {
        "" => site.to_string(),
        title => format!("{title} · {site}"),
    };
    ActiveWindow { app: window.app, title }
}
