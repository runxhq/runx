// Module rationale: the skill front's run driver keeps the run record,
// host resolution and sealing in one path: a run starts or continues from its
// record, takes what its host brings, runs, and seals.
use super::{
    BoundRun, ExecutableAdapter, SkillOutputDiagnostics, SkillRunError, invalid, paused_output,
    sealed_output,
};

use std::collections::BTreeMap;

use runx_contracts::{
    CallAct, JsonObject, JsonValue, ResolutionRequest, ResolutionResponse, RunDriver,
    TurnCallResult, TurnStatus,
};
use runx_parser::{SkillMethodDefinition, Workflow};

use crate::RuntimeError;
#[cfg(test)]
use crate::adapter::SkillInvocation;
use crate::execution::engine::turn::{Admission, AdmittedCall, ExecutedCall, Turn, admit_tool};
use crate::execution::engine::{
    RUNX_RUN_ID_ENV, Runtime, RuntimeOptions, WorkflowRun, sealed_workflow_run,
    workflow_run_context, workflow_run_result, workflow_run_skill_output, workflow_run_trace,
};
use crate::execution::orchestrator::{RunResult, SkillRunRequest};
use crate::execution::prepared_skill::PreparedContext;
use crate::execution::run_record::{
    CallerContext, Hold, Origin, PendingRequest, RunLog, RunRecord, StartRequest,
};
use crate::execution::workflow::bind_run_inputs;
use crate::host::Host;
use crate::kernel::authority::RunAuthority;
use crate::kernel::store::KernelStore;
use crate::services::{ReceiptServices, WorkspaceEnv};

use super::resolution_answers::ResolutionAnswers;

/// How many times a run waits for an independent provider readback before
/// it is sealed deferred.
const MAX_READBACK_RETRIES: u32 = 24;

impl BoundRun {
    /// Start the run, or continue it with the answers its request brings, and
    /// drive it as far as it goes.
    pub(crate) fn execute(&self) -> Result<RunResult, SkillRunError> {
        self.run(false)
    }

    /// Commit the admitted run without carrying out its steps. The host
    /// drives the same recorded run after acknowledging the submission.
    pub(crate) fn submit(
        mut self,
        submitted: &SkillRunRequest,
    ) -> Result<RunResult, SkillRunError> {
        // Binding owns the driver lock now. A concurrent admission may
        // have won since the caller's first read. Use the original inputs,
        // never the restored values, to verify that it was the same request.
        if let Some(record) = self.log()?.load()? {
            super::check_submission(submitted, &record, &self.method)?;
            self.request.current_context = record.context.current;
        }
        self.run(true)
    }

    fn run(&self, submits: bool) -> Result<RunResult, SkillRunError> {
        let answers = match &self.request.answers {
            Some(answers) => {
                ResolutionAnswers::from_document(answers.document.clone(), &answers.by)?
            }
            None => ResolutionAnswers::default(),
        };
        let mut host = RunHost::new(answers);
        host.submits = submits;
        #[cfg(feature = "agent")]
        {
            host.work.root = self.request.drive.is_inline().then(|| {
                std::sync::Arc::new(crate::adapters::drive::Drive::new(
                    self.workspace
                        .skill_env_for_skill(&self.skill_dir, Some(&self.packages)),
                    self.skill_dir.clone(),
                    self.request
                        .drive
                        .rounds(&self.request.env, &self.request.cwd),
                ))
            });
        }
        self.advance(&mut host)
            .map_err(|source| match &self.request.run_id {
                Some(run_id) => SkillRunError::Execution {
                    run_id: run_id.clone(),
                    source: Box::new(source),
                },
                None => source,
            })
    }

