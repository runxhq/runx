use std::collections::BTreeMap;
use std::path::Path;

use runx_contracts::{JsonObject, JsonValue, Receipt};
use runx_parser::WorkflowStep;

use crate::CapabilityContract;
use crate::RuntimeError;
use crate::adapter::InvocationOutput;
use crate::credentials::CredentialDelivery;

use super::{EffectAdmission, RuntimeEffectError};

pub struct EffectToolOutput {
    pub value: runx_contracts::JsonValue,
    pub ephemeral: Option<runx_contracts::JsonValue>,
}

impl EffectToolOutput {
    #[must_use]
    pub fn durable(value: runx_contracts::JsonValue) -> Self {
        Self {
            value,
            ephemeral: None,
        }
    }
}

#[derive(Clone, Debug)]
pub enum EffectPreparationOutcome {
    Ready(Box<EffectAdmission>),
    /// The call waits on this request to its host.
    Pending {
        reason: String,
        request: Box<runx_contracts::ResolutionRequest>,
    },
    /// The person approved the call as they revised it: what executes is
    /// `inputs`, admitted again, and approved by `revision` (control.md §5).
    Revised {
        inputs: runx_contracts::JsonObject,
        revision: Revision,
    },
}

/// A person's approval of a call as they revised it: who, the key of their
/// approval, and the intent they revised, which the revised call's receipt
/// names beside its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revision {
    pub by: runx_contracts::Actor,
    pub key: String,
    pub revised_from: String,
}

/// The connector of a slot runx fills in order that serves one call.
#[derive(Clone, Debug)]
pub struct SlotChoice {
    pub connector: String,
    /// The verb of the operation on it.
    pub verb: Option<runx_contracts::AuthorityVerb>,
    /// Each connector before it, with why it couldn't serve the call.
    pub passed: Vec<(String, String)>,
}

pub trait RuntimeEffect: Send + Sync {
    fn family(&self) -> &'static str;

    /// Return true only when this effect family owns the step's execution
    /// target. Workflow authors never select a family: the runtime supplies the
    /// step and the name of its tool.
    fn matches_target(&self, request: EffectStepRequest<'_>) -> bool {
        let _ = request;
        false
    }

    /// Native tool contracts implemented by this effect family. Keeping the
    /// contract beside the effect prevents the generic runtime from acquiring
    /// provider- or domain-specific tool knowledge while still giving workflows,
    /// driven turns, and operator discovery one typed surface of tools.
    fn capabilities(&self) -> &'static [&'static dyn CapabilityContract] {
        &[]
    }

    fn admit(
        &self,
        request: EffectStepRequest<'_>,
    ) -> Result<Option<EffectAdmission>, RuntimeEffectError> {
        let _ = request;
        Ok(None)
    }

    /// Whether the step may run again now, under the request's chain and
    /// authority, as admission authorizes it, with nothing charged, no use
    /// counted and no attempt prepared: how reuse asks it of each read a
    /// source made (reuse.md, check 2). A family that admits nothing refuses
    /// nothing.
    fn authorize(&self, request: EffectStepRequest<'_>) -> Result<(), RuntimeEffectError> {
        let _ = request;
        Ok(())
    }

    /// Whether a source read's identity and result are current. The owning
    /// family compares its recorded pins under today's authorization and
    /// rereads local state through its own driver, admitting, counting and
    /// recording nothing. Unknown families fail closed.
    fn read_unchanged(
        &self,
        request: EffectStepRequest<'_>,
        _recorded_identity: &str,
        _recorded_result: &str,
    ) -> Result<bool, RuntimeEffectError> {
        Err(RuntimeEffectError::MissingFamily {
            family: format!("a family that reads step {} again", request.step.id),
        })
    }

    /// Admit what the step declares it may call through this family before
    /// any call is made, from the checks its calls' admission runs, refusing
    /// as the first refused call would be. A family no step declares calls
    /// to admits every step.
    fn admit_declared(&self, request: EffectStepRequest<'_>) -> Result<(), RuntimeEffectError> {
        let _ = request;
        Ok(())
    }

    /// The principal the run's instance of the package's connector
    /// `connector` acts as, `{ id, login }`, for a step that reads
    /// `$run.principals.<connector>`. None from a family that holds no
    /// connector instances.
    fn principal(
        &self,
        request: EffectStepRequest<'_>,
        connector: &str,
        requirement: &runx_parser::ConnectorRequirement,
    ) -> Option<Result<JsonValue, RuntimeEffectError>> {
        let _ = (request, connector, requirement);
        None
    }

    /// Which connector of the slot `key`, one runx fills in order, serves
    /// the step's call of `operation`. None from a family that holds no
    /// connector instances.
    fn slot(
        &self,
        request: EffectStepRequest<'_>,
        key: &str,
        requirement: &runx_parser::ConnectorRequirement,
        operation: &runx_contracts::connector::OperationName,
    ) -> Option<Result<SlotChoice, RuntimeEffectError>> {
        let _ = (request, key, requirement, operation);
        None
    }

    /// Prepare an admitted effect immediately before dispatch. The effect owner
    /// creates any attempt state and may return a host-resolution request when
    /// this exact act also requires approval.
    fn prepare_execution(
        &self,
        step: &WorkflowStep,
        admission: EffectAdmission,
        host: &mut dyn crate::Host,
    ) -> Result<EffectPreparationOutcome, RuntimeEffectError> {
        let _ = (step, host);
        Ok(EffectPreparationOutcome::Ready(Box::new(admission)))
    }

    fn prepare_output(&self, request: EffectOutputRequest<'_>) -> Result<(), RuntimeEffectError> {
        let _ = request;
        Ok(())
    }

    fn finalize_output(&self, request: EffectReceiptRequest<'_>) -> Result<(), RuntimeEffectError> {
        let _ = request;
        Ok(())
    }

    /// Keep what the sealed effect leaves behind, and return what settles it
    /// once the step that consumed it is recorded.
    fn persist(
        &self,
        request: EffectReceiptRequest<'_>,
    ) -> Result<Option<crate::kernel::custody::Settlement>, RuntimeEffectError> {
        let _ = request;
        Ok(None)
    }

    /// The authority the step receipt seals for an admission: the grants
    /// and scopes that admitted it and the execution terms derived for it.
    fn authority(
        &self,
        admission: &EffectAdmission,
    ) -> Result<crate::receipts::SealAuthority, RuntimeEffectError> {
        let _ = admission;
        Ok(crate::receipts::SealAuthority::default())
    }

    /// Invoke one tool owned by this effect family.
    fn invoke_tool(
        &self,
        request: EffectToolRequest<'_>,
    ) -> Option<Result<runx_contracts::JsonValue, RuntimeError>> {
        let _ = request;
        None
    }

    /// Split a verified tool result into its durable claim and an immediate
    /// caller-only overlay. The default keeps the complete result durable.
    fn partition_tool_output(
        &self,
        request: EffectToolRequest<'_>,
        output: runx_contracts::JsonValue,
    ) -> Result<EffectToolOutput, RuntimeError> {
        let _ = request;
        Ok(EffectToolOutput::durable(output))
    }
}

