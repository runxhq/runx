#![cfg(all(feature = "agent", feature = "scripted-model"))]

use std::cell::Cell;
use std::io;
use std::net::TcpListener;
use std::{collections::BTreeMap, fs};

use runx_contracts::{JsonObject, JsonValue};
use runx_runtime::adapters::agent_chat_completions::ChatCompletionsCaller;
use runx_runtime::adapters::agent_loop::{
    AgentLoopConfig, AgentTurn, ModelMeterError, ModelReply, ToolExecutor, ToolOutcome,
    run_agent_loop,
};
use runx_runtime::engine::turn::projection::{AgentToolDefinition, AgentToolNameMap};
use runx_runtime::{
    DrivePolicy, LocalOrchestrator, ReqwestHttpTransport, RuntimeError, SkillRunRequest,
};
use serde_json::{Value, json};
use tempfile::tempdir;

/// Reads the fixture: the calls it made, and the tools it offers.
struct ReadExecutor(Cell<u32>, AgentToolNameMap);

impl ToolExecutor for ReadExecutor {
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
        &self.1
    }

    fn admitted_tool_name(&self, tool: &str) -> Option<String> {
        (tool == "fixture.read").then(|| tool.to_owned())
    }

    fn execute(
        &mut self,
        tool: &str,
        _id: &str,
        input: &JsonValue,
    ) -> Result<ToolOutcome, RuntimeError> {
        assert_eq!(tool, "fixture.read");
        assert_eq!(
            input
                .as_object()
                .and_then(|object| object.get("value"))
                .and_then(JsonValue::as_str),
            Some("proof")
        );
        self.0.set(self.0.get() + 1);
        Ok(ToolOutcome::Result {
            content: serde_json::to_string(&JsonValue::Object(JsonObject::from([(
                "proof".to_owned(),
                JsonValue::String("verified".to_owned()),
            )])))
            .unwrap_or_default(),
            is_error: false,
            guidance: None,
        })
    }
}

fn serve_responses<const N: usize>(
    listener: TcpListener,
    responses: [Value; N],
) -> io::Result<Vec<Value>> {
    let mut requests = Vec::new();
    for response in responses {
        // The client sends its whole request or closes, so the read ends.
        let (mut stream, _) = listener.accept()?;
        requests.push(runx_runtime::scripted_model::read_chat_request(
            &mut stream,
        )?);
        runx_runtime::scripted_model::write_chat_response(&mut stream, &response)?;
    }
    Ok(requests)
}

fn finish_server(
    server: std::thread::JoinHandle<io::Result<Vec<Value>>>,
) -> io::Result<Vec<Value>> {
    server
        .join()
        .map_err(|_| io::Error::other("model server thread failed"))?
}

#[test]
fn a_schema_response_repairs_an_invalid_answer_without_recording_a_tool_call()
-> Result<(), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        let response = |content: &str| json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":content}}]});
        serve_responses(
            listener,
            [
                response(r#"{"answer":"bad"}"#),
                response(r#"{"answer":"ready"}"#),
            ],
        )
    });
    let schema: JsonValue = serde_json::from_value(
        json!({"type":"object","additionalProperties":false,"properties":{"answer":{"enum":["ready"]}},"required":["answer"]}),
    )?;
    let tools = AgentToolNameMap::new(vec![AgentToolDefinition {
        name: "turn_complete".into(),
        description: "Submit the answer".into(),
        input_schema: schema.clone(),
    }])?;
    let model = ChatCompletionsCaller::new(
        ReqwestHttpTransport::for_exact_loopback_agent(&endpoint)?,
        endpoint,
        None,
        "fixture".into(),
    )
    .structured_final(true);
    let config = AgentLoopConfig {
        model: "fixture".into(),
        pricing: None,
        max_rounds: Some(2),
        limits: Default::default(),
        wait: runx_runtime::adapters::agent_loop::Waiter::sleeping(),
        max_empty_turn_resamples: 0,
        prompt: Default::default(),
        final_result_tool: "turn_complete".into(),
        final_result_output: None,
        final_result_schema: Some(schema.clone()),
        window: None,
        counted: None,
    };
    let mut executor = ReadExecutor(Cell::new(0), tools);
    let result = run_agent_loop(
        &config,
        &model,
        &mut executor,
        vec![AgentTurn::User("answer".into())],
    )
    .map_err(|error| error.to_string())?;
    assert_eq!(
        serde_json::to_value(result.answer)?,
        json!({"answer":"ready"})
    );
    assert_eq!(result.telemetry.model_calls, Some(2));
    assert_eq!(executor.0.get(), 0);
    let requests = finish_server(server)?;
    for request in &requests {
        assert!(request.get("tools").is_none());
        let instruction = request["messages"]
            .as_array()
            .and_then(|lines| lines.last())
            .and_then(|line| line["content"].as_str())
            .ok_or("schema instruction")?;
        let (_, shown) = instruction
            .split_once('\n')
            .ok_or("schema in model context")?;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(shown)?,
            request["response_format"]["json_schema"]["schema"]
        );
        assert_eq!(
            request["response_format"]["json_schema"]["schema"],
            serde_json::to_value(&schema)?
        );
    }
    assert!(
        requests[1]["messages"]
            .as_array()
            .ok_or("messages")?
            .iter()
            .any(|m| m["role"] == "user"
                && m["content"]
                    .as_str()
                    .is_some_and(|s| s.contains("$.answer")))
    );
    Ok(())
}

#[test]
fn exact_local_transport_replays_tool_result_before_schema_valid_final_result()
-> Result<(), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let server = std::thread::spawn(move || {
        serve_responses(
            listener,
            [
                json!({"choices":[{"finish_reason":"tool_calls","message":{"content":"Inspecting the fixture.","reasoning_content":"opaque-continuation","tool_calls":[{"id":"call-1","type":"function","function":{"name":"fixture_read","arguments":"{ \"value\": \"proof\" }"},"extra_content":{"google":{"thought_signature":"sig-1"}}}]}}],"usage":{"prompt_tokens":900,"completion_tokens":30,"total_tokens":930}}),
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"final-1","type":"function","function":{"name":"runx_final_result","arguments":"{\"status\":\"done\"}"}}]}}],"usage":{"prompt_tokens":960,"completion_tokens":12,"total_tokens":972}}),
            ],
        )
    });

    let endpoint = format!("http://{address}/v1/chat/completions");
    let transport = ReqwestHttpTransport::for_exact_loopback_agent(&endpoint)?;
    let tools = AgentToolNameMap::new(vec![
        AgentToolDefinition {
            name: "fixture.read".to_owned(),
            description: "Read a harmless fixture.".to_owned(),
            input_schema: serde_json::from_value(
                json!({"type":"object","properties":{"value":{"type":"string"}},"required":["value"]}),
            )?,
        },
        AgentToolDefinition {
            name: "runx_final_result".to_owned(),
            description: "Submit the final result.".to_owned(),
            input_schema: serde_json::from_value(
                json!({"type":"object","properties":{"status":{"type":"string"}},"required":["status"]}),
            )?,
        },
    ])?;
    let model = ChatCompletionsCaller::new(transport, endpoint, None, "fixture-model".to_owned());
    let mut executor = ReadExecutor(Cell::new(0), tools);
    let config = AgentLoopConfig {
        model: "fixture-model".to_owned(),
        pricing: None,
        max_rounds: Some(2),
        limits: runx_runtime::config::DriveLimits::default(),
        wait: runx_runtime::adapters::agent_loop::Waiter::sleeping(),
        max_empty_turn_resamples: 0,
        prompt: Default::default(),
        final_result_tool: "runx_final_result".to_owned(),
        final_result_output: None,
        final_result_schema: Some(serde_json::from_value(
            json!({"type":"object","properties":{"status":{"type":"string","enum":["done"]}},"required":["status"],"additionalProperties":false}),
        )?),
        window: None,
        counted: None,
    };
    let result = run_agent_loop(
        &config,
        &model,
        &mut executor,
        vec![
            AgentTurn::System("The turn's brief.".to_owned()),
            AgentTurn::User("Read the fixture then finish.".to_owned()),
        ],
    )?;
    assert_eq!(executor.0.get(), 1);
    assert_eq!(
        result
            .answer
            .as_ref()
            .and_then(JsonValue::as_object)
            .and_then(|object| object.get("status"))
            .and_then(JsonValue::as_str),
        Some("done")
    );
    // The chat completions dialect reads each call's usage, and the loop
    // sums it.
    assert_eq!(result.telemetry.model_calls, Some(2));
    assert_eq!(result.telemetry.input_tokens, Some(1_860));
    assert_eq!(result.telemetry.output_tokens, Some(42));
    let requests = finish_server(server)?;
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["messages"][0]["role"], "system");
    // The loop sends the brief it's given as the system's text, adding
    // nothing of its own: runx's rule is the brief's.
    assert_eq!(requests[0]["messages"][0]["content"], "The turn's brief.");
    assert_eq!(requests[0]["messages"][1]["role"], "user");
    assert_eq!(
        requests[0]["messages"][1]["content"],
        "Read the fixture then finish."
    );
    assert_eq!(requests[0]["tools"][0]["function"]["name"], "fixture_read");
    assert_eq!(requests[0]["tool_choice"], "auto");
    assert_eq!(
        requests[1]["tool_choice"],
        json!({"type":"function","function":{"name":"runx_final_result"}})
    );
    assert_eq!(requests[1]["messages"][2]["tool_calls"][0]["id"], "call-1");
    assert_eq!(
        requests[1]["messages"][2]["content"],
        "Inspecting the fixture."
    );
    assert_eq!(
        requests[1]["messages"][2]["reasoning_content"],
        "opaque-continuation"
    );
    assert_eq!(
        requests[1]["messages"][2]["tool_calls"][0]["function"]["arguments"],
        "{ \"value\": \"proof\" }"
    );
    // Gemini refuses a replayed call without the signature it returned.
    assert_eq!(
        requests[1]["messages"][2]["tool_calls"][0]["extra_content"],
        json!({"google":{"thought_signature":"sig-1"}})
    );
    assert_eq!(requests[1]["messages"][3]["tool_call_id"], "call-1");
    assert!(
        requests[1]["messages"][3]["content"]
            .as_str()
            .is_some_and(|content| content.contains("verified"))
    );
    Ok(())
}

#[test]
fn openai_batch_with_late_unknown_tool_executes_nothing() -> Result<(), Box<dyn std::error::Error>>
{
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = std::thread::spawn(move || -> io::Result<()> {
        let (mut stream, _) = listener.accept()?;
        let _request = runx_runtime::scripted_model::read_chat_request(&mut stream)?;
        let body = json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[
            {"id":"first","type":"function","function":{"name":"fixture_read","arguments":"{\"value\":\"proof\"}"}},
            {"id":"second","type":"function","function":{"name":"unoffered_tool","arguments":"{}"}}
        ]}}]});
        runx_runtime::scripted_model::write_chat_response(&mut stream, &body)
    });
    let tools = AgentToolNameMap::new(vec![AgentToolDefinition {
        name: "fixture.read".to_owned(),
        description: "Read a harmless fixture.".to_owned(),
        input_schema: serde_json::from_value(json!({"type":"object"}))?,
    }])?;
    let model = ChatCompletionsCaller::new(
        ReqwestHttpTransport::for_exact_loopback_agent(&endpoint)?,
        endpoint,
        None,
        "fixture-model".to_owned(),
    );
    let mut executor = ReadExecutor(Cell::new(0), tools);
    let Err(error) = run_agent_loop(
        &AgentLoopConfig {
            model: "fixture-model".to_owned(),
            pricing: None,
            max_rounds: Some(2),
            limits: runx_runtime::config::DriveLimits::default(),
            wait: runx_runtime::adapters::agent_loop::Waiter::sleeping(),
            max_empty_turn_resamples: 0,
            prompt: Default::default(),
            final_result_tool: "runx_final_result".to_owned(),
            final_result_output: None,
            final_result_schema: None,
            window: None,
            counted: None,
        },
        &model,
        &mut executor,
        vec![AgentTurn::User("go".to_owned())],
    ) else {
        return Err("unknown tool should reject the entire batch".into());
    };
    assert_eq!(executor.0.get(), 0);
    assert_eq!(error.telemetry().tool_calls, Some(1));
    server.join().map_err(|_| "server thread failed")??;
    Ok(())
}

/// A call that may change something, sent again by its model just as it was
/// made and completed, is that call: it runs once, and its model is given its
/// result again. Sent again after another call that may change something, it
/// runs again.
#[test]
fn a_call_sent_again_as_it_completed_runs_once() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = temp.path().join("skill");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: fixture-agent\ndescription: fixture-agent fixture.\n---\n# Fixture\n\n## Agent task: proof\n\nRun the script once, then finish with status done.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  proof:\n    steps:\n      - id: verify\n        agent: proof\n        calls:\n          tools: [data.digest]\n        outputs:\n          status: {type: string}\n",
    )?;
    let script = |ran: &str| {
        json!({"source": format!("export default async function (ctx) {{ return {{ ran: \"{ran}\" }}; }}")})
            .to_string()
    };
    let call = move |id: &str, ran: &str| json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id": id,"type":"function","function":{"name":"script","arguments": script(ran)}}]}}]});
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        serve_responses(
            listener,
            [
                call("call-first", "first"),
                call("call-again", "first"),
                call("call-other", "other"),
                call("call-after", "first"),
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-final","type":"function","function":{"name":"turn_complete","arguments":"{\"status\":\"done\"}"}}]}}]}),
            ],
        )
    });
    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    let result = LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::new(),
            env,
            cwd: temp.path().to_path_buf(),
            drive: DrivePolicy::inline(Some(6))?,
        },
        None,
        None,
        None,
    )?;
    let output = serde_json::to_value(&result.output)?;
    assert_eq!(output["result"]["status"], "done", "{output}");
    let receipts = temp.path().join("receipts");
    let receipt_id = output["receipt_id"].as_str().ok_or("missing receipt_id")?;
    let workflow = crate::support::read_test_signed_receipt(&receipts, receipt_id)?;
    let step = crate::support::read_test_first_step_receipt(&receipts, &workflow)?;
    assert_eq!(
        step.lineage.children.len(),
        3,
        "the first script ran once, the other once, and the first again after it"
    );
    let requests = finish_server(server)?;
    let result_of = |id: &str| -> Result<Value, Box<dyn std::error::Error>> {
        let content = requests[4]["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|message| message["tool_call_id"] == id)
            .and_then(|message| message["content"].as_str())
            .ok_or_else(|| format!("no result for {id}"))?;
        runx_runtime::scripted_model::tool_result(content).ok_or_else(|| "a result".into())
    };
    let (first, again, after) = (
        result_of("call-first")?,
        result_of("call-again")?,
        result_of("call-after")?,
    );
    assert_eq!(first["index"], again["index"], "the same call: {again}");
    assert_eq!(first["outcome"], again["outcome"]);
    assert_ne!(first["index"], after["index"], "a new call: {after}");
    Ok(())
}

#[test]
fn a_driven_turn_executes_a_governed_tool_round_trip() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = temp.path().join("skill");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: fixture-agent\ndescription: fixture-agent fixture.\n---\n# Fixture\n\n## Agent task: proof\n\nCall data.digest with value proof and encoding utf8_text, then finish with status done.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  proof:\n    steps:\n      - id: verify\n        agent: proof\n        calls:\n          tools: [data.digest]\n        outputs:\n          status: {type: string}\n",
    )?;

    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        serve_responses(
            listener,
            [
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-digest","type":"function","function":{"name":"data_digest","arguments":"{\"value\":\"proof\",\"encoding\":\"utf8_text\"}"}}]}}]}),
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-final","type":"function","function":{"name":"turn_complete","arguments":"{\"status\":\"done\"}"}}]}}]}),
            ],
        )
    });

    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    let result = LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::new(),
            env,
            cwd: temp.path().to_path_buf(),
            drive: DrivePolicy::inline(Some(3))?,
        },
        None,
        None,
        None,
    )?;
    let output = serde_json::to_value(&result.output)?;
    assert_eq!(output["status"], "sealed", "{output}");
    assert_eq!(output["result"]["status"], "done", "{output}");
    let receipt_id = output["receipt_id"].as_str().ok_or("missing receipt_id")?;
    let receipts = temp.path().join("receipts");
    let workflow = crate::support::read_test_signed_receipt(&receipts, receipt_id)?;
    let step = crate::support::read_test_first_step_receipt(&receipts, &workflow)?;
    assert_eq!(
        step.lineage.children.len(),
        1,
        "the driven turn's call is recorded and sealed under its turn"
    );
    let requests = finish_server(server)?;
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["tools"][0]["function"]["name"], "data_digest");
    assert!(
        requests[1]["messages"]
            .as_array()
            .is_some_and(
                |messages| messages.iter().any(|message| message["role"] == "tool"
                    && message["tool_call_id"] == "call-digest"
                    && message["content"].as_str().is_some_and(|content| content
                        .contains("\"sha256:c1cda2636282\"")
                        && !content.contains(
                            "c1cda26362828b69266512052b97cb3729e3b052e4ade47c0a1e3383defe73c7"
                        )))
            ),
        "the step replays the native digest's result, its digest by its start as a model reads one"
    );
    // What the call returned reaches the model without what runx keeps for
    // itself: no input digest or bound closure.
    let replayed = requests[1]["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|message| message["role"] == "tool")
        .and_then(|message| message["content"].as_str())
        .ok_or("the call's result is replayed")?;
    for kept in ["input_digest", "package_digest", "closure_digest"] {
        assert!(!replayed.contains(kept), "{kept} in {replayed}");
    }
    Ok(())
}

