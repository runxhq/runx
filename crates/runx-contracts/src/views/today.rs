//! The person's day across every workspace runx serves: what waits on them,
//! what isn't ready or is failing or overdue, what they decided in it and
//! what came of each decision, what changed since they last looked, and what
//! comes next.

use serde::{Deserialize, Serialize};

use super::{LoopProposal, Position, RunCall, WakeKind};
use crate::schema::{NonEmptyString, RunxSchema};
use crate::{Actor, JsonValue, RunOutcome, WaitedRequest};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum TodayViewSchema {
    #[serde(rename = "runx.today.v1")]
    V1,
}

/// `runx://today`: the person's day, at `now`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.today.v1")]
pub struct TodayView {
    pub schema: TodayViewSchema,
    pub at: Position,
    pub now: NonEmptyString,
    /// What the person has seen up to: what changed after it is new to them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen_through: Option<String>,
    /// Each run that waits on the person, its requests together, oldest first.
    pub waiting: Vec<WaitingRun>,
    /// Runs an earlier runx started while an act of theirs was under way,
    /// which this one can't go on with: each waits on the person to close it.
    pub stranded: Vec<StrandedRun>,
    /// Changes and new loops runs proposed, waiting on the person's answer.
    pub proposals: Vec<WaitingProposal>,
    /// What a loop needs that isn't there: its model, a connection.
    pub unready: Vec<Unready>,
    pub failing: Vec<FailingLoop>,
    pub overdue: Vec<Overdue>,
    /// What the person decided in the day, newest first, each with what came
    /// of it: an answer stays in their day after the run goes on.
    pub decided: Vec<Decided>,
    /// What runs told the person since they last looked, newest first.
    pub changed: Vec<Changed>,
    /// Each loop's next wake, soonest first.
    pub next: Vec<NextWake>,
    pub tally: DayTally,
}

/// A run that waits on the person.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct WaitingRun {
    pub workspace: NonEmptyString,
    /// The loop it's a run of; absent for a run started outside any loop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "loop")]
    pub loop_name: Option<NonEmptyString>,
    pub run: NonEmptyString,
    pub skill: NonEmptyString,
    pub method: NonEmptyString,
    pub requests: Vec<WaitingRequest>,
}

/// A run an earlier runx started, which goes on only under that runx: the
/// person closes it, and its loop wakes again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct StrandedRun {
    pub workspace: NonEmptyString,
    /// The loop it's a run of, when it's a loop's.
    #[serde(rename = "loop", default, skip_serializing_if = "Option::is_none")]
    pub loop_name: Option<NonEmptyString>,
    pub run: NonEmptyString,
    pub skill: NonEmptyString,
    pub method: NonEmptyString,
    /// The runtime that started it, by its source digest.
    pub started_by: NonEmptyString,
    pub why: NonEmptyString,
    /// When it last moved.
    pub since: NonEmptyString,
}

/// One request a run waits on the person for, in full.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct WaitingRequest {
    /// Its notice: the same id on every read while the run waits on it.
    pub notice: NonEmptyString,
    pub waited: WaitedRequest,
    /// When the run began waiting on it.
    pub since: NonEmptyString,
    /// What the model wrote in the round that asked, when a model asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub said: Option<String>,
    /// The calls before it in its round or its step, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trail: Vec<RunCall>,
    /// The connector operation it would call, when it gates one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub through: Option<Through>,
}

/// Something the person decided in the day, and what came of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct Decided {
    pub workspace: NonEmptyString,
    /// The loop it was decided in; absent for a run started outside any
    /// loop.
    #[serde(rename = "loop", default, skip_serializing_if = "Option::is_none")]
    pub loop_name: Option<NonEmptyString>,
    pub at: NonEmptyString,
    pub by: Actor,
    pub what: DecidedWhat,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DecidedWhat {
    /// An answer to a request a run waited on the person with.
    Answer {
        run: NonEmptyString,
        skill: NonEmptyString,
        method: NonEmptyString,
        /// The request, as the run asked it.
        waited: WaitedRequest,
        /// What they said, in a word: `approved`, `declined`, `answered`,
        /// `sent again` or `not sent again`.
        said: NonEmptyString,
        /// The answer as given: a decision with its `reason`, the `choice`
        /// a purchase pays with and what the person `revise`d; a question's
        /// answers by its question ids; or a claimed call's `retry`.
        value: JsonValue,
        /// How the run stands since.
        after: RunAfter,
    },
    /// An answer to a change or a new loop a run proposed.
    Proposal {
        proposal: LoopProposal,
        accepted: bool,
        /// The person's words with it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        words: Option<String>,
        /// Whether those words asked what made it to propose it again,
        /// changed (control.md section 5b).
        #[serde(default, skip_serializing_if = "crate::schema::is_default")]
        changes: bool,
    },
    /// A run they closed where it stood: nothing more of it ran, and what
    /// it had changed stays changed.
    Close {
        run: NonEmptyString,
        skill: NonEmptyString,
        method: NonEmptyString,
        /// How it's sealed: `declined`, or `superseded` by a new attempt.
        outcome: RunOutcome,
    },
}

