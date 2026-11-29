//! Host protocol contracts: execution events, resolution requests, host-run lifecycle.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::purchase::{
    CurrencyCode, OfferVersionBinding, PortableAmountMinor, PrincipalReference,
    PurchasePaymentMethod, PurchasePaymentOptionBinding,
};
use crate::schema::{IsoDateTime, NonEmptyString, RunxSchema};
use crate::{AgentContextEnvelope, Digest, JsonObject, JsonValue};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ExecutionEvent {
    SkillLoaded {
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<JsonValue>,
    },
    InputsResolved {
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<JsonValue>,
    },
    AuthResolved {
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<JsonValue>,
    },
    ResolutionRequested {
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<JsonValue>,
    },
    ResolutionResolved {
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<JsonValue>,
    },
    Admitted {
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<JsonValue>,
    },
    Executing {
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<JsonValue>,
    },
    StepStarted {
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<JsonValue>,
    },
    StepWaitingResolution {
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<JsonValue>,
    },
    StepCompleted {
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<JsonValue>,
    },
    Warning {
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<JsonValue>,
    },
    Completed {
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<JsonValue>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[runx_schema(id = "runx.resolution_request.v1")]
pub enum ResolutionRequest {
    Setup {
        id: NonEmptyString,
        requirements: Vec<crate::SetupRequirement>,
    },
    Input {
        id: NonEmptyString,
        questions: Vec<Question>,
        /// Why they're asked, in the asker's words, when it said: shown
        /// above the questions.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    Approval {
        id: NonEmptyString,
        gate: Box<ApprovalGate>,
    },
    Turn {
        id: NonEmptyString,
        invocation: Box<TurnInvocation>,
    },
    /// A step or call waits to run again. A bounded retry
    /// (`retry_after_seconds` above zero) is runx's own: the driver that
    /// reaches it after the delay runs it. A claimed call that never settled
    /// (`retry_after_seconds` zero) runs again only on a person's
    /// acknowledgement, `{"retry": true}`, and only when it can be resent.
    Retry {
        id: NonEmptyString,
        reason: NonEmptyString,
        retry_after_seconds: u64,
        /// Whether a claimed call can be sent again with the same input: its
        /// provider deduplicates it, or it only reads. One that cannot is
        /// never resent; its run can only be closed with the call
        /// unconfirmed.
        #[serde(default, skip_serializing_if = "crate::schema::is_default")]
        resend: RetryResend,
    },
    /// A call reached a paid method and waits on the person's exact decision:
    /// they answer `approved` and the method they pay with (`choice`).
    Purchase {
        id: NonEmptyString,
        purchase: Box<PurchaseRequest>,
    },
    /// A script's call waits until `until`, in milliseconds since the epoch.
    /// Like a bounded retry it's runx's own and takes no answer: whoever
    /// resumes the run at or after `until` settles it, and a resume before
    /// then settles nothing and reports it again.
    Wait { id: NonEmptyString, until: i64 },
}

/// What a person decides when a call reaches a paid method: one
/// quote's exact offer version, seller and price, and each payment method
/// that can pay it. The request's digest binds all of it, so an answer pays
/// only this quote, before it expires.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.purchase_request.v1")]
pub struct PurchaseRequest {
    pub skill: NonEmptyString,
    pub method: NonEmptyString,
    pub offer_version: OfferVersionBinding,
    /// The execution package digest the purchase runs (`runx.skill-package.v1`
    /// over the files a run loads), not the registry's digest of the published
    /// package files that a listing binds.
    pub package_digest: Digest,
    pub seller_ref: PrincipalReference,
    pub amount_minor: PortableAmountMinor,
    pub currency: CurrencyCode,
    pub input_digest: Digest,
    pub quote: PurchaseQuote,
    /// Never empty: a call no method can pay fails instead of asking.
    pub methods: Vec<PurchaseMethod>,
}

/// The quote decided on, including its protocol-owned display terms and the
/// exact challenge binding. An absent network is not an EVM network default.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct PurchaseQuote {
    pub purchase_id: NonEmptyString,
    pub expires_at: IsoDateTime,
    pub payment_options: Vec<PurchasePaymentOption>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct PurchasePaymentOption {
    pub option: PurchasePaymentOptionBinding,
    pub expires_at: IsoDateTime,
    pub quote_ref: crate::Reference,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payment_method: Option<PurchasePaymentMethod>,
}

/// What an answer's `choice` names to pay from the account's runx balance. No
/// connector instance id can take this value.
pub const PURCHASE_BALANCE_CHOICE: &str = "runx:balance";

/// One way the buyer can pay. An answer's `choice` names it: the balance by
/// `runx:balance`, a payment grant by the choice binding its instance and
/// quoted option.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PurchaseMethod {
    /// The account's runx balance, which covers the price: the price moves
    /// inside runx's ledger, with no settlement per call.
    Balance {
        available_micro: u64,
        total_minor: PortableAmountMinor,
    },
    /// A hosted payment grant whose connector pays on the quote's network
    /// and asset.
    Grant {
        choice: NonEmptyString,
        instance_id: NonEmptyString,
        connector: NonEmptyString,
        total_minor: PortableAmountMinor,
        option: PurchasePaymentOptionBinding,
    },
}

impl PurchaseMethod {
    /// What an answer's `choice` names to pay with this method.
    #[must_use]
    pub fn choice(&self) -> &str {
        match self {
            Self::Balance { .. } => PURCHASE_BALANCE_CHOICE,
            Self::Grant { choice, .. } => choice.as_str(),
        }
    }
}

/// Whether sending a claimed call again could repeat its effect.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum RetryResend {
    #[default]
    Safe,
    Unsafe,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.question.v1")]
pub struct Question {
    pub id: NonEmptyString,
    pub prompt: NonEmptyString,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub required: bool,
    /// `choice` when it offers options, `text` otherwise.
    #[serde(rename = "type")]
    pub question_type: NonEmptyString,
    /// What the person may choose, the recommended first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<QuestionOption>,
    /// Whether the person may answer in their own words.
    #[serde(default, skip_serializing_if = "crate::schema::is_default")]
    pub free_text: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct QuestionOption {
    pub label: NonEmptyString,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Check a person's answer to `questions`: `{<question id>: {option?:
/// <label>, text?: <string>}}`, each naming one of its question's options or,
/// where the question allows it, text of their own, and every required
/// question answered.
pub fn check_answer(questions: &[Question], answer: &JsonValue) -> Result<(), String> {
    let answers = answer
        .as_object()
        .ok_or("an answer to questions is an object by question id")?;
    for (id, given) in answers {
        let question = questions
            .iter()
            .find(|question| question.id.as_str() == id)
            .ok_or_else(|| format!("{id} is not one of the questions"))?;
        let given = given
            .as_object()
            .ok_or_else(|| format!("the answer to {id} is {{option?, text?}}"))?;
        if let Some(field) = given.keys().find(|key| *key != "option" && *key != "text") {
            return Err(format!(
                "the answer to {id} takes option and text, not {field}"
            ));
        }
        let option = given.get("option").map(|option| {
            option
                .as_str()
                .ok_or_else(|| format!("the option answering {id} is a label"))
        });
        let text = given.get("text").map(|text| {
            text.as_str()
                .ok_or_else(|| format!("the text answering {id} is a string"))
        });
        match (option.transpose()?, text.transpose()?) {
            (None, None) => return Err(format!("the answer to {id} names an option or text")),
            (Some(label), _)
                if !question
                    .options
                    .iter()
                    .any(|option| option.label.as_str() == label) =>
            {
                return Err(format!("{label} is not an option of {id}"));
            }
            (_, Some(_)) if !question.free_text => {
                return Err(format!("{id} takes one of its options, not text"));
            }
            _ => {}
        }
    }
    if let Some(missing) = questions
        .iter()
        .find(|question| question.required && !answers.contains_key(question.id.as_str()))
    {
        return Err(format!("{} is required", missing.id));
    }
    Ok(())
}

/// The gate an approval request asks a person to pass, and why.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.approval_gate.v1")]
pub struct ApprovalGate {
    pub id: NonEmptyString,
    pub reason: NonEmptyString,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub gate_type: Option<String>,
    /// Shallow summary payload. `payload_digest` in it is the stable digest
    /// (`runx.stable-json.v1`) of what executes once the gate is approved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<JsonObject>,
    /// What executes once the gate is approved, when it is at most 64 KiB. A
    /// host recomputes `summary.payload_digest` over it before it offers
    /// Approve; the request's digest binds it with the rest of the gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<JsonValue>,
    /// What executes, when it is larger: a project artifact whose bytes are
    /// its canonical JSON.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_artifact: Option<crate::Artifact>,
    /// What executes as a person reads it, drawn from the payload itself,
    /// when what executes says how (control.md §4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presented: Option<crate::Presented>,
    /// The fields of `presented` the person may change before approving,
    /// answered as `revise` (control.md §5).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revisable: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.turn_invocation.v1")]
pub struct TurnInvocation {
    pub id: NonEmptyString,
    /// The task it performs: a `## Agent task: <name>` section of the
    /// package's `SKILL.md`, which carries its instructions.
    pub task: NonEmptyString,
    pub envelope: AgentContextEnvelope,
    /// What the agent may call while its turn is open.
    pub allowance: TurnAllowance,
    /// What the turn needs from its agent harness, as its step's `requires`.
    /// An agent harness that meets one says so in its answer's
    /// `requirements`; one that can't ends the turn failed with
    /// `unsupported_requirement`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<TurnRequirement>,
    /// The kinds of context the turn asks its host to supply, as its step's
    /// `context.kinds` (N22): a child run's turn gets only what this and its
    /// act declare (D31).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_kinds: Vec<NonEmptyString>,
}

/// The fields of an agent's answer that are runx's own, beside the outputs
/// its step declares: how the turn ended (`ending`, else completed) and why,
/// the model that answered, what its calls to that model used, the host that
/// gave the answer, and the requirements its agent harness met or the one it
/// couldn't. A step can't declare an output of the same name.
pub const RESERVED_ANSWER_FIELDS: [&str; 7] = [
    "ending",
    "ending_reason",
    "model",
    "usage",
    "host",
    "requirements",
    "unsupported_requirement",
];

/// What a turn used, as the driver that asked its model counted it: every
/// call to the model, a reply it asked for again included, and, where its
/// driver counts them, its rounds and each call the model made, with how
/// its driver took it. A turn records the same whether it answers or fails.
/// The token counts are the sums the provider reported, both or neither: a
/// call that reported none leaves both out, because a sum missing a call
/// would read as the whole. runx's own driver counts the pass that answered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(try_from = "UncheckedTurnUsage", deny_unknown_fields)]
pub struct TurnUsage {
    pub model_calls: std::num::NonZeroU64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    /// The rounds its driver took: each reply of the model's it acted on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rounds: Option<std::num::NonZeroU64>,
    /// Each call the model made, in order, as its driver took it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calls: Vec<TurnUsageCall>,
}

/// One call a turn's model made, as its driver took it: the tool it named,
/// how it ended, and, for an answer its driver refused, the rule it broke.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TurnUsageCall {
    pub tool: NonEmptyString,
    pub status: NonEmptyString,
    /// What its driver made of it, where it says: an answer whose output
    /// broke its contract, for one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<NonEmptyString>,
    /// The rule an answer its driver refused broke, in its schema's frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<NonEmptyString>,
}

/// One call runx's own driver made to a model while it drove a turn, as it
/// ended (`plans/0.12/contracts/control.md` §2): a reply, a reply cut at its
/// output cap, or a call that failed. A host that works a turn itself states
/// the turn's usage instead. Its exact request is kept on this machine
/// alone, so what the model read can be checked byte for byte.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelCall {
    /// The round of the turn it belongs to, from 1. A reply asked for again
    /// is another call in the same round.
    pub round: u32,
    /// The rounds its turn may have, as its driver limited the turn when it
    /// made the call: a pass that replays the turn limits it the same,
    /// whatever the operator's setting is now. Absent when nothing limited
    /// them, and for a call recorded before runx kept them, which replays
    /// safely unlimited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rounds: Option<u32>,
    /// The model the operator configured.
    pub model: NonEmptyString,
    /// The model the provider says answered, when it says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub served_by: Option<NonEmptyString>,
    pub started_at: NonEmptyString,
    pub ended_at: NonEmptyString,
    pub outcome: ModelCallOutcome,
    /// What the model wrote beside its calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The reasoning the provider returned with the reply, when it returns
    /// any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    /// The tools the reply called, in order, by the names they were offered
    /// under; a name that wasn't offered is `unrecognized`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<NonEmptyString>,
    /// The arguments the reply sent as text where its tool takes a list or
    /// an object and never text, which runx read as the JSON that text
    /// holds, each as `<tool>.<argument>`: a provider's tool-call format can
    /// carry an argument as its text. What it read is checked as any
    /// argument is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_from_text: Vec<NonEmptyString>,
    /// The tokens the provider reported, both or neither.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<ModelCallUsage>,
    /// What it cost, in micro-USD, at the operator's prices for its model,
    /// from the tokens its provider counted, and nothing for a call that got
    /// no reply. Absent for an unpriced model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_micro_usd: Option<u64>,
    /// Whether that's the most it could have cost, because its provider
    /// counted no tokens, as a run's money limit takes it.
    #[serde(default, skip_serializing_if = "crate::schema::is_default")]
    pub cost_is_most: bool,
    /// What it sent, in bytes, by part. Absent on a call recorded before
    /// runx kept it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent: Option<ModelCallSent>,
    /// The exact request it sent, an artifact labelled `local_only`. The
    /// operator's history reads it; a skill's `run.read` leaves it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<Box<crate::Artifact>>,
    /// The reply it returned, as runx read it, an artifact labelled
    /// `local_only`. A later pass of its turn takes it in place of asking the
    /// model again, so the turn goes on from what its model said, and never
    /// from a second answer to a round it already answered. A skill's
    /// `run.read` leaves it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<Box<crate::Artifact>>,
}

/// What a call to the model sent, in bytes, by part, as runx assembled it:
/// where a round's input went. The parts sum to the whole request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelCallSent {
    /// runx's own standing words: its context policy, and how a turn works
    /// and ends.
    pub policy: u64,
    /// The task's own instructions, from its skill's manual.
    pub instructions: u64,
    /// The manuals of the skills the turn loaded.
    pub manuals: u64,
    /// The run context the turn was given.
    pub context: u64,
    /// The start of each call the turn made before this pass.
    pub calls: u64,
    /// The tools offered: their names, descriptions and schemas.
    pub tools: u64,
    /// This pass's rounds so far: the model's calls and their results.
    pub transcript: u64,
}

impl ModelCallSent {
    /// The whole request, in bytes.
    #[must_use]
    pub const fn total(&self) -> u64 {
        self.policy
            .saturating_add(self.instructions)
            .saturating_add(self.manuals)
            .saturating_add(self.context)
            .saturating_add(self.calls)
            .saturating_add(self.tools)
            .saturating_add(self.transcript)
    }
}

/// How a model call ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "as", rename_all = "snake_case", deny_unknown_fields)]
pub enum ModelCallOutcome {
    /// The model replied.
    Replied,
    /// The reply was cut at its output cap, and asked for again with more
    /// room when the cap allows.
    Cut { output_cap: u32 },
    /// The provider couldn't be reached or asked to wait, and the call may
    /// be asked again.
    Unavailable { detail: String },
    /// The provider refused the call or answered with nothing usable.
    Failed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
}

/// The tokens one model call used, as its provider counted them: every
/// input token it read, from a cache included, and every token it wrote.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelCallUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// How many of its input tokens were read from the provider's cache,
    /// which a model may price apart.
    #[serde(default, skip_serializing_if = "crate::schema::is_default")]
    pub cached_input_tokens: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UncheckedTurnUsage {
    model_calls: std::num::NonZeroU64,
    #[serde(default)]
    input_tokens: Option<u64>,
    #[serde(default)]
    output_tokens: Option<u64>,
    #[serde(default)]
    rounds: Option<std::num::NonZeroU64>,
    #[serde(default)]
    calls: Vec<TurnUsageCall>,
}

impl TryFrom<UncheckedTurnUsage> for TurnUsage {
    type Error = &'static str;

    fn try_from(unchecked: UncheckedTurnUsage) -> Result<Self, Self::Error> {
        if unchecked.input_tokens.is_some() != unchecked.output_tokens.is_some() {
            return Err("a turn's usage states both its input and output tokens, or neither");
        }
        Ok(Self {
            model_calls: unchecked.model_calls,
            input_tokens: unchecked.input_tokens,
            output_tokens: unchecked.output_tokens,
            rounds: unchecked.rounds,
            calls: unchecked.calls,
        })
    }
}

/// What a turn can need from the agent harness that works it.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, RunxSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum TurnRequirement {
    /// The agent harness keeps its own coding tools beside the turn's calls, a
    /// trusted mode a host or person grants per Work, never for outward work
    /// (D23).
    NativeTools,
    /// The turn starts from its act alone: no inherited conversation or
    /// ambient memory.
    FreshContext,
    /// The turn is worked by a reviewer other than the one that produced
    /// what it judges.
    SeparateReviewer,
}

