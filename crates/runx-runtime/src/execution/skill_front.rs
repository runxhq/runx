// Module rationale: the skill front owns run preparation and the shared
// sealed-output projection for every method.
//! The skill front: compiles a skill-run request into a run of the method's
//! workflow and seals it through the shared act engine (`execution::engine`),
//! which owns admit -> execute -> seal.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use runx_contracts::{JsonNumber, JsonObject, JsonValue, RunOutcome};
use runx_parser::{SkillMethodDefinition, SkillMethodManifest};
use thiserror::Error;

use crate::RuntimeError;
use crate::adapter::InvocationOutput;
use crate::effects::RuntimeEffectRegistry;
use crate::execution::orchestrator::{RunResult, RunStatus, SkillRunRequest};
use crate::paths::RUNX_RECEIPT_DIR_ENV;
use crate::receipts::signing::strip_receipt_signing_env;
use crate::receipts::store::ReceiptStoreError;
use crate::receipts::{
    RunScope, RuntimeReceiptSignatureConfig, StepSeal, StepSealEnding, seal_step,
};
use crate::services::{ReceiptServices, WorkspaceEnv};

mod executable_adapter;
pub(crate) mod method_manifest;
pub(crate) mod plain;
mod resolution_answers;
mod turn_session;
mod workflow;

pub(crate) use self::executable_adapter::ExecutableAdapter;
pub use self::turn_session::TurnSession;

use self::method_manifest::selected_method;

pub use super::operator_context::{
    SkillOperatorContextChain, SkillOperatorContextContextSkill, SkillOperatorContextDocument,
    SkillOperatorContextMethod, SkillOperatorContextNode, SkillOperatorContextOptions,
    SkillOperatorContextPackage, SkillOperatorContextRegistry, SkillOperatorContextStep,
    SkillOperatorContextTool,
};
pub use super::prepared_skill::{
    PREPARED_SKILL_REPORT_SCHEMA, PreparedEntryProvenance, PreparedGovernanceSummary,
    PreparedInputSummary, PreparedRequestSummary, PreparedSkillRun, PreparedSkillRunReport,
    PreparedSkillRunStatus, PreparedTraceEntry,
};

// The canonical public boundary is a bounded result envelope. Full receipts
// and the run record remain durable in their owning stores instead of being
// copied into every CLI/SDK response.
const SKILL_RUN_SCHEMA: &str = "runx.skill_run.v1";

impl From<crate::execution::run_record::RunRecordError> for SkillRunError {
    fn from(error: crate::execution::run_record::RunRecordError) -> Self {
        Self::Runtime(error.into())
    }
}

/// `text` as a sentence of its own, so the next one doesn't run on from it.
fn sentence(text: &str) -> String {
    if text.ends_with(['.', '!', '?']) {
        text.to_owned()
    } else {
        format!("{text}.")
    }
}

