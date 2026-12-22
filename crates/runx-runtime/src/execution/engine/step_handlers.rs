// Step handlers implement the concrete approval, agent, nested-workflow, tool,
// and sub-skill acts behind the typed dispatch boundary.

mod host_resolution;
mod load;
mod output;
mod script;
mod verdict;

pub use load::{StatedTrust, state_trust};

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Instant;

use output::{build_ephemeral_step_output, build_step_output_projection, contract_output_claim};

use runx_contracts::{
    ApprovalGate, ArtifactLabels, CallAct, ContextEntry, ExecutionEvent, JsonObject, JsonValue,
    ProvenanceEntry, Receipt, Reference, ResolutionRequest, ResolutionResponse, RunOutcome,
};
use runx_core::state_machine::StepAdmissionWitness;
use runx_parser::{AskGate, AskReason, OutputArtifacts, StepKind, ToolTarget, WorkflowStep};

use self::host_resolution::resolve_step_approval;
pub(super) use self::load::resolve_loaded;
use self::verdict::Evaluating;
use super::super::skill_context::load_context_skills_for;
use super::super::workflow::{
    LoadedStepSkill, StepSkillLoadOptions, bind_run_inputs, load_step_skill,
};
use super::admission::{
    EffectReceiptContext, Prepared, StepAuthorityContext, enforce_step_authority_admission,
    finalize_effect_output_before_success, persist_effect_state_for_step, prepare_effect_execution,
    prepare_effect_output_before_gate,
};
use super::turn::{OpenTurn, TurnScope};
use super::{
    Runtime, StepRun, WorkflowRun, workflow_run_ephemeral_result, workflow_run_result_artifacts,
    workflow_run_skill_output,
};
use crate::RuntimeError;
use crate::adapter::{
    BorrowedSkillAdapter, EphemeralValue, Executable, InvocationDiagnostics, InvocationOutput,
    SkillAdapter, SkillInvocation,
};
use crate::agent_contract::agent_contract_checks_with_artifacts;
use crate::agent_invocation::turn_resolution_request;
use crate::approval::ApprovalResolution;
use crate::effects::EffectStepRequest;
use crate::effects::ResolvedEffectTarget;
use crate::execution::outcome::agent_answer_outcome_or_completed;
use crate::execution::output_projection::{StepOutputProjection, project_step_claim};
use crate::host::Host;
use crate::observations::ContractChecks;
use crate::output_contract::method_contract_checks;
use crate::receipts::{RuntimeReceiptSignaturePolicy, StepSeal, StepSealEnding, seal_step};
use crate::services::merge_inferred_tool_roots;
use crate::workspace_lock::LockMode;

struct RegularSkillStepOutput {
    output: InvocationOutput,
    projection: StepOutputProjection,
    ephemeral_contract: JsonObject,
    receipt_lineage: StepReceiptLineage,
    /// What the step read beyond its inputs: a skill step, its child run.
    read: ArtifactLabels,
}

#[derive(Default)]
struct StepReceiptLineage {
    direct_children: Vec<Receipt>,
    descendants: Vec<Receipt>,
    /// The source run's receipt a reused call settled with.
    reused_from: Option<String>,
}

impl StepReceiptLineage {
    fn from_workflow(run: WorkflowRun) -> Self {
        let WorkflowRun { steps, receipt, .. } = run;
        let mut descendants = Vec::new();
        for mut step in steps {
            descendants.append(&mut step.nested_receipts);
            descendants.push(step.receipt);
        }
        Self {
            direct_children: vec![receipt],
            descendants,
            reused_from: None,
        }
    }

    /// A reused call's lineage: no child of its own, and the source run's
    /// receipt it settled with, which names that run and verifies on its own.
    fn reused(receipt_id: String) -> Self {
        Self {
            direct_children: Vec::new(),
            descendants: Vec::new(),
            reused_from: Some(receipt_id),
        }
    }

    /// An agent turn's lineage: each completed call's receipt is a child,
    /// in order, and the receipts it carried travel with the step.
    fn of_turn(calls: &[&StepRun]) -> Self {
        Self {
            direct_children: calls.iter().map(|call| call.receipt.clone()).collect(),
            descendants: calls
                .iter()
                .flat_map(|call| call.nested_receipts.iter().cloned())
                .collect(),
            reused_from: None,
        }
    }

    fn into_nested_receipts(mut self) -> Vec<Receipt> {
        self.descendants.append(&mut self.direct_children);
        self.descendants
    }
}

pub(super) struct StepRunRequest<'a, A> {
    pub(super) runtime: &'a Runtime<A>,
    pub(super) workflow_dir: &'a Path,
    pub(super) workflow_name: &'a str,
    pub(super) step: &'a WorkflowStep,
    pub(super) attempt: u32,
    pub(super) inputs: JsonObject,
    /// The act a skill step gives its child run, which the child reads as
    /// `$run.act`.
    pub(super) child_act: Option<CallAct>,
    pub(super) provenance: Vec<ProvenanceEntry>,
    pub(super) admission_refs: Vec<Reference>,
    /// The floor holds the step's write under `effects: ask`: its one gate
    /// carries that reason.
    pub(super) held_by_effects: bool,
    pub(super) host: &'a mut dyn Host,
    /// The context entries an agent step's `context.entries` reads from
    /// earlier steps, resolved where its inputs are.
    pub(super) context_entries: Vec<ContextEntry>,
    /// An ask's reason bound from an earlier step's output, as that output
    /// reads, resolved where its inputs are.
    pub(super) ask_reason: Option<String>,
    /// Where what the step is given may be shared: its inputs, the artifacts
    /// they name, and the earlier steps' outputs it binds.
    pub(super) given: ArtifactLabels,
    /// How a claimed step whose run stopped is taken further, when it is.
    pub(super) reconciliation: Option<crate::effects::Reconciliation>,
    /// The run's claim the step reaches the world under.
    pub(super) claim: Option<crate::execution::run_record::ClaimId>,
    /// The source a skill call that reused a result settles with, in place
    /// of the child run it would start (reuse, D32).
    pub(super) reused: Option<crate::execution::reuse::Source>,
    /// A turn's script call's script, which its script step runs in place of
    /// a package's module, over the turn's own calls.
    pub(super) script: Option<&'a super::turn::TurnScript>,
    /// Whether a skill step's caller makes it again as the person asks: a
    /// turn's agent's own skill call (control.md 5c).
    pub(super) caller_remakes: bool,
}

struct StepHandlerCtx<'a, A> {
    runtime: &'a Runtime<A>,
    workflow_dir: &'a Path,
    workflow_name: &'a str,
    step: &'a WorkflowStep,
    attempt: u32,
    inputs: JsonObject,
    child_act: Option<CallAct>,
    provenance: Vec<ProvenanceEntry>,
    admission_refs: Vec<Reference>,
    host: &'a mut dyn Host,
    authority: Option<StepAuthorityContext>,
    loaded_skill: Option<LoadedStepSkill>,
    context_entries: Vec<ContextEntry>,
    ask_reason: Option<String>,
    given: ArtifactLabels,
    reused: Option<crate::execution::reuse::Source>,
    script: Option<&'a super::turn::TurnScript>,
    /// The run's claim the step reaches the world under: a purchase's is the
    /// claim its attempt links to.
    claim: Option<crate::execution::run_record::ClaimId>,
    caller_remakes: bool,
}

struct RegularSkillSeal<'a, A> {
    runtime: &'a Runtime<A>,
    workflow_dir: &'a Path,
    workflow_name: &'a str,
    step: &'a WorkflowStep,
    attempt: u32,
    skill_name: String,
    /// The method the step ran, where it ran one: the step's own, or the
    /// one a skill step's child ran.
    method: Option<String>,
    authority: Option<&'a StepAuthorityContext>,
    admission_refs: Vec<Reference>,
    /// How the step closes when its output does not say: a skill step whose
    /// child stopped short closes as its child sealed.
    ending: Option<StepSealEnding>,
    /// Why a guard or an authority refused the step's child run, when one
    /// did.
    refusal: Option<JsonObject>,
    /// Why the person declined a gate that stopped the step's child run,
    /// when they did.
    declined: Option<crate::approval::No>,
}

pub(super) fn output_error(run: &StepRun) -> String {
    run_failure(run).to_string()
}

/// Why a step's run failed, as what decided it said it.
pub(super) fn run_failure(run: &StepRun) -> crate::Failure {
    run.outcome
        .failure(&run.skill)
        .unwrap_or_else(|| crate::Failure::new("runx", "the step failed and said nothing of why"))
}

// Function rationale: step execution is one linear admit/run/seal sequence; splitting
// it would scatter the ordering invariants between admission, invocation, and receipt sealing.
pub(super) fn run_step_with_inputs<A>(
    request: StepRunRequest<'_, A>,
) -> Result<StepRun, RuntimeError>
where
    A: SkillAdapter,
{
    run_step_with_optional_loaded_skill(request, None)
}

pub(super) fn run_step_with_loaded_skill_inputs<A>(
    request: StepRunRequest<'_, A>,
    loaded_skill: LoadedStepSkill,
) -> Result<StepRun, RuntimeError>
where
    A: SkillAdapter,
{
    run_step_with_optional_loaded_skill(request, Some(loaded_skill))
}

// Function rationale: this is the single routing point that preserves
// authority admission, effect preparation, and dispatch order.
fn run_step_with_optional_loaded_skill<A>(
    request: StepRunRequest<'_, A>,
    loaded_skill: Option<LoadedStepSkill>,
) -> Result<StepRun, RuntimeError>
where
    A: SkillAdapter,
{
    let StepRunRequest {
        runtime,
        workflow_dir,
        workflow_name,
        step,
        attempt,
        inputs,
        child_act,
        provenance,
        admission_refs,
        held_by_effects,
        host,
        context_entries,
        ask_reason,
        given,
        reconciliation,
        claim,
        reused,
        script,
        caller_remakes,
    } = request;
    // What the step was given, as reuse compares it (D32).
    let input_digest = super::input_digest::of(
        step,
        &super::input_digest::Given {
            inputs: &inputs,
            act: child_act.as_ref(),
            context: &context_entries,
            ask_reason: ask_reason.as_deref(),
        },
        &runtime.options.env,
        workflow_dir,
    );
    // An operation call is admitted against the packages it calls from.
    let chain = if step.operation().is_some() {
        runtime.options.chain_at(workflow_dir)?
    } else {
        Vec::new()
    };
    // A call the person approved as they revised it is admitted again as
    // they changed it, once, and runs as that: their revision is its
    // approval (control.md §5).
    let mut inputs = inputs;
    let mut revision = None;
    let authority = loop {
        let effect_request = EffectStepRequest {
            step,
            target: ResolvedEffectTarget {
                tool: step.named_tool(),
            },
            inputs: &inputs,
            env: &runtime.options.env,
            workflow_dir,
            run_id: runtime.options.run.run_id(),
            run_authority: runtime.options.run_authority.as_ref(),
            held_by_effects,
            chain: &chain,
            clock: &runtime.options.clock,
            reconciliation,
            claim: claim
                .as_ref()
                .map(|claim| (claim, crate::kernel::claim_link::Role::Act)),
            revision: revision.as_ref(),
        };
        let authority = enforce_step_authority_admission(effect_request, &runtime.options.effects)?;
        match prepare_effect_execution(effect_request, authority, host, &runtime.options.effects)? {
            Prepared::Ready(authority) => break authority,
            Prepared::Revised {
                inputs: revised,
                revision: given,
            } if revision.is_none() => {
                inputs = revised;
                revision = Some(given);
            }
            Prepared::Revised { .. } => {
                return Err(RuntimeError::effect_state(
                    "admitting a revised call",
                    "its revision was asked to be revised again",
                ));
            }
        }
    };
    // Work that runs by itself holds a place in its root run's pool while it
    // runs, so the run's max_concurrency bounds its whole tree.
    let place = matches!(step.kind, StepKind::Tool(_) | StepKind::Operation(_))
        .then(|| runtime.options.enter_pool())
        .transpose()?;
    let mut run = run_registered_step(StepHandlerCtx {
        runtime,
        workflow_dir,
        workflow_name,
        step,
        attempt,
        inputs,
        child_act,
        provenance,
        admission_refs,
        host,
        authority,
        loaded_skill,
        context_entries,
        ask_reason,
        given,
        reused,
        script,
        claim,
        caller_remakes,
    })?;
    drop(place);
    // What the step made is labelled by everything it was given, everything
    // it read, and what it made, in every step kind alike.
    run.labels = ArtifactLabels::derived_from([
        &given,
        &run.labels,
        &runtime.local_artifacts.labels_of_fields(&run.contract),
    ]);
    run.input_digest = input_digest;
    Ok(run)
}