impl TurnRequirement {
    /// Every requirement, in the order a step lists them.
    pub const ALL: [Self; 3] = [
        Self::NativeTools,
        Self::FreshContext,
        Self::SeparateReviewer,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NativeTools => "native_tools",
            Self::FreshContext => "fresh_context",
            Self::SeparateReviewer => "separate_reviewer",
        }
    }

    /// The requirement a name says, as a step writes it.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|requirement| requirement.as_str() == name)
    }
}

/// The calls an open turn admits: the skill's declared limits.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TurnAllowance {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub operations: Vec<AllowedOperation>,
    /// Tool names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<NonEmptyString>,
    /// Child skills by ref, and the load rules a load is admitted under.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<SkillAllowance>,
    /// Whether the turn may ask the human.
    #[serde(default, skip_serializing_if = "crate::schema::is_default")]
    pub asks: bool,
    /// `Some(false)` when the step withholds `script`, the JavaScript a turn
    /// that may call anything is otherwise offered to compose its calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<bool>,
}

impl TurnAllowance {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.operations.is_empty()
            && self.tools.is_empty()
            && self.skills.is_empty()
            && !self.asks
            && self.script.is_none()
    }

    /// The child skills the allowance names.
    pub fn named_skills(&self) -> impl Iterator<Item = &NonEmptyString> {
        self.skills.iter().filter_map(|entry| match entry {
            SkillAllowance::Skill(reference) => Some(reference),
            SkillAllowance::Rule(_) => None,
        })
    }

    /// The load rules a load is admitted under.
    pub fn rules(&self) -> impl Iterator<Item = &LoadRule> {
        self.skills.iter().filter_map(|entry| match entry {
            SkillAllowance::Rule(rule) => Some(rule),
            SkillAllowance::Skill(_) => None,
        })
    }
}

