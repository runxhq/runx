//! The drive: runx works an agent turn itself, with an in-process model,
//! when a run consents to it (`--drive`), and the turn is a driven turn. It is one more driver of the turn: each tool the model
//! chooses is a call through the turn, admitted, executed and recorded by the
//! run, and its final result answers the act. A call that waits on a human
//! ends the pass with the turn open, and so does a stop. A later pass goes on
//! from what the turn recorded: each reply its model gave is taken again as
//! it gave it, each call it made is carried out under the id the model gave
//! it, which is the call it was, and only a round its model hasn't answered
//! is asked. So a model asked again never makes one act two. Model
//! configuration alone never enables it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;

use runx_contracts::{
    AgentContextEnvelope, JsonObject, JsonValue, TurnCallOutcome, TurnCallResult, TurnCallView,
    TurnCallViewOutcome, TurnOutput, validate_output_schema_value,
};

use super::agent::DriveError;
use super::agent_anthropic_messages::AnthropicMessagesCaller;
use super::agent_chat_completions::ChatCompletionsCaller;
use super::agent_loop::{
    AgentLoopConfig, AgentTurn, CallUsage, ModelCaller, ModelMeterError, ModelReply, PromptParts,
    ToolExecutor, ToolOutcome, Unresolved, Waiter, run_agent_loop,
};
use super::agent_openai_responses::OpenAiResponsesCaller;
use crate::RuntimeError;
use crate::config::{DriveAuthMode, DriveConfig, ModelDialect};
use crate::execution::engine::turn::projection::brief;
use crate::execution::engine::turn::projection::{
    self, AgentToolNameMap, Offered, SKILL_CALL_TOOL, TurnCaller,
};
use crate::execution::engine::turn::{
    ModelRequestRecorder, TURN_COMPLETE_TOOL, TURN_FORWARD_TOOL, TURN_READ_TOOL, Turn,
};
use crate::host::Host;
use crate::http::{
    ReqwestHttpTransport, RuntimeHttpError, RuntimeHttpRequest, RuntimeHttpResponse,
    RuntimeHttpTransport,
};

/// Extra model re-asks after an empty turn before the loop fails closed. Covers a
/// transient text-only reply without letting a persistently silent model spin.
const MAX_EMPTY_TURN_RESAMPLES: u32 = 3;

/// The drive a run consents to, with the bound on its rounds, whether each
/// turn is driven only on a model whose spend runx can bound, and whether a
/// turn it can't work ends saying why.
pub(crate) struct Drive {
    env: BTreeMap<String, String>,
    skill_directory: PathBuf,
    /// The rounds each turn may have, when the run or the operator limits them.
    max_rounds: Option<u32>,
    bounded_only: bool,
    ends_unworkable: bool,
    /// The home of an attached session whose children this drive works,
    /// whose `driver.spend` says, as each turn is worked, whether they spend
    /// only within a stated money limit.
    session: Option<crate::RunxPaths>,
}

impl Drive {
    pub(crate) fn new(
        env: BTreeMap<String, String>,
        skill_directory: PathBuf,
        max_rounds: Option<u32>,
        bounded_only: bool,
    ) -> Self {
        Self {
            env,
            skill_directory,
            max_rounds,
            bounded_only,
            ends_unworkable: false,
            session: None,
        }
    }

    /// The drive of the children of an attached session whose home is
    /// `session`: bounded, as a run nobody watches is, unless the person's
    /// `driver.spend` lets it spend with no limit stated (D33), and ending a
    /// turn it can't work failed, saying what would let it, where an
    /// unattended run's waits. The session's call is the host's now, and its
    /// child's driver is fixed, so nothing would take a waiting turn further
    /// (surface.md section 5).
    pub(crate) fn for_session_children(
        env: BTreeMap<String, String>,
        skill_directory: PathBuf,
        max_rounds: Option<u32>,
        session: crate::RunxPaths,
    ) -> Self {
        Self {
            ends_unworkable: true,
            session: Some(session),
            ..Self::new(env, skill_directory, max_rounds, true)
        }
    }

    /// Whether this turn is driven only on a model whose spend runx can
    /// bound: a session's child is unless its person's `driver.spend`, read
    /// now, says otherwise.
    fn bounded(&self) -> Result<bool, String> {
        let Some(session) = &self.session else {
            return Ok(self.bounded_only);
        };
        let drivers = crate::config::SessionDrivers::read(session, &self.env)
            .map_err(|error| error.to_string())?;
        Ok(self.bounded_only
            && !drivers
                .spends_unbounded()
                .map_err(|error| error.to_string())?)
    }

    /// The answer of a turn this drive can't work, for `why`: failed, for a
    /// drive that says so; none, so it waits, for any other.
    fn unworkable(&self, why: impl FnOnce() -> String) -> Option<JsonValue> {
        self.ends_unworkable
            .then(|| crate::execution::outcome::failed_answer(why(), None))
    }

    /// Whether the configured model runs on this machine, at a loopback
    /// endpoint. No configured model, or one that can't be read, is not.
    pub(crate) fn is_local(&self) -> bool {
        crate::agent_config::load_drive_config(&self.env, &self.skill_directory)
            .ok()
            .flatten()
            .is_some_and(|config| local_endpoint(&config))
    }

