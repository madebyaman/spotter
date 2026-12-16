//! The target sharpener: at cycle prep, the judge's model reads the cycle's target and says
//! whether it has a concrete done-condition. If not, it asks for one and suggests a rewrite.
//! Advisory only: `next` never requires it. The daemon makes the call (with `[judge]`'s
//! server and model) whenever the target is answered, and shows the result in snapshots.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::QuestionSet;
use crate::judge::{chat_body, parse_json};
use crate::state::Session;

/// What the model answers with. `reason` comes first so it weighs the target before ruling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetVerdict {
    pub reason: String,
    pub concrete: bool,
    /// For a vague target: the question that would make it concrete. Empty otherwise.
    pub message: String,
    /// For a vague target: the target rewritten with a done-condition. Empty otherwise.
    pub suggestion: String,
}

/// The sharpener's state for the current cycle's target, in snapshots during cycle prep.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetCheckView {
    /// The target this is about (the answer as it was when checked).
    pub target: String,
    #[serde(default)]
    pub checking: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<TargetVerdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "reason": { "type": "string", "description": "One sentence: what the target says, and whether its end is observable." },
            "concrete": { "type": "boolean" },
            "message": { "type": "string", "description": "Vague only: one short question asking for the done-condition. Empty if concrete." },
            "suggestion": { "type": "string", "description": "Vague only: the target rewritten with a concrete done-condition. Empty if concrete." }
        },
        "required": ["reason", "concrete", "message", "suggestion"],
        "additionalProperties": false
    })
}

pub fn parse(content: &str) -> Result<TargetVerdict, String> {
    let mut v: TargetVerdict = parse_json(content, "target check")?;
    for text in [&mut v.reason, &mut v.message, &mut v.suggestion] {
        *text = text.trim().trim_matches('"').trim().to_string();
    }
    if !v.concrete && v.message.is_empty() && v.suggestion.is_empty() {
        return Err("the reply calls the target vague but says nothing about it".into());
    }
    Ok(v)
}

pub const SYSTEM_PROMPT: &str = r#"You are the target checker in Spotter, an app for focused, timed work cycles. Before a cycle starts, the person writes what they will accomplish in it. Your job: decide whether that target is concrete, meaning it has a done-condition. At the end of the cycle they must be able to answer "did I hit it?" with a clear yes or no.

Concrete: "Draft the README intro, about 300 words", "Fix the failing login test and push it", "Reply to the 5 oldest emails", "Sketch 3 logo options on paper".
Vague: "work on the README", "debug", "make progress on the app", "research caching", "emails", "keep going".

Rules:
- Be lenient. If a reasonable person could tell at the end whether it's done, it's concrete. Don't nitpick wording, grammar or missing numbers when the end is still clear.
- A target that obviously can't fit in the cycle's length (e.g. "build the whole app" in 30 minutes) counts as vague: the done-condition should be a slice that fits.
- Use the session plan for context: it often says what the target refers to.

If vague:
- message: one short question, specific to their target, asking what will exist or be true when it's done. Under 140 characters. Speak to them as "you".
- suggestion: their target rewritten with a concrete done-condition that fits the cycle, in their own words and style, under 120 characters. No quotation marks.
If concrete: message and suggestion are empty strings.

reason: one sentence for the log.

Reply with JSON only: {"reason": "...", "concrete": true | false, "message": "...", "suggestion": "..."}"#;

/// What the sharpener is told.
#[derive(Debug, Clone)]
pub struct TargetBrief {
    /// (question, answer) from session prep.
    pub session: Vec<(String, String)>,
    pub target: String,
    pub work_mins: u64,
}

impl TargetBrief {
    pub fn of(session: &Session, target: &str) -> TargetBrief {
        TargetBrief {
            session: crate::judge::Brief::answers(session, QuestionSet::SessionPrep),
            target: target.to_string(),
            work_mins: session.config.durations.work.as_secs().div_ceil(60),
        }
    }

    pub fn prompt(&self) -> String {
        let mut out = String::from("Session plan:\n");
        if self.session.is_empty() {
            out.push_str("(not answered)\n");
        }
        for (q, a) in &self.session {
            out.push_str(&format!("- {q} {a}\n"));
        }
        out.push_str(&format!("\nThis cycle is {} minutes long.\n\nCycle target: {}\n", self.work_mins, self.target));
        out
    }

    pub fn request(&self, model: &str, with_schema: bool, think: bool) -> Value {
        chat_body(model, SYSTEM_PROMPT, self.prompt(), ("target_check", schema()), with_schema, think)
    }
}