// A child skill always runs its method's workflow, nested under this step, with
// its declared inputs materialized from the step's.
fn run_loaded_skill_step<A>(
    skill: LoadedStepSkill,
    request: StepHandlerCtx<'_, A>,
) -> Result<StepRun, RuntimeError>
where
    A: SkillAdapter,
{
    let inputs = crate::input_contract::materialize_nested_method_inputs(
        &skill.method.inputs,
        &skill.method.input_constraints,
        &request.inputs,
    )
    .map_err(crate::input_contract::InputContractError::into_runtime_error)?;
    // A method the registry sells is bought from its seller, never run here.
    if let Some(paid) = paid_method(request.step, &skill) {
        // A purchase moves money at a provider, which `effects: none` never
        // lets a run do.
        if crate::kernel::authority::step_effects(
            request.runtime.options.run_authority.as_ref(),
            request.step,
        ) == runx_contracts::Effects::None
        {
            return Err(RuntimeError::AuthorityDenied {
                verb: runx_contracts::AuthorityVerb::Write,
                step_id: request.step.id.clone(),
                reason: format!(
                    "the run's effects are none, so it changes nothing: buying {}#{} is refused",
                    paid.skill_id, paid.method
                ),
            });
        }
        return run_purchase_step(paid, StepHandlerCtx { inputs, ..request });
    }
    let env = child_env(&request.runtime.options, &skill)?;
    crate::execution_environment::resolve_environment(&skill.environment, &env, &skill.directory)?;
    run_nested_workflow_skill_step(StepHandlerCtx { inputs, ..request }, skill, env)
}

/// The method `step` reaches through `skill`, when the registry sells it: the
/// call buys it, and is claimed as an act, never run as a child.
pub(super) fn paid_method(
    step: &WorkflowStep,
    skill: &LoadedStepSkill,
) -> Option<crate::kernel::purchase::PaidMethod> {
    step.skill().and_then(|target| {
        crate::kernel::purchase::PaidMethod::reached(
            &target.skill,
            skill
                .registry
                .as_ref()
                .map(|r| r.signed.version.as_str())
                .or(skill.version.as_deref()),
            &skill.method.name,
            skill.offer.as_ref(),
        )
    })
}

/// The environment the child run of `skill` runs in under `options`: its
/// parent's, with the tool roots its package infers. The child runs only
/// once the environment its package declares resolves in it.
pub(crate) fn child_env(
    options: &crate::execution::engine::RuntimeOptions,
    skill: &LoadedStepSkill,
) -> Result<BTreeMap<String, String>, RuntimeError> {
    let mut env = options.env.clone();
    if let Some(admitted) = skill.admitted.as_ref() {
        crate::execution::prepared_skill::PreparedContext::for_loaded_packages(&mut env, admitted)?;
    }
    merge_inferred_tool_roots(
        &mut env,
        &skill.directory,
        skill.admitted.as_ref().or(options.packages.as_ref()),
    );
    Ok(env)
}

/// A call that reaches a method the registry sells: the kernel buys it
/// (S10). The step's output is the purchase as its buyer reads it, and the
/// act settles with the step's receipt.
fn run_purchase_step<A>(
    paid: crate::kernel::purchase::PaidMethod,
    request: StepHandlerCtx<'_, A>,
) -> Result<StepRun, RuntimeError>
where
    A: SkillAdapter,
{
    use crate::kernel::purchase::{Bought, PurchaseCall};
    let StepHandlerCtx {
        runtime,
        workflow_dir,
        workflow_name,
        step,
        attempt,
        inputs,
        admission_refs,
        host,
        authority,
        claim,
        ..
    } = request;
    let started = Instant::now();
    let address = runtime.options.run.address(&step.id);
    let hosted = crate::kernel::operation::hosted::HostedClient::default();
    let bought = crate::kernel::purchase::buy(
        &PurchaseCall {
            paid: &paid,
            inputs: &inputs,
            run_id: runtime.options.run.run_id(),
            step_id: &step.id,
            address: &address,
            limit: runtime
                .options
                .run_authority
                .as_ref()
                .and_then(|authority| authority.max_spend_micro_usd),
            env: &runtime.options.env,
            cwd: workflow_dir,
            hosted: &hosted,
            clock: &runtime.options.clock,
            claim: claim.as_ref(),
            attempt,
        },
        host,
    )?;
    let projection = crate::adapter_pipeline::AdapterProjection::from_started(started);
    let observations = crate::observations::Observations::default();
    let mut admission_refs = admission_refs;
    let mut sealed = None;
    let (output, settlement) = match bought {
        Bought::Fulfilled {
            purchase,
            settlement,
        } => {
            // The purchase is the step's act, under the term the person's
            // decision issued, and that decision its evidence.
            let seal = settlement.seal(&purchase)?;
            admission_refs.extend(seal.evidence);
            sealed = Some((seal.call, seal.authority));
            let value = serde_json::to_value(&*purchase)
                .and_then(serde_json::from_value)
                .map_err(|source| RuntimeError::json("reporting the purchase", source))?;
            (
                projection.runtime_output(
                    crate::adapter::InvocationStatus::Success,
                    value,
                    None,
                    observations,
                ),
                Some(settlement),
            )
        }
        Bought::Refused { code, reason } => (
            projection.failure(
                crate::Failure::new("the provider", format!("{code}: {reason}")),
                observations,
            ),
            None,
        ),
    };
    let (call, sealed_authority) = sealed.map_or((None, None), |(call, authority)| {
        (Some(call), Some(authority))
    });
    let mut run = seal_effect_step(
        EffectStepSeal {
            runtime,
            workflow_dir,
            workflow_name,
            step,
            attempt,
            admission_refs,
            authority: authority.as_ref(),
            skill: paid.skill_id.clone(),
            call,
            sealed_authority,
        },
        output,
        None,
        None,
    )?;
    if let Some(settlement) = settlement {
        run.settlement = Some(settlement.sealed(run.receipt.id.as_str().to_owned()));
    }
    Ok(run)
}

fn run_nested_workflow_skill_step<A>(
    request: StepHandlerCtx<'_, A>,
    skill: LoadedStepSkill,
    env: std::collections::BTreeMap<String, String>,
) -> Result<StepRun, RuntimeError>
where
    A: SkillAdapter,
{
    let skill_name = skill.name.clone();
    let method = skill.method.name.clone();
    let admission_refs = request.admission_refs.clone();
    // A call that reused a result settles with its source's sealed run, and
    // starts no child.
    let reused_from = request
        .reused
        .as_ref()
        .map(|source| source.receipt_id.clone());
    let run = match &request.reused {
        Some(source) => reused_workflow_run(request.runtime, skill.method.workflow, source)?,
        None => {
            let options = &request.runtime.options;
            let (chain, inherits_context) =
                child_chain_at(options, request.workflow_dir, request.step, &skill)?;
            let current_context =
                child_context(options, inherits_context, &request.context_entries);
            let historical_context = if inherits_context {
                options.historical_context.clone()
            } else {
                Vec::new()
            };
            execute_nested_workflow(
                request.runtime,
                request.host,
                NestedWorkflow {
                    step: request.step,
                    skill: &skill_name,
                    method: &method,
                    workflow: skill.method.workflow,
                    inputs: &request.inputs,
                    act: request.child_act.as_ref(),
                    provenance: &request.provenance,
                    env,
                    skill_directory: &skill.directory,
                    admitted: skill.admitted.as_ref(),
                    chain,
                    current_context,
                    historical_context,
                    caller_remakes: request.caller_remakes,
                },
            )?
        }
    };
    // The step closes as its child sealed: a child that stopped short
    // stops its step with the same ending, carrying every receipt it made.
    let child_seal = &run.receipt.seal;
    let ending = (child_seal.outcome != RunOutcome::Completed).then_some(StepSealEnding {
        outcome: child_seal.outcome,
        reason: child_seal.reason,
    });
    let result = super::workflow_terminal_result(&run)?;
    let ephemeral_result = workflow_run_ephemeral_result(&run);
    let mut output = workflow_run_skill_output(&result, &run)?;
    // Its child's failure is said where the child said it, below this step.
    if let InvocationDiagnostics::Runtime {
        failure: Some(failure),
        ..
    } = &mut output.diagnostics
    {
        *failure = failure.clone().within(&request.step.id);
    }
    // The child run named the verdicts it returns as its own steps did.
    let mut projection = build_step_output_projection(
        request.step,
        &output,
        None,
        None,
        request.runtime.options.packets(request.workflow_dir),
        &Evaluating::Child,
    )?;
    adopt_nested_workflow_result(
        &result,
        &workflow_run_result_artifacts(&run),
        &mut projection,
    );
    let mut ephemeral_contract = JsonObject::new();
    if let JsonValue::Object(ephemeral) = ephemeral_result {
        ephemeral_contract.extend(ephemeral);
    }
    let effect_claim = contract_output_claim(&projection);
    prepare_effect_output_before_gate(
        request.step,
        request.authority.as_ref(),
        effect_claim,
        &mut output,
        &request.runtime.options.effects,
    )?;
    if output.succeeded() {
        // The packets the step declares are checked against the artifacts it
        // holds, as its parent adopted them; the parent declares them, so
        // they resolve from the parent's package.
        output.observations.contract = crate::output_contract::artifact_contract_checks(
            &projection.outputs,
            request.step.artifacts.as_ref(),
            request.runtime.options.packets(request.workflow_dir),
        )?;
    }
    let refusal = run.refusal.clone();
    let declined = run.declined.clone();
    let read = super::workflow_run_labels(&run);
    let receipt_lineage = match reused_from {
        Some(receipt_id) => StepReceiptLineage::reused(receipt_id),
        None => StepReceiptLineage::from_workflow(run),
    };
    seal_regular_skill_step(
        RegularSkillSeal {
            runtime: request.runtime,
            workflow_dir: request.workflow_dir,
            workflow_name: request.workflow_name,
            step: request.step,
            attempt: request.attempt,
            skill_name,
            method: Some(method),
            authority: request.authority.as_ref(),
            admission_refs,
            ending,
            refusal,
            declined,
        },
        RegularSkillStepOutput {
            output,
            projection,
            ephemeral_contract,
            receipt_lineage,
            read,
        },
    )
}

/// The sealed run of `source`, a run of `workflow` whose result a reused
/// call settles with, as its record holds it.
fn reused_workflow_run<A>(
    runtime: &Runtime<A>,
    workflow: runx_parser::Workflow,
    source: &crate::execution::reuse::Source,
) -> Result<WorkflowRun, RuntimeError> {
    let log = crate::execution::run_record::RunLog::open(
        std::sync::Arc::clone(runtime.options.run.store()),
        &source.run_id,
    )?;
    let record = log.load()?.ok_or_else(|| RuntimeError::EngineInvariant {
        context: "settling a reused call",
        message: format!("its source {} has no record", source.run_id),
    })?;
    let workflow = bind_run_inputs(
        workflow,
        &record.inputs,
        record.act.as_ref(),
        &source.run_id,
        crate::execution::workflow::RunPlace::of(&runtime.options),
    )?;
    let run = super::sealed_workflow_run(workflow, record, log.store())?;
    if run.receipt.id.as_str() != source.receipt_id {
        return Err(RuntimeError::EngineInvariant {
            context: "settling a reused call",
            message: format!(
                "its source {} sealed another receipt than the index names",
                source.run_id
            ),
        });
    }
    Ok(run)
}

/// A child skill's workflow and what it runs with.
struct NestedWorkflow<'a> {
    /// The parent step the child runs as.
    step: &'a WorkflowStep,
    /// The skill the child runs, by its name, and the method of it.
    skill: &'a str,
    method: &'a str,
    workflow: runx_parser::Workflow,
    inputs: &'a JsonObject,
    /// The act the parent step gives the child.
    act: Option<&'a CallAct>,
    /// The parent step's provenance, carried to the steps that receive the
    /// same inputs.
    provenance: &'a [ProvenanceEntry],
    env: BTreeMap<String, String>,
    skill_directory: &'a Path,
    /// The packages a load bound for the child, which it executes in place
    /// of its parent's.
    admitted: Option<&'a crate::skill_package::AdmittedPackages>,
    /// The child run's chain: its parent's, then the package the step
    /// reached.
    chain: Vec<crate::identity::ChainLink>,
    /// The context the child run starts with ([`child_context`]).
    current_context: Vec<ContextEntry>,
    historical_context: Vec<ContextEntry>,
    /// Whether its caller makes it again as the person asks.
    caller_remakes: bool,
}

/// The context a child run starts with (D31, D48): its parent's, when it
/// runs the same package, incorporated code included, so a host's context
/// stays within the package it was given to; and what its call passes it,
/// either way. A child of another package is given what a subagent is: its
/// inputs, what it's passed, and the instructions every turn reads.
pub(crate) fn child_context(
    options: &crate::execution::engine::RuntimeOptions,
    inherits_context: bool,
    passed: &[ContextEntry],
) -> Vec<ContextEntry> {
    let inherited = if inherits_context {
        options.current_context.as_slice()
    } else {
        &[]
    };
    let mut current = Vec::with_capacity(inherited.len() + passed.len());
    current.extend(inherited.iter().chain(passed).cloned());
    current
}