/// One entry of an allowance's `skills`: a child skill by name, or a load
/// rule, which admits the skills and connectors a `load` call finds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(untagged)]
pub enum SkillAllowance {
    Skill(NonEmptyString),
    Rule(LoadRule),
}

/// What a load admits: exactly one of `registry`, the registry's packages at
/// a trust tier or above, and `project: true`, the packages the project
/// authored that reach only the connectors the turn already reaches; one that
/// reaches another waits on the person's trust. A registry package the
/// project installed keeps its registry identity, so only `registry` admits
/// it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct LoadRule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<RegistryTrust>,
    #[serde(default, skip_serializing_if = "crate::schema::is_default")]
    pub project: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct RegistryTrust {
    /// The lowest tier a load admits on its own; a package below it waits
    /// on the person's trust.
    pub trust: crate::TrustTier,
}

impl LoadRule {
    /// One kind of rule.
    pub fn check(&self) -> Result<(), String> {
        if self.registry.is_some() == self.project {
            return Err("a load rule is exactly one of `registry` and `project: true`".to_owned());
        }
        Ok(())
    }
}

/// One connector operation a turn may call, named by the requirement that
/// binds its instance.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct AllowedOperation {
    pub requirement: NonEmptyString,
    pub operation: NonEmptyString,
}

