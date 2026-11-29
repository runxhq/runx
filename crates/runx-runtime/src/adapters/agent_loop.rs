//! Provider-agnostic drive tool-use loop.
//!
//! This is the governance core of the `agent` source front. It drives a bounded
//! multi-round conversation: it asks the model for the next tool calls, executes
//! each chosen tool through the governed runtime, feeds the results back, and
//! repeats until the model calls the final-result tool or the round budget is
//! exhausted. The provider call (Anthropic, OpenAI, ...) is abstracted behind
//! [`ModelCaller`] and tool execution behind [`ToolExecutor`], so a provider
//! resolver supplies both and this loop stays provider- and transport-agnostic.
//!
//! It deliberately does not track domain-specific usage. The per-run authority
//! cap is enforced by the governed tool execution path; duplicating that
//! accounting here would be a second source of truth.
//!
//! Telemetry reuses the agent contracts ([`AgentExecutionTelemetry`],
//! [`AgentToolExecutionTrace`]). A tool call can wait on a human; the pass
//! then ends, and a later pass continues from what the turn recorded.
//!
// Module rationale: the governed agent loop, its provider and
// executor seams, the transcript contracts, and the loop-coverage tests belong in
// one cohesive unit; splitting them would scatter the single source of truth for
// the tool-use protocol.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use runx_contracts::{
    JsonObject, JsonValue, OutputValidationError, SealReason, validate_output_value,
};

use super::agent::{AgentExecutionTelemetry, AgentToolExecutionTrace};
use crate::RuntimeError;
use crate::config::{DriveLimits, Pricing};
use crate::execution::engine::turn::projection::AgentToolNameMap;
use crate::execution::run_record::joined_model_usage;
pub use runx_contracts::ModelCallUsage as CallUsage;

pub(crate) const UNRECOGNIZED_MODEL_TOOL: &str = "unrecognized_tool";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentLoopFailureReason {
    ProviderFailed,
    /// The model stayed unavailable on every attempt.
    ProviderUnavailable,
    /// The turn's next request wouldn't fit the window its model is served
    /// with, so it wasn't sent.
    ModelWindow,
    EmptyTurnBudgetExhausted,
    ToolExecutionFailed,
    RoundBudgetExhausted,
    /// runx couldn't record a call it made to the model, so the turn stops
    /// rather than go on with calls its record lacks.
    NotRecorded,
    /// The run's money limit couldn't cover its next call to the model.
    CostLimitExceeded,
    /// Its model submitted again an answer that had failed the output
    /// contract: the contract is the same and so is the answer, so it can
    /// only fail again.
    AnswerResubmitted,
}

impl AgentLoopFailureReason {
    /// The reason a receipt seals a driven turn stopped for this.
    #[must_use]
    pub const fn seal_reason(self) -> SealReason {
        match self {
            Self::ProviderFailed => SealReason::DriveProviderFailed,
            Self::ProviderUnavailable => SealReason::DriveProviderUnavailable,
            Self::ModelWindow => SealReason::DriveResolutionFailed,
            Self::EmptyTurnBudgetExhausted => SealReason::DriveEmptyTurnBudgetExhausted,
            Self::ToolExecutionFailed => SealReason::DriveToolExecutionFailed,
            Self::RoundBudgetExhausted => SealReason::DriveRoundBudgetExhausted,
            Self::NotRecorded => SealReason::DriveResolutionFailed,
            Self::CostLimitExceeded => SealReason::CostLimitExceeded,
            Self::AnswerResubmitted => SealReason::DriveResolutionFailed,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentLoopFailure {
    reason: AgentLoopFailureReason,
    sanitized_message: String,
    /// What to do about it, when there's something.
    next: Option<String>,
    telemetry: Box<AgentExecutionTelemetry>,
}

impl AgentLoopFailure {
    fn new(
        reason: AgentLoopFailureReason,
        sanitized_message: impl Into<String>,
        telemetry: AgentExecutionTelemetry,
    ) -> Self {
        Self {
            reason,
            sanitized_message: sanitized_message.into(),
            next: None,
            telemetry: Box::new(telemetry),
        }
    }

    /// The failure, saying what to do about it.
    #[must_use]
    fn next(mut self, next: impl Into<String>) -> Self {
        self.next = Some(next.into());
        self
    }

    /// What to do about it, when it says.
    #[must_use]
    pub fn next_step(&self) -> Option<&str> {
        self.next.as_deref()
    }

    #[must_use]
    pub const fn reason(&self) -> AgentLoopFailureReason {
        self.reason
    }

    #[must_use]
    pub fn sanitized_message(&self) -> &str {
        &self.sanitized_message
    }

    #[must_use]
    pub const fn telemetry(&self) -> &AgentExecutionTelemetry {
        &self.telemetry
    }
}

impl std::fmt::Display for AgentLoopFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.sanitized_message)
    }
}

impl std::error::Error for AgentLoopFailure {}

/// A tool-call request the model emitted on one round.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct AgentToolUse {
    pub id: String,
    /// The tool it calls, as the turn offers it; the fixed sentinel for a
    /// name the turn doesn't offer, which is all its record names it by.
    pub name: String,
    pub input: JsonValue,
    /// The name its model sent, kept only where the turn doesn't offer it:
    /// said back to that model alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent: Option<String>,
}

/// A tool result fed back to the model on the next round.
#[derive(Clone, Debug)]
pub struct AgentToolResult {
    pub tool_use_id: String,
    pub content: String,
    pub is_error: bool,
}

/// One provider-agnostic transcript turn.
#[derive(Clone, Debug)]
pub enum AgentTurn {
    /// Runtime policy and validated skill procedures. Inputs, context and
    /// ordinary tool results never get this role, even when they claim it.
    System(String),
    User(String),
    Assistant(Box<ModelReply>),
    ToolResults(Vec<AgentToolResult>),
}

/// The model's reply to one call: its tool-use requests, named as the
/// offered tools name them, what the call used when the provider reported
/// it, and what the model wrote and the provider says of it.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct ModelReply {
    /// Only an adapter that explicitly requested a JSON schema may set this.
    /// Its text is a proposed final value and authorizes no tool execution.
    pub schema_response: bool,
    /// The original provider response content, opaque to the loop. Its
    /// adapter restores it alongside the calls, without losing continuation
    /// data or reconstructing source strings from parsed arguments.
    pub replay: Option<serde_json::Value>,
    pub tool_uses: Vec<AgentToolUse>,
    pub usage: Option<CallUsage>,
    /// What the model wrote beside its calls, when it wrote anything.
    pub text: Option<String>,
    /// The reasoning its provider returned with the reply, when it returns
    /// any.
    pub reasoning: Option<String>,
    /// The model the provider says answered.
    pub served_by: Option<String>,
    /// The arguments it sent as text where their tool takes a list or an
    /// object, which its adapter read as the JSON the text holds, each as
    /// `<tool>.<argument>`.
    pub read_from_text: Vec<String>,
}

/// The tool a model's `sent` name calls among `tools`, as a call's `name`
/// and `sent`: the tool, or, for a name the turn doesn't offer, the fixed
/// sentinel with the name as it was sent.
pub(crate) fn offered_name(tools: &AgentToolNameMap, sent: &str) -> (String, Option<String>) {
    match tools.real_name(sent) {
        Some(real) => (real.to_owned(), None),
        None => (UNRECOGNIZED_MODEL_TOOL.to_owned(), Some(sent.to_owned())),
    }
}

/// The limits of one request to the model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelAsk {
    pub output_tokens: u32,
    /// When set, this is the only tool the reply may call.
    pub required_tool: Option<String>,
}

/// Per-turn provider call. Given the tools offered now, the transcript so far
/// and what the ask may write, return the model's reply: a transient failure
/// as [`RuntimeError::ModelUnavailable`], and a reply cut at the ask's cap as
/// [`RuntimeError::ModelReplyCut`]. A required tool constrains the reply
/// while leaving the turn's other tools available to interpret earlier calls.
pub trait ModelCaller {
    fn reply(
        &self,
        tools: &AgentToolNameMap,
        transcript: &[AgentTurn],
        ask: &ModelAsk,
    ) -> Result<ModelReply, RuntimeError>;
}

/// How long the driver waits before asking again: a waiter the runtime gives,
/// so a test waits no real time.
#[derive(Clone)]
pub struct Waiter(Arc<dyn Fn(Duration) + Send + Sync>);

impl Waiter {
    /// The thread waits the whole time.
    #[must_use]
    pub fn sleeping() -> Self {
        Self(Arc::new(std::thread::sleep))
    }

    pub fn new(wait: impl Fn(Duration) + Send + Sync + 'static) -> Self {
        Self(Arc::new(wait))
    }

    fn wait(&self, duration: Duration) {
        (self.0)(duration);
    }
}

impl std::fmt::Debug for Waiter {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Waiter")
    }
}

/// The first wait before asking again when the provider sent no
/// `Retry-After`, doubling each time.
const FIRST_RETRY_WAIT: Duration = Duration::from_secs(2);

/// The longest the driver waits before one ask, whatever the provider says.
const MAX_RETRY_WAIT: Duration = Duration::from_secs(300);

/// The most of a provider failure the loop reports.
const MAX_PROVIDER_DETAIL: usize = 300;

/// A provider failure the loop may report: runx's own words, or a provider's
/// error fields from [`provider_refused`], never a raw body or prompt.
pub(crate) fn provider_failed(detail: impl Into<String>) -> RuntimeError {
    RuntimeError::ModelProvider {
        detail: detail.into(),
    }
}

/// A non-2xx provider response, as its status and the provider's own error
/// code and message on one bounded line, with the key removed.
pub(crate) fn provider_refused(status: u16, body: &str, key: Option<&str>) -> RuntimeError {
    let parsed = serde_json::from_str::<serde_json::Value>(body).ok();
    // Gemini wraps its error in a one-element array.
    let error = parsed
        .as_ref()
        .map(|value| {
            value
                .as_array()
                .and_then(|items| items.first())
                .unwrap_or(value)
        })
        .and_then(|value| value.get("error"));
    let field = |name: &str| {
        error
            .and_then(|error| error.get(name))
            .and_then(serde_json::Value::as_str)
    };
    let mut detail = format!("status {status}");
    if let Some(code) = field("code")
        .or_else(|| field("type"))
        .or_else(|| field("status"))
    {
        detail.push(' ');
        detail.push_str(code);
    }
    if let Some(message) = field("message") {
        detail.push_str(": ");
        detail.push_str(&message.split_whitespace().collect::<Vec<_>>().join(" "));
    }
    if let Some(key) = key.filter(|key| !key.is_empty()) {
        detail = detail.replace(key, "[redacted]");
    }
    if let Some((end, _)) = detail.char_indices().nth(MAX_PROVIDER_DETAIL) {
        detail.truncate(end);
        detail.push_str("...");
    }
    provider_failed(detail)
}

/// A model that took longer than the operator's limit to answer, said with
/// the setting that gives it longer, or `None` for any other failure.
pub(crate) fn timed_out(error: &crate::http::RuntimeHttpError) -> Option<RuntimeError> {
    matches!(error, crate::http::RuntimeHttpError::TimedOut).then(|| {
        provider_unavailable(
            "the model took longer to answer than agent.request_timeout_seconds allows; a slow model, such as a local one, needs longer: `runx config set agent.request_timeout_seconds <seconds>`, of any length",
        )
    })
}

pub(crate) fn model_transport_failed(
    endpoint: &str,
    error: crate::http::RuntimeHttpError,
) -> RuntimeError {
    if matches!(error, crate::http::RuntimeHttpError::ModelRequestRecord) {
        return provider_failed(error.to_string());
    }
    timed_out(&error).unwrap_or_else(|| provider_unavailable(format!("{endpoint}: {error}")))
}

/// A provider that couldn't be reached now, which the driver asks again.
pub(crate) fn provider_unavailable(detail: impl Into<String>) -> RuntimeError {
    RuntimeError::ModelUnavailable {
        detail: detail.into(),
        retry_after: None,
    }
}

/// A non-2xx provider response: one it may answer later, with its
/// `Retry-After`, or a refusal ([`provider_refused`]).
pub(crate) fn provider_response_failed(
    response: &crate::http::RuntimeHttpResponse,
    key: Option<&str>,
) -> RuntimeError {
    let refused = provider_refused(response.status, &response.body, key);
    if !crate::http::answerable_later(response.status) {
        return refused;
    }
    let RuntimeError::ModelProvider { detail } = refused else {
        return refused;
    };
    RuntimeError::ModelUnavailable {
        detail,
        retry_after: response
            .headers
            .iter()
            .find(|header| header.name.eq_ignore_ascii_case("retry-after"))
            .and_then(|header| crate::http::parse_retry_after(&header.value)),
    }
}

/// A reply cut at `ask`'s cap, with what its provider reported it used.
pub(crate) fn reply_cut(ask: &ModelAsk, usage: Option<CallUsage>) -> RuntimeError {
    RuntimeError::ModelReplyCut {
        output_cap: ask.output_tokens,
        input_tokens: usage.map(|usage| usage.input_tokens),
        output_tokens: usage.map(|usage| usage.output_tokens),
    }
}

/// Executes one chosen tool through the governed runtime. Production
/// executors make each call through the agent's turn, which admits and
/// records it; tests supply a fake.
pub trait ToolExecutor {
    /// The tools the model is offered on its next round. A call can change
    /// them (a load binds a method), so the loop reads them every round.
    fn tools(&self) -> &AgentToolNameMap;

    /// Return the canonical name this executor would admit for execution.
    /// Model-authored names that were not offered must return `None`; the loop
    /// records only a fixed sentinel for those attempts.
    fn admitted_tool_name(&self, tool: &str) -> Option<String>;

    /// Carry out the model's call `id` of `tool` with `input`. The same
    /// call carried out again, as a pass replaying its model's replies does,
    /// is the call it was.
    fn execute(
        &mut self,
        tool: &str,
        id: &str,
        input: &JsonValue,
    ) -> Result<ToolOutcome, RuntimeError>;

    /// The tool that can forward a completed result, if offered this round.
    fn forward_tool(&self) -> Option<&str> {
        None
    }

    /// Resolve the completion to the value checked by the output contract.
    ///
    /// # Errors
    ///
    /// Says why the completion names nothing it can be resolved to, for its
    /// model.
    fn complete(&mut self, _tool: &str, input: &JsonValue) -> Result<JsonValue, Unresolved> {
        Ok(input.clone())
    }

    /// Hold what the loop's next call to its model can cost, at most
    /// `most_micro_usd`, before it's sent: refused when the run can't cover
    /// it. Nothing is held for a model that's unpriced.
    fn model_calling(&mut self, most_micro_usd: Option<u64>) -> Result<(), ModelMeterError>;

    /// Record a call the loop made to its model, as it ended, with the reply
    /// it returned, settling what it held at what the call cost, before the
    /// loop acts on it.
    fn model_called(
        &mut self,
        call: runx_contracts::ModelCall,
        reply: Option<&ModelReply>,
    ) -> Result<(), ModelMeterError>;

    /// The next reply its model already gave in this turn, which the loop
    /// takes in place of asking the model again, in the order it gave them,
    /// so a later pass goes on from what the model said: none once the
    /// replies it recorded are taken.
    fn replayed(&mut self) -> Option<ModelReply> {
        None
    }

    /// All model attempts recorded before this pass, including cuts and
    /// failures. Replayed replies are already included in these totals.
    fn prior_model_usage(&self) -> (u64, Option<CallUsage>) {
        (0, Some(CallUsage::default()))
    }
}

/// Why the loop couldn't call its model, or record a call it made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelMeterError {
    /// The run's money limit can't cover what the call can cost.
    OverLimit(String),
    /// runx couldn't record or hold it.
    NotRecorded,
}

/// What the loop's calls to its model are recorded and held against: the
/// model, the round and its prices.
struct Meter<'a> {
    model: &'a str,
    round: u32,
    /// The rounds the turn may have, when they're limited.
    rounds: Option<u32>,
    pricing: Option<Pricing>,
    /// The sizes of the parts the prompt's opening turns were built from.
    parts: PromptParts,
}

/// The parts a turn's prompt was assembled from, in bytes, which its opening
/// turns hold as one text each: the task's instructions and the loaded
/// manuals in the first, and the earlier calls in the second.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PromptParts {
    pub instructions: u64,
    pub manuals: u64,
    pub calls: u64,
    /// How many of the conversation's earlier turns come before the person's
    /// turn now, which are its context.
    pub earlier: usize,
}

