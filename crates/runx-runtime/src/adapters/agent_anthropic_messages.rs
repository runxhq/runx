// Module rationale: the dialect keeps request shaping, tool-use parsing, and
// error mapping in one reviewed HTTP boundary.
//! The `anthropic_messages` dialect for the drive loop.
//!
//! Translates the provider-agnostic [`AgentTurn`] transcript into a Messages
//! request and parses `tool_use` content blocks back into
//! [`AgentToolUse`], reusing the runtime HTTP transport rather than adding a new
//! HTTP client. Following the codebase convention for runtime HTTP call sites
//! (for example, the registry client), the wire is built and parsed with
//! `serde_json::Value` and converted to/from the runx `JsonValue` only at the
//! domain boundary.

use runx_contracts::JsonValue;
use serde_json::{Value as WireValue, json};

use super::agent_loop::{
    AgentToolUse, AgentTurn, CallUsage, ModelAsk, ModelCaller, ModelReply, model_transport_failed,
    offered_name, provider_response_failed, reply_cut,
};
use crate::RuntimeError;
use crate::credentials::SecretString;
use crate::execution::engine::turn::projection::{AgentToolNameMap, wire_tool_name};
use crate::http::{HttpMethod, RuntimeHttpHeader, RuntimeHttpRequest, RuntimeHttpTransport};

pub(crate) const MESSAGES_VERSION: &str = "2023-06-01";

/// Calls a Messages endpoint to produce the model's next tool-use requests.
pub struct AnthropicMessagesCaller<T> {
    transport: T,
    url: String,
    api_key: SecretString,
    model: String,
}

impl<T> AnthropicMessagesCaller<T> {
    pub fn new(transport: T, url: String, api_key: SecretString, model: String) -> Self {
        Self {
            transport,
            url,
            api_key,
            model,
        }
    }
}

fn tools_json(tools: &AgentToolNameMap) -> Vec<WireValue> {
    tools
        .definitions()
        .iter()
        .map(|tool| {
            json!({
                "name": wire_tool_name(&tool.name),
                "description": tool.description,
                "input_schema": to_wire(&tool.input_schema),
            })
        })
        .collect()
}

/// Convert a runx `JsonValue` to a wire `serde_json::Value`. A plain value never
/// fails to serialize; default to null rather than propagate an impossible error.
fn to_wire(value: &JsonValue) -> WireValue {
    serde_json::to_value(value).unwrap_or(WireValue::Null)
}

/// The transcript as Messages turns. Roles alternate: guidance that follows a
/// round's tool results joins their user turn, after its `tool_result` blocks.
fn messages_json(transcript: &[AgentTurn]) -> Vec<WireValue> {
    let mut messages: Vec<WireValue> = Vec::new();
    for message in transcript.iter().filter_map(message_json) {
        match messages.last_mut() {
            Some(last) if last["role"] == message["role"] => {
                if let (Some(content), Some(more)) = (
                    last["content"].as_array_mut(),
                    message["content"].as_array(),
                ) {
                    content.extend(more.iter().cloned());
                }
            }
            _ => messages.push(message),
        }
    }
    messages
}

fn message_json(turn: &AgentTurn) -> Option<WireValue> {
    Some(match turn {
        AgentTurn::System(_) => return None,
        AgentTurn::User(text) => json!({
            "role": "user",
            "content": [{ "type": "text", "text": text }],
        }),
        AgentTurn::Assistant(reply) => json!({
            "role": "assistant",
            "content": reply.replay.clone().unwrap_or_else(|| {
                WireValue::Array(
                    reply
                        .text
                        .iter()
                        .map(|text| json!({ "type": "text", "text": text }))
                        .chain(reply.tool_uses.iter().map(|use_| json!({
                            "type": "tool_use",
                            "id": use_.id,
                            "name": wire_tool_name(&use_.name),
                            "input": to_wire(&use_.input),
                        })))
                        .collect(),
                )
            }),
        }),
        AgentTurn::ToolResults(results) => json!({
            "role": "user",
            "content": results
                .iter()
                .map(|result| json!({
                    "type": "tool_result",
                    "tool_use_id": result.tool_use_id,
                    "content": result.content,
                    "is_error": result.is_error,
                }))
                .collect::<Vec<WireValue>>(),
        }),
    })
}