/// A turn its model's window can't hold, even at the fewest tokens its bytes
/// could be, asks its model's server nothing, not even to count it: its run
/// waits on a model setup request that says what the turn needs and what
/// would let it be worked. Once the window holds it, the same run goes on
/// and answers.
#[test]
fn a_turn_its_window_cant_hold_waits_on_its_model_setup_and_goes_on_once_it_can()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = temp.path().join("skill");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: fixture-agent\ndescription: fixture-agent fixture.\n---\n# Fixture\n\n## Agent task: proof\n\nFinish with status done.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  proof:\n    steps:\n      - id: verify\n        agent: proof\n        calls:\n          tools: [data.digest]\n        outputs:\n          status: {type: string}\n",
    )?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
        ("RUNX_AGENT_CONTEXT_TOKENS".to_owned(), "1024".to_owned()),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    let drive = DrivePolicy::inline(Some(3))?;
    let run = |env: &BTreeMap<String, String>, run_id: Option<String>| {
        LocalOrchestrator::default()
            .run_skill_with_binding(
                &SkillRunRequest {
                    current_context: Vec::new(),
                    historical_context: Vec::new(),
                    run_authority: None,
                    act: None,
                    skill_path: skill_dir.clone(),
                    receipt_dir: Some(temp.path().join("receipts")),
                    run_id,
                    answers: None,
                    inputs: JsonObject::new(),
                    env: env.clone(),
                    cwd: temp.path().to_path_buf(),
                    drive: drive.clone(),
                },
                None,
                None,
                None,
            )
            .map_err(|error| Box::new(error) as Box<dyn std::error::Error>)
    };
    let waiting = serde_json::to_value(&run(&env, None)?.output)?;
    assert_eq!(waiting["status"], "needs_setup", "{waiting}");
    let said = waiting.to_string();
    assert!(
        said.contains("\"kind\":\"model\"")
            && said.contains("needs at least")
            && said.contains("runx config set agent.context_tokens"),
        "{waiting}"
    );
    let run_id = waiting["run_id"].as_str().ok_or("a run id")?.to_owned();
    listener.set_nonblocking(true)?;
    assert!(
        listener
            .accept()
            .is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock),
        "nothing was asked of the model's server"
    );

    listener.set_nonblocking(false)?;
    let server = std::thread::spawn(move || {
        serve_responses(
            listener,
            [
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-final","type":"function","function":{"name":"turn_complete","arguments":"{\"status\":\"done\"}"}}]}}]}),
            ],
        )
    });
    env.insert("RUNX_AGENT_CONTEXT_TOKENS".to_owned(), "1048576".to_owned());
    let answered = serde_json::to_value(&run(&env, Some(run_id.clone()))?.output)?;
    assert_eq!(answered["status"], "sealed", "{answered}");
    assert_eq!(answered["run_id"], run_id.as_str(), "the same run goes on");
    assert_eq!(answered["result"]["status"], "done", "{answered}");
    assert_eq!(finish_server(server)?.len(), 1);
    Ok(())
}

/// A one-turn skill whose turn requires `requirement` of its agent harness,
/// driven by runx with the model at `endpoint`.
fn run_requiring(
    root: &std::path::Path,
    requirement: &str,
    endpoint: String,
) -> Result<Value, Box<dyn std::error::Error>> {
    let skill_dir = root.join(requirement);
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: judge\ndescription: judge fixture.\n---\n# Judge\n\n## Agent task: judge\n\nFinish with status done.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        format!(
            "minimum_runx: 0.12.0\nmethods:\n  judge:\n    steps:\n      - id: judge\n        agent: judge\n        requires: [{requirement}]\n        outputs:\n          status: {{type: string}}\n"
        ),
    )?;
    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            root.join("home").to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    let result = LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(root.join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::new(),
            env,
            cwd: root.to_path_buf(),
            drive: DrivePolicy::inline(Some(3))?,
        },
        None,
        None,
        None,
    )?;
    Ok(serde_json::to_value(&result.output)?)
}

/// A driven turn starts from its act alone, so it meets a
/// fresh context and says so, and it has no tools of its own and no second
/// reviewer, so a turn requiring either ends failed, naming the requirement,
/// before any model is called.
#[test]
fn a_driven_turn_meets_a_fresh_context_and_refuses_what_it_cannot()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    // Nothing listens here, so a model call would fail at once, not hang.
    let closed = {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        format!("http://{}/v1/chat/completions", listener.local_addr()?)
    };
    for requirement in ["native_tools", "separate_reviewer"] {
        let output = run_requiring(temp.path(), requirement, closed.clone())?;
        assert_eq!(output["outcome"], "failed", "{output}");
        assert!(
            output
                .to_string()
                .contains(&format!("unsupported_requirement {requirement}")),
            "{output}"
        );
    }

    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        serve_responses(
            listener,
            [
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-final","type":"function","function":{"name":"turn_complete","arguments":"{\"status\":\"done\"}"}}]}}]}),
            ],
        )
    });
    let output = run_requiring(temp.path(), "fresh_context", endpoint)?;
    assert_eq!(output["status"], "sealed", "{output}");
    assert_eq!(output["outcome"], "completed", "{output}");
    assert_eq!(output["result"]["status"], "done", "{output}");
    let requests = finish_server(server)?;
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0]["tool_choice"],
        json!({"type":"function","function":{"name":"turn_complete"}})
    );
    Ok(())
}

/// A plain skill has no method to call: skill_call of one gives the turn its
/// manual, to follow with the turn's own tools within its own authority.
#[test]
fn a_driven_turns_skill_call_of_a_plain_skill_gives_it_the_manual()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let notes = temp.path().join("skills").join("notes");
    fs::create_dir_all(&notes)?;
    fs::write(
        notes.join("SKILL.md"),
        "---\nname: notes\ndescription: Keeps notes tidy.\n---\n# Notes\n\nMerge duplicate notes, keeping the newest.\n",
    )?;
    let skill_dir = temp.path().join("session");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: session\ndescription: Works with what it loads.\n---\n# Session\n\n## Agent task: work\n\nUse the notes skill, then finish.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  work:\n    steps:\n      - id: work\n        agent: work\n        calls:\n          load: [{project: true}]\n        inputs: $input\n        outputs:\n          status: {type: string}\n",
    )?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        serve_responses(
            listener,
            [
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-skill","type":"function","function":{"name":"skill_call","arguments":"{\"skill\":\"skills/notes\"}"}}]}}]}),
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-final","type":"function","function":{"name":"turn_complete","arguments":"{\"status\":\"done\"}"}}]}}]}),
            ],
        )
    });
    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    let result = LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::new(),
            env,
            cwd: temp.path().to_path_buf(),
            drive: DrivePolicy::inline(Some(4))?,
        },
        None,
        None,
        None,
    )?;
    let output = serde_json::to_value(&result.output)?;
    // Checked before the server is joined: a run that never asked its model
    // would leave the server waiting.
    assert_eq!(output["outcome"], "completed", "{output}");
    let requests = finish_server(server)?;
    let answered = requests[1]["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|message| message["tool_call_id"] == "call-skill")
        .and_then(|message| message["content"].as_str())
        .ok_or("the skill_call is answered")?;
    assert!(
        answered.contains("is a manual with no methods, so there is nothing to call")
            && answered.contains("Merge duplicate notes, keeping the newest."),
        "{answered}"
    );
    Ok(())
}