/// Why a skill run could not go on, said once: what decided it says why,
/// and the run or receipt it left is named after.
#[derive(Debug, Error)]
pub enum SkillRunError {
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Runtime(#[from] RuntimeError),
    #[error("{} Its run is {run_id}.", sentence(&source.to_string()))]
    Execution {
        run_id: String,
        source: Box<SkillRunError>,
    },
    #[error("{} Its refusal's receipt is {receipt_id}.", sentence(&source.to_string()))]
    PreflightRefused {
        source: Box<RuntimeError>,
        receipt_id: String,
    },
    #[error(transparent)]
    ReceiptStore(#[from] ReceiptStoreError),
}

impl SkillRunError {
    /// The execution whose allocated identity must survive a recoverable error.
    pub fn run_id(&self) -> Option<&str> {
        match self {
            Self::Execution { run_id, .. } => Some(run_id),
            _ => None,
        }
    }

    pub fn runtime_error(&self) -> Option<&RuntimeError> {
        match self {
            Self::Runtime(error) => Some(error),
            Self::PreflightRefused { source, .. } => Some(source),
            Self::Execution { source, .. } => source.runtime_error(),
            _ => None,
        }
    }

    /// Whether another driver holds the run, so nothing here could drive it.
    pub(crate) fn is_driven(&self) -> bool {
        if let Self::Execution { source, .. } = self {
            return source.is_driven();
        }
        matches!(
            self,
            Self::Runtime(RuntimeError::RunRecord(
                crate::execution::run_record::RunRecordError::Driven { .. }
            ))
        )
    }
}

/// Deliver the `answers` a resume brought to run `run_id`, whose driver
/// lives, through the run's inbox (the answer inbox): each is checked against
/// what the run waits on now, by its digest and its lane, as the driver
/// checks it again when it applies it between its actions. A resume that
/// would close the run never reaches a driver this way.
pub(crate) fn deliver_answers(
    run_id: &str,
    env: &BTreeMap<String, String>,
    cwd: &Path,
    answers: &crate::execution::orchestrator::Answers,
) -> Result<RunResult, SkillRunError> {
    let workspace =
        WorkspaceEnv::new(env.clone(), cwd.to_path_buf()).map_err(RuntimeError::from)?;
    let store = crate::kernel::store::KernelStore::for_project(workspace.paths())
        .map_err(crate::execution::run_record::RunRecordError::from)?;
    let run_id = crate::execution::run_record::validate_run_id(run_id)?;
    let log = crate::execution::run_record::RunLog::open(store, run_id)?;
    refuse_stranded(&log)?;
    // The answers are checked against what the run waits on and delivered
    // as one decision: anything committed to the run between the two, its
    // driver moving on, its seal or its close, refuses the delivery, and
    // it's decided again from what the run holds now. So an answer is never
    // accepted for a wait that had already gone.
    loop {
        let standing = log.standing()?;
        let waiting = log.waiting()?;
        let mut delivered = resolution_answers::ResolutionAnswers::from_document(
            answers.document.clone(),
            &answers.by,
        )?;
        // A resend of answers the run took already takes nothing twice: one
        // that brings nothing else is accepted with nothing delivered.
        if delivered.names_unwaited(&waiting) {
            delivered.pass_over_applied(&waiting, &log.applied()?);
        }
        if delivered.is_empty() {
            return Ok(RunResult::accepted(run_id));
        }
        if log.load()?.is_some_and(|record| record.sealed.is_some()) {
            return Err(invalid(format!(
                "run {run_id} has ended, so it takes no answer"
            )));
        }
        delivered.check_waiting(run_id, &waiting)?;
        check_owners(log.store(), run_id, delivered.agent_work())?;
        match crate::execution::run_record::inbox::deliver(log.store(), run_id, answers, standing) {
            Ok(()) => return Ok(RunResult::accepted(run_id)),
            // The run moved, or another delivery reached its inbox first:
            // decided again from what both hold now.
            Err(
                crate::kernel::store::KernelStoreError::Moved { .. }
                | crate::kernel::store::KernelStoreError::Conflict { .. },
            ) => {}
            Err(error) => {
                return Err(crate::execution::run_record::RunRecordError::from(error).into());
            }
        }
    }
}

/// Refuse agent work at `addresses`, turns of the tree `log` is the root
/// of, where that turn's run is not its host's to work: runx works it, or
/// nobody does (surface.md section 4). A turn of the root is its driver's,
/// which the pass judges.
pub(super) fn check_owners<'a>(
    store: &impl crate::kernel::store::Source,
    run_id: &str,
    addresses: impl Iterator<Item = &'a str>,
) -> Result<(), SkillRunError> {
    for address in addresses {
        let run = crate::execution::run_record::run_of_address(run_id, address);
        if run == run_id {
            continue;
        }
        match crate::execution::run_record::worked_by(store, &run)? {
            Some((runx_contracts::RunDriver::Managed, skill, method, _)) => {
                return Err(invalid(format!(
                    "turn {address} of {skill}#{method} is runx's to work, so another host cannot work it"
                )));
            }
            Some((runx_contracts::RunDriver::Unassigned, skill, method, _)) => {
                return Err(invalid(format!(
                    "no driver works turn {address} of {skill}#{method}, so nothing can work it"
                )));
            }
            Some((runx_contracts::RunDriver::Attached, ..)) | None => {}
        }
    }
    Ok(())
}

/// Refuse the run `log` holds when an earlier runx started it, before anything is
/// bound, rolled back or delivered: it goes on only under the runx that
/// started it, and only the person's close ends it.
fn refuse_stranded(log: &crate::execution::run_record::RunLog) -> Result<(), SkillRunError> {
    match log.stranded() {
        Ok(Some(stranded)) => Err(invalid(format!("run {}: {}", log.run_id(), stranded.why))),
        Ok(None) | Err(crate::execution::run_record::RunRecordError::UnknownRun { .. }) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// What run `log`'s inbox delivered after version `after` that answers what
/// it waits on now, `waiting`, and the version read through. A driver
/// applies these between its actions; a delivery that answers nothing the
/// run waits on any more is passed over.
pub(super) fn waiting_answers(
    store: &impl crate::kernel::store::Source,
    run_id: &str,
    after: u64,
    waiting: &[crate::execution::run_record::PendingRequest],
) -> Result<(u64, resolution_answers::ResolutionAnswers), SkillRunError> {
    let (read_to, documents) =
        crate::execution::run_record::inbox::delivered_after(store, run_id, after)
            .map_err(crate::execution::run_record::RunRecordError::from)?;
    let mut answers = resolution_answers::ResolutionAnswers::default();
    if documents.is_empty() {
        return Ok((read_to, answers));
    }
    let order = super::run_record::inbox::decision_order(store, run_id)
        .map_err(super::run_record::RunRecordError::from)?;
    for (sequence, delivery) in documents {
        let mut delivered =
            resolution_answers::ResolutionAnswers::from_document(delivery.document, &delivery.by)?;
        delivered.retain_waiting(waiting);
        delivered.after_decisions(&order, sequence);
        if delivered.check_waiting(run_id, waiting).is_ok()
            && check_owners(store, run_id, delivered.agent_work()).is_ok()
        {
            answers.absorb(delivered);
        }
    }
    Ok((read_to, answers))
}

/// Whether a person's answer waits in run `run_id`'s inbox for a driver: it
/// answers what the run waits on now, and nothing has applied it yet. A host
/// that restarted, or replaced itself, before its driver took an answer finds
/// the run this way and drives it on.
///
/// # Errors
///
/// Returns why the run's record or its inbox couldn't be read.
pub fn answered(
    env: &BTreeMap<String, String>,
    cwd: &Path,
    run_id: &str,
) -> Result<bool, SkillRunError> {
    let workspace =
        WorkspaceEnv::new(env.clone(), cwd.to_path_buf()).map_err(RuntimeError::from)?;
    let store = crate::kernel::store::KernelStore::for_project(workspace.paths())
        .map_err(crate::execution::run_record::RunRecordError::from)?;
    let run_id = crate::execution::run_record::validate_run_id(run_id)?;
    Ok(!answers_waiting(&store, run_id)?.is_empty())
}

/// Each request run `run_id` waits on, as `store` reads it, whose answer
/// waits for a driver. The inbox and direct admissions both count
/// while their exact request is still current and unconsumed.
pub(crate) fn answers_waiting(
    store: &impl crate::kernel::store::Source,
    run_id: &str,
) -> Result<std::collections::BTreeSet<String>, SkillRunError> {
    let waiting = crate::execution::run_record::waiting_requests(store, run_id)?;
    if waiting.is_empty() {
        return Ok(std::collections::BTreeSet::new());
    }
    let (_, answers) = waiting_answers(store, run_id, 0, &waiting)?;
    let admitted = super::run_record::admitted_decisions(store, run_id)?;
    Ok(waiting
        .into_iter()
        .filter(|request| {
            answers.get(&request.id, &request.digest).is_some()
                || admitted.iter().any(|answer| {
                    answer.request_id == request.id && answer.request_digest == request.digest
                })
        })
        .map(|request| request.id)
        .collect())
}

/// Per-run choices and explicitly shared native host services. Every entry
/// point retains the same admission, continuation, and receipt semantics.
/// Omitted services use the normal local runtime defaults.
#[derive(Clone, Debug, Default)]
pub(crate) struct SkillRunOverrides {
    /// Select a method by name instead of the manifest default.
    pub(crate) method: Option<String>,
    /// A host's appends that commit in the run's start (the loop contract's
    /// E1): a new run only, never a continuation.
    pub(crate) host_events: Option<crate::kernel::host_streams::HostEvents>,
    /// Native host services shared for the lifetime of a local server session.
    pub(crate) javascript: Option<crate::adapters::javascript::JavaScriptAdapter>,
    /// The registry reference the skill was resolved through, when its method
    /// is one the registry sells: the run buys it (S10).
    pub(crate) purchase: Option<String>,
    /// The registry identity used by the host to choose this method's owner.
    pub(crate) registry: Option<crate::registry::SignedPackage>,
    /// The log of the run a continuation drives, opened as it found the run
    /// paused, so the binding reads the run's record once.
    pub(crate) run_log: Option<crate::execution::run_record::RunLog>,
    /// The `runx/<name>` the run's package bound as when it started, which a
    /// continuation goes on as.
    pub(crate) bundled: Option<String>,
}

pub(crate) struct ResolvedSkillRun<'a> {
    pub(crate) loaded: &'a std::sync::Arc<crate::LoadedSkillPackage>,
    /// Every package the run's closure binds, as admitted.
    pub(crate) packages: crate::skill_package::AdmittedPackages,
    pub(crate) request: &'a SkillRunRequest,
    pub(crate) overrides: &'a SkillRunOverrides,
    pub(crate) effects: &'a RuntimeEffectRegistry,
    pub(crate) skill_dir: &'a Path,
    pub(crate) manifest: &'a SkillMethodManifest,
    pub(crate) method: &'a SkillMethodDefinition,
    pub(crate) package_digest: &'a str,
    pub(crate) closure_digest: Option<&'a str>,
}

/// A skill run bound to its verified package: everything a run of it needs
/// before its record is opened. One binding serves every pass a driver makes,
/// and is the run's one driver: it holds the run's driver lock for as long as
/// it lives, so nothing else advances the run meanwhile, in this process or
/// another, however the run was started or named.
pub(crate) struct BoundRun {
    driver: crate::execution::run_record::DriverLock,
    setup: Vec<runx_contracts::SetupRequirement>,
    connections: runx_contracts::admission::ConnectionSelections,
    /// The request, naming the run the binding drives.
    request: SkillRunRequest,
    overrides: SkillRunOverrides,
    /// The package directory, canonical as the loader resolved it.
    skill_dir: PathBuf,
    /// The packages the run executes, as it admitted them.
    packages: crate::skill_package::AdmittedPackages,
    effects: RuntimeEffectRegistry,
    workspace: WorkspaceEnv,
    receipts: ReceiptServices,
    manifest: SkillMethodManifest,
    method: SkillMethodDefinition,
    package_digest: String,
    closure_digest: Option<String>,
    /// The host's ceiling on the calls the run may have executing at once.
    max_concurrency: crate::MaxConcurrency,
    /// The host's budget of receipts the run's tree may hold.
    max_receipts: Option<usize>,
    /// The run's log, which every pass of this driver reads and writes
    /// through, so a pass reads only what the run committed since the last.
    log: std::sync::OnceLock<crate::execution::run_record::RunLog>,
    /// How far into the run's inbox this driver has taken what was
    /// delivered.
    inbox: std::sync::Mutex<u64>,
    /// What works the children of an attached session's run, made once for
    /// every pass of this driver.
    children: std::sync::OnceLock<std::sync::Arc<crate::host::SessionChildren>>,
}

pub(crate) fn execute_skill_run_with_overrides(
    request: &SkillRunRequest,
    overrides: &SkillRunOverrides,
    effects: &RuntimeEffectRegistry,
) -> Result<RunResult, SkillRunError> {
    execute_bound_skill_run_with_overrides(request, overrides, effects, None, None)
}

pub(crate) fn execute_bound_skill_run_with_overrides(
    request: &SkillRunRequest,
    overrides: &SkillRunOverrides,
    effects: &RuntimeEffectRegistry,
    expected_package_digest: Option<&str>,
    expected_closure_digest: Option<&str>,
) -> Result<RunResult, SkillRunError> {
    let paths = crate::RunxPaths::resolve(&request.env, &request.cwd);
    if let Some(id) = &request.run_id
        && overrides.host_events.is_none()
        && crate::execution::run_record::sealed_head(&paths, id)?
    {
        let log = run_log(&paths, id)?;
        let (Some(started), true) = log.start_and_seal()? else {
            return Err(invalid("missing recorded seal"));
        };
        let mut selected = overrides.clone();
        let submitted = recorded_submission(
            request,
            overrides.method.as_deref(),
            &paths,
            &started,
            &log,
            true,
            &mut selected.registry,
        )?;
        if let Some(result) = replay_seal(
            &log,
            &submitted,
            Some(&selected),
            overrides.method.as_deref(),
            expected_package_digest,
            expected_closure_digest,
        )? {
            return Ok(result);
        }
    }
    bind_skill_run(
        request,
        overrides,
        effects,
        expected_package_digest,
        expected_closure_digest,
    )?
    .execute()
}

/// The inputs command-line `texts` give the method of `skill_path` that a run
/// with `method` selects: each read by its declaration, never guessed. A text
/// for an input the method does not declare is refused.
pub fn method_inputs_from_text(
    skill_path: &Path,
    method: Option<&str>,
    texts: &BTreeMap<String, String>,
) -> Result<JsonObject, SkillRunError> {
    let loaded = crate::load_validated_skill_package(skill_path)?;
    // A plain skill declares no inputs: each text is given its turn whole,
    // as data (`plain`).
    let Some(manifest) = loaded.manifest() else {
        return Ok(texts
            .iter()
            .map(|(name, text)| (name.clone(), JsonValue::String(text.clone())))
            .collect());
    };
    declared_inputs_from_text(selected_method(manifest, method)?, texts)
}

/// Read command input text against a method that was already verified.
///
/// # Errors
///
/// Returns an error for unknown names and invalid values.
pub fn declared_inputs_from_text(
    method: &SkillMethodDefinition,
    texts: &BTreeMap<String, String>,
) -> Result<JsonObject, SkillRunError> {
    texts
        .iter()
        .map(|(name, text)| {
            let declared = method.inputs.get(name).ok_or_else(|| {
                invalid(format!(
                    "method {} declares no input {name}; it takes {}",
                    method.name,
                    declared_names(method)
                ))
            })?;
            declared
                .value_from_text(text)
                .map(|value| (name.clone(), value))
                .map_err(|reason| invalid(format!("input {name} {reason}")))
        })
        .collect()
}

fn declared_names(method: &SkillMethodDefinition) -> String {
    if method.inputs.is_empty() {
        return "no inputs".to_owned();
    }
    method
        .inputs
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

/// A binding's failure as a run's: a package that can't be read, or a kept
/// closure that can't be, is the runtime's error, and a binding that doesn't
/// verify is an invalid request.
pub(crate) fn bind_error(error: crate::skill_package::kept::BindError) -> SkillRunError {
    match error {
        crate::skill_package::kept::BindError::Load(error)
        | crate::skill_package::kept::BindError::Kept(error) => error.into(),
        crate::skill_package::kept::BindError::Binding(error) => invalid(error.to_string()),
    }
}

/// Load the request's skill, verify it against the digests a caller pins,
/// and bind the run to it. Pinned to a closure that's kept, it binds the kept
/// code its run was admitted with (E5).
pub(crate) fn bind_skill_run(
    request: &SkillRunRequest,
    overrides: &SkillRunOverrides,
    effects: &RuntimeEffectRegistry,
    expected_package_digest: Option<&str>,
    expected_closure_digest: Option<&str>,
) -> Result<BoundRun, SkillRunError> {
    let paths = crate::paths::RunxPaths::resolve(&request.env, &request.cwd);
    // A run that has started continues on what its record says it started
    // under, whether it's resumed or started again by its id, as one whose
    // driver died is: its pins are its own, and its kept closure is bound. A
    // continuation that opened the run's log brings those digests already, so
    // the record is read once.
    if overrides.run_log.is_some() {
        let pins = crate::skill_package::kept::Pins {
            caller_tools: None,
            package_digest: expected_package_digest,
            closure_digest: expected_closure_digest,
            continuation: true,
            bundled: overrides.bundled.as_deref(),
        };
        return bind_pinned(request, overrides, effects, &paths, pins);
    }
    let log = request
        .run_id
        .as_deref()
        .map(|id| run_log(&paths, id))
        .transpose()?;
    let (recorded, sealed) = log
        .as_ref()
        .map(crate::RunLog::start_and_seal)
        .transpose()?
        .unwrap_or_default();
    let pins = request_pins(
        recorded.as_deref(),
        expected_package_digest,
        expected_closure_digest,
    )?;
    if let (Some(started), Some(log)) = (recorded.as_deref(), log.as_ref()) {
        let mut selected = overrides.clone();
        let original = recorded_submission(
            request,
            overrides.method.as_deref(),
            &paths,
            started,
            log,
            sealed,
            &mut selected.registry,
        )?;
        if selected.method.is_none()
            && original.skill_path != request.skill_path
            && started.bundled.as_deref() == Some(plain::AGENT)
        {
            selected.method = Some(started.method.clone());
        }
        return bind_pinned(&original, &selected, effects, &paths, pins);
    }
    bind_pinned(request, overrides, effects, &paths, pins)
}

fn check_source(
    request: &SkillRunRequest,
    directory: &Path,
    started: &crate::execution::run_record::Started,
) -> Result<(), SkillRunError> {
    crate::skill_package::check_submitted_source(directory, &started.package_digest)?;
    if request.skill_path != directory {
        crate::skill_package::check_submitted_source(&request.skill_path, &started.package_digest)?;
    }
    Ok(())
}

/// Seals are read from their verified root alone. Interpreting a
/// restated packet input also requires its schema to be part of the
/// admitted closure. Control validates the whole input declaration
/// before applying workspace defaults. Empty resumes never need it.
pub(crate) fn submitted_package(
    paths: &crate::RunxPaths,
    started: &crate::execution::run_record::Started,
    supplied: Option<&JsonObject>,
) -> Result<std::sync::Arc<crate::LoadedSkillPackage>, SkillRunError> {
    let root = crate::skill_package::kept::declaration(paths, started)?;
    let uses_packet = root
        .manifest()
        .and_then(|m| m.methods.get(&started.method))
        .is_some_and(|method| {
            method.inputs.iter().any(|(key, input)| {
                input.packet.is_some() && supplied.is_none_or(|inputs| inputs.contains_key(key))
            })
        });
    if !uses_packet || started.bundled.is_some() {
        return Ok(root);
    }
    Ok(crate::skill_package::kept::input_declaration(
        paths, started, &root,
    )?)
}

/// Match a submitted package, including the manual whose turn was
/// admitted under the bundled agent. Never execute a manual on this path.
pub(super) fn recorded_submission(
    request: &SkillRunRequest,
    method: Option<&str>,
    paths: &crate::RunxPaths,
    started: &crate::execution::run_record::Started,
    log: &crate::execution::run_record::RunLog,
    sealed: bool,
    registry: &mut Option<crate::registry::SignedPackage>,
) -> Result<SkillRunRequest, SkillRunError> {
    match continuation_directory(paths, &request.skill_path, started, sealed) {
        Ok(directory) => {
            // An answer continues the retained installation. Only an
            // explicit submission or seal lookup restates the source.
            if sealed || request.answers.is_none() {
                check_source(request, &directory, started)?;
            }
            if let Some(expected) = registry.as_ref() {
                let loaded = crate::skill_package::kept::declaration(paths, started)?;
                crate::identity::check_registry(&loaded, Some(expected), &request.env)
                    .map_err(invalid)?;
            }
            Ok(SkillRunRequest {
                skill_path: directory,
                ..request.clone()
            })
        }
        Err(_)
            if started.bundled.as_deref() == Some(plain::AGENT)
                && started.method == plain::METHOD =>
        {
            let record = log
                .load()?
                .ok_or_else(|| invalid("missing recorded turn"))?;
            check_requested_authority(request, started)?;
            plain::recorded_turn(
                request,
                method,
                paths,
                started,
                &record,
                registry.take().as_ref(),
            )
        }
        Err(error) => Err(error),
    }
}

/// Select by the recorded directory. A document or link used on an
/// explicit submission can name that directory but cannot redirect it.
pub(crate) fn continuation_directory(
    paths: &crate::RunxPaths,
    supplied: &Path,
    started: &crate::execution::run_record::Started,
    sealed: bool,
) -> Result<std::path::PathBuf, SkillRunError> {
    let recorded = recorded_directory(paths, started, sealed)?;
    if !same_installation(paths, &recorded, started, sealed)? {
        return Err(invalid(
            "submitted path does not name the recorded skill directory",
        ));
    }
    let same = |path: &Path| paths.named(path) == paths.named(&recorded);
    if same(supplied)
        || supplied == paths.installed(&started.skill_path)
        || (!supplied.is_dir()
            && matches!(
                supplied.file_name().and_then(|name| name.to_str()),
                Some("SKILL.md" | runx_parser::PROFILE_FILE)
            )
            && supplied.parent().is_some_and(same))
    {
        return Ok(recorded);
    }
    let resolved = crate::skill_package::resolve_skill_package_directory(supplied)
        .ok()
        .and_then(|dir| std::fs::canonicalize(dir).ok());
    if resolved.as_deref().is_some_and(same) {
        return Ok(recorded);
    }
    Err(invalid("submitted path does not name the recorded skill"))
}

/// Earlier writers could record a profile or manual. Ask the retained
/// package which directory that spelling selected. A replacement symlink
/// is never evidence of what the run admitted.
fn recorded_directory(
    paths: &crate::RunxPaths,
    started: &crate::execution::run_record::Started,
    sealed: bool,
) -> Result<std::path::PathBuf, SkillRunError> {
    let recorded = paths.installed(&started.skill_path);
    if matches!(
        recorded.file_name().and_then(|base| base.to_str()),
        Some("SKILL.md" | runx_parser::PROFILE_FILE)
    ) {
        if sealed {
            let declaration = crate::skill_package::kept::declaration(paths, started)?;
            // A previous writer could also keep only a different
            // installation of identical code. A basename alone cannot
            // turn the recorded directory into a document in its parent.
            if recorded.parent() == Some(declaration.directory.as_path()) {
                return Ok(declaration.directory.clone());
            }
            return Ok(recorded);
        }
        if let Some(bound) = crate::skill_package::kept::kept(
            paths.project(),
            started_pins(started),
            Some(&recorded),
        )
        .map_err(bind_error)?
        {
            return Ok(bound.loaded.directory.clone());
        }
        if started.bundled.is_some()
            && let Some(parent) = recorded.parent()
        {
            return Ok(parent.to_path_buf());
        }
    }
    Ok(recorded)
}

/// A historical closure can represent several runs in separate
/// workspaces even when only its first installation was retained.
pub(super) fn same_installation(
    paths: &crate::RunxPaths,
    directory: &Path,
    started: &crate::execution::run_record::Started,
    sealed: bool,
) -> Result<bool, SkillRunError> {
    let directory = paths.installed(&paths.named(directory));
    let same_directory = || -> Result<bool, SkillRunError> {
        Ok(paths.installed(&started.skill_path) == directory
            || recorded_directory(paths, started, sealed)? == directory)
    };
    let Some(original) = &started.execution_workspace else {
        if sealed {
            return same_directory();
        }
        return Err(invalid(
            "this earlier run records no execution workspace. Verify the original directory and closure before using runx resume --confirm-workspace",
        ));
    };
    let same_workspace = if original.is_absolute() {
        paths.workspace().canonicalize().ok().as_ref() == Some(original)
    } else {
        *original == paths.execution_workspace()
    };
    Ok(same_workspace && same_directory()?)
}

pub(super) fn request_pins<'a>(
    recorded: Option<&'a crate::execution::run_record::Started>,
    expected_package_digest: Option<&'a str>,
    expected_closure_digest: Option<&'a str>,
) -> Result<crate::skill_package::kept::Pins<'a>, SkillRunError> {
    Ok(match recorded {
        Some(started) => {
            if expected_package_digest.is_some_and(|pinned| pinned != started.package_digest)
                || expected_closure_digest.is_some_and(|pinned| pinned != started.closure_digest)
            {
                return Err(invalid(
                    "a continuation's pinned digests must be the ones its run started under",
                ));
            }
            started_pins(started)
        }
        None => crate::skill_package::kept::Pins {
            caller_tools: None,
            package_digest: expected_package_digest,
            closure_digest: expected_closure_digest,
            continuation: false,
            bundled: None,
        },
    })
}

/// Bind the request's skill against `pins`, its kept closure when they're
/// its run's own and it's kept.
fn bind_pinned(
    request: &SkillRunRequest,
    overrides: &SkillRunOverrides,
    effects: &RuntimeEffectRegistry,
    paths: &crate::paths::RunxPaths,
    pins: crate::skill_package::kept::Pins<'_>,
) -> Result<BoundRun, SkillRunError> {
    // A run that started on a skill runx bundles goes on as that skill, from
    // the home's copy of the bytes it started on (run-across-upgrades.md).
    // One that can't have them says so, never that its terms don't cover
    // what its package would read as instead.
    let started_on = pins.bundled.filter(|_| pins.continuation);
    let cant = |name: &str, why: &str| {
        invalid(format!(
            "run {} started on {name}, and {why}, so it can't go on with the skill it started with",
            request.run_id.as_deref().unwrap_or("this")
        ))
    };
    let bound =
        match crate::skill_package::kept::package(&request.skill_path, paths.project(), pins) {
            Ok(bound) => bound,
            Err(crate::skill_package::kept::BindError::Load(_))
                if !request.skill_path.exists()
                    && let Some(name) = &started_on =>
            {
                return Err(cant(name, "the copy it started on is gone"));
            }
            Err(error) => return Err(bind_error(error)),
        };
    let loaded = std::sync::Arc::clone(&bound.loaded);
    crate::identity::check_registry(&loaded, overrides.registry.as_ref(), &request.env)
        .map_err(invalid)?;
    let skill_dir = loaded.directory.clone();
    // A plain skill runs as runx's agent's turn, its manual as guidance.
    let Some(manifest) = loaded.manifest().cloned() else {
        let request = plain::as_agent_turn(
            request,
            &loaded,
            overrides.method.as_deref(),
            overrides.registry.as_ref(),
        )?;
        let overrides = SkillRunOverrides {
            method: Some(plain::METHOD.to_owned()),
            host_events: overrides.host_events.clone(),
            javascript: overrides.javascript.clone(),
            purchase: overrides.purchase.clone(),
            registry: None,
            run_log: overrides.run_log.clone(),
            bundled: overrides.bundled.clone(),
        };
        return bind_pinned(&request, &overrides, effects, paths, pins);
    };
    let method = selected_method(&manifest, overrides.method.as_deref())?.clone();
    // A host that claims a run's start in its own record (E1), as a loop's
    // wake or person's run does, starts the methods its skill offers that
    // host; any other start is a standalone run.
    if !pins.continuation && overrides.host_events.is_none() {
        method
            .require_launch(runx_contracts::views::SkillLaunch::Run)
            .map_err(invalid)?;
    }
    let package_digest = loaded.package.package_digest.clone();
    // The closure resolves in the workspace the run executes in, so what it
    // admits is what the run's steps reach.
    let workspace =
        WorkspaceEnv::new(request.env.clone(), request.cwd.clone()).map_err(RuntimeError::from)?;
    let binding = match bound.bind(&method.name, workspace.env(), paths, pins) {
        Ok(binding) => binding,
        Err(crate::skill_package::kept::BindError::Binding(
            crate::skill_package::SkillInspectionError::PackageDigestMismatch { .. },
        )) if let Some(name) = &started_on => {
            return Err(cant(name, "the copy it started on has changed"));
        }
        Err(error) => return Err(bind_error(error)),
    };
    bind_resolved(
        ResolvedSkillRun {
            loaded: &loaded,
            packages: binding.packages,
            request,
            overrides,
            effects,
            skill_dir: &skill_dir,
            manifest: &manifest,
            method: &method,
            package_digest: &package_digest,
            closure_digest: binding.closure_digest.as_deref(),
        },
        false,
    )
}

fn check_requested_authority(
    request: &SkillRunRequest,
    started: &crate::execution::run_record::Started,
) -> Result<(), SkillRunError> {
    if request.run_authority
        != started
            .run_authority
            .clone()
            .map(crate::kernel::admission::requested_authority)
    {
        return Err(invalid(
            "run identity cannot replace its original run authority",
        ));
    }
    Ok(())
}

/// A submission can find the ID occupied on the first read or only
/// after acquiring its driver. Compare the caller's actual terms and
/// inputs in both cases, before accepting a retry.
fn check_submission(
    request: &SkillRunRequest,
    record: &crate::execution::run_record::RunRecord,
    definition: &SkillMethodDefinition,
) -> Result<(), SkillRunError> {
    let crate::execution::run_record::Origin::Run(started) = &record.origin else {
        return Err(invalid("a submission must name a root run"));
    };
    check_requested_authority(request, started)?;
    // A retransmitted brief is stamped again on arrival. Check the
    // entire entry except that timestamp and retain the original.
    let mut current = request.current_context.clone();
    for (entry, prior) in current.iter_mut().zip(&record.context.current) {
        if entry.r#type.as_str() == "runx.skill.brief"
            && entry.origin.producer.skill.as_str() == "runx/control"
            && entry.origin.producer.method.as_str() == "skill_run"
        {
            entry.origin.created_at.clone_from(&prior.origin.created_at);
        }
    }
    if started.act != request.act
        || current != record.context.current
        || request.historical_context != record.context.historical
    {
        return Err(invalid(
            "this submission already named a different act or context",
        ));
    }
    let inputs = crate::input_contract::materialize_complete_method_inputs(
        &definition.inputs,
        &definition.input_constraints,
        &request.inputs,
    )
    .map_err(|error| error.into_runtime_error())?;
    if inputs != record.inputs {
        return Err(invalid("this submission already named different inputs"));
    }
    Ok(())
}

/// A retransmitted submission acknowledges the existing run, even while
/// its driver holds it. A changed request cannot take over the same id.
pub(crate) fn submitted_run(
    request: &SkillRunRequest,
    method: &str,
    package_digest: &str,
    registry: Option<&crate::registry::SignedPackage>,
) -> Result<Option<RunResult>, SkillRunError> {
    use crate::execution::run_record::{Origin, RunLog, validate_run_id};
    let Some(run_id) = request.run_id.as_deref() else {
        return Ok(None);
    };
    let paths = crate::paths::RunxPaths::resolve(&request.env, &request.cwd);
    let store = crate::kernel::store::KernelStore::for_project(&paths)
        .map_err(crate::execution::run_record::RunRecordError::from)?;
    let log = RunLog::open(store, validate_run_id(run_id)?)?.reading();
    let Some(record) = log.load()? else {
        return Ok(None);
    };
    let Origin::Run(started) = &record.origin else {
        return Err(invalid("a submission must name a root run"));
    };
    if started.method != method || started.package_digest != package_digest {
        return Err(invalid(
            "this submission already named a different skill or method",
        ));
    }
    let directory = continuation_directory(
        &paths,
        &request.skill_path,
        started,
        record.sealed.is_some(),
    )?;
    check_source(request, &directory, started)?;
    let loaded = submitted_package(&paths, started, None)?;
    let manifest = loaded
        .manifest()
        .ok_or_else(|| invalid("skill has no methods"))?;
    let definition = selected_method(manifest, Some(method))?;
    let signed = if registry.is_some() {
        crate::identity::signed_skill(&loaded, &request.env, &paths).map_err(invalid)?
    } else {
        None
    };
    purchase_route(
        &SkillRunOverrides {
            registry: registry.cloned(),
            ..Default::default()
        },
        Some(started),
        signed.as_ref(),
        definition.offer.is_some(),
    )?;
    check_submission(request, &record, definition)?;
    // A setup wait is rechecked under the driver, even on a submission retry.
    Ok((record.sealed.is_some() || record.setup.is_none()).then(|| RunResult::accepted(run_id)))
}

/// The package and closure digests run `run_id`'s record says it started
/// under, when it has started. A run started again by its id goes on only as
/// a resume would: one an earlier runx started is refused before anything is
/// bound, rolled back or sealed.
pub(crate) fn started_under(
    paths: &crate::paths::RunxPaths,
    run_id: &str,
) -> Result<(Option<Box<crate::execution::run_record::Started>>, bool), SkillRunError> {
    let log = run_log(paths, run_id)?;
    Ok(log.start_and_seal()?)
}

pub(crate) fn run_log(
    paths: &crate::RunxPaths,
    run_id: &str,
) -> Result<crate::execution::run_record::RunLog, SkillRunError> {
    let store = crate::kernel::store::KernelStore::for_project(paths)
        .map_err(crate::execution::run_record::RunRecordError::from)?;
    let log = crate::execution::run_record::RunLog::open(
        store,
        crate::execution::run_record::validate_run_id(run_id)?,
    )?;
    refuse_stranded(&log)?;
    Ok(log)
}

fn started_pins(
    started: &crate::execution::run_record::Started,
) -> crate::skill_package::kept::Pins<'_> {
    crate::skill_package::kept::Pins {
        caller_tools: None,
        package_digest: Some(&started.package_digest),
        closure_digest: Some(&started.closure_digest),
        continuation: true,
        bundled: started.bundled.as_deref(),
    }
}

