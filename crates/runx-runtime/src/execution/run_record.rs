//! The run record: the one durable record of a run.
//!
//! Every run is one `run` stream in the workspace's kernel store, keyed by its
//! id. The engine records each step, skip and suspension as it happens, each
//! step with the answers it consumed; the run's owner records its start and
//! its seal. An answer is recorded only by the step that used it, so an answer
//! the run refuses is never part of its record.
//! Step records, receipts and request and answer values are content-addressed
//! blobs committed with the event that names them, so each is stored once.
//!
//! Every append states the version its writer last read, so exactly one
//! driver advances a run; a second continuation is refused, never raced.
//! Replay rebuilds a run from its events alone. Resume, retries, history and
//! paused-request reads never read a receipt or any other file back as live
//! state.
//!
//! A nested skill step is a child run: its own stream, keyed
//! `<parent>/<step>`, that names its parent step. A test evaluation is a
//! run of its own that is never resumed or listed.
//!
//! While a run waits on a turn, each call the agent makes is a `call`
//! event naming the turn it belongs to. Calls never change where the run
//! waits: a run whose latest event is a call is still paused at its turn. A
//! call that runs a child skill links that child run; the child's own stream
//! records its progress.
//!
//! Everything a run waits on has an address: its request id at the root, and
//! `<path>#<id>` below it, the path being the child run's place under the
//! root. A paused run waits on every open request in its tree.

use crate::kernel::store::Source;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, OnceLock};

pub use runx_contracts::RunState;
use runx_contracts::javascript_worker::ScriptContext;
use runx_contracts::{
    CallAct, CallTarget, ContextEntry, JsonObject, JsonValue, ModelCallUsage, Receipt,
    ResolutionRequest, RunCallOutput, RunDriver, RunListEntry, RunOutcome, StandingApproval,
    UnreadableRun,
};
use runx_core::state_machine::StepAdmissionWitness;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::engine::{StepOutcome, StepRun};
use crate::config::ModelName;
use crate::kernel::authority::RunAuthority;
pub(crate) use crate::kernel::claim_link::ClaimId;
use crate::kernel::custody::Settlement;
use crate::kernel::store::{
    Append, Blob, Durability, Expected, Head, IndexedReceipt, KernelStore, KernelStoreError,
    Recorded, StreamEvent,
};

mod claim;
mod driver;
mod glance;
pub(crate) mod inbox;
mod read;
mod standing;
#[cfg(test)]
pub(crate) mod test_reads;
mod view;

pub use crate::execution::skill_front::answered;
pub(crate) use claim::retained_claim;
pub(crate) use driver::driven;
pub use driver::{DriverLock, drivers_elsewhere, released};
pub use glance::{Decision, GivenAnswer, RunGlance, Said, first_line, glance};
pub use read::{
    RunChanges, changes, departed_session, is_session, read_call, read_run, read_run_summary,
    run_has_inputs, setup_choices, stopped,
};
pub use standing::{
    RunJudged, RunStanding, RunWaits, persons, run_judged, run_progress, run_standing,
};

/// IDs of root runs with open heads, oldest activity first. Recheck the
/// record and drive ownership before resuming a candidate.
pub fn open_run_ids(
    env: &std::collections::BTreeMap<String, String>,
    cwd: &std::path::Path,
) -> Result<Vec<String>, RunRecordError> {
    let paths = crate::paths::RunxPaths::resolve(env, cwd);
    Ok(KernelStore::for_project(&paths)?.open_run_keys()?)
}

/// Read the signed receipt's recorded reason from the same snapshot as
/// settlement, without opening the destination directory or repairing it.
///
/// # Errors
/// Refuses a missing or mismatched seal.
pub fn sealed_reason(
    at: &impl crate::kernel::store::At,
    id: &str,
) -> Result<Option<String>, RunRecordError> {
    let read = at.moment();
    let invalid = || RunRecordError::Invalid {
        run_id: id.to_owned(),
        reason: "missing or mismatched sealed receipt".to_owned(),
    };
    let digest = read.sealed_receipt_blob(id)?.ok_or_else(invalid)?;
    let receipt: Receipt = read.blob_json(&digest)?;
    if receipt.id.as_str() != id {
        return Err(invalid());
    }
    Ok(receipt.seal.reason.map(|reason| reason.label().to_owned()))
}

/// The browser host's private run-state query. Only exact, terminal root
/// keys are returned. No run data, credentials, or operator context is opened.
///
/// # Errors
/// Returns why a root key or the workspace's store could not be read.
#[doc(hidden)]
pub fn browser_sealed_roots(
    path: &std::path::Path,
    roots: &[String],
) -> Result<Vec<String>, String> {
    if !path.is_absolute()
        || path.file_name()
            != Some(std::ffi::OsStr::new(
                crate::kernel::store::KERNEL_STORE_FILE,
            ))
        || roots.is_empty()
        || roots.len() > 64
    {
        return Err("invalid browser run-state query".to_owned());
    }
    let roots = roots
        .iter()
        .map(|root| validate_run_id(root))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())?;
    crate::kernel::store::sealed_root_keys(path, &roots).map_err(|error| error.to_string())
}
/// Decide whether to resolve a sealed submission before preparing live
/// code. A non-terminal head leaves the run stream unread for its driver.
///
/// # Errors
/// Refuses an invalid run ID or an unreadable store.
pub fn sealed_head(paths: &crate::RunxPaths, id: &str) -> Result<bool, RunRecordError> {
    let id = validate_run_id(id)?;
    let path = paths
        .project()
        .join(crate::kernel::store::KERNEL_STORE_FILE);
    if !path.is_file() {
        return Ok(false);
    }
    Ok(!crate::kernel::store::sealed_root_keys(&path, &[id])?.is_empty())
}

pub(crate) use read::{not_decided_by, read_call_pinned, reproduction};
pub use view::{Returned, returned, run_view};

/// A run this runx can't go on with: an earlier runx started it, and a run
/// goes on only under the runx that started it. Only the person's close
/// ends it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stranded {
    /// The runtime that started it, by its source digest.
    pub started_by: String,
    /// Why, in runx's words.
    pub why: String,
}

/// Whether this runx can go on with run `run_id` of the workspace at `cwd`,
/// decided from its record before anything moves: none when it can, or
/// when the run has ended.
///
/// # Errors
///
/// Returns that there's no such run, or why its record couldn't be read.
pub fn stranded(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
) -> Result<Option<Stranded>, RunRecordError> {
    let store = KernelStore::for_project(&crate::RunxPaths::resolve(env, cwd))?;
    RunLog::open(store, validate_run_id(run_id)?)?.stranded()
}

impl RunLog {
    /// Whether this runx can go on with the run, read from the record this
    /// log holds, so a driver that asks reads it no more than it would.
    pub(crate) fn stranded(&self) -> Result<Option<Stranded>, RunRecordError> {
        let Some(record) = self.load()? else {
            return Err(RunRecordError::UnknownRun {
                run_id: self.0.run_id.clone(),
            });
        };
        let Origin::Run(started) = &record.origin else {
            return Ok(None);
        };
        if record.sealed.is_some() {
            return Ok(None);
        }
        stranded_by(started, || self.in_flight())
    }

    /// Whether the run's tree holds an act in flight: one it claimed that
    /// may have reached the world, whose end runx doesn't know. A run with
    /// one goes on only under the runx that started it; any other goes on
    /// under any runx that keeps its store's version (run-across-upgrades
    /// §1), until stored runs prove an act in flight across builds too.
    pub(crate) fn in_flight(&self) -> Result<bool, RunRecordError> {
        let store = &self.0.store;
        let root = crate::kernel::store::tree_of(&self.0.run_id);
        self.kept().claims.in_flight(store, root)
    }
}

/// Whether this runx can go on with an unsealed run started as `started`:
/// one an earlier runx started, with an act in flight (`in_flight`, read
/// only when it matters), goes on only under that runx.
pub(crate) fn stranded_by(
    started: &Started,
    in_flight: impl FnOnce() -> Result<bool, RunRecordError>,
) -> Result<Option<Stranded>, RunRecordError> {
    if crate::implementation::continuing(&started.implementation).is_none() || !in_flight()? {
        return Ok(None);
    }
    Ok(Some(Stranded {
        started_by: started.implementation.runtime.to_string(),
        why: format!(
            "{}. The previous runtime stopped while an act of its was under way. Check the outcome before closing this run.",
            crate::implementation::IN_FLIGHT
        ),
    }))
}

/// When a bounded retry its hold records due at `due_at` is due: one recorded
/// before retries carried their time is due already.
#[must_use]
pub(crate) fn retry_due(due_at: Option<&str>) -> chrono::DateTime<chrono::Utc> {
    due_at
        .and_then(|due| chrono::DateTime::parse_from_rfc3339(due).ok())
        .map_or(chrono::DateTime::UNIX_EPOCH, |due| {
            due.with_timezone(&chrono::Utc)
        })
}

/// Bind an earlier start to the original execution directory
/// explicitly verified by the operator. This never drives or answers it.
///
/// # Errors
///
/// Refuses a different workspace, closure, outstanding journal, child,
/// sealed run, active driver or run already bound to a workspace.
pub fn confirm_workspace(
    paths: &crate::RunxPaths,
    run_id: &str,
    workspace: &std::path::Path,
    closure_digest: &str,
) -> Result<(), RunRecordError> {
    let run_id = validate_run_id(run_id)?;
    let invalid = |reason: &str| RunRecordError::Invalid {
        run_id: run_id.to_owned(),
        reason: reason.to_owned(),
    };
    if !workspace.is_absolute()
        || paths.workspace().canonicalize().ok().as_deref() != Some(workspace)
    {
        return Err(invalid(
            "supply the original canonical workspace from that same workspace",
        ));
    }
    let _driver = DriverLock::acquire(paths, run_id)?;
    let store = KernelStore::for_project(paths)?;
    let log = RunLog::open(Arc::clone(&store), run_id)?;
    let Some(record) = log.load()? else {
        return Err(invalid("missing start"));
    };
    let Origin::Run(mut started) = record.origin else {
        return Err(invalid("only a top-level run can be confirmed"));
    };
    if record.sealed.is_some() {
        return Err(invalid("a sealed run cannot be confirmed"));
    }
    if let Some(reason) = log.stranded()? {
        return Err(invalid(&format!(
            "{} Reconcile the outstanding act on its original runtime before confirming the workspace.",
            reason.why
        )));
    }
    if let Some(bundle) = &started.bundled
        && crate::registry::bundled_name(&paths.installed(&started.skill_path), paths).as_ref()
            != Some(bundle)
    {
        return Err(invalid(
            "the original bundled installation does not belong to this home",
        ));
    }
    let confirmation = || ConfirmedWorkspace {
        workspace: workspace.to_path_buf(),
        closure_digest: closure_digest.to_owned(),
    };
    started.confirm(confirmation()).map_err(invalid)?;
    if !crate::filesystem::check_original_root(&store, run_id, workspace)
        .map_err(|error| invalid(&error.to_string()))?
    {
        return Err(invalid("an unfinished change belongs to another workspace"));
    }
    crate::skill_package::kept::confirm_placement(paths, workspace, &started)
        .map_err(|error| invalid(&error.to_string()))?;
    log.append(
        RunEvent::WorkspaceConfirmed(confirmation()),
        Vec::new(),
        Durability::Durable,
    )
}

/// One event in a run's stream.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum RunEvent {
    Started(Box<Started>),
    SetupChanged(SetupRequest),
    SetupCompleted(Box<SetupCompleted>),
    SetupBound(runx_contracts::admission::ConnectionSelections),
    ChildStarted(Box<ChildStarted>),
    EvaluationStarted(Box<EvaluationStarted>),
    Step(Box<StepEvent>),
    Skipped(Skipped),
    Suspended(Box<SuspendedEvent>),
    Call(Box<CallEvent>),
    ModelCall(Box<ModelCallEvent>),
    Clock(Box<ClockEvent>),
    Consumed(Box<ConsumedEvent>),
    Sealed(Box<SealedEvent>),
    Answered(Box<AnsweredEvent>),
    Standing(Box<StandingEvent>),
    WorkspaceConfirmed(ConfirmedWorkspace),
}

impl StreamEvent for RunEvent {
    const KIND: &'static str = "run";

    fn event_type(&self) -> &'static str {
        match self {
            Self::Started(_) => "started",
            Self::SetupChanged(_) => "setup_changed",
            Self::SetupCompleted(_) => "setup_completed",
            Self::SetupBound(_) => "setup_bound",
            Self::ChildStarted(_) => "child_started",
            Self::EvaluationStarted(_) => "evaluation_started",
            Self::Step(_) => "step",
            Self::Skipped(_) => "skipped",
            Self::Suspended(_) => "suspended",
            Self::Call(_) => "call",
            Self::ModelCall(_) => "model_call",
            Self::Clock(_) => "clock",
            Self::Consumed(_) => CONSUMED,
            Self::Sealed(_) => "sealed",
            Self::Answered(_) => ANSWERED,
            Self::Standing(_) => "standing",
            Self::WorkspaceConfirmed(_) => "workspace_confirmed",
        }
    }
}

/// The event type of an answer a resume admitted.
const ANSWERED: &str = "answered";

/// The event type of the answers a step, call or claim consumed.
const CONSUMED: &str = "consumed";

/// Why a call or step failed whose retry a person answered `{"retry":
/// false}`, as a host and a script read it.
pub(crate) const RETRY_DECLINED: &str = "retry_declined";

/// The person's standing approvals, replacing the run's set for every later
/// step.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StandingEvent {
    approvals: Vec<StandingApproval>,
    /// The person who gave them.
    by: runx_contracts::Actor,
}

/// A prerequisite, bound to the recorded submission and stored as an artifact.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SetupRequest {
    request: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SetupCompleted {
    authority: Option<RunAuthority>,
    implementation: runx_contracts::RunImplementation,
    admitted_at: String,
}

const SETUP_REQUEST_ID: &str = "setup/launch";

impl SetupRequest {
    fn read(&self, store: &impl Source) -> Result<PendingRequest, RunRecordError> {
        Ok(PendingRequest {
            id: SETUP_REQUEST_ID.to_owned(),
            value: store.blob_json(&self.request)?,
            digest: self.request.clone(),
            changes: false,
        })
    }
}

/// What a top-level run is bound to. A pinned run id is a submission
/// identity: a continuation under it must present the same identity.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Started {
    pub skill: String,
    /// The path the skill was loaded from, for `runx resume`.
    pub skill_path: String,
    /// The project owner's workspace, or the external workspace selected
    /// when the run started. Only an earlier record can omit this field.
    #[serde(
        default,
        deserialize_with = "read_workspace",
        skip_serializing_if = "Option::is_none"
    )]
    pub execution_workspace: Option<std::path::PathBuf>,
    pub method: String,
    /// The invoked method's description from the admitted package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub package_digest: String,
    pub closure_digest: String,
    /// The `runx/<name>` its package bound as when it started, when it was a
    /// skill this runx bundles: a continuation goes on as it, from the home's
    /// own copy of the bytes it started on, though a later runx carries
    /// other bytes for the skill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundled: Option<String>,
    /// Blob: the run's inputs.
    pub inputs: String,
    /// Canonical paths admitted from the original inputs.
    #[serde(default, skip_serializing_if = "crate::services::InputPaths::is_empty")]
    pub input_paths: crate::services::InputPaths,
    /// Blob: the caller's current and historical context, when supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_authority: Option<RunAuthority>,
    /// The act its invoker stated, which the run's steps read as `$run.act`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub act: Option<CallAct>,
    /// Who works the run's turns, fixed when it starts.
    pub driver: RunDriver,
    /// The model runx's driver works its turns on, fixed when it starts:
    /// absent for the default, and for a run started before runx kept it,
    /// which ran on the default.
    #[serde(default, skip_serializing_if = "ModelName::is_default")]
    pub model: ModelName,
    /// The operator context the run was prepared with, held for every pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepared: Option<crate::execution::prepared_skill::PreparedContext>,
    /// The registry reference the run buys, when its method is one the
    /// registry sells: the kernel buys it rather than run it (S10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purchase: Option<String>,
    /// What started it: the source-tree digest each of its binaries reports.
    /// A resume under another is refused.
    pub implementation: runx_contracts::RunImplementation,
    /// A start written while a host could open a run's streams under a scope
    /// of its own: read, and kept for nothing (the loop contract's §13).
    #[serde(default, skip_serializing)]
    stream_scope: Option<JsonValue>,
    /// Where it ran, as it was started.
    pub ran_on: runx_contracts::RanOn,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    setup: Option<SetupRequest>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    connections: runx_contracts::admission::ConnectionSelections,
}

fn read_workspace<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> Result<Option<std::path::PathBuf>, D::Error> {
    let path = std::path::PathBuf::deserialize(decoder)?;
    if path.is_absolute() || path == std::path::Path::new(".") {
        Ok(Some(path))
    } else {
        Err(serde::de::Error::custom("invalid execution workspace"))
    }
}

/// An operator confirmation is metadata, not an answer. It preserves
/// both the original start and the position of every pending request.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmedWorkspace {
    workspace: std::path::PathBuf,
    closure_digest: String,
}

impl Started {
    fn confirm(&mut self, confirmation: ConfirmedWorkspace) -> Result<(), &'static str> {
        if self.execution_workspace.is_some() {
            return Err("only an earlier start with no workspace can be confirmed");
        }
        if self.closure_digest != confirmation.closure_digest
            || !confirmation.workspace.is_absolute()
        {
            return Err("the original closure and absolute workspace must match");
        }
        self.execution_workspace = Some(confirmation.workspace);
        Ok(())
    }

    /// Only the explicit project-owner marker survives relocation.
    /// An absolute or unmarked start must match every journal root.
    pub(crate) fn can_relocate(&self) -> bool {
        self.execution_workspace.as_deref() == Some(std::path::Path::new("."))
    }

    /// Whether it is an attached host's session: a run of runx's own agent's
    /// session method.
    pub(crate) fn is_session(&self) -> bool {
        self.bundled.as_deref() == Some(runx_parser::AGENT_SKILL)
            && self.method == runx_parser::SESSION_TASK
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChildStarted {
    pub parent: String,
    pub step_id: String,
    /// The skill the child runs, by its name, and the method of it.
    pub skill: String,
    pub method: String,
    /// Blob: the child's materialized inputs.
    pub inputs: String,
    /// Canonical inputs within the parent run's admitted reach.
    #[serde(default, skip_serializing_if = "crate::services::InputPaths::is_empty")]
    pub input_paths: crate::services::InputPaths,
    /// The act the parent's step gave the child, read as its `$run.act`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub act: Option<CallAct>,
    /// What started it, decided from its own method.
    pub implementation: runx_contracts::RunImplementation,
    /// Where its tools may go: its parent's reach, narrowed by the step that
    /// started it and then by its method.
    pub reach: runx_contracts::Reach,
    /// Who works its turns, fixed when it starts. Absent for a child started
    /// before runx recorded it, which its root's driver works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver: Option<RunDriver>,
    /// The model runx's driver works its turns on, fixed when it starts:
    /// absent for the default, and for a child started before runx kept it.
    #[serde(default, skip_serializing_if = "ModelName::is_default")]
    pub model: ModelName,
    pub created_at: String,
}

/// A test evaluation: a fixture run against its target, never resumed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EvaluationStarted {
    pub fixture: String,
    pub target: String,
    /// The target's method the fixture runs.
    pub method: String,
    pub created_at: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StepEvent {
    step_id: String,
    attempt: u32,
    /// Blob: [`RecordedStep`].
    record: String,
    /// Blob: the step receipt.
    receipt: String,
    /// Blobs: the step's nested receipts, descendants before their roots.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    nested: Vec<String>,
    /// The answers the step consumed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    answers: Vec<AnswerEvent>,
}

/// A step's record without its receipts, which are blobs of their own.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordedStep {
    skill: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    method: Option<String>,
    contract: JsonObject,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    artifact_outputs: BTreeSet<String>,
    outcome: StepOutcome,
    admission_witness: StepAdmissionWitness,
    /// Where what the step made may be shared, as it ran: a resumed run reads
    /// it here and never derives it again from what holds now.
    labels: runx_contracts::ArtifactLabels,
    /// What the step was given, as one digest, when it could be made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    input_digest: Option<String>,
    /// The operation owner's read identity, when every pin could be recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    operation_read_identity: Option<String>,
    /// What its turn used, for an agent step, whether it answered or failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    usage: Option<runx_contracts::TurnUsage>,
    /// The person's no to a gate that stopped its child run, so every replay
    /// of the step, a turn's call's included, reads it (control.md 5c).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    declined: Option<NoEvent>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Skipped {
    step_ids: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SuspendedEvent {
    step_id: String,
    attempt: u32,
    hold: HoldEvent,
    /// The answers a claim consumed: the acknowledgement that runs a claimed
    /// step again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    answers: Vec<AnswerEvent>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum HoldEvent {
    /// The step asked its host and is waiting for the answer.
    Request {
        request_id: String,
        request: String,
        digest: String,
        /// At a step that makes calls, an agent's turn or a script, its calls
        /// that still wait, so what the step waits on is read from its hold
        /// alone.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        waiting: Vec<WaitingCallEvent>,
        /// Whether the person may ask for changes to it: the step's own
        /// approval, in a run whose caller makes it again, before anything
        /// in the run acted (control.md 5c).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        changes: bool,
    },
    /// The step's child run holds the request.
    Child { run_id: String },
    /// The step has not started: it waits for a bounded retry, which the
    /// driver that reaches it after `due_at` runs.
    Retry {
        request_id: String,
        request: String,
        digest: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        due_at: Option<String>,
    },
    /// The step reaches the world and was claimed before it ran. Until its
    /// step event follows it may have run, so the run waits on this retry
    /// rather than running it again unseen.
    Claimed {
        request_id: String,
        request: String,
        digest: String,
        /// Whether its work leaves something behind, a change or a charge,
        /// as a free read doesn't: a cancel that finds only free reads
        /// claimed changed nothing. A record that doesn't say is taken as one
        /// that does.
        #[serde(default = "claimed_effect")]
        effect: bool,
        /// Whether what it leaves is only its package's own store state.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        own_state: bool,
        /// Whether the runx that claimed it links each attempt its act
        /// makes to it (run-across-upgrades.md §3): a claim with no link
        /// then made none, and one made without this never shows by its
        /// links whether it was sent.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        links: bool,
    },
}

/// What a claimed step's or call's work leaves behind, recorded with its
/// claim so a reader of the run knows what may have changed without
/// deciding again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Leaves {
    /// Nothing: a free read.
    Nothing,
    /// A change only to its package's own store state: keyed appends the
    /// approval floor exempts, and that a host judging what a run did to the
    /// world doesn't count.
    OwnState,
    /// A change or a charge in the workspace or at a provider.
    World,
}

