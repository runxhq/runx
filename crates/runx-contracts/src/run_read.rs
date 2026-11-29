//! One run as a host reads it: its summary, what it waits on, and its record
//! as events after a cursor. A host reconnects, recovers and shows progress
//! from this read alone, without a checkpoint reader or an output stream.
use serde::{Deserialize, Serialize};

use crate::host_protocol::{CallTarget, LoadedPackage, ResolutionRequest};
use crate::receipt::RunOutcome;
use crate::schema::{NonEmptyString, RunxSchema};
use crate::{Artifact, JsonObject};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum RunReadSchema {
    #[serde(rename = "runx.run_read.v1")]
    V1,
}

/// `runx history <run-id> --json`.
///
/// Events come stream by stream, each stream in version order: a run and its
/// child runs are streams of their own, and the store has no order across
/// them. The cursor holds the last version returned for every stream of the
/// run's tree, so a read after it never skips or repeats an event, including
/// in child runs that started after the earlier read. `run` and `waiting` are
/// read after the events, so they are never older than the last event
/// returned.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.run_read.v1")]
pub struct RunRead {
    pub schema: RunReadSchema,
    pub run: RunReadSummary,
    /// Every request the run waits on, in full, so a host can rebuild a
    /// person's decision after a crash: but for the turns of a child another
    /// driver works than its root's, which are in `turns`.
    pub waiting: Vec<WaitedRequest>,
    /// Each open turn of a child another driver works than its root's, never
    /// its invocation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turns: Vec<crate::WaitedTurn>,
    /// What the run returned, once it ended with a result: the exact public
    /// result recorded at seal, as a run's view carries it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<crate::JsonValue>,
    /// The result was recorded at seal but is larger than a run's view
    /// carries, so `result` is absent: the run's view says the same.
    #[serde(default, skip_serializing_if = "crate::schema::is_default")]
    pub result_too_large: bool,
    /// A step of the run read what's labelled `local_only`, so `result` is
    /// absent: what it returned is shown to the person in runx, and given to
    /// no model.
    #[serde(default, skip_serializing_if = "crate::schema::is_default")]
    pub result_local_only: bool,
    pub events: Vec<RunEventRecord>,
    /// Opaque. Pass it as `--after` to read what follows.
    pub cursor: NonEmptyString,
    /// Whether events past this page exist now.
    pub more: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct RunReadSummary {
    pub run_id: NonEmptyString,
    pub skill: NonEmptyString,
    /// Where the run's package was when it started: relative to the
    /// workspace when it lies inside it, else as recorded, so a reader knows
    /// whether the workspace owns it, runx installed it, or it lies outside.
    pub skill_path: NonEmptyString,
    pub method: NonEmptyString,
    pub state: RunState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<RunOutcome>,
    /// The execution package digest of the package the run loaded, not the
    /// registry's digest of the published package files a listing carries.
    pub package_digest: NonEmptyString,
    pub closure_digest: NonEmptyString,
    pub driver: RunDriver,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_id: Option<NonEmptyString>,
    /// Why it stopped, when its last step failed: that step's failure, as the
    /// record holds it, read from the run's whole record and never from one
    /// page of its events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<NonEmptyString>,
    /// Whether a process holds the run's driver lock now. A host that
    /// restarts reconciles once this is false.
    pub driven: bool,
    pub created_at: NonEmptyString,
    pub updated_at: NonEmptyString,
}

/// Where a run stands: from its latest event, and, for a run that's mid-step,
/// whether a process is driving it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    /// Mid-step, with a process driving it.
    Running,
    /// Mid-run with nothing driving it: its driver ended before it did, or
    /// none has taken it up yet. It goes on from its record when it's driven
    /// again, under its run id.
    Stopped,
    Paused,
    Sealed,
}

impl RunState {
    /// The serde label, for listings and filters.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Stopped => "stopped",
            Self::Paused => "paused",
            Self::Sealed => "sealed",
        }
    }
}

/// Who works a run's agent turns, fixed when it starts: the host it is
/// attached to, runx, which drives them (`--drive`), or nobody. A child of an
/// attached session is runx's only where the person said so, and nobody's
/// otherwise: its turn then ends saying what would let one work it
/// (surface.md section 5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunDriver {
    Attached,
    Managed,
    Unassigned,
}

/// A request the run waits on: its address, the digest an answer binds to,
/// and the request itself.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct WaitedRequest {
    pub address: NonEmptyString,
    pub request_digest: NonEmptyString,
    pub request: ResolutionRequest,
    /// Whether the person may answer it by asking for changes, `{approved:
    /// false, changes}`: it's the approval of one call a turn's agent made
    /// itself, which makes it again with them (control.md 5b). Any other
    /// request is answered as it asks.
    #[serde(default, skip_serializing_if = "crate::schema::is_default")]
    pub changes: bool,
}