/// The chain of the child run `skill` starts from `step` in `workflow_dir`
/// under `options`, and whether the child's package inherits its parent's
/// context. Both decisions use the same resolved package identity.
pub(crate) fn child_chain_at(
    options: &crate::execution::engine::RuntimeOptions,
    workflow_dir: &Path,
    step: &WorkflowStep,
    skill: &LoadedStepSkill,
) -> Result<(Vec<crate::identity::ChainLink>, bool), RuntimeError> {
    let mut chain = options.chain_at(workflow_dir)?;
    let package = match &skill.admitted {
        Some(admitted) => admitted.get(&skill.directory)?,
        None => options.package(&skill.directory)?,
    };
    let reference = step
        .skill()
        .map_or_else(String::new, |target| target.skill.clone());
    let signed = skill.registry.as_ref().map(|registry| &registry.signed);
    let refused =
        |reason: String| crate::execution::engine::identity_refused(&skill.directory, &reason);
    // An explicit load carries its own verified package identity. A
    // directory can be loaded again after its owner or bytes changed.
    if let Some(admitted) = &skill.admitted {
        let identity = admitted
            .identity(&package.package_root)
            .ok_or_else(|| refused("loaded package has no admitted identity".into()))?;
        let link = crate::identity::ChainLink::of(identity, &package).map_err(refused)?;
        let inherits = chain
            .last()
            .is_none_or(|parent| parent.package == link.package);
        if chain.last() != Some(&link) {
            chain.push(link);
        }
        return Ok((chain, inherits));
    }
    let Some(parent) = chain.last() else {
        // A step no package runs reaches a package that binds by itself.
        let identity = match signed {
            Some(signed) => crate::identity::PackageIdentity::Signed(signed.clone()),
            None => crate::identity::skill_identity(&package, &options.env).map_err(refused)?,
        };
        return Ok((
            vec![crate::identity::ChainLink::of(&identity, &package).map_err(refused)?],
            true,
        ));
    };
    if package.package_root == parent.root && package.package.package_digest == parent.digest {
        return Ok((chain, true));
    }
    let link = parent
        .child(&reference, &package, signed, &options.env)
        .map_err(refused)?;
    let inherits_context = link.package == parent.package;
    chain.push(link);
    Ok((chain, inherits_context))
}

/// Run the child run a nested skill step runs as, or continue it from its
/// record. A child sealed before its parent step was recorded returns its
/// sealed run; a suspension inside it names the child run that holds it.
fn execute_nested_workflow<A>(
    runtime: &Runtime<A>,
    host: &mut dyn Host,
    nested: NestedWorkflow<'_>,
) -> Result<WorkflowRun, RuntimeError>
where
    A: SkillAdapter,
{
    let inherited =
        crate::execution::workflow::inherited_step_provenance(&nested.workflow, nested.provenance);
    let log = runtime.options.run.child(&nested.step.id)?;
    let workflow = bind_run_inputs(
        nested.workflow,
        nested.inputs,
        nested.act,
        log.run_id(),
        crate::execution::workflow::RunPlace::of(&runtime.options),
    )?;
    let recorded = log.load()?;
    if recorded.is_none()
        && let Some(reason) = super::child_depth_refusal(&runtime.options, &nested.step.id)
    {
        return Err(RuntimeError::AuthorityDenied {
            verb: runx_contracts::AuthorityVerb::Execute,
            step_id: nested.step.id.clone(),
            reason,
        });
    }
    let parent = &runtime.options;
    // A child holds what its parent step does, narrowed by its own method,
    // and a call's child the accounts setup chose for its declared call.
    let run_authority = crate::RunAuthority::of_child(
        crate::RunAuthority::for_call(
            parent.run_authority.clone(),
            parent.run.run_id(),
            nested.step,
        ),
        nested.step,
        &workflow,
    );
    let reach = run_authority
        .as_ref()
        .map_or_else(runx_contracts::Reach::default, |authority| authority.reach);
    let input_paths = match recorded.as_ref().map(|record| &record.origin) {
        Some(crate::execution::run_record::Origin::Child(started)) => started.input_paths.clone(),
        _ => parent.input_paths.for_child(nested.inputs),
    };
    // The package the child runs as, which the model it's worked on is
    // chosen by.
    let package = nested
        .chain
        .last()
        .map(|link| link.package.as_str().to_owned())
        .unwrap_or_else(|| nested.skill.to_owned());
    let child_options = super::RuntimeOptions {
        input_paths,
        current_context: nested.current_context,
        historical_context: nested.historical_context,
        chain: nested.chain,
        run_authority,
        env: nested.env,
        run: log.clone(),
        packages: nested.admitted.cloned().or_else(|| parent.packages.clone()),
        clock: parent.clock.clone(),
        receipt_signature: parent.receipt_signature.clone(),
        effects: parent.effects.clone(),
        call_stops: parent.call_stops.clone(),
        reads: parent.reads.clone(),
        rules: parent.rules.clone(),
        goal: parent.goal.clone(),
        workspace: parent.workspace.clone(),
        max_concurrency: parent.max_concurrency,
        max_receipts: parent.max_receipts,
        receipts: parent.receipts.clone(),
        pool: parent.pool.clone(),
        caller_remakes: nested.caller_remakes,
    };
    let child_adapter: Box<dyn SkillAdapter + '_> =
        Box::new(BorrowedSkillAdapter::new(&runtime.configured_adapter));
    let child_runtime = Runtime::with_native_services(
        child_adapter,
        child_options,
        runtime.javascript.clone(),
        runtime.local_artifacts.clone(),
    )
    .with_inherited_provenance(inherited);
    // What a child recorded is its root's tree's already, and a new child's
    // own receipt is taken from what's left before it starts.
    let key = super::receipt_budget::run_key(log.run_id());
    match &recorded {
        Some(record) => runtime
            .options
            .receipts
            .count(key, super::receipt_budget::recorded_receipts(record)),
        None => runtime.options.take_receipt(key, &nested.step.id)?,
    }
    // A child that sealed runs nothing again. Any other starts as any run
    // does, decided from its own method: its scripts' declared operations
    // admitted, and its worker, if it has one, started on the session it
    // shares with its parent.
    let start = if recorded
        .as_ref()
        .is_some_and(|record| record.sealed.is_some())
    {
        None
    } else {
        Some(crate::implementation::start(
            &child_runtime,
            nested.skill_directory,
            &workflow,
            crate::kernel::authority::step_effects(
                runtime.options.run_authority.as_ref(),
                nested.step,
            ) == runx_contracts::Effects::None,
        )?)
    };
    let runtime_alone = crate::implementation::runtime_alone();
    // Who works the child's turns, and on which model, is fixed as it
    // starts: every continuation reads its record, never today's setting
    // (surface.md section 4).
    let driver = match recorded.as_ref().map(|record| &record.origin) {
        Some(crate::execution::run_record::Origin::Child(started)) => {
            started.driver.map(|driver| crate::host::ChildDriver {
                driver,
                model: started.model.clone(),
            })
        }
        _ => host.child_driver(&package, nested.method)?,
    };
    let existing = log.start_child(crate::execution::run_record::ChildStart {
        existing: recorded.is_some(),
        parent: runtime.options.run.run_id(),
        step_id: &nested.step.id,
        skill: nested.skill,
        method: nested.method,
        inputs: nested.inputs,
        input_paths: &child_runtime.options().input_paths,
        act: nested.act,
        implementation: start
            .as_ref()
            .map_or(&runtime_alone, |start| &start.implementation),
        must_match: start.as_ref().is_some_and(|start| start.refusal.is_none()),
        reach,
        driver: driver.as_ref().map(|driver| driver.driver),
        model: driver
            .as_ref()
            .map_or_else(crate::ModelName::default, |driver| driver.model.clone()),
        created_at: &runtime.options.clock.now(),
    })?;
    if let Some(record) = existing.filter(|record| record.sealed.is_some()) {
        return super::sealed_workflow_run(workflow, record, log.store());
    }
    // Its driver works its turns, fresh or entered again, and never a
    // sibling's or its parent's.
    let parent = host.enter_child(driver, &package, nested.method);
    let ran = match start.and_then(|start| start.refusal) {
        Some(refusal) => Err(refusal),
        None => {
            child_runtime.run_workflow_with_host(nested.skill_directory, workflow.clone(), host)
        }
    };
    host.leave_child(parent);
    match ran {
        Ok(run) => {
            log.record_sealed(
                &run.receipt,
                None,
                run.stop.as_ref(),
                run.refusal.as_ref(),
                run.declined.as_ref(),
                None,
            )?;
            Ok(run)
        }
        Err(RuntimeError::ResolutionPending {
            step_id,
            reason,
            request,
            ..
        }) => Err(RuntimeError::ResolutionPending {
            step_id,
            reason,
            request,
            child: Some(log.run_id().to_owned()),
        }),
        // A child that stopped short seals as a run of it would, over every
        // step it ran, and its parent step closes over it. What leaves the
        // child open leaves its parent open.
        Err(error) => {
            let stopped = child_runtime.seal_stop(workflow, error, host)?;
            log.record_sealed(
                &stopped.run.receipt,
                Some(&stopped.result),
                stopped.run.stop.as_ref(),
                stopped.run.refusal.as_ref(),
                stopped.run.declined.as_ref(),
                None,
            )?;
            Ok(stopped.run)
        }
    }
}

/// A nested workflow exposes the same canonical public result that a top-level
/// workflow returns, and which of its outputs are artifacts. This keeps
/// composition and direct invocation on one output contract without
/// re-reading the nested workflow's diagnostic step state. The step holds
/// each artifact in its packet envelope again, as the record keeps every
/// packet, and every other output as it is.
fn adopt_nested_workflow_result(
    result: &JsonValue,
    artifacts: &BTreeSet<String>,
    projection: &mut StepOutputProjection,
) {
    let JsonValue::Object(result) = result else {
        return;
    };
    for (name, value) in result {
        if artifacts.contains(name) {
            projection.outputs.insert(
                name.clone(),
                crate::output_contract::data_envelope(value.clone()),
            );
            projection.artifact_outputs.insert(name.clone());
        } else {
            projection.outputs.insert(name.clone(), value.clone());
            projection.artifact_outputs.remove(name);
        }
    }
}

fn worker_stop_at(error: RuntimeError, run_id: &str, step_id: &str) -> RuntimeError {
    match error {
        RuntimeError::JavaScriptWorkerStopped if crate::interrupt::caller_cancelled() => {
            RuntimeError::Cancelled {
                step_id: step_id.to_owned(),
            }
        }
        RuntimeError::JavaScriptWorkerStopped => RuntimeError::Stopped {
            run_id: run_id.to_owned(),
            step_id: format!("step {step_id}"),
        },
        error => error,
    }
}

fn invoke_regular_skill_step<A>(
    runtime: &Runtime<A>,
    step: &WorkflowStep,
    invocation: SkillInvocation,
    extra_artifacts: Option<&OutputArtifacts>,
    authority: Option<&StepAuthorityContext>,
) -> Result<RegularSkillStepOutput, RuntimeError>
where
    A: SkillAdapter,
{
    let skill_name = invocation.skill_name.clone();
    let raw_output = invocation.outputs.clone();
    let skill_directory = invocation.skill_directory.clone();
    let mut output = if matches!(invocation.executable, Executable::Worker(_)) {
        // A worker runs the modules its run admitted.
        let package = runtime.options.package(&invocation.skill_directory)?;
        runtime
            .javascript
            .invoke_with_artifacts(
                invocation,
                &package,
                &runtime.local_artifacts,
                &runtime.options.input_paths,
            )
            .map_err(|error| worker_stop_at(error, runtime.options.run.run_id(), &step.id))?
    } else {
        if matches!(invocation.executable, Executable::Process(_)) {
            runtime
                .options
                .confirm_on_disk(&invocation.skill_directory, &step.id)?;
        }
        runtime.configured_adapter.invoke(invocation)?
    };
    let evaluator = || verdict::evaluator(runtime, &skill_directory, step);
    let evaluating = Evaluating::Step(&evaluator);
    let provisional_projection = build_step_output_projection(
        step,
        &output,
        raw_output.as_ref(),
        extra_artifacts,
        runtime.options.packets(&skill_directory),
        &evaluating,
    )?;
    let effect_claim = contract_output_claim(&provisional_projection);
    prepare_effect_output_before_gate(
        step,
        authority,
        effect_claim,
        &mut output,
        &runtime.options.effects,
    )?;
    // An effect may remove transient provider material before sealing. Rebuild
    // the projection so receipts, durable replay state, and downstream context
    // all observe the same public output.
    let projection = build_step_output_projection(
        step,
        &output,
        raw_output.as_ref(),
        extra_artifacts,
        runtime.options.packets(&skill_directory),
        &evaluating,
    )?;
    let ephemeral_contract =
        build_ephemeral_step_output(step, &output, raw_output.as_ref(), extra_artifacts);
    if output.succeeded() {
        output.observations.contract = method_contract_checks(
            &skill_name,
            &output.value,
            raw_output.as_ref(),
            step.artifacts.as_ref().or(extra_artifacts),
            runtime.options.packets(&skill_directory),
        )?;
    }
    Ok(RegularSkillStepOutput {
        output,
        projection,
        ephemeral_contract,
        receipt_lineage: StepReceiptLineage::default(),
        read: ArtifactLabels::CONFIGURED_MODEL,
    })
}

