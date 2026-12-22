//! A loop's two streams (the loop contract §5): its inbox, what can wake it,
//! and its record, what happened to it. Both are host streams in the
//! workspace's store (E1), under the host `loops`, keyed by the loop's name.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use runx_contracts::Actor;
pub use runx_contracts::loops::{Action, Away, Ending, Proposal};

/// A proposal the person asks to be changed, as its message carries it:
/// whose it was, its id, and the proposal as it stood when they asked.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangesTo {
    #[serde(rename = "loop")]
    pub loop_name: String,
    pub proposal: String,
    pub was: Proposal,
}

use crate::file::{LoopName, digest};

/// The host the loop layer's streams are kept under.
pub const HOST: &str = "loops";

/// The keys of one loop's streams.
#[derive(Clone, Debug)]
pub(crate) struct Keys {
    pub inbox: String,
    pub record: String,
    name: String,
}

impl Keys {
    pub(crate) fn of(name: &LoopName) -> Self {
        Self {
            inbox: format!("{name}/inbox"),
            record: format!("{name}/record"),
            name: name.as_str().to_owned(),
        }
    }

    /// The key that holds an inbox identity once it's in the inbox: appended
    /// only where it doesn't exist, in the commit that appends the event, so
    /// an identity is in the inbox at most once for the loop's life.
    pub(crate) fn seen(&self, identity: &str) -> String {
        format!("{}/seen/{}", self.name, &digest(identity.as_bytes())[7..39])
    }
}

/// What can wake a loop, each under its identity (§5.2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum InboxEvent {
    /// A trigger's occurrence or a wake a run proposed: due at `due`, and
    /// late by `late` occurrences when runx was off past them.
    Clock {
        identity: String,
        due: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        late: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        why: Option<String>,
        /// When its host wasn't running across the time it was due, as the
        /// host said on appending it: why a late one is late.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        away: Option<Away>,
    },
    /// The person's "run now".
    Manual { identity: String, by: Actor },
    /// A message from the person: to this loop, or, in the conversation's
    /// inbox, about the loop `about` names, whose method answers none.
    Message {
        identity: String,
        by: Actor,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        about: Option<String>,
        /// The run the person was looking at as they said it, which is what
        /// "this run" means in their words.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run: Option<String>,
        /// The proposal the person asks to be changed, as it stood: their
        /// words are what to change in it (control.md 5b).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        changes_to: Option<Box<ChangesTo>>,
    },
    /// An event from a connector's feed (E4).
    Feed {
        identity: String,
        connector: String,
        feed: String,
        event_id: String,
        /// The event as the provider gave it: outside input, never anyone's
        /// authority.
        #[serde(default)]
        data: Value,
    },
    /// A feed that can't replay from its cursor: the method catches up.
    Gap {
        identity: String,
        connector: String,
        feed: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
    },
    /// A request to the loop's webhook. Its payload is outside input, never
    /// anyone's authority.
    Webhook {
        identity: String,
        name: String,
        payload: Value,
    },
}

impl InboxEvent {
    #[must_use]
    pub fn identity(&self) -> &str {
        match self {
            Self::Clock { identity, .. }
            | Self::Manual { identity, .. }
            | Self::Message { identity, .. }
            | Self::Feed { identity, .. }
            | Self::Gap { identity, .. }
            | Self::Webhook { identity, .. } => identity,
        }
    }

    #[must_use]
    pub(crate) const fn provider_delivery(&self) -> bool {
        matches!(
            self,
            Self::Webhook { .. } | Self::Feed { .. } | Self::Gap { .. }
        )
    }

    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Clock { .. } => "clock",
            Self::Manual { .. } => "manual",
            Self::Message { .. } => "message",
            Self::Feed { .. } => "feed",
            Self::Gap { .. } => "gap",
            Self::Webhook { .. } => "webhook",
        }
    }
}