/// One event of a run's record. It carries references and digests, never
/// outputs or secrets.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.run_event.v1")]
pub struct RunEventRecord {
    /// The stream: the run id, `<run>/<path>` for a child run, or
    /// `<run>/<step>@<attempt>` for the calls of a step of the run.
    pub stream: NonEmptyString,
    pub version: u64,
    /// When the event committed, for display only: it orders nothing.
    pub committed_at: NonEmptyString,
    pub event: RunEventFact,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RunEventFact {
    /// A run read by `runx history` is live by its origin: fixture
    /// providers exist only in a `runx test` evaluation, which begins with
    /// its own event no run read reads, and whose turns are answered by the
    /// test's scripted host. So a started run records no `providers`, and
    /// none should be added: every run it starts is live.
    Started {
        skill: NonEmptyString,
        method: NonEmptyString,
        /// What the admitted method says it does, when declared.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<NonEmptyString>,
        /// What started it: the source-tree digest each of its binaries
        /// reports.
        implementation: RunImplementation,
        /// Where it ran, as it was started: recorded then, never read from a
        /// reader's environment.
        ran_on: RanOn,
    },
    ChildStarted {
        parent: NonEmptyString,
        step_id: NonEmptyString,
        /// The skill the child runs, by its name, and the method of it.
        skill: NonEmptyString,
        method: NonEmptyString,
        /// What started it, decided from the child's own method.
        implementation: RunImplementation,
        /// Who works its turns, fixed when it starts. Absent for a child
        /// started before runx recorded it, which its root's driver works.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        driver: Option<RunDriver>,
    },
    Step {
        step_id: NonEmptyString,
        attempt: u32,
        succeeded: bool,
        receipt_id: NonEmptyString,
        /// The model an agent step's turn stated in its answer. Absent when
        /// the turn stated none, and on every other step.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<NonEmptyString>,
        /// What an agent step's turn used of its model, as its answer states
        /// it. Absent when the answer states none, and on every other step.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<crate::TurnUsage>,
        /// The host that gave an agent step's turn its answer, as the answer
        /// records it. Absent when the answer records none, and on every
        /// other step.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<TurnHost>,
        /// The step's output its record holds, as a call's is: a declined
        /// ask's decision with the person's reason, or a packet it returned.
        #[serde(default, skip_serializing_if = "JsonObject::is_empty")]
        output: JsonObject,
        /// Why a step that ran did not succeed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<NonEmptyString>,
    },
    Skipped {
        step_ids: Vec<NonEmptyString>,
    },
    Suspended {
        step_id: NonEmptyString,
        attempt: u32,
        hold: RunHold,
    },
    Call {
        step_id: NonEmptyString,
        attempt: u32,
        /// The address of the turn the call was made in; a script's calls
        /// belong to no turn.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<NonEmptyString>,
        index: u32,
        target: CallTarget,
        input_digest: NonEmptyString,
        /// The id its host pinned on the call.
        #[serde(skip_serializing_if = "Option::is_none")]
        call_id: Option<NonEmptyString>,
        /// The standing approval that admitted it on the approval floor,
        /// when one did.
        #[serde(skip_serializing_if = "Option::is_none")]
        standing: Option<Box<crate::StandingApproval>>,
        outcome: Box<RunCallOutcome>,
        /// Its host cancelled it. `outcome` is how it settled: `cancelled`
        /// when it hadn't started or only read, and otherwise as its effect
        /// actually ended.
        #[serde(default, skip_serializing_if = "crate::schema::is_default")]
        cancelled: bool,
        /// What the call asked of reuse, and what it was answered. Absent
        /// when it asked for none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reuse: Option<RunCallReuse>,
        /// The package a load bound, whether it completed or waits on the
        /// person's trust. Absent on every other call, and on a load refused
        /// before it bound one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        loaded: Option<Box<LoadedPackage>>,
    },
    /// A call runx's own driver made to its model in the turn the step
    /// holds, in order with the turn's calls.
    ModelCall {
        step_id: NonEmptyString,
        attempt: u32,
        call: Box<crate::ModelCall>,
    },
    /// A script read the clock: what `ctx.now()` returned at its position
    /// in its step, in milliseconds since the epoch, so its replay returns
    /// the same.
    Clock {
        step_id: NonEmptyString,
        attempt: u32,
        index: u32,
        millis: i64,
    },
    Sealed {
        outcome: RunOutcome,
        receipt_id: NonEmptyString,
        /// Who closed it, for a run its host closed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        closed_by: Option<crate::Actor>,
    },
    /// The person replaced the run's standing approvals for every later
    /// step.
    Standing {
        approvals: Vec<crate::StandingApproval>,
        /// The person who gave them.
        by: crate::Actor,
    },
    /// A resume admitted a person's decision on the request at `address`,
    /// before it took the run further; the run's next driver to reach the
    /// request uses it.
    Answered {
        address: NonEmptyString,
        request_digest: NonEmptyString,
        /// `sha256:` over the answer's value.
        answer_digest: NonEmptyString,
        /// Who decided, as the channel the decision came on knows them.
        by: crate::Actor,
    },
}

/// Where a run ran: on a person's machine, or a hosted runner, which sets
/// the hosted workspace policy every run it starts runs under.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum RanOn {
    Local,
    Hosted,
}