    // Function rationale: one run driver: open the record, bind what the host
    // brings, run or continue, and seal; each outcome branch seals exactly
    // once.
    /// Drive the run as far as it goes with what `host` brings: answers, an
    /// action on the turn the run waits on, or the drive.
    pub(super) fn advance(&self, host: &mut RunHost) -> Result<RunResult, SkillRunError> {
        let request = &self.request;
        let closure_digest = self
            .closure_digest
            .as_deref()
            .ok_or_else(|| invalid("workflow execution requires an closure digest"))?;
        let log = self.log()?;
        // A pass that executes a call apart from its session's driver writes
        // nothing of the run's own, and reads the run as it finds it.
        let log = if host.executes() { log.reading() } else { log };
        let existing = log.load()?;
        let prior_setup = existing
            .as_ref()
            .filter(|record| record.sealed.is_none())
            .and_then(|record| record.setup.as_ref());
        let waiting = log.waiting()?;
        host.check_turn(log.run_id(), &waiting)?;
        host.check_owners(&log)?;
        // What the run's inbox delivered while it was driven reaches it here,
        // under the driver, before the host's own answers.
        if !host.executes() {
            let mut answers = self.delivered(&log, &waiting)?;
            answers.absorb(std::mem::take(&mut host.answers));
            host.answers = answers;
        }
        // A resend of answers the run took already takes nothing twice.
        if host.answers.names_unwaited(&waiting) {
            host.answers.pass_over_applied(&waiting, &log.applied()?);
        }
        host.answers.check_waiting(log.run_id(), &waiting)?;
        let mut request_context = CallerContext {
            current: request.current_context.clone(),
            historical: request.historical_context.clone(),
            rules: Vec::new(),
            goal: None,
        };
        // A new run reads the person's standing rules where it works, under
        // the authority its host gives it, and holds them for its life;
        // a continuation holds those it started with.
        if existing.is_none() {
            request_context.rules = crate::memory_rules::standing_rules(
                self.workspace.env(),
                self.workspace.paths(),
                request.run_authority.as_ref(),
                &crate::time::now_iso8601(),
            )
            .map_err(|error| {
                invalid(format!(
                    "the person's standing rules can't be read: {error}"
                ))
            })?;
            // And its goal, from what started it, held for its life as the
            // rules are.
            request_context.goal = crate::run_goal::run_goal(
                &request.current_context,
                request.act.as_ref(),
                &crate::time::now_iso8601(),
            )
            .map_err(invalid)?;
        }
        let javascript = self.overrides.javascript.clone().unwrap_or_default();
        let (workflow_inputs, run_act, run_context, run_authority, prepared, started) =
            match &existing {
                Some(record) => {
                    let started = continuation_identity(
                        record,
                        request,
                        &request_context,
                        &self.method,
                        (self.workspace.paths(), &self.skill_dir),
                        &self.package_digest,
                        closure_digest,
                    )?;
                    host.check_driver(log.run_id(), started.driver)?;
                    // A change a crash left half-applied is rolled back before the run
                    // goes further.
                    if record.sealed.is_none() && !host.submits && host.recovers() {
                        crate::filesystem::recover(
                            log.store(),
                            log.run_id(),
                            self.workspace.paths().workspace(),
                            started.can_relocate(),
                            || {
                                crate::workspace_lock::WorkspaceLock::take(
                                    self.workspace.paths(),
                                    self.workspace.env(),
                                    crate::workspace_lock::LockMode::Alone,
                                )
                            },
                        )?;
                    }

                    host.work.working.driver = started.driver;
                    if started.driver == RunDriver::Managed && !host.work.drives_root() {
                        host.work.model_source = Some(std::sync::Arc::new(self.workspace.clone()));
                    }
                    host.work.working.model = started.model.clone();
                    if started.is_session() {
                        host.work.session = Some(self.session_children());
                    }
                    (
                        record.inputs.clone(),
                        record.act.clone(),
                        record.context.clone(),
                        started.run_authority.clone(),
                        started.prepared.clone(),
                        Some(started),
                    )
                }
                None if request.answers.is_some() => {
                    return Err(invalid(format!(
                        "run {} has no record to continue",
                        log.run_id()
                    )));
                }
                None => {
                    // A new run is worked as it records it: runx's where it
                    // drives the run, on the model the person chose for its
                    // package and method, else its host's.
                    host.work.working.driver = if request.drive.is_inline() {
                        RunDriver::Managed
                    } else {
                        RunDriver::Attached
                    };
                    host.work.working.model = if request.drive.is_inline() {
                        crate::agent_config::chosen_model(
                            self.workspace.env(),
                            self.workspace.cwd(),
                            &self.package()?,
                            &self.method.name,
                        )
                        .map_err(|error| invalid(error.to_string()))?
                    } else {
                        crate::ModelName::Default
                    };
                    let inputs = request
                        .inputs
                        .iter()
                        .map(|(key, value)| (key.clone(), value.clone()))
                        .collect::<JsonObject>();
                    let prepared = PreparedContext::from_env(self.workspace.env())?;
                    (
                        inputs,
                        request.act.clone(),
                        request_context.clone(),
                        request.run_authority.clone(),
                        prepared,
                        None,
                    )
                }
            };
        if host.submits && existing.is_some() && prior_setup.is_none() {
            return Ok(RunResult::accepted(log.run_id()));
        }
        if let Some(record) = existing.as_ref().filter(|record| record.sealed.is_some()) {
            return restore_sealed_run(
                &self.request,
                &self.workspace,
                &self.receipts,
                &self.method,
                &log,
                record.clone(),
            );
        }
        if !self.setup.is_empty() {
            let result = RunResult::needs_setup(
                log.run_id(),
                &self.manifest.skill,
                &self.method.name,
                &self.setup,
            )?;
            let question = result
                .pending_requests
                .first()
                .ok_or_else(|| invalid("setup requires a request"))?;
            if let Some(prior) = prior_setup {
                log.update_setup(question, prior)?;
            } else {
                log.begin_submission(
                    StartRequest {
                        skill: &self.manifest.skill,
                        skill_path: &self.workspace.paths().installation(&self.skill_dir),
                        execution_workspace: Some(self.workspace.paths().execution_workspace()),
                        method: &self.method.name,
                        description: self.method.description.as_deref(),
                        package_digest: &self.package_digest,
                        closure_digest,
                        bundled: self.bundled().as_deref(),
                        inputs: &workflow_inputs,
                        input_paths: &crate::services::InputPaths::from_inputs(&workflow_inputs),
                        context: &request_context,
                        run_authority: run_authority.as_ref(),
                        act: run_act.as_ref(),
                        driver: host.work.working.driver,
                        model: &host.work.working.model,
                        prepared: prepared.as_ref(),
                        purchase: self.purchase(),
                        implementation: &crate::implementation::runtime_alone(),
                        ran_on: crate::execution_environment::ran_on(&request.env),
                        created_at: &crate::time::now_iso8601(),
                    },
                    self.overrides.host_events.clone(),
                    Some(question),
                    &self.connections,
                )?;
            }
            return Ok(result);
        }
        let recorded_authority = if prior_setup.is_some() {
            run_authority
                .map(|authority| {
                    crate::kernel::admission::resolved_authority(
                        authority,
                        &self.skill_dir,
                        self.workspace.env(),
                        self.workspace.cwd(),
                    )
                })
                .transpose()
                .map_err(invalid)?
        } else {
            run_authority
        };
        let run_authority = match &existing {
            Some(record) => {
                RunAuthority::with_connections(recorded_authority.clone(), &record.connections)
            }
            None => RunAuthority::with_connections(recorded_authority.clone(), &self.connections),
        };
        if existing.is_some() {
            crate::input_contract::materialize_complete_method_inputs(
                &self.method.inputs,
                &self.method.input_constraints,
                &workflow_inputs,
            )
            .map_err(|error| error.into_runtime_error())?;
        }
        // Every later step runs under the person's latest standing approvals:
        // those this host brings, or those last recorded, or the set the run
        // started with.
        let run_authority = run_authority.map(|mut authority| {
            if let Some(standing) = host
                .answers
                .standing()
                .map(|(approvals, _)| approvals.to_vec())
                .or_else(|| existing.as_ref().and_then(|record| record.standing.clone()))
            {
                authority.standing_approvals = standing;
            }
            authority
        });
        // The run holds what its host gave it, narrowed by its method's own
        // effects and reach.
        let effective_authority = RunAuthority::of_method(run_authority, &self.method.workflow);
        let input_paths = match &started {
            Some(started) => started.input_paths.clone(),
            None => crate::services::InputPaths::from_inputs(&workflow_inputs),
        };
        let runtime = self.runtime(
            Granted {
                authority: effective_authority,
                input_paths,
            },
            &log,
            run_context,
            prepared.as_ref(),
            host,
            javascript,
        )?;
        // The run starts as its own method needs: its scripts' declared
        // operations admitted, then its worker started if it runs JavaScript.
        let workflow = run_workflow(
            &self.method,
            self.purchase(),
            &workflow_inputs,
            run_act.as_ref(),
            log.run_id(),
            crate::execution::workflow::RunPlace {
                workspace: Some(self.workspace.paths()),
                authority: runtime.options().run_authority.as_ref(),
            },
        )?;
        let start = crate::implementation::start(&runtime, &self.skill_dir, &workflow, false)?;
        match started {
            Some(_) if prior_setup.is_some() => {
                if self.overrides.host_events.is_some() {
                    return Err(invalid("a setup continuation takes no new host claim"));
                }
                log.complete_setup(recorded_authority, start.implementation.clone())?;
                log.load()?;
            }
            // A continuation with an act in flight runs only on the
            // implementation the run started on, unless it's refused as it
            // starts and runs nothing; any other goes on under this runx.
            Some(started) => {
                if self.overrides.host_events.is_some() {
                    return Err(invalid(
                        "a run that already started takes no host's claim: only a start carries one"
                            .to_owned(),
                    ));
                }
                if let Some(reason) = start
                    .refusal
                    .is_none()
                    .then(|| {
                        crate::implementation::refusal(
                            &started.implementation,
                            &start.implementation,
                        )
                    })
                    .flatten()
                    && log.in_flight()?
                {
                    return Err(invalid(format!(
                        "run identity cannot replace its original implementation: {reason}"
                    )));
                }
            }
            None => log.begin_submission(
                StartRequest {
                    skill: &self.manifest.skill,
                    skill_path: &self.workspace.paths().installation(&self.skill_dir),
                    execution_workspace: Some(self.workspace.paths().execution_workspace()),
                    method: &self.method.name,
                    description: self.method.description.as_deref(),
                    package_digest: &self.package_digest,
                    closure_digest,
                    bundled: self.bundled().as_deref(),
                    inputs: &workflow_inputs,
                    input_paths: &runtime.options().input_paths,
                    context: &request_context,
                    run_authority: request.run_authority.as_ref(),
                    act: request.act.as_ref(),
                    driver: host.work.working.driver,
                    model: &host.work.working.model,
                    prepared: prepared.as_ref(),
                    purchase: self.purchase(),
                    implementation: &start.implementation,
                    ran_on: crate::execution_environment::ran_on(&request.env),
                    created_at: &crate::time::now_iso8601(),
                },
                self.overrides.host_events.clone(),
                None,
                &self.connections,
            )?,
        }
        let run = Driven {
            bound: self,
            log: &log,
            runtime: &runtime,
            workflow: &workflow,
        };
        // A run refused as it starts runs nothing, and seals with the refusal
        // as its step's admission would.
        if let Some(refusal) = start.refusal {
            return run.seal_stopped(refusal);
        }
        if host.submits {
            return Ok(RunResult::accepted(log.run_id()));
        }
        let suspension = existing
            .as_ref()
            .and_then(|record| record.suspension.as_ref());
        // Every decision a person brings is the run's before it goes
        // further: recorded in the stream whose request it answers, so the
        // next driver to reach that request uses it, even after a crash.
        // Decisions recorded earlier that no step has used yet are used now.
        // The person's new standing approvals replace the run's set for every
        // later step, and approve each open local effect they cover.
        if let Some((approvals, by)) = host
            .answers
            .standing()
            .map(|(approvals, by)| (approvals.to_vec(), by.clone()))
            && existing.is_some()
        {
            log.record_standing(&approvals, &by)?;
            let artifacts = self.workspace.paths().artifacts();
            for request in &waiting {
                let request_value: ResolutionRequest = serde_json::to_value(&request.value)
                    .and_then(serde_json::from_value)
                    .map_err(|source| RuntimeError::json("reading a waited request", source))?;
                if crate::execution::engine::floor::covers(&request_value, &approvals, &artifacts)?
                {
                    host.answers.grant(&request.id, &request.digest, &by);
                }
            }
        }
        if existing.is_some() {
            host.answers.join_recorded(log.admitted()?);
            for answer in host.answers.brought() {
                match answer.request_id.split_once('#') {
                    Some((path, _)) => log.child(path)?.record_answer(&answer)?,
                    None => log.record_answer(&answer)?,
                }
            }
        }
        if let Some(suspension) = suspension {
            match &suspension.hold {
                // A bounded retry is runx's own: it runs once it is due.
                Hold::Retry { due_at, .. } if !is_due(due_at.as_deref()) => {
                    return self.paused(&log);
                }
                // A claimed step runs again on a person's answer, which its
                // lane checked. An operation's, or a purchase's, whose claim
                // links its attempt, is first reconciled from what custody
                // holds of its act, with nobody asked.
                Hold::Claimed(retry)
                    if host.answers.get(&retry.id, &retry.digest).is_none()
                        && !suspension.links
                        && !workflow.steps.iter().any(|step| {
                            step.id == suspension.step_id
                                && matches!(step.kind, runx_parser::StepKind::Operation(_))
                        }) =>
                {
                    return self.paused(&log);
                }
                Hold::Retry { .. } | Hold::Claimed(_) => {}
                // Nothing new to continue with: the run still waits on what
                // only a host can answer. A run that waits on nothing, a child
                // that sealed before its parent step was recorded, goes on,
                // and so does one with a wait that's due, which is runx's own,
                // or a claimed call's retry, which runx reconciles from what
                // custody holds of its act before anyone is asked.
                Hold::Request(_) | Hold::Child(_)
                    if host.is_idle()
                        && !waiting.is_empty()
                        && !waiting.iter().any(|request| {
                            is_due_wait(request)
                                || is_claims_retry(request)
                                || request
                                    .value
                                    .as_object()
                                    .and_then(|value| value.get("kind"))
                                    .and_then(JsonValue::as_str)
                                    == Some("setup")
                        }) =>
                {
                    return self.paused(&log);
                }
                Hold::Request(_) | Hold::Child(_) => {}
            }
        }
        match runtime.run_workflow_with_host(&self.skill_dir, workflow.clone(), host) {
            Ok(completed) => run.seal_completed(completed),
            Err(RuntimeError::ResolutionPending { .. }) => self.paused(&log),
            // The mutation may be applied and its readback is pending. The
            // run stays open, unsealed, so the call seals once, when its
            // outcome is known: retried while readback may yet arrive, then
            // returned to the operator to reconcile before resuming.
            Err(RuntimeError::ProviderReadbackPending {
                step_id,
                reason,
                resend,
            }) => {
                if resend == runx_contracts::RetryResend::Unsafe {
                    // Keep the existing claimed-step hold. Its operator
                    // acknowledgement cannot bypass the kernel's unresolved
                    // charge custody or authorize an automatic resend.
                    return self.paused(&log);
                }
                let retries = existing.as_ref().map_or(0, |record| record.retries) + 1;
                if retries > MAX_READBACK_RETRIES {
                    return Err(RuntimeError::ProviderReadbackPending {
                        step_id,
                        reason,
                        resend,
                    }
                    .into());
                }
                log.record_retry(
                    &step_id,
                    &ResolutionRequest::Retry {
                        id: format!("provider-readback-{step_id}-{retries}").into(),
                        reason: "Independent provider readback is pending".into(),
                        retry_after_seconds: 300,
                        resend,
                    },
                    crate::time::now(),
                )?;
                self.paused(&log)
            }
            // The method recorded the exact claimed step before dispatch.
            // Return that pending workflow, not an anonymous CLI failure.
            Err(RuntimeError::ProviderEffectUnknown { .. }) => self.paused(&log),
            // Nothing custody holds settled the claimed step it reconciled:
            // it still waits on its retry.
            Err(RuntimeError::Unsettled { .. }) => self.paused(&log),
            Err(error) => run.seal_stopped(error),
        }
    }

