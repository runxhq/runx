// Admission owns authority, approval, and effect preconditions before a step
// may dispatch.
use std::collections::BTreeMap;
use std::path::Path;

use runx_contracts::{AuthorityVerb, JsonObject, Receipt};
use runx_parser::WorkflowStep;

use crate::RuntimeError;
use crate::adapter::InvocationOutput;
use crate::adapter::SkillAdapter;
use crate::effects::{
    EffectAdmission, EffectOutputRequest, EffectPreparationOutcome, EffectReceiptRequest,
    EffectStepRequest, ResolvedEffectTarget, RuntimeEffectError, RuntimeEffectRegistry,
};

/// The refusal a run of `workflow` meets before it starts, if any: each of
/// its reachable scripts' declared operations admitted from the checks each call
/// of them meets, under the run's authority and the packages its calls are
/// made from, and the first refused refuses the run as its step's admission
/// would. A fault reading what admission reads is an error, not a refusal.
pub(crate) fn declared_operations_refusal<A>(
    runtime: &super::Runtime<A>,
    workflow_dir: &Path,
    workflow: &runx_parser::Workflow,
) -> Result<Option<RuntimeError>, RuntimeError>
where
    A: SkillAdapter,
{
    // Use the same selection as execution. Here only conditions already
    // settled by bindings can rule out a step; pending ones are still checked.
    let skipped = super::steps::when_skipped_steps(workflow, &[], &Default::default());
    let declaring = workflow.steps.iter().filter(|step| {
        !skipped.contains(&step.id)
            && matches!(&step.kind, runx_parser::StepKind::Script(script) if !script.allowance.operations.is_empty())
    });
    for step in declaring {
        let chain = runtime.options.chain_at(workflow_dir)?;
        let request = EffectStepRequest {
            step,
            target: ResolvedEffectTarget::default(),
            inputs: &step.inputs,
            env: &runtime.options.env,
            workflow_dir,
            run_id: runtime.options.run.run_id(),
            run_authority: runtime.options.run_authority.as_ref(),
            held_by_effects: false,
            chain: &chain,
            clock: &runtime.options.clock,
            reconciliation: None,
            claim: None,
            revision: None,
        };
        match runtime.options.effects.admit_declared(request) {
            Ok(()) => {}
            Err(
                source @ (RuntimeEffectError::Denied { .. }
                | RuntimeEffectError::Declined { .. }
                | RuntimeEffectError::CostLimitExceeded { .. }),
            ) => return Ok(Some(runtime_effect_error(step, source))),
            Err(source) => return Err(runtime_effect_error(step, source)),
        }
    }
    Ok(None)
}

/// The principal the run's instance of the package's `connector` acts as,
/// `{ id, login }`, for `step`, which reads `$run.principals.<connector>`.
pub(super) fn step_principal<A>(
    runtime: &super::Runtime<A>,
    workflow_dir: &Path,
    step: &WorkflowStep,
    connector: &str,
) -> Result<runx_contracts::JsonValue, String>
where
    A: SkillAdapter,
{
    let package = runtime
        .options
        .package(workflow_dir)
        .map_err(|error| error.to_string())?;
    let requirement = package
        .manifest()
        .and_then(|manifest| manifest.connectors.get(connector))
        .ok_or_else(|| format!("the package calls no connector {connector}"))?;
    let chain = runtime
        .options
        .chain_at(workflow_dir)
        .map_err(|error| error.to_string())?;
    let request = EffectStepRequest {
        step,
        target: ResolvedEffectTarget::default(),
        inputs: &step.inputs,
        env: &runtime.options.env,
        workflow_dir,
        run_id: runtime.options.run.run_id(),
        run_authority: runtime.options.run_authority.as_ref(),
        held_by_effects: false,
        chain: &chain,
        clock: &runtime.options.clock,
        reconciliation: None,
        claim: None,
        revision: None,
    };
    runtime
        .options
        .effects
        .principal(request, connector, requirement)
        .map_err(|error| match error {
            RuntimeEffectError::Denied { message, .. }
            | RuntimeEffectError::Failed { message, .. }
            | RuntimeEffectError::InvalidMetadata { message, .. } => message,
            other => other.to_string(),
        })
}

