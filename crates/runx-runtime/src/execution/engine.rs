// Module rationale: RuntimeOptions, checkpoint resume, and
// the public engine surface are audited as one unit.
//! The act engine for runx: the single admit -> execute -> seal path every run
//! takes. A standalone skill is a one-act plan and a workflow a multi-act plan;
//! both run through this one engine.
//!
//! The public surface lives here: [`Runtime`], [`RuntimeOptions`], [`StepRun`]
//! and [`WorkflowRun`]. Every run records into its own stream
//! ([`super::run_record`]) and continues from it. The internal state machine
//! and the per-step execution helpers live in private submodules.

use crate::kernel::store::Source as _;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use runx_contracts::{JsonObject, JsonValue, Receipt, RunOutcome, SealReason};
use runx_core::state_machine::{SequentialWorkflow, StepAdmissionWitness, WorkflowState};
use runx_parser::Workflow;
use serde::{Deserialize, Serialize};

use super::run_record::{RunLog, RunRecord};
use crate::RuntimeError;
use crate::adapter::{
    EphemeralValue, InvocationDiagnostics, InvocationOutput, InvocationStatus, SkillAdapter,
};
use crate::effects::RuntimeEffectRegistry;
use crate::host::Host;
use crate::lifecycle::LifecycleEvent;
use crate::receipts::signing::strip_receipt_signing_env;
use crate::receipts::{
    RunScope, RuntimeReceiptSignatureConfig, RuntimeReceiptSignaturePolicy, WorkflowEnding,
    workflow_receipt_with_ending,
};

mod admission;
mod bounded;
mod call_pool;
mod call_stops;
mod dispatch;
pub(crate) mod floor;
pub(crate) mod input_digest;
mod receipt_budget;
mod step_handlers;
mod steps;
pub mod turn;
pub(crate) mod wall;

pub(crate) use admission::declared_operations_refusal;
pub(crate) use call_pool::CallPool;
pub use call_stops::CallCancel;
pub(crate) use call_stops::{CallStop, CallStops, CallWork};
pub(crate) use receipt_budget::{ReceiptTally, child_depth, tree_holds_child};
pub use step_handlers::{StatedTrust, state_trust};
pub(crate) use step_handlers::{TurnAsk, ask_turn, read_now};
use steps::WorkflowExecution;

pub const RUNX_RUN_ID_ENV: &str = "RUNX_RUN_ID";

/// The digest of `env` as its workspace gives it, without what a run adds to
/// its skill's environment for itself alone: its id and its prepared
/// context. No package a run binds and no weighing of a workspace's skills
/// reads those, so what this process holds for an environment is held across
/// its runs, never once for each run, and by the digest alone, so no value of
/// the environment is kept with it.
pub(crate) fn workspace_env_digest(env: &std::collections::BTreeMap<String, String>) -> [u8; 32] {
    use sha2::Digest as _;
    const RUN_ONLY: [&str; 3] = [
        RUNX_RUN_ID_ENV,
        super::prepared_skill::PREPARED_CONTEXT_DIGEST_ENV,
        super::prepared_skill::PREPARED_ARTIFACT_GUARDS_ENV,
    ];
    let mut digest = sha2::Sha256::new();
    for (key, value) in env
        .iter()
        .filter(|(key, _)| !RUN_ONLY.contains(&key.as_str()))
    {
        for part in [key, value] {
            digest.update((part.len() as u64).to_le_bytes());
            digest.update(part.as_bytes());
        }
    }
    digest.finalize().into()
}

/// One crash model for workflow steps and turn calls: what reaches the world
/// (an operation, a native tool, a trusted host process) is claimed before it
/// runs, so one that never settles waits on its retry instead of running
/// again unseen. A safe read ([`safe_read`]) runs again with nobody asked: a
/// call's claim names no retry, and a fixed step's isn't claimed. Worker
/// compute reaches nothing and simply runs again.
pub(crate) fn reaches_world(kind: &runx_parser::StepKind) -> bool {
    use runx_parser::{StepKind, ToolTarget};
    matches!(
        kind,
        StepKind::Operation(_) | StepKind::Tool(ToolTarget::Named(_) | ToolTarget::Process(_))
    )
}

/// Whether `step` with its inputs only reads: a native tool that changes
/// nothing, or a connector operation its connector declares a read and that
/// costs nothing. Anything else may change something, a skill's child run
/// and a process included.
pub(crate) fn only_reads(
    step: &runx_parser::WorkflowStep,
    workflow_dir: &Path,
    env: &std::collections::BTreeMap<String, String>,
) -> bool {
    use runx_parser::{StepKind, ToolTarget};
    match &step.kind {
        StepKind::Tool(ToolTarget::Named(tool)) => crate::tools::native::only_reads(tool),
        StepKind::Operation(target) => {
            crate::kernel::operation::operation_reads(target, &step.inputs, env, workflow_dir)
        }
        _ => false,
    }
}

/// What `step`'s work, claimed before it reaches the world, may leave
/// behind: nothing when it only reads; only its package's own store state
/// when it's an operation the store implements, which the approval floor
/// exempts; otherwise a change or a charge in the world.
pub(crate) fn leaves(
    step: &runx_parser::WorkflowStep,
    workflow_dir: &Path,
    env: &std::collections::BTreeMap<String, String>,
) -> crate::execution::run_record::Leaves {
    use crate::execution::run_record::Leaves;
    if only_reads(step, workflow_dir, env) {
        return Leaves::Nothing;
    }
    match &step.kind {
        runx_parser::StepKind::Operation(target)
            if crate::kernel::operation::operation_write(
                target,
                &step.inputs,
                env,
                workflow_dir,
            )
            .is_ok_and(|write| write.is_some_and(|write| write.store)) =>
        {
            Leaves::OwnState
        }
        _ => Leaves::World,
    }
}

/// Whether `step` with its inputs is a safe read (D33): a native tool that
/// only reads, in runx's own process, or an operation that is a safe read by
/// [`crate::kernel::operation::safe_read`]. A crash that leaves one
/// unsettled reruns it with nobody asked, as it does worker compute. Any
/// other step that reaches the world follows custody: it is claimed, and
/// waits on its retry.
pub(crate) fn safe_read(
    step: &runx_parser::WorkflowStep,
    workflow_dir: &Path,
    env: &std::collections::BTreeMap<String, String>,
) -> bool {
    use runx_parser::{StepKind, ToolTarget};
    match &step.kind {
        StepKind::Tool(ToolTarget::Named(tool)) => crate::tools::native::safe_read(tool),
        StepKind::Operation(target) => {
            crate::kernel::operation::operation_safe_read(target, &step.inputs, env, workflow_dir)
        }
        _ => false,
    }
}

/// How durable a claim is before it reaches the world: ordered for one that
/// `links` its act's attempts, whose attempt the effect ledger records
/// durably after the claim and before the provider, syncing the claim with
/// it; durable for anything else, whose claim is the last record before the
/// world.
pub(crate) fn claim_durability(links: bool) -> crate::kernel::store::Durability {
    if links {
        crate::kernel::store::Durability::Ordered
    } else {
        crate::kernel::store::Durability::Durable
    }
}

/// Whether a claim of `step` links each attempt its act makes to it: an
/// operation always kept in custody, whose attempt commits its link
/// (run-across-upgrades.md §3, "The link"). Its claim says so, so a runx
/// that reads it later never takes a claim made without links as one that
/// made no attempt.
pub(crate) fn claim_links(
    step: &runx_parser::WorkflowStep,
    workflow_dir: &Path,
    env: &std::collections::BTreeMap<String, String>,
) -> bool {
    matches!(
        &step.kind,
        runx_parser::StepKind::Operation(target)
            if crate::kernel::operation::operation_kept_in_custody(
                target,
                &step.inputs,
                env,
                workflow_dir,
            )
    )
}

/// The request a claimed step that never settled waits on, once nothing
/// its act's evidence holds settles it. A person answers it: `{"retry":
/// true}` runs it again with the same input, which for one that can't be
/// sent again unseen is their saying it didn't take effect, and `{"retry":
/// false}` leaves it failed, its act as custody holds it. Neither closes the
/// run.
pub(crate) fn unsettled_retry(
    id: String,
    what: &str,
    resend: runx_contracts::RetryResend,
) -> runx_contracts::ResolutionRequest {
    let reason = match resend {
        runx_contracts::RetryResend::Safe => format!(
            "{what} has not settled and may have run; answer {{\"retry\": true}} to run it again with the same input, or {{\"retry\": false}} to leave it failed"
        ),
        runx_contracts::RetryResend::Unsafe => format!(
            "{what} has not settled and may have run, and sending it again could repeat its effect; check what it did, then answer {{\"retry\": true}} if it didn't take effect, to send it again under the same key, or {{\"retry\": false}} to leave it failed"
        ),
    };
    runx_contracts::ResolutionRequest::Retry {
        id: id.into(),
        reason: reason.into(),
        retry_after_seconds: 0,
        resend,
    }
}

/// What a person's answer to a call's or a step's retry says: `true` runs
/// it again, `false` leaves it failed; none for anything else.
pub(crate) fn retry_answer(value: &runx_contracts::JsonValue) -> Option<bool> {
    match value.as_object() {
        Some(answer) if answer.len() == 1 => answer
            .get("retry")
            .and_then(runx_contracts::JsonValue::as_bool),
        _ => None,
    }
}

/// Whether a step that reaches the world can be sent again if it never
/// settles, decided before it runs so its retry says so even after a crash:
/// a core tool that resends safely, or an operation every connector that may
/// serve it resends safely. A process, and anything runx cannot resolve
/// here, cannot.
pub(crate) fn resend_of(
    step: &runx_parser::WorkflowStep,
    workflow_dir: &Path,
    env: &std::collections::BTreeMap<String, String>,
) -> runx_contracts::RetryResend {
    use runx_parser::{StepKind, ToolTarget};
    let safe = match &step.kind {
        StepKind::Tool(ToolTarget::Named(tool)) => crate::tools::native::resends_safely(tool),
        StepKind::Operation(target) => operation_resends(step, target, workflow_dir, env),
        _ => false,
    };
    if safe {
        runx_contracts::RetryResend::Safe
    } else {
        runx_contracts::RetryResend::Unsafe
    }
}