impl Leaves {
    /// Whether it leaves anything: a cancel that finds only free reads
    /// claimed changed nothing.
    pub(crate) const fn effect(self) -> bool {
        !matches!(self, Self::Nothing)
    }

    const fn own_state(self) -> bool {
        matches!(self, Self::OwnState)
    }
}

/// What a claim recorded before the claim said whether its work changes the
/// world is taken as: one that may.
fn claimed_effect() -> bool {
    true
}

/// A call a step made: an agent during its turn, or a script. A later event
/// with the same index settles a call that was pending.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CallEvent {
    step_id: String,
    attempt: u32,
    /// The request the turn answers, so the run's latest event still names
    /// what it waits on. A script's calls belong to no turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn: Option<TurnRequestEvent>,
    index: u32,
    /// The id its host pinned on the call, unique within its turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    call_id: Option<String>,
    target: CallTarget,
    /// Blob: the call's input.
    input: String,
    /// Blob: the context a script gave its skill call's child run, when it
    /// gave any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    context: Option<String>,
    outcome: CallOutcomeEvent,
    /// The standing approval that admitted it on the approval floor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    standing: Option<StandingApproval>,
    /// The answers the call consumed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    answers: Vec<AnswerEvent>,
    /// Its host cancelled it; its outcome is how it settled.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    cancelled: bool,
    /// The most a field of its result held inline when it reached a script:
    /// each field past it reached the script by reference to its artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inline_bound: Option<u64>,
    /// What it asked of reuse and what it was answered, recorded once so
    /// recovery reads the same choice and never decides again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reuse: Option<runx_contracts::RunCallReuse>,
    /// The reuse identity of a call that asked, on each of its events, so the
    /// child it runs is indexed under it when it settles, after a resume too.
    /// Never in the run's read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reuse_identity: Option<String>,
    /// A turn's call leaves its run paused at the turn: the turn's calls that
    /// still wait once it is recorded, itself among them while it waits, in
    /// order, so what the turn waits on is read from its latest call alone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    waiting: Vec<WaitingCallEvent>,
    /// Where what its maker had seen when it made the call may be shared,
    /// whatever the call came to: a read of the call is labelled by it. A
    /// record that doesn't say is read as what its step read says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    given: Option<runx_contracts::ArtifactLabels>,
}

/// A call of a step that still waits, and on what, as its latest event left
/// it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "on", rename_all = "snake_case", deny_unknown_fields)]
enum WaitingCallEvent {
    /// Its own ask, approval or wait, or the retry of a claim that never
    /// settled.
    Request {
        index: u32,
        request_id: String,
        /// Blob: the request.
        request: String,
        digest: String,
        /// Whether the person may ask for changes to it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        changes: bool,
    },
    /// What the child run it started waits on.
    Child { index: u32, run_id: String },
}

impl WaitingCallEvent {
    /// What call `index`, settled by `outcome`, waits on; nothing once it
    /// has ended.
    fn of(index: u32, outcome: &CallOutcomeEvent) -> Option<Self> {
        match outcome {
            CallOutcomeEvent::Pending {
                request_id,
                request,
                digest,
                changes,
            } => Some(Self::Request {
                index,
                request_id: request_id.clone(),
                request: request.clone(),
                digest: digest.clone(),
                changes: *changes,
            }),
            CallOutcomeEvent::Claimed {
                request_id,
                request,
                digest,
                ..
            } => Some(Self::Request {
                index,
                request_id: request_id.clone(),
                request: request.clone(),
                digest: digest.clone(),
                changes: false,
            }),
            CallOutcomeEvent::Child { run_id } => Some(Self::Child {
                index,
                run_id: run_id.clone(),
            }),
            // A safe read in flight waits on nothing: it reruns by itself.
            CallOutcomeEvent::Executing
            | CallOutcomeEvent::Completed { .. }
            | CallOutcomeEvent::Refused { .. }
            | CallOutcomeEvent::Declined { .. }
            | CallOutcomeEvent::ChangesAsked { .. }
            | CallOutcomeEvent::Failed { .. }
            | CallOutcomeEvent::RetryDeclined
            | CallOutcomeEvent::Cancelled
            | CallOutcomeEvent::Waited { .. }
            | CallOutcomeEvent::Read { .. }
            | CallOutcomeEvent::TooLarge { .. } => None,
        }
    }
}

/// The answers call `index` of `step_id`'s `attempt` used, on its run's own
/// stream, where the call itself is on its step's: what the run consumed,
/// read without its calls.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConsumedEvent {
    step_id: String,
    attempt: u32,
    index: u32,
    answers: Vec<AnswerEvent>,
}

/// A call runx's own driver made to its model in the turn `step_id`'s
/// `attempt` holds, as it ended (control.md §2).
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelCallEvent {
    step_id: String,
    attempt: u32,
    call: runx_contracts::ModelCall,
}

/// A script read the clock: what `ctx.now()` returned at its position in its
/// step, so replay returns the same.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClockEvent {
    step_id: String,
    attempt: u32,
    index: u32,
    /// Milliseconds since the epoch.
    millis: i64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TurnRequestEvent {
    request_id: String,
    /// Blob: the turn's request.
    request: String,
    digest: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum CallOutcomeEvent {
    /// The call ran as a step: blobs of its record and receipts, and its
    /// output as the project artifacts a host reads it from.
    Completed {
        record: String,
        receipt: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        nested: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        outputs: Vec<RunCallOutput>,
        /// What it came to, in a line, as the call itself says it, read from
        /// its whole output before an artifact held any field of it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        line: Option<String>,
    },
    /// Admission refused the call; nothing ran.
    Refused { reason: String },
    /// A person declined its approval; nothing ran. Their words, when they
    /// gave any; an older record kept runx's account under `reason`.
    Declined {
        #[serde(default, alias = "reason", skip_serializing_if = "Option::is_none")]
        said: Option<String>,
    },
    /// The person asked for changes before it ran, in their words; nothing
    /// ran, and its turn's agent makes it again (control.md 5b).
    ChangesAsked { changes: String },
    /// The call could not run.
    Failed { failure: crate::Failure },
    /// A person answered the call's retry `{"retry": false}`: it failed,
    /// and its act stays as custody holds it.
    RetryDeclined,
    /// The call waits on its own ask or approval.
    Pending {
        request_id: String,
        request: String,
        digest: String,
        /// Whether the person may ask for changes to it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        changes: bool,
    },
    /// The call was claimed and has not settled, so its effect may have
    /// happened: it waits on its retry.
    Claimed {
        request_id: String,
        request: String,
        digest: String,
        /// Whether its work leaves something behind, a change or a charge.
        #[serde(default = "claimed_effect")]
        effect: bool,
        /// Whether what it leaves is only its package's own store state.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        own_state: bool,
        /// Whether the runx that claimed it links each attempt its act
        /// makes to it (run-across-upgrades.md §3): a claim with no link
        /// then made none, and one made without this never shows by its
        /// links whether it was sent.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        links: bool,
    },
    /// A safe read was claimed and has not settled: a crash that leaves it
    /// so reruns it with nobody asked (D33).
    Executing,
    /// The call runs a child skill as `run_id`, and waits on what that run
    /// waits on.
    Child { run_id: String },
    /// Its host cancelled it before it started, or while it only read:
    /// nothing it did is in effect.
    Cancelled,
    /// A script's wait settled at `at`, in milliseconds since the epoch.
    Waited { at: i64 },
    /// A script's read settled with the content of `artifact`.
    Read {
        artifact: Box<runx_contracts::Artifact>,
    },
    /// A script's read of a value of `size_bytes`, past the worker's input
    /// `bound`, which it refused.
    TooLarge { size_bytes: u64, bound: u64 },
}

/// An answer a step consumed, bound to the request it answered.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AnswerEvent {
    request_id: String,
    request_digest: String,
    /// Blob: the answer.
    value: String,
    /// Who gave it, as the channel it came on knows them.
    by: runx_contracts::Actor,
    /// The turn's `input_digest`, when the answer is an agent turn's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    input_digest: Option<String>,
    /// The type of the approval gate the answer decided, when it answered
    /// an approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gate: Option<String>,
}

/// A person's decision a resume admitted, in the stream of the run that
/// raised its request, before any step used it. The first later step, call or claim of
/// that stream that consumes the same request uses it; a later admission to
/// the same request replaces it until then.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AnsweredEvent {
    /// The address of the request answered.
    request_id: String,
    request_digest: String,
    /// Blob: the answer.
    value: String,
    /// The person who decided, as the channel it came on knows them.
    by: runx_contracts::Actor,
}

/// The person's no, as a record keeps it: their words, when they gave any,
/// and whether those words ask for changes. An older record kept a string,
/// read as the words it was given.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
enum NoEvent {
    No {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        said: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        changes: bool,
    },
    Words(String),
}

impl NoEvent {
    fn of(no: &crate::approval::No) -> Self {
        Self::No {
            said: no.said.clone(),
            changes: no.changes,
        }
    }

    fn no(self) -> crate::approval::No {
        match self {
            Self::No { said, changes } => crate::approval::No { said, changes },
            Self::Words(said) => crate::approval::No {
                said: Some(said),
                changes: false,
            },
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SealedEvent {
    outcome: RunOutcome,
    /// The run's receipt.
    receipt_id: String,
    /// Blob: the run's receipt.
    receipt: String,
    /// Blob: the public result the run sealed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    terminal_result: Option<String>,
    /// The deciding layer's reason, also when no step ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stop: Option<crate::Failure>,
    /// The same refusal returned to the caller when the run sealed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refusal: Option<JsonObject>,
    /// The person's no to a gate that stopped it, when they gave one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    declined: Option<NoEvent>,
    /// Who closed it, for a run its host closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    closed_by: Option<runx_contracts::Actor>,
}

/// The caller's context, stored as one blob, and the person's standing
/// rules where the run works, read as it started and held for its life.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CallerContext {
    pub current: Vec<ContextEntry>,
    pub historical: Vec<ContextEntry>,
    /// The person's standing rules, which runx read, never the caller's:
    /// a continuation's host brings none of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<ContextEntry>,
    /// Why the run exists, in the person's words, which runx read from what
    /// started it (`run_goal`), never the caller's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<ContextEntry>,
}

/// An answer a step consumed: who gave it, and the request it was bound to.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Answer {
    pub request_id: String,
    pub request_digest: String,
    pub value: JsonValue,
    pub by: runx_contracts::Actor,
    /// An agent turn's `input_digest`: what the turn asked, beside the
    /// address and run its request names.
    pub input_digest: Option<String>,
    /// The type of the approval gate the answer decided, when it answered
    /// an approval, so a person's approval to spend on a read is told from
    /// any other answer.
    pub gate: Option<String>,
}

/// Where a suspended run waits.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Hold {
    Request(PendingRequest),
    Child(String),
    /// A bounded retry: runx runs the step again itself once it is due.
    Retry {
        request: PendingRequest,
        due_at: Option<String>,
    },
    /// A claimed step that never settled: it runs again only on the person's
    /// acknowledgement of its retry.
    Claimed(PendingRequest),
}

/// A request a run is waiting on, with the digest an answer must bind to.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PendingRequest {
    pub id: String,
    pub value: JsonValue,
    pub digest: String,
    /// Whether the person may answer it by asking for changes: it's the
    /// approval of one call a turn's agent made itself, which makes it again
    /// with them (control.md 5b). Only a turn records one so.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub changes: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Suspension {
    pub step_id: String,
    pub attempt: u32,
    pub hold: Hold,
    /// The version its event was committed at on the run's stream: a
    /// claim's id, with the run.
    pub version: u64,
    /// Whether a claim it holds was made by a runx that links its act's
    /// attempts to it.
    pub links: bool,
}

/// A call an agent made during its turn, as its latest event settled it.
#[derive(Clone, Debug)]
pub(crate) struct RecordedCall {
    pub step_id: String,
    pub attempt: u32,
    pub index: u32,
    pub call_id: Option<String>,
    pub target: CallTarget,
    pub input: JsonObject,
    /// The context a script gave its skill call's child run.
    pub context: Vec<ScriptContext>,
    pub standing: Option<StandingApproval>,
    pub outcome: CallOutcome,
    /// What the person did with the requests it waited on itself, oldest
    /// first, each said as its caller is told it.
    pub answered: Vec<String>,
    /// A completed call's output as project artifacts.
    pub outputs: Vec<RunCallOutput>,
    /// The place of the call's latest event among its step's call events, so
    /// its calls read back in the order they settled.
    pub order: u64,
    /// Its host cancelled it; its outcome is how it settled.
    pub cancelled: bool,
    /// The most a field of its result held inline when it reached a script.
    pub inline_bound: Option<u64>,
    /// What it asked of reuse and what it was answered, from its first event.
    pub reuse: Option<runx_contracts::RunCallReuse>,
    /// The reuse identity its child is indexed under, when it asked.
    pub reuse_identity: Option<String>,
    /// The version its latest event was committed at on its step's calls
    /// stream: a claimed call's claim id, with that stream.
    pub version: u64,
    /// Whether a claim it is was made by a runx that links its act's
    /// attempts to it.
    pub links: bool,
}