    /// The registry reference this run buys: its method is one the registry
    /// sells and it was reached through the registry, so the kernel buys it
    /// rather than run it here (S10).
    fn purchase(&self) -> Option<&str> {
        self.overrides.purchase.as_deref()
    }

    /// The run's runtime for one pass: the skill's environment, what the run
    /// was granted, its prepared context, its log, the stops its host brings,
    /// and the JavaScript session it started.
    fn runtime(
        &self,
        granted: Granted,
        log: &RunLog,
        context: CallerContext,
        prepared: Option<&PreparedContext>,
        host: &RunHost,
        javascript: crate::adapters::javascript::JavaScriptAdapter,
    ) -> Result<Runtime<ExecutableAdapter>, RuntimeError> {
        let mut env = self
            .workspace
            .skill_env_for_skill(&self.skill_dir, Some(&self.packages));
        PreparedContext::apply(prepared, &mut env)?;
        env.insert(RUNX_RUN_ID_ENV.to_owned(), log.run_id().to_owned());
        env.insert(
            crate::paths::RUNX_RECEIPT_DIR_ENV.to_owned(),
            self.workspace
                .receipt_path(self.request.receipt_dir.as_deref())
                .path
                .to_string_lossy()
                .into_owned(),
        );
        let options = RuntimeOptions {
            current_context: context.current,
            historical_context: context.historical,
            run_authority: granted.authority,
            clock: crate::execution::engine::RunClock::System,
            env,
            input_paths: granted.input_paths,
            receipt_signature: self.receipts.signature_config().clone(),
            effects: self.effects.clone(),
            run: log.clone(),
            call_stops: host.stops.clone().unwrap_or_default(),
            packages: Some(match self.purchase() {
                Some(reference) => self.packages.purchase_scope(&self.skill_dir, reference),
                None => self.packages.clone(),
            }),
            chain: Vec::new(),
            reads: crate::execution::engine::RunReads::default(),
            rules: context.rules,
            goal: context.goal,
            workspace: Some(self.workspace.paths().clone()),
            max_concurrency: self.max_concurrency,
            max_receipts: self.max_receipts,
            receipts: host.receipts.clone().unwrap_or_default(),
            pool: host.pool.clone().unwrap_or_default(),
            caller_remakes: false,
        };
        let local_artifacts = crate::services::LocalArtifactService::for_run(
            &options.run.store().project_dir(),
            crate::execution::run_record::root_run_id(options.run.run_id()),
        );
        Ok(Runtime::with_native_services(
            ExecutableAdapter,
            options,
            javascript,
            local_artifacts,
        ))
    }

    /// Every request the run waits on, by address.
    pub(super) fn waiting(&self) -> Result<Vec<PendingRequest>, SkillRunError> {
        let log = self.log()?;
        Ok(log.waiting()?)
    }

    /// What the run's inbox delivered since this driver last took it, where
    /// it still answers what the run waits on, `waiting`, by digest and lane:
    /// the answers a resume brought while a driver held the run. A delivery
    /// whose request was answered since, or changed, is passed over, so a
    /// driver that takes the inbox from its start applies only what still
    /// waits.
    fn delivered(
        &self,
        log: &RunLog,
        waiting: &[PendingRequest],
    ) -> Result<ResolutionAnswers, SkillRunError> {
        let mut through = self
            .inbox
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (read_to, answers) =
            super::waiting_answers(log.store(), log.run_id(), *through, waiting)?;
        *through = read_to;
        Ok(answers)
    }

    /// What works an attached session's children: the drivers the person
    /// set, read from the home as each child starts, and runx's own drive,
    /// for those its record gives runx.
    /// Every continuation of the session's tree carries it, so a child runx
    /// works is taken further whoever continues the session (surface.md
    /// section 4).
    fn session_children(&self) -> std::sync::Arc<crate::host::SessionChildren> {
        std::sync::Arc::clone(self.children.get_or_init(|| {
            std::sync::Arc::new(crate::host::SessionChildren {
                paths: self.workspace.paths().clone(),
                env: self.workspace.env().clone(),
                #[cfg(feature = "agent")]
                drive: std::sync::Arc::new(crate::adapters::drive::Drive::for_session_children(
                    self.workspace
                        .skill_env_for_skill(&self.skill_dir, Some(&self.packages)),
                    self.skill_dir.clone(),
                    crate::agent_config::configured_rounds(&self.request.env, &self.request.cwd),
                )),
            })
        }))
    }

    /// The run this binding drives.
    pub(super) fn run_id(&self) -> &str {
        self.driver.run_id()
    }

    /// The record of the run this binding drives: one log for every pass,
    /// which reads again only what the run committed since it last read.
    /// The package the run's skill runs as, `runx/<name>`,
    /// `<publisher>/<name>` or `project:<name>`, which the model its turns
    /// are worked on is chosen by.
    fn package(&self) -> Result<String, SkillRunError> {
        let root = self
            .packages
            .get(&self.skill_dir)
            .map_err(|error| invalid(error.to_string()))?;
        Ok(match self.packages.identity(&root.package_root) {
            Some(identity) => identity.name(),
            None => crate::identity::skill_identity(&root, self.workspace.env())
                .map_err(invalid)?
                .name(),
        })
    }

    /// The name that lets a continuation reopen the bundled bytes it bound.
    fn bundled(&self) -> Option<String> {
        let root = self.packages.get(&self.skill_dir).ok()?;
        match self.packages.identity(&root.package_root) {
            Some(crate::identity::PackageIdentity::Bundled { name }) => Some(name.clone()),
            _ => None,
        }
    }

