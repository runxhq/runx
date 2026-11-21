//! The `chat_completions` dialect for the shared agent loop: the wire format
//! most providers and local model servers speak.

use runx_contracts::JsonValue;
use serde_json::{Value as WireValue, json};

use super::agent_loop::{
    AgentToolUse, AgentTurn, CallUsage, ModelAsk, ModelCaller, ModelReply, UNRECOGNIZED_MODEL_TOOL,
    model_transport_failed, provider_failed, provider_response_failed, reply_cut,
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
    structured_final: bool,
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
            structured_final: false,
        }
    }

    /// Whether the model reasons before it answers, as the operator set it.
    #[must_use]
    pub fn thinking(mut self, thinking: crate::config::DriveThinking) -> Self {
        self.thinking = thinking;
        self
    }

    #[must_use]
    pub fn structured_final(mut self, enabled: bool) -> Self {
        self.structured_final = enabled;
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
                AgentTurn::Assistant(reply) => {
                    let uses = &reply.tool_uses;
                    let message = reply.replay.clone().unwrap_or_else(|| {
                        let tool_calls = uses.iter().map(|use_| json!({
                            "id": use_.id,
                            "type": "function",
                            "function": {
                                "name": wire_tool_name(&use_.name),
                                "arguments": serde_json::to_string(&use_.input).unwrap_or_else(|_| "null".to_owned()),
                            }
                        })).collect::<Vec<_>>();
                        json!({"role":"assistant","content":null,"tool_calls":tool_calls})
                    });
                    messages.push(message);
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
            let input_tokens = usage.get("prompt_tokens")?.as_u64()?;
            let completion_tokens = usage.get("completion_tokens")?.as_u64()?;
            // Compatible providers may count reasoning in total_tokens but
            // outside completion_tokens. Never silently lose that work, or
            // invent a count when the provider's totals contradict each other.
            let output_tokens = match usage.get("total_tokens") {
                None | Some(WireValue::Null) => completion_tokens,
                Some(total) => total
                    .as_u64()?
                    .checked_sub(input_tokens)
                    .filter(|output| *output >= completion_tokens)?,
            };
            Some(CallUsage {
                input_tokens,
                output_tokens,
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
        match choice.get("finish_reason").and_then(WireValue::as_str) {
            Some("length") => return Err(reply_cut(ask, usage)),
            Some("content_filter") => return Err(provider_failed("chat completion was filtered")),
            _ => {}
        }
        let message = choice
            .get("message")
            .and_then(WireValue::as_object)
            .ok_or_else(|| provider_failed("openai-compatible response has no message"))?;
        let mut replay = message.clone();
        if replay.get("role").is_some_and(|role| role != "assistant") {
            return Err(provider_failed("chat completion has a non-assistant role"));
        }
        replay.insert("role".to_owned(), json!("assistant"));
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
            replay: Some(WireValue::Object(replay)),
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
        let mut messages = self.messages_json(transcript);
        let final_schema = match tools.definitions() {
            [tool] if self.structured_final && ask.required_tool.as_ref() == Some(&tool.name) => {
                Some(tool)
            }
            _ => None,
        };
        let mut body = if let Some(tool) = final_schema {
            // Some servers constrain decoding without showing the schema to the
            // model. It needs the field names and descriptions to choose values.
            let schema = json!(tool.input_schema);
            messages.push(json!({"role": "user", "content": format!(
                "Submit one JSON object following this JSON Schema:\n{schema}"
            )}));
            json!({
                "response_format": {"type":"json_schema","json_schema":{
                    "name": wire_tool_name(&tool.name), "strict":true, "schema": schema,
                }},
            })
        } else {
            json!({
                "tools": Self::tools_json(tools),
                "tool_choice": ask.required_tool.as_deref().map_or(json!("auto"), |name| {
                    json!({"type":"function","function":{"name":wire_tool_name(name)}})
                }),
            })
        };
        body["model"] = json!(self.model);
        body["messages"] = json!(messages);
        body["max_completion_tokens"] = json!(ask.output_tokens);
        if self.thinking == crate::config::DriveThinking::Off {
            if self.structured_final {
                body["reasoning_effort"] = json!("none");
            } else {
                body["chat_template_kwargs"] = json!({"enable_thinking": false});
            }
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
                model_transport_failed("openai-compatible model endpoint failed", error)
            })?;
        if !(200..300).contains(&response.status) {
            return Err(provider_response_failed(
                &response,
                self.api_key.as_ref().map(SecretString::expose),
            ));
        }
        let mut reply = Self::parse_reply(tools, &response.body, ask)?;
        if final_schema.is_some() {
            if !reply.tool_uses.is_empty()
                || reply
                    .replay
                    .as_ref()
                    .and_then(|value| value.get("refusal"))
                    .is_some_and(|v| !v.is_null())
            {
                return Err(provider_failed(
                    "the schema response was refused or contained a tool call",
                ));
            }
            reply.schema_response = true;
        }
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compatible_usage_includes_reasoning_even_when_the_reply_is_cut()
    -> Result<(), Box<dyn std::error::Error>> {
        let tools = AgentToolNameMap::new(vec![])?;
        let ask = ModelAsk {
            output_tokens: 8192,
            required_tool: None,
        };
        let body = |finish: &str, usage: WireValue| {
            json!({
            "choices":[{"finish_reason":finish,"message":{"role":"assistant","content":"sample"}}],
            "usage":usage,
        }).to_string()
        };
        let usage = json!({"prompt_tokens":51657,"completion_tokens":328,"total_tokens":59845});
        let reply =
            ChatCompletionsCaller::<()>::parse_reply(&tools, &body("stop", usage.clone()), &ask)?;
        assert_eq!(
            reply.usage,
            Some(CallUsage {
                input_tokens: 51657,
                output_tokens: 8188,
                cached_input_tokens: 0,
            })
        );
        assert!(matches!(
            ChatCompletionsCaller::<()>::parse_reply(&tools, &body("length", usage), &ask),
            Err(RuntimeError::ModelReplyCut {
                output_tokens: Some(8188),
                ..
            })
        ));
        let reply = ChatCompletionsCaller::<()>::parse_reply(
            &tools,
            &body("stop", json!({"prompt_tokens":10,"completion_tokens":4})),
            &ask,
        )?;
        assert_eq!(
            reply.usage,
            Some(CallUsage {
                input_tokens: 10,
                output_tokens: 4,
                cached_input_tokens: 0,
            })
        );
        let reply = ChatCompletionsCaller::<()>::parse_reply(
            &tools,
            &body(
                "stop",
                json!({"prompt_tokens":10,"completion_tokens":4,"total_tokens":12}),
            ),
            &ask,
        )?;
        assert_eq!(reply.usage, None);
        Ok(())
    }
}