/// The host that answered a turn, as its answer records it. One run's turns
/// can each be answered by a different host over its life, so the host is
/// recorded per answer, never per run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TurnHost {
    /// runx, driving the turn through the provider it names. A `scripted`
    /// provider is a scripted model, never a real one.
    Drive { provider: NonEmptyString },
    /// An MCP client attached to the run, by the name and version its
    /// `initialize` gave.
    McpClient {
        name: NonEmptyString,
        version: NonEmptyString,
    },
}

/// Where a suspended step waits.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RunHold {
    /// On a request it raised.
    Request {
        address: NonEmptyString,
        request_digest: NonEmptyString,
    },
    /// On a bounded retry; the step has not started.
    Retry {
        address: NonEmptyString,
        request_digest: NonEmptyString,
    },
    /// On its retry after it was claimed: it reaches the world, and its
    /// effect may have happened.
    Claimed {
        address: NonEmptyString,
        request_digest: NonEmptyString,
    },
    /// On what the child run it started waits on.
    Child { run_id: NonEmptyString },
}

/// What a run was started by: the digest of the sources each binary was
/// built from, which each reports, so a build of other sources neither
/// resumes the run nor reuses what it did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct RunImplementation {
    /// The runtime's: the runx binary that drove it.
    pub runtime: NonEmptyString,
    /// The JavaScript worker's, as the worker gave it in its handshake.
    /// Present exactly when the run's own method can run JavaScript, a
    /// script step or a tool step on the worker; a run whose method has
    /// neither starts no worker and records none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<NonEmptyString>,
}

/// How a call stood when this event recorded it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum RunCallOutcome {
    Completed {
        succeeded: bool,
        receipt_id: NonEmptyString,
        /// The call's output its record holds: every field but those
        /// `outputs` names.
        #[serde(default, skip_serializing_if = "JsonObject::is_empty")]
        output: JsonObject,
        /// The call's output held by project artifacts: a turn's packet
        /// outputs and a script's fields past its inline bound.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        outputs: Vec<RunCallOutput>,
        /// Why a call that ran did not succeed.
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<NonEmptyString>,
        /// What it came to, in a line, as the call itself says it: a
        /// command's answer, a view read's uri, a tool's own summary.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        line: Option<NonEmptyString>,
    },
    /// Admission refused the call; nothing ran.
    Refused {
        reason: NonEmptyString,
    },
    /// A person declined its approval; nothing ran. Their words, when they
    /// gave any.
    Declined {
        #[serde(default, alias = "reason", skip_serializing_if = "Option::is_none")]
        said: Option<NonEmptyString>,
    },
    /// The person asked for changes before it ran, in their words; nothing
    /// ran, and its maker makes it again (control.md section 5b).
    ChangesAsked {
        changes: NonEmptyString,
    },
    /// The call could not run.
    Failed {
        reason: NonEmptyString,
    },
    Pending {
        address: NonEmptyString,
        request_digest: NonEmptyString,
    },
    /// Claimed and not settled: its effect may have happened, and it waits
    /// on its retry at `address`.
    Claimed {
        address: NonEmptyString,
        request_digest: NonEmptyString,
    },
    /// A safe read in flight: a crash that leaves it unsettled reruns it
    /// with nobody asked (D33).
    Executing,
    Child {
        run_id: NonEmptyString,
    },
    /// Its host cancelled it before it started, or while it only read:
    /// nothing it did is in effect.
    Cancelled,
    /// A script's wait settled at `at`, in milliseconds since the epoch,
    /// which is what the wait returns to the script.
    Waited {
        at: i64,
    },
    /// A script's read settled with the content of `artifact`.
    Read {
        artifact: Box<crate::Artifact>,
    },
    /// A script's read of a value of `size_bytes`, past `bound`, the
    /// worker's input bound, which it refused.
    TooLarge {
        size_bytes: u64,
        bound: u64,
    },
}

/// A project artifact holding one field of a call's output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct RunCallOutput {
    /// The output field it holds.
    pub output: NonEmptyString,
    pub artifact: Artifact,
}

#[cfg(test)]
mod tests {
    use super::{RunEventRecord, RunRead};