    fn log(&self) -> Result<RunLog, SkillRunError> {
        if let Some(log) = self.log.get() {
            return Ok(log.clone());
        }
        let store = KernelStore::for_project(self.workspace.paths())
            .map_err(crate::execution::run_record::RunRecordError::from)
            .map_err(RuntimeError::from)?;
        let log = RunLog::open(store, self.run_id()).map_err(RuntimeError::from)?;
        Ok(self.log.get_or_init(|| log).clone())
    }

    /// The run waits on every request open in it, at any depth.
    fn paused(&self, log: &RunLog) -> Result<RunResult, SkillRunError> {
        let waiting = log.waiting()?;
        Ok(paused_output(
            &self.manifest,
            &self.method.name,
            log.run_id(),
            &waiting,
        ))
    }
}

/// Bind run inputs only when driving work.
fn run_workflow(
    method: &SkillMethodDefinition,
    purchase: Option<&str>,
    inputs: &JsonObject,
    act: Option<&CallAct>,
    run_id: &str,
    place: crate::execution::workflow::RunPlace<'_>,
) -> Result<Workflow, RuntimeError> {
    match purchase {
        Some(reference) => {
            crate::kernel::purchase::PaidMethod::reached(
                reference,
                None,
                &method.name,
                method.offer.as_ref(),
            )
            .ok_or_else(|| {
                RuntimeError::effect_state(
                    "binding the purchase",
                    "the purchase must reach a registry offer",
                )
            })?;
            Ok(crate::execution::workflow::purchase_workflow(
                reference,
                &method.name,
                inputs,
            ))
        }
        None => bind_run_inputs(method.workflow.clone(), inputs, act, run_id, place),
    }
}

/// Rebuild only the output projection, with no execution binding, driver,
/// journal recovery or step dispatch.
pub(super) fn restore_sealed_run(
    request: &SkillRunRequest,
    workspace: &WorkspaceEnv,
    receipts: &ReceiptServices,
    method: &SkillMethodDefinition,
    log: &RunLog,
    record: RunRecord,
) -> Result<RunResult, SkillRunError> {
    let sealed = record
        .sealed
        .clone()
        .ok_or_else(|| invalid("the run has no seal"))?;
    let Origin::Run(started) = &record.origin else {
        return Err(invalid("a child run has no standalone result"));
    };
    let skill = started.skill.clone();
    // The execution index needs the declared steps. Every evaluated
    // value comes from the record, including the original workspace id.
    let workflow = match started.purchase.as_deref() {
        Some(reference) => {
            crate::execution::workflow::purchase_workflow(reference, &method.name, &record.inputs)
        }
        None => method.workflow.clone(),
    };
    let run = sealed_workflow_run(workflow, record, log.store())?;
    // An automatic resume can race a close. It may finish a pending
    // publication but it cannot recreate copies a person retired.
    let automatic = request.receipt_dir.is_none()
        && request.answers.as_ref().is_some_and(|answers| {
            answers.by == runx_contracts::Answerers::runx()
                && answers.document == runx_contracts::ResumeDocument::default()
        });
    let mode = if automatic {
        crate::receipts::store::Mutation::Recover
    } else {
        crate::receipts::store::Mutation::Retrieve
    };
    write_workflow_receipts(request, workspace, receipts, &run, log, mode)?;
    let result = match sealed.terminal_result {
        Some(result) => result,
        None => workflow_run_result(&run)?,
    };
    let output = workflow_run_skill_output(&result, &run)?;
    Ok(sealed_output(
        &skill,
        &method.name,
        log.run_id(),
        &output,
        &result,
        SkillOutputDiagnostics {
            context: Some(workflow_run_context(&run)),
            trace: Some(workflow_run_trace(&run)),
            refusal: run.refusal.clone(),
        },
        &run.receipt,
    ))
}

/// A continuation must present the identity its run was started with. A
/// request that leaves inputs or context empty continues with the recorded
/// ones.
pub(super) fn continuation_identity<'a>(
    record: &'a RunRecord,
    request: &SkillRunRequest,
    request_context: &CallerContext,
    method: &SkillMethodDefinition,
    installation: (&crate::RunxPaths, &std::path::Path),
    package_digest: &str,
    closure_digest: &str,
) -> Result<&'a crate::execution::run_record::Started, SkillRunError> {
    let Origin::Run(started) = &record.origin else {
        return Err(invalid("a child run continues only through its parent"));
    };
    let refuse = |field: &str| {
        invalid(format!(
            "run identity cannot replace its original {field}: a continuation runs under the identity the run started with"
        ))
    };
    if !super::same_installation(
        installation.0,
        installation.1,
        started,
        record.sealed.is_some(),
    )? {
        return Err(refuse("skill directory"));
    }
    if started.method != method.name {
        return Err(refuse("method"));
    }
    if started.package_digest != package_digest {
        return Err(refuse("package digest"));
    }
    if started.closure_digest != closure_digest {
        return Err(refuse("closure"));
    }
    let request_inputs = request
        .inputs
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect::<JsonObject>();
    if !request_inputs.is_empty() && request_inputs != record.inputs {
        return Err(refuse("inputs"));
    }
    // The host's context, never the rules runx read as the run started.
    if (!request_context.current.is_empty() || !request_context.historical.is_empty())
        && (&request_context.current, &request_context.historical)
            != (&record.context.current, &record.context.historical)
    {
        return Err(refuse("agent context"));
    }
    if request.run_authority.is_some() && request.run_authority != started.run_authority {
        return Err(refuse("run authority"));
    }
    if request.act.is_some() && request.act != started.act {
        return Err(refuse("act"));
    }
    Ok(started)
}

/// A run being driven, and what sealing it needs.
/// What a run was granted as it started, and keeps across its continuations:
/// its authority and the paths its inputs name.
struct Granted {
    authority: Option<RunAuthority>,
    input_paths: crate::services::InputPaths,
}

struct Driven<'a> {
    bound: &'a BoundRun,
    log: &'a RunLog,
    runtime: &'a Runtime<ExecutableAdapter>,
    workflow: &'a Workflow,
}

impl Driven<'_> {
    fn seal_completed(&self, run: WorkflowRun) -> Result<RunResult, SkillRunError> {
        let bound = self.bound;
        let result = workflow_run_result(&run)?;
        self.log.record_sealed(
            &run.receipt,
            Some(&result),
            run.stop.as_ref(),
            run.refusal.as_ref(),
            run.declined.as_ref(),
            super::export_registration(
                &bound.request.env,
                &bound.request.cwd,
                bound.request.receipt_dir.as_deref(),
            )?,
        )?;
        #[cfg(feature = "crash-points")]
        crate::crash::at("after_seal", self.log.run_id());
        write_workflow_receipts(
            &bound.request,
            &bound.workspace,
            &bound.receipts,
            &run,
            self.log,
            crate::receipts::store::Mutation::CopySeal,
        )?;
        #[cfg(feature = "crash-points")]
        crate::crash::at("after_receipts", self.log.run_id());
        let output = workflow_run_skill_output(&result, &run)?;
        Ok(sealed_output(
            &bound.manifest.skill,
            &bound.method.name,
            self.log.run_id(),
            &output,
            &result,
            SkillOutputDiagnostics {
                context: Some(workflow_run_context(&run)),
                trace: Some(workflow_run_trace(&run)),
                refusal: None,
            },
            &run.receipt,
        ))
    }

    /// Seal the run where `error` stopped it. A run blocked by a guard or an
    /// authority returns what its steps produced, and the refusal's public
    /// projection beside it, outside the signed receipt; one a step's own
    /// governed ending stopped returns that step's declared outputs.
    fn seal_stopped(&self, error: RuntimeError) -> Result<RunResult, SkillRunError> {
        let bound = self.bound;
        let mut host = RunHost::new(ResolutionAnswers::default());
        let crate::execution::engine::Stopped { run, result } =
            self.runtime
                .seal_stop(self.workflow.clone(), error, &mut host)?;
        let refusal = run.refusal.clone();
        self.log.record_sealed(
            &run.receipt,
            Some(&result),
            run.stop.as_ref(),
            run.refusal.as_ref(),
            run.declined.as_ref(),
            super::export_registration(
                &bound.request.env,
                &bound.request.cwd,
                bound.request.receipt_dir.as_deref(),
            )?,
        )?;
        write_workflow_receipts(
            &bound.request,
            &bound.workspace,
            &bound.receipts,
            &run,
            self.log,
            crate::receipts::store::Mutation::CopySeal,
        )?;
        let output = workflow_run_skill_output(&result, &run)?;
        Ok(sealed_output(
            &bound.manifest.skill,
            &bound.method.name,
            self.log.run_id(),
            &output,
            &result,
            SkillOutputDiagnostics {
                context: Some(workflow_run_context(&run)),
                trace: Some(workflow_run_trace(&run)),
                refusal,
            },
            &run.receipt,
        ))
    }
}