/// What a call names, a turn's or a script's, as its step's ledger admits
/// and records it. A turn is offered a tool, an operation or a skill its
/// allowance lists, `ask` and `load` where its step allows them, and
/// `script` where it offers a tool, an operation or a skill; a script is
/// offered a tool, an operation or a skill its step's `calls` lists, `wait`
/// and `read`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CallTarget {
    Tool {
        tool: NonEmptyString,
    },
    Operation {
        requirement: NonEmptyString,
        operation: NonEmptyString,
    },
    /// A child skill: one the allowance names, run by its default method, or
    /// one method of a skill a load bound, run as the load bound it.
    Skill {
        skill: NonEmptyString,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        method: Option<NonEmptyString>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bound: Option<BoundClosure>,
    },
    /// The call's input is `{reason}`; the human approves or declines it.
    Ask,
    /// The call's input is `{skill, method?}` or `{connector}`: a package a
    /// load rule admits, whose methods or operations the turn offers from
    /// then on.
    Load,
    /// The call's input is `{source, inputs?}`: one ECMAScript module the
    /// turn wrote. runx writes it as a package whose one method runs it, with
    /// the turn's calls as its `calls`, and calls that method as the turn's
    /// own child run; its result is what the script returns.
    Script,
    /// A script waits until `until`, in milliseconds since the epoch, the
    /// time `ctx.now()` reads. It's runx's own, and no turn is offered it.
    Wait {
        until: i64,
    },
    /// A script reads a value a call of its step returned by reference, by
    /// its artifact's digest. It's runx's own, and no turn is offered it.
    Read {
        digest: NonEmptyString,
    },
}

impl CallTarget {
    /// The target as its agent reads it: what it calls, never the closure
    /// runx bound it to.
    pub fn viewed(&self) -> Self {
        match self {
            Self::Skill { skill, method, .. } => Self::Skill {
                skill: skill.clone(),
                method: method.clone(),
                bound: None,
            },
            target => target.clone(),
        }
    }
}

/// The exact package and closure a load bound for one method.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct BoundClosure {
    pub package_digest: NonEmptyString,
    pub closure_digest: NonEmptyString,
}

/// A completed load's output: what it bound, a skill's manual and methods,
/// and the calls it adds to the turn. A skill's load binds the method it
/// names, or the skill's only method; one that binds none is a reading of the
/// skill, which binds no closure and so asks no trust.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.turn_load.v1")]
pub struct TurnLoad {
    pub package: LoadedPackage,
    /// A loaded skill's manual; none for a connector.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual: Option<SkillManual>,
    /// Every method of a loaded skill, as a model chooses one, and whether
    /// this load bound it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<LoadedMethod>,
    /// One per bound method, or per operation of a loaded connector, as the
    /// turn offers it from then on.
    pub tools: Vec<TurnTool>,
    /// Each connector what it bound reaches, at the exact manifest and
    /// implementation it binds: a later load that binds another revision of a
    /// name is refused, and the project's own reaching a connector the turn
    /// does not already reach at that implementation waits on trust.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connectors: Vec<crate::connector::ConnectorBinding>,
    /// Each skill package of the person's own it bound, `project:<name>`, at
    /// its directory: a later load in the run that binds another directory
    /// as the same `project:<name>` is refused, since the two would be one
    /// package.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<ProjectBinding>,
}

/// A completed load as its agent reads it: the package by name, its manual's
/// text, its methods and the calls it adds. The digests, bindings and
/// directories runx binds it by stay in runx's record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnLoadView {
    pub package: LoadedPackageView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<LoadedMethod>,
    pub tools: Vec<TurnTool>,
}

