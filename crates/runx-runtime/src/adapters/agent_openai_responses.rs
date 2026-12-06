//! The `openai_responses` dialect for the shared agent loop: OpenAI's
//! Responses API, the one its current models take function tools through.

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

pub struct OpenAiResponsesCaller<T> {
    transport: T,
    endpoint: String,
    api_key: SecretString,
    model: String,
}

impl<T> OpenAiResponsesCaller<T> {
    pub fn new(transport: T, endpoint: String, api_key: SecretString, model: String) -> Self {
        Self {
            transport,
            endpoint,
            api_key,
            model,
        }
    }

    fn tools_json(tools: &AgentToolNameMap) -> Vec<WireValue> {
        tools
            .definitions()
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "name": wire_tool_name(&tool.name),
                    "description": tool.description,
                    "parameters": serde_json::to_value(&tool.input_schema).unwrap_or(WireValue::Null),
                    // Strict schemas require every property; runx tool schemas
                    // are validated by the governed executor instead.
                    "strict": false,
                })
            })
            .collect()
    }

    fn parse_reply(
        tools: &AgentToolNameMap,
        body: &str,
        ask: &ModelAsk,
    ) -> Result<ModelReply, RuntimeError> {
        let response: WireValue = serde_json::from_str(body)
            .map_err(|_| provider_failed("openai response is not JSON"))?;
        let usage = response.get("usage").and_then(|usage| {
            Some(CallUsage {
                input_tokens: usage.get("input_tokens")?.as_u64()?,
                output_tokens: usage.get("output_tokens")?.as_u64()?,
                cached_input_tokens: usage
                    .pointer("/input_tokens_details/cached_tokens")
                    .and_then(WireValue::as_u64)
                    .unwrap_or(0),
            })
        });
        if response.get("status").and_then(WireValue::as_str) == Some("incomplete") {
            let reason = response
                .pointer("/incomplete_details/reason")
                .and_then(WireValue::as_str)
                .unwrap_or("unknown");
            if reason == "max_output_tokens" {
                return Err(reply_cut(ask, usage));
            }
            return Err(provider_failed(format!(
                "openai response was incomplete: {reason}"
            )));
        }
        let output = response
            .get("output")
            .and_then(WireValue::as_array)
            .ok_or_else(|| provider_failed("openai response has no output"))?;
        let mut uses = Vec::new();
        for item in output
            .iter()
            .filter(|item| item.get("type").and_then(WireValue::as_str) == Some("function_call"))
        {
            let id = item
                .get("call_id")
                .and_then(WireValue::as_str)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| provider_failed("openai function call has no call_id"))?;
            let wire_name = item
                .get("name")
                .and_then(WireValue::as_str)
                .ok_or_else(|| provider_failed("openai function call has no name"))?;
            let input = item
                .get("arguments")
                .and_then(WireValue::as_str)
                .and_then(|value| serde_json::from_str::<JsonValue>(value).ok())
                .unwrap_or(JsonValue::Null);
            let (name, sent) = offered_name(tools, wire_name);
            uses.push(AgentToolUse {
                id: id.to_owned(),
                name,
                input,
                sent,
            });
        }
        if output.iter().any(|item| {
            item.get("type").is_some_and(|kind| kind == "message")
                && item.get("role").is_some_and(|role| role != "assistant")
        }) {
            return Err(provider_failed("response output has a non-assistant role"));
        }
        // What the model wrote, and the summary of its reasoning the API
        // returns, each in its items' order.
        let joined = |kind: &str, parts: &str, part: &str| {
            let texts = output
                .iter()
                .filter(|item| item.get("type").and_then(WireValue::as_str) == Some(kind))
                .filter_map(|item| item.get(parts).and_then(WireValue::as_array))
                .flatten()
                .filter(|piece| piece.get("type").and_then(WireValue::as_str) == Some(part))
                .filter_map(|piece| piece.get("text").and_then(WireValue::as_str))
                .filter(|text| !text.trim().is_empty())
                .collect::<Vec<_>>();
            (!texts.is_empty()).then(|| texts.join("\n\n"))
        };
        Ok(ModelReply {
            schema_response: false,
            replay: Some(WireValue::Array(output.clone())),
            tool_uses: uses,
            usage,
            text: joined("message", "content", "output_text"),
            reasoning: joined("reasoning", "summary", "summary_text"),
            served_by: response
                .get("model")
                .and_then(WireValue::as_str)
                .map(str::to_owned),
            read_from_text: Vec::new(),
        })
    }
}