#[test]
fn a_driven_turn_calls_a_found_skills_method_through_skill_call()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let child_dir = temp.path().join("skills").join("child");
    fs::create_dir_all(&child_dir)?;
    fs::write(
        child_dir.join("SKILL.md"),
        "---\nname: child\ndescription: Digests values.\n---\n# Child\n\nDigest the exact value the person gave.\n",
    )?;
    fs::write(
        child_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\ndefault_method: digest\nmethods:\n  digest:\n    description: Digest one value.\n    inputs:\n      value: {type: string}\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs:\n          value: $input.value\n          encoding: utf8_text\n  other:\n    description: Another method, never bound here.\n    inputs:\n      value: {type: string}\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs:\n          value: $input.value\n          encoding: utf8_text\n",
    )?;
    let skill_dir = temp.path().join("session");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: session\ndescription: Works with what it loads.\n---\n# Session\n\n## Agent task: work\n\nLoad the child, digest proof, then finish.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  work:\n    steps:\n      - id: work\n        agent: work\n        calls:\n          load: [{project: true}]\n        inputs: $input\n        outputs:\n          status: {type: string}\n",
    )?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        serve_responses(
            listener,
            [
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-skill","type":"function","function":{"name":"skill_call","arguments":"{\"skill\":\"skills/child\",\"method\":\"digest\",\"inputs\":{\"value\":\"proof\"}}"}}]}}]}),
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-final","type":"function","function":{"name":"turn_complete","arguments":"{\"status\":\"done\"}"}}]}}]}),
            ],
        )
    });
    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    let result = LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::new(),
            env,
            cwd: temp.path().to_path_buf(),
            drive: DrivePolicy::inline(Some(4))?,
        },
        None,
        None,
        None,
    )?;
    let output = serde_json::to_value(&result.output)?;
    assert_eq!(output["status"], "sealed", "{output}");
    let requests = finish_server(server)?;
    assert_eq!(requests.len(), 2);
    let tools = |request: &Value| -> Vec<String> {
        request["tools"]
            .as_array()
            .map(|tools| {
                tools
                    .iter()
                    .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    // The turn's tools are fixed when it opens: a found skill is called
    // through skill_call, never bound as a tool of its own.
    assert!(tools(&requests[0]).contains(&"skill_call".to_owned()));
    assert!(
        !tools(&requests[0])
            .iter()
            .any(|name| name == "load" || name.starts_with("skill__"))
    );
    assert_eq!(
        tools(&requests[0]),
        tools(&requests[1]),
        "the list is the same on every round"
    );
    let locators = |request: &Value| {
        request["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|tool| tool["function"]["name"] == "turn_read")
            .map(|tool| tool["function"]["parameters"]["properties"]["locator"]["enum"].clone())
    };
    // A locator is one a result gave, so the fixed list lists none.
    assert_eq!(locators(&requests[0]), Some(Value::Null));
    assert_eq!(locators(&requests[1]), Some(Value::Null));
    let messages = requests[1]["messages"]
        .as_array()
        .ok_or("the second request carries the transcript")?;
    let called = messages
        .iter()
        .find(|message| message["tool_call_id"] == "call-skill")
        .and_then(|message| message["content"].as_str())
        .ok_or("the skill_call's result is replayed")?;
    let called: Value = serde_json::from_str(called)?;
    assert_eq!(called["outcome"]["status"], "completed", "{called}");
    assert!(
        called["outcome"]["output"]["digest_result"]["digest"]
            .as_str()
            .is_some_and(|digest| digest.starts_with("sha256:")),
        "the method's result comes back in its call: {called}"
    );
    // The found skill's manual is skill_inspect's to give: a call never
    // carries it, as data or as guidance.
    assert!(
        messages.iter().all(|message| !message["content"]
            .as_str()
            .is_some_and(|text| text.contains("Digest the exact value the person gave."))),
        "{messages:?}"
    );
    Ok(())
}

/// A run's record reads back what its turn did: the package a load bound, by
/// its digest, and the model the turn's answer stated. A reader learns both
/// from the record, never from what the turn claims.
#[test]
fn a_run_reads_back_the_package_a_load_bound_and_the_model_its_turn_stated()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let child_dir = temp.path().join("skills").join("child");
    fs::create_dir_all(&child_dir)?;
    fs::write(
        child_dir.join("SKILL.md"),
        "---\nname: child\ndescription: Digests values.\n---\n# Child\n\nDigest the exact value the person gave.\n",
    )?;
    fs::write(
        child_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  digest:\n    description: Digest one value.\n    inputs:\n      value: {type: string}\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs:\n          value: $input.value\n          encoding: utf8_text\n",
    )?;
    let child_digest = runx_runtime::load_validated_skill_package(&child_dir)?
        .package
        .package_digest
        .clone();
    let skill_dir = temp.path().join("session");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: session\ndescription: Works with what it loads.\n---\n# Session\n\n## Agent task: work\n\nLoad the child, then finish.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  work:\n    result_from: [record]\n    steps:\n      - id: work\n        agent: work\n        calls:\n          load: [{project: true}]\n        inputs: $input\n        outputs:\n          status: {type: string}\n      - id: record\n        tool: run.read\n",
    )?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        serve_responses(
            listener,
            [
                json!({"model":"fixture-model-0301","choices":[{"finish_reason":"tool_calls","message":{"content":"I'll call the child first.","reasoning_content":"The task says to load the child.","tool_calls":[{"id":"call-skill","type":"function","function":{"name":"skill_call","arguments":"{\"skill\":\"skills/child\",\"method\":\"digest\",\"inputs\":{\"value\":\"proof\"}}"}}]}}],"usage":{"prompt_tokens":1400,"completion_tokens":20}}),
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-final","type":"function","function":{"name":"turn_complete","arguments":"{\"status\":\"done\"}"}}]}}],"usage":{"prompt_tokens":1700,"completion_tokens":9}}),
            ],
        )
    });
    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    let result = LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::new(),
            env: env.clone(),
            cwd: temp.path().to_path_buf(),
            drive: DrivePolicy::inline(Some(3))?,
        },
        None,
        None,
        None,
    )?;
    let received = finish_server(server)?;
    let output = serde_json::to_value(&result.output)?;
    assert_eq!(output["status"], "sealed", "{output}");
    let run_id = output["run_id"].as_str().ok_or("the run has an id")?;
    let read = serde_json::to_value(crate::support::at_once::read_run(
        &env,
        temp.path(),
        run_id,
        None,
    )?)?;
    let events = read["events"].as_array().ok_or("the read has events")?;
    // Each model call's record keeps the exact request it sent, on this
    // machine alone; the skill's own read of the run leaves it out.
    let calls: Vec<_> = events
        .iter()
        .map(|record| &record["event"])
        .filter(|event| event["kind"] == "model_call")
        .collect();
    assert_eq!(calls.len(), received.len());
    let skill_read = output["result"]["run_read"]["events"]
        .as_array()
        .ok_or("the skill read its run")?;
    let skill_calls: Vec<_> = skill_read
        .iter()
        .map(|record| &record["event"])
        .filter(|event| event["kind"] == "model_call")
        .collect();
    assert_eq!(skill_calls.len(), calls.len());
    assert!(
        skill_calls.iter().all(
            |event| event["call"].get("request").is_none() && event["call"]["sent"].is_object()
        )
    );
    for (record, sent) in calls.into_iter().zip(received) {
        assert_eq!(record["step_id"], "work");
        let artifact = &record["call"]["request"];
        assert_eq!(artifact["labels"]["sharing"], "local_only");
        let path = artifact["path"].as_str().ok_or("request stored locally")?;
        let bytes = fs::read(path)?;
        assert_eq!(
            artifact["digest"],
            runx_contracts::Digest::of(&bytes).as_str()
        );
        assert_eq!(serde_json::from_slice::<Value>(&bytes)?, sent);
    }
    let load = events
        .iter()
        .map(|record| &record["event"])
        .find(|event| event["kind"] == "call" && event["target"]["kind"] == "load")
        .ok_or_else(|| format!("the load is recorded: {read}"))?;
    assert_eq!(load["loaded"]["skill"], "skills/child", "{load}");
    assert_eq!(
        load["loaded"]["package_digest"],
        child_digest.as_str(),
        "{load}"
    );
    let step = events
        .iter()
        .map(|record| &record["event"])
        .find(|event| event["kind"] == "step" && event["step_id"] == "work")
        .ok_or_else(|| format!("the turn's step is recorded: {read}"))?;
    assert_eq!(step["model"], "fixture-model", "{step}");
    // What the turn used, as its step's record holds it: its model calls
    // and tokens, its rounds, and each call its model made.
    assert_eq!(
        step["usage"],
        json!({
            "model_calls": 2,
            "input_tokens": 3100,
            "output_tokens": 29,
            "rounds": 2,
            "calls": [{"tool": "skill_call", "status": "success"}],
        }),
        "{step}"
    );
    assert_eq!(
        step["host"],
        json!({"kind": "drive", "provider": "scripted"}),
        "{step}"
    );
    // Each call to the model is the record's, in order with the calls its
    // replies made: what the model wrote and reasoned, which model answered,
    // what it called and used.
    let place = |kind: &str| {
        events
            .iter()
            .enumerate()
            .filter(|(_, record)| record["event"]["kind"] == kind)
            .map(|(at, record)| (at, &record["event"]))
            .collect::<Vec<_>>()
    };
    let calls = place("model_call");
    let [(first_at, first), (second_at, second)] = calls.as_slice() else {
        return Err(format!("two model calls are recorded: {read}").into());
    };
    let load_at = events
        .iter()
        .position(|record| record["event"]["kind"] == "call")
        .ok_or("the load has a place")?;
    assert!(first_at < &load_at && &load_at < second_at, "{read}");
    let first = &first["call"];
    assert_eq!(first["round"], 1, "{first}");
    assert_eq!(first["model"], "fixture-model", "{first}");
    assert_eq!(first["served_by"], "fixture-model-0301", "{first}");
    assert_eq!(first["outcome"], json!({"as": "replied"}), "{first}");
    assert_eq!(first["text"], "I'll call the child first.", "{first}");
    assert_eq!(
        first["reasoning"], "The task says to load the child.",
        "{first}"
    );
    assert_eq!(first["tools"], json!(["skill_call"]), "{first}");
    assert_eq!(
        first["usage"],
        json!({"input_tokens": 1400, "output_tokens": 20}),
        "{first}"
    );
    assert!(
        first["started_at"].is_string() && first["ended_at"].is_string(),
        "{first}"
    );
    let second = &second["call"];
    assert_eq!(second["round"], 2, "{second}");
    assert_eq!(second["tools"], json!(["turn_complete"]), "{second}");
    assert!(second.get("text").is_none(), "{second}");
    // What each call sent is kept by part. The first holds no round before
    // it; the second holds the round that called the child. Neither holds a
    // manual: a call never brings one, skill_inspect does.
    let part = |call: &serde_json::Value, part: &str| call["sent"][part].as_u64();
    for held in ["policy", "instructions", "context", "tools"] {
        assert!(part(first, held) > Some(0), "{held}: {first}");
    }
    assert_eq!(
        (part(first, "manuals"), part(first, "transcript")),
        (Some(0), Some(0)),
        "{first}"
    );
    assert_eq!(part(second, "manuals"), Some(0), "{second}");
    assert!(part(second, "transcript") > Some(0), "{second}");
    // Where it ran is recorded as it started, and read from the record.
    let started = events
        .iter()
        .map(|record| &record["event"])
        .find(|event| event["kind"] == "started")
        .ok_or_else(|| format!("the run's start is recorded: {read}"))?;
    assert_eq!(started["ran_on"], "local", "{started}");
    // The run reads its own record through `run.read`, as the CLI's history
    // does, and finds the same load.
    let own = &output["result"]["run_read"];
    let own_load = own["events"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|record| &record["event"])
        .find(|event| event["kind"] == "call" && event["target"]["kind"] == "load")
        .ok_or_else(|| format!("the run reads its load back: {output}"))?;
    assert_eq!(own_load["loaded"], load["loaded"], "{own_load}");
    assert_eq!(own["run"]["run_id"], run_id, "{own}");

    // A person reads the same run as its steps: the turn's two rounds, the
    // load and the call its first reply's skill_call made in the first, the
    // load timed from the reply that asked for it, the called method's own
    // step, and the tool step after.
    let view = crate::support::at_once::run_view(&env, temp.path(), run_id)?;
    let steps: Vec<_> = view
        .steps
        .iter()
        .map(|step| {
            (
                step.step.as_str(),
                step.rounds.len(),
                step.ended.as_ref().map(|end| end.succeeded),
            )
        })
        .collect();
    assert_eq!(
        steps,
        [
            ("work", 2, Some(true)),
            ("digest", 0, Some(true)),
            ("record", 0, Some(true))
        ]
    );
    let rounds = &view.steps[0].rounds;
    assert_eq!(
        rounds.iter().map(|round| round.round).collect::<Vec<_>>(),
        [1, 2]
    );
    let [load_call, method_call] = rounds[0].calls.as_slice() else {
        return Err(format!(
            "the first round holds the load and the call: {:?}",
            rounds[0].calls
        )
        .into());
    };
    assert!(matches!(
        &method_call.target,
        runx_contracts::CallTarget::Skill { method: Some(method), .. } if method.as_str() == "digest"
    ));
    assert!(matches!(load_call.target, runx_contracts::CallTarget::Load));
    assert!(!load_call.claimed);
    assert_eq!(
        load_call.started.as_str(),
        rounds[0].model_calls[0].ended_at.as_str(),
        "a load that records no start of its own began when the reply asking for it ended"
    );
    assert!(load_call.ended.is_some());
    assert_eq!(load_call.subject.as_deref(), Some("skills/child"));
    assert!(rounds[1].calls.is_empty());
    // The run says in a line what its model last wrote.
    let last_words = rounds
        .iter()
        .flat_map(|round| &round.model_calls)
        .rev()
        .find_map(|call| {
            call.text
                .as_deref()
                .and_then(runx_runtime::run_record::first_line)
        });
    assert!(last_words.is_some(), "a reply writes words: {rounds:?}");
    assert_eq!(view.line, last_words);
    let usage = view.usage.ok_or("the run's model use is summed")?;
    assert_eq!(
        (
            usage.calls,
            usage.tokens.input_tokens,
            usage.tokens.output_tokens
        ),
        (2, 3100, 29)
    );
    // What went to the model in both rounds is worth a look only when it was
    // a large share of what the turn sent; a load is no read.
    for finding in &view.findings {
        match finding {
            runx_contracts::views::Finding::Repeated {
                rounds,
                of,
                share_bp,
                ..
            } => {
                assert_eq!((*rounds, *of), (2, 2), "{finding:?}");
                assert!(*share_bp >= 2_500, "{finding:?}");
            }
            runx_contracts::views::Finding::OneRead { .. } => {
                return Err(format!("a load is no read: {finding:?}").into());
            }
        }
    }
    Ok(())
}
/// A plain skill, a manual with no run.yaml, runs as runx's agent's turn that
/// may change the workspace: its manual whole as the turn's guidance, what
/// its manual says it's for as what's asked, what its caller gave it as data,
/// and the agent's whole tools (turn-brief.md).
#[test]
fn a_plain_skill_runs_as_the_agents_turn_with_its_manual_as_guidance()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = temp.path().join("tidy");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: tidy\ndescription: Tidy a workspace's notes.\n---\n# Tidy\n\nMerge duplicate notes, keeping the newest.\n",
    )?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        serve_responses(
            listener,
            [
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-final","type":"function","function":{"name":"turn_complete","arguments":"{\"summary\":\"Merged two notes.\"}"}}]}}]}),
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-final","type":"function","function":{"name":"turn_complete","arguments":"{\"summary\":\"Read the manual.\"}"}}]}}]}),
            ],
        )
    });
    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    // Effects as runx's own host runs them, so its agent's memory recall is
    // admitted.
    let host = LocalOrchestrator::with_effects_and_environment(
        runx_runtime::RuntimeEffectRegistry::local()?,
        env.clone(),
    );
    let request = SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: Some(serde_json::from_value(
            json!({"effects": "ask", "reach": "workspace"}),
        )?),
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(temp.path().join("receipts")),
        run_id: Some("run_plain_repeat".into()),
        answers: None,
        inputs: JsonObject::from([
            (
                "note".to_owned(),
                runx_contracts::JsonValue::String("notes/today.md".to_owned()),
            ),
            (
                "paths".to_owned(),
                runx_contracts::JsonValue::Array(Vec::new()),
            ),
        ]),
        env,
        cwd: temp.path().to_path_buf(),
        drive: DrivePolicy::inline(Some(3))?,
    };
    let result = host.run_skill_with_binding(&request, None, None, None)?;
    let output = serde_json::to_value(&result.output)?;
    // Checked before the server is joined: a run that never asked its model
    // would leave the server waiting.
    assert_eq!(output["outcome"], "completed", "{output}");
    let mut orientation = request.clone();
    orientation.run_id = Some("run_orientation".into());
    orientation.skill_path = runx_runtime::registry::materialize_bundled_skill(
        "runx/runx",
        &runx_runtime::RunxPaths::resolve(&request.env, &request.cwd),
        None,
    )?
    .ok_or("no bundled manual")?
    .destination
    .parent()
    .ok_or("no manual directory")?
    .to_path_buf();
    let oriented = host.run_skill_with_binding(&orientation, None, None, None)?;
    assert!(!oriented.receipt_ids.is_empty());
    let requests = finish_server(server)?;
    // The synthetic model is gone. Both entry points must read the
    // existing result without starting a new turn or changing guidance.
    assert!(!result.receipt_ids.is_empty());
    use runx_runtime::registry::resolve::{
        AbsentPins, Holder, SkillResolverOptions, resolve_skill_submission,
    };
    let mut local = request.env.clone();
    local.insert("RUNX_CWD".into(), request.cwd.display().to_string());
    let workspace = runx_runtime::WorkspaceEnv::from_admitted(local)?;
    let manual = resolve_skill_submission(
        std::path::Path::new("runx/runx"),
        None,
        orientation.run_id.as_deref(),
        &workspace,
        SkillResolverOptions {
            env: workspace.env(),
            registry: None,
            expected_digest: None,
            absent_pins: AbsentPins::Fail,
            holder: Holder::Project,
        },
    )?;
    assert!(manual.recorded.is_none());
    orientation
        .skill_path
        .clone_from(&manual.resolved.runnable_path);
    let mut repeat = host.prepare_submission(orientation, None, Default::default(), &manual)?;
    repeat.bind_context()?;
    assert_eq!(
        host.run_prepared_skill(&repeat)?.receipt_ids,
        oriented.receipt_ids
    );
    let submission = resolve_skill_submission(
        &request.skill_path,
        None,
        request.run_id.as_deref(),
        &workspace,
        SkillResolverOptions {
            env: workspace.env(),
            registry: None,
            expected_digest: None,
            absent_pins: AbsentPins::Fail,
            holder: Holder::Project,
        },
    )?;
    assert!(submission.recorded.is_none());
    assert_eq!(
        submission.resolved.runnable_path.canonicalize()?,
        request.skill_path.canonicalize()?
    );
    let prior = host.run_skill_with_binding(&request, None, None, None)?;
    assert_eq!(prior.receipt_ids, result.receipt_ids);
    let mut again = host.prepare_skill(request.clone(), None, Default::default())?;
    again.bind_context()?;
    assert_eq!(
        host.run_prepared_skill(&again)?.receipt_ids,
        result.receipt_ids
    );
    let mut changed = request.clone();
    changed.inputs.shift_remove("paths");
    assert!(
        host.run_skill_with_binding(&changed, None, None, None)
            .is_err()
    );
    changed.inputs.clear();
    assert!(
        host.run_skill_with_binding(&changed, None, None, None)
            .is_err()
    );
    fs::write(
        request.skill_path.join("SKILL.md"),
        "---\nname: tidy\ndescription: A different manual.\n---\n# Different\n",
    )?;
    assert!(
        host.prepare_skill(request, None, Default::default())
            .is_err()
    );
    let system = requests[0]["messages"][0]["content"]
        .as_str()
        .unwrap_or_default();
    let opening = requests[0]["messages"][1]["content"]
        .as_str()
        .unwrap_or_default();
    assert!(system.contains("<task name=\"write\">"), "{system}");
    assert!(
        system.contains("<guidance>\nWhat it is: Context skill tidy: Tidy a workspace's notes.\n")
            && system.contains("\n\n---\nname: tidy\n")
            && system
                .contains("\n# Tidy\n\nMerge duplicate notes, keeping the newest.\n</guidance>"),
        "{system}"
    );
    assert!(
        opening.starts_with("<asked>\nUse skill tidy: Tidy a workspace's notes.\n</asked>"),
        "{opening}"
    );
    assert!(
        opening.contains("What it is: What the caller gave skill tidy\n")
            && opening.contains("notes/today.md"),
        "{opening}"
    );
    let tools = requests[0]["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .collect::<Vec<_>>();
    for tool in ["fs_edit", "command_execute", "turn_complete"] {
        assert!(
            tools.iter().any(|name| name.contains(tool)),
            "{tool} in {tools:?}"
        );
    }
    Ok(())
}

#[test]
fn a_driven_turn_reads_the_memory_its_run_is_given_by_locator()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = temp.path().join("skill");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: fixture-agent\ndescription: fixture-agent fixture.\n---\n# Fixture\n\n## Agent task: proof\n\nRead what you remember, then finish.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  proof:\n    steps:\n      - id: proof\n        agent: proof\n        context: {inherit: true}\n        inputs: $input\n        outputs:\n          status: {type: string}\n",
    )?;
    // The workspace's own MEMORY.md is never sent; the memory the host
    // supplies is.
    fs::write(
        temp.path().join("MEMORY.md"),
        "Ambient memory runx never reads.\n",
    )?;
    // Kept on this machine: the driven turn's model is served from a
    // loopback endpoint, so it may read it.
    let memory: runx_contracts::ContextEntry = serde_json::from_value(json!({
        "schema": "runx.context_entry.v1",
        "type": "host.memory",
        "summary": "Kam's launch date",
        "data": {"quote": "We launch on the third of November."},
        "labels": {
            "purpose": "confirmed_memory",
            "trust": "person_confirmed",
            "sharing": "local_only",
        },
        "sources": ["conversation:2026-10-20"],
        "origin": {
            "artifact_id": "memory:1",
            "run_id": "rx_host",
            "step_id": null,
            "producer": {"skill": "host", "method": "memory"},
            "created_at": "2026-10-20T00:00:00Z",
            "digest": "sha256:memory",
            "size_bytes": 48,
        },
    }))?;
    let mut shared = memory.clone();
    shared.labels.sharing = runx_contracts::ContextSharing::ConfiguredModel;
    shared.origin.artifact_id = "memory:2".to_owned().into();
    shared.data.insert(
        "quote".to_owned(),
        runx_contracts::JsonValue::String("The pilot is internal.".to_owned()),
    );
    let mut large = memory.clone();
    large.origin.artifact_id = "memory:3".to_owned().into();
    large.origin.size_bytes = 4096;
    large.data.insert(
        "quote".to_owned(),
        runx_contracts::JsonValue::String(format!("{} The complete plan.", "x".repeat(4096))),
    );
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        serve_responses(
            listener,
            [
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-read","type":"function","function":{"name":"turn_read","arguments":"{\"locator\":\"historical:0\"}"}}]}}]}),
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-final","type":"function","function":{"name":"turn_complete","arguments":"{\"status\":\"done\"}"}}]}}]}),
            ],
        )
    });
    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    let result = LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: vec![memory, shared],
            historical_context: vec![large],
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::new(),
            env,
            cwd: temp.path().to_path_buf(),
            drive: DrivePolicy::inline(Some(3))?,
        },
        None,
        None,
        None,
    )?;
    let output = serde_json::to_value(&result.output)?;
    assert_eq!(output["status"], "sealed", "{output}");
    let requests = finish_server(server)?;
    let read_tool = requests[0]["tools"]
        .as_array()
        .and_then(|tools| {
            tools
                .iter()
                .find(|tool| tool["function"]["name"] == "turn_read")
        })
        .ok_or("the earlier local-only memory can be read")?;
    // A locator is named where the model is given what it reads, never listed.
    assert!(
        read_tool["function"]["parameters"]["properties"]["locator"]
            .get("enum")
            .is_none()
    );
    assert!(serde_json::to_string(&requests[0]["messages"])?.contains("historical:0"));
    let sent = serde_json::to_string(&requests)?;
    assert!(!sent.contains("Ambient memory runx never reads."), "{sent}");
    let prompt = requests[0]["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|message| message["role"] == "user")
        .and_then(|message| message["content"].as_str())
        .unwrap_or_default();
    assert!(
        prompt.contains("Kam's launch date") && !prompt.contains("current:0"),
        "the memory the turn is given is whole, with no locator: {prompt}"
    );
    assert!(
        prompt.contains("third of November") && !prompt.contains("local_only"),
        "small private memory is inline, its sharing checked before the request: {prompt}"
    );
    assert!(prompt.contains("The pilot is internal."), "{prompt}");
    assert!(!prompt.contains("The complete plan."), "{prompt}");
    let read = requests[1]["messages"]
        .as_array()
        .and_then(|messages| {
            messages
                .iter()
                .find(|message| message["tool_call_id"] == "call-read")
        })
        .ok_or("the read's result is replayed")?;
    assert!(
        read["content"]
            .as_str()
            .is_some_and(|content| content.contains("The complete plan.")),
        "{read}"
    );
    Ok(())
}