    /// Work `turn` with the configured model; `host` answers what its calls
    /// ask. Returns the turn's answer when the model finishes, and `None` when
    /// no model is configured or a call waits on a human, before or while
    /// the model works it.
    pub(crate) fn drive(
        &self,
        turn: &mut dyn Turn,
        host: &mut dyn Host,
    ) -> Result<Option<JsonValue>, RuntimeError> {
        let recorded_calls = turn.calls()?;
        if recorded_calls
            .iter()
            .any(|call| matches!(call.outcome, TurnCallOutcome::Pending { .. }))
        {
            return Ok(None);
        }
        let step_id = turn.step_id().to_owned();
        let request_id = turn.invocation().id.as_str().to_owned();
        let fail = |error: DriveError| {
            RuntimeError::drive_resolution(step_id.clone(), request_id.clone(), error)
        };
        let Some(config) = crate::agent_config::load_drive_config(&self.env, &self.skill_directory)
            .map_err(|error| {
                fail(DriveError::sanitized(format!(
                    "the drive's config is invalid: {error}"
                )))
            })?
        else {
            return Ok(self.unworkable(|| {
                "runx has no model set up to work this turn: set agent.provider and agent.model with `runx config set`, and the calls made after it are worked with it".to_owned()
            }));
        };
        // A run nobody watches calls only a model whose spend runx can bound,
        // read now, at this turn, and one that charges only within a money
        // limit the run states: on any other the turn is the host's.
        let bounded = self.bounded().map_err(|error| {
            fail(DriveError::sanitized(format!(
                "the person's driver.spend can't be read: {error}"
            )))
        })?;
        if bounded {
            // A session's child is the person's to let spend unbounded.
            let unbounded = if self.ends_unworkable {
                ", or `runx config set driver.spend unbounded` lets runx's model work a session's children with no limit"
            } else {
                ""
            };
            match config.pricing {
                None => {
                    return Ok(self.unworkable(|| {
                        format!(
                            "runx works a turn nobody watches only on a model whose spend it can bound, and {} on {} has no price: set agent.input_price and agent.output_price, in US dollars per million tokens, or serve a model on this machine{unbounded}, and the calls made after it are worked",
                            config.model,
                            config.provider.as_str()
                        )
                    }));
                }
                Some(pricing)
                    if pricing != crate::config::Pricing::default()
                        && turn.money_limit().is_none() =>
                {
                    return Ok(self.unworkable(|| {
                        format!(
                            "{} on {} charges, and this session states no money limit to bound it: save an authority with max_spend_micro_usd (`runx authority save <name> <file>`), then start the session with `runx mcp --authority <name>`{unbounded}",
                            config.model,
                            config.provider.as_str()
                        )
                    }));
                }
                Some(_) => {}
            }
        }
        // This agent harness starts each turn from its act alone, and has no tools
        // of its own and no second reviewer, so it meets only a fresh context.
        let requires = &turn.invocation().requires;
        if let Some(unmet) = requires
            .iter()
            .find(|requirement| !DRIVE_MEETS.contains(requirement))
        {
            return Ok(Some(crate::execution::outcome::failed_answer(
                format!("a driven turn can't meet {}", unmet.as_str()),
                Some(*unmet),
            )));
        }
        let envelope = &turn.invocation().envelope;
        if let Some(refusal) = kept_local(&config, envelope) {
            return Err(fail(refusal));
        }
        // What its model already said in this turn, which this pass takes
        // again in place of asking it, so it goes on from there: limited as
        // it was when its model was first asked, whatever the setting is
        // now, so a replayed reply meets the round it was given in. A turn
        // its calls recorded no limit for has none: one recorded before
        // runx kept the limit replays safely so, since no round it had is
        // then its last.
        let history = turn.model_history()?;
        let max_rounds = if history.calls > 0 {
            history.rounds
        } else {
            self.max_rounds
        };
        let replied_by = history.model;
        let replaying = history
            .replies
            .into_iter()
            .map(JsonValue::deserialize_into::<ModelReply>)
            .collect::<Result<VecDeque<_>, _>>()
            .map_err(|error| {
                RuntimeError::effect_state(
                    "replaying a turn",
                    format!("a model reply it kept can't be read: {error}"),
                )
            })?;
        let replayed = replaying
            .iter()
            .flat_map(|reply| reply.tool_uses.iter().map(|tool_use| tool_use.id.as_str()))
            .collect::<BTreeSet<_>>();
        // The calls the replies made are made again as the pass replays them,
        // so the prompt lists only the turn's others, as the first pass did.
        let earlier = recorded_calls
            .iter()
            .filter(|call| {
                call.call_id
                    .as_ref()
                    .is_none_or(|id| !replayed.contains(id.as_str()))
            })
            .collect::<Vec<_>>();
        drop(replayed);
        let model = caller(&config, turn.model_request_recorder()).map_err(&fail)?;
        let window = super::window::served_window(&config);
        let complete_schema = match &envelope.output_schema {
            Some(schema @ JsonValue::Object(_)) => schema.clone(),
            _ => runx_contracts::output_value_schema(envelope.output.as_ref()),
        };
        let single_round = max_rounds == Some(1);
        let final_result_output = envelope.output.clone();
        let final_result_schema = envelope.output_schema.clone();
        let holds = turn.holds();
        let mut calls = TurnCalls {
            turn,
            host,
            complete_schema,
            offered: Offered::default(),
            holds,
            inline_current: BTreeSet::new(),
            given: BTreeSet::new(),
            replaying,
            prior_model_usage: (history.calls, history.usage),
            visible_results: BTreeMap::new(),
            shown: projection::digests::Shown::default(),
            asked: false,
            fault: None,
        };
        calls.shown_opening();
        for result in &earlier {
            calls.present(result);
        }
        let tools = calls.visible_tools()?;
        // The turn's brief, whole: what it needs is never cut to fit, so where
        // it can't fit it isn't sent (below).
        let (prompt, bytes, can_work, sent) = {
            let mut given = BTreeSet::new();
            let invocation = calls.turn.invocation();
            let now = crate::time::now_in_words();
            // Every call the turn recorded, its earlier passes' too: what the
            // person decided of each is what the turn is asked from then on.
            let recorded = recorded_calls.iter().collect::<Vec<_>>();
            let prompt = build_prompt(
                &invocation.task,
                &invocation.envelope,
                (&earlier, &recorded),
                &mut given,
                brief::Shape {
                    can_read: !single_round,
                    rounds: max_rounds,
                    by_tool: !(single_round
                        && config.dialect == ModelDialect::ChatCompletionsSchema),
                    reaches_memory: !single_round && tools.iter().any(calls_memory),
                    now: Some(&now),
                },
            )
            .map_err(&fail)?;
            calls.inline_current.clone_from(&prompt.inline_current);
            calls.given = given;
            calls.offer(&tools)?;
            let can_work = !single_round
                && calls.offered.map().definitions().iter().any(|tool| {
                    !matches!(tool.name.as_str(), TURN_COMPLETE_TOOL | TURN_FORWARD_TOOL)
                });
            let sent = if single_round {
                let completion = calls.offered.map().filtered(|name| {
                    name == TURN_COMPLETE_TOOL || calls.forward_tool() == Some(name)
                });
                prompt.parts.sent(&completion, &prompt.turns)
            } else {
                prompt.parts.sent(calls.offered.map(), &prompt.turns)
            };
            let bytes = sent.total();
            (prompt, bytes, can_work, sent)
        };
        let mut counted = None;
        // A pass that takes its model's recorded replies again sends nothing
        // until they run out, and the loop holds each request it does send
        // to the window, so only a pass that opens by asking is refused here.
        if let Some(window) = window
            && calls.replaying.is_empty()
        {
            // Its server is asked to count only where the bound alone says
            // the opening doesn't fit: elsewhere nothing more is sent.
            if !fits_first_call(window, can_work, bytes, None) {
                counted = opening_count(&config, window, &calls, &prompt, single_round);
            }
            if !fits_first_call(window, can_work, bytes, counted) {
                let needs = super::window::needs(bytes, counted);
                let (reason, next) = if can_work {
                    window.opening_refusal(needs)
                } else {
                    window.refusal(needs)
                };
                let reason = format!("{reason}. {}", opening_parts(&sent));
                return Err(fail(DriveError::sanitized(reason).next(next)));
            }
        }
        let loop_config = AgentLoopConfig {
            model: config.model.clone(),
            pricing: config.pricing,
            max_rounds,
            limits: config.limits,
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: MAX_EMPTY_TURN_RESAMPLES,
            final_result_tool: TURN_COMPLETE_TOOL.to_owned(),
            final_result_output,
            final_result_schema,
            prompt: prompt.parts,
            window,
            counted,
        };
        let prompt = prompt.turns;
        drop(recorded_calls);
        let end = run_agent_loop(&loop_config, model.as_ref(), &mut calls, prompt);
        // A call's fault that is the run's, a stop or a record it couldn't
        // keep, is the run's to meet as it is: the run stays where it stood
        // for its next driver, never sealed as a turn that failed.
        if let Some(fault) = calls.fault.take() {
            return Err(fault);
        }
        let end = end.map_err(|error| {
            let failure = DriveError::bounded_failure(
                error.reason().seal_reason(),
                error.sanitized_message(),
                error.telemetry().clone(),
            );
            fail(match error.next_step() {
                Some(next) => failure.next(next),
                None => failure,
            })
        })?;
        // The model that answered: the one asked in this pass, else the one
        // whose recorded reply this pass took again, never today's in its
        // place.
        let answered_by = if calls.asked {
            config.model.clone()
        } else {
            replied_by.unwrap_or_else(|| config.model.clone())
        };
        end.answer
            .map(|answer| {
                // It states what it always meets, a fresh context, the
                // model that answered, what its calls to it used, and itself
                // as the host, through its provider.
                crate::execution::outcome::with_met_requirements(answer, &DRIVE_MEETS)
                    .and_then(|answer| {
                        crate::execution::outcome::with_stated_model(answer, &answered_by)
                    })
                    .and_then(|answer| {
                        crate::execution::outcome::with_stated_usage(
                            answer,
                            &turn_usage(&end.telemetry)?,
                        )
                    })
                    .and_then(|answer| {
                        crate::execution::outcome::with_stated_host(
                            answer,
                            &runx_contracts::TurnHost::Drive {
                                provider: config.provider.clone(),
                            },
                        )
                    })
            })
            .transpose()
            .map_err(|message| fail(DriveError::sanitized(message)))
    }
}

/// What the pass that answered used, as its loop counted it: the same
/// record a pass that fails leaves.
fn turn_usage(
    telemetry: &super::agent::AgentExecutionTelemetry,
) -> Result<runx_contracts::TurnUsage, String> {
    telemetry
        .usage()
        .ok_or_else(|| "an answered pass counts the model call that answered it".to_owned())
}

/// What a driven turn meets of a turn's requirements: it starts each
/// turn from its act alone.
const DRIVE_MEETS: [runx_contracts::TurnRequirement; 1] =
    [runx_contracts::TurnRequirement::FreshContext];

