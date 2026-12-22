//! Agent turns. An agent step whose act is unanswered holds its turn open,
//! and its host works the turn: the agent calls back into the run within the
//! act's allowance. A call runs as one step under the agent step's own
//! runtime, at whatever depth the step runs, so it is admitted, executed and
//! sealed exactly as the step kind it names would be, and it is recorded in
//! the run's stream before its outcome is returned. A skill call runs its
//! child skill as a child run of its own, whose turns are open turns too. The
//! turn ends when the host answers the act.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::BTreeMap;
use std::path::Path;

use runx_contracts::connector::{
    ConnectorBinding, ConnectorOperation, Implementation, OperationName,
};
use runx_contracts::javascript_worker::{ScriptContext, ScriptInputReference};
use runx_contracts::schema::NonEmptyString;
use runx_contracts::{
    AllowedOperation, Artifact, ArtifactLabels, BoundClosure, CallAct, CallTarget, JsonObject,
    JsonValue, LoadedPackage, ProjectBinding, ProvenanceEntry, Reference, ReferenceType,
    ResolutionRequest, RunCallOutput, TurnAllowance, TurnCallOutcome, TurnCallResult, TurnCallView,
    TurnInvocation, TurnLoad, TurnLocator, TurnReadPage, TurnStatus, TurnTool, TurnView,
};
use runx_parser::{
    AskGate, AskReason, ConnectorRequirement, LoadStep, LoadTarget, OperationStepTarget,
    SkillTarget, StepKind, ToolTarget, WorkflowStep,
};

pub mod projection;

use super::super::run_record::{
    Answer, CallOutcome, CallRecord, ModelHistory, PendingRequest, RecordedCall, call_step_id,
    request_digest,
};
use super::super::workflow::{
    LoadedStepSkill, LoadedStepSkillPackage, StepSkillLoadOptions, load_step_skill, step_skill,
    turn_skill_target,
};
use super::step_handlers::{
    StepRunRequest, output_error, run_step_with_inputs, run_step_with_loaded_skill_inputs,
};
use super::steps::AnsweringHost;
use super::{CallStop, CallWork, Runtime, StepRun};
use crate::RuntimeError;
use crate::adapter::SkillAdapter;
use crate::host::Host;
use crate::kernel::store::Durability;

/// Keeps the exact request the native driver is about to send its model, as
/// a `local_only` artifact, for that call's record to carry.
pub type ModelRequestRecorder = Box<dyn Fn(&[u8]) -> Result<(), RuntimeError>>;

/// A turn its host hasn't answered, held open as the host works it.
pub trait Turn {
    /// The act the turn answers; its id is the turn's address.
    fn invocation(&self) -> &TurnInvocation;

    /// The agent step that holds the turn.
    fn step_id(&self) -> &str;

    /// Where the native driver keeps the exact request it sends its model,
    /// when this turn belongs to a native run.
    fn model_request_recorder(&self) -> Option<ModelRequestRecorder> {
        None
    }

    /// The calls the turn offers its agent: one per allowance entry, named
    /// for MCP.
    fn tools(&self) -> Result<Vec<TurnTool>, RuntimeError>;

    /// What the turn's workspace holds, as `skill_call`'s words tell its
    /// model, read when its tools are offered: none where it holds nothing.
    fn holds(&self) -> Option<String> {
        None
    }

    /// The tools available with only the specified calls' loads visible.
    fn tools_for(
        &self,
        _visible: Option<&dyn Fn(u32) -> bool>,
    ) -> Result<Vec<TurnTool>, RuntimeError> {
        self.tools()
    }

    /// How each call the turn made so far ended.
    fn calls(&self) -> Result<Vec<TurnCallResult>, RuntimeError>;

    /// How the call at this index stands, if the turn holds it.
    fn call_at(&self, index: u32) -> Result<Option<TurnCallResult>, RuntimeError> {
        Ok(self.calls()?.into_iter().find(|call| call.index == index))
    }

    /// Calls that have not settled and the requests each waits on.
    fn pending_calls(&self) -> Result<Vec<(u32, Vec<ResolutionRequest>)>, RuntimeError> {
        Ok(self
            .calls()?
            .into_iter()
            .filter_map(|call| match call.outcome {
                TurnCallOutcome::Pending { waiting, .. } => Some((call.index, waiting)),
                _ => None,
            })
            .collect())
    }

    /// The turn as its agent reads it, its act's context as an index.
    fn status(&self) -> Result<TurnStatus, RuntimeError> {
        Ok(TurnStatus {
            invocation: TurnView::from(self.invocation()),
            tools: self.tools()?.iter().map(TurnTool::viewed).collect(),
            calls: self.calls()?.iter().map(TurnCallView::from).collect(),
        })
    }

    /// A page of what `locator` names in this turn: an entry of its act's
    /// context, an input of its act, or a call it made. A locator the turn
    /// does not hold is refused, so a read never reaches past its turn.
    /// A program reads each as runx records it. `for_model` reads it as
    /// runx's own driver gives it its model, exactly as the turn's opening
    /// and its results do, each digest by its start (`projection::brief`).
    fn read(
        &self,
        locator: &str,
        offset: u64,
        limit: Option<u64>,
        for_model: bool,
    ) -> Result<TurnReadPage, RuntimeError> {
        let refused = || RuntimeError::ContinuationRejected {
            reason: format!(
                "turn {} holds no {locator}: read a locator its status lists, an input of its act as input:<name>, or one of its calls as call:<index>",
                self.invocation().id
            ),
        };
        let named = TurnLocator::parse(locator).ok_or_else(refused)?;
        let envelope = &self.invocation().envelope;
        let entry = |entries: &[runx_contracts::ContextEntry], index: usize| {
            entries.get(index).map(|entry| {
                if for_model {
                    JsonValue::Object(projection::brief::for_model(entry))
                } else {
                    JsonValue::Object(entry.data.clone())
                }
            })
        };
        let mut value = match &named {
            TurnLocator::Current(index) => entry(&envelope.current_context, *index),
            TurnLocator::Historical(index) => entry(&envelope.historical_context, *index),
            TurnLocator::Input(name) => envelope.inputs.get(name).cloned(),
            TurnLocator::Call(index) => self
                .call_at(*index)?
                .map(|call| {
                    JsonValue::from_serialize(&if for_model {
                        projection::model_view(&call)
                    } else {
                        TurnCallView::from(&call)
                    })
                })
                .transpose()
                .map_err(|error| RuntimeError::effect_state("reading a call", error.to_string()))?,
        }
        .ok_or_else(refused)?;
        if for_model {
            projection::digests::shorten(&mut value);
        }
        let text = match value {
            JsonValue::String(text) => text,
            // A call read by its locator is what its model is given whole.
            other if for_model && matches!(named, TurnLocator::Call(_)) => {
                projection::texts::shown(&other, projection::texts::Reach::Objects, "text")?
            }
            other => serde_json::to_string_pretty(&other)
                .map_err(|source| RuntimeError::json("reading a turn's item", source))?,
        };
        Ok(TurnReadPage::of(&named, &text, offset, limit))
    }

    /// Make a new call as `tool`, the one the turn offers it as. `host`
    /// answers what the call itself asks; a call it cannot answer is pending
    /// until it can. A `call_id` the turn already records returns that call
    /// when its target and input are the same, and is refused otherwise, so a
    /// call made again after a crash never runs twice.
    fn call(
        &mut self,
        host: &mut dyn Host,
        call_id: Option<String>,
        tool: &TurnTool,
        input: JsonObject,
    ) -> Result<TurnCallResult, RuntimeError> {
        match self.admit(host, call_id, tool, input)? {
            Admission::Settled(result) => Ok(*result),
            Admission::Admitted(admitted) => {
                let executed = self.execute(host, *admitted)?;
                self.conclude(executed)
            }
        }
    }

    /// Admit a new call as `call` makes it, without executing it. A call that
    /// settles at admission (refused, held on the floor, made before under
    /// its `call_id`, which is taken further by its act's evidence while it
    /// stands claimed, or one that reaches nothing and runs at once) returns
    /// its result; one that reaches the world is claimed in the run's record,
    /// its index reserved, and returned to execute apart from the turn's
    /// driver. Its input is admitted in the order `tool`'s schema writes it,
    /// whatever order its host sent it in.
    fn admit(
        &mut self,
        host: &mut dyn Host,
        call_id: Option<String>,
        tool: &TurnTool,
        input: JsonObject,
    ) -> Result<Admission, RuntimeError>;

    /// Execute an admitted call, recording nothing: what it came to is
    /// recorded by `conclude`.
    fn execute(
        &self,
        host: &mut dyn Host,
        admitted: AdmittedCall,
    ) -> Result<ExecutedCall, RuntimeError>;

    /// Record what an executed call came to, and return it as its agent reads
    /// it.
    fn conclude(&mut self, executed: ExecutedCall) -> Result<TurnCallResult, RuntimeError>;

    /// Take the pending call `index` further under `host`, which now brings
    /// something for what it waits on.
    fn settle(&mut self, host: &mut dyn Host, index: u32) -> Result<TurnCallResult, RuntimeError>;

    /// Hold what the driver's next call to its model can cost, at most
    /// `most_micro_usd`, against the run's money limit before it's sent.
    /// Nothing is held for an unpriced model.
    fn reserve_model_call(&mut self, most_micro_usd: Option<u64>) -> Result<(), RuntimeError>;

    /// Record a call runx's own driver made to its model in this turn, as
    /// it ended, settling what it held at what it cost, with the reply it
    /// returned, as JSON, when it returned one.
    fn record_model_call(
        &mut self,
        call: runx_contracts::ModelCall,
        reply: Option<&[u8]>,
    ) -> Result<(), RuntimeError>;

    /// The model's recorded attempts and the replies the driver acted on.
    fn model_history(&self) -> Result<ModelHistory<JsonValue>, RuntimeError>;

    /// The money limit the run states, in micro-USD, which its model's
    /// spend is held against. None when it states none.
    fn money_limit(&self) -> Option<u64>;
}

/// Make the call the turn offers as `tool`.
pub(crate) fn call_tool(
    turn: &mut dyn Turn,
    host: &mut dyn Host,
    tool: &str,
    call_id: Option<String>,
    input: JsonObject,
) -> Result<TurnCallResult, RuntimeError> {
    let tool = offered_tool(turn, tool)?;
    turn.call(host, call_id, &tool, input)
}

/// Admit the call the turn offers as `tool`.
pub(crate) fn admit_tool(
    turn: &mut dyn Turn,
    host: &mut dyn Host,
    tool: &str,
    call_id: Option<String>,
    input: JsonObject,
) -> Result<Admission, RuntimeError> {
    let tool = offered_tool(turn, tool)?;
    turn.admit(host, call_id, &tool, input)
}

/// The tool a turn offers as `tool`.
fn offered_tool(turn: &dyn Turn, tool: &str) -> Result<TurnTool, RuntimeError> {
    let tools = turn.tools()?;
    let names = tools
        .iter()
        .map(|offered| offered.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    tools
        .into_iter()
        .find(|offered| offered.name.as_str() == tool)
        .ok_or_else(|| RuntimeError::ContinuationRejected {
            reason: format!(
                "turn {} offers no tool {tool}; it offers: {names}",
                turn.invocation().id.as_str()
            ),
        })
}

/// The controls a host presents beside a turn's own tools; a turn's tools
/// never take these names.
pub(crate) const TURN_STATUS_TOOL: &str = "turn_status";
pub(crate) const TURN_READ_TOOL: &str = "turn_read";
pub(crate) const TURN_COMPLETE_TOOL: &str = "turn_complete";
pub(crate) const TURN_FORWARD_TOOL: &str = "turn_forward";

/// Resolve a completion only against calls this turn can read. A completed
/// result is immutable; failed, pending and withheld calls supply no output.
#[cfg(any(feature = "agent", feature = "mcp"))]
pub(crate) fn completion_output(
    completion: runx_contracts::TurnOutput,
    call_at: impl FnOnce(u32) -> Result<Option<TurnCallView>, String>,
) -> Result<JsonObject, String> {
    match completion {
        runx_contracts::TurnOutput::Value { output } => Ok(output),
        runx_contracts::TurnOutput::Call { from } => {
            let Some(TurnLocator::Call(index)) = TurnLocator::parse(from.as_str()) else {
                return Err("from names a completed call of this turn, as call:<index>".to_owned());
            };
            match call_at(index)?.map(|call| call.outcome) {
                Some(runx_contracts::TurnCallViewOutcome::Completed { output, .. }) => Ok(output),
                _ => Err(format!("{from} has no completed result in this turn")),
            }
        }
    }
}

const OPERATION_CALL_FIELDS: &[&str] = &[
    "connector",
    "input",
    "idempotency_key",
    "amount",
    "act",
    "claim",
    "decision",
];

/// The step an operation call runs as: its target, the connector the turn
/// declares or loaded, and its inputs, the call's arguments as the step's
/// `inputs`. A reuse check builds a recorded call's step the same way.
pub(crate) fn operation_call_step(
    requirement: &str,
    operation: &str,
    input: &JsonObject,
    declared: Option<ConnectorRequirement>,
    loaded: Option<ConnectorBinding>,
) -> Result<(OperationStepTarget, JsonObject), String> {
    if let Some(field) = input
        .keys()
        .find(|field| !OPERATION_CALL_FIELDS.contains(&field.as_str()))
    {
        return Err(format!(
            "an operation call takes connector, input, idempotency_key, amount, act, claim and decision, not {field}"
        ));
    }
    let mut inputs = input.clone();
    // Keep decision evidence in the call record and pass only operation arguments.
    inputs.shift_remove("decision");
    if let Some(arguments) = inputs.shift_remove("input") {
        inputs.insert("inputs".to_owned(), arguments);
    }
    let target = OperationStepTarget {
        requirement: requirement.to_owned(),
        operation: Some(
            OperationName::new(operation.to_owned())
                .ok_or_else(|| format!("{operation} is not an operation name"))?,
        ),
        from: Vec::new(),
        loaded,
        declared,
        claims: None,
    };
    Ok((target, inputs))
}

/// The longest call id a host may pin.
const CALL_ID_BYTES: usize = 200;

/// Where a step's calls run: the step, its attempt, what it may call, and
/// its runtime.
pub(super) struct TurnScope<'a, A> {
    pub(super) runtime: &'a Runtime<A>,
    pub(super) workflow_dir: &'a Path,
    pub(super) workflow_name: &'a str,
    pub(super) step_id: &'a str,
    pub(super) attempt: u32,
    /// What the step may call: its `calls`.
    pub(super) allowance: &'a TurnAllowance,
    /// The requirements of the connectors the allowance's operations name.
    pub(super) connectors: &'a BTreeMap<String, ConnectorRequirement>,
    /// The step's own `effects` and `reach`, which each call it makes runs
    /// under.
    pub(super) effects: Option<runx_contracts::Effects>,
    pub(super) reach: Option<runx_contracts::Reach>,
    /// Whether the step's host says its model runs on this machine, so the
    /// turn may be given a `local_only` result.
    pub(super) reads_local_only: bool,
    /// Whether the step's host hands its agent each call's result as it
    /// settles, so that record answers the host and is durable first.
    pub(super) answers_each_call: bool,
    /// Where what the step was given may be shared: its inputs, and a
    /// turn's context entries. Each call the step makes carries it.
    pub(super) given: ArtifactLabels,
}

impl<A> Clone for TurnScope<'_, A> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<A> Copy for TurnScope<'_, A> {}

impl<A> TurnScope<'_, A>
where
    A: SkillAdapter,
{
    /// Execute an admitted call through `host`, which is the driver's or a
    /// host detached for this call alone.
    pub(super) fn execute_call(
        &self,
        host: &mut dyn Host,
        admitted: AdmittedCall,
    ) -> Result<ExecutedCall, RuntimeError> {
        self.execute(&mut AnsweringHost::new(host, None), admitted)
    }

    /// Execute an admitted call through `host`; what it consumed rides with
    /// what it came to. It reads nothing of its step's record, so it runs
    /// apart from the driver as well as under it.
    pub(super) fn execute(
        &self,
        host: &mut AnsweringHost<'_>,
        admitted: AdmittedCall,
    ) -> Result<ExecutedCall, RuntimeError> {
        let AdmittedCall {
            made,
            call,
            claim,
            claim_id,
            admitted_by,
            held_by_effects,
            stop,
        } = admitted;
        // A call its host cancelled before it started never runs, nor one
        // in a child run its caller's host cancelled. A read runs under its
        // own stop and its callers', so a cancel ends it, and however it
        // ended it settles cancelled. A stop of the run ends a read too, and
        // the read settles nothing: the stop is the host's, never the
        // caller's to catch, and the run goes on from the call as it stood.
        // A skill call's child run runs under the call, and heeds its
        // cancel. An effect runs to its end.
        let reconciliation = made
            .retried
            .then_some(crate::effects::Reconciliation::Retried);
        let ran = if !stop.start() || crate::interrupt::caller_cancelled() {
            Ran::Cancelled
        } else if let Some(working) = stop.working() {
            let ran = crate::interrupt::while_reading(Some(working), || {
                self.run_call_step(
                    &call,
                    &made.target,
                    admitted_by,
                    held_by_effects,
                    host,
                    (reconciliation, claim_id),
                )
            });
            if stop.cancelled() || crate::interrupt::caller_cancelled() {
                Ran::Cancelled
            } else if crate::interrupt::stop_requested() {
                return Err(RuntimeError::Stopped {
                    run_id: self.runtime.options.run.run_id().to_owned(),
                    step_id: format!("call {} of {}", made.index, self.step_id),
                });
            } else {
                ran?
            }
        } else if let Some(caller) = stop.caller() {
            crate::interrupt::while_called(caller, || {
                self.run_call_step(
                    &call,
                    &made.target,
                    admitted_by,
                    held_by_effects,
                    host,
                    (reconciliation, claim_id),
                )
            })?
        } else {
            crate::interrupt::note_effect();
            self.run_call_step(
                &call,
                &made.target,
                admitted_by,
                held_by_effects,
                host,
                (reconciliation, claim_id),
            )?
        };
        Ok(ExecutedCall {
            made,
            claim,
            ran,
            answers: std::mem::take(&mut host.answers),
            stop,
        })
    }

    /// Run a call as its step; a skill call's act becomes its child run's.
    /// What admitted it on the floor, and the artifacts its inputs were given
    /// by, ride in its receipt; where those inputs came from rides in its
    /// provenance. A claimed call taken further after its run stopped is
    /// reconciled as `reconciliation` says.
    fn run_call_step(
        &self,
        call: &CallStep,
        target: &CallTarget,
        admitted_by: Vec<Reference>,
        held_by_effects: bool,
        host: &mut dyn Host,
        (reconciliation, claim): (
            Option<crate::effects::Reconciliation>,
            Option<crate::execution::run_record::ClaimId>,
        ),
    ) -> Result<Ran, RuntimeError> {
        let scope = self;
        let step = &call.step;
        let mut admission_refs = admitted_by;
        admission_refs.extend(call.fed.iter().map(|fed| fed.artifact.clone()));
        let request = StepRunRequest {
            runtime: scope.runtime,
            workflow_dir: scope.workflow_dir,
            workflow_name: scope.workflow_name,
            step,
            attempt: 1,
            inputs: step.inputs.clone(),
            child_act: call.act.clone(),
            provenance: call.fed.iter().filter_map(|fed| fed.edge.clone()).collect(),
            admission_refs,
            held_by_effects,
            host,
            // A turn's call is a tool, operation or skill, never an agent
            // step, so it reads no earlier steps' context entries, and an ask
            // it makes states its own reason. A script's skill call gives its
            // child the context it names.
            context_entries: call.context.clone(),
            ask_reason: None,
            given: call.given,
            reconciliation,
            claim,
            reused: call.reused.clone(),
            script: call.script.as_ref(),
            caller_remakes: call.remakes,
        };
        let result = match target {
            CallTarget::Skill {
                bound: Some(bound), ..
            } => self
                .bound_skill(step, bound)
                .and_then(|skill| run_step_with_loaded_skill_inputs(request, skill)),
            CallTarget::Skill { .. } => load_step_skill(
                scope.workflow_dir,
                step,
                StepSkillLoadOptions::of_run(&scope.runtime.options),
            )
            .and_then(|skill| run_step_with_loaded_skill_inputs(request, skill)),
            _ => run_step_with_inputs(request),
        };
        Ok(match result {
            Ok(run) => Ran::Settled(CallOutcome::Completed(Box::new(run))),
            Err(RuntimeError::ResolutionPending { request, .. }) => Ran::Waiting(request),
            Err(
                RuntimeError::AuthorityDenied { reason, .. }
                | RuntimeError::CostLimitExceeded { reason, .. },
            ) => Ran::Settled(CallOutcome::Refused(reason)),
            Err(RuntimeError::Declined { no, .. }) => Ran::Settled(CallOutcome::no(no)),
            Err(RuntimeError::ReceiptBudgetExceeded { bound, .. }) => Ran::Settled(
                CallOutcome::Refused(crate::error::receipt_budget_reason(bound)),
            ),
            // The act may have reached its provider: its custody holds it, and
            // the call stays claimed until a retry with the same input
            // reconciles it.
            Err(RuntimeError::ProviderEffectUnknown { .. })
            | Err(RuntimeError::ProviderReadbackPending { .. }) => Ran::Unconfirmed,
            // A child run's claimed step that nothing in custody settles
            // still waits on its retry, and so does the call.
            Err(RuntimeError::Unsettled { .. }) => Ran::Unconfirmed,
            Err(error) if error.is_fatal_step_fault() => return Err(error),
            Err(error) => Ran::Settled(CallOutcome::Failed(Box::new(error.failure()))),
        })
    }

    /// The skill a loaded method's call runs: the package its load bound,
    /// read from the project again and refused if it changed since, with the
    /// packages its closure binds for its child run to execute.
    fn bound_skill(
        &self,
        step: &WorkflowStep,
        bound: &BoundClosure,
    ) -> Result<LoadedStepSkill, RuntimeError> {
        let options = &self.runtime.options;
        let target = step.skill().ok_or_else(|| RuntimeError::StepMissingSkill {
            step_id: step.id.clone(),
        })?;
        let method = target.method.as_deref().ok_or_else(|| {
            RuntimeError::step_failed(
                step.id.clone(),
                "a loaded skill's call names its method".to_owned(),
            )
        })?;
        let changed = |reason: String| RuntimeError::AuthorityDenied {
            verb: runx_contracts::AuthorityVerb::Execute,
            step_id: step.id.clone(),
            reason: format!(
                "skill {} is not what the turn loaded: {reason}",
                target.skill
            ),
        };
        let paths = crate::paths::RunxPaths::resolve(&options.env, self.workflow_dir);
        // The load kept what it bound, so the call runs that, however the
        // package changed since (E5); a load from before closures were kept
        // reads it from where it lies, and is refused if it changed.
        let pins = crate::skill_package::kept::Pins {
            caller_tools: options.packages.as_ref(),
            package_digest: Some(bound.package_digest.as_str()),
            closure_digest: Some(bound.closure_digest.as_str()),
            continuation: true,
            bundled: crate::registry::is_bundled_reference(&target.skill).then(|| {
                target
                    .skill
                    .split_once('@')
                    .map_or(target.skill.as_str(), |(name, _)| name)
            }),
        };
        let location = runx_parser::registry_ref(&target.skill)
            .is_none()
            .then(|| paths.installed(&target.skill));
        let kept =
            match crate::skill_package::kept::kept(paths.project(), pins, location.as_deref())
                .map_err(|error| changed(error.to_string()))?
            {
                Some(kept) => kept,
                None => {
                    let directory = super::step_handlers::resolve_loaded(
                        &target.skill,
                        Some(method),
                        &paths,
                        &options.env,
                    )
                    .map_err(changed)?
                    .runnable_path;
                    crate::skill_package::kept::package(&directory, paths.project(), pins)
                        .map_err(|error| changed(error.to_string()))?
                }
            };
        let package = std::sync::Arc::clone(&kept.loaded);
        let binding = kept
            .bind(method, &options.env, &paths, pins)
            .map_err(|error| changed(error.to_string()))?;
        // step_skill verifies the profile and manual before child_env is
        // built. Both checks belong to this independently admitted package.
        let mut env = options.env.clone();
        crate::execution::prepared_skill::PreparedContext::for_loaded_packages(
            &mut env,
            &binding.packages,
        )?;
        let mut skill = step_skill(
            step,
            LoadedStepSkillPackage {
                package,
                registry: None,
            },
            &env,
        )?;
        skill.admitted = Some(binding.packages);
        Ok(skill)
    }
}

