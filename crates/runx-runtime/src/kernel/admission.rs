//! The admission evaluator: the one place that decides whether an operation
//! call may run. Every surface (the workflow engine, `runx skill inspect`, the
//! MCP server, the assistant) reads its answer instead of re-deciding.
//!
//! An exact call gets an [`Admission`]: its checks run in order, each
//! refusing before the next, and an admitted call carries the execution term
//! derived from its capability and delegations, with one subset proof per
//! parent. Its authorization, [`Authorized`], is the checks of its terms and
//! evidence alone, with nothing charged and no attempt prepared. Anything
//! less exact gets a [`Readiness`] projection from the same checks.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use runx_contracts::admission::ConnectorSetupReason;
use runx_contracts::connector::{
    ApprovalFloor, ConnectorOperation, Digest, OperationAccess, OperationName, Placement,
    TemplateInputs, credential_declaration_digest, stable_digest,
};
use runx_contracts::schema::{IsoDateTime, NonEmptyString};
use runx_contracts::{
    AdmissionCheck, AdmissionReason, AuthorityApproval, AuthorityBounds, AuthorityDerivation,
    AuthorityEvidence, AuthorityEvidenceKind, AuthorityTerm, AuthorityUseLimit, CheckOutcome,
    ConnectorInstance, InstanceAuthority, JsonObject, JsonValue, OperationAmount, OperationIntent,
    Readiness, Reference, ReferenceType,
};
use runx_core::policy::{
    AttenuationRequest, ConnectorBoundsComparator, DerivationParent, ExecutionTermRequest,
    FamilySubsetComparator, UncoveredBound, derive_execution_term, mint_attenuated,
};
use runx_parser::{ConnectorRequirement, OperationStepTarget};

use super::authority::RunAuthority;
use super::capability::{self, Capability, CapabilityRequest};
use super::claim_link::{ClaimId, Role};
use super::connectors::{ConnectorScope, LoadedConnector};
use super::custody::{Done, EffectCustody, Followed, Pending, Settled, UNTAKEN};
use super::instances::Instances;
use super::operation::call::{ApprovalText, OperationCall};
use super::operation::hosted::HostedClient;
use super::spend::{self, Charge, SpendError};
use super::store::KernelStore;
use super::usage::{UsageError, UsageLedger, UseCover};

/// Where admission reads connectors, instances and evidence from.
#[derive(Clone, Copy)]
pub(crate) struct Context<'a> {
    pub scope: &'a ConnectorScope,
    pub instances: &'a Instances,
    pub hosted: &'a HostedClient,
    pub env: &'a BTreeMap<String, String>,
    pub cwd: &'a Path,
}

/// What admission needs to evaluate one call.
pub(crate) struct Evaluation<'a> {
    pub step: &'a OperationStepTarget,
    pub call: &'a OperationCall,
    /// Whether the step lets recovery resend a write whose outcome is
    /// unknown.
    pub retry_unknown_outcomes: bool,
    /// The test's provider fixture stands in for a declared operation's
    /// missing hosted implementation.
    pub fixture_stand_in: bool,
    pub run_authority: Option<&'a RunAuthority>,
    /// The run's `effects: ask` holds the call's write for a person, as the
    /// floor decided: the call's one gate carries that reason.
    pub held_by_effects: bool,
    /// Where the act's custody and its evidence uses are kept.
    pub store: &'a Arc<KernelStore>,
    /// The run the call belongs to: a read's custody, and the run a new use
    /// is attributed to.
    pub run_id: &'a str,
    /// The packages the call is made from, its own last (D31): each must be
    /// covered by every `packages` bound, and a store call's stream is its
    /// own package's unless a read names another.
    pub chain: &'a [crate::identity::ChainLink],
    pub context: Context<'a>,
    /// When the run observes the call: admission's approvals, derivations
    /// and proofs are stamped at it.
    pub clock: &'a crate::RunClock,
    /// How a claimed call whose run stopped is taken further, when it is.
    pub reconciliation: Option<crate::effects::Reconciliation>,
    /// The run's claim the call is made under, and its role there, whose
    /// link recovery reads before anything else.
    pub claim: Option<(&'a ClaimId, Role)>,
    /// The receipts of the finalizations of the act whose writes runx's own
    /// store no longer holds under its key, its file put back to an older
    /// copy or replaced, so the act is done again rather than answered from
    /// them. Only those: one another run made since is checked in its turn.
    pub lost_by_store: Vec<String>,
}

/// Whether an admitted call runs now or waits on an approval. A call that
/// cannot be admitted is refused, never admitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AdmissionDecision {
    Admit,
    /// A person must answer first: an approval floor or gate applies.
    NeedsResolution,
}

/// One call's admission: the intent it covers, every reason, and, once
/// admitted, the narrowest term that satisfies the evidence, bounded to this
/// intent and a single use, with its derivation.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Admission {
    pub decision: AdmissionDecision,
    pub intent: OperationIntent,
    pub intent_digest: Digest,
    pub reasons: Vec<AdmissionReason>,
    pub execution_term: Option<AuthorityTerm>,
    pub derivation: Option<AuthorityDerivation>,
}

/// An exact call admitted, or owed an approval.
#[derive(Clone, Debug)]
pub(crate) struct Admitted {
    pub admission: Admission,
    pub connector: Arc<LoadedConnector>,
    pub operation: OperationName,
    pub instance: ConnectorInstance,
    pub capability: Capability,
    /// Who makes the call: the capability's principal for a direct call, the
    /// delegated actor under a run authority.
    pub actor_ref: Reference,
    pub delegations: Delegations,
    pub mandate_ref: Option<Reference>,
    /// The act's custody, kept for a mutation or a bounded call.
    pub custody: Option<EffectCustody>,
    /// The act's unsettled attempt of this same intent, which this call
    /// recovers.
    pub pending: Option<Pending>,
    /// The act its key finalized, which this call returns, acting no
    /// further (D34).
    pub done: Option<Done>,
    /// The custody stream's version when this call was admitted; its attempt
    /// appends onto exactly that.
    pub custody_head: u64,
    /// The custody version the attempt's sequence opens from, or the
    /// unsettled attempt it recovers opened from.
    pub custody_sequence: u64,
    /// The act's last sequence settled `untaken`, on a person's word alone:
    /// what its attempt did at the provider is still unknown.
    pub untaken: bool,
    pub usage_covers: Vec<UseCover>,
    /// What the call spends against its run's money limit.
    pub spend: Option<Spending>,
    /// The evidence use the call's attempt takes: the one its unsettled
    /// attempt recorded, when it recovers one.
    pub use_key: Option<String>,
    pub target: String,
    pub request_key: Option<String>,
    /// What a person is shown, when the call is gated: one gate, bound to
    /// the call's intent, carrying every reason it waits.
    pub approval: Option<ApprovalText>,
    /// Each reason the gate carries, when it carries more than one.
    pub waits_for: Vec<ApprovalText>,
    term_request: AttenuationRequest,
    /// The run's clock, which the term an approval admits is derived at.
    clock: crate::RunClock,
}

impl Admitted {
    #[must_use]
    pub(crate) fn operation(&self) -> &ConnectorOperation {
        &self.connector.manifest.operations[&self.operation]
    }

    pub(crate) fn intent(&self) -> &OperationIntent {
        &self.admission.intent
    }

    pub(crate) fn intent_digest(&self) -> &Digest {
        &self.admission.intent_digest
    }

    /// The run's clock, which the call's approval is recorded at.
    pub(crate) fn clock(&self) -> &crate::RunClock {
        &self.clock
    }

    /// Derive the execution term with the approval evidence the call now
    /// holds, and admit it.
    pub(crate) fn admit_with(&mut self, approvals: Vec<AuthorityApproval>) -> Result<(), String> {
        if self.admission.decision != AdmissionDecision::NeedsResolution || approvals.is_empty() {
            return Err("the call has no pending resolution with approval evidence".to_owned());
        }
        let (term, derivation) = derive(
            &self.capability,
            &self.delegations,
            &self.term_request,
            self.admission.intent_digest.as_str(),
            approvals,
            self.clock.now(),
        )
        .map_err(|refusal| refusal.to_string())?;
        for reason in &mut self.admission.reasons {
            if reason.check == AdmissionCheck::Approval && reason.outcome == CheckOutcome::Required
            {
                reason.outcome = CheckOutcome::Pass;
                reason.detail = NonEmptyString::from("approval evidence is bound to this intent");
            }
        }
        self.admission.decision = AdmissionDecision::Admit;
        self.admission.execution_term = Some(term);
        self.admission.derivation = Some(derivation);
        Ok(())
    }
}

/// What an admitted call spends against its run's money limit. The limit
/// is checked again, and the spend reserved, in the commit that records the
/// call's attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Spending {
    pub limit: u64,
    pub charge: Charge,
    /// The run the call belongs to; it spends from its root's ledger.
    pub run_id: String,
    /// The attempt the spend is reserved for.
    pub spend_key: String,
}

/// Why an exact call cannot run.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum AdmitError {
    /// A check refused it.
    Refused(Refusal),
    /// The kernel's state can't be read or written.
    State(String),
    /// An unsettled attempt of the act, of another intent or mandate, holds
    /// the call: it waits on its retry while that attempt, `plan_digest`
    /// sent with `idempotency_key`, settles (D34).
    Held {
        plan_digest: String,
        idempotency_key: String,
        reason: String,
    },
    /// The provider refused the attempt the call's claim made, before it
    /// executed (`code`): the claim settles so, and nothing is sent again.
    Rejected {
        plan_digest: String,
        idempotency_key: String,
        code: String,
    },
}

/// A refusal: the reasons up to and including the check that failed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Refusal {
    pub check: AdmissionCheck,
    pub reasons: Vec<AdmissionReason>,
    /// The verb of the operation refused, once the requirement named one.
    pub verb: Option<runx_contracts::AuthorityVerb>,
    pub setup: Option<Box<Readiness>>,
}

impl Refusal {
    pub(crate) fn message(&self) -> String {
        self.reasons
            .iter()
            .find(|reason| reason.outcome == CheckOutcome::Fail)
            .map_or_else(
                || "the call was refused".to_owned(),
                |reason| reason.detail.to_string(),
            )
    }
}

struct Reasons(Vec<AdmissionReason>, Option<runx_contracts::AuthorityVerb>);

impl Reasons {
    fn pass(&mut self, check: AdmissionCheck, detail: impl Into<String>) {
        self.push(check, CheckOutcome::Pass, detail);
    }

    fn push(&mut self, check: AdmissionCheck, outcome: CheckOutcome, detail: impl Into<String>) {
        let detail = detail.into();
        self.0.push(AdmissionReason {
            check,
            outcome,
            detail: NonEmptyString::from(if detail.is_empty() {
                "-".to_owned()
            } else {
                detail
            }),
            refs: Vec::new(),
        });
    }

    fn refuse(mut self, check: AdmissionCheck, detail: impl Into<String>) -> AdmitError {
        self.push(check, CheckOutcome::Fail, detail);
        AdmitError::Refused(Refusal {
            check,
            reasons: self.0,
            verb: self.1,
            setup: None,
        })
    }
}

impl Evaluation<'_> {
    /// What the run may spend, when it has a money limit.
    fn money_limit(&self) -> Option<u64> {
        self.run_authority
            .and_then(|authority| authority.max_spend_micro_usd)
    }
}

/// One call's authorization: whether the run may make it at all, from the
/// checks that read its terms and evidence (the requirement, the instance
/// and its pins, the call's shape, store authority, capability, delegation
/// and `packages`), with nothing charged, no use counted and no attempt
/// prepared. Admission makes a call from it, and reuse asks it of each read
/// a source recorded, under the reusing run's chain and authority.
pub(crate) struct Authorized {
    /// The requirement's and the instance's passes. Capability and
    /// delegation pass once admission has counted the call's uses against
    /// their bounds.
    reasons: Reasons,
    connector: Arc<LoadedConnector>,
    operation: OperationName,
    instance: ConnectorInstance,
    target: String,
    request_key: Option<String>,
    /// The call's one gate, which its intent binds.
    approval: Option<ApprovalText>,
    waits_for: Vec<ApprovalText>,
    capability: Capability,
    actor_ref: Reference,
    delegations: Delegations,
    mandate_ref: Option<Reference>,
    intent: OperationIntent,
    intent_digest: Digest,
    term_request: AttenuationRequest,
    /// The term derived for the intent, which proves capability and
    /// delegation together.
    term: AuthorityTerm,
    derivation: AuthorityDerivation,
}

impl Authorized {
    /// The connector the call is made on.
    pub(crate) fn connector(&self) -> &LoadedConnector {
        &self.connector
    }

    /// The operation's name on its connector.
    pub(crate) fn operation_name(&self) -> &OperationName {
        &self.operation
    }

    /// The operation, as its connector declares it.
    pub(crate) fn operation(&self) -> &ConnectorOperation {
        &self.connector.manifest.operations[&self.operation]
    }

    /// The instance the call runs under.
    pub(crate) fn instance(&self) -> &ConnectorInstance {
        &self.instance
    }

    /// What the call reaches at its provider.
    pub(crate) fn target(&self) -> &str {
        &self.target
    }

    /// The exact intent this call was authorized as.
    pub(crate) fn intent(&self) -> &OperationIntent {
        &self.intent
    }

    /// The digest of the authorized intent.
    pub(crate) fn intent_digest(&self) -> &Digest {
        &self.intent_digest
    }
}