/// The method whose output declarations apply to a run, even after a
/// workspace edit. Verify its package and closure just as a continuation does.
///
/// # Errors
///
/// Returns why the run or its admitted method could not be read or verified.
pub fn admitted_method(
    env: &BTreeMap<String, String>,
    cwd: &Path,
    run_id: &str,
) -> Result<runx_parser::SkillMethodDefinition, SkillRunError> {
    let paths = crate::RunxPaths::resolve(env, cwd);
    let (started, sealed) = started_under(&paths, run_id)?;
    let started = started.ok_or_else(|| invalid("the run hasn't started"))?;
    let loaded = if sealed {
        crate::skill_package::kept::declaration(&paths, &started)?
    } else {
        let pins = started_pins(&started);
        let directory = continuation_directory(
            &paths,
            &paths.installed(&started.skill_path),
            &started,
            false,
        )?;
        let bound = crate::skill_package::kept::package(&directory, paths.project(), pins)
            .map_err(bind_error)?;
        bound
            .bind(&started.method, env, &paths, pins)
            .map_err(bind_error)?;
        bound.loaded
    };
    loaded
        .manifest()
        .and_then(|manifest| manifest.methods.get(&started.method))
        .cloned()
        .ok_or_else(|| invalid("the run has no declared method"))
}