/// An action on one open turn of a paused run, by the turn's address.
pub(super) struct TurnAct {
    pub(super) turn: String,
    pub(super) action: TurnAction,
    /// The agent acting, as its channel knows it.
    pub(super) by: runx_contracts::Actor,
}

pub(super) enum TurnAction {
    Status,
    #[cfg(feature = "mcp")]
    InspectCall(u32),
    /// Read a page of what a locator of the turn names.
    Read {
        locator: String,
        offset: u64,
        limit: Option<u64>,
    },
    /// Admit the call the turn offers as `tool`, under the id its host pins.
    Admit {
        tool: String,
        call_id: Option<String>,
        input: JsonObject,
    },
    /// Execute an admitted call, recording nothing.
    Execute(Box<AdmittedCall>),
    /// Answer the act and go on from it as far as its run goes, `apart` from
    /// the driver for a turn in a child run, which then records nothing
    /// above that run: a completion's or a failure's continuation.
    Continue {
        answer: JsonValue,
        apart: bool,
    },
    /// Take further the calls whose child runs held the act, under the
    /// driver: a continuation's conclusion.
    Settle,
    /// Record what an executed call came to.
    Conclude(Box<ExecutedCall>),
}

/// What an action on a turn did.
pub(super) enum TurnActed {
    Status(Box<TurnStatus>),
    #[cfg(feature = "mcp")]
    InspectedCall(Option<Box<runx_contracts::TurnCallView>>),
    Read(Box<runx_contracts::TurnReadPage>),
    Admitted(Box<Admission>),
    Executed(Box<ExecutedCall>),
    Call(Box<TurnCallResult>),
    Completed,
}

/// The host a run's driver works it through: the answers the caller
/// brought, an action on one of the run's open turns, a test caller's
/// scripted turns, or the drive the run consents to. Anything else
/// suspends the run where it asks.
pub(super) struct RunHost {
    answers: ResolutionAnswers,
    submits: bool,
    /// The answers turns are given while the run is driven, by address, and
    /// who gave each.
    given: BTreeMap<String, (runx_contracts::Actor, JsonValue)>,
    act: Option<TurnAct>,
    /// Whether the act only records what an executed call came to.
    records: bool,
    /// What the act did, once the run reached its turn.
    acted: Option<TurnActed>,
    /// The calls a session executes apart from this pass, by turn and
    /// index: this pass never takes them further.
    in_flight: std::collections::BTreeSet<(String, u32)>,
    /// The stops of the calls its session executes, through which the
    /// session's host cancels one.
    stops: Option<std::sync::Arc<crate::execution::engine::CallStops>>,
    /// What its session's run has drawn of its receipt budget, which every
    /// pass of the session draws from.
    receipts: Option<std::sync::Arc<crate::execution::engine::ReceiptTally>>,
    /// What its session's run has executing at once, within its
    /// `max_concurrency`, in every pass of the session.
    pool: Option<std::sync::Arc<crate::execution::engine::CallPool>>,
    /// What works the run's turns: the drive the run consents to, what
    /// works an attached session's children, and who works the run driven
    /// now.
    work: crate::host::TurnWork,
}

impl RunHost {
    fn new(answers: ResolutionAnswers) -> Self {
        Self {
            answers,
            submits: false,
            given: BTreeMap::new(),
            act: None,
            records: false,
            acted: None,
            in_flight: std::collections::BTreeSet::new(),
            stops: None,
            receipts: None,
            pool: None,
            work: crate::host::TurnWork::of_root(RunDriver::Attached),
        }
    }

    /// A host that does one thing on one of a paused run's turns.
    pub(super) fn acting(act: TurnAct) -> Self {
        Self {
            records: matches!(act.action, TurnAction::Conclude(_)),
            act: Some(act),
            ..Self::new(ResolutionAnswers::default())
        }
    }

    /// What the act did; `None` when the run never reached its turn.
    pub(super) fn acted(&mut self) -> Option<TurnActed> {
        self.acted.take()
    }

    /// Work the run as a session whose calls execute concurrently: `stops`
    /// where each is registered while it executes so the session's host can
    /// cancel it, `shared` the run's receipt tally and pool, which every pass
    /// draws from, and `in_flight` the calls executing apart from this pass.
    pub(super) fn in_session(
        mut self,
        stops: std::sync::Arc<crate::execution::engine::CallStops>,
        shared: &super::turn_session::SessionShared,
        in_flight: std::collections::BTreeSet<(String, u32)>,
    ) -> Self {
        self.stops = Some(stops);
        self.receipts = Some(std::sync::Arc::clone(&shared.receipts));
        self.pool = Some(std::sync::Arc::clone(&shared.pool));
        self.in_flight = in_flight;
        self
    }

    /// Whether this pass executes a call apart from the session's driver: it
    /// writes nothing of the run's own, so it reads the run as it finds it.
    pub(super) fn executes(&self) -> bool {
        self.act.as_ref().is_some_and(|act| {
            matches!(
                act.action,
                TurnAction::Execute(_) | TurnAction::Continue { apart: true, .. }
            )
        })
    }

    /// Whether this pass goes only where its act is: one that executes, or
    /// one that concludes a continuation.
    fn goes_to_act(&self) -> bool {
        self.executes()
            || self
                .act
                .as_ref()
                .is_some_and(|act| matches!(act.action, TurnAction::Settle))
    }

    /// Whether the call at `call` leads to this host's act: its child run is
    /// the run that holds the act's turn, or holds that run.
    fn leads_to_call(&self, call: &str) -> bool {
        self.act
            .as_ref()
            .is_some_and(|act| holds(&child_path(call), run_path(&act.turn)))
    }

    /// Whether this pass may roll back a change a crash left half-applied:
    /// never while a call of the session executes, whose change it would be.
    fn recovers(&self) -> bool {
        self.in_flight.is_empty() && !self.executes()
    }

    /// Whether the drive the run consents to works this pass.
    fn manages(&self) -> bool {
        self.work.drives_root()
    }

    /// Whether this pass continues an attached session's tree with nothing
    /// of the session's own: one that takes further the children its record
    /// gives runx, which its session left when it departed (surface.md
    /// section 4). A pass of the session itself reaches only what it brings
    /// something for.
    fn drives_children(&self) -> bool {
        self.work.session.is_some() && self.act.is_none()
    }

    /// Whether the host brings nothing a paused run could continue with.
    fn is_idle(&self) -> bool {
        !self.manages() && !self.drives_children() && self.answers.is_empty() && self.act.is_none()
    }

    /// An act or an agent's answer reaches a child's turn only where its
    /// host works that child: never one runx works, or one nobody does
    /// (surface.md section 4). A turn of the root is the root driver's,
    /// which [`Self::check_driver`] judges.
    fn check_owners(&self, log: &RunLog) -> Result<(), SkillRunError> {
        let acted = self.act.as_ref().map(|act| act.turn.as_str());
        super::check_owners(
            log.store(),
            log.run_id(),
            acted.into_iter().chain(self.answers.agent_work()),
        )
    }

    /// An action on a turn needs that turn open, but for concluding its
    /// continuation, once its act was answered.
    fn check_turn(&self, run_id: &str, waiting: &[PendingRequest]) -> Result<(), SkillRunError> {
        let Some(act) = self
            .act
            .as_ref()
            .filter(|act| !matches!(act.action, TurnAction::Settle))
        else {
            return Ok(());
        };
        if waiting
            .iter()
            .any(|request| request.id == act.turn && is_turn(request))
        {
            return Ok(());
        }
        Err(invalid(format!(
            "run {run_id} has no open turn {}",
            act.turn
        )))
    }

    /// One driver works a run's turns: the one it started with. A run runx
    /// drives takes a person's approvals from any host, never
    /// another host's agent work, and a run nobody works takes neither.
    fn check_driver(&self, run_id: &str, driver: RunDriver) -> Result<(), SkillRunError> {
        match driver {
            RunDriver::Attached if self.manages() => Err(invalid(format!(
                "run {run_id} is driven by the host it is attached to, so runx cannot drive its turns"
            ))),
            RunDriver::Managed
                if !self.manages() && (self.act.is_some() || self.answers.answers_agents()) =>
            {
                Err(invalid(format!(
                    "runx drives run {run_id}'s turns, so another host cannot work them"
                )))
            }
            RunDriver::Unassigned
                if self.manages() || self.act.is_some() || self.answers.answers_agents() =>
            {
                Err(invalid(format!(
                    "no driver works run {run_id}'s turns, so nothing can work them"
                )))
            }
            RunDriver::Attached | RunDriver::Managed | RunDriver::Unassigned => Ok(()),
        }
    }