/// A file an accepted proposal writes: this loop's own, or a new loop's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Writes {
    /// The loop whose file it is, when it isn't this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// None only for a removal, conditional on the original file instance.
    pub bytes: Option<String>,
    /// The digest of the file it replaces, written only over that; none for
    /// a new loop's file, written only where none is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

/// What happened to a loop (§5.1).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum RecordEvent {
    /// A version of the loop's file that validates, its bytes kept by digest.
    Revision {
        digest: String,
        bytes: String,
        at: String,
    },
    /// The loop started, on `revision`; a start also accepts a pending
    /// revision and resumes a paused loop.
    Started {
        by: Actor,
        revision: String,
        at: String,
    },
    /// The current prerequisite check for one exact revision.
    Setup {
        revision: String,
        requirements: Vec<runx_contracts::SetupRequirement>,
    },
    SetupBound {
        revision: String,
        connections: runx_contracts::admission::ConnectionSelections,
    },
    /// The loop stopped. `told` is what the person is told of an ending
    /// they didn't make (§20).
    Stopped {
        by: Actor,
        why: String,
        at: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        told: Option<String>,
    },
    /// The person removed the loop, deleting its file. Its record stays, so
    /// its runs still read, and it leaves the loops listing until a file of
    /// that name is written again.
    Removed {
        by: Actor,
        at: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unlink: Option<String>,
    },
    /// The person resumed a paused loop on its revision: a retry of its
    /// batch, or after a skip. A pending revision still waits for a start.
    Resumed {
        by: Actor,
        at: String,
        /// First inbox position when the decision concerns a failed batch.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        batch: Option<u64>,
    },
    /// The loop paused itself, saying why. `asks` is the proposal whose
    /// answer ends the pause: a run's `done` (§20).
    Paused {
        why: String,
        at: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asks: Option<String>,
    },
    /// A wake claimed the inbox's events `from` to `through` for `run`, on
    /// `revision`, reserving its share of the day's budget. Its commit
    /// starts the run.
    Woke {
        run: String,
        from: u64,
        through: u64,
        revision: String,
        reserved_micro_usd: u64,
        day: String,
        at: String,
    },
    /// A person's run of `method` on the loop (§10), started in the same
    /// commit, reserving its share. `goal` marks a check of the loop's goal,
    /// or the revision a miss started (§19).
    Ran {
        run: String,
        method: String,
        by: Actor,
        revision: String,
        reserved_micro_usd: u64,
        day: String,
        at: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        goal: Option<GoalRun>,
    },
    /// How a check of the goal came out (§19.2): its verdict whole when it
    /// returned one, what the one rule decided, or why it couldn't check.
    /// `told` is what the person is told of it, when it's news.
    Checked {
        run: String,
        revision: String,
        window: Window,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        verdict: Option<runx_contracts::Verdict>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decided: Option<runx_contracts::VerdictAnswer>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        couldnt: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        told: Option<String>,
        at: String,
    },
    /// The goal was missed over `window`: no check said met, at least one
    /// said not met, and the checks spanned it (§19.3).
    Missed {
        run: String,
        window: Window,
        /// Whether the goal's `revise` is owed for it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        revises: bool,
        told: String,
        at: String,
    },
    /// No check over `window` could say whether the goal is met.
    Unjudged {
        run: String,
        window: Window,
        told: String,
        at: String,
    },
    /// The goal's `revise` that the miss check `run` found couldn't start,
    /// and why: it's owed no longer, and the person is told.
    Unrevised {
        run: String,
        window: Window,
        why: String,
        told: String,
        at: String,
    },
    /// How `run` ended, once: a second append of a settlement is a replay.
    /// `through` is where the loop's position moved, when it moved.
    Settled {
        run: String,
        ending: Ending,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        through: Option<u64>,
        /// Whether the run said it changed anything; one that didn't is
        /// folded away in a listing.
        #[serde(default = "changed_default")]
        changed: bool,
        spent_micro_usd: u64,
        /// When a failed wake is tried again.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_at: Option<String>,
        at: String,
    },
    /// What the person decided in `run`'s turns, from its record, oldest
    /// first, committed with its settlement: what later turns of its
    /// conversation are told they decided, so a decision stays made past
    /// the turn that asked it (control.md 5c).
    Decided {
        run: String,
        decisions: Vec<runx_runtime::run_record::Decision>,
        at: String,
    },
    /// What `run` proposed, checked: `refused` says why it wasn't taken.
    /// `revision` is the revision of the loop's file the run ran under, the
    /// loop a change was proposed against.
    Proposed {
        run: String,
        revision: String,
        id: String,
        proposal: Proposal,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refused: Option<String>,
        at: String,
    },
    /// A person's answer to a change or a new loop.
    Answered {
        id: String,
        accepted: bool,
        by: Actor,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        words: Option<String>,
        /// A no whose words ask what made it to propose it again, changed
        /// (control.md 5b).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        changes: bool,
        /// The file an accepted proposal writes, kept with the answer so
        /// it's written even when the process stops between the two.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        writes: Option<Writes>,
        at: String,
    },
    /// The file an accepted proposal writes is on disk, or the person's own
    /// edit since stands in its place.
    Written {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        at: String,
    },
    /// A clock trigger's occurrences are covered up to `covered_until`,
    /// counted from `anchor`, the time `revision` activated it.
    Frontier {
        trigger: String,
        revision: String,
        anchor: String,
        covered_until: String,
        #[serde(default, skip_serializing_if = "is_zero")]
        skipped: u32,
    },
    /// The person moved the loop past a failed batch, to `through`.
    Skipped { through: u64, by: Actor, at: String },
    /// A proposed wake's time came: its clock event is in the inbox.
    Fired { identity: String },
    /// Where a feed's events have been taken up to.
    Cursor {
        feed: String,
        cursor: String,
        at: String,
    },
    /// A feed couldn't be read, and why: said once for each reason, until
    /// it reads again.
    FeedFailing {
        feed: String,
        why: String,
        at: String,
    },
    /// A feed that couldn't be read reads again.
    FeedReads { feed: String, at: String },
    /// The loop couldn't run: no run started. Tried again at `retry_at`.
    Couldnt {
        why: String,
        at: String,
        retry_at: String,
        /// Last event in a refused wake. A later manual request can try
        /// again, but this same request must respect its retry deadline.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        through: Option<u64>,
        /// A goal check and an inbox wake retry independently.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        check: bool,
        /// Whether its file doesn't validate, which a valid file clears.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        file: bool,
    },
    /// A webhook's token, kept by digest only.
    Token {
        name: String,
        digest: String,
        at: String,
    },
}

/// A span of time a goal is judged over, `from` up to `until`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Window {
    pub from: String,
    pub until: String,
}

/// What a run the goal started is for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "for", rename_all = "snake_case", deny_unknown_fields)]
pub enum GoalRun {
    /// A check over `window`, answering for `subject`.
    Check {
        window: Window,
        subject: runx_contracts::Pinned,
    },
    /// The goal's `revise`, after it was missed over `window`.
    Revise { window: Window },
}

const fn changed_default() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_zero(count: &u32) -> bool {
    *count == 0
}

/// An event as its stream holds it: its type and its data apart.
pub(crate) fn split<E: Serialize>(event: &E) -> Result<(String, Value), serde_json::Error> {
    let mut whole = serde_json::to_value(event)?;
    let kind = whole
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let data = whole
        .as_object_mut()
        .and_then(|object| object.shift_remove("data"))
        .unwrap_or(Value::Null);
    Ok((kind, data))
}

/// An event from its stream's type and data.
pub(crate) fn join<E: for<'de> Deserialize<'de>>(
    kind: &str,
    data: Value,
) -> Result<E, serde_json::Error> {
    serde_json::from_value(serde_json::json!({ "type": kind, "data": data }))
}