/// What continues a paused run: the run, where its receipts go, and what
/// its host brings.
pub(crate) struct Continuation<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) receipt_dir: Option<&'a Path>,
    pub(crate) env: &'a BTreeMap<String, String>,
    pub(crate) cwd: &'a Path,
    pub(crate) answers: Option<&'a crate::execution::orchestrator::Answers>,
    pub(crate) drive: crate::execution::orchestrator::DrivePolicy,
    /// Digests a caller pins; each must be the one the run started under.
    pub(crate) package_digest: Option<&'a str>,
    pub(crate) closure_digest: Option<&'a str>,
}

fn receipt_steps(
    record: &super::run_record::RunRecord,
    log: &super::run_record::RunLog,
) -> Result<Vec<super::engine::StepRun>, SkillRunError> {
    use super::run_record::Replayed;
    let mut steps = record
        .facts
        .iter()
        .filter_map(|fact| match fact {
            Replayed::Step(run) => Some(run.as_ref().clone()),
            Replayed::Skipped(_) => None,
        })
        .collect::<Vec<_>>();
    // The run seals now, so the receipts its steps hold by digest are read.
    for step in &mut steps {
        step.read_recorded_nested(log.store())
            .map_err(crate::execution::run_record::RunRecordError::from)?;
    }
    Ok(steps)
}

