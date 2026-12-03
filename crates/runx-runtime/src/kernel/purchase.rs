//! The kernel's purchase of a paid skill (S10, N10, N11).
//!
//! A call that reaches a method the registry sells is bought, never run here,
//! at any depth: a top-level `runx skill`, a `skill:` step, an agent's skill
//! call. The kernel takes Cloud's quote for the call's inputs, and the call
//! waits on the person's exact decision: the quote's offer, seller and price,
//! and each payment method that can pay it: the account's runx balance, when
//! the purchase takes it and it covers the price, and each hosted payment
//! grant that pays on the quote's network. On their answer the kernel reserves
//! the amount against the run's limit, whichever method pays, in the commit
//! that claims the purchase, then makes one keyed purchase that runx pays from
//! that method. A purchase is an effect: claimed before it is sent,
//! resent under its key when its outcome is unknown, settled when it is read
//! back fulfilled or refunded. What it bought stays in runx custody: the call
//! returns the purchase as its buyer reads it, with what runx holds for it,
//! never a held value.

use crate::kernel::store::Source as _;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use runx_contracts::{
    CurrencyCode, Digest, InstanceAuthority, JsonObject, OfferVersionBinding, PaidSkillOfferTerms,
    Placement, PortableAmountMinor, PrincipalReference, Purchase, PurchaseExecutionState,
    PurchaseMethod, PurchaseOutcomeGate, PurchasePaymentChallenge, PurchasePaymentOption,
    PurchasePaymentOptionBinding, PurchasePaymentState, PurchaseQuote, PurchaseRead,
    PurchaseRequest, QUOTE_PURCHASE_RESULT_SCHEMA, QuotePurchaseResult,
    RUNX_BALANCE_SETTLEMENT_FAMILY, Reference, ResolutionRequest, sha256_prefixed,
};
use serde::{Deserialize, Serialize};

use super::custody::{ApprovalRecord, Attempt, EffectCustody, Pending, Settlement};
use super::operation::hosted::{HostedClient, HostedSession};
use super::operation::packet::Readback;
use super::spend::{self, SpendError};
use super::store::{Append, Expected, KernelStore, StreamEvent};
use crate::RuntimeError;
use crate::host::Host;
use crate::http::HttpMethod;

const POLL: Duration = Duration::from_secs(2);
/// The term every purchase attempt is recorded under: a purchase is
/// authorized by the person's decision, not by a connector's capability.
pub(crate) const PURCHASE_TERM: &str = "runx:purchase";

/// A method the registry sells, reached by a call.
#[derive(Clone, Debug)]
pub(crate) struct PaidMethod {
    pub skill_id: String,
    pub version: Option<String>,
    pub method: String,
    pub terms: PaidSkillOfferTerms,
}

impl PaidMethod {
    /// The method a call reaches through `reference`, when the registry
    /// sells it: a `registry:` reference whose method carries an offer. A
    /// package run from its own source is its author's, and is run, not
    /// bought.
    pub(crate) fn reached(
        reference: &str,
        version: Option<&str>,
        method: &str,
        offer: Option<&PaidSkillOfferTerms>,
    ) -> Option<Self> {
        let registry_ref = runx_parser::registry_ref(reference)?;
        let terms = offer?.clone();
        let parsed = crate::registry::parse_registry_ref(registry_ref);
        Some(Self {
            skill_id: parsed.skill_id,
            version: parsed.version.or_else(|| version.map(str::to_owned)),
            method: method.to_owned(),
            terms,
        })
    }

    /// What a purchase of this method is, as its custody and readback name it.
    fn target(&self) -> String {
        format!("runx:purchase:{}#{}", self.skill_id, self.method)
    }

    fn route(&self) -> Option<String> {
        let (publisher, name) = self.skill_id.split_once('/').filter(|(publisher, name)| {
            !publisher.is_empty() && !name.is_empty() && !name.contains('/')
        })?;
        Some(format!("/v1/skills/{publisher}/{name}/run"))
    }
}

/// One call that buys a paid method.
pub(crate) struct PurchaseCall<'a> {
    pub paid: &'a PaidMethod,
    pub inputs: &'a JsonObject,
    /// The run the call is made in; its root's ledger holds the reservation.
    pub run_id: &'a str,
    pub step_id: &'a str,
    /// Where the decision is asked: the address a person's answer names.
    pub address: &'a str,
    /// The run's money limit, in micro-USD.
    pub limit: Option<u64>,
    pub env: &'a BTreeMap<String, String>,
    pub cwd: &'a Path,
    /// The runx API session the purchase is made through.
    pub hosted: &'a HostedClient,
    /// When the run observes the purchase: its approval is recorded at it.
    pub clock: &'a crate::RunClock,
    /// The run's claim the purchase is made under, committed before it's
    /// quoted: its attempt is linked to it.
    pub claim: Option<&'a super::claim_link::ClaimId>,
    /// The attempt of the step that makes the purchase, which its quote is
    /// keyed by: every pass of the attempt asks the same quote.
    pub attempt: u32,
}

/// How a purchase ended for its call.
pub(crate) enum Bought {
    /// Fulfilled: what the buyer reads, and what settles the act once the
    /// step that bought it is sealed.
    Fulfilled {
        purchase: Box<PurchaseRead>,
        settlement: PurchaseSettlement,
    },
    /// Nothing was bought: refused before any money moved, declined, or
    /// refunded.
    Refused { code: String, reason: String },
}

/// What settles a fulfilled purchase's act when its step is sealed.
pub(crate) struct PurchaseSettlement {
    custody: EffectCustody,
    spend: Option<(String, String)>,
}

impl PurchaseSettlement {
    pub(crate) fn sealed(self, receipt_id: String) -> Settlement {
        self.custody.settlement(receipt_id, &[], self.spend)
    }