fn operation_resends(
    step: &runx_parser::WorkflowStep,
    target: &runx_parser::OperationStepTarget,
    workflow_dir: &Path,
    env: &std::collections::BTreeMap<String, String>,
) -> bool {
    let (Some(operation), Ok(scope)) = (
        target.operation.as_ref(),
        crate::kernel::connectors::ConnectorScope::of_operation(
            target,
            workflow_dir,
            &crate::paths::RunxPaths::resolve(env, workflow_dir),
        ),
    ) else {
        return false;
    };
    let connectors = match target.declared.as_ref() {
        Some(declared) => declared.references(&target.requirement),
        None => vec![target.requirement.as_str()],
    };
    !connectors.is_empty()
        && connectors.iter().all(|id| {
            scope.connector(id).is_ok_and(|connector| {
                connector
                    .manifest
                    .operations
                    .iter()
                    .find(|(name, _)| name.as_str() == operation.as_str())
                    .is_some_and(|(_, operation)| {
                        crate::kernel::operation::resends_safely(
                            &connector.manifest,
                            operation,
                            step.retry_unknown_outcomes,
                        )
                    })
            })
        })
}

/// Why a child run started at `step`, a step of this run or a call of one,
/// is refused for how deep it would nest: deeper than the run's delegation
/// lets child runs, or so deep that its receipts would pass what a receipt
/// tree holds. The second bounds every run alike: each verifier holds a
/// tree to it, so no setting raises it.
pub(crate) fn child_depth_refusal(options: &RuntimeOptions, step: &str) -> Option<String> {
    let delegated = options
        .run_authority
        .as_ref()
        .and_then(|authority| authority.max_child_depth);
    if let Some(limit) = delegated.filter(|limit| options.run.depth() + 1 > *limit) {
        return Some(format!(
            "the run's delegation lets child runs nest at most {limit} deep"
        ));
    }
    let depth = receipt_budget::child_depth(options.run.receipt_depth(), step.split('/').count());
    (!receipt_budget::tree_holds_child(depth)).then(|| {
        format!(
            "a run's receipt tree holds {} levels, and this child run's receipts would pass them",
            runx_contracts::MAX_RECEIPT_TREE_DEPTH
        )
    })
}

/// Where a run reads the time it observes something happen: the system
/// clock, or one instant a test or test replay pins so its receipts are
/// reproducible.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum RunClock {
    #[default]
    System,
    Fixed(String),
}

impl RunClock {
    /// The time now, as the run observes it.
    #[must_use]
    pub fn now(&self) -> String {
        match self {
            Self::System => crate::time::now_iso8601(),
            Self::Fixed(at) => at.clone(),
        }
    }

    /// The time now in milliseconds since the epoch, as a script's
    /// `ctx.now()` reads it; none for a pinned instant that isn't a time.
    #[must_use]
    pub fn now_millis(&self) -> Option<i64> {
        match self {
            Self::System => Some(crate::time::now_millis()),
            Self::Fixed(at) => crate::time::millis_of(at),
        }
    }
}

#[derive(Clone, Debug)]
pub struct RuntimeOptions {
    pub current_context: Vec<runx_contracts::ContextEntry>,
    pub historical_context: Vec<runx_contracts::ContextEntry>,
    pub run_authority: Option<crate::RunAuthority>,
    /// When the run observes each act it seals and records.
    pub clock: RunClock,
    pub env: BTreeMap<String, String>,
    pub(crate) input_paths: crate::services::InputPaths,
    pub receipt_signature: RuntimeReceiptSignatureConfig,
    pub effects: RuntimeEffectRegistry,
    /// The run this runtime executes, and the stream it records into.
    pub run: RunLog,
    /// The stops of the calls the run and its child runs are executing, by
    /// address, through which their host cancels one: its session's, when
    /// it's worked as one.
    pub(crate) call_stops: std::sync::Arc<CallStops>,
    /// The packages a bound run admitted, which it executes; none for a
    /// runtime no binding made (a test replay reads packages as they are).
    pub(crate) packages: Option<crate::skill_package::AdmittedPackages>,
    /// The packages from the root run's to this child run's own, as each
    /// child step reached its package. Empty for a root run, whose package is
    /// the one its steps run from.
    pub(crate) chain: Vec<crate::identity::ChainLink>,
    /// What the run reads once and holds for the rest of it.
    pub(crate) reads: RunReads,
    /// The person's standing rules where the run works (memory-scope.md):
    /// read when its root run starts, under the root's authority, and held
    /// for its life, its child runs' too. Every turn of it is given them,
    /// beside the instruction files, but for a stream whose rules the turn's
    /// own step recalled.
    pub(crate) rules: Vec<runx_contracts::ContextEntry>,
    /// Why the run exists, in the person's words (`run_goal`): read when its
    /// root run starts and held for its life, its child runs' too, and given
    /// to every turn of it.
    pub(crate) goal: Option<runx_contracts::ContextEntry>,
    /// The workspace the run runs in, whose id `$run.workspace_id` reads; a
    /// child run runs in its parent's. None for a runtime no workspace's run
    /// made, as a test replay.
    pub(crate) workspace: Option<crate::paths::RunxPaths>,
    /// The host's resource policy: the most calls a run may have executing at
    /// once, which an authority's `max_concurrency` is narrowed to and which
    /// applies when it states none. A child run runs under its parent's.
    pub max_concurrency: crate::MaxConcurrency,
    /// The host's receipt budget, when it set one (`max.receipts`): the most
    /// receipts a run's tree may hold, its root's included, which each step
    /// and call the run admits draws from, at every depth. A child run draws
    /// from its root's.
    pub max_receipts: Option<usize>,
    /// What the root run's tree has drawn of its receipt budget, shared by
    /// its child runs.
    pub(crate) receipts: std::sync::Arc<receipt_budget::ReceiptTally>,
    /// What the root run's tree has executing at once, which its child runs
    /// draw from too, within its `max_concurrency`.
    pub(crate) pool: std::sync::Arc<call_pool::CallPool>,
    /// Whether this run's caller makes it again as the person asks: a child
    /// run of a skill call a turn's agent made itself. Its own approval then
    /// takes changes while nothing in it has acted (control.md 5c).
    pub(crate) caller_remakes: bool,
}

/// The resource policy of a host whose environment is `env`, as its operator
/// set it: `max.concurrency`, and `max.receipts` when they hold runs to some.
///
/// # Errors
///
/// Returns why any setting's variable doesn't read, so the host refuses to
/// start a run under it, never partway through.
pub(crate) fn host_policy(
    env: &BTreeMap<String, String>,
) -> Result<(crate::MaxConcurrency, Option<usize>), crate::settings::SettingError> {
    use crate::settings::{Count, Number};
    crate::settings::check(env)?;
    let receipts = Number::Receipts
        .read(env)?
        .map(|receipts| usize::try_from(receipts).unwrap_or(usize::MAX));
    Ok((Count::Concurrency.read(env)?, receipts))
}

/// What a run reads once and holds for the rest of it: each package a runtime
/// no binding made reads, the first time a step needs it, as a binding admits
/// its packages before the run starts; and the chain each package's
/// operations call from. A run resolves each package once, whatever its
/// length.
#[derive(Clone, Debug, Default)]
pub(crate) struct RunReads(Arc<Mutex<Reads>>);

#[derive(Debug, Default)]
struct Reads {
    packages: BTreeMap<PathBuf, Arc<crate::LoadedSkillPackage>>,
    chains: BTreeMap<PathBuf, Vec<crate::identity::ChainLink>>,
}

impl RunReads {
    fn reads(&self) -> std::sync::MutexGuard<'_, Reads> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn package(&self, directory: &Path) -> Result<Arc<crate::LoadedSkillPackage>, RuntimeError> {
        if let Some(package) = self.reads().packages.get(directory) {
            return Ok(Arc::clone(package));
        }
        let package = Arc::new(crate::load_validated_skill_package(directory)?);
        Ok(Arc::clone(
            self.reads()
                .packages
                .entry(directory.to_path_buf())
                .or_insert(package),
        ))
    }

    fn chain(
        &self,
        directory: &Path,
        read: impl FnOnce() -> Result<Vec<crate::identity::ChainLink>, RuntimeError>,
    ) -> Result<Vec<crate::identity::ChainLink>, RuntimeError> {
        if let Some(chain) = self.reads().chains.get(directory) {
            return Ok(chain.clone());
        }
        let chain = read()?;
        Ok(self
            .reads()
            .chains
            .entry(directory.to_path_buf())
            .or_insert(chain)
            .clone())
    }
}

impl RuntimeOptions {
    /// Take the workspace's lock, as `mode` says, for a step from
    /// `workflow_dir` that may reach the workspace (`workspace_lock.rs`).
    pub(crate) fn workspace_lock(
        &self,
        workflow_dir: &Path,
        mode: crate::workspace_lock::LockMode,
    ) -> Result<crate::workspace_lock::WorkspaceLock, RuntimeError> {
        let resolved;
        let paths = match &self.workspace {
            Some(paths) => paths,
            None => {
                resolved = crate::paths::RunxPaths::resolve(&self.env, workflow_dir);
                &resolved
            }
        };
        crate::workspace_lock::WorkspaceLock::take(paths, &self.env, mode)
    }

    pub(crate) fn packets<'a>(
        &'a self,
        directory: &'a Path,
    ) -> crate::packet_schemas::PacketSource<'a> {
        use crate::packet_schemas::PacketSource;
        match &self.packages {
            Some(packages) => PacketSource::Bound(packages, directory),
            None => PacketSource::Live(directory),
        }
    }

    /// The package at `directory` the run executes: the one it admitted, or
    /// for a runtime no binding made, the package as the run first read it.
    pub(crate) fn package(
        &self,
        directory: &Path,
    ) -> Result<Arc<crate::LoadedSkillPackage>, RuntimeError> {
        match &self.packages {
            Some(admitted) => admitted.get(directory),
            None => self.reads.package(directory),
        }
    }

    /// Confirm the package at `directory` is, on disk, the one the run
    /// admitted. A process step runs the package's files as they are, not
    /// the run's copy of them, so it runs only while they are unchanged. A
    /// runtime no binding made has nothing to confirm them against.
    pub(crate) fn confirm_on_disk(
        &self,
        directory: &Path,
        step_id: &str,
    ) -> Result<(), RuntimeError> {
        let Some(admitted) = &self.packages else {
            return Ok(());
        };
        let admitted = admitted.get(directory)?;
        let current = crate::load_validated_skill_package(directory)
            .map(|current| current.package.package_digest.clone());
        if current.as_deref().ok() == Some(admitted.package.package_digest.as_str()) {
            return Ok(());
        }
        Err(RuntimeError::failed(
            step_id.to_owned(),
            format!(
                "skill package {} changed since the run admitted it, and a process step runs the package's files as they are",
                directory.display()
            ),
        ))
    }

    /// The chain a step of the package at `directory` calls from: this run's,
    /// or for a root run, its own package as it binds by itself. A workflow a
    /// runtime runs from a directory that holds no package is made from none,
    /// and its chain is empty.
    pub(crate) fn chain_at(
        &self,
        directory: &Path,
    ) -> Result<Vec<crate::identity::ChainLink>, RuntimeError> {
        if !self.chain.is_empty() {
            return Ok(self.chain.clone());
        }
        self.reads.chain(directory, || {
            if self.packages.is_none()
                && crate::skill_package::find_owning_package_root(directory).is_none()
                && !directory.join(runx_parser::PROFILE_FILE).is_file()
            {
                return Ok(Vec::new());
            }
            let package = self.package(directory)?;
            let identity = match self
                .packages
                .as_ref()
                .and_then(|admitted| admitted.identity(&package.package_root))
            {
                Some(identity) => identity.clone(),
                None => crate::identity::skill_identity(&package, &self.env)
                    .map_err(|reason| identity_refused(directory, &reason))?,
            };
            crate::identity::ChainLink::of(&identity, &package)
                .map(|link| vec![link])
                .map_err(|reason| identity_refused(directory, &reason))
        })
    }
}