    #[test]
    fn a_read_round_trips_and_refuses_unknown_fields() -> Result<(), serde_json::Error> {
        let value = serde_json::json!({
            "schema": "runx.run_read.v1",
            "run": {
                "run_id": "run_1",
                "skill": "reply",
                "skill_path": "skills/reply",
                "method": "reply",
                "state": "paused",
                "package_digest": "sha256:p",
                "closure_digest": "sha256:c",
                "driver": "attached",
                "driven": false,
                "created_at": "2026-10-14T00:00:00Z",
                "updated_at": "2026-10-14T00:00:01Z"
            },
            "waiting": [{
                "address": "send.approval",
                "request_digest": "sha256:r",
                "request": {"kind": "approval", "id": "send.approval", "gate": {"id": "send.approval", "reason": "send it"}}
            }],
            "events": [
                {"stream": "run_1", "version": 1, "committed_at": "2026-10-14T00:00:00Z", "event": {"kind": "started", "skill": "reply", "method": "reply", "implementation": {"runtime": "sha256:runtime"}, "ran_on": "local"}},
                {"stream": "run_1", "version": 2, "committed_at": "2026-10-14T00:00:01Z", "event": {"kind": "suspended", "step_id": "send", "attempt": 1, "hold": {"kind": "request", "address": "send.approval", "request_digest": "sha256:r"}}},
                {"stream": "run_1/draft", "version": 3, "committed_at": "2026-10-14T00:00:01Z", "event": {"kind": "call", "step_id": "draft", "attempt": 1, "turn": "draft", "index": 0, "target": {"kind": "ask"}, "input_digest": "sha256:i", "call_id": "toolu_1", "outcome": {"status": "refused", "reason": "ask is not in the turn's allowance"}}}
            ],
            "cursor": "c1",
            "more": false
        });
        let read: RunRead = serde_json::from_value(value.clone())?;
        assert_eq!(serde_json::to_value(read)?, value);
        assert!(
            serde_json::from_value::<RunEventRecord>(serde_json::json!({
                "stream": "run_1", "version": 1, "committed_at": "t",
                "event": {"kind": "sealed", "outcome": "completed", "receipt_id": "sha256:x", "output": {}}
            }))
            .is_err(),
            "an event never carries an output"
        );
        Ok(())
    }
}

/// What a call that asked to reuse a result asked, and what it was answered
/// (reuse, D32): the source it settled from, or why it ran again, so reuse
/// that never fires shows up.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct RunCallReuse {
    /// How old a result it reused could be, counted from its original
    /// source, in seconds.
    pub max_age_seconds: u64,
    /// Only a result this model made, when the call named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<NonEmptyString>,
    pub decision: ReuseDecision,
}

/// Whether a call that asked to reuse a result reused one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReuseDecision {
    /// It settled from the source run whose receipt this is.
    Reused { from: NonEmptyString },
    /// It ran again, for this reason.
    Recomputed { reason: RecomputeReason },
}

/// Why a call that asked to reuse a result ran again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum RecomputeReason {
    /// No source holds a result for what it asked.
    NoCandidate,
    /// Its reuse identity couldn't be made, such as for a worker whose
    /// sources this build doesn't know: it ran as a plain call and indexed
    /// nothing, and an identical call won't hit either.
    NoIdentity,
    /// Its source's record can't show all it did and saw.
    Ineligible,
    /// The run's authority doesn't allow a read its source made.
    NotAllowed,
    /// What a step or turn of its source was given has changed.
    Changed,
    /// Its source is older than it allows.
    TooOld,
    /// Its source's model isn't the one it named, or names none.
    OtherModel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum CallReadSchema {
    #[serde(rename = "runx.call_read.v1")]
    V1,
}

/// One call a run made, read whole by its address (`call.read`): what it
/// called, its whole input, how it ended, the request of the turn that made
/// it, and, for a turn's script call, each call its script made, at its
/// position. A run's read names a call's input by its digest; this is where
/// it's read whole, as an artifact read in bounded pages, labelled with
/// everything it holds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.call_read.v1")]
pub struct CallRead {
    pub schema: CallReadSchema,
    pub run_id: NonEmptyString,
    /// The step's attempt that made it: its latest holding the index.
    pub attempt: u32,
    pub call: CallReadEntry,
    /// The request of the turn that made it, which holds the turn's task and
    /// what it was given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<ResolutionRequest>,
    /// The calls under it: a script call's, at their positions, a page at
    /// a time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calls: Vec<CallReadEntry>,
    /// The position its script's further calls are read from, passed as
    /// `call.read`'s `after`; absent once the page holds the last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<u32>,
}

/// One call as `call.read` gives it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct CallReadEntry {
    /// `<step>/<index>` in its run.
    pub address: NonEmptyString,
    pub target: CallTarget,
    pub input: JsonObject,
    pub outcome: RunCallOutcome,
}