/// The model's tool calls, made through the turn it works.
struct TurnCalls<'a> {
    turn: &'a mut dyn Turn,
    host: &'a mut dyn Host,
    /// The output an answer is checked against. `turn_complete` is shown
    /// it less each field runx states.
    complete_schema: JsonValue,
    /// The turn's tools as its model is offered them, with the turn's
    /// controls: the engine's projection, the same for every model.
    offered: Offered,
    /// What the turn's workspace holds, read once as the pass opens.
    holds: Option<String>,
    /// The digests of the manuals the model has been given this pass.
    given: BTreeSet<String>,
    /// Current context already present in the model's first request.
    inline_current: BTreeSet<usize>,
    /// The replies its model already gave in this turn, not yet taken again.
    replaying: VecDeque<ModelReply>,
    prior_model_usage: (u64, Option<CallUsage>),
    /// Calls represented in this pass's transcript, keyed by their locator
    /// index. The value records whether their exact output can be forwarded.
    visible_results: BTreeMap<u32, bool>,
    /// The digests its model has been shown, and when: what each reply it
    /// gives is taken back against.
    shown: projection::digests::Shown,
    /// Whether this pass asked its model, past the replies it took again.
    asked: bool,
    /// The fault a call met that is the run's, not its model's: a stop, or
    /// a record it couldn't keep. The turn raises it once its loop ends.
    fault: Option<RuntimeError>,
}

impl TurnCalls<'_> {
    fn present(&mut self, call: &TurnCallResult) {
        let forwardable = match &call.outcome {
            TurnCallOutcome::Completed { output, .. } => {
                validate_output_schema_value(&self.complete_schema, output).is_ok()
            }
            _ => false,
        };
        self.visible_results.insert(call.index, forwardable);
        if let TurnCallViewOutcome::Completed { output, .. } = projection::model_view(call).outcome
        {
            self.shown.gather_object(&output);
        }
    }

    /// The digests the turn's opening shows its model: its act's inputs and
    /// its context entries, as the brief gives them, whole or as lines it
    /// reads. A turn's context is fixed when it opens, so each is shown from
    /// before its first reply.
    fn shown_opening(&mut self) {
        let envelope = &self.turn.invocation().envelope;
        self.shown.gather_object(&envelope.inputs);
        for entry in envelope
            .current_context
            .iter()
            .chain(&envelope.historical_context)
        {
            self.shown.gather_object(&projection::brief::shown(entry));
        }
    }

    /// `input` as runx takes it from its model: each digest it named by its
    /// start, whole again, against what it had been shown when it replied.
    /// A script's source names none, since it is never rewritten: a digest
    /// it needs is passed in its inputs.
    fn taken_back(&self, script: bool, input: &mut JsonValue) -> Result<(), String> {
        self.shown.take_back(input)?;
        if script
            && let Some(JsonValue::String(source)) =
                input.as_object().and_then(|input| input.get("source"))
            && let Some(named) = self.shown.named_within(source)
        {
            return Err(format!(
                "the script's source names {named}, a digest by its start, which runx takes back whole only as a value: pass it in the script's inputs and read it there."
            ));
        }
        Ok(())
    }

    /// The calls the turn admits as it opens. A load never adds one a model
    /// is offered, since `skill_call` calls what it binds.
    fn visible_tools(&self) -> Result<Vec<runx_contracts::TurnTool>, RuntimeError> {
        self.turn.tools_for(Some(&|_| false))
    }

    fn offer(&mut self, tools: &[runx_contracts::TurnTool]) -> Result<(), RuntimeError> {
        let envelope = &self.turn.invocation().envelope;
        let unread = envelope.current_context.len() > self.inline_current.len()
            || !envelope.historical_context.is_empty();
        self.offered = Offered::new(
            tools,
            Some(&crate::answer_schema::shown(&self.complete_schema)),
            unread,
            self.holds.as_deref(),
        )?;
        Ok(())
    }
}

/// The projection's calls, made through the turn runx's own driver works.
struct InTurn<'a> {
    turn: &'a mut dyn Turn,
    host: &'a mut dyn Host,
    /// The latest call this pass's transcript holds. A read sees no call
    /// after it, so a reply a pass replays reads what it read when it was
    /// made, never a call made after it.
    shown: Option<u32>,
}

impl TurnCaller for InTurn<'_> {
    fn call(
        &mut self,
        id: String,
        tool: &runx_contracts::TurnTool,
        input: JsonObject,
    ) -> Result<TurnCallResult, RuntimeError> {
        // Made under the id its model gave it, a call made again as a pass
        // replays its reply is the call it was: its result, or, claimed and
        // unsettled, taken further by its act's evidence.
        self.turn
            .call(&mut *self.host, Some(id), tool.target.clone(), input)
    }

    fn read(
        &mut self,
        locator: &str,
        offset: u64,
        limit: Option<u64>,
    ) -> Result<runx_contracts::TurnReadPage, RuntimeError> {
        let later = match runx_contracts::TurnLocator::parse(locator) {
            Some(runx_contracts::TurnLocator::Call(index)) => {
                self.shown.is_none_or(|shown| index > shown)
            }
            _ => false,
        };
        if later {
            return Err(RuntimeError::ContinuationRejected {
                reason: format!(
                    "turn {} holds no {locator}: read a locator its status lists, an input of its act as input:<name>, or one of its calls as call:<index>",
                    self.turn.invocation().id
                ),
            });
        }
        self.turn.read(locator, offset, limit, true)
    }
}

impl ToolExecutor for TurnCalls<'_> {
    fn tools(&self) -> &AgentToolNameMap {
        self.offered.map()
    }

    fn model_calling(&mut self, most_micro_usd: Option<u64>) -> Result<(), ModelMeterError> {
        self.asked = true;
        self.shown.replying();
        self.turn
            .reserve_model_call(most_micro_usd)
            .map_err(|error| match error {
                RuntimeError::CostLimitExceeded { reason, .. } => {
                    ModelMeterError::OverLimit(reason)
                }
                _ => ModelMeterError::NotRecorded,
            })
    }

    fn model_called(
        &mut self,
        call: runx_contracts::ModelCall,
        reply: Option<&ModelReply>,
    ) -> Result<(), ModelMeterError> {
        let reply = reply
            .map(serde_json::to_vec)
            .transpose()
            .map_err(|_| ModelMeterError::NotRecorded)?;
        self.turn
            .record_model_call(call, reply.as_deref())
            .map_err(|_| ModelMeterError::NotRecorded)
    }

    fn replayed(&mut self) -> Option<ModelReply> {
        let reply = self.replaying.pop_front();
        if reply.is_some() {
            self.shown.replying();
        }
        reply
    }

    fn prior_model_usage(&self) -> (u64, Option<CallUsage>) {
        self.prior_model_usage
    }

    fn forward_tool(&self) -> Option<&str> {
        self.offered
            .offers(TURN_FORWARD_TOOL)
            .then_some(TURN_FORWARD_TOOL)
    }

    fn complete(&mut self, tool: &str, input: &JsonValue) -> Result<JsonValue, Unresolved> {
        if tool != TURN_COMPLETE_TOOL {
            return self.forwarded(input).map_err(Unresolved::from);
        }
        // A digest the answer names by its start is that digest before the
        // answer is checked. One that names a digest it wasn't shown is
        // refused, and refused again until its model is shown more. A
        // forwarded result is the call's own, and never taken back.
        let mut answer = input.clone();
        match self.shown.take_back(&mut answer) {
            Ok(()) => Ok(answer),
            Err(message) => Err(Unresolved {
                message,
                again: runx_contracts::to_canonical_bytes(input).ok().map(|bytes| {
                    format!(
                        "{}@{}",
                        runx_contracts::sha256_prefixed(&bytes),
                        self.shown.seen()
                    )
                }),
            }),
        }
    }

    fn admitted_tool_name(&self, tool: &str) -> Option<String> {
        self.offered.offers(tool).then(|| tool.to_owned())
    }

    // The loop ends the turn on its final tool; it never runs here.
    fn execute(
        &mut self,
        tool: &str,
        id: &str,
        input: &JsonValue,
    ) -> Result<ToolOutcome, RuntimeError> {
        match self.make(tool, id, input) {
            Err(error) if error.is_fatal_step_fault() => {
                let failure = error.failure();
                self.fault = Some(error);
                Err(RuntimeError::Failed(Box::new(failure)))
            }
            made => made,
        }
    }
}