/// A turn whose manual says what it uses is given those sections and its
/// own, and nothing else of the manual: no other section is listed, and it
/// is offered nothing to read, only its answer. A model given a list to
/// read reads it (`plans/evidence/brief-real-model-runs-2026-11-26.md`).
#[test]
fn a_turn_is_given_its_task_and_what_it_uses_with_nothing_to_read()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = temp.path().join("skill");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: fixture-writer\ndescription: fixture-writer fixture.\n---\n# Fixture\n\nWhat the skill is, for its callers.\n\n## Writing standard\n\nLead with the reader's problem.\n\n## Stop conditions\n\nStop when the evidence runs out.\n\nNever guess a fact.\n\n## Agent task: write\n\nUses: [Writing standard](#writing-standard).\n\nWrite the note.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  write:\n    steps:\n      - id: write\n        agent: write\n        inputs: $input\n        outputs:\n          note: {type: string}\n",
    )?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        serve_responses(
            listener,
            [
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-final","type":"function","function":{"name":"turn_complete","arguments":"{\"note\":\"hello\"}"}}]}}]}),
            ],
        )
    });
    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    let result = LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::new(),
            env,
            cwd: temp.path().to_path_buf(),
            drive: DrivePolicy::inline(Some(3))?,
        },
        None,
        None,
        None,
    )?;
    let output = serde_json::to_value(&result.output)?;
    assert_eq!(output["status"], "sealed", "{output}");
    let requests = finish_server(server)?;
    let text = |role: &str| {
        requests[0]["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|message| message["role"] == role)
            .and_then(|message| message["content"].as_str())
            .unwrap_or_default()
            .to_owned()
    };
    let (system, opening) = (text("system"), text("user"));
    assert!(
        system.contains("Lead with the reader's problem.") && system.contains("Write the note."),
        "{system}"
    );
    // Neither section the task doesn't use is given whole, nor its Uses: line.
    for left in [
        "# Fixture\n",
        "## Stop conditions",
        "Never guess a fact.",
        "Uses:",
    ] {
        assert!(!system.contains(left), "{left} in {system}");
    }
    // No other section is listed, and the turn's one tool is its answer.
    for listed in ["The rest of this skill's manual", "current:", "turn_read"] {
        assert!(!system.contains(listed), "{listed} in {system}");
    }
    assert!(!opening.contains("runx.skill.section"), "{opening}");
    let tools = requests[0]["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|tool| tool["function"]["name"].as_str().unwrap_or_default())
        .collect::<Vec<_>>();
    assert_eq!(tools, ["turn_complete"], "{tools:?}");
    assert_eq!(requests.len(), 1);
    Ok(())
}

const CITED: &str = "sha256:044b6db14dc5fe90cb5abbb75638f95b43b033e461b82e49582fa89896b0bde0";

/// A driven turn that cites the source of evidence admitted by its whole
/// digest, its model answering with `digests` in turn, within `rounds`: the
/// run's output and the requests its model was sent.
fn cite(
    digests: [&str; 2],
    rounds: u32,
) -> Result<(serde_json::Value, Vec<serde_json::Value>), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = temp.path().join("skill");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: fixture-citer\ndescription: fixture-citer fixture.\n---\n# Fixture\n\n## Agent task: cite\n\nCite the evidence's source.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  cite:\n    inputs:\n      evidence: {type: object}\n    steps:\n      - id: cite\n        agent: cite\n        inputs: $input\n        outputs:\n          cited:\n            type: object\n            properties:\n              digest: {type: string, pattern: '^sha256:[0-9a-f]{64}$'}\n            required: [digest]\n",
    )?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let mut index = 0;
    let replies = digests.map(|digest| {
        index += 1;
        let arguments = json!({"cited": {"digest": digest}}).to_string();
        json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":format!("call-{index}"),"type":"function","function":{"name":"turn_complete","arguments":arguments}}]}}]})
    });
    let server = std::thread::spawn(move || serve_responses(listener, replies));
    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    let result = LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::from([(
                "evidence".to_owned(),
                runx_contracts::JsonValue::from_serialize(&json!({
                    "claim": "Northwind ships twice a week.",
                    "source_digest": CITED,
                    "note": format!("Admitted as {CITED}."),
                }))?,
            )]),
            env,
            cwd: temp.path().to_path_buf(),
            drive: DrivePolicy::inline(Some(rounds))?,
        },
        None,
        None,
        None,
    )?;
    Ok((
        serde_json::to_value(&result.output)?,
        finish_server(server)?,
    ))
}

/// A model reads a digest by its start, and names one by its start: runx takes
/// it back whole before the answer is checked, so an answer that must hold
/// the whole digest holds it, and the model never copies 64 characters. The
/// answer it's offered takes that start, and one that starts no digest it
/// was shown is refused, saying so.
#[test]
fn a_driven_model_reads_and_names_a_digest_by_its_start() -> Result<(), Box<dyn std::error::Error>>
{
    // A start it wasn't shown names no digest, and is refused.
    let (output, requests) = cite(["sha256:044b6db14dc6", "sha256:044b6db14dc5"], 2)?;
    assert_eq!(output["status"], "sealed", "{output}");
    assert_eq!(output["result"]["cited"]["digest"], CITED, "{output}");
    // The answer it's offered takes a digest by the start it was shown.
    let complete = requests[0]["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|tool| tool["function"]["name"] == "turn_complete")
        .ok_or("turn_complete offered")?;
    assert_eq!(
        complete["function"]["parameters"]["properties"]["cited"]["properties"]["digest"]["pattern"],
        "^sha256:[0-9a-f]{12}(?:[0-9a-f]{52})?$",
        "{complete}"
    );
    let told = requests[1]["messages"].to_string();
    assert!(
        told.contains("sha256:044b6db14dc6 starts no digest this turn was shown"),
        "{told}"
    );
    let opening = requests[0]["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|message| message["role"] == "user")
        .and_then(|message| message["content"].as_str())
        .unwrap_or_default();
    assert!(
        opening.contains("\"source_digest\":\"sha256:044b6db14dc5\""),
        "{opening}"
    );
    // A sentence that holds a digest is left as it was written.
    assert!(
        opening.contains(&format!("Admitted as {CITED}.")),
        "{opening}"
    );
    assert_eq!(opening.matches(CITED).count(), 1, "{opening}");
    Ok(())
}

/// An answer that names a digest it wasn't shown, sent again with nothing
/// more shown, would be refused again: the turn ends there, as it does on an
/// answer that failed its output contract sent again.
#[test]
fn a_driven_model_that_names_an_unshown_digest_again_ends_its_turn()
-> Result<(), Box<dyn std::error::Error>> {
    let (output, requests) = cite(["sha256:044b6db14dc6", "sha256:044b6db14dc6"], 3)?;
    assert_eq!(requests.len(), 2, "{output}");
    assert_eq!(output["status"], "sealed", "{output}");
    assert_ne!(output["outcome"], "completed", "{output}");
    assert!(
        output.to_string().contains("submitted again an answer"),
        "{output}"
    );
    Ok(())
}

/// A field an answer can hold one value of decides nothing, and a provider's
/// tool calling can't always send that value. So a driven model isn't shown
/// it, and runx states it in the answer the model gives without it.
#[test]
fn a_driven_model_is_not_shown_a_field_runx_states() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = temp.path().join("skill");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: fixture-writer\ndescription: fixture-writer fixture.\n---\n# Fixture\n\n## Agent task: write\n\nWrite the note.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  write:\n    steps:\n      - id: write\n        agent: write\n        inputs: $input\n        outputs:\n          draft:\n            type: object\n            properties:\n              note: {type: string}\n              binding: {const: {applied: []}}\n            required: [note, binding]\n",
    )?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        serve_responses(
            listener,
            [
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-final","type":"function","function":{"name":"turn_complete","arguments":"{\"draft\":{\"note\":\"hello\"}}"}}]}}]}),
            ],
        )
    });
    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    let result = LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::new(),
            env,
            cwd: temp.path().to_path_buf(),
            drive: DrivePolicy::inline(Some(1))?,
        },
        None,
        None,
        None,
    )?;
    let output = serde_json::to_value(&result.output)?;
    assert_eq!(output["status"], "sealed", "{output}");
    let requests = finish_server(server)?;
    let complete = requests[0]["tools"]
        .as_array()
        .and_then(|tools| {
            tools
                .iter()
                .find(|tool| tool["function"]["name"] == "turn_complete")
        })
        .ok_or("the turn offers its answer tool")?;
    let shown = &complete["function"]["parameters"]["properties"]["draft"];
    assert!(shown["properties"].get("note").is_some(), "{complete}");
    assert!(shown["properties"].get("binding").is_none(), "{complete}");
    assert_eq!(shown["required"], json!(["note"]), "{complete}");
    assert_eq!(
        output["result"]["draft"],
        json!({"note": "hello", "binding": {"applied": []}}),
        "{output}"
    );
    Ok(())
}

#[test]
fn a_managed_turn_rejects_invalid_read_arguments_and_retains_every_page()
-> Result<(), Box<dyn std::error::Error>> {
    use runx_runtime::scripted_model::{ScriptedModel, drive_env, tool_call};
    let temp = tempdir()?;
    let skill = temp.path().join("reader");
    crate::support::write_test_skill_package(
        &skill,
        "---\nname: reader\ndescription: Read the indexed document.\n---\n# Reader\n\n## Agent task: read\n\nRead every page of the document, then finish.\n",
        "minimum_runx: 0.12.0\nmethods:\n  read:\n    inputs:\n      question: {type: string}\n    steps:\n      - id: read\n        agent: read\n        context: {inherit: true}\n        inputs: $input\n        outputs:\n          status: {type: string}\n",
    )?;
    let invalid = [
        // Text that holds no number: a number its server passed on as text
        // is read as that number, by the tool's schema.
        (
            "turn_read",
            json!({"locator": "historical:0", "offset": "the second page"}),
        ),
        (
            "turn_read",
            json!({"locator": "historical:0", "offset": null}),
        ),
        (
            "turn_read",
            json!({"locator": "historical:0", "offset": -1}),
        ),
        (
            "turn_read",
            json!({"locator": "historical:0", "offset": 1.5}),
        ),
        (
            "turn_read",
            json!({"locator": "historical:0", "offset": 1e20}),
        ),
        (
            "turn_read",
            json!({"locator": "historical:0", "offest": 32000}),
        ),
        (
            "turn_read",
            json!({"locator": "historical:0", "limit": null}),
        ),
    ];
    let mut responses = invalid
        .iter()
        .enumerate()
        .map(|(index, (tool, input))| tool_call(&format!("bad-{index}"), tool, input))
        .chain([0, 32_000, 64_000].map(|offset| {
            tool_call(
                &format!("page-{offset}"),
                "turn_read",
                &json!({"locator": "historical:0", "offset": offset}),
            )
        }))
        .chain([runx_runtime::scripted_model::complete(
            "done",
            &json!({"status": "done"}),
        )])
        .collect::<Vec<_>>()
        .into_iter();
    let model = ScriptedModel::serve(move |_| {
        responses.next().unwrap_or_else(|| {
            runx_runtime::scripted_model::complete("extra", &json!({"status": "unexpected"}))
        })
    })?;
    let mut env = BTreeMap::from([(
        "RUNX_HOME".to_owned(),
        temp.path().join("home").display().to_string(),
    )]);
    env.extend(drive_env(model.endpoint(), "reader"));
    crate::support::insert_test_signing_env(&mut env);
    let data = json!({"document": format!("{}end", "café🧭".repeat(13_000))});
    let document = serde_json::to_string_pretty(&data)?;
    let context = serde_json::from_value(json!({
        "schema": "runx.context_entry.v1",
        "type": "host.document",
        "summary": "The document to read",
        "data": data,
        "labels": {"purpose": "observation", "trust": "untrusted_evidence", "sharing": "configured_model"},
        "sources": ["fixture:document"],
        "origin": {
            "artifact_id": "document:1",
            "run_id": "rx_host",
            "step_id": null,
            "producer": {"skill": "host", "method": "read"},
            "created_at": "2026-10-20T00:00:00Z",
            "digest": "sha256:document",
            "size_bytes": document.len(),
        },
    }))?;
    let result = LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: vec![context],
            run_authority: None,
            act: None,
            skill_path: skill,
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::from([(
                "question".to_owned(),
                JsonValue::String("Read the document.".to_owned()),
            )]),
            env,
            cwd: temp.path().to_path_buf(),
            drive: DrivePolicy::inline(Some(12))?,
        },
        None,
        None,
        None,
    )?;
    let requests = model.finish()?;
    let output = serde_json::to_value(result.output)?;
    assert_eq!(output["outcome"], "completed", "{output}");
    assert_eq!(requests.len(), invalid.len() + 4);
    let tools = requests[0]["tools"].as_array().ok_or("missing tools")?;
    assert_eq!(tools.len(), 2, "{tools:?}");
    assert_eq!(tools[0]["function"]["name"], "turn_read");
    assert!(
        tools[0]["function"]["parameters"]["properties"]["locator"]
            .get("enum")
            .is_none()
    );
    assert!(requests[0]["messages"].to_string().contains("historical:0"));
    assert_eq!(tools[1]["function"]["name"], "turn_complete");
    assert!(
        requests[0]["messages"]
            .to_string()
            .contains("Read the document.")
    );
    let messages = requests
        .last()
        .and_then(|request| request["messages"].as_array())
        .ok_or("missing transcript")?;
    let result_for = |id: &str| -> Result<&str, Box<dyn std::error::Error>> {
        messages
            .iter()
            .find(|message| message["tool_call_id"] == id)
            .and_then(|message| message["content"].as_str())
            .ok_or_else(|| format!("missing {id}").into())
    };
    for index in 0..invalid.len() {
        let content = result_for(&format!("bad-{index}"))?;
        let start = content.chars().take(120).collect::<String>();
        assert!(
            content.contains("input"),
            "a malformed control returns an input error: {start}"
        );
        assert!(
            runx_runtime::scripted_model::tool_result(content).is_none(),
            "a malformed control must not return a page or status: {start}"
        );
    }
    let mut reconstructed = String::new();
    for offset in [0, 32_000, 64_000] {
        let page =
            runx_runtime::scripted_model::tool_result(result_for(&format!("page-{offset}"))?)
                .ok_or("a page")?;
        assert_eq!(page["offset"], offset);
        assert_eq!(page["total"], document.chars().count());
        let text = page["text"].as_str().ok_or("missing page text")?;
        reconstructed.push_str(text);
        assert_eq!(
            page["next_offset"].as_u64(),
            (offset < 64_000).then_some(offset + 32_000)
        );
    }
    assert_eq!(reconstructed, document);
    Ok(())
}

#[test]
fn a_managed_turn_pages_large_call_results_without_losing_them()
-> Result<(), Box<dyn std::error::Error>> {
    use runx_runtime::scripted_model::{ScriptedModel, drive_env, tool_call};
    for repetitions in [10, 14_000] {
        let temp = tempdir()?;
        let skill = temp.path().join("reader");
        crate::support::write_test_skill_package(
            &skill,
            "---\nname: reader\ndescription: Read a file.\n---\n# Reader\n\n## Agent task: read\n\nRead the file and its whole recorded call, then finish.\n",
            "minimum_runx: 0.12.0\nmethods:\n  read:\n    steps:\n      - id: read\n        agent: read\n        calls:\n          tools: [fs.read]\n        outputs:\n          status: {type: string}\n",
        )?;
        let document = format!("{}end", "café🧭".repeat(repetitions));
        fs::write(temp.path().join("document.txt"), &document)?;
        let mut round = 0;
        let model = ScriptedModel::serve(move |request| {
            round += 1;
            match round {
                1 => tool_call("file", "fs_read", &json!({"path": "document.txt"})),
                2 => tool_call("page-0", "turn_read", &json!({"locator": "call:0"})),
                _ => {
                    let content = request["messages"]
                        .as_array()
                        .and_then(|messages| messages.last())
                        .and_then(|message| message["content"].as_str())
                        .unwrap_or("{}");
                    let page: Value = serde_json::from_str(content).unwrap_or_default();
                    match page["next_offset"].as_u64() {
                        Some(offset) => tool_call(
                            &format!("page-{offset}"),
                            "turn_read",
                            &json!({"locator": "call:0", "offset": offset}),
                        ),
                        None => runx_runtime::scripted_model::complete(
                            "done",
                            &json!({"status": "done"}),
                        ),
                    }
                }
            }
        })?;
        let mut env = BTreeMap::from([(
            "RUNX_HOME".to_owned(),
            temp.path().join("home").display().to_string(),
        )]);
        env.extend(drive_env(model.endpoint(), "reader"));
        crate::support::insert_test_signing_env(&mut env);
        let result = LocalOrchestrator::default().run_skill_with_binding(
            &SkillRunRequest {
                current_context: Vec::new(),
                historical_context: Vec::new(),
                run_authority: None,
                act: None,
                skill_path: skill,
                receipt_dir: Some(temp.path().join("receipts")),
                run_id: None,
                answers: None,
                inputs: JsonObject::new(),
                env,
                cwd: temp.path().to_path_buf(),
                drive: DrivePolicy::inline(Some(8))?,
            },
            None,
            None,
            None,
        )?;
        let requests = model.finish()?;
        let output = serde_json::to_value(result.output)?;
        assert_eq!(output["outcome"], "completed", "{output}");
        let messages = requests
            .last()
            .and_then(|request| request["messages"].as_array())
            .ok_or("missing transcript")?;
        let mut whole = String::new();
        for message in messages {
            let Some(id) = message["tool_call_id"].as_str() else {
                continue;
            };
            let content = message["content"].as_str().ok_or("missing result")?;
            if id == "file" {
                assert!(
                    content.chars().count() <= 32_000,
                    "{id} flooded the model with {} characters",
                    content.chars().count()
                );
                if repetitions > 10 {
                    assert!(
                        content.contains("call:0"),
                        "{id} must name where the complete result can be read"
                    );
                }
            } else if id.starts_with("page-") {
                let page: Value = serde_json::from_str(content)?;
                whole.push_str(page["text"].as_str().ok_or("missing page text")?);
            }
        }
        let recorded: Value = serde_json::from_str(&whole)?;
        assert_eq!(
            recorded["outcome"]["output"]["file_read"]["contents"],
            document
        );
    }
    Ok(())
}