// Function rationale: sealing keeps the declared contract, effect evidence, and
// receipt construction consistent.
fn seal_regular_skill_step<A>(
    context: RegularSkillSeal<'_, A>,
    regular: RegularSkillStepOutput,
) -> Result<StepRun, RuntimeError>
where
    A: SkillAdapter,
{
    let RegularSkillStepOutput {
        mut output,
        projection,
        ephemeral_contract,
        receipt_lineage,
        read,
    } = regular;
    let effect_claim = contract_output_claim(&projection);
    let seal_authority = context
        .authority
        .map(|authority| authority.authority(&context.runtime.options.effects))
        .transpose()?
        .unwrap_or_default();
    let receipt = seal_executed_step(
        StepSeal {
            scope: context.runtime.scope(context.workflow_name),
            step_id: &context.step.id,
            attempt: context.attempt,
            output: &output,
            claim: &projection.outputs,
            created_at: &context.runtime.options.clock.now(),
            authority: seal_authority,
            call: None,
            admission_refs: context.admission_refs,
            child_receipts: &receipt_lineage.direct_children,
            descendant_receipts: &receipt_lineage.descendants,
            reused_from: receipt_lineage.reused_from.as_deref(),
            ending: context.ending,
        },
        context.runtime.options.signature_policy(),
    )?;
    finalize_effect_output_before_success(EffectReceiptContext {
        step: context.step,
        workflow_dir: context.workflow_dir,
        authority: context.authority,
        claim: effect_claim,
        output: &mut output,
        receipt: &receipt,
        env: &context.runtime.options.env,
        signature_policy: context.runtime.options.signature_policy(),
        effects: &context.runtime.options.effects,
    })
    .map_err(|source| RuntimeError::engine("finalizing a sealed provider effect", source))?;
    let settlement = persist_effect_state_for_step(EffectReceiptContext {
        step: context.step,
        workflow_dir: context.workflow_dir,
        authority: context.authority,
        claim: effect_claim,
        output: &mut output,
        receipt: &receipt,
        env: &context.runtime.options.env,
        signature_policy: context.runtime.options.signature_policy(),
        effects: &context.runtime.options.effects,
    })
    .map_err(|source| RuntimeError::engine("persisting a sealed provider effect", source))?;
    // The authority witness is sealed centrally in run_registered_step; the seal
    // path records a neutral witness and uses `authority` only for effect output
    // finalization above.
    let admission_witness =
        StepAdmissionWitness::local_runtime(&context.step.id, receipt.id.as_str());
    Ok(StepRun {
        step_id: context.step.id.clone(),
        attempt: context.attempt,
        skill: context.skill_name,
        method: context.method,
        contract: projection.outputs,
        artifact_outputs: projection.artifact_outputs,
        ephemeral_contract: EphemeralValue::from_value(JsonValue::Object(ephemeral_contract)),
        outcome: output.into(),
        usage: None,
        receipt,
        nested_receipts: receipt_lineage.into_nested_receipts(),
        recorded_nested: Vec::new(),
        refusal: context.refusal,
        declined: context.declined,
        failure: None,
        admission_witness,
        settlement,
        labels: read,
        input_digest: None,
        operation_read_identity: None,
    })
}

fn loaded_skill_or_load(
    loaded_skill: Option<LoadedStepSkill>,
    options: &super::RuntimeOptions,
    workflow_dir: &Path,
    step: &WorkflowStep,
) -> Result<LoadedStepSkill, RuntimeError> {
    loaded_skill.map_or_else(
        || load_step_skill(workflow_dir, step, StepSkillLoadOptions::of_run(options)),
        Ok,
    )
}

/// The child method a skill step names, if any.
fn step_method(step: &WorkflowStep) -> Option<String> {
    step.skill().and_then(|target| target.method.clone())
}