impl PromptParts {
    pub(super) fn sent(
        &self,
        tools: &AgentToolNameMap,
        transcript: &[AgentTurn],
    ) -> runx_contracts::ModelCallSent {
        let json = |value: &JsonValue| serde_json::to_string(value).map_or(0, |text| text.len());
        let bytes = |length: usize| u64::try_from(length).unwrap_or(u64::MAX);
        let offered = tools
            .definitions()
            .iter()
            .map(|tool| tool.name.len() + tool.description.len() + json(&tool.input_schema))
            .sum::<usize>();
        let (mut system, mut opening, mut rounds) = (0_usize, None, 0_usize);
        let mut earlier = 0_usize;
        let after_system = transcript
            .iter()
            .position(|turn| !matches!(turn, AgentTurn::System(_)))
            .unwrap_or(transcript.len());
        for (at, turn) in transcript.iter().enumerate() {
            // The conversation's earlier turns are the prompt's context.
            if (after_system..after_system + self.earlier).contains(&at) {
                earlier += match turn {
                    AgentTurn::User(text) => text.len(),
                    AgentTurn::Assistant(reply) => reply.text.as_ref().map_or(0, String::len),
                    _ => 0,
                };
                continue;
            }
            match turn {
                AgentTurn::System(text) => system += text.len(),
                // The person's turn after the conversation's earlier turns is
                // the prompt's own.
                AgentTurn::User(text) if opening.is_none() => opening = Some(text.len()),
                AgentTurn::User(text) => rounds += text.len(),
                // A reply goes back as its provider returned it, when it
                // can be, text and reasoning included.
                AgentTurn::Assistant(reply) => {
                    rounds += reply.replay.as_ref().map_or_else(
                        || {
                            reply.text.as_ref().map_or(0, String::len)
                                + reply
                                    .tool_uses
                                    .iter()
                                    .map(|tool_use| {
                                        tool_use.id.len()
                                            + tool_use.name.len()
                                            + json(&tool_use.input)
                                    })
                                    .sum::<usize>()
                        },
                        |replay| serde_json::to_string(replay).map_or(0, |text| text.len()),
                    );
                }
                AgentTurn::ToolResults(results) => {
                    rounds += results
                        .iter()
                        .map(|result| result.tool_use_id.len() + result.content.len())
                        .sum::<usize>();
                }
            }
        }
        let (system, opening) = (bytes(system), bytes(opening.unwrap_or(0)));
        let instructions = self.instructions.min(system);
        let manuals = self.manuals.min(system - instructions);
        let calls = self.calls.min(opening);
        runx_contracts::ModelCallSent {
            policy: system - instructions - manuals,
            instructions,
            manuals,
            context: opening - calls + bytes(earlier),
            calls,
            tools: bytes(offered),
            transcript: bytes(rounds),
        }
    }
}

impl Meter<'_> {
    /// What a request of `tools` and `transcript` sends, in bytes, by part.
    /// A text token is at least a byte, so its total bounds its input
    /// tokens.
    fn sent(
        &self,
        tools: &AgentToolNameMap,
        transcript: &[AgentTurn],
    ) -> runx_contracts::ModelCallSent {
        self.parts.sent(tools, transcript)
    }

    /// The most a call sending `sent` can cost, asking `ask`.
    fn most(&self, sent: &runx_contracts::ModelCallSent, ask: &ModelAsk) -> Option<u64> {
        self.pricing
            .map(|pricing| pricing.most(sent.total(), ask.output_tokens))
    }

    /// The call as it ended, with what it cost: what its provider counted;
    /// the most it could have cost when it replied and counted nothing; and
    /// nothing when it got no reply, since a provider bills what it
    /// generates.
    fn ended(
        &self,
        (started_at, sent): (String, runx_contracts::ModelCallSent),
        outcome: runx_contracts::ModelCallOutcome,
        reply: Option<&ModelReply>,
        (usage, most): (Option<CallUsage>, Option<u64>),
    ) -> runx_contracts::ModelCall {
        use runx_contracts::schema::NonEmptyString;
        let replied = matches!(
            outcome,
            runx_contracts::ModelCallOutcome::Replied
                | runx_contracts::ModelCallOutcome::Cut { .. }
        );
        let counted = match (self.pricing, usage) {
            (Some(pricing), Some(usage)) => Some(pricing.cost(
                usage.input_tokens,
                usage.cached_input_tokens,
                usage.output_tokens,
            )),
            (Some(_), None) if !replied => Some(0),
            _ => None,
        };
        // A count past what was held is taken as the most it was held at,
        // as the run's limit takes it.
        let (cost_micro_usd, cost_is_most) = match (counted, most) {
            (Some(cost), Some(most)) if cost <= most => (Some(cost), false),
            (_, Some(most)) => (Some(most), true),
            (cost, None) => (cost, false),
        };
        runx_contracts::ModelCall {
            round: self.round,
            rounds: self.rounds,
            model: self.model.into(),
            served_by: reply
                .and_then(|reply| reply.served_by.clone())
                .and_then(NonEmptyString::new),
            started_at: started_at.into(),
            ended_at: crate::time::now_iso8601().into(),
            outcome,
            text: reply.and_then(|reply| reply.text.clone()),
            reasoning: reply.and_then(|reply| reply.reasoning.clone()),
            tools: reply
                .map(|reply| {
                    reply
                        .tool_uses
                        .iter()
                        .filter_map(|tool_use| NonEmptyString::new(tool_use.name.clone()))
                        .collect()
                })
                .unwrap_or_default(),
            read_from_text: reply
                .map(|reply| {
                    reply
                        .read_from_text
                        .iter()
                        .filter_map(|read| NonEmptyString::new(read.clone()))
                        .collect()
                })
                .unwrap_or_default(),
            usage,
            cost_micro_usd,
            cost_is_most,
            sent: Some(sent),
            request: None,
            reply: None,
        }
    }
}

/// How one tool call ended for the loop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolOutcome {
    /// What the model reads back, whether the call failed, and any guidance
    /// the call brought (a loaded skill's manual), which the model reads after
    /// the round's results as instructions rather than as a result's data.
    Result {
        content: String,
        is_error: bool,
        guidance: Option<String>,
    },
    /// The call waits on a human; the pass ends here.
    Paused,
}

/// How a pass of the loop ended without failing.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentLoopEnd {
    /// The final result; `None` when a call paused the pass.
    pub answer: Option<JsonValue>,
    pub telemetry: AgentExecutionTelemetry,
}

/// Loop bounds and the name of the tool the model calls to finalize.
#[derive(Clone, Debug)]
pub struct AgentLoopConfig {
    /// The model the operator configured, which each call the loop records
    /// names.
    pub model: String,
    /// What its calls cost, when that's known.
    pub pricing: Option<Pricing>,
    /// The rounds a turn may have, when the run or the operator limits them;
    /// with none, it goes on until it answers, fails or is stopped.
    pub max_rounds: Option<u32>,
    /// How the loop holds up against its model (contracts/driver.md).
    pub limits: DriveLimits,
    /// How it waits before asking again.
    pub wait: Waiter,
    /// How many times to re-ask the model after an empty turn (a stray text-only
    /// reply when it should have called a tool) before failing closed. A transient
    /// sampling blip is recovered by resampling; a persistently silent model still
    /// exhausts these attempts and fails, so the fail-closed guarantee holds. Kept
    /// separate from `max_rounds` so a blip never costs a legitimate tool round.
    pub max_empty_turn_resamples: u32,
    /// The window its model is served with, when that's known: a request
    /// past it is never sent.
    pub window: Option<super::window::ModelWindow>,
    /// What the model's server counted of the turn's opening without its
    /// context, with its bytes: the first request is sized from it, as each
    /// later one is from the request before it.
    pub counted: Option<(u64, u64)>,
    pub final_result_tool: String,
    /// The exact semantic output contract presented to the model and enforced
    /// before the loop accepts a final-result tool call. `None` is the canonical
    /// open-object contract, not an opt-out from validation.
    pub final_result_output: Option<runx_contracts::DeclaredOutputs>,
    /// Exact root schema when packet contracts refine or wrap the field map.
    pub final_result_schema: Option<JsonValue>,
    /// The sizes of the parts its prompt was assembled from.
    pub prompt: PromptParts,
}

/// Why asking the model for a turn ended the loop.
enum TurnStop {
    /// The provider failed, with what it may report of why.
    Provider(Option<String>),
    /// The model stayed unavailable on every attempt it was given.
    Unavailable(String),
    EmptyTurns,
    /// The exact input was too large, or the server answered from a cut prompt.
    ModelWindow {
        reason: String,
        next: String,
    },
    /// The run's money limit couldn't cover its next call.
    OverLimit(String),
    /// runx couldn't record or hold a call.
    NotRecorded,
}

impl From<ModelMeterError> for TurnStop {
    fn from(error: ModelMeterError) -> Self {
        match error {
            ModelMeterError::OverLimit(reason) => Self::OverLimit(reason),
            ModelMeterError::NotRecorded => Self::NotRecorded,
        }
    }
}

/// Ask the model for the next tool uses, tolerating a transient empty turn by
/// resampling up to `max_resamples` extra times. Returns the first non-empty
/// turn, or fails closed if every attempt is empty. Each reply is asked for as
/// [`answered`] asks. Every call counts in `model_calls`, and its usage joins
/// `usage`, which a call that reports none leaves at none. `corrected` is
/// whether the turn has asked for a tool call. A retry for an answer after
/// tool results instead directs the model back to the person's request.
fn next_reply_resilient<M, T>(
    (model, executor): (&M, &mut T),
    (tools, completion): (&AgentToolNameMap, Option<&str>),
    (transcript, corrected): (&mut Vec<AgentTurn>, &mut bool),
    (max_resamples, limits, wait): (u32, &DriveLimits, &Waiter),
    ask: &ModelAsk,
    (model_calls, usage): (&mut u64, &mut Option<CallUsage>),
    (meter, window, counted): (
        &Meter<'_>,
        Option<super::window::ModelWindow>,
        &mut Option<(u64, u64)>,
    ),
) -> Result<ModelReply, TurnStop>
where
    M: ModelCaller + ?Sized,
    T: ToolExecutor + ?Sized,
{
    // A correction belongs to this request's resampling, and is recorded
    // with that request. It does not become a user turn in later rounds.
    let original = transcript.len();
    let can_answer_again = completion_text_field(tools, completion).is_some()
        && transcript
            .iter()
            .any(|turn| matches!(turn, AgentTurn::ToolResults(_)));
    let reply = (|| {
        let mut sent = meter.sent(tools, transcript);
        let mut answering_again = false;
        for attempt in 0..=max_resamples {
            let bytes = sent.total();
            let needs = super::window::needs(bytes, *counted);
            if let Some(window) = window
                && !window.fits(needs)
            {
                let (reason, next) = window.refusal(needs);
                return Err(TurnStop::ModelWindow { reason, next });
            }
            let reply = answered(
                (model, executor),
                tools,
                transcript,
                (limits, wait),
                ask.clone(),
                (model_calls, usage),
                (meter, sent),
            )?;
            // A reply to a trimmed request answers only what the server kept.
            if let Some(reported) = reply.usage.as_ref().map(|usage| usage.input_tokens) {
                if let Some(window) = window
                    && window.cut(bytes, reported)
                {
                    let (reason, next) = window.kept(needs, reported);
                    return Err(TurnStop::ModelWindow { reason, next });
                }
                *counted = Some((reported, bytes));
            }
            if reply.schema_response || !reply.tool_uses.is_empty() {
                return Ok(reply);
            }
            if (!*corrected || answering_again)
                && let Some(completion) = completed_in_words(tools, completion, &reply)
            {
                let mut reply = reply;
                reply.tool_uses.push(completion);
                return Ok(reply);
            }
            if attempt < max_resamples && transcript.len() == original {
                let correction = if can_answer_again {
                    answering_again = true;
                    "Continue the original request. Give the person your answer, using the recorded results for what changed, what was declined and what still waits. If further work is needed, call an offered tool.".to_owned()
                } else {
                    *corrected = true;
                    no_call_correction(completion)
                };
                transcript.push(AgentTurn::User(correction));
                sent = meter.sent(tools, transcript);
            }
        }
        Err(TurnStop::EmptyTurns)
    })();
    transcript.truncate(original);
    reply
}

/// What a model whose reply called no tool is told when it's asked again:
/// that a turn moves only by calls, and the one that ends it.
fn no_call_correction(completion: Option<&str>) -> String {
    let ending = completion.map_or_else(String::new, |completion| {
        format!(" To answer and end your turn, call `{completion}`.")
    });
    format!(
        "Your last reply called no tool, so nothing happened. This turn moves only by calling the tools you're offered: call one now, with its arguments as the tool's schema gives them.{ending}"
    )
}

/// A model that answers in words and calls nothing, where its turn's
/// `completion` is offered and that completion's one required field is text,
/// completes with those words: the way a mediocre model finishes, on its
/// last round or before it, and one its provider couldn't be made to put in
/// the tool. Asking a local model again only gets the same words. Any other
/// shape of answer is still asked for again.
fn completed_in_words(
    tools: &AgentToolNameMap,
    completion: Option<&str>,
    reply: &ModelReply,
) -> Option<AgentToolUse> {
    let text = reply
        .text
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())?;
    let field = completion_text_field(tools, completion)?;
    let name = completion?.to_owned();
    Some(AgentToolUse {
        id: format!("words-{name}"),
        name,
        input: JsonValue::Object(JsonObject::from([(
            field.to_owned(),
            JsonValue::String(text.to_owned()),
        )])),
        sent: None,
    })
}

fn completion_text_field<'a>(
    tools: &'a AgentToolNameMap,
    completion: Option<&str>,
) -> Option<&'a str> {
    let name = completion?;
    let tool = tools.definitions().iter().find(|tool| tool.name == name)?;
    let schema = tool.input_schema.as_object()?;
    let [field] = schema.get("required")?.as_array()?.as_slice() else {
        return None;
    };
    let field = field.as_str()?;
    let declared = schema
        .get("properties")?
        .as_object()?
        .get(field)?
        .as_object()?;
    (declared.get("type").and_then(JsonValue::as_str) == Some("string")).then_some(field)
}