impl CallOutcome {
    /// A person's no to the approval a call waited on: a decline, or, when
    /// their words ask for changes, those (control.md 5b).
    /// How a call the person said `no` to settles: asked to change, when
    /// their words ask it, or declined.
    pub(crate) fn no(no: crate::approval::No) -> Self {
        match no {
            crate::approval::No {
                said: Some(changes),
                changes: true,
            } => Self::ChangesAsked(changes),
            crate::approval::No { said, .. } => Self::Declined(said),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum CallOutcome {
    Completed(Box<StepRun>),
    Refused(String),
    /// A person declined its approval; nothing ran. Their words, when they
    /// gave any.
    Declined(Option<String>),
    /// The person asked for changes before it ran, in their words; nothing
    /// ran, and its turn's agent makes it again (control.md 5b).
    ChangesAsked(String),
    Failed(Box<crate::Failure>),
    /// A person answered its retry `{"retry": false}`: it failed with
    /// [`RETRY_DECLINED`], its act left as custody holds it.
    RetryDeclined,
    /// Waits on its own ask or approval.
    Pending(PendingRequest),
    /// Claimed and not settled: waits on its retry.
    Claimed(PendingRequest),
    /// A safe read claimed and not settled, which waits on nothing: a crash
    /// that leaves it so reruns it with nobody asked (D33).
    Executing,
    /// Runs a child skill as this run, and waits on what it waits on.
    Child(String),
    /// Its host cancelled it before it started, or while it only read.
    Cancelled,
    /// A script's wait settled at this time, in milliseconds since the epoch.
    Waited(i64),
    /// A script's read settled with this artifact's content.
    Read(Box<runx_contracts::Artifact>),
    /// A script's read of a value of `size_bytes`, past the worker's input
    /// `bound`, which it refused.
    TooLarge {
        size_bytes: u64,
        bound: u64,
    },
}

/// What a call records: its turn, if a turn made it, its place in its step,
/// and how it ended.
pub(crate) struct CallRecord<'a> {
    pub step_id: &'a str,
    pub attempt: u32,
    pub turn: Option<&'a PendingRequest>,
    pub index: u32,
    pub call_id: Option<&'a str>,
    pub target: &'a CallTarget,
    pub input: &'a JsonObject,
    /// The context a script gave its skill call's child run.
    pub context: &'a [ScriptContext],
    pub outcome: &'a CallOutcome,
    /// A completed call's output, persisted as project artifacts.
    pub outputs: &'a [RunCallOutput],
    /// The standing approval that admitted it on the approval floor.
    pub standing: Option<&'a StandingApproval>,
    pub answers: &'a [Answer],
    /// Its host cancelled it; `outcome` is how it settled.
    pub cancelled: bool,
    /// The most a field of its result holds inline as it reaches a script.
    pub inline_bound: Option<u64>,
    /// What it asked of reuse and what it was answered.
    pub reuse: Option<&'a runx_contracts::RunCallReuse>,
    /// The reuse identity its child is indexed under, when it asked.
    pub reuse_identity: Option<&'a str>,
    /// How durable its commit is: durable where it claims what reaches the
    /// world or answers the host, ordered otherwise.
    pub durability: Durability,
    /// For a claimed call, what its work may leave behind.
    pub effect: Leaves,
    /// Whether, claimed, its act's attempts are linked to its claim.
    pub links: bool,
    /// Where what its maker had seen when it made the call may be shared:
    /// what its step was given and had read, and its input.
    pub given: runx_contracts::ArtifactLabels,
}

/// How a run began.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Origin {
    Run(Box<Started>),
    Child(Box<ChildStarted>),
    Evaluation(Box<EvaluationStarted>),
}

/// One replayed step-level fact, in stream order.
#[derive(Clone, Debug)]
pub(crate) enum Replayed {
    Step(Box<StepRun>),
    Skipped(Vec<String>),
}

#[derive(Clone, Debug)]
pub(crate) struct Sealed {
    pub outcome: RunOutcome,
    pub receipt: Receipt,
    pub terminal_result: Option<JsonValue>,
    pub stop: Option<crate::Failure>,
    pub refusal: Option<JsonObject>,
    pub declined: Option<crate::approval::No>,
}

/// A run rebuilt from its stream.
#[derive(Clone, Debug)]
pub(crate) struct RunRecord {
    pub origin: Origin,
    pub created_at: String,
    pub inputs: JsonObject,
    /// The act the run's invoker stated, read by its steps as `$run.act`.
    pub act: Option<CallAct>,
    pub context: CallerContext,
    pub facts: Vec<Replayed>,
    /// Where the run waits now, when its last step-level event is a
    /// suspension no later step has settled.
    pub suspension: Option<Suspension>,
    /// A submission that cannot be admitted until its connection setup is verified.
    pub setup: Option<PendingRequest>,
    /// Selections made by the person while this run was waiting.
    pub connections: runx_contracts::admission::ConnectionSelections,
    /// Every answer the run's steps and calls consumed, in order.
    pub answers: Vec<Answer>,
    /// What a step or a claim's consumption left of what the person did, in
    /// the record's order: the child run a step ran, then the answers it
    /// consumed, by their place in `answers` (`RunLog::person_did`).
    pub did: Vec<Did>,
    /// The answers a resume admitted that no step, call or claim has used
    /// yet, in the order they were admitted.
    pub admitted: Vec<Answer>,
    /// Every answer a resume admitted, used or not, in the order it was
    /// admitted.
    pub answered: Vec<Answer>,
    /// The standing approvals the person last set, which replace the set the
    /// run started with.
    pub standing: Option<Vec<StandingApproval>>,
    /// How many times the run has waited for a bounded retry.
    pub retries: u32,
    pub sealed: Option<Sealed>,
}

impl RunRecord {
    /// Record the answers a step, call or claim consumed; each uses the
    /// earliest admitted answer to its request, if a resume admitted one.
    fn consume(
        &mut self,
        store: &impl Source,
        answers: &[AnswerEvent],
    ) -> Result<(), RunRecordError> {
        for answer in answers {
            if let Some(position) = self.admitted.iter().position(|admitted| {
                admitted.request_id == answer.request_id
                    && admitted.request_digest == answer.request_digest
            }) {
                self.admitted.remove(position);
            }
            self.answers.push(Answer {
                request_id: answer.request_id.clone(),
                request_digest: answer.request_digest.clone(),
                value: store.blob_json(&answer.value)?,
                by: answer.by.clone(),
                input_digest: answer.input_digest.clone(),
                gate: answer.gate.clone(),
            });
        }
        Ok(())
    }
}

/// The events and blobs of the answers a step, call or claim consumed.
fn answer_events(answers: &[Answer]) -> Result<(Vec<AnswerEvent>, Vec<Blob>), RunRecordError> {
    let values = answers
        .iter()
        .map(|answer| Blob::json(&answer.value))
        .collect::<Result<Vec<_>, _>>()?;
    let events = answers
        .iter()
        .zip(&values)
        .map(|(answer, value)| answer_event(answer, value))
        .collect();
    Ok((events, values))
}

/// One place in a run's record where what the person did can lie: the child
/// run a step ran, or an answer the run consumed, by its place in `answers`.
#[derive(Clone, Debug)]
pub(crate) enum Did {
    Child(String),
    Answer(usize),
}

/// What the person answered within run `run_id`, oldest first, each said
/// as its caller is told it (`RunLog::person_did`). A run with no record
/// answered nothing.
///
/// # Errors
///
/// Returns why a run's record couldn't be read.
#[cfg(test)]
pub(crate) fn person_did(
    store: &Arc<KernelStore>,
    run_id: &str,
) -> Result<Vec<String>, RunRecordError> {
    RunLog::open(Arc::clone(store), run_id)?.person_did()
}

/// What the person did with `answers`, oldest first, each said as a call's
/// caller is told it.
pub(crate) fn person_said(answers: &[Answer]) -> Vec<String> {
    answers
        .iter()
        .filter(|answer| matches!(answer.by, runx_contracts::Actor::Person { .. }))
        .map(|answer| glance::said(&answer.value).sentence().to_owned())
        .collect()
}

/// How `answer` is recorded, its value held in `value`.
fn answer_event(answer: &Answer, value: &Blob) -> AnswerEvent {
    AnswerEvent {
        request_id: answer.request_id.clone(),
        request_digest: answer.request_digest.clone(),
        value: value.digest().to_owned(),
        by: answer.by.clone(),
        input_digest: answer.input_digest.clone(),
        gate: answer.gate.clone(),
    }
}

#[derive(Debug, Error)]
pub enum RunRecordError {
    #[error(transparent)]
    Store(#[from] KernelStoreError),
    #[error("run {run_id} was advanced by another driver; this continuation is refused")]
    Contended { run_id: String },
    #[error("run {run_id} already exists with a different {field}")]
    IdentityMismatch { run_id: String, field: &'static str },
    #[error("run {run_id} cannot replace its original implementation: {reason}")]
    Implementation { run_id: String, reason: String },
    #[error("run {run_id} has an invalid record: {reason}")]
    Invalid { run_id: String, reason: String },
    #[error(
        "run id {run_id:?} is invalid: use letters, digits and _ - . : (at most 200 bytes), not beginning sha256:"
    )]
    InvalidId { run_id: String },
    #[error("the system random source is unavailable for a run id")]
    Entropy,
    #[error("invalid {field} filter '{value}': expected an RFC 3339 timestamp")]
    InvalidFilter { field: &'static str, value: String },
    #[error("run {run_id} is driven by another driver; this driver is refused")]
    Driven { run_id: String },
    #[error("run {run_id}'s driver lock is unavailable: {source}")]
    DriverLock {
        run_id: String,
        #[source]
        source: std::io::Error,
    },
    #[error("the cursor belongs to run {cursor_run}, not {run_id}")]
    CursorRunMismatch { run_id: String, cursor_run: String },
    #[error("the cursor is damaged or names a version its run does not hold")]
    InvalidCursor,
    #[error("run {run_id} has no record in this workspace")]
    UnknownRun { run_id: String },
    #[error("run {run_id} made no call {call}")]
    UnknownCall { run_id: String, call: String },
}

/// The writer of one run's stream.
#[derive(Clone)]
pub struct RunLog(Arc<RunLogInner>);

struct RunLogInner {
    store: Arc<KernelStore>,
    run_id: String,
    version: Mutex<u64>,
    /// All children share the root driver's inbox cursor. Publishing an
    /// answer and using it are separate commits, each subject to delivery.
    inbox: Arc<std::sync::atomic::AtomicU64>,
    /// Whether a run another writer advanced since this log last read it is
    /// contended; a log that only reads takes the run as it finds it.
    strict: bool,
    /// The act the run was started with, held once this log reads or records
    /// the run's start. A run's act never changes after it starts.
    act: OnceLock<Option<CallAct>>,
    /// What this log read of its run, so it reads again only what was
    /// committed since.
    kept: Mutex<Kept>,
}

/// The run as a log last took it, and each step's calls as it last read
/// them, each through the version it read to.
#[derive(Clone, Default)]
struct Kept {
    record: Option<(u64, RunRecord)>,
    /// Where the run stands as the record was folded through.
    stands: Stands,
    steps: BTreeMap<(String, u32), KeptCalls>,
    /// The logs of the child runs this log opened, so each is read once.
    children: BTreeMap<String, RunLog>,
    /// Unsettled claims checked for build compatibility, through one commit.
    claims: read::ClaimProjection,
}

/// A step's calls, each as its latest event settled it, the calls that
/// still wait, and its script's clock reads, by position, as its own stream
/// holds them through `through`.
#[derive(Clone, Default)]
struct KeptCalls {
    through: u64,
    /// The stream's version as this log last wrote it, which a read takes up
    /// from `through`.
    written: u64,
    calls: Vec<RecordedCall>,
    waiting: BTreeMap<u32, WaitingCallEvent>,
    clock: BTreeMap<u32, i64>,
    /// The place the step's next call event takes among its call events.
    order: u64,
    /// Each reply with the round it answered: none where the runx that
    /// recorded it kept none.
    model: ModelHistory<(u32, Option<runx_contracts::Artifact>)>,
}

/// Add another model call's usage. If either count is unknown, the total is unknown.
pub(crate) fn joined_model_usage(
    sum: Option<ModelCallUsage>,
    call: Option<ModelCallUsage>,
) -> Option<ModelCallUsage> {
    sum.zip(call).map(|(sum, call)| ModelCallUsage {
        input_tokens: sum.input_tokens.saturating_add(call.input_tokens),
        output_tokens: sum.output_tokens.saturating_add(call.output_tokens),
        cached_input_tokens: sum
            .cached_input_tokens
            .saturating_add(call.cached_input_tokens),
    })
}

/// The model calls already recorded for one attempt of a driven turn.
#[derive(Clone)]
pub struct ModelHistory<R> {
    /// The number of model requests, including replies that were cut or failed.
    pub calls: u64,
    /// Tokens reported by every call, absent once a call reports none.
    pub usage: Option<ModelCallUsage>,
    /// One entry per reply, in the order the driver acted on them.
    pub replies: Vec<R>,
    /// The rounds the turn may have, as its first call recorded them: none
    /// when nothing limited them.
    pub rounds: Option<u32>,
    /// The model its last reply came from, as its call names it: what a
    /// turn answered by that reply, replayed, states as its model.
    pub model: Option<String>,
}

impl<R> Default for ModelHistory<R> {
    fn default() -> Self {
        Self {
            calls: 0,
            usage: Some(ModelCallUsage::default()),
            replies: Vec::new(),
            rounds: None,
            model: None,
        }
    }
}

impl KeptCalls {
    /// The step's calls after `events`, its stream's next, which holds
    /// nothing but its calls and its script's clock reads.
    fn apply(
        &mut self,
        store: &impl Source,
        stream: &str,
        events: Vec<Recorded<RunEvent>>,
    ) -> Result<(), RunRecordError> {
        for recorded in events {
            match recorded.event {
                RunEvent::Call(call) => {
                    still_waits(&mut self.waiting, &call);
                    drop(settle_call(
                        &mut self.calls,
                        recorded_call(store, *call, self.order, recorded.version)?,
                    ));
                    self.order += 1;
                }
                RunEvent::Clock(read) => {
                    self.clock.insert(read.index, read.millis);
                }
                // A model call takes no call's place: the turn's calls are
                // what it ordered.
                RunEvent::ModelCall(called) => {
                    self.model.usage = joined_model_usage(self.model.usage, called.call.usage);
                    self.model.calls += 1;
                    self.model.rounds = self.model.rounds.or(called.call.rounds);
                    if called.call.outcome == runx_contracts::ModelCallOutcome::Replied {
                        self.model.model = Some(called.call.model.to_string());
                        self.model
                            .replies
                            .push((called.call.round, called.call.reply.map(|reply| *reply)));
                    }
                }
                _ => {
                    return Err(RunRecordError::Invalid {
                        run_id: stream.to_owned(),
                        reason: "a step's calls stream holds something other than its calls"
                            .to_owned(),
                    });
                }
            }
            self.through = recorded.version;
        }
        Ok(())
    }

    /// The calls by index, and the clock reads.
    fn read(&self) -> (Vec<RecordedCall>, BTreeMap<u32, i64>) {
        (self.calls.clone(), self.clock.clone())
    }
}

/// The key of the stream that holds the calls of step `step_id`'s
/// `attempt` in run `run_id`, beside the run's own stream and in its tree.
/// No run id or step id holds an `@`, so it names no run.
pub(crate) fn calls_key(run_id: &str, step_id: &str, attempt: u32) -> String {
    format!("{run_id}/{step_id}@{attempt}")
}

/// The run whose step `step_id`'s `attempt` keeps its calls on `stream`:
/// [`calls_key`] read back. None for any other stream, as a run's own is.
pub(crate) fn calls_run<'a>(stream: &'a str, step_id: &str, attempt: u32) -> Option<&'a str> {
    stream.strip_suffix(&format!("/{step_id}@{attempt}"))
}

/// Whether `stream` holds the calls of one of run `run_id`'s steps.
#[must_use]
pub fn is_calls_stream_of(stream: &str, run_id: &str) -> bool {
    // A step's calls are `<step>@<attempt>`, and a script call's calls are
    // `<step>/<index>@<attempt>`, under the call. A child run's are below its
    // own id, a step and an index further down.
    let Some((place, _attempt)) = stream
        .strip_prefix(run_id)
        .and_then(|rest| rest.strip_prefix('/'))
        .and_then(|rest| rest.split_once('@'))
    else {
        return false;
    };
    match place.split_once('/') {
        None => true,
        Some((_, index)) => !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit()),
    }
}

impl std::fmt::Debug for RunLog {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RunLog")
            .field("run_id", &self.0.run_id)
            .finish_non_exhaustive()
    }
}

impl RunLog {
    /// Sample this attempt before the binding releases its driver.
    pub(crate) fn execution_sequence(&self) -> Option<u64> {
        self.0
            .store
            .read(|read| run_progress(read, &self.0.run_id))
            .ok()
            .map(|(sequence, _)| sequence)
    }

    /// The log of `run_id`, positioned at the stream's current version.
    pub fn open(
        store: Arc<KernelStore>,
        run_id: impl Into<String>,
    ) -> Result<Self, RunRecordError> {
        Self::open_with_inbox(store, run_id.into(), Arc::default())
    }

    fn open_with_inbox(
        store: Arc<KernelStore>,
        run_id: String,
        inbox: Arc<std::sync::atomic::AtomicU64>,
    ) -> Result<Self, RunRecordError> {
        let version = store.version::<RunEvent>(&run_id)?;
        Ok(Self(Arc::new(RunLogInner {
            store,
            run_id,
            version: Mutex::new(version),
            inbox,
            strict: true,
            act: OnceLock::new(),
            kept: Mutex::default(),
        })))
    }

    /// This run's log for a pass that writes nothing of the run's own: it
    /// reads the run as it finds it, while the run's driver records. Its
    /// writes are still refused against a version it did not read.
    #[must_use]
    pub(crate) fn reading(&self) -> Self {
        // What it read is taken first, as `load` takes it before the version,
        // and each guard is released before the next is taken.
        let kept = self.kept().clone();
        let version = *self.version();
        Self(Arc::new(RunLogInner {
            store: Arc::clone(&self.0.store),
            run_id: self.0.run_id.clone(),
            version: Mutex::new(version),
            inbox: Arc::new(self.inbox_through().into()),
            strict: false,
            act: self.0.act.clone(),
            kept: Mutex::new(kept),
        }))
    }

    #[must_use]
    pub fn run_id(&self) -> &str {
        &self.0.run_id
    }

    /// The address of `request_id`, a request this run raises.
    pub(crate) fn address(&self, request_id: &str) -> String {
        request_address(&self.0.run_id, request_id)
    }

    #[must_use]
    pub(crate) fn store(&self) -> &Arc<KernelStore> {
        &self.0.store
    }

    /// How many child runs deep this run is below its root: one per step
    /// on its path, a call's index belonging to the step that made it.
    pub(crate) fn depth(&self) -> u32 {
        let depth = self
            .0
            .run_id
            .split('/')
            .skip(1)
            .filter(|segment| segment.starts_with(|first: char| first.is_ascii_alphabetic()))
            .count();
        u32::try_from(depth).unwrap_or(u32::MAX)
    }

    /// How many levels this run's own receipt sits below its root's: one
    /// for each step and call on its path, and one for each run, since each
    /// seals its receipt beneath the one that started it.
    pub(crate) fn receipt_depth(&self) -> usize {
        let runs = usize::try_from(self.depth()).unwrap_or(usize::MAX);
        self.0
            .run_id
            .split('/')
            .skip(1)
            .count()
            .saturating_add(runs)
    }

    /// Whether anything recorded under `step`, a call's step in this run,
    /// claimed work that leaves something behind, in any drive: a step of
    /// its child run, or a call its child run or its script made that did
    /// not then settle `cancelled`. A free read leaves nothing and is never
    /// claimed as such; a paid read does, its charge, so its receipt is kept.
    pub(crate) fn claimed_under(&self, step: &str) -> Result<bool, RunRecordError> {
        self.claimed_at(&format!("{}/{step}", self.0.run_id), None)
    }

    /// Whether anything in this run's tree acted before attempt `attempt`
    /// of step `step`, which waits on the person: a claim of work that
    /// leaves something behind, by [`Self::claimed_under`]'s rule, other than
    /// that attempt's own, which its gate decides; a model call, which
    /// charged; or a person's answer, whose yes may have left something, a
    /// trust among it (control.md 5c).
    pub(crate) fn acted_before(&self, step: &str, attempt: u32) -> Result<bool, RunRecordError> {
        self.claimed_at(&self.0.run_id, Some((step, attempt)))
    }