fn run_registered_step<A>(request: StepHandlerCtx<'_, A>) -> Result<StepRun, RuntimeError>
where
    A: SkillAdapter,
{
    // Every registered step is admitted centrally (enforce_step_authority_admission,
    // upstream) and sealed centrally here: this is the single place a step's
    // admission witness records which authority admitted the act, or falls back to a
    // local-runtime witness when none was admitted. Handlers produce the output and
    // receipt; they never set the authority witness, so a new step type cannot
    // regress the uniform-governance invariant. See `docs/governance-invariant.md`
    // for the full admit -> credentials -> execution -> seal contract.
    let step = request.step;
    let authority = request.authority.clone();
    let mut run = match &step.kind {
        StepKind::Ask(ask) => run_approval_step(request, ask)?,
        StepKind::Agent(_) => run_agent_task(request)?,
        StepKind::Tool(ToolTarget::Named(_)) => run_tool_step(request)?,
        StepKind::Tool(ToolTarget::Worker(_) | ToolTarget::Process(_)) => {
            run_executable_tool_step(request)?
        }
        StepKind::Operation(_) => run_operation_step(request)?,
        StepKind::Skill(_) => run_subskill_step(request)?,
        StepKind::Load(load) => load::run_load_step(request, load)?,
        StepKind::Script(script) => script::run_script_step(request, script)?,
    };
    run.admission_witness =
        step_admission_witness(&step.id, run.receipt.id.as_str(), authority.as_ref());
    Ok(run)
}

fn run_subskill_step<A>(mut request: StepHandlerCtx<'_, A>) -> Result<StepRun, RuntimeError>
where
    A: SkillAdapter,
{
    let skill = loaded_skill_or_load(
        request.loaded_skill.take(),
        &request.runtime.options,
        request.workflow_dir,
        request.step,
    )?;
    run_loaded_skill_step(skill, request)
}

// A worker or process tool step runs through the shared projection and
// sealing path; its contract is the step's own outputs and artifacts.
fn run_executable_tool_step<A>(request: StepHandlerCtx<'_, A>) -> Result<StepRun, RuntimeError>
where
    A: SkillAdapter,
{
    let StepHandlerCtx {
        runtime,
        workflow_dir,
        workflow_name,
        step,
        attempt,
        inputs,
        child_act: _,
        ask_reason: _,
        provenance,
        host: _,
        authority,
        loaded_skill: _,
        admission_refs,
        context_entries: _,
        given: _,
        reused: _,
        script: _,
        claim: _,
        caller_remakes: _,
    } = request;
    let executable = match &step.kind {
        StepKind::Tool(ToolTarget::Worker(worker)) => Executable::Worker(worker.clone()),
        StepKind::Tool(ToolTarget::Process(process)) => Executable::Process(process.clone()),
        _ => {
            return Err(RuntimeError::step_failed(
                step.id.clone(),
                "not a worker or process tool step".to_owned(),
            ));
        }
    };
    let environment = step_environment(&executable);
    // A process step can change anything and states no precondition, so it
    // holds the workspace's lock alone, and a runx it starts joins it. A
    // worker has no I/O, and takes nothing.
    let lock = match matches!(executable, Executable::Process(_)) {
        true => Some(
            runtime
                .options
                .workspace_lock(workflow_dir, LockMode::Alone)?,
        ),
        false => None,
    };
    let invocation = SkillInvocation {
        reach: crate::kernel::authority::step_reach(runtime.options.run_authority.as_ref(), step),
        historical_context: Vec::new(),
        skill_name: step.id.clone(),
        step_id: Some(step.id.clone()),
        executable,
        outputs: step.outputs.clone(),
        environment,
        artifacts: step.artifacts.clone(),
        inputs,
        resolved_inputs: JsonObject::new(),
        current_context: Vec::new(),
        provenance,
        skill_directory: workflow_dir.to_path_buf(),
        env: lock.as_ref().map_or_else(
            || runtime.options.env.clone(),
            |lock| lock.environment(&runtime.options.env),
        ),
        credential_delivery: crate::credentials::CredentialDelivery::none(),
    };
    let regular = invoke_regular_skill_step(runtime, step, invocation, None, authority.as_ref())?;
    drop(lock);
    seal_regular_skill_step(
        RegularSkillSeal {
            runtime,
            workflow_dir,
            workflow_name,
            step,
            attempt,
            skill_name: step.id.clone(),
            method: step_method(step),
            authority: authority.as_ref(),
            admission_refs,
            ending: None,
            refusal: None,
            declined: None,
        },
        regular,
    )
}

// The close for a turn: a resolved host response becomes the step's
// output, projection, and sealed receipt.
struct TurnStepSeal<'a> {
    workflow_dir: &'a Path,
    workflow_name: &'a str,
    step: &'a WorkflowStep,
    attempt: u32,
    skill_name: String,
    response: ResolutionResponse,
    extra_outputs: Option<&'a JsonObject>,
    extra_artifacts: Option<&'a OutputArtifacts>,
    contract_checks: ContractChecks,
    /// The turn's completed calls, in order.
    calls: Vec<&'a StepRun>,
    /// Where the context entries the turn was given may be shared.
    context: ArtifactLabels,
}

fn seal_turn_step<A>(
    runtime: &Runtime<A>,
    request: TurnStepSeal<'_>,
) -> Result<StepRun, RuntimeError> {
    let TurnStepSeal {
        workflow_dir,
        workflow_name,
        step,
        attempt,
        skill_name,
        response,
        extra_outputs,
        extra_artifacts,
        contract_checks,
        calls,
        context,
    } = request;
    // The answer is made from what the turn was given and what its calls
    // returned.
    let read = ArtifactLabels::derived_from(
        calls
            .iter()
            .map(|call| call.labels)
            .chain([context])
            .collect::<Vec<_>>()
            .iter(),
    );
    let outcome = agent_answer_outcome_value(step, &response.payload)?;
    // What its turn used, as the answer states it: the step's record holds
    // it as a failed turn's does.
    let usage = crate::execution::outcome::stated_usage(&response.payload)
        .map_err(|reason| RuntimeError::ContinuationRejected { reason })?;
    // The turn's receipt names each call the agent made, in order.
    let lineage = StepReceiptLineage::of_turn(&calls);
    // The answer was verified against its output contract whatever ending it
    // claims, so an act that declines or defers still returns its outputs. An
    // act that failed has no result.
    let projection = if outcome == RunOutcome::Failed {
        project_step_claim(JsonObject::new(), None)
    } else {
        let answer = InvocationOutput::runtime_success(response.payload.clone(), 0);
        build_step_output_projection(
            step,
            &answer,
            extra_outputs,
            extra_artifacts,
            runtime.options.packets(workflow_dir),
            &Evaluating::Step(&|| verdict::evaluator(runtime, workflow_dir, step)),
        )?
    };
    let mut output = agent_task_output(response, &outcome)?;
    output.observations.contract = contract_checks;
    let receipt = seal_executed_step(
        StepSeal {
            scope: runtime.scope(workflow_name),
            step_id: &step.id,
            attempt,
            output: &output,
            claim: &projection.outputs,
            created_at: &runtime.options.clock.now(),
            authority: crate::receipts::SealAuthority::default(),
            call: None,
            admission_refs: Vec::new(),
            child_receipts: &lineage.direct_children,
            descendant_receipts: &lineage.descendants,
            reused_from: None,
            ending: Some(StepSealEnding {
                outcome,
                reason: None,
            }),
        },
        runtime.options.signature_policy(),
    )?;
    let admission_witness = StepAdmissionWitness::local_runtime(&step.id, receipt.id.as_str());
    Ok(StepRun {
        step_id: step.id.clone(),
        attempt,
        skill: skill_name,
        method: step_method(step),
        contract: projection.outputs,
        artifact_outputs: projection.artifact_outputs,
        ephemeral_contract: EphemeralValue::default(),
        outcome: output.into(),
        usage,
        receipt,
        nested_receipts: lineage.into_nested_receipts(),
        recorded_nested: Vec::new(),
        refusal: None,
        declined: None,
        failure: None,
        admission_witness,
        settlement: None,
        labels: read,
        input_digest: None,
        operation_read_identity: None,
    })
}

/// What an agent step asks its host from: the run that asks and what the
/// step is given.
pub(crate) struct TurnAsk<'a> {
    pub step: &'a WorkflowStep,
    pub workflow_dir: &'a Path,
    /// The authority of the run that asks, its environment and the context
    /// its caller supplied.
    pub run_authority: Option<&'a crate::RunAuthority>,
    pub env: &'a BTreeMap<String, String>,
    pub current_context: &'a [ContextEntry],
    pub historical_context: &'a [ContextEntry],
    /// The person's standing rules where the run works, read as its root
    /// started (memory-scope.md).
    pub rules: &'a [ContextEntry],
    /// Why its run exists, read as its root started (`run_goal`).
    pub goal: Option<&'a ContextEntry>,
    /// When its run was admitted, which dates the act's context skills.
    pub admitted_at: &'a str,
    /// The package its run admitted, whose manual instructs the act.
    pub package: &'a crate::LoadedSkillPackage,
    pub packages: Option<&'a crate::skill_package::AdmittedPackages>,
    /// The act its run was stated, which carries why the run exists.
    pub act: Option<&'a CallAct>,
    /// Where the request is addressed in its run.
    pub address: String,
    pub inputs: JsonObject,
    pub provenance: Vec<ProvenanceEntry>,
    /// The context entries its earlier steps produced.
    pub context_entries: Vec<ContextEntry>,
    /// How what it's given is labelled.
    pub given: &'a ArtifactLabels,
    /// Whether its host can say its model runs on this machine.
    pub reads_local_only: bool,
}

/// The turn an agent step asks its host, and how the context entries the
/// turn is given are labelled. A step given what's labelled `local_only` is
/// refused when its host can't say its model runs on this machine.
pub(crate) fn ask_turn(
    ask: TurnAsk<'_>,
) -> Result<(ResolutionRequest, ArtifactLabels), RuntimeError> {
    let TurnAsk {
        step,
        workflow_dir,
        run_authority,
        env,
        current_context,
        historical_context,
        rules,
        goal,
        admitted_at,
        package,
        packages,
        act,
        address,
        inputs,
        provenance,
        mut context_entries,
        given,
        reads_local_only,
    } = ask;
    let StepKind::Agent(agent) = &step.kind else {
        return Err(RuntimeError::step_failed(
            step.id.clone(),
            "not an agent step".to_owned(),
        ));
    };
    let executable = Executable::Agent(agent.clone());
    let environment = step_environment(&executable);
    let mut invocation = SkillInvocation {
        reach: crate::kernel::authority::step_reach(run_authority, step),
        historical_context: Vec::new(),
        skill_name: step.id.clone(),
        step_id: Some(step.id.clone()),
        executable,
        outputs: step.outputs.clone(),
        environment,
        artifacts: step.artifacts.clone(),
        inputs,
        resolved_inputs: JsonObject::new(),
        current_context: load_context_skills_for(
            &step.id,
            workflow_dir,
            &step.context_skills,
            env,
            admitted_at,
            Some(package),
            packages,
        )?,
        provenance,
        skill_directory: workflow_dir.to_path_buf(),
        env: env.clone(),
        credential_delivery: crate::credentials::CredentialDelivery::none(),
    };
    // The person's standing rules reach every turn, an isolated one's too,
    // as the instruction files do; a stream whose rules the turn's own step
    // recalled is given as that recall has it, which is newer, and shared as
    // the person's rules are, which `profile.sharing` says.
    let same = |entry: &ContextEntry, rule: &ContextEntry| {
        entry.r#type == rule.r#type
            && entry.labels.purpose == rule.labels.purpose
            && entry.origin.artifact_id == rule.origin.artifact_id
    };
    for entry in &mut context_entries {
        if rules.iter().any(|rule| {
            same(entry, rule) && rule.labels.sharing == runx_contracts::ContextSharing::LocalOnly
        }) {
            entry.labels.sharing = runx_contracts::ContextSharing::LocalOnly;
        }
    }
    let rules = rules
        .iter()
        .filter(|rule| !context_entries.iter().any(|entry| same(entry, rule)))
        .cloned()
        .collect::<Vec<_>>();
    // Its goal comes first, from runx alone: a step that hands a turn an
    // entry of the goal's type is refused, as its run's caller is.
    if let Some(entry) = context_entries.iter().find(|entry| {
        entry.r#type.as_str() == crate::execution::engine::turn::projection::brief::GOAL_TYPE
    }) {
        return Err(RuntimeError::step_failed(
            step.id.clone(),
            format!(
                "its context holds an entry of type {}, from {}, and that type is runx's own, for the run's goal",
                entry.r#type, entry.origin.artifact_id
            ),
        ));
    }
    invocation.current_context.splice(0..0, goal.cloned());
    invocation.current_context.extend(rules);
    // Selected entries belong to this step. By default a turn also receives
    // the run's current context (including its wake). An isolated turn gets
    // only its own selection, even when a wake contains several people's mail.
    invocation.current_context.extend(context_entries);
    if agent.context_inherit != Some(false) {
        invocation
            .current_context
            .extend(current_context.iter().cloned());
    }
    if agent.context_inherit == Some(true) {
        invocation.historical_context = historical_context.to_vec();
    }
    // A `local_only` entry never reaches a model that may run elsewhere: a
    // turn whose host can't say its model runs here is given none.
    if !reads_local_only {
        // Nor is what's labelled `local_only`: an artifact among its inputs,
        // or an earlier step's output made from one. An input isn't dropped,
        // since the act would then ask something else: the step is refused.
        if given.is_local_only() {
            return Err(RuntimeError::step_failed(step.id.clone(), "what it is given is labelled local_only, and its host can't say its model runs on this machine".to_owned()));
        }
        let shareable = |entry: &ContextEntry| {
            entry.labels.sharing != runx_contracts::ContextSharing::LocalOnly
        };
        // Its current context is what it needs, so a turn is refused one it
        // can't be given, never worked without it. What it may read besides
        // is left out.
        if let Some(entry) = invocation
            .current_context
            .iter()
            .find(|entry| !shareable(entry))
        {
            let rule = matches!(
                entry.labels.purpose,
                runx_contracts::ContextPurpose::Mandate | runx_contracts::ContextPurpose::Procedure
            ) && entry.labels.trust == runx_contracts::ContextTrust::PersonConfirmed;
            let next = if rule {
                "use a model served on this machine, or set profile.sharing to configured_model so the person's standing rules reach the configured model"
            } else {
                "use a model served on this machine, or leave the entry out of the turn's context"
            };
            return Err(RuntimeError::Failed(Box::new(
                crate::Failure::new(
                    "runx",
                    format!(
                        "its {} context entry is kept on this machine, and its host can't say its model runs here",
                        entry.r#type
                    ),
                )
                .at_step(&step.id)
                .next(next),
            )));
        }
        invocation.historical_context.retain(shareable);
    }
    // Where the entries the turn is given may be shared, as each says.
    let context = ArtifactLabels::derived_from(
        invocation
            .current_context
            .iter()
            .chain(&invocation.historical_context)
            .map(|entry| ArtifactLabels {
                sharing: entry.labels.sharing,
            })
            .collect::<Vec<_>>()
            .iter(),
    );
    let request = turn_resolution_request(&invocation, package, act, address)?;
    Ok((request, context))
}

// Function rationale: agent-task execution is one
// request/resolve/seal trust-boundary path.
fn run_agent_task<A>(request: StepHandlerCtx<'_, A>) -> Result<StepRun, RuntimeError>
where
    A: SkillAdapter,
{
    let StepHandlerCtx {
        runtime,
        workflow_dir,
        workflow_name,
        step,
        attempt,
        inputs,
        child_act: _,
        ask_reason: _,
        provenance,
        host,
        authority: _,
        loaded_skill: _,
        admission_refs: _,
        context_entries,
        given,
        reused: _,
        script: _,
        claim: _,
        caller_remakes: _,
    } = request;
    let StepKind::Agent(agent) = &step.kind else {
        return Err(RuntimeError::step_failed(
            step.id.clone(),
            "not an agent step".to_owned(),
        ));
    };
    // The act's context skills are dated by the run's admission, so the act
    // a step asks again when the run is driven again is the one it waits on.
    let admitted_at = match runtime.options.run.admitted_at()? {
        Some(admitted_at) => admitted_at,
        None => runtime.options.clock.now(),
    };
    let request_id = runtime.options.run.address(&step.id);
    // The act's instructions are the manual its run admitted.
    let package = runtime.options.package(workflow_dir)?;
    // The act carries why its run exists.
    let act = runtime.options.run.act()?;
    let (mut request, context) = ask_turn(TurnAsk {
        step,
        workflow_dir,
        run_authority: runtime.options.run_authority.as_ref(),
        env: &runtime.options.env,
        current_context: &runtime.options.current_context,
        historical_context: &runtime.options.historical_context,
        rules: &runtime.options.rules,
        goal: runtime.options.goal.as_ref(),
        admitted_at: &admitted_at,
        package: &package,
        packages: runtime.options.packages.as_ref(),
        act: act.as_ref(),
        address: request_id.clone(),
        inputs,
        provenance,
        context_entries,
        given: &given,
        reads_local_only: host.reads_local_only(),
    })?;
    if let Some(held) = runtime
        .options
        .run
        .with_record(|record| {
            let suspension = record.suspension.as_ref()?;
            match &suspension.hold {
                crate::execution::run_record::Hold::Request(held)
                    if suspension.step_id == step.id && held.id == request_id =>
                {
                    Some(held.clone())
                }
                _ => None,
            }
        })?
        .flatten()
    {
        super::steps::restore_turn_location(&held, &mut request)?;
    }
    host.report(ExecutionEvent::ResolutionRequested {
        message: format!("agent step '{}' requested resolution", step.id),
        data: Some(resolution_event_data(step, &request)?),
    })?;
    // The act's turn is open until it is answered; the host works it here,
    // in this step's own runtime.
    let mut turn = OpenTurn::open(
        TurnScope {
            runtime,
            workflow_dir,
            workflow_name,
            step_id: &step.id,
            attempt,
            allowance: &agent.allowance,
            connectors: &agent.connectors,
            effects: step.effects,
            reach: step.reach,
            reads_local_only: host.reads_local_only(),
            answers_each_call: host.answers_each_call(),
            given: ArtifactLabels::derived_from([&given, &context]),
        },
        &request,
    )?;
    host.drive_turn(&mut turn)?;
    let Some(mut response) = host.resolve(request.clone())? else {
        return Err(RuntimeError::ResolutionPending {
            step_id: step.id.clone(),
            reason: format!("turn {request_id} requires resolution"),
            request: Box::new(request.clone()),
            child: None,
        });
    };
    // runx states each field its model was never offered, as it can hold
    // only one value, and holds the answer in the order its contract writes
    // it, before the answer is checked.
    crate::agent_contract::fill_answer(
        &request,
        &mut response.payload,
        step.artifacts.as_ref(),
        runtime.options.packets(workflow_dir),
    )?;
    crate::agent_contract::in_written_order(&request, &mut response.payload);
    // A turn ends only once each of its calls has settled.
    if let Some(index) = turn.ledger().unsettled()? {
        return Err(RuntimeError::ContinuationRejected {
            reason: format!(
                "turn {request_id} ends only once each of its calls has settled, and call {index} has not; answer it once call {index} settles"
            ),
        });
    }
    // An answer that breaks the act's output contract is refused, not sealed:
    // the turn stays open for a corrected answer. An act that failed returns
    // no outputs to check; its step fails with its reason.
    let contract_checks =
        if agent_answer_outcome_value(step, &response.payload)? == RunOutcome::Failed {
            ContractChecks::default()
        } else {
            agent_contract_checks_with_artifacts(
                &request,
                &response.payload,
                step.artifacts.as_ref(),
                runtime.options.packets(workflow_dir),
            )
            .map_err(|error| match error {
                RuntimeError::Failed(failure) => RuntimeError::ContinuationRejected {
                    reason: format!(
                        "the answer to {request_id} breaks its output contract: {}",
                        failure.reason
                    ),
                },
                error => error,
            })?
        };
    seal_turn_step(
        runtime,
        TurnStepSeal {
            workflow_dir,
            workflow_name,
            step,
            attempt,
            skill_name: format!("agent:{}", agent.task),
            response,
            extra_outputs: None,
            extra_artifacts: None,
            contract_checks,
            calls: turn.ledger().completed()?,
            context,
        },
    )
}

fn step_environment(executable: &Executable) -> runx_contracts::EnvironmentRequirements {
    match executable {
        Executable::Worker(worker) => worker.environment.clone(),
        Executable::Process(process) => process.environment.clone(),
        Executable::Agent(_) => runx_contracts::EnvironmentRequirements::default(),
    }
}

// Function rationale: tool execution keeps lookup,
// invocation, and receipt sealing in one audited boundary.
fn run_tool_step<A>(request: StepHandlerCtx<'_, A>) -> Result<StepRun, RuntimeError>
where
    A: SkillAdapter,
{
    let StepHandlerCtx {
        runtime,
        workflow_dir,
        workflow_name,
        step,
        attempt,
        inputs,
        child_act: _,
        ask_reason: _,
        provenance: _,
        admission_refs,
        host: _,
        authority,
        loaded_skill: _,
        context_entries: _,
        given,
        reused: _,
        script: _,
        claim: _,
        caller_remakes: _,
    } = request;
    let tool = step.named_tool().ok_or_else(|| {
        RuntimeError::step_failed(step.id.clone(), "tool step missing tool name".to_owned())
    })?;
    let call = crate::tools::ToolCall::new(
        runtime.options.run.run_id(),
        &step.id,
        attempt,
        runtime.options.run_authority.as_ref(),
        given,
    );
    // A named tool resolves before it runs.
    let inspected = crate::tools::dispatch::inspect_tool(tool, &runtime.options, workflow_dir)
        .map_err(|error| error.at_workflow_step(&step.id))?;
    // A core tool that reads the workspace shares its lock, and one that
    // changes it holds it alone, a file change for its digest check and its
    // write. A tool runx runs as a process holds it alone for as long as it
    // runs, with a runx it starts joining it. Any other takes nothing.
    let mode = match crate::tools::native::is_core_tool(tool) {
        true => crate::tools::native::workspace_lock_mode(tool),
        false => (inspected.execution == "process").then_some(LockMode::Alone),
    };
    let lock = mode
        .map(|mode| runtime.options.workspace_lock(workflow_dir, mode))
        .transpose()?;
    let env = lock.as_ref().map_or_else(
        || runtime.options.env.clone(),
        |lock| lock.environment(&runtime.options.env),
    );
    let tool_request = crate::tools::dispatch::ToolDispatchRequest {
        owner: runtime.options.packages.as_ref(),
        input_paths: &runtime.options.input_paths,
        tool: Cow::Borrowed(tool),
        inputs: Cow::Owned(inputs),
        resolved_inputs: Cow::Owned(JsonObject::new()),
        env: &env,
        skill_directory: workflow_dir,
        credential_delivery: &crate::credentials::CredentialDelivery::none(),
        local_artifacts: &runtime.local_artifacts,
        skill_name: tool,
        allow_explicit_manifest_path: true,
        effect_admission: authority.as_ref().map(StepAuthorityContext::admission),
        reach: crate::kernel::authority::step_reach(runtime.options.run_authority.as_ref(), step),
        call: Some(&call),
    };
    // What the tool says it returns, so its outputs, and the artifact the
    // dispatcher folds into the claim (e.g. `digest_result`), are exposed at
    // the outer step, an artifact as `<step>.<output>.data`.
    let tool_result =
        crate::tools::dispatch::resolve_tool_result(&tool_request, &runtime.options.effects)?;
    let output = crate::tools::dispatch::dispatch_tool(
        tool_request,
        &runtime.options.effects,
        &runtime.options.clock.now(),
        Instant::now(),
    )?;
    drop(lock);
    seal_effect_step(
        EffectStepSeal {
            runtime,
            workflow_dir,
            workflow_name,
            step,
            attempt,
            admission_refs,
            authority: authority.as_ref(),
            skill: format!("tool:{tool}"),
            call: None,
            sealed_authority: None,
        },
        output,
        tool_result.outputs.as_ref(),
        tool_result.artifacts.as_ref(),
    )
}

/// What the native read `step` returns now, given `inputs` under `reach`
/// in an environment `env`, as its step's contract: its tool resolved, run
/// under the workspace's lock and projected as a tool step's is, with no
/// admission, record or receipt. Reuse compares it with what a source read
/// (reuse.md, check 3). A read that fails, or returns a verdict, is an
/// error.
pub(crate) fn read_now(
    options: &crate::execution::engine::RuntimeOptions,
    local_artifacts: &crate::services::LocalArtifactService,
    env: &BTreeMap<String, String>,
    workflow_dir: &Path,
    step: &WorkflowStep,
    reach: runx_contracts::Reach,
    input_paths: &crate::services::InputPaths,
) -> Result<JsonObject, RuntimeError> {
    let tool = step.named_tool().ok_or_else(|| {
        RuntimeError::step_failed(
            step.id.clone(),
            "only a tool step reads through a tool".to_owned(),
        )
    })?;
    let lock = crate::tools::native::workspace_lock_mode(tool)
        .map(|mode| options.workspace_lock(workflow_dir, mode))
        .transpose()?;
    let env = lock
        .as_ref()
        .map_or_else(|| env.clone(), |lock| lock.environment(env));
    let tool_request = crate::tools::dispatch::ToolDispatchRequest {
        owner: options.packages.as_ref(),
        input_paths,
        tool: Cow::Borrowed(tool),
        inputs: Cow::Borrowed(&step.inputs),
        resolved_inputs: Cow::Owned(JsonObject::new()),
        env: &env,
        skill_directory: workflow_dir,
        credential_delivery: &crate::credentials::CredentialDelivery::none(),
        local_artifacts,
        skill_name: tool,
        allow_explicit_manifest_path: true,
        effect_admission: None,
        reach,
        call: None,
    };
    let tool_result = crate::tools::dispatch::resolve_tool_result(&tool_request, &options.effects)?;
    let output = crate::tools::dispatch::dispatch_tool(
        tool_request,
        &options.effects,
        &options.clock.now(),
        Instant::now(),
    )?;
    drop(lock);
    if !output.succeeded() {
        return Err(RuntimeError::step_failed(
            step.id.clone(),
            output
                .failure_message()
                .unwrap_or_else(|| format!("{tool} failed")),
        ));
    }
    // A read names no verdict, so none is named here.
    let no_verdict = || {
        Err(RuntimeError::EngineInvariant {
            context: "reading again",
            message: "a read returned a verdict".to_owned(),
        })
    };
    build_step_output_projection(
        step,
        &output,
        tool_result.outputs.as_ref(),
        tool_result.artifacts.as_ref(),
        options.packets(workflow_dir),
        &Evaluating::Step(&no_verdict),
    )
    .map(|projection| projection.outputs)
}

/// Everything a step owned by an effect seals with.
struct EffectStepSeal<'a, A> {
    runtime: &'a Runtime<A>,
    workflow_dir: &'a Path,
    workflow_name: &'a str,
    step: &'a WorkflowStep,
    attempt: u32,
    admission_refs: Vec<Reference>,
    authority: Option<&'a StepAuthorityContext>,
    skill: String,
    /// The governed call an operation step made.
    call: Option<crate::receipts::SealedCall>,
    /// The authority a step seals that no effect admission names, as a
    /// purchase's term and the person's decision that issued it.
    sealed_authority: Option<crate::receipts::SealAuthority>,
}

/// Project, gate, seal, finalize and persist a step whose output an effect
/// produced: a tool step or an operation step.
fn seal_effect_step<A>(
    seal: EffectStepSeal<'_, A>,
    mut output: InvocationOutput,
    outputs: Option<&JsonObject>,
    artifacts: Option<&OutputArtifacts>,
) -> Result<StepRun, RuntimeError>
where
    A: SkillAdapter,
{
    let EffectStepSeal {
        runtime,
        workflow_dir,
        workflow_name,
        step,
        attempt,
        admission_refs,
        authority,
        skill,
        call,
        sealed_authority,
    } = seal;
    let evaluator = || verdict::evaluator(runtime, workflow_dir, step);
    let evaluating = Evaluating::Step(&evaluator);
    let provisional_projection = build_step_output_projection(
        step,
        &output,
        outputs,
        artifacts,
        runtime.options.packets(workflow_dir),
        &evaluating,
    )?;
    let provisional_claim = contract_output_claim(&provisional_projection);
    prepare_effect_output_before_gate(
        step,
        authority,
        provisional_claim,
        &mut output,
        &runtime.options.effects,
    )?;
    let projection = build_step_output_projection(
        step,
        &output,
        outputs,
        artifacts,
        runtime.options.packets(workflow_dir),
        &evaluating,
    )?;
    if output.succeeded() {
        // The packets the step declares, or else its tool's own, are checked
        // against the artifacts it holds, as any step's are.
        output.observations.contract.packet_schemas =
            crate::packet_validation::verify_declared_packets(
                &projection.outputs,
                step.artifacts.as_ref().or(artifacts),
                runtime.options.packets(workflow_dir),
            )?;
    }
    let ephemeral_contract = build_ephemeral_step_output(step, &output, None, artifacts);
    let effect_claim = contract_output_claim(&projection);
    let seal_authority = match sealed_authority {
        Some(sealed) => sealed,
        None => authority
            .map(|authority| authority.authority(&runtime.options.effects))
            .transpose()?
            .unwrap_or_default(),
    };
    let receipt = seal_executed_step(
        StepSeal {
            scope: runtime.scope(workflow_name),
            step_id: &step.id,
            attempt,
            output: &output,
            claim: effect_claim,
            created_at: &runtime.options.clock.now(),
            authority: seal_authority,
            call,
            admission_refs,
            child_receipts: &[],
            descendant_receipts: &[],
            reused_from: None,
            ending: None,
        },
        runtime.options.signature_policy(),
    )?;
    let mut settlement = None;
    for (persist, context) in [
        (false, "finalizing a sealed effect"),
        (true, "persisting a sealed effect"),
    ] {
        let request = EffectReceiptContext {
            step,
            workflow_dir,
            authority,
            claim: effect_claim,
            output: &mut output,
            receipt: &receipt,
            env: &runtime.options.env,
            signature_policy: runtime.options.signature_policy(),
            effects: &runtime.options.effects,
        };
        if persist {
            settlement = persist_effect_state_for_step(request)
                .map_err(|source| RuntimeError::engine(context, source))?;
        } else {
            finalize_effect_output_before_success(request)
                .map_err(|source| RuntimeError::engine(context, source))?;
        }
    }
    let admission_witness = StepAdmissionWitness::local_runtime(&step.id, receipt.id.as_str());
    Ok(StepRun {
        step_id: step.id.clone(),
        attempt,
        skill,
        method: step_method(step),
        contract: projection.outputs,
        artifact_outputs: projection.artifact_outputs,
        ephemeral_contract: EphemeralValue::from_value(JsonValue::Object(ephemeral_contract)),
        outcome: output.into(),
        usage: None,
        receipt,
        nested_receipts: Vec::new(),
        recorded_nested: Vec::new(),
        refusal: None,
        declined: None,
        failure: None,
        admission_witness,
        settlement,
        labels: runx_contracts::ArtifactLabels::CONFIGURED_MODEL,
        input_digest: None,
        operation_read_identity: None,
    })
}

/// The step's runtime, as the kernel's tools for `process` implementations:
/// the installed copy of the tool the connector ships, with the operation's
/// credential. It keeps what each run observed: where the process ran and
/// the credential it received, whatever the run returned.
struct StepTools<'a, A> {
    runtime: &'a Runtime<A>,
    workflow_dir: &'a Path,
    /// The run's environment, with the token of the workspace's lock when
    /// the step holds it alone.
    env: BTreeMap<String, String>,
    /// Where the step's tools may go.
    reach: runx_contracts::Reach,
    observed: std::cell::RefCell<crate::observations::Observations>,
}

impl<A> crate::kernel::operation::Tools for StepTools<'_, A>
where
    A: SkillAdapter,
{
    fn run(
        &self,
        tool: &str,
        manifest: &Path,
        inputs: JsonObject,
        delivery: &crate::credentials::CredentialDelivery,
    ) -> Result<runx_contracts::JsonValue, crate::kernel::operation::confirm::Unperformed> {
        let directory = manifest.parent().unwrap_or(self.workflow_dir);
        let output = crate::tools::dispatch::dispatch_connector_tool(
            manifest,
            &crate::tools::dispatch::ToolDispatchRequest {
                owner: None,
                input_paths: &crate::services::InputPaths::default(),
                tool: Cow::Borrowed(tool),
                inputs: Cow::Owned(inputs),
                resolved_inputs: Cow::Owned(JsonObject::new()),
                env: &self.env,
                skill_directory: directory,
                credential_delivery: delivery,
                local_artifacts: &self.runtime.local_artifacts,
                skill_name: tool,
                allow_explicit_manifest_path: false,
                effect_admission: None,
                reach: self.reach,
                call: None,
            },
            Instant::now(),
        )?;
        {
            let mut observed = self.observed.borrow_mut();
            if let Some(boundary) = output.observations.boundary() {
                observed.boundary = Some(boundary);
            }
            for credential in output.observations.credentials() {
                observed.record_credential(credential).map_err(|error| {
                    crate::kernel::operation::confirm::Unperformed::MaybeSent {
                        code: "observation_failed",
                        reason: error.to_string(),
                    }
                })?;
            }
        }
        crate::tools::dispatch::connector_tool_result(output)
    }
}

/// An operation step: the kernel executes the call its admission prepared,
/// and the step seals the `runx.provider.operation.v1` packet.
fn run_operation_step<A>(request: StepHandlerCtx<'_, A>) -> Result<StepRun, RuntimeError>
where
    A: SkillAdapter,
{
    let StepHandlerCtx {
        runtime,
        workflow_dir,
        workflow_name,
        step,
        attempt,
        admission_refs,
        authority,
        ..
    } = request;
    let authority = authority.ok_or_else(|| {
        RuntimeError::step_failed(
            step.id.clone(),
            "an operation step runs only after the kernel admits it".to_owned(),
        )
    })?;
    let context = authority
        .admission()
        .context::<crate::kernel::operation::OperationAdmission>()
        .ok_or_else(|| {
            RuntimeError::step_failed(
                step.id.clone(),
                "the step's admission is not an operation admission".to_owned(),
            )
        })?;
    // A call a process carries out takes the workspace's lock: alone for a
    // write, which can change anything and states no precondition, and
    // shared for a read, whose `read` verb is its author's promise that it
    // changes nothing, the promise `effects: none` runs it on (D33). Any
    // other call orders itself at its provider, and takes nothing.
    let lock = context
        .runs_a_process()
        .then(|| {
            runtime.options.workspace_lock(
                workflow_dir,
                if context.mutation() {
                    LockMode::Alone
                } else {
                    LockMode::Shared
                },
            )
        })
        .transpose()?;
    let tools = StepTools {
        runtime,
        workflow_dir,
        env: lock.as_ref().map_or_else(
            || runtime.options.env.clone(),
            |lock| lock.environment(&runtime.options.env),
        ),
        reach: crate::kernel::authority::step_reach(runtime.options.run_authority.as_ref(), step),
        observed: Default::default(),
    };
    let started = Instant::now();
    let mut dispatched = None;
    let outcome = crate::kernel::operation::execute(
        context,
        &step.id,
        &tools.env,
        workflow_dir,
        &tools,
        &mut dispatched,
    );
    drop(lock);
    // What the invocation was handed holds for a failed call as for one that
    // succeeded; a call refused before invocation observed neither.
    let mut observations = tools.observed.take();
    if let Some(dispatched) = dispatched {
        observations.boundary = Some(dispatched.boundary);
        if let Some(credential) = &dispatched.credential {
            observations.record_credential(credential)?;
        }
    }
    let mut effects = Vec::new();
    let mut operation_read_identity = None;
    let mut failure = None;
    let output = match outcome {
        Ok(outcome) => {
            effects = outcome.effects;
            operation_read_identity = outcome.read_identity;
            let mut output = crate::adapter_pipeline::AdapterProjection::from_started(started)
                .runtime_output(
                    crate::adapter::InvocationStatus::Success,
                    outcome.value,
                    None,
                    observations,
                );
            if let Some(ephemeral) = outcome.ephemeral {
                output.set_ephemeral(ephemeral);
            }
            output
        }
        Err(
            error @ (RuntimeError::ProviderEffectUnknown { .. }
            | RuntimeError::ProviderReadbackPending { .. }
            | RuntimeError::EffectState { .. }),
        ) => return Err(error),
        // runx refused the act before anything was sent, as a write whose
        // claim found its record moved: a refusal, as one at admission is,
        // so the step seals nothing.
        Err(error @ RuntimeError::AuthorityDenied { .. }) => return Err(error),
        // A definite failure keeps its record, which the run returns as the
        // call returned it.
        Err(error) => {
            let record = error.public_failure_projection();
            observations.failure = Some(record.clone());
            failure = Some(record);
            crate::adapter_pipeline::AdapterProjection::from_started(started)
                .failure(error.failure(), observations)
        }
    };
    let artifacts = crate::kernel::operation::packet_artifacts();
    let skill = context.skill_label();
    let call = context.sealed_call(
        effects,
        crate::execution::prepared_skill::prepared_context_ref(&runtime.options.env),
    )?;
    seal_effect_step(
        EffectStepSeal {
            runtime,
            workflow_dir,
            workflow_name,
            step,
            attempt,
            admission_refs,
            authority: Some(&authority),
            skill,
            call: Some(call),
            sealed_authority: None,
        },
        output,
        None,
        Some(&artifacts),
    )
    .map(|run| StepRun {
        operation_read_identity,
        failure,
        ..run
    })
}

fn agent_task_output(
    response: ResolutionResponse,
    outcome: &RunOutcome,
) -> Result<InvocationOutput, RuntimeError> {
    let succeeded = *outcome == RunOutcome::Completed;
    // A failure says why, in its ending_reason, and names a requirement its
    // agent harness couldn't meet.
    let answer = response.payload.as_object();
    let stated = answer
        .and_then(|answer| answer.get("ending_reason"))
        .and_then(JsonValue::as_str)
        .filter(|reason| !reason.trim().is_empty());
    let unsupported = answer
        .and_then(|answer| answer.get("unsupported_requirement"))
        .and_then(JsonValue::as_str);
    let reason = match (unsupported, stated) {
        (Some(requirement), Some(stated)) => {
            Some(format!("unsupported_requirement {requirement}: {stated}"))
        }
        (Some(requirement), None) => Some(format!("unsupported_requirement {requirement}")),
        (None, stated) => stated.map(str::to_owned),
    };
    Ok(if succeeded {
        InvocationOutput::runtime_success(response.payload, 0)
    } else {
        let said = match reason {
            Some(reason) => format!("the turn ended {}: {reason}", outcome.label()),
            None => format!("the turn ended {}", outcome.label()),
        };
        InvocationOutput::runtime_failure(
            response.payload,
            crate::Failure::new("its agent", said),
            0,
        )
    })
}

fn resolution_event_data(
    step: &WorkflowStep,
    request: &ResolutionRequest,
) -> Result<JsonValue, RuntimeError> {
    let request_value = serde_json::to_value(request)
        .and_then(serde_json::from_value)
        .map_err(|source| RuntimeError::json("serializing agent-task request", source))?;
    let mut data = JsonObject::new();
    data.insert("step_id".to_owned(), JsonValue::String(step.id.clone()));
    data.insert("request".to_owned(), request_value);
    Ok(JsonValue::Object(data))
}

fn agent_answer_outcome_value(
    step: &WorkflowStep,
    answer: &JsonValue,
) -> Result<RunOutcome, RuntimeError> {
    let outcome = agent_answer_outcome_or_completed(answer)
        .map_err(|error| RuntimeError::step_failed(step.id.clone(), format!("{error}")))?;
    if let StepKind::Agent(task) = &step.kind {
        crate::execution::outcome::check_turn_requirements(&task.requires, answer, outcome)
            .map_err(|reason| RuntimeError::step_failed(step.id.clone(), reason))?;
        crate::execution::outcome::stated_model(answer)
            .map_err(|reason| RuntimeError::step_failed(step.id.clone(), reason))?;
        crate::execution::outcome::stated_usage(answer)
            .map_err(|reason| RuntimeError::step_failed(step.id.clone(), reason))?;
        crate::execution::outcome::stated_host(answer)
            .map_err(|reason| RuntimeError::step_failed(step.id.clone(), reason))?;
    }
    Ok(outcome)
}

// Function rationale: an approval step resolves, projects,
// and seals one trust-boundary decision without exposing a partially built receipt.
fn run_approval_step<A>(
    request: StepHandlerCtx<'_, A>,
    ask: &AskGate,
) -> Result<StepRun, RuntimeError>
where
    A: SkillAdapter,
{
    let StepHandlerCtx {
        runtime,
        workflow_dir,
        workflow_name,
        step,
        attempt,
        inputs,
        host,
        ask_reason,
        ..
    } = request;
    if ask.gate_type.as_deref() == Some(QUESTIONS_GATE) {
        return run_question_step(runtime, workflow_name, step, ask, attempt, &inputs, host);
    }
    let reason = match (&ask.reason, ask_reason) {
        (AskReason::Text(text), _) => text.clone(),
        (AskReason::Step { .. }, Some(bound)) => bound,
        (AskReason::Step { .. }, None) => {
            return Err(RuntimeError::EngineInvariant {
                context: "running an ask",
                message: format!("{}'s bound reason was never read", step.id),
            });
        }
    };
    let mut gate = approval_gate(ask, &reason, &inputs);
    // A presented ask binds the exact inputs shown to the person. A plain
    // yes-or-no question still carries its reason.
    let payload = if ask.presents.is_some() {
        JsonValue::Object(inputs)
    } else {
        JsonValue::Object(JsonObject::from([(
            "reason".to_owned(),
            JsonValue::String(reason),
        )]))
    };
    crate::approval::carry_payload(
        &mut gate,
        payload,
        ask.presents.as_ref(),
        &crate::paths::RunxPaths::resolve(&runtime.options.env, workflow_dir).artifacts(),
        runtime.options.run.run_id(),
    )
    .map_err(|message| RuntimeError::effect_state("carrying an ask", message))?;
    // The request is the gate at its address, not the step: a caller's
    // approval names the gate.
    let request_id = runtime.options.run.address(gate.id.as_str());
    let resolution = completed_approval_resolution(
        step,
        &gate,
        &request_id,
        resolve_step_approval(step, host, request_id.clone(), gate.clone())?,
    )?;
    // Asked for changes, a run its caller makes again goes no further than
    // its ask: its caller makes it again with their words (control.md 5c).
    if runtime.options.caller_remakes
        && let ApprovalResolution::Declined {
            reason: Some(said),
            changes: true,
            ..
        } = &resolution
    {
        return Err(RuntimeError::Declined {
            step_id: step.id.clone(),
            no: crate::approval::No {
                said: Some(said.clone()),
                changes: true,
            },
            what: format!("the {} gate", gate.id.as_str()),
        });
    }
    let outputs = approval_outputs(step, &gate, &resolution)?;
    let output = InvocationOutput::runtime_success(JsonValue::Object(outputs.clone()), 0);
    let projection = project_step_claim(outputs, step.artifacts.as_ref());
    let receipt = seal_executed_step(
        StepSeal {
            scope: runtime.scope(workflow_name),
            step_id: &step.id,
            attempt,
            output: &output,
            claim: &projection.outputs,
            created_at: &runtime.options.clock.now(),
            authority: crate::receipts::SealAuthority::default(),
            call: None,
            admission_refs: Vec::new(),
            child_receipts: &[],
            descendant_receipts: &[],
            reused_from: None,
            ending: None,
        },
        runtime.options.signature_policy(),
    )?;
    let admission_witness = StepAdmissionWitness::local_runtime(&step.id, receipt.id.as_str());
    Ok(StepRun {
        step_id: step.id.clone(),
        attempt,
        skill: ASK_SKILL.to_owned(),
        method: step_method(step),
        contract: projection.outputs,
        artifact_outputs: projection.artifact_outputs,
        ephemeral_contract: EphemeralValue::default(),
        outcome: output.into(),
        usage: None,
        receipt,
        nested_receipts: Vec::new(),
        recorded_nested: Vec::new(),
        refusal: None,
        declined: None,
        failure: None,
        admission_witness,
        settlement: None,
        labels: runx_contracts::ArtifactLabels::CONFIGURED_MODEL,
        input_digest: None,
        operation_read_identity: None,
    })
}

/// The gate type of an ask that puts questions to the person.
pub(super) const QUESTIONS_GATE: &str = "questions";

/// What an ask step's run names as its skill: the person, asked at a gate.
pub(super) const ASK_SKILL: &str = "ask";

/// The most options a question offers: what a person reads at a glance, a
/// week's days among it.
pub(super) const MOST_OPTIONS: usize = 8;

/// The questions an ask carries, as the agent states them: one to three,
/// each `{id, prompt, options?: [{label, detail?}], free_text?, required?}`
/// with at most [`MOST_OPTIONS`] options, the recommended first, and free
/// text where it offers none.
pub(super) fn ask_questions(value: &JsonValue) -> Result<Vec<runx_contracts::Question>, String> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Asked {
        id: String,
        prompt: String,
        #[serde(default)]
        options: Vec<runx_contracts::QuestionOption>,
        #[serde(default)]
        free_text: bool,
        #[serde(default = "required_by_default")]
        required: bool,
    }
    fn required_by_default() -> bool {
        true
    }
    let asked: Vec<Asked> = value
        .clone()
        .deserialize_into()
        .map_err(|error| format!("questions are invalid: {error}"))?;
    if asked.is_empty() || asked.len() > 3 {
        return Err("an ask puts one to three questions".to_owned());
    }
    let mut ids = std::collections::BTreeSet::new();
    asked
        .into_iter()
        .map(|question| {
            let id = runx_contracts::schema::NonEmptyString::new(question.id.clone())
                .filter(|_| ids.insert(question.id.clone()))
                .ok_or_else(|| format!("question ids are distinct and named: {:?}", question.id))?;
            let prompt =
                runx_contracts::schema::NonEmptyString::new(question.prompt.trim().to_owned())
                    .ok_or_else(|| format!("question {id} has a prompt"))?;
            if question.options.len() > MOST_OPTIONS {
                // The refusal says the way on: a model that splits its
                // choices across questions asks the person to answer twice.
                return Err(format!(
                    "question {id} offers at most {MOST_OPTIONS} options: keep it one question, offer the likeliest and set free_text so any other answer is the person's own words, or offer none and let them write it"
                ));
            }
            let mut labels = std::collections::BTreeSet::new();
            if !question
                .options
                .iter()
                .all(|option| labels.insert(option.label.as_str().to_owned()))
            {
                return Err(format!("question {id}'s options are distinct"));
            }
            let free_text = question.free_text || question.options.is_empty();
            Ok(runx_contracts::Question {
                question_type: if question.options.is_empty() {
                    "text".into()
                } else {
                    "choice".into()
                },
                id,
                prompt,
                description: None,
                required: question.required,
                options: question.options,
                free_text,
            })
        })
        .collect()
}

/// An ask that puts questions to the person: an input request carrying them,
/// answered in the person's lane and checked against them.
fn run_question_step<A>(
    runtime: &Runtime<A>,
    workflow_name: &str,
    step: &WorkflowStep,
    ask: &AskGate,
    attempt: u32,
    inputs: &JsonObject,
    host: &mut dyn Host,
) -> Result<StepRun, RuntimeError>
where
    A: SkillAdapter,
{
    let invalid = |reason: String| RuntimeError::step_failed(step.id.clone(), reason);
    let questions = ask_questions(
        inputs
            .get("questions")
            .ok_or_else(|| invalid("an ask of questions carries them".to_owned()))?,
    )
    .map_err(invalid)?;
    let request = ResolutionRequest::Input {
        id: runtime.options.run.address(&ask.gate).into(),
        questions: questions.clone(),
        reason: inputs
            .get("reason")
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
            .map(str::to_owned),
    };
    let Some(response) = host.resolve(request.clone())? else {
        return Err(RuntimeError::ResolutionPending {
            step_id: step.id.clone(),
            reason: format!("questions {} wait on the person", ask.gate),
            request: Box::new(request),
            child: None,
        });
    };
    if !response.by.is_person() {
        return Err(RuntimeError::ContinuationRejected {
            reason: format!("questions {} are the person's to answer", ask.gate),
        });
    }
    runx_contracts::check_answer(&questions, &response.payload).map_err(|reason| {
        RuntimeError::ContinuationRejected {
            reason: format!("the answer to {} was refused: {reason}", ask.gate),
        }
    })?;
    let outputs = JsonObject::from([("answers".to_owned(), response.payload)]);
    let output = InvocationOutput::runtime_success(JsonValue::Object(outputs.clone()), 0);
    let projection = project_step_claim(outputs, step.artifacts.as_ref());
    let receipt = seal_executed_step(
        StepSeal {
            scope: runtime.scope(workflow_name),
            step_id: &step.id,
            attempt,
            output: &output,
            claim: &projection.outputs,
            created_at: &runtime.options.clock.now(),
            authority: crate::receipts::SealAuthority::default(),
            call: None,
            admission_refs: Vec::new(),
            child_receipts: &[],
            descendant_receipts: &[],
            reused_from: None,
            ending: None,
        },
        runtime.options.signature_policy(),
    )?;
    let admission_witness = StepAdmissionWitness::local_runtime(&step.id, receipt.id.as_str());
    Ok(StepRun {
        step_id: step.id.clone(),
        attempt,
        skill: ASK_SKILL.to_owned(),
        method: step_method(step),
        contract: projection.outputs,
        artifact_outputs: projection.artifact_outputs,
        ephemeral_contract: EphemeralValue::default(),
        outcome: output.into(),
        usage: None,
        receipt,
        nested_receipts: Vec::new(),
        recorded_nested: Vec::new(),
        refusal: None,
        declined: None,
        failure: None,
        admission_witness,
        settlement: None,
        labels: runx_contracts::ArtifactLabels::CONFIGURED_MODEL,
        input_digest: None,
        operation_read_identity: None,
    })
}

fn completed_approval_resolution(
    step: &WorkflowStep,
    gate: &ApprovalGate,
    request_id: &str,
    resolution: ApprovalResolution,
) -> Result<ApprovalResolution, RuntimeError> {
    if matches!(resolution, ApprovalResolution::Pending { .. }) {
        return Err(RuntimeError::ResolutionPending {
            step_id: step.id.clone(),
            reason: format!("approval gate '{}' is pending", gate.id),
            request: Box::new(ResolutionRequest::Approval {
                id: request_id.into(),
                gate: Box::new(gate.clone()),
            }),
            child: None,
        });
    }
    Ok(resolution)
}

/// The gate an ask step presents: its declared gate and its reason as it
/// reads now, with the step's inputs as the summary shown beside them.
pub(super) fn approval_gate(ask: &AskGate, reason: &str, inputs: &JsonObject) -> ApprovalGate {
    ApprovalGate {
        id: ask.gate.clone().into(),
        reason: reason.to_owned().into(),
        gate_type: ask.gate_type.clone(),
        summary: (!inputs.is_empty()).then(|| inputs.clone()),
        payload: None,
        payload_artifact: None,
        presented: None,
        revisable: Vec::new(),
    }
}

pub(super) fn approval_outputs(
    step: &WorkflowStep,
    gate: &ApprovalGate,
    resolution: &ApprovalResolution,
) -> Result<JsonObject, RuntimeError> {
    let mut data = JsonObject::new();
    data.insert("approved".to_owned(), approved_value(resolution));
    data.insert(
        "gate_id".to_owned(),
        JsonValue::String(gate.id.as_str().to_owned()),
    );
    if let Some(gate_type) = &gate.gate_type {
        data.insert("gate_type".to_owned(), JsonValue::String(gate_type.clone()));
    }
    data.insert(
        "idempotency_key".to_owned(),
        JsonValue::String(resolution.idempotency_key().to_owned()),
    );
    data.insert(
        "status".to_owned(),
        JsonValue::String(approval_status(resolution).to_owned()),
    );
    if let Some(by) = resolution.by() {
        data.insert("by".to_owned(), crate::approval::actor_value(by));
    }
    if let Some(reason) = resolution.reason() {
        data.insert("reason".to_owned(), JsonValue::String(reason.to_owned()));
    }

    // The canonical artifact envelope: the packet it declares, and its data.
    let mut packet = JsonObject::new();
    if let Some(packet_id) = artifact_packet(step)? {
        packet.insert(
            "schema".to_owned(),
            JsonValue::String(packet_id.into_string()),
        );
    }
    packet.insert("data".to_owned(), JsonValue::Object(data));

    let mut outputs = JsonObject::new();
    outputs.insert(
        artifact_result_as(step)?.to_owned(),
        JsonValue::Object(packet),
    );
    Ok(outputs)
}

pub(super) fn approved_value(resolution: &ApprovalResolution) -> JsonValue {
    resolution
        .approved()
        .map_or(JsonValue::Null, JsonValue::Bool)
}

pub(super) fn approval_status(resolution: &ApprovalResolution) -> &'static str {
    match resolution {
        ApprovalResolution::Approved { .. } => "approved",
        ApprovalResolution::Declined { .. } => "declined",
        ApprovalResolution::Pending { .. } => "pending",
    }
}