#[test]
fn a_driven_turn_at_a_loopback_endpoint_is_given_a_local_only_artifact()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = temp.path().join("skill");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: fixture-agent\ndescription: fixture-agent fixture.\n---\n# Fixture\n\n## Agent task: proof\n\nRead the artifact, then finish.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  proof:\n    inputs:\n      source: {type: object}\n    steps:\n      - id: proof\n        agent: proof\n        inputs: $input\n        outputs:\n          status: {type: string}\n",
    )?;
    // Kept on this machine: the model is served from a loopback endpoint, so
    // the turn may be given it, as it may a local_only context entry.
    let digest = format!("sha256:{}", "d".repeat(64));
    let artifact: JsonValue = serde_json::from_value(json!({
        "schema": "runx.artifact.v1",
        "ref": format!("runx:project-artifact:{digest}"),
        "digest": digest,
        "size_bytes": 24,
        "media_type": "application/json",
        "summary": "Notes kept on this machine",
        "labels": {"sharing": "local_only"},
    }))?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        serve_responses(
            listener,
            [
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-final","type":"function","function":{"name":"turn_complete","arguments":"{\"status\":\"done\"}"}}]}}]}),
            ],
        )
    });
    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    let result = LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::from([("source".to_owned(), artifact)]),
            env,
            cwd: temp.path().to_path_buf(),
            drive: DrivePolicy::inline(Some(3))?,
        },
        None,
        None,
        None,
    )?;
    let output = serde_json::to_value(&result.output)?;
    assert_eq!(output["status"], "sealed", "{output}");
    let sent = serde_json::to_string(&finish_server(server)?)?;
    assert!(sent.contains("Notes kept on this machine"), "{sent}");
    Ok(())
}

#[test]
fn a_driven_turn_at_a_loopback_endpoint_reads_a_local_only_artifact()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    fs::write(temp.path().join("kept.txt"), "kept on this machine")?;
    let skill_dir = temp.path().join("skill");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: fixture-agent\ndescription: fixture-agent fixture.\n---\n# Fixture\n\n## Agent task: proof\n\nRead the admitted notes, then finish.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  proof:\n    steps:\n      - id: kept\n        tool: artifact.admit\n        inputs: {path: kept.txt, media_type: text/plain, labels: {sharing: local_only}}\n      - id: proof\n        agent: proof\n        calls:\n          tools: [artifact.read]\n        inputs:\n          kept: $steps.kept.artifact.ref\n        outputs:\n          status: {type: string}\n",
    )?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    // The model reads the artifact's reference from its act, reads the
    // artifact by it, then finishes.
    let server = std::thread::spawn(move || -> io::Result<Vec<Value>> {
        let tool_call = |id: &str, name: &str, arguments: Value| json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":id,"type":"function","function":{"name":name,"arguments":arguments.to_string()}}]}}]});
        let mut requests = Vec::new();
        for turn in 0..2 {
            let (mut stream, _) = listener.accept()?;
            let request = runx_runtime::scripted_model::read_chat_request(&mut stream)?;
            let response = match turn {
                0 => {
                    let sent = request.to_string();
                    let start = sent
                        .find("runx:local-artifact:sha256:")
                        .ok_or_else(|| io::Error::other("the act names no artifact"))?;
                    let reference = &sent[start..start + "runx:local-artifact:sha256:".len() + 64];
                    tool_call(
                        "call-read",
                        "artifact_read",
                        json!({"ref": reference, "encoding": "utf8"}),
                    )
                }
                _ => {
                    runx_runtime::scripted_model::complete("call-final", &json!({"status": "done"}))
                }
            };
            requests.push(request);
            runx_runtime::scripted_model::write_chat_response(&mut stream, &response)?;
        }
        Ok(requests)
    });
    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    let result = LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::new(),
            env,
            cwd: temp.path().to_path_buf(),
            drive: DrivePolicy::inline(Some(4))?,
        },
        None,
        None,
        None,
    )?;
    let output = serde_json::to_value(&result.output)?;
    assert_eq!(output["status"], "sealed", "{output}");
    let sent = serde_json::to_string(&finish_server(server)?)?;
    assert!(sent.contains("kept on this machine"), "{sent}");
    Ok(())
}

#[test]
fn a_driven_turn_at_a_loopback_endpoint_is_given_a_local_only_page_a_tool_step_read()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    fs::write(temp.path().join("kept.txt"), "kept on this machine")?;
    let skill_dir = temp.path().join("skill");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: fixture-agent\ndescription: fixture-agent fixture.\n---\n# Fixture\n\n## Agent task: proof\n\nRead the page, then finish.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  proof:\n    steps:\n      - id: kept\n        tool: artifact.admit\n        inputs: {path: kept.txt, media_type: text/plain, labels: {sharing: local_only}}\n      - id: read\n        tool: artifact.read\n        inputs: {ref: $steps.kept.artifact.ref, encoding: utf8}\n      - id: proof\n        agent: proof\n        inputs:\n          page: $steps.read.artifact_page\n        outputs:\n          status: {type: string}\n",
    )?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        serve_responses(
            listener,
            [
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-final","type":"function","function":{"name":"turn_complete","arguments":"{\"status\":\"done\"}"}}]}}]}),
            ],
        )
    });
    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    let result = LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::new(),
            env,
            cwd: temp.path().to_path_buf(),
            drive: DrivePolicy::inline(Some(3))?,
        },
        None,
        None,
        None,
    )?;
    let output = serde_json::to_value(&result.output)?;
    assert_eq!(output["status"], "sealed", "{output}");
    let sent = serde_json::to_string(&finish_server(server)?)?;
    assert!(sent.contains("kept on this machine"), "{sent}");
    Ok(())
}

#[test]
fn what_a_loopback_turn_stores_of_a_local_only_page_is_local_only_and_refused_to_a_remote_turn()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    fs::write(temp.path().join("kept.txt"), "kept on this machine")?;
    let skill_dir = temp.path().join("skill");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: fixture-agent\ndescription: fixture-agent fixture.\n---\n# Fixture\n\n## Agent task: proof\n\nKeep the notes, then finish.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  proof:\n    steps:\n      - id: kept\n        tool: artifact.admit\n        inputs: {path: kept.txt, media_type: text/plain, labels: {sharing: local_only}}\n      - id: read\n        tool: artifact.read\n        inputs: {ref: $steps.kept.artifact.ref, encoding: utf8}\n      - id: proof\n        agent: proof\n        calls:\n          tools: [artifact.store]\n        inputs:\n          page: $steps.read.artifact_page\n        outputs:\n          status: {type: string}\n",
    )?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    // The model reads the page, stores its text, stores it again saying it
    // may go to any configured model, then finishes.
    let tool_call = |id: &str, name: &str, arguments: Value| json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":id,"type":"function","function":{"name":name,"arguments":arguments.to_string()}}]}}]});
    let server = std::thread::spawn(move || {
        serve_responses(
            listener,
            [
                tool_call(
                    "call-store",
                    "artifact_store",
                    json!({"value": {"notes": "kept on this machine"}}),
                ),
                tool_call(
                    "call-widen",
                    "artifact_store",
                    json!({"value": {"notes": "kept on this machine"}, "labels": {"sharing": "configured_model"}}),
                ),
                runx_runtime::scripted_model::complete("call-final", &json!({"status": "done"})),
            ],
        )
    });
    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    let request =
        |skill_path: std::path::PathBuf, inputs: JsonObject, env, drive| SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path,
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs,
            env,
            cwd: temp.path().to_path_buf(),
            drive,
        };
    let result = LocalOrchestrator::default().run_skill_with_binding(
        &request(
            skill_dir,
            JsonObject::new(),
            env.clone(),
            DrivePolicy::inline(Some(5))?,
        ),
        None,
        None,
        None,
    )?;
    let output = serde_json::to_value(&result.output)?;
    assert_eq!(output["status"], "sealed", "{output}");
    let sent = finish_server(server)?;
    // The call's result as the model read it, in the request after it.
    let result = |request: &Value| -> Result<Value, Box<dyn std::error::Error>> {
        let content = request["messages"]
            .as_array()
            .and_then(|messages| messages.last())
            .and_then(|message| message["content"].as_str())
            .ok_or("the request carries no call result")?;
        Ok(serde_json::from_str(content)?)
    };
    let stored = result(&sent[1])?;
    let artifact = stored["outcome"]["output"]["artifact"].clone();
    assert_eq!(artifact["labels"]["sharing"], "local_only", "{stored}");
    let widened = result(&sent[2])?;
    assert_ne!(widened["outcome"]["status"], "completed", "{widened}");
    assert!(
        widened
            .to_string()
            .contains("labels.sharing configured_model would widen local_only"),
        "{widened}"
    );

    // A later run's turn, on a host that can't say its model runs on this
    // machine, bound to the artifact the first stored.
    let later = temp.path().join("later");
    fs::create_dir_all(&later)?;
    fs::write(
        later.join("SKILL.md"),
        "---\nname: later\ndescription: Answers from kept notes.\n---\n# Later\n\n## Agent task: answer\n\nAnswer from the notes.\n",
    )?;
    fs::write(
        later.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  answer:\n    inputs:\n      notes: {type: object}\n    steps:\n      - id: answer\n        agent: answer\n        inputs:\n          notes: $input.notes\n        outputs:\n          answer: {type: string}\n",
    )?;
    let mut remote = BTreeMap::from([(
        "RUNX_HOME".to_owned(),
        temp.path().join("home").to_string_lossy().into_owned(),
    )]);
    crate::support::insert_test_signing_env(&mut remote);
    let refused = LocalOrchestrator::default().run_skill_with_binding(
        &request(
            later,
            JsonObject::from([("notes".to_owned(), serde_json::from_value(artifact)?)]),
            remote,
            DrivePolicy::default(),
        ),
        None,
        None,
        None,
    )?;
    let rendered = serde_json::to_string(&refused.output)?;
    assert!(!rendered.contains("needs_agent"), "{rendered}");
    assert!(
        rendered.contains(
            "what it is given is labelled local_only, and its host can't say its model runs on this machine"
        ),
        "{rendered}"
    );
    Ok(())
}

#[test]
fn a_managed_turn_that_fails_still_names_the_calls_it_made()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = temp.path().join("skill");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: fixture-agent\ndescription: fixture-agent fixture.\n---\n# Fixture\n\n## Agent task: proof\n\nCall data.digest, then finish.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  proof:\n    steps:\n      - id: verify\n        agent: proof\n        calls:\n          tools: [data.digest]\n        outputs:\n          status: {type: string}\n",
    )?;
    // The model digests once, then answers with nothing; the provider is
    // gone before the loop's resamples run out.
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        serve_responses(
            listener,
            [
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-digest","type":"function","function":{"name":"data_digest","arguments":"{\"value\":\"proof\",\"encoding\":\"utf8_text\"}"}}]}}]}),
                json!({"choices":[{"finish_reason":"stop","message":{"content":""}}]}),
            ],
        )
    });
    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    let result = LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::new(),
            env,
            cwd: temp.path().to_path_buf(),
            drive: DrivePolicy::inline(Some(3))?,
        },
        None,
        None,
        None,
    )?;
    finish_server(server)?;
    let output = serde_json::to_value(&result.output)?;
    assert_eq!(output["outcome"], "failed", "{output}");
    let receipt_id = output["receipt_id"].as_str().ok_or("missing receipt_id")?;
    let receipts = temp.path().join("receipts");
    let workflow = crate::support::read_test_signed_receipt(&receipts, receipt_id)?;
    let step = crate::support::read_test_first_step_receipt(&receipts, &workflow)?;
    assert_eq!(
        step.lineage.children.len(),
        1,
        "the failed turn's receipt names the call it made"
    );
    Ok(())
}

/// A stop that comes while a driven turn's call runs a child is the run's:
/// the child admits no further step, and the run comes back stopped, open
/// where it stood for its next driver, never sealed as a turn that failed.
#[test]
fn a_stop_during_a_driven_turns_call_leaves_the_run_where_it_stood()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let child_dir = temp.path().join("two-steps");
    fs::create_dir_all(&child_dir)?;
    fs::write(
        child_dir.join("SKILL.md"),
        "---\nname: two-steps\ndescription: Digests twice.\n---\n# Two steps\n\nDigests twice.\n",
    )?;
    fs::write(
        child_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  twice:\n    steps:\n      - id: first\n        tool: data.digest\n        inputs: {value: one, encoding: utf8_text}\n      - id: second\n        tool: data.digest\n        inputs: {value: two, encoding: utf8_text}\n",
    )?;
    let parent_dir = temp.path().join("caller");
    fs::create_dir_all(&parent_dir)?;
    fs::write(
        parent_dir.join("SKILL.md"),
        "---\nname: caller\ndescription: Calls the child.\n---\n# Caller\n\n## Agent task: call\n\nRun two-steps, then finish.\n",
    )?;
    fs::write(
        parent_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  call:\n    steps:\n      - id: call\n        agent: call\n        calls:\n          skills: [../two-steps#twice]\n        outputs:\n          status: {type: string}\n",
    )?;
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    // The model calls the child, and the stop comes as it answers.
    let server = {
        let stop = std::sync::Arc::clone(&stop);
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept()?;
            let request = runx_runtime::scripted_model::read_chat_request(&mut stream)?;
            let name = request["tools"]
                .as_array()
                .and_then(|tools| {
                    tools.iter().find_map(|tool| {
                        tool["function"]["name"]
                            .as_str()
                            .filter(|name| name.starts_with("skill__"))
                    })
                })
                .unwrap_or_default()
                .to_owned();
            stop.store(true, std::sync::atomic::Ordering::Release);
            runx_runtime::scripted_model::write_chat_response(
                &mut stream,
                &json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"child","type":"function","function":{"name":name,"arguments":"{}"}}]}}]}),
            )?;
            Ok::<_, io::Error>(name)
        })
    };
    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    let drive = DrivePolicy::inline(Some(3))?;
    let stopped = runx_runtime::interrupt::while_working(&stop, || {
        LocalOrchestrator::default()
            .run_skill_with_binding(
                &SkillRunRequest {
                    current_context: Vec::new(),
                    historical_context: Vec::new(),
                    run_authority: None,
                    act: None,
                    skill_path: parent_dir,
                    receipt_dir: Some(temp.path().join("receipts")),
                    run_id: Some("stopped_turn".to_owned()),
                    answers: None,
                    inputs: JsonObject::new(),
                    env: env.clone(),
                    cwd: temp.path().to_path_buf(),
                    drive,
                },
                None,
                None,
                None,
            )
            .map_err(|error| Box::new(error) as Box<dyn std::error::Error>)
    });
    let called = server
        .join()
        .map_err(|_| io::Error::other("model server thread failed"))??;
    assert!(!called.is_empty(), "the turn offered the child");
    let error = match stopped {
        Err(error) => error,
        Ok(result) => {
            return Err(format!("a stopped run returns stopped, not {:?}", result.output).into());
        }
    };
    assert!(error.to_string().contains("stopped"), "{error}");
    let read = crate::support::at_once::read_run(&env, temp.path(), "stopped_turn", None)?;
    assert!(
        !read
            .events
            .iter()
            .any(|record| matches!(record.event, runx_contracts::RunEventFact::Sealed { .. })),
        "the stopped run sealed"
    );
    Ok(())
}

#[test]
fn a_child_whose_driven_turn_fails_stops_its_parent_for_the_same_reason()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let child_dir = temp.path().join("agent-child");
    fs::create_dir_all(&child_dir)?;
    fs::write(
        child_dir.join("SKILL.md"),
        "---\nname: agent-child\ndescription: agent-child fixture.\n---\n# Fixture\n\n## Agent task: proof\n\nCall data.digest, then finish.\n",
    )?;
    fs::write(
        child_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  proof:\n    steps:\n      - id: verify\n        agent: proof\n        calls:\n          tools: [data.digest]\n        outputs:\n          status: {type: string}\n",
    )?;
    let parent_dir = temp.path().join("parent");
    fs::create_dir_all(&parent_dir)?;
    fs::write(
        parent_dir.join("SKILL.md"),
        "---\nname: parent\ndescription: parent fixture.\n---\n# Parent\n\nRun the child.\n",
    )?;
    fs::write(
        parent_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  default:\n    steps:\n      - id: invoke\n        skill: ../agent-child\n",
    )?;
    // The model answers with nothing, so the child's driven turn fails.
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        serve_responses(
            listener,
            [json!({"choices":[{"finish_reason":"stop","message":{"content":""}}]})],
        )
    });
    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    let result = LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: parent_dir,
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::new(),
            env: env.clone(),
            cwd: temp.path().to_path_buf(),
            drive: DrivePolicy::inline(Some(3))?,
        },
        None,
        None,
        None,
    )?;
    finish_server(server)?;
    let output = serde_json::to_value(&result.output)?;
    assert_eq!(output["outcome"], "failed", "{output}");
    // The parent fails for the reason its child did, which its child's
    // receipt names too.
    let receipts = temp.path().join("receipts");
    let workflow = crate::support::read_test_signed_receipt(
        &receipts,
        output["receipt_id"].as_str().ok_or("missing receipt_id")?,
    )?;
    let invoke = crate::support::read_test_first_step_receipt(&receipts, &workflow)?;
    let child = crate::support::read_test_first_step_receipt(&receipts, &invoke)?;
    let reason = child.seal.reason.ok_or("the child names why it failed")?;
    assert_ne!(reason, runx_contracts::SealReason::WorkflowStepFailed);
    assert_eq!(invoke.seal.reason, Some(reason));
    assert_eq!(workflow.seal.reason, Some(reason));
    assert_eq!(output["seal_reason"], reason.label(), "{output}");
    // A turn that failed records what it used, as one that answers does.
    let run_id = output["run_id"].as_str().ok_or("missing run_id")?;
    let read = crate::support::at_once::read_run(&env, temp.path(), run_id, None)?;
    let usage = read
        .events
        .iter()
        .find_map(|record| match &record.event {
            runx_contracts::RunEventFact::Step {
                step_id,
                succeeded: false,
                usage,
                ..
            } if step_id.as_str() == "verify" => usage.clone(),
            _ => None,
        })
        .ok_or("the failed turn's step records what it used")?;
    assert!(usage.model_calls.get() >= 1, "{usage:?}");
    Ok(())
}