/// The package a load bound, as its agent reads it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum LoadedPackageView {
    Skill {
        skill: NonEmptyString,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trust_tier: Option<crate::TrustTier>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        publisher: Option<NonEmptyString>,
    },
    Connector {
        connector: NonEmptyString,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trust_tier: Option<crate::TrustTier>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        publisher: Option<NonEmptyString>,
    },
}

impl From<&TurnLoad> for TurnLoadView {
    fn from(load: &TurnLoad) -> Self {
        Self {
            package: match &load.package {
                LoadedPackage::Skill {
                    skill,
                    trust_tier,
                    publisher,
                    ..
                } => LoadedPackageView::Skill {
                    skill: skill.clone(),
                    trust_tier: *trust_tier,
                    publisher: publisher.clone(),
                },
                LoadedPackage::Connector {
                    connector,
                    trust_tier,
                    publisher,
                    ..
                } => LoadedPackageView::Connector {
                    connector: connector.clone(),
                    trust_tier: *trust_tier,
                    publisher: publisher.clone(),
                },
            },
            manual: load.manual.as_ref().map(|manual| manual.content.clone()),
            methods: load.methods.clone(),
            tools: load.tools.iter().map(TurnTool::viewed).collect(),
        }
    }
}

/// A skill package of the person's own, as a run binds it (D30): it is
/// `project:<name>`, and one directory is that package in the run.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectBinding {
    /// Its manifest's name.
    pub name: NonEmptyString,
    /// Its directory: relative to the workspace when within it, else
    /// absolute.
    pub directory: NonEmptyString,
}

/// A skill's manual: its `SKILL.md` exactly as its package holds it, the
/// skill's operating guidance. A host gives it to its model as guidance,
/// below the host's own instructions and runx's governance, which it never
/// widens, and never as a tool result's data.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillManual {
    /// `sha256:` over `content`'s bytes.
    pub digest: NonEmptyString,
    pub content: String,
}

/// One method of a loaded skill, as a model chooses it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct LoadedMethod {
    pub name: NonEmptyString,
    /// What it does and when to use it, as its package states it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<NonEmptyString>,
    pub inputs: Vec<LoadedMethodInput>,
    /// Whether this load bound it, so the turn offers it as a tool.
    pub bound: bool,
}

/// One input of a loaded skill's method.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct LoadedMethodInput {
    pub name: NonEmptyString,
    #[serde(rename = "type")]
    pub input_type: NonEmptyString,
    pub required: bool,
}

/// The package a load bound. A project's own package has no tier and no
/// publisher.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum LoadedPackage {
    Skill {
        /// The ref each of its tools names: the canonical
        /// `<publisher>/<name>@<version>` of a registry skill, or the project's
        /// path.
        skill: NonEmptyString,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trust_tier: Option<crate::TrustTier>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        publisher: Option<NonEmptyString>,
        package_digest: NonEmptyString,
    },
    Connector {
        connector: NonEmptyString,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trust_tier: Option<crate::TrustTier>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        publisher: Option<NonEmptyString>,
        /// The manifest each of its operations runs; one that changed since
        /// the load is refused.
        manifest_digest: NonEmptyString,
    },
}

/// One call an agent made in its turn, and how it ended.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.turn_call.v1")]
pub struct TurnCallResult {
    /// The call's place in the turn, from 0.
    pub index: u32,
    pub target: CallTarget,
    /// `sha256:` over the canonical JSON of the call's input
    /// (`runx.stable-json.v1`), so a host that recorded a call before making
    /// it can prove which call sits at this index.
    pub input_digest: NonEmptyString,
    /// The id its host pinned on the call, unique within its turn: a call
    /// made again with it returns this call rather than running twice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_id: Option<NonEmptyString>,
    pub outcome: TurnCallOutcome,
}

/// What a call the person asked to change tells the model that made it: the
/// one sentence it acts on, beside their words.
pub const CHANGES_ASKED: &str =
    "Nothing ran: the person asked for these changes first. Make this call again with them.";

/// What a call the person declined tells the model that made it, beside
/// their words when they gave any: their no is its answer.
pub const DECLINED: &str = "The person said no to this call. Don't make it again or ask them about it again: tell them what didn't happen.";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum TurnCallOutcome {
    /// The call ran and succeeded.
    Completed {
        output: JsonObject,
        receipt_id: NonEmptyString,
        /// Each packet output as a project artifact of the run, by output
        /// name: a reference a later call passes in place of the packet.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        artifacts: BTreeMap<String, crate::Artifact>,
        /// What the person did on its way, oldest first, each said plainly:
        /// an approval, a decline or an answer they gave a request it, or
        /// the child run it started, waited on. A call they approved says
        /// so, so its caller doesn't ask them again.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        person: Vec<NonEmptyString>,
    },
    /// The call ran and failed, with its receipt; or it failed before it
    /// could run.
    Failed {
        reason: NonEmptyString,
        #[serde(skip_serializing_if = "Option::is_none")]
        receipt_id: Option<NonEmptyString>,
    },
    /// Admission refused the call; nothing ran. A refusal is runx's policy
    /// saying no.
    Refused { reason: NonEmptyString },
    /// A person declined its approval, or a gate of the child run it
    /// started; what they declined didn't run. It's the person's no, not
    /// runx's policy, so the agent doesn't route around it. `said` is their
    /// own words, when they gave any; an older result kept its reason as
    /// `reason`.
    Declined {
        #[serde(default, alias = "reason", skip_serializing_if = "Option::is_none")]
        said: Option<NonEmptyString>,
    },
    /// The person asked for changes before it ran, in their words; nothing
    /// ran. Its maker makes it again, changed as they asked, and the call
    /// made again is admitted as any call is (control.md sections 5b and
    /// 5c).
    ChangesAsked { changes: NonEmptyString },
    /// The call has not settled. `waiting` is what it waits on, each request
    /// by its address: its own ask or approval, its retry while its effect
    /// is unconfirmed, or what the child run it started waits on, including
    /// that run's open turns. `turns` names those of its turns another driver
    /// works than its caller's: a view of the call shows them so, never
    /// their invocations. The call
    /// settles when those are answered. A safe read in flight waits on
    /// nothing, and reruns by itself if a crash leaves it unsettled (D33).
    Pending {
        waiting: Vec<ResolutionRequest>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        turns: Vec<WaitedTurn>,
    },
    /// Its host cancelled it before it started, or while it only read:
    /// nothing it did is in effect. An effect its host cancels in flight
    /// settles as it actually ends.
    Cancelled,
}

