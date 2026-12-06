//! The `chat_completions` dialect for the shared agent loop: the wire format
//! most providers and local model servers speak.

use runx_contracts::JsonValue;
use serde_json::{Value as WireValue, json};

use super::agent_loop::{
    AgentToolUse, AgentTurn, CallUsage, ModelAsk, ModelCaller, ModelReply, model_transport_failed,
    offered_name, provider_failed, provider_response_failed, reply_cut,
};
use crate::RuntimeError;
use crate::credentials::SecretString;
use crate::execution::engine::turn::projection::{AgentToolNameMap, wire_tool_name};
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
                        // What it wrote goes back as it wrote it, and its
                        // calls beside it when it made any.
                        let mut message = json!({"role":"assistant","content":reply.text});
                        if !tool_calls.is_empty() {
                            message["tool_calls"] = WireValue::Array(tool_calls);
                        }
                        message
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
        let mut read_from_text = Vec::new();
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
            let mut arguments = function
                .get("arguments")
                .and_then(WireValue::as_str)
                .and_then(|value| serde_json::from_str::<WireValue>(value).ok())
                .unwrap_or(WireValue::Null);
            let (name, sent) = offered_name(tools, wire_name);
            if let Some(schema) = tools
                .definitions()
                .iter()
                .find(|definition| definition.name == name)
                .and_then(|definition| serde_json::to_value(&definition.input_schema).ok())
            {
                read_from_text.extend(
                    read_typed_arguments(&schema, &mut arguments)
                        .into_iter()
                        .map(|argument| format!("{name}.{argument}")),
                );
            }
            let input = serde_json::from_value::<JsonValue>(arguments).unwrap_or(JsonValue::Null);
            uses.push(AgentToolUse {
                id: id.to_owned(),
                name,
                input,
                sent,
            });
        }
        Ok(ModelReply {
            tool_uses: uses,
            read_from_text,
            ..said
        })
    }
}

/// Read each top-level argument of `input` that came as text where
/// `schema` takes a list, an object, a number or a boolean, and never text,
/// as the JSON that text holds, when it holds exactly that: a
/// chat-completions server can carry an argument as its text, as some
/// models' tool-call formats state each one, and a server that doesn't
/// convert it by the tool's schema passes the text on, `"20"` for 20 and
/// `"false"` for false. Text where the schema could take text, or that holds
/// anything else, stays as it came. Returns the arguments read, by name.
fn read_typed_arguments(schema: &WireValue, input: &mut WireValue) -> Vec<String> {
    let (Some(properties), Some(arguments)) = (
        schema.get("properties").and_then(WireValue::as_object),
        input.as_object_mut(),
    ) else {
        return Vec::new();
    };
    let mut read = Vec::new();
    for (name, value) in arguments.iter_mut() {
        let WireValue::String(text) = value else {
            continue;
        };
        let Some(kinds) = properties.get(name).and_then(json_kinds) else {
            continue;
        };
        if kinds.contains("string") {
            continue;
        }
        let parsed = match serde_json::from_str::<WireValue>(text) {
            Ok(parsed @ WireValue::Array(_)) if kinds.contains("array") => parsed,
            Ok(parsed @ WireValue::Object(_)) if kinds.contains("object") => parsed,
            Ok(parsed @ WireValue::Number(_))
                if kinds.contains("integer") || kinds.contains("number") =>
            {
                parsed
            }
            Ok(parsed @ WireValue::Bool(_)) if kinds.contains("boolean") => parsed,
            _ => continue,
        };
        *value = parsed;
        read.push(name.clone());
    }
    read
}

