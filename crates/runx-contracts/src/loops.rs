//! A loop's words (`plans/0.12/contracts/loop.md`): what a run proposes to
//! its loop, and how a run that held its events ended. Its record keeps them,
//! and a person's view of the loop reads them as they are kept.

use serde::{Deserialize, Serialize};

use crate::schema::RunxSchema;
use crate::{JsonObject, JsonValue};

/// What a run proposes to its loop (§8): as its `loop` output holds it, or,
/// for a change, a start, a removal and a new loop, as a command the run
/// gives (control.md §7) asks the person.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Proposal {
    /// Wake again at `at`.
    Wake { at: String, why: String },
    /// Tell the person something once, with an action that starts a person's
    /// run of one of the loop's entry methods.
    Notice {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        action: Option<Action>,
    },
    /// Answer the person's messages the run's wake took, in their
    /// conversation with the loop: only from a method that answers messages.
    Reply { text: String },
    /// Stop the loop.
    Done { why: String },
    /// Change a loop's file, when a person accepts it: this loop's, or loop
    /// `target`'s, as a run's `loop.edit` asked. Each field it holds is what
    /// the file is to write, as the person's own edit writes it: an empty
    /// authority is the workspace's standing one, an empty goal takes the
    /// goal away, and an empty end runs it until the person stops it.
    Change {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        brief: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inputs: Option<JsonObject>,
        /// What wakes it, as its file writes each wake.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on: Option<Vec<WakeText>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        authority: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        per_day_usd: Option<f64>,
        /// Its goal as its file writes it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        goal: Option<JsonObject>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ends: Option<String>,
        why: String,
        #[serde(rename = "loop", default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },
    /// Start loop `loop` again on the file the run read, as a run's
    /// `loop.start` asked, when a person accepts it: their start.
    Start {
        #[serde(rename = "loop")]
        target: String,
        why: String,
    },
    /// Remove loop `loop`, its record kept, as a run's `loop.remove` asked,
    /// when a person accepts it: their removal.
    Remove {
        #[serde(rename = "loop")]
        target: String,
        why: String,
    },
    /// Make another loop, as a run's `loop.new` asked, when a person accepts
    /// it and chooses its authority.
    NewLoop {
        calls: String,
        name: String,
        brief: String,
        #[serde(default)]
        inputs: JsonObject,
        #[serde(default)]
        on: Vec<JsonValue>,
        why: String,
        /// The skill whose loop it starts as, when it names one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
        /// What that loop's file writes besides the above, as accepting it
        /// writes it: its goal, end, commands, memory and policy.
        #[serde(default, skip_serializing_if = "JsonObject::is_empty")]
        template: JsonObject,
    },
}

impl Proposal {
    /// What it proposes in words, to which loop, and why where it says: as
    /// runx tells the person, and as a model reads its conversation.
    #[must_use]
    pub fn words(&self) -> (String, Option<&str>) {
        use std::fmt::Write as _;
        fn json(value: &impl serde::Serialize) -> String {
            serde_json::to_string(value).unwrap_or_default()
        }
        match self {
            Proposal::Change {
                brief,
                inputs,
                on,
                authority,
                per_day_usd,
                goal,
                ends,
                why,
                target,
            } => {
                let mut what = format!("a change to {}", target.as_deref().unwrap_or("this loop"));
                if let Some(brief) = brief {
                    let _ = write!(what, ", its brief to \"{brief}\"");
                }
                if let Some(inputs) = inputs {
                    let _ = write!(what, ", its inputs to {}", json(inputs));
                }
                if let Some(on) = on {
                    let _ = write!(what, ", what wakes it to {}", json(on));
                }
                match authority.as_deref() {
                    Some("") => what.push_str(", its authority to the workspace's standing one"),
                    Some(authority) => {
                        let _ = write!(what, ", its authority to {authority}");
                    }
                    None => {}
                }
                if let Some(amount) = per_day_usd {
                    let _ = write!(what, ", its daily spend to ${amount}");
                }
                match goal
                    .as_ref()
                    .map(|goal| goal.get("says").and_then(JsonValue::as_str))
                {
                    Some(Some(says)) => {
                        let _ = write!(what, ", its goal to \"{says}\"");
                    }
                    Some(None) => what.push_str(", no goal"),
                    None => {}
                }
                match ends.as_deref() {
                    Some("") => what.push_str(", no end"),
                    Some(ends) => {
                        let _ = write!(what, ", its end to {ends}");
                    }
                    None => {}
                }
                (what, Some(why))
            }
            Proposal::Start { target, why } => (format!("starting {target} again"), Some(why)),
            Proposal::Remove { target, why } => (format!("removing {target}"), Some(why)),
            Proposal::NewLoop {
                name, brief, why, ..
            } => (format!("a new loop, {name}, to \"{brief}\""), Some(why)),
            Proposal::Done { why } => ("that this loop is done".to_owned(), Some(why)),
            Proposal::Reply { text } | Proposal::Notice { text, .. } => (text.clone(), None),
            Proposal::Wake { at, why } => (format!("a wake at {at}"), Some(why)),
        }
    }
}

