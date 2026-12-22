// Module rationale: the canonical entrypoint keeps request/result
// types and prepared/unprepared execution dispatch in one reviewable boundary.
//! Canonical local orchestration entrypoint.
//!
//! CLI commands and TypeScript wrappers should enter local skill, workflow, and
//! test execution through this module instead of calling narrower execution
//! helpers directly.

use std::collections::BTreeMap;
use std::path::PathBuf;

use runx_contracts::{JsonObject, JsonValue, Receipt, RunOutcome};
use thiserror::Error;

use super::prepared_skill::{
    PreparedEntryProvenance, PreparedSkillRun, prepare_skill_run_with_effects,
};
use super::skill_front::{SkillRunError, TurnSession};
use super::test::{PackageTestReport, TestProcesses};
use super::test::{TestReplayError, TestReplayOutput};
use crate::effects::RuntimeEffectRegistry;

/// Per-run consent for in-process model execution.
///
/// Model credentials configure availability; they never grant consent. The
/// default remains caller-mediated `needs_agent` resolution.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum DrivePolicy {
    #[default]
    HostDriven,
    Inline {
        /// The rounds a driven turn has; absent, the operator's
        /// `agent.rounds` (contracts/driver.md). No limit but the operator's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_rounds: Option<u32>,
    },
}

impl DrivePolicy {
    pub fn inline(max_rounds: Option<u32>) -> Result<Self, String> {
        if max_rounds == Some(0) {
            return Err("drive rounds must be at least 1".to_owned());
        }
        Ok(Self::Inline { max_rounds })
    }

    /// The rounds a driven turn may have, when they're limited: the run's
    /// own, else the operator's setting in `env` and the home's config. None
    /// when nothing limits them, or when the host drives.
    #[must_use]
    pub fn rounds(
        &self,
        env: &std::collections::BTreeMap<String, String>,
        cwd: &std::path::Path,
    ) -> Option<u32> {
        match self {
            Self::HostDriven => None,
            Self::Inline { max_rounds, .. } => {
                max_rounds.or_else(|| crate::agent_config::configured_rounds(env, cwd))
            }
        }
    }

    #[must_use]
    pub const fn is_inline(&self) -> bool {
        matches!(self, Self::Inline { .. })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SkillRunRequest {
    /// Explicit caller context, bound to this run and inherited by acting children.
    pub current_context: Vec<runx_contracts::ContextEntry>,
    /// Retrieved cross-run evidence; context never grants authority.
    pub historical_context: Vec<runx_contracts::ContextEntry>,
    /// Actor identity and attenuated terms from the trusted host. Never taken
    /// from skill inputs, model output or retrieved context.
    pub run_authority: Option<crate::RunAuthority>,
    /// The act the invoker states for the run: why it is made. Its steps read
    /// it as `$run.act`, only inside an `act:`.
    pub act: Option<runx_contracts::CallAct>,
    pub skill_path: PathBuf,
    pub receipt_dir: Option<PathBuf>,
    pub run_id: Option<String>,
    /// What the host brings the run `run_id` names: agent answers and a
    /// person's approvals, each bound to the request it answers, or a close,
    /// and who they come from.
    pub answers: Option<Answers>,
    pub inputs: JsonObject,
    pub env: BTreeMap<String, String>,
    pub cwd: PathBuf,
    /// Explicit consent for an in-process drive loop. The default is
    /// host-driven resolution even when model credentials are configured.
    pub drive: DrivePolicy,
}

/// What a host brings a paused run (`runx.resume.v1`), and who it comes
/// from, as the channel it arrived on knows them (control.md §1): never what
/// the document says of itself.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answers {
    pub document: runx_contracts::ResumeDocument,
    pub by: runx_contracts::Answerers,
}

/// Continue a paused run with the answers its host brings. The run's skill,
/// method and digests come from its record.
#[derive(Clone, Debug, PartialEq)]
pub struct ResumeRequest {
    pub run_id: String,
    pub answers: Answers,
    pub receipt_dir: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    pub cwd: PathBuf,
    /// Explicit consent for runx to drive the turns the run opens from here,
    /// with an in-process model.
    pub drive: DrivePolicy,
    /// Digests a caller pins; each must be the one the run started under.
    pub package_digest: Option<String>,
    pub closure_digest: Option<String>,
}

/// The agent turn a paused run waits on.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnRequest {
    pub run_id: String,
    /// The agent that works the turns, as its channel knows it.
    pub by: runx_contracts::Actor,
    pub receipt_dir: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    pub cwd: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestRunRequest {
    pub fixture_path: PathBuf,
    pub receipt_dir: Option<PathBuf>,
}

/// Request to run every test case owned by a skill package. `skill_path` is
/// a package directory or its `SKILL.md`; inline cases and conventional fixture
/// files share the supplied environment and receipt directory, and
/// `processes` says whether a case may run a trusted host process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageTestRequest {
    pub skill_path: PathBuf,
    pub receipt_dir: Option<PathBuf>,
    pub processes: TestProcesses,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RunResult {
    pub status: RunStatus,
    pub outcome: Option<RunOutcome>,
    pub output: JsonValue,
    pub receipt_ids: Vec<String>,
    pub child_receipt_uris: Vec<String>,
    pub pending_requests: Vec<JsonValue>,
    pub diagnostics: Vec<String>,
}

impl RunResult {
    /// Transport projections must not infer success from the presence or shape
    /// of JSON. The receipt outcome is assigned where execution seals.
    #[must_use]
    pub fn succeeded(&self) -> bool {
        self.outcome == Some(RunOutcome::Completed)
    }