/// One reply from the model (contracts/driver.md). A transient failure is
/// asked again up to `limits.retries` more times, after the provider's
/// `Retry-After` or a wait doubling from two seconds, at most five minutes. A
/// reply cut at its cap is asked again with twice the room, up to
/// `limits.max_output_tokens`. Any other failure ends the turn at once. Each
/// call holds what it can cost before it's sent, and is recorded, settling
/// what it cost, with what it returned, before anything is done with that. A
/// reply the model already gave in this turn is taken as it gave it, and the
/// model isn't asked.
fn answered<M, T>(
    (model, executor): (&M, &mut T),
    tools: &AgentToolNameMap,
    transcript: &[AgentTurn],
    (limits, wait): (&DriveLimits, &Waiter),
    mut ask: ModelAsk,
    (model_calls, usage): (&mut u64, &mut Option<CallUsage>),
    (meter, sent): (&Meter<'_>, runx_contracts::ModelCallSent),
) -> Result<ModelReply, TurnStop>
where
    M: ModelCaller + ?Sized,
    T: ToolExecutor + ?Sized,
{
    use runx_contracts::ModelCallOutcome;
    if let Some(reply) = executor.replayed() {
        return Ok(reply);
    }
    let mut retried = 0_u32;
    loop {
        let most = meter.most(&sent, &ask);
        executor.model_calling(most)?;
        *model_calls = model_calls.saturating_add(1);
        let started_at = crate::time::now_iso8601();
        match model.reply(tools, transcript, &ask) {
            Ok(mut reply) => {
                in_declared_order(&mut reply, tools);
                executor.model_called(
                    meter.ended(
                        (started_at, sent),
                        ModelCallOutcome::Replied,
                        Some(&reply),
                        (reply.usage, most),
                    ),
                    Some(&reply),
                )?;
                *usage = joined_model_usage(*usage, reply.usage);
                return Ok(reply);
            }
            Err(RuntimeError::ModelUnavailable {
                detail,
                retry_after,
            }) => {
                executor.model_called(
                    meter.ended(
                        (started_at, sent),
                        ModelCallOutcome::Unavailable {
                            detail: detail.clone(),
                        },
                        None,
                        (None, most),
                    ),
                    None,
                )?;
                *usage = None;
                if retried >= limits.retries {
                    return Err(TurnStop::Unavailable(format!(
                        "{detail}, on each of {} attempts",
                        retried + 1
                    )));
                }
                let backoff = FIRST_RETRY_WAIT.saturating_mul(1_u32 << retried.min(16));
                wait.wait(retry_after.unwrap_or(backoff).min(MAX_RETRY_WAIT));
                retried += 1;
            }
            Err(RuntimeError::ModelReplyCut {
                output_cap,
                input_tokens,
                output_tokens,
            }) => {
                let used = input_tokens
                    .zip(output_tokens)
                    .map(|(input_tokens, output_tokens)| CallUsage {
                        input_tokens,
                        output_tokens,
                        cached_input_tokens: 0,
                    });
                executor.model_called(
                    meter.ended(
                        (started_at, sent),
                        ModelCallOutcome::Cut { output_cap },
                        None,
                        (used, most),
                    ),
                    None,
                )?;
                *usage = joined_model_usage(*usage, used);
                if output_cap >= limits.max_output_tokens {
                    return Err(TurnStop::Provider(Some(format!(
                        "its reply was cut at {output_cap} tokens, the most agent.max_output_tokens gives it"
                    ))));
                }
                ask.output_tokens = output_cap.saturating_mul(2).min(limits.max_output_tokens);
            }
            Err(error) => {
                let detail = match error {
                    RuntimeError::ModelProvider { detail } => Some(detail),
                    _ => None,
                };
                executor.model_called(
                    meter.ended(
                        (started_at, sent),
                        ModelCallOutcome::Failed {
                            detail: detail.clone(),
                        },
                        None,
                        (None, most),
                    ),
                    None,
                )?;
                *usage = None;
                return Err(TurnStop::Provider(detail));
            }
        }
    }
}

/// The loop's accounting so far.
fn telemetry(
    rounds: u32,
    model_calls: u64,
    usage: Option<CallUsage>,
    tool_calls: u32,
    tools: Vec<String>,
    tool_executions: Vec<AgentToolExecutionTrace>,
) -> AgentExecutionTelemetry {
    AgentExecutionTelemetry {
        rounds: Some(u64::from(rounds)),
        model_calls: Some(model_calls),
        input_tokens: usage.map(|usage| usage.input_tokens),
        output_tokens: usage.map(|usage| usage.output_tokens),
        tool_calls: Some(u64::from(tool_calls)),
        tools: Some(tools),
        tool_executions: Some(tool_executions),
    }
}

/// Run the bounded tool-use loop. Earlier rounds can call tools or finish.
/// The last round accepts only the result because no round remains to use
/// another tool's reply. A call waiting on a human pauses the pass.
// Function rationale: this is one bounded round loop whose
// turn sequencing (model call, fail-closed checks, per-tool execution, transcript
// append, telemetry accumulation) must stay linear to remain auditable.
pub fn run_agent_loop<M, T>(
    config: &AgentLoopConfig,
    model: &M,
    executor: &mut T,
    mut transcript: Vec<AgentTurn>,
) -> Result<AgentLoopEnd, AgentLoopFailure>
where
    M: ModelCaller + ?Sized,
    T: ToolExecutor + ?Sized,
{
    // The system's text is the turn's brief, which holds runx's own rule
    // (`projection::brief`); system turns join as one, first.
    let mut instructions = Vec::new();
    transcript.retain(|turn| match turn {
        AgentTurn::System(text) => {
            instructions.push(text.clone());
            false
        }
        _ => true,
    });
    if !instructions.is_empty() {
        transcript.insert(0, AgentTurn::System(instructions.join("\n\n")));
    }
    // A manual the pass loads joins its instructions, and is counted there.
    let mut parts = config.prompt;
    let (mut model_calls, mut usage) = executor.prior_model_usage();
    let mut tool_calls: u32 = 0;
    let mut tools: Vec<String> = Vec::new();
    let mut tool_executions: Vec<AgentToolExecutionTrace> = Vec::new();
    let mut seen_tool_call_ids = BTreeSet::new();
    // The answers that failed the output contract this pass, each by digest.
    let mut failed_answers = BTreeSet::new();
    // Whether the model has been told its reply called nothing.
    let mut corrected = false;
    // The server's count of the last request it answered, and its bytes.
    let mut counted = config.counted;

    let mut round = 0_u32;
    while config.max_rounds.is_none_or(|most| round < most) {
        round += 1;
        let last = config.max_rounds == Some(round);
        let current_tools = executor.tools().clone();
        let offered = if last {
            let final_tools = current_tools.filtered(|name| is_completion(config, executor, name));
            if round > 1 {
                transcript.push(AgentTurn::User(
                    "Your work rounds are over: submit the final answer now, from what the recorded calls returned. If it is incomplete, say what was done and what wasn't; never give a result no call returned.".to_owned(),
                ));
            }
            final_tools
        } else {
            current_tools
        };
        let completion_required = last
            || matches!(offered.definitions(), [tool] if tool.name == config.final_result_tool);
        let ask = ModelAsk {
            output_tokens: config.limits.output_tokens,
            required_tool: (completion_required && executor.forward_tool().is_none())
                .then(|| config.final_result_tool.clone()),
        };
        let meter = Meter {
            model: &config.model,
            round,
            rounds: config.max_rounds,
            pricing: config.pricing,
            parts,
        };
        // Words complete the turn through its completion wherever that's
        // offered, turn_forward beside it or not: a turn offers forwarding
        // only beside its completion, never in its place.
        let completion = Some(config.final_result_tool.as_str());
        let reply = match next_reply_resilient(
            (model, executor),
            (&offered, completion),
            (&mut transcript, &mut corrected),
            (
                config.max_empty_turn_resamples,
                &config.limits,
                &config.wait,
            ),
            &ask,
            (&mut model_calls, &mut usage),
            (&meter, config.window, &mut counted),
        ) {
            Ok(reply) => reply,
            Err(TurnStop::ModelWindow { reason, next }) => {
                return Err(AgentLoopFailure::new(
                    AgentLoopFailureReason::ModelWindow,
                    reason,
                    telemetry(
                        round,
                        model_calls,
                        usage,
                        tool_calls,
                        tools,
                        tool_executions,
                    ),
                )
                .next(next));
            }
            Err(TurnStop::OverLimit(reason)) => {
                return Err(AgentLoopFailure::new(
                    AgentLoopFailureReason::CostLimitExceeded,
                    format!(
                        "its next call to its model could cost more than the run has left: {reason}"
                    ),
                    telemetry(
                        round,
                        model_calls,
                        usage,
                        tool_calls,
                        tools,
                        tool_executions,
                    ),
                ));
            }
            Err(TurnStop::NotRecorded) => {
                return Err(AgentLoopFailure::new(
                    AgentLoopFailureReason::NotRecorded,
                    "runx couldn't record or hold a call to its model",
                    telemetry(
                        round,
                        model_calls,
                        usage,
                        tool_calls,
                        tools,
                        tool_executions,
                    ),
                ));
            }
            Err(TurnStop::Unavailable(detail)) => {
                return Err(AgentLoopFailure::new(
                    AgentLoopFailureReason::ProviderUnavailable,
                    format!("its model was unavailable: {detail}"),
                    telemetry(
                        round,
                        model_calls,
                        usage,
                        tool_calls,
                        tools,
                        tool_executions,
                    ),
                ));
            }
            Err(TurnStop::Provider(detail)) => {
                return Err(AgentLoopFailure::new(
                    AgentLoopFailureReason::ProviderFailed,
                    detail.map_or_else(
                        || "its model's provider request failed".to_owned(),
                        |detail| format!("its model's provider request failed: {detail}"),
                    ),
                    telemetry(
                        round,
                        model_calls,
                        usage,
                        tool_calls,
                        tools,
                        tool_executions,
                    ),
                ));
            }
            Err(TurnStop::EmptyTurns) => {
                return Err(AgentLoopFailure::new(
                    AgentLoopFailureReason::EmptyTurnBudgetExhausted,
                    format!(
                        "its model called no tool in {} attempts",
                        config.max_empty_turn_resamples + 1
                    ),
                    telemetry(
                        round,
                        model_calls,
                        usage,
                        tool_calls,
                        tools,
                        tool_executions,
                    ),
                ));
            }
        };
        if reply.schema_response {
            let mixed = !reply.tool_uses.is_empty();
            let declared = offered
                .definitions()
                .iter()
                .find(|tool| tool.name == config.final_result_tool);
            let submitted = reply
                .text
                .as_deref()
                .and_then(|text| serde_json::from_str::<JsonValue>(text).ok())
                .filter(|value| matches!(value, JsonValue::Object(_)))
                .map(|value| match declared {
                    Some(tool) => in_schema_order(value, &tool.input_schema),
                    None => value,
                });
            transcript.push(AgentTurn::Assistant(Box::new(reply)));
            if mixed || ask.required_tool.as_ref() != Some(&config.final_result_tool) {
                return Err(AgentLoopFailure::new(
                    AgentLoopFailureReason::ProviderFailed,
                    "its provider returned a schema response outside a final-only turn",
                    telemetry(
                        round,
                        model_calls,
                        usage,
                        tool_calls,
                        tools,
                        tool_executions,
                    ),
                ));
            }
            let checked = match submitted {
                Some(value) => {
                    check_completion(config, executor, &config.final_result_tool, &value)
                }
                None => Err(CompletionRejection {
                    kind: "completion_source_refused",
                    rule: None,
                    message: "Submit one JSON object matching the response schema.".to_owned(),
                    failed: None,
                }),
            };
            match checked {
                Ok(value) => {
                    return Ok(AgentLoopEnd {
                        answer: Some(value),
                        telemetry: telemetry(
                            round,
                            model_calls,
                            usage,
                            tool_calls,
                            tools,
                            tool_executions,
                        ),
                    });
                }
                Err(rejection) => {
                    if rejection.resubmitted(&mut failed_answers) {
                        return Err(AgentLoopFailure::new(
                            AgentLoopFailureReason::AnswerResubmitted,
                            rejection.resubmitted_reason(),
                            telemetry(
                                round,
                                model_calls,
                                usage,
                                tool_calls,
                                tools,
                                tool_executions,
                            ),
                        ));
                    }
                    transcript.push(AgentTurn::User(rejection.message));
                    continue;
                }
            }
        }
        let uses = reply.tool_uses.clone();
        let mut round_ids = BTreeSet::new();
        // A call the provider's protocol can't be answered on, with no id, an
        // id already used, or input that isn't an object, ends the run.
        let malformed = uses.iter().any(|use_| {
            use_.id.trim().is_empty()
                || !matches!(&use_.input, JsonValue::Object(_))
                || !round_ids.insert(use_.id.as_str())
                || seen_tool_call_ids.contains(&use_.id)
        });
        if malformed {
            return Err(AgentLoopFailure::new(
                AgentLoopFailureReason::ToolExecutionFailed,
                "its model sent an invalid batch of tool calls",
                telemetry(
                    round,
                    model_calls,
                    usage,
                    tool_calls,
                    tools,
                    tool_executions,
                ),
            ));
        }
        seen_tool_call_ids.extend(round_ids.into_iter().map(str::to_owned));
        transcript.push(AgentTurn::Assistant(Box::new(reply)));
        // The whole batch is admitted before any of it runs, so no call has
        // effects a later call's refusal would strand. A batch that can't be
        // admitted whole runs nothing: each of its calls is answered with why,
        // and the model sends again.
        let admitted = match admit_batch(config, executor, &uses, completion_required) {
            Ok(admitted) => admitted,
            Err(refusal) => {
                if refusal.unrecognized {
                    tool_calls = tool_calls.saturating_add(1);
                    if !tools.iter().any(|name| name == UNRECOGNIZED_MODEL_TOOL) {
                        tools.push(UNRECOGNIZED_MODEL_TOOL.to_owned());
                    }
                    tool_executions.push(AgentToolExecutionTrace {
                        tool: UNRECOGNIZED_MODEL_TOOL.to_owned(),
                        status: "failure".to_owned(),
                        receipt_id: None,
                        resolution_kind: None,
                        rule: None,
                    });
                }
                transcript.push(AgentTurn::ToolResults(
                    uses.iter()
                        .map(|use_| AgentToolResult {
                            tool_use_id: use_.id.clone(),
                            content: refusal.reason.clone(),
                            is_error: true,
                        })
                        .collect(),
                ));
                continue;
            }
        };
        let admitted_names = admitted.into_iter();

        let mut results = Vec::with_capacity(uses.len());
        let mut guidance = Vec::new();
        for (use_, admitted_name) in uses.iter().zip(admitted_names) {
            if is_completion(config, executor, &use_.name) {
                let value = match check_completion(config, executor, &use_.name, &use_.input) {
                    Ok(value) => value,
                    Err(rejection) => {
                        let resubmitted = rejection
                            .resubmitted(&mut failed_answers)
                            .then(|| rejection.resubmitted_reason());
                        tool_executions.push(AgentToolExecutionTrace {
                            tool: use_.name.clone(),
                            status: "failure".to_owned(),
                            receipt_id: None,
                            resolution_kind: Some(rejection.kind.to_owned()),
                            rule: rejection.rule,
                        });
                        if let Some(reason) = resubmitted {
                            return Err(AgentLoopFailure::new(
                                AgentLoopFailureReason::AnswerResubmitted,
                                reason,
                                telemetry(
                                    round,
                                    model_calls,
                                    usage,
                                    tool_calls,
                                    tools,
                                    tool_executions,
                                ),
                            ));
                        }
                        results.push(AgentToolResult {
                            tool_use_id: use_.id.clone(),
                            content: rejection.message,
                            is_error: true,
                        });
                        continue;
                    }
                };
                return Ok(AgentLoopEnd {
                    answer: Some(value),
                    telemetry: telemetry(
                        round,
                        model_calls,
                        usage,
                        tool_calls,
                        tools,
                        tool_executions,
                    ),
                });
            }

            tool_calls = tool_calls.saturating_add(1);
            let tool_name = admitted_name;
            if !tools.iter().any(|name| name == &tool_name) {
                tools.push(tool_name.clone());
            }

            let (content, is_error) = match executor.execute(&tool_name, &use_.id, &use_.input) {
                Ok(ToolOutcome::Result {
                    content,
                    is_error,
                    guidance: brought,
                }) => {
                    guidance.extend(brought);
                    (content, is_error)
                }
                Ok(ToolOutcome::Paused) => {
                    tool_executions.push(AgentToolExecutionTrace {
                        tool: tool_name,
                        status: "pending".to_owned(),
                        receipt_id: None,
                        resolution_kind: None,
                        rule: None,
                    });
                    return Ok(AgentLoopEnd {
                        answer: None,
                        telemetry: telemetry(
                            round,
                            model_calls,
                            usage,
                            tool_calls,
                            tools,
                            tool_executions,
                        ),
                    });
                }
                Err(_) => {
                    tool_executions.push(AgentToolExecutionTrace {
                        tool: tool_name.clone(),
                        status: "failure".to_owned(),
                        receipt_id: None,
                        resolution_kind: None,
                        rule: None,
                    });
                    return Err(AgentLoopFailure::new(
                        AgentLoopFailureReason::ToolExecutionFailed,
                        "a tool it called failed",
                        telemetry(
                            round,
                            model_calls,
                            usage,
                            tool_calls,
                            tools,
                            tool_executions,
                        ),
                    ));
                }
            };
            tool_executions.push(AgentToolExecutionTrace {
                tool: tool_name,
                status: (if is_error { "failure" } else { "success" }).to_owned(),
                receipt_id: None,
                resolution_kind: None,
                rule: None,
            });
            results.push(AgentToolResult {
                tool_use_id: use_.id.clone(),
                content,
                is_error,
            });
        }
        transcript.push(AgentTurn::ToolResults(results));
        if let Some(AgentTurn::System(instructions)) = transcript.first_mut() {
            for manual in guidance {
                instructions.push_str("\n\n");
                instructions.push_str(&manual);
                parts.manuals = parts
                    .manuals
                    .saturating_add(u64::try_from(manual.len() + 2).unwrap_or(u64::MAX));
            }
        }
    }

    // Only a turn its run or operator limited reaches here: one that isn't
    // goes on until it answers, fails or is stopped.
    let mut reason = format!(
        "it used its {round} rounds without submitting a result through {}",
        config.final_result_tool
    );
    // A rejected answer is not an absent answer. Keep its existing safe
    // schema rule in the failure that the run and reflection will read.
    if let Some(rule) = tool_executions
        .iter()
        .rev()
        .find(|call| call.resolution_kind.as_deref() == Some("output_contract_failed"))
        .and_then(|call| call.rule.as_deref())
    {
        reason = format!(
            "it made {round} rounds of calls without a valid answer; its last answer failed the output contract at {rule}"
        );
    }
    Err(AgentLoopFailure::new(
        AgentLoopFailureReason::RoundBudgetExhausted,
        reason,
        telemetry(
            round,
            model_calls,
            usage,
            tool_calls,
            tools,
            tool_executions,
        ),
    ))
}

/// Why a batch can't be admitted whole, as each of its calls is answered.
/// The most of a name the turn doesn't offer that's said back to its model.
const SAID_BACK_NAME: usize = 64;

struct BatchRefusal {
    reason: String,
    /// Whether it names a tool the turn doesn't offer.
    unrecognized: bool,
}

fn is_completion<T: ToolExecutor + ?Sized>(
    config: &AgentLoopConfig,
    executor: &T,
    tool: &str,
) -> bool {
    tool == config.final_result_tool || executor.forward_tool() == Some(tool)
}

/// The tool each call of `uses` runs, or why the batch runs nothing: the
/// final result goes on its own, after the calls it depends on have
/// returned, and every call names a tool the turn offers.
fn admit_batch<T: ToolExecutor + ?Sized>(
    config: &AgentLoopConfig,
    executor: &T,
    uses: &[AgentToolUse],
    completion_required: bool,
) -> Result<Vec<String>, BatchRefusal> {
    if completion_required
        && uses
            .iter()
            .any(|use_| !is_completion(config, executor, &use_.name))
    {
        return Err(BatchRefusal {
            reason: format!(
                "This round only accepts {}. Nothing in this batch ran.",
                executor.forward_tool().map_or_else(
                    || config.final_result_tool.clone(),
                    |forward| format!("{} or {forward}", config.final_result_tool),
                )
            ),
            unrecognized: false,
        });
    }
    if uses.len() > 1
        && uses
            .iter()
            .any(|use_| is_completion(config, executor, &use_.name))
    {
        return Err(BatchRefusal {
            reason: format!(
                "{} is sent on its own, after the calls it depends on have returned. Nothing in this batch ran.",
                config.final_result_tool
            ),
            unrecognized: false,
        });
    }
    let mut admitted = Vec::with_capacity(uses.len());
    let mut unknown = Vec::new();
    for use_ in uses {
        if is_completion(config, executor, &use_.name) {
            admitted.push(use_.name.clone());
        } else if let Some(name) = executor.admitted_tool_name(&use_.name) {
            admitted.push(name);
        } else {
            // It's told the name it wrote, never the sentinel that stands
            // for it.
            let name = use_.sent.as_deref().unwrap_or(use_.name.as_str());
            unknown.push(name.chars().take(SAID_BACK_NAME).collect::<String>());
        }
    }
    if unknown.is_empty() {
        return Ok(admitted);
    }
    Err(BatchRefusal {
        reason: format!(
            "This turn offers no tool named {}. Nothing in this batch ran.",
            unknown.join(", ")
        ),
        unrecognized: true,
    })
}

/// Why a completion names nothing it can be resolved to: what its model is
/// told, and, where the same completion would be refused again as things
/// stand, what it is then, so a model that submits it again ends its turn as
/// one that resubmits an answer the output contract failed.
#[derive(Debug)]
pub struct Unresolved {
    pub message: String,
    pub again: Option<String>,
}

impl From<String> for Unresolved {
    fn from(message: String) -> Self {
        Self {
            message,
            again: None,
        }
    }
}

struct CompletionRejection {
    kind: &'static str,
    rule: Option<String>,
    message: String,
    /// The digest of an answer that failed the output contract. The check
    /// is a function of the answer alone, so the same answer fails it again
    /// whatever its model did between; an answer refused for any other
    /// reason may pass later, and has none.
    failed: Option<String>,
}

impl CompletionRejection {
    /// Whether this answer already failed the output contract in this pass,
    /// keeping it as failed when it hadn't.
    fn resubmitted(&self, failed: &mut BTreeSet<String>) -> bool {
        self.failed
            .as_ref()
            .is_some_and(|digest| !failed.insert(digest.clone()))
    }

    /// Why the turn ends on an answer submitted again, by the contract's own
    /// rule and never the answer's words.
    fn resubmitted_reason(&self) -> String {
        match &self.rule {
            Some(rule) => format!(
                "its model submitted again an answer that had failed the output contract at {rule}"
            ),
            None => {
                "its model submitted again an answer that had failed the output contract".to_owned()
            }
        }
    }
}

/// Put each call of `reply` in the order its tool's schema declares its
/// fields in. A provider may hand a call's arguments back in any order, and
/// what a model called or answered is recorded, and read by every step after
/// it, in the order its schema was written in.
fn in_declared_order(reply: &mut ModelReply, tools: &AgentToolNameMap) {
    for use_ in &mut reply.tool_uses {
        let Some(tool) = tools
            .definitions()
            .iter()
            .find(|tool| tool.name == use_.name)
        else {
            continue;
        };
        let input = std::mem::replace(&mut use_.input, JsonValue::Null);
        use_.input = in_schema_order(input, &tool.input_schema);
    }
}

/// `value` with each object's fields in the order `schema` names them, at
/// every depth. An object's fields are named by each schema that stands where
/// it does: the one there, then each it holds in `allOf`, `anyOf`, `oneOf`,
/// `then` and `else` and the one a local `$ref` points to, whichever branch
/// the value takes. A field goes where the first to name it puts it, and one
/// none names follows those named, as it came. A field's value is put in order
/// by what each of them says of it, and an array's items by each one's `items`.
fn in_schema_order(value: JsonValue, schema: &JsonValue) -> JsonValue {
    put_in_order(value, &[schema], schema)
}

/// `value` put in order by `schemas`, which stand where it does in `root`.
fn put_in_order<'a>(value: JsonValue, schemas: &[&'a JsonValue], root: &'a JsonValue) -> JsonValue {
    let mut standing = Vec::new();
    for schema in schemas {
        stand_with(schema, root, &mut standing);
    }
    if standing.is_empty() {
        return value;
    }
    match value {
        JsonValue::Object(fields) => JsonValue::Object(fields_in_order(fields, &standing, root)),
        JsonValue::Array(items) => {
            let item = standing
                .iter()
                .filter_map(|schema| schema.get("items"))
                .collect::<Vec<_>>();
            JsonValue::Array(
                items
                    .into_iter()
                    .map(|value| put_in_order(value, &item, root))
                    .collect(),
            )
        }
        value => value,
    }
}