/// `step` with the connector that serves it bound to its call, when it calls
/// a slot runx fills in order, and a reference to each connector of the slot
/// passed over before that one, saying why. It's chosen as the step runs, so
/// one connected meanwhile serves. A step none of whose connectors can serve
/// waits on connecting one, or is refused naming each, as its admission
/// would be. None for any other step.
pub(super) fn bind_slot<A>(
    runtime: &super::Runtime<A>,
    workflow_dir: &Path,
    step: &WorkflowStep,
) -> Result<Option<(WorkflowStep, Vec<runx_contracts::Reference>)>, RuntimeError>
where
    A: SkillAdapter,
{
    let Some(target) = step.operation() else {
        return Ok(None);
    };
    let Some(requirement) = target
        .declared
        .as_ref()
        .filter(|declared| declared.slot() && declared.choose.is_none())
    else {
        return Ok(None);
    };
    let key = target.requirement.as_str();
    let operation = target.operation.as_ref().ok_or_else(|| {
        RuntimeError::step_failed(
            step.id.clone(),
            format!("a step of slot {key} names the operation it calls"),
        )
    })?;
    let chain = runtime.options.chain_at(workflow_dir)?;
    let request = EffectStepRequest {
        step,
        target: ResolvedEffectTarget::default(),
        inputs: &step.inputs,
        env: &runtime.options.env,
        workflow_dir,
        run_id: runtime.options.run.run_id(),
        run_authority: runtime.options.run_authority.as_ref(),
        held_by_effects: false,
        chain: &chain,
        clock: &runtime.options.clock,
        reconciliation: None,
        claim: None,
        revision: None,
    };
    let choice = runtime
        .options
        .effects
        .slot(request, key, requirement, operation)
        .map_err(|source| runtime_effect_error(step, source))?;
    // A write never moves to another connector once it may have been sent,
    // and one claimed is taken further on the connector it was claimed on,
    // so a write's slot names its connector by the run's choice.
    if choice.verb != Some(AuthorityVerb::Read) {
        return Err(RuntimeError::step_failed(
            step.id.clone(),
            format!(
                "{key}/{operation} changes something, and a slot runx fills in order serves only reads: a write's slot names its connector with choose"
            ),
        ));
    }
    let passed = choice
        .passed
        .into_iter()
        .map(|(connector, reason)| runx_contracts::Reference {
            label: Some(format!("passed over: {reason}").into()),
            ..runx_contracts::Reference::with_uri(
                runx_contracts::ReferenceType::ConnectorOperation,
                format!("runx:connector_operation:{connector}/{operation}"),
            )
        })
        .collect();
    let mut bound = step.clone();
    bound.inputs.insert(
        "connector".to_owned(),
        runx_contracts::JsonValue::String(choice.connector),
    );
    Ok(Some((bound, passed)))
}

pub(super) fn enforce_step_authority_admission(
    request: EffectStepRequest<'_>,
    effects: &RuntimeEffectRegistry,
) -> Result<Option<StepAuthorityContext>, RuntimeError> {
    effects
        .admit(request)
        .map(|admission| admission.map(StepAuthorityContext::new))
        .map_err(|source| runtime_effect_error(request.step, source))
}

/// How an effect step stands once it's prepared: ready, or revised by the
/// person, to admit again as they changed it.
pub(super) enum Prepared {
    Ready(Option<StepAuthorityContext>),
    Revised {
        inputs: JsonObject,
        revision: crate::effects::Revision,
    },
}