    /// [`Self::claimed_under`]'s reading of the streams under `address`, or,
    /// with `waiting`, [`Self::acted_before`]'s.
    fn claimed_at(
        &self,
        address: &str,
        waiting: Option<(&str, u32)>,
    ) -> Result<bool, RunRecordError> {
        let under = |key: &str| {
            key.strip_prefix(address).is_some_and(|rest| {
                rest.is_empty() || rest.starts_with('/') || rest.starts_with('@')
            })
        };
        // Each call under it that was claimed, and whether it has since
        // settled cancelled. Only the streams under its address are read.
        let mut calls = BTreeMap::<(String, u32), bool>::new();
        for head in self.0.store.heads_from::<RunEvent>(address)? {
            if !under(&head.key) {
                continue;
            }
            for recorded in self.0.store.read_stream::<RunEvent>(&head.key)? {
                match &recorded.event {
                    RunEvent::Suspended(suspended)
                        if matches!(suspended.hold, HoldEvent::Claimed { effect: true, .. })
                            && waiting.is_none_or(|(step, attempt)| {
                                head.key != address
                                    || suspended.step_id != step
                                    || suspended.attempt != attempt
                            }) =>
                    {
                        return Ok(true);
                    }
                    RunEvent::ModelCall(_) | RunEvent::Answered(_) if waiting.is_some() => {
                        return Ok(true);
                    }
                    RunEvent::Call(call) => {
                        let key = (head.key.clone(), call.index);
                        match call.outcome {
                            CallOutcomeEvent::Claimed { effect: true, .. } => {
                                calls.insert(key, false);
                            }
                            CallOutcomeEvent::Cancelled => {
                                if let Some(cancelled) = calls.get_mut(&key) {
                                    *cancelled = true;
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(calls.values().any(|cancelled| !cancelled))
    }

    /// The id of the child run a nested skill step runs as.
    pub(crate) fn child_id(&self, step_id: &str) -> String {
        format!("{}/{step_id}", self.0.run_id)
    }

    /// Whether a child has acquired a durable run record.
    pub(crate) fn child_started(&self, step_id: &str) -> Result<bool, RunRecordError> {
        Ok(self.0.store.version::<RunEvent>(&self.child_id(step_id))? > 0)
    }

    /// What the person answered within this run and the runs below it,
    /// oldest first, each said as its caller is told it: what its steps and
    /// claims consumed of theirs, and what the runs its steps started did
    /// before the step settled, at any depth, each once. Each run is read
    /// through its log, so a driver that read it reads only what is newer.
    ///
    /// # Errors
    ///
    /// Returns why a run's record couldn't be read.
    pub(crate) fn person_did(&self) -> Result<Vec<String>, RunRecordError> {
        let mut said = Vec::new();
        self.person_did_into(&mut BTreeSet::new(), &mut said)?;
        Ok(said)
    }

    fn person_did_into(
        &self,
        seen: &mut BTreeSet<(String, String)>,
        said: &mut Vec<String>,
    ) -> Result<(), RunRecordError> {
        if *self.version() == 0 {
            return Ok(());
        }
        enum Place {
            Child(String),
            Said(String, String, String),
        }
        let places = self
            .with_record(|record| {
                record
                    .did
                    .iter()
                    .filter_map(|did| match did {
                        Did::Child(step_id) => Some(Place::Child(step_id.clone())),
                        Did::Answer(index) => record.answers.get(*index).and_then(|answer| {
                            matches!(answer.by, runx_contracts::Actor::Person { .. }).then(|| {
                                Place::Said(
                                    answer.request_id.clone(),
                                    answer.request_digest.clone(),
                                    glance::said(&answer.value).sentence().to_owned(),
                                )
                            })
                        }),
                    })
                    .collect::<Vec<_>>()
            })?
            .unwrap_or_default();
        for place in places {
            match place {
                Place::Child(step_id) => {
                    // Each child is read once, however many events name its step.
                    if seen.insert((self.child_id(&step_id), String::new())) {
                        self.child(&step_id)?.person_did_into(seen, said)?;
                    }
                }
                Place::Said(request_id, digest, sentence) => {
                    if seen.insert((request_id, digest)) {
                        said.push(sentence);
                    }
                }
            }
        }
        Ok(())
    }

    /// The log of the child run that a nested skill step runs as: the one
    /// this log opened before, so what it read of the child it reads again
    /// only from there.
    pub(crate) fn child(&self, step_id: &str) -> Result<Self, RunRecordError> {
        let child_id = self.child_id(step_id);
        if let Some(child) = self.kept().children.get(&child_id) {
            return Ok(child.clone());
        }
        let child = Self::open_with_inbox(
            Arc::clone(&self.0.store),
            child_id.clone(),
            Arc::clone(&self.0.inbox),
        )?;
        Ok(self
            .kept()
            .children
            .entry(child_id)
            .or_insert(child)
            .clone())
    }

    /// The log of `run_id`, this run or one below it, from this log's child
    /// logs, so what a driver read of that run it reads again only from
    /// where it read it to.
    pub(crate) fn log_of(&self, run_id: &str) -> Result<Self, RunRecordError> {
        if run_id == self.0.run_id {
            return Ok(self.clone());
        }
        let below = run_id
            .strip_prefix(self.0.run_id.as_str())
            .and_then(|rest| rest.strip_prefix('/'))
            .ok_or_else(|| RunRecordError::Invalid {
                run_id: self.0.run_id.clone(),
                reason: format!("{run_id} is no run below it"),
            })?;
        let holding = self
            .kept()
            .children
            .iter()
            .find(|(child, _)| {
                run_id == child.as_str()
                    || run_id
                        .strip_prefix(child.as_str())
                        .is_some_and(|rest| rest.starts_with('/'))
            })
            .map(|(_, log)| log.clone());
        match holding {
            Some(child) => child.log_of(run_id),
            None => self.child(below),
        }
    }

    /// A host with an empty resume can take over an interrupted root
    /// between steps. Answers and turn attachments still require a wait.
    pub(crate) fn continuation_start(
        &self,
        recover: bool,
    ) -> Result<Option<(Box<Started>, bool)>, RunRecordError> {
        let Some(record) = self.load()? else {
            return Ok(None);
        };
        let sealed = record.sealed.is_some();
        if !sealed && !recover && record.suspension.is_none() && record.setup.is_none() {
            return Ok(None);
        }
        let Origin::Run(started) = record.origin else {
            return Ok(None);
        };
        Ok(Some((started, sealed)))
    }

    /// Read the original identity and its seal from one snapshot.
    pub(crate) fn start_and_seal(&self) -> Result<(Option<Box<Started>>, bool), RunRecordError> {
        let Some(record) = self.load()? else {
            return Ok((None, false));
        };
        match record.origin {
            Origin::Run(started) => Ok((Some(started), record.sealed.is_some())),
            _ => Ok((None, false)),
        }
    }

    /// Where the run's tree stands: its last commit, at any depth. A write
    /// made while it stands there is made on what was read.
    pub(crate) fn standing(&self) -> Result<u64, RunRecordError> {
        Ok(self
            .0
            .store
            .tree_sequence::<RunEvent>(crate::kernel::store::tree_of(&self.0.run_id))?)
    }

    /// Everything the run waits on, at any depth, each request once: its
    /// hold, the calls of its held step that still wait, and what each child
    /// run they wait on waits on, from what this log and its child logs read,
    /// so a driver reads each stream of its run once.
    pub(crate) fn waiting(&self) -> Result<Vec<PendingRequest>, RunRecordError> {
        waiting_in(self, &self.0.run_id)
    }

    /// When the run was admitted, as the event that opened its stream records
    /// it; none before the run is recorded. What a run's steps derive from
    /// its admission is dated by it, so a step driven again asks the same.
    pub(crate) fn admitted_at(&self) -> Result<Option<String>, RunRecordError> {
        // A log that took its run holds it already.
        if let Some((_, record)) = &self.kept().record {
            return Ok(Some(record.created_at.clone()));
        }
        Ok(self
            .0
            .store
            .first::<RunEvent>(&self.0.run_id)?
            .and_then(|first| match first.event {
                RunEvent::Started(started) => Some(started.created_at),
                RunEvent::ChildStarted(started) => Some(started.created_at),
                RunEvent::EvaluationStarted(started) => Some(started.created_at),
                _ => None,
            }))
    }

    /// Rebuild the run from its stream; `None` when it has not started. A
    /// log that took its run once reads only what was committed since.
    pub(crate) fn load(&self) -> Result<Option<RunRecord>, RunRecordError> {
        self.with_record(RunRecord::clone)
    }

    /// Read fields from the current projection without copying its history.
    /// The accessor runs under the log's projection lock.
    pub(crate) fn with_record<T>(
        &self,
        read: impl FnOnce(&RunRecord) -> T,
    ) -> Result<Option<T>, RunRecordError> {
        let mut kept = self.kept();
        let Kept { record, stands, .. } = &mut *kept;
        if let Some((through, record)) = record.as_mut() {
            let newer = self
                .0
                .store
                .read_all_after::<RunEvent>(&self.0.run_id, *through)?;
            let mut held = self.version();
            for recorded in newer {
                if let Some(now) = Stands::of(&recorded) {
                    *stands = now;
                }
                record.apply(
                    &self.0.store,
                    &self.0.run_id,
                    recorded.event,
                    recorded.version,
                )?;
                *through = recorded.version;
            }
            *held = *through;
            return Ok(Some(read(record)));
        }
        crate::work_counts::count(crate::work_counts::Work::RunMaterialization);
        let events = self.0.store.read_stream::<RunEvent>(&self.0.run_id)?;
        let version = events.last().map_or(0, |event| event.version);
        *self.version() = version;
        let now = events.iter().rev().find_map(Stands::of).unwrap_or_default();
        let Some(record) = replay(&self.0.store, &self.0.run_id, events)? else {
            return Ok(None);
        };
        self.keep_act(record.act.as_ref());
        let result = read(&record);
        kept.record = Some((version, record));
        kept.stands = now;
        Ok(Some(result))
    }

    /// The act the run was started with, as its steps read it: held from
    /// the run's start, or read once from the event that opened its stream.
    pub(crate) fn act(&self) -> Result<Option<CallAct>, RunRecordError> {
        if let Some(act) = self.0.act.get() {
            return Ok(act.clone());
        }
        let act = self
            .0
            .store
            .first::<RunEvent>(&self.0.run_id)?
            .and_then(|first| match first.event {
                RunEvent::Started(started) => started.act,
                RunEvent::ChildStarted(started) => started.act,
                _ => None,
            });
        self.keep_act(act.as_ref());
        Ok(act)
    }

    fn keep_act(&self, act: Option<&CallAct>) {
        let _first_kept = self.0.act.set(act.cloned());
    }

    fn kept(&self) -> std::sync::MutexGuard<'_, Kept> {
        self.0
            .kept
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The calls of one turn, in order, as this driver last saw the run. A
    /// run another driver has advanced since is contended.
    pub(crate) fn calls(
        &self,
        step_id: &str,
        attempt: u32,
    ) -> Result<Vec<RecordedCall>, RunRecordError> {
        Ok(self.step_calls(step_id, attempt)?.0)
    }

    /// A step's calls, in order, and the clock reads its script recorded, by
    /// position, as this driver last saw the run. A run another driver has
    /// advanced since is contended.
    pub(crate) fn step_calls(
        &self,
        step_id: &str,
        attempt: u32,
    ) -> Result<(Vec<RecordedCall>, BTreeMap<u32, i64>), RunRecordError> {
        let (mut calls, clock) = self.script_step_calls(step_id, attempt)?;
        for call in &mut calls {
            if call.inline_bound.is_some()
                && let CallOutcome::Completed(run) = &mut call.outcome
            {
                read_held(&self.0.store, run, &call.outputs)?;
            }
        }
        Ok((calls, clock))
    }

    /// The script consumes recorded references directly. Read their data only
    /// when the script explicitly asks for it through the artifact boundary.
    pub(crate) fn script_step_calls(
        &self,
        step_id: &str,
        attempt: u32,
    ) -> Result<(Vec<RecordedCall>, BTreeMap<u32, i64>), RunRecordError> {
        self.with_step_calls(step_id, attempt, KeptCalls::read)
    }

    /// Select from the existing call cache without copying its payloads.
    /// The selector runs under the cache lock and only reads its input.
    pub(crate) fn inspect_calls<T>(
        &self,
        step_id: &str,
        attempt: u32,
        select: impl FnOnce(&[RecordedCall]) -> T,
    ) -> Result<T, RunRecordError> {
        self.with_step_calls(step_id, attempt, |kept| select(&kept.calls))
    }

    fn with_step_calls<T>(
        &self,
        step_id: &str,
        attempt: u32,
        select: impl FnOnce(&KeptCalls) -> T,
    ) -> Result<T, RunRecordError> {
        if self.0.strict {
            let contended = || RunRecordError::Contended {
                run_id: self.0.run_id.clone(),
            };
            if self.0.store.version::<RunEvent>(&self.0.run_id)? != *self.version() {
                return Err(contended());
            }
            // Calls another writer made since this log read the step's.
            let known = self
                .kept()
                .steps
                .get(&(step_id.to_owned(), attempt))
                .map(|calls| calls.through.max(calls.written));
            if let Some(known) = known
                && self
                    .0
                    .store
                    .version::<RunEvent>(&calls_key(&self.0.run_id, step_id, attempt))?
                    != known
            {
                return Err(contended());
            }
        }
        self.kept_calls(step_id, attempt, select)
    }

    /// The calls of `step_id`'s `attempt` as its own stream holds them, given
    /// to `read`: read whole the first time this log reads them, and then only
    /// from where it read them to, so a step's calls are read once and the
    /// run's own stream holds none of them.
    fn kept_calls<R>(
        &self,
        step_id: &str,
        attempt: u32,
        read: impl FnOnce(&KeptCalls) -> R,
    ) -> Result<R, RunRecordError> {
        let key = calls_key(&self.0.run_id, step_id, attempt);
        let mut kept = self.kept();
        let calls = kept.steps.entry((step_id.to_owned(), attempt)).or_default();
        let newer = self
            .0
            .store
            .read_all_after::<RunEvent>(&key, calls.through)?;
        calls.apply(&self.0.store, &key, newer)?;
        Ok(read(calls))
    }

    /// Record what a script's `ctx.now()` read at position `index` of its
    /// step: `millis` since the epoch.
    /// A call runx's own driver made to its model, on the step's calls
    /// stream in order with its calls, before the driver acts on it.
    /// `spent` settles what the call held against the run's money limit, in
    /// the same commit.
    pub(crate) fn record_model_call(
        &self,
        step_id: &str,
        attempt: u32,
        call: &runx_contracts::ModelCall,
        spent: Option<Append>,
    ) -> Result<(), RunRecordError> {
        self.append_call(
            (step_id, attempt),
            (
                RunEvent::ModelCall(Box::new(ModelCallEvent {
                    step_id: step_id.to_owned(),
                    attempt,
                    call: call.clone(),
                })),
                Vec::new(),
                Vec::new(),
            ),
            None,
            spent.into_iter().collect(),
            Durability::Ordered,
        )
    }

    /// How many calls runx's driver has made to its model in the turn
    /// `step_id`'s `attempt` holds, as the step's calls stream records them.
    pub(crate) fn model_calls(&self, step_id: &str, attempt: u32) -> Result<u64, RunRecordError> {
        self.kept_calls(step_id, attempt, |calls| calls.model.calls)
    }

    /// Count every attempt sent to the model, and keep the replies the
    /// driver acted on, in order. A reply recorded by a runx that kept none
    /// can't be gone on from without asking its model that round again, and
    /// an act it chose could then be made twice, so the turn is refused,
    /// saying which round and what the person can do.
    pub(crate) fn model_history(
        &self,
        step_id: &str,
        attempt: u32,
    ) -> Result<ModelHistory<runx_contracts::Artifact>, RunRecordError> {
        let ModelHistory {
            calls,
            usage,
            replies,
            rounds,
            model,
        } = self.kept_calls(step_id, attempt, |calls| calls.model.clone())?;
        let replies = replies
            .into_iter()
            .map(|(round, reply)| {
                reply.ok_or_else(|| RunRecordError::Invalid {
                    run_id: self.0.run_id.clone(),
                    reason: format!(
                        "round {round} of its turn was recorded by a runx that kept no reply from its model, so the turn can't go on without asking its model that round again: close the run, and start it again"
                    ),
                })
            })
            .collect::<Result<_, _>>()?;
        Ok(ModelHistory {
            calls,
            usage,
            replies,
            rounds,
            model,
        })
    }

    /// Reserve what a call to the model can cost against the run's money
    /// limit, durably, before it's sent.
    pub(crate) fn reserve_spend(&self, reservation: Append) -> Result<(), RunRecordError> {
        match self
            .0
            .store
            .append_as(vec![reservation], Durability::Durable)
        {
            Ok(_) => Ok(()),
            Err(KernelStoreError::Conflict { .. }) => Err(RunRecordError::Contended {
                run_id: self.0.run_id.clone(),
            }),
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) fn record_clock(
        &self,
        step_id: &str,
        attempt: u32,
        index: u32,
        millis: i64,
    ) -> Result<(), RunRecordError> {
        self.append_call(
            (step_id, attempt),
            (
                RunEvent::Clock(Box::new(ClockEvent {
                    step_id: step_id.to_owned(),
                    attempt,
                    index,
                    millis,
                })),
                Vec::new(),
                Vec::new(),
            ),
            None,
            Vec::new(),
            Durability::Ordered,
        )
    }

    /// Start a top-level run. The stream must not exist yet: a run that does
    /// is continued from its record, never started again.
    #[cfg(test)]
    pub(crate) fn begin(&self, started: StartRequest<'_>) -> Result<(), RunRecordError> {
        self.begin_with(started, None)
    }

    /// Start the run, with a host's appends in the same commit when it brings
    /// them (the loop contract's E1): every append or none, durably, so the
    /// host's claim and the run it starts are one.
    #[cfg(test)]
    pub(crate) fn begin_with(
        &self,
        started: StartRequest<'_>,
        host: Option<crate::kernel::host_streams::HostEvents>,
    ) -> Result<(), RunRecordError> {
        self.begin_submission(started, host, None, &Default::default())
    }

    pub(crate) fn begin_submission(
        &self,
        started: StartRequest<'_>,
        host: Option<crate::kernel::host_streams::HostEvents>,
        setup: Option<&JsonValue>,
        connections: &runx_contracts::admission::ConnectionSelections,
    ) -> Result<(), RunRecordError> {
        let setup = setup.map(setup_blob).transpose()?;
        let inputs = Blob::json(started.inputs)?;
        // Any of it the run holds is kept, so a continuation holds the same:
        // the person's rules and its goal too, though its host gave none.
        let context = (started.context != &CallerContext::default())
            .then(|| Blob::json(started.context))
            .transpose()?;
        let event = Started {
            skill: started.skill.to_owned(),
            skill_path: started.skill_path.to_owned(),
            execution_workspace: started.execution_workspace,
            method: started.method.to_owned(),
            description: started.description.map(str::to_owned),
            package_digest: started.package_digest.to_owned(),
            closure_digest: started.closure_digest.to_owned(),
            bundled: started.bundled.map(str::to_owned),
            inputs: inputs.digest().to_owned(),
            input_paths: started.input_paths.clone(),
            context: context.as_ref().map(|blob| blob.digest().to_owned()),
            run_authority: started.run_authority.cloned(),
            act: started.act.cloned(),
            driver: started.driver,
            model: started.model.clone(),
            prepared: started.prepared.cloned(),
            purchase: started.purchase.map(str::to_owned),
            implementation: started.implementation.clone(),
            stream_scope: None,
            ran_on: started.ran_on,
            created_at: started.created_at.to_owned(),
            setup: setup.as_ref().map(|blob| SetupRequest {
                request: blob.digest().to_owned(),
            }),
            connections: connections.clone(),
        };
        let durable = setup.is_some() || host.is_some();
        let mut blobs = vec![inputs];
        blobs.extend(context);
        blobs.extend(setup);
        let event = RunEvent::Started(Box::new(event));
        if durable {
            self.commit(
                Expected::Absent,
                event,
                blobs,
                host.map(crate::kernel::host_streams::HostEvents::into_appends)
                    .transpose()?
                    .unwrap_or_default(),
                Durability::Durable,
                Vec::new(),
            )?;
        } else {
            self.append_first(event, blobs)?;
        }
        self.keep_act(started.act);
        Ok(())
    }

    pub(crate) fn update_setup(
        &self,
        request: &JsonValue,
        prior: &PendingRequest,
    ) -> Result<(), RunRecordError> {
        let blob = setup_blob(request)?;
        if blob.digest() == prior.digest {
            return Ok(());
        }
        self.append(
            RunEvent::SetupChanged(SetupRequest {
                request: blob.digest().to_owned(),
            }),
            vec![blob],
            Durability::Durable,
        )
    }

    pub(crate) fn complete_setup(
        &self,
        authority: Option<RunAuthority>,
        implementation: runx_contracts::RunImplementation,
    ) -> Result<(), RunRecordError> {
        self.append(
            RunEvent::SetupCompleted(Box::new(SetupCompleted {
                authority,
                implementation,
                admitted_at: crate::time::now_iso8601(),
            })),
            Vec::new(),
            Durability::Durable,
        )
    }

    /// Bind a verified connection to the exact use addresses in a live
    /// request. As an answer's delivery is, it's decided on what the run
    /// holds and committed only while the run's tree stands where it was
    /// read: anything committed to it between, at any depth, refuses the
    /// binding, and it's decided again from what the run holds now. So a
    /// concurrent choice of another account refuses this one.
    pub fn bind_setup(
        &self,
        expected: &str,
        uses: &[runx_contracts::schema::NonEmptyString],
        selection: &runx_contracts::admission::ConnectionSelection,
    ) -> Result<(), RunRecordError> {
        loop {
            let Some(binding) = self.setup_binding(expected, uses, selection)? else {
                return Ok(());
            };
            match self.commit_binding(binding) {
                Err(RunRecordError::Contended { .. }) => {}
                done => return done,
            }
        }
    }

    /// What binding `selection` to `uses` commits, decided on what the run
    /// holds where it stands: the request still waits, and no use has
    /// another account pinned. None when the uses are bound to it already.
    fn setup_binding(
        &self,
        expected: &str,
        uses: &[runx_contracts::schema::NonEmptyString],
        selection: &runx_contracts::admission::ConnectionSelection,
    ) -> Result<Option<SetupBinding>, RunRecordError> {
        let invalid = |reason: &str| RunRecordError::Invalid {
            run_id: self.run_id().to_owned(),
            reason: reason.to_owned(),
        };
        let standing = self.standing()?;
        let record = self
            .load()?
            .ok_or_else(|| invalid("the run was not found"))?;
        let waiting = self.waiting()?;
        let needed = waiting.into_iter().find_map(|waited| {
            if waited.digest != expected {
                return None;
            }
            match waited.value.deserialize_into::<ResolutionRequest>().ok()? {
                ResolutionRequest::Setup { requirements, .. } => requirements
                    .into_iter()
                    .any(|requirement| {
                        requirement
                            .connector()
                            .is_some_and(|setup| setup.uses == uses)
                    })
                    .then_some(()),
                _ => None,
            }
        });
        if record.sealed.is_some() || uses.is_empty() || needed.is_none() {
            return Err(invalid(
                "the selected use is no longer waiting for this setup",
            ));
        }
        let prior = match &record.origin {
            Origin::Run(started) => started.run_authority.as_ref(),
            _ => None,
        };
        for address in uses {
            let pinned = record
                .connections
                .get(address)
                .or_else(|| prior.and_then(|authority| authority.connections.get(address)));
            if pinned.is_some_and(|pinned| !pinned.same_account(selection)) {
                return Err(invalid(
                    "repair must keep the account already selected for this use",
                ));
            }
        }
        if uses
            .iter()
            .all(|address| record.connections.get(address) == Some(selection))
        {
            return Ok(None);
        }
        Ok(Some(SetupBinding {
            standing,
            event: RunEvent::SetupBound(
                uses.iter()
                    .map(|address| (address.clone(), selection.clone()))
                    .collect(),
            ),
        }))
    }

    /// Commit a binding only while the run's tree stands where it was
    /// decided.
    fn commit_binding(&self, binding: SetupBinding) -> Result<(), RunRecordError> {
        let mut version = self.version();
        let append = Append::kernel(
            self.0.run_id.clone(),
            Expected::Version(*version),
            &binding.event,
        )?;
        match self.0.store.append_while::<RunEvent>(
            crate::kernel::store::tree_of(&self.0.run_id),
            binding.standing,
            vec![append],
        ) {
            Ok(versions) => {
                *version = versions.first().copied().unwrap_or(*version + 1);
                Ok(())
            }
            Err(KernelStoreError::Moved { .. } | KernelStoreError::Conflict { .. }) => {
                Err(RunRecordError::Contended {
                    run_id: self.0.run_id.clone(),
                })
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Start a test evaluation: the run a fixture replays against its
    /// target. It is recorded like any run, and never resumed or listed.
    pub fn evaluation(
        store: Arc<KernelStore>,
        run_id: impl Into<String>,
        fixture: &str,
        target: &str,
        method: &str,
        created_at: &str,
    ) -> Result<Self, RunRecordError> {
        let log = Self::open(store, run_id)?;
        log.append_first(
            RunEvent::EvaluationStarted(Box::new(EvaluationStarted {
                fixture: fixture.to_owned(),
                target: target.to_owned(),
                method: method.to_owned(),
                created_at: created_at.to_owned(),
            })),
            Vec::new(),
        )?;
        log.keep_act(None);
        Ok(log)
    }

    /// Start the child with an absent-stream check, or refresh an existing
    /// child so a concurrent seal during admission is observed.
    pub(crate) fn start_child(
        &self,
        started: ChildStart<'_>,
    ) -> Result<Option<RunRecord>, RunRecordError> {
        let ChildStart {
            existing,
            parent,
            step_id,
            skill,
            method,
            inputs,
            input_paths,
            act,
            implementation,
            must_match,
            reach,
            driver,
            model,
            created_at,
        } = started;
        let inputs = Blob::json(inputs)?;
        // A fresh child's append checks that the stream is still absent.
        if existing && let Some(existing) = self.load()? {
            let Origin::Child(recorded) = &existing.origin else {
                return Err(self.mismatch("origin"));
            };
            if recorded.parent != parent
                || recorded.step_id != step_id
                || recorded.skill != skill
                || recorded.method != method
            {
                return Err(self.mismatch("parent step"));
            }
            if recorded.inputs != inputs.digest() {
                return Err(self.mismatch("inputs"));
            }
            if recorded.act.as_ref() != act {
                return Err(self.mismatch("act"));
            }
            if let Some(reason) = must_match
                .then(|| crate::implementation::refusal(&recorded.implementation, implementation))
                .flatten()
                && self.in_flight()?
            {
                return Err(RunRecordError::Implementation {
                    run_id: self.0.run_id.clone(),
                    reason,
                });
            }
            return Ok(Some(existing));
        }
        let event = ChildStarted {
            parent: parent.to_owned(),
            step_id: step_id.to_owned(),
            skill: skill.to_owned(),
            method: method.to_owned(),
            inputs: inputs.digest().to_owned(),
            input_paths: input_paths.clone(),
            act: act.cloned(),
            implementation: implementation.clone(),
            reach,
            driver,
            model,
            created_at: created_at.to_owned(),
        };
        self.append_first(RunEvent::ChildStarted(Box::new(event)), vec![inputs])?;
        self.keep_act(act);
        Ok(None)
    }

    pub(crate) fn record_step(
        &self,
        step: &StepRun,
        answers: &[Answer],
    ) -> Result<(), RunRecordError> {
        let record = Blob::json(&RecordedStep {
            skill: step.skill.clone(),
            method: step.method.clone(),
            contract: step.contract.clone(),
            artifact_outputs: step.artifact_outputs.clone(),
            outcome: step.outcome.clone(),
            admission_witness: step.admission_witness.clone(),
            labels: step.labels,
            input_digest: step.input_digest.clone(),
            operation_read_identity: step.operation_read_identity.clone(),
            usage: step.usage.clone(),
            declined: step.declined.as_ref().map(NoEvent::of),
        })?;
        let receipt = Blob::json(&step.receipt)?;
        let nested = step
            .nested_receipts
            .iter()
            .map(Blob::json)
            .collect::<Result<Vec<_>, _>>()?;
        let values = answers
            .iter()
            .map(|answer| Blob::json(&answer.value))
            .collect::<Result<Vec<_>, _>>()?;
        let event = StepEvent {
            step_id: step.step_id.clone(),
            attempt: step.attempt,
            record: record.digest().to_owned(),
            receipt: receipt.digest().to_owned(),
            nested: nested
                .iter()
                .map(|blob| blob.digest().to_owned())
                .chain(step.recorded_nested.iter().cloned())
                .collect(),
            answers: answers
                .iter()
                .zip(&values)
                .map(|(answer, value)| answer_event(answer, value))
                .collect(),
        };
        let receipts = self.indexed(&step.receipt, &receipt, &step.nested_receipts, &nested);
        let mut blobs = vec![record, receipt];
        blobs.extend(nested);
        blobs.extend(values);
        self.append_settling(
            RunEvent::Step(Box::new(event)),
            blobs,
            step.settlement.as_ref(),
            Durability::Ordered,
            receipts,
        )
    }

    pub(crate) fn record_skipped(&self, step_ids: Vec<String>) -> Result<(), RunRecordError> {
        if step_ids.is_empty() {
            return Ok(());
        }
        self.append(
            RunEvent::Skipped(Skipped { step_ids }),
            Vec::new(),
            Durability::Ordered,
        )
    }

    /// The step waits on its own host request, which takes changes when
    /// `changes` says so.
    pub(crate) fn record_request(
        &self,
        step_id: &str,
        attempt: u32,
        request: &ResolutionRequest,
        changes: bool,
    ) -> Result<(), RunRecordError> {
        let (request_id, blob, digest) = request_blob(request)?;
        let waiting = self
            .waiting_calls(step_id, attempt)?
            .into_values()
            .collect();
        self.append(
            RunEvent::Suspended(Box::new(SuspendedEvent {
                step_id: step_id.to_owned(),
                attempt,
                hold: HoldEvent::Request {
                    request_id,
                    request: blob.digest().to_owned(),
                    digest,
                    waiting,
                    changes,
                },
                answers: Vec::new(),
            })),
            vec![blob],
            self.answering(),
        )
    }

    /// The step waits on the request its child run holds.
    pub(crate) fn record_child_hold(
        &self,
        step_id: &str,
        attempt: u32,
        child: &str,
    ) -> Result<(), RunRecordError> {
        self.append(
            RunEvent::Suspended(Box::new(SuspendedEvent {
                step_id: step_id.to_owned(),
                attempt,
                hold: HoldEvent::Child {
                    run_id: child.to_owned(),
                },
                answers: Vec::new(),
            })),
            Vec::new(),
            self.answering(),
        )
    }

    /// The step reaches the world: claim it before it runs, under the version
    /// this driver last read, so a second driver is refused before anything
    /// runs and a step that never settles waits on `retry`. A claim that
    /// runs a claimed step again records the acknowledgement it consumed.
    /// The claim is durable before the step reaches the world, but where
    /// the effect ledger's attempt follows it, durable itself, which syncs
    /// the claim with it: `durability` says which.
    pub(crate) fn record_claim(
        &self,
        step_id: &str,
        attempt: u32,
        retry: &ResolutionRequest,
        answers: &[Answer],
        durability: Durability,
        (leaves, links): (Leaves, bool),
    ) -> Result<ClaimId, RunRecordError> {
        let (request_id, blob, digest) = request_blob(retry)?;
        let (answers, values) = answer_events(answers)?;
        // A step claimed again where its run stands claimed retries that
        // claim, and carries what its links name, committed with it.
        let predecessor = self
            .load()?
            .and_then(|record| record.suspension)
            .filter(|held| held.step_id == step_id && matches!(held.hold, Hold::Claimed(_)))
            .map(|held| ClaimId {
                stream: self.0.run_id.clone(),
                version: held.version,
                links: held.links,
            });
        let at = *self.version();
        if at == 0 {
            return Err(RunRecordError::Invalid {
                run_id: self.0.run_id.clone(),
                reason: "the run was not started".to_owned(),
            });
        }
        let claim = ClaimId {
            stream: self.0.run_id.clone(),
            version: at + 1,
            links,
        };
        let inherited = match &predecessor {
            Some(predecessor) => {
                crate::kernel::claim_link::inherited(&self.0.store, predecessor, &claim).map_err(
                    |error| RunRecordError::Invalid {
                        run_id: self.0.run_id.clone(),
                        reason: format!("carrying a retried claim's links: {error}"),
                    },
                )?
            }
            None => Vec::new(),
        };
        let committed = self.commit(
            Expected::Version(at),
            RunEvent::Suspended(Box::new(SuspendedEvent {
                step_id: step_id.to_owned(),
                attempt,
                hold: HoldEvent::Claimed {
                    request_id,
                    request: blob.digest().to_owned(),
                    digest,
                    effect: leaves.effect(),
                    own_state: leaves.own_state(),
                    links,
                },
                answers,
            })),
            std::iter::once(blob).chain(values).collect(),
            inherited,
            durability,
            Vec::new(),
        )?;
        debug_assert_eq!(committed, claim.version);
        Ok(ClaimId {
            stream: claim.stream,
            version: committed,
            links,
        })
    }

    /// The step has not started; it waits for a bounded retry, due
    /// `retry_after_seconds` after `now`.
    pub(crate) fn record_retry(
        &self,
        step_id: &str,
        request: &ResolutionRequest,
        now: std::time::SystemTime,
    ) -> Result<(), RunRecordError> {
        let (request_id, blob, digest) = request_blob(request)?;
        let delay = match request {
            ResolutionRequest::Retry {
                retry_after_seconds,
                ..
            } => *retry_after_seconds,
            _ => 0,
        };
        let due = now
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            .saturating_add(delay);
        self.append(
            RunEvent::Suspended(Box::new(SuspendedEvent {
                step_id: step_id.to_owned(),
                attempt: 0,
                hold: HoldEvent::Retry {
                    request_id,
                    request: blob.digest().to_owned(),
                    digest,
                    due_at: Some(crate::time::iso8601_from_unix_seconds(
                        i64::try_from(due).unwrap_or(i64::MAX),
                    )),
                },
                answers: Vec::new(),
            })),
            vec![blob],
            self.answering(),
        )
    }

    #[cfg(test)]
    pub(crate) fn record_answer(&self, answer: &Answer) -> Result<(), RunRecordError> {
        self.admit(
            self.store().version::<inbox::InboxEvent>(self.run_id())?,
            None,
            std::slice::from_ref(answer),
        )
    }

    /// Publish the person's decisions, including every grant covered by
    /// their new standing set, in one transaction. An intervening delivery
    /// invalidates the selection before any decision becomes effective.
    pub(crate) fn admit(
        &self,
        through: u64,
        standing: Option<(&[StandingApproval], &runx_contracts::Actor)>,
        answers: &[Answer],
    ) -> Result<(), RunRecordError> {
        if standing.is_none() && answers.is_empty() {
            return Ok(());
        }
        let mut logs = BTreeMap::new();
        let mut batch = Vec::new();
        let mut add = |log: Self,
                       event: RunEvent,
                       blobs: Vec<Blob>|
         -> Result<(), RunRecordError> {
            let key = log.run_id().to_owned();
            let (_, version) = logs.entry(key.clone()).or_insert_with(|| {
                let version = *log.version();
                (log, version)
            });
            if *version == 0 {
                return Err(RunRecordError::UnknownRun { run_id: key });
            }
            batch.push(Append::kernel(key, Expected::Version(*version), &event)?.with_blobs(blobs));
            *version += 1;
            Ok(())
        };
        if let Some((approvals, by)) = standing {
            add(
                self.clone(),
                RunEvent::Standing(Box::new(StandingEvent {
                    approvals: approvals.to_vec(),
                    by: by.clone(),
                })),
                Vec::new(),
            )?;
        }
        for answer in answers {
            let log = self.log_of(&run_of_address(self.run_id(), &answer.request_id))?;
            let value = Blob::json(&answer.value)?;
            add(
                log,
                RunEvent::Answered(Box::new(AnsweredEvent {
                    request_id: answer.request_id.clone(),
                    request_digest: answer.request_digest.clone(),
                    value: value.digest().to_owned(),
                    by: answer.by.clone(),
                })),
                vec![value],
            )?;
        }
        match self.store().append_series_while::<inbox::InboxEvent>(
            self.run_id(),
            through,
            batch,
            Durability::Durable,
        ) {
            Ok(_) => {
                for (log, version) in logs.into_values() {
                    *log.version() = version;
                }
                Ok(())
            }
            Err(KernelStoreError::Conflict { .. }) => Err(RunRecordError::Contended {
                run_id: self.run_id().to_owned(),
            }),
            Err(error) => Err(error.into()),
        }
    }

    /// Every answer this run's tree has taken: each a resume admitted, used
    /// or not, and each a step, call or claim consumed.
    pub(crate) fn applied(&self) -> Result<Vec<Answer>, RunRecordError> {
        let mut keys = self
            .0
            .store
            .tree_keys_with::<RunEvent>(&self.0.run_id, ANSWERED)?;
        keys.extend(
            self.0
                .store
                .tree_keys_with::<RunEvent>(&self.0.run_id, CONSUMED)?,
        );
        keys.sort();
        keys.dedup();
        let mut applied = Vec::new();
        for key in keys {
            if let Some(record) = self.log_of(&key)?.load()? {
                applied.extend(record.answered);
                applied.extend(record.answers);
            }
        }
        Ok(applied)
    }

    /// Every answer a resume admitted in this run's tree that no step, call
    /// or claim has used yet.
    pub(crate) fn admitted(&self) -> Result<Vec<Answer>, RunRecordError> {
        let mut admitted = Vec::new();
        for key in self
            .0
            .store
            .tree_keys_with::<RunEvent>(&self.0.run_id, ANSWERED)?
        {
            if let Some(record) = self.log_of(&key)?.load()? {
                admitted.extend(record.admitted);
            }
        }
        Ok(admitted)
    }

    /// A call an agent made during its turn, with the answers it consumed.
    /// Record `call`, returning the version it was committed at on its
    /// step's calls stream: with them, a claimed call's claim id.
    pub(crate) fn record_call(&self, call: &CallRecord<'_>) -> Result<u64, RunRecordError> {
        let input = Blob::json(call.input)?;
        let turn = call.turn.map(|turn| Blob::json(&turn.value)).transpose()?;
        let turn_event = call
            .turn
            .zip(turn.as_ref())
            .map(|(turn, blob)| TurnRequestEvent {
                request_id: turn.id.clone(),
                request: blob.digest().to_owned(),
                digest: turn.digest.clone(),
            });
        let input_digest = input.digest().to_owned();
        let context = (!call.context.is_empty())
            .then(|| Blob::json(&call.context))
            .transpose()?;
        let context_digest = context.as_ref().map(|blob| blob.digest().to_owned());
        let mut blobs = vec![input];
        blobs.extend(turn);
        blobs.extend(context);
        let settlement = match call.outcome {
            CallOutcome::Completed(step) => step.settlement.as_ref(),
            _ => None,
        };
        // The receipts a completed call seals, which the record indexes.
        let mut indexed = Vec::new();
        let outcome = match call.outcome {
            CallOutcome::Completed(step) => {
                let record = Blob::json(&RecordedStep {
                    skill: step.skill.clone(),
                    method: step.method.clone(),
                    contract: held_by_reference(
                        &step.contract,
                        &step.artifact_outputs,
                        call.outputs,
                    ),
                    artifact_outputs: step.artifact_outputs.clone(),
                    outcome: step.outcome.clone(),
                    admission_witness: step.admission_witness.clone(),
                    labels: step.labels,
                    input_digest: step.input_digest.clone(),
                    operation_read_identity: step.operation_read_identity.clone(),
                    usage: step.usage.clone(),
                    declined: step.declined.as_ref().map(NoEvent::of),
                })?;
                let receipt = Blob::json(&step.receipt)?;
                let nested = step
                    .nested_receipts
                    .iter()
                    .map(Blob::json)
                    .collect::<Result<Vec<_>, _>>()?;
                indexed = self.indexed(&step.receipt, &receipt, &step.nested_receipts, &nested);
                let outcome = CallOutcomeEvent::Completed {
                    record: record.digest().to_owned(),
                    receipt: receipt.digest().to_owned(),
                    nested: nested
                        .iter()
                        .map(|blob| blob.digest().to_owned())
                        .chain(step.recorded_nested.iter().cloned())
                        .collect(),
                    outputs: call.outputs.to_vec(),
                    line: step
                        .outcome
                        .succeeded()
                        .then(|| call_line(call.target, &step.contract))
                        .flatten(),
                };
                blobs.extend([record, receipt]);
                blobs.extend(nested);
                outcome
            }
            CallOutcome::Refused(reason) => CallOutcomeEvent::Refused {
                reason: reason.clone(),
            },
            CallOutcome::Declined(said) => CallOutcomeEvent::Declined { said: said.clone() },
            CallOutcome::ChangesAsked(changes) => CallOutcomeEvent::ChangesAsked {
                changes: changes.clone(),
            },
            CallOutcome::Failed(failure) => CallOutcomeEvent::Failed {
                failure: failure.as_ref().clone(),
            },
            CallOutcome::RetryDeclined => CallOutcomeEvent::RetryDeclined,
            CallOutcome::Pending(pending) => {
                let request = Blob::json(&pending.value)?;
                let outcome = CallOutcomeEvent::Pending {
                    request_id: pending.id.clone(),
                    request: request.digest().to_owned(),
                    digest: pending.digest.clone(),
                    changes: pending.changes,
                };
                blobs.push(request);
                outcome
            }
            CallOutcome::Claimed(retry) => {
                let request = Blob::json(&retry.value)?;
                let outcome = CallOutcomeEvent::Claimed {
                    request_id: retry.id.clone(),
                    request: request.digest().to_owned(),
                    digest: retry.digest.clone(),
                    effect: call.effect.effect(),
                    own_state: call.effect.own_state(),
                    links: call.links,
                };
                blobs.push(request);
                outcome
            }
            CallOutcome::Executing => CallOutcomeEvent::Executing,
            CallOutcome::Child(run_id) => CallOutcomeEvent::Child {
                run_id: run_id.clone(),
            },
            CallOutcome::Cancelled => CallOutcomeEvent::Cancelled,
            CallOutcome::Waited(at) => CallOutcomeEvent::Waited { at: *at },
            CallOutcome::Read(artifact) => CallOutcomeEvent::Read {
                artifact: artifact.clone(),
            },
            CallOutcome::TooLarge { size_bytes, bound } => CallOutcomeEvent::TooLarge {
                size_bytes: *size_bytes,
                bound: *bound,
            },
        };
        let values = call
            .answers
            .iter()
            .map(|answer| Blob::json(&answer.value))
            .collect::<Result<Vec<_>, _>>()?;
        // A turn's call is where its run stands, so it names what the turn
        // waits on; a script stands on its hold, which names it there.
        let waiting = match &turn_event {
            Some(_) => {
                let mut waiting = self.waiting_calls(call.step_id, call.attempt)?;
                match WaitingCallEvent::of(call.index, &outcome) {
                    Some(waits) => waiting.insert(call.index, waits),
                    None => waiting.remove(&call.index),
                };
                waiting.into_values().collect()
            }
            None => Vec::new(),
        };
        let event = CallEvent {
            step_id: call.step_id.to_owned(),
            attempt: call.attempt,
            turn: turn_event,
            index: call.index,
            call_id: call.call_id.map(str::to_owned),
            target: call.target.clone(),
            input: input_digest,
            context: context_digest,
            outcome,
            standing: call.standing.cloned(),
            answers: call
                .answers
                .iter()
                .zip(&values)
                .map(|(answer, value)| answer_event(answer, value))
                .collect(),
            cancelled: call.cancelled,
            inline_bound: call.inline_bound,
            reuse: call.reuse.cloned(),
            reuse_identity: call.reuse_identity.map(str::to_owned),
            waiting,
            given: Some(call.given),
        };
        blobs.extend(values);
        // The answers a call used are the run's to know without reading its
        // calls, so the run records them on its own stream with the call.
        let consumed = (!event.answers.is_empty()).then(|| {
            RunEvent::Consumed(Box::new(ConsumedEvent {
                step_id: event.step_id.clone(),
                attempt: event.attempt,
                index: event.index,
                answers: event.answers.clone(),
            }))
        });
        let settled = match settlement {
            Some(settlement) => {
                settlement
                    .appends(&self.0.store)
                    .map_err(|error| RunRecordError::Invalid {
                        run_id: self.0.run_id.clone(),
                        reason: format!("settling the step's effect: {error}"),
                    })?
            }
            None => Vec::new(),
        };
        // A call claimed again at an index whose latest outcome is a claim
        // retries it, and carries what that claim's links name.
        let claims = matches!(call.outcome, CallOutcome::Claimed(_));
        let inherits = if claims {
            self.kept_calls(call.step_id, call.attempt, |calls| {
                calls
                    .calls
                    .iter()
                    .find(|recorded| {
                        recorded.index == call.index
                            && matches!(recorded.outcome, CallOutcome::Claimed(_))
                    })
                    .map(|recorded| (recorded.version, recorded.links))
            })?
        } else {
            None
        };
        self.append_call_at(
            (call.step_id, call.attempt),
            (RunEvent::Call(Box::new(event)), blobs, indexed),
            consumed,
            settled,
            call.durability,
            inherits,
        )
    }

    /// The id of the claim the call event of `step_id`'s `attempt` committed
    /// at `version` made.
    pub(crate) fn call_claim(
        &self,
        step_id: &str,
        attempt: u32,
        version: u64,
        links: bool,
    ) -> ClaimId {
        ClaimId {
            stream: calls_key(&self.0.run_id, step_id, attempt),
            version,
            links,
        }
    }

    /// The calls of the step at `step_id`'s `attempt` that still wait, by
    /// index, as its calls stream stands.
    fn waiting_calls(
        &self,
        step_id: &str,
        attempt: u32,
    ) -> Result<BTreeMap<u32, WaitingCallEvent>, RunRecordError> {
        self.kept_calls(step_id, attempt, |calls| calls.waiting.clone())
    }

    pub(crate) fn record_sealed(
        &self,
        receipt: &Receipt,
        terminal_result: Option<&JsonValue>,
        stop: Option<&crate::Failure>,
        refusal: Option<&JsonObject>,
        declined: Option<&crate::approval::No>,
        export_for: Option<String>,
    ) -> Result<(), RunRecordError> {
        self.seal(
            (receipt, export_for),
            terminal_result,
            stop,
            refusal,
            declined,
            None,
        )
    }

    /// Seal a run its host closed, with who closed it.
    pub(crate) fn record_closed(
        &self,
        receipt: &Receipt,
        result: &JsonValue,
        by: &runx_contracts::Actor,
        export_for: Option<String>,
    ) -> Result<(), RunRecordError> {
        self.seal(
            (receipt, export_for),
            Some(result),
            None,
            None,
            None,
            Some(by),
        )
    }

    fn seal(
        &self,
        (receipt, export_for): (&Receipt, Option<String>),
        terminal_result: Option<&JsonValue>,
        stop: Option<&crate::Failure>,
        refusal: Option<&JsonObject>,
        declined: Option<&crate::approval::No>,
        closed_by: Option<&runx_contracts::Actor>,
    ) -> Result<(), RunRecordError> {
        let receipt_blob = Blob::json(receipt)?;
        let terminal_result = terminal_result.map(Blob::json).transpose()?;
        let event = SealedEvent {
            outcome: receipt.seal.outcome,
            receipt_id: receipt.id.to_string(),
            receipt: receipt_blob.digest().to_owned(),
            terminal_result: terminal_result
                .as_ref()
                .map(|blob| blob.digest().to_owned()),
            stop: stop.cloned(),
            refusal: refusal.cloned(),
            declined: declined.map(NoEvent::of),
            closed_by: closed_by.cloned(),
        };
        let mut receipts = self.indexed(receipt, &receipt_blob, &[], &[]);
        if let Some(root) = receipts.first_mut() {
            root.export_for = export_for;
        }
        let mut blobs = vec![receipt_blob];
        blobs.extend(terminal_result);
        self.append_settling(
            RunEvent::Sealed(Box::new(event)),
            blobs,
            None,
            self.answering(),
            receipts,
        )
    }

    /// A run's first event: the stream must not exist yet. A start is
    /// ordered: no host learns of a run before it holds or seals.
    fn append_first(&self, event: RunEvent, blobs: Vec<Blob>) -> Result<(), RunRecordError> {
        self.append_expected(Expected::Absent, event, blobs)
    }

    fn append(
        &self,
        event: RunEvent,
        blobs: Vec<Blob>,
        durability: Durability,
    ) -> Result<(), RunRecordError> {
        self.append_settling(event, blobs, None, durability, Vec::new())
    }

    /// The receipts a commit seals, each by its id, in this run: `receipt`,
    /// held by `blob`, and each below it, held by its blob in `blobs`.
    fn indexed(
        &self,
        receipt: &Receipt,
        blob: &Blob,
        nested: &[Receipt],
        blobs: &[Blob],
    ) -> Vec<IndexedReceipt> {
        std::iter::once((receipt, blob))
            .chain(nested.iter().zip(blobs))
            .map(|(receipt, blob)| IndexedReceipt {
                export_for: None,
                id: receipt.id.to_string(),
                run_id: self.0.run_id.clone(),
                digest: blob.digest().to_owned(),
            })
            .collect()
    }

    /// How durable a hold or a seal is: durable for the run its host drives,
    /// whose host is answered with it, and ordered for a child run, whose
    /// parent records its own hold or step after it.
    fn answering(&self) -> Durability {
        if self.depth() == 0 {
            Durability::Durable
        } else {
            Durability::Ordered
        }
    }

    /// Record `event`, and settle the effect it consumed in the same
    /// transaction.
    fn append_settling(
        &self,
        event: RunEvent,
        blobs: Vec<Blob>,
        settlement: Option<&Settlement>,
        durability: Durability,
        receipts: Vec<IndexedReceipt>,
    ) -> Result<(), RunRecordError> {
        let expected = match *self.version() {
            0 => {
                return Err(RunRecordError::Invalid {
                    run_id: self.0.run_id.clone(),
                    reason: "the run was not started".to_owned(),
                });
            }
            version => Expected::Version(version),
        };
        let settles = match settlement {
            Some(settlement) => {
                settlement
                    .appends(&self.0.store)
                    .map_err(|error| RunRecordError::Invalid {
                        run_id: self.0.run_id.clone(),
                        reason: format!("settling the step's effect: {error}"),
                    })?
            }
            None => Vec::new(),
        };
        self.commit(expected, event, blobs, settles, durability, receipts)
            .map(|_| ())
    }

    fn append_expected(
        &self,
        expected: Expected,
        event: RunEvent,
        blobs: Vec<Blob>,
    ) -> Result<(), RunRecordError> {
        self.commit(
            expected,
            event,
            blobs,
            Vec::new(),
            Durability::Ordered,
            Vec::new(),
        )
        .map(|_| ())
    }

    pub(crate) fn inbox_through(&self) -> u64 {
        self.0.inbox.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) fn took_inbox(&self, through: u64) {
        self.0
            .inbox
            .store(through, std::sync::atomic::Ordering::Release);
    }

    fn commit_execution(
        &self,
        batch: Vec<Append>,
        durability: Durability,
        consumes: bool,
    ) -> Result<Vec<u64>, KernelStoreError> {
        if consumes {
            self.0.store.append_series_while::<inbox::InboxEvent>(
                crate::kernel::store::tree_of(self.run_id()),
                self.inbox_through(),
                batch,
                durability,
            )
        } else {
            self.0.store.append_as(batch, durability)
        }
    }

    fn commit(
        &self,
        expected: Expected,
        event: RunEvent,
        blobs: Vec<Blob>,
        settles: Vec<Append>,
        durability: Durability,
        receipts: Vec<IndexedReceipt>,
    ) -> Result<u64, RunRecordError> {
        let mut version = self.version();
        let append = Append::kernel(self.0.run_id.clone(), expected, &event)?
            .with_blobs(blobs)
            .with_receipts(receipts);
        let mut batch = vec![append];
        batch.extend(settles);
        let consumes = match &event {
            RunEvent::Step(step) => !step.answers.is_empty(),
            RunEvent::Suspended(held) => {
                !held.answers.is_empty() || matches!(held.hold, HoldEvent::Claimed { .. })
            }
            _ => false,
        };
        match self.commit_execution(batch, durability, consumes) {
            Ok(versions) => {
                let before = *version;
                *version = versions.first().copied().unwrap_or(before + 1);
                Ok(*version)
            }
            Err(KernelStoreError::Conflict { .. }) => Err(RunRecordError::Contended {
                run_id: self.0.run_id.clone(),
            }),
            Err(error) => Err(error.into()),
        }
    }

    /// Record `event`, a call or a clock read of `step_id`'s `attempt`, on the
    /// step's calls stream, with what the run records of it on its own
    /// stream, and the effect it settled, in one transaction.
    fn append_call(
        &self,
        step: (&str, u32),
        appended: (RunEvent, Vec<Blob>, Vec<IndexedReceipt>),
        run_event: Option<RunEvent>,
        also: Vec<Append>,
        durability: Durability,
    ) -> Result<(), RunRecordError> {
        self.append_call_at(step, appended, run_event, also, durability, None)
            .map(|_| ())
    }

    /// [`Self::append_call`], returning the version the event was committed
    /// at on its step's calls stream. A claim that retries the one committed
    /// at `inherits` carries that claim's links, in the same batch.
    fn append_call_at(
        &self,
        (step_id, attempt): (&str, u32),
        (event, blobs, receipts): (RunEvent, Vec<Blob>, Vec<IndexedReceipt>),
        run_event: Option<RunEvent>,
        also: Vec<Append>,
        durability: Durability,
        inherits: Option<(u64, bool)>,
    ) -> Result<u64, RunRecordError> {
        let key = calls_key(&self.0.run_id, step_id, attempt);
        let step = (step_id.to_owned(), attempt);
        let known = self
            .kept()
            .steps
            .get(&step)
            .map(|calls| calls.through.max(calls.written));
        let stream_version = match known {
            Some(version) => version,
            None => self.0.store.version::<RunEvent>(&key)?,
        };
        let expected = match stream_version {
            0 => Expected::Absent,
            version => Expected::Version(version),
        };
        let inherited = match inherits {
            Some((predecessor, links)) => crate::kernel::claim_link::inherited(
                &self.0.store,
                &ClaimId {
                    stream: key.clone(),
                    version: predecessor,
                    links,
                },
                // Only the claims' places name their links.
                &ClaimId {
                    stream: key.clone(),
                    version: stream_version + 1,
                    links,
                },
            )
            .map_err(|error| RunRecordError::Invalid {
                run_id: self.0.run_id.clone(),
                reason: format!("carrying a retried claim's links: {error}"),
            })?,
            None => Vec::new(),
        };
        let mut batch = vec![
            Append::kernel(key, expected, &event)?
                .with_blobs(blobs)
                .with_receipts(receipts),
        ];
        batch.extend(also);
        batch.extend(inherited);
        let mut version = self.version();
        if *version == 0 {
            return Err(RunRecordError::Invalid {
                run_id: self.0.run_id.clone(),
                reason: "the run was not started".to_owned(),
            });
        }
        let run_position = batch.len();
        if let Some(run_event) = &run_event {
            batch.push(Append::kernel(
                self.0.run_id.clone(),
                Expected::Version(*version),
                run_event,
            )?);
        }
        match self.commit_execution(batch, durability, run_event.is_some() || matches!(&event, RunEvent::Call(call) if matches!(call.outcome, CallOutcomeEvent::Claimed { .. }))) {
            Ok(versions) => {
                if run_event.is_some() {
                    *version = versions.get(run_position).copied().unwrap_or(*version + 1);
                }
                drop(version);
                let written = versions.first().copied().unwrap_or(stream_version + 1);
                self.kept().steps.entry(step).or_default().written = written;
                Ok(written)
            }
            Err(KernelStoreError::Conflict { .. }) => Err(RunRecordError::Contended {
                run_id: self.0.run_id.clone(),
            }),
            Err(error) => Err(error.into()),
        }
    }

    /// Whether the run still stands where a step waits, a hold on a request
    /// or a child, as the record this log took holds it. A claim doesn't.
    pub(crate) fn stands_waiting(&self) -> Result<bool, RunRecordError> {
        Ok(self.load()?.is_some_and(|record| {
            record.sealed.is_none()
                && record.suspension.is_some_and(|suspension| {
                    matches!(suspension.hold, Hold::Request(_) | Hold::Child(_))
                })
        }))
    }

    fn version(&self) -> std::sync::MutexGuard<'_, u64> {
        self.0
            .version
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn mismatch(&self, field: &'static str) -> RunRecordError {
        RunRecordError::IdentityMismatch {
            run_id: self.0.run_id.clone(),
            field,
        }
    }
}

/// What a top-level run is started with.
pub(crate) struct StartRequest<'a> {
    pub skill: &'a str,
    pub skill_path: &'a str,
    pub execution_workspace: Option<std::path::PathBuf>,
    pub method: &'a str,
    pub description: Option<&'a str>,
    pub package_digest: &'a str,
    pub closure_digest: &'a str,
    /// The `runx/<name>` its package binds as, when it's a bundled skill.
    pub bundled: Option<&'a str>,
    pub inputs: &'a JsonObject,
    pub input_paths: &'a crate::services::InputPaths,
    pub context: &'a CallerContext,
    pub run_authority: Option<&'a RunAuthority>,
    pub act: Option<&'a CallAct>,
    pub driver: RunDriver,
    /// The model runx's driver works its turns on.
    pub model: &'a ModelName,
    pub prepared: Option<&'a crate::execution::prepared_skill::PreparedContext>,
    pub purchase: Option<&'a str>,
    /// The implementation it runs on.
    pub implementation: &'a runx_contracts::RunImplementation,
    /// Where it runs.
    pub ran_on: runx_contracts::RanOn,
    pub created_at: &'a str,
}

/// What a child run is started with, by its parent's step.
pub(crate) struct ChildStart<'a> {
    /// Whether the caller observed a record during admission.
    pub existing: bool,
    pub parent: &'a str,
    pub step_id: &'a str,
    pub skill: &'a str,
    pub method: &'a str,
    pub inputs: &'a JsonObject,
    pub input_paths: &'a crate::services::InputPaths,
    pub act: Option<&'a CallAct>,
    /// The implementation it runs on, decided from its own method, which a
    /// new child records.
    pub implementation: &'a runx_contracts::RunImplementation,
    /// Whether an existing child must still be on the implementation it
    /// recorded: not when it runs nothing now, sealed already or refused as
    /// it starts.
    pub must_match: bool,
    /// Where its tools may go, which a new child records.
    pub reach: runx_contracts::Reach,
    /// Who works its turns, which a new child records; an existing child
    /// keeps the driver it recorded.
    pub driver: Option<RunDriver>,
    /// The model runx's driver works its turns on, which a new child
    /// records.
    pub model: ModelName,
    pub created_at: &'a str,
}

/// The longest run id a caller may pin.
const MAX_RUN_ID_BYTES: usize = 200;

/// A caller-pinned run id: letters, digits and `_ - . :`, so it can never
/// name a child run or escape a key space, and never beginning `sha256:`, so
/// `runx history` never reads it as a receipt id.
pub(crate) fn validate_run_id(run_id: &str) -> Result<&str, RunRecordError> {
    let valid = !run_id.is_empty()
        && !run_id.starts_with("sha256:")
        && run_id.len() <= MAX_RUN_ID_BYTES
        && run_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b':'));
    if valid {
        Ok(run_id)
    } else {
        Err(RunRecordError::InvalidId {
            run_id: run_id.to_owned(),
        })
    }
}

/// A new run id: `run_<skill>_<time><random>`, unique per invocation and
/// ordered by when it was minted.
pub fn mint_run_id(skill: &str) -> Result<String, RunRecordError> {
    use ring::rand::SecureRandom as _;
    let mut random = [0_u8; 6];
    ring::rand::SystemRandom::new()
        .fill(&mut random)
        .map_err(|_| RunRecordError::Entropy)?;
    let millis = crate::time::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    let segment = skill
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>();
    let segment = segment.trim_matches('-');
    let segment = segment.get(..segment.len().min(64)).unwrap_or(segment);
    Ok(format!(
        "run_{segment}_{millis:012x}{}",
        runx_contracts::hex_lower(&random)
    ))
}

/// The digest a turn call's input is known by: `sha256:` over its canonical
/// JSON, which a host recomputes from the input it sent.
pub(crate) fn input_digest(input: &JsonObject) -> Result<String, RunRecordError> {
    runx_contracts::canonical_digest(input)
        .map_err(|error| KernelStoreError::Codec(error.to_string()).into())
}

/// A call's input digest: its input's, and with it the context a script gave
/// its skill call, when it gave any, so a call given other context is
/// another call.
pub(crate) fn call_input_digest(
    input: &JsonObject,
    context: &[ScriptContext],
) -> Result<String, RunRecordError> {
    if context.is_empty() {
        return input_digest(input);
    }
    runx_contracts::canonical_digest(&serde_json::json!({
        "input": input,
        "context": context,
    }))
    .map_err(|error| KernelStoreError::Codec(error.to_string()).into())
}

/// Where a run stands from its latest event: its state, and a sealed run's
/// outcome and receipt id. A run mid-step reads running here; whether a
/// process still drives it is [`truthful`]'s to say.
fn standing(latest: &RunEvent) -> (RunState, Option<RunOutcome>, Option<String>) {
    match latest {
        RunEvent::Sealed(sealed) => (
            RunState::Sealed,
            Some(sealed.outcome),
            Some(sealed.receipt_id.clone()),
        ),
        RunEvent::Started(started) if started.setup.is_some() => (RunState::Paused, None, None),
        RunEvent::SetupChanged(_)
        | RunEvent::SetupBound(_)
        | RunEvent::Suspended(_)
        | RunEvent::Answered(_)
        | RunEvent::Standing(_) => (RunState::Paused, None, None),
        // A turn's call leaves its run paused at the turn; a script's call
        // is its step still running.
        _ => (RunState::Running, None, None),
    }
}

/// A run's state as a reader should see it: mid-run with nothing driving it
/// is stopped, whatever its latest event says, since the OS releases a
/// driver's lock however its process ends.
pub(crate) const fn truthful(state: RunState, driven: bool) -> RunState {
    match state {
        RunState::Running if !driven => RunState::Stopped,
        state => state,
    }
}

/// Why a stopped run isn't moving, and how it goes on.
pub(crate) fn stopped_why(run_id: &str) -> String {
    format!(
        "nothing is driving it: the command that started it, run again with --run-id {run_id}, goes on from its record"
    )
}

/// Whether `event` is an answer or standing approval a person gave while
/// its run waited, which never moves the run: where it stands is told by
/// the event before.
fn stands_still(event: &RunEvent) -> bool {
    matches!(
        event,
        RunEvent::Answered(_)
            | RunEvent::Standing(_)
            | RunEvent::WorkspaceConfirmed(_)
            | RunEvent::Consumed(_)
            | RunEvent::SetupBound(_)
    )
}

/// The latest event that says where a stream stands: its last, stepping
/// back past the events that leave it standing still.
fn standing_event(
    store: &impl Source,
    key: &str,
) -> Result<Option<Recorded<RunEvent>>, RunRecordError> {
    let Some(mut latest) = store.latest::<RunEvent>(key)? else {
        return Ok(None);
    };
    while stands_still(&latest.event) {
        let earlier = match latest.version.checked_sub(2) {
            Some(after) => store
                .read_after::<RunEvent>(key, after, 1)?
                .into_iter()
                .next(),
            None => None,
        };
        let Some(earlier) = earlier else {
            break;
        };
        latest = earlier;
    }
    Ok(Some(latest))
}

/// An older writer could stop between recording a standing decision
/// and recording the grants it covered. Recover only the original
/// requests, before the run or any of its children executed again.
pub(crate) fn interrupted_standing(
    store: &impl Source,
    root: &str,
) -> Result<Option<(Vec<StandingApproval>, runx_contracts::Actor)>, RunRecordError> {
    if store
        .tree_keys_with::<RunEvent>(root, "standing")?
        .is_empty()
    {
        return Ok(None);
    }
    let Some((at, rule)) = store
        .read_stream::<RunEvent>(root)?
        .into_iter()
        .rev()
        .find_map(|r| {
            if let RunEvent::Standing(rule) = r.event {
                Some((r.sequence, rule))
            } else {
                None
            }
        })
    else {
        return Ok(None);
    };
    if rule.approvals.is_empty() {
        return Ok(None);
    }
    // Neither an old rule nor a replay may authorise a later request.
    // A partial series of Answered records leaves every wait in place.
    for head in store.tree_heads::<RunEvent>(root)? {
        if head.sequence > at
            && standing_event(store, &head.key)?.is_some_and(|event| event.sequence > at)
        {
            return Ok(None);
        }
    }
    if !rule.by.is_person() {
        return Err(RunRecordError::Invalid {
            run_id: root.to_owned(),
            reason: "the interrupted standing decision has no recorded person".into(),
        });
    }
    Ok(Some((rule.approvals, rule.by)))
}

/// Unconsumed direct submissions in this same read. Only streams with
/// an admitted decision need their record. Use the execution replay so
/// step, call and claim consumption all agree with the next driver.
pub(crate) fn admitted_decisions(
    store: &impl Source,
    run_id: &str,
) -> Result<Vec<Answer>, RunRecordError> {
    let mut answers = Vec::new();
    for key in store.tree_keys_with::<RunEvent>(run_id, ANSWERED)? {
        if let Some(record) = replay(store, &key, store.read_stream::<RunEvent>(&key)?)? {
            answers.extend(record.admitted);
        }
    }
    Ok(answers)
}

/// The digest an answer to `request` binds to.
pub(crate) fn request_digest(request: &ResolutionRequest) -> Result<String, RunRecordError> {
    request_blob(request).map(|(_, _, digest)| digest)
}

/// A launch's setup request, kept as its canonical bytes: their digest is the
/// one a setup answer binds to, the same whatever order a copy of the request
/// holds its fields in.
fn setup_blob(request: &JsonValue) -> Result<Blob, RunRecordError> {
    let bytes = runx_contracts::to_canonical_bytes(request)
        .map_err(|error| KernelStoreError::Codec(error.to_string()))?;
    Ok(Blob::new(bytes))
}

fn request_blob(request: &ResolutionRequest) -> Result<(String, Blob, String), RunRecordError> {
    // The request is kept as it was written, which is how a host reads it.
    // An answer binds to its canonical digest, the same whatever order a copy
    // of the request holds its fields in.
    let bytes =
        serde_json::to_vec(request).map_err(|error| KernelStoreError::Codec(error.to_string()))?;
    let digest = runx_contracts::canonical_digest(request)
        .map_err(|error| KernelStoreError::Codec(error.to_string()))?;
    let id = match request {
        ResolutionRequest::Input { id, .. }
        | ResolutionRequest::Approval { id, .. }
        | ResolutionRequest::Turn { id, .. }
        | ResolutionRequest::Retry { id, .. }
        | ResolutionRequest::Purchase { id, .. }
        | ResolutionRequest::Setup { id, .. }
        | ResolutionRequest::Wait { id, .. } => id.to_string(),
    };
    Ok((id, Blob::new(bytes), digest))
}

// Function rationale: replay folds one stream in order; its invariants (one
// origin, steps after the origin, nothing after the seal) stay together.
fn replay(
    store: &impl Source,
    run_id: &str,
    events: impl IntoIterator<Item = Recorded<RunEvent>>,
) -> Result<Option<RunRecord>, RunRecordError> {
    let mut events = events.into_iter();
    let Some(first) = events.next() else {
        return Ok(None);
    };
    let mut record = RunRecord::begin(store, run_id, first.event)?;
    for recorded in events {
        record.apply(store, run_id, recorded.event, recorded.version)?;
    }
    Ok(Some(record))
}

impl RunRecord {
    /// The run as the event that opened its stream starts it.
    fn begin(store: &impl Source, run_id: &str, first: RunEvent) -> Result<Self, RunRecordError> {
        let invalid = |reason: &str| RunRecordError::Invalid {
            run_id: run_id.to_owned(),
            reason: reason.to_owned(),
        };
        let (origin, inputs_digest, context, created_at) = match first {
            RunEvent::Started(started) => {
                let digest = Some(started.inputs.clone());
                let context = started
                    .context
                    .as_ref()
                    .map(|digest| store.blob_json(digest))
                    .transpose()?
                    .unwrap_or_default();
                let created_at = started.created_at.clone();
                (Origin::Run(started), digest, context, created_at)
            }
            RunEvent::ChildStarted(started) => {
                let digest = Some(started.inputs.clone());
                let created_at = started.created_at.clone();
                (
                    Origin::Child(started),
                    digest,
                    CallerContext::default(),
                    created_at,
                )
            }
            RunEvent::EvaluationStarted(started) => {
                let created_at = started.created_at.clone();
                (
                    Origin::Evaluation(started),
                    None,
                    CallerContext::default(),
                    created_at,
                )
            }
            _ => return Err(invalid("the stream does not begin with its start")),
        };
        let act = match &origin {
            Origin::Run(started) => started.act.clone(),
            Origin::Child(started) => started.act.clone(),
            Origin::Evaluation(_) => None,
        };
        let setup = match &origin {
            Origin::Run(started) => started
                .setup
                .as_ref()
                .map(|request| request.read(store))
                .transpose()?,
            _ => None,
        };
        let connections = match &origin {
            Origin::Run(started) => started.connections.clone(),
            _ => Default::default(),
        };
        Ok(Self {
            origin,
            created_at,
            act,
            inputs: inputs_digest
                .map(|digest| store.blob_json(&digest))
                .transpose()?
                .unwrap_or_default(),
            context,
            facts: Vec::new(),
            suspension: None,
            setup,
            connections,
            answers: Vec::new(),
            did: Vec::new(),
            admitted: Vec::new(),
            answered: Vec::new(),
            standing: None,
            retries: 0,
            sealed: None,
        })
    }

    /// The run after `event`, the next its stream holds. A call's input and
    /// result are its step's to read, so the run reads only the answers it
    /// consumed.
    fn apply(
        &mut self,
        store: &impl Source,
        run_id: &str,
        event: RunEvent,
        version: u64,
    ) -> Result<(), RunRecordError> {
        let invalid = |reason: &str| RunRecordError::Invalid {
            run_id: run_id.to_owned(),
            reason: reason.to_owned(),
        };
        let record = self;
        if record.sealed.is_some() {
            return Err(invalid("an event follows the seal"));
        }
        if record.setup.is_some()
            && !matches!(
                event,
                RunEvent::SetupChanged(_)
                    | RunEvent::SetupCompleted(_)
                    | RunEvent::SetupBound(_)
                    | RunEvent::WorkspaceConfirmed(_)
                    | RunEvent::Sealed(_)
            )
        {
            return Err(invalid("a run cannot execute while its setup is pending"));
        }
        match event {
            RunEvent::WorkspaceConfirmed(confirmation) => {
                let Origin::Run(started) = &mut record.origin else {
                    return Err(invalid("only a top-level start can be confirmed"));
                };
                started.confirm(confirmation).map_err(invalid)?;
            }
            RunEvent::SetupBound(bindings) => record.connections.extend(bindings),
            RunEvent::SetupChanged(request) if record.setup.is_some() => {
                record.setup = Some(request.read(store)?);
            }
            RunEvent::SetupCompleted(completed) if record.setup.is_some() => {
                let Origin::Run(started) = &mut record.origin else {
                    return Err(invalid("only a root run has launch setup"));
                };
                started.run_authority = completed.authority;
                started.implementation = completed.implementation;
                started.created_at.clone_from(&completed.admitted_at);
                record.created_at = completed.admitted_at;
                record.setup = None;
            }
            RunEvent::SetupChanged(_) | RunEvent::SetupCompleted(_) => {
                return Err(invalid("there was no pending setup"));
            }
            RunEvent::Started(_) | RunEvent::ChildStarted(_) | RunEvent::EvaluationStarted(_) => {
                return Err(invalid("the run starts twice"));
            }
            RunEvent::Step(step) => {
                record.suspension = None;
                record.did.push(Did::Child(step.step_id.clone()));
                let from = record.answers.len();
                record.consume(store, &step.answers)?;
                record
                    .did
                    .extend((from..record.answers.len()).map(Did::Answer));
                record.facts.push(Replayed::Step(Box::new(step_run(
                    store,
                    *step,
                    Nested::AtTheSeal,
                )?)));
            }
            RunEvent::Skipped(skipped) => {
                record.suspension = None;
                record.facts.push(Replayed::Skipped(skipped.step_ids));
            }
            RunEvent::Suspended(suspended) => {
                record.consume(store, &suspended.answers)?;
                let links = matches!(suspended.hold, HoldEvent::Claimed { links: true, .. });
                let hold = match suspended.hold {
                    HoldEvent::Request {
                        request_id,
                        request,
                        digest,
                        changes,
                        ..
                    } => Hold::Request(PendingRequest {
                        id: request_id,
                        value: store.blob_json(&request)?,
                        digest,
                        changes,
                    }),
                    HoldEvent::Child { run_id } => Hold::Child(run_id),
                    HoldEvent::Retry {
                        request_id,
                        request,
                        digest,
                        due_at,
                    } => {
                        record.retries = record.retries.saturating_add(1);
                        Hold::Retry {
                            request: PendingRequest {
                                id: request_id,
                                value: store.blob_json(&request)?,
                                digest,
                                changes: false,
                            },
                            due_at,
                        }
                    }
                    // A claim no step event settled may have run: it waits on
                    // its retry until it settles.
                    HoldEvent::Claimed {
                        request_id,
                        request,
                        digest,
                        ..
                    } => Hold::Claimed(PendingRequest {
                        id: request_id,
                        value: store.blob_json(&request)?,
                        digest,
                        changes: false,
                    }),
                };
                record.suspension = Some(Suspension {
                    step_id: suspended.step_id,
                    attempt: suspended.attempt,
                    hold,
                    version,
                    links,
                });
            }
            RunEvent::Consumed(consumed) => {
                let from = record.answers.len();
                record.consume(store, &consumed.answers)?;
                record
                    .did
                    .extend((from..record.answers.len()).map(Did::Answer));
            }
            RunEvent::Call(_) | RunEvent::ModelCall(_) | RunEvent::Clock(_) => {
                return Err(invalid("a call is recorded on its step's calls stream"));
            }
            // A new standing set leaves the run where it waits.
            RunEvent::Standing(standing) => record.standing = Some(standing.approvals),
            // An admitted answer leaves the run where it waits, and replaces
            // one admitted to the same request that no step used.
            RunEvent::Answered(answered) => {
                record.admitted.retain(|admitted| {
                    admitted.request_id != answered.request_id
                        || admitted.request_digest != answered.request_digest
                });
                let answer = Answer {
                    request_id: answered.request_id,
                    request_digest: answered.request_digest,
                    value: store.blob_json(&answered.value)?,
                    by: answered.by,
                    input_digest: None,
                    gate: None,
                };
                record.answered.push(answer.clone());
                record.admitted.push(answer);
            }
            RunEvent::Sealed(sealed) => {
                record.suspension = None;
                record.sealed = Some(Sealed {
                    outcome: sealed.outcome,
                    receipt: store.blob_json(&sealed.receipt)?,
                    terminal_result: sealed
                        .terminal_result
                        .map(|digest| store.blob_json(&digest))
                        .transpose()?,
                    stop: sealed.stop,
                    refusal: sealed.refusal,
                    declined: sealed.declined.map(NoEvent::no),
                });
            }
        }
        Ok(())
    }
}

/// A later event for a call's index settles the call.
/// Take `recorded` as its call's latest event among `calls`.
/// Replace a call in its step attempt's projection, kept in position order.
pub(crate) fn settle_call(
    calls: &mut Vec<RecordedCall>,
    mut recorded: RecordedCall,
) -> Option<RecordedCall> {
    match calls.binary_search_by_key(&recorded.index, |call| call.index) {
        // What it asked of reuse is on its first event alone.
        Ok(position) => {
            let known = &mut calls[position];
            debug_assert_eq!(known.step_id, recorded.step_id);
            debug_assert_eq!(known.attempt, recorded.attempt);
            if recorded.reuse.is_none() {
                recorded.reuse = known.reuse.take();
            }
            Some(std::mem::replace(known, recorded))
        }
        Err(position) => {
            calls.insert(position, recorded);
            None
        }
    }
}

fn recorded_call(
    store: &impl Source,
    call: CallEvent,
    order: u64,
    version: u64,
) -> Result<RecordedCall, RunRecordError> {
    let links = matches!(&call.outcome, CallOutcomeEvent::Claimed { links: true, .. });
    Ok(RecordedCall {
        version,
        links,
        order,
        outcome: call_outcome(store, &call)?,
        answered: call
            .answers
            .iter()
            .filter(|answer| matches!(answer.by, runx_contracts::Actor::Person { .. }))
            .map(|answer| {
                Ok(glance::said(&store.blob_json(&answer.value)?)
                    .sentence()
                    .to_owned())
            })
            .collect::<Result<_, RunRecordError>>()?,
        input: store.blob_json(&call.input)?,
        context: call
            .context
            .as_deref()
            .map(|blob| store.blob_json(blob))
            .transpose()?
            .unwrap_or_default(),
        step_id: call.step_id,
        attempt: call.attempt,
        index: call.index,
        call_id: call.call_id,
        target: call.target,
        standing: call.standing,
        outputs: match &call.outcome {
            CallOutcomeEvent::Completed { outputs, .. } => outputs.clone(),
            _ => Vec::new(),
        },
        cancelled: call.cancelled,
        inline_bound: call.inline_bound,
        reuse: call.reuse,
        reuse_identity: call.reuse_identity,
    })
}

fn call_outcome(store: &impl Source, call: &CallEvent) -> Result<CallOutcome, RunRecordError> {
    Ok(match &call.outcome {
        CallOutcomeEvent::Completed {
            record,
            receipt,
            nested,
            outputs,
            ..
        } => {
            let mut run = step_run(
                store,
                StepEvent {
                    step_id: call_step_id(&call.step_id, call.index),
                    attempt: 1,
                    record: record.clone(),
                    receipt: receipt.clone(),
                    nested: nested.clone(),
                    answers: Vec::new(),
                },
                Nested::Read,
            )?;
            if call.inline_bound.is_none() {
                read_held(store, &mut run, outputs)?;
            }
            CallOutcome::Completed(Box::new(run))
        }
        CallOutcomeEvent::Refused { reason } => CallOutcome::Refused(reason.clone()),
        CallOutcomeEvent::Declined { said } => CallOutcome::Declined(said.clone()),
        CallOutcomeEvent::ChangesAsked { changes } => CallOutcome::ChangesAsked(changes.clone()),
        CallOutcomeEvent::Failed { failure } => CallOutcome::Failed(Box::new(failure.clone())),
        CallOutcomeEvent::RetryDeclined => CallOutcome::RetryDeclined,
        CallOutcomeEvent::Pending {
            request_id,
            request,
            digest,
            changes,
        } => CallOutcome::Pending(PendingRequest {
            id: request_id.clone(),
            value: store.blob_json(request)?,
            digest: digest.clone(),
            changes: *changes,
        }),
        CallOutcomeEvent::Claimed {
            request_id,
            request,
            digest,
            ..
        } => CallOutcome::Claimed(PendingRequest {
            id: request_id.clone(),
            value: store.blob_json(request)?,
            digest: digest.clone(),
            changes: false,
        }),
        CallOutcomeEvent::Executing => CallOutcome::Executing,
        CallOutcomeEvent::Child { run_id } => CallOutcome::Child(run_id.clone()),
        CallOutcomeEvent::Cancelled => CallOutcome::Cancelled,
        CallOutcomeEvent::Waited { at } => CallOutcome::Waited(*at),
        CallOutcomeEvent::Read { artifact } => CallOutcome::Read(artifact.clone()),
        CallOutcomeEvent::TooLarge { size_bytes, bound } => CallOutcome::TooLarge {
            size_bytes: *size_bytes,
            bound: *bound,
        },
    })
}

/// The address of `request_id`, a request run `run_id` raises: the id itself
/// at the root; below it, `<path>#<id>`, the path being the run's place under
/// the root. A root run id holds no `/`, and no step id or request id holds
/// `#`, so two open requests share an address only when they are the same
/// request: an operation call made twice with the same intent.
pub(crate) fn request_address(run_id: &str, request_id: &str) -> String {
    match run_id.split_once('/') {
        Some((_, path)) => format!("{path}#{request_id}"),
        None => request_id.to_owned(),
    }
}

/// The logical root shared by a run and all its child runs.
pub(crate) fn root_run_id(run_id: &str) -> &str {
    run_id.split_once('/').map_or(run_id, |(root, _)| root)
}

/// The run of a tree that raises the request at `address`, an address in
/// the tree of root `root`.
pub(crate) fn run_of_address(root: &str, address: &str) -> String {
    match address.split_once('#') {
        Some((path, _)) if !path.is_empty() => format!("{root}/{path}"),
        _ => root.to_owned(),
    }
}
type TurnOwner = (RunDriver, String, String, crate::ModelName);

/// Who works the turns of run `run_id`, any run of a tree, with the skill
/// and method it runs: as it recorded when it started, or, for a child
/// recorded before children kept a driver, as its root does (surface.md
/// section 4). None for a run with no record.
pub(crate) fn worked_by(
    store: &impl Source,
    run_id: &str,
) -> Result<Option<TurnOwner>, RunRecordError> {
    let first = |stream: &str| -> Result<Option<RunEvent>, RunRecordError> {
        Ok(store.first::<RunEvent>(stream)?.map(|first| first.event))
    };
    Ok(match first(run_id)? {
        Some(RunEvent::Started(started)) => {
            Some((started.driver, started.skill, started.method, started.model))
        }
        Some(RunEvent::ChildStarted(started)) => {
            let ChildStarted {
                skill,
                method,
                driver,
                mut model,
                ..
            } = *started;
            let driver = match driver {
                Some(driver) => Some(driver),
                None => match first(root_run_id(run_id))? {
                    Some(RunEvent::Started(root)) => {
                        model = root.model;
                        Some(root.driver)
                    }
                    _ => None,
                },
            };
            driver.map(|driver| (driver, skill, method, model))
        }
        _ => None,
    })
}

/// The id `address` has in its own run: what follows its `#`, or the whole
/// address at the root.
pub(crate) fn local_request_id(address: &str) -> &str {
    address
        .split_once('#')
        .map_or(address, |(_, request_id)| request_id)
}

/// The step a call runs as: `<turn step>/<index>`, so a child run it starts
/// is `<run>/<turn step>/<index>`.
pub fn call_step_id(turn_step: &str, index: u32) -> String {
    format!("{turn_step}/{index}")
}

/// The step setup names for every call a turn or script makes to `target`
/// as its `calls` declare it: `<turn step>/@<skill>#<method>`, escaped to
/// stay one segment of an address. Setup names it before any call is made,
/// and a call of that skill takes the account chosen for a use under it
/// (`RunAuthority::for_call`).
pub(crate) fn declared_call_step_id(turn_step: &str, target: &runx_parser::SkillTarget) -> String {
    let declared = match &target.method {
        Some(method) => format!("{}#{method}", target.skill),
        None => target.skill.clone(),
    };
    let mut step = format!("{turn_step}/@");
    for character in declared.chars() {
        match character {
            '%' => step.push_str("%25"),
            '/' => step.push_str("%2F"),
            '#' => step.push_str("%23"),
            other => step.push(other),
        }
    }
    step
}

/// Whether `step_id` is the step a call runs as ([`call_step_id`]), whose
/// calls are that call's own, as a script's are: a step of a run holds no
/// `/`.
pub(crate) fn is_call_step(step_id: &str) -> bool {
    step_id.contains('/')
}

/// A call's output as its record holds it: a field a project artifact holds
/// is that artifact's alone, so the record keeps its place and not its value,
/// and a packet's envelope everything but its data.
pub(super) fn held_by_reference(
    contract: &JsonObject,
    artifact_outputs: &BTreeSet<String>,
    outputs: &[RunCallOutput],
) -> JsonObject {
    if outputs.is_empty() {
        return contract.clone();
    }
    let referenced = outputs
        .iter()
        .map(|part| part.output.as_str())
        .collect::<BTreeSet<_>>();
    contract
        .iter()
        .map(|(name, value)| {
            let held = if referenced.contains(name.as_str()) {
                match value {
                    JsonValue::Object(envelope) if artifact_outputs.contains(name) => {
                        let mut envelope: JsonObject = envelope
                            .iter()
                            .filter(|(field, _)| field.as_str() != "data")
                            .map(|(field, value)| (field.clone(), value.clone()))
                            .collect();
                        envelope.insert("data".to_owned(), JsonValue::Null);
                        JsonValue::Object(envelope)
                    }
                    _ => JsonValue::Null,
                }
            } else {
                value.clone()
            };
            (name.clone(), held)
        })
        .collect()
}

/// What a call came to, in a line, as the call says it: a core tool's own
/// summary of its output, or what an operation's result `said`, as runx's
/// own commands answer.
fn call_line(target: &CallTarget, contract: &JsonObject) -> Option<String> {
    match target {
        CallTarget::Tool { tool } => crate::tools::native::line(tool.as_str(), contract),
        CallTarget::Operation { .. } => match contract
            .get("provider_operation")
            .and_then(crate::output_contract::artifact_data)
            .and_then(JsonValue::as_object)
            .and_then(|packet| packet.get("result"))
            .and_then(JsonValue::as_object)
            .and_then(|result| result.get("said"))
        {
            Some(JsonValue::String(said)) => Some(said.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// Put back into a replayed call's output each field its artifact holds, read
/// from the artifact: it was durable before the record named it.
fn read_held(
    store: &impl Source,
    run: &mut StepRun,
    outputs: &[RunCallOutput],
) -> Result<(), RunRecordError> {
    read_held_into(store, &mut run.contract, &run.artifact_outputs, outputs).map_err(|reason| {
        RunRecordError::Invalid {
            run_id: run.step_id.clone(),
            reason,
        }
    })
}

/// Put back into `contract`, a call's output as its record holds it, each
/// field its artifact holds, read from the artifact.
fn read_held_into(
    store: &impl Source,
    contract: &mut JsonObject,
    artifact_outputs: &BTreeSet<String>,
    outputs: &[RunCallOutput],
) -> Result<(), String> {
    if outputs.is_empty() {
        return Ok(());
    }
    let artifacts = store
        .store()
        .project_dir()
        .join(crate::paths::ARTIFACTS_DIR);
    for part in outputs {
        let name = part.output.as_str();
        let value = crate::services::read_json_artifact(&artifacts, &part.artifact)
            .map_err(|reason| format!("reading the artifact that holds output {name}: {reason}"))?;
        match contract.get_mut(name) {
            Some(JsonValue::Object(envelope)) if artifact_outputs.contains(name) => {
                envelope.insert("data".to_owned(), value);
            }
            _ => {
                contract.insert(name.to_owned(), value);
            }
        }
    }
    Ok(())
}

/// How a step's run reads the receipts below it.
#[derive(Clone, Copy)]
enum Nested {
    /// Each one, as a call's run is read, with its step.
    Read,
    /// None until its run seals, as a replayed step's.
    AtTheSeal,
}

fn step_run(
    store: &impl Source,
    event: StepEvent,
    nested: Nested,
) -> Result<StepRun, RunRecordError> {
    let record: RecordedStep = store.blob_json(&event.record)?;
    let (nested_receipts, recorded_nested) = match nested {
        Nested::Read => (
            event
                .nested
                .iter()
                .map(|digest| store.blob_json(digest))
                .collect::<Result<_, _>>()?,
            Vec::new(),
        ),
        Nested::AtTheSeal => (Vec::new(), event.nested),
    };
    Ok(StepRun {
        step_id: event.step_id,
        attempt: event.attempt,
        skill: record.skill,
        method: record.method,
        contract: record.contract,
        artifact_outputs: record.artifact_outputs,
        ephemeral_contract: Default::default(),
        outcome: record.outcome,
        usage: record.usage,
        receipt: store.blob_json(&event.receipt)?,
        nested_receipts,
        recorded_nested,
        refusal: None,
        declined: record.declined.map(NoEvent::no),
        failure: None,
        admission_witness: record.admission_witness,
        settlement: None,
        labels: record.labels,
        input_digest: record.input_digest,
        operation_read_identity: record.operation_read_identity,
    })
}

/// Every request a paused run waits on, each by its address: where its step
/// is held, following the child runs workflow steps hold; and at an agent turn,
/// what each call of the turn waits on, following the child runs skill calls
/// started. Empty unless the run is paused: once a host has answered, the
/// run waits on its own continuation, not on the host.
pub(crate) fn waiting_requests(
    store: &impl Source,
    run_id: &str,
) -> Result<Vec<PendingRequest>, RunRecordError> {
    waiting_in(&Tails(store), run_id)
}

/// What run `run_id` waits on, where `holds` says each run of its tree
/// stands.
fn waiting_in(holds: &impl Holds, run_id: &str) -> Result<Vec<PendingRequest>, RunRecordError> {
    let mut waiting = Vec::new();
    collect_waiting(holds, run_id, &mut waiting)?;
    Ok(waiting)
}

fn collect_waiting(
    holds: &impl Holds,
    run_id: &str,
    waiting: &mut Vec<PendingRequest>,
) -> Result<(), RunRecordError> {
    let Some(held) = held_in(holds, run_id)? else {
        return Ok(());
    };
    push_waiting(waiting, held.request);
    // A step that makes calls, an agent's turn or a script, waits on every
    // call of its that waits, each listed once, as its hold or its turn's
    // latest call names them.
    for call in held.waiting {
        match call {
            WaitingCallEvent::Request {
                request_id,
                request,
                digest,
                changes,
                ..
            } => push_waiting(
                waiting,
                PendingRequest {
                    id: request_id,
                    value: holds.store().blob_json(&request)?,
                    digest,
                    changes,
                },
            ),
            WaitingCallEvent::Child { run_id, .. } => collect_waiting(holds, &run_id, waiting)?,
        }
    }
    Ok(())
}

/// List `request` once: a step held on one of its calls' requests names it
/// twice, as its hold and as its call's, and the call's says whether it
/// takes changes.
fn push_waiting(waiting: &mut Vec<PendingRequest>, request: PendingRequest) {
    match waiting.iter_mut().find(|known| known.id == request.id) {
        Some(known) => known.changes |= request.changes,
        None => waiting.push(request),
    }
}

/// A setup binding, and where the run's tree stood when it was decided.
struct SetupBinding {
    standing: u64,
    event: RunEvent,
}

/// Where a run's step is held: the request it waits on, at a step that makes
/// calls those that still wait, and at a bounded retry when it's due.
pub(super) struct Held {
    pub(super) request: PendingRequest,
    waiting: Vec<WaitingCallEvent>,
    pub(super) retry_due: Option<chrono::DateTime<chrono::Utc>>,
}

/// Where a run's latest standing event leaves it, as finding what it's held
/// on reads it.
#[derive(Clone, Default)]
enum Stands {
    /// Binding its setup.
    Setup(SetupRequest),
    /// Held at a step's attempt, by the hold committed at `at`.
    Held {
        step_id: String,
        attempt: u32,
        hold: HoldEvent,
        at: u64,
    },
    /// Neither: running, ended, or not recorded.
    #[default]
    Unheld,
}

impl Stands {
    /// Where `recorded` leaves its run; none for an event that leaves it
    /// standing still.
    fn of(recorded: &Recorded<RunEvent>) -> Option<Self> {
        if stands_still(&recorded.event) {
            return None;
        }
        Some(match &recorded.event {
            RunEvent::Started(started) => started.setup.clone().map_or(Self::Unheld, Self::Setup),
            RunEvent::SetupChanged(setup) => Self::Setup(setup.clone()),
            RunEvent::Suspended(suspended) => Self::Held {
                step_id: suspended.step_id.clone(),
                attempt: suspended.attempt,
                hold: suspended.hold.clone(),
                at: recorded.sequence,
            },
            _ => Self::Unheld,
        })
    }
}

/// A step held on a request, as its hold recorded it at `at`.
struct HeldStep<'a> {
    run_id: &'a str,
    step_id: &'a str,
    attempt: u32,
    request_id: &'a str,
    at: u64,
}

/// Fold `call` into the calls of its step that still wait, by index: a
/// call waits as its latest event leaves it.
fn still_waits(waiting: &mut BTreeMap<u32, WaitingCallEvent>, call: &CallEvent) {
    match WaitingCallEvent::of(call.index, &call.outcome) {
        Some(waits) => {
            waiting.insert(call.index, waits);
        }
        None => {
            waiting.remove(&call.index);
        }
    }
}

/// What finding where a run is held reads: where each run of its tree
/// stands, and which calls of a held step still wait, each as its latest
/// event leaves it. A reader reads both from each stream's tail; a driver's
/// log answers from what it folded, so a driver reads each stream of its
/// run once.
trait Holds {
    type Store: Source;
    fn store(&self) -> &Self::Store;
    fn stands(&self, run_id: &str) -> Result<Stands, RunRecordError>;
    /// The calls of `step` that still wait, given those its hold `listed`.
    fn calls_waiting(
        &self,
        step: &HeldStep<'_>,
        listed: Vec<WaitingCallEvent>,
    ) -> Result<Vec<WaitingCallEvent>, RunRecordError>;
}

/// A store's streams, each read from its tail where the store reads.
struct Tails<'a, S>(&'a S);

impl<S: Source> Holds for Tails<'_, S> {
    type Store = S;

    fn store(&self) -> &S {
        self.0
    }

    fn stands(&self, run_id: &str) -> Result<Stands, RunRecordError> {
        Ok(standing_event(self.0, run_id)?
            .and_then(|latest| Stands::of(&latest))
            .unwrap_or_default())
    }

    /// The hold's list, while nothing of the step's came after it; a turn's
    /// latest call, which names what the turn waits on now; and otherwise
    /// the step's calls, read whole, as when an answer reached a script
    /// between its calls and its hold wasn't recorded again.
    fn calls_waiting(
        &self,
        step: &HeldStep<'_>,
        listed: Vec<WaitingCallEvent>,
    ) -> Result<Vec<WaitingCallEvent>, RunRecordError> {
        let key = calls_key(step.run_id, step.step_id, step.attempt);
        let Some(latest) = self.0.latest::<RunEvent>(&key)? else {
            return Ok(listed);
        };
        if latest.sequence < step.at {
            return Ok(listed);
        }
        match latest.event {
            RunEvent::Call(call)
                if call
                    .turn
                    .as_ref()
                    .is_some_and(|turn| turn.request_id == step.request_id) =>
            {
                Ok(call.waiting)
            }
            _ => {
                let mut waiting = BTreeMap::new();
                for recorded in self.0.read_stream::<RunEvent>(&key)? {
                    if let RunEvent::Call(call) = &recorded.event {
                        still_waits(&mut waiting, call);
                    }
                }
                Ok(waiting.into_values().collect())
            }
        }
    }
}

/// A driver's log says where each run of its tree stands from what it and
/// its child logs folded.
impl Holds for RunLog {
    type Store = Arc<KernelStore>;

    fn store(&self) -> &Arc<KernelStore> {
        &self.0.store
    }

    fn stands(&self, run_id: &str) -> Result<Stands, RunRecordError> {
        let log = self.log_of(run_id)?;
        log.with_record(|_| ())?;
        Ok(log.kept().stands.clone())
    }

    /// What the step's calls the log folded leave waiting.
    fn calls_waiting(
        &self,
        step: &HeldStep<'_>,
        _listed: Vec<WaitingCallEvent>,
    ) -> Result<Vec<WaitingCallEvent>, RunRecordError> {
        self.log_of(step.run_id)?
            .kept_calls(step.step_id, step.attempt, |calls| {
                calls.waiting.values().cloned().collect()
            })
    }
}

/// Where `run_id` is held, as a reader of `store` finds it.
fn held(store: &impl Source, run_id: &str) -> Result<Option<Held>, RunRecordError> {
    held_in(&Tails(store), run_id)
}

/// Where `run_id` is held, following the child runs workflow steps hold down to
/// the step that asked, where `holds` says each run stands.
fn held_in(holds: &impl Holds, run_id: &str) -> Result<Option<Held>, RunRecordError> {
    let store = holds.store();
    let mut current = run_id.to_owned();
    loop {
        let (step_id, attempt, hold, at) = match holds.stands(&current)? {
            Stands::Setup(setup) => {
                return Ok(Some(Held {
                    request: setup.read(store)?,
                    waiting: Vec::new(),
                    retry_due: None,
                }));
            }
            Stands::Held {
                step_id,
                attempt,
                hold,
                at,
            } => (step_id, attempt, hold, at),
            Stands::Unheld => return Ok(None),
        };
        // A step waiting on a retry or a claim has made no call that waits.
        let (request_id, request, digest, waiting, retry_due, changes) = match hold {
            HoldEvent::Request {
                request_id,
                request,
                digest,
                waiting,
                changes,
            } => {
                // A step's calls can move after its hold: a turn's come
                // after it, and an answer reaches a script between its calls.
                let waiting = holds.calls_waiting(
                    &HeldStep {
                        run_id: &current,
                        step_id: &step_id,
                        attempt,
                        request_id: &request_id,
                        at,
                    },
                    waiting,
                )?;
                (request_id, request, digest, waiting, None, changes)
            }
            HoldEvent::Retry {
                request_id,
                request,
                digest,
                due_at,
            } => (
                request_id,
                request,
                digest,
                Vec::new(),
                Some(retry_due(due_at.as_deref())),
                false,
            ),
            HoldEvent::Claimed {
                request_id,
                request,
                digest,
                ..
            } => (request_id, request, digest, Vec::new(), None, false),
            HoldEvent::Child { run_id } => {
                current = run_id;
                continue;
            }
        };
        return Ok(Some(Held {
            request: PendingRequest {
                id: request_id,
                value: store.blob_json(&request)?,
                digest,
                changes,
            },
            waiting,
            retry_due,
        }));
    }
}

/// Which runs to list. Text filters match case-insensitively.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunFilter {
    /// A substring of the run id or the skill.
    pub query: Option<String>,
    /// A substring of the skill.
    pub skill: Option<String>,
    /// `running`, `paused` or `sealed`, or a sealed run's outcome.
    pub state: Option<String>,
    /// Runs started at or after this RFC 3339 instant.
    pub since: Option<String>,
    /// Runs started at or before this RFC 3339 instant.
    pub until: Option<String>,
    /// Runs that last moved at or after this RFC 3339 instant, whenever
    /// they started.
    pub moved_since: Option<String>,
    pub limit: Option<usize>,
}

impl RunFilter {
    /// Whether anything beyond the query narrows the listing.
    #[must_use]
    pub fn has_list_filters(&self) -> bool {
        self.skill.is_some()
            || self.state.is_some()
            || self.since.is_some()
            || self.until.is_some()
            || self.limit.is_some()
    }
}

pub const RUN_LISTING_PROJECTOR_ID: &str = "runx-runtime.run-record.v1";
const DEFAULT_RUN_LIMIT: usize = 50;
const RUN_PAGE: usize = 200;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RunListing {
    pub projector_id: String,
    pub runs: Vec<RunListEntry>,
    /// The runs whose record this runx can't read, each by its id and why.
    pub unreadable: Vec<UnreadableRun>,
}

/// The workspace's top-level runs, most recently advanced first, at the
/// moment `read` reads. A page reads only each run's first and latest
/// events, and only the runs that last moved at or after `since`. A run whose record can't be read, such as one
/// another runx version recorded, is listed as unreadable, and the listing
/// carries on: the skill, state and time filters can't judge it, so only a
/// query on its id selects it, and it counts toward the limit.
pub fn list_runs(
    read: &crate::kernel::store::Read<'_>,
    env: &std::collections::BTreeMap<String, String>,
    cwd: &std::path::Path,
    filter: &RunFilter,
) -> Result<RunListing, RunRecordError> {
    let paths = crate::paths::RunxPaths::resolve(env, cwd);
    let lower = |value: &Option<String>| {
        value
            .as_ref()
            .map(|value| value.trim().to_lowercase())
            .filter(|value| !value.is_empty())
    };
    let instant = |field: &'static str, value: &Option<String>| {
        value
            .as_ref()
            .map(|value| {
                crate::receipts::archive::Timestamp::parse(value.trim()).ok_or_else(|| {
                    RunRecordError::InvalidFilter {
                        field,
                        value: value.clone(),
                    }
                })
            })
            .transpose()
    };
    let query = lower(&filter.query);
    let skill = lower(&filter.skill);
    let state = lower(&filter.state);
    let since = instant("since", &filter.since)?;
    let until = instant("until", &filter.until)?;
    instant("moved_since", &filter.moved_since)?;
    // No run that last moved before `since` can match, since one started at
    // or after it moved since too, and none that last moved before
    // `moved_since`: the store reads only the heads since the later of them.
    let moved_since = [&filter.since, &filter.moved_since]
        .into_iter()
        .filter_map(|bound| crate::time::millis_of(bound.as_deref()?.trim()))
        .max();
    let scanned_back_to = moved_since.map(crate::time::iso8601_from_unix_millis);
    let limit = filter.limit.unwrap_or(DEFAULT_RUN_LIMIT);
    // A run that's paused, running or stopped hasn't sealed: the store's
    // index of open runs holds every one of them.
    let open = state
        .as_deref()
        .is_some_and(|state| matches!(state, "paused" | "running" | "stopped"));
    let moved = match scanned_back_to.as_deref() {
        Some(at) if !open => Some(read.moved_since::<RunEvent>(at)?),
        _ => None,
    };
    let mut runs = Vec::new();
    let mut unreadable = Vec::new();
    let mut cursor: Option<Head> = None;
    while runs.len() + unreadable.len() < limit {
        let (heads, exhausted) = if open {
            let mut heads = read.open_run_heads()?;
            heads.reverse();
            (heads, true)
        } else {
            // Child runs share the kind; they are listed through their parent.
            let heads =
                read.recent_heads::<RunEvent>(cursor.as_ref(), RUN_PAGE, moved.as_ref(), true)?;
            let exhausted = heads.len() < RUN_PAGE;
            (heads, exhausted)
        };
        for head in heads {
            cursor = Some(head.clone());
            // A writer stamps its time before it takes the write lock, so a
            // head committed later can say an earlier time: one that last
            // moved before the bound is passed over, not taken as the end.
            if moved_since.is_some_and(|since| {
                crate::time::millis_of(&head.updated_at).is_some_and(|updated| updated < since)
            }) {
                continue;
            }
            let summary = match standing::listed_in(read, &paths, &head.key) {
                Ok(Some(summary)) => summary,
                Ok(None) => continue,
                Err(error) if unreadable_record(&error) => {
                    let selected = skill.is_none()
                        && state.is_none()
                        && since.is_none()
                        && until.is_none()
                        && query
                            .as_ref()
                            .is_none_or(|query| head.key.to_lowercase().contains(query));
                    if selected {
                        unreadable.push(UnreadableRun {
                            run_id: head.key.as_str().into(),
                            updated_at: head.updated_at.as_str().into(),
                            reason: error.to_string().into(),
                        });
                        if runs.len() + unreadable.len() == limit {
                            break;
                        }
                    }
                    continue;
                }
                Err(error) => return Err(error),
            };
            let started = crate::receipts::archive::Timestamp::parse(&summary.created_at);
            let matches = query.as_ref().is_none_or(|query| {
                summary.run_id.to_lowercase().contains(query)
                    || summary.skill.to_lowercase().contains(query)
            }) && skill
                .as_ref()
                .is_none_or(|skill| summary.skill.to_lowercase().contains(skill))
                && state.as_ref().is_none_or(|state| {
                    summary.state.label() == state
                        || summary
                            .outcome
                            .as_ref()
                            .is_some_and(|outcome| outcome.label() == state)
                })
                && since.is_none_or(|since| started.is_some_and(|started| started >= since))
                && until.is_none_or(|until| started.is_some_and(|started| started <= until));
            if matches {
                runs.push(summary);
                if runs.len() + unreadable.len() == limit {
                    break;
                }
            }
        }
        if exhausted {
            break;
        }
    }
    Ok(listing(runs, unreadable))
}

fn listing(runs: Vec<RunListEntry>, unreadable: Vec<UnreadableRun>) -> RunListing {
    RunListing {
        projector_id: RUN_LISTING_PROJECTOR_ID.to_owned(),
        runs,
        unreadable,
    }
}

/// Whether `error` is this one run's record, which the listing reports and
/// passes over: an event that doesn't decode, a broken chain or blob, or an
/// invalid record. Anything else is the store's, and stops the listing.
fn unreadable_record(error: &RunRecordError) -> bool {
    matches!(
        error,
        RunRecordError::Invalid { .. }
            | RunRecordError::Store(
                KernelStoreError::Codec(_)
                    | KernelStoreError::Integrity { .. }
                    | KernelStoreError::BlobIntegrity { .. }
            )
    )
}

/// A paused run: what `runx resume` reloads, and what it waits on.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PausedRun {
    pub run_id: String,
    pub skill: String,
    pub skill_path: String,
    pub method: String,
    pub package_digest: String,
    pub closure_digest: String,
    /// The `runx/<name>` its package bound as when it started, when it was a
    /// skill this runx bundles.
    pub bundled: Option<String>,
    /// The registry reference the run buys, when it is a purchase.
    pub purchase: Option<String>,
    pub waiting: Vec<PendingRequest>,
}

pub fn paused_run(
    env: &std::collections::BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
) -> Result<Option<PausedRun>, RunRecordError> {
    let store = KernelStore::for_project(&crate::paths::RunxPaths::resolve(env, cwd))?;
    let run_id = validate_run_id(run_id)?;
    // A run is paused when its own latest event leaves it waiting, even when
    // nothing it waits on needs a host: a child that sealed before its parent
    // step was recorded is taken further by the next continuation.
    let paused = standing_event(&store, run_id)?
        .is_some_and(|latest| standing(&latest.event).0 == RunState::Paused);
    if !paused {
        return Ok(None);
    }
    let Some(first) = store.first::<RunEvent>(run_id)? else {
        return Ok(None);
    };
    let RunEvent::Started(started) = first.event else {
        return Ok(None);
    };
    Ok(Some(PausedRun {
        run_id: run_id.to_owned(),
        skill: started.skill,
        skill_path: started.skill_path,
        method: started.method,
        package_digest: started.package_digest,
        closure_digest: started.closure_digest,
        bundled: started.bundled,
        purchase: started.purchase,
        waiting: waiting_requests(&store, run_id)?,
    }))
}

/// A run's row in a listing, from how it stands.
fn list_entry(standing: RunStanding) -> RunListEntry {
    let RunStanding {
        run,
        pending_request_id,
        ..
    } = standing;
    RunListEntry {
        run_id: run.run_id,
        skill: run.skill,
        method: run.method,
        state: run.state,
        outcome: run.outcome,
        why: run.why,
        pending_request_id: pending_request_id.map(Into::into),
        receipt_id: run.receipt_id,
        created_at: run.created_at,
        updated_at: run.updated_at,
    }
}

/// A started evaluation run in a store of its own, for unit tests.
#[cfg(test)]
pub(crate) fn scratch_log(run_id: &str) -> (tempfile::TempDir, RunLog) {
    let root = tempfile::tempdir().unwrap_or_else(|error| unreachable!("tempdir: {error}"));
    let log = KernelStore::open(root.path())
        .map_err(RunRecordError::from)
        .and_then(|store| {
            RunLog::evaluation(
                store,
                run_id,
                "unit-test",
                "unit-test",
                "default",
                "2026-07-24T00:00:00Z",
            )
        })
        .unwrap_or_else(|error| unreachable!("scratch run log: {error}"));
    (root, log)
}

#[cfg(test)]
mod tests;