    #[must_use]
    pub fn needs_resolution(&self) -> bool {
        matches!(self.status, RunStatus::NeedsAgent | RunStatus::NeedsSetup)
            || self.outcome == Some(RunOutcome::Deferred)
    }

    pub(crate) fn needs_setup(
        run_id: &str,
        skill_name: &str,
        method: &str,
        blockers: &[runx_contracts::SetupRequirement],
    ) -> Result<Self, crate::RuntimeError> {
        let request = JsonValue::from_serialize(&runx_contracts::ResolutionRequest::Setup {
            id: runx_contracts::schema::NonEmptyString::from("setup/launch"),
            requirements: blockers.to_vec(),
        })
        .map_err(|error| crate::RuntimeError::failed("setup".to_owned(), error.to_string()))?;
        let output = JsonValue::from_serialize(&serde_json::json!({
            "schema": "runx.skill_run.v1",
            "status": "needs_setup",
            "outcome": "deferred",
            "skill_name": skill_name,
            "run_id": run_id,
            "method": method,
            "requests": [&request],
        }))
        .map_err(|error| crate::RuntimeError::failed("setup".to_owned(), error.to_string()))?;
        Ok(Self {
            status: RunStatus::NeedsSetup,
            outcome: Some(RunOutcome::Deferred),
            output,
            receipt_ids: Vec::new(),
            child_receipt_uris: Vec::new(),
            pending_requests: vec![request],
            diagnostics: Vec::new(),
        })
    }

    /// The answers a resume brought are in run `run_id`'s inbox, for its
    /// live driver to apply.
    pub(crate) fn accepted(run_id: &str) -> Self {
        Self {
            status: RunStatus::Accepted,
            outcome: None,
            output: JsonValue::Object(runx_contracts::JsonObject::from([
                (
                    "schema".to_owned(),
                    JsonValue::String("runx.skill_run.v1".to_owned()),
                ),
                (
                    "status".to_owned(),
                    JsonValue::String("accepted".to_owned()),
                ),
                ("run_id".to_owned(), JsonValue::String(run_id.to_owned())),
            ])),
            receipt_ids: Vec::new(),
            child_receipt_uris: Vec::new(),
            pending_requests: Vec::new(),
            diagnostics: Vec::new(),
        }
    }