/// A notice's action: a person's run of `method` with `inputs`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct Action {
    pub method: String,
    #[serde(default)]
    pub inputs: JsonObject,
    /// The button's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Offer this action without waiting for it before advancing simulated time.
    #[serde(default, skip_serializing_if = "crate::schema::is_default")]
    pub advisory: bool,
}

/// How a run that held a loop's events ended, as §7 judges it: by its state,
/// what it changed and who ended it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "as", rename_all = "snake_case", deny_unknown_fields)]
pub enum Ending {
    /// Sealed by its own answer: the loop moves past its batch.
    Answered { outcome: String },
    /// Sealed by the person: the loop moves past its batch, their skip.
    Closed { outcome: String },
    /// Sealed by admission's refusal: the loop pauses for the person.
    Refused { outcome: String, reason: String },
    /// Failed, killed or timed out having changed nothing: tried again on
    /// the retry ladder.
    Failed {
        outcome: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        why: Option<String>,
    },
    /// Failed, killed or timed out after changing something: the loop pauses
    /// for the person to retry or skip.
    FailedAfterChange {
        outcome: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        why: Option<String>,
        changed: u32,
    },
    /// Its model couldn't be reached or answered nothing usable, having
    /// changed nothing: the loop couldn't run, which is no failure of its
    /// skill, and it's tried again later on the batch it held.
    Unavailable {
        outcome: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        why: Option<String>,
        /// The model its last call was to, as its run recorded it: the
        /// model that didn't answer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
}

impl Ending {
    /// Whether the loop moves past the run's batch.
    #[must_use]
    pub const fn moves(&self) -> bool {
        matches!(self, Self::Answered { .. } | Self::Closed { .. })
    }

    /// The run's outcome label.
    #[must_use]
    pub fn outcome(&self) -> &str {
        match self {
            Self::Answered { outcome }
            | Self::Closed { outcome }
            | Self::Refused { outcome, .. }
            | Self::Failed { outcome, .. }
            | Self::FailedAfterChange { outcome, .. }
            | Self::Unavailable { outcome, .. } => outcome,
        }
    }
}

/// A time a loop's host wasn't running: switched off, stopped or asleep.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct Away {
    pub from: String,
    pub until: String,
}

/// A loop's name, as a person gives it: lowercase letters, digits and
/// hyphens, starting with a letter, at most 64 characters. It decodes as
/// written, and runx checks it where it's used and names the field it refuses.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LoopNameText(pub String);

impl RunxSchema for LoopNameText {
    fn json_schema() -> serde_json::Value {
        serde_json::json!({
            "type": "string",
            "pattern": NAME_PATTERN,
            "maxLength": 64,
            "errorMessage": "A loop's name is lowercase letters, digits and hyphens, starting with a letter, at most 64 characters.",
            "description": "Lowercase letters, digits and hyphens, starting with a letter.",
        })
    }
}

/// A skill that ships a loop, as a loop names what it calls without its
/// method: one runx bundles or a registry added, such as `runx/reflect`, or a
/// workspace's own by its path, such as `./skills/outreach`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SkillText(pub String);

impl RunxSchema for SkillText {
    fn json_schema() -> serde_json::Value {
        serde_json::json!({
            "type": "string",
            "pattern": "^[^#\\s]+$",
            "errorMessage": "Name the skill alone, such as runx/reflect or ./skills/outreach.",
            "description": "A skill that ships a loop, such as runx/reflect or ./skills/outreach.",
        })
    }
}

/// What a loop calls, `<skill>#<method>`: a skill runx bundles or a registry
/// added by its package, such as `runx/reflect#reflect`, or a workspace's own
/// by its path, such as `./skills/tidy#count`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CallsText(pub String);

