//! A loop's words (`plans/0.12/contracts/loop.md`): what a run proposes to
//! its loop, and how a run that held its events ended. Its record keeps them,
//! and a person's view of the loop reads them as they are kept.

use serde::{Deserialize, Serialize};

use crate::schema::RunxSchema;
use crate::{JsonObject, JsonValue};

/// What a run may propose to its loop (§8), as its `loop` output holds it.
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
    /// Stop the loop.
    Done { why: String },
    /// Change the loop's brief or inputs, when a person accepts it.
    Change {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        brief: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inputs: Option<JsonObject>,
        why: String,
    },
    /// Make another loop, when a person accepts it and chooses its
    /// authority.
    NewLoop {
        calls: String,
        name: String,
        brief: String,
        #[serde(default)]
        inputs: JsonObject,
        #[serde(default)]
        on: Vec<JsonValue>,
        why: String,
    },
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