/// The calls one step makes, as its run records them: admitted, executed and
/// recorded the same way whichever drives them, an agent's turn or a script.
pub(super) struct CallLedger<'a, A> {
    scope: TurnScope<'a, A>,
    /// Who makes the calls: a turn's agent, or a script.
    maker: Maker,
    /// The act of the turn whose calls they are, as the run records it: an
    /// agent's turn's, or the turn whose script call makes them. A script
    /// step's calls are its package's and belong to no turn.
    turn: Option<PendingRequest>,
    /// The loads the turn had bound when its script call was made, which its
    /// script reaches as the turn does; a turn reads its own from its record.
    loaded: Option<Vec<OfferedLoad>>,
    /// What the run records of the step, read when first needed.
    record: OnceCell<StepRecord>,
    /// The place the step's next call event takes, once known.
    events: Cell<Option<u64>>,
    /// Each input a script is given by reference, as the artifact that
    /// holds it, which the script reads as it reads a call's references.
    given: Vec<Artifact>,
    /// What the person did within each completed call's child run, by the
    /// call's place, read from its record once.
    person: RefCell<BTreeMap<u32, Vec<String>>>,
}

/// Who makes a ledger's calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Maker {
    /// A turn's agent, one call at a time through its host.
    Agent,
    /// A script: a script step's, or a turn's script call's. Its calls are
    /// at its positions, and their results reach it by reference past the
    /// inline bound.
    Script,
}

/// What a run records of one step: its calls, in order, and its script's
/// clock reads, by position.
struct StepRecord {
    calls: Vec<RecordedCall>,
    clock: BTreeMap<u32, i64>,
    local_results: usize,
}

fn local_result(outcome: &CallOutcome, reads_local_only: bool) -> bool {
    match outcome {
        CallOutcome::Completed(run) => reads_local_only && run.labels.is_local_only(),
        CallOutcome::Read(artifact) => artifact.labels.is_local_only(),
        _ => false,
    }
}

/// The open turn of one agent step: the act it answers, and its calls.
pub(super) struct OpenTurn<'a, A> {
    ledger: CallLedger<'a, A>,
    invocation: &'a TurnInvocation,
    /// The spend key of what the driver's call to its model now in flight
    /// holds against the run's money limit.
    model_spend: Option<String>,
    /// The exact request of that call, kept as it was sent, which its
    /// record carries.
    model_request: std::sync::Arc<std::sync::Mutex<Option<runx_contracts::Artifact>>>,
}

/// A call as its host made it: its place in the turn, the id its host
/// pinned on it, what it names and its input.
#[derive(Clone)]
struct Made {
    index: u32,
    call_id: Option<String>,
    target: CallTarget,
    input: JsonObject,
    /// The context a script gave its skill call's child run.
    context: Vec<ScriptContext>,
    /// The standing approval that admitted it on the floor, if one did.
    standing: Option<runx_contracts::StandingApproval>,
    /// Its host cancelled it, which every later record of it keeps.
    cancelled: bool,
    /// What it asked of reuse and what it was answered, which its first
    /// record keeps, once.
    reuse: Option<runx_contracts::RunCallReuse>,
    /// The reuse identity its child is indexed under when it completes, which
    /// each of its records keeps.
    reuse_identity: Option<String>,
    /// A person answered its retry `{"retry": true}`, so it runs again on
    /// their word.
    retried: bool,
    /// What the person did with the requests it waited on itself, as its
    /// record keeps it.
    answered: Vec<String>,
}

impl Made {
    fn of(call: &RecordedCall) -> Self {
        Self {
            index: call.index,
            call_id: call.call_id.clone(),
            target: call.target.clone(),
            input: call.input.clone(),
            context: call.context.clone(),
            standing: call.standing.clone(),
            cancelled: call.cancelled,
            reuse: None,
            reuse_identity: call.reuse_identity.clone(),
            retried: false,
            answered: call.answered.clone(),
        }
    }
}

/// The step a call runs as, with what rides beside its inputs.
struct CallStep {
    step: WorkflowStep,
    /// A skill call's act, which becomes its child run's.
    act: Option<CallAct>,
    /// The inputs the call gave by reference.
    fed: Vec<Fed>,
    /// Where what the call is given may be shared: what its step was given
    /// and has read so far, and its input as it was made, before a reference
    /// is read in place of its packet.
    given: ArtifactLabels,
    /// The context entries a script's skill call gives its child run.
    context: Vec<runx_contracts::ContextEntry>,
    /// The source selected during admission, when this call reuses a result.
    reused: Option<crate::execution::reuse::Source>,
    /// A script call's script, and the turn whose calls it makes.
    script: Option<TurnScript>,
    /// Whether the call is a skill call the turn's agent made itself, which
    /// it makes again as the person asks: its child run's own approval
    /// takes changes while nothing in it has acted (control.md 5c).
    remakes: bool,
}

/// The one rule for which wait of a turn's call takes the person's changes,
/// as its record keeps it: the approval of a tool or an operation the turn's
/// agent made itself, whose no means nothing of it ran (control.md 5b). A
/// script, a skill's child run, an ask or a purchase is answered yes or no.
/// A call claimed `before` may have run, so the approval its retry asks
/// takes none, and a wait recorded as taking none never does.
fn takes_changes(
    maker: Maker,
    target: &CallTarget,
    pending: &PendingRequest,
    before: Option<&CallOutcome>,
) -> bool {
    maker == Maker::Agent
        && matches!(
            target,
            CallTarget::Tool { .. } | CallTarget::Operation { .. }
        )
        && pending
            .value
            .as_object()
            .and_then(|request| runx_contracts::json_string_field(request, "kind"))
            == Some("approval")
        && match before {
            Some(CallOutcome::Claimed(_)) => false,
            Some(CallOutcome::Pending(waiting)) => waiting.changes || waiting.id != pending.id,
            _ => true,
        }
}

/// Whether a no's changes stand at a call recorded `before` as it was: only
/// a turn's agent makes its call again as the person asked, and only at the
/// wait that took them.
fn asked_where_taken(maker: Maker, before: Option<&CallOutcome>) -> bool {
    maker == Maker::Agent
        && matches!(before, Some(CallOutcome::Pending(waiting)) if waiting.changes)
}

/// What a turn's script call runs: its source, the turn whose calls it
/// makes, and the loads the turn had bound before it, which its calls reach
/// as the turn's do.
#[derive(Clone)]
pub(super) struct TurnScript {
    pub(super) source: String,
    pub(super) turn: PendingRequest,
    loads: Vec<OfferedLoad>,
}

#[derive(Clone)]
struct OfferedLoad {
    index: u32,
    local: bool,
    load: TurnLoad,
}

/// An input given by reference to a packet the project holds: the artifact
/// the call's receipt names for it, and, when a call of the turn returned
/// it, where it came from.
struct Fed {
    edge: Option<ProvenanceEntry>,
    artifact: Reference,
}

/// What admitting a call came to.
pub enum Admission {
    /// It settled at admission.
    Settled(Box<TurnCallResult>),
    /// It is claimed, and executes apart from the turn's driver.
    Admitted(Box<AdmittedCall>),
}

/// A call claimed in its run's record, its index reserved, to execute.
pub struct AdmittedCall {
    made: Made,
    call: CallStep,
    claim: CallOutcome,
    /// The claim's id in the run's record, which its act's attempt names.
    claim_id: Option<crate::execution::run_record::ClaimId>,
    /// What admitted it on the floor, for its receipt.
    admitted_by: Vec<Reference>,
    /// The floor holds its write under `effects: ask`.
    held_by_effects: bool,
    /// Its place among the run's executing calls, until it's recorded.
    stop: CallStop,
}

impl AdmittedCall {
    /// The call's place in its turn.
    #[must_use]
    pub fn index(&self) -> u32 {
        self.made.index
    }

    /// Dispatch the call to execute: from here it's in flight, unless its
    /// host cancelled it first.
    pub(super) fn dispatch(&self) -> bool {
        self.stop.start()
    }
}

/// What an admitted call's execution came to, to record.
pub struct ExecutedCall {
    made: Made,
    claim: CallOutcome,
    ran: Ran,
    /// The answers its execution consumed.
    answers: Vec<Answer>,
    stop: CallStop,
}

/// The most a field of a script call's result holds inline, in bytes of
/// its canonical JSON (`runx.stable-json.v1`): a field past it reaches the
/// script as a reference to the artifact that holds it.
pub(super) const SCRIPT_INLINE_BYTES: u64 = 64 * 1024;

/// The module a turn's script call runs, by the name its worker knows it.
pub(super) const SCRIPT_MODULE: &str = "script.mjs";

/// What a turn's script call gives: one ECMAScript module's source, and the
/// inputs its default export is given.
pub(super) struct ScriptSource {
    pub(super) source: String,
    pub(super) inputs: JsonObject,
    from: Option<JsonValue>,
}

impl ScriptSource {
    const FIELDS: &'static [&'static str] = &["source", "inputs", "from"];

    /// The script a call's `input` gives, refused before anything runs
    /// unless it is one module within `source_bytes`, the operator's
    /// max.js_input_mb, that imports nothing, as the worker's rules hold a
    /// package's module.
    pub(super) fn of(input: &JsonObject, source_bytes: usize) -> Result<Self, String> {
        if let Some(field) = input
            .keys()
            .find(|field| !Self::FIELDS.contains(&field.as_str()))
        {
            return Err(format!(
                "a script call takes source, inputs or from, not {field}"
            ));
        }
        let source = input
            .get("source")
            .and_then(JsonValue::as_str)
            .filter(|source| !source.trim().is_empty())
            .ok_or("a script call gives its source: one ECMAScript module, as text")?;
        if source.len() > source_bytes {
            return Err(format!(
                "the script's source is {} bytes, past the {source_bytes} an invocation holds (max.js_input_mb)",
                source.len()
            ));
        }
        let imports = runx_parser::javascript_module_imports(SCRIPT_MODULE, source)
            .map_err(|error| error.to_string())?;
        if let Some(import) = imports.first() {
            return Err(format!(
                "a script is one module and imports nothing, and this one imports {import:?}"
            ));
        }
        let from = input.get("from").cloned();
        let inputs = match input.get("inputs") {
            None => JsonObject::new(),
            Some(JsonValue::Object(inputs)) if from.is_none() => inputs.clone(),
            Some(JsonValue::Object(_)) => {
                return Err("a script takes literal inputs or from, not both".to_owned());
            }
            Some(_) => return Err("a script call's inputs are an object".to_owned()),
        };
        Ok(Self {
            source: source.to_owned(),
            inputs,
            from,
        })
    }
}

/// Bind only values already admitted to this turn. Keep literal script
/// inputs literal, and bind them as a skill's workflow does.
fn bind_script_inputs(
    turn: &PendingRequest,
    step_id: &str,
    value: &JsonValue,
) -> Result<JsonObject, String> {
    let request = turn
        .value
        .clone()
        .deserialize_into::<ResolutionRequest>()
        .map_err(|error| error.to_string())?;
    let ResolutionRequest::Turn { invocation, .. } = request else {
        return Err("a script call needs its turn's invocation".to_owned());
    };
    let (mut template, bindings) =
        runx_parser::workflow::parse_whole(value, &Default::default(), "script.from")
            .map_err(|error| error.to_string())?;
    let given = JsonValue::Object(invocation.envelope.inputs);
    for binding in &bindings {
        let runx_parser::Source::Input { path } = &binding.source else {
            return Err("a turn's script binds only $input or $input.<path>".to_owned());
        };
        if super::super::workflow::value_at(&given, path).is_none() {
            return Err(format!("the turn has no {}", binding.source.reference()));
        }
    }
    super::super::workflow::bind_invoked(
        step_id,
        &mut template,
        bindings,
        &|source| match source {
            runx_parser::Source::Input { path } => {
                Some(super::super::workflow::value_at(&given, path).cloned())
            }
            _ => None,
        },
    )
    .map_err(|error| error.to_string())?;
    Ok(template)
}

/// Whether `value` is past `bound`, when there is one.
pub(super) fn past_inline_bound(
    value: &JsonValue,
    bound: Option<u64>,
) -> Result<bool, RuntimeError> {
    let Some(bound) = bound else {
        return Ok(false);
    };
    // JSON escaping can only increase a string's byte count. Avoid allocating
    // a second copy of a field that is already too large before its quotes.
    if let JsonValue::String(text) = value
        && (text.len() as u64).saturating_add(2) > bound
    {
        return Ok(true);
    }
    let bytes = runx_contracts::to_canonical_bytes(value).map_err(|error| {
        RuntimeError::effect_state("measuring a call's result", error.to_string())
    })?;
    Ok(u64::try_from(bytes.len()).unwrap_or(u64::MAX) > bound)
}

/// The entry a script's skill call gives its child run from `given`: its
/// text, as an observation of untrusted evidence, shared as far as what the
/// call was given may be, from the call that gave it. runx makes it, so a
/// script states no trust and no origin, and its digest is its text's.
fn script_context_entry(
    given: &ScriptContext,
    run_id: &str,
    call: &str,
    created_at: &str,
    sharing: runx_contracts::ContextSharing,
) -> Result<runx_contracts::ContextEntry, String> {
    const ENTRY_TYPE: &str = "runx.script.context";
    let non_empty = |value: &str| {
        NonEmptyString::new(value.to_owned())
            .ok_or_else(|| format!("a script's context entry names an empty {value:?}"))
    };
    let digest = runx_contracts::sha256_prefixed(given.content.as_bytes());
    Ok(runx_contracts::ContextEntry {
        schema: runx_contracts::ContextEntrySchema::V1,
        r#type: non_empty(ENTRY_TYPE)?,
        summary: Some(non_empty(&given.summary)?),
        data: JsonObject::from([(
            "content".to_owned(),
            JsonValue::String(given.content.clone()),
        )]),
        labels: runx_contracts::ContextLabels {
            purpose: runx_contracts::ContextPurpose::Observation,
            trust: runx_contracts::ContextTrust::UntrustedEvidence,
            sharing,
        },
        sources: vec![non_empty(&given.summary)?],
        origin: runx_contracts::ContextOrigin {
            artifact_id: non_empty(&runx_contracts::sha256_prefixed(
                format!("{ENTRY_TYPE}\0{}\0{digest}", given.summary).as_bytes(),
            ))?,
            run_id: Some(non_empty(run_id)?),
            step_id: Some(non_empty(call)?),
            producer: runx_contracts::ContextProducer {
                skill: non_empty("runx-runtime")?,
                method: non_empty("script-context")?,
            },
            created_at: non_empty(created_at)?,
            digest: non_empty(&digest)?,
            size_bytes: u64::try_from(given.content.len()).unwrap_or(u64::MAX),
        },
    })
}

/// A script's wait at position `index`, as its ledger records it.
fn waiting(index: u32, until: i64) -> Made {
    script_call(index, CallTarget::Wait { until })
}

/// A call of runx's own a script made at position `index`, naming `target`.
fn script_call(index: u32, target: CallTarget) -> Made {
    Made {
        index,
        call_id: None,
        target,
        input: JsonObject::new(),
        context: Vec::new(),
        standing: None,
        cancelled: false,
        reuse: None,
        reuse_identity: None,
        retried: false,
        answered: Vec::new(),
    }
}

/// How a call's step went.
enum Ran {
    Settled(CallOutcome),
    /// The step waits on `request`: its own, or one its child run raised.
    Waiting(Box<ResolutionRequest>),
    /// The step's effect may have happened and is not confirmed.
    Unconfirmed,
    /// Its host cancelled it before it started, or while it only read.
    Cancelled,
}

impl<'a, A> OpenTurn<'a, A>
where
    A: SkillAdapter,
{
    /// The turn `request` opens, with the calls the run records for it.
    pub(super) fn open(
        scope: TurnScope<'a, A>,
        request: &'a ResolutionRequest,
    ) -> Result<Self, RuntimeError> {
        let ResolutionRequest::Turn { invocation, .. } = request else {
            return Err(RuntimeError::EngineInvariant {
                context: "opening an agent turn",
                message: "an agent step asked for something other than its act".to_owned(),
            });
        };
        Ok(Self {
            ledger: CallLedger {
                scope,
                maker: Maker::Agent,
                turn: Some(pending_request(request)?),
                loaded: None,
                record: OnceCell::new(),
                events: Cell::new(None),
                given: Vec::new(),
                person: RefCell::default(),
            },
            invocation,
            model_spend: None,
            model_request: std::sync::Arc::default(),
        })
    }

    /// The turn's calls.
    pub(super) fn ledger(&self) -> &CallLedger<'a, A> {
        &self.ledger
    }
}

fn call_at_index(calls: &[RecordedCall], index: u32) -> Option<&RecordedCall> {
    let position = calls.binary_search_by_key(&index, |call| call.index).ok()?;
    calls.get(position)
}