#[test]
fn a_turn_completes_from_a_bound_script_result_after_checking_its_schema()
-> Result<(), Box<dyn std::error::Error>> {
    use runx_runtime::scripted_model::{ScriptedModel, drive_env, tool_call};

    let temp = tempdir()?;
    let root = temp.path();
    crate::support::write_test_skill_package(
        &root.join("proof"),
        "---\nname: proof\ndescription: Return admitted data.\n---\n# Proof\n\n## Agent task: proof\n\nReturn the original text.\n",
        "minimum_runx: 0.12.0\nmethods:\n  proof:\n    inputs: {record: {type: object}}\n    steps:\n      - id: proof\n        agent: proof\n        inputs: $input\n        calls: {tools: [data.digest]}\n        outputs: {text: {type: string}}\n",
    )?;
    let mut round = 0;
    let model = ScriptedModel::serve(move |request| {
        round += 1;
        match round {
            1 => tool_call(
                "invalid",
                "script",
                &json!({
                    "from": {"value": "$input.record.text"},
                    "source": "export default async function (ctx, {value}) { return {text: [value]}; }",
                }),
            ),
            2 => tool_call(
                "complete-invalid",
                "turn_forward",
                &json!({"from": "call:0"}),
            ),
            // turn_forward takes a call's result only when it meets the
            // answer's schema: one that completed but doesn't is refused as
            // that, so the model makes the call whose result does.
            3 => {
                assert!(
                    request
                        .to_string()
                        .contains("call:0 completed, but its result isn't this turn's answer"),
                    "{}",
                    request["messages"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|m| m["role"] == "tool")
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join("\n")
                );
                tool_call(
                    "valid",
                    "script",
                    &json!({
                        "from": {"value": "$input.record.text"},
                        "source": "export default async function (ctx, {value}) { return {text: value}; }",
                    }),
                )
            }
            _ => tool_call("complete-valid", "turn_forward", &json!({"from": "call:1"})),
        }
    })?;
    let original = "exact \\d+ and \"quotes\"\nsecond line";
    let mut env: BTreeMap<_, _> = drive_env(model.endpoint(), "fixture-model")
        .into_iter()
        .collect();
    env.insert(
        "RUNX_HOME".to_owned(),
        root.join("home").display().to_string(),
    );
    crate::support::insert_test_signing_env(&mut env);
    let result = LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: root.join("proof"),
            receipt_dir: Some(root.join("receipts")),
            run_id: None,
            answers: None,
            inputs: serde_json::from_value(json!({"record": {"text": original}}))?,
            env,
            cwd: root.to_path_buf(),
            drive: DrivePolicy::inline(Some(4))?,
        },
        None,
        None,
        None,
    )?;
    let output = serde_json::to_value(result.output)?;
    assert_eq!(output["outcome"], "completed", "{output}");
    assert_eq!(output["result"]["text"], original);
    let requests = model.finish()?;
    assert_eq!(requests.len(), 4);
    Ok(())
}

#[test]
fn an_isolated_step_sends_only_its_declared_context_to_the_model()
-> Result<(), Box<dyn std::error::Error>> {
    use runx_runtime::scripted_model::{ScriptedModel, complete, drive_env, run_context};

    let temp = tempdir()?;
    let root = temp.path();
    fs::write(root.join("AGENTS.md"), "Repository instructions for coding")?;
    fs::write(root.join("CONVENTIONS.md"), "Repository formatting rules")?;
    fs::write(root.join("VOICE.md"), "Pronounce verified outcomes clearly")?;
    crate::support::write_test_skill_package(
        &root.join("proof"),
        "---\nname: proof\ndescription: Report an observed outcome.\n---\n# Proof\n\n## Agent task: review\n\nReport the supplied workspace outcome.\n",
        "minimum_runx: 0.12.0\nmethods:\n  review:\n    inputs:\n      outcome: {type: object}\n    steps:\n      - id: review\n        agent: review\n        context: {inherit: false, voice: true}\n        inputs: {outcome: $input.outcome}\n        outputs: {text: {type: string}}\n",
    )?;
    let model = ScriptedModel::serve(|_| complete("done", &json!({"text":"Outcome observed."})))?;
    let mut env: BTreeMap<_, _> = drive_env(model.endpoint(), "fixture-model")
        .into_iter()
        .collect();
    env.insert(
        "RUNX_HOME".to_owned(),
        root.join("home").display().to_string(),
    );
    crate::support::insert_test_signing_env(&mut env);
    let input = json!({"outcome":{"workspaces":1403,"first_campaigns":55}});
    let result = LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: root.join("proof"),
            receipt_dir: Some(root.join("receipts")),
            run_id: None,
            answers: None,
            inputs: serde_json::from_value(input.clone())?,
            env,
            cwd: root.to_path_buf(),
            drive: DrivePolicy::inline(Some(2))?,
        },
        None,
        None,
        None,
    )?;
    assert_eq!(serde_json::to_value(result.output)?["outcome"], "completed");
    let requests = model.finish()?;
    let [request] = requests.as_slice() else {
        return Err("expected exactly one wire request".into());
    };
    assert_eq!(
        run_context(request).ok_or("expected a model context")?["inputs"],
        input
    );
    let wire = request.to_string();
    assert!(wire.contains("Report the supplied workspace outcome."));
    assert!(wire.contains("Pronounce verified outcomes clearly"));
    assert!(!wire.contains("Repository instructions for coding"));
    assert!(!wire.contains("Repository formatting rules"));
    Ok(())
}

/// A model that calls a tool by the name runx calls it by, as its manual
/// writes it, calls the tool it meant, beside one called as it's offered, so
/// the whole batch runs. A name the turn doesn't offer is refused naming
/// what the model sent, never the sentinel that stands for it in the record.
#[test]
fn a_tool_called_by_its_runx_name_runs_and_one_not_offered_is_named_as_sent()
-> Result<(), Box<dyn std::error::Error>> {
    use runx_runtime::scripted_model::{ScriptedModel, complete, drive_env, tool_call};

    let temp = tempdir()?;
    let root = temp.path();
    crate::support::write_test_skill_package(
        &root.join("proof"),
        "---\nname: proof\ndescription: Digest two values.\n---\n# Proof\n\n## Agent task: proof\n\nDigest with `data.digest`.\n",
        "minimum_runx: 0.12.0\nmethods:\n  proof:\n    steps:\n      - id: proof\n        agent: proof\n        calls: {tools: [data.digest], script: false}\n        outputs: {text: {type: string}}\n",
    )?;
    let digest = |id: &str, name: &str, value: &str| {
        json!({"id": id, "type": "function", "function": {"name": name,
            "arguments": json!({"value": value, "encoding": "utf8_text"}).to_string()}})
    };
    let returned = |request: &serde_json::Value| {
        request["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|message| message["role"] == "tool")
            .map(|message| message["content"].as_str().unwrap_or_default().to_owned())
            .collect::<Vec<_>>()
    };
    let mut round = 0;
    let model = ScriptedModel::serve(move |request| {
        round += 1;
        match round {
            // Walk 1's first round: one call as the manual names its tool,
            // one as the turn offers it.
            1 => json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[
                digest("as-written", "data.digest", "one"),
                digest("as-offered", "data_digest", "two"),
            ]}}]}),
            2 => {
                // Both ran, as the one tool they name.
                let returned = returned(request);
                assert_eq!(returned.len(), 2, "{returned:?}");
                for result in &returned {
                    assert!(
                        result.contains(r#""tool":"data.digest""#)
                            && result.contains(r#""status":"completed""#),
                        "{result}"
                    );
                }
                tool_call("unknown", "data.digests", &json!({"value": "three"}))
            }
            3 => {
                let returned = returned(request);
                assert_eq!(
                    returned.last().map(String::as_str),
                    Some("This turn offers no tool named data.digests. Nothing in this batch ran."),
                    "{returned:?}"
                );
                complete("done", &json!({"text": "digested"}))
            }
            _ => complete("again", &json!({"text": "digested"})),
        }
    })?;
    let mut env: BTreeMap<_, _> = drive_env(model.endpoint(), "fixture-model")
        .into_iter()
        .collect();
    env.insert(
        "RUNX_HOME".to_owned(),
        root.join("home").display().to_string(),
    );
    crate::support::insert_test_signing_env(&mut env);
    let result = LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: root.join("proof"),
            receipt_dir: Some(root.join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::new(),
            env,
            cwd: root.to_path_buf(),
            drive: DrivePolicy::inline(Some(4))?,
        },
        None,
        None,
        None,
    )?;
    let output = serde_json::to_value(result.output)?;
    assert_eq!(output["outcome"], "completed", "{output}");
    assert_eq!(model.finish()?.len(), 3);
    Ok(())
}

/// A turn's script call is read whole with what its turn had seen before it
/// in its labels: the script's source is its maker's, written from every
/// result its turn was returned, so a local_only one keeps the read local.
#[test]
fn a_script_calls_read_keeps_the_labels_of_what_its_turn_saw_before_it()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    fs::write(temp.path().join("kept.txt"), "kept on this machine")?;
    let skill_dir = temp.path().join("reader");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: reader\ndescription: Reads a kept note, then scripts.\n---\n# Reader\n\n## Agent task: work\n\nRead the note, script, and finish with a status.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  work:\n    steps:\n      - id: work\n        agent: work\n        calls:\n          tools: [artifact.admit, call.read]\n        outputs:\n          status: {type: string}\n",
    )?;
    let call = |id: &str, name: &str, arguments: serde_json::Value| json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id": id,"type":"function","function":{"name": name,"arguments": arguments.to_string()}}]}}]});
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let responses = [
        call(
            "call-admit",
            "artifact_admit",
            json!({"path": "kept.txt", "media_type": "text/plain", "labels": {"sharing": "local_only"}}),
        ),
        call(
            "call-script",
            "script",
            json!({"source": "export default async function (ctx) {\n  try { await ctx.tool(\"data.digest\", { value: \"x\" }); } catch {}\n  return { made: 1 };\n}\n"}),
        ),
        call("call-read", "call_read", json!({"call": "work/1"})),
        call("call-read-inner", "call_read", json!({"call": "work/1/0"})),
        runx_runtime::scripted_model::complete("call-final", &json!({"status": "done"})),
    ];
    let server = std::thread::spawn(move || serve_responses(listener, responses));
    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    let result = LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::new(),
            env: env.clone(),
            cwd: temp.path().to_path_buf(),
            drive: DrivePolicy::inline(Some(5))?,
        },
        None,
        None,
        None,
    )?;
    finish_server(server)?;
    let output = serde_json::to_value(&result.output)?;
    assert_eq!(output["outcome"], "completed", "{output}");
    let run_id = output["run_id"].as_str().ok_or("missing run_id")?;
    let read = crate::support::at_once::read_run(&env, temp.path(), run_id, None)?;
    // The script call's read, and its refused inner call's, whose input the
    // script wrote from what it was given.
    let sharing = read
        .events
        .iter()
        .filter_map(|record| match &record.event {
            runx_contracts::RunEventFact::Call {
                target: runx_contracts::CallTarget::Tool { tool },
                outcome,
                ..
            } if tool.as_str() == "call.read" => match outcome.as_ref() {
                runx_contracts::RunCallOutcome::Completed { outputs, .. } => {
                    outputs.first().map(|part| part.artifact.labels.sharing)
                }
                _ => None,
            },
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        sharing,
        [
            runx_contracts::ContextSharing::LocalOnly,
            runx_contracts::ContextSharing::LocalOnly
        ]
    );
    Ok(())
}

#[test]
fn runx_drives_the_turn_its_own_call_opens_in_a_child_skill()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let child_dir = temp.path().join("child");
    fs::create_dir_all(&child_dir)?;
    fs::write(
        child_dir.join("SKILL.md"),
        "---\nname: child\ndescription: Reports a status.\n---\n# Child\n\n## Agent task: report\n\nFinish with a status.\n",
    )?;
    fs::write(
        child_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  report:\n    steps:\n      - id: report\n        agent: report\n        inputs: $input\n        outputs:\n          status: {type: string}\n",
    )?;
    let skill_dir = temp.path().join("parent");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: parent\ndescription: Asks its child.\n---\n# Parent\n\n## Agent task: proof\n\nRun the child, then finish.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  proof:\n    steps:\n      - id: proof\n        agent: proof\n        calls:\n          skills: [../child]\n        inputs: $input\n        outputs:\n          status: {type: string}\n",
    )?;
    // The parent's turn calls the child; the child's turn, opened by that
    // call, completes; then the parent's turn completes.
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        serve_responses(
            listener,
            [
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-child","type":"function","function":{"name":"skill__child","arguments":"{}"}}]}}]}),
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"child-final","type":"function","function":{"name":"turn_complete","arguments":"{\"status\":\"child done\"}"}}]}}]}),
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-final","type":"function","function":{"name":"turn_complete","arguments":"{\"status\":\"done\"}"}}]}}]}),
            ],
        )
    });
    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    let result = LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::new(),
            env,
            cwd: temp.path().to_path_buf(),
            drive: DrivePolicy::inline(Some(3))?,
        },
        None,
        None,
        None,
    )?;
    let output = serde_json::to_value(&result.output)?;
    assert_eq!(output["status"], "sealed", "{output}");
    assert_eq!(output["result"]["status"], "done", "{output}");
    let requests = finish_server(server)?;
    let tools = |request: &Value| -> Vec<String> {
        request["tools"]
            .as_array()
            .map(|tools| {
                tools
                    .iter()
                    .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    assert!(tools(&requests[0]).contains(&"skill__child".to_owned()));
    assert!(
        !tools(&requests[1]).contains(&"skill__child".to_owned()),
        "the second request works the child's own turn"
    );
    Ok(())
}

#[test]
fn a_managed_run_paused_inside_a_child_turn_goes_on_once_the_human_answers()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let child_dir = temp.path().join("child");
    fs::create_dir_all(&child_dir)?;
    fs::write(
        child_dir.join("SKILL.md"),
        "---\nname: child\ndescription: Reports a status.\n---\n# Child\n\n## Agent task: report\n\nAsk, then finish with a status.\n",
    )?;
    fs::write(
        child_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  report:\n    steps:\n      - id: report\n        agent: report\n        calls:\n          ask: true\n        inputs: $input\n        outputs:\n          status: {type: string}\n",
    )?;
    let skill_dir = temp.path().join("parent");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: parent\ndescription: Asks its child.\n---\n# Parent\n\n## Agent task: proof\n\nRun the child, then finish.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  proof:\n    steps:\n      - id: proof\n        agent: proof\n        calls:\n          skills: [../child]\n        inputs: $input\n        outputs:\n          status: {type: string}\n",
    )?;
    // First pass: the parent calls the child, whose turn asks the human. The
    // second pass, once the human answers, ends the child's turn, then the
    // parent's.
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        serve_responses(
            listener,
            [
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-child","type":"function","function":{"name":"skill__child","arguments":"{}"}}]}}]}),
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"child-ask","type":"function","function":{"name":"ask_human","arguments":"{\"reason\":\"Go on?\"}"}}]}}]}),
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"child-final","type":"function","function":{"name":"turn_complete","arguments":"{\"status\":\"child done\"}"}}]}}]}),
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-final","type":"function","function":{"name":"turn_complete","arguments":"{\"status\":\"done\"}"}}]}}]}),
            ],
        )
    });
    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    let receipts = temp.path().join("receipts");
    let paused = LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(receipts.clone()),
            run_id: None,
            answers: None,
            inputs: JsonObject::new(),
            env: env.clone(),
            cwd: temp.path().to_path_buf(),
            drive: DrivePolicy::inline(Some(3))?,
        },
        None,
        None,
        None,
    )?;
    let ids = |result: &runx_runtime::RunResult| -> Vec<String> {
        result
            .pending_requests
            .iter()
            .filter_map(|request| {
                request
                    .as_object()
                    .and_then(|request| request.get("id"))
                    .and_then(JsonValue::as_str)
                    .map(str::to_owned)
            })
            .collect()
    };
    let ask = "proof/0#report/0";
    assert_eq!(
        ids(&paused),
        ["proof", "proof/0#report", ask],
        "the paused run lists the child's ask beside both turns"
    );
    let run_id = serde_json::to_value(&paused.output)?["run_id"]
        .as_str()
        .ok_or("missing run_id")?
        .to_owned();
    let answers = crate::support::bind_resume(
        &env,
        temp.path(),
        &run_id,
        json!({"approvals": {ask: true}}),
    )?;
    let sealed = LocalOrchestrator::default().resume(&runx_runtime::ResumeRequest {
        run_id,
        answers: runx_runtime::Answers {
            document: answers,
            by: runx_contracts::Answerers::terminal("person".into()),
        },
        receipt_dir: Some(receipts),
        env,
        cwd: temp.path().to_path_buf(),
        drive: DrivePolicy::inline(Some(3))?,
        package_digest: None,
        closure_digest: None,
    })?;
    let output = serde_json::to_value(&sealed.output)?;
    assert_eq!(output["status"], "sealed", "{output}");
    assert_eq!(output["result"]["status"], "done", "{output}");
    let requests = finish_server(server)?;
    assert_eq!(requests.len(), 4);
    // The parent's turn reads its call as done, with what the person did on
    // its way, so it doesn't ask them again.
    let read = requests[3]["messages"]
        .as_array()
        .and_then(|messages| messages.last())
        .and_then(|message| message["content"].as_str())
        .unwrap_or_default();
    assert!(
        read.contains(r#""person":["The person approved it."]"#),
        "{read}"
    );
    Ok(())
}