    /// Take further each pending call of `turn` this host brings something
    /// for. A pass that executes a call takes nothing else further: it only
    /// descends through the skill call whose child holds its act's turn, which
    /// records nothing while that child still waits.
    fn settle(&mut self, turn: &mut dyn Turn) -> Result<(), RuntimeError> {
        let address = turn.invocation().id.as_str().to_owned();
        let mut reached = Vec::new();
        for (index, waiting) in turn.pending_calls()? {
            if !self.in_flight.contains(&(address.clone(), index))
                && if self.goes_to_act() {
                    self.leads_to_act(&waiting) || self.leads_to_call(&format!("{address}/{index}"))
                } else {
                    self.reaches(&waiting)?
                }
            {
                reached.push(index);
            }
        }
        for index in reached {
            turn.settle(self, index)?;
        }
        Ok(())
    }

    /// Whether a call that waits on `waiting` leads to this host's act: the
    /// turn the act is for waits in the call's child.
    fn leads_to_act(&self, waiting: &[ResolutionRequest]) -> bool {
        self.act.as_ref().is_some_and(|act| {
            waiting
                .iter()
                .any(|request| resolution_request_id(request) == act.turn)
        })
    }

    /// Whether this host brings something for a call that waits on
    /// `waiting`: an answer to one of them, an action on one of its turns, a
    /// script for one of its turns, or the drive for a turn, which takes a
    /// claimed call's retry further too: runx reconciles it from what custody
    /// holds of its act before anyone is asked, and before it drives the
    /// turn. A call that waits on nothing, a child run that sealed or never
    /// started, or a script's wait the clock has reached, is taken further by
    /// any host. An attached host's call made again takes its own claimed
    /// call further.
    fn reaches(&self, waiting: &[ResolutionRequest]) -> Result<bool, RuntimeError> {
        let drives = self.manages() || self.drives_children();
        if waiting.is_empty()
            || waiting
                .iter()
                .any(|request| wait_is_due(request) || (drives && claims_retry(request)))
        {
            return Ok(true);
        }
        for request in waiting {
            let id = resolution_request_id(request);
            let digest = crate::execution::run_record::request_digest(request)?;
            let turn = matches!(request, ResolutionRequest::Turn { .. });
            if self.answers.get(id, &digest).is_some()
                || self.act.as_ref().is_some_and(|act| act.turn == id)
                || (drives && turn)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// The path, below the root, of the run that raises the request at
/// `address`: empty at the root.
pub(super) fn run_path(address: &str) -> &str {
    address.split_once('#').map_or("", |(path, _)| path)
}

/// The path, below the root, of the child run the call at `call`, an
/// address in the run, starts.
fn child_path(call: &str) -> String {
    match call.split_once('#') {
        Some((path, local)) => format!("{path}/{local}"),
        None => call.to_owned(),
    }
}

/// Whether the run at `path` is the run at `held` or holds it.
fn holds(path: &str, held: &str) -> bool {
    !path.is_empty()
        && (held == path
            || held
                .strip_prefix(path)
                .is_some_and(|rest| rest.starts_with('/')))
}

/// The turn's own call that leads to the run holding the turn at `turn`, as
/// the turn it was made in and its index there: none for a turn of the root
/// run. A run path is its steps from the root, each followed by the index of
/// the call that ran the next run, and a script's call by its own index
/// after its script's; so the call that leads there is the last step's
/// first index, whichever of a turn's calls or its script's started the run.
pub(super) fn leading_call(turn: &str) -> Option<(String, u32)> {
    let segments = run_path(turn)
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();
    let step = segments
        .iter()
        .rposition(|segment| segment.starts_with(|first: char| first.is_ascii_alphabetic()))?;
    let index = segments.get(step + 1)?.parse().ok()?;
    Some(match step {
        0 => (segments[0].to_owned(), index),
        _ => (
            format!("{}#{}", segments[..step].join("/"), segments[step]),
            index,
        ),
    })
}

/// The answer `given` or `answers` hold for `request`, by its address, and
/// who gave it.
fn answer_from(
    given: &mut BTreeMap<String, (runx_contracts::Actor, JsonValue)>,
    answers: &ResolutionAnswers,
    request: &ResolutionRequest,
) -> Result<Option<ResolutionResponse>, RuntimeError> {
    let request_id = resolution_request_id(request).to_owned();
    if let Some((by, payload)) = given.remove(&request_id) {
        return Ok(Some(ResolutionResponse { by, payload }));
    }
    let current = crate::execution::run_record::request_digest(request)?;
    let (Some(payload), Some(by)) = (
        answers.get(&request_id, &current).cloned(),
        answers.by(&request_id).cloned(),
    ) else {
        return Ok(None);
    };
    Ok(Some(ResolutionResponse { by, payload }))
}

impl Host for RunHost {
    /// A session's pass hands its agent what it recorded: each call's
    /// result as it settles.
    fn answers_each_call(&self) -> bool {
        self.act.is_some()
    }

    /// Only a drive at a loopback endpoint working a run runx works is
    /// known to run here; a host that works the run's turns from outside
    /// may run its model anywhere, and a child runx works never makes its
    /// attached parent local.
    fn reads_local_only(&self) -> bool {
        self.work.reads_local_only()
    }

    fn report(&mut self, _event: runx_contracts::ExecutionEvent) -> Result<(), RuntimeError> {
        Ok(())
    }

    fn resolve(
        &mut self,
        request: ResolutionRequest,
    ) -> Result<Option<ResolutionResponse>, RuntimeError> {
        answer_from(&mut self.given, &self.answers, &request)
    }

    /// A call apart from the driver is answered from the same answers, and
    /// runx drives the turns it opens there, as it works the
    /// driver's.
    fn detached(&self) -> Option<crate::host::DetachedHost> {
        let mut given = self.given.clone();
        let answers = self.answers.clone();
        Some(crate::host::DetachedHost::working(
            Box::new(move |request| answer_from(&mut given, &answers, &request)),
            self.work.clone(),
        ))
    }

    fn child_driver(
        &self,
        package: &str,
        method: &str,
    ) -> Result<Option<crate::host::ChildDriver>, RuntimeError> {
        self.work.child_driver(package, method).map(Some)
    }

    fn enter_child(
        &mut self,
        driver: Option<crate::host::ChildDriver>,
        package: &str,
        method: &str,
    ) -> Option<crate::host::Working> {
        Some(self.work.enter_child(driver, package, method))
    }

    fn leave_child(&mut self, parent: Option<crate::host::Working>) {
        if let Some(parent) = parent {
            self.work.working = parent;
        }
    }

    fn log(&mut self, _message: String) -> Result<(), RuntimeError> {
        Ok(())
    }

    fn records(&self) -> bool {
        self.records
    }

    fn executes(&self) -> bool {
        RunHost::executes(self)
    }

    fn leads_to(&self, call: &str) -> bool {
        !self.goes_to_act() || self.leads_to_call(call)
    }

    fn executing(&self, step: &str, index: u32) -> bool {
        self.in_flight.contains(&(step.to_owned(), index))
    }

    /// The calls this host brings something for go further first. Then the
    /// host does what it came to do on this turn, works it from a test
    /// script, or runx drives it once nothing in it waits on a
    /// human.
    fn drive_turn(&mut self, turn: &mut dyn Turn) -> Result<(), RuntimeError> {
        self.settle(turn)?;
        let address = turn.invocation().id.as_str().to_owned();
        if let Some(act) = self.act.take_if(|act| act.turn == address) {
            self.acted = Some(match act.action {
                TurnAction::Status => TurnActed::Status(Box::new(turn.status()?)),
                #[cfg(feature = "mcp")]
                TurnAction::InspectCall(index) => TurnActed::InspectedCall(
                    turn.call_at(index)?
                        .as_ref()
                        .map(|call| Box::new(runx_contracts::TurnCallView::from(call))),
                ),
                TurnAction::Read {
                    locator,
                    offset,
                    limit,
                } => TurnActed::Read(Box::new(turn.read(&locator, offset, limit, false)?)),
                TurnAction::Admit {
                    tool,
                    call_id,
                    input,
                } => TurnActed::Admitted(Box::new(admit_tool(turn, self, &tool, call_id, input)?)),
                TurnAction::Execute(admitted) => {
                    TurnActed::Executed(Box::new(turn.execute(self, *admitted)?))
                }
                TurnAction::Conclude(executed) => {
                    TurnActed::Call(Box::new(turn.conclude(*executed)?))
                }
                TurnAction::Continue { answer, .. } => {
                    self.given.insert(address, (act.by.clone(), answer));
                    TurnActed::Completed
                }
                TurnAction::Settle => TurnActed::Completed,
            });
            return Ok(());
        }
        if let Some(output) = self.work.worker().answer(turn, self)? {
            self.given
                .insert(address, (runx_contracts::Actor::Runx, output));
        }
        Ok(())
    }
}

/// Whether a bounded retry due at `due_at` may run now, by the one rule of
/// when a retry is due ([`crate::execution::run_record::retry_due`]).
fn is_due(due_at: Option<&str>) -> bool {
    crate::time::now()
        >= std::time::SystemTime::from(crate::execution::run_record::retry_due(due_at))
}

/// Whether `request` is a script's wait the clock has reached.
fn is_due_wait(request: &PendingRequest) -> bool {
    serde_json::to_value(&request.value)
        .and_then(serde_json::from_value)
        .is_ok_and(|request| wait_is_due(&request))
}

/// Whether `request` is a script's wait the clock has reached.
fn wait_is_due(request: &ResolutionRequest) -> bool {
    match (
        request,
        crate::execution::engine::RunClock::System.now_millis(),
    ) {
        (ResolutionRequest::Wait { until, .. }, Some(now)) => now >= *until,
        _ => false,
    }
}

/// Whether `request` is the retry a claimed call waits on, which nothing but
/// its act's evidence or a person settles; a bounded retry is runx's own.
fn is_claims_retry(request: &PendingRequest) -> bool {
    serde_json::to_value(&request.value)
        .and_then(serde_json::from_value)
        .is_ok_and(|request| claims_retry(&request))
}

/// Whether `request` is a claimed call's retry, as [`is_claims_retry`] reads
/// a recorded one.
fn claims_retry(request: &ResolutionRequest) -> bool {
    matches!(
        request,
        ResolutionRequest::Retry {
            retry_after_seconds: 0,
            ..
        }
    )
}

fn is_turn(request: &PendingRequest) -> bool {
    request
        .value
        .as_object()
        .and_then(|value| value.get("kind"))
        == Some(&JsonValue::String("turn".to_owned()))
}

fn resolution_request_id(request: &ResolutionRequest) -> &str {
    match request {
        ResolutionRequest::Input { id, .. }
        | ResolutionRequest::Approval { id, .. }
        | ResolutionRequest::Turn { id, .. }
        | ResolutionRequest::Retry { id, .. }
        | ResolutionRequest::Purchase { id, .. }
        | ResolutionRequest::Setup { id, .. }
        | ResolutionRequest::Wait { id, .. } => id.as_str(),
    }
}

/// Write the receipts `run` sealed, each a copy of its record's in `record`.
fn write_workflow_receipts(
    request: &SkillRunRequest,
    workspace: &WorkspaceEnv,
    receipts: &ReceiptServices,
    run: &WorkflowRun,
    record: &RunLog,
    mode: crate::receipts::store::Mutation,
) -> Result<(), SkillRunError> {
    super::write_recorded_receipts(
        receipts,
        &workspace.receipt_path(request.receipt_dir.as_deref()),
        super::export_registration(&request.env, &request.cwd, request.receipt_dir.as_deref())?
            .as_deref(),
        &run.steps,
        &run.receipt,
        record,
        mode,
    )
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "agent")]
    use runx_contracts::RunOutcome;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::*;

    /// The turn's own call that leads to a child run's turn: the last step's
    /// first index, whether the turn or its script made the call.
    #[test]
    fn a_childs_turn_is_led_to_by_its_turns_own_call() {
        assert_eq!(super::leading_call("answer"), None);
        assert_eq!(
            super::leading_call("answer/0#child"),
            Some(("answer".to_owned(), 0))
        );
        assert_eq!(
            super::leading_call("answer/0/2#child"),
            Some(("answer".to_owned(), 0))
        );
        assert_eq!(
            super::leading_call("answer/0/draft/1/2#bind"),
            Some(("answer/0#draft".to_owned(), 1))
        );
    }

    #[test]
    fn a_managed_run_takes_approvals_but_no_other_hosts_agent_work() -> Result<(), SkillRunError> {
        let acting = RunHost::acting(TurnAct {
            turn: "answer".to_owned(),
            action: TurnAction::Status,
            by: runx_contracts::Actor::mcp_agent(),
        });
        assert!(acting.check_driver("run", RunDriver::Attached).is_ok());
        assert!(acting.check_driver("run", RunDriver::Managed).is_err());

        let agent_work = RunHost::new(ResolutionAnswers::from_document(
            runx_contracts::ResumeDocument {
                answers: [(
                    "answer".to_owned(),
                    runx_contracts::BoundAnswer {
                        request_digest: "sha256:answer".into(),
                        value: JsonValue::String("done".to_owned()),
                    },
                )]
                .into(),
                ..Default::default()
            },
            &runx_contracts::Answerers::mcp(),
        )?);
        let refused = agent_work
            .check_driver("run", RunDriver::Managed)
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(refused.contains("runx drives run"), "{refused}");
        assert!(agent_work.check_driver("run", RunDriver::Attached).is_ok());

        let approvals = RunHost::new(ResolutionAnswers::default());
        assert!(approvals.check_driver("run", RunDriver::Managed).is_ok());
        Ok(())
    }
    use crate::adapter::SkillAdapter;

    #[test]
    fn terminal_skill_failure_uses_only_an_exact_workflow_step_identity()
    -> Result<(), Box<dyn std::error::Error>> {
        let workflow = crate::execution::workflow::testing::method_workflow(
            "authoring",
            "minimum_runx: 0.12.0\nmethods:\n  run:\n    steps:\n      - id: apply\n        skill: ./apply\n",
        )?;
        let owned = RuntimeError::failed("runx.skill.apply", "candidate test failed")
            .at_workflow_step("apply");
        let nested = RuntimeError::failed("runx.skill.apply", "candidate test failed");

        assert_eq!(
            crate::execution::engine::failed_step_id(&workflow, &owned).as_deref(),
            Some("apply")
        );
        assert_eq!(
            crate::execution::engine::failed_step_id(&workflow, &nested),
            None
        );
        Ok(())
    }

    #[test]
    fn the_executable_adapter_refuses_an_turn() {
        let invocation = SkillInvocation {
            reach: runx_contracts::Reach::Inputs,
            historical_context: Vec::new(),
            skill_name: "fixture".to_owned(),
            step_id: None,
            artifacts: None,
            environment: Default::default(),
            executable: crate::adapter::Executable::Agent(runx_parser::AgentTask {
                task: "review".to_owned(),
                allowance: Default::default(),
                connectors: Default::default(),
                requires: Default::default(),
                context_kinds: Default::default(),
                context_inherit: None,
                context_voice: false,
                context_entries: Default::default(),
            }),
            outputs: None,
            inputs: JsonObject::new(),
            resolved_inputs: JsonObject::new(),
            current_context: Vec::new(),
            provenance: Vec::new(),
            skill_directory: PathBuf::from("."),
            env: BTreeMap::new(),
            credential_delivery: crate::credentials::CredentialDelivery::none(),
        };

        let result = ExecutableAdapter.invoke(invocation);
        assert!(
            matches!(
                &result,
                Err(RuntimeError::UnsupportedExecutable { kind }) if kind == "agent"
            ),
            "unexpected turn result: {result:?}"
        );
    }

    #[cfg(feature = "agent")]
    #[test]
    fn a_driven_turns_failure_is_typed_sealed_and_visible_in_history()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::LocalReceiptStore;
        use crate::adapters::agent::{
            AgentExecutionTelemetry, AgentToolExecutionTrace, DriveError,
        };
        use crate::execution::run_record::{RunFilter, RunState};
        use crate::receipts::archive::{ReceiptFilter, list_receipts};
        use runx_core::state_machine::WorkflowState;

        let signature = crate::receipts::RuntimeReceiptSignatureConfig::fixture()?;
        for suspended in [false, true] {
            let temp = tempfile::tempdir()?;
            let receipt_dir = temp.path().join("receipts");
            let env = BTreeMap::from([(
                crate::paths::RUNX_PROJECT_DIR_ENV.to_owned(),
                temp.path().join(".runx").display().to_string(),
            )]);
            let workflow = crate::execution::workflow::testing::method_workflow(
                "drive-workflow-failure",
                r#"
minimum_runx: 0.12.0
methods:
  run:
    steps:
      - id: compose
        skill: ./compose
"#,
            )?;
            let store =
                KernelStore::for_project(&crate::paths::RunxPaths::resolve(&env, temp.path()))?;
            let log = RunLog::open(store, "run_drive_failure")?;
            log.begin(StartRequest {
                skill: "drive-workflow-failure",
                skill_path: "skill",
                execution_workspace: None,
                method: "default",
                description: None,
                package_digest: "sha256:package",
                closure_digest: "sha256:closure",
                bundled: None,
                inputs: &JsonObject::new(),
                input_paths: &crate::services::InputPaths::default(),
                context: &CallerContext::default(),
                run_authority: None,
                act: None,
                driver: RunDriver::Managed,
                model: &crate::ModelName::Default,
                prepared: None,
                purchase: None,
                implementation: &runx_contracts::RunImplementation {
                    runtime: "sha256:runtime".into(),
                    worker: None,
                },
                ran_on: runx_contracts::RanOn::Local,
                created_at: "2026-07-24T00:00:00Z",
            })?;
            if suspended {
                log.record_request(
                    "compose",
                    1,
                    &ResolutionRequest::Retry {
                        id: "compose".into(),
                        reason: "the turn is open".into(),
                        retry_after_seconds: 1,
                        resend: runx_contracts::RetryResend::Safe,
                    },
                    false,
                )?;
            }
            let mut options = RuntimeOptions::new(env.clone(), signature.clone(), log.clone());
            options.clock =
                crate::execution::engine::RunClock::Fixed("2026-07-24T00:00:00Z".to_owned());
            let runtime = Runtime::new(ExecutableAdapter, options);
            let error = DriveError::bounded_failure(
                runx_contracts::SealReason::DriveRoundBudgetExhausted,
                "it made 3 rounds of calls and never answered",
                AgentExecutionTelemetry {
                    rounds: Some(3),
                    model_calls: Some(4),
                    input_tokens: None,
                    output_tokens: None,
                    tool_calls: Some(3),
                    tools: Some(vec!["data.read".to_owned()]),
                    tool_executions: Some(vec![AgentToolExecutionTrace {
                        tool: "data.read".to_owned(),
                        status: "success".to_owned(),
                        receipt_id: Some("rct_child".to_owned()),
                        resolution_kind: None,
                        rule: None,
                    }]),
                },
            );
            let runtime_error =
                RuntimeError::drive_resolution("referenced-agent-method", "compose", error)
                    .at_workflow_step("compose");
            let mut host = RunHost::new(ResolutionAnswers::default());
            let run = runtime.seal_failed_with_host(
                workflow,
                "compose",
                runtime_error,
                crate::receipts::WorkflowEnding {
                    outcome: RunOutcome::Failed,
                    reason: Some(runx_contracts::SealReason::DriveRoundBudgetExhausted),
                },
                &mut host,
            )?;

            assert_eq!(run.progress.state, WorkflowState::Failed);
            assert_eq!(run.receipt.seal.outcome, RunOutcome::Failed);
            assert_eq!(run.steps.len(), 1);
            assert_eq!(run.progress.steps[0].attempts, 1);
            let step = &run.steps[0];
            assert_eq!(step.attempt, 1);
            assert_eq!(step.receipt.seal.outcome, RunOutcome::Failed);
            assert_eq!(
                step.receipt.seal.reason,
                Some(runx_contracts::SealReason::DriveRoundBudgetExhausted)
            );
            let encoded = serde_json::to_string(&step.receipt)?;
            assert!(!encoded.contains("prompt"));
            assert!(!encoded.contains("credential"));
            assert!(!encoded.contains("raw_output"));

            log.record_sealed(
                &run.receipt,
                None,
                run.stop.as_ref(),
                run.refusal.as_ref(),
                run.declined.as_ref(),
                None,
            )?;
            let runs = crate::execution::run_record::test_reads::list_runs(
                &env,
                temp.path(),
                &RunFilter::default(),
            )?;
            assert_eq!(runs.runs.len(), 1);
            assert_eq!(runs.runs[0].state, RunState::Sealed);
            assert_eq!(runs.runs[0].outcome, Some(RunOutcome::Failed));
            assert_eq!(runs.runs[0].pending_request_id, None);

            let request = SkillRunRequest {
                current_context: Vec::new(),
                historical_context: Vec::new(),
                run_authority: None,
                act: None,
                skill_path: temp.path().join("skill"),
                receipt_dir: Some(receipt_dir.clone()),
                run_id: None,
                answers: None,
                inputs: Default::default(),
                env: Default::default(),
                cwd: temp.path().to_path_buf(),
                drive: Default::default(),
            };
            let workspace = WorkspaceEnv::new(Default::default(), temp.path().to_path_buf())?;
            let receipts = ReceiptServices::from_signature_config(signature.clone());
            write_workflow_receipts(
                &request,
                &workspace,
                &receipts,
                &run,
                &log,
                crate::receipts::store::Mutation::Repair,
            )?;
            let store = LocalReceiptStore::new(&receipt_dir);
            let listing = list_receipts(
                &store,
                workspace.paths(),
                &ReceiptFilter::default(),
                signature.signature_policy(),
            )?;
            assert_eq!(listing.receipts.len(), 1);
            assert!(
                listing
                    .receipts
                    .iter()
                    .all(|receipt| receipt.outcome == "failed")
            );
            let with_steps = list_receipts(
                &store,
                workspace.paths(),
                &ReceiptFilter {
                    include_internal: true,
                    ..ReceiptFilter::default()
                },
                signature.signature_policy(),
            )?;
            assert_eq!(with_steps.receipts.len(), 2);
        }
        Ok(())
    }

    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "a test reads the environment it runs in, never a run's"
    )]
    fn workflow_process_uses_structured_credential_redaction()
    -> Result<(), Box<dyn std::error::Error>> {
        const MARKER: &str = "cli-credential-redaction-sentinel";
        let workspace = tempfile::tempdir()?;
        let mut env: BTreeMap<String, String> = std::env::vars().collect();
        env.insert(
            crate::paths::RUNX_CWD_ENV.to_owned(),
            workspace.path().to_string_lossy().into_owned(),
        );
        env.remove(crate::paths::RUNX_PROJECT_DIR_ENV);
        let secret = "cli-credential-redaction-sentinel-\"quoted\\slash\ncontrol";
        let delivery = crate::credentials::CredentialDelivery::process_env(
            "twitter",
            "oauth1_user",
            "TWITTER_TOKEN",
            "ref:twitter:primary",
            secret,
        )?;
        let encoded = serde_json::to_string(&JsonValue::Object(JsonObject::from([
            (secret.to_owned(), JsonValue::String(secret.to_owned())),
            (
                "nested".to_owned(),
                JsonValue::Array(vec![JsonValue::String(secret.to_owned())]),
            ),
        ])))?;
        let invocation = SkillInvocation {
            reach: runx_contracts::Reach::Inputs,
            historical_context: Vec::new(),
            skill_name: "credential-observation".to_owned(),
            step_id: None,
            artifacts: None,
            environment: Default::default(),
            executable: crate::adapter::Executable::Process(runx_parser::ProcessTool {
                command: "/bin/sh".to_owned(),
                args: vec![
                    "-c".to_owned(),
                    "test -n \"$TWITTER_TOKEN\" && printf '%s' \"$1\"".to_owned(),
                    "runx-credential-redaction".to_owned(),
                    encoded,
                ],
                cwd: None,
                timeout_seconds: None,
                output_mb: None,
                inputs_via: None,
                environment: Default::default(),
            }),
            outputs: None,
            inputs: JsonObject::new(),
            resolved_inputs: JsonObject::new(),
            current_context: Vec::new(),
            provenance: Vec::new(),
            skill_directory: workspace.path().to_path_buf(),
            env,
            credential_delivery: delivery,
        };

        let output = ExecutableAdapter.invoke(invocation)?;

        assert!(output.succeeded());
        assert!(!serde_json::to_string(&output.value)?.contains(MARKER));
        let projection =
            crate::execution::output_projection::project_step_claim(JsonObject::new(), None);
        let value = serde_json::to_string(&output.value)?;
        assert!(projection.outputs.is_empty());
        assert!(value.contains("[redacted-credential]"));
        assert!(!value.contains(MARKER));
        assert!(!format!("{output:?}").contains(MARKER));
        let credentials = serde_json::to_string(output.observations.credentials())?;
        assert!(credentials.contains("runx:credential:local:"));
        assert!(!credentials.contains(MARKER));

        let receipt = crate::receipts::step_receipt(
            crate::receipts::RunScope {
                run_id: "run_credential",
                workflow_name: "credential_workflow",
            },
            "credential_cli",
            1,
            &output,
            &JsonObject::new(),
            "2026-07-15T00:00:00Z",
            crate::receipts::RuntimeReceiptSignatureConfig::fixture()?.signature_policy(),
        )?;
        assert!(
            receipt.seal.criteria[0]
                .verification_refs
                .iter()
                .any(|reference| {
                    reference.reference_type == runx_contracts::ReferenceType::Credential
                })
        );
        assert!(!serde_json::to_string(&receipt)?.contains(MARKER));
        Ok(())
    }
}