/// Restore a sealed standalone run's receipt copies from its record.
/// Returns false while the run is open. No step, answer or package is
/// needed to finish a write that failed after the seal committed.
///
/// # Errors
/// Reports unreadable records, missing nested receipts or a failed write.
pub fn restore_sealed_receipts(
    workspace: &WorkspaceEnv,
    run_id: &str,
) -> Result<bool, SkillRunError> {
    restore_receipts(workspace, run_id, crate::receipts::store::Mutation::Repair)
}

/// Finish a host export only while the exact seal is still pending.
/// Returns false for open runs. Completed exports need no further work.
///
/// # Errors
/// Returns why the run could not be checked or its export completed.
pub fn recover_receipt_export(
    workspace: &WorkspaceEnv,
    run_id: &str,
) -> Result<bool, SkillRunError> {
    restore_receipts(workspace, run_id, crate::receipts::store::Mutation::Recover)
}

fn restore_receipts(
    workspace: &WorkspaceEnv,
    run_id: &str,
    mode: crate::receipts::store::Mutation,
) -> Result<bool, SkillRunError> {
    use super::run_record::{Origin, RunLog, RunRecordError, validate_run_id};
    use crate::kernel::store::Source as _;
    let id = validate_run_id(run_id)?;
    if !super::run_record::sealed_head(workspace.paths(), id)? {
        return Ok(false);
    }
    let store = crate::kernel::store::KernelStore::for_project(workspace.paths())
        .map_err(RunRecordError::from)?;
    let log = RunLog::open(store, id)?.reading();
    let record = log.load()?.ok_or_else(|| invalid("missing sealed run"))?;
    if !matches!(record.origin, Origin::Run(_)) {
        return Err(invalid("a child run has no standalone receipt copies"));
    }
    let sealed = record
        .sealed
        .as_ref()
        .ok_or_else(|| invalid("missing run seal"))?;
    let registration = export_registration(workspace.env(), workspace.cwd(), None)?;
    if matches!(mode, crate::receipts::store::Mutation::Recover)
        && let Some(key) = &registration
        && !log
            .store()
            .export_pending(key, id, sealed.receipt.id.as_str())
            .map_err(RunRecordError::from)?
    {
        return Ok(true);
    }
    let steps = receipt_steps(&record, &log)?;
    let receipts =
        ReceiptServices::resolve(workspace).map_err(|error| invalid(error.to_string()))?;
    write_recorded_receipts(
        &receipts,
        &workspace.receipt_path(None),
        registration.as_deref(),
        &steps,
        &sealed.receipt,
        &log,
        mode,
    )?;
    Ok(true)
}

/// A registration is a lookup key only. Never use a database value as a
/// filesystem destination. A one-off explicit copy belongs to its caller.
fn export_registration(
    env: &BTreeMap<String, String>,
    cwd: &Path,
    directory: Option<&Path>,
) -> Result<Option<String>, SkillRunError> {
    if directory.is_some() {
        return Ok(None);
    }
    let location =
        crate::WorkspaceLocation::served(env, cwd).map_err(|e| invalid(e.to_string()))?;
    let bytes =
        runx_contracts::to_canonical_bytes(&location).map_err(|e| invalid(e.to_string()))?;
    Ok(Some(runx_contracts::sha256_prefixed(&bytes)))
}

/// Root runs whose copies have yet to be published to this registration.
///
/// # Errors
/// Returns why the project or its registered location could not be read.
pub fn pending_receipt_exports(workspace: &WorkspaceEnv) -> Result<Vec<String>, SkillRunError> {
    use crate::kernel::store::Source;
    let Some(key) = export_registration(workspace.env(), workspace.cwd(), None)? else {
        return Ok(Vec::new());
    };
    if !workspace
        .paths()
        .project()
        .join(crate::kernel::store::KERNEL_STORE_FILE)
        .is_file()
    {
        return Ok(Vec::new());
    }
    crate::kernel::store::KernelStore::for_project(workspace.paths())
        .and_then(|store| store.pending_exports(&key))
        .map_err(crate::RunRecordError::from)
        .map_err(Into::into)
}

fn write_recorded_receipts(
    receipts: &ReceiptServices,
    path: &crate::receipts::paths::ResolvedReceiptPath,
    registration: Option<&str>,
    steps: &[super::engine::StepRun],
    receipt: &runx_contracts::Receipt,
    log: &crate::RunLog,
    mode: crate::receipts::store::Mutation,
) -> Result<(), SkillRunError> {
    receipts.write_sealed_receipts(
        steps
            .iter()
            .flat_map(|step| step.nested_receipts.iter().chain([&step.receipt]))
            .chain([receipt]),
        path,
        log.store(),
        mode,
        registration.map(|registration| crate::receipts::store::SealExport {
            registration,
            run: log.run_id(),
            receipt: receipt.id.as_str(),
        }),
    )?;
    Ok(())
}

/// Seal run `run_id` with its host's close, from its record alone: any run
/// that is not sealed, whether it waits at an act or stopped between steps.
/// Nothing is bound first, so a package or closure that changed
/// since the run started never traps it open, and an effect the run left
/// unconfirmed stays unconfirmed. The close holds the run's driver lock, so
/// a live driver refuses it.
pub(crate) fn close_run(continuation: Continuation<'_>) -> Result<RunResult, SkillRunError> {
    use crate::execution::run_record::{Origin, RunLog, validate_run_id};

    let Some(answers) = continuation.answers else {
        return Err(invalid("a close names its outcome"));
    };
    let document = &answers.document;
    if !document.answers.is_empty()
        || !document.approvals.is_empty()
        || document.standing_approvals.is_some()
    {
        return Err(invalid("a close comes alone, without answers or approvals"));
    }
    let Some(close) = document.close else {
        return Err(invalid("a close names its outcome"));
    };
    let run_id = validate_run_id(continuation.run_id)?;
    let workspace = WorkspaceEnv::new(continuation.env.clone(), continuation.cwd.to_path_buf())
        .map_err(RuntimeError::from)?;
    let receipts = ReceiptServices::resolve(&workspace)
        .map_err(|error| SkillRunError::Invalid(error.to_string()))?;
    let _driver = crate::execution::run_record::DriverLock::acquire(workspace.paths(), run_id)?;
    let store = crate::kernel::store::KernelStore::for_project(workspace.paths())
        .map_err(crate::execution::run_record::RunRecordError::from)?;
    let log = RunLog::open(store, run_id)?;
    let record = log
        .load()?
        .ok_or_else(|| invalid(format!("run {run_id} has no record in this workspace")))?;
    let Origin::Run(started) = &record.origin else {
        return Err(invalid("a child run closes only with its parent"));
    };
    if record.sealed.is_some() {
        return Err(invalid(format!(
            "run {run_id} is sealed; only an open run closes"
        )));
    }
    for (label, pinned, recorded) in [
        (
            "package",
            continuation.package_digest,
            &started.package_digest,
        ),
        (
            "closure",
            continuation.closure_digest,
            &started.closure_digest,
        ),
    ] {
        if let Some(pinned) = pinned
            && pinned != recorded
        {
            return Err(invalid(format!(
                "the {label} digest {pinned} is not the one run {run_id} started under ({recorded})"
            )));
        }
    }
    // A closed run leaves no change half-applied: once it's known to be
    // this open run's to close, never before.
    crate::filesystem::recover(
        log.store(),
        run_id,
        workspace.paths().workspace(),
        started.can_relocate(),
        || {
            // This callback runs only for an outstanding filesystem bundle.
            // Closing a run without one needs no package or source tree.
            let paths = workspace.paths();
            // For an unmarked run, only the journal itself establishes
            // where to close its changes. Never use a closure placement.
            let matches = started.execution_workspace.is_none()
                || same_installation(paths, &paths.installed(&started.skill_path), started, false)
                    .map_err(|error| RuntimeError::ContinuationRejected {
                        reason: error.to_string(),
                    })?;
            if !matches {
                return Err(RuntimeError::ContinuationRejected {
                    reason: "the run belongs to another workspace or skill directory".into(),
                });
            }
            crate::workspace_lock::WorkspaceLock::take(
                workspace.paths(),
                workspace.env(),
                crate::workspace_lock::LockMode::Alone,
            )
        },
    )?;
    let steps = receipt_steps(&record, &log)?;
    let receipt = crate::receipts::workflow_receipt_with_ending(
        RunScope {
            run_id,
            workflow_name: &started.skill,
        },
        &steps,
        &crate::time::now_iso8601(),
        crate::receipts::WorkflowEnding {
            outcome: close.outcome.into(),
            reason: Some(runx_contracts::SealReason::HostClosed),
        },
        receipts.signature_config().signature_policy(),
    )?;
    // A closed run's result is nothing: it stopped before it produced one.
    let result = JsonValue::Object(JsonObject::new());
    // A close is the channel's person's when it carries one, as an approval
    // would be, and its agent's otherwise.
    let closed_by = answers.by.person.as_ref().unwrap_or(&answers.by.agent);
    let registration =
        export_registration(workspace.env(), workspace.cwd(), continuation.receipt_dir)?;
    log.record_closed(&receipt, &result, closed_by, registration.clone())?;
    write_recorded_receipts(
        &receipts,
        &workspace.receipt_path(continuation.receipt_dir),
        registration.as_deref(),
        &steps,
        &receipt,
        &log,
        crate::receipts::store::Mutation::CopySeal,
    )?;
    Ok(sealed_output(
        &started.skill,
        &started.method,
        run_id,
        &InvocationOutput::runtime_success(result.clone(), 0),
        &result,
        SkillOutputDiagnostics::default(),
        &receipt,
    ))
}