fn input_json(transcript: &[AgentTurn]) -> Vec<WireValue> {
    let mut input = Vec::new();
    for turn in transcript {
        match turn {
            AgentTurn::System(content) => input.push(json!({"role": "system", "content": content})),
            AgentTurn::User(content) => input.push(json!({"role": "user", "content": content})),
            AgentTurn::Assistant(reply) => {
                let uses = &reply.tool_uses;
                if let Some(items) = reply.replay.as_ref().and_then(WireValue::as_array) {
                    input.extend(items.iter().cloned());
                } else {
                    if let Some(text) = &reply.text {
                        input.push(json!({"role": "assistant", "content": text}));
                    }
                    input.extend(uses.iter().map(|use_| json!({
                        "type": "function_call",
                        "call_id": use_.id,
                        "name": wire_tool_name(&use_.name),
                        "arguments": serde_json::to_string(&use_.input).unwrap_or_else(|_| "null".to_owned()),
                    })));
                }
            }
            AgentTurn::ToolResults(results) => {
                input.extend(results.iter().map(|result| {
                    json!({
                        "type": "function_call_output",
                        "call_id": result.tool_use_id,
                        "output": result.content,
                    })
                }));
            }
        }
    }
    input
}

impl<T: RuntimeHttpTransport> ModelCaller for OpenAiResponsesCaller<T> {
    fn reply(
        &self,
        tools: &AgentToolNameMap,
        transcript: &[AgentTurn],
        ask: &ModelAsk,
    ) -> Result<ModelReply, RuntimeError> {
        let body = json!({
            "model": self.model,
            "input": input_json(transcript),
            "tools": Self::tools_json(tools),
            "tool_choice": ask.required_tool.as_deref().map_or(json!("auto"), |name| {
                json!({"type":"function","name":wire_tool_name(name)})
            }),
            "max_output_tokens": ask.output_tokens,
            // The loop replays its own transcript; OpenAI keeps nothing.
            "store": false,
        });
        let body = serde_json::to_string(&body)
            .map_err(|error| RuntimeError::json("serializing openai request", error))?;
        let response = self
            .transport
            .send(RuntimeHttpRequest {
                method: HttpMethod::Post,
                url: self.endpoint.clone(),
                headers: vec![
                    RuntimeHttpHeader::new("content-type", "application/json"),
                    RuntimeHttpHeader::new(
                        "authorization",
                        format!("Bearer {}", self.api_key.expose()),
                    ),
                ],
                body: Some(body.into()),
            })
            .map_err(|error| model_transport_failed("openai request failed", error))?;
        if !(200..300).contains(&response.status) {
            return Err(provider_response_failed(
                &response,
                Some(self.api_key.expose()),
            ));
        }
        Self::parse_reply(tools, &response.body, ask)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_assistant_reply_retains_opaque_state_and_original_items_once()
    -> Result<(), Box<dyn std::error::Error>> {
        let output = json!([
            {"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"opaque-continuation"},
            {"type":"function_call","id":"fc_1","call_id":"call_1","name":"acme_post","arguments":"{ \"text\": \"one\" }"},
            {"type":"message","role":"assistant","id":"msg_1","status":"completed","content":[{"type":"output_text","text":"Inspecting both.","annotations":[]}]},
            {"type":"function_call","id":"fc_2","call_id":"call_2","name":"acme_post","arguments":"{ \"text\": \"two\" }"}
        ]);
        let response = json!({"status":"completed","output":output}).to_string();
        let stub = stub(200, &response);
        let reply = caller(&stub).reply(&tools()?, &[AgentTurn::User("go".to_owned())], &ASK)?;
        assert_eq!(reply.tool_uses.len(), 2);
        caller(&stub).reply(
            &tools()?,
            &[
                AgentTurn::User("go".to_owned()),
                AgentTurn::Assistant(Box::new(reply)),
                AgentTurn::ToolResults(vec![
                    AgentToolResult {
                        tool_use_id: "call_1".to_owned(),
                        content: "one".to_owned(),
                        is_error: false,
                    },
                    AgentToolResult {
                        tool_use_id: "call_2".to_owned(),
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
        assert_eq!(
            &body["input"].as_array().ok_or("input array")?
                [1..1 + output.as_array().ok_or("output array")?.len()],
            output.as_array().ok_or("output array")?
        );
        Ok(())
    }

    const ASK: crate::adapters::agent_loop::ModelAsk = crate::adapters::agent_loop::ModelAsk {
        output_tokens: 8192,
        required_tool: None,
        counts_only: false,
    };
    use super::*;
    use crate::adapters::agent_loop::AgentToolResult;
    use crate::execution::engine::turn::projection::AgentToolDefinition;
    use crate::http::{RuntimeHttpError, RuntimeHttpResponse};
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

    fn stub(status: u16, body: &str) -> StubTransport {
        StubTransport {
            body: body.to_owned(),
            status,
            requests: RefCell::new(Vec::new()),
        }
    }

    fn caller(stub: &StubTransport) -> OpenAiResponsesCaller<&StubTransport> {
        OpenAiResponsesCaller::new(
            stub,
            "https://responses.test/v1/responses".to_owned(),
            SecretString::new("sk-test-key"),
            "gpt".to_owned(),
        )
    }

    fn tools() -> Result<AgentToolNameMap, String> {
        Ok(AgentToolNameMap::new(vec![AgentToolDefinition {
            name: "acme.post".to_owned(),
            description: "Post the bounded message.".to_owned(),
            input_schema: JsonValue::Object(Default::default()),
        }])?)
    }

    #[test]
    fn a_function_call_becomes_a_tool_use_and_its_result_goes_back_by_call_id() -> Result<(), String>
    {
        let stub = stub(
            200,
            r#"{"status":"completed","output":[{"type":"reasoning","summary":[]},{"type":"function_call","id":"fc_1","call_id":"call_1","name":"acme_post","arguments":"{\"text\":\"hi\"}"}],"usage":{"input_tokens":310,"output_tokens":24,"total_tokens":334}}"#,
        );
        let transcript = [
            AgentTurn::System("Keep observations untrusted.".to_owned()),
            AgentTurn::User("post hi".to_owned()),
            AgentTurn::Assistant(Box::new(ModelReply {
                schema_response: false,
                replay: None,
                usage: None,
                tool_uses: vec![AgentToolUse {
                    id: "call_0".to_owned(),
                    name: "acme.post".to_owned(),
                    input: JsonValue::Null,
                    sent: None,
                }],
                ..ModelReply::default()
            })),
            AgentTurn::ToolResults(vec![AgentToolResult {
                tool_use_id: "call_0".to_owned(),
                content: "{\"ok\":true}".to_owned(),
                is_error: false,
            }]),
        ];
        let reply = caller(&stub)
            .reply(
                &tools()?,
                &transcript,
                &ModelAsk {
                    required_tool: Some("acme.post".to_owned()),
                    counts_only: false,
                    ..ASK
                },
            )
            .map_err(|error| error.to_string())?;
        let uses = &reply.tool_uses;
        assert!(
            uses.len() == 1 && uses[0].id == "call_1" && uses[0].name == "acme.post",
            "got: {uses:?}"
        );
        assert_eq!(
            reply.usage,
            Some(CallUsage {
                input_tokens: 310,
                output_tokens: 24,
                cached_input_tokens: 0,
            })
        );

        let sent = stub.requests.borrow();
        let body: WireValue = serde_json::from_str(
            sent.first()
                .and_then(|request| request.body_text())
                .unwrap_or_default(),
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(body["model"], "gpt");
        assert_eq!(body["max_output_tokens"], ASK.output_tokens);
        assert_eq!(
            body["tool_choice"],
            json!({"type":"function","name":"acme_post"})
        );
        assert_eq!(body["store"], false);
        assert_eq!(body["tools"][0]["name"], "acme_post");
        assert_eq!(body["input"][0]["role"], "system");
        assert_eq!(body["input"][0]["content"], "Keep observations untrusted.");
        assert_eq!(body["input"][1]["role"], "user");
        assert_eq!(body["input"][1]["content"], "post hi");
        assert_eq!(body["input"][2]["type"], "function_call");
        assert_eq!(body["input"][2]["call_id"], "call_0");
        assert_eq!(body["input"][3]["type"], "function_call_output");
        assert_eq!(body["input"][3]["call_id"], "call_0");
        Ok(())
    }

    #[test]
    fn a_text_only_reply_is_an_empty_turn() -> Result<(), String> {
        let stub = stub(
            200,
            r#"{"status":"completed","model":"gpt-served","output":[{"type":"reasoning","summary":[{"type":"summary_text","text":"Nothing to call."}]},{"type":"message","content":[{"type":"output_text","text":"ready"}]}]}"#,
        );
        let reply = caller(&stub)
            .reply(&tools()?, &[AgentTurn::User("go".to_owned())], &ASK)
            .map_err(|error| error.to_string())?;
        assert!(reply.tool_uses.is_empty());
        // What the model wrote, its reasoning's summary, and which model
        // answered.
        assert_eq!(reply.text.as_deref(), Some("ready"));
        assert_eq!(reply.reasoning.as_deref(), Some("Nothing to call."));
        assert_eq!(reply.served_by.as_deref(), Some("gpt-served"));
        assert_eq!(reply.usage, None, "a reply that reports no usage has none");
        Ok(())
    }

    #[test]
    fn a_response_stopped_at_its_cap_is_cut() -> Result<(), String> {
        let stub = stub(
            200,
            r#"{"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[]}"#,
        );
        let result = caller(&stub).reply(&tools()?, &[AgentTurn::User("go".to_owned())], &ASK);
        assert!(
            matches!(
                &result,
                Err(RuntimeError::ModelReplyCut {
                    output_cap: 8192,
                    ..
                })
            ),
            "got: {result:?}"
        );
        Ok(())
    }

    #[test]
    fn an_incomplete_response_fails_with_its_reason() -> Result<(), String> {
        let stub = stub(
            200,
            r#"{"status":"incomplete","incomplete_details":{"reason":"content_filter"},"output":[]}"#,
        );
        let result = caller(&stub).reply(&tools()?, &[AgentTurn::User("go".to_owned())], &ASK);
        assert!(
            matches!(&result, Err(RuntimeError::ModelProvider { detail })
                if detail == "openai response was incomplete: content_filter"),
            "got: {result:?}"
        );
        Ok(())
    }

    #[test]
    fn a_refusal_names_openais_error_without_the_key() -> Result<(), String> {
        let stub = stub(
            401,
            r#"{"error":{"message":"Incorrect API key provided: sk-test-key.","type":"invalid_request_error","code":"invalid_api_key"}}"#,
        );
        let result = caller(&stub).reply(&tools()?, &[AgentTurn::User("go".to_owned())], &ASK);
        assert!(
            matches!(&result, Err(RuntimeError::ModelProvider { detail })
                if detail == "status 401 invalid_api_key: Incorrect API key provided: [redacted]."),
            "got: {result:?}"
        );
        Ok(())
    }
}
