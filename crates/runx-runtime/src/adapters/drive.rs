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
    AgentContextEnvelope, CallTarget, ContextEntry, ContextPurpose, ContextTrust, JsonObject,
    JsonValue, LoadedPackage, ProviderOperationPacket, TURN_READ_PAGE_CHARS, TurnCallOutcome,
    TurnCallResult, TurnCallView, TurnCallViewOutcome, TurnContextLine, TurnLoad, TurnLocator,
    TurnOutput, validate_output_schema_value,
};
use serde::Serialize;

use super::agent::DriveError;
use super::agent_anthropic_messages::AnthropicMessagesCaller;
use super::agent_chat_completions::ChatCompletionsCaller;
use super::agent_loop::{
    AgentLoopConfig, AgentTurn, CallUsage, ModelCaller, ModelMeterError, ModelReply, PromptParts,
    ToolExecutor, ToolOutcome, Waiter, opening_policy, run_agent_loop,
};
use super::agent_openai_responses::OpenAiResponsesCaller;
use super::agent_tool_definitions::{AgentToolDefinition, AgentToolNameMap, written_schema};
use crate::RuntimeError;
use crate::config::{DriveAuthMode, DriveConfig, ModelDialect};
use crate::execution::engine::turn::{
    ModelRequestRecorder, TURN_COMPLETE_TOOL, TURN_FORWARD_TOOL, TURN_READ_TOOL, Turn, script_name,
};
use crate::host::Host;
use crate::http::{
    ReqwestHttpTransport, RuntimeHttpError, RuntimeHttpRequest, RuntimeHttpResponse,
    RuntimeHttpTransport,
};

/// Extra model re-asks after an empty turn before the loop fails closed. Covers a
/// transient text-only reply without letting a persistently silent model spin.
const MAX_EMPTY_TURN_RESAMPLES: u32 = 3;

/// The drive a run consents to, with the bound on its rounds, and whether
/// each turn is driven only on a model that costs nothing.
pub(crate) struct Drive {
    env: BTreeMap<String, String>,
    skill_directory: PathBuf,
    max_rounds: u32,
    bounded_only: bool,
}