/// A sealed run is a receipt lookup. Never try to admit its method again.
pub(crate) fn resume_run(
    continuation: Continuation<'_>,
    effects: &RuntimeEffectRegistry,
    mut progress: Option<&mut Option<u64>>,
) -> Result<RunResult, SkillRunError> {
    let paths = crate::RunxPaths::resolve(continuation.env, continuation.cwd);
    let log = run_log(&paths, continuation.run_id)?;
    if let Some(marker) = progress.as_deref_mut() {
        *marker = log.execution_sequence();
    }
    let recover = continuation
        .answers
        .is_some_and(|answers| answers.document == runx_contracts::ResumeDocument::default());
    let (started, sealed) = log
        .continuation_start(recover)?
        .ok_or_else(|| invalid(format!("run {} is not paused", continuation.run_id)))?;
    if sealed {
        let request = SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            // Only resume is constructed from the record. Every caller
            // explicitly submitting a package must state its own terms.
            run_authority: started
                .run_authority
                .clone()
                .map(crate::kernel::admission::requested_authority),
            act: None,
            skill_path: paths.installed(&started.skill_path),
            receipt_dir: continuation.receipt_dir.map(Path::to_path_buf),
            run_id: Some(continuation.run_id.to_owned()),
            answers: continuation.answers.cloned(),
            inputs: JsonObject::new(),
            env: continuation.env.clone(),
            cwd: continuation.cwd.to_path_buf(),
            drive: continuation.drive,
        };
        return replay_seal(
            &log,
            &request,
            None,
            Some(&started.method),
            continuation.package_digest,
            continuation.closure_digest,
        )?
        .ok_or_else(|| invalid("missing recorded seal"));
    }
    let bound = bind_open_run(continuation, effects, log.clone(), *started)?;
    let result = bound.execute();
    if let Some(marker) = progress {
        *marker = log.execution_sequence().or(*marker);
    }
    result
}

/// Bind a paused run again: its skill, method and digests come from its
/// record, never from the caller.
pub(crate) fn bind_paused_run(
    continuation: Continuation<'_>,
    effects: &RuntimeEffectRegistry,
) -> Result<BoundRun, SkillRunError> {
    let paths = crate::RunxPaths::resolve(continuation.env, continuation.cwd);
    let log = run_log(&paths, continuation.run_id)?;
    let Some((paused, false)) = log.continuation_start(false)? else {
        return Err(invalid(format!(
            "run {} is not paused",
            continuation.run_id
        )));
    };
    bind_open_run(continuation, effects, log, *paused)
}

fn bind_open_run(
    continuation: Continuation<'_>,
    effects: &RuntimeEffectRegistry,
    log: crate::execution::run_record::RunLog,
    paused: crate::execution::run_record::Started,
) -> Result<BoundRun, SkillRunError> {
    check_pins(
        &continuation,
        &paused.package_digest,
        &paused.closure_digest,
    )?;
    bind_skill_run(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: crate::paths::RunxPaths::resolve(continuation.env, continuation.cwd)
                .installed(&paused.skill_path),
            receipt_dir: continuation.receipt_dir.map(Path::to_path_buf),
            run_id: Some(continuation.run_id.to_owned()),
            answers: continuation.answers.cloned(),
            inputs: JsonObject::new(),
            env: continuation.env.clone(),
            cwd: continuation.cwd.to_path_buf(),
            drive: continuation.drive,
        },
        &SkillRunOverrides {
            method: Some(paused.method),
            purchase: paused.purchase,
            run_log: Some(log),
            bundled: paused.bundled,
            ..SkillRunOverrides::default()
        },
        effects,
        Some(&paused.package_digest),
        Some(&paused.closure_digest),
    )
}

/// A continuation's pinned digests must be the ones its run started under.
fn check_pins(
    continuation: &Continuation<'_>,
    package_digest: &str,
    closure_digest: &str,
) -> Result<(), SkillRunError> {
    for (label, pinned, recorded) in [
        ("package", continuation.package_digest, package_digest),
        ("closure", continuation.closure_digest, closure_digest),
    ] {
        if let Some(pinned) = pinned
            && pinned != recorded
        {
            return Err(invalid(format!(
                "the {label} digest {pinned} is not the one run {} started under ({recorded})",
                continuation.run_id
            )));
        }
    }
    Ok(())
}

/// Use only the retained declaration to decode the recorded steps. A
/// completed run neither grants executable authority nor resolves tools.
pub(crate) fn replay_seal(
    log: &crate::execution::run_record::RunLog,
    request: &SkillRunRequest,
    submission: Option<&SkillRunOverrides>,
    method: Option<&str>,
    package_digest: Option<&str>,
    closure_digest: Option<&str>,
) -> Result<Option<RunResult>, SkillRunError> {
    use crate::execution::run_record::Origin;
    let Some(record) = log.load()?.filter(|record| record.sealed.is_some()) else {
        return Ok(None);
    };
    let Origin::Run(started) = &record.origin else {
        return Err(invalid("a child run continues only through its parent"));
    };
    request_pins(Some(started), package_digest, closure_digest)?;
    if let Some(answers) = &request.answers {
        let mut brought = resolution_answers::ResolutionAnswers::from_document(
            answers.document.clone(),
            &answers.by,
        )?;
        if brought.names_unwaited(&[]) {
            brought.pass_over_applied(&[], &log.applied()?);
        }
        if !brought.is_empty() {
            return Err(invalid(format!(
                "run {} sealed, so nothing it waits on takes these answers",
                log.run_id()
            )));
        }
    }
    let workspace =
        WorkspaceEnv::new(request.env.clone(), request.cwd.clone()).map_err(RuntimeError::from)?;
    let paths = workspace.paths();
    let directory = continuation_directory(paths, &request.skill_path, started, true)?;
    let loaded = submitted_package(paths, started, Some(&request.inputs))?;
    let manifest = loaded
        .manifest()
        .ok_or_else(|| invalid("missing recorded method declaration"))?;
    let method = selected_method(manifest, method.or(Some(&started.method)))?;
    // Resume reads the original seal. An explicit submission, including a
    // prepared one, must also agree on local execution versus a purchase.
    if let Some(selection) = submission
        && (started.purchase.is_some()
            || selection.purchase.is_some()
            || (method.offer.is_some() && selection.registry.is_some()))
    {
        let signed =
            crate::identity::signed_skill(&loaded, &request.env, paths).map_err(invalid)?;
        purchase_route(
            selection,
            Some(started),
            signed.as_ref(),
            method.offer.is_some(),
        )?;
    }
    let mut original = request.clone();
    restore_inputs(&mut original, record.inputs.clone(), method)?;
    check_requested_authority(request, started)?;
    original.run_authority.clone_from(&started.run_authority);
    let context = crate::execution::run_record::CallerContext {
        current: request.current_context.clone(),
        historical: request.historical_context.clone(),
        rules: Vec::new(),
        goal: None,
    };
    workflow::continuation_identity(
        &record,
        &original,
        &context,
        method,
        (paths, &directory),
        &started.package_digest,
        &started.closure_digest,
    )?;
    let receipts =
        ReceiptServices::resolve(&workspace).map_err(|error| invalid(error.to_string()))?;
    workflow::restore_sealed_run(request, &workspace, &receipts, method, log, record).map(Some)
}

pub(crate) fn execute_prepared_skill_run_with_resolved(
    resolved: ResolvedSkillRun<'_>,
) -> Result<RunResult, SkillRunError> {
    bind_resolved(resolved, true)?.execute()
}

/// Verify both spellings against the same admitted identity. The provider
/// sees that exact version even when the original selector omitted it.
/// An in-flight attempt still uses the request stored by the ledger.
fn purchase_route(
    overrides: &SkillRunOverrides,
    started: Option<&crate::execution::run_record::Started>,
    signed: Option<&crate::registry::SignedPackage>,
    offered: bool,
) -> Result<Option<String>, SkillRunError> {
    let selected = overrides.purchase.is_some() || overrides.registry.is_some();
    let requested = offered && selected;
    if started.is_some_and(|run| run.purchase.is_some() != requested) {
        return Err(invalid("a repeated submission cannot change its purchase"));
    }
    if !selected {
        return Ok(None);
    }
    let signed =
        signed.ok_or_else(|| invalid("a registry call requires an admitted signed package"))?;
    if let Some(expected) = &overrides.registry
        && signed != expected
    {
        return Err(invalid(
            "a purchase requires the verified registry selection",
        ));
    }
    for reference in [
        overrides.purchase.as_deref(),
        started.and_then(|run| run.purchase.as_deref()),
    ]
    .into_iter()
    .flatten()
    {
        signed.check_selector(reference).map_err(invalid)?;
    }
    Ok(requested.then(|| signed.purchase_reference()))
}