/// An open turn of a child run another driver works than its caller's: the
/// skill and method it is a turn of, never its invocation, which only its
/// own driver reads (surface.md section 4). runx takes it further itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct WaitedTurn {
    /// The turn's address.
    pub id: NonEmptyString,
    pub skill: NonEmptyString,
    pub method: NonEmptyString,
}

/// A call of a turn as its agent reads it (rule 1): what it called, how it
/// ended and what it returned, with its receipt, which a later call reads it
/// by as it does an artifact by its ref, and without what runx keeps for
/// itself: the input's digest, a skill's bound closure, or an artifact's
/// digest and place on disk. A host proving its record of a call reads its
/// [`TurnCallResult`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TurnCallView {
    /// The call's place in the turn, from 0: `turn_read` reads it whole as
    /// `call:<index>`.
    pub index: u32,
    pub target: CallTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<NonEmptyString>,
    pub outcome: TurnCallViewOutcome,
}

/// How a call ended, as its agent reads it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum TurnCallViewOutcome {
    /// The call ran and succeeded.
    Completed {
        output: JsonObject,
        /// The receipt that proves it, which a receipt tool reads.
        receipt_id: NonEmptyString,
        /// Each packet output as an artifact, by output name: a reference a
        /// later call passes in place of the packet.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        artifacts: BTreeMap<String, TurnArtifactView>,
        /// What the person did on its way, each said plainly.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        person: Vec<NonEmptyString>,
    },
    /// The call ran and failed, with its receipt when it ran; or it failed
    /// before it could run.
    Failed {
        reason: NonEmptyString,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        receipt_id: Option<NonEmptyString>,
    },
    /// Admission refused the call; nothing ran.
    Refused { reason: NonEmptyString },
    /// A person declined it: their words, when they gave any, and `reason`,
    /// which tells its model what their no means for it.
    Declined {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        said: Option<NonEmptyString>,
        reason: NonEmptyString,
    },
    /// The person asked for changes before it ran, in their words; nothing
    /// ran. `reason` tells its model what it does now, and comes before
    /// their words: read after them, Flash-Lite asked the person to confirm
    /// what they'd asked (control.md 5c).
    ChangesAsked {
        reason: NonEmptyString,
        changes: NonEmptyString,
    },
    /// The call has not settled; `waiting` is what it waits on, and `turns`
    /// the turns of a child another driver works, which only that driver
    /// reads in full.
    Pending {
        waiting: Vec<ResolutionRequest>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        turns: Vec<WaitedTurn>,
    },
    /// Its host cancelled it: nothing it did is in effect.
    Cancelled,
}

/// An artifact a call made, as its agent reads it: the reference a later
/// call passes, what it is and how large.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TurnArtifactView {
    #[serde(rename = "ref")]
    pub reference: NonEmptyString,
    pub media_type: NonEmptyString,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<NonEmptyString>,
}

impl From<&TurnCallResult> for TurnCallView {
    fn from(call: &TurnCallResult) -> Self {
        let outcome = match &call.outcome {
            TurnCallOutcome::Completed {
                output,
                receipt_id,
                artifacts,
                person,
            } => TurnCallViewOutcome::Completed {
                output: match call.target {
                    // A load's output is runx's binding; its agent reads the view.
                    CallTarget::Load => JsonValue::Object(output.clone())
                        .deserialize_into::<TurnLoad>()
                        .ok()
                        .and_then(|load| {
                            match JsonValue::from_serialize(&TurnLoadView::from(&load)) {
                                Ok(JsonValue::Object(view)) => Some(view),
                                _ => None,
                            }
                        })
                        .unwrap_or_else(|| output.clone()),
                    _ => output.clone(),
                },
                receipt_id: receipt_id.clone(),
                artifacts: artifacts
                    .iter()
                    .map(|(name, artifact)| {
                        (
                            name.clone(),
                            TurnArtifactView {
                                reference: artifact.reference.clone(),
                                media_type: artifact.media_type.clone(),
                                size_bytes: artifact.size_bytes,
                                summary: artifact.summary.clone(),
                            },
                        )
                    })
                    .collect(),
                person: person.clone(),
            },
            TurnCallOutcome::Failed { reason, receipt_id } => TurnCallViewOutcome::Failed {
                reason: reason.clone(),
                receipt_id: receipt_id.clone(),
            },
            TurnCallOutcome::Refused { reason } => TurnCallViewOutcome::Refused {
                reason: reason.clone(),
            },
            TurnCallOutcome::Declined { said } => TurnCallViewOutcome::Declined {
                said: said.clone(),
                reason: DECLINED.into(),
            },
            TurnCallOutcome::ChangesAsked { changes } => TurnCallViewOutcome::ChangesAsked {
                reason: CHANGES_ASKED.into(),
                changes: changes.clone(),
            },
            TurnCallOutcome::Pending { waiting, turns } => TurnCallViewOutcome::Pending {
                waiting: waiting
                    .iter()
                    .filter(|request| match request {
                        ResolutionRequest::Turn { id, .. } => {
                            turns.iter().all(|turn| turn.id != *id)
                        }
                        _ => true,
                    })
                    .cloned()
                    .collect(),
                turns: turns.clone(),
            },
            TurnCallOutcome::Cancelled => TurnCallViewOutcome::Cancelled,
        };
        Self {
            index: call.index,
            target: call.target.viewed(),
            call_id: call.call_id.clone(),
            outcome,
        }
    }
}

/// One call an open turn offers its agent: an allowance entry, named for
/// MCP, with the input it takes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TurnTool {
    /// Distinct within the turn, in the MCP tool-name grammar.
    pub name: NonEmptyString,
    pub description: NonEmptyString,
    pub target: CallTarget,
    pub input_schema: JsonObject,
    /// The call only reads: made again, it changes nothing. Absent, it may
    /// change something, so a host that sends it again after it completed
    /// is given that call.
    #[serde(default, skip_serializing_if = "crate::schema::is_default")]
    pub reads: bool,
}