pub(super) fn artifact_result_as(step: &WorkflowStep) -> Result<&str, RuntimeError> {
    let Some(artifacts) = &step.artifacts else {
        return Ok("approval");
    };
    Ok(artifacts.result_as.as_deref().unwrap_or("approval"))
}

pub(super) fn artifact_packet(
    step: &WorkflowStep,
) -> Result<Option<runx_contracts::PacketId>, RuntimeError> {
    Ok(step
        .artifacts
        .as_ref()
        .and_then(|artifacts| artifacts.result_packet().cloned()))
}

pub(super) fn runtime_error_step_run<A>(
    runtime: &Runtime<A>,
    workflow_name: &str,
    step: &WorkflowStep,
    attempt: u32,
    error: RuntimeError,
) -> Result<StepRun, RuntimeError>
where
    A: SkillAdapter,
{
    // A driven turn that stopped seals why it stopped.
    let ending = match &error {
        #[cfg(feature = "agent")]
        RuntimeError::DriveResolution { source, .. } => Some(StepSealEnding {
            outcome: RunOutcome::Failed,
            reason: Some(source.reason()),
        }),
        _ => None,
    };
    let record = error.public_failure_projection();
    let mut output =
        InvocationOutput::runtime_failure(JsonValue::Object(record.clone()), error.failure(), 0);
    output.observations.failure = Some(record);
    // An agent step that fails still names the calls its turn completed.
    let calls = match &step.kind {
        StepKind::Agent(_) => runtime.options.run.calls(&step.id, attempt)?,
        _ => Vec::new(),
    };
    let lineage = StepReceiptLineage::of_turn(
        &calls
            .iter()
            .filter_map(|call| match &call.outcome {
                crate::execution::run_record::CallOutcome::Completed(run) => Some(run.as_ref()),
                _ => None,
            })
            .collect::<Vec<_>>(),
    );
    let projection = project_step_claim(JsonObject::new(), None);
    let receipt = seal_step(
        StepSeal {
            scope: runtime.scope(workflow_name),
            step_id: &step.id,
            attempt,
            output: &output,
            claim: &projection.outputs,
            created_at: &runtime.options.clock.now(),
            authority: crate::receipts::SealAuthority::default(),
            call: None,
            admission_refs: Vec::new(),
            child_receipts: &lineage.direct_children,
            descendant_receipts: &lineage.descendants,
            reused_from: None,
            ending,
        },
        runtime.options.signature_policy(),
    )?;
    let admission_witness = StepAdmissionWitness::local_runtime(&step.id, receipt.id.as_str());
    Ok(StepRun {
        step_id: step.id.clone(),
        attempt,
        skill: step
            .skill()
            .map_or(step.id.as_str(), |target| target.skill.as_str())
            .to_owned(),
        method: step_method(step),
        contract: projection.outputs,
        artifact_outputs: projection.artifact_outputs,
        ephemeral_contract: EphemeralValue::default(),
        outcome: output.into(),
        usage: match &error {
            #[cfg(feature = "agent")]
            RuntimeError::DriveResolution { source, .. } => source
                .telemetry()
                .and_then(crate::adapters::agent::AgentExecutionTelemetry::usage),
            _ => None,
        },
        receipt,
        nested_receipts: lineage.into_nested_receipts(),
        recorded_nested: Vec::new(),
        refusal: None,
        declined: None,
        failure: None,
        admission_witness,
        settlement: None,
        labels: runx_contracts::ArtifactLabels::CONFIGURED_MODEL,
        input_digest: None,
        operation_read_identity: None,
    })
}