/// Add to `standing` each schema that stands where `schema` does: it, then
/// each it holds in `allOf`, `anyOf`, `oneOf`, `then` and `else` and the one a
/// local `$ref` points to in `root`, in the order they come. Each is added
/// once, so a reference that recurses ends.
fn stand_with<'a>(schema: &'a JsonValue, root: &'a JsonValue, standing: &mut Vec<&'a JsonObject>) {
    let Some(object) = schema.as_object() else {
        return;
    };
    if standing.iter().any(|stood| std::ptr::eq(*stood, object)) {
        return;
    }
    standing.push(object);
    for (keyword, held) in object {
        match keyword.as_str() {
            "allOf" | "anyOf" | "oneOf" => {
                for branch in held.as_array().into_iter().flatten() {
                    stand_with(branch, root, standing);
                }
            }
            "then" | "else" => stand_with(held, root, standing),
            "$ref" => {
                if let Some(target) = held
                    .as_str()
                    .and_then(|reference| reference.strip_prefix('#'))
                    .and_then(|pointer| root.pointer(pointer))
                {
                    stand_with(target, root, standing);
                }
            }
            _ => {}
        }
    }
}

/// `fields` in the order `standing` names them, each one's value put in order
/// by what they say of it.
fn fields_in_order<'a>(
    mut fields: JsonObject,
    standing: &[&'a JsonObject],
    root: &'a JsonValue,
) -> JsonObject {
    let mut ordered = JsonObject::with_capacity(fields.len());
    let named = standing
        .iter()
        .filter_map(|schema| schema.get("properties").and_then(JsonValue::as_object))
        .flat_map(|properties| properties.keys());
    for name in named {
        if let Some(field) = fields.shift_remove(name) {
            ordered.insert(
                name.clone(),
                put_in_order(field, &said_of(name, standing), root),
            );
        }
    }
    for (name, field) in fields {
        let field = put_in_order(field, &said_of(&name, standing), root);
        ordered.insert(name, field);
    }
    ordered
}

/// What `standing` says of the field `name`: each one's property for it, or
/// else its `additionalProperties`, where it has no `patternProperties` that
/// might name the field instead.
fn said_of<'a>(name: &str, standing: &[&'a JsonObject]) -> Vec<&'a JsonValue> {
    standing
        .iter()
        .filter_map(|schema| {
            let own = schema
                .get("properties")
                .and_then(JsonValue::as_object)
                .and_then(|properties| properties.get(name));
            match own {
                Some(own) => Some(own),
                None if schema.contains_key("patternProperties") => None,
                None => schema.get("additionalProperties"),
            }
        })
        .collect()
}

/// Resolve the submitted value and apply the same contract in either wire format.
fn check_completion<T: ToolExecutor + ?Sized>(
    config: &AgentLoopConfig,
    executor: &mut T,
    name: &str,
    input: &JsonValue,
) -> Result<JsonValue, CompletionRejection> {
    let value = executor
        .complete(name, input)
        .map_err(|unresolved| CompletionRejection {
            kind: "completion_source_refused",
            rule: None,
            message: unresolved.message,
            failed: unresolved.again,
        })?;
    validate_final_result(config, &value).map_err(|error| CompletionRejection {
        kind: "output_contract_failed",
        rule: error.rule().map(str::to_owned),
        // Every field it lacks, so one correction can make it whole.
        message: error.lacking().iter().fold(
            format!("Final result does not match the declared output contract at {error}"),
            |message, other| format!("{message}; and at {other}"),
        ) + ".",
        // Its canonical bytes: the same value is the same failure whatever
        // order it was written in.
        failed: runx_contracts::canonical_digest(&value).ok(),
    })?;
    Ok(value)
}