impl<'a, A> CallLedger<'a, A>
where
    A: SkillAdapter,
{
    /// The calls of a step no turn drives: a script step's.
    pub(super) fn of_step(scope: TurnScope<'a, A>) -> Self {
        Self {
            scope,
            maker: Maker::Script,
            turn: None,
            loaded: None,
            record: OnceCell::new(),
            events: Cell::new(None),
            given: Vec::new(),
            person: RefCell::default(),
        }
    }

    /// The calls a turn's script call makes, at the call's address: the
    /// turn's own, admitted as the turn admits its calls, reaching what the
    /// turn reached with the loads it had bound by then.
    pub(super) fn of_turn_script(scope: TurnScope<'a, A>, script: &TurnScript) -> Self {
        Self {
            scope,
            maker: Maker::Script,
            turn: Some(script.turn.clone()),
            loaded: Some(script.loads.clone()),
            record: OnceCell::new(),
            events: Cell::new(None),
            given: Vec::new(),
            person: RefCell::default(),
        }
    }

    /// The step's `inputs` as its script is given them: a field past the
    /// inline bound by reference, and an array field past it item by item,
    /// each item by reference, every one an artifact of the run by its
    /// content, so each pass and each recovery gives the same references.
    /// The rest is inline. The script reads a reference with `ctx.read`.
    pub(super) fn give(
        &mut self,
        inputs: &JsonObject,
    ) -> Result<(JsonObject, Vec<ScriptInputReference>), RuntimeError> {
        let options = &self.scope.runtime.options;
        let artifacts =
            crate::paths::RunxPaths::resolve(&options.env, self.scope.workflow_dir).artifacts();
        let persist = |label: String, value: &JsonValue| {
            crate::services::persist_json_artifact(
                &artifacts,
                options.run.run_id(),
                "inputs",
                &label,
                value,
                ArtifactLabels::CONFIGURED_MODEL,
            )
            .map_err(|message| RuntimeError::effect_state("persisting a script's input", message))
        };
        let mut given = JsonObject::new();
        let mut references = Vec::new();
        for (field, value) in inputs {
            if !past_inline_bound(value, Some(SCRIPT_INLINE_BYTES))? {
                given.insert(field.clone(), value.clone());
                continue;
            }
            let label = format!("{}-{field}", self.scope.step_id);
            match value {
                JsonValue::Array(items) => {
                    given.insert(
                        field.clone(),
                        JsonValue::Array(vec![JsonValue::Null; items.len()]),
                    );
                    for (item, value) in items.iter().enumerate() {
                        references.push(ScriptInputReference {
                            field: field.clone(),
                            item: Some(u32::try_from(item).map_err(|_| {
                                RuntimeError::effect_state(
                                    "giving a script its input",
                                    format!("input {field} holds more items than a script reads"),
                                )
                            })?),
                            artifact: persist(format!("{label}-{item}"), value)?,
                        });
                    }
                }
                _ => {
                    given.insert(field.clone(), JsonValue::Null);
                    references.push(ScriptInputReference {
                        field: field.clone(),
                        item: None,
                        artifact: persist(label, value)?,
                    });
                }
            }
        }
        self.given = references
            .iter()
            .map(|reference| reference.artifact.clone())
            .collect();
        Ok((given, references))
    }

    /// Take call `index` further under `host`, which now brings something for
    /// what it waits on. A settled call returns how it settled.
    pub(super) fn further(
        &mut self,
        host: &mut dyn Host,
        index: u32,
    ) -> Result<TurnCallResult, RuntimeError> {
        let call = self.recorded_call(index)?.clone();
        match call.outcome.clone() {
            CallOutcome::Child(_) => self.enter(host, call),
            // The call asks again what it waits on, unchanged. A person's no
            // to the approval it waited on settles it first, from the request
            // they answered: a call that won't run is never admitted again,
            // so nothing that has changed since can stand in for their no.
            // An ask's no is its answer, which it returns. An answer the
            // approval rule refuses is refused here, before anything is
            // admitted again, and changes reach only a wait that takes them.
            CallOutcome::Pending(waiting) => {
                let mut answering = AnsweringHost::new(host, Some(&waiting));
                let request = resolution_request(&waiting)?;
                // The person's no to a call's own approval, a tool's or an
                // operation's, settles it before anything is admitted again.
                // A script or a skill gets a no at its own gate, where it
                // handles it.
                if matches!(request, ResolutionRequest::Approval { .. })
                    && matches!(
                        call.target,
                        CallTarget::Tool { .. } | CallTarget::Operation { .. }
                    )
                    && let Some(response) = answering.resolve(request)?
                    && let Some(no) = crate::approval::declined(&response).map_err(|error| {
                        RuntimeError::effect_state("reading the person's answer", error.to_string())
                    })?
                {
                    let answers = answering.answers;
                    return self.settled(Made::of(&call), CallOutcome::no(no), &answers);
                }
                self.run(answering, Made::of(&call))
            }
            // A safe read left executing reruns with nobody asked: running
            // it again changes nothing (D33).
            CallOutcome::Executing => self.run(AnsweringHost::new(host, None), Made::of(&call)),
            // A claimed call waits on its retry once nothing its act's
            // evidence holds settles it. With no answer, runx reconciles it
            // from that evidence with nobody asked; a person's `{"retry":
            // true}` runs it again on their word, which its new claim
            // records, and `{"retry": false}` leaves it failed.
            CallOutcome::Claimed(retry) => {
                let mut answering = AnsweringHost::new(host, Some(&retry));
                let answer = answering.resolve(resolution_request(&retry)?)?;
                match answer.map(|response| super::retry_answer(&response.payload)) {
                    None => match self.reconcile(answering, &call)? {
                        Some(reconciled) => Ok(reconciled),
                        None => self.result(&Made::of(&call), &call.outcome, &call.outputs),
                    },
                    Some(Some(true)) => self.run(
                        answering,
                        Made {
                            retried: true,
                            ..Made::of(&call)
                        },
                    ),
                    Some(Some(false)) => {
                        let answers = answering.answers;
                        self.settled(Made::of(&call), CallOutcome::RetryDeclined, &answers)
                    }
                    Some(None) => Err(RuntimeError::ContinuationRejected {
                        reason: format!(
                            "call {index} is answered only with {{\"retry\": true}} or {{\"retry\": false}}"
                        ),
                    }),
                }
            }
            settled => self.result(&Made::of(&call), &settled, &call.outputs),
        }
    }

    /// Reconcile claimed call `call` from what custody holds of its act,
    /// with nobody asked: a refusal its provider proved, which settles it
    /// refused, a cached readback, an acknowledgement read back,
    /// the act already done under its key, or no attempt of it at all, which
    /// never reached its provider and so runs now. Only an operation's act is
    /// in custody, and nothing that may have been sent is sent again. `None`
    /// when nothing settles it: it still waits on its retry, and its record
    /// is as it was.
    fn reconcile(
        &mut self,
        mut host: AnsweringHost<'_>,
        call: &RecordedCall,
    ) -> Result<Option<TurnCallResult>, RuntimeError> {
        let made = Made::of(call);
        let Ok(step) = self.call_step(made.index, &made.target, &made.input, &made.context) else {
            return Ok(None);
        };
        if !matches!(call.target, CallTarget::Operation { .. })
            && !self.buys(&step, &made.target)?
        {
            return Ok(None);
        }
        // It's taken further under the claim it was recorded with.
        let claim = self.scope.runtime.options.run.call_claim(
            self.scope.step_id,
            self.scope.attempt,
            call.version,
            call.links,
        );
        // A refusal its provider proved, which custody recorded before the
        // call did, settles it refused with nobody asked, as a person's retry
        // of it would: its admission says so as it fails the call.
        let refused =
            super::admission::refused_by_custody(self.scope.runtime.options.run.store(), &claim)?;
        // The floor admitted it before its claim: it does again, or the call
        // keeps waiting as it was.
        let admitted = match super::floor::hold(
            self.scope.runtime,
            self.scope.workflow_dir,
            &step.step,
            &step.step.inputs,
            &mut host,
        ) {
            Ok(admitted) => admitted,
            Err(error) if error.is_fatal_step_fault() => return Err(error),
            Err(_) => return Ok(None),
        };
        let admitted_by = admitted.reference()?.into_iter().collect::<Vec<_>>();
        let held_by_effects = admitted == super::floor::Admitted::Held;
        let ran = self.scope.run_call_step(
            &step,
            &made.target,
            admitted_by,
            held_by_effects,
            &mut host,
            (Some(crate::effects::Reconciliation::Evidence), Some(claim)),
        )?;
        match ran {
            Ran::Settled(outcome @ CallOutcome::Completed(_)) => {
                let answers = host.answers;
                self.settled(made, outcome, &answers).map(Some)
            }
            Ran::Settled(outcome @ CallOutcome::Failed(_)) if refused => {
                let answers = host.answers;
                self.settled(made, outcome, &answers).map(Some)
            }
            _ => Ok(None),
        }
    }

    /// Drop call `index`, which its script left open when it ended. One that
    /// never started, a wait, or a read settles `cancelled`. A skill call's
    /// child run is cancelled, so it starts no further step and seals
    /// killed, and the call settles as the child ended: `cancelled` when it
    /// committed no effect. An effect whose end isn't known isn't dropped:
    /// what it still waits on is returned, and the step holds on it.
    pub(super) fn drop_open(
        &mut self,
        host: &mut dyn Host,
        index: u32,
    ) -> Result<Vec<ResolutionRequest>, RuntimeError> {
        let call = self.recorded_call(index)?.clone();
        let ended = match &call.outcome {
            // A script dropped drops what its calls left open, as a script
            // step drops what its script left open; an effect whose end
            // isn't known holds it until that settles.
            CallOutcome::Pending(_) | CallOutcome::Executing
                if call.target == CallTarget::Script =>
            {
                let held = self.drop_script_calls(host, index)?;
                if !held.is_empty() {
                    return Ok(held);
                }
                self.settled(Made::of(&call), CallOutcome::Cancelled, &[])?
            }
            CallOutcome::Pending(_) | CallOutcome::Executing => {
                self.settled(Made::of(&call), CallOutcome::Cancelled, &[])?
            }
            CallOutcome::Child(_) => self.enter_cancelled(host, call)?,
            CallOutcome::Claimed(retry) => return Ok(vec![resolution_request(retry)?]),
            _ => return Ok(Vec::new()),
        };
        Ok(match ended.outcome {
            TurnCallOutcome::Pending { waiting, .. } => waiting,
            _ => Vec::new(),
        })
    }

    /// Drop each call script call `index` left open, as its own ledger holds
    /// them: what an effect whose end isn't known still waits on.
    fn drop_script_calls(
        &mut self,
        host: &mut dyn Host,
        index: u32,
    ) -> Result<Vec<ResolutionRequest>, RuntimeError> {
        let turn = self
            .turn
            .clone()
            .ok_or_else(|| RuntimeError::EngineInvariant {
                context: "dropping a script call",
                message: "a script call is a turn's, and this ledger has no turn".to_owned(),
            })?;
        let script = TurnScript {
            source: String::new(),
            turn,
            loads: self.loads_before(index)?,
        };
        let under = call_step_id(self.scope.step_id, index);
        let mut calls = CallLedger::of_turn_script(
            TurnScope {
                step_id: &under,
                ..self.scope
            },
            &script,
        );
        let left = calls
            .recorded()?
            .iter()
            .filter(|call| {
                matches!(
                    call.outcome,
                    CallOutcome::Pending(_)
                        | CallOutcome::Claimed(_)
                        | CallOutcome::Executing
                        | CallOutcome::Child(_)
                )
            })
            .map(|call| call.index)
            .collect::<Vec<_>>();
        let mut held = Vec::new();
        for call in left {
            held.extend(calls.drop_open(host, call)?);
        }
        Ok(held)
    }

    /// How call `index` stands as the run records it, taken no further.
    pub(super) fn standing(&self, index: u32) -> Result<TurnCallResult, RuntimeError> {
        let call = self.recorded_call(index)?;
        self.result(&Made::of(call), &call.outcome, &call.outputs)
    }

    /// The address of the step whose calls this ledger holds, in its run.
    pub(super) fn step_address(&self) -> String {
        self.scope.runtime.options.run.address(self.scope.step_id)
    }

    /// The address of call `index` of this ledger's step, in its run.
    pub(super) fn address_of(&self, index: u32) -> String {
        self.call_address(index)
    }

    /// Where what a call made with `input` is given may be shared: a call is
    /// made from what its step was given and has read so far, as well as
    /// from its own input, since a step may copy into a call anything it
    /// holds. A result the step was withheld it never read.
    fn given_of(&self, input: &JsonObject) -> Result<ArtifactLabels, RuntimeError> {
        if self.step_record()?.local_results > 0 {
            return Ok(ArtifactLabels::LOCAL_ONLY);
        }
        Ok(ArtifactLabels::derived_from([
            &self.scope.given,
            &self.scope.runtime.local_artifacts.labels_of_fields(input),
        ]))
    }

    /// The step whose calls these are: a turn's, or its script call's.
    pub(super) fn step_id(&self) -> &str {
        self.scope.step_id
    }

    /// The step's calls as the run records them, in order.
    pub(super) fn recorded(&self) -> Result<&[RecordedCall], RuntimeError> {
        Ok(&self.step_record()?.calls)
    }

    fn recorded_call(&self, index: u32) -> Result<&RecordedCall, RuntimeError> {
        self.find_recorded_call(index)?
            .ok_or_else(|| RuntimeError::ContinuationRejected {
                reason: format!("step {} has no call {index}", self.scope.step_id),
            })
    }

    fn find_recorded_call(&self, index: u32) -> Result<Option<&RecordedCall>, RuntimeError> {
        Ok(call_at_index(self.recorded()?, index))
    }

    /// Read a selection without building the ledger used to admit new calls.
    fn inspect_calls<T>(
        &self,
        select: impl FnOnce(&[RecordedCall]) -> T,
    ) -> Result<T, RuntimeError> {
        if let Some(record) = self.record.get() {
            return Ok(select(&record.calls));
        }
        Ok(self.scope.runtime.options.run.inspect_calls(
            self.scope.step_id,
            self.scope.attempt,
            select,
        )?)
    }

    /// What the step's script read of the clock, by position.
    pub(super) fn clock(&self) -> Result<&BTreeMap<u32, i64>, RuntimeError> {
        Ok(&self.step_record()?.clock)
    }

    fn step_record(&self) -> Result<&StepRecord, RuntimeError> {
        if let Some(record) = self.record.get() {
            return Ok(record);
        }
        let run = &self.scope.runtime.options.run;
        let (calls, clock) = match self.maker {
            Maker::Agent => run.step_calls(self.scope.step_id, self.scope.attempt)?,
            Maker::Script => run.script_step_calls(self.scope.step_id, self.scope.attempt)?,
        };
        // What the record holds is the run's tree's already: each completed
        // call's receipts, the one each open call seals later, and the tree
        // each child run an open call waits on recorded so far.
        let options = &self.scope.runtime.options;
        super::receipt_budget::count_recorded_calls(
            &options.receipts,
            &options.run,
            self.scope.step_id,
            self.scope.attempt,
            &calls.iter().collect::<Vec<_>>(),
        )?;
        let local_results = calls
            .iter()
            .filter(|call| local_result(&call.outcome, self.scope.reads_local_only))
            .count();
        Ok(self.record.get_or_init(|| StepRecord {
            calls,
            clock,
            local_results,
        }))
    }

    /// Record the script's wait at position `index` until `until`: a request
    /// the run waits on, runx's own, until a drive at or after `until`
    /// settles it. The request's id is the call's address.
    pub(super) fn wait(
        &mut self,
        index: u32,
        until: i64,
    ) -> Result<ResolutionRequest, RuntimeError> {
        let request = ResolutionRequest::Wait {
            id: self.call_address(index).into(),
            until,
        };
        let pending = CallOutcome::Pending(pending_request(&request)?);
        self.record(&waiting(index, until), pending, &[])?;
        Ok(request)
    }

    /// Settle the script's wait at position `index` at `at`, in
    /// milliseconds since the epoch: what the wait returns.
    pub(super) fn settle_wait(
        &mut self,
        index: u32,
        until: i64,
        at: i64,
    ) -> Result<(), RuntimeError> {
        self.record(&waiting(index, until), CallOutcome::Waited(at), &[])
    }

    /// Record the script's read at position `index` of the reference whose
    /// artifact's digest is `digest`: settled with its content when a call of
    /// the step returned it and it fits the worker's input bound, refused as
    /// too large past the bound, and refused when no call of the step
    /// returned it. Its outcome is the read's settlement.
    pub(super) fn read(&mut self, index: u32, digest: &str) -> Result<(), RuntimeError> {
        let held = self.reference_of(digest)?;
        let bound = crate::settings::Size::JsInput
            .bytes(&self.scope.runtime.options.env)
            .map(|bytes| u64::try_from(bytes).unwrap_or(u64::MAX))
            .map_err(|error| {
                RuntimeError::effect_state("reading max.js_input_mb", error.to_string())
            })?;
        let outcome = match held {
            None => CallOutcome::Refused(format!(
                "{digest} names no artifact a call of step {} returned",
                self.scope.step_id
            )),
            Some(artifact) if artifact.size_bytes > bound => CallOutcome::TooLarge {
                size_bytes: artifact.size_bytes,
                bound,
            },
            Some(artifact) => CallOutcome::Read(Box::new(artifact)),
        };
        let target = CallTarget::Read {
            digest: digest.into(),
        };
        self.record(&script_call(index, target), outcome, &[])
    }

    /// The artifact a reference of the step names, by `digest`: one a call
    /// of the step returned, or one of the step's inputs its script was
    /// given; none for any other digest.
    fn reference_of(&self, digest: &str) -> Result<Option<Artifact>, RuntimeError> {
        Ok(self
            .recorded()?
            .iter()
            .flat_map(|call| call.outputs.iter().map(|part| &part.artifact))
            .chain(&self.given)
            .find(|artifact| artifact.digest.as_str() == digest)
            .cloned())
    }

    /// The artifact a reference of the step names, by `digest`, and that
    /// artifact's content; none for a digest that names no reference of the
    /// step.
    pub(super) fn returned(
        &self,
        digest: &str,
    ) -> Result<Option<(Artifact, JsonValue)>, RuntimeError> {
        let Some(artifact) = self.reference_of(digest)? else {
            return Ok(None);
        };
        let content = self.content(&artifact)?;
        Ok(Some((artifact, content)))
    }

    /// The content of `artifact`, a call's output this run holds.
    pub(super) fn content(&self, artifact: &Artifact) -> Result<JsonValue, RuntimeError> {
        let options = &self.scope.runtime.options;
        let artifacts =
            crate::paths::RunxPaths::resolve(&options.env, self.scope.workflow_dir).artifacts();
        crate::services::read_json_artifact(&artifacts, artifact)
            .map_err(|message| RuntimeError::effect_state("reading a call's output", message))
    }

    /// Record what the step's script read of the clock at position `index`.
    pub(super) fn record_clock(&mut self, index: u32, millis: i64) -> Result<(), RuntimeError> {
        self.step_record()?;
        self.scope.runtime.options.run.record_clock(
            self.scope.step_id,
            self.scope.attempt,
            index,
            millis,
        )?;
        if let Some(record) = self.record.get_mut() {
            record.clock.insert(index, millis);
        }
        Ok(())
    }

    /// The place the step's next call event takes among its call events.
    fn next_order(&self) -> Result<u64, RuntimeError> {
        if let Some(next) = self.events.get() {
            return Ok(next);
        }
        let next = self
            .recorded()?
            .iter()
            .map(|call| call.order + 1)
            .max()
            .unwrap_or(0);
        self.events.set(Some(next));
        Ok(next)
    }

    fn record_mut(&mut self) -> Result<&mut StepRecord, RuntimeError> {
        self.recorded()?;
        self.record
            .get_mut()
            .ok_or_else(|| RuntimeError::EngineInvariant {
                context: "recording a turn call",
                message: "the turn's calls were not read".to_owned(),
            })
    }

    /// The runs of the turn's completed calls, in order.
    pub(super) fn completed(&self) -> Result<Vec<&StepRun>, RuntimeError> {
        Ok(self
            .recorded()?
            .iter()
            .filter_map(|call| match &call.outcome {
                CallOutcome::Completed(run) => Some(run.as_ref()),
                _ => None,
            })
            .collect())
    }

    /// The first call that has not settled.
    pub(super) fn unsettled(&self) -> Result<Option<u32>, RuntimeError> {
        Ok(self
            .recorded()?
            .iter()
            .find_map(|call| match &call.outcome {
                CallOutcome::Pending(_)
                | CallOutcome::Claimed(_)
                | CallOutcome::Executing
                | CallOutcome::Child(_) => Some(call.index),
                CallOutcome::Completed(_)
                | CallOutcome::Refused(_)
                | CallOutcome::Declined(_)
                | CallOutcome::ChangesAsked(_)
                | CallOutcome::Failed(_)
                | CallOutcome::RetryDeclined
                | CallOutcome::Cancelled
                | CallOutcome::Waited(_)
                | CallOutcome::Read(_)
                | CallOutcome::TooLarge { .. } => None,
            }))
    }

    /// Why the turn's allowance refuses `target`, if it does.
    /// Whether the turn offers a script: it's an agent's turn, and it offers
    /// a call a script makes, a tool, an operation or a skill, its
    /// allowance's or one a load bound. A script reaches nothing the turn
    /// doesn't.
    fn offers_script(&self) -> Result<bool, RuntimeError> {
        let allowance = self.scope.allowance;
        Ok(self.maker == Maker::Agent
            && self.turn.is_some()
            && allowance.script != Some(false)
            && (!allowance.tools.is_empty()
                || !allowance.operations.is_empty()
                || allowance.named_skills().next().is_some()
                || self.loads()?.iter().any(|load| !load.tools.is_empty())))
    }

    /// The directory `skill`, a path from the turn's package, is at from the
    /// workspace root: the name a script calls it by. None outside the
    /// workspace.
    pub(super) fn workspace_name(&self, skill: &str) -> Option<String> {
        // A reference names its package, then perhaps a method.
        let written = crate::execution::workflow::turn_skill_target(skill);
        let name = self.package_name(&written.skill)?;
        Some(match written.method {
            Some(method) => format!("{name}#{method}"),
            None => name,
        })
    }

    /// The directory the package `package`, a path from the turn's package,
    /// is at from the workspace root. None outside the workspace.
    fn package_name(&self, package: &str) -> Option<String> {
        let paths = crate::paths::RunxPaths::resolve(
            &self.scope.runtime.options.env,
            self.scope.workflow_dir,
        );
        let workspace = std::fs::canonicalize(paths.workspace()).ok()?;
        let directory = self
            .scope
            .runtime
            .options
            .packages
            .as_ref()
            .and_then(|packages| {
                packages
                    .child(self.scope.workflow_dir, package, false)
                    .map(|edge| edge.directory.clone())
                    .or_else(|| packages.local_child(self.scope.workflow_dir, package))
            })
            .or_else(|| std::fs::canonicalize(self.scope.workflow_dir.join(package)).ok())?;
        let relative = directory.strip_prefix(&workspace).ok()?.to_string_lossy();
        (!relative.is_empty()).then(|| relative.into_owned())
    }

    /// The allowance's reference a turn's script means by `skill`, the
    /// directory from the workspace root of a skill the allowance names by a
    /// path, method and all. The script's call keeps the name it wrote, so
    /// its record is what the script makes again; it runs as the allowance
    /// names it.
    fn listed_as(&self, skill: &str) -> Option<String> {
        if self.maker != Maker::Script || self.turn.is_none() || names_a_place(skill) {
            return None;
        }
        let written = crate::execution::workflow::turn_skill_target(skill);
        self.scope.allowance.named_skills().find_map(|listed| {
            let named = crate::execution::workflow::turn_skill_target(listed.as_str());
            (names_a_place(&named.skill)
                && named.method == written.method
                && self.package_name(&named.skill).as_deref() == Some(written.skill.as_str()))
            .then(|| listed.as_str().to_owned())
        })
    }

    /// The name a turn's script makes `target` by: its real name, and for a
    /// skill the allowance names by a path, its directory from the
    /// workspace root.
    pub(super) fn scripted_name(&self, target: &CallTarget) -> Option<String> {
        match target {
            CallTarget::Skill {
                skill,
                method,
                bound: None,
            } if names_a_place(skill.as_str()) => {
                let name = self.workspace_name(skill.as_str())?;
                Some(match method {
                    Some(method) if !name.contains('#') => format!("{name}#{method}"),
                    _ => name,
                })
            }
            CallTarget::Skill { bound: Some(_), .. } => {
                let name = script_name(target)?;
                if self.scope.allowance.named_skills().any(|listed| {
                    let reference = listed.as_str();
                    reference == name
                        || (names_a_place(reference)
                            && self.workspace_name(reference).as_deref() == Some(name.as_str()))
                }) {
                    // An explicit local reference may collide with a
                    // declared bundle. Only its explicit spelling is local.
                    return Some(format!("./{name}"));
                }
                Some(name)
            }
            target => script_name(target),
        }
    }

    /// Each spelling identifies its first offer for the life of a
    /// script. Further revisions remain callable by their direct names.
    fn script_offers<'t>(
        &self,
        tools: impl Iterator<Item = &'t TurnTool>,
    ) -> Vec<(String, &'t TurnTool)> {
        let mut named = std::collections::BTreeSet::new();
        tools
            .filter_map(|tool| {
                let name = self.scripted_name(&tool.target)?;
                named.insert(name.clone()).then_some((name, tool))
            })
            .collect()
    }

    /// The call a script names by `target`, as the turn offers it: a skill's
    /// method a load bound, which a script names `<skill>#<method>`, is
    /// called as the load bound it.
    pub(super) fn as_offered(&self, target: CallTarget) -> Result<CallTarget, RuntimeError> {
        let CallTarget::Skill {
            skill,
            method: None,
            bound: None,
        } = &target
        else {
            return Ok(target);
        };
        let loads = self.loads()?;
        for (name, tool) in self.script_offers(loads.iter().flat_map(|load| load.tools.iter())) {
            if matches!(tool.target, CallTarget::Skill { bound: Some(_), .. })
                && name == skill.as_str()
            {
                return Ok(tool.target.clone());
            }
        }
        Ok(target)
    }

    fn refusal(&self, index: u32, target: &CallTarget) -> Result<Option<String>, RuntimeError> {
        // A turn's script means the same wherever it's kept, so it names a
        // skill as any package in the workspace would: by its name, or by its
        // directory from the workspace root.
        if let (
            Maker::Script,
            Some(_),
            CallTarget::Skill {
                skill, bound: None, ..
            },
        ) = (self.maker, &self.turn, target)
            && names_a_place(skill.as_str())
        {
            return Ok(Some(match self.workspace_name(skill.as_str()) {
                Some(name) => format!(
                    "a turn's script names a skill as any package would, so it calls {skill} as {name}"
                ),
                None => format!(
                    "a turn's script names a skill as any package would, and {skill} lies outside the workspace, so the turn calls it itself"
                ),
            }));
        }
        let allowance = &self.scope.allowance;
        let allowed =
            match target {
                CallTarget::Tool { tool } => allowance.tools.contains(tool),
                CallTarget::Operation {
                    requirement,
                    operation,
                } => {
                    allowance.operations.iter().any(|item| {
                        &item.requirement == requirement && &item.operation == operation
                    }) || self.loaded_offers(target)?
                }
                CallTarget::Skill {
                    skill,
                    method: None,
                    bound: None,
                } => {
                    allowance.named_skills().any(|listed| listed == skill)
                        || self.listed_as(skill.as_str()).is_some()
                }
                CallTarget::Skill { .. } => self.loaded_offers(target)?,
                CallTarget::Ask => allowance.asks,
                CallTarget::Load => allowance.rules().next().is_some(),
                CallTarget::Script => self.offers_script()?,
                // A script's wait and read are its ledger's own, never
                // admitted.
                CallTarget::Wait { .. } | CallTarget::Read { .. } => false,
            };
        if !allowed {
            return Ok(Some(format!(
                "{} is not in the turn's allowance",
                label(target)
            )));
        }
        if matches!(target, CallTarget::Skill { .. }) {
            return self.child_refusal(index);
        }
        Ok(None)
    }

    /// Why the run's delegation refuses the child run skill call `index`
    /// would start: one level too deep, or one more than the turn may start.
    /// One within the bound is admitted to start it there and then, so calls
    /// admitted at once can't pass it together; it gives that back when it
    /// settles without starting one (`child_settled`).
    fn child_refusal(&self, index: u32) -> Result<Option<String>, RuntimeError> {
        let options = &self.scope.runtime.options;
        let step = call_step_id(self.scope.step_id, index);
        if let Some(reason) = super::child_depth_refusal(options, &step) {
            return Ok(Some(reason));
        }
        let Some(limit) = options
            .run_authority
            .as_ref()
            .and_then(|authority| authority.max_fanout)
        else {
            return Ok(None);
        };
        // The turn's skill calls are its own and its scripts' calls. One
        // whose child the record holds, or which this process holds as
        // admitted to start one, has started.
        let (turn_step, attempt) = self.fanout_turn();
        let started = || -> Result<std::collections::BTreeSet<String>, RuntimeError> {
            let own = options.run.calls(&turn_step, attempt)?;
            let mut calls = Vec::new();
            for call in &own {
                if call.target == CallTarget::Script {
                    calls.extend(
                        options
                            .run
                            .calls(&call_step_id(&turn_step, call.index), attempt)?
                            .into_iter()
                            .map(|made| (call_step_id(&turn_step, call.index), made)),
                    );
                }
            }
            calls.extend(own.into_iter().map(|call| (turn_step.clone(), call)));
            let mut started = std::collections::BTreeSet::new();
            for (step, call) in calls {
                if !matches!(call.target, CallTarget::Skill { .. }) {
                    continue;
                }
                let address = call_step_id(&step, call.index);
                if matches!(call.outcome, CallOutcome::Child(_))
                    || options.run.child_started(&address)?
                {
                    started.insert(address);
                }
            }
            Ok(started)
        };
        let admitted = options.call_stops.admit_child(
            self.fanout_key(),
            &call_step_id(self.scope.step_id, index),
            usize::try_from(limit).unwrap_or(usize::MAX),
            started,
        )?;
        Ok((!admitted)
            .then(|| format!("the run's delegation lets a turn start at most {limit} child runs")))
    }

    /// The turn whose fanout this ledger's skill calls count against: its
    /// step and attempt, a script's being its turn's.
    fn fanout_turn(&self) -> (String, u32) {
        let step = match (self.maker, &self.turn) {
            (Maker::Script, Some(_)) => self
                .scope
                .step_id
                .rsplit_once('/')
                .map_or(self.scope.step_id, |(turn_step, _)| turn_step),
            _ => self.scope.step_id,
        };
        (step.to_owned(), self.scope.attempt)
    }

    /// The turn whose fanout this ledger's skill calls count against, as the
    /// run's registry of executing calls keys it: by its address from the
    /// root, so a turn in a child run is a turn of its own.
    fn fanout_key(&self) -> (String, u32) {
        let (step, attempt) = self.fanout_turn();
        (
            format!("{}/{step}", self.scope.runtime.options.run.run_id()),
            attempt,
        )
    }

    /// Skill call `made` is recorded as `outcome`: what its fanout took is
    /// given back once the record says how it settled, a child it started
    /// counted from there, but while it waits on its approval or its child.
    fn child_settled(&self, made: &Made, outcome: &CallOutcome) -> Result<(), RuntimeError> {
        if matches!(made.target, CallTarget::Skill { .. })
            && !matches!(outcome, CallOutcome::Pending(_) | CallOutcome::Child(_))
        {
            let options = &self.scope.runtime.options;
            let address = call_step_id(self.scope.step_id, made.index);
            options
                .call_stops
                .settle_child(&self.fanout_key(), &address, || {
                    options.run.child_started(&address)
                })?;
        }
        Ok(())
    }

    /// Run the call `made` through `host`, which carries what the call
    /// already consumed: admitted, executed and recorded at once.
    fn run(
        &mut self,
        mut host: AnsweringHost<'_>,
        made: Made,
    ) -> Result<TurnCallResult, RuntimeError> {
        match self.admit_at(&mut host, made)? {
            Admission::Settled(result) => Ok(*result),
            Admission::Admitted(admitted) => {
                let executed = self.execute_admitted(&mut host, *admitted)?;
                self.conclude(executed)
            }
        }
    }

    /// Admit call `index` under the driver, without executing it: it settles
    /// at admission, or is claimed and comes back to execute, under the
    /// driver or apart from it.
    pub(super) fn admit(
        &mut self,
        host: &mut dyn Host,
        index: u32,
        target: CallTarget,
        input: JsonObject,
        context: Vec<ScriptContext>,
        reuse: Option<runx_contracts::RunCallReuse>,
    ) -> Result<Admission, RuntimeError> {
        self.admit_at(
            &mut AnsweringHost::new(host, None),
            Made {
                index,
                call_id: None,
                target,
                input,
                context,
                standing: None,
                cancelled: false,
                reuse,
                reuse_identity: None,
                retried: false,
                answered: Vec::new(),
            },
        )
    }

    fn admit_at(
        &mut self,
        host: &mut AnsweringHost<'_>,
        made: Made,
    ) -> Result<Admission, RuntimeError> {
        #[cfg(feature = "crash-points")]
        let call = self.call_address(made.index);
        #[cfg(feature = "crash-points")]
        crate::crash::at("before_admission", &call);
        let admission = self.admit_made(host, made)?;
        #[cfg(feature = "crash-points")]
        if matches!(admission, Admission::Admitted(_)) {
            crate::crash::at("after_admission", &call);
        }
        Ok(admission)
    }

    /// Record what an executed call came to, under the driver.
    pub(super) fn conclude(
        &mut self,
        executed: ExecutedCall,
    ) -> Result<TurnCallResult, RuntimeError> {
        // For a skill call, its child run has sealed here and the call isn't
        // recorded yet.
        #[cfg(feature = "crash-points")]
        crate::crash::at("after_execution", &self.call_address(executed.made.index));
        self.conclude_executed(executed)
    }

    /// Where the step's calls run, to execute one apart from the driver.
    pub(super) fn scope(&self) -> TurnScope<'a, A> {
        self.scope
    }

    /// The key of the receipt call `index` seals, in its run's receipt tally.
    fn call_key(&self, index: u32) -> String {
        super::receipt_budget::call_key(
            self.scope.runtime.options.run.run_id(),
            self.scope.step_id,
            self.scope.attempt,
            index,
        )
    }

    /// Call `index`'s address in its run: `<step>/<index>`.
    fn call_address(&self, index: u32) -> String {
        self.scope
            .runtime
            .options
            .run
            .address(&call_step_id(self.scope.step_id, index))
    }

    /// Whether `call` of `target` buys a method the registry sells, which
    /// runs no child and is never answered by reuse: it's claimed as an act,
    /// before anything is quoted.
    fn buys(&self, call: &CallStep, target: &CallTarget) -> Result<bool, RuntimeError> {
        let CallTarget::Skill { bound, .. } = target else {
            return Ok(false);
        };
        let skill = match bound {
            Some(bound) => self.scope.bound_skill(&call.step, bound)?,
            None => load_step_skill(
                self.scope.workflow_dir,
                &call.step,
                StepSkillLoadOptions::of_run(&self.scope.runtime.options),
            )?,
        };
        Ok(super::step_handlers::paid_method(&call.step, &skill).is_some())
    }

    /// Whether a claim of `call` of `target` links its act's attempts to it:
    /// an operation kept in custody, or a purchase.
    fn links(&self, call: &CallStep, target: &CallTarget) -> Result<bool, RuntimeError> {
        Ok(super::claim_links(
            &call.step,
            self.scope.workflow_dir,
            &self.scope.runtime.options.env,
        ) || self.buys(call, target)?)
    }

    /// What a skill call that asked to reuse a result, as `asked`, is
    /// answered: its decision, the identity its child is indexed under, and
    /// on a hit the source it settles with.
    fn reuse_candidate(
        &self,
        call: &CallStep,
        target: &CallTarget,
        asked: &runx_contracts::RunCallReuse,
    ) -> Result<crate::execution::reuse::Decided, RuntimeError> {
        use crate::execution::reuse;
        let options = &self.scope.runtime.options;
        let skill = match target {
            CallTarget::Skill {
                bound: Some(bound), ..
            } => self.scope.bound_skill(&call.step, bound)?,
            CallTarget::Skill { .. } => load_step_skill(
                self.scope.workflow_dir,
                &call.step,
                StepSkillLoadOptions::of_run(options),
            )?,
            _ => {
                return Err(RuntimeError::EngineInvariant {
                    context: "looking for a reuse source",
                    message: "only a skill call asks to reuse a result".to_owned(),
                });
            }
        };
        let store = options.run.store();
        let workflow = &skill.method.workflow;
        // The child as this run would start it now. One that can't be worked
        // out can be shown neither allowed nor current.
        let today = self.child_today(call, &skill);
        let now = options.clock.now();
        // A result is reused only for a child given the same context: what
        // the call passes and what the child inherits, as it would start now.
        let given = today
            .as_ref()
            .map_or((call.context.as_slice(), &[][..]), |today| {
                (today.current_context.as_slice(), today.historical_context)
            });
        reuse::decide(
            store,
            reuse::identity(
                &skill,
                &call.step.inputs,
                call.act.as_ref(),
                given,
                &options.env,
            ),
            workflow,
            |source| {
                today
                    .as_ref()
                    .is_ok_and(|today| reuse::allowed(store, &source.run_id, workflow, today))
            },
            |source| {
                let asked = reuse::Asked {
                    max_age_seconds: asked.max_age_seconds,
                    model: asked.model.as_deref(),
                    now: &now,
                };
                match &today {
                    Ok(today) => reuse::current(store, &source.run_id, workflow, today, &asked),
                    Err(_) => Some(runx_contracts::RecomputeReason::Changed),
                }
            },
        )
        .map_err(|error| RuntimeError::effect_state("reading the reuse index", error.to_string()))
    }

    /// The child `skill` that `call` would start now, as a child run is
    /// started: its run's authority narrowed by the call's step and then its
    /// method, its environment, the chain it runs under, and the provenance
    /// its steps inherit from what the call gave by reference.
    fn child_today<'s>(
        &'s self,
        call: &'s CallStep,
        skill: &'s LoadedStepSkill,
    ) -> Result<crate::execution::reuse::Today<'s>, RuntimeError> {
        let options = &self.scope.runtime.options;
        let given = call
            .fed
            .iter()
            .filter_map(|fed| fed.edge.clone())
            .collect::<Vec<_>>();
        let (chain, inherits_context) = super::step_handlers::child_chain_at(
            options,
            self.scope.workflow_dir,
            &call.step,
            skill,
        )?;
        // What the child is given, as the child run itself starts with it.
        let current_context =
            super::step_handlers::child_context(options, inherits_context, &call.context);
        let historical_context = if inherits_context {
            options.historical_context.as_slice()
        } else {
            &[]
        };
        Ok(crate::execution::reuse::Today {
            input_paths: options.input_paths.for_child(&call.step.inputs),
            options,
            local_artifacts: &self.scope.runtime.local_artifacts,
            skill,
            act: call.act.as_ref(),
            current_context,
            historical_context,
            run_id: options.run.child_id(&call.step.id),
            authority: crate::RunAuthority::of_child(
                options.run_authority.clone(),
                &call.step,
                &skill.method.workflow,
            ),
            env: super::step_handlers::child_env(options, skill)?,
            chain,
            inherited: crate::execution::workflow::inherited_step_provenance(
                &skill.method.workflow,
                &given,
            ),
            reads_local_only: self.scope.reads_local_only,
        })
    }

    /// Admit the call `made`. A call outside the allowance, or malformed, is
    /// refused before it runs, and the floor decides before the claim: a
    /// call waiting on the person is pending on its gate, never "may have
    /// run", and one they declined is refused. A call that performs an effect
    /// is claimed, and a skill call links the child run it starts: either
    /// enters the run's record, with what authorized it, under the version
    /// this driver last read, so a second driver of the turn is refused
    /// before anything runs. A call that reaches nothing runs at once.
    fn admit_made(
        &mut self,
        host: &mut AnsweringHost<'_>,
        made: Made,
    ) -> Result<Admission, RuntimeError> {
        self.admits(made.index)?;
        let settled = |turn: &mut Self, made: Made, outcome: CallOutcome, answers: &[Answer]| {
            turn.settled(made, outcome, answers)
                .map(|result| Admission::Settled(Box::new(result)))
        };
        let call = match self.refusal(made.index, &made.target)?.map_or_else(
            || self.call_step(made.index, &made.target, &made.input, &made.context),
            Err,
        ) {
            Ok(call) => call,
            Err(reason) => {
                let answers = host.answers.clone();
                return settled(self, made, CallOutcome::Refused(reason), &answers);
            }
        };
        // The call's receipt is counted against the run's tree as it's
        // admitted, as its max_calls is: past the bound it is refused before
        // it runs. One the record holds open was counted as it was read.
        self.step_record()?;
        let options = &self.scope.runtime.options;
        match options.take_receipt(self.call_key(made.index), self.scope.step_id) {
            Ok(()) => {}
            Err(RuntimeError::ReceiptBudgetExceeded { bound, .. }) => {
                let answers = host.answers.clone();
                let refused = CallOutcome::Refused(crate::error::receipt_budget_reason(bound));
                return settled(self, made, refused, &answers);
            }
            Err(error) => return Err(error),
        }
        let admitted = match super::floor::hold(
            self.scope.runtime,
            self.scope.workflow_dir,
            &call.step,
            &call.step.inputs,
            host,
        ) {
            Ok(admitted) => admitted,
            Err(RuntimeError::ResolutionPending { request, .. }) => {
                let pending = CallOutcome::Pending(pending_request(&request)?);
                let answers = host.answers.clone();
                return settled(self, made, pending, &answers);
            }
            Err(RuntimeError::AuthorityDenied { reason, .. }) => {
                let answers = host.answers.clone();
                return settled(self, made, CallOutcome::Refused(reason), &answers);
            }
            Err(RuntimeError::Declined { no, .. }) => {
                let answers = host.answers.clone();
                return settled(self, made, CallOutcome::no(no), &answers);
            }
            Err(error) if error.is_fatal_step_fault() => return Err(error),
            // A call whose effect cannot even be described could not run.
            Err(error) => {
                let answers = host.answers.clone();
                return settled(
                    self,
                    made,
                    CallOutcome::Failed(Box::new(error.failure())),
                    &answers,
                );
            }
        };
        let mut made = Made {
            standing: admitted.standing().cloned(),
            ..made
        };
        // A skill call that reaches a method the registry sells buys it: it's
        // claimed as an act, never run as a child or answered by reuse.
        let buys = self.buys(&call, &made.target)?;
        // A skill call that asks to reuse a result looks for its source now,
        // so its claim records what it was answered (reuse, D32).
        let (made, reused) = match made.reuse.take() {
            Some(asked) if !buys && matches!(made.target, CallTarget::Skill { .. }) => {
                let decided = self.reuse_candidate(&call, &made.target, &asked)?;
                let made = Made {
                    reuse: Some(runx_contracts::RunCallReuse {
                        decision: decided.decision,
                        ..asked
                    }),
                    reuse_identity: decided.identity,
                    ..made
                };
                (made, decided.source)
            }
            asked => (
                Made {
                    reuse: asked,
                    ..made
                },
                None,
            ),
        };
        let call = CallStep { reused, ..call };
        let admitted_by = admitted.reference()?.into_iter().collect::<Vec<_>>();
        let held_by_effects = admitted == super::floor::Admitted::Held;
        let claim = match &made.target {
            // A script stands executing while it runs: every call it makes is
            // recorded under it, so a crash runs it again with nobody asked.
            CallTarget::Script => CallOutcome::Executing,
            _ if super::reaches_world(&call.step.kind) || buys => {
                self.claim(made.index, &call.step)?
            }
            CallTarget::Skill { .. } if call.reused.is_none() => {
                CallOutcome::Child(self.scope.runtime.options.run.child_id(&call.step.id))
            }
            CallTarget::Wait { .. } | CallTarget::Read { .. } => {
                return Err(RuntimeError::EngineInvariant {
                    context: "admitting a call",
                    message:
                        "a wait or a read is its script's ledger's to record, never a call to run"
                            .to_owned(),
                });
            }
            // A call that reaches nothing holds no claim: it runs now, under
            // the driver. A skill call that reused a result reaches nothing:
            // it settles with its source's result and starts no child.
            CallTarget::Tool { .. }
            | CallTarget::Operation { .. }
            | CallTarget::Ask
            | CallTarget::Load
            | CallTarget::Skill { .. } => {
                let ran = self.scope.run_call_step(
                    &call,
                    &made.target,
                    admitted_by,
                    held_by_effects,
                    host,
                    (None, None),
                )?;
                return match ran {
                    Ran::Settled(outcome) => {
                        let answers = host.answers.clone();
                        settled(self, made, outcome, &answers)
                    }
                    Ran::Waiting(request) => {
                        let pending = CallOutcome::Pending(pending_request(&request)?);
                        let answers = host.answers.clone();
                        settled(self, made, pending, &answers)
                    }
                    Ran::Unconfirmed | Ran::Cancelled => Err(RuntimeError::EngineInvariant {
                        context: "running a turn call",
                        message: "a call that ran at once, unclaimed, has no effect to leave unconfirmed and was never its host's to cancel".to_owned(),
                    }),
                };
            }
        };
        let authorized = std::mem::take(&mut host.answers);
        self.record(&made, claim.clone(), &authorized)?;
        // The claim's id, which the call's act is linked to: its stream and
        // the version it was committed at.
        let claim_id = self
            .recorded()?
            .iter()
            .find(|recorded| recorded.index == made.index)
            .map(|recorded| {
                self.scope.runtime.options.run.call_claim(
                    self.scope.step_id,
                    self.scope.attempt,
                    recorded.version,
                    recorded.links,
                )
            });
        // From here until it's recorded, its host can cancel it.
        let stop = self.stop(made.index, &call.step);
        Ok(Admission::Admitted(Box::new(AdmittedCall {
            made,
            call,
            claim,
            claim_id,
            admitted_by,
            held_by_effects,
            stop,
        })))
    }

    /// Execute an admitted call through `host`, under the driver.
    fn execute_admitted(
        &self,
        host: &mut AnsweringHost<'_>,
        admitted: AdmittedCall,
    ) -> Result<ExecutedCall, RuntimeError> {
        self.scope.execute(host, admitted)
    }

    /// Record what an executed call came to. A claimed call whose effect is
    /// unconfirmed, or whose driver stopped, waits on its retry; a skill call
    /// waits on its child, which holds what it waits on.
    fn conclude_executed(
        &mut self,
        executed: ExecutedCall,
    ) -> Result<TurnCallResult, RuntimeError> {
        let ExecutedCall {
            made,
            claim,
            ran,
            answers,
            stop,
        } = executed;
        // Released under the driver, so a cancel is recorded with the call
        // or names no executing call. A call in a child run its caller's
        // host cancelled is cancelled too.
        let changed_nothing = stop.changed_nothing();
        let runs_a_child = stop.caller().is_some();
        let cancelled = stop.release() || crate::interrupt::caller_cancelled();
        let ran = if cancelled && self.changed_nothing(made.index, changed_nothing, runs_a_child)? {
            Ran::Cancelled
        } else {
            ran
        };
        self.concluded(made, claim, ran, &answers, cancelled)
    }

    /// Record what call `made`, claimed as `claim`, came to. A cancel its
    /// host made while it ran is recorded with it, even where it still waits.
    fn concluded(
        &mut self,
        made: Made,
        claim: CallOutcome,
        ran: Ran,
        answers: &[Answer],
        cancelled: bool,
    ) -> Result<TurnCallResult, RuntimeError> {
        let newly = cancelled && !made.cancelled;
        // Its claim recorded what it asked of reuse.
        let made = Made {
            cancelled: made.cancelled || cancelled,
            reuse: None,
            ..made
        };
        match (ran, claim) {
            (Ran::Cancelled, _) => self.settled(made, CallOutcome::Cancelled, answers),
            (Ran::Settled(outcome), _) => self.settled(made, outcome, answers),
            (Ran::Waiting(_) | Ran::Unconfirmed, claim @ CallOutcome::Child(_)) => {
                self.still(made, claim, newly)
            }
            (Ran::Waiting(request), _) => {
                let pending = CallOutcome::Pending(pending_request(&request)?);
                self.settled(made, pending, answers)
            }
            // A safe read whose answer never came failed: nothing it did is
            // in effect.
            (Ran::Unconfirmed, CallOutcome::Executing) => self.settled(
                made,
                CallOutcome::Failed(Box::new(crate::Failure::new(
                    "runx",
                    "the read's answer never arrived",
                ))),
                answers,
            ),
            (Ran::Unconfirmed, claim) => self.still(made, claim, newly),
        }
    }

    /// A call that still stands as `claim`: recorded again only to keep a
    /// cancel its host just made.
    fn still(
        &mut self,
        made: Made,
        claim: CallOutcome,
        newly: bool,
    ) -> Result<TurnCallResult, RuntimeError> {
        if newly {
            return self.settled(made, claim, &[]);
        }
        self.result(&made, &claim, &[])
    }

    /// Whether call `index`, its host having cancelled it, changed nothing,
    /// so it settles `cancelled`: nothing it did in this drive began an
    /// effect (`this_drive`), and, for a call that runs a child run or a
    /// script, nothing under it claimed one in an earlier drive. One that
    /// did settles as it ends, keeping its receipt and its record.
    fn changed_nothing(
        &self,
        index: u32,
        this_drive: bool,
        runs_a_child: bool,
    ) -> Result<bool, RuntimeError> {
        if !this_drive {
            return Ok(false);
        }
        if !runs_a_child {
            return Ok(true);
        }
        Ok(!self
            .scope
            .runtime
            .options
            .run
            .claimed_under(&call_step_id(self.scope.step_id, index))?)
    }

    /// Register call `index`, which runs as `step`, among the run's
    /// executing calls, so its host can cancel it until it's recorded.
    fn stop(&self, index: u32, step: &WorkflowStep) -> CallStop {
        let options = &self.scope.runtime.options;
        // A script's calls run under it as a child run's steps run under its
        // skill call: a cancel reaches each, and it changed nothing unless
        // one of them did.
        let work = if matches!(step.kind, StepKind::Script(_)) {
            CallWork::RunsAChild
        } else if super::only_reads(step, self.scope.workflow_dir, &options.env) {
            CallWork::Reads
        } else if matches!(step.kind, StepKind::Skill(_)) {
            CallWork::RunsAChild
        } else {
            CallWork::Changes
        };
        options.call_stops.register(self.call_address(index), work)
    }

    /// Take a skill call further: run its child again, from the child's own
    /// record. The parent records the call again only once the child settles.
    /// A pass that only records what a call did enters its child even after
    /// a stop, since the call it records may be the child's.
    fn enter(
        &mut self,
        host: &mut dyn Host,
        call: RecordedCall,
    ) -> Result<TurnCallResult, RuntimeError> {
        self.enter_under(host, call, false)
    }

    /// Enter a skill call's child run cancelled, as its host's cancel would
    /// reach it: it starts no further step and seals killed.
    fn enter_cancelled(
        &mut self,
        host: &mut dyn Host,
        call: RecordedCall,
    ) -> Result<TurnCallResult, RuntimeError> {
        self.enter_under(host, call, true)
    }

    fn enter_under(
        &mut self,
        host: &mut dyn Host,
        call: RecordedCall,
        cancel: bool,
    ) -> Result<TurnCallResult, RuntimeError> {
        let made = Made::of(&call);
        if !host.records() {
            self.admits(made.index)?;
        }
        let executes = host.executes();
        let step = self
            .call_step(made.index, &made.target, &made.input, &made.context)
            .map_err(|reason| RuntimeError::EngineInvariant {
                context: "entering a skill call",
                message: reason,
            })?;
        let mut answering = AnsweringHost::new(host, None);
        // Its child runs further under the driver, and under the call, so
        // its host can cancel it meanwhile.
        let stop = self.stop(made.index, &step.step);
        if cancel {
            self.scope
                .runtime
                .options
                .call_stops
                .cancel(&self.call_address(made.index));
        }
        stop.start();
        let mut run = || {
            self.scope.run_call_step(
                &step,
                &made.target,
                Vec::new(),
                false,
                &mut answering,
                (None, None),
            )
        };
        let ran = match stop.caller() {
            Some(caller) => crate::interrupt::while_called(caller, run)?,
            None => run()?,
        };
        let changed_nothing = stop.changed_nothing();
        let runs_a_child = stop.caller().is_some();
        let cancelled = stop.release() || crate::interrupt::caller_cancelled();
        let ran = if cancelled && self.changed_nothing(made.index, changed_nothing, runs_a_child)? {
            Ran::Cancelled
        } else {
            ran
        };
        // A pass that executes apart from the driver goes on in the child and
        // records nothing here: the call stands as its record has it until
        // the driver concludes it.
        if executes {
            return self.result(&made, &call.outcome, &call.outputs);
        }
        let answers = answering.answers;
        self.concluded(made, call.outcome, ran, &answers, cancelled)
    }

    /// A driver asked to stop admits no further call; the turn stays where
    /// it is.
    fn admits(&self, index: u32) -> Result<(), RuntimeError> {
        if crate::interrupt::stop_requested() {
            return Err(RuntimeError::Stopped {
                run_id: self.scope.runtime.options.run.run_id().to_owned(),
                step_id: format!("call {index} of {}", self.scope.step_id),
            });
        }
        Ok(())
    }

    /// How call `index`, which runs as `step` and reaches the world, stands
    /// once claimed: executing, for a safe read, which a crash reruns with
    /// nobody asked (D33); otherwise claimed, waiting until it settles on the
    /// person's acknowledgement to run it again with the same input, when it
    /// can be sent again.
    fn claim(&self, index: u32, step: &WorkflowStep) -> Result<CallOutcome, RuntimeError> {
        let (workflow_dir, env) = (self.scope.workflow_dir, &self.scope.runtime.options.env);
        if super::safe_read(step, workflow_dir, env) {
            return Ok(CallOutcome::Executing);
        }
        pending_request(&super::unsettled_retry(
            self.retry_id(index),
            &format!("call {index}"),
            super::resend_of(step, workflow_dir, env),
        ))
        .map(CallOutcome::Claimed)
    }

    /// The address of call `index`'s retry: `<step>/<index>/retry` in this
    /// run.
    fn retry_id(&self, index: u32) -> String {
        self.scope.runtime.options.run.address(&format!(
            "{}/retry",
            call_step_id(self.scope.step_id, index)
        ))
    }

    /// Record how a call ended, and return it as its agent reads it.
    fn settled(
        &mut self,
        made: Made,
        outcome: CallOutcome,
        answers: &[Answer],
    ) -> Result<TurnCallResult, RuntimeError> {
        self.record(&made, outcome, answers)?;
        let call = self.recorded_call(made.index)?;
        self.child_settled(&made, &call.outcome)?;
        self.result(&made, &call.outcome, &call.outputs)
    }

    /// Record a call's latest word on its index. Persist any output artifacts
    /// before the record that names them.
    fn record(
        &mut self,
        made: &Made,
        mut outcome: CallOutcome,
        answers: &[Answer],
    ) -> Result<(), RuntimeError> {
        // How the call stood before this, as its record keeps it, decides
        // whether the person's changes reach it.
        let (asked, takes) = {
            let before = self
                .find_recorded_call(made.index)?
                .map(|call| &call.outcome);
            let takes = match &outcome {
                CallOutcome::Pending(pending) => {
                    takes_changes(self.maker, &made.target, pending, before)
                }
                _ => false,
            };
            (asked_where_taken(self.maker, before), takes)
        };
        // The one place a call's no is read for changes: whatever else made
        // it, and an answer that reached it some other way, reads them as the
        // no they are.
        if let CallOutcome::ChangesAsked(changes) = &outcome {
            outcome = CallOutcome::no(
                crate::approval::No {
                    said: Some(changes.clone()),
                    changes: true,
                }
                .at(asked),
            );
        }
        if let CallOutcome::Pending(pending) = &mut outcome {
            pending.changes = takes;
        }
        // A script's call holds a field of its result inline only up to the
        // bound, which its record keeps, so replay gives the same references.
        let inline_bound = (self.maker == Maker::Script
            && matches!(outcome, CallOutcome::Completed(_)))
        .then_some(SCRIPT_INLINE_BYTES);
        // A completed call's receipt is its tree's, and an open call keeps
        // its count until it seals; any other end seals none and gives the
        // count back.
        if !matches!(
            outcome,
            CallOutcome::Pending(_)
                | CallOutcome::Child(_)
                | CallOutcome::Claimed(_)
                | CallOutcome::Executing
                | CallOutcome::Completed(_)
        ) {
            self.scope
                .runtime
                .options
                .receipts
                .give_back(&self.call_key(made.index), 1);
        }
        let outputs = match &outcome {
            CallOutcome::Completed(run) => self.output_artifacts(made, run, inline_bound)?,
            _ => Vec::new(),
        };
        // A call records where what it was given may be shared, whatever it
        // came to, so a read of it later is labelled by all its maker saw.
        let given = self.given_of(&made.input)?;
        // A claim records what its work may leave behind, and whether its
        // act's attempts are linked to it, by the same rules a step's claim
        // does.
        let (effect, links) = match &outcome {
            CallOutcome::Claimed(_) => {
                let call = self
                    .call_step(made.index, &made.target, &made.input, &made.context)
                    .map_err(|reason| RuntimeError::EngineInvariant {
                        context: "recording a claim",
                        message: reason,
                    })?;
                let (dir, env) = (self.scope.workflow_dir, &self.scope.runtime.options.env);
                (
                    super::leaves(&call.step, dir, env),
                    self.links(&call, &made.target)?,
                )
            }
            _ => (crate::execution::run_record::Leaves::Nothing, false),
        };
        // A call that asked to reuse a result and ran its child to completion
        // makes that child its identity's newest source, known by the receipt
        // its run sealed. A child that failed settles its call too, and is no
        // source, as is a call that started no child.
        if let (CallOutcome::Completed(run), Some(identity)) = (&outcome, &made.reuse_identity)
            && run.outcome.succeeded()
        {
            let options = &self.scope.runtime.options;
            let child = options
                .run
                .child(&call_step_id(self.scope.step_id, made.index))?;
            if let Some(sealed) = child.load()?.and_then(|record| record.sealed) {
                crate::execution::reuse::index(
                    options.run.store(),
                    identity,
                    crate::execution::reuse::Source {
                        run_id: child.run_id().to_owned(),
                        receipt_id: sealed.receipt.id.as_str().to_owned(),
                        sealed_at: options.clock.now(),
                    },
                )
                .map_err(|error| {
                    RuntimeError::effect_state("indexing a reuse source", error.to_string())
                })?;
            }
        }
        let version = self.scope.runtime.options.run.record_call(&CallRecord {
            step_id: self.scope.step_id,
            attempt: self.scope.attempt,
            turn: self.turn.as_ref(),
            index: made.index,
            call_id: made.call_id.as_deref(),
            target: &made.target,
            input: &made.input,
            context: &made.context,
            outcome: &outcome,
            outputs: &outputs,
            standing: made.standing.as_ref(),
            answers,
            cancelled: made.cancelled,
            inline_bound,
            reuse: made.reuse.as_ref(),
            reuse_identity: made.reuse_identity.as_deref(),
            durability: self.durability_of(made, &outcome),
            effect,
            links,
            given,
        })?;
        if inline_bound.is_some()
            && !outputs.is_empty()
            && let CallOutcome::Completed(run) = &mut outcome
        {
            run.contract = crate::execution::run_record::held_by_reference(
                &run.contract,
                &run.artifact_outputs,
                &outputs,
            );
        }
        let (step_id, attempt) = (self.scope.step_id.to_owned(), self.scope.attempt);
        // Each event takes the next place among the step's call events.
        let order = self.next_order()?;
        self.events.set(Some(order + 1));
        let reads_local_only = self.scope.reads_local_only;
        let record = self.record_mut()?;
        let call = RecordedCall {
            step_id,
            attempt,
            index: made.index,
            call_id: made.call_id.clone(),
            target: made.target.clone(),
            input: made.input.clone(),
            context: made.context.clone(),
            standing: made.standing.clone(),
            outcome,
            outputs,
            order,
            cancelled: made.cancelled,
            inline_bound,
            reuse: made.reuse.clone(),
            reuse_identity: made.reuse_identity.clone(),
            version,
            links,
            answered: crate::execution::run_record::person_said(answers),
        };
        record.local_results += usize::from(local_result(&call.outcome, reads_local_only));
        if let Some(previous) = crate::execution::run_record::settle_call(&mut record.calls, call) {
            record.local_results -= usize::from(local_result(&previous.outcome, reads_local_only));
        }
        Ok(())
    }

    /// Export a turn's packet outputs and fields a script takes by reference.
    /// A script's inline fields are already persisted in its call record.
    /// The exported artifacts are durable before the record names them and
    /// carry the call step's labels.
    fn output_artifacts(
        &self,
        made: &Made,
        run: &StepRun,
        inline_bound: Option<u64>,
    ) -> Result<Vec<RunCallOutput>, RuntimeError> {
        let options = &self.scope.runtime.options;
        // Beside the run's record, which names them and reads them back.
        let artifacts = options
            .run
            .store()
            .project_dir()
            .join(crate::paths::ARTIFACTS_DIR);
        let label = call_step_id(self.scope.step_id, made.index);
        let persist = |label: &str, value: &JsonValue| {
            crate::services::persist_json_artifact(
                &artifacts,
                options.run.run_id(),
                "calls",
                label,
                value,
                run.labels,
            )
            .map_err(|message| RuntimeError::effect_state("persisting a call's output", message))
        };
        let mut outputs = Vec::new();
        for (name, value) in &run.contract {
            let packet = run.artifact_outputs.contains(name);
            let held = run.output(name).unwrap_or(value);
            if !(packet && inline_bound.is_none()) && !past_inline_bound(held, inline_bound)? {
                continue;
            }
            let output = NonEmptyString::new(name.clone()).ok_or_else(|| {
                RuntimeError::effect_state(
                    "persisting a call's output",
                    "an output field held by an artifact has a name",
                )
            })?;
            outputs.push(RunCallOutput {
                output,
                artifact: persist(&format!("{label}-{name}"), held)?,
            });
        }
        Ok(outputs)
    }

    /// How durable a call's record is: durable where it claims what reaches
    /// the world ([`super::claim_durability`]) or answers a host, as a result
    /// a session hands its agent or a turn of the run its host drives that
    /// stands waiting does; ordered otherwise, made durable by the next
    /// durable record.
    fn durability_of(&self, made: &Made, outcome: &CallOutcome) -> Durability {
        let options = &self.scope.runtime.options;
        match outcome {
            CallOutcome::Claimed(_) => self
                .call_step(made.index, &made.target, &made.input, &made.context)
                .ok()
                .and_then(|call| self.links(&call, &made.target).ok())
                .map_or(Durability::Durable, super::claim_durability),
            CallOutcome::Executing | CallOutcome::Child(_) => Durability::Ordered,
            _ if self.maker == Maker::Agent && self.scope.answers_each_call => Durability::Durable,
            CallOutcome::Pending(_) if self.turn.is_some() && options.run.depth() == 0 => {
                Durability::Durable
            }
            _ => Durability::Ordered,
        }
    }

    /// Whether a call's result is withheld from the step that made it: it
    /// completed reading what's labelled `local_only`, and the step's host
    /// can't say its model runs on this machine. A `local_only` result
    /// reaches a step, a turn or a script, only where a `local_only` context
    /// entry can.
    pub(super) fn withholds(&self, outcome: &CallOutcome) -> bool {
        matches!(outcome, CallOutcome::Completed(run) if run.outcome.succeeded() && run.labels.is_local_only())
            && !self.scope.reads_local_only
    }

    /// How a call stands, as its agent reads it. A skill call waits on what
    /// its child run waits on. A result it [withholds](Self::withholds) is
    /// refused, and the turn never sees what it read.
    fn result(
        &self,
        made: &Made,
        outcome: &CallOutcome,
        outputs: &[RunCallOutput],
    ) -> Result<TurnCallResult, RuntimeError> {
        let outcome = match outcome {
            _ if self.withholds(outcome) => TurnCallOutcome::Refused {
                reason: reason(format!(
                    "call {} reads what's labelled local_only, and this turn's host can't say its model runs on this machine",
                    made.index
                )),
            },
            // An agent that calls is a caller: it is given each packet's
            // data, never the envelope the record keeps it in.
            CallOutcome::Completed(run) if run.outcome.succeeded() => TurnCallOutcome::Completed {
                output: if self.maker == Maker::Agent && made.target == CallTarget::Load {
                    let mut values = run.values();
                    let named = self
                        .named_loads(&self.fixed_tools()?, Some((made.index, run)))?
                        .pop()
                        .ok_or_else(|| {
                            RuntimeError::effect_state("reporting a load", "no recorded load")
                        })?;
                    let tools = JsonValue::from_serialize(&named.load.tools).map_err(|error| {
                        RuntimeError::effect_state("reporting a load", error.to_string())
                    })?;
                    values.insert("tools".to_owned(), tools);
                    values
                } else if self.maker == Maker::Agent {
                    run.values()
                } else {
                    // Scripts consume settlements from the recorded outcome.
                    JsonObject::new()
                },
                receipt_id: run.receipt.id.to_string().into(),
                artifacts: outputs
                    .iter()
                    .map(|part| (part.output.as_str().to_owned(), part.artifact.clone()))
                    .collect(),
                person: self.person_did(made)?.into_iter().map(Into::into).collect(),
            },
            // A skill call whose child run the person declined is declined,
            // or asked to change when the agent's own call asked for it
            // (control.md 5c): its run's record keeps their no. A child that
            // ended declined with no person's no, as an agent may end it,
            // failed as far as its caller knows, with its own reason.
            CallOutcome::Completed(run)
                if run.receipt.seal.outcome == runx_contracts::RunOutcome::Declined
                    && run.declined.is_some() =>
            {
                match run.declined.clone().unwrap_or_default() {
                    crate::approval::No {
                        said: Some(changes),
                        changes: true,
                    } if self.maker == Maker::Agent => TurnCallOutcome::ChangesAsked {
                        changes: reason(changes),
                    },
                    no => TurnCallOutcome::Declined {
                        said: no.said.and_then(NonEmptyString::new),
                    },
                }
            }
            CallOutcome::Completed(run) => TurnCallOutcome::Failed {
                reason: reason(output_error(run)),
                receipt_id: Some(run.receipt.id.to_string().into()),
            },
            CallOutcome::Refused(why) => TurnCallOutcome::Refused {
                reason: reason(why.clone()),
            },
            CallOutcome::Declined(said) => TurnCallOutcome::Declined {
                said: said.clone().and_then(NonEmptyString::new),
            },
            CallOutcome::ChangesAsked(changes) => TurnCallOutcome::ChangesAsked {
                changes: reason(changes.clone()),
            },
            CallOutcome::Failed(why) => TurnCallOutcome::Failed {
                reason: reason(why.to_string()),
                receipt_id: None,
            },
            CallOutcome::RetryDeclined => TurnCallOutcome::Failed {
                reason: crate::execution::run_record::RETRY_DECLINED.into(),
                receipt_id: None,
            },
            CallOutcome::Pending(_)
            | CallOutcome::Claimed(_)
            | CallOutcome::Executing
            | CallOutcome::Child(_) => {
                let waiting = self.requests(outcome)?.unwrap_or_default();
                let turns = self.others_turns(&waiting)?;
                TurnCallOutcome::Pending { waiting, turns }
            }
            CallOutcome::Cancelled => TurnCallOutcome::Cancelled,
            CallOutcome::Waited(_) | CallOutcome::Read(_) | CallOutcome::TooLarge { .. } => {
                return Err(RuntimeError::EngineInvariant {
                    context: "reading a turn's call",
                    message: "a turn's call never waits or reads by reference".to_owned(),
                });
            }
        };
        Ok(TurnCallResult {
            index: made.index,
            target: made.target.clone(),
            input_digest: crate::execution::run_record::call_input_digest(
                &made.input,
                &made.context,
            )?
            .into(),
            call_id: made.call_id.clone().map(Into::into),
            outcome,
        })
    }

    /// What the person did on completed call `made`'s way: its own requests'
    /// answers, then those its child run took, which only a skill call
    /// starts. The child's record is read through the run's log of it, so
    /// what a resume already read of it isn't read again.
    fn person_did(&self, made: &Made) -> Result<Vec<String>, RuntimeError> {
        let mut did = made.answered.clone();
        if matches!(made.target, CallTarget::Skill { .. }) {
            let mut read = self.person.borrow_mut();
            let child = match read.get(&made.index) {
                Some(child) => child.clone(),
                None => {
                    let run = &self.scope.runtime.options.run;
                    let child = run
                        .log_of(&run.child_id(&call_step_id(self.scope.step_id, made.index)))?
                        .person_did()?;
                    read.insert(made.index, child.clone());
                    child
                }
            };
            did.extend(child);
        }
        Ok(did)
    }

    /// The open turns among `waiting` another driver works than this
    /// turn's run's: the skill and method each is a turn of, which a view of
    /// the call shows in place of its invocation (surface.md section 4).
    fn others_turns(
        &self,
        waiting: &[ResolutionRequest],
    ) -> Result<Vec<runx_contracts::WaitedTurn>, RuntimeError> {
        let run = &self.scope.runtime.options.run;
        let mut viewer = None;
        let mut turns = Vec::new();
        for request in waiting {
            let ResolutionRequest::Turn { id, .. } = request else {
                continue;
            };
            let viewer = match viewer {
                Some(viewer) => viewer,
                None => *viewer.insert(
                    crate::execution::run_record::worked_by(run.store(), run.run_id())?
                        .map(|(driver, ..)| driver),
                ),
            };
            let owner = crate::execution::run_record::run_of_address(
                crate::execution::run_record::root_run_id(run.run_id()),
                id.as_str(),
            );
            if let Some((driver, skill, method, _)) =
                crate::execution::run_record::worked_by(run.store(), &owner)?
                && Some(driver) != viewer
            {
                turns.push(runx_contracts::WaitedTurn {
                    id: id.clone(),
                    skill: skill.into(),
                    method: method.into(),
                });
            }
        }
        Ok(turns)
    }

    fn requests(
        &self,
        outcome: &CallOutcome,
    ) -> Result<Option<Vec<ResolutionRequest>>, RuntimeError> {
        Ok(Some(match outcome {
            CallOutcome::Pending(request) | CallOutcome::Claimed(request) => {
                vec![resolution_request(request)?]
            }
            // A safe read in flight waits on nothing.
            CallOutcome::Executing => Vec::new(),
            CallOutcome::Child(run_id) => self
                .scope
                .runtime
                .options
                .run
                .log_of(run_id)?
                .waiting()?
                .iter()
                .map(resolution_request)
                .collect::<Result<_, _>>()?,
            _ => return Ok(None),
        }))
    }

    /// The step a call runs as, a skill call's act, and the inputs it gave
    /// by reference. A malformed call is refused before it runs.
    fn call_step(
        &self,
        index: u32,
        target: &CallTarget,
        input: &JsonObject,
        context: &[ScriptContext],
    ) -> Result<CallStep, String> {
        let step_id = call_step_id(self.scope.step_id, index);
        let mut inputs = std::borrow::Cow::Borrowed(input);
        let mut act = None;
        let mut script = None;
        let kind = match target {
            // A tool the turn lists resolves before its call runs.
            CallTarget::Tool { tool } => {
                self.resolve_tool(tool.as_str(), input)?;
                StepKind::Tool(ToolTarget::Named(tool.as_str().to_owned()))
            }
            CallTarget::Operation {
                requirement,
                operation,
            } => {
                let declared = self
                    .declared(requirement.as_str())
                    .map_err(|error| error.to_string())?;
                let control = if self.turn.is_some()
                    && requirement.as_str() == runx_parser::CONTROL_CONNECTOR
                    && let Some(fixed) = declared.as_ref().filter(|fixed| !fixed.slot())
                {
                    self.connector_scope()
                        .map_err(|error| error.to_string())?
                        .requirement(requirement.as_str(), fixed)
                        .ok()
                        .and_then(|connector| {
                            connector
                                .operation(operation.as_str())
                                .and_then(|(_, spec, _)| {
                                    is_control(requirement.as_str(), spec)
                                        .then(|| spec.requires_request_key())
                                })
                        })
                } else {
                    None
                };
                if self.turn.is_some()
                    && (self.maker == Maker::Agent || control.is_none())
                    && let Some(tool) = self
                        .offered_operation(target)
                        .map_err(|error| error.to_string())?
                {
                    offered_fields(&tool.input_schema, input)?;
                }
                let control_input = control
                    .filter(|_| self.maker == Maker::Agent)
                    .map(|keyed| self.control_input(operation.as_str(), index, input, keyed))
                    .transpose()?;
                let (mut target, arguments) = operation_call_step(
                    requirement.as_str(),
                    operation.as_str(),
                    control_input.as_ref().unwrap_or(input),
                    declared,
                    self.loaded_binding(requirement.as_str())
                        .map_err(|error| error.to_string())?,
                )?;
                inputs = std::borrow::Cow::Owned(arguments);
                // A claim is the package's own store append, so it's a
                // script's, made only where the step's calls list the append.
                if inputs.contains_key("claim") {
                    let listed = self.scope.allowance.operations.iter().any(|allowed| {
                        allowed.requirement.as_str() == runx_parser::CLAIM_REQUIREMENT
                            && allowed.operation.as_str() == runx_parser::CLAIM_OPERATION
                    });
                    if self.turn.is_some() || !listed {
                        return Err(format!(
                            "a claim is its package's own {}/{}: a script claims, where its step's calls list it",
                            runx_parser::CLAIM_REQUIREMENT,
                            runx_parser::CLAIM_OPERATION
                        ));
                    }
                    target.claims = self
                        .declared(runx_parser::CLAIM_REQUIREMENT)
                        .map_err(|error| error.to_string())?;
                }
                // A turn's own call never writes to store (D19): a stream is
                // written by its package's deterministic steps, a script's
                // calls among them, since a script is the package's own code.
                // Admission still holds a write to the package's own streams.
                // That's said first, since no key the model adds answers it;
                // a call that names no key it needs is refused after.
                let declared = crate::kernel::operation::declared_call(
                    &target,
                    &inputs,
                    &self.scope.runtime.options.env,
                    self.scope.workflow_dir,
                )?;
                if let Some(write) = declared
                    .as_ref()
                    .and_then(|call| call.write.as_ref())
                    .filter(|write| self.turn.is_some() && write.store)
                {
                    return Err(format!(
                        "{}/{} writes to store, and a turn's own call never does: writes to store go through a package's deterministic step",
                        write.connector, write.operation
                    ));
                }
                if let Some(reason) = declared.and_then(|call| call.unkeyed) {
                    return Err(reason);
                }
                StepKind::Operation(target)
            }
            CallTarget::Skill {
                skill,
                method,
                bound,
            } => {
                // `act` is never a skill input: it is why the skill is run.
                act = inputs
                    .to_mut()
                    .shift_remove("act")
                    .map(|value| CallAct::parse(&value))
                    .transpose()?;
                if bound.is_some() {
                    self.refuse_undeclared(target, &inputs)?;
                }
                // A recorded load keeps the original offered target in the
                // ledger and held turn. Earlier loads displayed project
                // paths without ./, even for a reserved bundle name.
                let local = bound.is_some()
                    && crate::registry::is_bundled_reference(skill.as_str())
                    && self.local_load(target).map_err(|error| error.to_string())?;
                // Only an unbound script call uses a name from the allowance.
                let listed = if local {
                    Some(format!("./{skill}"))
                } else if bound.is_some() {
                    None
                } else {
                    self.listed_as(skill.as_str())
                };
                let skill = listed.as_deref().unwrap_or(skill.as_str());
                let target = match method {
                    Some(method) => SkillTarget {
                        skill: skill.to_owned(),
                        method: Some(method.as_str().to_owned()),
                    },
                    None => turn_skill_target(skill),
                };
                StepKind::Skill(target)
            }
            CallTarget::Wait { .. } | CallTarget::Read { .. } => {
                return Err("a wait or a read runs as no step".to_owned());
            }
            // A script runs as a script step at the call's address, over the
            // turn's own calls, on its `inputs`.
            CallTarget::Script => {
                let ScriptSource {
                    source,
                    inputs: literal,
                    from,
                } = ScriptSource::of(
                    input,
                    crate::settings::Size::JsInput
                        .bytes(&self.scope.runtime.options.env)
                        .map_err(|error| error.to_string())?,
                )?;
                let turn = self
                    .turn
                    .clone()
                    .ok_or("a script call is a turn's, and this ledger has no turn")?;
                inputs = std::borrow::Cow::Owned(match from {
                    Some(value) => bind_script_inputs(&turn, &step_id, &value)?,
                    None => literal,
                });
                script = Some(TurnScript {
                    source,
                    turn,
                    loads: self
                        .loads_before(index)
                        .map_err(|error| error.to_string())?,
                });
                StepKind::Script(runx_parser::ScriptStep {
                    module: SCRIPT_MODULE.to_owned(),
                    export: None,
                    cpu_seconds: None,
                    memory_mb: None,
                    stack_mb: None,
                    allowance: self.scope.allowance.clone(),
                    connectors: self.scope.connectors.clone(),
                    // No step states a turn's script's calls: the operator's
                    // max.script_calls does.
                    max_calls: crate::settings::Count::ScriptCalls
                        .read(&self.scope.runtime.options.env)
                        .map_err(|error| error.to_string())?
                        .get(),
                    concurrency: 1,
                })
            }
            CallTarget::Load => StepKind::Load(LoadStep {
                declared_connectors: self.scope.connectors.keys().cloned().collect(),
                reserved_names: self
                    .direct_tools(None)
                    .map_err(|error| error.to_string())?
                    .into_iter()
                    .map(|tool| tool.name.as_str().to_owned())
                    .collect(),
                target: load_target(input)?,
                rules: self.scope.allowance.rules().copied().collect(),
                held: self.held().map_err(|error| error.to_string())?,
                projects: self.held_projects().map_err(|error| error.to_string())?,
            }),
            // An ask is a yes or no on its reason, or questions the person
            // answers, with why it asks them when it says, which their
            // request carries above them.
            CallTarget::Ask if input.contains_key("questions") => {
                offered_fields(&ask_schema().map_err(|error| error.to_string())?, input)?;
                let questions = super::step_handlers::ask_questions(&input["questions"])?;
                StepKind::Ask(AskGate {
                    gate: step_id.clone(),
                    reason: AskReason::Text(
                        questions
                            .iter()
                            .map(|question| question.prompt.as_str())
                            .collect::<Vec<_>>()
                            .join(" "),
                    ),
                    gate_type: Some(super::step_handlers::QUESTIONS_GATE.to_owned()),
                    presents: None,
                })
            }
            CallTarget::Ask => {
                // Refused saying what to send: a field it doesn't offer.
                offered_fields(&ask_schema().map_err(|error| error.to_string())?, input)?;
                let reason = input
                    .get("reason")
                    .and_then(JsonValue::as_str)
                    .filter(|reason| !reason.trim().is_empty())
                    .ok_or("an ask takes reason, for a yes or no, or questions, each with an id and a prompt")?;
                StepKind::Ask(AskGate {
                    gate: step_id.clone(),
                    reason: AskReason::Text(reason.to_owned()),
                    gate_type: None,
                    presents: None,
                })
            }
        };
        let mut step = WorkflowStep {
            id: step_id,
            kind,
            artifacts: None,
            outputs: None,
            // An agent's call carries values, never workflow bindings. An
            // operation call's act is one of its fields.
            inputs: inputs.into_owned(),
            output_bindings: Vec::new(),
            bindings: Vec::new(),
            act: None,
            context_skills: Vec::new(),
            when: None,
            guard: Vec::new(),
            retry_unknown_outcomes: false,
            effects: self.scope.effects,
            reach: self.scope.reach,
        };
        let given = self.given_of(input).map_err(|error| error.to_string())?;
        let fed = self.admit_references(&mut step, target)?;
        let options = &self.scope.runtime.options;
        let created_at = match options
            .run
            .admitted_at()
            .map_err(|error| error.to_string())?
        {
            Some(admitted_at) => admitted_at,
            None => options.clock.now(),
        };
        let context = context
            .iter()
            .map(|entry| {
                script_context_entry(
                    entry,
                    options.run.run_id(),
                    &step.id,
                    &created_at,
                    given.sharing,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(CallStep {
            step,
            act,
            fed,
            given,
            context,
            reused: None,
            script,
            remakes: self.maker == Maker::Agent && matches!(target, CallTarget::Skill { .. }),
        })
    }

    /// Admit the inputs a call gives by reference. An input of a packet type
    /// may be a reference to a packet the project holds: one a call of this
    /// turn returned, or one an earlier run made, such as a voice packet its
    /// host reuses. Its content is read through the project's artifact store,
    /// confined to it and bound to the reference's digest, and the target's
    /// input contract checks it as that input's packet. A packet a call of
    /// this turn returned is read as that call recorded it, and the input's
    /// provenance names the call.
    fn admit_references(
        &self,
        step: &mut WorkflowStep,
        target: &CallTarget,
    ) -> Result<Vec<Fed>, String> {
        // A script's reference is one a call of its step returned it, given
        // to any input as that artifact's content, an operation's arguments
        // included.
        let script = self.maker == Maker::Script;
        let mut fed = Vec::new();
        if script && matches!(target, CallTarget::Operation { .. }) {
            if let Some(JsonValue::Object(arguments)) = step.inputs.get_mut("inputs") {
                for (name, value) in arguments.iter_mut() {
                    if !crate::services::is_project_artifact(value) {
                        continue;
                    }
                    let (content, given) = self.referenced(name, value)?;
                    *value = content;
                    fed.push(given);
                }
            }
            return Ok(fed);
        }
        let given = step
            .inputs
            .iter()
            .filter(|(_, value)| crate::services::is_project_artifact(value))
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>();
        if given.is_empty() {
            return Ok(fed);
        }
        let (declared_by, declared) = self.declared_inputs(step, target)?;
        for name in given {
            // Only an input of a packet type is given by reference; any other
            // takes the value as it is.
            let Some(input) = declared
                .get(&name)
                .filter(|input| input.packet.is_some() || script)
            else {
                continue;
            };
            // An input of the descriptor's own packet type receives the
            // descriptor as its value. Other packet types use it as a
            // reference to retained content below.
            if let Some(packet) = &input.packet
                && step.inputs[&name]
                    .as_object()
                    .and_then(|value| value.get("schema"))
                    .and_then(JsonValue::as_str)
                    == Some(packet.as_str())
            {
                let value = step.inputs[&name].clone();
                crate::input_contract::admit_input_value(declared_by, &name, input, &value)
                    .map_err(|error| error.to_string())?;
                step.inputs.insert(name, value);
                continue;
            }
            let (value, given) = self.referenced(&name, &step.inputs[&name])?;
            crate::input_contract::admit_input_value(declared_by, &name, input, &value)
                .map_err(|error| error.to_string())?;
            step.inputs.insert(name, value);
            fed.push(given);
        }
        Ok(fed)
    }

    /// The content of the artifact the reference given as input names, and
    /// its evidence. A producer is known when the descriptor selects its
    /// recorded artifact. Equal bytes can come from different calls.
    /// A script gives only a returned artifact or one of its own inputs.
    fn referenced(&self, name: &str, value: &JsonValue) -> Result<(JsonValue, Fed), String> {
        let named = value
            .clone()
            .deserialize_into::<Artifact>()
            .map_err(|error| {
                format!("input {name} is not a project artifact reference: {error}")
            })?;
        let matches = |artifact: &Artifact| {
            artifact.path == named.path
                && artifact.digest == named.digest
                && artifact.reference == named.reference
                && artifact.size_bytes == named.size_bytes
                && artifact.media_type == named.media_type
        };
        let recorded = self.recorded().map_err(|error| error.to_string())?;
        let produced = recorded.iter().find_map(|call| {
            let CallOutcome::Completed(run) = &call.outcome else {
                return None;
            };
            call.outputs.iter().find_map(|part| {
                matches(&part.artifact).then_some((call, run, &part.output, &part.artifact))
            })
        });
        if produced.is_some_and(|(call, _, _, _)| self.withholds(&call.outcome)) {
            return Err(format!("input {name}: its producing call is withheld"));
        }
        let input = self.given.iter().find(|artifact| matches(artifact));
        if self.maker == Maker::Script && produced.is_none() && input.is_none() {
            return Err(format!(
                "input {name}: {} names no artifact a call of step {} returned",
                named.digest, self.scope.step_id
            ));
        }
        let options = &self.scope.runtime.options;
        let artifacts =
            crate::paths::RunxPaths::resolve(&options.env, self.scope.workflow_dir).artifacts();
        let reference = produced.map_or(input.unwrap_or(&named), |(_, _, _, artifact)| artifact);
        let content = crate::services::read_json_artifact(&artifacts, reference)
            .map_err(|error| format!("input {name}: {error}"))?;
        let given = Fed {
            edge: produced.map(|(call, run, output, _)| ProvenanceEntry {
                input: name.to_owned().into(),
                output: output.clone(),
                from_step: Some(call_step_id(self.scope.step_id, call.index)),
                artifact_id: Some(reference.digest.as_str().to_owned()),
                receipt_id: Some(run.receipt.id.to_string()),
            }),
            artifact: Reference {
                provider: Some("runx".into()),
                locator: Some(reference.digest.as_str().into()),
                label: Some(name.to_owned().into()),
                ..Reference::with_uri(ReferenceType::Artifact, reference.reference.as_str())
            },
        };
        Ok((content, given))
    }

    /// The inputs a call's target declares, and whose they are: a named
    /// tool's, or a child skill's method's. An operation's input and an ask
    /// declare none.
    fn declared_inputs(
        &self,
        step: &WorkflowStep,
        target: &CallTarget,
    ) -> Result<(&'static str, runx_contracts::DeclaredInputs), String> {
        let options = &self.scope.runtime.options;
        match target {
            CallTarget::Tool { tool } => crate::tools::dispatch::inspect_tool(
                tool.as_str(),
                options,
                self.scope.workflow_dir,
            )
            .map(|inspected| ("tool", inspected.inputs))
            .map_err(|error| format!("tool {tool} could not be resolved: {error}")),
            CallTarget::Skill {
                skill,
                bound: Some(bound),
                ..
            } => self
                .scope
                .bound_skill(step, bound)
                .map(|loaded| ("method", loaded.method.inputs))
                .map_err(|error| format!("skill {skill} could not be loaded: {error}")),
            CallTarget::Skill { skill, .. } => load_step_skill(
                self.scope.workflow_dir,
                step,
                StepSkillLoadOptions::of_run(options),
            )
            .map(|loaded| ("method", loaded.method.inputs))
            .map_err(|error| format!("skill {skill} could not be loaded: {error}")),
            CallTarget::Operation { .. }
            | CallTarget::Ask
            | CallTarget::Load
            | CallTarget::Script
            | CallTarget::Wait { .. }
            | CallTarget::Read { .. } => Ok(("call", runx_contracts::DeclaredInputs::new())),
        }
    }

    fn control_input(
        &self,
        operation: &str,
        index: u32,
        input: &JsonObject,
        keyed: bool,
    ) -> Result<JsonObject, String> {
        let options = &self.scope.runtime.options;
        let mut args = JsonObject::from([("input".to_owned(), JsonValue::Object(input.clone()))]);
        if keyed {
            let place = serde_json::to_vec(&(
                options.run.run_id(),
                self.scope.step_id,
                self.scope.attempt,
                index,
            ))
            .map_err(|error| error.to_string())?;
            args.insert(
                "idempotency_key".to_owned(),
                JsonValue::String(runx_contracts::sha256_prefixed(&place)),
            );
        }
        let message = options.current_context.iter().rev().find_map(|entry| {
            if entry.r#type.as_str() != "runx.loop.message"
                || entry.labels.purpose != runx_contracts::ContextPurpose::Mandate
                || entry.labels.trust != runx_contracts::ContextTrust::PersonConfirmed
            {
                return None;
            }
            let JsonValue::Array(messages) = entry.data.get("messages")? else {
                return None;
            };
            let text = messages.last()?.as_object()?.get("text")?.as_str()?;
            let printable = text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .filter(|character| !character.is_control())
                .collect::<String>();
            let mut end = printable.len().min(runx_contracts::CALL_ACT_TEXT_MAX);
            while !printable.is_char_boundary(end) {
                end -= 1;
            }
            NonEmptyString::new(printable[..end].to_owned()).map(|purpose| CallAct {
                purpose,
                ..command_act(operation)
            })
        });
        let act = message
            .or(options.run.act().map_err(|error| error.to_string())?)
            .unwrap_or_else(|| command_act(operation));
        args.insert(
            "act".to_owned(),
            JsonValue::from_serialize(&act).map_err(|error| error.to_string())?,
        );
        Ok(args)
    }

    /// The tool this turn offers for operation `target`: its step's, else
    /// one a load of the turn bound. None when it offers none, which
    /// admission refuses with its own reason.
    fn offered_operation(&self, target: &CallTarget) -> Result<Option<TurnTool>, RuntimeError> {
        let CallTarget::Operation {
            requirement,
            operation,
        } = target
        else {
            return Ok(None);
        };
        if let Some(allowed) = self.scope.allowance.operations.iter().find(|allowed| {
            allowed.requirement.as_str() == requirement.as_str()
                && allowed.operation.as_str() == operation.as_str()
        }) {
            return self.operation_tool(&self.connector_scope()?, allowed);
        }
        Ok(self
            .loads()?
            .into_iter()
            .flat_map(|load| load.tools)
            .find(|tool| &tool.target == target))
    }

    /// An operation's tool: the call fields the turn accepts, with the
    /// operation's own input schema when one connector serves it.
    fn operation_tool(
        &self,
        scope: &crate::kernel::connectors::ConnectorScope,
        allowed: &AllowedOperation,
    ) -> Result<Option<TurnTool>, RuntimeError> {
        let describing =
            |message: String| RuntimeError::effect_state("describing an operation", message);
        let declared = self
            .scope
            .connectors
            .get(allowed.requirement.as_str())
            .ok_or_else(|| {
                describing(format!(
                    "requirement {} is not declared",
                    allowed.requirement
                ))
            })?;
        let connectors = declared
            .references(allowed.requirement.as_str())
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let mut described = Vec::new();
        for id in &connectors {
            // A pinned requirement reaches the version it pins.
            let connector = if !declared.slot() {
                scope.requirement(id, declared)
            } else {
                scope.connector(id)
            }
            .map_err(|error| describing(error.to_string()))?;
            let operation = connector
                .manifest
                .operations
                .iter()
                .find(|(name, _)| name.as_str() == allowed.operation.as_str())
                .map(|(_, operation)| operation.clone())
                .ok_or_else(|| {
                    describing(format!("{id} has no operation {}", allowed.operation))
                })?;
            if crate::kernel::admission::authority_offers_operation(
                &self.scope.runtime.options,
                &connector,
                allowed.operation.as_str(),
                &operation,
                self.scope.effects,
            ) {
                described.push((id.clone(), operation));
            }
        }
        if described.is_empty() {
            return Ok(None);
        }
        let offered = described
            .iter()
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        operation_descriptor(allowed, declared, &offered, &described).map(Some)
    }

    /// A listed child skill's tool, named for the skill.
    /// The tool a step's call to a child skill is offered as, named from the
    /// package it loads, as a load of that package names it.
    fn skill_tool(&self, target: CallTarget) -> Result<TurnTool, RuntimeError> {
        let describing =
            |reason: String| RuntimeError::effect_state("describing a child skill", reason);
        let call = self
            .call_step(0, &target, &JsonObject::new(), &[])
            .map_err(describing)?;
        let loaded = load_step_skill(
            self.scope.workflow_dir,
            &call.step,
            StepSkillLoadOptions::of_run(&self.scope.runtime.options),
        )?;
        let CallTarget::Skill { skill, .. } = &target else {
            return Err(describing("a child skill's call names a skill".to_owned()));
        };
        let reference = crate::execution::workflow::turn_skill_target(skill.as_str()).skill;
        // Its registry name, as a load names it, else the name a package
        // with no registry record goes by.
        let package = match &loaded.registry {
            Some(registry) => registry.signed.name.clone(),
            None => {
                // The admitted directory is already resolved, even if
                // its source tree has since been replaced or moved.
                let directory = &loaded.directory;
                let paths = crate::paths::RunxPaths::resolve(
                    &self.scope.runtime.options.env,
                    self.scope.workflow_dir,
                );
                let admitted =
                    loaded
                        .admitted
                        .as_ref()
                        .or(self.scope.runtime.options.packages.as_ref());
                let identity = admitted.and_then(|packages| {
                    let package = packages.at(directory)?;
                    packages.identity(&package.package_root)
                });
                unregistered_package_name(directory, &paths, &reference, identity)
                    .map_err(describing)?
            }
        };
        let method = crate::execution::workflow::turn_skill_target(skill.as_str()).method;
        skill_descriptor(
            &package_tool_name(&package, method.as_deref()),
            loaded.description,
            &loaded.method,
            target,
        )
    }

    // The fixed allowance, including controls, reserves its names before
    // any load. It cannot depend on what a later load happened to add.
    fn fixed_tools(&self) -> Result<Vec<TurnTool>, RuntimeError> {
        let allowance = &self.scope.allowance;
        let mut tools = Vec::new();
        for tool in &allowance.tools {
            tools.push(self.named_tool(tool)?);
        }
        if !allowance.operations.is_empty() {
            let connectors = self.connector_scope()?;
            for allowed in &allowance.operations {
                if let Some(tool) = self.operation_tool(&connectors, allowed)? {
                    tools.push(tool);
                }
            }
        }
        for skill in allowance.named_skills() {
            tools.push(self.skill_tool(CallTarget::Skill {
                skill: skill.clone(),
                method: None,
                bound: None,
            })?);
        }
        if allowance.rules().next().is_some() {
            tools.push(offered(
                "load",
                "Load a skill or connector the turn's load rules admit: {skill, method?}, or {connector} by name. A skill's load answers with its manual (how to use it) and its methods, each with its purpose and inputs; it binds the method named, or the skill's only method, and with no method named a skill of several binds none, so read the manual and load again naming one. Each method or operation a load binds is a tool of this turn from then on. Binding a package below the rule's trust tier, or a project package that reaches a connector this turn does not, waits on the person's trust."
                    .to_owned(),
                load_schema()?,
                CallTarget::Load,
                false,
            ));
        }
        if allowance.asks {
            tools.push(offered(
                "ask_human",
                "Ask the human: a yes or no on your reason, or one to three questions, each with up to eight options (the recommended first) and free text where it allows, with your reason for asking them when you give one. The call stays pending until they answer."
                    .to_owned(),
                ask_schema()?,
                CallTarget::Ask,
                false,
            ));
        }
        distinct_names(&mut tools, &[]);
        Ok(tools)
    }

    /// Allocate in call order before restricting visibility. A filtered
    /// offer cannot reassign a name held by an earlier, invisible call.
    /// A newly settled load may not yet appear in this ledger snapshot.
    fn named_loads(
        &self,
        fixed: &[TurnTool],
        settling: Option<(u32, &StepRun)>,
    ) -> Result<Vec<OfferedLoad>, RuntimeError> {
        let mut loads = self.completed_loads(|i| settling.is_none_or(|(at, _)| i < at))?;
        if let Some((index, run)) = settling {
            loads.push(OfferedLoad {
                index,
                local: false,
                load: self.effective_load(run)?,
            });
        }
        let names = fixed
            .iter()
            .map(|tool| tool.name.as_str().to_owned())
            .collect::<Vec<_>>();
        distinct_names(
            loads.iter_mut().flat_map(|entry| &mut entry.load.tools),
            &names,
        );
        Ok(loads)
    }

    fn direct_tools(
        &self,
        visible: Option<&dyn Fn(u32) -> bool>,
    ) -> Result<Vec<TurnTool>, RuntimeError> {
        let mut tools = self.fixed_tools()?;
        for entry in self.named_loads(&tools, None)? {
            if visible.is_none_or(|show| show(entry.index)) {
                tools.extend(entry.load.tools);
            }
        }
        Ok(tools)
    }

    fn loads(&self) -> Result<Vec<TurnLoad>, RuntimeError> {
        self.loads_where(|_| true)
    }

    fn loads_before(&self, index: u32) -> Result<Vec<OfferedLoad>, RuntimeError> {
        self.completed_loads(|call| call < index)
    }

    fn loads_where(&self, visible: impl Fn(u32) -> bool) -> Result<Vec<TurnLoad>, RuntimeError> {
        Ok(self
            .completed_loads(visible)?
            .into_iter()
            .map(|entry| entry.load)
            .collect())
    }

    /// A script inherits the original reference just as it inherits the
    /// bound package. Signed local loads need not have project bindings.
    fn local_load(&self, target: &CallTarget) -> Result<bool, RuntimeError> {
        Ok(self
            .completed_loads(|_| true)?
            .iter()
            .any(|entry| entry.local && entry.load.tools.iter().any(|tool| &tool.target == target)))
    }

    // Older receipts include every descriptor, even for a requirement
    // already governed by the turn. A repeated call, direct dispatch and
    // script admission must see exactly the same additional operations.
    fn effective_load(&self, run: &StepRun) -> Result<TurnLoad, RuntimeError> {
        let mut load = JsonValue::Object(run.contract.clone())
            .deserialize_into::<TurnLoad>()
            .map_err(|error| RuntimeError::effect_state("reading a load", error.to_string()))?;
        additional_tools(&mut load.tools, |name| {
            self.scope.connectors.contains_key(name)
        });
        Ok(load)
    }

    fn completed_loads(
        &self,
        visible: impl Fn(u32) -> bool,
    ) -> Result<Vec<OfferedLoad>, RuntimeError> {
        if let Some(loaded) = &self.loaded {
            return Ok(loaded.clone());
        }
        self.recorded()?
            .iter()
            .filter(|call| call.target == CallTarget::Load && visible(call.index))
            .filter_map(|call| match &call.outcome {
                CallOutcome::Completed(run) if run.outcome.succeeded() => Some((call, run)),
                _ => None,
            })
            .map(|(call, run)| {
                let local = call
                    .input
                    .get("skill")
                    .and_then(JsonValue::as_str)
                    .is_some_and(|reference| {
                        runx_parser::registry_ref(reference).is_none()
                            && !crate::registry::is_bundled_reference(reference)
                    });
                self.effective_load(run).map(|load| OfferedLoad {
                    index: call.index,
                    local,
                    load,
                })
            })
            .collect()
    }

    /// Whether a load of this turn offers `target`.
    /// A bound method's call gives only the inputs the method declares: one
    /// it doesn't take is refused, naming those it does, so a call never
    /// runs as though an input its caller named had applied.
    fn refuse_undeclared(&self, target: &CallTarget, inputs: &JsonObject) -> Result<(), String> {
        let loads = self.loads().map_err(|error| error.to_string())?;
        let Some(JsonValue::Object(properties)) = loads
            .iter()
            .flat_map(|load| load.tools.iter())
            .find(|tool| &tool.target == target)
            .and_then(|tool| tool.input_schema.get("properties"))
        else {
            return Ok(());
        };
        let Some(name) = inputs.keys().find(|name| !properties.contains_key(*name)) else {
            return Ok(());
        };
        let takes = properties
            .keys()
            .map(String::as_str)
            .filter(|input| *input != "act")
            .collect::<Vec<_>>();
        let takes = match takes.as_slice() {
            [] => "it takes none".to_owned(),
            [one] => format!("its one input is {one}"),
            [rest @ .., last] => format!("its inputs are {} and {last}", rest.join(", ")),
        };
        Err(format!("{} takes no input {name}: {takes}", label(target)))
    }

    fn loaded_offers(&self, target: &CallTarget) -> Result<bool, RuntimeError> {
        Ok(self
            .loads()?
            .iter()
            .any(|load| load.tools.iter().any(|tool| &tool.target == target)))
    }

    /// The declaration that admits an operation call on `requirement`: the
    /// skill's own, else that of a connector this turn loaded, pinned to the
    /// manifest the load bound.
    fn declared(&self, requirement: &str) -> Result<Option<ConnectorRequirement>, RuntimeError> {
        if let Some(declared) = self.scope.connectors.get(requirement) {
            return Ok(Some(declared.clone()));
        }
        for load in self.loads()? {
            let LoadedPackage::Connector {
                connector,
                manifest_digest,
                ..
            } = &load.package
            else {
                continue;
            };
            if connector.as_str() != requirement {
                continue;
            }
            return Ok(Some(ConnectorRequirement {
                operations: load
                    .tools
                    .iter()
                    .filter_map(|tool| match &tool.target {
                        CallTarget::Operation { operation, .. } => {
                            OperationName::new(operation.as_str().to_owned())
                        }
                        _ => None,
                    })
                    .collect(),
                manifest_digest: runx_contracts::connector::Digest::new(
                    manifest_digest.as_str().to_owned(),
                ),
                choose: None,
                from: Vec::new(),
            }));
        }
        Ok(None)
    }

    /// The exact binding the latest load of connector `requirement` recorded,
    /// when the turn's skill does not declare it itself: the only connector
    /// its calls run against.
    fn loaded_binding(&self, requirement: &str) -> Result<Option<ConnectorBinding>, RuntimeError> {
        if self.scope.connectors.contains_key(requirement) {
            return Ok(None);
        }
        Ok(self.loads()?.into_iter().rev().find_map(|load| {
            let LoadedPackage::Connector { connector, .. } = &load.package else {
                return None;
            };
            if connector.as_str() != requirement {
                return None;
            }
            load.connectors
                .into_iter()
                .find(|binding| binding.connector.as_str() == requirement)
        }))
    }

    /// Each connector the turn already reaches, at the exact revision it
    /// binds: its skill's requirements, and what its loads bound.
    fn held(&self) -> Result<Vec<ConnectorBinding>, RuntimeError> {
        let mut held = Vec::new();
        let connectors = self.scope.connectors;
        if !connectors.is_empty() {
            let scope = self.connector_scope()?;
            for (key, requirement) in connectors {
                for reference in requirement.references(key) {
                    let connector = scope.requirement(reference, requirement).map_err(|error| {
                        RuntimeError::effect_state(
                            "reading the skill's connectors",
                            error.to_string(),
                        )
                    })?;
                    held.push(connector.binding());
                }
            }
        }
        for load in self.loads()? {
            held.extend(load.connectors);
        }
        Ok(held)
    }

    /// Each `project:<name>` the run already binds: those its own closure
    /// binds, and those the turn's loads bound. One directory is each for the
    /// whole run.
    fn held_projects(&self) -> Result<Vec<ProjectBinding>, RuntimeError> {
        let options = &self.scope.runtime.options;
        let paths = crate::paths::RunxPaths::resolve(&options.env, self.scope.workflow_dir);
        let mut held = options
            .packages
            .iter()
            .flat_map(|admitted| admitted.projects())
            .map(|(name, root)| crate::identity::project_binding(name, root, &paths))
            .collect::<Vec<_>>();
        for load in self.loads()? {
            held.extend(load.projects);
        }
        Ok(held)
    }

    /// The connectors the turn's skill may use, within its project.
    fn connector_scope(&self) -> Result<crate::kernel::connectors::ConnectorScope, RuntimeError> {
        crate::kernel::connectors::ConnectorScope::for_workflow(
            self.scope.workflow_dir,
            &crate::paths::RunxPaths::resolve(
                &self.scope.runtime.options.env,
                self.scope.workflow_dir,
            ),
            None,
        )
        .map_err(|error| {
            RuntimeError::effect_state("reading the skill's connectors", error.to_string())
        })
    }

    /// A named tool as a turn offers it: its description and inputs as its
    /// definition declares them.
    fn named_tool(&self, tool: &NonEmptyString) -> Result<TurnTool, RuntimeError> {
        let inspected = crate::tools::dispatch::inspect_tool(
            tool.as_str(),
            &self.scope.runtime.options,
            self.scope.workflow_dir,
        )?;
        Ok(offered(
            tool.as_str(),
            inspected
                .description
                .unwrap_or_else(|| format!("runx tool {tool}.")),
            runx_contracts::call_input_schema(&inspected.inputs).map_err(|error| {
                RuntimeError::effect_state("describing a tool", error.to_string())
            })?,
            CallTarget::Tool { tool: tool.clone() },
            crate::tools::native::only_reads(tool.as_str()),
        ))
    }

    /// A tool the turn lists resolves.
    fn resolve_tool(&self, tool: &str, inputs: &JsonObject) -> Result<(), String> {
        let inspected = crate::tools::dispatch::inspect_tool(
            tool,
            &self.scope.runtime.options,
            self.scope.workflow_dir,
        )
        .map_err(|error| format!("tool {tool} could not be resolved: {error}"))?;
        crate::input_contract::reject_unknown_inputs(&inspected.inputs, inputs, "tool")
            .map_err(|error| error.to_string())
    }
}

impl<A> Turn for OpenTurn<'_, A>
where
    A: SkillAdapter,
{
    fn invocation(&self) -> &TurnInvocation {
        self.invocation
    }

    fn money_limit(&self) -> Option<u64> {
        self.ledger
            .scope
            .runtime
            .options
            .run_authority
            .as_ref()
            .and_then(|authority| authority.max_spend_micro_usd)
    }

    fn reserve_model_call(&mut self, most_micro_usd: Option<u64>) -> Result<(), RuntimeError> {
        self.model_spend = None;
        // An unpriced model's call holds nothing: it runs only in a run no
        // money limit meters, as the drive checks at each turn.
        let Some(most) = most_micro_usd else {
            return Ok(());
        };
        let scope = &self.ledger.scope;
        let options = &scope.runtime.options;
        let run = &options.run;
        // Each hold is its own: one whose call a crash cut off stays held
        // at its most, as an unsettled reservation counts, and never
        // stands for the next call's.
        let index = run.model_calls(scope.step_id, scope.attempt)?;
        let hold = crate::mint_id("hold").map_err(|()| {
            RuntimeError::effect_state(
                "holding a model call's spend",
                "the system's random source could not be read",
            )
        })?;
        let key = format!(
            "{}/model/{index}/{hold}",
            super::super::run_record::calls_key(run.run_id(), scope.step_id, scope.attempt)
        );
        // A run with no money limit still records what each call cost.
        let limit = self.money_limit().unwrap_or(u64::MAX);
        let intent = runx_contracts::sha256_prefixed(key.as_bytes());
        let holding =
            |error: String| RuntimeError::effect_state("holding a model call's spend", error);
        // Each try that loses saw another call of the run spend first, so the
        // run as a whole moved: try until this one lands.
        loop {
            let cover = match crate::kernel::spend::cover(
                run.store(),
                run.run_id(),
                limit,
                &key,
                &intent,
                most,
            ) {
                Ok(cover) => cover,
                Err(error @ crate::kernel::spend::SpendError::Exceeded { .. }) => {
                    return Err(RuntimeError::CostLimitExceeded {
                        step_id: scope.step_id.to_owned(),
                        reason: error.to_string(),
                    });
                }
                Err(error) => return Err(holding(error.to_string())),
            };
            let held = match cover
                .reservation()
                .map_err(|error| holding(error.to_string()))?
            {
                None => true,
                Some(reservation) => match run.reserve_spend(reservation) {
                    Ok(()) => true,
                    // Another call of the run spent first: check the limit
                    // again against the ledger as it now stands.
                    Err(crate::execution::run_record::RunRecordError::Contended { .. }) => false,
                    Err(error) => return Err(error.into()),
                },
            };
            if held {
                self.model_spend = Some(key);
                return Ok(());
            }
        }
    }

    fn record_model_call(
        &mut self,
        mut call: runx_contracts::ModelCall,
        reply: Option<&[u8]>,
    ) -> Result<(), RuntimeError> {
        call.request = self
            .model_request
            .lock()
            .map_err(|_| {
                RuntimeError::effect_state("recording a model call", "its request was lost")
            })?
            .take()
            .map(Box::new);
        let scope = &self.ledger.scope;
        let run = &scope.runtime.options.run;
        // The reply is kept before the driver acts on it, so a pass that
        // stops while it does goes on from it.
        if let Some(reply) = reply {
            call.reply = Some(Box::new(
                crate::services::persist_json_bytes(
                    &run.store().project_dir().join(crate::paths::ARTIFACTS_DIR),
                    run.run_id(),
                    "model-replies",
                    scope.step_id,
                    reply,
                    ArtifactLabels::LOCAL_ONLY,
                )
                .map_err(|message| RuntimeError::effect_state("keeping a model reply", message))?,
            ));
        }
        let call = &call;
        let held = self.model_spend.take();
        // Each try that loses saw another call of the run spend first, so the
        // run as a whole moved: try until this one lands.
        loop {
            let spent = match &held {
                Some(key) => crate::kernel::spend::settle_at(
                    run.store(),
                    run.run_id(),
                    key,
                    call.cost_micro_usd.unwrap_or(0),
                )
                .map_err(|error| {
                    RuntimeError::effect_state("settling a model call's spend", error.to_string())
                })?,
                None => None,
            };
            match run.record_model_call(scope.step_id, scope.attempt, call, spent) {
                // Another call of the run spent between the read and the
                // commit: settle against the ledger as it now stands.
                Err(crate::execution::run_record::RunRecordError::Contended { .. })
                    if held.is_some() => {}
                recorded => {
                    recorded.map_err(RuntimeError::from)?;
                    #[cfg(feature = "crash-points")]
                    crate::crash::at("after_model_reply", &run.address(scope.step_id));
                    return Ok(());
                }
            }
        }
    }

    fn step_id(&self) -> &str {
        self.ledger.scope.step_id
    }

    fn model_history(&self) -> Result<ModelHistory<JsonValue>, RuntimeError> {
        let scope = self.ledger.scope;
        let run = &scope.runtime.options.run;
        let artifacts = run.store().project_dir().join(crate::paths::ARTIFACTS_DIR);
        let replaying = |message: String| RuntimeError::effect_state("replaying a turn", message);
        let ModelHistory {
            calls,
            usage,
            replies,
            rounds,
            model,
        } = run.model_history(scope.step_id, scope.attempt)?;
        let replies = replies
            .iter()
            .map(|reply| crate::services::read_json_artifact(&artifacts, reply).map_err(replaying))
            .collect::<Result<_, _>>()?;
        Ok(ModelHistory {
            calls,
            usage,
            replies,
            rounds,
            model,
        })
    }

    fn model_request_recorder(&self) -> Option<ModelRequestRecorder> {
        let scope = self.ledger.scope;
        let run = scope.runtime.options.run.clone();
        let step = scope.step_id.to_owned();
        let artifacts = run.store().project_dir().join(crate::paths::ARTIFACTS_DIR);
        let kept = std::sync::Arc::clone(&self.model_request);
        Some(Box::new(move |body| {
            let request = crate::services::persist_json_bytes(
                &artifacts,
                run.run_id(),
                "model-requests",
                &step,
                body,
                ArtifactLabels::LOCAL_ONLY,
            )
            .map_err(|message| RuntimeError::effect_state("keeping a model request", message))?;
            *kept.lock().map_err(|_| {
                RuntimeError::effect_state("keeping a model request", "its slot was poisoned")
            })? = Some(request);
            Ok(())
        }))
    }

    fn tools(&self) -> Result<Vec<TurnTool>, RuntimeError> {
        self.tools_for(None)
    }

    fn holds(&self) -> Option<String> {
        crate::tools::native::holds(
            &self.ledger.scope.runtime.options.env,
            self.ledger.scope.workflow_dir,
        )
    }

    fn tools_for(
        &self,
        visible: Option<&dyn Fn(u32) -> bool>,
    ) -> Result<Vec<TurnTool>, RuntimeError> {
        let mut tools = self.ledger.direct_tools(visible)?;
        // A script makes the calls listed so far, by their real names.
        if self.ledger.offers_script()? {
            let scriptable = self
                .ledger
                .script_offers(tools.iter())
                .into_iter()
                .map(|(name, tool)| (name, tool.name.as_str()))
                .collect::<Vec<_>>();
            tools.push(script_tool(&scriptable)?);
        }
        Ok(tools)
    }

    fn calls(&self) -> Result<Vec<TurnCallResult>, RuntimeError> {
        self.ledger
            .recorded()?
            .iter()
            .map(|call| {
                self.ledger
                    .result(&Made::of(call), &call.outcome, &call.outputs)
            })
            .collect()
    }

    fn call_at(&self, index: u32) -> Result<Option<TurnCallResult>, RuntimeError> {
        self.ledger
            .inspect_calls(|calls| call_at_index(calls, index).cloned())?
            .map(|call| {
                self.ledger
                    .result(&Made::of(&call), &call.outcome, &call.outputs)
            })
            .transpose()
    }

    fn pending_calls(&self) -> Result<Vec<(u32, Vec<ResolutionRequest>)>, RuntimeError> {
        // Resolving a child may reopen the same run log. Hold only pending
        // outcomes, and resolve their requests after releasing the cache.
        let (completed, open) = self.ledger.inspect_calls(|calls| {
            let open = calls
                .iter()
                .filter_map(|call| match &call.outcome {
                    outcome @ (CallOutcome::Pending(_)
                    | CallOutcome::Claimed(_)
                    | CallOutcome::Executing
                    | CallOutcome::Child(_)) => Some((call.index, outcome.clone())),
                    _ => None,
                })
                .collect::<Vec<_>>();
            (super::receipt_budget::completed_call_receipts(calls), open)
        })?;
        if open.is_empty() {
            let scope = &self.ledger.scope;
            let options = &scope.runtime.options;
            options.receipts.count(
                super::receipt_budget::calls_key(
                    options.run.run_id(),
                    scope.step_id,
                    scope.attempt,
                ),
                completed,
            );
        } else {
            // Unfinished calls can already own receipt slots and child trees.
            self.ledger.step_record()?;
        }
        open.into_iter()
            .filter_map(|(index, outcome)| {
                self.ledger
                    .requests(&outcome)
                    .map(|requests| requests.map(|requests| (index, requests)))
                    .transpose()
            })
            .collect()
    }

    fn admit(
        &mut self,
        host: &mut dyn Host,
        call_id: Option<String>,
        tool: &TurnTool,
        input: JsonObject,
    ) -> Result<Admission, RuntimeError> {
        let target = tool.target.clone();
        let input = input.in_schema_order(&tool.input_schema);
        if let Some(call_id) = &call_id {
            if call_id.is_empty()
                || call_id.len() > CALL_ID_BYTES
                || !call_id.bytes().all(|byte| byte.is_ascii_graphic())
            {
                return Err(RuntimeError::ContinuationRejected {
                    reason: format!(
                        "call_id must be 1-{CALL_ID_BYTES} printable ASCII characters without spaces"
                    ),
                });
            }
            if let Some(known) = self
                .ledger
                .recorded()?
                .iter()
                .find(|known| known.call_id.as_deref() == Some(call_id.as_str()))
                .cloned()
            {
                let digest = crate::execution::run_record::call_input_digest;
                if known.target != target
                    || digest(&known.input, &known.context)? != digest(&input, &[])?
                {
                    return Err(RuntimeError::ContinuationRejected {
                        reason: format!(
                            "call_id {call_id} names call {} of the turn, made with another target or input",
                            known.index
                        ),
                    });
                }
                // A call claimed and never settled, made again as a host
                // makes it once runx is back, is taken further as any claimed
                // call is: by what custody holds of its act, with nobody
                // asked. Only what that can't settle waits on the person's
                // retry.
                let result = match known.outcome {
                    CallOutcome::Claimed(_) => self.ledger.further(host, known.index)?,
                    _ => self
                        .ledger
                        .result(&Made::of(&known), &known.outcome, &known.outputs)?,
                };
                return Ok(Admission::Settled(Box::new(result)));
            }
        }
        // A call that may change something, made again as the turn's last
        // such call was and it completed, with nothing that may change
        // something made since, is that call, never a second: a model or a
        // host that sends what it just did again, having lost or doubted the
        // reply, asks for it once (surface.md, T10). A repeat it means is a
        // call with other inputs. A call that failed did nothing to send
        // twice, and made again it runs again: what stopped it may have been
        // put right since, as when the person sets the driver it lacked.
        // What may change something is asked of the turn's tools only once
        // such a call is found.
        let digest = crate::execution::run_record::call_input_digest;
        let wanted = digest(&input, &[])?;
        let mut repeated = None;
        for call in self.ledger.recorded()? {
            if call.target == target
                && matches!(&call.outcome, CallOutcome::Completed(run) if run.outcome.succeeded())
                && repeated
                    .as_ref()
                    .is_none_or(|earlier: &RecordedCall| call.index > earlier.index)
                && digest(&call.input, &call.context)? == wanted
            {
                repeated = Some(call.clone());
            }
        }
        if let Some(earlier) = repeated {
            let reads = self
                .tools()?
                .into_iter()
                .filter(|tool| tool.reads)
                .map(|tool| tool.target)
                .collect::<Vec<_>>();
            let changes = |target: &CallTarget| {
                !matches!(target, CallTarget::Load) && !reads.contains(target)
            };
            let changed_since = self
                .ledger
                .recorded()?
                .iter()
                .any(|call| call.index > earlier.index && changes(&call.target));
            if changes(&target) && !changed_since {
                let result =
                    self.ledger
                        .result(&Made::of(&earlier), &earlier.outcome, &earlier.outputs)?;
                return Ok(Admission::Settled(Box::new(result)));
            }
        }
        let index = self
            .ledger
            .recorded()?
            .iter()
            .map(|call| call.index + 1)
            .max()
            .unwrap_or(0);
        let made = Made {
            index,
            call_id,
            target,
            input,
            context: Vec::new(),
            standing: None,
            cancelled: false,
            reuse: None,
            reuse_identity: None,
            retried: false,
            answered: Vec::new(),
        };
        // Through the ledger's one admission, so a host's call stops where any
        // call does in a crash test.
        self.ledger
            .admit_at(&mut AnsweringHost::new(host, None), made)
    }

    fn execute(
        &self,
        host: &mut dyn Host,
        admitted: AdmittedCall,
    ) -> Result<ExecutedCall, RuntimeError> {
        self.ledger
            .execute_admitted(&mut AnsweringHost::new(host, None), admitted)
    }

    fn conclude(&mut self, executed: ExecutedCall) -> Result<TurnCallResult, RuntimeError> {
        self.ledger.conclude(executed)
    }

    fn settle(&mut self, host: &mut dyn Host, index: u32) -> Result<TurnCallResult, RuntimeError> {
        self.ledger.further(host, index)
    }
}

/// A recorded request as the host protocol carries it.
pub(super) fn resolution_request(
    request: &PendingRequest,
) -> Result<ResolutionRequest, RuntimeError> {
    serde_json::to_value(&request.value)
        .and_then(serde_json::from_value)
        .map_err(|source| RuntimeError::json("reading a pending request", source))
}

fn reason(text: String) -> NonEmptyString {
    NonEmptyString::new(text).unwrap_or_else(|| "the call gave no reason".into())
}

fn label(target: &CallTarget) -> String {
    match target {
        CallTarget::Tool { tool } => format!("tool {tool}"),
        CallTarget::Operation {
            requirement,
            operation,
        } => format!("operation {requirement}/{operation}"),
        CallTarget::Skill {
            skill,
            method: Some(method),
            ..
        } => format!("skill {skill}#{method}"),
        CallTarget::Skill { skill, .. } => format!("skill {skill}"),
        CallTarget::Ask => "ask".to_owned(),
        CallTarget::Load => "load".to_owned(),
        CallTarget::Script => "script".to_owned(),
        CallTarget::Wait { .. } => "wait".to_owned(),
        CallTarget::Read { digest } => format!("read {digest}"),
    }
}

/// Refuse a call's field its tool doesn't offer, saying where it goes: a
/// field of one of the tool's objects, as `purpose` is `act`'s, is given
/// inside it, whether it was given at the top or inside another of them; any
/// other by the fields the tool takes. One of the tool's objects given as
/// text is refused with the shape it takes.
fn offered_fields(schema: &JsonObject, input: &JsonObject) -> Result<(), String> {
    let Some(JsonValue::Object(properties)) = schema.get("properties") else {
        return Ok(());
    };
    misplaced_within(properties, input)?;
    let Some(field) = input.keys().find(|field| !properties.contains_key(*field)) else {
        return Ok(());
    };
    let within = properties
        .iter()
        .filter(|(_, schema)| match schema {
            JsonValue::Object(schema) => matches!(
                schema.get("properties"),
                Some(JsonValue::Object(inner)) if inner.contains_key(field)
            ),
            _ => false,
        })
        .map(|(name, _)| format!("{name}.{field}"))
        .collect::<Vec<_>>();
    let listed = |names: &[String], joined: &str| match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} {joined} {last}", rest.join(", ")),
    };
    Err(match within.as_slice() {
        [] if properties.is_empty() => {
            format!("this call takes no fields: call it again with none, leaving out {field}")
        }
        [] => format!(
            "this call takes {}, not {field}",
            listed(&properties.keys().cloned().collect::<Vec<_>>(), "and")
        ),
        [one] => format!(
            "{field} is {}'s: give it as {one}",
            one.split_once('.')
                .map_or(one.as_str(), |(object, _)| object)
        ),
        several => format!(
            "{field} goes inside the one it's for: give it as {}",
            listed(several, "or")
        ),
    })
}