    /// What the step that bought `purchase` seals: the purchase as its act,
    /// under the term the person's decision issued, and that decision, as
    /// custody holds it, as the act's evidence. A receipt says who paid
    /// what, to whom, and on whose word, as an operation's says it.
    pub(crate) fn seal(&self, read: &PurchaseRead) -> Result<SealedPurchase, RuntimeError> {
        let purchase = &read.purchase;
        let approval = self
            .custody
            .pending()
            .map_err(state)?
            .and_then(|pending| pending.approval);
        let bought = format!("runx:purchase:{}", purchase.purchase_id.as_str());
        let target = Reference::with_uri(runx_contracts::ReferenceType::Target, bought.as_str());
        let buyer = purchase.buyer_ref.as_reference().clone();
        let issued_by = approval
            .as_ref()
            .and_then(super::custody::ApprovalRecord::approved_by)
            .unwrap_or_else(|| buyer.clone());
        let term = runx_contracts::AuthorityTerm {
            term_id: PURCHASE_TERM.into(),
            principal_ref: buyer.clone(),
            resource_ref: target.clone(),
            verbs: vec![runx_contracts::AuthorityVerb::Execute],
            bounds: runx_contracts::AuthorityBounds {
                targets: vec![bought.as_str().into()],
                uses: Some(runx_contracts::AuthorityUseLimit {
                    total: Some(1),
                    per_day: None,
                }),
                ..Default::default()
            },
            approvals: approval
                .iter()
                .map(|record| runx_contracts::AuthorityApproval {
                    approval_ref: Reference::with_uri(
                        runx_contracts::ReferenceType::Verification,
                        record.uri(),
                    ),
                    approved_by_ref: record.approved_by(),
                    approved_at: record
                        .by
                        .is_person()
                        .then(|| record.recorded_at.clone().into()),
                })
                .collect(),
            expires_at: None,
            issued_by_ref: issued_by,
            credential_ref: None,
        };
        let produced = purchase_receipt(read)
            .map(|id| Reference::runx(runx_contracts::ReferenceType::Receipt, &id));
        Ok(SealedPurchase {
            call: crate::receipts::SealedCall {
                operation_intent: None,
                act: None,
                description: format!(
                    "Buy {} from {} for {} {}",
                    purchase.skill_ref.uri.as_str(),
                    purchase.seller_ref.as_reference().uri.as_str(),
                    purchase.amount_minor.get(),
                    purchase.currency.as_str(),
                )
                .into(),
                legitimacy: runx_contracts::TermLegitimacy::for_term(PURCHASE_TERM)
                    .ok_or_else(|| engine("the purchase term cannot name a legitimacy"))?,
                target_ref: Some(target),
                effects: produced.into_iter().collect(),
                context_ref: None,
            },
            authority: crate::receipts::SealAuthority {
                actor_ref: Some(buyer),
                terms: vec![term],
                ..Default::default()
            },
            evidence: approval
                .iter()
                .map(|record| {
                    let mut reference = Reference::with_uri(
                        runx_contracts::ReferenceType::Verification,
                        record.uri(),
                    );
                    reference.label = Some("the person's decision it was paid on".into());
                    reference
                })
                .collect(),
        })
    }
}

/// What a purchase's step seals beyond its own outcome.
pub(crate) struct SealedPurchase {
    pub call: crate::receipts::SealedCall,
    pub authority: crate::receipts::SealAuthority,
    pub evidence: Vec<Reference>,
}

/// The seller's receipt for what the purchase ran, when runx holds one.
fn purchase_receipt(read: &PurchaseRead) -> Option<String> {
    read.receipt
        .as_ref()
        .and_then(|receipt| receipt.get("id"))
        .and_then(runx_contracts::JsonValue::as_str)
        .map(str::to_owned)
}

/// What a decided purchase commits to, as its buyer approved it. runx's every
/// answer about the purchase must name the same purchase, offer, package and
/// amount, for the buyer the session acts for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Commitments {
    purchase_id: String,
    input_digest: Digest,
    seller_ref: PrincipalReference,
    skill_ref: Reference,
    offer_version: OfferVersionBinding,
    package_digest: Digest,
    amount_minor: PortableAmountMinor,
    currency: CurrencyCode,
}

impl Commitments {
    fn of(purchase: &Purchase) -> Self {
        Self {
            purchase_id: purchase.purchase_id.as_str().to_owned(),
            input_digest: purchase.input_digest.clone(),
            seller_ref: purchase.seller_ref.clone(),
            skill_ref: purchase.skill_ref.clone(),
            offer_version: purchase.offer_version.clone(),
            package_digest: purchase.package_digest.clone(),
            amount_minor: purchase.amount_minor,
            currency: purchase.currency.clone(),
        }
    }

    /// Whether runx answered about this purchase, bought by `buyer`: the one
    /// check every answer passes, a success as a refusal.
    fn answered_by(&self, purchase: &Purchase, buyer: &str) -> Result<(), String> {
        let answered = Self::of(purchase);
        let differs = [
            (
                "purchase",
                answered.purchase_id != self.purchase_id
                    || answered.input_digest != self.input_digest,
            ),
            (
                "buyer",
                purchase.buyer_ref.as_reference().uri.as_str() != buyer,
            ),
            (
                "offer",
                answered.seller_ref != self.seller_ref
                    || answered.skill_ref != self.skill_ref
                    || answered.offer_version != self.offer_version,
            ),
            ("package", answered.package_digest != self.package_digest),
            (
                "amount",
                answered.amount_minor != self.amount_minor || answered.currency != self.currency,
            ),
        ]
        .into_iter()
        .filter_map(|(commitment, differs)| differs.then_some(commitment))
        .collect::<Vec<_>>();
        if differs.is_empty() {
            return Ok(());
        }
        Err(format!(
            "runx answered about another {} than the one decided",
            differs.join(" and ")
        ))
    }
}

/// What a resend of an attempted purchase needs, committed with the attempt.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
enum PurchaseEvent {
    Decided {
        idempotency_key: String,
        purchase: Box<Commitments>,
        method: Paid,
        /// The run whose ledger reserved the amount, and its key there.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        spend: Option<(String, String)>,
        /// The exact route and body it sends, which a resend sends byte for
        /// byte, never a body rebuilt from the call as a later runx makes it.
        /// Absent where the runx that decided it kept none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request: Option<SentRequest>,
    },
    Answered {
        idempotency_key: String,
    },
    /// The quote a purchase is about to ask for, recorded before it posts: a
    /// quote posts too, and can leave an unpaid purchase at runx, so a quote
    /// taken up again is asked as this one was, under its key, for the same
    /// buyer at the same endpoint.
    Quoting {
        idempotency_key: String,
        request: SentRequest,
        endpoint: String,
    },
}

impl StreamEvent for PurchaseEvent {
    const KIND: &'static str = "purchase";

    fn event_type(&self) -> &'static str {
        match self {
            Self::Decided { .. } => "decided",
            Self::Answered { .. } => "answered",
            Self::Quoting { .. } => "quoting",
        }
    }
}

