//! One run as a person reads it: its steps in order, an agent step's rounds
//! with what each sent its model and the calls it made, how long each call
//! took, what it waits on, and what's worth a look.

use serde::{Deserialize, Serialize};

use super::{Late, Position, Span, WakeUsage, WokenBy};
use crate::schema::{NonEmptyString, RunxSchema};
use crate::{Actor, CallTarget, ModelCall, RunCallOutcome, RunReadSummary, WaitedRequest};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum RunViewSchema {
    #[serde(rename = "runx.run.v1")]
    V1,
}

/// `runx://runs/<id>`: one run in full, folded from its whole record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.run.v1")]
pub struct RunView {
    pub schema: RunViewSchema,
    pub at: Position,
    pub run: RunReadSummary,
    /// The run in one line, from its own record: what it told the person,
    /// else why it stopped short, else what its model last wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    /// The exact public result recorded at seal, when it fits the view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<crate::JsonValue>,
    /// The result was recorded at seal but is larger than the view carries,
    /// so `result` is absent.
    #[serde(default, skip_serializing_if = "crate::schema::is_default")]
    pub result_too_large: bool,
    /// Every request it waits on, in full.
    pub waiting: Vec<WaitedRequest>,
    /// Since when it has waited on the person, while it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_since: Option<String>,
    /// The loop wake it is, when it's one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake: Option<RunWake>,
    /// Its steps, each attempt in the order it began.
    pub steps: Vec<RunStep>,
    /// What its model calls used, summed; absent when it made none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<WakeUsage>,
    /// What its model calls cost, in micro-USD; absent when none was priced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_micro_usd: Option<u64>,
    /// Its answers, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<RunAnswer>,
    /// The spans it waited on the person and was answered.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waited: Vec<Span>,
    /// What's worth a look in how it spent its model, worst first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<Finding>,
}

/// One attempt at one step.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct RunStep {
    pub step: NonEmptyString,
    pub attempt: u32,
    /// When its first event committed.
    pub started: NonEmptyString,
    /// How it ended; absent while it runs or waits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<StepEnd>,
    /// An agent step's rounds at its model, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rounds: Vec<RunRound>,
    /// The calls a step that makes calls outside any round made: a script's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calls: Vec<RunCall>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct StepEnd {
    pub at: NonEmptyString,
    pub succeeded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<NonEmptyString>,
}

/// One round at the model: the call that made it, and the calls its reply
/// asked for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct RunRound {
    pub round: u32,
    /// Each call to the model in the round: a reply asked for again is a
    /// second one.
    pub model_calls: Vec<ModelCall>,
    pub calls: Vec<RunCall>,
}

/// One call, as it stands now, with how long it took.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct RunCall {
    /// `<step>/<index>`.
    pub address: NonEmptyString,
    pub target: CallTarget,
    /// When it began: its claim, or a read's start, else the event before it.
    pub started: NonEmptyString,
    /// When it settled; absent while it runs or waits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<NonEmptyString>,
    pub outcome: RunCallOutcome,
    /// Whether it reached the world: claimed before it ran.
    pub claimed: bool,
    /// What it acted on, from its input: a path, an address, an id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// How it came out: what it returned, in a line, or why it failed, was
    /// refused or declined, whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
}

/// The loop wake a run is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct RunWake {
    pub workspace: NonEmptyString,
    #[serde(rename = "loop")]
    pub loop_name: NonEmptyString,
    pub woken_by: WokenBy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub late: Option<Late>,
}

/// An answer the run admitted.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct RunAnswer {
    pub address: NonEmptyString,
    pub at: NonEmptyString,
    pub by: Actor,
    /// What it said, in a word: `approved`, `declined`, `answered`, `sent
    /// again` or `not sent again`.
    pub said: NonEmptyString,
    /// The request it answered, as the run asked it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<crate::ResolutionRequest>,
    /// The answer as given: a decision with its reason and what the person
    /// revised, a question's answers by its question ids, or a claimed
    /// call's retry.
    pub value: crate::JsonValue,
}

/// Something in how a run spent its model worth a person's look.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Finding {
    /// A part of what the model read went again in round after round, and
    /// was a large share of all it read.
    Repeated {
        step: NonEmptyString,
        /// `policy`, `instructions`, `manuals`, `context`, `calls` or
        /// `tools`.
        part: NonEmptyString,
        /// Its bytes in the largest round.
        bytes: u64,
        rounds: u32,
        of: u32,
        /// Its share of every byte the step sent, in hundredths of a percent.
        share_bp: u32,
    },
    /// A whole round at the model spent on one call that only read.
    OneRead {
        step: NonEmptyString,
        round: u32,
        address: NonEmptyString,
        /// What the round sent the model.
        bytes: u64,
    },
}