/// How a run stands after the person answered it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "as", rename_all = "snake_case", deny_unknown_fields)]
pub enum RunAfter {
    /// It goes on.
    Running {},
    /// It waits on the person again.
    Waiting {},
    /// It ended.
    Ended {
        at: NonEmptyString,
        outcome: RunOutcome,
        /// The run in a line: what it told the person, else what its model
        /// last wrote.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        line: Option<String>,
        /// Why it stopped short of completing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        why: Option<String>,
    },
}

/// The connector operation a request gates.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct Through {
    /// The connector requirement it calls through, as its step names it.
    pub connector: NonEmptyString,
    pub operation: NonEmptyString,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct WaitingProposal {
    /// Its notice: the same id on every read while it's proposed.
    pub notice: NonEmptyString,
    pub workspace: NonEmptyString,
    #[serde(rename = "loop")]
    pub loop_name: NonEmptyString,
    pub proposal: LoopProposal,
}

/// Something loops need that isn't there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct Unready {
    pub what: UnreadyWhat,
    /// The model; the connection, `<connector>/<instance>`; or the
    /// workspace, by its id, or where it lies when runx can't read it as a
    /// workspace there.
    pub name: NonEmptyString,
    pub why: NonEmptyString,
    /// Since the loops it stops last found it so; for a store or a
    /// workspace, the read that found it, since what it would say is in
    /// the store.
    pub since: NonEmptyString,
    /// The loops it stops, `<workspace>/<loop>` each, named as `name` names
    /// the workspace; none for a store, whose loops are in it; for a
    /// workspace, each whose file is still there.
    pub loops: Vec<NonEmptyString>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnreadyWhat {
    Model,
    Connection,
    /// A served workspace whose store runx couldn't read. That workspace's
    /// day alone is missing from Today.
    Store,
    /// A served workspace runx couldn't read where it lies: moved or
    /// removed, no longer a workspace of its own, or its environment
    /// doesn't load. Its day is missing from Today.
    Workspace,
}

/// A loop whose wakes fail, or that couldn't run, or that runx paused for
/// it: then it waits on the person to retry or skip.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct FailingLoop {
    /// Its notice: the same id on every read until a wake succeeds.
    pub notice: NonEmptyString,
    pub workspace: NonEmptyString,
    #[serde(rename = "loop")]
    pub loop_name: NonEmptyString,
    pub why: NonEmptyString,
    /// Since the first of them.
    pub since: NonEmptyString,
    /// Failures, or couldn't-runs, in a row.
    pub in_a_row: u32,
    /// When it's tried again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<String>,
    /// runx paused it: nothing runs until the person retries or skips.
    pub paused: bool,
}

/// A loop that was due and hasn't woken.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct Overdue {
    pub workspace: NonEmptyString,
    #[serde(rename = "loop")]
    pub loop_name: NonEmptyString,
    pub due: NonEmptyString,
    pub why: NonEmptyString,
    /// The events waiting in its inbox.
    pub queued: u64,
}

/// What a run, or runx, told the person.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct Changed {
    pub workspace: NonEmptyString,
    #[serde(rename = "loop")]
    pub loop_name: NonEmptyString,
    /// The run that told it; absent for an ending runx tells (loop §20).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<NonEmptyString>,
    pub at: NonEmptyString,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct NextWake {
    pub workspace: NonEmptyString,
    #[serde(rename = "loop")]
    pub loop_name: NonEmptyString,
    pub at: NonEmptyString,
    pub kind: WakeKind,
    pub what: NonEmptyString,
}

/// The day's counts: requests waiting, runs working now, things not ready,
/// loops failing, loops overdue, and runs that ended today.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct DayTally {
    pub waiting: u32,
    pub running: u32,
    pub unready: u32,
    pub failing: u32,
    pub overdue: u32,
    pub ran: u32,
}

/// A person's mark that they've seen everything up to `through`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct Seen {
    pub through: NonEmptyString,
    pub by: Actor,
}