impl TurnTool {
    /// The call as its agent is offered it: its target viewed.
    pub fn viewed(&self) -> Self {
        Self {
            target: self.target.viewed(),
            ..self.clone()
        }
    }
}

/// An open turn as its agent reads it: the act it answers (its id is the
/// turn's address), with the act's context as an index, the calls it may
/// make, and how each call it made so far ended. Nothing in it is the data of
/// a context entry, which `turn_read` reads by its locator.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.turn_status.v1")]
pub struct TurnStatus {
    pub invocation: TurnView,
    pub tools: Vec<TurnTool>,
    pub calls: Vec<TurnCallView>,
}

/// A turn as its agent reads it. What the act allows it shows
/// once, as the status's tools, by the names a call takes: the act's declared
/// allowance names a tool as its definition does (`fs.read`), which is
/// not the name a call takes (`fs_read`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TurnView {
    pub id: NonEmptyString,
    pub task: NonEmptyString,
    pub envelope: TurnViewEnvelope,
    /// What the turn needs from its agent harness.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<TurnRequirement>,
    /// The kinds of context the turn asks its host to supply.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_kinds: Vec<NonEmptyString>,
}

impl From<&TurnInvocation> for TurnView {
    fn from(invocation: &TurnInvocation) -> Self {
        let TurnInvocation {
            id,
            task,
            envelope,
            allowance: _,
            requires,
            context_kinds,
        } = invocation;
        Self {
            id: id.clone(),
            task: task.clone(),
            envelope: TurnViewEnvelope::from(envelope),
            requires: requires.clone(),
            context_kinds: context_kinds.clone(),
        }
    }
}

/// An act's envelope as its turn's agent reads it: its brief. It holds the
/// act's job and what it was given, with provenance for its bound inputs.
/// It omits execution internals such as the run's own id. Each context
/// entry is a line of an index, its data read by `turn_read`; the act's
/// instructions and inputs stay whole, as the act itself, and each input
/// also reads by its ref. The answer is offered as one schema it can read
/// cold.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TurnViewEnvelope {
    /// The skill whose step the turn is.
    pub skill: NonEmptyString,
    /// The step the turn is, which its calls' addresses begin with.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_id: Option<NonEmptyString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub act: Option<crate::CallAct>,
    pub instructions: NonEmptyString,
    pub inputs: JsonObject,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provenance: Vec<crate::ProvenanceEntry>,
    pub current_context: Vec<TurnContextLine>,
    pub historical_context: Vec<TurnContextLine>,
    /// The project's files a turn reads with its job: its conventions, its
    /// instructions, and the memory an older envelope recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<TurnProfiles>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_profile: Option<TurnFile>,
    /// The answer as one self-contained schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<JsonValue>,
}

/// The project's files a turn reads, as its agent reads them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TurnProfiles {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<TurnFile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conventions: Option<TurnFile>,
    /// Each `AGENTS.md` and `CLAUDE.md` from the repository root down to the
    /// workspace, in that order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instructions: Vec<TurnFile>,
}

/// One file a turn reads: where it is in the repository, and what it says.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TurnFile {
    pub sharing: crate::ContextSharing,
    pub path: NonEmptyString,
    pub content: String,
}

impl From<&crate::ProfileFile> for TurnFile {
    fn from(file: &crate::ProfileFile) -> Self {
        Self {
            sharing: file.sharing,
            path: file.path.clone(),
            content: file.content.clone(),
        }
    }
}

impl From<&crate::AgentContextProfiles> for TurnProfiles {
    fn from(profiles: &crate::AgentContextProfiles) -> Self {
        Self {
            memory: profiles.memory.as_ref().map(TurnFile::from),
            conventions: profiles.conventions.as_ref().map(TurnFile::from),
            instructions: profiles.instructions.iter().map(TurnFile::from).collect(),
        }
    }
}

impl From<&AgentContextEnvelope> for TurnViewEnvelope {
    fn from(envelope: &AgentContextEnvelope) -> Self {
        let lines = |entries: &[crate::ContextEntry], at: fn(usize) -> TurnLocator| {
            entries
                .iter()
                .enumerate()
                .map(|(index, entry)| TurnContextLine::of(at(index), entry))
                .collect()
        };
        Self {
            skill: envelope.skill.clone(),
            step_id: envelope.step_id.clone(),
            act: envelope.act.clone(),
            instructions: envelope.instructions.clone(),
            inputs: envelope.inputs.clone(),
            provenance: envelope.provenance.clone(),
            current_context: lines(&envelope.current_context, TurnLocator::Current),
            historical_context: lines(&envelope.historical_context, TurnLocator::Historical),
            context: envelope.context.as_ref().map(TurnProfiles::from),
            voice_profile: envelope.voice_profile.as_ref().map(TurnFile::from),
            output_schema: envelope.output_schema.clone(),
        }
    }
}

/// One context entry of an act as a model reads it in an index: what it is,
/// whom it may be shared with, how large it is, and the locator `turn_read`
/// reads its data by.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TurnContextLine {
    pub locator: NonEmptyString,
    #[serde(rename = "type")]
    pub r#type: NonEmptyString,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<NonEmptyString>,
    pub labels: crate::ContextLabels,
    pub created_at: NonEmptyString,
    pub size_bytes: u64,
}

impl TurnContextLine {
    /// The public index line for an admitted entry at this locator.
    pub fn of(locator: TurnLocator, entry: &crate::ContextEntry) -> Self {
        Self {
            locator: locator.to_string().into(),
            r#type: entry.r#type.clone(),
            summary: entry.summary.clone(),
            labels: entry.labels.clone(),
            created_at: entry.origin.created_at.clone(),
            size_bytes: entry.origin.size_bytes,
        }
    }
}