fn seal_executed_step(
    request: StepSeal<'_>,
    signature_policy: RuntimeReceiptSignaturePolicy<'_>,
) -> Result<Receipt, RuntimeError> {
    seal_step(request, signature_policy)
        .map_err(|source| RuntimeError::engine("sealing a workflow step receipt", source))
}

fn step_admission_witness(
    step_id: &str,
    receipt_id: &str,
    authority: Option<&super::admission::StepAuthorityContext>,
) -> StepAdmissionWitness {
    authority.map_or_else(
        || StepAdmissionWitness::local_runtime(step_id, receipt_id),
        |authority| {
            StepAdmissionWitness::with_authority(
                step_id,
                receipt_id,
                authority.admission_witness().clone(),
            )
        },
    )
}

#[cfg(test)]
mod step_requirements {
    use runx_parser::{StepKind, ToolTarget};

    use crate::adapter::Executable;

    #[test]
    fn a_worker_step_projects_its_environment_without_interpretation()
    -> Result<(), Box<dyn std::error::Error>> {
        let workflow = crate::execution::workflow::testing::method_workflow(
            "worker-requirements",
            r#"
minimum_runx: 0.12.0
methods:
  run:
    steps:
      - id: compute
        tool:
          module: compute.mjs
          environment:
            required: [REGION]
            optional: [TRACE_LABEL]
"#,
        )?;
        let step = workflow.steps.first().ok_or("missing step")?;
        let StepKind::Tool(ToolTarget::Worker(worker)) = &step.kind else {
            return Err("expected a worker step".into());
        };

        let environment = super::step_environment(&Executable::Worker(worker.clone()));

        assert_eq!(environment.required, ["REGION"]);
        assert_eq!(environment.optional, ["TRACE_LABEL"]);
        Ok(())
    }
}

#[cfg(test)]
mod asks {
    use runx_contracts::JsonValue;

    /// A question takes a week's days and no more than eight options, and
    /// its refusal says how to ask what has more: one question, with the
    /// person's own words open.
    #[test]
    fn a_question_past_its_most_options_is_refused_with_the_way_to_ask_it()
    -> Result<(), Box<dyn std::error::Error>> {
        let days = [
            "Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun", "Any", "None",
        ];
        let asked = |options: &[&str], free_text: bool| -> Result<JsonValue, serde_json::Error> {
            serde_json::from_value(serde_json::json!([{
                "id": "day",
                "prompt": "Which day?",
                "options": options.iter().map(|label| serde_json::json!({"label": label})).collect::<Vec<_>>(),
                "free_text": free_text,
            }]))
        };
        let refused = super::ask_questions(&asked(&days, false)?)
            .err()
            .ok_or("five options were taken")?;
        assert!(
            refused.contains("at most 8 options") && refused.contains("free_text"),
            "{refused}"
        );
        let taken = super::ask_questions(&asked(&days[..7], true)?)?;
        assert_eq!(taken[0].options.len(), 7);
        assert!(taken[0].free_text);
        Ok(())
    }
}