/// What a response says its call used. Its input is every token the model
/// read: those it was sent fresh, those written to the prompt cache and those
/// read from it, which the response counts apart.
fn usage(value: &WireValue) -> Option<CallUsage> {
    let usage = value.get("usage")?;
    let count = |field: &str| usage.get(field)?.as_u64();
    // A response that used no cache may leave its cache counts out.
    let cached = |field: &str| match usage.get(field) {
        None | Some(WireValue::Null) => Some(0),
        Some(tokens) => tokens.as_u64(),
    };
    Some(CallUsage {
        input_tokens: count("input_tokens")?
            .saturating_add(cached("cache_creation_input_tokens")?)
            .saturating_add(cached("cache_read_input_tokens")?),
        output_tokens: count("output_tokens")?,
        cached_input_tokens: cached("cache_read_input_tokens")?,
    })
}

fn parse_reply(body: &str, ask: &ModelAsk) -> Result<ModelReply, RuntimeError> {
    let value: WireValue = serde_json::from_str(body)
        .map_err(|source| RuntimeError::json("parsing anthropic response", source))?;
    let usage = usage(&value);
    // A tool call cut at the cap is never whole, so the reply is asked for
    // again with more room.
    if value.get("stop_reason").and_then(WireValue::as_str) == Some("max_tokens") {
        return Err(reply_cut(ask, usage));
    }
    let said = ModelReply {
        served_by: value
            .get("model")
            .and_then(WireValue::as_str)
            .map(str::to_owned),
        usage,
        ..ModelReply::default()
    };
    let Some(content) = value.get("content").and_then(WireValue::as_array) else {
        return Ok(said);
    };
    // What the model wrote and its thinking, each in its blocks' order.
    let joined = |kind: &str, field: &str| {
        let parts = content
            .iter()
            .filter(|block| block.get("type").and_then(WireValue::as_str) == Some(kind))
            .filter_map(|block| block.get(field).and_then(WireValue::as_str))
            .filter(|text| !text.trim().is_empty())
            .collect::<Vec<_>>();
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    };
    let mut uses = Vec::new();
    for block in content {
        if block.get("type").and_then(WireValue::as_str) != Some("tool_use") {
            continue;
        }
        let (Some(id), Some(name)) = (
            block.get("id").and_then(WireValue::as_str),
            block.get("name").and_then(WireValue::as_str),
        ) else {
            continue;
        };
        let input_wire = block.get("input").cloned().unwrap_or(WireValue::Null);
        let input = serde_json::from_value(input_wire).unwrap_or(JsonValue::Null);
        uses.push(AgentToolUse {
            id: id.to_owned(),
            name: name.to_owned(),
            input,
            sent: None,
        });
    }
    Ok(ModelReply {
        schema_response: false,
        replay: Some(WireValue::Array(content.clone())),
        tool_uses: uses,
        text: joined("text", "text"),
        reasoning: joined("thinking", "thinking"),
        ..said
    })
}