/// The JSON types `schema` can take, when it says: its `type`, every
/// `allOf` member's together, or any `anyOf` or `oneOf` member's. None when
/// it doesn't say, as a schema with no type can take anything.
fn json_kinds(schema: &WireValue) -> Option<std::collections::BTreeSet<String>> {
    let schema = schema.as_object()?;
    let mut kinds: Option<std::collections::BTreeSet<String>> = match schema.get("type") {
        Some(WireValue::String(kind)) => Some([kind.clone()].into()),
        Some(WireValue::Array(listed)) => Some(
            listed
                .iter()
                .filter_map(WireValue::as_str)
                .map(str::to_owned)
                .collect(),
        ),
        _ => None,
    };
    if let Some(WireValue::Array(members)) = schema.get("allOf") {
        for member in members {
            if let Some(member) = json_kinds(member) {
                kinds = Some(match kinds {
                    Some(kinds) => kinds.intersection(&member).cloned().collect(),
                    None => member,
                });
            }
        }
    }
    for keyword in ["anyOf", "oneOf"] {
        if let Some(WireValue::Array(members)) = schema.get(keyword) {
            let mut any = std::collections::BTreeSet::new();
            for member in members {
                any.extend(json_kinds(member)?);
            }
            kinds = Some(match kinds {
                Some(kinds) => kinds.intersection(&any).cloned().collect(),
                None => any,
            });
        }
    }
    kinds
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
        // Some servers, Ollama's among them, take a cap only by its older
        // name. A count reads nothing the model writes, so it names its cap
        // both ways; a turn's own cap stays as each server takes it.
        if ask.counts_only {
            body["max_tokens"] = json!(ask.output_tokens);
        }
        match self.thinking {
            crate::config::DriveThinking::Default => {}
            crate::config::DriveThinking::Low => {
                body["reasoning_effort"] = json!("low");
            }
            crate::config::DriveThinking::Off if self.structured_final => {
                body["reasoning_effort"] = json!("none");
            }
            crate::config::DriveThinking::Off => {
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
    use crate::execution::engine::turn::projection::AgentToolDefinition;

    #[test]
    fn compatible_usage_includes_reasoning_even_when_the_reply_is_cut()
    -> Result<(), Box<dyn std::error::Error>> {
        let tools = AgentToolNameMap::new(vec![])?;
        let ask = ModelAsk {
            output_tokens: 8192,
            required_tool: None,
            counts_only: false,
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

    /// A server that passes an argument on as its text, where the tool takes
    /// a list, an object, a number or a boolean, has it read as the JSON the
    /// text holds, and the reply says which it read. Text where the tool
    /// could take text, text that holds something else, and a value inside
    /// an argument stay as they came.
    #[test]
    fn an_argument_sent_as_text_is_read_by_its_schema_and_said()
    -> Result<(), Box<dyn std::error::Error>> {
        let schema = json!({
            "type": "object",
            "properties": {
                "test_matrix": {"allOf": [
                    {"type": "array", "items": {"type": "object"}},
                    {"type": "array"},
                ]},
                "profile": {"type": "object", "properties": {"caller_work": {"type": "array"}}},
                "note": {"type": ["string", "array"]},
                "rows": {"type": "array"},
                "when": {"anyOf": [{"type": "object"}, {"type": "null"}]},
                "limit": {"type": "integer"},
                "events": {"type": "boolean"},
                "run_id": {"type": "string"},
                "count": {"type": "integer"},
            },
        });
        let tools = AgentToolNameMap::new(vec![AgentToolDefinition {
            name: "turn_complete".to_owned(),
            description: "answer".to_owned(),
            input_schema: serde_json::from_value(schema)?,
        }])?;
        let arguments = json!({
            "test_matrix": "[{\"check\": \"inspection\", \"status\": \"passed\"}]",
            "profile": {"caller_work": "a sentence, not a list"},
            "note": "[\"text it may be\"]",
            "rows": "{\"an\": \"object, not a list\"}",
            "when": "{\"at\": \"noon\"}",
            // As walk 1's model sent run.list and run.read theirs.
            "limit": "20",
            "events": "false",
            "run_id": "20",
            "count": "twenty",
        });
        let body = json!({
            "choices": [{"finish_reason": "tool_calls", "message": {
                "role": "assistant",
                "tool_calls": [{"id": "call_1", "type": "function", "function": {
                    "name": "turn_complete",
                    "arguments": arguments.to_string(),
                }}],
            }}],
        })
        .to_string();
        let reply = ChatCompletionsCaller::<()>::parse_reply(
            &tools,
            &body,
            &ModelAsk {
                output_tokens: 1024,
                required_tool: None,
                counts_only: false,
            },
        )?;
        let input = serde_json::to_value(&reply.tool_uses[0].input)?;
        assert_eq!(
            input["test_matrix"],
            json!([{"check": "inspection", "status": "passed"}])
        );
        assert_eq!(input["when"], json!({"at": "noon"}));
        assert_eq!(
            input["profile"]["caller_work"],
            json!("a sentence, not a list")
        );
        assert_eq!(input["note"], json!("[\"text it may be\"]"));
        assert_eq!(input["rows"], json!("{\"an\": \"object, not a list\"}"));
        // A number and a boolean are read by their schema; text the tool
        // takes as text, and text that holds no number, stay text.
        assert_eq!(input["limit"], json!(20));
        assert_eq!(input["events"], json!(false));
        assert_eq!(input["run_id"], json!("20"));
        assert_eq!(input["count"], json!("twenty"));
        let mut read = reply.read_from_text.clone();
        read.sort();
        assert_eq!(
            read,
            [
                "turn_complete.events",
                "turn_complete.limit",
                "turn_complete.test_matrix",
                "turn_complete.when"
            ]
        );
        Ok(())
    }
}
