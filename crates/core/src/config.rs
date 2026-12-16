//! `~/.config/spotter/config.toml`: durations and the question lists.
//!
//! Every field is optional; anything missing falls back to the Ultraworking defaults.
//!
//! ```toml
//! default_cycles = 6          # optional; `spot start --cycles N` overrides it
//!
//! [durations]
//! work = "30m"
//! break = "10m"
//!
//! [[questions.cycle_prep]]
//! id = "energy"
//! prompt = "Energy?"
//! kind = "choice"
//! options = ["high", "medium", "low"]
//! ```

use std::collections::HashSet;
use std::fmt;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Number of cycles planned when `start` doesn't give one. `None` = open-ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_cycles: Option<u32>,
    pub durations: Durations,
    pub questions: Questions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Durations {
    #[serde(with = "humantime_serde")]
    pub work: Duration,
    #[serde(rename = "break", with = "humantime_serde")]
    pub break_: Duration,
}

/// The four places in a session where Spotter asks questions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionSet {
    SessionPrep,
    CyclePrep,
    CycleReview,
    SessionDebrief,
}

impl QuestionSet {
    pub const ALL: [QuestionSet; 4] = [
        QuestionSet::SessionPrep,
        QuestionSet::CyclePrep,
        QuestionSet::CycleReview,
        QuestionSet::SessionDebrief,
    ];

    /// Cycle-level sets are answered once per cycle; the others once per session.
    pub fn is_per_cycle(self) -> bool {
        matches!(self, QuestionSet::CyclePrep | QuestionSet::CycleReview)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            QuestionSet::SessionPrep => "session_prep",
            QuestionSet::CyclePrep => "cycle_prep",
            QuestionSet::CycleReview => "cycle_review",
            QuestionSet::SessionDebrief => "session_debrief",
        }
    }
}

impl fmt::Display for QuestionSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Questions {
    pub session_prep: Vec<Question>,
    pub cycle_prep: Vec<Question>,
    pub cycle_review: Vec<Question>,
    pub session_debrief: Vec<Question>,
}