impl<T: RuntimeHttpTransport> ModelCaller for AnthropicMessagesCaller<T> {
    fn reply(
        &self,
        tools: &AgentToolNameMap,
        transcript: &[AgentTurn],
        ask: &ModelAsk,
    ) -> Result<ModelReply, RuntimeError> {
        let mut request_body = json!({
            "model": self.model,
            "max_tokens": ask.output_tokens,
            "messages": messages_json(transcript),
            "tools": tools_json(tools),
        });
        // Forced tool choice is incompatible with several Messages models
        // and thinking modes. State the constraint as guidance; the shared
        // loop still admits only the required tool on this reply.
        let mut system = transcript
            .iter()
            .filter_map(|turn| match turn {
                AgentTurn::System(text) => Some(json!({"type": "text", "text": text})),
                _ => None,
            })
            .collect::<Vec<_>>();
        if let Some(name) = &ask.required_tool {
            system.push(json!({"type":"text", "text":format!("For this reply, call only {} to finish the turn.", wire_tool_name(name))}));
        }
        if !system.is_empty() {
            request_body["system"] = system.into();
        }
        let request_body = serde_json::to_string(&request_body)
            .map_err(|source| RuntimeError::json("serializing anthropic request", source))?;
        let response = self
            .transport
            .send(RuntimeHttpRequest {
                method: HttpMethod::Post,
                url: self.url.clone(),
                headers: vec![
                    RuntimeHttpHeader::new("x-api-key", self.api_key.expose()),
                    RuntimeHttpHeader::new("anthropic-version", MESSAGES_VERSION),
                    RuntimeHttpHeader::new("content-type", "application/json"),
                ],
                body: Some(request_body.into()),
            })
            .map_err(|error| model_transport_failed("anthropic request failed", error))?;
        if !(200..300).contains(&response.status) {
            return Err(provider_response_failed(
                &response,
                Some(self.api_key.expose()),
            ));
        }
        let mut reply = parse_reply(&response.body, ask)?;
        for use_ in &mut reply.tool_uses {
            (use_.name, use_.sent) = offered_name(tools, &use_.name);
        }
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_assistant_reply_retains_every_content_block_once()
    -> Result<(), Box<dyn std::error::Error>> {
        let content = json!([
            {"type":"thinking","thinking":"sample","signature":"opaque-signature"},
            {"type":"redacted_thinking","data":"opaque-redaction"},
            {"type":"text","text":"I will inspect both."},
            {"type":"tool_use","id":"tu_1","name":"acme_post","input":{"text":"one"}},
            {"type":"tool_use","id":"tu_2","name":"acme_post","input":{"text":"two"}}
        ]);
        let stub = StubTransport {
            body: json!({"content":content}).to_string(),
            status: 200,
            requests: RefCell::new(Vec::new()),
        };
        let reply = caller(&stub).reply(
            &tools("acme.post")?,
            &[AgentTurn::User("go".to_owned())],
            &ASK,
        )?;
        assert_eq!(reply.tool_uses.len(), 2);
        assert_eq!(reply.tool_uses[0].name, "acme.post");
        caller(&stub).reply(
            &tools("acme.post")?,
            &[
                AgentTurn::User("go".to_owned()),
                AgentTurn::Assistant(Box::new(reply)),
                AgentTurn::ToolResults(vec![
                    crate::adapters::agent_loop::AgentToolResult {
                        tool_use_id: "tu_1".to_owned(),
                        content: "one".to_owned(),
                        is_error: false,
                    },
                    crate::adapters::agent_loop::AgentToolResult {
                        tool_use_id: "tu_2".to_owned(),
                        content: "two".to_owned(),
                        is_error: false,
                    },
                ]),
            ],
            &ASK,
        )?;
        let requests = stub.requests.borrow();
        let body: WireValue = serde_json::from_str(
            requests[1]
                .body
                .as_ref()
                .and_then(|body| body.as_text())
                .ok_or("request body")?,
        )?;
        assert_eq!(body["messages"][1]["content"], content);
        assert_eq!(body["messages"][1]["role"], "assistant");
        Ok(())
    }

    const ASK: crate::adapters::agent_loop::ModelAsk = crate::adapters::agent_loop::ModelAsk {
        output_tokens: 8192,
        required_tool: None,
        counts_only: false,
    };
    use super::*;
    use crate::adapters::agent_loop::AgentTurn;
    use crate::http::{RuntimeHttpError, RuntimeHttpRequest, RuntimeHttpResponse};
    use std::cell::RefCell;

    struct StubTransport {
        body: String,
        status: u16,
        requests: RefCell<Vec<RuntimeHttpRequest>>,
    }

    impl RuntimeHttpTransport for &StubTransport {
        fn send(
            &self,
            request: RuntimeHttpRequest,
        ) -> Result<RuntimeHttpResponse, RuntimeHttpError> {
            self.requests.borrow_mut().push(request);
            Ok(RuntimeHttpResponse {
                status: self.status,
                body: self.body.clone(),
                binary: None,
                headers: Vec::new(),
                body_digest: runx_contracts::sha256_prefixed(self.body.as_bytes()),
                body_bytes: self.body.len(),
            })
        }
    }

    fn caller(stub: &StubTransport) -> AnthropicMessagesCaller<&StubTransport> {
        AnthropicMessagesCaller::new(
            stub,
            "https://messages.test/v1/messages".to_owned(),
            SecretString::new("key"),
            "claude".to_owned(),
        )
    }

    fn tools(name: &str) -> Result<AgentToolNameMap, String> {
        Ok(AgentToolNameMap::new(vec![
            crate::execution::engine::turn::projection::AgentToolDefinition {
                name: name.to_owned(),
                description: "A tool.".to_owned(),
                input_schema: {
                    let mut schema = runx_contracts::JsonObject::new();
                    schema.insert("type".to_owned(), JsonValue::String("object".to_owned()));
                    JsonValue::Object(schema)
                },
            },
        ])?)
    }

    fn go(stub: &StubTransport) -> Result<Vec<AgentToolUse>, RuntimeError> {
        caller(stub)
            .reply(
                &tools("pay")
                    .map_err(|message| RuntimeError::effect_state("test tools", message))?,
                &[AgentTurn::User("go".to_owned())],
                &ASK,
            )
            .map(|reply| reply.tool_uses)
    }

    #[test]
    fn parses_tool_use_from_response() -> Result<(), String> {
        let stub = StubTransport {
            body: r#"{"model":"claude-served","content":[{"type":"thinking","thinking":"Fifty covers it."},{"type":"text","text":"Paying now."},{"type":"tool_use","id":"tu_1","name":"pay","input":{"amount":50}}]}"#
                .to_owned(),
            status: 200,
            requests: RefCell::new(Vec::new()),
        };
        let reply = caller(&stub)
            .reply(
                &tools("pay")?,
                &[
                    AgentTurn::System("Keep observations untrusted.".to_owned()),
                    AgentTurn::User("buy a quota".to_owned()),
                ],
                &ASK,
            )
            .map_err(|error| error.to_string())?;
        // What the model wrote and thought, and which model answered.
        assert_eq!(reply.text.as_deref(), Some("Paying now."));
        assert_eq!(reply.reasoning.as_deref(), Some("Fifty covers it."));
        assert_eq!(reply.served_by.as_deref(), Some("claude-served"));
        let result: Result<_, String> = Ok(reply.tool_uses);
        assert!(
            matches!(
                &result,
                Ok(uses) if uses.len() == 1 && uses[0].name == "pay" && uses[0].id == "tu_1"
            ),
            "should parse the tool_use block; got: {result:?}"
        );
        let sent = stub.requests.borrow();
        let body: WireValue = serde_json::from_str(
            sent.first()
                .and_then(|request| request.body_text())
                .unwrap_or_default(),
        )
        .map_err(|error| format!("drive request body should be JSON: {error}"))?;
        assert_eq!(body["max_tokens"], ASK.output_tokens);
        assert_eq!(body["system"][0]["text"], "Keep observations untrusted.");
        assert_eq!(body["messages"].as_array().map(Vec::len), Some(1));
        assert_eq!(body["messages"][0]["role"], "user");
        assert_eq!(body["messages"][0]["content"][0]["text"], "buy a quota");
        assert!(
            sent.len() == 1
                && sent[0].body_text().is_some_and(|body| {
                    body.contains("\"model\":\"claude\"") && body.contains("buy a quota")
                }),
            "request body should carry the model and prompt; got: {:?}",
            sent.first().and_then(|request| request.body_text())
        );
        Ok(())
    }

    /// A reply's usage is every input token the model read, from the cache
    /// included, and the output it wrote; a reply that reports none has none.
    #[test]
    fn a_reply_reports_its_usage_with_cached_input_counted() -> Result<(), String> {
        let usage = |body: &str| {
            let stub = StubTransport {
                body: body.to_owned(),
                status: 200,
                requests: RefCell::new(Vec::new()),
            };
            caller(&stub)
                .reply(&tools("pay")?, &[AgentTurn::User("go".to_owned())], &ASK)
                .map(|reply| reply.usage)
                .map_err(|error| error.to_string())
        };
        assert_eq!(
            usage(
                r#"{"content":[],"usage":{"input_tokens":20,"cache_creation_input_tokens":1000,"cache_read_input_tokens":3000,"output_tokens":50}}"#
            )?,
            Some(CallUsage {
                input_tokens: 4020,
                output_tokens: 50,
                // Read from the cache, which a model may price apart.
                cached_input_tokens: 3000,
            })
        );
        assert_eq!(
            usage(r#"{"content":[],"usage":{"input_tokens":20,"output_tokens":5}}"#)?,
            Some(CallUsage {
                input_tokens: 20,
                output_tokens: 5,
                cached_input_tokens: 0,
            })
        );
        assert_eq!(usage(r#"{"content":[]}"#)?, None);
        Ok(())
    }

    #[test]
    fn namespaced_tool_ref_is_flattened_on_the_wire_and_restored_on_the_way_in()
    -> Result<(), String> {
        let stub = StubTransport {
            body: r#"{"content":[{"type":"tool_use","id":"tu_1","name":"acme_post","input":{}}]}"#
                .to_owned(),
            status: 200,
            requests: RefCell::new(Vec::new()),
        };
        let uses = caller(&stub)
            .reply(
                &tools("acme.post")?,
                &[AgentTurn::User("go".to_owned())],
                &ModelAsk {
                    required_tool: Some("acme.post".to_owned()),
                    counts_only: false,
                    ..ASK
                },
            )
            .map_err(|error| format!("call should succeed: {error}"))?
            .tool_uses;
        // The model's flattened call maps back to the dotted runx tool name.
        assert_eq!(uses.len(), 1);
        assert_eq!(uses[0].name, "acme.post");
        // The tool was offered to Anthropic without a dot (the API rejects dots).
        let sent = stub.requests.borrow();
        let body = sent[0].body_text().unwrap_or_default();
        let request: WireValue = serde_json::from_str(body).map_err(|error| error.to_string())?;
        assert!(request.get("tool_choice").is_none());
        assert!(
            request["system"]
                .to_string()
                .contains("call only acme_post")
        );
        assert!(
            body.contains("\"acme_post\"") && !body.contains("acme.post"),
            "tool must be offered flattened, never dotted; got: {body}"
        );
        Ok(())
    }

    #[test]
    fn unoffered_wire_tool_name_is_replaced_before_leaving_provider_boundary()
    -> Result<(), Box<dyn std::error::Error>> {
        const SENSITIVE_MARKER: &str = "customer_secret_as_tool_name";
        let stub = StubTransport {
            body: format!(
                r#"{{"content":[{{"type":"tool_use","id":"tu_1","name":"{SENSITIVE_MARKER}","input":{{}}}}]}}"#
            ),
            status: 200,
            requests: RefCell::new(Vec::new()),
        };
        let reply = caller(&stub).reply(
            &tools("acme.post")?,
            &[AgentTurn::User("go".to_owned())],
            &ASK,
        )?;
        let uses = &reply.tool_uses;

        assert_eq!(
            uses[0].name,
            crate::adapters::agent_loop::UNRECOGNIZED_MODEL_TOOL
        );
        assert!(!uses[0].name.contains(SENSITIVE_MARKER));
        // What it sent is kept on the call, only to say back to it.
        assert_eq!(uses[0].sent.as_deref(), Some(SENSITIVE_MARKER));
        Ok(())
    }

    #[test]
    fn too_many_requests_is_a_failure_to_ask_again() -> Result<(), String> {
        let stub = StubTransport {
            body: "rate limited".to_owned(),
            status: 429,
            requests: RefCell::new(Vec::new()),
        };
        let result = go(&stub);
        assert!(
            matches!(&result, Err(RuntimeError::ModelUnavailable { detail, retry_after: None }) if detail == "status 429"),
            "a 429 is asked again; got: {result:?}"
        );
        Ok(())
    }

    #[test]
    fn a_reply_stopped_at_its_cap_is_cut() -> Result<(), String> {
        let stub = StubTransport {
            body: r#"{"stop_reason":"max_tokens","content":[],"usage":{"input_tokens":10,"output_tokens":8192}}"#
                .to_owned(),
            status: 200,
            requests: RefCell::new(Vec::new()),
        };
        let result = go(&stub);
        assert!(
            matches!(
                &result,
                Err(RuntimeError::ModelReplyCut {
                    output_cap: 8192,
                    output_tokens: Some(8192),
                    ..
                })
            ),
            "got: {result:?}"
        );
        Ok(())
    }

    #[test]
    fn a_refusal_names_the_providers_own_error() -> Result<(), String> {
        let stub = StubTransport {
            body: r#"{"type":"error","error":{"type":"not_found_error","message":"model: claude-retired"}}"#
                .to_owned(),
            status: 404,
            requests: RefCell::new(Vec::new()),
        };
        let result = go(&stub);
        assert!(
            matches!(&result, Err(RuntimeError::ModelProvider { detail })
                if detail == "status 404 not_found_error: model: claude-retired"),
            "got: {result:?}"
        );
        Ok(())
    }

    #[test]
    fn no_tool_use_blocks_yields_empty() -> Result<(), String> {
        let stub = StubTransport {
            body: r#"{"content":[{"type":"text","text":"done"}]}"#.to_owned(),
            status: 200,
            requests: RefCell::new(Vec::new()),
        };
        let result = go(&stub);
        assert!(
            matches!(&result, Ok(uses) if uses.is_empty()),
            "no tool_use blocks should yield no uses; got: {result:?}"
        );
        Ok(())
    }

    #[test]
    fn malformed_json_body_is_a_parse_error() -> Result<(), String> {
        let stub = StubTransport {
            body: "not json at all".to_owned(),
            status: 200,
            requests: RefCell::new(Vec::new()),
        };
        let result = go(&stub);
        assert!(
            result.is_err(),
            "a malformed body must error, not panic; got: {result:?}"
        );
        Ok(())
    }

    #[test]
    fn absent_content_yields_empty() -> Result<(), String> {
        let stub = StubTransport {
            body: "{}".to_owned(),
            status: 200,
            requests: RefCell::new(Vec::new()),
        };
        let result = go(&stub);
        assert!(
            matches!(&result, Ok(uses) if uses.is_empty()),
            "a response with no content array should yield no uses; got: {result:?}"
        );
        Ok(())
    }

    #[test]
    fn tool_use_block_missing_id_or_name_is_skipped() -> Result<(), String> {
        // One block missing id, one missing name, one well-formed: only the
        // well-formed block survives. A partial block is never half-parsed.
        let stub = StubTransport {
            body: r#"{"content":[
                {"type":"tool_use","name":"no_id","input":{}},
                {"type":"tool_use","id":"no_name","input":{}},
                {"type":"tool_use","id":"ok","name":"pay","input":{"a":1}}
            ]}"#
            .to_owned(),
            status: 200,
            requests: RefCell::new(Vec::new()),
        };
        let result = go(&stub);
        assert!(
            matches!(&result, Ok(uses) if uses.len() == 1 && uses[0].id == "ok" && uses[0].name == "pay"),
            "blocks missing id or name must be skipped; got: {result:?}"
        );
        Ok(())
    }

    #[test]
    fn tool_use_missing_input_defaults_to_null() -> Result<(), String> {
        let stub = StubTransport {
            body: r#"{"content":[{"type":"tool_use","id":"t","name":"pay"}]}"#.to_owned(),
            status: 200,
            requests: RefCell::new(Vec::new()),
        };
        let result = go(&stub);
        assert!(
            matches!(&result, Ok(uses) if uses.len() == 1 && matches!(uses[0].input, JsonValue::Null)),
            "a tool_use with no input defaults to a null input; got: {result:?}"
        );
        Ok(())
    }
}