/// Authorize one exact call.
pub(crate) fn authorize(evaluation: &Evaluation<'_>) -> Result<Authorized, AdmitError> {
    let mut reasons = Reasons(Vec::new(), None);
    let call = evaluation.call;

    // Requirement: the connector the step may use, and the operation on it.
    let (connector, operation) =
        match requirement(evaluation.step, evaluation.call, evaluation.context.scope) {
            Ok(found) => found,
            Err(detail) => return Err(reasons.refuse(AdmissionCheck::Requirement, detail)),
        };
    let manifest = &connector.manifest;
    let (operation_name, operation_spec, operation_digest) = connector
        .operation(operation.as_str())
        .map(|(name, spec, digest)| (name.clone(), spec, digest.clone()))
        .ok_or_else(|| {
            Reasons(Vec::new(), None).refuse(
                AdmissionCheck::Requirement,
                format!(
                    "connector {} declares no operation {operation}",
                    manifest.name
                ),
            )
        })?;
    reasons.pass(
        AdmissionCheck::Requirement,
        format!("{}/{operation_name}", manifest.name),
    );
    reasons.1 = Some(operation_spec.verb.authority_verb());

    // Instance: the one binding the call runs under, with its pins current.
    // An operation on a held resource runs under what a purchase holds for
    // it, found by the target its arguments name, never a selected instance.
    let instance = match leased_resource(evaluation, &connector, operation_spec) {
        Some(Ok(instance)) => instance,
        Some(Err(detail)) => return Err(reasons.refuse(AdmissionCheck::Instance, detail)),
        None => match standing_instance(
            evaluation.context,
            &connector,
            evaluation.run_authority,
            Some((evaluation.run_id, &evaluation.step.requirement)),
        ) {
            Ok(instance) => instance,
            Err(error) => {
                let kind = setup_reason(&error);
                let mut refusal = reasons.refuse(AdmissionCheck::Instance, error.to_string());
                if let (Some(kind), AdmitError::Refused(refusal)) = (kind, &mut refusal) {
                    refusal.setup = exact_setup(
                        &connector,
                        operation_spec,
                        operation_name,
                        evaluation,
                        kind,
                        refusal,
                    );
                }
                return Err(refusal);
            }
        },
    };
    if let Err(detail) = pins_current(&connector, &operation_name, &operation_digest, &instance) {
        return Err(reasons.refuse(AdmissionCheck::Instance, detail));
    }
    reasons.pass(
        AdmissionCheck::Instance,
        format!(
            "instance {} ({} placement, {} authority)",
            instance.instance_id,
            instance.placement.as_str(),
            instance.authority.kind()
        ),
    );

    // The call's shape: target, request key, amount, approval text. These
    // are the caller's errors, refused before any evidence is read.
    let shape = call_shape(evaluation, operation_spec, &instance);
    let (target, request_key, amount) = match shape {
        Ok(shape) => shape,
        Err(detail) => return Err(reasons.refuse(AdmissionCheck::Requirement, detail)),
    };
    // A store call reaching another package's stream, and every `private`
    // call, is made only under a term the host states (D21).
    let needs_term = if is_private(&connector) {
        Some(needs_a_term(
            &connector,
            &crate::paths::RunxPaths::resolve(evaluation.context.env, evaluation.context.cwd),
        ))
    } else {
        store_stream(evaluation, operation_spec)
            .ok()
            .flatten()
            .filter(|stream| stream.named)
            .map(|stream| {
                format!(
                    "{target} is another package's stream, which a package reads only under a term naming it, and the run's authority states none for this instance",
                    target = stream.target
                )
            })
    };
    let mut approval = approval_text(call, operation_spec);
    // A write the floor holds under `effects: ask` has no approval of its
    // own: the call's one gate carries the floor's reason.
    if evaluation.held_by_effects && approval.is_none() {
        approval = Some(ApprovalText {
            reason: format!(
                "Call {}/{operation_name}: the run's effects ask a person before a write with no approval of its own.",
                manifest.name
            ),
            gate_type: Some(WRITE_GATE.to_owned()),
        });
    }
    let mut waits_for = Vec::new();

    // Capability: what the principal can do at the provider.
    let capability = match capability::evidence(&CapabilityRequest {
        connector: &connector,
        instance: &instance,
        hosted: evaluation.context.hosted,
        env: evaluation.context.env,
        cwd: evaluation.context.cwd,
        actor_ref: evaluation
            .run_authority
            .and_then(|authority| authority.actor_ref.as_ref()),
    }) {
        Ok(capability) => capability,
        Err(fault) => {
            let mut unavailable = reasons.refuse(AdmissionCheck::Capability, fault.reason);
            if let (Some(kind), AdmitError::Refused(refusal)) = (fault.setup, &mut unavailable) {
                refusal.setup = exact_setup(
                    &connector,
                    operation_spec,
                    operation_name,
                    evaluation,
                    kind,
                    refusal,
                );
            }
            return Err(unavailable);
        }
    };
    let actor_ref = evaluation
        .run_authority
        .and_then(|authority| authority.actor_ref.clone())
        .unwrap_or_else(|| capability.term.principal_ref.clone());
    let delegated = match delegated_terms(
        &capability.term,
        &instance,
        evaluation.run_authority,
        evaluation.run_id,
        evaluation.clock,
    ) {
        Ok(delegated) => delegated,
        Err(detail) => return Err(reasons.refuse(AdmissionCheck::Delegation, detail)),
    };
    if let Some(detail) = needs_term.filter(|_| !delegated.stated) {
        return Err(reasons.refuse(AdmissionCheck::Delegation, detail));
    }
    // A call is admitted under the first term of the host's delegation that
    // covers it, as a single use would be; with none, under the first, whose
    // refusal says why.
    let operation_label = format!("{}/{operation_name}", connector.name);
    let probe = term_request(
        &instance,
        actor_ref.clone(),
        &operation_label,
        operation_spec,
        &target,
        Some(AuthorityUseLimit {
            total: Some(1),
            per_day: Some(1),
        }),
        evaluation.chain,
    );
    let paths = delegated.paths();
    let fix = memory_fix(evaluation, connector.name.as_str(), &paths);
    let probed = paths
        .iter()
        .map(|path| {
            derive(
                &capability,
                path,
                &probe,
                PROBED_CALL,
                Vec::new(),
                evaluation.clock.now(),
            )
            .err()
        })
        .collect::<Vec<_>>();
    // When the host's delegation refuses it under every term, each term the
    // host meant for this kind of call, one whose verbs hold the call's,
    // says what it lacks; a term for another verb says nothing it needs.
    // With none of them, every term says why.
    if paths.len() > 1
        && probed.iter().all(|refusal| {
            refusal
                .as_ref()
                .is_some_and(|refusal| matches!(refusal.parent, DerivationParent::Delegation(_)))
        })
    {
        let meant = |path: &Delegations| {
            path.terms
                .last()
                .is_some_and(|term| probe.verbs.iter().all(|verb| term.verbs.contains(verb)))
        };
        let pick = |meant_only: bool| {
            paths
                .iter()
                .zip(&probed)
                .filter(|(path, _)| !meant_only || meant(path))
                .filter_map(|(_, refusal)| refusal.as_ref())
                .map(|refusal| format!("{}: {}", refusal.by, refusal.why))
                .collect::<Vec<_>>()
        };
        let mut why = pick(true);
        if why.is_empty() {
            why = pick(false);
        }
        let why = why.join("; ");
        return Err(reasons.refuse(
            AdmissionCheck::Delegation,
            format!("no term covers this call: {why}{fix}"),
        ));
    }
    let delegations = probed
        .iter()
        .position(Option::is_none)
        .map_or_else(|| paths.first(), |index| paths.get(index))
        .cloned()
        .unwrap_or_default();
    if let Some(detail) = uncovered_package(evaluation.chain, &delegations) {
        return Err(reasons.refuse(AdmissionCheck::Delegation, format!("{detail}{fix}")));
    }
    // A call made from no package can't be covered by the packages a run
    // names.
    if evaluation.chain.is_empty()
        && evaluation
            .run_authority
            .is_some_and(|authority| authority.packages.is_some())
    {
        return Err(reasons.refuse(
            AdmissionCheck::Delegation,
            "the call is made from no package, so the run's packages cover nothing it is made from",
        ));
    }
    let mandate_ref = evaluation
        .run_authority
        .and_then(|authority| authority.mandate_ref.clone());
    let parent_limits = use_limits(&capability, &delegations.terms);
    if usage_approval_required(operation_spec, evaluation.money_limit(), &parent_limits) {
        // A scoped use bound is standing authority for provider usage. Without
        // one, one exact native approval authorizes this unpriced call; no
        // caller boolean or invented USD conversion can substitute for it.
        let usage = ApprovalText {
            reason: "This call may consume provider-account credits; no USD quote or bounded-use authority is available. Approve this exact call.".to_owned(),
            gate_type: Some("provider_usage".to_owned()),
        };
        match approval.as_mut() {
            None => approval = Some(usage),
            // The call already waits on a gate, which carries this reason
            // too, so the person's one approval is informed of both and
            // answers each.
            Some(gate) => {
                waits_for = vec![gate.clone(), usage.clone()];
                gate.reason = format!("{} {}", gate.reason, usage.reason);
            }
        }
    }
    let digests = digest(&call.inputs).and_then(|payload_digest| {
        let approval_digest = approval.as_ref().map(digest).transpose()?;
        // The act is bound into the intent, so its approval and custody are
        // the act's: a changed act is another call.
        let act_digest = call.act.as_ref().map(digest).transpose()?;
        // So is a claim: its record is part of what was approved.
        let claim_digest = call.claim.as_ref().map(digest).transpose()?;
        let intent = OperationIntent {
            connector: connector.name.clone(),
            manifest_digest: connector.manifest_digest.clone(),
            connector_digest: connector.connector_digest.clone(),
            operation: operation_name.clone(),
            operation_digest,
            instance_id: instance.instance_id.clone(),
            target: NonEmptyString::from(target.as_str()),
            payload_digest,
            request_key_digest: request_key.as_deref().map(|key| Digest::of(key.as_bytes())),
            amount,
            approval_digest,
            act_digest,
            claim_digest,
        };
        let intent_digest = digest(&intent)?;
        Ok((intent, intent_digest))
    });
    let (intent, intent_digest) = match digests {
        Ok(digests) => digests,
        Err(detail) => return Err(reasons.refuse(AdmissionCheck::Requirement, detail)),
    };
    let intent_uses = (!parent_limits.is_empty()).then(|| AuthorityUseLimit {
        total: Some(1),
        per_day: parent_limits
            .iter()
            .any(|limit| limit.per_day.is_some())
            .then_some(1),
    });
    let term_request = term_request(
        &instance,
        actor_ref.clone(),
        &operation_label,
        operation_spec,
        &target,
        intent_uses,
        evaluation.chain,
    );

    // Capability and delegation, proven together by deriving the term.
    let (term, derivation) = match derive(
        &capability,
        &delegations,
        &term_request,
        intent_digest.as_str(),
        Vec::new(),
        evaluation.clock.now(),
    ) {
        Ok(derived) => derived,
        Err(refusal) => {
            return Err(match refusal.parent {
                DerivationParent::Capability => {
                    reasons.refuse(AdmissionCheck::Capability, refusal.to_string())
                }
                DerivationParent::Delegation(_) => {
                    reasons.refuse(AdmissionCheck::Delegation, format!("{refusal}{fix}"))
                }
            });
        }
    };
    Ok(Authorized {
        reasons,
        connector,
        operation: operation_name,
        instance,
        target,
        request_key,
        approval,
        waits_for,
        capability,
        actor_ref,
        delegations,
        mandate_ref,
        intent,
        intent_digest,
        term_request,
        term,
        derivation,
    })
}