pub(super) fn prepare_effect_execution(
    request: EffectStepRequest<'_>,
    authority: Option<StepAuthorityContext>,
    host: &mut dyn crate::Host,
    effects: &RuntimeEffectRegistry,
) -> Result<Prepared, RuntimeError> {
    let Some(authority) = authority else {
        return Ok(Prepared::Ready(None));
    };
    let step = request.step;
    match effects.prepare_execution(request, authority.admission, host) {
        Ok(EffectPreparationOutcome::Ready(admission)) => {
            Ok(Prepared::Ready(Some(StepAuthorityContext::new(*admission))))
        }
        Ok(EffectPreparationOutcome::Revised { inputs, revision }) => {
            Ok(Prepared::Revised { inputs, revision })
        }
        Ok(EffectPreparationOutcome::Pending { reason, request }) => {
            Err(RuntimeError::ResolutionPending {
                step_id: step.id.clone(),
                reason,
                request,
                child: None,
            })
        }
        Err(source) => Err(runtime_effect_error(step, source)),
    }
}

pub(super) fn prepare_effect_output_before_gate(
    step: &WorkflowStep,
    authority: Option<&StepAuthorityContext>,
    claim: &JsonObject,
    output: &mut InvocationOutput,
    effects: &RuntimeEffectRegistry,
) -> Result<(), RuntimeError> {
    let Some(authority) = authority else {
        return Ok(());
    };
    effects
        .prepare_output(EffectOutputRequest {
            step,
            admission: &authority.admission,
            claim,
            output,
        })
        .map_err(|source| runtime_effect_error(step, source))
}

pub(super) fn finalize_effect_output_before_success(
    context: EffectReceiptContext<'_>,
) -> Result<(), RuntimeError> {
    let Some(authority) = context.authority else {
        return Ok(());
    };
    let effects = context.effects;
    let step = context.step;
    effects
        .finalize_output(effect_receipt_request(context, authority))
        .map_err(|source| runtime_effect_error(step, source))
}

pub(super) fn persist_effect_state_for_step(
    context: EffectReceiptContext<'_>,
) -> Result<Option<crate::kernel::custody::Settlement>, RuntimeError> {
    let Some(authority) = context.authority else {
        return Ok(None);
    };
    let effects = context.effects;
    let step = context.step;
    effects
        .persist(effect_receipt_request(context, authority))
        .map_err(|source| runtime_effect_error(step, source))
}

pub(super) fn authority_denied(
    step: &WorkflowStep,
    verb: AuthorityVerb,
    reason: String,
) -> RuntimeError {
    RuntimeError::AuthorityDenied {
        verb,
        step_id: step.id.clone(),
        reason,
    }
}

pub(super) struct EffectReceiptContext<'a> {
    pub(super) step: &'a WorkflowStep,
    pub(super) workflow_dir: &'a Path,
    pub(super) authority: Option<&'a StepAuthorityContext>,
    pub(super) claim: &'a JsonObject,
    pub(super) output: &'a mut InvocationOutput,
    pub(super) receipt: &'a Receipt,
    pub(super) env: &'a BTreeMap<String, String>,
    pub(super) signature_policy: crate::receipts::RuntimeReceiptSignaturePolicy<'a>,
    pub(super) effects: &'a RuntimeEffectRegistry,
}

fn effect_receipt_request<'a>(
    context: EffectReceiptContext<'a>,
    authority: &'a StepAuthorityContext,
) -> EffectReceiptRequest<'a> {
    EffectReceiptRequest {
        step: context.step,
        workflow_dir: context.workflow_dir,
        admission: &authority.admission,
        claim: context.claim,
        output: context.output,
        receipt: context.receipt,
        env: context.env,
        signature_policy: context.signature_policy,
    }
}

/// Whether custody recorded a refusal its provider proved for the act of
/// `claim` before the run recorded anything of it. The step or call it was
/// made for then settles refused, as its admission says, with nobody asked
/// and nothing sent. A link custody can't answer is said so here.
pub(super) fn refused_by_custody(
    store: &std::sync::Arc<crate::kernel::store::KernelStore>,
    claim: &crate::kernel::claim_link::ClaimId,
) -> Result<bool, RuntimeError> {
    crate::kernel::admission::refused_by_custody(store, claim)
        .map_err(|message| RuntimeError::effect_state("reading the claim's link", message))
}

