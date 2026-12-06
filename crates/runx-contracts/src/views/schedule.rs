//! Each loop's wakes over a range: as they ran, and as its clock will bring
//! them. Today's chart and a loop's days draw from it.

use serde::{Deserialize, Serialize};

use super::{LoopStateName, Position, WaitsOn};
use crate::loops::{Away, Ending};
use crate::schema::{NonEmptyString, RunxSchema};
use crate::{Actor, ModelCallUsage};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum ScheduleViewSchema {
    #[serde(rename = "runx.schedule.v1")]
    V1,
}

/// `runx://schedule`: every loop's wakes from `from` until `until`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.schedule.v1")]
pub struct ScheduleView {
    pub schema: ScheduleViewSchema,
    pub at: Position,
    pub from: NonEmptyString,
    pub until: NonEmptyString,
    /// The time it was folded at: a wake before it ran, one after it comes.
    pub now: NonEmptyString,
    pub lanes: Vec<ScheduleLane>,
}

/// One loop's wakes over the range.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ScheduleLane {
    /// The workspace that keeps the loop.
    pub workspace: NonEmptyString,
    pub name: NonEmptyString,
    /// `<skill>#<method>`, absent when no file of it validates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calls: Option<String>,
    pub state: LoopStateName,
    /// Whether a feed or a webhook can wake it at any time while it runs.
    pub listens: bool,
    /// Its wakes that started in the range or were still open in it, oldest
    /// first.
    pub wakes: Vec<ScheduledWake>,
    /// Times it couldn't run: no run started.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub couldnt: Vec<CouldntRun>,
    /// Its clock's wakes to come in the range, and those its runs proposed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub coming: Vec<ComingWake>,
    /// The person's answers to its runs and proposals in the range.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<AnswerMark>,
    /// The messages the person sent it in the range, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub messages: Vec<LoopMessage>,
}

/// A message the person sent a loop, and how it's answered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct LoopMessage {
    /// The message's identity in the inbox that took it, stable for its life.
    pub id: NonEmptyString,
    pub at: NonEmptyString,
    pub by: Actor,
    pub text: String,
    /// The loop it's about, when it was said to a loop whose method answers
    /// no message and the workspace's conversation took it: in that loop's
    /// lane, and in the conversation's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<NonEmptyString>,
    /// The run the person was looking at as they said it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<NonEmptyString>,
    /// The run that took it and what it said back; absent while no run has
    /// taken it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<MessageAnswer>,
}

/// How a message is answered, by the run of the loop that took it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "as", rename_all = "snake_case", deny_unknown_fields)]
pub enum MessageAnswer {
    /// Its run is still going.
    Answering {
        #[serde(rename = "loop")]
        loop_name: NonEmptyString,
        run: NonEmptyString,
    },
    /// Its run replied.
    Replied {
        #[serde(rename = "loop")]
        loop_name: NonEmptyString,
        run: NonEmptyString,
        at: NonEmptyString,
        text: String,
    },
    /// Its run ended without a reply, `why` saying how it ended: a failed
    /// one takes the message again when it's tried again.
    Unanswered {
        #[serde(rename = "loop")]
        loop_name: NonEmptyString,
        run: NonEmptyString,
        why: String,
    },
}

/// One run of the loop: what woke it, when, how it stands or ended.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ScheduledWake {
    pub run: NonEmptyString,
    /// The run in one line, from its own record: what it told the person,
    /// else why it stopped short, else what its model last wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    pub woken_by: WokenBy,
    pub started: NonEmptyString,
    /// When its clock wake was due, for one that started late, and when its
    /// host wasn't running across it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub late: Option<Late>,
    /// What it waits on while open; `nothing` while it works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<WaitsOn>,
    /// Since when it has waited on the person, while it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_since: Option<String>,
    /// How it ended, and when.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<WakeEnd>,
    /// The spans it waited on the person and was answered, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waited: Vec<Span>,
    /// The tokens its model calls used, summed; absent when it made none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<WakeUsage>,
    /// How many calls a model's turn made in it, its child runs' among them:
    /// none for a run whose model only replied, so what it said it did is
    /// only said.
    #[serde(default, skip_serializing_if = "crate::schema::is_default")]
    pub calls: u32,
    /// How many of its calls changed something, a turn's or a script's:
    /// claimed before they ran, for work that leaves something behind. Its
    /// run's record holds each.
    #[serde(default, skip_serializing_if = "crate::schema::is_default")]
    pub changed: u32,
}

/// What woke a run: the first event of its batch, and how many it took.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct WokenBy {
    pub kind: WakeKind,
    /// The feed, `<connector>/<feed>`, or the webhook's name; a proposed
    /// wake's reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Who, for a wake a person made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<Actor>,
    pub events: u32,
    /// Who retried the failed batch this wake runs again, for a wake a
    /// retry started: the run or the person that gave it, as `by` names a
    /// giver. A retry the loop's ladder makes on its own has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retried_by: Option<Actor>,
}

/// The kinds of what wakes a loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum WakeKind {
    /// Its clock.
    Clock,
    /// A wake a run of it proposed.
    Proposed,
    Feed,
    /// A feed that couldn't replay from its cursor.
    Gap,
    Webhook,
    /// The person's message.
    Message,
    /// The person's "run now".
    Manual,
    /// A person's run of a method on the loop.
    Person,
    /// A check of the loop's goal, a run apart from its work (loop.md §19).
    Check,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct Late {
    pub due: NonEmptyString,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub away: Option<Away>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct WakeEnd {
    pub at: NonEmptyString,
    pub ending: Ending,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct Span {
    pub from: NonEmptyString,
    pub until: NonEmptyString,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct WakeUsage {
    pub calls: u32,
    pub tokens: ModelCallUsage,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct CouldntRun {
    pub at: NonEmptyString,
    pub why: NonEmptyString,
}

/// A wake to come: its clock trigger's, or one a run proposed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ComingWake {
    pub at: NonEmptyString,
    pub kind: WakeKind,
    /// The trigger as its file writes it, or the proposed wake's reason.
    pub what: NonEmptyString,
}

/// A person's answer on the loop: to a request one of its runs waited on,
/// or to a proposal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct AnswerMark {
    pub at: NonEmptyString,
    pub by: Actor,
    /// The run it answered; absent for a proposal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<NonEmptyString>,
    /// What they said: approved, declined, changes asked, an option,
    /// accepted.
    pub said: NonEmptyString,
}