/// What a locator names within one turn: an entry of the act's current or
/// historical context by its place, an input of the act by name, or a call
/// of the turn by its index. A locator means nothing outside its turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnLocator {
    Current(usize),
    Historical(usize),
    Input(String),
    Call(u32),
}

/// A turn's output, supplied directly or taken from one of its completed
/// calls. `from` is a call locator in this turn, never an arbitrary artifact
/// or another run. The same output contract checks either value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(untagged, deny_unknown_fields)]
pub enum TurnOutput {
    Value { output: JsonObject },
    Call { from: NonEmptyString },
}

impl TurnLocator {
    /// The locator `text` spells, if it spells one.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (kind, rest) = text.split_once(':')?;
        match kind {
            "current" => rest.parse().ok().map(Self::Current),
            "historical" => rest.parse().ok().map(Self::Historical),
            "input" if !rest.is_empty() => Some(Self::Input(rest.to_owned())),
            "call" => rest.parse().ok().map(Self::Call),
            _ => None,
        }
    }
}

impl std::fmt::Display for TurnLocator {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Current(index) => write!(formatter, "current:{index}"),
            Self::Historical(index) => write!(formatter, "historical:{index}"),
            Self::Input(name) => write!(formatter, "input:{name}"),
            Self::Call(index) => write!(formatter, "call:{index}"),
        }
    }
}

/// The most characters one `turn_read` page holds. It bounds a page, never
/// what can be read: a read continues from the offset it returns.
pub const TURN_READ_PAGE_CHARS: u64 = 32_000;

/// One page of what a turn's locator names, as text: a string as it is, any
/// other value as pretty JSON. Offsets count characters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.turn_read.v1")]
pub struct TurnReadPage {
    pub locator: NonEmptyString,
    pub offset: u64,
    pub text: String,
    /// Where the next page starts: the offset after the last character this
    /// page delivered. None when this page reaches the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u64>,
    /// How many characters the whole holds.
    pub total: u64,
}

impl TurnReadPage {
    /// The page of `whole` from `offset`, of at most `limit` characters
    /// (and never more than a page holds).
    #[must_use]
    pub fn of(locator: &TurnLocator, whole: &str, offset: u64, limit: Option<u64>) -> Self {
        let total = whole.chars().count() as u64;
        let limit = limit
            .unwrap_or(TURN_READ_PAGE_CHARS)
            .clamp(1, TURN_READ_PAGE_CHARS);
        let start = usize::try_from(offset.min(total)).unwrap_or(usize::MAX);
        let length = usize::try_from(limit).unwrap_or(usize::MAX);
        let text = whole.chars().skip(start).take(length).collect::<String>();
        let end = offset.min(total) + text.chars().count() as u64;
        Self {
            locator: locator.to_string().into(),
            offset: offset.min(total),
            text,
            next_offset: (end < total).then_some(end),
            total,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.resolution_response.v1")]
pub struct ResolutionResponse {
    /// Who answered, as the channel the answer came on knows them.
    pub by: crate::Actor,
    /// Shallow response payload.
    pub payload: JsonValue,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_no_reaches_its_model_with_what_it_means_before_the_persons_words() -> Result<(), String> {
        // Read after the person's words, Flash-Lite asked them to confirm
        // what they had asked, 10 of 10; read before, it made the call again
        // (control.md 5c).
        let keys = |outcome: TurnCallOutcome| -> Result<Vec<String>, String> {
            let view = TurnCallView::from(&TurnCallResult {
                index: 0,
                target: CallTarget::Tool {
                    tool: "fs.write".into(),
                },
                input_digest: "sha256:input".into(),
                call_id: None,
                outcome,
            });
            match JsonValue::from_serialize(&view.outcome).map_err(|error| error.to_string())? {
                JsonValue::Object(fields) => Ok(fields.keys().cloned().collect()),
                other => Err(format!("{other:?}")),
            }
        };
        assert_eq!(
            keys(TurnCallOutcome::ChangesAsked {
                changes: "shorter".into()
            })?,
            ["status", "reason", "changes"]
        );
        assert_eq!(
            keys(TurnCallOutcome::Declined {
                said: Some("Not yet.".into())
            })?,
            ["status", "said", "reason"]
        );
        Ok(())
    }

    #[test]
    fn a_locator_reads_back_as_it_was_written_and_nothing_else_is_one() {
        for locator in [
            TurnLocator::Current(0),
            TurnLocator::Historical(12),
            TurnLocator::Input("repo".to_owned()),
            TurnLocator::Call(3),
        ] {
            assert_eq!(TurnLocator::parse(&locator.to_string()), Some(locator));
        }
        for text in ["", "current", "current:x", "input:", "call:-1", "turn:1"] {
            assert_eq!(TurnLocator::parse(text), None, "{text}");
        }
    }

    #[test]
    fn a_read_makes_progress_page_by_page_to_the_end() {
        let locator = TurnLocator::Call(0);
        let whole = "ab\u{e9}cd";
        let first = TurnReadPage::of(&locator, whole, 0, Some(2));
        assert_eq!((first.text.as_str(), first.next_offset), ("ab", Some(2)));
        let second = TurnReadPage::of(&locator, whole, 2, Some(2));
        assert_eq!(
            (second.text.as_str(), second.next_offset),
            ("\u{e9}c", Some(4))
        );
        let last = TurnReadPage::of(&locator, whole, 4, None);
        assert_eq!(
            (last.text.as_str(), last.next_offset, last.total),
            ("d", None, 5)
        );
        // A limit of nothing still delivers, and an offset past the end reads empty.
        assert_eq!(TurnReadPage::of(&locator, whole, 0, Some(0)).text, "a");
        let past = TurnReadPage::of(&locator, whole, 9, None);
        assert_eq!(
            (past.offset, past.text.as_str(), past.next_offset),
            (5, "", None)
        );
        // No page exceeds its ceiling, whatever is asked.
        let long = "x".repeat(40_000);
        let page = TurnReadPage::of(&locator, &long, 0, Some(100_000));
        assert_eq!(page.text.len() as u64, TURN_READ_PAGE_CHARS);
        assert_eq!(page.next_offset, Some(TURN_READ_PAGE_CHARS));
    }
}
