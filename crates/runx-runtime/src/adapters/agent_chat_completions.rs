//! The `chat_completions` dialect for the shared agent loop: the wire format
//! most providers and local model servers speak.

use runx_contracts::JsonValue;
use serde_json::{Value as WireValue, json};

use super::agent_loop::{
    AgentToolUse, AgentTurn, CallUsage, ModelAsk, ModelCaller, ModelReply, UNRECOGNIZED_MODEL_TOOL,
    provider_failed, provider_response_failed, provider_unavailable, reply_cut, timed_out,
};
use super::agent_tool_definitions::{AgentToolNameMap, wire_tool_name};
use crate::RuntimeError;
use crate::credentials::SecretString;
use crate::http::{HttpMethod, RuntimeHttpHeader, RuntimeHttpRequest, RuntimeHttpTransport};

pub struct ChatCompletionsCaller<T> {
    transport: T,
    endpoint: String,
    api_key: Option<SecretString>,
    model: String,
    thinking: crate::config::DriveThinking,
}

impl<T> ChatCompletionsCaller<T> {
    pub fn new(
        transport: T,
        endpoint: String,
        api_key: Option<SecretString>,
        model: String,
    ) -> Self {
        Self {
            transport,
            endpoint,
            api_key,
            model,
            thinking: crate::config::DriveThinking::Default,
        }
    }

    /// Whether the model reasons before it answers, as the operator set it.
    #[must_use]
    pub fn thinking(mut self, thinking: crate::config::DriveThinking) -> Self {
        self.thinking = thinking;
        self
    }

    fn messages_json(&self, transcript: &[AgentTurn]) -> Vec<WireValue> {
        let mut messages = Vec::new();
        for turn in transcript {
            match turn {
                AgentTurn::System(content) => {
                    messages.push(json!({"role":"system","content":content}))
                }
                AgentTurn::User(content) => messages.push(json!({"role":"user","content":content})),
                AgentTurn::AssistantToolUses(uses) => {
                    let tool_calls = uses.iter().map(|use_| {
                        let mut call = json!({
                            "id": use_.id,
                            "type": "function",
                            "function": {
                                "name": wire_tool_name(&use_.name),
                                "arguments": serde_json::to_string(&use_.input).unwrap_or_else(|_| "null".to_owned()),
                            }
                        });
                        if let Some(extra) = &use_.replay {
                            call["extra_content"] = extra.clone();
                        }
                        call
                    }).collect::<Vec<_>>();
                    messages
                        .push(json!({"role":"assistant","content":null,"tool_calls":tool_calls}));
                }
                AgentTurn::ToolResults(results) => {
                    for result in results {
                        messages.push(json!({
                            "role":"tool",
                            "tool_call_id":result.tool_use_id,
                            "content":result.content,
                        }));
                    }
                }
            }
        }
        messages
    }

    fn tools_json(tools: &AgentToolNameMap) -> Vec<WireValue> {
        tools.definitions().iter().map(|tool| json!({
            "type":"function",
            "function":{
                "name":wire_tool_name(&tool.name),
                "description":tool.description,
                "parameters":serde_json::to_value(&tool.input_schema).unwrap_or(WireValue::Null),
            }
        })).collect()
    }