/// A field given inside one of the call's objects that belongs to another,
/// as `purpose` given in `input` is `act`'s, and an object given as text.
fn misplaced_within(properties: &JsonObject, input: &JsonObject) -> Result<(), String> {
    let inner = |schema: &JsonValue| match schema {
        JsonValue::Object(schema) => match schema.get("properties") {
            Some(JsonValue::Object(inner)) => Some(inner.clone()),
            _ => None,
        },
        _ => None,
    };
    for (name, given) in input {
        let Some(declared) = properties.get(name) else {
            continue;
        };
        let Some(own) = inner(declared) else {
            continue;
        };
        match given {
            JsonValue::String(_) => {
                let required = match declared {
                    JsonValue::Object(schema) => match schema.get("required") {
                        Some(JsonValue::Array(names)) => names
                            .iter()
                            .filter_map(JsonValue::as_str)
                            .map(str::to_owned)
                            .collect::<Vec<_>>(),
                        _ => Vec::new(),
                    },
                    _ => Vec::new(),
                };
                let shown = if required.is_empty() {
                    own.keys().cloned().collect::<Vec<_>>()
                } else {
                    required
                };
                let fields = shown
                    .iter()
                    .map(|field| format!("\"{field}\": ..."))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(format!(
                    "{name} is an object, not text: give it as {{{fields}}}"
                ));
            }
            JsonValue::Object(given) => {
                for field in given.keys().filter(|field| !own.contains_key(*field)) {
                    let homes = properties
                        .iter()
                        .filter(|(other, schema)| {
                            *other != name
                                && inner(schema).is_some_and(|inner| inner.contains_key(field))
                        })
                        .map(|(other, _)| other.clone())
                        .collect::<Vec<_>>();
                    if let [home] = homes.as_slice() {
                        return Err(format!(
                            "{field} is {home}'s, not {name}'s: give it as {home}.{field}"
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn is_control(connector: &str, spec: &ConnectorOperation) -> bool {
    connector == runx_parser::CONTROL_CONNECTOR
        && matches!(spec.implementation, Some(Implementation::Control(_)))
}

fn command_act(operation: &str) -> CallAct {
    CallAct {
        form: runx_contracts::ActForm::default(),
        purpose: NonEmptyString::from(format!("Run the workspace command {operation}")),
        reason: None,
        target: None,
        decision: None,
        previous: None,
    }
}

/// An operation's tool: the call fields the turn accepts, with the
/// operation's own input schema when one connector serves it. `described`
/// holds each connector the call may choose, with its declaration of the
/// operation.
pub(super) fn operation_descriptor(
    allowed: &AllowedOperation,
    declared: &ConnectorRequirement,
    connectors: &[String],
    described: &[(String, runx_contracts::connector::ConnectorOperation)],
) -> Result<TurnTool, RuntimeError> {
    let describing =
        |message: String| RuntimeError::effect_state("describing an operation", message);
    if let [(id, spec)] = described
        && !declared.slot()
        && is_control(id, spec)
    {
        return Ok(offered(
            &format!("{}__{}", allowed.requirement, allowed.operation),
            format!("{id}/{}: {}", allowed.operation, spec.description),
            spec.input_schema
                .clone()
                .unwrap_or_else(|| object_schema([], &[])),
            CallTarget::Operation {
                requirement: allowed.requirement.clone(),
                operation: allowed.operation.clone(),
            },
            spec.verb == runx_contracts::connector::OperationVerb::Read,
        ));
    }
    let needs_key = described.iter().any(|(_, op)| op.requires_request_key());
    let amount = described
        .iter()
        .any(|(_, operation)| operation.amount.requires_amount());
    let input = match described {
        [(_, operation)] => operation.input_schema.clone().map_or_else(
            || JsonValue::Object(object_schema([], &[])),
            JsonValue::Object,
        ),
        _ => JsonValue::Object(JsonObject::from([(
            "type".to_owned(),
            JsonValue::String("object".to_owned()),
        )])),
    };
    let mut properties = vec![("input", input)];
    let mut required = vec!["input"];
    if needs_key {
        properties.push(("idempotency_key", string_schema()));
        required.push("idempotency_key");
    }
    if amount {
        properties.push((
            "amount",
            JsonValue::Object(object_schema(
                [
                    (
                        "units",
                        JsonValue::Object(JsonObject::from([
                            ("type".to_owned(), JsonValue::String("integer".to_owned())),
                            ("minimum".to_owned(), JsonValue::Number(0_u64.into())),
                        ])),
                    ),
                    ("unit", string_schema()),
                ],
                &["units", "unit"],
            )),
        ));
        required.push("amount");
    }
    // The act the call performs, as the agent states it: why it is made.
    let act = JsonValue::from_serialize(&runx_contracts::CallAct::stated_schema())
        .map_err(|error| describing(error.to_string()))?;
    properties.push(("act", act));
    if declared.choose.is_some() {
        properties.push((
            "connector",
            JsonValue::Object(JsonObject::from([(
                "enum".to_owned(),
                JsonValue::Array(connectors.iter().cloned().map(JsonValue::String).collect()),
            )])),
        ));
        required.push("connector");
    }
    let mut input_schema = object_schema([], &required);
    input_schema.insert(
        "properties".to_owned(),
        JsonValue::Object(
            properties
                .into_iter()
                .map(|(name, schema)| (name.to_owned(), schema))
                .collect(),
        ),
    );
    let description = described
        .iter()
        .map(|(id, operation)| format!("{id}/{}: {}", allowed.operation, operation.description))
        .collect::<Vec<_>>()
        .join("; ");
    let description = if needs_key {
        format!(
            "{description} Put idempotency_key beside input at the top level. Reuse the key when retrying."
        )
    } else {
        description
    };
    // A call that may choose its connector reads only where each it may
    // choose does.
    let reads = described
        .iter()
        .all(|(_, operation)| operation.verb == runx_contracts::connector::OperationVerb::Read);
    Ok(offered(
        &format!("{}__{}", allowed.requirement, allowed.operation),
        description,
        input_schema,
        CallTarget::Operation {
            requirement: allowed.requirement.clone(),
            operation: allowed.operation.clone(),
        },
        reads,
    ))
}

/// A child skill's tool: its method's purpose (else the skill's description)
/// and its method's inputs, beside the act a skill call states.
pub(super) fn skill_descriptor(
    name: &str,
    skill_description: Option<String>,
    method: &runx_parser::SkillMethodDefinition,
    target: CallTarget,
) -> Result<TurnTool, RuntimeError> {
    let describing =
        |message: String| RuntimeError::effect_state("describing a child skill", message);
    let description = method
        .description
        .clone()
        .or(skill_description)
        .unwrap_or_else(|| format!("Run the {} skill.", method.name));
    let mut input_schema = runx_contracts::call_input_schema(&method.inputs)
        .map_err(|error| describing(error.to_string()))?;
    if let Some(JsonValue::Object(properties)) = input_schema.get_mut("properties") {
        properties.insert(
            "act".to_owned(),
            JsonValue::from_serialize(&CallAct::stated_schema())
                .map_err(|error| describing(error.to_string()))?,
        );
    }
    Ok(offered(name, description, input_schema, target, false))
}

/// What a load call names: `{skill, method?}` or `{connector}`.
fn load_target(input: &JsonObject) -> Result<LoadTarget, String> {
    let text = |field: &str| -> Result<Option<String>, String> {
        input
            .get(field)
            .map(|value| {
                value
                    .as_str()
                    .filter(|text| !text.trim().is_empty())
                    .map(ToOwned::to_owned)
                    .ok_or_else(|| format!("a load's {field} is a non-empty string"))
            })
            .transpose()
    };
    if let Some(field) = input
        .keys()
        .find(|field| !["skill", "method", "connector"].contains(&field.as_str()))
    {
        return Err(format!(
            "a load takes skill and method, or connector, not {field}"
        ));
    }
    match (text("skill")?, text("method")?, text("connector")?) {
        (Some(skill), method, None) => Ok(LoadTarget::Skill { skill, method }),
        (None, None, Some(name)) => Ok(LoadTarget::Connector { name }),
        _ => {
            Err("a load names a skill, with its method if it wants one, or a connector".to_owned())
        }
    }
}

/// The name a package with no registry record goes by. A bundled skill goes
/// by its own name, `runx/<name>`, wherever its home keeps the copy, a home
/// inside the workspace too. Any other goes by its directory in the
/// workspace, as a load names it; or, outside the workspace, where no load
/// reaches, by the name its step calls it by, or, called by a path, its
/// directory's own name. Never where runx keeps it.
fn unregistered_package_name(
    directory: &Path,
    paths: &crate::paths::RunxPaths,
    reference: &str,
    identity: Option<&crate::identity::PackageIdentity>,
) -> Result<String, String> {
    if let Some(crate::identity::PackageIdentity::Bundled { name }) = identity {
        return Ok(name.clone());
    }
    let workspace = std::fs::canonicalize(paths.workspace()).ok();
    match workspace.and_then(|workspace| {
        directory
            .strip_prefix(workspace)
            .ok()
            .map(Path::to_path_buf)
    }) {
        Some(relative) => Ok(relative.to_string_lossy().into_owned()),
        None if !names_a_place(reference) => Ok(reference.to_owned()),
        None => directory
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .ok_or_else(|| format!("{} names no package", directory.display())),
    }
}

/// The name a package's method is offered by, whether the turn's step calls
/// it or the turn loads it, so one method has one name:
/// `skill__<package>__<method>`, or `skill__<package>` for a call that names
/// no method. The package is its registry name, without its version, or its
/// directory in the workspace, without `skills/`.
pub(super) fn package_tool_name(package: &str, method: Option<&str>) -> String {
    let name = package.split_once('@').map_or(package, |(name, _)| name);
    let name = name.strip_prefix("skills/").unwrap_or(name);
    match method {
        Some(method) => format!("skill__{name}__{method}"),
        None => format!("skill__{name}"),
    }
}

/// A load's input: a skill with an optional method, or a connector by
/// name.
fn load_schema() -> Result<JsonObject, RuntimeError> {
    let text = serde_json::json!({"type": "string", "minLength": 1});
    serde_json::from_value(serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "skill": text,
            "method": text,
            "connector": text,
        },
        "oneOf": [
            {"required": ["skill"], "not": {"required": ["connector"]}},
            {"required": ["connector"], "not": {"anyOf": [{"required": ["skill"]}, {"required": ["method"]}]}},
        ],
    }))
    .map_err(|source| RuntimeError::json("describing a load", source))
}

/// The name runx calls `target` by, the call's real name, which a script
/// makes it by and a manual writes: a named tool's,
/// `<connector>/<operation>`, or `<skill>[#<method>]`. None for a call a
/// script doesn't make, and for a skill named by where it lies, which would
/// mean another package wherever the script is kept.
pub(crate) fn script_name(target: &CallTarget) -> Option<String> {
    match target {
        // A loaded local target is already workspace-relative. Its ./
        // prefix also disambiguates colliding offers in scripted_name.
        CallTarget::Skill {
            skill,
            method: Some(method),
            bound: Some(_),
        } if skill.as_str().starts_with("./") => {
            Some(format!("{}#{method}", skill.as_str().strip_prefix("./")?))
        }
        CallTarget::Skill { skill, .. } if names_a_place(skill.as_str()) => None,
        CallTarget::Tool { tool } => Some(tool.as_str().to_owned()),
        CallTarget::Operation {
            requirement,
            operation,
        } => Some(format!("{requirement}/{operation}")),
        CallTarget::Skill {
            skill,
            method: Some(method),
            ..
        } => Some(format!("{skill}#{method}")),
        CallTarget::Skill { skill, .. } => Some(skill.as_str().to_owned()),
        _ => None,
    }
}

/// Whether a skill reference names its package by where it lies, a path,
/// which means another package from anywhere else.
fn names_a_place(skill: &str) -> bool {
    matches!(skill, "." | "..")
        || skill.starts_with("./")
        || skill.starts_with("../")
        || skill.starts_with('/')
}

/// The script call a turn offers: one module that makes the turn's calls by
/// their real names, `scriptable` pairing each with the name it's offered
/// under here.
fn script_tool(scriptable: &[(String, &str)]) -> Result<TurnTool, RuntimeError> {
    let schema = serde_json::from_value(serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "source": {"type": "string", "minLength": 1},
            "inputs": {"type": "object"},
            "from": {"anyOf": [{"type": "object"}, {"type": "string", "pattern": "^\\$input(?:\\.|$)"}]},
        },
        "required": ["source"],
    }))
    .map_err(|source| RuntimeError::json("describing a script", source))?;
    let calls = scriptable
        .iter()
        .map(|(name, offered)| format!("{name} ({offered})"))
        .collect::<Vec<_>>()
        .join(", ");
    Ok(offered(
        "script",
        format!(
            "Run a JavaScript module you write, in one call, when ordering, fan-out, repetition or reuse helps: {{source, inputs?}}. To take data from the turn without copying it, use from instead of inputs, e.g. from: \"$input\" for all inputs or from: {{item: \"$input.item\"}} for a named selection. Its default export, `export default async function (ctx, inputs) {{ ... }}`, is called with `inputs`, and the object it returns is this call's result; one that throws, or returns anything else, fails the call. It makes this turn's calls by their real names, each admitted, approved and recorded as this turn's own: `ctx.tool(name, input)` for a tool, `ctx.operation(\"<connector>/<operation>\", input)`, `ctx.skill(\"<skill>#<method>\", input)`, each returning a promise of its result that rejects with the reason one is refused or fails. Its calls, by real name with the name offered here: {calls}. `ctx.now()` is the time. The module imports nothing and has no I/O of its own."
        ),
        schema,
        CallTarget::Script,
        false,
    ))
}

/// One call a turn offers, named for MCP, its input schema one its model can
/// read cold. `reads` says it only reads.
fn offered(
    name: &str,
    description: String,
    input_schema: JsonObject,
    target: CallTarget,
    reads: bool,
) -> TurnTool {
    TurnTool {
        name: mcp_name(name).into(),
        description: NonEmptyString::new(description).unwrap_or_else(|| label(&target).into()),
        target,
        input_schema: crate::answer_schema::self_contained(input_schema),
        reads,
    }
}

/// A call on an existing requirement is checked against that original
/// declaration. Loading a connector cannot extend or shadow its calls.
pub(super) fn additional_tools(tools: &mut Vec<TurnTool>, declared: impl Fn(&str) -> bool) {
    tools.retain(|tool|!matches!(&tool.target,CallTarget::Operation{requirement,..} if declared(requirement.as_str())));
}

/// Give each tool a distinct name, clear of the host's controls: a repeat
/// takes the first free `_<n>` suffix, shortening the name to keep it within
/// the grammar.
pub(super) fn distinct_names<'a>(
    tools: impl IntoIterator<Item = &'a mut TurnTool>,
    reserved: &[String],
) {
    let mut seen = std::collections::BTreeSet::from([
        TURN_STATUS_TOOL.to_owned(),
        TURN_READ_TOOL.to_owned(),
        TURN_COMPLETE_TOOL.to_owned(),
        TURN_FORWARD_TOOL.to_owned(),
    ]);
    seen.extend(reserved.iter().cloned());
    for tool in tools {
        let base = tool.name.as_str().to_owned();
        let mut suffix = 1;
        while !seen.insert(tool.name.as_str().to_owned()) {
            suffix += 1;
            let tail = format!("_{suffix}");
            let head = base.get(..base.len().min(MCP_NAME_BYTES - tail.len()));
            tool.name = format!("{}{tail}", head.unwrap_or_default()).into();
        }
    }
}

/// The longest MCP tool name.
const MCP_NAME_BYTES: usize = 64;

/// A name in the MCP tool-name grammar: `[A-Za-z0-9_-]`, at most 64 bytes.
fn mcp_name(raw: &str) -> String {
    let name = raw
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    name.get(..name.len().min(MCP_NAME_BYTES))
        .unwrap_or(&name)
        .to_owned()
}

/// An ask's input: its reason, or its questions.
fn ask_schema() -> Result<JsonObject, RuntimeError> {
    let text = serde_json::json!({"type": "string", "minLength": 1});
    serde_json::from_value(serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "reason": text,
            "questions": {
                "type": "array",
                "minItems": 1,
                "maxItems": 3,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["id", "prompt"],
                    "properties": {
                        "id": text,
                        "prompt": text,
                        "options": {
                            "type": "array",
                            "maxItems": super::step_handlers::MOST_OPTIONS,
                            "items": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["label"],
                                "properties": {"label": text, "detail": {"type": "string"}},
                            },
                        },
                        "free_text": {"type": "boolean"},
                        "required": {"type": "boolean"},
                    },
                },
            },
        },
        "anyOf": [{"required": ["reason"]}, {"required": ["questions"]}],
    }))
    .map_err(|source| RuntimeError::json("describing an ask", source))
}