impl TurnCalls<'_> {
    /// The answer `turn_forward` names: a completed call's result, whole.
    fn forwarded(&mut self, input: &JsonValue) -> Result<JsonValue, String> {
        let completion = input
            .clone()
            .deserialize_into::<TurnOutput>()
            .map_err(|_| "turn_forward takes only from, a completed call locator.".to_owned())?;
        let TurnOutput::Call { from } = &completion else {
            return Err("turn_forward takes only from, a completed call locator.".to_owned());
        };
        // A completed call whose result isn't this turn's answer is refused
        // as that, so its model makes the call whose result is.
        if let Some(runx_contracts::TurnLocator::Call(index)) =
            runx_contracts::TurnLocator::parse(from.as_str())
            && self.visible_results.get(&index) == Some(&false)
            && matches!(
                self.turn
                    .call_at(index)
                    .map_err(|error| error.to_string())?
                    .map(|call| call.outcome),
                Some(runx_contracts::TurnCallOutcome::Completed { .. })
            )
        {
            return Err(format!(
                "{from} completed, but its result isn't this turn's answer: it doesn't meet the answer's schema. Make a call whose result does, or answer with turn_complete."
            ));
        }
        crate::execution::engine::turn::completion_output(completion, |index| {
            if self.visible_results.get(&index) != Some(&true) {
                return Ok(None);
            }
            self.turn
                .call_at(index)
                .map(|call| call.as_ref().map(TurnCallView::from))
                .map_err(|error| error.to_string())
        })
        .map(JsonValue::Object)
    }

    /// Make the model's call `id` of `tool` with `input`.
    fn make(
        &mut self,
        tool: &str,
        id: &str,
        input: &JsonValue,
    ) -> Result<ToolOutcome, RuntimeError> {
        let outcome = |read: projection::Read| ToolOutcome::Result {
            content: read.content,
            is_error: read.is_error,
            guidance: read.guidance,
        };
        // What it sends is taken back before anything reads it. A locator is
        // no digest.
        let mut input = input.clone();
        if tool != TURN_READ_TOOL {
            let script = self
                .offered
                .tool(tool)
                .is_some_and(|called| called.target == runx_contracts::CallTarget::Script);
            if let Err(refusal) = self.taken_back(script, &mut input) {
                return Ok(ToolOutcome::Result {
                    content: refusal,
                    is_error: true,
                    guidance: None,
                });
            }
        }
        let input = &input;
        let mut through = InTurn {
            turn: &mut *self.turn,
            host: &mut *self.host,
            shown: self.visible_results.keys().next_back().copied(),
        };
        if tool == TURN_READ_TOOL {
            return projection::turn_read(&self.offered, &mut through, input).map(outcome);
        }
        if tool == SKILL_CALL_TOOL {
            let called = projection::skill_call(&self.offered, &mut through, id, input)?;
            let (result, read) = projection::skill_called(called, &mut self.given, true)?;
            if let Some(result) = &result {
                self.present(result);
            }
            return Ok(read.map_or(ToolOutcome::Paused, outcome));
        }
        // A call the turn admits and a model is no longer offered, a load or
        // what one bound, is still the call it was when a pass replays it.
        let kept;
        let called = match self.offered.tool(tool) {
            Some(called) => called,
            None => {
                kept = through
                    .turn
                    .tools()?
                    .into_iter()
                    .find(|kept| kept.name.as_str() == tool)
                    .ok_or_else(|| {
                        RuntimeError::effect_state(
                            "a driven turn's call",
                            format!("{tool} is not a call the turn offers"),
                        )
                    })?;
                &kept
            }
        };
        let input = projection::meant(
            Some(&called.input_schema),
            input.as_object().cloned().unwrap_or_default(),
        );
        let whose = self.offered.whose(tool, &input);
        let mut result = through.call(id.to_owned(), called, input)?;
        // A call refused for fields it doesn't take is told whose they are,
        // which only the model's offer knows: the turn's controls among it.
        if let (TurnCallOutcome::Refused { reason }, Some(whose)) = (&mut result.outcome, whose)
            && let Some(told) = runx_contracts::schema::NonEmptyString::new(format!(
                "{}. {whose}",
                reason.as_str().trim_end_matches('.')
            ))
        {
            *reason = told;
        }
        self.present(&result);
        Ok(projection::presented(&result, &mut self.given, true)?
            .map_or(ToolOutcome::Paused, outcome))
    }
}

/// Whether the configured model is served from this machine.
fn local_endpoint(config: &DriveConfig) -> bool {
    url::Url::parse(&config.endpoint_url)
        .ok()
        .and_then(|endpoint| endpoint.host_str().map(str::to_owned))
        .is_some_and(|host| {
            host == "localhost"
                || host
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|address| address.is_loopback())
        })
}