fn runtime_effect_error(step: &WorkflowStep, source: RuntimeEffectError) -> RuntimeError {
    match source {
        RuntimeEffectError::Setup { readiness } => {
            let local_id = format!("setup/{}", step.id);
            let parent_path = readiness
                .setup
                .as_ref()
                .and_then(|setup| setup.uses.first())
                .and_then(|used| used.as_str().split_once('#'))
                .map(|(path, _)| path);
            let id = match parent_path {
                Some(path) => format!("{path}#{local_id}"),
                None => local_id,
            };
            RuntimeError::ResolutionPending {
                step_id: step.id.clone(),
                reason: format!("{} needs a connection", readiness.operation),
                request: Box::new(runx_contracts::ResolutionRequest::Setup {
                    id: id.into(),
                    requirements: vec![runx_contracts::SetupRequirement::Connector { readiness }],
                }),
                child: None,
            }
        }
        // Any one of a slot's connectors answers it, as one setup request.
        RuntimeEffectError::SlotSetup { requirement } => RuntimeError::ResolutionPending {
            step_id: step.id.clone(),
            reason: "no connector of its slot can serve it until one is connected".to_owned(),
            request: Box::new(runx_contracts::ResolutionRequest::Setup {
                id: format!("setup/{}", step.id).into(),
                requirements: vec![*requirement],
            }),
            child: None,
        },
        RuntimeEffectError::Denied { verb, message, .. } => authority_denied(step, verb, message),
        RuntimeEffectError::Declined { no, .. } => RuntimeError::Declined {
            step_id: step.id.clone(),
            no,
            what: format!("step {}", step.id),
        },
        // Held by another intent's unsettled attempt, the call's act is as
        // unknown as that attempt's outcome: it waits on its retry.
        RuntimeEffectError::Held {
            plan_digest,
            idempotency_key,
            message,
            ..
        } => RuntimeError::ProviderEffectUnknown {
            step_id: step.id.clone(),
            plan_digest,
            idempotency_key,
            reason: message,
        },
        // The provider refused the claim's attempt before it executed: the
        // step settles refused, with nothing sent again.
        RuntimeEffectError::Rejected {
            plan_digest,
            idempotency_key,
            code,
            message,
            ..
        } => RuntimeError::ProviderEffectRejected {
            plan_digest,
            idempotency_key,
            provider_code: code,
            http_status: 0,
            reason: message,
            conflict: None,
        },
        RuntimeEffectError::CostLimitExceeded { message, .. } => RuntimeError::CostLimitExceeded {
            step_id: step.id.clone(),
            reason: message,
        },
        RuntimeEffectError::Failed {
            operation, message, ..
        } if operation.contains("state") => RuntimeError::effect_state(operation, message),
        other => RuntimeError::ReceiptInvalid {
            message: other.to_string(),
        },
    }
}

#[derive(Clone, Debug)]
pub(super) struct StepAuthorityContext {
    admission: EffectAdmission,
}

impl StepAuthorityContext {
    fn new(admission: EffectAdmission) -> Self {
        Self { admission }
    }

    pub(super) fn admission_witness(&self) -> &runx_core::state_machine::AuthorityAdmissionWitness {
        self.admission.witness()
    }

    pub(super) fn admission(&self) -> &EffectAdmission {
        &self.admission
    }

    pub(super) fn authority(
        &self,
        effects: &RuntimeEffectRegistry,
    ) -> Result<crate::receipts::SealAuthority, RuntimeError> {
        effects
            .authority(&self.admission)
            .map_err(|source| RuntimeError::ReceiptInvalid {
                message: source.to_string(),
            })
    }
}