fn bind_resolved(
    resolved: ResolvedSkillRun<'_>,
    trusted_prepared: bool,
) -> Result<BoundRun, SkillRunError> {
    let ResolvedSkillRun {
        loaded,
        packages,
        request,
        overrides,
        effects,
        skill_dir,
        manifest,
        method,
        package_digest,
        closure_digest,
    } = resolved;
    if let Some(expected) = &overrides.registry
        && !matches!(packages.identity(&loaded.package_root),Some(crate::identity::PackageIdentity::Signed(signed)) if signed==expected)
    {
        return Err(invalid(
            "the admitted package differs from the verified registry selection",
        ));
    }
    let submitted = request;
    let (mut request, workspace, receipts, run_log) = prepare_skill_execution(
        request,
        manifest,
        method,
        trusted_prepared,
        overrides.run_log.clone(),
    )?;
    // A caller-pinned id is a submission identity: a repeated submission
    // continues the same run, and hosted execution keys its effects on it,
    // so a retry recovers the same mutation instead of minting one.
    let run_id = match &request.run_id {
        Some(run_id) => crate::execution::run_record::validate_run_id(run_id)?.to_owned(),
        None => crate::execution::run_record::mint_run_id(&manifest.skill)?,
    };
    let driver = crate::execution::run_record::DriverLock::acquire(workspace.paths(), &run_id)?;
    // The first lookup is advisory. A different driver can have
    // admitted or sealed this ID while the caller was binding its code.
    // Resume supplies its log and keeps the recorded authority. Explicit
    // executions, including prepared ones, must supply matching terms.
    let mut admitted = overrides.clone();
    let signed = match packages.identity(&loaded.package_root) {
        Some(crate::identity::PackageIdentity::Signed(signed)) => Some(signed),
        _ => None,
    };
    admitted.purchase = purchase_route(overrides, None, signed, method.offer.is_some())?;
    let existing = run_log
        .as_ref()
        .map(|log| {
            log.with_record(|record| {
                let crate::execution::run_record::Origin::Run(started) = &record.origin else {
                    return Err(invalid("a child run continues only through its parent"));
                };
                let sealed = record.sealed.is_some();
                admitted.purchase =
                    purchase_route(overrides, Some(started), signed, method.offer.is_some())?;
                if trusted_prepared || overrides.run_log.is_none() {
                    check_requested_authority(submitted, started)?;
                    let installation = continuation_directory(
                        workspace.paths(),
                        &submitted.skill_path,
                        started,
                        sealed,
                    )?;
                    // An answer addresses the existing wait. It does
                    // not submit the package at that path a second time.
                    if submitted.answers.is_none() {
                        check_source(submitted, &installation, started)?;
                    }
                    // A supplied null can materialize to an empty map. Compare
                    // the caller's submission again, even in that case.
                    check_inputs(&submitted.inputs, &record.inputs, method)?;
                    request.inputs.clone_from(&record.inputs);
                    request.run_authority.clone_from(&started.run_authority);
                }
                Ok(sealed)
            })
        })
        .transpose()?
        .flatten()
        .transpose()?;
    let sealed = existing == Some(true);
    request.run_id = Some(run_id);
    let buying = method.offer.is_some() && admitted.purchase.is_some();
    let can_need_setup = !buying && packages.may_need_launch_setup;
    let prior_setup = if can_need_setup && let Some(log) = &run_log {
        log.with_record(|record| {
            let waiting = record.setup.is_some();
            let recovery = (waiting && record.sealed.is_none()).then(|| {
                let authority = match &record.origin {
                    crate::execution::run_record::Origin::Run(started) => {
                        started.run_authority.clone()
                    }
                    _ => request.run_authority.clone(),
                };
                crate::RunAuthority::with_connections(authority, &record.connections)
            });
            (waiting, recovery)
        })?
    } else {
        None
    };
    // A started run keeps its admitted authority. Only a new submission or a
    // run waiting at its original prerequisites projects launch setup.
    let setup_context = match &prior_setup {
        None if can_need_setup => Some(request.run_authority.as_ref()),
        Some((_, Some(authority))) => Some(authority.as_ref()),
        _ => None,
    };
    let setup = if let Some(authority) = setup_context {
        crate::skill_package::project_launch_setup(
            loaded,
            &method.name,
            &request.inputs,
            authority,
            workspace.env(),
            workspace.cwd(),
            (Some(&packages), false, false),
        )
        .map_err(|error| invalid(error.to_string()))?
    } else {
        crate::skill_package::LaunchSetup::default()
    };
    // A delegation names its connector, and the run holds the instance it
    // resolves to here, at the root's admission.
    if existing.is_none()
        && setup.requirements.is_empty()
        && let Some(authority) = request.run_authority.take()
    {
        request.run_authority = Some(
            crate::kernel::admission::resolved_authority(
                authority,
                skill_dir,
                workspace.env(),
                workspace.cwd(),
            )
            .map_err(invalid)?,
        );
    }
    // The host's resource policy: a ceiling that is no positive integer
    // refuses the run before it starts.
    let (max_concurrency, max_receipts) = crate::execution::engine::host_policy(workspace.env())
        .map_err(|error| invalid(error.to_string()))?;
    let skill_env = workspace.skill_env_for_skill(skill_dir, Some(&packages));
    if !sealed && !buying && !trusted_prepared {
        super::operator_context::load_skill_operator_context_chain_from_package(
            loaded,
            Some(&packages),
            Some(&method.name),
            SkillOperatorContextOptions::new(
                workspace.env().clone(),
                workspace.cwd().to_path_buf(),
            )
            .with_effects(effects.clone()),
        )
        .map_err(|blocked| blocked.error)?;
    }
    if !sealed && !buying && setup.requirements.is_empty() {
        crate::execution_environment::resolve_environment(
            &method.environment(),
            &skill_env,
            skill_dir,
        )?;
    }
    Ok(BoundRun {
        driver,
        setup: setup.requirements,
        connections: setup.connections,
        request,
        overrides: admitted,
        skill_dir: skill_dir.to_path_buf(),
        packages,
        effects: effects.clone(),
        workspace,
        receipts,
        manifest: manifest.clone(),
        method: method.clone(),
        package_digest: package_digest.to_owned(),
        closure_digest: closure_digest.map(str::to_owned),
        max_concurrency,
        max_receipts,
        log: run_log.map_or_else(std::sync::OnceLock::new, std::sync::OnceLock::from),
        inbox: std::sync::Mutex::new(0),
        children: std::sync::OnceLock::new(),
    })
}

/// Seal the refusal of a run that never started: its request failed
/// preparation before admission, for `reason`.
pub(super) fn seal_skill_preflight_refusal(
    request: &SkillRunRequest,
    manifest: &SkillMethodManifest,
    method: &SkillMethodDefinition,
    failure: JsonObject,
    said: crate::Failure,
    reason: runx_contracts::SealReason,
) -> Result<String, SkillRunError> {
    let workspace =
        WorkspaceEnv::new(request.env.clone(), request.cwd.clone()).map_err(RuntimeError::from)?;
    let receipts = ReceiptServices::resolve(&workspace)
        .map_err(|error| SkillRunError::Invalid(error.to_string()))?;
    let run_id = match &request.run_id {
        Some(run_id) => crate::execution::run_record::validate_run_id(run_id)?.to_owned(),
        None => crate::execution::run_record::mint_run_id(&manifest.skill)?,
    };
    let output = InvocationOutput::runtime_failure(JsonValue::Object(failure), said, 0);
    let receipt = seal_refusal(
        RunScope {
            run_id: &run_id,
            workflow_name: &manifest.skill,
        },
        method,
        receipts.signature_config(),
        &output,
        StepSealEnding {
            outcome: RunOutcome::Blocked,
            reason: Some(reason),
        },
    )?;
    method_manifest::write_skill_receipt(request, &workspace, &receipts, &receipt)?;
    Ok(receipt.id.to_string())
}

fn prepare_skill_execution(
    request: &SkillRunRequest,
    manifest: &SkillMethodManifest,
    method: &SkillMethodDefinition,
    trusted_prepared: bool,
    run_log: Option<crate::execution::run_record::RunLog>,
) -> Result<
    (
        SkillRunRequest,
        WorkspaceEnv,
        ReceiptServices,
        Option<crate::execution::run_record::RunLog>,
    ),
    SkillRunError,
> {
    let mut request = request.clone();
    let raw_workspace =
        WorkspaceEnv::new(request.env.clone(), request.cwd.clone()).map_err(RuntimeError::from)?;
    let receipts = ReceiptServices::resolve(&raw_workspace)
        .map_err(|error| SkillRunError::Invalid(error.to_string()))?;
    let run_log = continuation_log(&request, &raw_workspace, run_log)?;
    restore_continuation_inputs(&mut request, run_log.as_ref(), method)?;
    crate::input_contract::apply_defaults(&method.inputs, &mut request.inputs);
    let materialized = if request.answers.is_some() {
        crate::input_contract::materialize_present_method_inputs(&method.inputs, &request.inputs)
    } else {
        crate::input_contract::materialize_complete_method_inputs(
            &method.inputs,
            &method.input_constraints,
            &request.inputs,
        )
    };
    request.inputs = match materialized {
        Ok(inputs) => inputs,
        Err(error) => {
            let source = error.into_runtime_error();
            let mut failure = source.public_failure_projection();
            failure.insert(
                "stage".to_owned(),
                JsonValue::String("validate_inputs".to_owned()),
            );
            let receipt_id = seal_skill_preflight_refusal(
                &request,
                manifest,
                method,
                failure,
                source.failure(),
                runx_contracts::SealReason::InputContractInvalid,
            )?;
            return Err(SkillRunError::PreflightRefused {
                source: Box::new(source),
                receipt_id,
            });
        }
    };
    let mut runtime_env = request.env.clone();
    let resolved_receipt_path = raw_workspace.receipt_path(request.receipt_dir.as_deref());
    runtime_env.insert(
        RUNX_RECEIPT_DIR_ENV.to_owned(),
        resolved_receipt_path.path.to_string_lossy().into_owned(),
    );
    strip_receipt_signing_env(&mut runtime_env);
    if !trusted_prepared {
        super::prepared_skill::strip_untrusted_prepared_env(&mut runtime_env);
    }
    let workspace =
        WorkspaceEnv::new(runtime_env, request.cwd.clone()).map_err(RuntimeError::from)?;
    Ok((request, workspace, receipts, run_log))
}