#[derive(Clone, Copy)]
pub struct EffectToolRequest<'a> {
    pub tool: &'a str,
    pub observed_at: &'a str,
    pub inputs: &'a JsonObject,
    pub env: &'a BTreeMap<String, String>,
    pub skill_directory: &'a Path,
    pub credential_delivery: &'a CredentialDelivery,
    pub admission: Option<&'a EffectAdmission>,
}

#[derive(Clone, Copy, Debug)]
pub struct EffectStepRequest<'a> {
    pub step: &'a WorkflowStep,
    pub target: ResolvedEffectTarget<'a>,
    pub inputs: &'a JsonObject,
    pub env: &'a BTreeMap<String, String>,
    pub workflow_dir: &'a Path,
    /// The run the step belongs to.
    pub run_id: &'a str,
    pub run_authority: Option<&'a crate::RunAuthority>,
    /// The run's `effects: ask` holds the step's write for a person, as the
    /// floor decided: the call's one gate carries that reason.
    pub held_by_effects: bool,
    /// The packages the step calls from, its own last (D31). Empty for a
    /// step no package runs.
    pub(crate) chain: &'a [crate::identity::ChainLink],
    /// When the run observes the step: what its admission stamps.
    pub clock: &'a crate::RunClock,
    /// How a claimed step whose run stopped is taken further, when it is.
    pub(crate) reconciliation: Option<Reconciliation>,
    /// The run's claim the step reaches the world under, and the role this
    /// effect has under it: its attempt is linked to it, and recovery reads
    /// that link first.
    pub(crate) claim: Option<(
        &'a crate::kernel::claim_link::ClaimId,
        crate::kernel::claim_link::Role,
    )>,
    /// The person's approval of this call as they revised it, when it's the
    /// revised call admitted again.
    pub(crate) revision: Option<&'a Revision>,
}

/// How a claimed step that may have reached its provider is taken further
/// after its run stopped, before anything is sent again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reconciliation {
    /// With nobody asked: only what custody holds of its act settles it, a
    /// cached readback, an acknowledgement read back, an act already done
    /// under its key, or no attempt of it at all, which never reached its
    /// provider. Nothing that may have been sent is sent again, and anything
    /// else leaves it waiting on its retry.
    Evidence,
    /// A person answered its retry `{"retry": true}`: what evidence settles
    /// still does, and an act custody holds with none didn't take effect,
    /// so it goes again under the same key.
    Retried,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ResolvedEffectTarget<'a> {
    pub tool: Option<&'a str>,
}

pub struct EffectOutputRequest<'a> {
    pub step: &'a WorkflowStep,
    pub admission: &'a EffectAdmission,
    pub claim: &'a JsonObject,
    pub output: &'a mut InvocationOutput,
}

pub struct EffectReceiptRequest<'a> {
    pub step: &'a WorkflowStep,
    pub workflow_dir: &'a Path,
    pub admission: &'a EffectAdmission,
    pub claim: &'a JsonObject,
    pub output: &'a mut InvocationOutput,
    pub receipt: &'a Receipt,
    pub env: &'a BTreeMap<String, String>,
    pub signature_policy: crate::receipts::RuntimeReceiptSignaturePolicy<'a>,
}