/// A package whose identity is refused, as the step that would run it.
pub(crate) fn identity_refused(directory: &Path, reason: &str) -> RuntimeError {
    RuntimeError::failed(directory.display().to_string(), reason.to_owned())
}

impl RuntimeOptions {
    /// Options sealing under `receipt_signature`. The environment's signing
    /// variables are dropped: no step sees the key a run seals under.
    #[must_use]
    pub fn new(
        mut env: BTreeMap<String, String>,
        receipt_signature: RuntimeReceiptSignatureConfig,
        run: RunLog,
    ) -> Self {
        strip_receipt_signing_env(&mut env);
        Self {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            clock: RunClock::System,
            env,
            input_paths: crate::services::InputPaths::default(),
            receipt_signature,
            effects: RuntimeEffectRegistry::default(),
            run,
            call_stops: std::sync::Arc::default(),
            packages: None,
            chain: Vec::new(),
            reads: RunReads::default(),
            rules: Vec::new(),
            goal: None,
            workspace: None,
            max_concurrency: crate::settings::Count::Concurrency.default_count(),
            max_receipts: None,
            receipts: std::sync::Arc::default(),
            pool: std::sync::Arc::default(),
            caller_remakes: false,
        }
    }

    #[must_use]
    pub fn signature_policy(&self) -> RuntimeReceiptSignaturePolicy<'_> {
        self.receipt_signature.signature_policy()
    }

    /// Take a place in the root run's pool for work that runs by itself, held
    /// while the place is: at most the run's `max_concurrency` hold one at
    /// once, at every depth. A child run's authority holds its root's.
    pub(crate) fn enter_pool(&self) -> Result<call_pool::PoolPlace<'_>, RuntimeError> {
        let capacity = crate::kernel::authority::run_concurrency(
            self.run_authority.as_ref(),
            self.max_concurrency,
        );
        self.pool
            .enter(usize::try_from(capacity).unwrap_or(usize::MAX))
    }

    /// Take the receipt `key` names from the run's receipt budget, for what
    /// `step_id` will seal: refused before it runs when it would take the
    /// tree past the host's budget, when it set one.
    pub(crate) fn take_receipt(&self, key: String, step_id: &str) -> Result<(), RuntimeError> {
        match self.receipts.take(key, 1, self.max_receipts) {
            Ok(()) => Ok(()),
            Err(bound) => Err(RuntimeError::ReceiptBudgetExceeded {
                step_id: step_id.to_owned(),
                bound,
            }),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StepOutcome {
    pub status: InvocationStatus,
    pub diagnostics: InvocationDiagnostics,
}

impl StepOutcome {
    #[must_use]
    pub fn succeeded(&self) -> bool {
        self.status == InvocationStatus::Success
    }

    /// Why it failed, as what decided it said: its own failure, or what a
    /// process said, decided by `process`, the skill it ran.
    #[must_use]
    pub fn failure(&self, process: &str) -> Option<crate::Failure> {
        if self.succeeded() {
            return None;
        }
        Some(match &self.diagnostics {
            InvocationDiagnostics::Runtime { failure, .. } => {
                failure.clone().unwrap_or_else(|| {
                    crate::Failure::new(process, "it failed and said nothing of why")
                })
            }
            InvocationDiagnostics::Process { stderr, .. } if !stderr.trim().is_empty() => {
                crate::Failure::new(process, stderr.trim())
            }
            InvocationDiagnostics::Process { exit_code, .. } => crate::Failure::new(
                process,
                match exit_code {
                    Some(code) => format!("its process exited {code} and said nothing of why"),
                    None => "its process failed and said nothing of why".to_owned(),
                },
            ),
        })
    }

    /// Why it failed, said once.
    #[must_use]
    pub fn failure_message(&self) -> Option<String> {
        self.failure("its process")
            .map(|failure| failure.to_string())
    }
}

impl From<InvocationOutput> for StepOutcome {
    fn from(output: InvocationOutput) -> Self {
        Self {
            status: output.status,
            diagnostics: output.diagnostics,
        }
    }
}

#[derive(Clone, Debug)]
pub struct StepRun {
    pub step_id: String,
    pub attempt: u32,
    pub skill: String,
    pub method: Option<String>,
    /// The one semantic, addressable output surface retained by workflow state.
    pub contract: JsonObject,
    /// The outputs of `contract` that are artifacts, each held in its packet
    /// envelope.
    pub artifact_outputs: BTreeSet<String>,
    /// Immediate caller-only overlay. It exists only in the live process and is
    /// deliberately absent from the run record, receipts, and workflow context.
    #[doc(hidden)]
    pub ephemeral_contract: EphemeralValue,
    /// Bounded execution diagnostics and verification metadata. The adapter's
    /// raw value is consumed during projection and receipt sealing.
    pub outcome: StepOutcome,
    /// What its turn used, for an agent step: the same record whether the
    /// turn answered or failed.
    pub usage: Option<runx_contracts::TurnUsage>,
    pub receipt: Receipt,
    /// The flattened receipt subtree below this step, ordered descendants
    /// before their parent roots for durable persistence. The step receipt
    /// carries the direct-child references; this collection supplies the
    /// referenced receipts without embedding child workflow output payloads.
    pub nested_receipts: Vec<Receipt>,
    /// The receipts below this step that its run's record holds and this
    /// process hasn't read, by digest: a step replayed from the record reads
    /// them only when its run seals, so a resume reads what its run holds,
    /// not every call its settled steps made.
    #[doc(hidden)]
    pub recorded_nested: Vec<String>,
    /// Why a guard or an authority refused the child run this step ran, when
    /// one did. Like the ephemeral overlay it lives only in the process that
    /// ran the step; its run returns it to its caller.
    #[doc(hidden)]
    pub refusal: Option<JsonObject>,
    /// The person's no to a gate that stopped the child run this step ran,
    /// when they gave one. A turn's call keeps it in its own record, so a
    /// later round reads it again (control.md 5c).
    #[doc(hidden)]
    pub declined: Option<crate::approval::No>,
    /// The record of the failure this step's call met, when it states one,
    /// such as a provider's answer that contradicts the call. Like the
    /// refusal it lives only in the process that ran the step; its run
    /// returns it to its caller, as the call would have.
    #[doc(hidden)]
    pub failure: Option<JsonObject>,
    pub admission_witness: StepAdmissionWitness,
    /// What settles the effect this step consumed, committed with the step
    /// itself when the run records it.
    pub settlement: Option<crate::effects::Settlement>,
    /// Where what the step made may be shared: the labels of everything it
    /// was given or read, so a value it passes on or derives keeps them. A
    /// handler states what it read beyond its inputs, such as its calls'
    /// results; the runtime adds what the step was given and what it made.
    pub labels: runx_contracts::ArtifactLabels,
    /// What the step was given, as one digest
    /// (`runx_contracts::input_digest`): none when what it was given can't
    /// all be digested, such as an environment it declares with no runx home
    /// the operator owns to fingerprint it with.
    pub input_digest: Option<String>,
    /// The operation owner's digest of the confirmed binding, implementation
    /// and presented credential. None when any pin cannot be established.
    pub operation_read_identity: Option<String>,
}

impl StepRun {
    /// The value the output `name` holds: an artifact's packet data, or any
    /// other output as it is.
    #[must_use]
    pub(crate) fn output(&self, name: &str) -> Option<&JsonValue> {
        crate::output_contract::output_value(&self.contract, &self.artifact_outputs, name)
    }

    /// The values the step's outputs hold, by name: each artifact's packet
    /// data, and every other output as it is. The envelope is how the record
    /// keeps a packet; no reader of a result is given it.
    pub(crate) fn values(&self) -> JsonObject {
        self.contract
            .keys()
            .filter_map(|name| Some((name.clone(), self.output(name)?.clone())))
            .collect()
    }

    /// The receipts this run adds to its tree: its own and each it carries.
    pub(crate) fn receipts(&self) -> usize {
        1 + self.nested_receipts.len() + self.recorded_nested.len()
    }

    /// Read the receipts below this step its run's record holds, as its run
    /// seals.
    pub(crate) fn read_recorded_nested(
        &mut self,
        store: &crate::kernel::store::KernelStore,
    ) -> Result<(), crate::kernel::store::KernelStoreError> {
        for digest in std::mem::take(&mut self.recorded_nested) {
            self.nested_receipts.push(store.blob_json(&digest)?);
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct WorkflowRun {
    pub workflow: Workflow,
    /// Where the run is: the workflow's state and each step's.
    pub progress: SequentialWorkflow,
    pub steps: Vec<StepRun>,
    pub receipt: Receipt,
    /// Why a governed stop (a denial, a block, a pending resolution) stopped
    /// the workflow, as what decided it said. None when the workflow ran out.
    pub stop: Option<crate::Failure>,
    /// Why a guard or an authority refused the run, in its own steps or a
    /// child run's, when one did: the refusal's public projection, which its
    /// caller reads beside the receipt and which no receipt holds.
    pub refusal: Option<JsonObject>,
    /// The person's no to a gate that stopped the run, or a child run's,
    /// when they gave one.
    pub declined: Option<crate::approval::No>,
}

pub struct Runtime<A> {
    // The configured adapter owns pluggable source kinds. JavaScript execution
    // and local artifacts remain concrete runtime services because their
    // isolation, credential projection, and receipt semantics are enforced by
    // the native runtime rather than delegated to an adapter.
    configured_adapter: A,
    javascript: crate::adapters::javascript::JavaScriptAdapter,
    local_artifacts: crate::services::LocalArtifactService,
    options: Arc<RuntimeOptions>,
    /// A nested workflow's provenance from its parent step, by step id.
    inherited_provenance: BTreeMap<String, Vec<runx_contracts::ProvenanceEntry>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkflowTerminalOutcome {
    Propagate,
    SealReceipt,
}

/// A step ending that stops the workflow as an outcome rather than a fault: an
/// turn that declined, deferred, blocked, or was superseded.
pub(crate) const fn is_governed_step_closure(outcome: &RunOutcome) -> bool {
    matches!(
        outcome,
        RunOutcome::Declined | RunOutcome::Deferred | RunOutcome::Superseded | RunOutcome::Blocked
    )
}

/// A workflow's public result. A workflow that a step's own governed ending
/// stopped returns that step's declared outputs; any other workflow returns its
/// result producers' outputs.
pub(crate) fn workflow_terminal_result(run: &WorkflowRun) -> Result<JsonValue, RuntimeError> {
    let outcome = &run.receipt.seal.outcome;
    let closing_step = run.steps.last().filter(|step| {
        is_governed_step_closure(outcome)
            && !step.outcome.succeeded()
            && step.receipt.seal.outcome == *outcome
    });
    match closing_step {
        Some(step) => Ok(JsonValue::Object(step.values())),
        None => workflow_run_result(run),
    }
}

/// The workflow step a sealable fault belongs to: its own step id, or the step
/// a failed step run names.
pub(crate) fn failed_step_id(workflow: &Workflow, error: &RuntimeError) -> Option<String> {
    error
        .workflow_step_id()
        .filter(|step_id| workflow.steps.iter().any(|step| step.id == *step_id))
        .map(str::to_owned)
}

/// A run sealed where it stopped short of completion.
pub(crate) struct Stopped {
    pub(crate) run: WorkflowRun,
    /// What the run returns: the failure's public projection when a step
    /// failed, else what its steps produced.
    pub(crate) result: JsonValue,
}

/// Whether a step `error` stopped may still seal a receipt for it: a step
/// that failed seals its failure, and one that waits seals later. A step a
/// governed stop ended, a refusal or a block, seals none, as the run seals
/// without it.
pub(super) fn step_may_seal(workflow: &Workflow, error: &RuntimeError) -> bool {
    !matches!(
        sealing_stop(workflow, error),
        Ok(Some((_, _, StopKind::Blocked | StopKind::Closed(_))))
    )
}

/// How a run that stopped short closes.
enum StopKind {
    Blocked,
    Closed(RunOutcome),
    Failed,
}

/// Where and why `error` stops a run it seals, and how the run closes;
/// `None` when the error leaves the run open.
fn sealing_stop(
    workflow: &Workflow,
    error: &RuntimeError,
) -> Result<Option<(String, Option<SealReason>, StopKind)>, RuntimeError> {
    Ok(Some(match error {
        RuntimeError::ResolutionPending { .. } | RuntimeError::ProviderReadbackPending { .. } => {
            return Ok(None);
        }
        RuntimeError::StepClosed {
            step_id,
            outcome,
            reason,
            ..
        } => (step_id.clone(), *reason, StopKind::Closed(*outcome)),
        RuntimeError::WorkflowBlocked { step_id, .. } => (
            step_id.clone(),
            Some(SealReason::WorkflowBlocked),
            StopKind::Blocked,
        ),
        RuntimeError::Cancelled { step_id } => (
            step_id.clone(),
            Some(SealReason::Cancelled),
            StopKind::Closed(RunOutcome::Killed),
        ),
        RuntimeError::AuthorityDenied { step_id, .. } => (
            step_id.clone(),
            Some(SealReason::AuthorityDenied),
            StopKind::Blocked,
        ),
        RuntimeError::Declined { step_id, .. } => (
            step_id.clone(),
            Some(SealReason::ApprovalDeclined),
            StopKind::Closed(RunOutcome::Declined),
        ),
        RuntimeError::CostLimitExceeded { step_id, .. } => (
            step_id.clone(),
            Some(SealReason::CostLimitExceeded),
            StopKind::Blocked,
        ),
        RuntimeError::ReceiptBudgetExceeded { step_id, .. } => (
            step_id.clone(),
            Some(SealReason::ReceiptBudgetExceeded),
            StopKind::Blocked,
        ),
        #[cfg(feature = "agent")]
        RuntimeError::DriveResolution {
            step_id, source, ..
        } => (step_id.clone(), Some(source.reason()), StopKind::Failed),
        error if error.is_fatal_step_fault() => return Ok(None),
        error => (
            failed_step_id(workflow, error).ok_or_else(|| RuntimeError::EngineInvariant {
                context: "sealing workflow step failure",
                message: format!("sealable workflow error has no authoritative step: {error}"),
            })?,
            Some(SealReason::WorkflowStepFailed),
            StopKind::Failed,
        ),
    }))
}

/// The ending a governed stop seals: a policy block, an authority denial, a
/// pending resolution, or a step's own ending with an outcome other than
/// `completed`. Any other error is a fault, not a stop.
pub(crate) fn workflow_stop_ending(
    error: &RuntimeError,
) -> Option<(String, crate::receipts::WorkflowEnding)> {
    let (step_id, outcome, reason) = match error {
        RuntimeError::WorkflowBlocked { step_id, .. } => (
            step_id,
            RunOutcome::Blocked,
            Some(SealReason::WorkflowBlocked),
        ),
        RuntimeError::AuthorityDenied { step_id, .. } => (
            step_id,
            RunOutcome::Blocked,
            Some(SealReason::AuthorityDenied),
        ),
        RuntimeError::Declined { step_id, .. } => (
            step_id,
            RunOutcome::Declined,
            Some(SealReason::ApprovalDeclined),
        ),
        RuntimeError::CostLimitExceeded { step_id, .. } => (
            step_id,
            RunOutcome::Blocked,
            Some(SealReason::CostLimitExceeded),
        ),
        RuntimeError::ReceiptBudgetExceeded { step_id, .. } => (
            step_id,
            RunOutcome::Blocked,
            Some(SealReason::ReceiptBudgetExceeded),
        ),
        RuntimeError::ResolutionPending { step_id, .. } => (
            step_id,
            RunOutcome::Deferred,
            Some(SealReason::ResolutionPending),
        ),
        RuntimeError::Cancelled { step_id } => {
            (step_id, RunOutcome::Killed, Some(SealReason::Cancelled))
        }
        RuntimeError::StepClosed {
            step_id,
            outcome,
            reason,
            ..
        } => (step_id, *outcome, *reason),
        _ => return None,
    };
    Some((
        step_id.clone(),
        crate::receipts::WorkflowEnding { outcome, reason },
    ))
}

impl<A> Runtime<A>
where
    A: SkillAdapter,
{
    pub fn new(adapter: A, options: RuntimeOptions) -> Self {
        let local_artifacts = crate::services::LocalArtifactService::for_run(
            &options.run.store().project_dir(),
            crate::execution::run_record::root_run_id(options.run.run_id()),
        );
        Self {
            configured_adapter: adapter,
            javascript: crate::adapters::javascript::JavaScriptAdapter::new_session(),
            local_artifacts,
            options: Arc::new(options),
            inherited_provenance: BTreeMap::new(),
        }
    }

    pub(crate) fn with_native_services(
        adapter: A,
        options: impl Into<Arc<RuntimeOptions>>,
        javascript: crate::adapters::javascript::JavaScriptAdapter,
        local_artifacts: crate::services::LocalArtifactService,
    ) -> Self {
        Self {
            configured_adapter: adapter,
            javascript,
            local_artifacts,
            options: options.into(),
            inherited_provenance: BTreeMap::new(),
        }
    }

    /// Carry the parent step's provenance into this nested runtime's steps.
    pub(crate) fn with_inherited_provenance(
        mut self,
        inherited: BTreeMap<String, Vec<runx_contracts::ProvenanceEntry>>,
    ) -> Self {
        self.inherited_provenance = inherited;
        self
    }

    pub(crate) fn inherited_provenance(&self, step_id: &str) -> &[runx_contracts::ProvenanceEntry] {
        self.inherited_provenance
            .get(step_id)
            .map_or(&[], Vec::as_slice)
    }

    pub(crate) fn options(&self) -> &RuntimeOptions {
        self.options.as_ref()
    }

    pub(crate) fn javascript(&self) -> &crate::adapters::javascript::JavaScriptAdapter {
        &self.javascript
    }

    #[must_use]
    pub fn javascript_session_stats(&self) -> crate::adapters::javascript::JavaScriptSessionStats {
        self.javascript.session_stats()
    }

    /// Run, or continue, this runtime's run of `workflow`. A run with recorded
    /// steps continues from its record: completed steps are not run again, and
    /// a suspended step resumes its attempt.
    pub fn run_workflow_with_host(
        &self,
        workflow_dir: &Path,
        workflow: Workflow,
        host: &mut dyn Host,
    ) -> Result<WorkflowRun, RuntimeError> {
        self.run_workflow_with_host_outcome(
            workflow_dir,
            workflow,
            host,
            WorkflowTerminalOutcome::Propagate,
        )
    }

    pub(crate) fn run_workflow_for_test(
        &self,
        workflow_dir: &Path,
        workflow: Workflow,
        host: &mut dyn Host,
    ) -> Result<WorkflowRun, RuntimeError> {
        self.run_workflow_with_host_outcome(
            workflow_dir,
            workflow,
            host,
            WorkflowTerminalOutcome::SealReceipt,
        )
    }

    /// Every run executes through here, a child run beneath the step that
    /// called it, so here each is given the stack its level needs.
    fn run_workflow_with_host_outcome(
        &self,
        workflow_dir: &Path,
        workflow: Workflow,
        host: &mut dyn Host,
        terminal_outcome: WorkflowTerminalOutcome,
    ) -> Result<WorkflowRun, RuntimeError> {
        crate::stack::with_room(|| {
            self.run_workflow_to_its_ending(workflow_dir, workflow, host, terminal_outcome)
        })
    }

    // Function rationale: workflow execution drives one ordered
    // ready-node loop (admit, dispatch to host, fold outcomes, advance frontier)
    // whose step sequencing must stay in a single scope to keep the run auditable.
    fn run_workflow_to_its_ending(
        &self,
        workflow_dir: &Path,
        workflow: Workflow,
        host: &mut dyn Host,
        terminal_outcome: WorkflowTerminalOutcome,
    ) -> Result<WorkflowRun, RuntimeError> {
        let mut execution = self.open_execution(&workflow)?;
        // What the run's record holds is its tree's already: its own receipt
        // and its recorded steps.
        self.options.receipts.count(
            receipt_budget::run_key(self.options.run.run_id()),
            1 + execution.runs.iter().map(StepRun::receipts).sum::<usize>(),
        );
        match execution.run(self, workflow_dir, &workflow, host) {
            Ok(()) => {
                execution.read_recorded_receipts(self.options.run.store())?;
                let receipt = workflow_receipt_with_ending(
                    self.scope(&workflow.name),
                    &execution.runs,
                    &self.options.clock.now(),
                    WorkflowEnding::completed(),
                    self.options.signature_policy(),
                )?;
                execution.record_lifecycle(
                    host,
                    LifecycleEvent::workflow_completed(&workflow.name, &receipt),
                )?;
                Ok(execution.finish(workflow, receipt))
            }
            Err(error) if terminal_outcome == WorkflowTerminalOutcome::SealReceipt => {
                let Some((step_id, ending)) = workflow_stop_ending(&error) else {
                    return self.seal_failed_workflow_in_place(execution, workflow, error, host);
                };
                execution.read_recorded_receipts(self.options.run.store())?;
                let receipt = workflow_receipt_with_ending(
                    self.scope(&workflow.name),
                    &execution.runs,
                    &self.options.clock.now(),
                    ending,
                    self.options.signature_policy(),
                )?;
                execution.record_lifecycle(
                    host,
                    LifecycleEvent::workflow_stopped(&workflow.name, &step_id, &receipt),
                )?;
                Ok(execution.finish_stopped(workflow, receipt, error.failure()))
            }
            Err(error) => Err(error),
        }
    }

    /// The run's execution state, replayed from its record. Its owner starts
    /// the run before the engine runs it.
    fn open_execution(&self, workflow: &Workflow) -> Result<WorkflowExecution, RuntimeError> {
        match self.options.run.load()? {
            None => Err(RuntimeError::EngineInvariant {
                context: "running a workflow",
                message: format!("run {} was not started", self.options.run.run_id()),
            }),
            Some(record) => self.replay_execution(workflow, &record),
        }
    }

    fn replay_execution(
        &self,
        workflow: &Workflow,
        record: &RunRecord,
    ) -> Result<WorkflowExecution, RuntimeError> {
        if record.sealed.is_some() {
            return Err(RuntimeError::EngineInvariant {
                context: "continuing a run",
                message: format!("run {} is already sealed", self.options.run.run_id()),
            });
        }
        WorkflowExecution::from_record(workflow, record)
    }

    /// Seal a workflow whose step faulted, in place: the same failed ending
    /// a stopped run seals from its record. A fault with no step to own it is
    /// returned unsealed.
    fn seal_failed_workflow_in_place(
        &self,
        mut execution: WorkflowExecution,
        workflow: Workflow,
        error: RuntimeError,
        host: &mut dyn Host,
    ) -> Result<WorkflowRun, RuntimeError> {
        let Some(step_id) = (!error.is_fatal_step_fault())
            .then(|| failed_step_id(&workflow, &error))
            .flatten()
        else {
            return Err(error);
        };
        let fault_run = if execution.has_run(&step_id) {
            None
        } else {
            let step = workflow
                .steps
                .iter()
                .find(|step| step.id == step_id)
                .ok_or_else(|| RuntimeError::StepMissing {
                    step_id: step_id.clone(),
                })?;
            let attempt = execution.attempt(&step_id);
            Some(step_handlers::runtime_error_step_run(
                self,
                &workflow.name,
                step,
                attempt,
                error,
            )?)
        };
        execution.fail_workflow_at(self, host, &step_id, fault_run)?;
        execution.read_recorded_receipts(self.options.run.store())?;
        let receipt = workflow_receipt_with_ending(
            self.scope(&workflow.name),
            &execution.runs,
            &self.options.clock.now(),
            crate::receipts::WorkflowEnding {
                outcome: RunOutcome::Failed,
                reason: Some(SealReason::WorkflowStepFailed),
            },
            self.options.signature_policy(),
        )?;
        execution.record_lifecycle(
            host,
            LifecycleEvent::workflow_stopped(&workflow.name, &step_id, &receipt),
        )?;
        Ok(execution.finish(workflow, receipt))
    }

    /// Seal this runtime's run where `error` stopped it, as every run is
    /// sealed, a child run as its parent: ended by a step's own governed
    /// ending, blocked by a guard or an authority, or failed at the step
    /// that failed, over every step it ran. An error that leaves the run open
    /// comes back unsealed: a request only a host answers, a provider
    /// readback still pending, or a fault no step owns.
    pub(crate) fn seal_stop(
        &self,
        workflow: Workflow,
        error: RuntimeError,
        host: &mut dyn Host,
    ) -> Result<Stopped, RuntimeError> {
        let Some((step_id, reason, stop)) = sealing_stop(&workflow, &error)? else {
            return Err(error);
        };
        let projection = error.public_failure_projection();
        let why = error.failure();
        // A step a child run's refusal closed carries that refusal up.
        let carried = match &error {
            RuntimeError::StepClosed { refusal, .. } => refusal.as_deref().cloned(),
            _ => None,
        };
        // A gate the person declined, here or in a child run, says why.
        let declined = match &error {
            RuntimeError::Declined { no, .. } => Some(no.clone()),
            RuntimeError::StepClosed { declined, .. } => declined.clone(),
            _ => None,
        };
        let (mut run, failure, refusal) = match stop {
            StopKind::Failed => {
                let ending = crate::receipts::WorkflowEnding {
                    outcome: RunOutcome::Failed,
                    reason,
                };
                let run = self.seal_failed_with_host(workflow, &step_id, error, ending, host)?;
                (run, Some(projection), None)
            }
            StopKind::Blocked => {
                let ending = crate::receipts::WorkflowEnding {
                    outcome: RunOutcome::Blocked,
                    reason,
                };
                let run = self.seal_stopped_with_host(workflow, &step_id, ending, host)?;
                (run, None, Some(projection))
            }
            StopKind::Closed(outcome) => {
                let ending = crate::receipts::WorkflowEnding { outcome, reason };
                let run = self.seal_stopped_with_host(workflow, &step_id, ending, host)?;
                (run, None, carried)
            }
        };
        run.stop = Some(why);
        run.refusal = refusal;
        run.declined = declined;
        let result = match failure {
            Some(failure) => JsonValue::Object(failure),
            None => workflow_terminal_result(&run)?,
        };
        Ok(Stopped { run, result })
    }

    /// Seal a recorded run that stopped at `step_id` short of completion:
    /// blocked, deferred, or ended by a step's governed ending.
    pub(crate) fn seal_stopped_with_host(
        &self,
        workflow: Workflow,
        step_id: &str,
        ending: crate::receipts::WorkflowEnding,
        host: &mut dyn Host,
    ) -> Result<WorkflowRun, RuntimeError> {
        let mut execution = self.open_execution(&workflow)?;
        execution.read_recorded_receipts(self.options.run.store())?;
        let receipt = workflow_receipt_with_ending(
            self.scope(&workflow.name),
            &execution.runs,
            &self.options.clock.now(),
            ending,
            self.options.signature_policy(),
        )?;
        execution.record_lifecycle(
            host,
            LifecycleEvent::workflow_stopped(&workflow.name, step_id, &receipt),
        )?;
        Ok(execution.finish(workflow, receipt))
    }

    /// Seal a recorded run whose step at `step_id` failed: the failure is
    /// recorded as that step's run, then the run is sealed failed.
    pub(crate) fn seal_failed_with_host(
        &self,
        workflow: Workflow,
        step_id: &str,
        error: RuntimeError,
        mut ending: crate::receipts::WorkflowEnding,
        host: &mut dyn Host,
    ) -> Result<WorkflowRun, RuntimeError> {
        if ending.outcome != RunOutcome::Failed {
            return Err(RuntimeError::ReceiptInvalid {
                message: "a failed run requires a failed ending".to_owned(),
            });
        }
        let mut execution = self.open_execution(&workflow)?;
        if execution.has_failed_run(step_id) {
            // The step sealed its own failure as it ran: the run is sealed
            // failed over that receipt, not over an attempt it never made,
            // for the reason the step's seal names, as a step's governed
            // ending keeps its own.
            if let Some(reason) = execution.sealed_reason(step_id) {
                ending.reason = Some(reason);
            }
            execution.fail_workflow_at(self, host, step_id, None)?;
        } else {
            let step = workflow
                .steps
                .iter()
                .find(|step| step.id == step_id)
                .ok_or_else(|| RuntimeError::StepMissing {
                    step_id: step_id.to_owned(),
                })?;
            let attempt = execution.failure_attempt(step_id);
            let failed_run =
                step_handlers::runtime_error_step_run(self, &workflow.name, step, attempt, error)?;
            execution.record_terminal_step_failure(self, host, step_id, failed_run)?;
        }
        execution.read_recorded_receipts(self.options.run.store())?;
        let receipt = workflow_receipt_with_ending(
            self.scope(&workflow.name),
            &execution.runs,
            &self.options.clock.now(),
            ending,
            self.options.signature_policy(),
        )?;
        execution.record_lifecycle(
            host,
            LifecycleEvent::workflow_stopped(&workflow.name, step_id, &receipt),
        )?;
        Ok(execution.finish(workflow, receipt))
    }
}

impl<A: Clone> Runtime<A> {
    /// A runtime for another run that shares this one's adapter and native
    /// services, as a long-lived host shares a warm worker session across
    /// the runs it drives.
    #[must_use]
    pub fn for_run(&self, run: RunLog) -> Self {
        let mut options = self.options.as_ref().clone();
        options.run = run;
        // A new run reads its packages afresh, and has a tree of its own.
        options.reads = RunReads::default();
        options.receipts = std::sync::Arc::default();
        options.pool = std::sync::Arc::default();
        Self {
            configured_adapter: self.configured_adapter.clone(),
            javascript: self.javascript.clone(),
            local_artifacts: self.local_artifacts.clone(),
            options: Arc::new(options),
            inherited_provenance: BTreeMap::new(),
        }
    }
}

impl<A> Runtime<A> {
    /// The run this runtime's receipts name, for the workflow it runs.
    pub(crate) fn scope<'a>(&'a self, workflow_name: &'a str) -> RunScope<'a> {
        RunScope {
            run_id: self.options.run.run_id(),
            workflow_name,
        }
    }
}

/// The run a sealed record holds: its recorded steps and its workflow receipt.
/// A run that sealed, rebuilt from its record, with the receipts its steps
/// hold by digest read: whoever takes it, a parent's call sealing its step
/// over it or a host given its seal again, reads it whole.
pub(crate) fn sealed_workflow_run(
    workflow: Workflow,
    record: RunRecord,
    store: &crate::kernel::store::KernelStore,
) -> Result<WorkflowRun, RuntimeError> {
    let sealed = record
        .sealed
        .clone()
        .ok_or_else(|| RuntimeError::EngineInvariant {
            context: "restoring a sealed run",
            message: "the run has no seal".to_owned(),
        })?;
    let mut execution = WorkflowExecution::from_record(&workflow, &record)?;
    execution.read_recorded_receipts(store)?;
    execution.seal_state(sealed.outcome);
    let mut run = execution.finish(workflow, sealed.receipt);
    run.stop = sealed.stop;
    run.refusal = sealed.refusal;
    run.declined = sealed.declined;
    Ok(run)
}

/// Build the workflow's public result from its explicit result producers.
///
/// A producer contributes the values of its complete declared outputs: a
/// packet's data, never the envelope its record keeps it in, which a parent
/// that adopts the result wraps again from [`workflow_run_result_artifacts`].
/// Mutually exclusive terminal branches may name the same output because only
/// one runs; two successful producers emitting the same key are ambiguous and
/// fail.
pub(crate) fn workflow_run_result(run: &WorkflowRun) -> Result<JsonValue, RuntimeError> {
    let runs = run
        .steps
        .iter()
        .map(|step| (step.step_id.as_str(), step))
        .collect::<BTreeMap<_, _>>();
    let mut result = JsonObject::new();
    let mut contributing_steps = 0_usize;

    for step_id in &run.workflow.result_from {
        let Some(step) = runs.get(step_id.as_str()) else {
            // A conditional terminal branch that did not run contributes
            // nothing. Parser validation guarantees the step exists in the
            // workflow definition.
            continue;
        };
        if !step.outcome.succeeded() {
            continue;
        }
        let outputs = step.values();
        if outputs.is_empty() {
            return Err(RuntimeError::step_failed(
                step_id.clone(),
                "workflow result producer emitted no declared outputs".to_owned(),
            ));
        }
        contributing_steps += 1;
        for (name, value) in outputs {
            if result.insert(name.clone(), value).is_some() {
                return Err(RuntimeError::step_failed(
                    step_id.clone(),
                    format!(
                        "workflow result output {name:?} is emitted by more than one successful result producer"
                    ),
                ));
            }
        }
    }

    if run.progress.state == WorkflowState::Succeeded && contributing_steps == 0 {
        return Err(RuntimeError::failed(
            run.workflow.name.clone(),
            "workflow succeeded without running a declared result producer".to_owned(),
        ));
    }

    match &run.workflow.outputs {
        Some(outputs) => declared_method_result(run, outputs, result),
        None => Ok(JsonValue::Object(result)),
    }
}

/// What a method that declares `outputs` returns: its result producers'
/// outputs narrowed to those fields, in the order the method declares them.
/// Once the method has succeeded, they are checked against its declaration,
/// so the method returns exactly what its output schema describes.
fn declared_method_result(
    run: &WorkflowRun,
    outputs: &JsonObject,
    mut produced: JsonObject,
) -> Result<JsonValue, RuntimeError> {
    let failure = |message: String| RuntimeError::failed(run.workflow.name.clone(), message);
    let fields = runx_contracts::parse_output_contract(outputs)
        .map_err(|error| failure(format!("the method's outputs are invalid: {error}")))?;
    let result = fields
        .keys()
        .filter_map(|name| Some((name.clone(), produced.shift_remove(name)?)))
        .collect::<JsonObject>();
    let result = JsonValue::Object(result);
    if run.progress.state == WorkflowState::Succeeded {
        runx_contracts::validate_output_value(Some(&fields), &result).map_err(|error| {
            failure(format!(
                "the method's result breaks its declared outputs at {error}"
            ))
        })?;
    }
    Ok(result)
}

/// The outputs of the workflow's result that are artifacts: those its result
/// producers hold in packet envelopes.
pub(crate) fn workflow_run_result_artifacts(run: &WorkflowRun) -> BTreeSet<String> {
    let runs = run
        .steps
        .iter()
        .map(|step| (step.step_id.as_str(), step))
        .collect::<BTreeMap<_, _>>();
    run.workflow
        .result_from
        .iter()
        .filter_map(|step_id| runs.get(step_id.as_str()))
        .filter(|step| step.outcome.succeeded())
        .flat_map(|step| step.artifact_outputs.iter().cloned())
        .collect()
}

/// Where what a workflow made may be shared: labelled by every step it ran,
/// so a skill step's result keeps whatever its child read.
pub(crate) fn workflow_run_labels(run: &WorkflowRun) -> runx_contracts::ArtifactLabels {
    runx_contracts::ArtifactLabels::derived_from(run.steps.iter().map(|step| &step.labels))
}

pub(crate) fn workflow_run_ephemeral_result(run: &WorkflowRun) -> JsonValue {
    let runs = run
        .steps
        .iter()
        .map(|step| (step.step_id.as_str(), step))
        .collect::<BTreeMap<_, _>>();
    let mut result = JsonObject::new();
    for step_id in &run.workflow.result_from {
        let Some(step) = runs
            .get(step_id.as_str())
            .filter(|step| step.outcome.succeeded())
        else {
            continue;
        };
        let Some(outputs) = step
            .ephemeral_contract
            .as_value()
            .and_then(JsonValue::as_object)
        else {
            continue;
        };
        for (name, value) in outputs {
            result.insert(name.clone(), value.clone());
        }
    }
    JsonValue::Object(result)
}

/// Preserve every declared semantic step output for the caller without
/// repeating transport stdout, parsed claims, stderr, or status diagnostics.
/// Typed invocation diagnostics remain on each step outcome and signed receipt.
pub(crate) fn workflow_run_context(run: &WorkflowRun) -> JsonValue {
    let step_outputs = run
        .steps
        .iter()
        .filter_map(|step| {
            let outputs = step.values();
            (!outputs.is_empty()).then(|| (step.step_id.clone(), JsonValue::Object(outputs)))
        })
        .collect::<JsonObject>();
    JsonValue::Object(JsonObject::from([(
        "step_outputs".to_owned(),
        JsonValue::Object(step_outputs),
    )]))
}

/// Compact workflow provenance for the public skill-run envelope. Declared step
/// outputs remain in workflow state and their claims are bound by signed receipts;
/// callers need stable step and receipt references, not another payload copy.
pub(crate) fn workflow_run_trace(run: &WorkflowRun) -> JsonValue {
    let mut trace = JsonObject::new();
    trace.insert(
        "workflow".to_owned(),
        JsonValue::String(run.workflow.name.clone()),
    );
    trace.insert(
        "status".to_owned(),
        JsonValue::String(match run.receipt.seal.outcome {
            RunOutcome::Blocked => "blocked".to_owned(),
            RunOutcome::Deferred => "deferred".to_owned(),
            _ => format!("{:?}", run.progress.state).to_ascii_lowercase(),
        }),
    );
    let mut step_summaries = Vec::new();
    for step in &run.steps {
        let mut summary = JsonObject::new();
        summary.insert(
            "step_id".to_owned(),
            JsonValue::String(step.step_id.clone()),
        );
        summary.insert("skill".to_owned(), JsonValue::String(step.skill.clone()));
        summary.insert(
            "status".to_owned(),
            JsonValue::String(if step.outcome.succeeded() {
                "success".to_owned()
            } else {
                "failure".to_owned()
            }),
        );
        summary.insert(
            "receipt_id".to_owned(),
            JsonValue::String(step.receipt.id.to_string()),
        );
        // What a turn used, as its record holds it, answered or failed.
        if let Some(usage) = step
            .usage
            .as_ref()
            .and_then(|usage| JsonValue::from_serialize(usage).ok())
        {
            summary.insert("usage".to_owned(), usage);
        }
        step_summaries.push(JsonValue::Object(summary));
    }
    trace.insert("steps".to_owned(), JsonValue::Array(step_summaries));
    JsonValue::Object(trace)
}

pub(crate) fn workflow_run_skill_output(
    result: &JsonValue,
    run: &WorkflowRun,
) -> Result<InvocationOutput, RuntimeError> {
    let mut output = if run.progress.state == WorkflowState::Succeeded {
        InvocationOutput::runtime_success(result.clone(), 0)
    } else {
        InvocationOutput::runtime_failure(result.clone(), workflow_failure(run), 0)
    };
    output.set_ephemeral(workflow_run_ephemeral_result(run));
    Ok(output)
}

/// Why a workflow did not succeed: the failure of the first step that
/// failed, placed at that step, said by what decided it.
pub(crate) fn workflow_failure(run: &WorkflowRun) -> crate::Failure {
    let failed = run.progress.steps.iter().find_map(|step| {
        (step.state == runx_core::state_machine::WorkflowStepState::Failed)
            .then_some(step.step_id.as_str())
    });
    match failed {
        Some(step_id) => run
            .steps
            .iter()
            .rev()
            .find(|step| step.step_id == step_id && !step.outcome.succeeded())
            .and_then(|step| step.outcome.failure(&step.skill))
            .unwrap_or_else(|| crate::Failure::new("runx", "the step failed"))
            .at_step(step_id),
        None => run
            .stop
            .clone()
            .unwrap_or_else(|| crate::Failure::new("runx", "the run did not succeed")),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        RuntimeOptions, StepRun, WorkflowRun, workflow_run_context, workflow_run_ephemeral_result,
        workflow_run_result,
    };
    use crate::adapter::{EphemeralValue, InvocationOutput};
    use crate::execution::run_record::scratch_log;
    use crate::paths::{RUNX_HOME_ENV, RunxPaths};
    use crate::receipts::{
        RUNX_RECEIPT_SIGN_ED25519_SEED_BASE64_ENV, RUNX_RECEIPT_SIGN_ISSUER_TYPE_ENV,
        RUNX_RECEIPT_SIGN_KID_ENV, RunScope, RuntimeReceiptSignatureConfig, step_receipt,
        workflow_receipt,
    };
    use runx_contracts::{JsonObject, JsonValue, ReceiptIssuerType};
    use runx_core::state_machine::{SequentialWorkflow, StepAdmissionWitness, WorkflowState};
    use runx_parser::Workflow;
    use std::collections::BTreeMap;

    const TEST_CREATED_AT: &str = "2026-07-24T00:00:00Z";

    /// Options for a run in `paths`, sealing under a configured signer, else
    /// the selected home's own key.
    fn resolved_options(
        env: BTreeMap<String, String>,
        paths: &RunxPaths,
        run: crate::execution::run_record::RunLog,
    ) -> Result<RuntimeOptions, crate::receipts::RuntimeReceiptSigningError> {
        let receipt_signature = RuntimeReceiptSignatureConfig::resolve(&env, paths)?;
        Ok(RuntimeOptions::new(env, receipt_signature, run))
    }

    /// The issuer a receipt sealed under `options` names.
    fn sealed_issuer(
        options: &RuntimeOptions,
    ) -> Result<runx_contracts::ReceiptIssuer, crate::RuntimeError> {
        let receipt = step_receipt(
            RunScope {
                run_id: "run_options",
                workflow_name: "options",
            },
            "seal",
            1,
            &InvocationOutput::runtime_success(JsonValue::Object(JsonObject::new()), 1),
            &JsonObject::new(),
            TEST_CREATED_AT,
            options.signature_policy(),
        )?;
        Ok(receipt.issuer)
    }

    /// Paths whose home is a fresh directory of its own.
    fn fresh_home() -> Result<(tempfile::TempDir, RunxPaths), std::io::Error> {
        let home = tempfile::tempdir()?;
        let paths = RunxPaths::resolve(
            &BTreeMap::from([(RUNX_HOME_ENV.to_owned(), home.path().display().to_string())]),
            home.path(),
        );
        Ok((home, paths))
    }

    #[test]
    fn runtime_options_reject_incomplete_signing_env() -> Result<(), Box<dyn std::error::Error>> {
        let env = [(RUNX_RECEIPT_SIGN_KID_ENV.to_owned(), "kid_prod".to_owned())]
            .into_iter()
            .collect::<BTreeMap<_, _>>();
        let (_home, paths) = fresh_home()?;

        let (_root, run) = scratch_log("run_options");
        let error = resolved_options(env, &paths, run)
            .err()
            .ok_or("incomplete signing env unexpectedly succeeded")?;
        assert!(error.to_string().contains("to be set together"));
        assert!(!paths.local_receipt_key().exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn runtime_options_seal_under_the_home_key_without_signing_env()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_home, paths) = fresh_home()?;

        let (_root, run) = scratch_log("run_options");
        let options = resolved_options(BTreeMap::new(), &paths, run)?;

        let issuer = sealed_issuer(&options)?;
        assert_eq!(issuer.issuer_type, ReceiptIssuerType::Local);
        assert!(issuer.kid.starts_with("local-"));
        assert!(paths.local_receipt_key().is_file());
        let (_root, run) = scratch_log("run_options_again");
        let again = resolved_options(BTreeMap::new(), &paths, run)?;
        assert_eq!(sealed_issuer(&again)?, issuer);
        Ok(())
    }

    #[test]
    fn runtime_options_reject_malformed_signing_seed() -> Result<(), Box<dyn std::error::Error>> {
        let env = [
            (RUNX_RECEIPT_SIGN_KID_ENV.to_owned(), "kid_prod".to_owned()),
            (
                RUNX_RECEIPT_SIGN_ED25519_SEED_BASE64_ENV.to_owned(),
                "not-base64".to_owned(),
            ),
            (
                RUNX_RECEIPT_SIGN_ISSUER_TYPE_ENV.to_owned(),
                "hosted".to_owned(),
            ),
        ]
        .into_iter()
        .collect::<BTreeMap<_, _>>();
        let (_home, paths) = fresh_home()?;

        let (_root, run) = scratch_log("run_options");
        let error = resolved_options(env, &paths, run)
            .err()
            .ok_or("malformed signing env unexpectedly succeeded")?;
        assert!(
            error
                .to_string()
                .contains("receipt signer key material is malformed")
        );
        Ok(())
    }

    #[test]
    fn runtime_options_strip_receipt_signing_env_after_signer_construction()
    -> Result<(), Box<dyn std::error::Error>> {
        let env = [
            (RUNX_RECEIPT_SIGN_KID_ENV.to_owned(), "kid_prod".to_owned()),
            (
                RUNX_RECEIPT_SIGN_ED25519_SEED_BASE64_ENV.to_owned(),
                "QkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkI=".to_owned(),
            ),
            (
                RUNX_RECEIPT_SIGN_ISSUER_TYPE_ENV.to_owned(),
                "hosted".to_owned(),
            ),
            ("RUNX_CWD".to_owned(), "/workspace".to_owned()),
        ]
        .into_iter()
        .collect::<BTreeMap<_, _>>();
        let (_home, paths) = fresh_home()?;

        let (_root, run) = scratch_log("run_options");
        let options = resolved_options(env, &paths, run)?;

        assert_eq!(
            sealed_issuer(&options)?.issuer_type,
            ReceiptIssuerType::Hosted
        );
        assert!(!options.env.contains_key(RUNX_RECEIPT_SIGN_KID_ENV));
        assert!(
            !options
                .env
                .contains_key(RUNX_RECEIPT_SIGN_ED25519_SEED_BASE64_ENV)
        );
        assert!(!options.env.contains_key(RUNX_RECEIPT_SIGN_ISSUER_TYPE_ENV));
        assert_eq!(options.env.get("RUNX_CWD"), Some(&"/workspace".to_owned()));
        assert!(!paths.local_receipt_key().exists());
        Ok(())
    }

    #[test]
    fn workflow_result_preserves_declared_packet_and_context_preserves_prior_contracts()
    -> Result<(), Box<dyn std::error::Error>> {
        let packet = JsonValue::Object(JsonObject::from([
            (
                "schema".to_owned(),
                JsonValue::String("runx.delivery.v1".to_owned()),
            ),
            (
                "data".to_owned(),
                JsonValue::Object(JsonObject::from([(
                    "message".to_owned(),
                    JsonValue::String("delivered".to_owned()),
                )])),
            ),
        ]));
        let run = test_workflow_run(
            vec!["deliver"],
            vec![
                test_step(
                    "workflow-result",
                    "research",
                    JsonObject::from([(
                        "research_packet".to_owned(),
                        JsonValue::String("evidence".to_owned()),
                    )]),
                )?,
                test_step(
                    "workflow-result",
                    "deliver",
                    JsonObject::from([("delivery_receipt".to_owned(), packet.clone())]),
                )?,
            ],
            WorkflowState::Succeeded,
        )?;

        let result = workflow_run_result(&run)?;
        assert_eq!(
            result
                .as_object()
                .and_then(|value| value.get("delivery_receipt")),
            Some(&packet)
        );
        assert!(
            result
                .as_object()
                .is_some_and(|value| !value.contains_key("research_packet"))
        );

        let context = workflow_run_context(&run);
        let step_outputs = context
            .as_object()
            .and_then(|value| value.get("step_outputs"))
            .and_then(JsonValue::as_object)
            .ok_or("missing step_outputs")?;
        assert!(
            step_outputs
                .get("research")
                .and_then(JsonValue::as_object)
                .is_some_and(|value| value.contains_key("research_packet"))
        );
        assert!(
            step_outputs
                .get("deliver")
                .and_then(JsonValue::as_object)
                .is_some_and(|value| value.get("delivery_receipt") == Some(&packet))
        );
        Ok(())
    }

    /// A governed stop states why the workflow stopped; a run that ran out
    /// with no failed step and no stop says only that it did not succeed.
    #[test]
    fn a_governed_stop_states_why_it_stopped() -> Result<(), Box<dyn std::error::Error>> {
        let mut run = test_workflow_run(Vec::new(), Vec::new(), WorkflowState::Failed)?;
        assert_eq!(
            super::workflow_failure(&run).to_string(),
            "the run did not succeed (runx)."
        );
        run.stop = Some(
            crate::RuntimeError::AuthorityDenied {
                verb: runx_contracts::AuthorityVerb::Create,
                step_id: "provision".to_owned(),
                reason: "a mutation needs an idempotency_key".to_owned(),
            }
            .failure(),
        );
        assert_eq!(
            super::workflow_failure(&run).to_string(),
            "Create denied: a mutation needs an idempotency_key (the run's authority, at provision)."
        );
        Ok(())
    }

    #[test]
    fn workflow_result_accepts_one_executed_conditional_producer()
    -> Result<(), Box<dyn std::error::Error>> {
        let run = test_workflow_run(
            vec!["skipped_branch", "selected_branch"],
            vec![test_step(
                "conditional-result",
                "selected_branch",
                JsonObject::from([(
                    "decision".to_owned(),
                    JsonValue::String("selected".to_owned()),
                )]),
            )?],
            WorkflowState::Succeeded,
        )?;

        assert_eq!(
            workflow_run_result(&run)?
                .as_object()
                .and_then(|value| value.get("decision"))
                .and_then(JsonValue::as_str),
            Some("selected")
        );
        Ok(())
    }

    #[test]
    fn workflow_result_rejects_duplicate_keys_from_successful_producers()
    -> Result<(), Box<dyn std::error::Error>> {
        let run = test_workflow_run(
            vec!["first", "second"],
            vec![
                test_step(
                    "duplicate-result",
                    "first",
                    JsonObject::from([("result".to_owned(), JsonValue::Bool(true))]),
                )?,
                test_step(
                    "duplicate-result",
                    "second",
                    JsonObject::from([("result".to_owned(), JsonValue::Bool(false))]),
                )?,
            ],
            WorkflowState::Succeeded,
        )?;

        let error = workflow_run_result(&run)
            .err()
            .ok_or("duplicate result keys unexpectedly succeeded")?;
        assert!(
            error
                .to_string()
                .contains("more than one successful result producer")
        );
        Ok(())
    }

    #[test]
    fn a_method_returns_exactly_the_outputs_it_declares() -> Result<(), Box<dyn std::error::Error>>
    {
        let produced = || {
            test_step(
                "declared-outputs",
                "transcribe",
                JsonObject::from([
                    (
                        "transcript".to_owned(),
                        JsonValue::String("hello".to_owned()),
                    ),
                    ("debug".to_owned(), JsonValue::Bool(true)),
                ]),
            )
        };
        let declare = |run: &mut WorkflowRun, outputs: &str| -> Result<(), serde_json::Error> {
            run.workflow.outputs = Some(serde_json::from_str(outputs)?);
            Ok(())
        };

        let mut run = test_workflow_run(
            vec!["transcribe"],
            vec![produced()?],
            WorkflowState::Succeeded,
        )?;
        declare(&mut run, r#"{"transcript": {"type": "string"}}"#)?;
        assert_eq!(
            workflow_run_result(&run)?,
            JsonValue::Object(JsonObject::from([(
                "transcript".to_owned(),
                JsonValue::String("hello".to_owned()),
            )]))
        );

        declare(&mut run, r#"{"transcript": {"type": "integer"}}"#)?;
        let error = workflow_run_result(&run)
            .err()
            .ok_or("a result breaking its declared outputs was returned")?;
        assert!(
            error
                .to_string()
                .contains("the method's result breaks its declared outputs"),
            "{error}"
        );

        declare(&mut run, r#"{"summary": {"type": "string"}}"#)?;
        assert!(
            workflow_run_result(&run).is_err(),
            "a required output was missing"
        );
        run.progress.state = WorkflowState::Running;
        assert_eq!(
            workflow_run_result(&run)?,
            JsonValue::Object(JsonObject::new()),
            "an unfinished method is narrowed, not judged"
        );
        Ok(())
    }

    #[test]
    fn succeeded_workflow_requires_a_contributing_result_producer()
    -> Result<(), Box<dyn std::error::Error>> {
        let run = test_workflow_run(
            vec!["conditional_branch"],
            vec![test_step(
                "missing-result",
                "setup",
                JsonObject::from([("setup".to_owned(), JsonValue::Bool(true))]),
            )?],
            WorkflowState::Succeeded,
        )?;

        let error = workflow_run_result(&run)
            .err()
            .ok_or("workflow without a result unexpectedly succeeded")?;
        assert!(
            error
                .to_string()
                .contains("succeeded without running a declared result producer")
        );
        Ok(())
    }

    #[test]
    fn the_run_record_holds_each_step_contract_and_never_its_ephemeral_overlay()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut run = test_workflow_run(
            vec!["result"],
            vec![test_step(
                "record-shape",
                "result",
                JsonObject::from([(
                    "result".to_owned(),
                    JsonValue::String("complete".to_owned()),
                )]),
            )?],
            WorkflowState::Succeeded,
        )?;
        const SENTINEL: &str = "auc_secret_capability";
        run.steps[0].ephemeral_contract = EphemeralValue::from_value(JsonValue::Object(
            JsonObject::from([("result".to_owned(), JsonValue::String(SENTINEL.to_owned()))]),
        ));
        assert!(!serde_json::to_string(&workflow_run_context(&run))?.contains(SENTINEL));
        assert!(serde_json::to_string(&workflow_run_ephemeral_result(&run))?.contains(SENTINEL));

        let (root, log) = scratch_log("run_record_shape");
        log.record_step(&run.steps[0], &[])?;
        let record = log.load()?.ok_or("the run has a record")?;
        let crate::execution::run_record::Replayed::Step(step) = &record.facts[0] else {
            return Err("the first fact is the step".into());
        };
        assert_eq!(step.contract, run.steps[0].contract);
        for file in std::fs::read_dir(root.path())? {
            let bytes = std::fs::read(file?.path())?;
            assert!(
                !bytes
                    .windows(SENTINEL.len())
                    .any(|window| window == SENTINEL.as_bytes()),
                "the ephemeral overlay reached the kernel store"
            );
        }
        Ok(())
    }

    /// A child run is refused where it would nest deeper than its run's
    /// delegation lets it, and, whatever that says, where its receipts
    /// would pass what a receipt tree holds: through script calls, each
    /// level taking three of the tree's sixty-four, the twenty-first.
    #[test]
    fn a_child_run_nests_no_deeper_than_its_delegation_or_its_receipt_tree_holds()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_root, log) = scratch_log("run_nested");
        // A run `levels` below its root, each started by a call of a step.
        let at = |levels: usize| -> Result<RuntimeOptions, Box<dyn std::error::Error>> {
            let mut run = log.clone();
            for _ in 0..levels {
                run = run.child("down/0")?;
            }
            Ok(RuntimeOptions::new(
                BTreeMap::new(),
                RuntimeReceiptSignatureConfig::fixture()?,
                run,
            ))
        };
        assert_eq!(super::child_depth_refusal(&at(19)?, "down/0"), None);
        assert_eq!(
            super::child_depth_refusal(&at(20)?, "down/0").as_deref(),
            Some(
                "a run's receipt tree holds 64 levels, and this child run's receipts would pass them"
            )
        );

        let mut delegated = at(2)?;
        let lets = |levels| crate::RunAuthority {
            max_child_depth: Some(levels),
            ..crate::RunAuthority::default()
        };
        delegated.run_authority = Some(lets(3));
        assert_eq!(super::child_depth_refusal(&delegated, "down/0"), None);
        delegated.run_authority = Some(lets(2));
        assert_eq!(
            super::child_depth_refusal(&delegated, "down/0").as_deref(),
            Some("the run's delegation lets child runs nest at most 2 deep")
        );
        Ok(())
    }

    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "a test reads the environment it runs in, never a run's"
    )]
    fn a_recorded_run_continues_without_running_its_recorded_steps_again()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::adapters::process_tool::ProcessToolAdapter;
        let package = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/hello-workflow")
            .canonicalize()?;
        let workflow = crate::load_validated_skill_package(&package)?
            .package
            .profiles
            .get(runx_parser::PROFILE_FILE)
            .ok_or("hello-workflow declares a run.yaml")?
            .methods
            .get("default")
            .ok_or("hello-workflow declares its default method")?
            .workflow
            .clone();
        let (_first_root, first_log) = scratch_log("run_hello_first");
        let first = super::Runtime::new(
            ProcessToolAdapter,
            RuntimeOptions::new(
                std::env::vars().collect(),
                RuntimeReceiptSignatureConfig::fixture()?,
                first_log,
            ),
        )
        .run_workflow_with_host(&package, workflow.clone(), &mut crate::host::NoopHost)?;
        assert_eq!(first.progress.state, WorkflowState::Succeeded);

        // A second run whose record already holds the first step, as a
        // process that stopped after it would have left it.
        let (_root, log) = scratch_log("run_hello_continued");
        log.record_step(&first.steps[0], &[])?;
        let continued = super::Runtime::new(
            ProcessToolAdapter,
            RuntimeOptions::new(
                std::env::vars().collect(),
                RuntimeReceiptSignatureConfig::fixture()?,
                log,
            ),
        )
        .run_workflow_with_host(&package, workflow, &mut crate::host::NoopHost)?;
        assert_eq!(continued.progress.state, WorkflowState::Succeeded);
        assert_eq!(
            continued
                .steps
                .iter()
                .map(|step| step.step_id.as_str())
                .collect::<Vec<_>>(),
            vec!["first", "second"]
        );
        assert_eq!(continued.steps[0].receipt.id, first.steps[0].receipt.id);
        Ok(())
    }

    #[test]
    fn a_settled_output_supplies_its_schema_and_sharing_boundary()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::execution::{workflow, workflow_index::PriorRunIndex};
        let method = workflow::testing::method_workflow(
            "profiles",
            r#"minimum_runx: 0.12.0
methods:
  run:
    steps:
      - id: admit
        tool: data.digest
        inputs: {value: packet}
      - id: author
        agent: write
        outputs:
          applied: $steps.admit.profile_schema
"#,
        )?;
        let author = &method.steps[1];
        assert_eq!(author.needs(), ["admit"]);
        let positions = BTreeMap::from([("admit".to_owned(), 0)]);
        let mut admitted = test_step(
            "profiles",
            "admit",
            serde_json::from_value(serde_json::json!({
                "profile_schema": {"const": []}
            }))?,
        )?;
        admitted.labels = runx_contracts::ArtifactLabels::LOCAL_ONLY;
        let runs = [admitted];
        let prior = PriorRunIndex::from_positions(&runs, &positions);
        let bound = workflow::step_with_bound_schemas(author, &prior)?;
        assert!(bound.output_bindings.is_empty());
        assert_eq!(
            serde_json::to_value(&bound.outputs)?["applied"]["allOf"][0]["const"],
            serde_json::json!([])
        );
        assert!(workflow::bound_step_labels(author, &prior).is_local_only());
        let provenance =
            workflow::materialize_step_invocation_provenance_with_index(author, &prior)?;
        assert_eq!(provenance[0].input.as_ref(), "outputs.applied");
        assert_eq!(
            provenance[0].receipt_id.as_deref(),
            Some(runs[0].receipt.id.as_str())
        );
        assert!(
            workflow::step_with_bound_schemas(
                author,
                &PriorRunIndex::from_positions(&[], &positions)
            )
            .is_err()
        );
        Ok(())
    }

    fn test_step(
        workflow_name: &str,
        step_id: &str,
        contract: JsonObject,
    ) -> Result<StepRun, Box<dyn std::error::Error>> {
        let output = InvocationOutput::runtime_success(JsonValue::Null, 1);
        let receipt = step_receipt(
            RunScope {
                run_id: "run_test",
                workflow_name,
            },
            step_id,
            1,
            &output,
            &contract,
            TEST_CREATED_AT,
            RuntimeReceiptSignatureConfig::fixture()?.signature_policy(),
        )?;
        Ok(StepRun {
            step_id: step_id.to_owned(),
            attempt: 1,
            skill: step_id.to_owned(),
            method: None,
            contract,
            artifact_outputs: Default::default(),
            ephemeral_contract: EphemeralValue::default(),
            outcome: output.into(),
            usage: None,
            nested_receipts: Vec::new(),
            recorded_nested: Vec::new(),
            refusal: None,
            declined: None,
            failure: None,
            admission_witness: StepAdmissionWitness::local_runtime(step_id, receipt.id.as_str()),
            receipt,
            settlement: None,
            labels: runx_contracts::ArtifactLabels::CONFIGURED_MODEL,
            input_digest: None,
            operation_read_identity: None,
        })
    }

    fn test_workflow_run(
        result_from: Vec<&str>,
        steps: Vec<StepRun>,
        state: WorkflowState,
    ) -> Result<WorkflowRun, Box<dyn std::error::Error>> {
        let name = "test-workflow".to_owned();
        let receipt = workflow_receipt(
            RunScope {
                run_id: "run_test",
                workflow_name: &name,
            },
            &steps,
            TEST_CREATED_AT,
            RuntimeReceiptSignatureConfig::fixture()?.signature_policy(),
        )?;
        Ok(WorkflowRun {
            workflow: Workflow {
                name: name.clone(),
                result_from: result_from.into_iter().map(str::to_owned).collect(),
                outputs: None,
                effects: None,
                reach: None,
                steps: Vec::new(),
            },
            progress: SequentialWorkflow {
                workflow_id: name,
                state,
                steps: Vec::new(),
            },
            steps,
            receipt,
            stop: None,
            refusal: None,
            declined: None,
        })
    }
}