    fn parse_reply(
        tools: &AgentToolNameMap,
        body: &str,
        ask: &ModelAsk,
    ) -> Result<ModelReply, RuntimeError> {
        let response: WireValue = serde_json::from_str(body)
            .map_err(|error| RuntimeError::json("parsing openai-compatible response", error))?;
        let usage = response.get("usage").and_then(|usage| {
            Some(CallUsage {
                input_tokens: usage.get("prompt_tokens")?.as_u64()?,
                output_tokens: usage.get("completion_tokens")?.as_u64()?,
                cached_input_tokens: usage
                    .pointer("/prompt_tokens_details/cached_tokens")
                    .and_then(WireValue::as_u64)
                    .unwrap_or(0),
            })
        });
        let choices = response
            .get("choices")
            .and_then(WireValue::as_array)
            .filter(|choices| choices.len() == 1)
            .ok_or_else(|| provider_failed("openai-compatible response must contain one choice"))?;
        let choice = &choices[0];
        if choice.get("finish_reason").and_then(WireValue::as_str) == Some("length") {
            return Err(reply_cut(ask, usage));
        }
        let message = choice
            .get("message")
            .and_then(WireValue::as_object)
            .ok_or_else(|| provider_failed("openai-compatible response has no message"))?;
        // What the model wrote, and the reasoning a server that separates it
        // returns, as vLLM, llama.cpp and DeepSeek name it.
        let written = |field: &str| {
            message
                .get(field)
                .and_then(WireValue::as_str)
                .filter(|text| !text.trim().is_empty())
                .map(str::to_owned)
        };
        let said = ModelReply {
            text: written("content"),
            reasoning: written("reasoning_content").or_else(|| written("reasoning")),
            served_by: response
                .get("model")
                .and_then(WireValue::as_str)
                .map(str::to_owned),
            usage,
            ..ModelReply::default()
        };
        let Some(calls) = message.get("tool_calls").filter(|value| !value.is_null()) else {
            return Ok(said);
        };
        let calls = calls
            .as_array()
            .ok_or_else(|| provider_failed("openai-compatible tool calls must be an array"))?;
        let mut uses = Vec::with_capacity(calls.len());
        for call in calls {
            let id = call
                .get("id")
                .and_then(WireValue::as_str)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| provider_failed("openai-compatible tool call has no id"))?;
            if call.get("type").and_then(WireValue::as_str) != Some("function") {
                return Err(provider_failed(
                    "openai-compatible tool call is not a function",
                ));
            }
            let function = call
                .get("function")
                .and_then(WireValue::as_object)
                .ok_or_else(|| provider_failed("openai-compatible tool call has no function"))?;
            let wire_name = function
                .get("name")
                .and_then(WireValue::as_str)
                .ok_or_else(|| provider_failed("openai-compatible tool call has no name"))?;
            let input = function
                .get("arguments")
                .and_then(WireValue::as_str)
                .and_then(|value| serde_json::from_str::<JsonValue>(value).ok())
                .unwrap_or(JsonValue::Null);
            uses.push(AgentToolUse {
                id: id.to_owned(),
                name: tools
                    .real_name(wire_name)
                    .unwrap_or(UNRECOGNIZED_MODEL_TOOL)
                    .to_owned(),
                input,
                // Gemini signs each call and refuses a replay without it.
                replay: call.get("extra_content").cloned(),
            });
        }
        Ok(ModelReply {
            tool_uses: uses,
            ..said
        })
    }
}

impl<T: RuntimeHttpTransport> ModelCaller for ChatCompletionsCaller<T> {
    fn reply(
        &self,
        tools: &AgentToolNameMap,
        transcript: &[AgentTurn],
        ask: &ModelAsk,
    ) -> Result<ModelReply, RuntimeError> {
        let mut body = json!({
            "model":self.model,
            "messages":self.messages_json(transcript),
            "tools":Self::tools_json(tools),
            "tool_choice":ask.required_tool.as_deref().map_or(json!("auto"), |name| {
                json!({"type":"function","function":{"name":wire_tool_name(name)}})
            }),
            // The current name; OpenAI's newer models refuse `max_tokens`.
            "max_completion_tokens":ask.output_tokens,
        });
        if self.thinking == crate::config::DriveThinking::Off
            && let Some(body) = body.as_object_mut()
        {
            body.insert(
                "chat_template_kwargs".to_owned(),
                json!({"enable_thinking": false}),
            );
        }
        let body = serde_json::to_string(&body)
            .map_err(|error| RuntimeError::json("serializing openai-compatible request", error))?;
        let mut headers = vec![RuntimeHttpHeader::new("content-type", "application/json")];
        if let Some(api_key) = &self.api_key {
            headers.push(RuntimeHttpHeader::new(
                "authorization",
                format!("Bearer {}", api_key.expose()),
            ));
        }
        let response = self
            .transport
            .send(RuntimeHttpRequest {
                method: HttpMethod::Post,
                url: self.endpoint.clone(),
                headers,
                body: Some(body.into()),
            })
            .map_err(|error| {
                timed_out(&error).unwrap_or_else(|| {
                    provider_unavailable(format!(
                        "openai-compatible model endpoint is unavailable: {error}"
                    ))
                })
            })?;
        if !(200..300).contains(&response.status) {
            return Err(provider_response_failed(
                &response,
                self.api_key.as_ref().map(SecretString::expose),
            ));
        }
        Self::parse_reply(tools, &response.body, ask)
    }
}