impl Drive {
    pub(crate) fn new(
        env: BTreeMap<String, String>,
        skill_directory: PathBuf,
        max_rounds: u32,
        bounded_only: bool,
    ) -> Self {
        Self {
            env,
            skill_directory,
            max_rounds,
            bounded_only,
        }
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
            return Ok(None);
        };
        // A run nobody watches calls only a model whose spend runx can bound,
        // read now, at this turn: on any other the turn is the host's. Its
        // money limit bounds what it spends.
        if self.bounded_only && config.pricing.is_none() {
            return Ok(None);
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
        // again in place of asking it, so it goes on from there.
        let history = turn.model_history()?;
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
        let single_round = self.max_rounds == 1;
        let policy_bytes = opening_policy(self.max_rounds).len() as u64 + 2;
        let final_result_output = envelope.output.clone();
        let final_result_schema = envelope.output_schema.clone();
        let mut calls = TurnCalls {
            turn,
            host,
            complete_schema,
            offered: AgentToolNameMap::default(),
            targets: BTreeMap::new(),
            schemas: BTreeMap::new(),
            inline_current: BTreeSet::new(),
            given: BTreeSet::new(),
            replaying,
            prior_model_usage: (history.calls, history.usage),
            visible_results: BTreeMap::new(),
        };
        for result in &earlier {
            calls.present(&TurnCallView::from(*result));
        }
        let tools = calls.visible_tools()?;
        let opening = |calls: &mut TurnCalls<'_>, inline: Option<&BTreeSet<usize>>| {
            let mut given = BTreeSet::new();
            let invocation = calls.turn.invocation();
            let prompt = build_prompt(
                &invocation.task,
                &invocation.envelope,
                &earlier,
                &mut given,
                inline,
                !single_round,
            )
            .map_err(&fail)?;
            calls.inline_current.clone_from(&prompt.inline_current);
            calls.given = given;
            calls.offer(&tools)?;
            let can_work = !single_round
                && calls.offered.definitions().iter().any(|tool| {
                    !matches!(tool.name.as_str(), TURN_COMPLETE_TOOL | TURN_FORWARD_TOOL)
                });
            if window.is_none() {
                return Ok((prompt, 0, can_work));
            }
            let sent = if single_round {
                let completion = calls.offered.filtered(|name| {
                    name == TURN_COMPLETE_TOOL || calls.forward_tool() == Some(name)
                });
                prompt.parts.sent(&completion, &prompt.turns)
            } else {
                prompt.parts.sent(&calls.offered, &prompt.turns)
            };
            Ok::<_, RuntimeError>((prompt, sent.total().saturating_add(policy_bytes), can_work))
        };
        let (prompt, bytes, can_work) = match window {
            Some(window) => {
                let empty = BTreeSet::new();
                let base = opening(&mut calls, Some(&empty))?;
                let inline = select_opening(
                    &calls.turn.invocation().envelope.current_context,
                    base.1,
                    |bytes| fits_first_call(window, base.2, bytes),
                )
                .map_err(&fail)?;
                if inline.is_empty() {
                    base
                } else {
                    opening(&mut calls, Some(&inline))?
                }
            }
            None => opening(&mut calls, None)?,
        };
        if let Some(window) = window
            && !fits_first_call(window, can_work, bytes)
        {
            let needs = super::window::needs(bytes, None);
            let (reason, next) = if can_work {
                window.opening_refusal(needs)
            } else {
                window.refusal(needs)
            };
            return Err(fail(DriveError::sanitized(reason).next(next)));
        }
        let loop_config = AgentLoopConfig {
            model: config.model.clone(),
            pricing: config.pricing,
            max_rounds: self.max_rounds,
            limits: config.limits,
            wait: Waiter::sleeping(),
            max_empty_turn_resamples: MAX_EMPTY_TURN_RESAMPLES,
            final_result_tool: TURN_COMPLETE_TOOL.to_owned(),
            final_result_output,
            final_result_schema,
            prompt: prompt.parts,
            window,
        };
        let prompt = prompt.turns;
        drop(recorded_calls);
        let end =
            run_agent_loop(&loop_config, model.as_ref(), &mut calls, prompt).map_err(|error| {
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
        end.answer
            .map(|answer| {
                // It states what it always meets, a fresh context, the
                // model that answered, what its calls to it used, and itself
                // as the host, through its provider.
                crate::execution::outcome::with_met_requirements(answer, &DRIVE_MEETS)
                    .and_then(|answer| {
                        crate::execution::outcome::with_stated_model(answer, &config.model)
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
    /// The output `turn_complete` takes.
    complete_schema: JsonValue,
    /// The turn's tools as the model is offered them, with the host's
    /// controls.
    offered: AgentToolNameMap,
    /// The turn's tools by name.
    targets: BTreeMap<String, CallTarget>,
    /// Each tool's own input schema, which admits its call, by name.
    schemas: BTreeMap<String, JsonObject>,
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
}

impl TurnCalls<'_> {
    fn present(&mut self, call: &TurnCallView) {
        let forwardable = match &call.outcome {
            TurnCallViewOutcome::Completed { output, .. } => {
                validate_output_schema_value(&self.complete_schema, output).is_ok()
            }
            _ => false,
        };
        self.visible_results.insert(call.index, forwardable);
    }

    /// Offer only the results and loaded methods reached in this pass.
    fn refresh(&mut self) -> Result<(), RuntimeError> {
        self.offer(&self.visible_tools()?)
    }

    fn visible_tools(&self) -> Result<Vec<runx_contracts::TurnTool>, RuntimeError> {
        self.turn
            .tools_for(Some(&|index| self.visible_results.contains_key(&index)))
    }

    fn offer(&mut self, tools: &[runx_contracts::TurnTool]) -> Result<(), RuntimeError> {
        let envelope = &self.turn.invocation().envelope;
        let forwardable = self
            .visible_results
            .iter()
            .filter(|(_, forwardable)| **forwardable)
            .map(|(&index, _)| TurnLocator::Call(index).to_string())
            .collect::<Vec<_>>();
        let locators = (0..envelope.current_context.len())
            .filter(|index| !self.inline_current.contains(index))
            .map(TurnLocator::Current)
            .chain((0..envelope.historical_context.len()).map(TurnLocator::Historical))
            .chain(self.visible_results.keys().copied().map(TurnLocator::Call))
            .map(|locator| JsonValue::String(locator.to_string()))
            .collect::<Vec<_>>();
        self.targets = tools
            .iter()
            .map(|tool| (tool.name.as_str().to_owned(), tool.target.clone()))
            .collect();
        self.schemas = tools
            .iter()
            .map(|tool| (tool.name.as_str().to_owned(), tool.input_schema.clone()))
            .collect();
        // Each tool is also called by the name runx calls it by, which its
        // manual writes.
        let called = tools
            .iter()
            .filter_map(|tool| {
                script_name(&tool.target).map(|also| (tool.name.as_str().to_owned(), also))
            })
            .collect::<Vec<_>>();
        self.offered = AgentToolNameMap::new(
            tools
                .iter()
                .map(|tool| AgentToolDefinition {
                    name: tool.name.as_str().to_owned(),
                    description: tool.description.as_str().to_owned(),
                    input_schema: JsonValue::Object(written_schema(&tool.input_schema)),
                })
                .chain([
                    (!locators.is_empty()).then(|| AgentToolDefinition {
                        name: TURN_READ_TOOL.to_owned(),
                        description: "Read a context entry or earlier call result by a listed locator. A page is at most 32,000 characters from offset; next_offset reads on.".to_owned(),
                        input_schema: read_schema(locators),
                    }),
                    Some(AgentToolDefinition {
                        name: TURN_COMPLETE_TOOL.to_owned(),
                        description: "Return the result using exactly the fields declared here.".to_owned(),
                        input_schema: self.complete_schema.clone(),
                    }),
                    if !forwardable.is_empty() {
                        Some(AgentToolDefinition {
                            name: TURN_FORWARD_TOOL.to_owned(),
                            description: "Use a completed call's exact result as this turn's answer.".to_owned(),
                            input_schema: forward_schema(&forwardable)?,
                        })
                    } else {
                        None
                    },
                ].into_iter().flatten())
                .collect(),
        )
        .map_err(|error| RuntimeError::effect_state("offering a turn's tools", error.to_owned()))?
        .called(called);
        Ok(())
    }
}

impl ToolExecutor for TurnCalls<'_> {
    fn tools(&self) -> &AgentToolNameMap {
        &self.offered
    }

    fn model_calling(&mut self, most_micro_usd: Option<u64>) -> Result<(), ModelMeterError> {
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
        self.replaying.pop_front()
    }

    fn prior_model_usage(&self) -> (u64, Option<CallUsage>) {
        self.prior_model_usage
    }

    fn forward_tool(&self) -> Option<&str> {
        self.offered
            .definitions()
            .iter()
            .any(|tool| tool.name == TURN_FORWARD_TOOL)
            .then_some(TURN_FORWARD_TOOL)
    }

    fn complete(&mut self, tool: &str, input: &JsonValue) -> Result<JsonValue, String> {
        if tool == TURN_COMPLETE_TOOL {
            return Ok(input.clone());
        }
        let completion = input
            .clone()
            .deserialize_into::<TurnOutput>()
            .map_err(|_| "turn_forward takes only from, a completed call locator.".to_owned())?;
        if !matches!(completion, TurnOutput::Call { .. }) {
            return Err("turn_forward takes only from, a completed call locator.".to_owned());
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

    fn admitted_tool_name(&self, tool: &str) -> Option<String> {
        self.offered
            .definitions()
            .iter()
            .find(|definition| definition.name == tool)
            .map(|definition| definition.name.clone())
    }

    // The loop ends the turn on its final tool; it never runs here.
    fn execute(
        &mut self,
        tool: &str,
        id: &str,
        input: &JsonValue,
    ) -> Result<ToolOutcome, RuntimeError> {
        if tool == TURN_READ_TOOL {
            // Reads have no capability handler to admit their inputs.
            // Enforce the exact schema offered this round before reading;
            // malformed paging arguments must never become absent arguments.
            let schema = self
                .offered
                .definitions()
                .iter()
                .find(|definition| definition.name == tool)
                .and_then(|definition| definition.input_schema.as_object())
                .ok_or_else(|| {
                    RuntimeError::effect_state(
                        "admitting a turn control",
                        "its offered input schema is missing",
                    )
                })?;
            let declaration = runx_contracts::InputDefinition {
                input_type: "object".to_owned(),
                required: true,
                description: None,
                default: None,
                packet: None,
                schema: Some(schema.clone()),
            };
            if let Err(error) =
                crate::input_contract::admit_input_value("tool", tool, &declaration, input)
            {
                return Ok(ToolOutcome::Result {
                    content: error.to_string(),
                    is_error: true,
                    guidance: None,
                });
            }
            let field = |name: &str| input.as_object().and_then(|input| input.get(name));
            let read = (|| {
                let locator = field("locator")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| RuntimeError::ContinuationRejected {
                        reason: "turn_read takes the locator to read".to_owned(),
                    })?;
                let count = |name: &str| {
                    field(name)
                        .map(|value| {
                            value.as_u64().ok_or_else(|| RuntimeError::ContinuationRejected {
                                reason: format!("turn_read input '{name}' must be a whole number of zero or more"),
                            })
                        })
                        .transpose()
                };
                self.turn
                    .read(locator, count("offset")?.unwrap_or(0), count("limit")?)
            })();
            // A locator the turn does not hold is the model's to correct.
            return Ok(match read {
                Ok(page) => ToolOutcome::Result {
                    content: json_text(&page)?,
                    is_error: false,
                    guidance: None,
                },
                Err(RuntimeError::ContinuationRejected { reason }) => ToolOutcome::Result {
                    content: reason,
                    is_error: true,
                    guidance: None,
                },
                Err(error) => return Err(error),
            });
        }
        let target = self.targets.get(tool).cloned().ok_or_else(|| {
            RuntimeError::effect_state(
                "a driven turn's call",
                format!("{tool} is not a call the turn offers"),
            )
        })?;
        let input = meant(
            self.schemas.get(tool),
            input.as_object().cloned().unwrap_or_default(),
        );
        // Made under the id its model gave it, a call made again as a pass
        // replays its reply is the call it was: its result, or, claimed and
        // unsettled, taken further by its act's evidence.
        let result = self
            .turn
            .call(&mut *self.host, Some(id.to_owned()), target, input)?;
        let is_error = match &result.outcome {
            TurnCallOutcome::Pending { .. } => return Ok(ToolOutcome::Paused),
            TurnCallOutcome::Completed { .. } => false,
            TurnCallOutcome::Failed { .. }
            | TurnCallOutcome::Refused { .. }
            | TurnCallOutcome::Declined { .. }
            | TurnCallOutcome::Cancelled => true,
        };
        let mut view = TurnCallView::from(&result);
        self.present(&view);
        self.refresh()?;
        let guidance = project_load(&result, &mut view, &mut self.given)?;
        project_operation(&mut view);
        let mut content = json_text(&view)?;
        if content.chars().count() as u64 > TURN_READ_PAGE_CHARS {
            let preview = call_line(&view).map_err(|error| {
                RuntimeError::effect_state("presenting a call", error.to_string())
            })?;
            content = format!(
                "{preview}\n{TURN_READ_TOOL} reads the complete result by this call's locator, a page at a time from next_offset."
            );
        }
        Ok(ToolOutcome::Result {
            content,
            is_error,
            guidance,
        })
    }
}

/// A call's input as its model meant it. An optional field a model sends as
/// an empty string, where the field's own schema takes none, is one it left
/// out: it is how a model writes a field it has nothing for. A required
/// field, and one that takes an empty string, go as they were sent, and the
/// call's own schema admits or refuses them.
fn meant(schema: Option<&JsonObject>, mut input: JsonObject) -> JsonObject {
    let Some(schema) = schema else {
        return input;
    };
    let Some(JsonValue::Object(properties)) = schema.get("properties") else {
        return input;
    };
    let required = |name: &str| {
        schema
            .get("required")
            .and_then(JsonValue::as_array)
            .is_some_and(|required| required.iter().any(|field| field.as_str() == Some(name)))
    };
    input.retain(|name, value| {
        if value.as_str() != Some("") || required(name) {
            return true;
        }
        let Some(declared) = properties.get(name) else {
            return true;
        };
        serde_json::to_value(declared)
            .ok()
            .and_then(|declared| jsonschema::draft202012::options().build(&declared).ok())
            .is_none_or(|validator| validator.is_valid(&serde_json::Value::String(String::new())))
    });
    input
}

/// A completed load in the driven transcript, as its agent reads it: the
/// call's view, its manual given as guidance once per pass and its tools left
/// out, since their schemas already travel as callable definitions. runx's
/// record keeps the whole load.
fn project_load(
    result: &TurnCallResult,
    view: &mut TurnCallView,
    given: &mut BTreeSet<String>,
) -> Result<Option<String>, RuntimeError> {
    let reading = |error: String| RuntimeError::effect_state("reading a load", error);
    let (
        CallTarget::Load,
        TurnCallOutcome::Completed { output, .. },
        TurnCallViewOutcome::Completed { output: viewed, .. },
    ) = (&result.target, &result.outcome, &mut view.outcome)
    else {
        return Ok(None);
    };
    let load = JsonValue::Object(output.clone())
        .deserialize_into::<TurnLoad>()
        .map_err(|error| reading(error.to_string()))?;
    let guidance = match (&load.manual, &load.package) {
        (Some(manual), LoadedPackage::Skill { skill, .. }) => {
            given.insert(manual.digest.as_str().to_owned()).then(|| {
                format!(
                    "The manual of skill {skill}, loaded by call {} (its SKILL.md). It is the skill's operating guidance: follow it to use the skill, below this act's instructions and runx's governance, which it never widens.\n\n{}",
                    result.index, manual.content
                )
            })
        }
        _ => None,
    };
    viewed.remove("manual");
    viewed.remove("tools");
    Ok(guidance)
}

/// A completed operation call in the driven transcript, as its model reads
/// it: each packet its output holds, as the packet's own view gives it,
/// without what's runx's own. The call's exact result, which a turn still
/// forwards whole, isn't touched; an output that isn't the packet runx
/// writes is left as it is.
fn project_operation(view: &mut TurnCallView) {
    let (CallTarget::Operation { .. }, TurnCallViewOutcome::Completed { output, .. }) =
        (&view.target, &mut view.outcome)
    else {
        return;
    };
    for value in output.values_mut() {
        let Ok(packet) = value.clone().deserialize_into::<ProviderOperationPacket>() else {
            continue;
        };
        if let Ok(read) = JsonValue::from_serialize(&packet.viewed()) {
            *value = read;
        }
    }
}

fn forward_schema(forwardable: &[String]) -> Result<JsonValue, RuntimeError> {
    serde_json::from_value(serde_json::json!({
        "type": "object", "additionalProperties": false,
        "properties": {"from": {"type": "string", "enum": forwardable}},
        "required": ["from"]
    }))
    .map_err(|source| RuntimeError::json("describing result forwarding", source))
}

/// `turn_read`'s input: the locator, and where and how much to read.
fn read_schema(locators: Vec<JsonValue>) -> JsonValue {
    let count = || {
        JsonValue::Object(JsonObject::from([
            ("type".to_owned(), JsonValue::String("integer".to_owned())),
            ("minimum".to_owned(), JsonValue::Number(0_u64.into())),
        ]))
    };
    JsonValue::Object(JsonObject::from([
        ("type".to_owned(), JsonValue::String("object".to_owned())),
        ("additionalProperties".to_owned(), JsonValue::Bool(false)),
        (
            "properties".to_owned(),
            JsonValue::Object(JsonObject::from([
                (
                    "locator".to_owned(),
                    JsonValue::Object(JsonObject::from([
                        ("type".to_owned(), JsonValue::String("string".to_owned())),
                        ("minLength".to_owned(), JsonValue::Number(1_u64.into())),
                        ("enum".to_owned(), JsonValue::Array(locators)),
                    ])),
                ),
                ("offset".to_owned(), count()),
                ("limit".to_owned(), count()),
            ])),
        ),
        (
            "required".to_owned(),
            JsonValue::Array(vec![JsonValue::String("locator".to_owned())]),
        ),
    ]))
}

fn json_text(value: &impl Serialize) -> Result<String, RuntimeError> {
    serde_json::to_string(value)
        .map_err(|source| RuntimeError::json("encoding a turn call", source))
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
                "use a model served on this machine, or unset RUNX_PROFILE_SHARING so the project's files reach the configured model",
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

fn fits_first_call(window: super::window::ModelWindow, can_work: bool, bytes: u64) -> bool {
    let tokens = super::window::needs(bytes, None);
    if can_work {
        window.fits_opening(tokens)
    } else {
        window.fits(tokens)
    }
}

const INLINE_CONTEXT_NOTE: &str = ". Entries with data contain their full contents";

/// Allocate the window in priority order, keeping original locator order in
/// the rendered prompt. Locators in the base tool schema are an upper bound:
/// the final menu drops those whose data is already inline.
fn select_opening(
    entries: &[ContextEntry],
    base_bytes: u64,
    fits: impl Fn(u64) -> bool,
) -> Result<BTreeSet<usize>, DriveError> {
    let mut inline = BTreeSet::new();
    let mut bytes = base_bytes.saturating_add(INLINE_CONTEXT_NOTE.len() as u64);
    for priority in 0..3 {
        for (index, entry) in entries.iter().enumerate() {
            if context_priority(entry) != priority {
                continue;
            }
            let field_bytes = ",\"data\":".len() + context_json(&entry.data)?.len();
            let next = bytes.saturating_add(field_bytes as u64);
            if priority == 0 || fits(next) {
                inline.insert(index);
                bytes = next;
            }
        }
    }
    Ok(inline)
}

fn context_priority(entry: &ContextEntry) -> u8 {
    match (entry.labels.trust, entry.labels.purpose) {
        (ContextTrust::PersonConfirmed, ContextPurpose::Mandate | ContextPurpose::Procedure) => 0,
        (ContextTrust::PersonConfirmed, ContextPurpose::ConfirmedMemory)
        | (ContextTrust::SkillInstructions, _) => 1,
        _ => 2,
    }
}

/// The act's instructions, its loaded manuals, the context projections and
/// the results already recorded in this turn.
fn build_prompt(
    task: &runx_contracts::schema::NonEmptyString,
    envelope: &runx_contracts::AgentContextEnvelope,
    calls: &[&TurnCallResult],
    given: &mut BTreeSet<String>,
    inline: Option<&BTreeSet<usize>>,
    can_read: bool,
) -> Result<Prompt, DriveError> {
    let prompt_context = AgentPromptContext::new(task, envelope, inline)?;
    let inline_current = prompt_context
        .current_context
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| entry.data.is_some().then_some(index))
        .collect::<BTreeSet<_>>();
    let context = context_json(&prompt_context)?;
    let mut manuals = String::new();
    let mut made = String::new();
    for call in calls {
        let mut view = TurnCallView::from(*call);
        let manual = project_load(call, &mut view, given)
            .map_err(|error| DriveError::sanitized(format!("a load could not be read: {error}")))?;
        project_operation(&mut view);
        if let Some(manual) = manual {
            manuals.push_str("\n\n");
            manuals.push_str(&manual);
        }
        made.push_str("\n- ");
        made.push_str(&call_line(&view)?);
    }
    let made = if made.is_empty() {
        String::new()
    } else if can_read {
        format!(
            "\n\nCalls already made in this turn, each with the start of its result; {TURN_READ_TOOL} reads one whole by its locator:{made}"
        )
    } else {
        format!("\n\nCalls already made in this turn, each with the start of its result:{made}")
    };
    // turn_read is offered only when the turn holds something it reads, so
    // only then is it named.
    let readable = can_read
        && (inline_current.len() < envelope.current_context.len()
            || !envelope.historical_context.is_empty()
            || !calls.is_empty());
    let reading = if readable {
        format!(
            " Use context data already included. {TURN_READ_TOOL} reads other entries \
             or earlier calls by locator, a page at a time from next_offset."
        )
    } else {
        String::new()
    };
    let instructions = format!(
        "Work the task the run context names, as one step of a method that is already \
         running.{reading}\n\n{}{manuals}\n\nEach tool call is admitted and recorded \
         by runx. When tools are offered, {TURN_COMPLETE_TOOL} submits the answer and {TURN_FORWARD_TOOL} returns an exact call result when available.",
        envelope.instructions
    );
    let purpose = envelope
        .act
        .as_ref()
        .map(|act| format!("{}\n\n", act.purpose))
        .unwrap_or_default();
    let index = if inline_current.is_empty() {
        ""
    } else {
        INLINE_CONTEXT_NOTE
    };
    let data = format!("{purpose}Run context (JSON){index}:\n{context}{made}");
    let bytes = |text: &str| u64::try_from(text.len()).unwrap_or(u64::MAX);
    Ok(Prompt {
        parts: PromptParts {
            instructions: bytes(envelope.instructions.as_str()),
            manuals: bytes(&manuals),
            calls: bytes(&made),
        },
        turns: vec![AgentTurn::System(instructions), AgentTurn::User(data)],
        inline_current,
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

/// The most of an earlier call's result a prompt shows; the rest reads by
/// its locator.
const CALL_START_CHARS: usize = 2_000;

/// An earlier call of the turn as one line, from its agent's view: its
/// locator, what it called, how it ended, and the start of its result.
fn call_line(call: &TurnCallView) -> Result<String, DriveError> {
    let (status, result) = match &call.outcome {
        TurnCallViewOutcome::Completed { output, .. } => ("completed", pretty(output)?),
        TurnCallViewOutcome::Failed { reason, .. } => ("failed", reason.as_str().to_owned()),
        TurnCallViewOutcome::Refused { reason } => ("refused", reason.as_str().to_owned()),
        TurnCallViewOutcome::Declined { reason } => ("declined", reason.as_str().to_owned()),
        TurnCallViewOutcome::Pending { waiting } => {
            ("pending", format!("waits on {} request(s)", waiting.len()))
        }
        TurnCallViewOutcome::Cancelled => ("cancelled", "its host cancelled it".to_owned()),
    };
    let total = result.chars().count();
    let start = result.chars().take(CALL_START_CHARS).collect::<String>();
    let rest = if total > CALL_START_CHARS {
        format!(" ... ({} more characters)", total - CALL_START_CHARS)
    } else {
        String::new()
    };
    let target = serde_json::to_string(&call.target).map_err(|error| {
        DriveError::sanitized(format!("a call could not be described: {error}"))
    })?;
    Ok(format!(
        "{} {target} {status}: {start}{rest}",
        TurnLocator::Call(call.index)
    ))
}

fn pretty(value: &impl Serialize) -> Result<String, DriveError> {
    serde_json::to_string_pretty(value).map_err(|error| {
        DriveError::sanitized(format!(
            "the driven turn's brief could not be serialized: {error}"
        ))
    })
}

fn context_json(value: &impl Serialize) -> Result<String, DriveError> {
    serde_json::to_string(value).map_err(|error| {
        DriveError::sanitized(format!(
            "the driven turn's context could not be serialized: {error}"
        ))
    })
}

/// What a driven turn's model is given of its turn, its brief: the turn's
/// view, with its instructions given apart, as the system's, and its answer
/// as the tool that ends it. runx drives the turn, so it is the turn's host,
/// and the project's instructions are given as a host's agent reads them.
#[derive(Serialize)]
struct AgentPromptContext<'a> {
    task: &'a runx_contracts::schema::NonEmptyString,
    skill: &'a runx_contracts::schema::NonEmptyString,
    #[serde(skip_serializing_if = "Option::is_none")]
    step_id: Option<&'a runx_contracts::schema::NonEmptyString>,
    #[serde(skip_serializing_if = "Option::is_none")]
    act: Option<&'a runx_contracts::CallAct>,
    inputs: &'a JsonObject,
    #[serde(skip_serializing_if = "<[runx_contracts::ProvenanceEntry]>::is_empty")]
    provenance: &'a [runx_contracts::ProvenanceEntry],
    current_context: Vec<PromptContextEntry<'a>>,
    historical_context: Vec<TurnContextLine>,
    #[serde(skip_serializing_if = "Option::is_none")]
    profiles: Option<runx_contracts::TurnProfiles>,
    #[serde(skip_serializing_if = "Option::is_none")]
    voice_profile: Option<runx_contracts::TurnFile>,
}

/// A model still sees the locator and evidence labels beside any inline data.
#[derive(Serialize)]
struct PromptContextEntry<'a> {
    #[serde(flatten)]
    line: TurnContextLine,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<&'a JsonObject>,
}

const INLINE_ENTRY_BYTES: usize = 2048;
const INLINE_CONTEXT_BYTES: usize = 4096;

impl<'a> AgentPromptContext<'a> {
    fn new(
        task: &'a runx_contracts::schema::NonEmptyString,
        envelope: &'a runx_contracts::AgentContextEnvelope,
        inline: Option<&BTreeSet<usize>>,
    ) -> Result<Self, DriveError> {
        let mut remaining = INLINE_CONTEXT_BYTES;
        let current_context = envelope
            .current_context
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let line = TurnContextLine::of(TurnLocator::Current(index), entry);
                let mut data = None;
                // The host has already checked that this model can read the
                // envelope. Size determines which admitted entries need a read.
                if let Some(inline) = inline {
                    data = inline.contains(&index).then_some(&entry.data);
                } else if entry.origin.size_bytes <= INLINE_ENTRY_BYTES as u64 {
                    let size = context_json(&entry.data)?.len();
                    if size <= INLINE_ENTRY_BYTES && size <= remaining {
                        remaining -= size;
                        data = Some(&entry.data);
                    }
                }
                Ok(PromptContextEntry { line, data })
            })
            .collect::<Result<Vec<_>, DriveError>>()?;
        Ok(Self {
            task,
            skill: &envelope.skill,
            step_id: envelope.step_id.as_ref(),
            act: envelope.act.as_ref(),
            inputs: &envelope.inputs,
            provenance: &envelope.provenance,
            current_context,
            historical_context: envelope
                .historical_context
                .iter()
                .enumerate()
                .map(|(index, entry)| TurnContextLine::of(TurnLocator::Historical(index), entry))
                .collect(),
            profiles: envelope
                .context
                .as_ref()
                .map(runx_contracts::TurnProfiles::from),
            voice_profile: envelope
                .voice_profile
                .as_ref()
                .map(runx_contracts::TurnFile::from),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runx_contracts::OutputField;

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
    fn a_known_window_inlines_whole_entries_using_the_actual_tool_budget()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::super::window::{ModelWindow, WindowFrom, needs};
        let entry = |bytes| {
            let mut entry = context_entry();
            entry
                .data
                .insert("content".to_owned(), JsonValue::String("x".repeat(bytes)));
            entry
        };
        let task = non_empty("review");
        let envelope = prompt_envelope(
            "Review",
            JsonObject::new(),
            vec![entry(64), entry(16_000), entry(256)],
        );
        let tools = AgentToolNameMap::new(vec![AgentToolDefinition {
            name: "fixture".to_owned(),
            description: "tool description ".repeat(200),
            input_schema: JsonValue::Object(JsonObject::new()),
        }])?;
        let opening = |inline: Option<&BTreeSet<usize>>| {
            let prompt = build_prompt(&task, &envelope, &[], &mut BTreeSet::new(), inline, true)?;
            let bytes = prompt.parts.sent(&tools, &prompt.turns).total();
            Ok::<_, DriveError>((prompt, bytes))
        };
        let window = |tokens| ModelWindow {
            tokens,
            from: WindowFrom::Setting,
        };
        let (legacy, legacy_bytes) = opening(None)?;
        assert_eq!(legacy.inline_current, BTreeSet::from([0, 2]));

        let (_, base_bytes) = opening(Some(&BTreeSet::new()))?;
        let select = |window| {
            select_opening(&envelope.current_context, base_bytes, |bytes| {
                fits_first_call(window, true, bytes)
            })
        };
        let small = window(4096);
        let (bounded, bytes) = opening(Some(&select(small)?))?;
        assert_eq!(bounded.inline_current, legacy.inline_current);
        assert!(small.fits_opening(needs(bytes, None)));
        let [_, AgentTurn::User(open)] = bounded.turns.as_slice() else {
            return Err("the fixture must have one opening".into());
        };
        assert!(open.contains("\"current:1\""), "{open}");

        let wide = window(65_536);
        let (expanded, bytes) = opening(Some(&select(wide)?))?;
        assert_eq!(expanded.inline_current, BTreeSet::from([0, 1, 2]));
        assert!(bytes > legacy_bytes);
        assert!(wide.fits_opening(needs(bytes, None)));
        Ok(())
    }

    #[test]
    fn standing_rules_take_priority_and_inline_sizes_match_the_rendered_prompt()
    -> Result<(), DriveError> {
        let mut observation = context_entry();
        observation.labels.purpose = ContextPurpose::Observation;
        observation.labels.trust = ContextTrust::UntrustedEvidence;
        let mut rule = observation.clone();
        rule.labels.purpose = ContextPurpose::Mandate;
        rule.labels.trust = ContextTrust::PersonConfirmed;
        let mut debt = rule.clone();
        debt.labels.purpose = ContextPurpose::ConfirmedMemory;
        debt.data.insert(
            "commitment".to_owned(),
            serde_json::from_value(serde_json::json!({"earlier": ["断る", "\"later\"\n"]}))
                .map_err(|error| DriveError::sanitized(error.to_string()))?,
        );
        let task = non_empty("review");
        let envelope = prompt_envelope("Review", JsonObject::new(), vec![observation, rule, debt]);
        let count = |indices: &BTreeSet<usize>| -> Result<u64, DriveError> {
            let prompt = build_prompt(
                &task,
                &envelope,
                &[],
                &mut BTreeSet::new(),
                Some(indices),
                false,
            )?;
            assert!(prompt.turns.iter().all(|turn| match turn {
                AgentTurn::System(text) | AgentTurn::User(text) => !text.contains(TURN_READ_TOOL),
                _ => true,
            }));
            Ok(prompt
                .parts
                .sent(&AgentToolNameMap::default(), &prompt.turns)
                .total())
        };
        let base = count(&BTreeSet::new())?;
        let required = BTreeSet::from([1]);
        let wanted = BTreeSet::from([1, 2]);
        let limit = count(&wanted)?;
        let select =
            |limit| select_opening(&envelope.current_context, base, |bytes| bytes <= limit);
        assert_eq!(select(0)?, required);
        assert_eq!(select(limit - 1)?, BTreeSet::from([0, 1]));
        assert_eq!(select(limit)?, wanted);
        Ok(())
    }

    #[test]
    fn prompt_carries_instructions_directive_and_inputs() -> Result<(), DriveError> {
        let mut inputs = JsonObject::new();
        inputs.insert(
            "issue_title".to_owned(),
            JsonValue::String("bug report".to_owned()),
        );
        let mut envelope = prompt_envelope("Triage", inputs, Vec::new());
        envelope.output = Some(BTreeMap::from([(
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
            &[],
            &mut BTreeSet::new(),
            None,
            true,
        )?;
        let [AgentTurn::System(instructions), AgentTurn::User(prompt)] = prompt.as_slice() else {
            return Err(DriveError::sanitized("prompt roles changed"));
        };
        assert!(instructions.contains("Triage") && instructions.contains(TURN_COMPLETE_TOOL));
        assert!(!instructions.contains("bug report") && !instructions.contains("issue_title"));
        assert!(!prompt.contains("Triage"));
        assert!(
            !prompt.contains("classification"),
            "the answer schema travels only on turn_complete"
        );
        assert!(
            prompt.contains("\"task\":\"classify\"")
                && prompt.contains("issue_title")
                && prompt.contains("bug report"),
            "prompt should carry the instructions, the final-result directive, and the inputs JSON; got: {prompt:?}"
        );
        Ok(())
    }

    #[test]
    fn prompt_carries_small_current_context_and_indexes_other_context() -> Result<(), DriveError> {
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
            &[],
            &mut BTreeSet::new(),
            None,
            true,
        )?;

        assert_eq!(inline, BTreeSet::from([0]));
        let [AgentTurn::System(instructions), AgentTurn::User(prompt)] = prompt.as_slice() else {
            return Err(DriveError::sanitized("prompt roles changed"));
        };
        assert!(prompt.starts_with("Review the product using the supplied taste profile.\n\n"));
        assert!(!instructions.contains("Review the product using the supplied taste profile."));
        assert!(!instructions.contains("Remember the product constraint."));
        assert!(!instructions.contains("Prefer typed boundaries."));
        assert!(!instructions.contains("Write with direct clarity."));
        assert!(!prompt.contains(crate::adapters::agent_loop::CONTEXT_POLICY));
        assert!(prompt.contains("runx.skill.context"));
        assert!(prompt.contains("\"current:0\"") && prompt.contains("\"historical:0\""));
        assert!(prompt.contains("Context skill taste-profile"));
        assert_eq!(prompt.matches("Prefer clear hierarchy.").count(), 1);
        assert!(!prompt.contains("An older note."));
        assert!(!prompt.contains("Large note"));
        assert!(instructions.contains(TURN_READ_TOOL));
        assert!(prompt.contains("Remember the product constraint."));
        assert!(prompt.contains("Prefer typed boundaries."));
        // runx drives the turn, so it is its host: its model reads the
        // project's instructions, once.
        assert_eq!(
            prompt
                .matches("Quote prices from the current list.")
                .count(),
            1,
            "{prompt}"
        );
        assert!(prompt.contains("Write with direct clarity."));
        assert!(prompt.contains("rx_receipt"));
        assert!(prompt.contains("sha256:artifact"));
        for kept in ["/workspace/skills/review", "trust_boundary"] {
            assert!(!prompt.contains(kept), "{kept} in {prompt}");
        }
        assert!(instructions.contains(TURN_COMPLETE_TOOL));
        assert!(!prompt.contains("Calls already made"));

        // A turn holding nothing to read isn't offered turn_read, so its
        // prompt doesn't name it.
        let Prompt { turns: bare, .. } = build_prompt(
            &non_empty("review"),
            &prompt_envelope("Review", JsonObject::new(), Vec::new()),
            &[],
            &mut BTreeSet::new(),
            None,
            true,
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
            },
        };
        let Prompt { turns: prompt, .. } = build_prompt(
            &non_empty("review"),
            &prompt_envelope("Review", JsonObject::new(), Vec::new()),
            &[&call, &long],
            &mut BTreeSet::new(),
            None,
            true,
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
                },
            })
        };
        let mut given = BTreeSet::new();
        let Prompt { turns: prompt, .. } = build_prompt(
            &non_empty("review"),
            &prompt_envelope("Review", JsonObject::new(), Vec::new()),
            &[&load(0)?, &load(1)?],
            &mut given,
            None,
            true,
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
        let mut later = TurnCallView::from(&load);
        let manual = project_load(&load, &mut later, &mut given)?;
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
            "operation": "view.read",
            "target": "runx://loops/ws/reflect",
            "result": {"said": "read runx://loops/ws/reflect", "views": [{"state": "running"}]},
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
                },
            })
        };
        let operation = || CallTarget::Operation {
            requirement: non_empty("runx"),
            operation: non_empty("view.read"),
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
                "result": {"said": "read runx://loops/ws/reflect", "views": [{"state": "running"}]},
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
                Some("use a model served on this machine, or unset RUNX_PROFILE_SHARING so the project's files reach the configured model".to_owned()),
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