/// A child skill the person chose a named model for has its turns worked on
/// that model while its parent's are worked on the default, and keeps it
/// across a resume though the choice changed since: a run's model is fixed
/// as it starts and recorded on it (models.md).
#[test]
fn a_skill_chosen_onto_a_named_model_is_worked_on_it_and_keeps_it_across_a_resume()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let child_dir = temp.path().join("child");
    fs::create_dir_all(&child_dir)?;
    fs::write(
        child_dir.join("SKILL.md"),
        "---\nname: child\ndescription: Reports a status.\n---\n# Child\n\n## Agent task: report\n\nAsk, then finish with a status.\n",
    )?;
    fs::write(
        child_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  report:\n    steps:\n      - id: report\n        agent: report\n        calls:\n          ask: true\n        inputs: $input\n        outputs:\n          status: {type: string}\n",
    )?;
    let skill_dir = temp.path().join("parent");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: parent\ndescription: Asks its child.\n---\n# Parent\n\n## Agent task: proof\n\nRun the child, then finish.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  proof:\n    steps:\n      - id: proof\n        agent: proof\n        calls:\n          skills: [../child]\n        inputs: $input\n        outputs:\n          status: {type: string}\n",
    )?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        serve_responses(
            listener,
            [
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-child","type":"function","function":{"name":"skill__child","arguments":"{}"}}]}}]}),
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"child-ask","type":"function","function":{"name":"ask_human","arguments":"{\"reason\":\"Go on?\"}"}}]}}]}),
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"child-final","type":"function","function":{"name":"turn_complete","arguments":"{\"status\":\"child done\"}"}}]}}]}),
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-final","type":"function","function":{"name":"turn_complete","arguments":"{\"status\":\"done\"}"}}]}}]}),
            ],
        )
    });
    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint.clone()),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    // The person sets up `lite` and chooses it for the child's package.
    let package =
        runx_runtime::package_named(&env, temp.path(), "child").ok_or("the child has a package")?;
    let config_file = runx_runtime::RunxPaths::resolve(&env, temp.path()).config_file();
    let mut config = runx_runtime::RunxConfigFile::default();
    for (key, value) in [
        ("model.lite.provider", "scripted"),
        ("model.lite.dialect", "chat_completions"),
        ("model.lite.model", "lite-model"),
        ("model.lite.auth_mode", "local_none"),
        ("model.lite.endpoint_url", endpoint.as_str()),
    ] {
        config = runx_runtime::update_runx_config_value(
            config,
            runx_runtime::parse_config_key(key)?,
            value,
        )?;
    }
    let chosen = format!("driver.skill.{package}");
    config = runx_runtime::update_runx_config_value(
        config,
        runx_runtime::parse_config_key(&chosen)?,
        "lite",
    )?;
    runx_runtime::write_runx_config_file(&config_file, &config)?;
    let receipts = temp.path().join("receipts");
    let paused = LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(receipts.clone()),
            run_id: None,
            answers: None,
            inputs: JsonObject::new(),
            env: env.clone(),
            cwd: temp.path().to_path_buf(),
            drive: DrivePolicy::inline(Some(3))?,
        },
        None,
        None,
        None,
    )?;
    let run_id = serde_json::to_value(&paused.output)?["run_id"]
        .as_str()
        .ok_or("missing run_id")?
        .to_owned();
    // The person chooses the default for the child since; the child started
    // on lite, and is worked on it to its end.
    let config = runx_runtime::clear_runx_config_value(
        runx_runtime::load_runx_config_file(&config_file)?,
        &runx_runtime::parse_config_key(&chosen)?,
    )?;
    runx_runtime::write_runx_config_file(&config_file, &config)?;
    let ask = "proof/0#report/0";
    let answers = crate::support::bind_resume(
        &env,
        temp.path(),
        &run_id,
        json!({"approvals": {ask: true}}),
    )?;
    let sealed = LocalOrchestrator::default().resume(&runx_runtime::ResumeRequest {
        run_id,
        answers: runx_runtime::Answers {
            document: answers,
            by: runx_contracts::Answerers::terminal("person".into()),
        },
        receipt_dir: Some(receipts),
        env,
        cwd: temp.path().to_path_buf(),
        drive: DrivePolicy::inline(Some(3))?,
        package_digest: None,
        closure_digest: None,
    })?;
    let output = serde_json::to_value(&sealed.output)?;
    assert_eq!(output["status"], "sealed", "{output}");
    assert_eq!(output["result"]["status"], "done", "{output}");
    let models = finish_server(server)?
        .iter()
        .map(|request| request["model"].as_str().unwrap_or_default().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        models,
        ["fixture-model", "lite-model", "lite-model", "fixture-model"],
        "the parent on the default, its child on lite, before and after the resume"
    );
    Ok(())
}

/// A turn runx drove, from a fresh context and stating the
/// model that answered, leaves its run an eligible source, whose reads this
/// run may make and whose turn would be asked what it was: a later call
/// that asks the same is reused from it without asking the model again, as
/// is one that names the model that answered. One that names another model
/// recomputes as other model, and asks it (reuse.md, D2, checks 1 to 3).
#[test]
fn a_turn_runx_drove_leaves_an_eligible_source() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let child = temp.path().join("answer-child");
    fs::create_dir_all(&child)?;
    fs::write(
        child.join("SKILL.md"),
        "---\nname: answer-child\ndescription: Answers once.\n---\n# Answer child\n\n## Agent task: answer\n\nFinish with status done.\n",
    )?;
    fs::write(
        child.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  answer:\n    inputs:\n      value: {type: string}\n    steps:\n      - id: answer\n        agent: answer\n        inputs: {value: $input.value}\n        outputs:\n          status: {type: string}\n",
    )?;
    let parent = temp.path().join("asker");
    fs::create_dir_all(&parent)?;
    fs::write(
        parent.join("SKILL.md"),
        "---\nname: asker\ndescription: Asks its child once.\n---\n# Asker\n\nAsk.\n",
    )?;
    fs::write(
        parent.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  ask:\n    inputs:\n      value: {type: string}\n      model: {type: string, optional: true}\n    steps:\n      - id: ask\n        script: {module: ask.mjs}\n        inputs: {value: $input.value, model: $input.model}\n        calls:\n          skills: [../answer-child]\n        max_calls: 1\n        outputs:\n          done: {type: boolean}\n",
    )?;
    fs::write(
        parent.join("ask.mjs"),
        "export default async function (ctx, { value, model }) {\n  const reuse = model ? { max_age_seconds: 604800, model } : { max_age_seconds: 604800 };\n  await ctx.skill(\"../answer-child\", { value }, { reuse });\n  return { done: true };\n}\n",
    )?;

    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let done = json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-final","type":"function","function":{"name":"turn_complete","arguments":"{\"status\":\"done\"}"}}]}}]});
    // The model is asked twice: by the source, and by the call that names
    // another model. The calls that reuse a result ask it nothing.
    let server = std::thread::spawn(move || serve_responses(listener, [done.clone(), done]));
    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        ),
        (
            "RUNX_CWD".to_owned(),
            temp.path().to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    let mut decisions = Vec::new();
    let mut sources = Vec::new();
    for model in [None, None, Some("fixture-model"), Some("other-model")] {
        let mut inputs =
            JsonObject::from([("value".to_owned(), JsonValue::String("x".to_owned()))]);
        if let Some(model) = model {
            inputs.insert("model".to_owned(), JsonValue::String(model.to_owned()));
        }
        let result = LocalOrchestrator::default().run_skill_with_binding(
            &SkillRunRequest {
                current_context: Vec::new(),
                historical_context: Vec::new(),
                run_authority: None,
                act: None,
                skill_path: parent.clone(),
                receipt_dir: Some(temp.path().join("receipts")),
                run_id: None,
                answers: None,
                inputs,
                env: env.clone(),
                cwd: temp.path().to_path_buf(),
                drive: DrivePolicy::inline(Some(3))?,
            },
            None,
            None,
            None,
        )?;
        let output = serde_json::to_value(&result.output)?;
        assert_eq!(output["status"], "sealed", "{output}");
        let run_id = output["run_id"].as_str().ok_or("missing run_id")?;
        let read = crate::support::at_once::read_run(&env, temp.path(), run_id, None)?;
        let child = format!("{run_id}/ask/0");
        for record in read.events {
            match record.event {
                runx_contracts::RunEventFact::Call {
                    reuse: Some(reuse), ..
                } if record.stream.as_str() == run_id
                    || runx_runtime::run_record::is_calls_stream_of(
                        record.stream.as_str(),
                        run_id,
                    ) =>
                {
                    decisions.push(reuse.decision);
                }
                runx_contracts::RunEventFact::Sealed { receipt_id, .. }
                    if record.stream.as_str() == child =>
                {
                    sources.push(receipt_id);
                }
                _ => {}
            }
        }
    }
    let asked = finish_server(server)?;
    assert_eq!(asked.len(), 2, "a reused call asks the model nothing");
    let recomputed = |reason| runx_contracts::ReuseDecision::Recomputed { reason };
    let reused = runx_contracts::ReuseDecision::Reused {
        from: sources
            .first()
            .ok_or("the source's child didn't seal")?
            .clone(),
    };
    assert_eq!(
        decisions,
        [
            recomputed(runx_contracts::RecomputeReason::NoCandidate),
            reused.clone(),
            reused,
            recomputed(runx_contracts::RecomputeReason::OtherModel),
        ]
    );
    assert_eq!(sources.len(), 2, "only a call that recomputes runs a child");
    Ok(())
}

/// A run runx drives works every turn it opens on its first
/// drive, those of calls a script runs at once included. The model answers
/// none of the three turns until all three have asked it, so the run seals
/// only when they're worked at once, up to the script's concurrency.
#[test]
fn a_driven_run_works_the_turns_its_script_opens_at_once_in_one_drive()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    crate::support::write_test_skill_package(
        &temp.path().join("judge-child"),
        "---\nname: judge-child\ndescription: Judges one item.\n---\n# Judge child\n\n## Agent task: judge\n\nJudge the item, then finish with your verdict.\n",
        "minimum_runx: 0.12.0\nmethods:\n  judge:\n    inputs:\n      item: {type: string}\n    steps:\n      - id: judge\n        agent: judge\n        inputs: {item: $input.item}\n        outputs:\n          verdict: {type: string}\n",
    )?;
    let parent = temp.path().join("batch");
    crate::support::write_test_skill_package(
        &parent,
        "---\nname: batch\ndescription: Judges three items at once.\n---\n# Batch\n\nJudge each.\n",
        "minimum_runx: 0.12.0\nmethods:\n  batch:\n    steps:\n      - id: batch\n        script: {module: batch.mjs}\n        calls:\n          skills: [../judge-child]\n        max_calls: 3\n        concurrency: 3\n        outputs:\n          verdicts: {type: array}\n",
    )?;
    fs::write(
        parent.join("batch.mjs"),
        "export default async function (ctx) {\n  const judged = await Promise.all([\"item-0\", \"item-1\", \"item-2\"].map((item) => ctx.skill(\"../judge-child\", { item })));\n  return { verdicts: judged.map((child) => child.verdict) };\n}\n",
    )?;

    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    // Every turn has asked before any is answered; each is answered with
    // the item its act names.
    let server = std::thread::spawn(move || -> io::Result<Vec<Value>> {
        let mut asked = Vec::new();
        for _ in 0..3 {
            let (mut stream, _) = listener.accept()?;
            let request = runx_runtime::scripted_model::read_chat_request(&mut stream)?;
            asked.push((stream, request));
        }
        let mut requests = Vec::new();
        for (mut stream, request) in asked {
            let sent = request.to_string();
            let item = ["item-0", "item-1", "item-2"]
                .into_iter()
                .find(|item| sent.contains(item))
                .ok_or_else(|| io::Error::other("the act names no item"))?;
            runx_runtime::scripted_model::write_chat_response(
                &mut stream,
                &runx_runtime::scripted_model::complete(
                    "call-final",
                    &json!({"verdict": format!("judged {item}")}),
                ),
            )?;
            requests.push(request);
        }
        Ok(requests)
    });
    let mut env = BTreeMap::from([(
        "RUNX_HOME".to_owned(),
        temp.path().join("home").to_string_lossy().into_owned(),
    )]);
    env.extend(runx_runtime::scripted_model::drive_env(
        &endpoint,
        "fixture-model",
    ));
    crate::support::insert_test_signing_env(&mut env);
    let result = LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: parent,
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::new(),
            env,
            cwd: temp.path().to_path_buf(),
            drive: DrivePolicy::inline(Some(3))?,
        },
        None,
        None,
        None,
    )?;
    let output = serde_json::to_value(&result.output)?;
    assert_eq!(output["status"], "sealed", "{output}");
    assert_eq!(
        output["result"]["verdicts"],
        json!(["judged item-0", "judged item-1", "judged item-2"]),
        "{output}"
    );
    assert_eq!(finish_server(server)?.len(), 3);
    Ok(())
}

#[test]
fn chat_completions_sends_the_selected_thinking_mode() -> Result<(), Box<dyn std::error::Error>> {
    use runx_runtime::adapters::agent_loop::{ModelAsk, ModelCaller as _};
    for thinking in [
        runx_runtime::DriveThinking::Off,
        runx_runtime::DriveThinking::Low,
        runx_runtime::DriveThinking::Default,
    ] {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
        let server = std::thread::spawn(move || -> io::Result<Value> {
            let (mut stream, _) = listener.accept()?;
            let request = runx_runtime::scripted_model::read_chat_request(&mut stream)?;
            let body = json!({"choices":[{"finish_reason":"stop","message":{"content":"done"}}]});
            runx_runtime::scripted_model::write_chat_response(&mut stream, &body)?;
            Ok(request)
        });
        let model = ChatCompletionsCaller::new(
            ReqwestHttpTransport::for_exact_loopback_agent(&endpoint)?,
            endpoint,
            None,
            "fixture-model".to_owned(),
        )
        .thinking(thinking);
        let tools = AgentToolNameMap::new(Vec::new())?;
        let _reply = model.reply(
            &tools,
            &[AgentTurn::User("go".to_owned())],
            &ModelAsk {
                output_tokens: 64,
                required_tool: None,
                counts_only: false,
            },
        );
        let request = server.join().map_err(|_| "server thread failed")??;
        let (chat_template_kwargs, reasoning_effort) = match thinking {
            runx_runtime::DriveThinking::Off => (Some(json!({"enable_thinking": false})), None),
            runx_runtime::DriveThinking::Low => (None, Some(json!("low"))),
            runx_runtime::DriveThinking::Default => (None, None),
        };
        assert_eq!(
            request.get("chat_template_kwargs"),
            chat_template_kwargs.as_ref()
        );
        assert_eq!(request.get("reasoning_effort"), reasoning_effort.as_ref());
    }
    Ok(())
}

/// A count of a turn's opening caps what the model may write by both of the
/// cap's names, as a server that takes only the older one (Ollama's) would
/// otherwise write a whole answer no one reads. A turn's own cap is sent by
/// its current name alone.
#[test]
fn a_count_caps_the_model_by_both_names_and_a_turn_by_one() -> Result<(), Box<dyn std::error::Error>>
{
    use runx_runtime::adapters::agent_loop::{ModelAsk, ModelCaller as _};
    for counts_only in [true, false] {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
        let server = std::thread::spawn(move || -> io::Result<Value> {
            let (mut stream, _) = listener.accept()?;
            let request = runx_runtime::scripted_model::read_chat_request(&mut stream)?;
            let body = json!({"choices":[{"finish_reason":"stop","message":{"content":"done"}}]});
            runx_runtime::scripted_model::write_chat_response(&mut stream, &body)?;
            Ok(request)
        });
        let model = ChatCompletionsCaller::new(
            ReqwestHttpTransport::for_exact_loopback_agent(&endpoint)?,
            endpoint,
            None,
            "fixture-model".to_owned(),
        );
        let _reply = model.reply(
            &AgentToolNameMap::new(Vec::new())?,
            &[AgentTurn::User("go".to_owned())],
            &ModelAsk {
                output_tokens: 1,
                required_tool: None,
                counts_only,
            },
        );
        let request = server.join().map_err(|_| "server thread failed")??;
        assert_eq!(request.get("max_completion_tokens"), Some(&json!(1)));
        assert_eq!(
            request.get("max_tokens"),
            counts_only.then(|| json!(1)).as_ref()
        );
    }
    Ok(())
}