/// The exact request a decided purchase sends.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SentRequest {
    route: String,
    body: String,
}

/// Cloud's quote for one call's inputs: the unpaid purchase it admitted, the
/// challenge that pays it, and what the account's balance holds when
/// the purchase takes it.
struct Quote {
    purchase: Purchase,
    payment_options: Vec<PurchasePaymentChallenge>,
    balance_micro: Option<u64>,
    expires_at: runx_contracts::schema::IsoDateTime,
}

/// What pays a decided purchase, as the attempt records and sends it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
enum Paid {
    /// The account's runx balance.
    Balance,
    /// A hosted payment grant.
    Grant {
        grant_id: String,
        option: PurchasePaymentOptionBinding,
    },
}

/// A payment method the payer holds that can pay the quote.
struct Method {
    offered: PurchaseMethod,
    paid: Paid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    approved: bool,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    choice: Option<String>,
}

/// Buy the call's method, or continue the purchase an earlier attempt of the
/// same step left unsettled.
pub(crate) fn buy(call: &PurchaseCall<'_>, host: &mut dyn Host) -> Result<Bought, RuntimeError> {
    #[cfg(feature = "crash-points")]
    let _acting = crate::crash::acting(call.step_id);
    if call
        .env
        .contains_key(crate::execution_environment::RUNX_HOSTED_WORKSPACE_POLICY_JSON_ENV)
    {
        return Ok(refused(
            "purchase_unattended",
            "a run no person answers cannot buy; a paid skill is bought where its buyer decides",
        ));
    }
    let store = KernelStore::for_project(&crate::paths::RunxPaths::resolve(call.env, call.cwd))
        .map_err(state)?;
    // The call's one time, read once from its run's clock: its quote's and
    // methods' expiry are decided at it and its approval is recorded at it,
    // so a replay decides what the call decided when it was admitted.
    let at = call.clock.now();
    // A claimed purchase's attempts are kept where its claim's link says,
    // never where this runx would key them; one with no link yet is kept
    // where this runx keys the step's purchase.
    let derived =
        sha256_prefixed(format!("purchase\0{}\0{}", call.run_id, call.step_id).as_bytes());
    let key = match call.claim {
        Some(claim) => super::claim_link::entries(&store, claim, super::claim_link::Role::Purchase)
            .map_err(state)?
            .last()
            .map_or(derived, |entry| entry.custody.clone()),
        None => derived,
    };
    let custody = EffectCustody::for_key(Arc::clone(&store), key.clone());
    let recorded = custody.custody().map_err(state)?;
    let client = call.hosted;

    if let Some(pending) = recorded.pending {
        // An attempt may have paid: only Cloud's answer under its key settles it.
        let session = client
            .session(call.env, call.cwd)
            .map_err(|reason| unknown(call.step_id, &pending, reason))?;
        return recover(call, &session, &store, &custody, &key, &pending);
    }

    // A purchase in flight goes to the route its attempt recorded; a new one
    // to the route its seller's skill names.
    let Some(route) = call.paid.route() else {
        return Ok(refused(
            "purchase_invalid",
            format!("paid skill {} is not publisher/name", call.paid.skill_id),
        ));
    };

    let session = match client.session(call.env, call.cwd) {
        Ok(session) => session,
        Err(reason) => {
            return Ok(refused(
                "account_required",
                format!("buying a paid skill needs a runx account: {reason}"),
            ));
        }
    };
    let purchase_key = sha256_prefixed(format!("{key}\0{}", recorded.sequence).as_bytes());
    // The quote is the step attempt's, recorded before it posts, since a
    // quote posts too and can leave an unpaid purchase at runx. Every pass of
    // the attempt asks the quote it recorded, under its key: the pass that
    // carries the person's decision among them, though it claims the step
    // again, so it asks what they decided on. A new attempt of the step asks
    // a new one.
    let quote_key = sha256_prefixed(
        format!(
            "purchase-quote\0{key}\0{}\0{}",
            recorded.sequence, call.attempt
        )
        .as_bytes(),
    );
    let request = match quoted_before(&store, &key, &quote_key)? {
        Some((_, endpoint)) if endpoint != session.identity_binding() => {
            return Ok(refused(
                "purchase_account_changed",
                "the account or endpoint this purchase is made through changed since it was quoted",
            ));
        }
        Some((request, _)) => request,
        None => {
            let request = SentRequest {
                route: route.clone(),
                body: quote_body(call),
            };
            store
                .append(vec![append(
                    &store,
                    &key,
                    &PurchaseEvent::Quoting {
                        idempotency_key: quote_key.clone(),
                        request: request.clone(),
                        endpoint: session.identity_binding(),
                    },
                )?])
                .map_err(state)?;
            request
        }
    };
    let quote = match quote(&request, &session, &quote_key, &at) {
        Ok(quote) => quote,
        Err(Unquoted::Refused(refusal)) => return Ok(refusal),
        // A claimed purchase's quote may have left an unpaid purchase at
        // runx, and its claim stands: it's asked again under its key, so a
        // blip never costs the person's decision. One unclaimed has nothing
        // to go on from, and is refused.
        Err(Unquoted::Unreached(reason)) if call.claim.is_some() => {
            return Err(RuntimeError::ProviderReadbackPending {
                step_id: call.step_id.to_owned(),
                reason: format!("{reason}; resume the run to ask again"),
                resend: runx_contracts::RetryResend::Safe,
            });
        }
        Err(Unquoted::Unreached(reason)) => return Ok(refused("quote_unavailable", reason)),
    };
    // runx holds an unpaid purchase under the quote's key, and nothing of
    // its answer is recorded here.
    #[cfg(feature = "crash-points")]
    crate::crash::at("after_quote", call.step_id);
    if let Some(refusal) = disagreement(call, &quote) {
        return Ok(refusal);
    }
    let amount_micro = match usd_micro(&quote.purchase) {
        Ok(amount) => amount,
        Err(refusal) => return Ok(refusal),
    };
    if let Some(limit) = call.limit {
        let status = spend::status(
            &store,
            crate::execution::run_record::root_run_id(call.run_id),
        )
        .map_err(state)?;
        let remaining = limit.saturating_sub(status.committed_usd_micro);
        if amount_micro > remaining {
            return Ok(refused(
                "cost_limit_exceeded",
                format!(
                    "the purchase costs {amount_micro} micro-USD and the run has {remaining} of its {limit} left"
                ),
            ));
        }
    }
    let methods = methods(call, &store, &quote, amount_micro, &at)?;
    if methods.is_empty() {
        return Ok(refused(
            "payment_method_unavailable",
            format!(
                "nothing this account holds pays {amount_micro} micro-USD through {}: add funds to its runx balance, or connect a compatible payment grant",
                quote
                    .payment_options
                    .iter()
                    .map(|option| option.settlement_family.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }

    let request = purchase_request(call, &quote, &methods)?;
    let resolution = ResolutionRequest::Purchase {
        id: call.address.into(),
        purchase: Box::new(request),
    };
    let request_digest =
        crate::execution::run_record::request_digest(&resolution).map_err(RuntimeError::from)?;
    let Some(response) = host.resolve(resolution.clone())? else {
        return Err(RuntimeError::ResolutionPending {
            step_id: call.step_id.to_owned(),
            reason: format!(
                "buying {}#{} waits on its buyer's decision",
                call.paid.skill_id, call.paid.method
            ),
            request: Box::new(resolution),
            child: None,
        });
    };
    if !response.by.is_person() {
        return Ok(refused(
            "purchase_not_decided",
            "a purchase is decided by a person, never by an agent",
        ));
    }
    let decision: Decision =
        match serde_json::to_value(&response.payload).and_then(serde_json::from_value) {
            Ok(decision) => decision,
            Err(error) => {
                return Ok(refused(
                    "purchase_answer_invalid",
                    format!("a purchase is answered with approved and choice: {error}"),
                ));
            }
        };
    if !decision.approved {
        return Ok(refused(
            "purchase_declined",
            decision
                .reason
                .unwrap_or_else(|| "the buyer declined the purchase".to_owned()),
        ));
    }
    let Some(method) = decision.choice.as_deref().and_then(|choice| {
        methods
            .iter()
            .find(|method| method.offered.choice() == choice)
    }) else {
        return Ok(refused(
            "purchase_choice_invalid",
            "an approved purchase names one of the request's methods as its choice",
        ));
    };

    let spend_cover = match call.limit {
        Some(limit) => match spend::cover(
            &store,
            call.run_id,
            limit,
            &purchase_key,
            &request_digest,
            amount_micro,
        ) {
            Ok(cover) => Some(cover),
            Err(SpendError::Exceeded { .. }) => {
                return Ok(refused(
                    "cost_limit_exceeded",
                    "the run spent its limit while the purchase waited",
                ));
            }
            Err(error) => return Err(state(error)),
        },
        None => None,
    };
    let spend = spend_cover
        .as_ref()
        .map(|_| (call.run_id.to_owned(), purchase_key.clone()));
    let request = SentRequest {
        route,
        body: purchase_body(call, &method.paid, quote.purchase.purchase_id.as_str())?,
    };
    let decided = PurchaseEvent::Decided {
        idempotency_key: purchase_key.clone(),
        purchase: Box::new(Commitments::of(&quote.purchase)),
        method: method.paid.clone(),
        spend: spend.clone(),
        request: Some(request.clone()),
    };
    let approval = ApprovalRecord::new(response.by.clone(), request_digest.clone(), at.clone());
    custody
        .attempt_with(
            &Attempt {
                intent_digest: &request_digest,
                authority_term_id: PURCHASE_TERM,
                mandate_ref: None,
                idempotency_key: &purchase_key,
                instance_binding: &session.identity_binding(),
                attempt: 1,
                approval: Some(&approval),
                implementation_digest: None,
                admitted_at: recorded.head,
                sequence: recorded.sequence,
                claim: call
                    .claim
                    .map(|claim| (claim, super::claim_link::Role::Purchase)),
                pinned: super::custody::Pinned {
                    spend: spend
                        .as_ref()
                        .map(|(run_id, spend_key)| super::custody::Reserved {
                            run_id: run_id.clone(),
                            spend_key: spend_key.clone(),
                        }),
                    ..super::custody::Pinned::default()
                },
            },
            &[],
            spend_cover.as_ref(),
            vec![append(&store, &key, &decided)?],
        )
        .map_err(state)?;
    // Decided, its attempt, its link and its reservation are committed
    // together, and nothing is sent.
    #[cfg(feature = "crash-points")]
    crate::crash::at("after_attempt", call.step_id);
    let sent = Sent {
        recovering: false,
        idempotency_key: purchase_key,
        purchase: Commitments::of(&quote.purchase),
        spend,
        request,
    };
    send(call, &session, &store, &custody, &key, &sent)
}

/// What an attempt sends, and what it reserved.
struct Sent {
    recovering: bool,
    idempotency_key: String,
    purchase: Commitments,
    spend: Option<(String, String)>,
    request: SentRequest,
}

/// The exact body a purchase of `call`, paid by `method`, sends for the
/// quoted purchase `purchase_id`.
fn purchase_body(
    call: &PurchaseCall<'_>,
    method: &Paid,
    purchase_id: &str,
) -> Result<String, RuntimeError> {
    let mut account_payment = serde_json::to_value(method)
        .map_err(|error| RuntimeError::json("writing the purchase", error))?;
    if let Some(object) = account_payment.as_object_mut() {
        object.insert("purchase_id".to_owned(), serde_json::json!(purchase_id));
    }
    let mut body = serde_json::json!({
        "method": call.paid.method,
        "inputs": call.inputs,
        "account_payment": account_payment,
    });
    if let (Some(version), Some(object)) = (&call.paid.version, body.as_object_mut()) {
        object.insert("version".to_owned(), serde_json::json!(version));
    }
    Ok(body.to_string())
}

/// Continue an attempt an earlier pass left unsettled, as it was decided:
/// read back the purchase it bought; read it first where its answer wasn't
/// recorded, and follow it when it paid or started; only an unpaid,
/// unstarted purchase is sent again, under its key, with the body its
/// attempt recorded.
fn recover(
    call: &PurchaseCall<'_>,
    session: &HostedSession,
    store: &Arc<KernelStore>,
    custody: &EffectCustody,
    key: &str,
    pending: &Pending,
) -> Result<Bought, RuntimeError> {
    if pending.instance_binding != session.identity_binding() {
        return Err(unknown(call.step_id, pending,
            "the current account and endpoint do not match the recorded purchase binding; the original attempt remains unresolved".to_owned()));
    }
    let mut sent = None;
    let mut answered = false;
    for recorded in store.read_stream::<PurchaseEvent>(key).map_err(state)? {
        match recorded.event {
            PurchaseEvent::Decided {
                idempotency_key,
                purchase,
                spend,
                request,
                ..
            } if idempotency_key == pending.idempotency_key => {
                // A purchase decided by a runx that kept no request can't be
                // sent again as it was decided.
                let request = request.ok_or_else(|| {
                    unknown(
                        call.step_id,
                        pending,
                        "the runx that decided the purchase kept no request to send it again with; read it at runx before resuming".to_owned(),
                    )
                })?;
                sent = Some(Sent {
                    recovering: true,
                    idempotency_key,
                    purchase: *purchase,
                    spend,
                    request,
                });
            }
            PurchaseEvent::Answered { idempotency_key }
                if idempotency_key == pending.idempotency_key =>
            {
                answered = true;
            }
            _ => {}
        }
    }
    let Some(sent) = sent else {
        return Err(unknown(
            call.step_id,
            pending,
            "the attempt records no decision to send it again with".to_owned(),
        ));
    };
    if answered {
        return follow(call, session, custody, &sent);
    }
    // Its answer may have been lost: what runx holds of the purchase says
    // whether it paid or started, and only one that did neither goes again.
    let reading = read_sent(call, session, custody, &sent)?;
    if reading.purchase.payment_state != PurchasePaymentState::Unpaid
        || reading.purchase.execution_state != PurchaseExecutionState::Unstarted
    {
        return settle_or_follow(call, session, custody, reading, &sent);
    }
    send(call, session, store, custody, key, &sent)
}

/// Send the purchase under its key, with the route and body its attempt
/// recorded: runx pays it from the chosen method against the quote, and runs
/// the seller.
fn send(
    call: &PurchaseCall<'_>,
    session: &HostedSession,
    store: &Arc<KernelStore>,
    custody: &EffectCustody,
    key: &str,
    sent: &Sent,
) -> Result<Bought, RuntimeError> {
    let hold = |reason: String| held(call, custody, sent, reason);
    let response = match session.exchange(
        HttpMethod::Post,
        &sent.request.route,
        Some(sent.request.body.clone()),
        Some(&sent.idempotency_key),
        "application/json",
    ) {
        Ok(response) => response,
        Err(error) => return Err(hold(format!("the purchase may have been sent: {error}"))),
    };
    match response.status {
        200..=299 => {
            let reading: PurchaseRead = serde_json::from_str(&response.body)
                .map_err(|error| hold(format!("the purchase answer is not a purchase: {error}")))?;
            sent.purchase
                .answered_by(&reading.purchase, &session.principal_uri)
                .map_err(hold)?;
            // runx took the purchase, and its answer isn't recorded yet.
            #[cfg(feature = "crash-points")]
            crate::crash::at_act("before_acknowledgement");
            store
                .append(vec![append(
                    store,
                    key,
                    &PurchaseEvent::Answered {
                        idempotency_key: sent.idempotency_key.clone(),
                    },
                )?])
                .map_err(state)?;
            // Its answer is recorded, and it isn't read back yet.
            #[cfg(feature = "crash-points")]
            crate::crash::at_act("after_acknowledgement");
            settle_or_follow(call, session, custody, reading, sent)
        }
        408 | 425 | 429 | 500..=599 => Err(hold(format!(
            "runx answered the purchase with HTTP {}",
            response.status
        ))),
        status => {
            if sent.recovering {
                return Err(hold(format!(
                    "the purchase may already have paid; HTTP {status} on recovery cannot prove otherwise"
                )));
            }
            // An HTTP failure can follow settlement. Release only after an
            // independent read proves this account's exact purchase unpaid.
            let observed = read(call, session, &sent.purchase.purchase_id).map_err(|_| {
                hold("the purchase refusal has no independent unpaid readback".to_owned())
            })?;
            sent.purchase
                .answered_by(&observed.purchase, &session.principal_uri)
                .map_err(hold)?;
            if observed.purchase.payment_state != PurchasePaymentState::Unpaid
                || observed.purchase.execution_state != PurchaseExecutionState::Unstarted
            {
                return Err(hold(
                    "the purchase refusal does not prove that this purchase moved no money"
                        .to_owned(),
                ));
            }
            let (code, reason) = api_refusal(status, &response.body);
            let release = sent
                .spend
                .as_ref()
                .map(|(run_id, spend_key)| spend::release(custody.store(), run_id, spend_key))
                .transpose()
                .map_err(state)?
                .flatten();
            custody
                .rejected(code.clone(), &[], true, release)
                .map_err(state)?;
            Ok(Bought::Refused { code, reason })
        }
    }
}

/// Read the purchase until the seller's run reaches an outcome, or the wait
/// ends and the call holds.
fn follow(
    call: &PurchaseCall<'_>,
    session: &HostedSession,
    custody: &EffectCustody,
    sent: &Sent,
) -> Result<Bought, RuntimeError> {
    let reading = read_sent(call, session, custody, sent)?;
    settle_or_follow(call, session, custody, reading, sent)
}

fn settle_or_follow(
    call: &PurchaseCall<'_>,
    session: &HostedSession,
    custody: &EffectCustody,
    mut reading: PurchaseRead,
    sent: &Sent,
) -> Result<Bought, RuntimeError> {
    let started = Instant::now();
    let wait = wait(call.env)?;
    loop {
        match reading.purchase.outcome_gate {
            PurchaseOutcomeGate::FulfilmentWon if reading.receipt.is_some() => {
                let purchase_id = reading.purchase.purchase_id.as_str().to_owned();
                custody
                    .read_back(Readback {
                        provider: "runx".to_owned(),
                        operation: "purchase".to_owned(),
                        target: call.paid.target(),
                        result: serde_json::to_value(&reading)
                            .and_then(serde_json::from_value)
                            .map_err(|error| RuntimeError::json("recording the purchase", error))?,
                        readback_uri: format!("runx:purchase:{purchase_id}"),
                        operation_id: Some(purchase_id),
                        idempotency_key: Some(sent.idempotency_key.clone()),
                    })
                    .map_err(state)?;
                return Ok(Bought::Fulfilled {
                    purchase: Box::new(reading),
                    settlement: PurchaseSettlement {
                        custody: custody.clone(),
                        spend: sent.spend.clone(),
                    },
                });
            }
            PurchaseOutcomeGate::RefundWon => {
                let release = sent
                    .spend
                    .as_ref()
                    .map(|(run_id, spend_key)| spend::release(custody.store(), run_id, spend_key))
                    .transpose()
                    .map_err(state)?
                    .flatten();
                custody
                    .rejected("refunded".to_owned(), &[], true, release)
                    .map_err(state)?;
                // The refund won, and the money is back once the purchase
                // says so: Cloud sends a refund after the outcome it won.
                let refund = if reading.purchase.payment_state == PurchasePaymentState::Refunded {
                    "the payment was refunded"
                } else {
                    "the payment will be refunded"
                };
                let reason = reading.failure.as_ref().map_or_else(
                    || format!("the seller's run did not fulfil the purchase; {refund}"),
                    |failure| {
                        format!(
                            "{}: {}; {}",
                            failure.code.as_str(),
                            failure.message.as_str().trim_end_matches('.'),
                            refund
                        )
                    },
                );
                return Ok(Bought::Refused {
                    code: "purchase_refunded".to_owned(),
                    reason,
                });
            }
            _ if started.elapsed() >= wait => {
                return Err(RuntimeError::ProviderReadbackPending {
                    step_id: call.step_id.to_owned(),
                    resend: runx_contracts::RetryResend::Safe,
                    reason: format!(
                        "purchase {} is still running for its seller; resume the run to read it again",
                        reading.purchase.purchase_id
                    ),
                });
            }
            _ => {
                std::thread::sleep(POLL);
                reading = read_sent(call, session, custody, sent)?;
            }
        }
    }
}

/// Read the purchase an attempt sent, as runx answers it about that purchase
/// and no other.
fn read_sent(
    call: &PurchaseCall<'_>,
    session: &HostedSession,
    custody: &EffectCustody,
    sent: &Sent,
) -> Result<PurchaseRead, RuntimeError> {
    let reading = read(call, session, &sent.purchase.purchase_id)?;
    sent.purchase
        .answered_by(&reading.purchase, &session.principal_uri)
        .map_err(|reason| held(call, custody, sent, reason))?;
    Ok(reading)
}

/// Hold an attempt whose outcome is unknown: it may have paid, so only
/// runx's answer under its key settles it.
fn held(
    call: &PurchaseCall<'_>,
    custody: &EffectCustody,
    sent: &Sent,
    reason: String,
) -> RuntimeError {
    if let Err(error) = custody.unknown(reason.clone()) {
        return state(error);
    }
    RuntimeError::ProviderEffectUnknown {
        step_id: call.step_id.to_owned(),
        plan_digest: call.paid.target(),
        idempotency_key: sent.idempotency_key.clone(),
        reason,
    }
}

fn read(
    call: &PurchaseCall<'_>,
    session: &HostedSession,
    purchase_id: &str,
) -> Result<PurchaseRead, RuntimeError> {
    let pending = |reason: String| RuntimeError::ProviderReadbackPending {
        step_id: call.step_id.to_owned(),
        reason,
        resend: runx_contracts::RetryResend::Safe,
    };
    let response = session
        .exchange(
            HttpMethod::Get,
            &format!("/v1/purchases/{}", url_segment(purchase_id)),
            None,
            None,
            "application/json",
        )
        .map_err(|error| pending(format!("the purchase could not be read: {error}")))?;
    if !(200..=299).contains(&response.status) {
        return Err(pending(format!(
            "runx answered the purchase read with HTTP {}",
            response.status
        )));
    }
    serde_json::from_str(&response.body)
        .map_err(|error| pending(format!("the purchase read is not a purchase: {error}")))
}

/// The body a quote of `call` asks with.
fn quote_body(call: &PurchaseCall<'_>) -> String {
    let mut body = serde_json::json!({"method": call.paid.method, "inputs": call.inputs});
    if let (Some(version), Some(object)) = (&call.paid.version, body.as_object_mut()) {
        object.insert("version".to_owned(), serde_json::json!(version));
    }
    body.to_string()
}

/// The quote recorded under `quote_key` in the purchase stream `key`, as it
/// was asked: its request and the endpoint it was asked at.
fn quoted_before(
    store: &KernelStore,
    key: &str,
    quote_key: &str,
) -> Result<Option<(SentRequest, String)>, RuntimeError> {
    Ok(store
        .read_stream::<PurchaseEvent>(key)
        .map_err(state)?
        .into_iter()
        .find_map(|recorded| match recorded.event {
            PurchaseEvent::Quoting {
                idempotency_key,
                request,
                endpoint,
            } if idempotency_key == quote_key => Some((request, endpoint)),
            _ => None,
        }))
}

/// Why a quote wasn't taken.
enum Unquoted {
    /// runx refused it, or answered with what can't be one: nothing is bought.
    Refused(Bought),
    /// runx couldn't be reached, or answered for now only: asked again under
    /// the same key, it may quote.
    Unreached(String),
}

impl From<Bought> for Unquoted {
    fn from(refusal: Bought) -> Self {
        Self::Refused(refusal)
    }
}

/// Whether runx answered with a status that passes: asked again, it may
/// answer otherwise.
fn passing(status: u16) -> bool {
    matches!(status, 408 | 425 | 429 | 500..=599)
}

/// Cloud's quote for the call, asked with `request` under `key`: the unpaid
/// purchase it admitted, its requirement and its expiry.
fn quote(
    request: &SentRequest,
    session: &HostedSession,
    key: &str,
    at: &str,
) -> Result<Quote, Unquoted> {
    let response = session
        .exchange(
            HttpMethod::Post,
            &request.route,
            Some(request.body.clone()),
            Some(key),
            // The profile is the quote result's schema id, as Cloud
            // negotiates it: any other answer is a rail's challenge.
            &format!(
                "application/json; profile=\"{}\"",
                runx_contracts::schema::schema_id_url(QUOTE_PURCHASE_RESULT_SCHEMA)
            ),
        )
        .map_err(|error| Unquoted::Unreached(format!("runx could not quote: {error}")))?;
    if passing(response.status) {
        return Err(Unquoted::Unreached(format!(
            "runx answered the quote with HTTP {}",
            response.status
        )));
    }
    if response.status != 402 {
        let (code, reason) = match response.status {
            200..=299 => (
                "quote_invalid".to_owned(),
                "runx admitted an unpaid purchase".to_owned(),
            ),
            status => api_refusal(status, &response.body),
        };
        return Err(Unquoted::Refused(Bought::Refused { code, reason }));
    }
    let result: QuotePurchaseResult = serde_json::from_str(&response.body)
        .map_err(|error| refused("quote_invalid", format!("the quote is not runx's: {error}")))?;
    let QuotePurchaseResult::Admitted { value } = result else {
        return Err(Unquoted::Refused(refused(
            "quote_unavailable",
            "runx refused to quote this purchase",
        )));
    };
    let purchase = value.purchase;
    let payment_options = value.payment_options.into_vec();
    let moment = |value: &runx_contracts::schema::IsoDateTime| {
        runx_core::policy::parse_rfc3339_moment(value.as_str())
            .ok_or_else(|| refused("quote_invalid", "the quote has an invalid expiry"))
    };
    let mut identities = BTreeSet::new();
    let mut latest_expiry = None;
    for option in &payment_options {
        if !purchase
            .accepted_settlement_families
            .accepts(option.settlement_family.as_str())
            || option.payload_digest.as_str()
                != sha256_prefixed(
                    &runx_contracts::to_canonical_bytes(&option.payload).map_err(|_| {
                        refused(
                            "quote_invalid",
                            "the payment option has no canonical payload",
                        )
                    })?,
                )
            || !identities.insert((
                option.settlement_family.as_str(),
                option.payload_digest.as_str(),
            ))
        {
            return Err(Unquoted::Refused(refused(
                "quote_invalid",
                "the payment options are not uniquely bound to the quoted terms",
            )));
        }
        let expiry = moment(&option.quote_expires_at)?;
        latest_expiry = Some(latest_expiry.map_or(expiry, |latest| std::cmp::max(latest, expiry)));
    }
    if latest_expiry != Some(moment(&purchase.expires_at)?) {
        return Err(Unquoted::Refused(refused(
            "quote_invalid",
            "the purchase expiry does not match its payment options",
        )));
    }
    let now = moment(&at.into())?;
    if latest_expiry.is_none_or(|expiry| expiry <= now) {
        return Err(Unquoted::Refused(refused(
            "quote_expired",
            "the quoted payment options have expired",
        )));
    }
    let expires_at = purchase.expires_at.clone();
    let purchase_id = purchase.purchase_id.as_str();
    let response = session
        .exchange(
            HttpMethod::Get,
            &format!("/v1/purchases/{}", url_segment(purchase_id)),
            None,
            None,
            "application/json",
        )
        .map_err(|error| Unquoted::Unreached(format!("runx could not read the quote: {error}")))?;
    if passing(response.status) {
        return Err(Unquoted::Unreached(format!(
            "runx answered the quote's read with HTTP {}",
            response.status
        )));
    }
    if !(200..=299).contains(&response.status) {
        let (code, reason) = api_refusal(response.status, &response.body);
        return Err(Unquoted::Refused(Bought::Refused { code, reason }));
    }
    let reading: PurchaseRead = serde_json::from_str(&response.body).map_err(|error| {
        refused(
            "quote_invalid",
            format!("the quoted purchase is not runx's: {error}"),
        )
    })?;
    if reading.purchase != purchase {
        return Err(Unquoted::Refused(refused(
            "quote_changed",
            "the purchase changed after it was quoted",
        )));
    }
    let balance_micro = reading.balance_micro.filter(|_| {
        purchase
            .accepted_settlement_families
            .accepts(RUNX_BALANCE_SETTLEMENT_FAMILY)
    });
    Ok(Quote {
        purchase,
        payment_options,
        balance_micro,
        expires_at,
    })
}

/// The quote must price what the listing prices: a fixed or chosen price is
/// computed here too, so runx cannot charge another amount. A size price
/// reads the size runx's store committed, which only runx knows.
fn disagreement(call: &PurchaseCall<'_>, quote: &Quote) -> Option<Bought> {
    let expected = match call.paid.terms.price.amount_minor(call.inputs, None) {
        Ok(amount) => amount.get(),
        Err(runx_contracts::PriceError::ArtifactSizeUnknown) => return None,
        Err(error) => {
            return Some(refused(
                "price_invalid",
                format!("the offer prices no purchase with these inputs: {error}"),
            ));
        }
    };
    (quote.purchase.amount_minor.get() != expected
        || quote.purchase.currency.as_str() != call.paid.terms.currency.as_str())
    .then(|| {
        refused(
            "quote_disagrees",
            format!(
                "runx quoted {} {} where the listing prices {expected} {}",
                quote.purchase.amount_minor.get(),
                quote.purchase.currency.as_str(),
                call.paid.terms.currency.as_str()
            ),
        )
    })
}

/// The account's runx balance when the purchase takes it and it covers the
/// price, then every hosted payment grant the payer holds whose connector pays
/// on the quote's network.
fn methods(
    call: &PurchaseCall<'_>,
    store: &Arc<KernelStore>,
    quote: &Quote,
    amount_micro: u64,
    at: &str,
) -> Result<Vec<Method>, RuntimeError> {
    let total = PortableAmountMinor::new(quote.purchase.amount_minor.get())
        .ok_or_else(|| engine("the quoted amount is not a portable amount"))?;
    let records = super::instances::Instances::new(Arc::clone(store))
        .list()
        .map_err(state)?;
    // What pays is the person's, so its connectors are their workspace's,
    // never the seller's package's: a skill bought where it was fetched
    // reaches no grant of the buyer's.
    let paths = crate::paths::RunxPaths::resolve(call.env, call.cwd);
    let scope = super::connectors::ConnectorScope::in_project(paths.workspace(), &paths).ok();
    let now = runx_core::policy::parse_rfc3339_moment(at)
        .ok_or_else(|| engine("the call's time cannot be read"))?;
    let mut methods = Vec::new();
    if let Some(available_micro) = quote
        .balance_micro
        .filter(|available| *available >= amount_micro)
    {
        methods.push(Method {
            offered: PurchaseMethod::Balance {
                available_micro,
                total_minor: total,
            },
            paid: Paid::Balance,
        });
    }
    for record in records.into_iter().filter(|record| !record.revoked) {
        let instance = record.instance;
        let (Placement::Hosted, InstanceAuthority::HostedGrant { grant_id }) =
            (&instance.placement, &instance.authority)
        else {
            continue;
        };
        let Some(pays) = scope
            .as_ref()
            .and_then(|scope| scope.connector(instance.connector.as_str()).ok())
            .and_then(|connector| connector.manifest.payment.clone())
        else {
            continue;
        };
        for option in &quote.payment_options {
            if !runx_core::policy::parse_rfc3339_moment(option.quote_expires_at.as_str())
                .is_some_and(|expiry| expiry > now)
            {
                continue;
            }
            let terms = option.payment_method.as_ref();
            let compatible = pays
                .get(option.settlement_family.as_str())
                .is_some_and(|method| {
                    method.matches(
                        terms.map(|terms| terms.method.as_str()),
                        terms
                            .and_then(|terms| terms.network.as_ref())
                            .map(|network| network.as_str()),
                        Some(quote.purchase.currency.as_str()),
                    )
                });
            if !compatible {
                continue;
            }
            let option = PurchasePaymentOptionBinding {
                settlement_family: option.settlement_family.clone(),
                payload_digest: option.payload_digest.clone(),
            };
            let choice = payment_choice(instance.instance_id.as_str(), &option)?;
            methods.push(Method {
                offered: PurchaseMethod::Grant {
                    choice: choice.into(),
                    instance_id: instance.instance_id.as_str().into(),
                    connector: instance.connector.as_str().into(),
                    option: option.clone(),
                    total_minor: total,
                },
                paid: Paid::Grant {
                    grant_id: grant_id.as_str().to_owned(),
                    option,
                },
            });
        }
    }
    Ok(methods)
}

fn payment_choice(
    instance_id: &str,
    option: &PurchasePaymentOptionBinding,
) -> Result<String, RuntimeError> {
    let value = serde_json::to_value((instance_id, option))
        .and_then(serde_json::from_value::<runx_contracts::JsonValue>)
        .map_err(|error| RuntimeError::json("binding the payment choice", error))?;
    let bytes =
        runx_contracts::to_canonical_bytes(&value).map_err(|error| engine(&error.to_string()))?;
    Ok(sha256_prefixed(&bytes))
}

fn purchase_request(
    call: &PurchaseCall<'_>,
    quote: &Quote,
    methods: &[Method],
) -> Result<PurchaseRequest, RuntimeError> {
    let purchase = &quote.purchase;
    serde_json::from_value(serde_json::json!({
        "skill": call.paid.skill_id,
        "method": call.paid.method,
        "offer_version": purchase.offer_version,
        "package_digest": purchase.package_digest,
        "seller_ref": purchase.seller_ref,
        "amount_minor": purchase.amount_minor,
        "currency": purchase.currency,
        "input_digest": purchase.input_digest,
        "quote": PurchaseQuote {
            purchase_id: purchase.purchase_id.clone(),
            expires_at: quote.expires_at.clone(),
            payment_options: quote.payment_options.iter().map(|option| PurchasePaymentOption {
                option: PurchasePaymentOptionBinding {
                    settlement_family: option.settlement_family.clone(),
                    payload_digest: option.payload_digest.clone(),
                },
                expires_at: option.quote_expires_at.clone(),
                quote_ref: option.quote_ref.clone(),
                payment_method: option.payment_method.clone(),
            }).collect(),
        },
        "methods": methods
            .iter()
            .map(|method| &method.offered)
            .collect::<Vec<_>>(),
    }))
    .map_err(|error| RuntimeError::json("writing the purchase request", error))
}

/// What the purchase moves, counted against a money limit: a USD amount in
/// cents is micro-USD times ten thousand.
fn usd_micro(purchase: &Purchase) -> Result<u64, Bought> {
    if purchase.currency.as_str() != "USD" {
        return Err(refused(
            "currency_uncounted",
            format!(
                "a purchase in {} cannot be counted against a money limit; only USD can",
                purchase.currency.as_str()
            ),
        ));
    }
    purchase
        .amount_minor
        .get()
        .checked_mul(10_000)
        .ok_or_else(|| refused("price_invalid", "the purchase is too large to count"))
}

fn api_refusal(status: u16, body: &str) -> (String, String) {
    let parsed = serde_json::from_str::<serde_json::Value>(body).ok();
    let code = parsed
        .as_ref()
        .and_then(|value| value.get("code").and_then(serde_json::Value::as_str))
        .map_or_else(|| format!("http_{status}"), str::to_owned);
    let reason = parsed
        .as_ref()
        .and_then(|value| {
            ["reason", "error", "detail"]
                .iter()
                .find_map(|field| value.get(*field).and_then(serde_json::Value::as_str))
        })
        .map_or_else(
            || format!("runx refused the purchase with HTTP {status}"),
            str::to_owned,
        );
    (code, reason)
}

fn append(store: &KernelStore, key: &str, event: &PurchaseEvent) -> Result<Append, RuntimeError> {
    let version = store.version::<PurchaseEvent>(key).map_err(state)?;
    Append::kernel(
        key.to_owned(),
        if version == 0 {
            Expected::Absent
        } else {
            Expected::Version(version)
        },
        event,
    )
    .map_err(state)
}

/// How long a call waits for the seller's run before it holds as pending
/// (`purchase.wait_seconds`); a resume reads the purchase again.
fn wait(env: &BTreeMap<String, String>) -> Result<Duration, RuntimeError> {
    crate::settings::Wait::Purchase
        .duration(env)
        .map_err(|error| {
            RuntimeError::effect_state("reading purchase.wait_seconds", error.to_string())
        })
}

/// A purchase id as one path segment: only unreserved characters pass.
fn url_segment(value: &str) -> String {
    value
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

fn refused(code: impl Into<String>, reason: impl Into<String>) -> Bought {
    Bought::Refused {
        code: code.into(),
        reason: reason.into(),
    }
}

fn unknown(step_id: &str, pending: &Pending, reason: String) -> RuntimeError {
    RuntimeError::ProviderEffectUnknown {
        step_id: step_id.to_owned(),
        plan_digest: pending.intent_digest.clone(),
        idempotency_key: pending.idempotency_key.clone(),
        reason,
    }
}

fn state(error: impl ToString) -> RuntimeError {
    RuntimeError::effect_state("recording the purchase", error.to_string())
}

fn engine(message: &str) -> RuntimeError {
    RuntimeError::effect_state("writing the purchase", message.to_owned())
}

#[cfg(test)]
mod tests;