/// What a model served elsewhere may not be given: the first context entry
/// or project file scoped to stay on this machine, refused by its name.
fn kept_local(config: &DriveConfig, envelope: &AgentContextEnvelope) -> Option<DriveError> {
    if local_endpoint(config) {
        return None;
    }
    let local_only = |sharing: &runx_contracts::ContextSharing| {
        *sharing == runx_contracts::ContextSharing::LocalOnly
    };
    let elsewhere = |name: String| {
        format!("{name} is kept on this machine, and the configured model is served from elsewhere")
    };
    if let Some(entry) = envelope
        .current_context
        .iter()
        .chain(&envelope.historical_context)
        .find(|entry| local_only(&entry.labels.sharing))
    {
        return Some(
            DriveError::sanitized(elsewhere(format!("the {} context entry", entry.r#type))).next(
                "use a model served on this machine, or leave the entry out of the run's context",
            ),
        );
    }
    envelope
        .voice_profile
        .iter()
        .chain(envelope.context.iter().flat_map(|profiles| {
            profiles
                .memory
                .iter()
                .chain(profiles.conventions.iter())
                .chain(profiles.instructions.iter())
        }))
        .find(|profile| local_only(&profile.sharing))
        .map(|profile| {
            DriveError::sanitized(elsewhere(profile.path.to_string())).next(
                "use a model served on this machine, or set profile.sharing to configured_model so the project's files reach the configured model",
            )
        })
}

/// The configured dialect's caller over the configured transport.
fn caller(
    config: &DriveConfig,
    record: Option<ModelRequestRecorder>,
) -> Result<Box<dyn ModelCaller>, DriveError> {
    match config.auth_mode {
        DriveAuthMode::LocalNone => speak(
            config,
            ModelTransport {
                transport: ReqwestHttpTransport::for_exact_loopback_agent(&config.endpoint_url)
                    .map_err(|_| DriveError::sanitized("local model endpoint is invalid"))?
                    .with_request_timeout(config.limits.request_timeout),
                record,
            },
        ),
        DriveAuthMode::ApiKey => speak(
            config,
            ModelTransport {
                transport: ReqwestHttpTransport::for_drive()
                    .map_err(|_| DriveError::sanitized("the drive's transport is unavailable"))?
                    .with_request_timeout(config.limits.request_timeout),
                record,
            },
        ),
    }
}

struct ModelTransport<T> {
    transport: T,
    record: Option<ModelRequestRecorder>,
}

impl<T: RuntimeHttpTransport> RuntimeHttpTransport for ModelTransport<T> {
    /// The request is kept before it's sent, so a call the provider saw is
    /// never one runx can't show.
    fn send(&self, request: RuntimeHttpRequest) -> Result<RuntimeHttpResponse, RuntimeHttpError> {
        if let Some((record, body)) = self.record.as_ref().zip(request.body.as_ref()) {
            record(body.as_bytes()).map_err(|_| RuntimeHttpError::ModelRequestRecord)?;
        }
        self.transport.send(request)
    }
}

fn speak<T: crate::http::RuntimeHttpTransport + 'static>(
    config: &DriveConfig,
    transport: T,
) -> Result<Box<dyn ModelCaller>, DriveError> {
    let (endpoint, model) = (config.endpoint_url.clone(), config.model.clone());
    Ok(match config.dialect {
        ModelDialect::AnthropicMessages => {
            let key = config.api_key.clone().ok_or_else(|| {
                DriveError::sanitized("the anthropic_messages dialect requires an API key")
            })?;
            Box::new(AnthropicMessagesCaller::new(
                transport, endpoint, key, model,
            ))
        }
        ModelDialect::OpenAiResponses => {
            let key = config.api_key.clone().ok_or_else(|| {
                DriveError::sanitized("the openai_responses dialect requires an API key")
            })?;
            Box::new(OpenAiResponsesCaller::new(transport, endpoint, key, model))
        }
        ModelDialect::ChatCompletions | ModelDialect::ChatCompletionsSchema => Box::new(
            ChatCompletionsCaller::new(transport, endpoint, config.api_key.clone(), model)
                .thinking(config.thinking)
                .structured_final(config.dialect == ModelDialect::ChatCompletionsSchema),
        ),
    })
}

/// Whether a count of a turn's opening costs nothing outside the run's
/// record: its model is served at this machine's own address and runx is
/// told no price for it. One priced, or served elsewhere, sizes its opening
/// from the bound, as a hosted model's larger window allows.
fn counts_free(config: &DriveConfig) -> bool {
    config
        .pricing
        .is_none_or(|pricing| pricing == crate::config::Pricing::default())
        && local_endpoint(config)
}

fn fits_first_call(
    window: super::window::ModelWindow,
    can_work: bool,
    bytes: u64,
    counted: Option<(u64, u64)>,
) -> bool {
    let tokens = super::window::needs(bytes, counted);
    if can_work {
        window.fits_opening(tokens)
    } else {
        window.fits(tokens)
    }
}

/// What the turn's model's server counts of its opening before any context
/// is given, with that request's bytes: the opening is sized from the
/// server's own count, and only its context is counted as densely as any
/// request runs. Asked once for each model and fixed part (its policy,
/// instructions and tools), with nothing asked of the model, and kept while
/// this runx runs; the server keeps what it counted, so the turn's own request
/// reuses that work. A server that doesn't count leaves the bound in its place.
/// Asked only where the bound alone leaves the turn's context out, and only
/// of a model this machine serves at no price (`counts_free`).
fn opening_count(
    config: &DriveConfig,
    window: super::window::ModelWindow,
    calls: &TurnCalls<'_>,
    base: &Prompt,
    single_round: bool,
) -> Option<(u64, u64)> {
    use sha2::{Digest, Sha256};
    use std::sync::{Mutex, OnceLock};
    type Counts = BTreeMap<[u8; 32], (u64, u64)>;
    static COUNTED: OnceLock<Mutex<Counts>> = OnceLock::new();
    // As many as a long-running runx's methods open with; more starts over.
    const KEPT: usize = 256;

    if !counts_free(config) {
        return None;
    }

    let completion;
    let tools = if single_round {
        completion = calls
            .offered
            .map()
            .filtered(|name| name == TURN_COMPLETE_TOOL || calls.forward_tool() == Some(name));
        &completion
    } else {
        calls.offered.map()
    };
    let AgentTurn::System(system) = base.turns.first()? else {
        return None;
    };
    let turns = [
        AgentTurn::System(system.clone()),
        AgentTurn::User(String::new()),
    ];
    let mut key = Sha256::new();
    for part in [&config.model, &config.endpoint_url] {
        key.update(part.as_bytes());
        key.update([0]);
    }
    if let AgentTurn::System(system) = &turns[0] {
        key.update(system.as_bytes());
    }
    for tool in tools.definitions() {
        for part in [tool.name.as_bytes(), tool.description.as_bytes()] {
            key.update(part);
            key.update([0]);
        }
        key.update(serde_json::to_vec(&tool.input_schema).ok()?);
    }
    let key: [u8; 32] = key.finalize().into();
    let kept = COUNTED.get_or_init(Mutex::default);
    if let Some(found) = kept.lock().ok()?.get(&key) {
        return Some(*found);
    }
    let bytes = base.parts.sent(tools, &turns).total();
    let ask = super::agent_loop::ModelAsk {
        output_tokens: 1,
        required_tool: None,
    };
    let tokens = match caller(config, None).ok()?.reply(tools, &turns, &ask) {
        Ok(reply) => reply.usage.map(|usage| usage.input_tokens),
        Err(RuntimeError::ModelReplyCut { input_tokens, .. }) => input_tokens,
        Err(_) => None,
    }?;
    // A count its server cut to the window counts what it kept, not this.
    if window.cut(bytes, tokens) {
        return None;
    }
    let mut kept = kept.lock().ok()?;
    if kept.len() >= KEPT {
        kept.clear();
    }
    kept.insert(key, (tokens, bytes));
    Some((tokens, bytes))
}

/// What a turn's opening is made of, in tokens by the bound, largest first,
/// for a refusal to say what didn't fit.
fn opening_parts(sent: &runx_contracts::ModelCallSent) -> String {
    let mut parts = [
        ("runx's own words", sent.policy),
        ("its instructions", sent.instructions),
        ("the manuals it loaded", sent.manuals),
        ("its inputs and context", sent.context),
        ("the calls it made", sent.calls),
        ("its tools", sent.tools),
    ];
    parts.sort_by_key(|(_, bytes)| std::cmp::Reverse(*bytes));
    let said = parts
        .iter()
        .filter(|(_, bytes)| *bytes > 0)
        .map(|(part, bytes)| format!("{part} about {}", super::window::needs(*bytes, None)))
        .collect::<Vec<_>>();
    format!("Its opening is {} tokens", said.join(", "))
}

/// Whether `tool` is a call on memory: one of its methods, offered to the
/// turn as a skill's.
fn calls_memory(tool: &runx_contracts::TurnTool) -> bool {
    matches!(
        &tool.target,
        runx_contracts::CallTarget::Skill { skill, .. }
            if skill.as_str().split('#').next() == Some(crate::loop_file::MEMORY_PACKAGE)
    )
}

/// The act's brief, as runx's driver sends it: the system's text, the
/// conversation's earlier turns where there is one, and the person's turn
/// now.
fn build_prompt(
    task: &runx_contracts::schema::NonEmptyString,
    envelope: &runx_contracts::AgentContextEnvelope,
    calls: (&[&TurnCallResult], &[&TurnCallResult]),
    given: &mut BTreeSet<String>,
    shape: brief::Shape<'_>,
) -> Result<Prompt, DriveError> {
    let brief = brief::brief(task, envelope, calls, given, shape).map_err(DriveError::sanitized)?;
    // The conversation's earlier turns go as its own turns, between the
    // system's text and the person's turn now.
    let earlier = brief.earlier.len();
    let mut turns = Vec::with_capacity(earlier + 2);
    turns.push(AgentTurn::System(brief.system));
    turns.extend(brief.earlier.into_iter().map(|said| match said {
        brief::Said::Person(text) => AgentTurn::User(text),
        brief::Said::Runx(text) => AgentTurn::Assistant(Box::new(super::agent_loop::ModelReply {
            text: Some(text),
            ..Default::default()
        })),
    }));
    turns.push(AgentTurn::User(brief.opening));
    Ok(Prompt {
        parts: PromptParts {
            instructions: brief.instructions_bytes,
            manuals: brief.manuals_bytes,
            calls: brief.calls_bytes,
            earlier,
        },
        turns,
        inline_current: brief.inline_current,
    })
}

/// A turn's prompt: its opening turns, the sizes of the parts they were
/// assembled from, which each model call's record keeps, and the current
/// context entries it already holds whole.
struct Prompt {
    turns: Vec<AgentTurn>,
    parts: PromptParts,
    inline_current: BTreeSet<usize>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execution::engine::turn::projection::{
        CALL_START_CHARS, load_guidance, meant, model_view, project_operation,
    };
    use runx_contracts::{CallTarget, LoadedPackage, OutputField, TurnLoad};

    #[test]
    fn an_optional_field_a_model_sends_empty_is_one_it_left_out()
    -> Result<(), Box<dyn std::error::Error>> {
        let schema: JsonValue = serde_json::from_value(serde_json::json!({
            "type": "object",
            "required": ["text", "level"],
            "properties": {
                "text": {"type": "string", "minLength": 1},
                "level": {"type": "string", "enum": ["personal", "workspace"]},
                "brand": {"type": "string", "pattern": "^[a-z]+$"},
                "supersedes": {"type": "string", "pattern": "^memory:"},
                "note": {"type": "string"},
            },
        }))?;
        let sent: JsonValue = serde_json::from_value(serde_json::json!({
            "text": "", "level": "workspace", "brand": "", "supersedes": "", "note": "", "other": "",
        }))?;
        let meant = meant(
            schema.as_object(),
            sent.as_object().cloned().ok_or("an object")?,
        );
        // A required field, one that takes an empty string, and one the
        // schema doesn't name go as sent, for the call's schema to decide.
        let expected: JsonValue = serde_json::from_value(serde_json::json!({
            "text": "", "level": "workspace", "note": "", "other": "",
        }))?;
        assert_eq!(JsonValue::Object(meant), expected);
        Ok(())
    }

    use runx_contracts::schema::NonEmptyString;
    use runx_contracts::{
        AgentContextProfiles, ContextEntry, ContextEntrySchema, ContextOrigin, ContextProducer,
        ExecutionLocation, ProfileFile, ProvenanceEntry,
    };

    #[test]
    fn every_entry_a_turn_is_given_is_whole_whatever_its_size() -> Result<(), DriveError> {
        let entry = |bytes| {
            let mut entry = context_entry();
            entry
                .data
                .insert("content".to_owned(), JsonValue::String("x".repeat(bytes)));
            entry
        };
        let envelope = prompt_envelope(
            "Review",
            JsonObject::new(),
            vec![entry(64), entry(16_000), entry(256)],
        );
        let prompt = build_prompt(
            &non_empty("review"),
            &envelope,
            (&[], &[]),
            &mut BTreeSet::new(),
            brief::Shape {
                can_read: true,
                rounds: None,
                by_tool: true,
                reaches_memory: true,
                now: None,
            },
        )?;
        assert_eq!(prompt.inline_current, BTreeSet::from([0, 1, 2]));
        let [AgentTurn::System(instructions), AgentTurn::User(open)] = prompt.turns.as_slice()
        else {
            return Err(DriveError::sanitized("prompt roles changed"));
        };
        // A skill's guidance is given whole beside the task, whatever its size.
        assert_eq!(instructions.matches(&"x".repeat(16_000)).count(), 1);
        // With nothing left to read, nothing says how to read it.
        assert!(!open.contains(TURN_READ_TOOL), "{open}");
        assert!(!instructions.contains(TURN_READ_TOOL), "{instructions}");
        Ok(())
    }

    #[test]
    fn a_turn_that_cannot_read_is_shown_no_lines_to_read() -> Result<(), DriveError> {
        let mut envelope = prompt_envelope("Review", JsonObject::new(), vec![context_entry()]);
        envelope.historical_context = vec![context_entry()];
        let opening = |can_read| -> Result<String, DriveError> {
            let prompt = build_prompt(
                &non_empty("review"),
                &envelope,
                (&[], &[]),
                &mut BTreeSet::new(),
                brief::Shape {
                    can_read,
                    rounds: None,
                    by_tool: true,
                    reaches_memory: true,
                    now: None,
                },
            )?;
            Ok(prompt
                .turns
                .iter()
                .map(|turn| match turn {
                    AgentTurn::System(text) | AgentTurn::User(text) => text.as_str(),
                    _ => "",
                })
                .collect::<Vec<_>>()
                .join("\n"))
        };
        let reads = opening(true)?;
        assert!(reads.contains("<earlier>") && reads.contains("- historical:0: "));
        assert!(reads.contains(TURN_READ_TOOL));
        let cannot = opening(false)?;
        assert!(!cannot.contains("historical"), "{cannot}");
        assert!(!cannot.contains(TURN_READ_TOOL), "{cannot}");
        Ok(())
    }

    #[test]
    fn an_opening_too_large_says_what_its_made_of_largest_first() {
        let sent = runx_contracts::ModelCallSent {
            policy: 400,
            instructions: 8_000,
            manuals: 0,
            context: 40_000,
            calls: 0,
            tools: 2_000,
            transcript: 0,
        };
        let said = opening_parts(&sent);
        let context = said.find("its inputs and context").unwrap_or(usize::MAX);
        let instructions = said.find("its instructions").unwrap_or(usize::MAX);
        let tools = said.find("its tools").unwrap_or(usize::MAX);
        assert!(context < instructions && instructions < tools, "{said}");
        assert!(!said.contains("manuals"), "{said}");
    }

    /// The conversation's opening on qwen3-8b at its 40,960 tokens, as walked
    /// on 25 November: its instructions and 53 tools make 68 KB, which the
    /// densest bound alone counts as filling the opening's two thirds, so its
    /// context went unsaid; its server counted that fixed part at 16,067
    /// tokens, which leaves the context room.
    #[test]
    fn an_opening_its_server_counted_gives_its_context_what_the_bound_alone_would_not() {
        use super::super::window::{ModelWindow, WindowFrom};
        let window = ModelWindow {
            tokens: 40_960,
            from: WindowFrom::Ollama,
        };
        let fixed = 68_159;
        let counted = Some((16_067, fixed));
        let context = 12_000;
        assert!(!fits_first_call(window, true, fixed + context, None));
        assert!(fits_first_call(window, true, fixed + context, counted));
        // Context past what the count leaves is still kept out.
        assert!(!fits_first_call(window, true, fixed + 40_000, counted));
    }

    #[test]
    fn prompt_carries_instructions_directive_and_inputs() -> Result<(), DriveError> {
        let mut inputs = JsonObject::new();
        inputs.insert(
            "issue_title".to_owned(),
            JsonValue::String("bug report".to_owned()),
        );
        let mut envelope = prompt_envelope("Triage", inputs, Vec::new());
        envelope.output = Some(runx_contracts::DeclaredOutputs::from([(
            "classification".to_owned(),
            OutputField {
                schema: JsonObject::from([(
                    "type".to_owned(),
                    JsonValue::String("object".to_owned()),
                )]),
                ..Default::default()
            },
        )]));
        let Prompt { turns: prompt, .. } = build_prompt(
            &non_empty("classify"),
            &envelope,
            (&[], &[]),
            &mut BTreeSet::new(),
            brief::Shape {
                can_read: true,
                rounds: None,
                by_tool: true,
                reaches_memory: true,
                now: None,
            },
        )?;
        let [AgentTurn::System(instructions), AgentTurn::User(prompt)] = prompt.as_slice() else {
            return Err(DriveError::sanitized("prompt roles changed"));
        };
        assert!(instructions.contains("<task name=\"classify\">\nTriage\n</task>"));
        assert!(!instructions.contains("bug report") && !instructions.contains("issue_title"));
        assert!(!prompt.contains("Triage"));
        assert!(
            !prompt.contains("classification"),
            "the answer schema travels only on turn_complete"
        );
        assert!(
            prompt.starts_with("<given>\n{\"issue_title\":\"bug report\"}\n</given>"),
            "{prompt:?}"
        );
        assert!(prompt.ends_with(&format!(
            "Do the task in <task> on what is given here, and answer with {TURN_COMPLETE_TOOL}."
        )));
        Ok(())
    }

    #[test]
    fn prompt_gives_current_context_whole_and_indexes_earlier_context() -> Result<(), DriveError> {
        let mut inputs = JsonObject::new();
        inputs.insert(
            "objective".to_owned(),
            JsonValue::String("review product taste".to_owned()),
        );
        let mut envelope = prompt_envelope("Review", inputs, vec![context_entry()]);
        envelope.act = Some(runx_contracts::CallAct {
            form: runx_contracts::ActForm::Observation,
            purpose: non_empty("Review the product using the supplied taste profile."),
            reason: None,
            target: None,
            decision: None,
            previous: None,
        });
        let mut historical = context_entry();
        historical.data.insert(
            "content".to_owned(),
            JsonValue::String("An older note.".to_owned()),
        );
        envelope.historical_context = vec![historical];
        let mut oversized = context_entry();
        oversized.data.insert(
            "content".to_owned(),
            JsonValue::String(format!("Large note {}", "x".repeat(2048))),
        );
        envelope.current_context.push(oversized);
        envelope.provenance = vec![ProvenanceEntry {
            input: non_empty("rubric"),
            output: non_empty("research.packet"),
            from_step: Some("research".to_owned()),
            artifact_id: Some("sha256:artifact".to_owned()),
            receipt_id: Some("rx_receipt".to_owned()),
        }];
        envelope.context = Some(AgentContextProfiles {
            memory: Some(profile_file(
                "MEMORY.md",
                "Remember the product constraint.",
            )),
            conventions: Some(profile_file("CONVENTIONS.md", "Prefer typed boundaries.")),
            instructions: vec![profile_file(
                "AGENTS.md",
                "Quote prices from the current list.",
            )],
        });
        envelope.voice_profile = Some(profile_file("VOICE.md", "Write with direct clarity."));
        envelope.execution_location = Some(ExecutionLocation {
            skill_directory: non_empty("/workspace/skills/review"),
            tool_roots: Some(vec![non_empty("/workspace/tools")]),
        });
        let Prompt {
            turns: prompt,
            inline_current: inline,
            ..
        } = build_prompt(
            &non_empty("review"),
            &envelope,
            (&[], &[]),
            &mut BTreeSet::new(),
            brief::Shape {
                can_read: true,
                rounds: None,
                by_tool: true,
                reaches_memory: true,
                now: None,
            },
        )?;

        assert_eq!(inline, BTreeSet::from([0, 1]));
        let [AgentTurn::System(instructions), AgentTurn::User(prompt)] = prompt.as_slice() else {
            return Err(DriveError::sanitized("prompt roles changed"));
        };
        // What's asked first, apart; the project's files and what's known
        // in the person's turn; guidance and runx's rule in the system's.
        assert!(prompt.starts_with(
            "<asked>\nReview the product using the supplied taste profile.\n</asked>\n\n<given>"
        ));
        assert!(!instructions.contains("Review the product using the supplied taste profile."));
        assert!(!instructions.contains("Remember the product constraint."));
        assert!(!instructions.contains("Prefer typed boundaries."));
        assert!(!instructions.contains("Write with direct clarity."));
        assert!(instructions.ends_with(&format!("<runx>\n{}\n</runx>", brief::CONTEXT_POLICY)));
        assert!(!prompt.contains(brief::CONTEXT_POLICY));
        assert!(instructions.contains(
            "<guidance>\nWhat it is: Context skill taste-profile: the product's taste in layout\n"
        ));
        assert_eq!(instructions.matches("Prefer clear hierarchy.").count(), 1);
        assert!(!prompt.contains("Prefer clear hierarchy."));
        assert!(!prompt.contains("current:0") && !instructions.contains("current:0"));
        assert!(prompt.contains("<earlier>") && prompt.contains("- historical:0: "));
        assert!(!prompt.contains("An older note."));
        assert!(instructions.contains("Large note"));
        assert!(prompt.contains(TURN_READ_TOOL));
        assert!(prompt.contains(
            "<project path=\"MEMORY.md\">\nRemember the product constraint.\n</project>"
        ));
        assert!(
            prompt.contains(
                "<project path=\"CONVENTIONS.md\">\nPrefer typed boundaries.\n</project>"
            )
        );
        // runx drives the turn, so it is its host: its model reads the
        // project's instructions, once.
        assert_eq!(
            prompt
                .matches("Quote prices from the current list.")
                .count(),
            1,
            "{prompt}"
        );
        assert!(prompt.contains("<voice path=\"VOICE.md\">\nWrite with direct clarity.\n</voice>"));
        // What runx keeps for itself stays in its record: where an input came
        // from and the receipts behind it, the step's id, and whom an entry
        // may be shared with never reach the model.
        for kept in [
            "rx_receipt",
            "sha256:artifact",
            "provenance",
            "\"step_id\"",
            "\"sharing\"",
            "/workspace/skills/review",
            "trust_boundary",
        ] {
            assert!(!prompt.contains(kept), "{kept} in {prompt}");
        }
        assert!(prompt.ends_with("Answer what was asked in <asked>, working as <task> says."));
        assert!(!prompt.contains("Calls already made"));

        // A turn holding nothing to read isn't offered turn_read, so its
        // prompt doesn't name it.
        let Prompt { turns: bare, .. } = build_prompt(
            &non_empty("review"),
            &prompt_envelope("Review", JsonObject::new(), Vec::new()),
            (&[], &[]),
            &mut BTreeSet::new(),
            brief::Shape {
                can_read: true,
                rounds: None,
                by_tool: true,
                reaches_memory: true,
                now: None,
            },
        )?;
        assert!(
            bare.iter().all(|turn| match turn {
                AgentTurn::System(text) | AgentTurn::User(text) => !text.contains(TURN_READ_TOOL),
                _ => true,
            }),
            "{bare:?}"
        );
        Ok(())
    }

    #[test]
    fn a_later_pass_reads_the_calls_the_turn_already_made() -> Result<(), DriveError> {
        let call = runx_contracts::TurnCallResult {
            index: 0,
            target: runx_contracts::CallTarget::Ask,
            input_digest: "sha256:ask".into(),
            call_id: None,
            outcome: runx_contracts::TurnCallOutcome::Refused {
                reason: "no reason given".into(),
            },
        };
        let long = runx_contracts::TurnCallResult {
            index: 1,
            target: runx_contracts::CallTarget::Tool {
                tool: "fs.read".into(),
            },
            input_digest: "sha256:read".into(),
            call_id: None,
            outcome: runx_contracts::TurnCallOutcome::Completed {
                output: JsonObject::from([(
                    "text".to_owned(),
                    JsonValue::String(format!("{}TAIL", "x".repeat(CALL_START_CHARS))),
                )]),
                receipt_id: "rx_read".into(),
                artifacts: BTreeMap::new(),
                person: Vec::new(),
            },
        };
        let Prompt { turns: prompt, .. } = build_prompt(
            &non_empty("review"),
            &prompt_envelope("Review", JsonObject::new(), Vec::new()),
            (&[&call, &long], &[]),
            &mut BTreeSet::new(),
            brief::Shape {
                can_read: true,
                rounds: None,
                by_tool: true,
                reaches_memory: true,
                now: None,
            },
        )?;
        let [AgentTurn::System(instructions), AgentTurn::User(prompt)] = prompt.as_slice() else {
            return Err(DriveError::sanitized("prompt roles changed"));
        };
        assert!(
            !instructions.contains("no reason given") && !instructions.contains("more characters")
        );
        assert!(prompt.contains("Calls already made in this turn"));
        assert!(prompt.contains("call:0") && prompt.contains("no reason given"));
        // A long result shows its start, and the rest reads by its locator.
        assert!(prompt.contains("call:1") && prompt.contains("more characters"));
        assert!(
            !prompt.contains("TAIL"),
            "a result's rest is read, never pasted"
        );
        Ok(())
    }

    #[test]
    fn a_loaded_manual_is_guidance_given_once_and_never_a_calls_data()
    -> Result<(), Box<dyn std::error::Error>> {
        let load = |index: u32| -> Result<TurnCallResult, Box<dyn std::error::Error>> {
            let output = JsonValue::from_serialize(&TurnLoad {
                package: LoadedPackage::Skill {
                    skill: non_empty("acme/notes@1.0.0"),
                    trust_tier: None,
                    publisher: None,
                    package_digest: non_empty("sha256:package"),
                },
                manual: Some(runx_contracts::SkillManual {
                    digest: non_empty("sha256:manual"),
                    content: "Write each note in one line.".to_owned(),
                }),
                methods: Vec::new(),
                tools: Vec::new(),
                connectors: Vec::new(),
                projects: Vec::new(),
            })?;
            let JsonValue::Object(output) = output else {
                return Err("a load is an object".into());
            };
            Ok(TurnCallResult {
                index,
                target: CallTarget::Load,
                input_digest: non_empty("sha256:input"),
                call_id: None,
                outcome: TurnCallOutcome::Completed {
                    output,
                    receipt_id: non_empty("rx_load"),
                    artifacts: BTreeMap::new(),
                    person: Vec::new(),
                },
            })
        };
        let mut given = BTreeSet::new();
        let Prompt { turns: prompt, .. } = build_prompt(
            &non_empty("review"),
            &prompt_envelope("Review", JsonObject::new(), Vec::new()),
            (&[&load(0)?, &load(1)?], &[]),
            &mut given,
            brief::Shape {
                can_read: true,
                rounds: None,
                by_tool: true,
                reaches_memory: true,
                now: None,
            },
        )?;
        let [AgentTurn::System(instructions), AgentTurn::User(prompt)] = prompt.as_slice() else {
            return Err("prompt roles changed".into());
        };
        assert!(!prompt.contains("Write each note in one line."));
        assert_eq!(
            instructions.matches("Write each note in one line.").count(),
            1,
            "{prompt}"
        );
        assert!(instructions.contains("operating guidance"));
        assert!(!instructions.contains("sha256:"), "{instructions}");
        assert_eq!(given, BTreeSet::from(["sha256:manual".to_owned()]));
        // A load later in the pass gives a manual already given no second time.
        let load = load(2)?;
        let later = model_view(&load);
        let manual = load_guidance(&load, &mut given)?;
        assert_eq!(manual, None);
        // The agent reads the load's view: never its manual twice, nor the
        // digests runx bound it by.
        let later = serde_json::to_string(&later)?;
        assert!(!later.contains("Write each note"), "{later}");
        assert!(!later.contains("sha256:"), "{later}");
        assert!(!prompt.contains("sha256:"), "{prompt}");
        Ok(())
    }

    /// An operation's result reaches its model without what's runx's own, no
    /// digest and no readback address, and with everything the provider
    /// returned. The call's exact result is untouched, so a turn still
    /// forwards the whole packet as its answer. An output that isn't runx's
    /// packet, and a tool's result, are left as they are.
    #[test]
    fn an_operations_result_is_read_without_runxs_envelope()
    -> Result<(), Box<dyn std::error::Error>> {
        let packet = serde_json::json!({
            "schema": "runx.provider.operation.v1",
            "status": "success",
            "provider": "runx",
            "operation": "loop.read",
            "target": "runx://loops/ws/reflect",
            "result": {"said": "read reflect", "loop": {"state": "running"}},
            "transport": "local_http",
            "readback_uri": "runx:control-readback:sha256:ff09",
            "access": "read",
            "principal_uri": "runx:public",
            "finality": "confirmed",
            "plan_digest": "sha256:0a40",
            "result_digest": "sha256:7f22",
            "operation_digest": "sha256:c8bf",
            "implementation_digest": "sha256:2ba4",
            "cost": {"payer": "provider_account", "quoted_usd_micro": 0, "settled_usd_micro": 0},
        });
        let called = |target: CallTarget,
                      output: serde_json::Value|
         -> Result<_, Box<dyn std::error::Error>> {
            let JsonValue::Object(output) = serde_json::from_value(output)? else {
                return Err("an output is an object".into());
            };
            Ok(TurnCallResult {
                index: 0,
                target,
                input_digest: non_empty("sha256:input"),
                call_id: None,
                outcome: TurnCallOutcome::Completed {
                    output,
                    receipt_id: non_empty("rx_call"),
                    artifacts: BTreeMap::new(),
                    person: Vec::new(),
                },
            })
        };
        let operation = || CallTarget::Operation {
            requirement: non_empty("runx"),
            operation: non_empty("loop.read"),
        };
        let result = called(
            operation(),
            serde_json::json!({"provider_operation": packet}),
        )?;
        let exact = TurnCallView::from(&result);
        let mut read = exact.clone();
        project_operation(&mut read);
        assert_eq!(
            serde_json::to_value(&read)?["outcome"]["output"]["provider_operation"],
            serde_json::json!({
                "status": "success",
                "finality": "confirmed",
                "target": "runx://loops/ws/reflect",
                "result": {"said": "read reflect", "loop": {"state": "running"}},
            })
        );
        // What a turn forwards is the call's exact result, the packet whole.
        assert_eq!(
            serde_json::to_value(&exact)?["outcome"]["output"]["provider_operation"],
            packet
        );
        // A cost that charged is read; another's output and a tool's result
        // are left alone.
        let mut charged = packet.clone();
        charged["cost"]["settled_usd_micro"] = serde_json::json!(5000);
        let mut paid = TurnCallView::from(&called(
            operation(),
            serde_json::json!({"provider_operation": charged, "other": {"schema": "acme.v1"}}),
        )?);
        project_operation(&mut paid);
        let paid = serde_json::to_value(&paid)?;
        assert_eq!(
            paid["outcome"]["output"]["provider_operation"]["cost"]["settled_usd_micro"],
            5000
        );
        assert_eq!(
            paid["outcome"]["output"]["other"],
            serde_json::json!({"schema": "acme.v1"})
        );
        let tool = called(
            CallTarget::Tool {
                tool: non_empty("data.digest"),
            },
            serde_json::json!({"provider_operation": packet}),
        )?;
        let mut untouched = TurnCallView::from(&tool);
        project_operation(&mut untouched);
        assert_eq!(untouched, TurnCallView::from(&tool));
        Ok(())
    }

    /// A turn's opening is counted only where the count costs nothing
    /// outside the run's record: a model this machine serves, at no price.
    #[test]
    fn an_opening_is_counted_only_of_a_free_model_this_machine_serves() {
        let config = |endpoint: &str, pricing| crate::config::DriveConfig {
            provider: non_empty("ollama"),
            dialect: ModelDialect::ChatCompletions,
            model: "fixture-model".to_owned(),
            api_key: None,
            endpoint_url: endpoint.to_owned(),
            auth_mode: crate::config::DriveAuthMode::LocalNone,
            thinking: crate::config::DriveThinking::Default,
            limits: crate::config::DriveLimits::default(),
            pricing,
        };
        let priced = crate::config::Pricing {
            input: 100,
            output: 400,
            cached_input: 10,
        };
        let here = "http://127.0.0.1:11434/v1/chat/completions";
        assert!(super::counts_free(&config(here, None)));
        assert!(super::counts_free(&config(
            here,
            Some(crate::config::Pricing::default())
        )));
        assert!(!super::counts_free(&config(here, Some(priced))));
        assert!(!super::counts_free(&config(
            "https://api.example.invalid/v1/chat/completions",
            None
        )));
    }

    /// A model served elsewhere is refused what the person keeps on this
    /// machine, by its name, and told what to do; one served here is given it.
    #[test]
    fn a_remote_model_is_refused_a_project_file_kept_local_by_its_name() {
        let config = |endpoint: &str| crate::config::DriveConfig {
            provider: non_empty("anthropic"),
            dialect: ModelDialect::AnthropicMessages,
            model: "fixture-model".to_owned(),
            api_key: None,
            endpoint_url: endpoint.to_owned(),
            auth_mode: crate::config::DriveAuthMode::ApiKey,
            thinking: crate::config::DriveThinking::Default,
            limits: crate::config::DriveLimits::default(),
            pricing: None,
        };
        let mut envelope = prompt_envelope("Review", JsonObject::new(), Vec::new());
        let mut kept = profile_file("../AGENTS.md", "Root rules.");
        kept.sharing = runx_contracts::ContextSharing::LocalOnly;
        envelope.context = Some(runx_contracts::AgentContextProfiles {
            memory: None,
            conventions: None,
            instructions: vec![profile_file("AGENTS.md", "Site rules."), kept],
        });
        let refused = kept_local(&config("https://api.example.com/v1/messages"), &envelope)
            .map(|refusal| (refusal.to_string(), refusal.next_step().map(str::to_owned)));
        assert_eq!(
            refused,
            Some((
                "../AGENTS.md is kept on this machine, and the configured model is served from elsewhere".to_owned(),
                Some("use a model served on this machine, or set profile.sharing to configured_model so the project's files reach the configured model".to_owned()),
            ))
        );
        assert!(kept_local(&config("http://127.0.0.1:8080/v1/messages"), &envelope).is_none());
    }

    fn prompt_envelope(
        instructions: &str,
        inputs: JsonObject,
        current_context: Vec<ContextEntry>,
    ) -> AgentContextEnvelope {
        AgentContextEnvelope {
            run_id: non_empty("rx_prompt"),
            step_id: Some(non_empty("review")),
            skill: non_empty("review"),
            act: None,
            instructions_digest: non_empty("sha256:instructions"),
            instructions: non_empty(instructions),
            inputs,
            requirements: runx_contracts::AgentExecutionRequirements {
                environment: Vec::new(),
                execution_boundary: runx_contracts::ExecutionBoundaryObservation {
                    kind: runx_contracts::ExecutionBoundaryKind::RemoteProvider,
                },
            },
            current_context,
            historical_context: Vec::new(),
            provenance: Vec::new(),
            context: None,
            voice_profile: None,
            execution_location: None,
            output: None,
            output_schema: None,
            trust_boundary: non_empty("runtime-governed"),
        }
    }

    fn profile_file(path: &str, content: &str) -> ProfileFile {
        ProfileFile {
            sharing: runx_contracts::ContextSharing::ConfiguredModel,
            path: non_empty(path),
            digest: non_empty(format!("sha256:{path}")),
            content: content.to_owned(),
        }
    }

    fn context_entry() -> ContextEntry {
        let mut data = JsonObject::new();
        data.insert(
            "skill".to_owned(),
            JsonValue::String("registry:runx/taste-profile@1.0.0".to_owned()),
        );
        data.insert(
            "content".to_owned(),
            JsonValue::String("Prefer clear hierarchy.".to_owned()),
        );
        ContextEntry {
            schema: ContextEntrySchema::V1,
            r#type: non_empty("runx.skill.context"),
            summary: Some(non_empty(
                "Context skill taste-profile: the product's taste in layout",
            )),
            data,
            labels: runx_contracts::ContextLabels {
                purpose: runx_contracts::ContextPurpose::Procedure,
                trust: runx_contracts::ContextTrust::SkillInstructions,
                sharing: runx_contracts::ContextSharing::ConfiguredModel,
            },
            sources: vec![non_empty("registry:runx/taste-profile@1.0.0")],
            origin: ContextOrigin {
                artifact_id: non_empty("sha256:artifact"),
                run_id: Some(non_empty("rx_pending")),
                step_id: Some(non_empty("apply_taste")),
                producer: ContextProducer {
                    skill: non_empty("runx-runtime"),
                    method: non_empty("skill-context"),
                },
                created_at: non_empty("2026-05-18T00:00:00Z"),
                digest: non_empty("sha256:taste"),
                size_bytes: 23,
            },
        }
    }

    fn non_empty(value: impl Into<String>) -> NonEmptyString {
        NonEmptyString::from(value.into())
    }
}