/// A run its money limit meters drives each turn only on a model with a
/// price to meter it at, read at that turn: on one with none, the turn is
/// handed back, and nothing is sent to it. A model served on this machine
/// costs nothing, so it's driven (control.md §3).
#[test]
fn a_metered_turn_is_driven_only_on_a_model_with_a_price() -> Result<(), Box<dyn std::error::Error>>
{
    let temp = tempdir()?;
    let skill_dir = temp.path().join("judge");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: judge\ndescription: judge fixture.\n---\n# Judge\n\n## Agent task: judge\n\nFinish with status done.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  judge:\n    steps:\n      - id: judge\n        agent: judge\n        requires: [fresh_context]\n        outputs:\n          status: {type: string}\n",
    )?;
    let run = |provider: &[(&str, &str)]| -> Result<Value, Box<dyn std::error::Error>> {
        let mut env = BTreeMap::from([
            (
                "RUNX_HOME".to_owned(),
                temp.path().join("home").to_string_lossy().into_owned(),
            ),
            (
                "RUNX_AGENT_DIALECT".to_owned(),
                "chat_completions".to_owned(),
            ),
            ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ]);
        env.extend(
            provider
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned())),
        );
        crate::support::insert_test_signing_env(&mut env);
        let result = LocalOrchestrator::default().run_skill_with_binding(
            &SkillRunRequest {
                current_context: Vec::new(),
                historical_context: Vec::new(),
                run_authority: Some(runx_runtime::RunAuthority {
                    max_spend_micro_usd: Some(1_000_000),
                    ..runx_runtime::RunAuthority::default()
                }),
                act: None,
                skill_path: skill_dir.clone(),
                receipt_dir: Some(temp.path().join("receipts")),
                run_id: None,
                answers: None,
                inputs: JsonObject::new(),
                env,
                cwd: temp.path().to_path_buf(),
                drive: DrivePolicy::Inline { max_rounds: None },
            },
            None,
            None,
            None,
        )?;
        Ok(serde_json::to_value(&result.output)?)
    };

    // A model with no price: a key, at an address off this machine. Were it
    // called, the request would fail; it's never made.
    let unpriced = run(&[
        ("RUNX_AGENT_PROVIDER", "gateway"),
        ("RUNX_AGENT_API_KEY", "gateway-secret"),
        (
            "RUNX_AGENT_ENDPOINT_URL",
            "https://gateway.example.test/v1/chat/completions",
        ),
    ])?;
    assert_ne!(unpriced["status"], "sealed", "{unpriced}");
    assert!(
        unpriced.to_string().contains("\"kind\":\"turn\""),
        "the turn is handed back: {unpriced}"
    );

    // A local one is driven.
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        serve_responses(
            listener,
            [
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-final","type":"function","function":{"name":"turn_complete","arguments":"{\"status\":\"done\"}"}}]}}]}),
            ],
        )
    });
    let local = run(&[
        ("RUNX_AGENT_PROVIDER", "scripted"),
        ("RUNX_AGENT_AUTH_MODE", "local_none"),
        ("RUNX_AGENT_ENDPOINT_URL", endpoint.as_str()),
    ])?;
    assert_eq!(local["outcome"], "completed", "{local}");
    assert_eq!(finish_server(server)?.len(), 1);
    Ok(())
}

/// A priced model's call reserves the most it can cost against its run's money
/// limit before it's sent, and settles at what its provider counted, which
/// is the run's spend; a call its limit can't cover is never sent
/// (control.md §3).
#[test]
fn a_priced_models_calls_reserve_and_settle_against_the_runs_limit()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = temp.path().join("priced");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: priced\ndescription: Answers once.\n---\n# Priced\n\n## Agent task: work\n\nFinish.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  work:\n    steps:\n      - id: work\n        agent: work\n        outputs:\n          status: {type: string}\n",
    )?;
    let home = temp.path().join("home");
    runx_runtime::write_runx_config_file(
        &home.join("config.json"),
        &runx_runtime::RunxConfigFile {
            agent: Some(runx_runtime::ModelConfig {
                prices: Some(runx_runtime::ModelPrices {
                    model: "fixture-model".to_owned(),
                    input: Some(1_000_000),
                    output: Some(2_000_000),
                    cached_input: None,
                }),
                ..runx_runtime::ModelConfig::default()
            }),
            ..runx_runtime::RunxConfigFile::default()
        },
    )?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        serve_responses(
            listener,
            [
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-final","type":"function","function":{"name":"turn_complete","arguments":"{\"status\":\"done\"}"}}]}}],"usage":{"prompt_tokens":1400,"completion_tokens":20}}),
            ],
        )
    });
    let mut env = BTreeMap::from([
        ("RUNX_HOME".to_owned(), home.to_string_lossy().into_owned()),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    let request = |authority: Option<runx_runtime::RunAuthority>| SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: authority,
        act: None,
        skill_path: skill_dir.clone(),
        receipt_dir: Some(temp.path().join("receipts")),
        run_id: None,
        answers: None,
        inputs: JsonObject::new(),
        env: env.clone(),
        cwd: temp.path().to_path_buf(),
        drive: DrivePolicy::inline(Some(2)).unwrap_or_default(),
    };
    let result =
        LocalOrchestrator::default().run_skill_with_binding(&request(None), None, None, None)?;
    finish_server(server)?;
    let output = serde_json::to_value(&result.output)?;
    assert_eq!(output["status"], "sealed", "{output}");
    let run_id = output["run_id"].as_str().ok_or("the run has an id")?;
    // 1,400 input tokens at $1 and 20 output at $2, per million.
    assert_eq!(
        runx_runtime::committed_spend(&env, temp.path(), run_id)?,
        1_440
    );
    let read = serde_json::to_value(crate::support::at_once::read_run(
        &env,
        temp.path(),
        run_id,
        None,
    )?)?;
    let call = read["events"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|record| &record["event"])
        .find(|event| event["kind"] == "model_call")
        .ok_or_else(|| format!("the model call is recorded: {read}"))?;
    assert_eq!(call["call"]["cost_micro_usd"], 1_440, "{call}");

    // A limit the call's most can't fit in refuses it before it's sent: no
    // server answers this run.
    let capped = LocalOrchestrator::default().run_skill_with_binding(
        &request(Some(runx_runtime::RunAuthority {
            max_spend_micro_usd: Some(10),
            ..runx_runtime::RunAuthority::default()
        })),
        None,
        None,
        None,
    )?;
    let capped = serde_json::to_value(&capped.output)?;
    assert!(
        capped
            .to_string()
            .contains("could cost more than the run has left"),
        "{capped}"
    );
    Ok(())
}

/// A driven turn whose model asks the person twice, from its own calls, with
/// no hold of the step's own between: the asker loop of 20 November. Its run
/// waits on the person from each ask until each answer, and each answer names
/// the question it answered, in the glance and in the run's view alike.
#[test]
fn a_turn_that_asks_twice_waits_on_the_person_each_time_and_each_answer_names_its_question()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = temp.path().join("skill");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: asker\ndescription: asker fixture.\n---\n# Asker\n\n## Agent task: ask\n\nAsk which day, then which hour, then finish with both.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  ask:\n    steps:\n      - id: ask\n        agent: ask\n        calls: {ask: true}\n        outputs:\n          day: {type: string}\n",
    )?;
    let ask = |id: &str, question: &str, prompt: &str, options: [&str; 2]| {
        let arguments = json!({"questions": [{"id": question, "prompt": prompt, "options": options.map(|label| json!({"label": label}))}]});
        json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id": id, "type":"function","function":{"name":"ask_human","arguments": arguments.to_string()}}]}}],"usage":{"prompt_tokens":10,"completion_tokens":2}})
    };
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        serve_responses(
            listener,
            [
                json!({"choices":[{"finish_reason":"length","message":{"content":"cut"}}],"usage":{"prompt_tokens":8,"completion_tokens":4}}),
                ask("call-day", "day", "Which day?", ["Monday", "Friday"]),
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"early-read","type":"function","function":{"name":"turn_read","arguments":"{\"locator\":\"call:1\"}"}}]}}],"usage":{"prompt_tokens":7,"completion_tokens":1}}),
                ask("call-hour", "hour", "Which hour?", ["09:00", "17:00"]),
                json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call-final","type":"function","function":{"name":"turn_complete","arguments":"{\"day\":\"Monday 09:00\"}"}}]}}],"usage":{"prompt_tokens":12,"completion_tokens":3}}),
            ],
        )
    });
    let mut env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("RUNX_AGENT_PROVIDER".to_owned(), "scripted".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
        ("RUNX_AGENT_ENDPOINT_URL".to_owned(), endpoint),
    ]);
    crate::support::insert_test_signing_env(&mut env);
    let orchestrator = LocalOrchestrator::default();
    let started = orchestrator.run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::new(),
            env: env.clone(),
            cwd: temp.path().to_path_buf(),
            drive: DrivePolicy::inline(Some(4))?,
        },
        None,
        None,
        None,
    )?;
    let started = serde_json::to_value(&started.output)?;
    let run = started["run_id"].as_str().ok_or("no run id")?.to_owned();
    let cwd = temp.path();
    let glance = || crate::support::at_once::glance(&env, cwd, &run);

    // Answer what the run waits on with `option`, after checking it's the
    // person's question named `question`.
    let answer = |question: &str, option: &str| -> Result<(), Box<dyn std::error::Error>> {
        let read = crate::support::at_once::read_run(&env, cwd, &run, None)?;
        // The turn waits, and its call waits on the person: the question is the person's.
        let asked = read
            .waiting
            .iter()
            .find(|waited| {
                matches!(
                    waited.request,
                    runx_contracts::ResolutionRequest::Input { .. }
                )
            })
            .ok_or_else(|| format!("no question waits on the person: {:?}", read.waiting))?;
        let runx_contracts::ResolutionRequest::Input { questions, .. } = &asked.request else {
            return Err(format!("{:?}", asked.request).into());
        };
        assert_eq!(questions[0].id.as_str(), question);
        // It waits on the person at the call that asked alone, since that
        // call asked.
        let persons = read
            .waiting
            .iter()
            .filter(|waited| runx_runtime::run_record::persons(&waited.request, read.run.driven))
            .map(|waited| waited.address.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            persons,
            [asked.address.as_str()],
            "the run waits on the person at the call that asked"
        );
        assert!(
            glance()?.waiting_since(persons.iter().copied()).is_some(),
            "its glance holds when that call asked"
        );
        let approval = runx_contracts::BoundApproval {
            request_digest: asked.request_digest.clone(),
            approved: None,
            reason: None,
            choice: None,
            revise: None,
            changes: None,
            value: Some(serde_json::from_value(
                json!({question: {"option": option}}),
            )?),
        };
        orchestrator.resume(&runx_runtime::orchestrator::ResumeRequest {
            run_id: run.clone(),
            answers: runx_runtime::orchestrator::Answers {
                document: runx_contracts::ResumeDocument {
                    approvals: BTreeMap::from([(asked.address.to_string(), approval)]),
                    ..Default::default()
                },
                by: runx_contracts::Answerers {
                    person: Some(runx_contracts::Actor::person_at_terminal("kam".into())),
                    agent: runx_contracts::Actor::agent_at_terminal(),
                },
            },
            receipt_dir: Some(temp.path().join("receipts")),
            env: env.clone(),
            cwd: cwd.to_path_buf(),
            drive: DrivePolicy::inline(Some(4))?,
            package_digest: None,
            closure_digest: None,
        })?;
        Ok(())
    };
    answer("day", "Monday")?;
    answer("hour", "09:00")?;
    let sent = finish_server(server)?;
    let early_read = |request: &Value| {
        request["messages"]
            .as_array()
            .and_then(|messages| {
                messages
                    .iter()
                    .find(|message| message["tool_call_id"] == "early-read")
            })
            .cloned()
    };
    let before_hour = early_read(&sent[3]).ok_or("the early read got an answer")?;
    assert_eq!(
        early_read(&sent[4]),
        Some(before_hour),
        "replay must not give an earlier read the result of a later call"
    );
    let history = serde_json::to_value(crate::support::at_once::read_run(&env, cwd, &run, None)?)?;
    let events = history["events"]
        .as_array()
        .ok_or("the run has a history")?;
    let step = events
        .iter()
        .map(|entry| &entry["event"])
        .find(|event| event["kind"] == "step" && event["step_id"] == "ask")
        .ok_or("the turn has a recorded step")?;
    assert_eq!(step["usage"]["model_calls"], sent.len());
    assert_eq!(step["usage"]["input_tokens"], 47);
    assert_eq!(step["usage"]["output_tokens"], 12);

    let ended = glance()?;
    assert!(ended.asked.is_empty(), "{ended:?}");
    assert_eq!(
        ended.waited.len(),
        2,
        "it waited on the person twice: {ended:?}"
    );
    let asked = |answer: &runx_runtime::run_record::GivenAnswer| match &answer.request {
        Some(runx_contracts::ResolutionRequest::Input { questions, .. }) => {
            Some(questions[0].id.to_string())
        }
        _ => None,
    };
    assert_eq!(
        ended.answers.iter().map(asked).collect::<Vec<_>>(),
        [Some("day".to_owned()), Some("hour".to_owned())],
        "each answer names the question it answered"
    );
    let view = crate::support::at_once::run_view(&env, cwd, &run)?;
    assert_eq!(view.waited.len(), 2);
    let calls = view
        .steps
        .iter()
        .flat_map(|step| step.rounds.iter().flat_map(|round| &round.calls))
        .map(|call| call.address.to_string())
        .collect::<Vec<_>>();
    for answer in &view.answers {
        assert!(answer.request.is_some(), "{answer:?}");
        assert!(
            calls.contains(&answer.address.to_string()),
            "{} answers one of the turn's calls: {calls:?}",
            answer.address
        );
    }
    Ok(())
}

/// A run's glance counts the calls its model's turn made and those that
/// changed something, so a turn that only replied is told from one that did
/// what it says: a model that says it wrote a file and called nothing made
/// no call, and one that wrote it made one that changed it (Codex's audit,
/// R12).
#[test]
fn a_glance_counts_the_calls_a_turn_made_and_those_that_changed_something()
-> Result<(), Box<dyn std::error::Error>> {
    use runx_runtime::scripted_model::{ScriptedModel, complete, drive_env, tool_call};

    let temp = tempdir()?;
    let root = temp.path();
    crate::support::write_test_skill_package(
        &root.join("status"),
        "---\nname: status\ndescription: Write the status file.\n---\n# Status\n\n## Agent task: status\n\nWrite status.txt.\n",
        "minimum_runx: 0.12.0\nmethods:\n  status:\n    steps:\n      - id: status\n        agent: status\n        calls: {tools: [fs.write], script: false}\n        outputs: {reply: {type: string}}\n",
    )?;
    let glance = |writes: bool| -> Result<(u32, u32), Box<dyn std::error::Error>> {
        let mut round = 0;
        let model = ScriptedModel::serve(move |_| {
            round += 1;
            if writes && round == 1 {
                tool_call(
                    "write",
                    "fs_write",
                    &json!({"path": "status.txt", "contents": "ok"}),
                )
            } else {
                complete("done", &json!({"reply": "I created status.txt."}))
            }
        })?;
        let mut env: BTreeMap<_, _> = drive_env(model.endpoint(), "fixture-model")
            .into_iter()
            .collect();
        env.insert(
            "RUNX_HOME".to_owned(),
            root.join("home").display().to_string(),
        );
        crate::support::insert_test_signing_env(&mut env);
        let result = LocalOrchestrator::default().run_skill_with_binding(
            &SkillRunRequest {
                current_context: Vec::new(),
                historical_context: Vec::new(),
                run_authority: None,
                act: None,
                skill_path: root.join("status"),
                receipt_dir: Some(root.join("receipts")),
                run_id: None,
                answers: None,
                inputs: JsonObject::new(),
                env: env.clone(),
                cwd: root.to_path_buf(),
                drive: DrivePolicy::inline(Some(4))?,
            },
            None,
            None,
            None,
        )?;
        let output = serde_json::to_value(&result.output)?;
        assert_eq!(output["status"], "sealed", "{output}");
        let run = output["run_id"].as_str().ok_or("no run id")?;
        let glance = crate::support::at_once::glance(&env, root, run)?;
        Ok((glance.calls, glance.changed))
    };
    assert_eq!(glance(false)?, (0, 0));
    assert!(!root.join("status.txt").exists());
    assert_eq!(glance(true)?, (1, 1));
    assert!(root.join("status.txt").exists());
    Ok(())
}