/// Admit one exact call: authorize it, then count its uses against their
/// bounds, charge it against the run's money limit, and find the act's
/// attempts.
pub(crate) fn admit(evaluation: &Evaluation<'_>) -> Result<Admitted, AdmitError> {
    let Authorized {
        mut reasons,
        connector,
        operation: operation_name,
        instance,
        target,
        request_key,
        approval,
        waits_for,
        capability,
        actor_ref,
        delegations,
        mandate_ref,
        intent,
        intent_digest,
        term_request,
        term,
        derivation,
    } = authorize(evaluation)?;
    let manifest = &connector.manifest;
    let operation_spec = &manifest.operations[&operation_name];
    // What the call spends, counted only under a money limit.
    let limit = evaluation.money_limit();
    let charge = limit
        .map(|_| spend::charge(operation_spec, intent.amount.as_ref()))
        .transpose()
        .map(|charge| charge.filter(|charge| charge.usd_micro > 0));

    // Custody: the act's attempts, from any run. A call recovers an
    // unsettled attempt of its own intent and is held by any other; a
    // bounded call takes the use of the attempt sequence it joins.
    let spends = matches!(charge, Ok(Some(_)));
    let custody = (crate::kernel::operation::kept_in_custody(operation_spec)
        || !use_limits(&capability, &delegations.terms).is_empty()
        || spends)
        .then(|| {
            EffectCustody::for_act(
                Arc::clone(evaluation.store),
                &intent,
                &intent_digest,
                evaluation.run_id,
            )
        });
    let usage = UsageLedger::new(Arc::clone(evaluation.store));
    let now = crate::time::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    // The bounded evidence uses the act's sequence `use_key` takes for the
    // intent `attempted`: one of each bounded term, however many attempts
    // recover the sequence.
    let covers = |use_key: &str, attempted: &str| -> Result<Vec<UseCover>, UsageError> {
        let mut covers = Vec::new();
        for parent in std::iter::once(&capability.term).chain(delegations.terms.iter()) {
            let Some(limit) = &parent.bounds.uses else {
                continue;
            };
            covers.push(usage.cover(
                &format!("term:{}", parent.term_id),
                limit,
                use_key,
                attempted,
                evaluation.run_id,
                now,
            )?);
        }
        Ok(covers)
    };
    let state = |error: &dyn std::fmt::Display| AdmitError::State(error.to_string());
    // What the claim's link names is read first, before anything here can
    // settle or send a prior attempt, and custody is kept where it says.
    let custody = match (custody, evaluation.claim) {
        (Some(custody), Some(claim)) => Some(linked(
            custody,
            claim,
            intent_digest.as_str(),
            evaluation.reconciliation,
        )?),
        (custody, _) => custody,
    };
    let (pending, done, use_key, custody_head, custody_sequence, untaken) = match &custody {
        Some(custody) => {
            let mut stands = custody.custody().map_err(|error| state(&error))?;
            if let Some(pending) = stands.pending.clone() {
                let other = held(&pending, intent_digest.as_str(), mandate_ref.as_ref());
                // A person's retry of an attempt custody holds no evidence
                // of is their saying it didn't take effect, when it's another
                // intent's or this one can't be sent again unseen: the
                // attempt settles rejected, keeping what it used and spent,
                // and the call goes under the same key as a new attempt,
                // counted anew. Evidence comes first: an attempt that read
                // back or was acknowledged settles by its own recovery.
                if evaluation.reconciliation == Some(crate::effects::Reconciliation::Retried)
                    && pending.acknowledgement.is_none()
                    && pending.readback.is_none()
                    && (other.is_some()
                        || !super::operation::resends_safely(
                            manifest,
                            operation_spec,
                            evaluation.retry_unknown_outcomes,
                        ))
                {
                    let use_key = custody.use_key(stands.sequence, &pending.intent_digest);
                    let used =
                        covers(&use_key, &pending.intent_digest).map_err(|error| state(&error))?;
                    let spent = spend::settle(evaluation.store, evaluation.run_id, &use_key)
                        .map_err(|error| state(&error))?;
                    custody
                        .rejected(UNTAKEN.to_owned(), &used, false, spent)
                        .map_err(|error| state(&error))?;
                    stands = custody.custody().map_err(|error| state(&error))?;
                } else if let Some(reason) = other {
                    return Err(AdmitError::Held {
                        plan_digest: pending.intent_digest,
                        idempotency_key: pending.idempotency_key,
                        reason: reason.to_owned(),
                    });
                }
            }
            // Another call may have attempted it since.
            if let Some(pending) = &stands.pending
                && let Some(reason) = held(pending, intent_digest.as_str(), mandate_ref.as_ref())
            {
                return Err(AdmitError::Held {
                    plan_digest: pending.intent_digest.clone(),
                    idempotency_key: pending.idempotency_key.clone(),
                    reason: reason.to_owned(),
                });
            }
            // A claim that takes an attempt it didn't make further is
            // linked to it before anything moves.
            if let (Some((claim, role)), Some(pending)) = (evaluation.claim, &stands.pending) {
                let named = super::claim_link::entries(custody.store(), claim, role)
                    .map_err(|error| state(&error))?
                    .iter()
                    .any(|entry| entry.attempted == pending.attempted);
                if !named {
                    custody
                        .join((claim, role), pending, stands.sequence)
                        .map_err(|error| state(&error))?;
                }
            }
            // A key means one intent (D34): an act its key finalized is done,
            // and a call of it under that key acts no further, unless runx's
            // own store has lost what it wrote, when it opens a new sequence
            // as a repeated act does.
            let done = stands.done.filter(|done| {
                intent.request_key_digest.is_some()
                    && !evaluation.lost_by_store.contains(&done.receipt_id)
            });
            // An unsettled attempt is recovered with the use it recorded,
            // never one this runx would derive.
            let use_key = stands
                .pending
                .as_ref()
                .and_then(|pending| pending.pinned.use_key.clone())
                .unwrap_or_else(|| custody.use_key(stands.sequence, intent_digest.as_str()));
            (
                stands.pending,
                done,
                Some(use_key),
                stands.head,
                stands.sequence,
                stands.untaken,
            )
        }
        None => (None, None, None, 0, 0, false),
    };
    let mut usage_covers = Vec::new();
    if done.is_none()
        && let Some(use_key) = &use_key
    {
        match covers(use_key, intent_digest.as_str()) {
            Ok(covered) => usage_covers = covered,
            Err(error @ (UsageError::TotalExhausted | UsageError::DailyExhausted)) => {
                return Err(reasons.refuse(
                    AdmissionCheck::Delegation,
                    format!("bounded authority use was refused: {error}"),
                ));
            }
            Err(error) => return Err(AdmitError::State(error.to_string())),
        }
    }
    reasons.pass(
        AdmissionCheck::Capability,
        format!(
            "{} covers {} on {target}",
            capability.source,
            operation_spec
                .scopes
                .iter()
                .map(|scope| scope.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    );
    reasons.pass(
        AdmissionCheck::Delegation,
        if delegations.terms.is_empty() {
            "the principal acts directly"
        } else {
            "each delegation link was minted from its predecessor and covers the call"
        },
    );

    // Cost: the call fits what is left of the run's money limit. A call
    // whose operation quotes a charge needs one (D33): a run that states
    // none refuses it, saying how to state one. A charge with no quote can't
    // be counted by a limit, so it waits on the person's approval of that
    // exact call unless a use bound covers it (above).
    let spend = match (limit, charge) {
        (None, _) if done.is_some() => None,
        (None, _) => match unlimited_charge(operation_spec) {
            Some(detail) => return Err(reasons.refuse(AdmissionCheck::Cost, detail)),
            None => None,
        },
        _ if done.is_some() => {
            reasons.pass(
                AdmissionCheck::Cost,
                "the act is already done under its key, so the call spends nothing",
            );
            None
        }
        (Some(_), Err(detail)) => return Err(reasons.refuse(AdmissionCheck::Cost, detail)),
        (Some(_), Ok(None)) => {
            reasons.pass(
                AdmissionCheck::Cost,
                "the call spends nothing against the run's limit",
            );
            None
        }
        (Some(limit), Ok(Some(charge))) => {
            // An unsettled attempt is recovered against the reservation it
            // recorded.
            let reserved = pending
                .as_ref()
                .and_then(|pending| pending.pinned.spend.clone());
            let (spend_run, spend_key) = match (reserved, use_key.clone()) {
                (Some(reserved), _) => (reserved.run_id, reserved.spend_key),
                (None, Some(use_key)) => (evaluation.run_id.to_owned(), use_key),
                (None, None) => {
                    return Err(AdmitError::State(
                        "a call that spends is not in custody".to_owned(),
                    ));
                }
            };
            match spend::cover(
                evaluation.store,
                &spend_run,
                limit,
                &spend_key,
                intent_digest.as_str(),
                charge.usd_micro,
            ) {
                Ok(_) => {}
                Err(error @ SpendError::Exceeded { .. }) => {
                    return Err(reasons.refuse(AdmissionCheck::Cost, error.to_string()));
                }
                Err(error) => return Err(AdmitError::State(error.to_string())),
            }
            reasons.pass(
                AdmissionCheck::Cost,
                format!(
                    "{} micro-USD within the run's limit of {limit}",
                    charge.usd_micro
                ),
            );
            Some(Spending {
                limit,
                charge,
                run_id: spend_run,
                spend_key,
            })
        }
    };

    // Approval: the operation's floor or the step's gate. An act already done
    // under its key is done again by nobody, so nothing is approved.
    let decision = match &approval {
        Some(_) if done.is_some() => {
            reasons.pass(
                AdmissionCheck::Approval,
                "the act is already done under its key, so nothing is sent to approve",
            );
            AdmissionDecision::Admit
        }
        Some(_) => {
            reasons.push(
                AdmissionCheck::Approval,
                CheckOutcome::Required,
                if operation_spec.approval == ApprovalFloor::Required {
                    "the operation requires approval of this exact intent"
                } else if evaluation.held_by_effects {
                    "the run's effects ask a person to approve this exact intent"
                } else {
                    "the step requires approval of this exact intent"
                },
            );
            AdmissionDecision::NeedsResolution
        }
        None => {
            reasons.pass(AdmissionCheck::Approval, "no approval floor applies");
            AdmissionDecision::Admit
        }
    };

    // Implementation: the instance's placement executes the operation.
    let stood_in = evaluation.fixture_stand_in
        && instance.placement == Placement::Hosted
        && !manifest.implements(operation_spec, Placement::Hosted);
    if !stood_in && let Err(detail) = executable(manifest, operation_spec, instance.placement) {
        return Err(reasons.refuse(
            AdmissionCheck::Implementation,
            format!("{}/{operation_name}: {detail}", manifest.name),
        ));
    }
    reasons.pass(
        AdmissionCheck::Implementation,
        format!("{} placement", instance.placement.as_str()),
    );

    // Tolerance: what this use accepts when the outcome is unknown.
    if let Err(detail) = tolerance(evaluation, operation_spec) {
        return Err(reasons.refuse(AdmissionCheck::Tolerance, detail));
    }
    reasons.pass(
        AdmissionCheck::Tolerance,
        "within the operation's guarantees",
    );

    let admitted = decision == AdmissionDecision::Admit;
    Ok(Admitted {
        admission: Admission {
            decision,
            intent,
            intent_digest,
            reasons: reasons.0,
            execution_term: admitted.then_some(term),
            derivation: admitted.then_some(derivation),
        },
        connector,
        operation: operation_name,
        instance,
        capability,
        actor_ref,
        delegations,
        mandate_ref,
        custody,
        pending,
        done,
        custody_head,
        custody_sequence,
        untaken,
        usage_covers,
        spend,
        use_key,
        target,
        request_key,
        approval,
        waits_for,
        term_request,
        clock: evaluation.clock.clone(),
    })
}

/// The attempt `claim`'s link for `role` names last, as custody holds it:
/// custody opened by the key the link recorded, never by the one this runx
/// derives for the act, and that exact attempt with what followed it. None
/// when the claim links no attempt for the role; an attempt custody doesn't
/// hold at the version its link names is a store that lost what it
/// committed in one batch, and is said so.
fn linked_attempt(
    store: &Arc<KernelStore>,
    claim: &ClaimId,
    role: Role,
) -> Result<Option<(EffectCustody, Followed)>, AdmitError> {
    let state = |error: &dyn std::fmt::Display| AdmitError::State(error.to_string());
    let entries = super::claim_link::entries(store, claim, role).map_err(|error| state(&error))?;
    let Some(entry) = entries.last() else {
        return Ok(None);
    };
    let custody = EffectCustody::for_key(Arc::clone(store), entry.custody.clone());
    let followed = custody
        .followed(entry.attempted)
        .map_err(|error| state(&error))?
        .ok_or_else(|| {
            AdmitError::State(format!(
                "custody holds no attempt at version {} of {}, which the claim's link names, though each is committed with the other",
                entry.attempted, entry.custody
            ))
        })?;
    Ok(Some((custody, followed)))
}

/// Whether custody recorded a refusal its provider proved for the attempt
/// `claim`'s act links: it settles the claim refused, with nobody asked and
/// nothing sent (run-across-upgrades.md §3, "Recovery reads the links
/// first"), as the call's admission says. A link custody can't answer is
/// said so.
pub(crate) fn refused_by_custody(
    store: &Arc<KernelStore>,
    claim: &ClaimId,
) -> Result<bool, String> {
    match linked_attempt(store, claim, Role::Act) {
        Ok(Some((
            _,
            Followed {
                settled: Some(Settled::Rejected { code }),
                ..
            },
        ))) => Ok(code != UNTAKEN),
        Ok(_) => Ok(false),
        Err(AdmitError::State(message)) => Err(message),
        Err(other) => Err(format!("{other:?}")),
    }
}

/// The custody a call under `claim` is admitted with, checked against the
/// attempt its claim's link names (run-across-upgrades.md §3, "The link").
/// Custody is opened where the link says, and the exact attempt is read
/// there, so a runx that keys the act otherwise than the one that attempted
/// it still finds it. A sequence its provider refused settles the claim
/// refused. An attempt of another intent holds the call, with nothing sent,
/// until a person's retry says it didn't take effect. One their retry
/// already said so of proves nothing at the provider, and only their retry
/// sends it again. A claim with no link yet made no attempt, and is admitted
/// with the custody this runx keys.
fn linked(
    custody: EffectCustody,
    (claim, role): (&ClaimId, Role),
    intent_digest: &str,
    reconciliation: Option<crate::effects::Reconciliation>,
) -> Result<EffectCustody, AdmitError> {
    let Some((linked, followed)) = linked_attempt(custody.store(), claim, role)? else {
        // A claim made by a runx that links has no link only when it made no
        // attempt. One made without linking shows nothing by its links:
        // taken further with nobody asked, it waits on the person's retry.
        if !claim.links && reconciliation == Some(crate::effects::Reconciliation::Evidence) {
            return Err(AdmitError::Held {
                plan_digest: intent_digest.to_owned(),
                idempotency_key: String::new(),
                reason: "the claim was made by a runx that kept no link to its act's attempts, so whether it was sent can't be read: it waits on its retry".to_owned(),
            });
        }
        return Ok(custody);
    };
    let retried = reconciliation == Some(crate::effects::Reconciliation::Retried);
    let attempt = followed.attempt;
    // How the attempt's sequence settled comes first: a refusal its provider
    // proved settles the claim, whatever this runx makes of the call now.
    match followed.settled {
        Some(Settled::Rejected { code }) if code != UNTAKEN => Err(AdmitError::Rejected {
            plan_digest: attempt.intent_digest,
            idempotency_key: attempt.idempotency_key,
            code,
        }),
        Some(Settled::Rejected { .. }) if !retried => Err(AdmitError::Held {
            plan_digest: attempt.intent_digest,
            idempotency_key: attempt.idempotency_key,
            reason: "a person's retry said the attempt this call's claim made didn't take effect, and only their retry sends it again".to_owned(),
        }),
        // An attempt of another intent may have reached its provider: with
        // nobody asked nothing is sent, and a person's retry is their word
        // that it didn't take effect, which settles it as any retry does.
        _ if attempt.intent_digest != intent_digest && !retried => Err(AdmitError::Held {
            plan_digest: attempt.intent_digest,
            idempotency_key: attempt.idempotency_key,
            reason: "the attempt this call's claim made carried another intent than this runx makes of the call; nothing is sent".to_owned(),
        }),
        _ => Ok(linked),
    }
}

fn held(
    pending: &Pending,
    intent_digest: &str,
    mandate_ref: Option<&Reference>,
) -> Option<&'static str> {
    if pending.intent_digest != intent_digest {
        return Some(
            "an unsettled attempt of this act carries another intent, so this call waits on its retry until that attempt settles",
        );
    }
    if pending.mandate_ref.as_ref() != mandate_ref {
        return Some(
            "an unsettled attempt of this act was admitted under another mandate, so this call waits on its retry until that attempt settles",
        );
    }
    None
}

/// The readiness of every operation a skill's connectors block lists, from
/// the instances and evidence present here and the grants `authority` states,
/// for calls made from `chain`. A projection, never an admission.
#[allow(clippy::too_many_arguments)]
pub(crate) fn skill_readiness(
    skill_dir: &Path,
    requirements: &BTreeMap<String, ConnectorRequirement>,
    calls: &[runx_parser::WorkflowStep],
    authority: Option<&RunAuthority>,
    chain: &[crate::identity::ChainLink],
    env: &BTreeMap<String, String>,
    cwd: &Path,
    run_id: &str,
) -> Result<Vec<Readiness>, String> {
    let scope = ConnectorScope::in_project(skill_dir, &crate::paths::RunxPaths::resolve(env, cwd))
        .map_err(|error| error.to_string())?;
    project(
        &scope,
        requirements,
        calls,
        authority,
        chain,
        env,
        (cwd, run_id),
    )
}

/// The one store key a method's declared prerequisite names. Admission's
/// scope and authority checks still apply, and only the head's version and
/// validation result leave the driver.
pub(crate) fn observe_setup_record(
    context: Context<'_>,
    store: &Arc<KernelStore>,
    chain: &[crate::identity::ChainLink],
    authority: Option<&RunAuthority>,
    stream: &str,
    key: &str,
    record: (&str, &jsonschema::Validator),
) -> Result<(u64, bool), String> {
    let caller = chain.last().ok_or("setup record has no owning package")?;
    let connector = context
        .scope
        .named("store")
        .map_err(|error| error.to_string())?;
    let operation =
        OperationName::new("key.inspect").ok_or("store inspection has no operation name")?;
    let step = OperationStepTarget {
        requirement: "store".to_owned(),
        operation: Some(operation.clone()),
        from: Vec::new(),
        declared: Some(ConnectorRequirement {
            manifest_digest: Some(connector.manifest_digest.clone()),
            operations: vec![operation],
            choose: None,
            from: Vec::new(),
        }),
        loaded: None,
        claims: None,
    };
    let call = OperationCall {
        inputs: JsonObject::from([
            ("stream".to_owned(), JsonValue::String(stream.to_owned())),
            ("key".to_owned(), JsonValue::String(key.to_owned())),
        ]),
        ..OperationCall::default()
    };
    let authorized = authorize(&Evaluation {
        step: &step,
        call: &call,
        retry_unknown_outcomes: false,
        fixture_stand_in: false,
        run_authority: authority,
        held_by_effects: false,
        store,
        run_id: INSPECTION,
        chain,
        context,
        clock: &INSPECTION_CLOCK,
        reconciliation: None,
        claim: None,
        lost_by_store: Vec::new(),
    })
    .map_err(|error| match error {
        AdmitError::Refused(refusal) => refusal.message(),
        _ => "could not authorize the setup record read".to_owned(),
    })?;
    if authorized.approval.is_some()
        || !use_limits(&authorized.capability, &authorized.delegations.terms).is_empty()
    {
        return Err("the setup record read needs a separately admitted use".to_owned());
    }
    let instance = &authorized.instance;
    let credentials = match &instance.authority {
        InstanceAuthority::Secret { .. } => Some(super::operation::credentials::from_secret(
            context.env,
            context.cwd,
            &connector,
            instance,
        )?),
        InstanceAuthority::Environment {
            credential,
            variable,
            ..
        } => Some(super::operation::credentials::from_environment(
            context.env,
            &connector,
            credential,
            variable,
        )?),
        InstanceAuthority::Public => None,
        _ => return Err("record setup requires the workspace's store connection".to_owned()),
    };
    let password = credentials
        .as_ref()
        .map(|secret| secret.field("password"))
        .transpose()?;
    crate::drivers::store::observe_setup_record(
        caller.package.as_str(),
        &caller.owner,
        stream,
        key,
        record,
        &instance.parameters,
        context.env,
        password,
    )
    .map_err(|error| error.to_string())
}

/// Admit the operations a step declares it may call, `allowed` on the
/// connectors `requirements` holds, before any call names its inputs: each
/// one projected from the checks an exact call's admission runs, from the
/// instances, evidence and grants here and the run's own authority, and the
/// first that fails refuses the step with its reason, as the call would be.
/// A connector chosen at run time is admitted when any its requirement
/// allows can be.
pub(crate) fn admit_declared(
    requirements: &BTreeMap<String, ConnectorRequirement>,
    allowed: &[runx_contracts::AllowedOperation],
    run_authority: Option<&RunAuthority>,
    chain: &[crate::identity::ChainLink],
    run_id: &str,
    clock: &crate::RunClock,
    context: Context<'_>,
) -> Result<(), AdmitError> {
    let caller = Caller {
        authority: run_authority,
        chain,
        run_id,
        clock,
        starting: true,
    };
    for allowed in allowed {
        let key = allowed.requirement.as_str();
        let Some(requirement) = requirements.get(key) else {
            return Err(Reasons(Vec::new(), None).refuse(
                AdmissionCheck::Requirement,
                format!("the step's calls name {key}, which it requires no connector for"),
            ));
        };
        let Some(operation) = OperationName::new(allowed.operation.as_str()) else {
            return Err(Reasons(Vec::new(), None).refuse(
                AdmissionCheck::Requirement,
                format!(
                    "the step's calls name {key}/{}, which is no operation name",
                    allowed.operation
                ),
            ));
        };
        let references = requirement.references(key);
        let mut refusals = Vec::new();
        for reference in &references {
            let (projected, verb) = readiness(
                key,
                reference,
                requirement,
                &operation,
                &[],
                caller,
                context,
            );
            if projected.ready {
                refusals.clear();
                break;
            }
            refusals.push((
                *reference,
                Refusal {
                    check: projected
                        .reasons
                        .iter()
                        .find(|reason| reason.outcome == CheckOutcome::Fail)
                        .map_or(AdmissionCheck::Requirement, |reason| reason.check),
                    reasons: projected.reasons,
                    verb,
                    setup: None,
                },
            ));
        }
        if let Some(refusal) = every_choice_refused(key, &operation, refusals) {
            return Err(AdmitError::Refused(refusal));
        }
    }
    Ok(())
}

/// Which connector of the slot `key` serves a call of `operation`: the first
/// in the slot's order that's ready for it, connected and within the run's
/// money limit, so one that would need the person never asks them while a
/// later one can serve. When none can and connecting one would let it, the
/// call waits on the person connecting any one of them, each with why it
/// can't serve now and what it costs (§7.2.5); with none to connect, the
/// refusal names each connector and why.
pub(crate) fn slot_choice(
    key: &str,
    requirement: &ConnectorRequirement,
    operation: &OperationName,
    authority: Option<&RunAuthority>,
    (chain, run_id, clock): (&[crate::identity::ChainLink], &str, &crate::RunClock),
    context: Context<'_>,
) -> Result<crate::effects::SlotChoice, SlotRefused> {
    let caller = Caller {
        authority,
        chain,
        run_id,
        clock,
        starting: false,
    };
    let mut refused = Vec::new();
    let mut choices = Vec::new();
    for reference in &requirement.from {
        let (projected, verb) =
            readiness(key, reference, requirement, operation, &[], caller, context);
        if projected.ready {
            return Ok(crate::effects::SlotChoice {
                connector: reference.clone(),
                verb,
                passed: refused
                    .into_iter()
                    .map(|(reference, refusal): (&String, Refusal)| {
                        (reference.clone(), refusal.message())
                    })
                    .collect(),
            });
        }
        let check = projected
            .reasons
            .iter()
            .find(|reason| reason.outcome == CheckOutcome::Fail)
            .map_or(AdmissionCheck::Requirement, |reason| reason.check);
        choices.push(projected.clone());
        let setup = projected
            .setup
            .is_some()
            .then(|| Box::new(projected.clone()));
        refused.push((
            reference,
            Refusal {
                check,
                reasons: projected.reasons,
                verb,
                setup,
            },
        ));
    }
    if choices.iter().any(|choice| choice.setup.is_some()) {
        return Err(SlotRefused::Setup(Box::new(
            runx_contracts::SetupRequirement::Slot {
                slot: key.into(),
                operation: operation.clone(),
                choices,
                money_limit_micro_usd: authority
                    .and_then(|authority| authority.max_spend_micro_usd),
            },
        )));
    }
    Err(SlotRefused::Refused(
        every_choice_refused(
            key,
            operation,
            refused
                .into_iter()
                .map(|(reference, refusal)| (reference.as_str(), refusal))
                .collect(),
        )
        .map_or_else(
            || {
                Reasons(Vec::new(), None).refuse(
                    AdmissionCheck::Requirement,
                    format!("slot {key} lists no connector"),
                )
            },
            AdmitError::Refused,
        ),
    ))
}

/// How `connector` stands for `operation`, or its first operation: a run's
/// `connector.connect` waits on the person connecting it when it has no
/// connection (control.md §7, skill-composition §7, edge 26).
pub(crate) fn connection_readiness(
    connector: &str,
    operation: Option<&OperationName>,
    evaluation: &Evaluation<'_>,
) -> Result<Readiness, String> {
    let loaded = evaluation
        .context
        .scope
        .connector(connector)
        .map_err(|error| error.to_string())?;
    let operation = operation
        .cloned()
        .or_else(|| loaded.manifest.operations.keys().next().cloned())
        .ok_or_else(|| format!("connector {connector} has no operation"))?;
    let requirement = ConnectorRequirement {
        operations: vec![operation.clone()],
        manifest_digest: None,
        choose: None,
        from: Vec::new(),
    };
    let (projected, _) = readiness(
        connector,
        connector,
        &requirement,
        &operation,
        &[],
        Caller {
            authority: evaluation.run_authority,
            chain: evaluation.chain,
            run_id: evaluation.run_id,
            clock: evaluation.clock,
            starting: false,
        },
        evaluation.context,
    );
    Ok(projected)
}

/// Why no connector of a slot serves a call: it waits on the person
/// connecting one, or it's refused.
pub(crate) enum SlotRefused {
    Setup(Box<runx_contracts::SetupRequirement>),
    Refused(AdmitError),
}

/// The refusal of a step whose every choice for `key` refused `operation`:
/// the one choice's own, or, when the run may choose among several, one
/// naming each choice with why it can't serve, so whichever the run meant
/// to choose, its reason is there.
fn every_choice_refused(
    key: &str,
    operation: &OperationName,
    refusals: Vec<(&str, Refusal)>,
) -> Option<Refusal> {
    if refusals.len() < 2 {
        return refusals.into_iter().next().map(|(_, refusal)| refusal);
    }
    let detail = refusals
        .iter()
        .map(|(reference, refusal)| format!("{reference}: {}", refusal.message()))
        .collect::<Vec<_>>()
        .join("; ");
    let (_, first) = refusals.into_iter().next()?;
    let mut reasons = Reasons(Vec::new(), None);
    reasons.push(
        first.check,
        CheckOutcome::Fail,
        format!("no connector slot {key} lists can serve {key}/{operation}: {detail}"),
    );
    Some(Refusal {
        check: first.check,
        reasons: reasons.0,
        verb: first.verb,
        setup: None,
    })
}

/// The readiness of every operation of one connector in the workspace at
/// `cwd`, as if a skill required all of them.
pub fn connector_readiness(
    connector: &LoadedConnector,
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Result<Vec<Readiness>, String> {
    connector_readiness_at(connector, env, cwd, cwd)
}

pub fn connector_readiness_at(
    connector: &LoadedConnector,
    env: &BTreeMap<String, String>,
    cwd: &Path,
    scope_directory: &Path,
) -> Result<Vec<Readiness>, String> {
    let scope =
        ConnectorScope::in_project(scope_directory, &crate::paths::RunxPaths::resolve(env, cwd))
            .map_err(|error| error.to_string())?;
    let requirement = ConnectorRequirement {
        operations: connector.manifest.operations.keys().cloned().collect(),
        manifest_digest: Some(connector.manifest_digest.clone()),
        choose: None,
        from: Vec::new(),
    };
    project(
        &scope,
        &BTreeMap::from([(connector.name.as_str().to_owned(), requirement)]),
        &[],
        None,
        &[],
        env,
        (cwd, INSPECTION),
    )
}

fn project(
    scope: &ConnectorScope,
    requirements: &BTreeMap<String, ConnectorRequirement>,
    calls: &[runx_parser::WorkflowStep],
    authority: Option<&RunAuthority>,
    chain: &[crate::identity::ChainLink],
    env: &BTreeMap<String, String>,
    (cwd, run_id): (&Path, &str),
) -> Result<Vec<Readiness>, String> {
    let store = super::store::KernelStore::for_project(&crate::paths::RunxPaths::resolve(env, cwd))
        .map_err(|error| error.to_string())?;
    let instances = Instances::new(store);
    let hosted = HostedClient::default();
    let context = Context {
        scope,
        instances: &instances,
        hosted: &hosted,
        env,
        cwd,
    };
    // Projected as the root's admission would resolve it: once, where the
    // root starts, so a child package's own scope never resolves the root's
    // delegations. An authority resolved there already is taken as it is.
    let resolved = authority
        .cloned()
        .map(|mut authority| {
            if authority
                .delegations
                .iter()
                .all(|delegation| delegation.resource_ref.is_some())
            {
                Ok(authority)
            } else {
                resolve(&mut authority, context).map(|()| authority)
            }
        })
        .transpose()?;
    let authority = resolved.as_ref();
    // A connector chosen at run time may be any its requirement allows, so
    // each is projected.
    Ok(requirements
        .iter()
        .flat_map(|(key, requirement)| {
            requirement
                .references(key)
                .into_iter()
                .flat_map(move |reference| {
                    requirement.operations.iter().map(move |operation| {
                        readiness(
                            key,
                            reference,
                            requirement,
                            operation,
                            calls,
                            Caller {
                                authority,
                                chain,
                                run_id,
                                clock: &INSPECTION_CLOCK,
                                starting: false,
                            },
                            context,
                        )
                        .0
                    })
                })
        })
        .collect())
}

/// The instance a call runs under outside a purchase's hold: the grant the
/// run's host states for the connector, else the operator's selection, else
/// the credential whose variable is set, else the connector's public
/// instance. Admission and readiness both resolve here.
fn standing_instance(
    context: Context<'_>,
    connector: &LoadedConnector,
    authority: Option<&RunAuthority>,
    use_at: Option<(&str, &str)>,
) -> Result<ConnectorInstance, super::instances::InstanceError> {
    let selected = use_at.and_then(|(run, requirement)| {
        authority?
            .connections
            .get(&connection_use(run, requirement, connector))
    });
    let instance = match authority.and_then(|authority| authority.grants.get(&connector.name)) {
        Some(grant_id) => super::instances::stated(
            context.instances,
            connector,
            grant_id.as_str(),
            context.hosted,
            context.env,
            context.cwd,
        ),
        None => match selected {
            Some(selection) => context
                .instances
                .resolve_confirmed(connector, &selection.instance_id),
            None => context.instances.resolve(connector, context.env),
        },
    }?;
    if selected.is_some_and(|selection| {
        selection.instance_id != instance.instance_id
            || selection.principal != instance.principal_uri
            || instance.binding_digest().as_ref().ok() != Some(&selection.binding_digest)
    }) {
        return Err(super::instances::InstanceError::SelectionChanged {
            instance_id: instance.instance_id.to_string(),
        });
    }
    Ok(instance)
}

fn connection_use(run_id: &str, requirement: &str, connector: &LoadedConnector) -> NonEmptyString {
    connection_address(run_id, requirement, &connector.name)
}

fn connection_address(
    run_id: &str,
    requirement: &str,
    connector: &runx_contracts::connector::ConnectorName,
) -> NonEmptyString {
    crate::execution::run_record::request_address(run_id, &format!("{requirement}={connector}"))
        .into()
}

pub(crate) fn confirmed_choices(
    rows: &[Readiness],
    run_id: &str,
    paths: &crate::paths::RunxPaths,
) -> Result<runx_contracts::admission::ConnectionSelections, String> {
    let mut choices = runx_contracts::admission::ConnectionSelections::new();
    let instances =
        Instances::new(KernelStore::for_project(paths).map_err(|error| error.to_string())?);
    for row in rows.iter().filter(|row| row.ready) {
        let (Some(id), Some(connector)) = (&row.instance_id, &row.connector) else {
            continue;
        };
        let Some(record) = instances
            .get(id.as_str())
            .map_err(|error| error.to_string())?
        else {
            continue;
        };
        if !record.revoked && record.instance.connector == *connector {
            choices.insert(
                connection_address(run_id, row.requirement.as_str(), connector),
                runx_contracts::admission::ConnectionSelection::of(&record.instance)
                    .map_err(|error| error.to_string())?,
            );
        }
    }
    Ok(choices)
}

fn setup_reason(error: &super::instances::InstanceError) -> Option<ConnectorSetupReason> {
    use super::instances::InstanceError;
    match error {
        InstanceError::NotSelected { .. } | InstanceError::Missing { .. } => {
            Some(ConnectorSetupReason::MissingInstance)
        }
        InstanceError::SeveralVariables { .. } => Some(ConnectorSetupReason::AmbiguousCredential),
        InstanceError::EnvironmentUnusable { .. } => Some(ConnectorSetupReason::UnusableCredential),
        InstanceError::Revoked { .. } => Some(ConnectorSetupReason::RevokedInstance),
        InstanceError::SelectionChanged { .. } => Some(ConnectorSetupReason::StaleBinding),
        _ => None,
    }
}

fn exact_setup(
    connector: &LoadedConnector,
    operation: &ConnectorOperation,
    name: OperationName,
    evaluation: &Evaluation<'_>,
    reason: ConnectorSetupReason,
    refusal: &Refusal,
) -> Option<Box<Readiness>> {
    if evaluation.reconciliation.is_some()
        || evaluation.call.confirms.is_some()
        || input_conforms(operation, &evaluation.call.inputs).is_err()
    {
        return None;
    }
    let mut setup = super::connector_setup::operation_setup(connector, operation, reason)?;
    if !limit_to_stated_grant(&mut setup, evaluation.run_authority, reason) {
        return None;
    }
    if let Some(declared) = &evaluation.step.declared {
        serve_the_whole_use(&mut setup, connector, &declared.operations);
    }
    let (cwd, env) = (evaluation.context.cwd, evaluation.context.env);
    let paths = crate::paths::RunxPaths::resolve(env, cwd);
    setup.skill_scope = evaluation.chain.last().map(|link| paths.named(&link.root));
    let requirement = &evaluation.step.requirement;
    setup
        .uses
        .push(connection_use(evaluation.run_id, requirement, connector));
    let arguments = JsonValue::Object(evaluation.call.inputs.clone());
    setup.target = operation.target.as_ref().and_then(|target| {
        target
            .template
            .render_string(&TemplateInputs {
                arguments: Some(&arguments),
                ..TemplateInputs::default()
            })
            .ok()
            .and_then(NonEmptyString::new)
    });
    setup_candidates(
        &mut setup,
        evaluation.context,
        connector,
        name.clone(),
        evaluation.run_authority,
    );
    Some(Box::new(Readiness {
        requirement: requirement.as_str().into(),
        connector: Some(connector.name.clone()),
        operation: name,
        instance_id: None,
        placement: None,
        ready: false,
        reasons: refusal.reasons.clone(),
        setup: Some(setup),
        cost: operation.cost.clone(),
    }))
}

/// A host's grant is an upper bound. Only its known missing credential has
/// an in-place repair, and that repair can never select a replacement grant.
fn limit_to_stated_grant(
    setup: &mut runx_contracts::admission::ConnectorSetupRequirement,
    authority: Option<&RunAuthority>,
    reason: ConnectorSetupReason,
) -> bool {
    use runx_contracts::admission::ConnectorSetupChoice;
    let Some(grant_id) =
        authority.and_then(|authority| authority.grants.get(&setup.binding.connector))
    else {
        return true;
    };
    if reason != ConnectorSetupReason::UnusableCredential
        || !setup
            .choices
            .iter()
            .any(|choice| matches!(choice, ConnectorSetupChoice::BeginConnect { .. }))
    {
        return false;
    }
    setup.choices = vec![ConnectorSetupChoice::RestoreHostedGrant {
        grant_id: grant_id.clone(),
    }];
    true
}

/// Every operation of one declared use runs under the use's one selection,
/// so what's set up for any of them is asked to serve the scopes of each:
/// set up for one alone, it would stand in for the others and fail them,
/// and setting up for those would fail this one again.
fn serve_the_whole_use(
    setup: &mut runx_contracts::admission::ConnectorSetupRequirement,
    connector: &LoadedConnector,
    operations: &[OperationName],
) {
    setup.scopes.extend(
        operations
            .iter()
            .filter_map(|operation| connector.operation(operation.as_str()))
            .flat_map(|(_, spec, _)| spec.scopes.iter().cloned()),
    );
    setup.scopes.sort();
    setup.scopes.dedup();
}

fn setup_candidates(
    setup: &mut runx_contracts::admission::ConnectorSetupRequirement,
    context: Context<'_>,
    connector: &LoadedConnector,
    operation: OperationName,
    authority: Option<&RunAuthority>,
) {
    use super::connector_setup::{UseOptions, verify_for_setup};
    let Some((name, spec, digest)) = connector.operation(operation.as_str()) else {
        return;
    };
    let pinned = setup
        .uses
        .first()
        .and_then(|key| authority?.connections.get(key));
    setup.pinned = pinned.cloned();
    if setup.choices.iter().any(|choice| {
        matches!(
            choice,
            runx_contracts::admission::ConnectorSetupChoice::RestoreHostedGrant { .. }
        )
    }) {
        return;
    }
    let options = UseOptions {
        scopes: setup.scopes.iter().map(ToString::to_string).collect(),
        target: setup.target.clone(),
        ..UseOptions::default()
    };
    if let Ok(records) = context.instances.list() {
        // The keys this connector's instances already read, for a credential this use can bind.
        let mut stored = records
            .iter()
            .filter(|record| !record.revoked && record.instance.connector == connector.name)
            .filter_map(|record| match &record.instance.authority {
                InstanceAuthority::Secret { credential, secret, .. }
                    if setup.choices.iter().any(|choice| matches!(choice,
                        runx_contracts::admission::ConnectorSetupChoice::BindCredential { credential: offered, .. }
                            if offered == credential)) =>
                {
                    Some(secret.clone())
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        stored.sort();
        stored.dedup();
        setup.stored = stored;
        setup.instances = records
            .into_iter()
            .filter_map(|record| {
                let instance = record.instance;
                let selection =
                    runx_contracts::admission::ConnectionSelection::of(&instance).ok()?;
                (!record.revoked
                    && instance.connector == connector.name
                    && pinned.is_none_or(|pinned| pinned.same_account(&selection))
                    && pins_current(connector, name, digest, &instance).is_ok()
                    && connector.manifest.implements(spec, instance.placement)
                    && verify_for_setup(context, connector, &instance, &options).is_ok())
                .then_some(selection)
            })
            .collect();
    }
}

/// The principal the run's instance of the package's connector `reference`
/// acts as, as `$run.principals.<connector>` reads it: the provider's
/// account, by the stable `id` it names and its `login`. The instance is the
/// one a call on the connector would run under. A session pinned its account
/// when it was confirmed, and each call checks the session is still that
/// account, so the pin is read. A credential held in a secret or a variable
/// is sent to the connector's principal call, the one its command session
/// reads the same credential's account with, which the manifest holds inside
/// that credential's audience. A hosted grant's account is runx Connect's to
/// read, and a public instance acts as nobody, so each refuses by name.
pub(crate) fn principal(
    run_id: &str,
    reference: &str,
    requirement: &ConnectorRequirement,
    authority: Option<&RunAuthority>,
    context: Context<'_>,
    transport: &dyn crate::http::RuntimeHttpTransport,
) -> Result<super::session::Principal, String> {
    use super::operation::credentials;
    use super::session::{CommandSession, Principal};
    let connector = context
        .scope
        .requirement(reference, requirement)
        .map_err(|error| error.to_string())?;
    let instance = standing_instance(context, &connector, authority, Some((run_id, reference)))
        .map_err(|error| error.to_string())?;
    let name = connector.manifest.name.as_str();
    let secret = match &instance.authority {
        InstanceAuthority::Session { .. } => {
            return Principal::pinned(name, &instance).ok_or_else(|| {
                format!(
                    "{name}'s session instance {} pinned no account; confirm it again with `runx connector use {name} --session`",
                    instance.instance_id
                )
            });
        }
        // A connection pinned its provider account when it was made.
        InstanceAuthority::Connection { .. } => {
            return Principal::pinned(name, &instance).ok_or_else(|| {
                format!(
                    "{name}'s connection instance {} pinned no account; connect it again with `runx connector use {name} --connect`",
                    instance.instance_id
                )
            });
        }
        InstanceAuthority::Secret { .. } => {
            credentials::from_secret(context.env, context.cwd, &connector, &instance)?
        }
        InstanceAuthority::Environment {
            credential,
            variable,
            ..
        } => credentials::from_environment(context.env, &connector, credential, variable)?,
        InstanceAuthority::HostedGrant { .. } | InstanceAuthority::Held { .. } => {
            return Err(format!(
                "{name}'s instance {} is held by runx Connect, which holds its provider account and doesn't name it to a run",
                instance.instance_id
            ));
        }
        InstanceAuthority::Public => {
            return Err(format!(
                "{name} runs here with no account, so it acts as no principal"
            ));
        }
    };
    let session = CommandSession::of(&connector.manifest)
        .filter(|session| *session.credential == secret.name)
        .ok_or_else(|| {
            format!(
                "{name} names no principal call for its credential {}, so its account can't be read",
                secret.name
            )
        })?;
    let field = connector
        .manifest
        .auth
        .credentials
        .get(&secret.name)
        .and_then(|declaration| declaration.fields.first())
        .ok_or("the credential is no longer declared")?;
    session.principal(secret.field(field.name.as_str())?, transport)
}

/// Project whether one requirement's operation could be admitted here,
/// without an exact call: the requirement, the instance and its pins, the
/// capability's scopes where they can be read without a target, the
/// approval floor and the implementation.
/// Who a projected call would be made by: the run's authority, the packages
/// it would be made from, the run it would belong to, and the run's clock.
#[derive(Clone, Copy)]
struct Caller<'a> {
    authority: Option<&'a RunAuthority>,
    chain: &'a [crate::identity::ChainLink],
    run_id: &'a str,
    clock: &'a crate::RunClock,
    /// The check before a run starts, of its scripts' declared operations,
    /// rather than an inspection of whether a call would be admitted.
    starting: bool,
}

/// The run an inspection's projection stands in for, and its clock.
const INSPECTION: &str = "inspection";
static INSPECTION_CLOCK: crate::RunClock = crate::RunClock::System;

fn setup_call_arguments<'a>(
    calls: &'a [runx_parser::WorkflowStep],
    requirement_key: &str,
    operation: &OperationName,
) -> Vec<(Option<&'a JsonValue>, bool)> {
    let arguments = calls
        .iter()
        .filter(|step| {
            step.operation().is_some_and(|target| {
                target.requirement == requirement_key
                    && target
                        .operation
                        .as_ref()
                        .is_none_or(|name| name == operation)
            })
        })
        .filter_map(|step| {
            step.inputs.get("inputs").map(|inputs| {
                (
                    Some(inputs),
                    step.bindings
                        .iter()
                        .any(|binding| binding.at.first().is_none_or(|key| key == "inputs")),
                )
            })
        })
        .collect::<Vec<_>>();
    if arguments.is_empty() {
        vec![(None, false)]
    } else {
        arguments
    }
}

fn readiness(
    requirement_key: &str,
    reference: &str,
    requirement: &ConnectorRequirement,
    operation: &OperationName,
    calls: &[runx_parser::WorkflowStep],
    caller: Caller<'_>,
    context: Context<'_>,
) -> (Readiness, Option<runx_contracts::AuthorityVerb>) {
    let Caller {
        authority,
        chain,
        run_id,
        starting,
        clock,
    } = caller;
    let Context {
        scope,
        hosted,
        env,
        cwd,
        ..
    } = context;
    let mut reasons = Reasons(Vec::new(), None);
    let mut readiness = Readiness {
        requirement: NonEmptyString::from(requirement_key),
        connector: None,
        operation: operation.clone(),
        instance_id: None,
        placement: None,
        ready: false,
        reasons: Vec::new(),
        setup: None,
        cost: None,
    };
    let finish = |mut readiness: Readiness, reasons: Reasons| {
        readiness.ready = !reasons
            .0
            .iter()
            .any(|reason| reason.outcome == CheckOutcome::Fail);
        readiness.reasons = reasons.0;
        (readiness, reasons.1)
    };
    let connector = match scope.requirement(reference, requirement) {
        Ok(connector) => connector,
        Err(error) => {
            reasons.push(
                AdmissionCheck::Requirement,
                CheckOutcome::Fail,
                error.to_string(),
            );
            return finish(readiness, reasons);
        }
    };
    readiness.connector = Some(connector.name.clone());
    let Some((operation_name, spec, operation_digest)) = connector.operation(operation.as_str())
    else {
        reasons.push(
            AdmissionCheck::Requirement,
            CheckOutcome::Fail,
            format!(
                "connector {} declares no operation {operation}",
                connector.manifest.name
            ),
        );
        return finish(readiness, reasons);
    };
    reasons.pass(
        AdmissionCheck::Requirement,
        format!("{}/{operation_name}", connector.manifest.name),
    );
    reasons.1 = Some(spec.verb.authority_verb());
    readiness.cost.clone_from(&spec.cost);
    let setup_for = |reason| {
        let mut setup = super::connector_setup::operation_setup(&connector, spec, reason)?;
        if !limit_to_stated_grant(&mut setup, authority, reason) {
            return None;
        }
        serve_the_whole_use(&mut setup, &connector, &requirement.operations);
        setup
            .uses
            .push(connection_use(run_id, requirement_key, &connector));
        if let Some(template) = spec.target.as_ref().map(|target| &target.template) {
            let mut known = setup_call_arguments(calls, requirement_key, operation)
                .into_iter()
                .map(|(arguments, _)| {
                    template.render_string(&TemplateInputs {
                        arguments,
                        ..TemplateInputs::default()
                    })
                });
            if let Some(Ok(first)) = known.next()
                && known.all(|other| other.is_ok_and(|value| value == first))
            {
                setup.target = NonEmptyString::new(first);
            }
        }
        setup_candidates(
            &mut setup,
            context,
            &connector,
            operation.clone(),
            authority,
        );
        Some(setup)
    };
    let instance = match standing_instance(
        context,
        &connector,
        authority,
        Some((run_id, requirement_key)),
    ) {
        Ok(instance) => instance,
        Err(error) => {
            let reason = setup_reason(&error);
            if authority.is_none_or(|authority| !authority.grants.contains_key(&connector.name)) {
                readiness.setup = reason.and_then(setup_for);
            }
            reasons.push(
                AdmissionCheck::Instance,
                CheckOutcome::Fail,
                error.to_string(),
            );
            return finish(readiness, reasons);
        }
    };
    readiness.instance_id = Some(instance.instance_id.clone());
    readiness.placement = Some(instance.placement);
    if let Err(detail) = pins_current(&connector, operation_name, operation_digest, &instance) {
        if authority.is_none_or(|authority| !authority.grants.contains_key(&connector.name)) {
            readiness.setup = setup_for(ConnectorSetupReason::StaleBinding);
        }
        reasons.push(AdmissionCheck::Instance, CheckOutcome::Fail, detail);
        return finish(readiness, reasons);
    }
    reasons.pass(
        AdmissionCheck::Instance,
        format!("instance {}", instance.instance_id),
    );
    let money_limit = authority.and_then(|authority| authority.max_spend_micro_usd);
    let mut usage_approval = usage_approval_required(spec, money_limit, &[]);
    match money_limit {
        Some(limit) => match spend::charge(spec, None) {
            Ok(charge) if charge.usd_micro <= limit => reasons.pass(
                AdmissionCheck::Cost,
                "the quote fits; the exact amount is checked at admission",
            ),
            Ok(charge) => reasons.push(
                AdmissionCheck::Cost,
                CheckOutcome::Fail,
                format!(
                    "the call quotes {} micro-USD, over the run's money limit of {limit}",
                    charge.usd_micro
                ),
            ),
            Err(detail) => reasons.push(AdmissionCheck::Cost, CheckOutcome::Fail, detail),
        },
        None => {
            if let Some(detail) = unlimited_charge(spec) {
                reasons.push(AdmissionCheck::Cost, CheckOutcome::Fail, detail);
            }
        }
    }
    match capability::evidence(&CapabilityRequest {
        connector: &connector,
        instance: &instance,
        hosted,
        env,
        cwd,
        actor_ref: authority.and_then(|authority| authority.actor_ref.as_ref()),
    }) {
        Ok(capability) => {
            match delegated_terms(&capability.term, &instance, authority, run_id, clock) {
                Ok(delegated) => {
                    let limits = std::iter::once(&capability.term)
                        .chain(delegated.terms())
                        .filter_map(|term| term.bounds.uses.as_ref())
                        .filter(|limit| limit.total.is_some() || limit.per_day.is_some())
                        .collect::<Vec<_>>();
                    usage_approval = usage_approval_required(spec, money_limit, &limits);
                    let refused = delegated.uncovered(chain).or_else(|| {
                        (is_private(&connector) && !delegated.stated).then(|| {
                            needs_a_term(&connector, &crate::paths::RunxPaths::resolve(env, cwd))
                        })
                    });
                    match refused {
                        // A run whose host gives these calls no term reads
                        // none of the person's data from here. That isn't a
                        // reason not to start: each call is refused, and a
                        // script decides what that means, as memory passes
                        // over a stream it can't read.
                        Some(detail) if is_private(&connector) && starting => reasons.pass(
                            AdmissionCheck::Delegation,
                            format!("each call made here is refused, and the script decides what that means: {detail}"),
                        ),
                        Some(detail) => {
                            reasons.push(AdmissionCheck::Delegation, CheckOutcome::Fail, detail);
                        }
                        None => reasons.pass(
                            AdmissionCheck::Delegation,
                            "applicable delegation terms are valid",
                        ),
                    }
                }
                Err(detail) => reasons.push(AdmissionCheck::Delegation, CheckOutcome::Fail, detail),
            }

            // Render only what inspection knows. Dynamic values from a later
            // provider response remain required and are checked at execution.
            // All concrete targets use the same subset comparator as admission.
            let arguments = setup_call_arguments(calls, requirement_key, operation);
            // A store operation's stream is rendered under the calling
            // package when the call is made.
            let template = spec.target.as_ref().map(|target| &target.template);
            for (arguments, unresolved) in arguments.into_iter().filter(|_| template.is_some()) {
                let Some(template) = template else {
                    continue;
                };
                match template.render_string(&TemplateInputs {
                    arguments,
                    parameters: Some(&instance.parameters),
                    ..TemplateInputs::default()
                }) {
                    Ok(target) => {
                        let mut requested = capability.term.clone();
                        requested.bounds.targets = vec![target.into()];
                        for uncovered in
                            ConnectorBoundsComparator.uncovered_bounds(&requested, &capability.term)
                        {
                            reasons.push(
                                AdmissionCheck::Capability,
                                CheckOutcome::Fail,
                                format!(
                                    "the operation's target isn't covered by {}: {uncovered}",
                                    capability.source
                                ),
                            );
                        }
                    }
                    Err(runx_contracts::connector::TemplateError::Unavailable { .. }) => reasons
                        .push(
                            AdmissionCheck::Capability,
                            CheckOutcome::Required,
                            "the concrete target must be checked when its inputs are available",
                        ),
                    Err(_) if unresolved => reasons.push(
                        AdmissionCheck::Capability,
                        CheckOutcome::Required,
                        "the concrete target must be checked when its inputs are available",
                    ),
                    Err(error) => reasons.push(
                        AdmissionCheck::Requirement,
                        CheckOutcome::Fail,
                        error.to_string(),
                    ),
                }
            }
            let missing = spec
                .scopes
                .iter()
                .filter(|scope| {
                    !capability
                        .scopes
                        .iter()
                        .any(|granted| granted == scope.as_str())
                })
                .map(|scope| scope.as_str())
                .collect::<Vec<_>>();
            if missing.is_empty() {
                reasons.pass(
                    AdmissionCheck::Capability,
                    format!("{} covers the operation's scopes", capability.source),
                );
            } else {
                if authority.is_none_or(|authority| !authority.grants.contains_key(&connector.name))
                {
                    readiness.setup = setup_for(ConnectorSetupReason::MissingScopes);
                }
                reasons.push(
                    AdmissionCheck::Capability,
                    CheckOutcome::Fail,
                    format!("{} lacks {}", capability.source, missing.join(", ")),
                );
            }
        }
        Err(fault) => {
            readiness.setup = fault.setup.and_then(setup_for);
            reasons.push(AdmissionCheck::Capability, CheckOutcome::Fail, fault.reason);
        }
    }
    if spec.approval == ApprovalFloor::Required || usage_approval {
        reasons.push(
            AdmissionCheck::Approval,
            CheckOutcome::Required,
            if usage_approval { "provider-account credits have no USD quote or bounded-use authority; exact usage approval is required" } else { "each call needs approval of its exact intent" },
        );
    } else {
        reasons.pass(AdmissionCheck::Approval, "no approval floor applies");
    }
    match executable(&connector.manifest, spec, instance.placement) {
        Ok(()) => reasons.pass(
            AdmissionCheck::Implementation,
            format!("{} placement", instance.placement.as_str()),
        ),
        Err(detail) => reasons.push(AdmissionCheck::Implementation, CheckOutcome::Fail, detail),
    }
    finish(readiness, reasons)
}

/// What a probe derivation, which only picks the term a call is admitted
/// under, binds in place of the call's intent digest.
const PROBED_CALL: &str = "probe";

/// The gate type of a write the floor holds under `effects: ask`.
pub(crate) const WRITE_GATE: &str = "write";

/// The use bounds the call's capability and its delegations set.
fn use_limits<'a>(
    capability: &'a Capability,
    delegations: &'a [AuthorityTerm],
) -> Vec<&'a AuthorityUseLimit> {
    std::iter::once(&capability.term)
        .chain(delegations.iter())
        .filter_map(|term| term.bounds.uses.as_ref())
        .filter(|limit| limit.total.is_some() || limit.per_day.is_some())
        .collect()
}

fn usage_approval_required(
    operation: &ConnectorOperation,
    money_limit: Option<u64>,
    limits: &[&AuthorityUseLimit],
) -> bool {
    operation.is_unpriced_metered() && money_limit.is_none() && limits.is_empty()
}

/// Why a call of `operation` is refused in a run that states no money
/// limit: it quotes a charge, and only a stated limit can cover one (D33).
fn unlimited_charge(operation: &ConnectorOperation) -> Option<String> {
    let quote = operation
        .cost
        .as_ref()
        .and_then(|cost| cost.usd_micro)
        .filter(|quote| *quote > 0)?;
    Some(format!(
        "the call quotes {quote} micro-USD and the run states no money limit: state one with runx skill --max-spend <usd>, or max_spend_micro_usd in the run's authority"
    ))
}

/// One narrowing between an instance's capability and a call: its terms, each
/// minted from a term of the link before it, and what stated it.
struct Link {
    terms: Vec<AuthorityTerm>,
    /// For each term, the term of the link before it that it narrows.
    parents: Vec<usize>,
    /// Each term as a refusal names it to a person.
    names: Vec<String>,
    /// The run for its `packages` or a plain narrowing, the operator's
    /// mandate for a delegation to another actor.
    source: Reference,
}

/// The delegation links a call is admitted under, from the instance's
/// capability to the call: each link's term, what stated it, and its name.
#[derive(Clone, Debug, Default)]
pub(crate) struct Delegations {
    pub terms: Vec<AuthorityTerm>,
    /// What stated each link: the operator's mandate for a host's delegation
    /// to another actor, the run for its `packages` or a plain narrowing.
    pub sources: Vec<Reference>,
    /// Each link's term as a refusal names it to a person.
    pub names: Vec<String>,
}

/// The links between an instance's capability and a call: the run's
/// `packages`, then the host's delegation on the instance.
#[derive(Default)]
struct Delegated {
    links: Vec<Link>,
    /// A host stated a delegation on the instance: the call is made under one
    /// of its terms.
    stated: bool,
}

impl Delegated {
    /// Each term of the last link with the term of each link before it that
    /// it narrows: the chains a call may be admitted under, in the host's
    /// order. With no links, the one empty chain.
    fn paths(&self) -> Vec<Delegations> {
        let Some(last) = self.links.last() else {
            return vec![Delegations::default()];
        };
        (0..last.terms.len())
            .map(|term| {
                let mut index = term;
                let mut path = Delegations::default();
                for link in self.links.iter().rev() {
                    path.terms.push(link.terms[index].clone());
                    path.sources.push(link.source.clone());
                    path.names.push(link.names[index].clone());
                    index = link.parents[index];
                }
                path.terms.reverse();
                path.sources.reverse();
                path.names.reverse();
                path
            })
            .collect()
    }

    /// Every term of every link.
    fn terms(&self) -> impl Iterator<Item = &AuthorityTerm> {
        self.links.iter().flat_map(|link| link.terms.iter())
    }

    /// Why no chain covers every package of `chain`, when none does.
    fn uncovered(&self, chain: &[crate::identity::ChainLink]) -> Option<String> {
        let reasons = self
            .paths()
            .iter()
            .map(|path| uncovered_package(chain, path))
            .collect::<Vec<_>>();
        if reasons.iter().any(Option::is_none) {
            return None;
        }
        reasons.into_iter().flatten().next()
    }
}

/// Whether two references name one thing.
fn same_address(left: &Reference, right: &Reference) -> bool {
    left.reference_type == right.reference_type && left.uri == right.uri
}

/// The same applicable delegation chain serves admission and inspection.
/// The run's `packages` is a plain narrowing of whichever instance a call
/// resolves, needing no actor or mandate (D31). The host's one delegation on
/// the instance narrows it in turn: each term the first term before it that
/// it fits, through `mint_attenuated`. A plain narrowing names the run as
/// its statement; one to a different actor takes the run's actor and the
/// operator's mandate.
fn delegated_terms(
    base: &AuthorityTerm,
    instance: &ConnectorInstance,
    authority: Option<&RunAuthority>,
    run_id: &str,
    clock: &crate::RunClock,
) -> Result<Delegated, String> {
    let Some(authority) = authority else {
        return Ok(Delegated::default());
    };
    let now = || IsoDateTime::from(clock.now());
    let run = Reference::runx(ReferenceType::Run, run_id);
    let mut delegated = Delegated::default();
    let mut preceding = vec![base.clone()];
    if let Some(packages) = &authority.packages {
        let narrowing = AttenuationRequest {
            principal_ref: base.principal_ref.clone(),
            resource_ref: base.resource_ref.clone(),
            verbs: base.verbs.clone(),
            bounds: AuthorityBounds {
                packages: packages.clone(),
                ..base.bounds.clone()
            },
            expires_at: base.expires_at.clone(),
        };
        let (term, _) = mint_attenuated(base, &narrowing, &ConnectorBoundsComparator, now())
            .map_err(|error| {
                format!("the run's packages do not narrow this instance's capability: {error}")
            })?;
        preceding = vec![term.clone()];
        delegated.links.push(Link {
            terms: vec![term],
            parents: vec![0],
            names: vec!["the run's packages".to_owned()],
            source: run.clone(),
        });
    }
    let instance_ref = capability::instance_reference(instance);
    if let Some(unresolved) = authority.delegations.iter().find(|delegation| {
        delegation.resource_ref.is_none() && delegation.connector == instance.connector
    }) {
        return Err(format!(
            "the run's delegation on {} names no instance; the root's admission resolves it",
            unresolved.connector
        ));
    }
    let stated = authority
        .delegations
        .iter()
        .filter(|delegation| {
            delegation
                .resource_ref
                .as_ref()
                .is_some_and(|reference| same_address(reference, &instance_ref))
        })
        .collect::<Vec<_>>();
    let delegation = match stated.as_slice() {
        [] => return Ok(delegated),
        [delegation] => *delegation,
        [delegation, ..] => {
            return Err(format!(
                "the run's authority states more than one delegation on {}'s instance; one delegation per instance per run, with as many terms as it needs",
                delegation.connector
            ));
        }
    };
    let principal = delegation
        .principal_ref
        .clone()
        .unwrap_or_else(|| base.principal_ref.clone());
    let source = if same_address(&principal, &base.principal_ref) {
        run
    } else {
        if !authority
            .actor_ref
            .as_ref()
            .is_some_and(|actor| same_address(actor, &principal))
        {
            return Err(format!(
                "the delegation on {} is to {}, so the run's actor_ref names it as who acts",
                delegation.connector, principal.uri
            ));
        }
        authority
            .mandate_ref
            .clone()
            .filter(|reference| reference.reference_type == ReferenceType::Mandate)
            .ok_or_else(|| {
                format!(
                    "the delegation on {} to another actor has no bound operator mandate",
                    delegation.connector
                )
            })?
    };
    let mut link = Link {
        terms: Vec::new(),
        parents: Vec::new(),
        names: Vec::new(),
        source,
    };
    for (index, term) in delegation.terms.iter().enumerate() {
        let request = AttenuationRequest {
            principal_ref: principal.clone(),
            resource_ref: instance_ref.clone(),
            verbs: term.verbs.clone(),
            bounds: term.bounds.clone(),
            expires_at: delegation.expires_at.clone(),
        };
        let checked_at = now();
        let fit = preceding.iter().enumerate().find_map(|(parent, narrowed)| {
            mint_attenuated(
                narrowed,
                &request,
                &ConnectorBoundsComparator,
                checked_at.clone(),
            )
            .ok()
            .map(|(minted, _)| (parent, minted))
        });
        let Some((parent, minted)) = fit else {
            let why = preceding
                .first()
                .and_then(|narrowed| {
                    mint_attenuated(narrowed, &request, &ConnectorBoundsComparator, checked_at)
                        .err()
                })
                .map_or_else(String::new, |error| format!(": {error}"));
            return Err(format!(
                "term {index} of the run's delegation on {} widens what it narrows{why}",
                delegation.connector
            ));
        };
        link.terms.push(minted);
        link.parents.push(parent);
        link.names.push(format!(
            "term {index} of the run's delegation on {}",
            delegation.connector
        ));
    }
    delegated.links.push(link);
    delegated.stated = true;
    Ok(delegated)
}

/// `authority` with each delegation's connector resolved to the instance
/// that stands for it where the root run starts, at the skill in
/// `skill_dir`: the run records the instance, so a resumed run keeps it
/// (authority.md). A delegation that already names an instance is refused,
/// because a host names the connector.
pub(crate) fn resolved_authority(
    mut authority: RunAuthority,
    skill_dir: &Path,
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Result<RunAuthority, String> {
    if authority.delegations.is_empty() {
        return Ok(authority);
    }
    let paths = crate::paths::RunxPaths::resolve(env, cwd);
    let scope = ConnectorScope::in_project(skill_dir, &paths).map_err(|error| error.to_string())?;
    let store = KernelStore::for_project(&paths).map_err(|error| error.to_string())?;
    let instances = Instances::new(store);
    let hosted = HostedClient::default();
    let context = Context {
        scope: &scope,
        instances: &instances,
        hosted: &hosted,
        env,
        cwd,
    };
    resolve(&mut authority, context)?;
    Ok(authority)
}

/// The host can name a delegation, but only admission can add its
/// instance. Compare a repeated submission before resolving anything.
pub(crate) fn requested_authority(mut authority: RunAuthority) -> RunAuthority {
    for delegation in &mut authority.delegations {
        delegation.resource_ref = None;
    }
    authority
}

fn resolve(authority: &mut RunAuthority, context: Context<'_>) -> Result<(), String> {
    let stated = authority.clone();
    for delegation in &mut authority.delegations {
        if delegation.resource_ref.is_some() {
            return Err(format!(
                "the run's delegation on {} states its instance; a host names the connector, and the root's admission resolves it",
                delegation.connector
            ));
        }
        let connector = context
            .scope
            .connector(delegation.connector.as_str())
            .map_err(|error| {
                format!(
                    "the run's delegation on {} names no connector here: {error}",
                    delegation.connector
                )
            })?;
        let instance =
            standing_instance(context, &connector, Some(&stated), None).map_err(|error| {
                format!(
                    "the run's delegation on {} resolves to no instance: {error}",
                    delegation.connector
                )
            })?;
        delegation.resource_ref = Some(capability::instance_reference(&instance));
    }
    Ok(())
}

/// The connector `step`'s requirement resolves to in `scope` for `call`,
/// and the operation the call makes on it.
pub(crate) fn requirement(
    step: &OperationStepTarget,
    call: &OperationCall,
    scope: &ConnectorScope,
) -> Result<(Arc<LoadedConnector>, OperationName), String> {
    let declared = step.declared.as_ref().ok_or_else(|| {
        format!(
            "the step's requirement {} is not declared by an enclosing skill's connectors block",
            step.requirement
        )
    })?;
    let connector_id: &str = match &declared.choose {
        None if !declared.slot() => {
            if call.connector.is_some() {
                return Err("a fixed requirement cannot be given a connector".to_owned());
            }
            &step.requirement
        }
        choose => {
            // A slot runx fills in order has its connector bound to the call
            // before the step runs (`slot_choice`); a choice reads the run's.
            let chosen = call.connector.as_ref().ok_or_else(|| match choose {
                Some(from) => format!("{from} named no connector"),
                None => format!(
                    "no connector of slot {} was bound to the call",
                    step.requirement
                ),
            })?;
            if !declared.from.contains(chosen) {
                return Err(format!(
                    "connector {chosen} is not one requirement {} allows",
                    step.requirement
                ));
            }
            chosen.as_str()
        }
    };
    let operation = match (&step.operation, &call.operation) {
        (Some(operation), None) => operation.clone(),
        (None, Some(operation)) => operation.clone(),
        (Some(_), Some(_)) => {
            return Err("the step names its operation and also chooses one".to_owned());
        }
        (None, None) => return Err("the step chooses no operation".to_owned()),
    };
    if !declared.lists(operation.as_str()) {
        return Err(format!(
            "requirement {} does not list operation {operation}",
            step.requirement
        ));
    }
    let connector = scope
        .requirement(connector_id, declared)
        .map_err(|error| error.to_string())?;
    // A connector a load bound runs only as it was loaded, the person's
    // trust covering that implementation: resolving it digested its files
    // again, so a changed process under the same manifest is caught here.
    if let Some(loaded) = &step.loaded
        && connector.binding() != *loaded
    {
        return Err(format!(
            "connector {} changed since it was loaded (implementation {}, loaded at {}); load it again",
            connector.name, connector.connector_digest, loaded.connector_digest
        ));
    }
    Ok((connector, operation))
}

/// The instance still means what it meant when it was confirmed, and the
/// credential it holds may authorize the operation.
fn pins_current(
    connector: &LoadedConnector,
    operation: &OperationName,
    operation_digest: &Digest,
    instance: &ConnectorInstance,
) -> Result<(), String> {
    let instance = &instance;
    if instance.connector != connector.name {
        return Err(format!(
            "instance {} was confirmed for connector {}, not {}; confirm one for {}",
            instance.instance_id, instance.connector, connector.name, connector.name
        ));
    }
    if instance.manifest_digest != connector.manifest_digest
        || instance.connector_digest != connector.connector_digest
    {
        return Err(format!(
            "connector {} changed since instance {} was confirmed; confirm its binding again",
            connector.name, instance.instance_id
        ));
    }
    if instance.operation_digests.get(operation) != Some(operation_digest) {
        return Err(format!(
            "operation {}/{operation} changed since instance {} was confirmed; confirm it again",
            connector.manifest.name, instance.instance_id
        ));
    }
    if let Some(credential) =
        super::instances::delivered_credential(&connector.manifest, &instance.authority)
    {
        if !connector
            .operation(operation.as_str())
            .is_some_and(|(_, declared, _)| declared.credentials.contains(credential))
        {
            return Err(format!(
                "operation {}/{operation} does not accept credential {credential}, which instance {} holds",
                connector.manifest.name, instance.instance_id
            ));
        }
        let declaration = connector
            .manifest
            .auth
            .credentials
            .get(credential)
            .ok_or_else(|| {
                format!(
                    "connector {} no longer declares credential {credential}",
                    connector.manifest.name
                )
            })?;
        let current =
            credential_declaration_digest(declaration).map_err(|error| error.to_string())?;
        if instance.credential_declaration_digest.as_ref() != Some(&current) {
            return Err(format!(
                "credential {credential} of connector {} changed where it may be sent since instance {} was confirmed; confirm it again",
                connector.manifest.name, instance.instance_id
            ));
        }
    }
    Ok(())
}

/// The rendered target and the request key, after the call's shape is
/// checked against the operation.
/// What a purchase holds for the call's resource, pinned for this call: the
/// operation's purchase credential on the target its arguments render. None
/// for an operation a connector instance serves.
fn leased_resource(
    evaluation: &Evaluation<'_>,
    connector: &LoadedConnector,
    operation: &ConnectorOperation,
) -> Option<Result<ConnectorInstance, String>> {
    let credential = operation.credentials.iter().find(|name| {
        connector
            .manifest
            .auth
            .credentials
            .get(*name)
            .is_some_and(runx_contracts::connector::CredentialDeclaration::is_lease)
    })?;
    Some((|| {
        let arguments = JsonValue::Object(evaluation.call.inputs.clone());
        let target = operation
            .target
            .as_ref()
            .ok_or("an operation on a held resource names its target")?
            .template
            .render_string(&TemplateInputs {
                arguments: Some(&arguments),
                ..TemplateInputs::default()
            })
            .map_err(|error| format!("the held resource cannot be named: {error}"))?;
        let session = evaluation
            .context
            .hosted
            .session(evaluation.context.env, evaluation.context.cwd)
            .map_err(|error| {
                format!("what a purchase holds is reached through a runx account: {error}")
            })?;
        Ok(super::instances::pinned(
            connector,
            super::instances::instance_id(&[
                "held",
                connector.name.as_str(),
                credential.as_str(),
                &target,
            ])?,
            runx_contracts::Placement::Hosted,
            session.principal_uri,
            None,
            runx_contracts::InstanceAuthority::Held {
                credential: credential.clone(),
                target: target.into(),
            },
        ))
    })())
}

/// Why a `private` call with no term is refused, and what gives it one: the
/// workspace's id back, when the workspace may have been moved from a path
/// this home knows that no longer exists, which only the person can say, or
/// else a standing authority saved for this workspace. A gone path that
/// wasn't this workspace's is the person's to forget.
fn needs_a_term(connector: &LoadedConnector, paths: &crate::paths::RunxPaths) -> String {
    let rebind = match crate::workspace_ids::gone(paths).as_slice() {
        [] => String::new(),
        [old] => format!(
            "if this workspace was moved from {old}, which no longer exists, ask the person, and if it was, runx workspace rebind {old} gives it back its id, with its memory and standing authority (if it wasn't, runx workspace forget {old} removes that path and what was kept under it); otherwise, "
        ),
        gone => format!(
            "if this workspace was moved from one of [{}], which no longer exist, ask the person which, and runx workspace rebind <that path> gives it back its id, with its memory and standing authority (runx workspace forget <path> removes one it wasn't moved from, and what was kept under it); otherwise, ",
            gone.join(", ")
        ),
    };
    format!(
        "every {} call needs a term, and the run's authority states none for this instance: {rebind}save one with a delegation on it for this workspace with runx authority save <name> <file> --standing, which every run here that states no authority starts with, or name a saved one with --authority <name>",
        connector.name
    )
}

/// The runtime's own connector for the person's own data, which every call
/// reaches only under a term (D21). The kernel knows it by its origin, never
/// by what a manifest claims.
pub(crate) fn is_private(connector: &LoadedConnector) -> bool {
    connector.name.as_str() == crate::drivers::store::PRIVATE
        && matches!(
            connector.origin,
            super::connectors::ConnectorOrigin::RuntimeCapability
        )
}

/// The stream a store call addresses, as the runtime renders it.
struct StoreStream {
    /// `<owner>/<stream>`: the calling package's own, or the package a read
    /// names.
    target: String,
    /// The stream is another package's.
    named: bool,
}

/// The stream a call to a store operation addresses (§4.8): the author
/// writes `stream`, and the runtime places it under the package the call is
/// made from, or under the package a read names in `package`. A write has
/// no `package`, so another package's stream can't be spelled. None for an
/// operation the store doesn't implement.
fn store_stream(
    evaluation: &Evaluation<'_>,
    operation: &ConnectorOperation,
) -> Result<Option<StoreStream>, String> {
    if !matches!(
        operation.implementation,
        Some(runx_contracts::connector::Implementation::Store(_))
    ) {
        return Ok(None);
    }
    let inputs = &evaluation.call.inputs;
    let text = |field: &str| inputs.get(field).and_then(JsonValue::as_str);
    let stream = text("stream").ok_or("a store call names its stream")?;
    if stream.contains('/') {
        return Err("a stream is one name, never another package's path".to_owned());
    }
    let caller = evaluation
        .chain
        .last()
        .ok_or("a store call is made from a package's step, and this call is made from none")?;
    let (owner, named) = match text("package") {
        Some(package) if operation.access() == OperationAccess::Mutate => {
            return Err(format!(
                "a write never names a package: it writes {}'s own stream, and {package} is never another's to write",
                caller.package
            ));
        }
        // A package the run's chain holds is read where the chain places
        // its streams, its run's scope with it (the loop contract's E3).
        Some(package) => {
            let owner = evaluation
                .chain
                .iter()
                .find(|link| link.package.as_str() == package)
                .map_or(package, |link| link.owner.as_str());
            (owner, owner != caller.owner)
        }
        None => (caller.owner.as_str(), false),
    };
    Ok(Some(StoreStream {
        target: format!("{owner}/{stream}"),
        named,
    }))
}

/// The first package of `chain` that a term of `delegations` doesn't cover,
/// as why the call is refused.
/// What lets a call on the person's memory through, said once when it's
/// refused for being made from a package no term covers: a loop's file names
/// another publisher's package in its memory's `packages`. A run has a place
/// in memory only from a loop's file, which alone says what reaches it. Empty
/// for any other call.
fn memory_fix(evaluation: &Evaluation<'_>, connector: &str, paths: &[Delegations]) -> String {
    if connector != crate::drivers::store::PRIVATE
        || evaluation
            .run_authority
            .is_none_or(|authority| authority.memory.is_none())
    {
        return String::new();
    }
    let mut outside = Vec::new();
    for link in evaluation.chain {
        let covered = paths.iter().any(|path| {
            path.terms.iter().all(|term| {
                term.bounds
                    .packages
                    .iter()
                    .any(|pattern| pattern.covers(&link.package))
            })
        });
        let package = link.package.to_string();
        if !covered && !outside.contains(&package) {
            outside.push(package);
        }
    }
    if outside.is_empty() {
        return String::new();
    }
    let them = if outside.len() == 1 { "it" } else { "them" };
    format!(
        ". The loop's file lets {} reach the person's memory when its memory's packages name {them}",
        listed(&outside, "and")
    )
}

fn uncovered_package(
    chain: &[crate::identity::ChainLink],
    delegations: &Delegations,
) -> Option<String> {
    delegations
        .terms
        .iter()
        .zip(&delegations.names)
        .find_map(|(term, name)| {
            let mut outside = Vec::new();
            for link in chain {
                let package = link.package.to_string();
                let covered = term
                    .bounds
                    .packages
                    .iter()
                    .any(|pattern| pattern.covers(&link.package));
                if !covered && !outside.contains(&package) {
                    outside.push(package);
                }
            }
            (!outside.is_empty()).then(|| {
                let uncovered = UncoveredBound {
                    bound: "packages",
                    outside,
                    covered: term.bounds.packages.iter().map(ToString::to_string).collect(),
                };
                format!(
                    "this call isn't covered by {name}: {uncovered}. Every package the call is made from must be covered"
                )
            })
        })
}

fn call_shape(
    evaluation: &Evaluation<'_>,
    operation: &ConnectorOperation,
    instance: &ConnectorInstance,
) -> Result<(String, Option<String>, Option<OperationAmount>), String> {
    let call = evaluation.call;
    let access = operation.access();
    input_conforms(operation, &call.inputs)?;
    let arguments = JsonValue::Object(call.inputs.clone());
    let target = match &operation.target {
        Some(declared) => {
            let rendered = declared
                .template
                .render_string(&TemplateInputs {
                    arguments: Some(&arguments),
                    parameters: Some(&instance.parameters),
                    ..TemplateInputs::default()
                })
                .map_err(|error| format!("the target cannot be rendered: {error}"))?;
            if let Some(pattern) = &declared.pattern {
                let pattern = runx_parser::whole_match(pattern.as_str())
                    .map_err(|error| format!("the target pattern is invalid: {error}"))?;
                if !pattern.is_match(&rendered) {
                    return Err(format!(
                        "target {rendered:?} does not have the shape the connector declares"
                    ));
                }
            }
            rendered
        }
        None => {
            store_stream(evaluation, operation)?
                .ok_or("the operation names no target")?
                .target
        }
    };
    if target.trim().is_empty() || target.len() > 512 || target.chars().any(char::is_control) {
        return Err("the rendered target must be a safe non-empty value".to_owned());
    }
    if access == OperationAccess::Read && call.approval.is_some() && !operation.is_metered() {
        return Err("a read takes approval only for a declared provider charge".to_owned());
    }
    let request_key = call.request_key(operation)?.map(str::to_owned);
    let expected_amount = operation.amount.resolve(&arguments)?;
    match (&expected_amount, &call.amount) {
        (None, Some(_)) => return Err("the operation takes no amount".to_owned()),
        (Some(expected), Some(actual)) if expected != actual => {
            return Err(
                "the declared amount must match the operation's bound provider inputs".to_owned(),
            );
        }
        _ => {}
    }
    if call.confirms.is_some() && access != OperationAccess::Read {
        return Err("confirms applies only to reads".to_owned());
    }
    Ok((target, request_key, expected_amount))
}

/// The call's input against the schema the operation declares. Every bound a
/// connector puts on its input, such as how many items a repeated request
/// covers, holds here or the call is refused. The refusal names where the
/// input failed, never the value; a field the operation doesn't take is named
/// with the fields it does.
fn input_conforms(operation: &ConnectorOperation, input: &JsonObject) -> Result<(), String> {
    let Some(schema) = &operation.input_schema else {
        return Ok(());
    };
    let schema = serde_json::to_value(schema).map_err(|error| error.to_string())?;
    let validator = runx_contracts::schema_options()
        .build(&schema)
        .map_err(|error| format!("the operation's input schema is invalid: {error}"))?;
    let instance = serde_json::to_value(input).map_err(|error| error.to_string())?;
    let Some(error) = validator.iter_errors(&instance).next() else {
        return Ok(());
    };
    let at = error.instance_path().as_str();
    if let jsonschema::error::ValidationErrorKind::AdditionalProperties { unexpected } =
        error.kind()
    {
        let place = error
            .schema_path()
            .as_str()
            .strip_suffix("/additionalProperties")
            .unwrap_or_default();
        let taken = schema
            .pointer(&format!("{place}/properties"))
            .and_then(serde_json::Value::as_object)
            .map(|properties| properties.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        let within = if at.is_empty() {
            String::new()
        } else {
            format!(" at {at:?}")
        };
        return Err(format!(
            "the input{within} has {}, which this operation does not take: it takes {}",
            listed(unexpected, "and"),
            listed(&taken, "and")
        ));
    }
    // Said as what to send: the field it lacks, or what the value it was
    // given must be, with the words the schema gives that field.
    let within = if at.is_empty() {
        "the input".to_owned()
    } else {
        format!("the input at {at:?}")
    };
    let keyword = error.schema_path().as_str();
    let place = keyword.rsplit_once('/').map_or("", |(place, _)| place);
    let says = |pointer: String| {
        schema
            .pointer(&pointer)
            .and_then(serde_json::Value::as_str)
            .map_or_else(String::new, |says| format!(": {says}"))
    };
    // A field whose schema words its own refusal says that.
    if let Some(message) = schema
        .pointer(&format!("{place}/errorMessage"))
        .and_then(serde_json::Value::as_str)
    {
        return Err(format!("{within}: {message}"));
    }
    // Never the value it was given, which may be anything the caller holds.
    use jsonschema::error::ValidationErrorKind as Kind;
    let must = match error.kind() {
        Kind::Required { property } => {
            let name = property.as_str().unwrap_or_default();
            return Err(format!(
                "{within} lacks {name}, which this operation needs{}",
                says(format!("{place}/properties/{name}/description"))
            ));
        }
        Kind::Pattern { pattern } => format!("match {pattern}"),
        Kind::Enum { options } => format!("be one of {options}"),
        Kind::Constant { expected_value } => format!("be {expected_value}"),
        Kind::Type { .. } => format!(
            "be of type {}",
            schema
                .pointer(&format!("{place}/type"))
                .map_or_else(String::new, ToString::to_string)
        ),
        // One of the shapes it lists: each by its words and the fields it
        // needs, so a caller sees which it meant.
        Kind::OneOfNotValid { .. } | Kind::AnyOf { .. } => {
            let shapes = schema
                .pointer(keyword)
                .and_then(serde_json::Value::as_array)
                .map(|shapes| {
                    shapes
                        .iter()
                        .map(|shape| {
                            let says = shape
                                .get("description")
                                .and_then(serde_json::Value::as_str)
                                .map(|says| says.trim_end_matches('.'));
                            let needs = shape
                                .get("required")
                                .and_then(serde_json::Value::as_array)
                                .map(|needs| {
                                    needs
                                        .iter()
                                        .filter_map(serde_json::Value::as_str)
                                        .collect::<Vec<_>>()
                                        .join(" and ")
                                })
                                .filter(|needs| !needs.is_empty());
                            match (says, needs) {
                                (Some(says), Some(needs)) => format!("{says} ({needs})"),
                                (Some(says), None) => says.to_owned(),
                                (None, Some(needs)) => format!("an object with {needs}"),
                                (None, None) => shape.get("type").map_or_else(
                                    || "a shape it lists".to_owned(),
                                    ToString::to_string,
                                ),
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("; or ")
                })
                .unwrap_or_default();
            format!("be one of: {shapes}")
        }
        Kind::MaxItems { limit } => format!("hold at most {limit} items"),
        Kind::MinItems { limit } => format!("hold at least {limit} items"),
        Kind::MaxLength { limit } => format!("be at most {limit} characters"),
        Kind::MinLength { limit } => format!("be at least {limit} characters"),
        Kind::Maximum { limit } => format!("be at most {limit}"),
        Kind::Minimum { limit } => format!("be at least {limit}"),
        _ => {
            return Err(format!(
                "{within} does not satisfy the operation's schema at {keyword:?}{}",
                says(format!("{place}/description"))
            ));
        }
    };
    Err(format!(
        "{within} must {must}{}",
        says(format!("{place}/description"))
    ))
}

/// Names as a reader says them: `a`, `a and b`, `a, b and c`.
fn listed(names: &[String], joined: &str) -> String {
    match names {
        [] => "nothing".to_owned(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} {joined} {last}", rest.join(", ")),
    }
}

fn approval_text(call: &OperationCall, operation: &ConnectorOperation) -> Option<ApprovalText> {
    if let Some(text) = &call.approval {
        return Some(text.clone());
    }
    (operation.approval == ApprovalFloor::Required).then(|| ApprovalText {
        reason: operation.description.as_str().to_owned(),
        gate_type: Some("operation".to_owned()),
    })
}

/// Whether this runtime can execute the operation on the placement. A
/// `process` implementation is reached by a host's agent, not a step.
fn executable(
    manifest: &runx_contracts::connector::ConnectorManifest,
    operation: &ConnectorOperation,
    placement: Placement,
) -> Result<(), String> {
    if !manifest.implements(operation, placement) {
        return Err(format!(
            "the {} placement does not implement it",
            placement.as_str()
        ));
    }
    Ok(())
}

fn tolerance(evaluation: &Evaluation<'_>, operation: &ConnectorOperation) -> Result<(), String> {
    if operation.access() == OperationAccess::Read
        && !operation.is_metered()
        && evaluation.retry_unknown_outcomes
    {
        return Err(
            "a read with no declared charge has no uncertain outcome to tolerate".to_owned(),
        );
    }
    Ok(())
}

/// Whether a fixed provider choice is within the run's stated authority.
/// Call admission still resolves capability evidence and the concrete target.
pub(crate) fn authority_offers_operation(
    options: &crate::RuntimeOptions,
    connector: &LoadedConnector,
    operation: &str,
    spec: &ConnectorOperation,
    effects: Option<runx_contracts::Effects>,
) -> bool {
    let Some(authority) = options.run_authority.as_ref() else {
        return true;
    };
    if (effects == Some(runx_contracts::Effects::None)
        || authority.effects == runx_contracts::Effects::None)
        && spec.access() == runx_contracts::connector::OperationAccess::Mutate
    {
        return false;
    }
    let requested = operation_bounds(
        &format!("{}/{operation}", connector.name),
        spec,
        &options.chain,
    );
    if authority.packages.as_ref().is_some_and(|packages| {
        let package_bounds = AuthorityBounds {
            packages: packages.clone(),
            ..requested.clone()
        };
        !ConnectorBoundsComparator::covers_operation(&requested, &package_bounds)
    }) {
        return false;
    }
    let stated = authority
        .delegations
        .iter()
        .filter(|delegation| delegation.connector == connector.name);
    let instance_ref = (!authority.grants.contains_key(&connector.name)
        && stated.clone().next().is_some())
    .then(|| Instances::new(options.run.store().clone()).resolve(connector, &options.env))
    .and_then(Result::ok)
    .as_ref()
    .map(capability::instance_reference);
    let applicable = stated.filter(|delegation| {
        instance_ref.as_ref().is_none_or(|instance| {
            delegation
                .resource_ref
                .as_ref()
                .is_some_and(|bound| same_address(bound, instance))
        })
    });
    let mut has_delegation = false;
    for delegation in applicable {
        has_delegation = true;
        if delegation.terms.iter().any(|term| {
            term.verbs.contains(&spec.verb.authority_verb())
                && ConnectorBoundsComparator::covers_operation(&requested, &term.bounds)
        }) {
            return true;
        }
    }
    !has_delegation && !is_private(connector)
}

fn operation_bounds(
    operation: &str,
    spec: &ConnectorOperation,
    chain: &[crate::identity::ChainLink],
) -> AuthorityBounds {
    AuthorityBounds {
        operations: vec![NonEmptyString::from(operation)],
        scopes: spec.scopes.iter().cloned().collect(),
        packages: chain
            .iter()
            .map(|link| link.package.clone())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect(),
        ..AuthorityBounds::default()
    }
}

/// The intent as the narrowest term: one verb, one operation, its scopes and
/// the exact target. Use caps are admitted only after custody can reserve them.
fn term_request(
    instance: &ConnectorInstance,
    actor_ref: Reference,
    operation: &str,
    spec: &ConnectorOperation,
    target: &str,
    uses: Option<AuthorityUseLimit>,
    chain: &[crate::identity::ChainLink],
) -> AttenuationRequest {
    // The chain sits in the term's bounds and the receipt, never in the
    // intent, so the same act through two wrappers is one act (D31).
    AttenuationRequest {
        principal_ref: actor_ref,
        resource_ref: capability::instance_reference(instance),
        verbs: vec![spec.verb.authority_verb()],
        bounds: AuthorityBounds {
            targets: vec![NonEmptyString::from(target)],
            uses,
            ..operation_bounds(operation, spec, chain)
        },
        expires_at: None,
    }
}

/// Why a link doesn't cover a call: which, named as a person reads it, and
/// why.
struct NotCovered {
    parent: DerivationParent,
    by: String,
    why: String,
}

impl std::fmt::Display for NotCovered {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "this call isn't covered by {}: {}",
            self.by, self.why
        )
    }
}

fn derive(
    capability: &Capability,
    delegations: &Delegations,
    request: &AttenuationRequest,
    intent_digest: &str,
    approvals: Vec<AuthorityApproval>,
    at: String,
) -> Result<(AuthorityTerm, AuthorityDerivation), NotCovered> {
    // Each approval is evidence for the term it admits.
    let approval_evidence = approvals
        .iter()
        .map(|approval| AuthorityEvidence {
            kind: AuthorityEvidenceKind::Approval,
            reference: approval.approval_ref.clone(),
            term: None,
        })
        .collect::<Vec<_>>();
    let derived_at = IsoDateTime::from(at);
    let (term, proofs) = derive_execution_term(
        &ExecutionTermRequest {
            capability: &capability.term,
            delegations: &delegations.terms,
            intent: request,
            intent_digest,
            approvals,
            issued_by_ref: Reference::runx(ReferenceType::Host, "runx-kernel"),
        },
        &ConnectorBoundsComparator,
        derived_at.clone(),
    )
    .map_err(|error| {
        let parent = error.parent();
        let by = match parent {
            DerivationParent::Capability => capability.source.clone(),
            DerivationParent::Delegation(index) => delegations
                .names
                .get(index)
                .cloned()
                .unwrap_or_else(|| format!("delegation link {index}")),
        };
        NotCovered {
            parent,
            by,
            why: error.to_string(),
        }
    })?;
    let mut evidence = vec![AuthorityEvidence {
        kind: AuthorityEvidenceKind::Capability,
        reference: capability.term.issued_by_ref.clone(),
        term: Some(capability.term.clone()),
    }];
    if delegations.sources.len() != delegations.terms.len() {
        return Err(NotCovered {
            parent: DerivationParent::Delegation(0),
            by: "a delegation link".to_owned(),
            why: "it has no statement it was made under".to_owned(),
        });
    }
    evidence.extend(
        delegations
            .terms
            .iter()
            .zip(&delegations.sources)
            .map(|(term, source)| AuthorityEvidence {
                kind: AuthorityEvidenceKind::Delegation,
                reference: source.clone(),
                term: Some(term.clone()),
            }),
    );
    evidence.extend(approval_evidence);
    Ok((
        term.clone(),
        AuthorityDerivation {
            term_id: term.term_id.clone(),
            intent_digest: NonEmptyString::from(intent_digest),
            evidence,
            proofs,
            derived_at,
        },
    ))
}

fn digest<T: serde::Serialize + ?Sized>(value: &T) -> Result<Digest, String> {
    stable_digest(value).map_err(|error| format!("the call cannot be digested: {error}"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use runx_contracts::{InstanceAuthority, Placement};

    use super::pins_current;
    use crate::ConnectorScope;
    use crate::kernel::instances::pinned;

    /// An operation's schema refusal says what to send, never the value it
    /// was given: the field it lacks with its words, and each shape a
    /// one-of takes.
    #[test]
    fn a_schema_refusal_says_what_to_send() {
        let manifest =
            runx_parser::parse_connector_manifest(&runx_contracts::control::connector_manifest())
                .unwrap();
        let edit = manifest
            .operations
            .iter()
            .find(|(name, _)| name.as_str() == "loop.edit")
            .map(|(_, operation)| operation)
            .unwrap();
        let refused = |input: serde_json::Value| {
            super::input_conforms(edit, &serde_json::from_value(input).unwrap()).unwrap_err()
        };
        let lacks = refused(serde_json::json!({"loop": "rates", "brief": "Read.", "why": "asked"}));
        assert!(
            lacks.starts_with("the input lacks revision, which this operation needs"),
            "{lacks}"
        );
        let shapes = refused(serde_json::json!({
            "loop": "rates", "revision": "sha256:00", "on": [{"weekly": "monday"}], "why": "asked",
        }));
        assert!(
            shapes.starts_with("the input at \"/on/0\" must be one of: Every length of time (every); or At a time of day, on the days given (at and tz)"),
            "{shapes}"
        );
        assert!(!shapes.contains("monday"), "{shapes}");
    }

    /// Two plugins ship a connector of the same name and the same operations.
    /// Its process tool is each plugin's own code, so an account confirmed
    /// for one plugin's connector never serves the other's.
    #[test]
    fn an_instance_serves_only_the_connector_revision_it_was_confirmed_for() {
        let plugin = |tool_source: &str| {
            let root = tempfile::tempdir().unwrap();
            let skill = root.path().join("skills/sync");
            std::fs::create_dir_all(&skill).unwrap();
            let connector = root.path().join("connectors/acme");
            std::fs::create_dir_all(&connector).unwrap();
            std::fs::write(
                connector.join("connector.yaml"),
                r#"schema: runx.connector.v1
name: acme
title: Acme
description: Syncs records.
auth:
  credentials:
    key:
      kind: api_key
      fields: [{name: key}]
      delivery: {env: ACME_KEY}
      audience: [api.acme.invalid]
placements: {local: {auth: [credentials]}}
operations:
  records.read:
    description: Read records.
    verb: read
    scopes: [records.read]
    credentials: [key]
    target: {template: "acme://records"}
    implementation:
      process: {tool: acme.records}
"#,
            )
            .unwrap();
            let tool = connector.join("tools/acme/records");
            std::fs::create_dir_all(&tool).unwrap();
            std::fs::write(
                tool.join("manifest.json"),
                r#"{"schema": "runx.tool.manifest.v1", "name": "acme.records", "version": "0.1.0", "description": "Reads records.", "process": {"command": "node", "args": ["./records.mjs"]}}"#,
            )
            .unwrap();
            std::fs::write(tool.join("records.mjs"), tool_source).unwrap();
            let loaded = ConnectorScope::at(&skill)
                .unwrap()
                .connector("acme")
                .unwrap();
            (root, loaded)
        };
        let (_first_root, first) = plugin("process.stdout.write('{}');\n");
        let (_second_root, second) = plugin("process.stdout.write('{\"other\":true}');\n");
        assert_eq!(first.operation_digests, second.operation_digests);
        assert_ne!(first.connector_digest, second.connector_digest);

        let instance = pinned(
            &first,
            runx_contracts::InstanceId::new("acme").unwrap(),
            Placement::Local,
            "runx:principal:operator".to_owned(),
            None,
            InstanceAuthority::Environment {
                credential: runx_contracts::connector::CredentialName::new("key").unwrap(),
                variable: runx_contracts::connector::EnvName::new("ACME_KEY").unwrap(),
                scopes: vec!["records.read".into()],
            },
        );
        let (name, _, digest) = first.operation("records.read").unwrap();
        pins_current(&first, name, digest, &instance).unwrap();
        let refused = pins_current(&second, name, digest, &instance).unwrap_err();
        assert!(refused.contains("changed since instance"), "{refused}");
    }

    /// A GitHub repository is `owner/name`, and neither part is a dot
    /// segment, which a URL parser would resolve into another resource:
    /// `../user` would read `/user/issues`, and `acme/..` would pass a term on
    /// `acme/*`. Every operation's grammar refuses both, and admission refuses
    /// the call before its target is rendered.
    #[test]
    fn the_github_repository_grammar_refuses_dot_segments() {
        let manifest = runx_parser::parse_connector_manifest(include_str!(
            "../../../../connectors/github/connector.yaml"
        ))
        .unwrap();
        let mut checked = 0;
        for (name, operation) in &manifest.operations {
            let Some(grammar) = operation
                .input_schema
                .as_ref()
                .and_then(|schema| schema.get("properties"))
                .and_then(runx_contracts::JsonValue::as_object)
                .and_then(|properties| properties.get("repository"))
            else {
                continue;
            };
            let validator = runx_contracts::schema_options()
                .build(&serde_json::to_value(grammar).unwrap())
                .unwrap();
            for refused in [
                "../user",
                "acme/..",
                "./app",
                "acme/.",
                "../..",
                "acme/./app",
            ] {
                assert!(
                    !validator.is_valid(&serde_json::json!(refused)),
                    "{name} admits {refused}"
                );
            }
            for admitted in [
                "acme/app",
                "acme/.github",
                "acme/app.js",
                "acme/...",
                "a-b/c_d",
            ] {
                assert!(
                    validator.is_valid(&serde_json::json!(admitted)),
                    "{name} refuses {admitted}"
                );
            }
            checked += 1;
        }
        assert!(
            checked >= 20,
            "every repository grammar is checked: {checked}"
        );
        let read = &manifest.operations
            [&runx_contracts::connector::OperationName::new("issue.read".to_owned()).unwrap()];
        let input = |repository: &str| {
            serde_json::from_value::<runx_contracts::JsonObject>(
                serde_json::json!({"repository": repository, "number": 7}),
            )
            .unwrap()
        };
        super::input_conforms(read, &input("acme/app")).unwrap();
        let refused = super::input_conforms(read, &input("acme/..")).unwrap_err();
        assert!(refused.contains("\"/repository\""), "{refused}");
        let mut extra = input("acme/app");
        extra.insert(
            "purpose".to_owned(),
            runx_contracts::JsonValue::String("read it".to_owned()),
        );
        let refused = super::input_conforms(read, &extra).unwrap_err();
        assert!(
            refused.starts_with(
                "the input has purpose, which this operation does not take: it takes "
            ),
            "{refused}"
        );
        assert!(
            refused.contains("number") && refused.contains("repository"),
            "{refused}"
        );
    }

    /// A step whose run chooses among connectors is refused only when none
    /// of them can serve it, and then with each one's reason: the choice the
    /// run meant is among them, whichever it is, never hidden by the first.
    #[test]
    fn every_choice_refused_names_each_choice_and_its_reason() {
        use runx_contracts::{AdmissionCheck, CheckOutcome};
        let refusal = |check, detail: &str| {
            let mut reasons = super::Reasons(Vec::new(), None);
            reasons.push(check, CheckOutcome::Fail, detail);
            super::Refusal {
                check,
                reasons: reasons.0,
                verb: None,
                setup: None,
            }
        };
        let send = runx_contracts::connector::OperationName::new("message.send").unwrap();
        let alone = super::every_choice_refused(
            "mail",
            &send,
            vec![("mailsim", refusal(AdmissionCheck::Instance, "no instance"))],
        )
        .unwrap();
        assert_eq!(
            alone.message(),
            "no instance",
            "one choice keeps its own refusal"
        );
        let both = super::every_choice_refused(
            "mail",
            &send,
            vec![
                ("mailsim", refusal(AdmissionCheck::Instance, "no instance")),
                ("nitrosend", refusal(AdmissionCheck::Cost, "over the limit")),
            ],
        )
        .unwrap();
        assert_eq!(
            both.message(),
            "no connector slot mail lists can serve mail/message.send: mailsim: no instance; nitrosend: over the limit"
        );
        assert!(
            super::every_choice_refused("mail", &send, Vec::new()).is_none(),
            "a choice that serves refuses nothing"
        );
    }
}