/// A request that names a recorded run continues it, under the inputs the
/// run was started with: the request may restate them but never replace them.
/// Answers continue only a recorded run. The run's log, `run_log` when the
/// caller holds it and otherwise opened here, is returned for the run to be
/// bound through, so continuing a run reads its record once.
pub(crate) fn continuation_log(
    request: &SkillRunRequest,
    workspace: &WorkspaceEnv,
    run_log: Option<crate::execution::run_record::RunLog>,
) -> Result<Option<crate::execution::run_record::RunLog>, SkillRunError> {
    let answered = request.answers.is_some();
    let Some(run_id) = request.run_id.as_deref() else {
        return if answered {
            Err(invalid("workflow continuation requires run_id"))
        } else {
            Ok(None)
        };
    };
    let log = match run_log {
        Some(log) => log,
        None => crate::execution::run_record::RunLog::open(
            crate::kernel::store::KernelStore::for_project(workspace.paths())
                .map_err(crate::execution::run_record::RunRecordError::from)?,
            crate::execution::run_record::validate_run_id(run_id)?,
        )?,
    };
    // An explicit submission checks its current source. Refuse an act
    // owned by an earlier implementation before comparing its closure.
    // Use the same log throughout preparation and execution.
    refuse_stranded(&log)?;
    if answered && log.with_record(|_| ())?.is_none() {
        return Err(invalid(format!("run {run_id} has no record to continue")));
    }
    Ok(Some(log))
}

pub(crate) fn restore_continuation_inputs(
    request: &mut SkillRunRequest,
    log: Option<&crate::execution::run_record::RunLog>,
    method: &SkillMethodDefinition,
) -> Result<(), SkillRunError> {
    if let Some(log) = log
        && let Some(inputs) = log.with_record(|record| record.inputs.clone())?
    {
        restore_inputs(request, inputs, method)?;
    }
    Ok(())
}

fn restore_inputs(
    request: &mut SkillRunRequest,
    inputs: JsonObject,
    method: &SkillMethodDefinition,
) -> Result<(), SkillRunError> {
    check_inputs(&request.inputs, &inputs, method)?;
    request.inputs = inputs;
    Ok(())
}

fn check_inputs(
    submitted: &JsonObject,
    inputs: &JsonObject,
    method: &SkillMethodDefinition,
) -> Result<(), SkillRunError> {
    if !submitted.is_empty() {
        let supplied = crate::input_contract::materialize_complete_method_inputs(
            &method.inputs,
            &method.input_constraints,
            submitted,
        )
        .map_err(|error| {
            invalid(format!(
                "workflow run identity cannot replace its original inputs: {}",
                error.into_runtime_error()
            ))
        })?;
        if &supplied != inputs {
            return Err(invalid(
                "workflow run identity cannot replace its original inputs",
            ));
        }
    }
    Ok(())
}

/// A run that waits: the requests it waits on, each with its id.
fn paused_output(
    manifest: &SkillMethodManifest,
    method: &str,
    run_id: &str,
    waiting: &[crate::execution::run_record::PendingRequest],
) -> RunResult {
    let requests = waiting
        .iter()
        .map(|request| request_for_public_loop(&request.id, request.value.clone()))
        .collect::<Vec<_>>();
    // A run that waits only on approvals and purchases needs a person, not
    // an agent.
    let setup = requests_need_setup(requests.iter());
    let status = if setup {
        "needs_setup"
    } else if requests_need_approval(requests.iter()) {
        "needs_approval"
    } else {
        "needs_agent"
    };
    let output = JsonObject::from([
        (
            "schema".to_owned(),
            JsonValue::String(SKILL_RUN_SCHEMA.to_owned()),
        ),
        ("status".to_owned(), JsonValue::String(status.to_owned())),
        (
            "outcome".to_owned(),
            JsonValue::String("deferred".to_owned()),
        ),
        (
            "skill_name".to_owned(),
            JsonValue::String(manifest.skill.clone()),
        ),
        ("method".to_owned(), JsonValue::String(method.to_owned())),
        ("run_id".to_owned(), JsonValue::String(run_id.to_owned())),
        ("requests".to_owned(), JsonValue::Array(requests.clone())),
    ]);
    RunResult {
        status: if setup {
            RunStatus::NeedsSetup
        } else {
            RunStatus::NeedsAgent
        },
        outcome: None,
        output: JsonValue::Object(output),
        receipt_ids: Vec::new(),
        child_receipt_uris: Vec::new(),
        pending_requests: requests,
        diagnostics: Vec::new(),
    }
}

/// A pending setup request makes the run actionable by a person or host.
pub(crate) fn requests_need_setup<'a>(requests: impl IntoIterator<Item = &'a JsonValue>) -> bool {
    requests.into_iter().any(|request| {
        request
            .as_object()
            .and_then(|object| object.get("kind"))
            .and_then(JsonValue::as_str)
            == Some("setup")
    })
}

/// The public status shared by the live front and fixture replay: a nonempty
/// request set containing only approvals or purchases needs a person.
pub(crate) fn requests_need_approval<'a>(
    requests: impl IntoIterator<Item = &'a JsonValue>,
) -> bool {
    let mut requests = requests.into_iter().peekable();
    requests.peek().is_some()
        && requests.all(|request| {
            matches!(
                request
                    .as_object()
                    .and_then(|request| request.get("kind"))
                    .and_then(JsonValue::as_str),
                Some("approval" | "purchase")
            )
        })
}

fn request_for_public_loop(request_id: &str, request: JsonValue) -> JsonValue {
    let mut object = match request {
        JsonValue::Object(object) => object,
        _ => JsonObject::new(),
    };
    object.insert("id".to_owned(), JsonValue::String(request_id.to_owned()));
    object.get_or_insert_with("kind".to_owned(), || JsonValue::String("turn".to_owned()));
    JsonValue::Object(object)
}

/// Seal a run that was refused before any step ran.
fn seal_refusal(
    scope: RunScope<'_>,
    method: &SkillMethodDefinition,
    signature_config: &RuntimeReceiptSignatureConfig,
    output: &InvocationOutput,
    ending: StepSealEnding,
) -> Result<runx_contracts::Receipt, SkillRunError> {
    Ok(seal_step(
        StepSeal {
            scope,
            step_id: &method.name,
            attempt: 1,
            output,
            claim: &JsonObject::new(),
            created_at: &crate::time::now_iso8601(),
            authority: crate::receipts::SealAuthority::default(),
            call: None,
            admission_refs: Vec::new(),
            child_receipts: &[],
            descendant_receipts: &[],
            reused_from: None,
            ending: Some(ending),
        },
        signature_config.signature_policy(),
    )?)
}

fn sealed_output(
    skill: &str,
    method: &str,
    run_id: &str,
    skill_output: &InvocationOutput,
    result: &JsonValue,
    diagnostics: SkillOutputDiagnostics,
    receipt: &runx_contracts::Receipt,
) -> RunResult {
    let mut output = JsonObject::new();
    output.insert(
        "schema".to_owned(),
        JsonValue::String(SKILL_RUN_SCHEMA.to_owned()),
    );
    output.insert("status".to_owned(), JsonValue::String("sealed".to_owned()));
    output.insert(
        "outcome".to_owned(),
        JsonValue::String(receipt.seal.outcome.label().to_owned()),
    );
    if let Some(reason) = receipt.seal.reason {
        output.insert(
            "seal_reason".to_owned(),
            JsonValue::String(reason.label().to_owned()),
        );
    }
    output.insert("skill_name".to_owned(), JsonValue::String(skill.to_owned()));
    output.insert("method".to_owned(), JsonValue::String(method.to_owned()));
    output.insert("run_id".to_owned(), JsonValue::String(run_id.to_owned()));
    output.insert(
        "receipt_id".to_owned(),
        JsonValue::String(receipt.id.to_string()),
    );
    output.insert(
        "result".to_owned(),
        skill_output.ephemeral.merged_with(result),
    );
    if let Some(context) = diagnostics.context {
        output.insert("context".to_owned(), context);
    }
    if let Some(trace) = diagnostics.trace {
        output.insert("trace".to_owned(), trace);
    }
    if let Some(refusal) = diagnostics.refusal {
        output.insert("refusal".to_owned(), JsonValue::Object(refusal));
    }
    if matches!(
        receipt.seal.outcome,
        RunOutcome::Failed | RunOutcome::Killed | RunOutcome::TimedOut
    ) && (skill_output.exit_code().is_some() || skill_output.failure_message().is_some())
    {
        let mut error = JsonObject::new();
        error.insert(
            "exit_code".to_owned(),
            skill_output
                .exit_code()
                .map_or(JsonValue::Null, |exit_code| {
                    JsonValue::Number(JsonNumber::I64(i64::from(exit_code)))
                }),
        );
        if let Some(message) = skill_output.failure_message() {
            error.insert("message".to_owned(), JsonValue::String(message));
        }
        output.insert("error".to_owned(), JsonValue::Object(error));
    }
    RunResult::sealed(JsonValue::Object(output), receipt)
}

#[derive(Default)]
struct SkillOutputDiagnostics {
    context: Option<JsonValue>,
    trace: Option<JsonValue>,
    /// Why a guard or an authority refused the run, when one did.
    refusal: Option<JsonObject>,
}

fn invalid(message: impl Into<String>) -> SkillRunError {
    SkillRunError::Invalid(message.into())
}

#[cfg(test)]
mod tests;