impl RunxSchema for CallsText {
    fn json_schema() -> serde_json::Value {
        serde_json::json!({
            "type": "string",
            "pattern": "^[^#\\s]+#[^#\\s]+$",
            "errorMessage": "Write what it calls as <skill>#<method>, such as acme/outreach#cycle.",
            "description": "<skill>#<method>, such as runx/reflect#reflect or ./skills/tidy#count.",
        })
    }
}

/// One thing that wakes a loop, as its file writes it: a length of time, a
/// time of day, a cron schedule, a connector's feed, or a webhook. It decodes
/// as written, and runx checks it where it's used and names the one it
/// refuses.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WakeText(pub JsonValue);

/// What a met goal does to its loop (loop.md §19).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum GoalMet {
    /// It works on: most goals are rates over a window, and meeting one
    /// doesn't end the job.
    #[default]
    GoOn,
    /// It stops, saying its goal is met.
    Stop,
}

/// A loop's name and a webhook's: lowercase letters, digits and hyphens,
/// starting with a letter.
const NAME_PATTERN: &str = "^[a-z][a-z0-9-]{0,63}$";

impl RunxSchema for WakeText {
    fn json_schema() -> serde_json::Value {
        let zone = serde_json::json!({
            "type": "string",
            "minLength": 1,
            "errorMessage": "Give an IANA time zone, such as Australia/Hobart.",
            "description": "An IANA time zone, such as Australia/Hobart.",
        });
        serde_json::json!({
            "oneOf": [
                {
                    "description": "Every length of time.",
                    "type": "object",
                    "properties": {
                        "every": {
                            "type": "string",
                            "pattern": "^[0-9]*[1-9][0-9]*[smhd]$",
                            "errorMessage": "Write a length of time as a whole number and s, m, h or d, such as 10m or 1d.",
                            "description": "A length of time: a whole number and s, m, h or d, such as 30m or 1d.",
                        },
                    },
                    "required": ["every"],
                    "additionalProperties": false,
                },
                {
                    "description": "At a time of day, on the days given.",
                    "type": "object",
                    "properties": {
                        "at": {
                            "type": "string",
                            "pattern": "^([01][0-9]|2[0-3]):[0-5][0-9]$",
                            "errorMessage": "Write a time of day as HH:MM, such as 08:00.",
                            "description": "A time of day, HH:MM, such as 08:00.",
                        },
                        "days": {
                            "type": "array",
                            "items": {"enum": ["mon", "tue", "wed", "thu", "fri", "sat", "sun"]},
                            "uniqueItems": true,
                            "description": "The days it wakes on; every day when none are given.",
                        },
                        "tz": zone,
                    },
                    "required": ["at", "tz"],
                    "additionalProperties": false,
                },
                {
                    "description": "On a cron schedule.",
                    "type": "object",
                    "properties": {
                        "cron": {
                            "type": "string",
                            "pattern": "^\\S+( \\S+){4}$",
                            "errorMessage": "A cron schedule is five fields: minute, hour, day of month, month, day of week.",
                            "description": "Five fields: minute, hour, day of month, month, day of week.",
                        },
                        "tz": zone,
                    },
                    "required": ["cron", "tz"],
                    "additionalProperties": false,
                },
                {
                    "description": "When a connector's feed has events.",
                    "type": "object",
                    "properties": {
                        "feed": {
                            "type": "string",
                            "pattern": "^.+/[^/]+$",
                            "errorMessage": "Write a feed as <connector>/<feed>.",
                            "description": "<connector>/<feed>: a connector's name, then one of the feeds its manifest declares.",
                        },
                    },
                    "required": ["feed"],
                    "additionalProperties": false,
                },
                {
                    "description": "When a request reaches the loop's webhook.",
                    "type": "object",
                    "properties": {
                        "webhook": {
                            "type": "string",
                            "pattern": NAME_PATTERN,
                            "errorMessage": "A webhook's name is lowercase letters, digits and hyphens, starting with a letter.",
                            "description": "The webhook's name: lowercase letters, digits and hyphens.",
                        },
                        "delivery": {
                            "type": "string",
                            "pattern": "^[A-Za-z0-9!#$%&'*+.^_`|~-]{1,64}$",
                            "errorMessage": "Give a header name, such as X-GitHub-Delivery.",
                            "description": "The header its sender names each delivery by, such as X-GitHub-Delivery.",
                        },
                    },
                    "required": ["webhook"],
                    "additionalProperties": false,
                },
            ],
        })
    }
}