impl Questions {
    pub fn get(&self, set: QuestionSet) -> &[Question] {
        match set {
            QuestionSet::SessionPrep => &self.session_prep,
            QuestionSet::CyclePrep => &self.cycle_prep,
            QuestionSet::CycleReview => &self.cycle_review,
            QuestionSet::SessionDebrief => &self.session_debrief,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    /// Stable identifier. Answers are stored under it, together with the prompt text
    /// as it was when answered, so editing the config never rewrites history.
    pub id: String,
    pub prompt: String,
    #[serde(default)]
    pub kind: QuestionKind,
    /// Allowed answers for `kind = "choice"`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionKind {
    #[default]
    Text,
    Choice,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("could not read {path}: {source}")]
    Read { path: String, source: std::io::Error },
    #[error("invalid config {path}: {source}")]
    Parse { path: String, source: toml::de::Error },
    #[error("invalid config: {0}")]
    Invalid(String),
}

impl Config {
    /// Load from `path`; a missing file yields the defaults.
    pub fn load(path: &Path) -> Result<Config, ConfigError> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Config::default()),
            Err(source) => return Err(ConfigError::Read { path: path.display().to_string(), source }),
        };
        let config: Config = toml::from_str(&text)
            .map_err(|source| ConfigError::Parse { path: path.display().to_string(), source })?;
        config.validate()?;
        Ok(config)
    }

    pub fn parse(text: &str) -> Result<Config, ConfigError> {
        let config: Config = toml::from_str(text)
            .map_err(|source| ConfigError::Parse { path: "<string>".into(), source })?;
        config.validate()?;
        Ok(config)
    }

    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).expect("config always serializes")
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        let invalid = |msg: String| Err(ConfigError::Invalid(msg));
        if self.durations.work.is_zero() {
            return invalid("durations.work must be greater than zero".into());
        }
        if self.durations.break_.is_zero() {
            return invalid("durations.break must be greater than zero".into());
        }
        if self.default_cycles == Some(0) {
            return invalid("default_cycles must be at least 1".into());
        }
        for set in QuestionSet::ALL {
            let mut seen = HashSet::new();
            for q in self.questions.get(set) {
                if q.id.trim().is_empty() {
                    return invalid(format!("a question in {set} has an empty id"));
                }
                if !seen.insert(q.id.as_str()) {
                    return invalid(format!("duplicate question id `{}` in {set}", q.id));
                }
                match q.kind {
                    QuestionKind::Choice if q.options.is_empty() => {
                        return invalid(format!("choice question `{}` in {set} has no options", q.id));
                    }
                    QuestionKind::Text if !q.options.is_empty() => {
                        return invalid(format!(
                            "text question `{}` in {set} has options; set kind = \"choice\"",
                            q.id
                        ));
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }
}

impl Default for Durations {
    fn default() -> Self {
        Durations { work: Duration::from_secs(30 * 60), break_: Duration::from_secs(10 * 60) }
    }
}

fn text(id: &str, prompt: &str) -> Question {
    Question { id: id.into(), prompt: prompt.into(), kind: QuestionKind::Text, options: vec![] }
}

fn choice(id: &str, prompt: &str, options: &[&str]) -> Question {
    Question {
        id: id.into(),
        prompt: prompt.into(),
        kind: QuestionKind::Choice,
        options: options.iter().map(|s| s.to_string()).collect(),
    }
}

impl Default for Questions {
    /// The Ultraworking Work Cycles questions.
    fn default() -> Self {
        const LEVELS: &[&str] = &["high", "medium", "low"];
        Questions {
            session_prep: vec![
                text("goal", "What am I trying to accomplish?"),
                text("why", "Why is this important and valuable?"),
                text("done", "How will I know this is complete?"),
                text("risks", "Any risks / hazards? Potential distractions, procrastination, etc."),
                choice(
                    "measurable",
                    "Is this concrete / measurable or subjective / ambiguous?",
                    &["concrete", "subjective"],
                ),
                text("noteworthy", "Anything else noteworthy?"),
            ],
            cycle_prep: vec![
                text("target", "What am I trying to accomplish this cycle?"),
                text("start", "How will I get started?"),
                text("hazards", "Any hazards present?"),
                choice("energy", "Energy?", LEVELS),
                choice("morale", "Morale?", LEVELS),
            ],
            cycle_review: vec![
                choice("completed", "Completed cycle's target?", &["yes", "half", "no"]),
                text("noteworthy", "Anything noteworthy?"),
                text("distractions", "Any distractions?"),
                text("improve", "Things to improve for next cycle?"),
            ],
            session_debrief: vec![
                text("done", "What did I get done this session?"),
                text("compare", "How did this compare to my normal work output?"),
                text("bogged", "Did I get bogged down? Where?"),
                text("went_well", "What went well? How can I replicate this in the future?"),
                text("takeaways", "Any other takeaways? Lessons to share with others?"),
            ],
        }
    }
}

/// What the settings window edits: the session defaults and the judge. Changes apply to
/// the next session (durations, cycles) or the next check (judge).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub default_cycles: Option<u32>,
    pub work_secs: u64,
    pub break_secs: u64,
    pub judge: crate::judge::JudgeConfig,
}

impl Settings {
    pub fn of(config: &Config, judge: crate::judge::JudgeConfig) -> Settings {
        Settings {
            default_cycles: config.default_cycles,
            work_secs: config.durations.work.as_secs(),
            break_secs: config.durations.break_.as_secs(),
            judge,
        }
    }

    /// Read both from a config file's text.
    pub fn parse(text: &str) -> Result<Settings, ConfigError> {
        Ok(Settings::of(&Config::parse(text)?, crate::judge::JudgeConfig::parse(text)?))
    }

    /// `text` (a config file) with these settings written into it. Everything else in the
    /// file, comments and questions included, is kept as it was. Fails, changing nothing,
    /// if the result wouldn't load.
    pub fn write_into(&self, text: &str) -> Result<String, ConfigError> {
        use toml_edit::{DocumentMut, Item, Table, TableLike, Value};

        /// Set `key`, keeping the comment and spacing around an existing value.
        fn set(table: &mut dyn TableLike, key: &str, new: impl Into<Value>) {
            let mut new: Value = new.into();
            if let Some(old) = table.get(key).and_then(Item::as_value) {
                *new.decor_mut() = old.decor().clone();
            }
            table.insert(key, Item::Value(new));
        }

        let mut doc: DocumentMut = text
            .parse()
            .map_err(|e: toml_edit::TomlError| ConfigError::Invalid(format!("the config file doesn't parse: {e}")))?;
        let human = |secs: u64| humantime::format_duration(Duration::from_secs(secs)).to_string();
        let table = |doc: &mut DocumentMut, name: &str| -> Result<(), ConfigError> {
            let item = doc.entry(name).or_insert(Item::Table(Table::new()));
            if let Some(inline) = item.as_inline_table().cloned() {
                *item = Item::Table(inline.into_table());
            }
            if !item.is_table() {
                return Err(ConfigError::Invalid(format!("`{name}` in the config file isn't a table")));
            }
            Ok(())
        };

        match self.default_cycles {
            Some(n) if !doc.contains_key("default_cycles") => {
                // A new root key goes above every table, so above the comment that opens
                // the file (stored on the first table): move that comment up onto it.
                let header = doc
                    .iter_mut()
                    .find_map(|(_, item)| item.as_table_mut())
                    .map(|first| std::mem::replace(first.decor_mut(), toml_edit::Decor::new("\n", "")));
                set(doc.as_table_mut(), "default_cycles", i64::from(n));
                if let (Some(header), Some(mut key)) = (header, doc.key_mut("default_cycles")) {
                    *key.leaf_decor_mut() = toml_edit::Decor::new(header.prefix().cloned().unwrap_or_default(), "");
                }
            }
            Some(n) => set(doc.as_table_mut(), "default_cycles", i64::from(n)),
            None => {
                doc.remove("default_cycles");
            }
        }
        table(&mut doc, "durations")?;
        let durations = doc["durations"].as_table_mut().expect("made a table above");
        set(durations, "work", human(self.work_secs));
        set(durations, "break", human(self.break_secs));

        let j = &self.judge;
        table(&mut doc, "judge")?;
        let judge = doc["judge"].as_table_mut().expect("made a table above");
        set(judge, "enabled", j.enabled);
        set(judge, "endpoint", j.endpoint.trim());
        set(judge, "model", j.model.trim());
        match j.api_key() {
            Some(key) => set(judge, "api_key", key),
            None => {
                judge.remove("api_key");
            }
        }
        set(judge, "interval", human(j.interval.as_secs()));
        set(judge, "notify", j.notify);
        set(judge, "think", j.think);
        set(judge, "sharpen", j.sharpen);

        let out = doc.to_string();
        Settings::parse(&out)?;
        Ok(out)
    }
}