    pub(crate) fn sealed(output: JsonValue, receipt: &Receipt) -> Self {
        Self {
            status: RunStatus::Sealed,
            outcome: Some(receipt.seal.outcome),
            output,
            receipt_ids: vec![receipt.id.to_string()],
            child_receipt_uris: child_receipt_uris(receipt),
            pending_requests: Vec::new(),
            diagnostics: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunStatus {
    NeedsAgent,
    NeedsSetup,
    Sealed,
    Failed,
    /// The run's live driver took the answers, to apply between its actions.
    Accepted,
}

#[derive(Debug, Error)]
pub enum OrchestratorError {
    #[error(transparent)]
    SkillRun(#[from] SkillRunError),
    #[error(transparent)]
    Runtime(#[from] crate::RuntimeError),
    #[error(transparent)]
    Test(#[from] TestReplayError),
    #[error(transparent)]
    ReceiptStore(#[from] crate::receipts::store::ReceiptStoreError),
}

impl OrchestratorError {
    pub fn run_id(&self) -> Option<&str> {
        match self {
            Self::SkillRun(error) => error.run_id(),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct LocalOrchestrator {
    effects: RuntimeEffectRegistry,
    environment: BTreeMap<String, String>,
}

impl LocalOrchestrator {
    #[must_use]
    pub fn with_effects(effects: RuntimeEffectRegistry) -> Self {
        Self {
            effects,
            environment: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn with_effects_and_environment(
        effects: RuntimeEffectRegistry,
        environment: BTreeMap<String, String>,
    ) -> Self {
        Self {
            effects,
            environment,
        }
    }

    #[must_use]
    pub fn with_environment(&self, environment: BTreeMap<String, String>) -> Self {
        Self {
            effects: self.effects.clone(),
            environment,
        }
    }

    /// Run a skill reached through the registry by `registry_ref`. A method
    /// the registry sells is bought, not run here: the run is one step that
    /// calls it, and the kernel buys it as it buys any call (S10).
    pub fn buy_skill(
        &self,
        request: &SkillRunRequest,
        registry_ref: &str,
        method: Option<&str>,
    ) -> Result<RunResult, OrchestratorError> {
        let overrides = super::skill_front::SkillRunOverrides {
            method: method.map(str::to_owned),
            purchase: Some(registry_ref.to_owned()),
            ..Default::default()
        };
        Ok(super::skill_front::execute_skill_run_with_overrides(
            request,
            &overrides,
            &self.effects,
        )?)
    }

    /// Read one page of a connector's feed (the loop contract's E4) with no
    /// run around it, through the kernel's one path and these effects.
    pub fn read_feed(
        &self,
        read: &crate::kernel::operation::feed::FeedRead<'_>,
    ) -> Result<crate::kernel::operation::feed::FeedPage, String> {
        crate::kernel::operation::feed::read(&self.effects, read)
    }

    /// Start a new run of `request` in the one commit that also makes the
    /// host's `host_events` (the loop contract's E1), so a host's claim and
    /// the run it starts are one. Refused for a run that already started:
    /// only a start carries a host's claim.
    pub fn run_claimed(
        &self,
        request: &SkillRunRequest,
        method: Option<&str>,
        host_events: crate::kernel::host_streams::HostEvents,
        registry: Option<&crate::registry::SignedPackage>,
    ) -> Result<RunResult, OrchestratorError> {
        let overrides = super::skill_front::SkillRunOverrides {
            method: method.map(str::to_owned),
            host_events: Some(host_events),
            registry: registry.cloned(),
            ..Default::default()
        };
        Ok(super::skill_front::execute_bound_skill_run_with_overrides(
            request,
            &overrides,
            &self.effects,
            None,
            None,
        )?)
    }

    /// Start a new run of `request` as [`Self::run_claimed`] does, the
    /// host's claim and its start in one commit, and carry out none of its
    /// steps: its host drives the same recorded run on.
    pub fn submit_claimed(
        &self,
        request: &SkillRunRequest,
        method: &str,
        host_events: crate::kernel::host_streams::HostEvents,
        registry: Option<&crate::registry::SignedPackage>,
    ) -> Result<RunResult, OrchestratorError> {
        let overrides = super::skill_front::SkillRunOverrides {
            method: Some(method.to_owned()),
            host_events: Some(host_events),
            registry: registry.cloned(),
            ..Default::default()
        };
        Ok(
            super::skill_front::bind_skill_run(request, &overrides, &self.effects, None, None)
                .and_then(|run| run.submit(request))?,
        )
    }

    /// Execute an already selected registry or bound command under the
    /// exact signature and pins the command verified.
    pub fn run_submission(
        &self,
        request: &SkillRunRequest,
        method: Option<&str>,
        entry: &crate::registry::resolve::ResolvedSkillRef,
        closure: Option<&str>,
    ) -> Result<RunResult, OrchestratorError> {
        let overrides = super::skill_front::SkillRunOverrides {
            method: method.map(str::to_owned),
            registry: entry.signed.clone(),
            ..Default::default()
        };
        Ok(super::skill_front::execute_bound_skill_run_with_overrides(
            request,
            &overrides,
            &self.effects,
            entry.package_digest.as_deref(),
            closure,
        )?)
    }

    pub fn run_skill_with_binding(
        &self,
        request: &SkillRunRequest,
        method: Option<&str>,
        expected_package_digest: Option<&str>,
        expected_closure_digest: Option<&str>,
    ) -> Result<RunResult, OrchestratorError> {
        let overrides = super::skill_front::SkillRunOverrides {
            method: method.map(str::to_owned),
            ..Default::default()
        };
        let output = super::skill_front::execute_bound_skill_run_with_overrides(
            request,
            &overrides,
            &self.effects,
            expected_package_digest,
            expected_closure_digest,
        )?;
        Ok(output)
    }

    /// Admit a standalone run so a host can acknowledge it before driving
    /// its work. Submission and direct invocation share the bound run.
    pub fn submit_skill(
        &self,
        request: &SkillRunRequest,
        method: &str,
        expected_package_digest: &str,
        registry: Option<&crate::registry::SignedPackage>,
    ) -> Result<RunResult, OrchestratorError> {
        let overrides = super::skill_front::SkillRunOverrides {
            method: Some(method.to_owned()),
            registry: registry.cloned(),
            ..Default::default()
        };
        if let Some(run) =
            super::skill_front::submitted_run(request, method, expected_package_digest, registry)?
        {
            return Ok(run);
        }
        let result = super::skill_front::bind_skill_run(
            request,
            &overrides,
            &self.effects,
            Some(expected_package_digest),
            None,
        )
        .and_then(|run| run.submit(request));
        match result {
            Err(error) if error.is_driven() => super::skill_front::submitted_run(
                request,
                method,
                expected_package_digest,
                registry,
            )?
            .ok_or_else(|| error.into()),
            result => Ok(result?),
        }
    }

    /// Continue a paused run with the answers its host brings.
    pub fn resume(&self, request: &ResumeRequest) -> Result<RunResult, OrchestratorError> {
        self.resume_attempt(request, None)
    }

    /// Continue as in [Self::resume], returning the execution sequence
    /// observed by this attempt for a host diagnostic. The marker is
    /// captured before another driver can advance the run after a failure.
    pub fn resume_observing_progress(
        &self,
        request: &ResumeRequest,
        progress: &mut Option<u64>,
    ) -> Result<RunResult, OrchestratorError> {
        *progress = None;
        self.resume_attempt(request, Some(progress))
    }

    fn resume_attempt(
        &self,
        request: &ResumeRequest,
        progress: Option<&mut Option<u64>>,
    ) -> Result<RunResult, OrchestratorError> {
        let continuation = super::skill_front::Continuation {
            run_id: &request.run_id,
            receipt_dir: request.receipt_dir.as_deref(),
            env: &request.env,
            cwd: &request.cwd,
            answers: Some(&request.answers),
            drive: request.drive.clone(),
            package_digest: request.package_digest.as_deref(),
            closure_digest: request.closure_digest.as_deref(),
        };
        // A close seals the run from its record, binding nothing.
        if request.answers.document.close.is_some() {
            return Ok(super::skill_front::close_run(continuation)?);
        }
        match super::skill_front::resume_run(continuation, &self.effects, progress) {
            Ok(result) => Ok(result),
            // A driver lives: the answers go to the run's inbox, which it
            // applies between its actions.
            Err(error) if error.is_driven() => Ok(super::skill_front::deliver_answers(
                &request.run_id,
                &request.env,
                &request.cwd,
                &request.answers,
            )?),
            Err(error) => Err(error.into()),
        }
    }

    /// Deliver a person's or an agent's answers to a paused run's inbox,
    /// checked against what it waits on, by digest and lane, as they're
    /// written: its next driver applies them before it goes further. A host
    /// that answers for a person and drives the run apart delivers first, so
    /// a refused answer is refused while they wait, and drives after.
    pub fn deliver(&self, request: &ResumeRequest) -> Result<RunResult, OrchestratorError> {
        Ok(super::skill_front::deliver_answers(
            &request.run_id,
            &request.env,
            &request.cwd,
            &request.answers,
        )?)
    }

    /// Open the agent turns a paused run waits on, for a host that works them
    /// from outside the run.
    pub fn open_turns(&self, request: &TurnRequest) -> Result<TurnSession, OrchestratorError> {
        let run = super::skill_front::bind_paused_run(
            super::skill_front::Continuation {
                run_id: &request.run_id,
                receipt_dir: request.receipt_dir.as_deref(),
                env: &request.env,
                cwd: &request.cwd,
                answers: None,
                drive: DrivePolicy::HostDriven,
                package_digest: None,
                closure_digest: None,
            },
            &self.effects,
        )?;
        Ok(TurnSession::open(run, request.by.clone())?)
    }

    /// Prepare an explicit source submission. A caller-provided run id
    /// uses the run's retained closure, including after a crash between
    /// steps. If the caller supplies live source it must still match.
    pub fn prepare_skill(
        &self,
        request: SkillRunRequest,
        method: Option<&str>,
        entry: PreparedEntryProvenance,
    ) -> Result<PreparedSkillRun, OrchestratorError> {
        Ok(prepare_skill_run_with_effects(
            request,
            method,
            entry,
            &self.effects,
            None,
            None,
        )?)
    }

    /// Prepare a resolved command using the same projection that supplied
    /// its input declaration. The run and workspace must still match.
    pub fn prepare_submission(
        &self,
        request: SkillRunRequest,
        method: Option<&str>,
        entry: PreparedEntryProvenance,
        submission: &crate::registry::resolve::SkillSubmission,
    ) -> Result<PreparedSkillRun, OrchestratorError> {
        Ok(prepare_skill_run_with_effects(
            request,
            method,
            entry,
            &self.effects,
            submission.log.clone(),
            submission.resolved.signed.clone(),
        )?)
    }

    pub fn run_prepared_skill(
        &self,
        prepared: &PreparedSkillRun,
    ) -> Result<RunResult, OrchestratorError> {
        if !prepared.is_ready() {
            return Err(SkillRunError::Invalid(
                prepared
                    .report()
                    .blocked_reason
                    .clone()
                    .unwrap_or_else(|| "prepared skill run is blocked".to_owned()),
            )
            .into());
        }
        if !prepared.is_context_bound() {
            return Err(SkillRunError::Invalid(
                "prepared skill run requires its context to be bound".to_owned(),
            )
            .into());
        }
        let overrides = super::skill_front::SkillRunOverrides {
            method: Some(prepared.selected_method().to_owned()),
            run_log: prepared.run_log().cloned(),
            registry: prepared.registry.clone(),
            ..Default::default()
        };
        if let Some(log) = prepared.run_log()
            && let Some(result) = super::skill_front::replay_seal(
                log,
                prepared.request(),
                Some(&overrides),
                Some(prepared.selected_method()),
                Some(prepared.package_digest()),
                prepared.closure_digest(),
            )?
        {
            return Ok(result);
        }
        let (loaded, packages) = prepared.verify_artifacts()?;
        let output = super::skill_front::execute_prepared_skill_run_with_resolved(
            super::skill_front::ResolvedSkillRun {
                loaded: &loaded,
                packages,
                request: prepared.request(),
                overrides: &overrides,
                effects: &self.effects,
                skill_dir: &prepared.report().request.skill_path,
                manifest: prepared.manifest(),
                method: prepared.method(),
                package_digest: prepared.package_digest(),
                closure_digest: prepared.closure_digest(),
            },
        )?;
        Ok(output)
    }

    pub fn run_package_test(
        &self,
        request: &PackageTestRequest,
    ) -> Result<PackageTestReport, OrchestratorError> {
        Ok(super::test::run_package_test_with_effects(
            &request.skill_path,
            request.receipt_dir.as_deref(),
            request.processes,
            &self.environment,
            &self.effects,
        )?)
    }

    /// Run one test file, `<package>/tests/<name>.yaml`, in the workspace a
    /// run of its package's tests gives each case.
    pub fn run_test_fixture(
        &self,
        request: &TestRunRequest,
    ) -> Result<TestReplayOutput, OrchestratorError> {
        Ok(super::test::run_package_case_with_effects(
            &request.fixture_path,
            request.receipt_dir.as_deref(),
            &self.environment,
            &self.effects,
        )??)
    }
}

fn child_receipt_uris(receipt: &Receipt) -> Vec<String> {
    receipt
        .lineage
        .children
        .iter()
        .map(|reference| reference.uri.clone().into_string())
        .collect()
}