fn validate_final_result(
    config: &AgentLoopConfig,
    value: &JsonValue,
) -> Result<(), OutputValidationError> {
    let Some(schema) = config.final_result_schema.as_ref() else {
        return validate_output_value(config.final_result_output.as_ref(), value);
    };
    runx_contracts::validate_output_schema_value(schema, value)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use runx_contracts::{JsonObject, JsonValue, OutputField};

    /// What a pass's record states it used, as its receipt holds it.
    fn usage_record(telemetry: &AgentExecutionTelemetry) -> JsonObject {
        match JsonValue::from_serialize(&telemetry.usage()) {
            Ok(JsonValue::Object(usage)) => usage,
            _ => JsonObject::new(),
        }
    }

    /// A provider hands a call's arguments back in any order. What the model
    /// answered is held in the order its schema names it, at every depth and
    /// through every schema that stands at a value, so the step after it
    /// reads it as its skill wrote it.
    #[test]
    fn a_reply_is_held_in_the_order_its_schema_declares() -> Result<(), serde_json::Error> {
        let schema: JsonValue = serde_json::from_value(serde_json::json!({
            "type": "object",
            "properties": {
                "asks": {"type": "array", "items": {"type": "object", "properties": {
                    "quote": {"type": "string"},
                    "answered_by": {"type": "array", "items": {"type": "integer"}},
                    "calls_for": {"type": ["string", "null"]},
                }}},
                "by_name": {"type": "object", "additionalProperties": {"type": "object", "properties": {
                    "first": {"type": "string"},
                    "second": {"type": "string"},
                }}},
                "impact": {"oneOf": [
                    {"type": "object", "properties": {"status": {"const": "unknown"}}},
                    {"type": "object", "properties": {
                        "status": {"const": "known"},
                        "statement": {"type": "string"},
                        "scope": {"type": "string"},
                    }},
                ]},
                "current": {"anyOf": [
                    {"type": "object", "properties": {"schema": {"type": "string"}, "ref": {"type": "string"}}},
                    {"type": "null"},
                ]},
                "pair": {"allOf": [
                    {"properties": {"left": {"type": "string"}}},
                    {"properties": {"right": {"type": "string"}}},
                ]},
                "tree": {"$ref": "#/$defs/Node"},
                "again": {"$ref": "#/$defs/Again"},
                "open": {"type": "object"},
            },
            "$defs": {
                "Node": {"type": "object", "properties": {
                    "name": {"type": "string"},
                    "children": {"type": "array", "items": {"$ref": "#/$defs/Node"}},
                }},
                "Again": {"allOf": [{"$ref": "#/$defs/Again"}]},
            },
        }))?;
        let came: JsonValue = serde_json::from_str(
            r#"{"extra":1,"open":{"z":1,"a":2},"again":{"b":1,"a":2},"tree":{"children":[{"children":[],"name":"leaf"}],"name":"root"},"pair":{"right":"r","left":"l"},"current":{"ref":"r","schema":"s"},"impact":{"scope":"s","statement":"t","status":"known"},"by_name":{"k":{"second":"b","first":"a"}},"asks":[{"calls_for":null,"answered_by":[2,1],"quote":"q","more":true}]}"#,
        )?;
        assert_eq!(
            serde_json::to_string(&in_schema_order(came, &schema))?,
            r#"{"asks":[{"quote":"q","answered_by":[2,1],"calls_for":null,"more":true}],"by_name":{"k":{"first":"a","second":"b"}},"impact":{"status":"known","statement":"t","scope":"s"},"current":{"schema":"s","ref":"r"},"pair":{"left":"l","right":"r"},"tree":{"name":"root","children":[{"name":"leaf","children":[]}]},"again":{"b":1,"a":2},"open":{"z":1,"a":2},"extra":1}"#
        );
        Ok(())
    }

    #[test]
    fn exact_output_contract_error_identifies_nested_field() -> Result<(), String> {
        let config = AgentLoopConfig {
            model: "fixture-model".to_owned(),
            pricing: None,
            max_rounds: Some(1),
            limits: DriveLimits::default(),
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: 0,
            prompt: PromptParts::default(),
            final_result_tool: FINAL.to_owned(),
            final_result_output: None,
            final_result_schema: Some(
                serde_json::from_value(serde_json::json!({
                    "type":"object",
                    "properties": {"change_set": {
                        "type":"object",
                        "required":["severity"],
                        "properties":{"severity":{"type":"string"}}
                    }}
                }))
                .map_err(|error| error.to_string())?,
            ),
            window: None,
            counted: None,
        };
        let error = validate_final_result(
            &config,
            &serde_json::from_value(serde_json::json!({"change_set":{}}))
                .map_err(|error| error.to_string())?,
        )
        .err()
        .ok_or("missing nested field must fail")?;
        assert!(
            error
                .to_string()
                .starts_with("$.change_set.severity: \"severity\" is a required property")
        );
        assert_eq!(
            error.rule(),
            Some("/properties/change_set/required/severity")
        );
        Ok(())
    }

    const FINAL: &str = "runx_final_result";

    fn tool_result(content: &str) -> ToolOutcome {
        ToolOutcome::Result {
            content: content.to_owned(),
            is_error: false,
            guidance: None,
        }
    }

    /// The tool names of a fake executor, which admits by name alone.
    static NO_TOOLS: std::sync::LazyLock<AgentToolNameMap> =
        std::sync::LazyLock::new(AgentToolNameMap::default);

    fn done_payload() -> JsonValue {
        JsonValue::Object(JsonObject::from([(
            "status".to_owned(),
            JsonValue::String("done".to_owned()),
        )]))
    }

    /// A call costs what its provider counted; one that replied and counted
    /// nothing is taken at its most, as the run's limit holds it; one that
    /// got no reply costs nothing, so an outage's retries spend no budget.
    #[test]
    fn a_model_call_costs_what_was_counted_and_nothing_without_a_reply() {
        use runx_contracts::ModelCallOutcome;
        let meter = Meter {
            model: "fixture-model",
            round: 1,
            rounds: Some(1),
            pricing: Some(Pricing {
                input: 1_000_000,
                output: 2_000_000,
                cached_input: 1_000_000,
            }),
            parts: PromptParts::default(),
        };
        let counted = CallUsage {
            input_tokens: 100,
            output_tokens: 10,
            cached_input_tokens: 0,
        };
        let replied = |usage| {
            meter.ended(
                ("t".to_owned(), runx_contracts::ModelCallSent::default()),
                ModelCallOutcome::Replied,
                None,
                (usage, Some(500)),
            )
        };
        let call = replied(Some(counted));
        assert_eq!((call.cost_micro_usd, call.cost_is_most), (Some(120), false));
        let call = replied(None);
        assert_eq!((call.cost_micro_usd, call.cost_is_most), (Some(500), true));
        let call = meter.ended(
            ("t".to_owned(), runx_contracts::ModelCallSent::default()),
            ModelCallOutcome::Unavailable {
                detail: "down".to_owned(),
            },
            None,
            (None, Some(500)),
        );
        assert_eq!((call.cost_micro_usd, call.cost_is_most), (Some(0), false));
    }

    /// A reply that reports no usage, as a fake's replies are.
    fn unmetered(tool_uses: Vec<AgentToolUse>) -> ModelReply {
        ModelReply {
            replay: None,
            tool_uses,
            ..ModelReply::default()
        }
    }

    struct OneBatch(Vec<AgentToolUse>);

    impl ModelCaller for OneBatch {
        fn reply(
            &self,
            _tools: &AgentToolNameMap,
            _transcript: &[AgentTurn],
            _ask: &ModelAsk,
        ) -> Result<ModelReply, RuntimeError> {
            Ok(unmetered(self.0.clone()))
        }
    }

    struct CountingExecutor(Cell<u32>);

    impl ToolExecutor for CountingExecutor {
        fn model_calling(&mut self, _: Option<u64>) -> Result<(), ModelMeterError> {
            Ok(())
        }

        fn model_called(
            &mut self,
            _: runx_contracts::ModelCall,
            _: Option<&ModelReply>,
        ) -> Result<(), ModelMeterError> {
            Ok(())
        }

        fn tools(&self) -> &AgentToolNameMap {
            &NO_TOOLS
        }

        fn admitted_tool_name(&self, tool: &str) -> Option<String> {
            (tool == "noop").then(|| tool.to_owned())
        }

        fn execute(
            &mut self,
            _tool: &str,
            _id: &str,
            _input: &JsonValue,
        ) -> Result<ToolOutcome, RuntimeError> {
            self.0.set(self.0.get() + 1);
            Ok(tool_result("ok"))
        }
    }

    /// A call the provider's protocol can't be answered on ends the run, and
    /// nothing in its batch runs.
    #[test]
    fn malformed_and_duplicate_call_batches_never_execute_any_tool() -> Result<(), String> {
        let valid = AgentToolUse {
            id: "call-1".to_owned(),
            name: "noop".to_owned(),
            input: JsonValue::Object(Default::default()),
            sent: None,
        };
        let config = AgentLoopConfig {
            model: "fixture-model".to_owned(),
            pricing: None,
            max_rounds: Some(2),
            limits: DriveLimits::default(),
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: 0,
            prompt: PromptParts::default(),
            final_result_tool: FINAL.to_owned(),
            final_result_output: None,
            final_result_schema: None,
            window: None,
            counted: None,
        };
        let cases = [
            vec![valid.clone(), valid.clone()],
            vec![AgentToolUse {
                input: JsonValue::Null,
                ..valid.clone()
            }],
            vec![AgentToolUse {
                id: String::new(),
                ..valid
            }],
        ];
        for calls in cases {
            let mut executor = CountingExecutor(Cell::new(0));
            let error = run_agent_loop(
                &config,
                &OneBatch(calls),
                &mut executor,
                vec![AgentTurn::User("go".to_owned())],
            )
            .err()
            .ok_or_else(|| "invalid batch must be refused".to_owned())?;
            assert_eq!(error.reason(), AgentLoopFailureReason::ToolExecutionFailed);
            assert_eq!(executor.0.get(), 0);
        }
        Ok(())
    }

    /// What a pass that replays its model's replies does: each reply taken
    /// in order, the calls each made, by id, and what the model was asked.
    struct Replaying {
        replies: std::collections::VecDeque<ModelReply>,
        made: Vec<String>,
        recorded: u32,
    }

    impl ToolExecutor for Replaying {
        fn model_calling(&mut self, _: Option<u64>) -> Result<(), ModelMeterError> {
            Ok(())
        }

        fn model_called(
            &mut self,
            _: runx_contracts::ModelCall,
            _: Option<&ModelReply>,
        ) -> Result<(), ModelMeterError> {
            self.recorded += 1;
            Ok(())
        }

        fn replayed(&mut self) -> Option<ModelReply> {
            self.replies.pop_front()
        }

        fn prior_model_usage(&self) -> (u64, Option<CallUsage>) {
            (
                self.replies.len() as u64,
                self.replies
                    .iter()
                    .try_fold(CallUsage::default(), |sum, reply| {
                        joined_model_usage(Some(sum), reply.usage)
                    }),
            )
        }

        fn tools(&self) -> &AgentToolNameMap {
            &NO_TOOLS
        }

        fn admitted_tool_name(&self, tool: &str) -> Option<String> {
            (tool == "noop").then(|| tool.to_owned())
        }

        fn execute(
            &mut self,
            _tool: &str,
            id: &str,
            _input: &JsonValue,
        ) -> Result<ToolOutcome, RuntimeError> {
            self.made.push(id.to_owned());
            Ok(tool_result("ok"))
        }
    }

    /// Answers only once it reads a call's result, with the final result.
    struct FinishesOnResults(Cell<u32>);

    impl ModelCaller for FinishesOnResults {
        fn reply(
            &self,
            _tools: &AgentToolNameMap,
            transcript: &[AgentTurn],
            _ask: &ModelAsk,
        ) -> Result<ModelReply, RuntimeError> {
            self.0.set(self.0.get() + 1);
            assert!(
                transcript.iter().any(|turn| matches!(turn, AgentTurn::ToolResults(results) if results.iter().any(|result| result.tool_use_id == "call-1"))),
                "the round its model answered is carried into the transcript, never asked again"
            );
            Ok(unmetered(vec![AgentToolUse {
                id: "final-1".to_owned(),
                name: FINAL.to_owned(),
                input: done_payload(),
                sent: None,
            }]))
        }
    }

    /// A pass that goes on from what its model already said takes each
    /// reply as it was given, carries out each of its calls under the id the
    /// model gave it, and asks the model only the round after: the round it
    /// answered is never asked again, so its calls are never chosen twice.
    #[test]
    fn a_pass_going_on_from_its_models_replies_asks_only_the_round_after() -> Result<(), String> {
        let config = AgentLoopConfig {
            model: "fixture-model".to_owned(),
            pricing: None,
            max_rounds: Some(3),
            limits: DriveLimits::default(),
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: 0,
            prompt: PromptParts::default(),
            final_result_tool: FINAL.to_owned(),
            final_result_output: None,
            final_result_schema: None,
            window: None,
            counted: None,
        };
        let mut executor = Replaying {
            replies: [unmetered(vec![AgentToolUse {
                id: "call-1".to_owned(),
                name: "noop".to_owned(),
                input: JsonValue::Object(Default::default()),
                sent: None,
            }])]
            .into(),
            made: Vec::new(),
            recorded: 0,
        };
        let model = FinishesOnResults(Cell::new(0));
        let end = run_agent_loop(
            &config,
            &model,
            &mut executor,
            vec![AgentTurn::User("go".to_owned())],
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(end.answer, Some(done_payload()));
        assert_eq!(
            executor.made,
            ["call-1"],
            "its recorded call is carried out"
        );
        assert_eq!(
            (model.0.get(), executor.recorded),
            (1, 1),
            "only the round after is asked, and only it is recorded"
        );
        Ok(())
    }

    /// Sends `first`, then, once each of its calls is answered with an
    /// error, the final result on its own.
    struct ThenFinal(Vec<AgentToolUse>);

    impl ModelCaller for ThenFinal {
        fn reply(
            &self,
            _tools: &AgentToolNameMap,
            transcript: &[AgentTurn],
            _ask: &ModelAsk,
        ) -> Result<ModelReply, RuntimeError> {
            let answered = transcript.iter().find_map(|turn| match turn {
                AgentTurn::ToolResults(results) => Some(results),
                _ => None,
            });
            let Some(results) = answered else {
                return Ok(unmetered(self.0.clone()));
            };
            assert_eq!(
                results.len(),
                self.0.len(),
                "every call of the batch is answered"
            );
            assert!(
                results.iter().all(|result| result.is_error
                    && result.content.contains("Nothing in this batch ran"))
            );
            Ok(unmetered(vec![AgentToolUse {
                id: "final-alone".to_owned(),
                name: FINAL.to_owned(),
                input: done_payload(),
                sent: None,
            }]))
        }
    }

    /// A batch that can't be admitted whole, one sending the final result
    /// beside other calls or naming a tool the turn doesn't offer, runs none
    /// of its calls; each is answered with why, and the turn goes on.
    #[test]
    fn a_batch_admitted_only_in_part_runs_nothing_and_the_turn_goes_on() -> Result<(), String> {
        let noop = AgentToolUse {
            id: "call-1".to_owned(),
            name: "noop".to_owned(),
            input: JsonValue::Object(Default::default()),
            sent: None,
        };
        let config = AgentLoopConfig {
            model: "fixture-model".to_owned(),
            pricing: None,
            max_rounds: Some(3),
            limits: DriveLimits::default(),
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: 0,
            prompt: PromptParts::default(),
            final_result_tool: FINAL.to_owned(),
            final_result_output: None,
            final_result_schema: None,
            window: None,
            counted: None,
        };
        for batch in [
            vec![
                noop.clone(),
                AgentToolUse {
                    id: "final".to_owned(),
                    name: FINAL.to_owned(),
                    input: done_payload(),
                    sent: None,
                },
            ],
            vec![
                noop.clone(),
                AgentToolUse {
                    id: "unknown".to_owned(),
                    name: "not_offered".to_owned(),
                    input: JsonValue::Object(Default::default()),
                    sent: None,
                },
            ],
        ] {
            let mut executor = CountingExecutor(Cell::new(0));
            let end = run_agent_loop(
                &config,
                &ThenFinal(batch),
                &mut executor,
                vec![AgentTurn::User("go".to_owned())],
            )
            .map_err(|error| error.to_string())?;
            assert_eq!(end.answer, Some(done_payload()));
            assert_eq!(executor.0.get(), 0, "nothing in the refused batch ran");
        }
        Ok(())
    }

    struct OkExecutor;
    impl ToolExecutor for OkExecutor {
        fn model_calling(&mut self, _: Option<u64>) -> Result<(), ModelMeterError> {
            Ok(())
        }

        fn model_called(
            &mut self,
            _: runx_contracts::ModelCall,
            _: Option<&ModelReply>,
        ) -> Result<(), ModelMeterError> {
            Ok(())
        }

        fn tools(&self) -> &AgentToolNameMap {
            &NO_TOOLS
        }

        fn admitted_tool_name(&self, tool: &str) -> Option<String> {
            Some(tool.to_owned())
        }

        fn execute(
            &mut self,
            _tool: &str,
            _id: &str,
            _input: &JsonValue,
        ) -> Result<ToolOutcome, RuntimeError> {
            Ok(tool_result("charged"))
        }
    }

    struct ScriptedModel;
    impl ModelCaller for ScriptedModel {
        fn reply(
            &self,
            _tools: &AgentToolNameMap,
            transcript: &[AgentTurn],
            _ask: &ModelAsk,
        ) -> Result<ModelReply, RuntimeError> {
            // Round 1 has only the user prompt -> call a tool. Once tool results
            // are in the transcript -> finalize.
            let executed = transcript
                .iter()
                .any(|turn| matches!(turn, AgentTurn::ToolResults(_)));
            if executed {
                Ok(unmetered(vec![AgentToolUse {
                    id: "f".to_owned(),
                    name: FINAL.to_owned(),
                    input: done_payload(),
                    sent: None,
                }]))
            } else {
                Ok(unmetered(vec![AgentToolUse {
                    id: "t1".to_owned(),
                    name: "pay".to_owned(),
                    input: JsonValue::Object(Default::default()),
                    sent: None,
                }]))
            }
        }
    }

    #[test]
    fn loop_executes_tool_then_finalizes() {
        let config = AgentLoopConfig {
            model: "fixture-model".to_owned(),
            pricing: None,
            max_rounds: Some(8),
            limits: DriveLimits::default(),
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: 3,
            prompt: PromptParts::default(),
            final_result_tool: FINAL.to_owned(),
            final_result_output: None,
            final_result_schema: None,
            window: None,
            counted: None,
        };
        let result = run_agent_loop(
            &config,
            &ScriptedModel,
            &mut OkExecutor,
            vec![AgentTurn::User("buy a quota".to_owned())],
        );
        assert!(
            matches!(
                &result,
                Ok(end)
                    if end.answer == Some(done_payload())
                    && end.telemetry.tool_calls == Some(1)
                    && end.telemetry.rounds == Some(2)
                    && end.telemetry.model_calls == Some(2)
            ),
            "loop should execute the tool then finalize; got: {result:?}"
        );
    }

    /// A turn nothing limits goes on until it answers: here twelve rounds of
    /// calls, past the eight runx once cut a turn off at, then its answer.
    #[test]
    fn a_turn_nothing_limits_goes_on_until_it_answers() {
        struct Reads(u32);
        impl ModelCaller for Reads {
            fn reply(
                &self,
                _tools: &AgentToolNameMap,
                transcript: &[AgentTurn],
                _ask: &ModelAsk,
            ) -> Result<ModelReply, RuntimeError> {
                let results = transcript
                    .iter()
                    .filter(|turn| matches!(turn, AgentTurn::ToolResults(_)))
                    .count();
                let (id, name, input) = if results < self.0 as usize {
                    (
                        format!("t{results}"),
                        "pay".to_owned(),
                        JsonValue::Object(Default::default()),
                    )
                } else {
                    ("f".to_owned(), FINAL.to_owned(), done_payload())
                };
                Ok(unmetered(vec![AgentToolUse {
                    id,
                    name,
                    input,
                    sent: None,
                }]))
            }
        }
        let config = AgentLoopConfig {
            model: "fixture-model".to_owned(),
            pricing: None,
            max_rounds: None,
            limits: DriveLimits::default(),
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: 3,
            prompt: PromptParts::default(),
            final_result_tool: FINAL.to_owned(),
            final_result_output: None,
            final_result_schema: None,
            window: None,
            counted: None,
        };
        let result = run_agent_loop(
            &config,
            &Reads(12),
            &mut OkExecutor,
            vec![AgentTurn::User("buy a quota".to_owned())],
        );
        assert!(
            matches!(
                &result,
                Ok(end)
                    if end.answer == Some(done_payload())
                    && end.telemetry.tool_calls == Some(12)
                    && end.telemetry.rounds == Some(13)
            ),
            "the turn should go on until it answers; got: {result:?}"
        );
    }

    #[test]
    fn a_call_waiting_on_a_human_ends_the_pass_without_an_answer() -> Result<(), String> {
        struct Waits(u32);
        impl ToolExecutor for Waits {
            fn model_calling(&mut self, _: Option<u64>) -> Result<(), ModelMeterError> {
                Ok(())
            }

            fn model_called(
                &mut self,
                _: runx_contracts::ModelCall,
                _: Option<&ModelReply>,
            ) -> Result<(), ModelMeterError> {
                Ok(())
            }

            fn tools(&self) -> &AgentToolNameMap {
                &NO_TOOLS
            }

            fn admitted_tool_name(&self, tool: &str) -> Option<String> {
                Some(tool.to_owned())
            }

            fn execute(
                &mut self,
                _tool: &str,
                _id: &str,
                _input: &JsonValue,
            ) -> Result<ToolOutcome, RuntimeError> {
                self.0 += 1;
                Ok(ToolOutcome::Paused)
            }
        }
        let config = AgentLoopConfig {
            model: "fixture-model".to_owned(),
            pricing: None,
            max_rounds: Some(8),
            limits: DriveLimits::default(),
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: 0,
            prompt: PromptParts::default(),
            final_result_tool: FINAL.to_owned(),
            final_result_output: None,
            final_result_schema: None,
            window: None,
            counted: None,
        };
        let mut executor = Waits(0);
        let end = run_agent_loop(
            &config,
            &ScriptedModel,
            &mut executor,
            vec![AgentTurn::User("go".to_owned())],
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(end.answer, None);
        assert_eq!(executor.0, 1, "the pass ends at the call that waits");
        assert_eq!(end.telemetry.model_calls, Some(1));
        Ok(())
    }

    #[test]
    fn loop_returns_invalid_final_result_to_model_for_contract_repair() -> Result<(), String> {
        struct BareThenWrapped {
            calls: std::cell::Cell<u32>,
            saw_contract_error: std::cell::Cell<bool>,
        }
        impl ModelCaller for BareThenWrapped {
            fn reply(
                &self,
                _tools: &AgentToolNameMap,
                transcript: &[AgentTurn],
                _ask: &ModelAsk,
            ) -> Result<ModelReply, RuntimeError> {
                let call = self.calls.get();
                self.calls.set(call + 1);
                if call > 0 {
                    self.saw_contract_error.set(transcript.iter().any(|turn| {
                        matches!(turn, AgentTurn::ToolResults(results)
                            if results.iter().any(|result|
                                result.is_error
                                    && result.content.contains("declared output contract")
                                    && result.content.contains("change_draft")
                                    && result.content.contains("required property")))
                    }));
                }
                let draft = JsonValue::Object(JsonObject::from([(
                    "schema".to_owned(),
                    JsonValue::String("runx.skill.change_draft.v1".to_owned()),
                )]));
                let input = if call == 0 {
                    draft
                } else {
                    JsonValue::Object(JsonObject::from([("change_draft".to_owned(), draft)]))
                };
                Ok(unmetered(vec![AgentToolUse {
                    id: format!("final-{call}"),
                    name: FINAL.to_owned(),
                    input,
                    sent: None,
                }]))
            }
        }

        let model = BareThenWrapped {
            calls: std::cell::Cell::new(0),
            saw_contract_error: std::cell::Cell::new(false),
        };
        let config = AgentLoopConfig {
            model: "fixture-model".to_owned(),
            pricing: None,
            max_rounds: Some(2),
            limits: DriveLimits::default(),
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: 0,
            prompt: PromptParts::default(),
            final_result_tool: FINAL.to_owned(),
            final_result_output: Some(runx_contracts::DeclaredOutputs::from([(
                "change_draft".to_owned(),
                OutputField {
                    schema: JsonObject::from([(
                        "type".to_owned(),
                        JsonValue::String("object".to_owned()),
                    )]),
                    optional: false,
                    packet: None,
                },
            )])),
            final_result_schema: None,
            window: None,
            counted: None,
        };
        let resolution = run_agent_loop(
            &config,
            &model,
            &mut OkExecutor,
            vec![AgentTurn::User("design".to_owned())],
        )
        .map_err(|error| error.to_string())?;

        assert!(model.saw_contract_error.get());
        assert_eq!(
            resolution.answer,
            Some(JsonValue::Object(JsonObject::from([(
                "change_draft".to_owned(),
                JsonValue::Object(JsonObject::from([(
                    "schema".to_owned(),
                    JsonValue::String("runx.skill.change_draft.v1".to_owned()),
                )])),
            )])))
        );
        let telemetry = &resolution.telemetry;
        assert_eq!(telemetry.rounds, Some(2));
        let final_attempts = telemetry.tool_executions.as_deref().unwrap_or_default();
        assert!(final_attempts.iter().any(|attempt| {
            attempt.tool == FINAL
                && attempt.status == "failure"
                && attempt.resolution_kind.as_deref() == Some("output_contract_failed")
        }));
        Ok(())
    }

    /// A turn with no round limit still ends: an answer that failed the
    /// output contract fails it again, so its model submitting one a second
    /// time, here after another between, is where the turn stops.
    #[test]
    fn a_model_that_submits_a_failed_answer_again_ends_its_turn() -> Result<(), String> {
        struct TwoWrongAnswers(std::cell::Cell<u32>);
        impl ModelCaller for TwoWrongAnswers {
            fn reply(
                &self,
                _tools: &AgentToolNameMap,
                _transcript: &[AgentTurn],
                _ask: &ModelAsk,
            ) -> Result<ModelReply, RuntimeError> {
                let call = self.0.get();
                self.0.set(call + 1);
                // The same two answers in turn, neither with the output, and
                // the first with its fields in another order the second time.
                let fields: [(&str, &str); 2] = match call {
                    0 => [("schema", "a draft"), ("title", "first")],
                    1 => [("note", "another"), ("title", "second")],
                    _ => [("title", "first"), ("schema", "a draft")],
                };
                Ok(unmetered(vec![AgentToolUse {
                    id: format!("final-{call}"),
                    name: FINAL.to_owned(),
                    input: JsonValue::Object(
                        fields
                            .into_iter()
                            .map(|(field, value)| {
                                (field.to_owned(), JsonValue::String(value.to_owned()))
                            })
                            .collect(),
                    ),
                    sent: None,
                }]))
            }
        }

        let model = TwoWrongAnswers(std::cell::Cell::new(0));
        let config = AgentLoopConfig {
            model: "fixture-model".to_owned(),
            pricing: None,
            max_rounds: None,
            limits: DriveLimits::default(),
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: 0,
            prompt: PromptParts::default(),
            final_result_tool: FINAL.to_owned(),
            final_result_output: Some(runx_contracts::DeclaredOutputs::from([(
                "change_draft".to_owned(),
                OutputField {
                    schema: JsonObject::from([(
                        "type".to_owned(),
                        JsonValue::String("object".to_owned()),
                    )]),
                    optional: false,
                    packet: None,
                },
            )])),
            final_result_schema: None,
            window: None,
            counted: None,
        };
        let Err(failure) = run_agent_loop(
            &config,
            &model,
            &mut OkExecutor,
            vec![AgentTurn::User("design".to_owned())],
        ) else {
            return Err("a failed answer submitted again must end the turn".to_owned());
        };

        assert_eq!(failure.reason(), AgentLoopFailureReason::AnswerResubmitted);
        assert!(
            failure
                .sanitized_message()
                .starts_with("its model submitted again an answer that had failed"),
            "{}",
            failure.sanitized_message()
        );
        assert!(
            !failure.sanitized_message().contains("a draft"),
            "the reason holds none of the answer's words"
        );
        assert_eq!(model.0.get(), 3, "it ends at the answer it had seen fail");
        assert_eq!(failure.telemetry().rounds, Some(3));
        Ok(())
    }

    #[test]
    fn loop_reports_the_nested_error_without_echoing_or_rewriting_the_root() -> Result<(), String> {
        struct Repair(std::cell::Cell<u32>);
        impl ModelCaller for Repair {
            fn reply(
                &self,
                _tools: &AgentToolNameMap,
                transcript: &[AgentTurn],
                _ask: &ModelAsk,
            ) -> Result<ModelReply, RuntimeError> {
                let call = self.0.get();
                self.0.set(call + 1);
                let input = if call == 0 {
                    JsonValue::Object(JsonObject::from([(
                        "draft".to_owned(),
                        JsonValue::String("rejected-payload".repeat(10_000)),
                    )]))
                } else {
                    let feedback = transcript
                        .iter()
                        .rev()
                        .find_map(|turn| match turn {
                            AgentTurn::ToolResults(results) => results.first(),
                            _ => None,
                        })
                        .ok_or_else(|| {
                            provider_failed(
                                "the invalid final result was not returned to the model",
                            )
                        })?;
                    assert!(feedback.is_error);
                    assert!(
                        feedback.content.contains("draft") && feedback.content.contains("object")
                    );
                    assert!(!feedback.content.contains("rejected-payload"));
                    assert!(!feedback.content.contains("root must contain"));
                    assert!(!feedback.content.contains("optional_note"));
                    assert!(feedback.content.len() < 500);
                    JsonValue::Object(JsonObject::from([(
                        "draft".to_owned(),
                        JsonValue::Object(JsonObject::new()),
                    )]))
                };
                Ok(unmetered(vec![AgentToolUse {
                    id: format!("final-{call}"),
                    name: FINAL.to_owned(),
                    input,
                    sent: None,
                }]))
            }
        }
        let output = runx_contracts::DeclaredOutputs::from([
            (
                "draft".to_owned(),
                OutputField {
                    schema: JsonObject::from([(
                        "type".to_owned(),
                        JsonValue::String("object".to_owned()),
                    )]),
                    optional: false,
                    packet: None,
                },
            ),
            (
                "optional_note".to_owned(),
                OutputField {
                    schema: JsonObject::new(),
                    optional: true,
                    packet: None,
                },
            ),
        ]);
        for exact in [false, true] {
            let config = AgentLoopConfig {
                model: "fixture-model".to_owned(),
                pricing: None,
                max_rounds: Some(2),
                limits: DriveLimits::default(),
                wait: Waiter::sleeping(),
                max_empty_turn_resamples: 0,
                prompt: PromptParts::default(),
                final_result_tool: FINAL.to_owned(),
                final_result_schema: exact
                    .then(|| runx_contracts::output_value_schema(Some(&output))),
                final_result_output: Some(output.clone()),
                window: None,
                counted: None,
            };
            let end = run_agent_loop(
                &config,
                &Repair(std::cell::Cell::new(0)),
                &mut OkExecutor,
                vec![AgentTurn::User("draft".to_owned())],
            )
            .map_err(|error| error.to_string())?;
            assert!(end.answer.is_some());
            assert_eq!(end.telemetry.model_calls, Some(2));
            // The trace keeps the rule the refused answer broke, and none
            // of the answer.
            let refused = end
                .telemetry
                .tool_executions
                .as_deref()
                .unwrap_or_default()
                .first()
                .ok_or("the refused answer left no trace")?;
            assert_eq!(refused.rule.as_deref(), Some("/properties/draft/type"));
            let projection =
                serde_json::to_string(&usage_record(&end.telemetry)).unwrap_or_default();
            assert!(projection.contains("/properties/draft/type"));
            assert!(!projection.contains("rejected-payload"));

            let stopped = run_agent_loop(
                &AgentLoopConfig {
                    model: "fixture-model".to_owned(),
                    pricing: None,
                    max_rounds: Some(1),
                    ..config
                },
                &Repair(std::cell::Cell::new(0)),
                &mut OkExecutor,
                vec![AgentTurn::User("draft".to_owned())],
            )
            .err()
            .ok_or("the invalid answer cannot complete the turn")?;
            assert_eq!(
                stopped.reason(),
                AgentLoopFailureReason::RoundBudgetExhausted
            );
            assert!(
                stopped
                    .sanitized_message()
                    .contains("/properties/draft/type")
            );
            assert!(!stopped.sanitized_message().contains("rejected-payload"));
            assert!(stopped.sanitized_message().len() < 500);
            let failure = RuntimeError::drive_resolution(
                "write",
                "turn",
                crate::adapters::agent::DriveError::bounded_failure(
                    stopped.reason().seal_reason(),
                    stopped.sanitized_message(),
                    stopped.telemetry().clone(),
                ),
            )
            .failure();
            assert!(failure.reason.contains("/properties/draft/type"));
            assert!(!failure.next.unwrap_or_default().contains("more rounds"));
        }
        Ok(())
    }

    #[test]
    fn the_last_round_cannot_execute_another_tool() {
        struct NeverFinal;
        impl ModelCaller for NeverFinal {
            fn reply(
                &self,
                _tools: &AgentToolNameMap,
                transcript: &[AgentTurn],
                ask: &ModelAsk,
            ) -> Result<ModelReply, RuntimeError> {
                let calls = transcript
                    .iter()
                    .filter(|turn| matches!(turn, AgentTurn::ToolResults(_)))
                    .count();
                assert_eq!(ask.required_tool.as_deref(), (calls == 2).then_some(FINAL));
                Ok(unmetered(vec![AgentToolUse {
                    id: format!("x{calls}"),
                    name: "noop".to_owned(),
                    input: JsonValue::Object(Default::default()),
                    sent: None,
                }]))
            }
        }
        let config = AgentLoopConfig {
            model: "fixture-model".to_owned(),
            pricing: None,
            max_rounds: Some(3),
            limits: DriveLimits::default(),
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: 3,
            prompt: PromptParts::default(),
            final_result_tool: FINAL.to_owned(),
            final_result_output: None,
            final_result_schema: None,
            window: None,
            counted: None,
        };
        let result = run_agent_loop(
            &config,
            &NeverFinal,
            &mut CountingExecutor(Cell::new(0)),
            vec![AgentTurn::User("go".to_owned())],
        );
        assert!(
            matches!(
                &result,
                Err(error)
                    if error.reason() == AgentLoopFailureReason::RoundBudgetExhausted
                    && error.sanitized_message().contains("rounds")
                    && error.telemetry().rounds == Some(3)
                    && error.telemetry().model_calls == Some(3)
                    && error.telemetry().tool_calls == Some(2)
            ),
            "loop should fail closed on max rounds; got: {result:?}"
        );
    }

    /// Where a turn's completion is offered and its answer's one required
    /// field is text, the model's words, calling nothing, are that answer,
    /// whatever else is offered beside it; where the answer needs more, the
    /// turn forwards its result instead, or there are no words, they aren't.
    #[test]
    fn words_complete_a_turn_whose_one_required_field_is_text()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::execution::engine::turn::projection::AgentToolDefinition;
        let tool = |name: &str,
                    schema: serde_json::Value|
         -> Result<AgentToolDefinition, Box<dyn std::error::Error>> {
            Ok(AgentToolDefinition {
                name: name.to_owned(),
                description: String::new(),
                input_schema: JsonValue::from_serialize(&schema)?,
            })
        };
        let reply_only = serde_json::json!({"type": "object", "required": ["reply"], "properties": {"reply": {"type": "string"}, "heard": {"type": "array"}}});
        let words = ModelReply {
            text: Some("\n\nReflect fails at its observe step.".to_owned()),
            ..ModelReply::default()
        };
        let finishing = AgentToolNameMap::new(vec![tool(FINAL, reply_only.clone())?])?;
        let completion =
            completed_in_words(&finishing, Some(FINAL), &words).ok_or("words didn't complete")?;
        assert_eq!(completion.name, FINAL);
        assert_eq!(
            completion.input,
            JsonValue::from_serialize(
                &serde_json::json!({"reply": "Reflect fails at its observe step."})
            )?
        );
        // Before its last round, with its tools offered beside the completion.
        let working = AgentToolNameMap::new(vec![
            tool("fs.read", serde_json::json!({"type": "object"}))?,
            tool(FINAL, reply_only)?,
        ])?;
        assert_eq!(
            completed_in_words(&working, Some(FINAL), &words).map(|completion| completion.input),
            Some(completion.input)
        );
        let two = AgentToolNameMap::new(vec![tool(
            FINAL,
            serde_json::json!({"type": "object", "required": ["reply", "run"], "properties": {"reply": {"type": "string"}, "run": {"type": "array"}}}),
        )?])?;
        assert!(completed_in_words(&two, Some(FINAL), &words).is_none());
        assert!(completed_in_words(&finishing, None, &words).is_none());
        assert!(completed_in_words(&finishing, Some(FINAL), &ModelReply::default()).is_none());
        Ok(())
    }

    /// A turn that offers turn_forward beside its completion, as every
    /// working turn does, still takes its model's words as the answer: the
    /// session's qwen3-8b answered with the digest it was asked for three
    /// times and failed, never calling turn_complete.
    #[test]
    fn words_complete_a_turn_that_could_also_forward() -> Result<(), Box<dyn std::error::Error>> {
        use crate::execution::engine::turn::projection::AgentToolDefinition;
        struct Forwarding(AgentToolNameMap);
        impl ToolExecutor for Forwarding {
            fn model_calling(&mut self, _: Option<u64>) -> Result<(), ModelMeterError> {
                Ok(())
            }
            fn model_called(
                &mut self,
                _: runx_contracts::ModelCall,
                _: Option<&ModelReply>,
            ) -> Result<(), ModelMeterError> {
                Ok(())
            }
            fn tools(&self) -> &AgentToolNameMap {
                &self.0
            }
            fn forward_tool(&self) -> Option<&str> {
                Some("turn_forward")
            }
            fn admitted_tool_name(&self, tool: &str) -> Option<String> {
                Some(tool.to_owned())
            }
            fn execute(
                &mut self,
                _tool: &str,
                _id: &str,
                _input: &JsonValue,
            ) -> Result<ToolOutcome, RuntimeError> {
                Ok(tool_result("read"))
            }
        }
        struct Answers;
        impl ModelCaller for Answers {
            fn reply(
                &self,
                _tools: &AgentToolNameMap,
                _transcript: &[AgentTurn],
                _ask: &ModelAsk,
            ) -> Result<ModelReply, RuntimeError> {
                Ok(ModelReply {
                    text: Some("The digest is sha256:7167.".to_owned()),
                    ..unmetered(Vec::new())
                })
            }
        }
        let tool =
            |name: &str, schema: serde_json::Value| -> Result<_, Box<dyn std::error::Error>> {
                Ok(AgentToolDefinition {
                    name: name.to_owned(),
                    description: String::new(),
                    input_schema: JsonValue::from_serialize(&schema)?,
                })
            };
        let offered = AgentToolNameMap::new(vec![
            tool(
                FINAL,
                serde_json::json!({"type": "object", "required": ["summary"], "properties": {"summary": {"type": "string"}}}),
            )?,
            tool(
                "turn_forward",
                serde_json::json!({"type": "object", "required": ["from"], "properties": {"from": {"type": "string"}}}),
            )?,
        ])?;
        let config = AgentLoopConfig {
            model: "fixture-model".to_owned(),
            pricing: None,
            max_rounds: Some(2),
            limits: DriveLimits::default(),
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: 2,
            prompt: PromptParts::default(),
            final_result_tool: FINAL.to_owned(),
            final_result_output: None,
            final_result_schema: None,
            window: None,
            counted: None,
        };
        let end = run_agent_loop(
            &config,
            &Answers,
            &mut Forwarding(offered),
            vec![AgentTurn::User("digest plum-4417".to_owned())],
        )?;
        assert_eq!(
            end.answer,
            Some(JsonValue::from_serialize(
                &serde_json::json!({"summary": "The digest is sha256:7167."})
            )?)
        );
        assert_eq!(end.telemetry.model_calls, Some(1));
        Ok(())
    }

    #[test]
    fn loop_fails_closed_when_every_resample_is_empty() {
        // A persistently silent model exhausts the empty-turn resamples and fails
        // closed. A transient single blip is recovered instead (see the recovery
        // test); only sustained silence reaches this error.
        struct Silent;
        impl ModelCaller for Silent {
            fn reply(
                &self,
                _tools: &AgentToolNameMap,
                _transcript: &[AgentTurn],
                _ask: &ModelAsk,
            ) -> Result<ModelReply, RuntimeError> {
                Ok(unmetered(Vec::new()))
            }
        }
        let config = AgentLoopConfig {
            model: "fixture-model".to_owned(),
            pricing: None,
            max_rounds: Some(3),
            limits: DriveLimits::default(),
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: 3,
            prompt: PromptParts::default(),
            final_result_tool: FINAL.to_owned(),
            final_result_output: None,
            final_result_schema: None,
            window: None,
            counted: None,
        };
        let result = run_agent_loop(
            &config,
            &Silent,
            &mut OkExecutor,
            vec![AgentTurn::User("go".to_owned())],
        );
        assert!(
            matches!(
                &result,
                Err(error)
                    if error.reason() == AgentLoopFailureReason::EmptyTurnBudgetExhausted
                    && error.sanitized_message().contains("called no tool")
                    && error.telemetry().rounds == Some(1)
                    && error.telemetry().model_calls == Some(4)
                    && error.telemetry().tool_calls == Some(0)
            ),
            "loop should fail closed on an empty turn; got: {result:?}"
        );
    }

    /// A model that answers the same request the same way, as a local one
    /// does, calls nothing again if it's only asked again: asked with what its
    /// reply lacked, it calls the tool that ends its turn.
    #[test]
    fn a_model_that_answers_alike_is_told_its_reply_called_nothing() {
        struct Alike;
        impl ModelCaller for Alike {
            fn reply(
                &self,
                _tools: &AgentToolNameMap,
                transcript: &[AgentTurn],
                _ask: &ModelAsk,
            ) -> Result<ModelReply, RuntimeError> {
                let told = matches!(
                    transcript.last(),
                    Some(AgentTurn::User(said)) if said.contains("called no tool") && said.contains(FINAL)
                );
                Ok(unmetered(if told {
                    vec![AgentToolUse {
                        id: "f".to_owned(),
                        name: FINAL.to_owned(),
                        input: done_payload(),
                        sent: None,
                    }]
                } else {
                    Vec::new()
                }))
            }
        }
        let config = AgentLoopConfig {
            model: "fixture-model".to_owned(),
            pricing: None,
            max_rounds: Some(3),
            limits: DriveLimits::default(),
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: 3,
            prompt: PromptParts::default(),
            final_result_tool: FINAL.to_owned(),
            final_result_output: None,
            final_result_schema: None,
            window: None,
            counted: None,
        };
        let result = run_agent_loop(
            &config,
            &Alike,
            &mut OkExecutor,
            vec![AgentTurn::User("go".to_owned())],
        );
        assert!(
            matches!(
                &result,
                Ok(end) if end.answer == Some(done_payload()) && end.telemetry.model_calls == Some(2)
            ),
            "{result:?}"
        );
    }

    /// Once a turn has told its model that its reply called nothing, the
    /// model's words answer runx, never the person: walk 1's qwen3:8b wrote
    /// "I see. To proceed, I need to call one of the available tools", and it
    /// went to the person as the reply. Such words complete nothing.
    #[test]
    fn a_retry_after_tool_results_can_finish_in_words() -> Result<(), Box<dyn std::error::Error>> {
        use crate::execution::engine::turn::projection::AgentToolDefinition;
        struct Finishing(AgentToolNameMap);
        impl ToolExecutor for Finishing {
            fn model_calling(&mut self, _: Option<u64>) -> Result<(), ModelMeterError> {
                Ok(())
            }
            fn model_called(
                &mut self,
                _: runx_contracts::ModelCall,
                _: Option<&ModelReply>,
            ) -> Result<(), ModelMeterError> {
                Ok(())
            }
            fn tools(&self) -> &AgentToolNameMap {
                &self.0
            }
            fn admitted_tool_name(&self, tool: &str) -> Option<String> {
                Some(tool.to_owned())
            }
            fn execute(
                &mut self,
                _tool: &str,
                _id: &str,
                _input: &JsonValue,
            ) -> Result<ToolOutcome, RuntimeError> {
                Ok(tool_result("read"))
            }
        }
        /// Says nothing first, then answers runx's correction in words.
        struct ToRunx;
        impl ModelCaller for ToRunx {
            fn reply(
                &self,
                _tools: &AgentToolNameMap,
                transcript: &[AgentTurn],
                _ask: &ModelAsk,
            ) -> Result<ModelReply, RuntimeError> {
                let told = matches!(
                    transcript.last(),
                    Some(AgentTurn::User(said)) if said.contains("called no tool")
                );
                Ok(ModelReply {
                    text: told.then(|| {
                        "I see. To proceed, I need to call one of the available tools.".to_owned()
                    }),
                    ..unmetered(Vec::new())
                })
            }
        }
        struct AfterDecline(std::cell::Cell<bool>);
        impl ModelCaller for AfterDecline {
            fn reply(
                &self,
                _tools: &AgentToolNameMap,
                _transcript: &[AgentTurn],
                _ask: &ModelAsk,
            ) -> Result<ModelReply, RuntimeError> {
                Ok(ModelReply {
                    text: self
                        .0
                        .replace(true)
                        .then(|| "The edit was declined.".to_owned()),
                    ..unmetered(Vec::new())
                })
            }
        }
        let finishing = AgentToolNameMap::new(vec![AgentToolDefinition {
            name: FINAL.to_owned(),
            description: String::new(),
            input_schema: JsonValue::from_serialize(&serde_json::json!({
                "type": "object", "required": ["reply"], "properties": {"reply": {"type": "string"}}
            }))?,
        }])?;
        let config = AgentLoopConfig {
            model: "fixture-model".to_owned(),
            pricing: None,
            max_rounds: Some(2),
            limits: DriveLimits::default(),
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: 2,
            prompt: PromptParts::default(),
            final_result_tool: FINAL.to_owned(),
            final_result_output: None,
            final_result_schema: None,
            window: None,
            counted: None,
        };
        let result = run_agent_loop(
            &config,
            &ToRunx,
            &mut Finishing(finishing.clone()),
            vec![AgentTurn::User("tell me about the runs".to_owned())],
        );
        assert!(
            !matches!(&result, Ok(end) if end.answer.is_some()),
            "words to runx became the reply: {result:?}"
        );
        let after_decline = run_agent_loop(
            &config,
            &AfterDecline(std::cell::Cell::new(false)),
            &mut Finishing(finishing),
            vec![
                AgentTurn::User("edit the loop".to_owned()),
                AgentTurn::ToolResults(vec![AgentToolResult {
                    tool_use_id: "edit".to_owned(),
                    content: "The person declined the edit.".to_owned(),
                    is_error: true,
                }]),
                AgentTurn::User("Submit your final answer.".to_owned()),
            ],
        )?;
        assert!(after_decline.answer.is_some(), "{after_decline:?}");
        Ok(())
    }

    /// A request past the window its model is served with is never sent:
    /// Ollama served qwen3:8b with 4,096 tokens and kept about 2,000 of the
    /// conversation's 20,000, saying nothing. The turn ends saying how big
    /// each is and what makes room; within the window, it goes on as before.
    #[test]
    fn a_request_past_its_models_window_is_never_sent() {
        struct Counted(std::cell::Cell<u32>);
        impl ModelCaller for Counted {
            fn reply(
                &self,
                _tools: &AgentToolNameMap,
                _transcript: &[AgentTurn],
                _ask: &ModelAsk,
            ) -> Result<ModelReply, RuntimeError> {
                self.0.set(self.0.get() + 1);
                Ok(unmetered(vec![AgentToolUse {
                    id: "f".to_owned(),
                    name: FINAL.to_owned(),
                    input: done_payload(),
                    sent: None,
                }]))
            }
        }
        let config = |tokens: u64| AgentLoopConfig {
            model: "qwen3:8b".to_owned(),
            pricing: None,
            max_rounds: Some(2),
            limits: DriveLimits::default(),
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: 0,
            prompt: PromptParts::default(),
            final_result_tool: FINAL.to_owned(),
            final_result_output: None,
            final_result_schema: None,
            window: Some(super::super::window::ModelWindow {
                tokens,
                from: super::super::window::WindowFrom::Ollama,
            }),
            counted: None,
        };
        let conversation = || vec![AgentTurn::User("x".repeat(87_000))];
        let model = Counted(std::cell::Cell::new(0));
        let refused = run_agent_loop(&config(4096), &model, &mut OkExecutor, conversation());
        assert_eq!(model.0.get(), 0, "nothing was sent");
        assert!(
            matches!(&refused, Err(error)
                if error.reason() == AgentLoopFailureReason::ModelWindow
                    && error.sanitized_message().starts_with("your model is served with a 4,096-token context, and this turn needs about 3")
                    && error.next_step() == Some("set Ollama's context length to at least 65536, in its settings or as OLLAMA_CONTEXT_LENGTH=65536, or pick a model with more room")),
            "{refused:?}"
        );
        let served = run_agent_loop(&config(65_536), &model, &mut OkExecutor, conversation());
        assert!(
            matches!(&served, Ok(end) if end.answer == Some(done_payload())),
            "{served:?}"
        );
        assert_eq!(model.0.get(), 1);
        // Within its window by runx's count, but its server kept 2,050 tokens
        // of it, as Ollama does when another client loaded the model with
        // less room: its reply is never used.
        struct Cut;
        impl ModelCaller for Cut {
            fn reply(
                &self,
                _tools: &AgentToolNameMap,
                _transcript: &[AgentTurn],
                _ask: &ModelAsk,
            ) -> Result<ModelReply, RuntimeError> {
                Ok(ModelReply {
                    usage: Some(CallUsage {
                        input_tokens: 2_050,
                        output_tokens: 1,
                        cached_input_tokens: 0,
                    }),
                    ..unmetered(vec![AgentToolUse {
                        id: "f".to_owned(),
                        name: FINAL.to_owned(),
                        input: done_payload(),
                        sent: None,
                    }])
                })
            }
        }
        let cut = run_agent_loop(&config(65_536), &Cut, &mut OkExecutor, conversation());
        assert!(
            matches!(&cut, Err(error)
                if error.reason() == AgentLoopFailureReason::ModelWindow
                    && error.sanitized_message().contains("its server kept 2,050 tokens of this turn's request")),
            "{cut:?}"
        );
    }

    #[test]
    fn a_model_correction_uses_the_window_and_bytes_of_its_own_request() {
        struct EmptyOnce(std::cell::Cell<usize>);
        impl ModelCaller for EmptyOnce {
            fn reply(
                &self,
                _tools: &AgentToolNameMap,
                transcript: &[AgentTurn],
                _ask: &ModelAsk,
            ) -> Result<ModelReply, RuntimeError> {
                let call = self.0.get();
                self.0.set(call + 1);
                if call == 0 {
                    return Ok(metered(
                        Vec::new(),
                        4096 - super::super::window::REPLY_ROOM,
                        0,
                    ));
                }
                assert!(matches!(
                    transcript.last(),
                    Some(AgentTurn::User(text)) if text.starts_with("Your last reply called no tool")
                ));
                Ok(unmetered(vec![AgentToolUse {
                    id: "finish".to_owned(),
                    name: FINAL.to_owned(),
                    input: done_payload(),
                    sent: None,
                }]))
            }
        }

        let run = |tokens| {
            let model = EmptyOnce(std::cell::Cell::new(0));
            let config = AgentLoopConfig {
                model: "scripted".to_owned(),
                pricing: None,
                max_rounds: Some(2),
                limits: DriveLimits::default(),
                wait: Waiter::sleeping(),
                max_empty_turn_resamples: 1,
                prompt: PromptParts::default(),
                final_result_tool: FINAL.to_owned(),
                final_result_output: None,
                final_result_schema: None,
                window: Some(super::super::window::ModelWindow {
                    tokens,
                    from: super::super::window::WindowFrom::Setting,
                }),
                counted: None,
            };
            let result = run_agent_loop(
                &config,
                &model,
                &mut OkExecutor,
                vec![AgentTurn::User("Use the supplied context.".to_owned())],
            );
            (model.0.get(), result)
        };

        let (calls, small) = run(4096);
        assert_eq!(calls, 1, "the corrected request would exceed the window");
        assert!(matches!(
            small, Err(error) if error.reason() == AgentLoopFailureReason::ModelWindow
        ));

        let (calls, large) = run(16_384);
        assert_eq!(calls, 2);
        assert!(matches!(large, Ok(end) if end.answer == Some(done_payload())));
    }

    #[test]
    fn loop_recovers_from_a_transient_empty_turn() {
        // The model returns one empty turn (a transient sampling blip) and then
        // proceeds normally. The loop must resample, recover, and finalize rather
        // than fail closed. rounds == 2 proves the blip did not cost a tool round.
        struct EmptyOnceThenScripted {
            empties: std::cell::Cell<u32>,
        }
        impl ModelCaller for EmptyOnceThenScripted {
            fn reply(
                &self,
                _tools: &AgentToolNameMap,
                transcript: &[AgentTurn],
                _ask: &ModelAsk,
            ) -> Result<ModelReply, RuntimeError> {
                if self.empties.get() == 0 {
                    self.empties.set(1);
                    return Ok(unmetered(Vec::new()));
                }
                let executed = transcript
                    .iter()
                    .any(|turn| matches!(turn, AgentTurn::ToolResults(_)));
                if executed {
                    Ok(unmetered(vec![AgentToolUse {
                        id: "f".to_owned(),
                        name: FINAL.to_owned(),
                        input: done_payload(),
                        sent: None,
                    }]))
                } else {
                    Ok(unmetered(vec![AgentToolUse {
                        id: "t1".to_owned(),
                        name: "pay".to_owned(),
                        input: JsonValue::Object(Default::default()),
                        sent: None,
                    }]))
                }
            }
        }
        let config = AgentLoopConfig {
            model: "fixture-model".to_owned(),
            pricing: None,
            max_rounds: Some(8),
            limits: DriveLimits::default(),
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: 3,
            prompt: PromptParts::default(),
            final_result_tool: FINAL.to_owned(),
            final_result_output: None,
            final_result_schema: None,
            window: None,
            counted: None,
        };
        let result = run_agent_loop(
            &config,
            &EmptyOnceThenScripted {
                empties: std::cell::Cell::new(0),
            },
            &mut OkExecutor,
            vec![AgentTurn::User("buy a quota".to_owned())],
        );
        assert!(
            matches!(
                &result,
                Ok(end)
                    if end.answer == Some(done_payload())
                    && end.telemetry.rounds == Some(2)
                    && end.telemetry.model_calls == Some(3)
            ),
            "a transient empty turn should be resampled and recovered, finalizing normally; got: {result:?}"
        );
    }

    /// A model that gives `replies` in order, one per call.
    struct Replies(std::cell::RefCell<std::collections::VecDeque<ModelReply>>);

    impl Replies {
        fn new(replies: impl IntoIterator<Item = ModelReply>) -> Self {
            Self(std::cell::RefCell::new(replies.into_iter().collect()))
        }
    }

    impl ModelCaller for Replies {
        fn reply(
            &self,
            _tools: &AgentToolNameMap,
            _transcript: &[AgentTurn],
            _ask: &ModelAsk,
        ) -> Result<ModelReply, RuntimeError> {
            self.0
                .borrow_mut()
                .pop_front()
                .ok_or_else(|| provider_failed("the model has no reply left"))
        }
    }

    fn pay(id: &str) -> AgentToolUse {
        AgentToolUse {
            id: id.to_owned(),
            name: "pay".to_owned(),
            input: JsonValue::Object(Default::default()),
            sent: None,
        }
    }

    fn finish() -> AgentToolUse {
        AgentToolUse {
            id: "f".to_owned(),
            name: FINAL.to_owned(),
            input: done_payload(),
            sent: None,
        }
    }

    fn metered(tool_uses: Vec<AgentToolUse>, input_tokens: u64, output_tokens: u64) -> ModelReply {
        ModelReply {
            replay: None,
            tool_uses,
            usage: Some(CallUsage {
                input_tokens,
                output_tokens,
                cached_input_tokens: 0,
            }),
            ..ModelReply::default()
        }
    }

    /// The loop sums what every model call reported, a prose reply it asked
    /// for again included, and a pass that fails carries the sums it reached
    /// in what its receipt shows.
    #[test]
    fn the_loop_sums_every_calls_usage_a_resampled_prose_reply_included() -> Result<(), String> {
        let config = AgentLoopConfig {
            model: "fixture-model".to_owned(),
            pricing: None,
            max_rounds: Some(8),
            limits: DriveLimits::default(),
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: 3,
            prompt: PromptParts::default(),
            final_result_tool: FINAL.to_owned(),
            final_result_output: None,
            final_result_schema: None,
            window: None,
            counted: None,
        };
        let model = Replies::new([
            metered(Vec::new(), 100, 5),
            metered(vec![pay("t1")], 120, 8),
            metered(vec![finish()], 150, 9),
        ]);
        let end = run_agent_loop(
            &config,
            &model,
            &mut OkExecutor,
            vec![AgentTurn::User("go".to_owned())],
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(end.answer, Some(done_payload()));
        assert_eq!(end.telemetry.model_calls, Some(3));
        assert_eq!(end.telemetry.input_tokens, Some(370));
        assert_eq!(end.telemetry.output_tokens, Some(22));

        let prose = Replies::new((0..4).map(|_| metered(Vec::new(), 100, 5)));
        let error = run_agent_loop(
            &config,
            &prose,
            &mut OkExecutor,
            vec![AgentTurn::User("go".to_owned())],
        )
        .err()
        .ok_or("a model that only writes prose fails the pass")?;
        assert_eq!(
            error.reason(),
            AgentLoopFailureReason::EmptyTurnBudgetExhausted
        );
        let projection = usage_record(error.telemetry());
        assert_eq!(
            projection.get("model_calls"),
            Some(&JsonValue::Number(4_u64.into()))
        );
        assert_eq!(
            projection.get("input_tokens"),
            Some(&JsonValue::Number(400_u64.into()))
        );
        assert_eq!(
            projection.get("output_tokens"),
            Some(&JsonValue::Number(20_u64.into()))
        );
        Ok(())
    }

    /// One call that reports no usage leaves both token counts out, since a
    /// sum missing it would read as the whole, and the call still counts.
    #[test]
    fn a_call_that_reports_no_usage_leaves_the_tokens_out() -> Result<(), String> {
        let config = AgentLoopConfig {
            model: "fixture-model".to_owned(),
            pricing: None,
            max_rounds: Some(8),
            limits: DriveLimits::default(),
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: 3,
            prompt: PromptParts::default(),
            final_result_tool: FINAL.to_owned(),
            final_result_output: None,
            final_result_schema: None,
            window: None,
            counted: None,
        };
        let model = Replies::new([
            metered(vec![pay("t1")], 120, 8),
            unmetered(vec![pay("t2")]),
            metered(vec![finish()], 150, 9),
        ]);
        let end = run_agent_loop(
            &config,
            &model,
            &mut OkExecutor,
            vec![AgentTurn::User("go".to_owned())],
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(end.telemetry.model_calls, Some(3));
        assert_eq!(end.telemetry.input_tokens, None);
        assert_eq!(end.telemetry.output_tokens, None);
        let projection = usage_record(&end.telemetry);
        assert!(
            !projection.contains_key("input_tokens") && !projection.contains_key("output_tokens")
        );
        Ok(())
    }

    struct ErrExecutor {
        calls: std::cell::Cell<u32>,
    }
    impl ToolExecutor for ErrExecutor {
        fn model_calling(&mut self, _: Option<u64>) -> Result<(), ModelMeterError> {
            Ok(())
        }

        fn model_called(
            &mut self,
            _: runx_contracts::ModelCall,
            _: Option<&ModelReply>,
        ) -> Result<(), ModelMeterError> {
            Ok(())
        }

        fn tools(&self) -> &AgentToolNameMap {
            &NO_TOOLS
        }

        fn admitted_tool_name(&self, tool: &str) -> Option<String> {
            Some(tool.to_owned())
        }

        fn execute(
            &mut self,
            _tool: &str,
            _id: &str,
            _input: &JsonValue,
        ) -> Result<ToolOutcome, RuntimeError> {
            self.calls.set(self.calls.get() + 1);
            Err(RuntimeError::failed(
                "managed-tool".to_owned(),
                "executor down".to_owned(),
            ))
        }
    }

    #[test]
    fn loop_propagates_executor_error() {
        // The model calls a tool on round 1; the executor errors. The loop must
        // actually invoke the executor and surface its error rather than swallow it
        // or finalize. The call counter proves the error originates in the executor,
        // not the model.
        let mut executor = ErrExecutor {
            calls: std::cell::Cell::new(0),
        };
        let config = AgentLoopConfig {
            model: "fixture-model".to_owned(),
            pricing: None,
            max_rounds: Some(8),
            limits: DriveLimits::default(),
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: 3,
            prompt: PromptParts::default(),
            final_result_tool: FINAL.to_owned(),
            final_result_output: None,
            final_result_schema: None,
            window: None,
            counted: None,
        };
        let result = run_agent_loop(
            &config,
            &ScriptedModel,
            &mut executor,
            vec![AgentTurn::User("go".to_owned())],
        );
        assert_eq!(
            executor.calls.get(),
            1,
            "the executor must actually be invoked before its error can be projected"
        );
        assert!(
            matches!(
                &result,
                Err(error)
                    if error.reason() == AgentLoopFailureReason::ToolExecutionFailed
                    && error.sanitized_message() == "a tool it called failed"
                    && error.telemetry().tool_calls == Some(1)
                    && error.telemetry().tool_executions.as_ref().is_some_and(|traces|
                        traces.len() == 1
                        && traces[0].tool == "pay"
                        && traces[0].status == "failure")
            ),
            "an executor error must become a bounded failure; got: {result:?}"
        );
    }

    #[test]
    fn loop_sanitizes_provider_failure_and_preserves_bounded_telemetry() {
        struct FailingModel;
        impl ModelCaller for FailingModel {
            fn reply(
                &self,
                _tools: &AgentToolNameMap,
                _transcript: &[AgentTurn],
                _ask: &ModelAsk,
            ) -> Result<ModelReply, RuntimeError> {
                Err(RuntimeError::failed(
                    "provider".to_owned(),
                    "secret prompt and raw provider body".to_owned(),
                ))
            }
        }
        let config = AgentLoopConfig {
            model: "fixture-model".to_owned(),
            pricing: None,
            max_rounds: Some(3),
            limits: DriveLimits::default(),
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: 3,
            prompt: PromptParts::default(),
            final_result_tool: FINAL.to_owned(),
            final_result_output: None,
            final_result_schema: None,
            window: None,
            counted: None,
        };

        let result = run_agent_loop(
            &config,
            &FailingModel,
            &mut OkExecutor,
            vec![AgentTurn::User("private prompt".to_owned())],
        );

        assert!(
            matches!(
                &result,
                Err(error)
                    if error.reason() == AgentLoopFailureReason::ProviderFailed
                    && error.sanitized_message() == "its model's provider request failed"
                    && error.telemetry().rounds == Some(1)
                    && error.telemetry().model_calls == Some(1)
                    && error.telemetry().tool_calls == Some(0)
                    && !error.to_string().contains("secret")
                    && !error.to_string().contains("private prompt")
            ),
            "provider failures must retain only bounded telemetry; got: {result:?}"
        );
    }

    #[test]
    fn a_provider_refusal_says_why_without_the_key_or_the_body() {
        const KEY: &str = "AIza-dogfood-key";
        struct RefusingModel;
        impl ModelCaller for RefusingModel {
            fn reply(
                &self,
                _tools: &AgentToolNameMap,
                _transcript: &[AgentTurn],
                _ask: &ModelAsk,
            ) -> Result<ModelReply, RuntimeError> {
                let body = format!(
                    r#"[{{"error":{{"code":404,"message":"This model is no longer\n available for key {KEY}.","status":"NOT_FOUND","details":["private prompt"]}}}}]"#
                );
                Err(provider_refused(404, &body, Some(KEY)))
            }
        }
        let config = AgentLoopConfig {
            model: "fixture-model".to_owned(),
            pricing: None,
            max_rounds: Some(3),
            limits: DriveLimits::default(),
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: 3,
            prompt: PromptParts::default(),
            final_result_tool: FINAL.to_owned(),
            final_result_output: None,
            final_result_schema: None,
            window: None,
            counted: None,
        };

        let result = run_agent_loop(
            &config,
            &RefusingModel,
            &mut OkExecutor,
            vec![AgentTurn::User("private prompt".to_owned())],
        );

        assert!(
            matches!(
                &result,
                Err(error)
                    if error.reason() == AgentLoopFailureReason::ProviderFailed
                    && error.sanitized_message()
                        == "its model's provider request failed: status 404 NOT_FOUND: This model is no longer available for key [redacted]."
            ),
            "got: {result:?}"
        );
    }

    #[test]
    fn a_long_provider_message_is_cut_short() {
        let body = format!(r#"{{"error":{{"message":"{}"}}}}"#, "x".repeat(1000));
        let refused = provider_refused(400, &body, None);
        assert!(
            matches!(&refused, RuntimeError::ModelProvider { detail }
                if detail.chars().count() == MAX_PROVIDER_DETAIL + 3 && detail.ends_with("...")),
            "got: {refused:?}"
        );
    }

    #[test]
    fn unknown_model_tool_name_never_reaches_durable_telemetry()
    -> Result<(), Box<dyn std::error::Error>> {
        const SENSITIVE_MARKER: &str = "leak_customer_secret_7f3a";

        struct UnknownToolModel;
        impl ModelCaller for UnknownToolModel {
            fn reply(
                &self,
                _tools: &AgentToolNameMap,
                _transcript: &[AgentTurn],
                _ask: &ModelAsk,
            ) -> Result<ModelReply, RuntimeError> {
                Ok(unmetered(vec![AgentToolUse {
                    id: "unknown".to_owned(),
                    name: SENSITIVE_MARKER.to_owned(),
                    input: JsonValue::Object(Default::default()),
                    sent: None,
                }]))
            }
        }

        struct PayOnlyExecutor;
        impl ToolExecutor for PayOnlyExecutor {
            fn model_calling(&mut self, _: Option<u64>) -> Result<(), ModelMeterError> {
                Ok(())
            }

            fn model_called(
                &mut self,
                _: runx_contracts::ModelCall,
                _: Option<&ModelReply>,
            ) -> Result<(), ModelMeterError> {
                Ok(())
            }

            fn tools(&self) -> &AgentToolNameMap {
                &NO_TOOLS
            }

            fn admitted_tool_name(&self, tool: &str) -> Option<String> {
                (tool == "pay").then(|| tool.to_owned())
            }

            fn execute(
                &mut self,
                _tool: &str,
                _id: &str,
                _input: &JsonValue,
            ) -> Result<ToolOutcome, RuntimeError> {
                Ok(tool_result("paid"))
            }
        }

        let result = run_agent_loop(
            &AgentLoopConfig {
                model: "fixture-model".to_owned(),
                pricing: None,
                max_rounds: Some(2),
                limits: DriveLimits::default(),
                wait: Waiter::sleeping(),
                max_empty_turn_resamples: 0,
                prompt: PromptParts::default(),
                final_result_tool: FINAL.to_owned(),
                final_result_output: None,
                final_result_schema: None,
                window: None,
                counted: None,
            },
            &UnknownToolModel,
            &mut PayOnlyExecutor,
            vec![AgentTurn::User("go".to_owned())],
        );
        let Err(error) = result else {
            return Err("an unoffered model tool did not fail closed".into());
        };
        let projection = JsonValue::Object(usage_record(error.telemetry()));
        let serialized = serde_json::to_string(&projection).unwrap_or_default();

        assert!(!serialized.contains(SENSITIVE_MARKER));
        assert!(serialized.contains(UNRECOGNIZED_MODEL_TOOL));
        assert_eq!(error.telemetry().tool_calls, Some(1));
        Ok(())
    }

    struct FailingExecutor;
    impl ToolExecutor for FailingExecutor {
        fn model_calling(&mut self, _: Option<u64>) -> Result<(), ModelMeterError> {
            Ok(())
        }

        fn model_called(
            &mut self,
            _: runx_contracts::ModelCall,
            _: Option<&ModelReply>,
        ) -> Result<(), ModelMeterError> {
            Ok(())
        }

        fn tools(&self) -> &AgentToolNameMap {
            &NO_TOOLS
        }

        fn admitted_tool_name(&self, tool: &str) -> Option<String> {
            Some(tool.to_owned())
        }

        fn execute(
            &mut self,
            _tool: &str,
            _id: &str,
            _input: &JsonValue,
        ) -> Result<ToolOutcome, RuntimeError> {
            Ok(ToolOutcome::Result {
                content: "insufficient funds".to_owned(),
                is_error: true,
                guidance: None,
            })
        }
    }

    #[test]
    fn loop_records_tool_failure_and_still_finalizes() -> Result<(), String> {
        // A non-success tool output is a failure, not an error: the loop feeds it
        // back, records it in telemetry, and the model can still finalize.
        let config = AgentLoopConfig {
            model: "fixture-model".to_owned(),
            pricing: None,
            max_rounds: Some(8),
            limits: DriveLimits::default(),
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: 3,
            prompt: PromptParts::default(),
            final_result_tool: FINAL.to_owned(),
            final_result_output: None,
            final_result_schema: None,
            window: None,
            counted: None,
        };
        let resolution = run_agent_loop(
            &config,
            &ScriptedModel,
            &mut FailingExecutor,
            vec![AgentTurn::User("go".to_owned())],
        )
        .map_err(|error| format!("a failing tool should not abort the loop: {error}"))?;
        let telemetry = resolution.telemetry;
        let executions = telemetry
            .tool_executions
            .ok_or_else(|| "tool executions present".to_owned())?;
        assert!(
            executions.len() == 1
                && executions[0].tool == "pay"
                && executions[0].status == "failure",
            "a non-success tool output must be recorded as a failure; got: {executions:?}"
        );
        assert_eq!(
            telemetry.tool_calls,
            Some(1),
            "the failed call still counts toward tool_calls"
        );
        assert_eq!(
            telemetry.rounds,
            Some(2),
            "the failure was fed back and the loop continued to a second round before finalizing"
        );
        Ok(())
    }

    struct DistinctThenRepeat;
    impl ModelCaller for DistinctThenRepeat {
        fn reply(
            &self,
            _tools: &AgentToolNameMap,
            transcript: &[AgentTurn],
            _ask: &ModelAsk,
        ) -> Result<ModelReply, RuntimeError> {
            // Call pay, then read, then pay again (a repeat), then finalize.
            let executed = transcript
                .iter()
                .filter(|turn| matches!(turn, AgentTurn::ToolResults(_)))
                .count();
            let name = match executed {
                0 => "pay",
                1 => "read",
                2 => "pay",
                _ => FINAL,
            };
            let input = if name == FINAL {
                done_payload()
            } else {
                JsonValue::Object(Default::default())
            };
            Ok(unmetered(vec![AgentToolUse {
                id: format!("c{executed}"),
                name: name.to_owned(),
                input,
                sent: None,
            }]))
        }
    }

    #[test]
    fn telemetry_dedupes_tool_names_but_counts_every_call() -> Result<(), String> {
        // The model calls pay, read, pay, then finalizes. Telemetry must count all
        // three calls, retain the two distinct names in order, and dedupe the
        // repeated 'pay'. This catches broken dedup, lost distinct names, and order.
        let config = AgentLoopConfig {
            model: "fixture-model".to_owned(),
            pricing: None,
            max_rounds: Some(8),
            limits: DriveLimits::default(),
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: 3,
            prompt: PromptParts::default(),
            final_result_tool: FINAL.to_owned(),
            final_result_output: None,
            final_result_schema: None,
            window: None,
            counted: None,
        };
        let resolution = run_agent_loop(
            &config,
            &DistinctThenRepeat,
            &mut OkExecutor,
            vec![AgentTurn::User("go".to_owned())],
        )
        .map_err(|error| format!("should finalize after three calls: {error}"))?;
        let telemetry = resolution.telemetry;
        assert_eq!(
            telemetry.tool_calls,
            Some(3),
            "all three calls (pay, read, pay) count"
        );
        assert_eq!(
            telemetry.tools,
            Some(vec!["pay".to_owned(), "read".to_owned()]),
            "distinct names are retained in order and the repeated 'pay' is deduped"
        );
        Ok(())
    }

    /// A model that answers each ask in turn and records each ask's cap.
    struct Answers {
        answers: std::cell::RefCell<std::collections::VecDeque<Result<ModelReply, RuntimeError>>>,
        caps: std::cell::RefCell<Vec<u32>>,
    }

    impl Answers {
        fn new(answers: Vec<Result<ModelReply, RuntimeError>>) -> Self {
            Self {
                answers: std::cell::RefCell::new(answers.into()),
                caps: std::cell::RefCell::new(Vec::new()),
            }
        }
    }

    impl ModelCaller for Answers {
        fn reply(
            &self,
            _tools: &AgentToolNameMap,
            _transcript: &[AgentTurn],
            ask: &ModelAsk,
        ) -> Result<ModelReply, RuntimeError> {
            self.caps.borrow_mut().push(ask.output_tokens);
            self.answers
                .borrow_mut()
                .pop_front()
                .unwrap_or_else(|| Err(provider_failed("no answer left")))
        }
    }

    fn finished() -> Result<ModelReply, RuntimeError> {
        Ok(unmetered(vec![AgentToolUse {
            id: "done".to_owned(),
            name: FINAL.to_owned(),
            input: JsonValue::Object(Default::default()),
            sent: None,
        }]))
    }

    fn unavailable(retry_after: Option<Duration>) -> Result<ModelReply, RuntimeError> {
        Err(RuntimeError::ModelUnavailable {
            detail: "status 503".to_owned(),
            retry_after,
        })
    }

    fn cut(output_cap: u32) -> Result<ModelReply, RuntimeError> {
        Err(RuntimeError::ModelReplyCut {
            output_cap,
            input_tokens: None,
            output_tokens: None,
        })
    }

    /// The loop's answer from `model` under `limits`, and every wait it made,
    /// on a waiter that waits no real time.
    fn drive(
        model: &Answers,
        limits: DriveLimits,
    ) -> (Result<AgentLoopEnd, AgentLoopFailure>, Vec<Duration>) {
        let waits = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = Arc::clone(&waits);
        let config = AgentLoopConfig {
            model: "fixture-model".to_owned(),
            pricing: None,
            max_rounds: Some(2),
            limits,
            wait: Waiter::new(move |duration| {
                if let Ok(mut waits) = recorded.lock() {
                    waits.push(duration);
                }
            }),
            max_empty_turn_resamples: 0,
            prompt: PromptParts::default(),
            final_result_tool: FINAL.to_owned(),
            final_result_output: None,
            final_result_schema: None,
            window: None,
            counted: None,
        };
        let result = run_agent_loop(
            &config,
            model,
            &mut OkExecutor,
            vec![AgentTurn::User("go".to_owned())],
        );
        let waited = waits.lock().map(|waits| waits.clone()).unwrap_or_default();
        (result, waited)
    }

    #[test]
    fn a_transient_failure_is_asked_again_after_its_retry_after() {
        let model = Answers::new(vec![unavailable(Some(Duration::from_secs(7))), finished()]);
        let (result, waits) = drive(&model, DriveLimits::default());
        assert!(
            matches!(&result, Ok(end) if end.telemetry.model_calls == Some(2)),
            "got: {result:?}"
        );
        assert_eq!(waits, vec![Duration::from_secs(7)]);
    }

    #[test]
    fn a_failure_that_lasts_ends_the_turn_when_its_retries_run_out() {
        let model = Answers::new(vec![
            unavailable(None),
            unavailable(None),
            unavailable(None),
        ]);
        let limits = DriveLimits {
            retries: 2,
            ..DriveLimits::default()
        };
        let (result, waits) = drive(&model, limits);
        assert!(
            matches!(&result, Err(error)
                if error.reason() == AgentLoopFailureReason::ProviderUnavailable
                && error.sanitized_message().contains("status 503, on each of 3 attempts")
                && error.telemetry().model_calls == Some(3)),
            "got: {result:?}"
        );
        assert_eq!(waits, vec![Duration::from_secs(2), Duration::from_secs(4)]);
    }

    #[test]
    fn a_refusal_ends_the_turn_at_once() {
        let model = Answers::new(vec![Err(provider_failed("status 400")), finished()]);
        let (result, waits) = drive(&model, DriveLimits::default());
        assert!(
            matches!(&result, Err(error)
                if error.reason() == AgentLoopFailureReason::ProviderFailed
                && error.telemetry().model_calls == Some(1)),
            "got: {result:?}"
        );
        assert!(waits.is_empty());
    }

    #[test]
    fn a_cut_reply_is_asked_again_with_twice_the_room() {
        let model = Answers::new(vec![cut(8192), finished()]);
        let (result, _) = drive(&model, DriveLimits::default());
        assert!(result.is_ok(), "got: {result:?}");
        assert_eq!(*model.caps.borrow(), vec![8192, 16_384]);
    }

    #[test]
    fn a_reply_cut_at_the_ceiling_ends_the_turn_naming_the_setting() {
        let model = Answers::new(vec![cut(8192), cut(16_384)]);
        let limits = DriveLimits {
            max_output_tokens: 16_384,
            ..DriveLimits::default()
        };
        let (result, _) = drive(&model, limits);
        assert!(
            matches!(&result, Err(error)
                if error.sanitized_message().contains("cut at 16384 tokens, the most agent.max_output_tokens gives it")),
            "got: {result:?}"
        );
        assert_eq!(*model.caps.borrow(), vec![8192, 16_384]);
    }

    #[test]
    fn a_response_the_provider_may_answer_later_carries_its_retry_after() {
        let response = |status| crate::http::RuntimeHttpResponse {
            status,
            body: String::new(),
            binary: None,
            headers: vec![crate::http::RuntimeHttpHeader::new("Retry-After", "7")],
            body_digest: String::new(),
            body_bytes: 0,
        };
        assert!(matches!(
            provider_response_failed(&response(429), None),
            RuntimeError::ModelUnavailable { retry_after: Some(wait), .. } if wait == Duration::from_secs(7)
        ));
        assert!(matches!(
            provider_response_failed(&response(400), None),
            RuntimeError::ModelProvider { .. }
        ));
    }
}