fn string_schema() -> JsonValue {
    JsonValue::Object(JsonObject::from([
        ("type".to_owned(), JsonValue::String("string".to_owned())),
        ("minLength".to_owned(), JsonValue::Number(1_u64.into())),
    ]))
}

fn object_schema<const N: usize>(
    properties: [(&str, JsonValue); N],
    required: &[&str],
) -> JsonObject {
    JsonObject::from([
        ("type".to_owned(), JsonValue::String("object".to_owned())),
        ("additionalProperties".to_owned(), JsonValue::Bool(false)),
        (
            "properties".to_owned(),
            JsonValue::Object(
                properties
                    .into_iter()
                    .map(|(name, schema)| (name.to_owned(), schema))
                    .collect(),
            ),
        ),
        (
            "required".to_owned(),
            JsonValue::Array(
                required
                    .iter()
                    .map(|name| JsonValue::String((*name).to_owned()))
                    .collect(),
            ),
        ),
    ])
}

fn pending_request(request: &ResolutionRequest) -> Result<PendingRequest, RuntimeError> {
    let value = serde_json::to_value(request)
        .and_then(serde_json::from_value::<JsonValue>)
        .map_err(|source| RuntimeError::json("encoding a pending request", source))?;
    let id = match request {
        ResolutionRequest::Input { id, .. }
        | ResolutionRequest::Approval { id, .. }
        | ResolutionRequest::Turn { id, .. }
        | ResolutionRequest::Retry { id, .. }
        | ResolutionRequest::Purchase { id, .. }
        | ResolutionRequest::Setup { id, .. }
        | ResolutionRequest::Wait { id, .. } => id.to_string(),
    };
    Ok(PendingRequest {
        id,
        value,
        digest: request_digest(request)?,
        changes: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approval_wait(id: &str, changes: bool) -> Result<PendingRequest, String> {
        Ok(PendingRequest {
            id: id.to_owned(),
            value: serde_json::from_value(serde_json::json!({"kind": "approval", "id": id}))
                .map_err(|error| error.to_string())?,
            digest: "sha256:wait".to_owned(),
            changes,
        })
    }

    #[test]
    fn a_bound_local_method_has_the_same_script_name_across_upgrades() {
        for reference in ["./runx/local-example", "runx/local-example"] {
            let target = CallTarget::Skill {
                skill: reference.into(),
                method: Some("work".into()),
                bound: Some(runx_contracts::BoundClosure {
                    package_digest: "sha256:source".into(),
                    closure_digest: "sha256:tree".into(),
                }),
            };
            assert_eq!(
                super::script_name(&target).as_deref(),
                Some("runx/local-example#work")
            );
        }
    }

    #[test]
    fn only_an_agents_own_unclaimed_call_takes_changes_and_only_where_its_wait_did()
    -> Result<(), String> {
        let write = CallTarget::Tool {
            tool: "fs.write".into(),
        };
        let wait = approval_wait("answer/0/tool", false)?;
        // A fresh approval of the agent's own tool call takes them; a
        // script's, or a skill's, doesn't.
        assert!(takes_changes(Maker::Agent, &write, &wait, None));
        assert!(!takes_changes(Maker::Script, &write, &wait, None));
        let skill = CallTarget::Skill {
            skill: "../note".into(),
            method: None,
            bound: None,
        };
        assert!(!takes_changes(Maker::Agent, &skill, &wait, None));
        // A call claimed before may have run: the approval its retry asks
        // takes none, and once recorded so, it never takes them.
        let claimed = CallOutcome::Claimed(approval_wait("answer/0/retry", false)?);
        assert!(!takes_changes(Maker::Agent, &write, &wait, Some(&claimed)));
        let refused = CallOutcome::Pending(approval_wait("answer/0/tool", false)?);
        assert!(!takes_changes(Maker::Agent, &write, &wait, Some(&refused)));
        let took = CallOutcome::Pending(approval_wait("answer/0/tool", true)?);
        assert!(takes_changes(Maker::Agent, &write, &wait, Some(&took)));
        // A no's changes stand only where the wait it answered took them.
        assert!(asked_where_taken(Maker::Agent, Some(&took)));
        assert!(!asked_where_taken(Maker::Agent, Some(&refused)));
        assert!(!asked_where_taken(Maker::Agent, None));
        assert!(!asked_where_taken(Maker::Script, Some(&took)));
        Ok(())
    }

    fn tool(name: &str) -> TurnTool {
        offered(
            name,
            "a tool".to_owned(),
            JsonObject::new(),
            CallTarget::Ask,
            false,
        )
    }

    /// A bundled skill's tool is named by its package wherever its home
    /// keeps the copy, a home inside the workspace too: never by a path or a
    /// digest, which change with every release. A workspace's own skill
    /// goes by its directory there.
    #[test]
    fn a_bundled_skills_tool_is_named_by_its_package_not_where_it_is_kept()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let workspace = std::fs::canonicalize(temp.path())?;
        let env = std::collections::BTreeMap::from([
            ("RUNX_CWD".to_owned(), workspace.display().to_string()),
            (
                "RUNX_HOME".to_owned(),
                workspace.join(".home").display().to_string(),
            ),
        ]);
        let paths = crate::paths::RunxPaths::resolve(&env, &workspace);
        let kept = paths
            .bundled_skills()
            .join("memory")
            .join("sha-611042d6ce82");
        let own = workspace.join("skills").join("notes");
        for directory in [&kept, &own] {
            std::fs::create_dir_all(directory)?;
        }
        let tool = |directory: &Path, reference: &str, method: &str| {
            let bundle = (directory == kept).then(|| crate::identity::PackageIdentity::Bundled {
                name: "runx/memory".to_owned(),
            });
            unregistered_package_name(directory, &paths, reference, bundle.as_ref())
                .map(|package| mcp_name(&package_tool_name(&package, Some(method))))
        };
        assert_eq!(
            tool(&kept, "runx/memory", "disable")?,
            "skill__runx_memory__disable"
        );
        assert_eq!(tool(&own, "./skills/notes", "add")?, "skill__notes__add");
        Ok(())
    }

    #[test]
    fn names_stay_distinct_and_within_the_grammar() {
        let long = "x".repeat(80);
        let mut tools = [
            tool(&long),
            tool(&long),
            tool(&long),
            tool("a.b"),
            tool("a_b"),
            tool("turn.status"),
        ];
        distinct_names(&mut tools, &[]);
        let names = tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names[0], "x".repeat(64));
        assert_eq!(names[1], format!("{}_2", "x".repeat(62)));
        assert_eq!(names[2], format!("{}_3", "x".repeat(62)));
        assert_eq!(&names[3..], ["a_b", "a_b_2", "turn_status_2"]);
        assert!(names.iter().all(|name| name.len() <= MCP_NAME_BYTES));
    }

    /// qwen3-8b called `loop.list`, which takes nothing, with `{"_":
    /// "runx/loop.list"}` (walked 25 November); the refusal names that it
    /// takes nothing and what to do, so the model calls it again.
    #[test]
    fn a_field_given_to_a_call_that_takes_none_is_refused_saying_so()
    -> Result<(), Box<dyn std::error::Error>> {
        let schema: JsonObject = serde_json::from_value(serde_json::json!(
            {"type": "object", "properties": {}, "additionalProperties": false}
        ))?;
        let given: JsonObject = serde_json::from_value(serde_json::json!({"_": "runx/loop.list"}))?;
        assert_eq!(
            offered_fields(&schema, &given).err().as_deref(),
            Some("this call takes no fields: call it again with none, leaving out _")
        );
        assert!(offered_fields(&schema, &JsonObject::new()).is_ok());
        Ok(())
    }
}
