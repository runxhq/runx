use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;

use crate::support::isolated_runx_command_with_inherited_cwd;

use runx_runtime::LocalReceiptStore;
use serde_json::{Value, json};

#[test]
fn mcp_native_binary_reports_mid_session_framing_fault() -> Result<(), Box<dyn std::error::Error>> {
    let root = crate::support::temp_root("runx-mcp-framing");
    let mut server = spawn_session(&root)?;

    write_frame(server.stdin_mut()?, &initialize_request(1))?;
    let initialize = server.read_response("initialize")?;
    assert_eq!(
        path_text(&initialize, &["result", "protocolVersion"])?,
        "2025-06-18"
    );

    write_frame(server.stdin_mut()?, &initialized_notification())?;
    server.stdin_mut()?.write_all(b"{\n")?;
    server.close_stdin();

    let status = server.wait_exit()?;
    assert!(
        !status.success(),
        "malformed mid-session MCP frame must fail closed"
    );
    let stderr = server.stderr_string()?;
    assert!(
        stderr.contains("MCP rmcp server task failed: EOF while parsing an object"),
        "unexpected stderr: {stderr}"
    );
    Ok(())
}

#[test]
fn mcp_native_binary_uses_one_workspace_env_snapshot_per_session()
-> Result<(), Box<dyn std::error::Error>> {
    let workspace = TestTempDir::new("runx-mcp-workspace-env")?;
    // The repository marks the project root.
    fs::create_dir_all(workspace.path().join(".git"))?;
    fs::write(
        workspace.path().join(".env"),
        "MCP_DOGFOOD_MARKER=initial-snapshot\n",
    )?;
    write_workspace_env_mcp_skill(workspace.path())?;
    let mut server = spawn_session_in(workspace.path(), &workspace.path().join(".state"))?;

    write_frame(server.stdin_mut()?, &initialize_request(1))?;
    let initialize = server.read_response("initialize")?;
    assert_eq!(
        path_text(&initialize, &["result", "protocolVersion"])?,
        "2025-06-18"
    );
    write_frame(server.stdin_mut()?, &initialized_notification())?;

    // A long-lived MCP server must keep the command-entry snapshot. Reloading
    // the file between calls would make one operator session non-deterministic.
    fs::write(
        workspace.path().join(".env"),
        "MCP_DOGFOOD_MARKER=changed-after-start\n",
    )?;
    write_frame(
        server.stdin_mut()?,
        &request(
            2,
            "tools/call",
            json!({
                "name": "skill_call",
                "arguments": {"skill": "mcp-workspace-env"},
            }),
        ),
    )?;
    let response = server.read_response("tools/call workspace env")?;
    let called: Value =
        serde_json::from_str(path_text(&response, &["result", "content", "0", "text"])?)?;
    assert_eq!(
        called["outcome"]["output"]["marker"], "initial-snapshot",
        "{called}"
    );

    server.close_stdin();
    let status = server.wait_exit()?;
    assert!(
        status.success(),
        "runx mcp exited with {status}; stderr: {}",
        server.stderr_string()?
    );
    Ok(())
}

#[test]
fn runx_turn_serves_a_runs_open_turns_and_completes_one() -> Result<(), Box<dyn std::error::Error>>
{
    let workspace = TestTempDir::new("runx-turn-workspace")?;
    let skill_dir = workspace.path().join("turn-demo");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: turn-demo\ndescription: Answers with what it digested.\n---\n# Turn demo\n\n## Agent task: answer\n\nDigest what you need, then answer.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  answer:\n    inputs:\n      question: {type: string}\n    steps:\n      - id: answer\n        agent: answer\n        calls:\n          tools: [data.digest]\n        inputs: $input\n        outputs:\n          answer: {type: string}\n",
    )?;
    let receipts = workspace.path().join("receipts");
    let mut start = isolated_runx_command_with_inherited_cwd("mcp-dogfood-test-key");
    let started = start
        .current_dir(workspace.path())
        .env("RUNX_CWD", workspace.path())
        .arg("skill")
        .arg(&skill_dir)
        .args(["--input", "question=what digests?", "--receipt-dir"])
        .arg(&receipts)
        .arg("--json")
        .output()?;
    let started: Value = serde_json::from_slice(&started.stdout)?;
    assert_eq!(started["status"], "needs_agent", "{started}");
    let run_id = started["run_id"]
        .as_str()
        .ok_or("missing run_id")?
        .to_owned();

    let mut server = spawn_runx_stdio(
        &[
            "mcp".to_owned(),
            "--run".to_owned(),
            run_id,
            "--receipt-dir".to_owned(),
            receipts.display().to_string(),
        ],
        workspace.path(),
        Some(workspace.path()),
    )?;
    write_frame(server.stdin_mut()?, &initialize_request(1))?;
    let initialize = server.read_response("initialize")?;
    assert!(
        path_text(&initialize, &["result", "instructions"])?.contains("open now: answer"),
        "{initialize}"
    );
    write_frame(server.stdin_mut()?, &initialized_notification())?;
    write_frame(server.stdin_mut()?, &request(2, "tools/list", json!({})))?;
    let tools = server.read_response("tools/list")?;
    let names = tools["result"]["tools"]
        .as_array()
        .ok_or("missing tools")?
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            "turn_list",
            "turn_status",
            "turn_read",
            "turn_call",
            "turn_complete",
            "call_cancel"
        ],
        "the tool set is fixed; a turn's own tools come with its status"
    );
    write_frame(
        server.stdin_mut()?,
        &request(
            6,
            "tools/call",
            json!({"name": "turn_status", "arguments": {"turn": "answer"}}),
        ),
    )?;
    let opened = server.read_response("turn_status")?;
    assert!(
        path_text(
            &opened,
            &[
                "result",
                "structuredContent",
                "invocation",
                "envelope",
                "instructions"
            ]
        )?
        .contains("Digest what you need"),
        "{opened}"
    );
    assert_eq!(
        opened["result"]["structuredContent"]["tools"][0]["name"], "data_digest",
        "{opened}"
    );
    // What the turn allows it shows only by the names a call takes: never
    // the native `data.digest` beside them.
    assert_eq!(
        opened["result"]["structuredContent"]["invocation"].get("allowance"),
        None,
        "{opened}"
    );

    write_frame(
        server.stdin_mut()?,
        &request(
            3,
            "tools/call",
            json!({"name": "turn_call", "arguments": {
                "turn": "answer",
                "tool": "data_digest",
                "input": {"value": "hello", "encoding": "utf8_text"},
            }}),
        ),
    )?;
    let digest = server.read_response("turn_call")?;
    assert_eq!(
        path_text(
            &digest,
            &["result", "structuredContent", "outcome", "status"]
        )?,
        "completed",
        "{digest}"
    );
    write_frame(
        server.stdin_mut()?,
        &request(
            5,
            "tools/call",
            json!({"name": "turn_status", "arguments": {"turn": "answer"}}),
        ),
    )?;
    let status = server.read_response("turn_status")?;
    assert_eq!(
        status["result"]["structuredContent"]["calls"]
            .as_array()
            .map(Vec::len),
        Some(1),
        "the turn reads back its recorded call: {status}"
    );
    // A ref of the turn reads what it names, page by page; one the turn does
    // not hold is refused.
    let read = |server: &mut McpProcess,
                id: i64,
                arguments: Value|
     -> Result<Value, Box<dyn std::error::Error>> {
        write_frame(
            server.stdin_mut()?,
            &request(
                id,
                "tools/call",
                json!({"name": "turn_read", "arguments": arguments}),
            ),
        )?;
        server.read_response("turn_read")
    };
    let question = read(
        &mut server,
        7,
        json!({"turn": "answer", "locator": "input:question"}),
    )?;
    assert_eq!(
        question["result"]["structuredContent"]["text"], "what digests?",
        "{question}"
    );
    let call = read(
        &mut server,
        8,
        json!({"turn": "answer", "locator": "call:0", "limit": 40}),
    )?;
    let page = &call["result"]["structuredContent"];
    assert_eq!(page["text"].as_str().map(str::len), Some(40), "{call}");
    assert_eq!(page["next_offset"], 40, "{call}");
    let unheld = read(
        &mut server,
        9,
        json!({"turn": "answer", "locator": "call:9"}),
    )?;
    assert_eq!(unheld["result"]["isError"], true, "{unheld}");

    write_frame(
        server.stdin_mut()?,
        &request(
            4,
            "tools/call",
            json!({"name": "turn_complete", "arguments": {
                "turn": "answer",
                "output": {"answer": "digested"},
            }}),
        ),
    )?;
    let completed = server.read_response("turn_complete")?;
    assert_eq!(
        path_text(
            &completed,
            &["result", "structuredContent", "runx", "status"]
        )?,
        "sealed",
        "{completed}"
    );

    server.close_stdin();
    let status = server.wait_exit()?;
    assert!(
        status.success(),
        "runx mcp --run exited with {status}; stderr: {}",
        server.stderr_string()?
    );
    Ok(())
}

/// A turn's script killed mid-way recovers from its record and makes no
/// call twice: the host that died had run the script's second call and not
/// recorded it, so the next host to open the turn drives the script again
/// over its record, giving back the first call as it settled and running
/// the second, a safe read, once to its record.
#[test]
fn a_turns_script_killed_mid_way_recovers_from_its_record() -> Result<(), Box<dyn std::error::Error>>
{
    let workspace = TestTempDir::new("runx-turn-script-crash")?;
    let skill_dir = workspace.path().join("turn-demo");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: turn-demo\ndescription: Answers with what it digested.\n---\n# Turn demo\n\n## Agent task: answer\n\nDigest what you need, then answer.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  answer:\n    inputs:\n      question: {type: string}\n    steps:\n      - id: answer\n        agent: answer\n        calls:\n          tools: [data.digest]\n        inputs: $input\n        outputs:\n          answer: {type: string}\n",
    )?;
    let receipts = workspace.path().join("receipts");
    let started = isolated_runx_command_with_inherited_cwd("mcp-dogfood-test-key")
        .current_dir(workspace.path())
        .env("RUNX_CWD", workspace.path())
        .arg("skill")
        .arg(&skill_dir)
        .args(["--input", "question=what digests?", "--receipt-dir"])
        .arg(&receipts)
        .arg("--json")
        .output()?;
    let started: Value = serde_json::from_slice(&started.stdout)?;
    let run_id = started["run_id"]
        .as_str()
        .ok_or("missing run_id")?
        .to_owned();
    let host = |crash: Option<&str>| -> Result<McpProcess, Box<dyn std::error::Error>> {
        let mut command = isolated_runx_command_with_inherited_cwd("mcp-dogfood-test-key");
        command
            .current_dir(workspace.path())
            .env("RUNX_CWD", workspace.path())
            .args(["mcp", "--run", run_id.as_str(), "--receipt-dir"])
            .arg(&receipts);
        if let Some(crash) = crash {
            command.env("RUNX_CRASH_AT", crash);
        }
        let mut server = spawn_stdio(command)?;
        write_frame(server.stdin_mut()?, &initialize_request(1))?;
        server.read_response("initialize")?;
        write_frame(server.stdin_mut()?, &initialized_notification())?;
        Ok(server)
    };
    let source = "export default async function (ctx) {\n  const first = await ctx.tool(\"data.digest\", { value: \"first\", encoding: \"utf8_text\" });\n  const second = await ctx.tool(\"data.digest\", { value: \"second\", encoding: \"utf8_text\" });\n  return { digested: [Object.keys(first).length, Object.keys(second).length] };\n}\n";

    // The script call is 0 and its calls are under it, answer/0's 0 and 1:
    // the host dies after its second ran, before its record.
    let mut dying = host(Some("after_execution@answer/0/1"))?;
    write_frame(
        dying.stdin_mut()?,
        &request(
            2,
            "tools/call",
            json!({"name": "turn_call", "arguments": {
                "turn": "answer",
                "tool": "script",
                "input": {"source": source},
            }}),
        ),
    )?;
    assert!(dying.read_response("turn_call").is_err(), "the host died");
    assert!(!dying.wait_exit()?.success());

    let mut recovering = host(None)?;
    write_frame(
        recovering.stdin_mut()?,
        &request(
            3,
            "tools/call",
            json!({"name": "turn_status", "arguments": {"turn": "answer"}}),
        ),
    )?;
    let status = recovering.read_response("turn_status")?;
    let script = &status["result"]["structuredContent"]["calls"][0];
    assert_eq!(script["outcome"]["status"], "completed", "{status}");
    assert_eq!(
        script["outcome"]["output"],
        json!({"digested": [1, 1]}),
        "{status}"
    );
    let history = isolated_runx_command_with_inherited_cwd("mcp-dogfood-test-key")
        .current_dir(workspace.path())
        .env("RUNX_CWD", workspace.path())
        .args(["history", run_id.as_str(), "--json"])
        .output()?;
    let history: Value = serde_json::from_slice(&history.stdout)?;
    let events = history["events"].as_array().ok_or("missing events")?;
    for index in [0, 1] {
        let completed = events
            .iter()
            .filter(|record| {
                record["event"]["kind"] == "call"
                    && record["event"]["step_id"] == "answer/0"
                    && record["event"]["index"] == index
                    && record["event"]["outcome"]["status"] == "completed"
            })
            .count();
        assert_eq!(completed, 1, "call {index} ran once: {history}");
    }
    Ok(())
}

/// Save as skill, end to end on an MCP host (Stage 5): a turn's script call
/// that worked is read whole by `call.read`, as an artifact; skill-lab's
/// `save` has its author write it as a package of its own, its module the
/// turn's source byte for byte; apply replays its test and holds its exact
/// files for the person; once approved they're written, and a later run of
/// the saved skill on the recorded inputs gives the recorded result.
#[test]
fn a_turns_script_saved_as_a_skill_gives_its_result_in_a_later_run()
-> Result<(), Box<dyn std::error::Error>> {
    let workspace = TestTempDir::new("runx-save-as-skill")?;
    let root = workspace.path();
    let skill_dir = root.join("turn-demo");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: turn-demo\ndescription: Answers with what it digested.\n---\n# Turn demo\n\n## Agent task: answer\n\nDigest what you need, then answer.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  answer:\n    inputs:\n      question: {type: string}\n    steps:\n      - id: answer\n        agent: answer\n        calls:\n          tools: [data.digest]\n        inputs: $input\n        outputs:\n          answer: {type: string}\n",
    )?;
    let receipts = root.join("receipts");
    // The person approves at their terminal, from the runx home that knows
    // them.
    let runx = || {
        let mut command = isolated_runx_command_with_inherited_cwd("mcp-dogfood-test-key");
        command
            .current_dir(root)
            .env("RUNX_CWD", root)
            .env("RUNX_HOME", root.join("home"));
        command
    };
    let started = runx()
        .arg("skill")
        .arg(&skill_dir)
        .args(["--input", "question=what digests?", "--receipt-dir"])
        .arg(&receipts)
        .arg("--json")
        .output()?;
    let started: Value = serde_json::from_slice(&started.stdout)?;
    let run_id = started["run_id"]
        .as_str()
        .ok_or("missing run_id")?
        .to_owned();

    // The turn's script: each value's digest, by the call's real name.
    let mut server = {
        let mut command = runx();
        command
            .args(["mcp", "--run", run_id.as_str(), "--receipt-dir"])
            .arg(&receipts);
        spawn_stdio(command)?
    };
    write_frame(server.stdin_mut()?, &initialize_request(1))?;
    server.read_response("initialize")?;
    write_frame(server.stdin_mut()?, &initialized_notification())?;
    let values = json!(["first", "second"]);
    write_frame(
        server.stdin_mut()?,
        &request(
            2,
            "tools/call",
            json!({"name": "turn_call", "arguments": {
                "turn": "answer",
                "tool": "script",
                "input": {"source": TURN_SCRIPT, "inputs": {"values": values}},
            }}),
        ),
    )?;
    let script = server.read_response("turn_call")?;
    let outcome = &script["result"]["structuredContent"]["outcome"];
    assert_eq!(outcome["status"], "completed", "{script}");
    let recorded = outcome["output"].clone();
    assert_eq!(
        recorded["digests"].as_array().map(Vec::len),
        Some(2),
        "{script}"
    );
    write_frame(
        server.stdin_mut()?,
        &request(
            3,
            "tools/call",
            json!({"name": "turn_complete", "arguments": {
                "turn": "answer",
                "output": {"answer": "digested"},
            }}),
        ),
    )?;
    server.read_response("turn_complete")?;
    server.close_stdin();
    assert!(server.wait_exit()?.success());

    // Save it: the author is given the call whole, and writes the package.
    let paused = runx()
        .args(["skill", "runx/skill-lab#save", "-i"])
        .arg(format!("run_id={run_id}"))
        .args([
            "-i",
            "call=answer/0",
            "-i",
            "package_name=digest-list",
            "-i",
            "target_dir=digest-list",
            "--json",
        ])
        .output()?;
    let paused: Value = serde_json::from_slice(&paused.stdout)?;
    let save_run = paused["run_id"]
        .as_str()
        .ok_or("missing the save's run_id")?
        .to_owned();
    let history = runx()
        .args(["history", save_run.as_str(), "--json"])
        .output()?;
    let history: Value = serde_json::from_slice(&history.stdout)?;
    let read = history["events"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|record| record["event"]["kind"] == "step" && record["event"]["step_id"] == "read")
        .ok_or("the save read the call")?;
    // The call is an artifact, read in pages; its content is the call whole.
    let artifact = &read["event"]["output"]["call"];
    let path = artifact["path"]
        .as_str()
        .or_else(|| artifact["data"]["path"].as_str())
        .ok_or_else(|| format!("the call is an artifact: {read}"))?;
    let call: Value = serde_json::from_slice(&fs::read(path)?)?;
    assert_eq!(call["schema"], "runx.call_read.v1", "{call}");
    assert_eq!(call["call"]["input"]["source"], TURN_SCRIPT, "{call}");
    assert_eq!(call["calls"].as_array().map(Vec::len), Some(2), "{call}");
    let resume = |history: &Value, answer: Value| -> Result<Value, Box<dyn std::error::Error>> {
        let answers = root.join("answers.json");
        fs::write(
            &answers,
            crate::support::bind_resume(history, answer)?.to_string(),
        )?;
        let resumed = runx()
            .arg("resume")
            .arg(&save_run)
            .arg(&answers)
            .arg("--json")
            .output()?;
        Ok(serde_json::from_slice(&resumed.stdout)?)
    };
    let author = history["waiting"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|request| request["request"]["kind"] == "turn")
        .and_then(|request| request["address"].as_str())
        .ok_or("the save's author turn")?;
    let held = resume(
        &history,
        json!({"answers": {(author): {"change_draft": saved_package()}}}),
    )?;
    // Apply holds the exact files for the person: nothing is written yet.
    assert_eq!(held["status"], "needs_approval", "{held}");
    assert!(!root.join("digest-list").exists(), "{held}");
    let history = runx()
        .args(["history", save_run.as_str(), "--json"])
        .output()?;
    let history: Value = serde_json::from_slice(&history.stdout)?;
    let gate = history["waiting"]
        .as_array()
        .and_then(|waiting| waiting.first())
        .and_then(|request| request["address"].as_str())
        .ok_or("the save waits on the person's approval")?
        .to_owned();
    let saved = resume(&history, json!({"approvals": {gate: true}}))?;
    assert_eq!(saved["status"], "sealed", "{saved}");
    // The module is the turn's source, byte for byte, written by runx from
    // the call, never by the author.
    assert_eq!(
        fs::read_to_string(root.join("digest-list/script.mjs"))?,
        TURN_SCRIPT
    );

    // A later run of the saved skill on the recorded inputs.
    let inputs = root.join("inputs.json");
    fs::write(&inputs, json!({"values": values}).to_string())?;
    let reused = runx()
        .arg("skill")
        .arg(root.join("digest-list"))
        .arg("--inputs")
        .arg(&inputs)
        .arg("--json")
        .output()?;
    let reused: Value = serde_json::from_slice(&reused.stdout)?;
    assert_eq!(reused["status"], "sealed", "{reused}");
    assert_eq!(reused["result"]["digests"], recorded["digests"], "{reused}");
    Ok(())
}

const TURN_SCRIPT: &str = "export default async function (ctx, inputs) {\n  const digests = [];\n  for (const value of inputs.values) {\n    const result = await ctx.tool(\"data.digest\", { value, encoding: \"utf8_text\" });\n    digests.push((await ctx.read(result.digest_result)).digest);\n  }\n  return { digests };\n}\n";

/// What skill-lab's author writes for the saved script: the contracts, a
/// manual, a test and evals of its own around the module runx keeps, which it
/// names and doesn't write.
fn saved_package() -> Value {
    json!({
        "decision": "write",
        "summary": "Keep the turn's digest script as a package: one script step that digests each value in order.",
        "writes": [
            {"path": "digest-list/SKILL.md", "contents": SAVED_MANUAL},
            {"path": "digest-list/run.yaml", "contents": SAVED_MANIFEST},
            {"path": "digest-list/tests/digest-list-ready.yaml", "contents": SAVED_TEST},
            {"path": "digest-list/eval_queries.json", "contents": SAVED_QUERIES},
            {"path": "digest-list/evals/evals.json", "contents": SAVED_EVALS},
        ],
        "deletes": [],
    })
}

const SAVED_MANUAL: &str = r#"---
name: digest-list
description: Compute a stable SHA-256 digest for each value in an ordered list.
---

# Digest List

Use this skill when an operator needs a stable identity for each of several
exact values, in the order given, and does not need storage, publication, or a
provider action. Each digest can bind a later comparison to the same text; none
proves who wrote a value or that anyone acted on it.

Supply the values as `values`, each a string. The method's script passes each
one to runx's native `data.digest` capability as UTF-8 text, one call at a
time, and returns `digests` in the same order. runx makes and records each
call and seals the receipt; the script has no I/O of its own.

An empty list returns no digests. If a downstream operation needs to compare
values, route the sealed digests to the capability that owns that comparison
instead of treating a digest as authorization.

The result proves only that runx hashed the supplied bytes during this run. It
does not store the values, publish them, sign them for another party, or claim
an external effect.
"#;

const SAVED_MANIFEST: &str = r#"version: "0.1.0"
minimum_runx: 0.12.0
visibility: internal
methods:
  digest:
    description: Digest each supplied value as UTF-8 text, in order.
    inputs:
      values:
        type: array
        items: {type: string}
        description: The values to digest, in the order their digests return.
    steps:
      - id: digest
        script: {module: script.mjs}
        inputs:
          values: $input.values
        calls:
          tools: [data.digest]
        max_calls: 200
        effects: none
        outputs:
          digests:
            type: array
            items: {type: string}
"#;

/// The turn's request as one that should select the saved skill, and two
/// nearby skills' requests as ones that shouldn't.
const SAVED_QUERIES: &str = r#"[
  {"query": "Give me a stable digest for each of these values, in order.", "should_trigger": true},
  {"query": "Hash this one note into a content identity.", "should_trigger": false},
  {"query": "Fetch https://example.com and keep its content by digest.", "should_trigger": false}
]
"#;

/// The saved method run on the recorded inputs.
const SAVED_EVALS: &str = r#"{
  "skill_name": "digest-list",
  "evals": [
    {
      "id": 1,
      "prompt": "Digest first and second, in order.",
      "expected_output": "Two SHA-256 digests, of first then second, in a sealed receipt.",
      "files": []
    }
  ]
}
"#;

const SAVED_TEST: &str = r#"name: digest-list-ready
method: digest
inputs:
  values: [first, second]
expect:
  status: sealed
  output:
    subset:
      digests:
        - sha256:a7937b64b8caa58f03721bb6bacf5c78cb235febe0e70b1b84cd99541461a08e
        - sha256:16367aacb67a4a017c8da8ab95682ccb390863780f7114dda0a0e0c55644c7c4
"#;

/// A host's cancellation of a turn call (`notifications/cancelled`) stops it
/// gracefully: the command it runs is terminated, the run records the call,
/// and the turn's next call runs on the same connection. MCP sends no reply
/// to a cancelled request, so the record is what says what happened.
#[cfg(unix)]
#[test]
fn a_cancelled_turn_call_is_recorded_and_the_turn_goes_on() -> Result<(), Box<dyn std::error::Error>>
{
    let workspace = TestTempDir::new("runx-turn-cancel-workspace")?;
    let skill_dir = workspace.path().join("cancel-demo");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: cancel-demo\ndescription: Runs a command, then answers.\n---\n# Cancel demo\n\n## Agent task: answer\n\nRun, then answer.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  answer:\n    steps:\n      - id: answer\n        agent: answer\n        calls:\n          tools: [command.execute, data.digest]\n        inputs: $input\n        outputs:\n          answer: {type: string}\n",
    )?;
    let receipts = workspace.path().join("receipts");
    let started = isolated_runx_command_with_inherited_cwd("mcp-dogfood-test-key")
        .current_dir(workspace.path())
        .env("RUNX_CWD", workspace.path())
        .arg("skill")
        .arg(&skill_dir)
        .arg("--receipt-dir")
        .arg(&receipts)
        .arg("--json")
        .output()?;
    let started: Value = serde_json::from_slice(&started.stdout)?;
    assert_eq!(started["status"], "needs_agent", "{started}");
    let run_id = started["run_id"]
        .as_str()
        .ok_or("missing run_id")?
        .to_owned();
    let mut server = spawn_runx_stdio(
        &[
            "mcp".to_owned(),
            "--run".to_owned(),
            run_id.clone(),
            "--receipt-dir".to_owned(),
            receipts.display().to_string(),
        ],
        workspace.path(),
        Some(workspace.path()),
    )?;
    write_frame(server.stdin_mut()?, &initialize_request(1))?;
    server.read_response("initialize")?;
    write_frame(server.stdin_mut()?, &initialized_notification())?;

    // The call's command says it's running, then waits on a gate nothing
    // opens: only its cancellation ends it.
    let running = crate::support::rendezvous::Pipe::new(workspace.path().join("running"))?;
    let gate = workspace.path().join("gate");
    crate::support::rendezvous::Pipe::new(gate.clone())?;
    write_frame(
        server.stdin_mut()?,
        &request(
            2,
            "tools/call",
            json!({"name": "turn_call", "arguments": {
                "turn": "answer",
                "tool": "command_execute",
                "input": {"command": "sh", "args": [
                    "-c",
                    "echo running > \"$0\"; read go < \"$1\"",
                    running.path().display().to_string(),
                    gate.display().to_string(),
                ]},
                "call_id": "sleep",
            }}),
        ),
    )?;
    if running.reached(server.child.id())?.is_none() {
        return Err(format!(
            "runx mcp exited before the call's command ran; stderr: {}",
            server.stderr_string()?
        )
        .into());
    }
    let history = || -> Result<Option<Value>, Box<dyn std::error::Error>> {
        let read = isolated_runx_command_with_inherited_cwd("mcp-dogfood-test-key")
            .current_dir(workspace.path())
            .env("RUNX_CWD", workspace.path())
            .args(["history", &run_id, "--json"])
            .output()?;
        let read: Value = serde_json::from_slice(&read.stdout)?;
        Ok(read["events"]
            .as_array()
            .ok_or("missing events")?
            .iter()
            .rev()
            .find(|event| event["event"]["kind"] == "call" && event["event"]["call_id"] == "sleep")
            .map(|event| event["event"]["outcome"].clone()))
    };
    let claimed = history()?.ok_or("the running call is recorded")?;
    assert_eq!(
        claimed["status"], "claimed",
        "the call settled before its cancellation: {claimed}"
    );
    write_frame(
        server.stdin_mut()?,
        &json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 2, "reason": "stopped by the person"}}),
    )?;

    // A turn's status waits until no call of it is executing, so it answers
    // once the cancelled call has settled; the cancelled call itself is
    // answered with nothing.
    write_frame(
        server.stdin_mut()?,
        &request(
            3,
            "tools/call",
            json!({"name": "turn_status", "arguments": {"turn": "answer"}}),
        ),
    )?;
    let settled = server.read_response("turn_status after the cancellation")?;
    assert_eq!(settled["id"], 3, "{settled}");
    let recorded = history()?.ok_or("the cancelled call is recorded")?;
    assert_eq!(recorded["status"], "completed", "{recorded}");
    let artifact = recorded["outputs"][0]["artifact"]["path"]
        .as_str()
        .ok_or("the call's output is a project artifact")?;
    let execution: Value = serde_json::from_slice(&fs::read(artifact)?)?;
    assert_eq!(execution["decision"], "stopped", "{execution}");

    write_frame(
        server.stdin_mut()?,
        &request(
            4,
            "tools/call",
            json!({"name": "turn_call", "arguments": {
                "turn": "answer",
                "tool": "data_digest",
                "input": {"value": "after", "encoding": "utf8_text"},
                "call_id": "after",
            }}),
        ),
    )?;
    let after = server.read_response("turn_call")?;
    assert_eq!(
        path_text(
            &after,
            &["result", "structuredContent", "outcome", "status"]
        )?,
        "completed",
        "{after}"
    );
    server.close_stdin();
    server.wait_exit()?;
    Ok(())
}

/// A client on the current protocol opens without `initialize`, as Claude
/// Code does, stating its version on each request; a list result then states
/// how long it may be cached, and by whom.
#[test]
fn a_client_on_the_current_protocol_lists_tools_with_their_cache_terms()
-> Result<(), Box<dyn std::error::Error>> {
    let root = crate::support::temp_root("runx-mcp-current-protocol");
    let mut server = spawn_session(&root)?;
    write_frame(
        server.stdin_mut()?,
        &request(
            1,
            "tools/list",
            json!({"_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {},
                "io.modelcontextprotocol/clientInfo": {"name": "current", "version": "1"},
            }}),
        ),
    )?;
    let tools = server.read_response("tools/list")?;
    assert_eq!(
        path_text(&tools, &["result", "tools", "0", "name"])?,
        "skill_search",
        "{tools}"
    );
    assert_eq!(tools["result"]["ttlMs"], json!(0), "{tools}");
    assert_eq!(tools["result"]["cacheScope"], json!("private"), "{tools}");
    Ok(())
}

/// `runx mcp` with nothing named serves an attached host's session in the
/// workspace it starts in: one run, whose one turn's tools are the host's,
/// fixed for the session, with nothing that ends a turn and no script. A
/// skill the host finds it calls with `skill_call`, a load and a call the
/// run records, and its result comes back in that call. The session ends
/// with its process: its run seals completed, saying what its host made.
#[test]
fn an_attached_host_works_one_session_that_ends_with_its_process()
-> Result<(), Box<dyn std::error::Error>> {
    let root = crate::support::temp_root("runx-mcp-session");
    let count = root.join("workspace/skills/count");
    fs::create_dir_all(&count)?;
    fs::write(
        count.join("SKILL.md"),
        "---\nname: count\ndescription: Counts a value into its digest.\n---\n\nCounts.\n",
    )?;
    fs::write(
        count.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  count:\n    description: Digest one value.\n    inputs:\n      value: {type: string}\n    steps:\n      - id: count\n        tool: data.digest\n        inputs: {value: $input.value, encoding: utf8_text}\n",
    )?;
    let workspace = root.join("workspace");
    let session =
        |calls: &[(&str, Value)]| -> Result<(Value, Vec<Value>), Box<dyn std::error::Error>> {
            let mut server = spawn_session(&root)?;
            write_frame(server.stdin_mut()?, &initialize_request(1))?;
            let initialized = server.read_response("initialize")?;
            write_frame(server.stdin_mut()?, &initialized_notification())?;
            write_frame(server.stdin_mut()?, &request(2, "tools/list", json!({})))?;
            let tools = server.read_response("tools/list")?;
            let mut answers = Vec::new();
            for (index, (name, arguments)) in calls.iter().enumerate() {
                let id = i64::try_from(index)? + 3;
                write_frame(
                    server.stdin_mut()?,
                    &request(
                        id,
                        "tools/call",
                        json!({"name": name, "arguments": arguments}),
                    ),
                )?;
                answers.push(server.read_response(name)?);
            }
            server.close_stdin();
            assert!(server.wait_exit()?.success(), "{}", server.stderr_string()?);
            Ok((json!({"initialize": initialized, "tools": tools}), answers))
        };
    let text = |answer: &Value| -> Result<Value, Box<dyn std::error::Error>> {
        Ok(serde_json::from_str(path_text(
            answer,
            &["result", "content", "0", "text"],
        )?)?)
    };

    let (served, answers) = session(&[
        ("skill_search", json!({"query": "count"})),
        (
            "skill_call",
            json!({"skill": "skills/count", "inputs": {"value": "hi"}}),
        ),
    ])?;
    let orientation = path_text(&served, &["initialize", "result", "instructions"])?;
    assert!(
        orientation.starts_with("You are a host's agent") && orientation.len() <= 1_500,
        "{orientation}"
    );
    let names = served["tools"]["result"]["tools"]
        .as_array()
        .ok_or("a tool list")?
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect::<Vec<_>>();
    for name in [
        "skill_search",
        "skill_inspect",
        "skill_call",
        "run_list",
        "run_read",
        "runx__loop_list",
        "runx__loop_read",
        "runx__today_read",
        "turn_read",
    ] {
        assert!(names.contains(&name), "{name} in {names:?}");
    }
    for name in [
        "turn_complete",
        "turn_forward",
        "script",
        "load",
        "ask_human",
        "fs_read",
    ] {
        assert!(!names.contains(&name), "{name} not in {names:?}");
    }
    // Each tool's words are at most 300 characters (surface.md, M9), and
    // skill_call's end with the workspace's own skills: a host may show its
    // model no other words of runx's, and look for what it needs by its
    // tools' words.
    let held = " The workspace's own skills, each run by this call as its skill: skills/count (count: Counts a value into its digest).";
    for tool in served["tools"]["result"]["tools"]
        .as_array()
        .ok_or("a tool list")?
    {
        let words = tool["description"].as_str().ok_or("a tool's words")?;
        let own = if tool["name"] == "skill_call" {
            words
                .strip_suffix(held)
                .ok_or_else(|| format!("skill_call names what is held: {words}"))?
        } else {
            words
        };
        assert!(own.chars().count() <= 300, "{}: {own}", tool["name"]);
    }
    // Every tool the orientation names is one the host lists, by the name
    // it lists: its fields are plain words.
    for named in orientation
        .split('`')
        .skip(1)
        .step_by(2)
        .filter(|named| named.contains('_'))
    {
        assert!(names.contains(&named), "{named} in {names:?}");
    }
    let found = text(&answers[0])?;
    assert_eq!(
        found["outcome"]["output"]["skill_search"]["hits"][0]["package"], "skills/count",
        "{found}"
    );
    let called = text(&answers[1])?;
    assert_eq!(called["outcome"]["status"], "completed", "{called}");
    assert_eq!(called["target"]["skill"], "skills/count", "{called}");
    assert!(
        called["outcome"]["output"]["digest_result"]["digest"]
            .as_str()
            .is_some_and(|digest| digest.starts_with("sha256:")),
        "{called}"
    );

    // The next session is a run of its own, and reads the first sealed.
    let (_, answers) = session(&[("run_list", json!({}))])?;
    let listed = text(&answers[0])?;
    let runs = listed["outcome"]["output"]["run_list"]["runs"]
        .as_array()
        .ok_or("a run list")?;
    assert_eq!(runs.len(), 2, "{listed}");
    assert_eq!(
        runs[0]["state"], "paused",
        "the session reading it: {listed}"
    );
    assert_eq!(runs[1]["method"], "session", "{listed}");
    assert_eq!(runs[1]["outcome"], "completed", "{listed}");
    // Its receipt, sealed when the session ended, verifies.
    let receipt = runs[1]["receipt_id"].as_str().ok_or("a sealed receipt")?;
    let mut verify = isolated_runx_command_with_inherited_cwd("mcp-dogfood-test-key");
    let verified = verify
        .current_dir(&workspace)
        .env("RUNX_CWD", &workspace)
        .env("RUNX_HOME", root.join("home"))
        .env("RUNX_PROJECT_DIR", root.join("project"))
        .args(["verify", receipt, "--json"])
        .output()?;
    assert!(
        verified.status.success(),
        "{}{}",
        String::from_utf8_lossy(&verified.stdout),
        String::from_utf8_lossy(&verified.stderr)
    );
    Ok(())
}

/// A call that waits on the person says so, and sent again it is that
/// call, read as it stands: never a second one.
#[test]
fn a_waiting_call_sent_again_is_the_same_call() -> Result<(), Box<dyn std::error::Error>> {
    let root = crate::support::temp_root("runx-mcp-session-waits");
    let mut server = spawn_session(&root)?;
    write_frame(server.stdin_mut()?, &initialize_request(1))?;
    server.read_response("initialize")?;
    write_frame(server.stdin_mut()?, &initialized_notification())?;
    let mut said = Vec::new();
    for id in [2, 3] {
        write_frame(
            server.stdin_mut()?,
            &request(
                id,
                "tools/call",
                json!({"name": "runx__skill_install", "arguments": {"skill": "acme/echo"}}),
            ),
        )?;
        let answer = server.read_response("runx__skill_install")?;
        said.push(path_text(&answer, &["result", "content", "0", "text"])?.to_owned());
    }
    assert!(
        said[0].starts_with(
            "call:0 waits on the person's approval. Calling it again changes nothing."
        ),
        "{said:?}"
    );
    assert_eq!(said[0], said[1], "the same call, read again");
    server.close_stdin();
    assert!(server.wait_exit()?.success(), "{}", server.stderr_string()?);
    Ok(())
}

/// A skill a session calls runs as a child whose turns only the driver the
/// person set for it works (surface.md section 5). With none set, its turn
/// ends saying what would let runx's model work it, for the calls made
/// after; with theirs for that skill's method, or the session's default,
/// runx's model works it. A model that charges works a child only within a
/// money limit the session states, or where the person lets it spend
/// unbounded. Each child records whose its turns are.
#[test]
fn a_sessions_child_is_worked_only_by_the_driver_the_person_set()
-> Result<(), Box<dyn std::error::Error>> {
    use runx_runtime::scripted_model::{ScriptedModel, complete, drive_env};
    let root = crate::support::temp_root("runx-mcp-session-child-driver");
    let workspace = root.join("workspace");
    for name in ["verse", "ode"] {
        let dir = workspace.join("skills").join(name);
        fs::create_dir_all(&dir)?;
        fs::write(
            dir.join("SKILL.md"),
            format!(
                "---\nname: {name}\ndescription: Writes one line about a topic.\n---\n\nWrites one line.\n\n## Agent task: {name}\n\nWrite one line about the topic you are given. Return it as `line`.\n"
            ),
        )?;
        fs::write(
            dir.join("run.yaml"),
            format!(
                "minimum_runx: 0.12.0\nmethods:\n  write:\n    description: Write one line about a topic.\n    inputs:\n      topic: {{type: string}}\n    steps:\n      - id: write\n        agent: {name}\n        inputs: {{topic: $input.topic}}\n        outputs:\n          line: {{type: string, description: The line.}}\n"
            ),
        )?;
    }
    let model = ScriptedModel::serve(|_| complete("done", &json!({"line": "the sea is wide"})))?;
    let runx = |args: &[&str]| -> Result<(), Box<dyn std::error::Error>> {
        let mut command = isolated_runx_command_with_inherited_cwd("mcp-dogfood-test-key");
        let ran = command
            .current_dir(&workspace)
            .env("RUNX_CWD", &workspace)
            .env("RUNX_HOME", root.join("home"))
            .env("RUNX_PROJECT_DIR", root.join("project"))
            .args(args)
            .output()?;
        assert!(
            ran.status.success(),
            "runx {args:?}: {}{}",
            String::from_utf8_lossy(&ran.stdout),
            String::from_utf8_lossy(&ran.stderr)
        );
        Ok(())
    };
    // One session, calling each skill in turn, and what each call came to;
    // before the call each of `between` names, the person runs its command.
    let session = |args: &[&str],
                   skills: &[&str],
                   between: &[(usize, &[&str])]|
     -> Result<Vec<Value>, Box<dyn std::error::Error>> {
        let mut command = isolated_runx_command_with_inherited_cwd("mcp-dogfood-test-key");
        command
            .current_dir(&workspace)
            .env("RUNX_CWD", &workspace)
            .env("RUNX_HOME", root.join("home"))
            .env("RUNX_PROJECT_DIR", root.join("project"))
            .envs(drive_env(model.endpoint(), "fixture"))
            .arg("mcp")
            .args(args);
        let mut server = spawn_stdio(command)?;
        write_frame(server.stdin_mut()?, &initialize_request(1))?;
        server.read_response("initialize")?;
        write_frame(server.stdin_mut()?, &initialized_notification())?;
        let mut called = Vec::new();
        for (index, skill) in skills.iter().enumerate() {
            for (_, command) in between.iter().filter(|(before, _)| *before == index) {
                runx(command)?;
            }
            write_frame(
                server.stdin_mut()?,
                &request(
                    i64::try_from(index)? + 2,
                    "tools/call",
                    json!({"name": "skill_call", "arguments": {
                        "skill": format!("skills/{skill}"),
                        "inputs": {"topic": "the sea"},
                    }}),
                ),
            )?;
            let answer = server.read_response("skill_call")?;
            // The call as it ended, before any words beside it.
            let text = path_text(&answer, &["result", "content", "0", "text"])?;
            let ended = text.lines().next().unwrap_or_default();
            called.push(serde_json::from_str(ended).map_err(|error| format!("{error}: {text}"))?);
        }
        server.close_stdin();
        assert!(server.wait_exit()?.success(), "{}", server.stderr_string()?);
        Ok(called)
    };
    let failed = |called: &Value, says: &str| {
        assert_eq!(called["outcome"]["status"], "failed", "{called}");
        assert!(
            called["outcome"]["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains(says)),
            "{says} in {called}"
        );
    };
    let completed = |called: &Value| {
        assert_eq!(called["outcome"]["status"], "completed", "{called}");
        assert_eq!(
            called["outcome"]["output"]["line"], "the sea is wide",
            "{called}"
        );
    };

    // Nothing set: no model works a skill the host calls unasked.
    let called = session(&[], &["verse"], &[])?;
    failed(
        &called[0],
        "no driver here is set to work this turn of verse#write: `runx config set driver.skill.verse#write default`, or `runx config set driver.attached default` for every skill, lets runx's model work the turns of the calls made after it",
    );

    // The person's driver for verse's method works it, and nothing else.
    runx(&["config", "set", "driver.skill.verse#write", "default"])?;
    let called = session(&[], &["verse", "ode"], &[])?;
    completed(&called[0]);
    failed(&called[1], "this turn of ode#write");

    // The session's default works every skill nothing names one for, from
    // the call made after the person sets it, in the session that lives.
    let attached: &[&str] = &["config", "set", "driver.attached", "default"];
    let called = session(&[], &["ode", "ode"], &[(1, attached)])?;
    failed(&called[0], "this turn of ode#write");
    completed(&called[1]);

    // A model that charges works a child only within a money limit the
    // session states, or with none from the call made after the person lets
    // it spend unbounded (D33).
    runx(&["config", "set", "agent.model", "fixture"])?;
    runx(&["config", "set", "agent.input_price", "1"])?;
    runx(&["config", "set", "agent.output_price", "1"])?;
    let capped = root.join("capped.json");
    fs::write(&capped, r#"{"max_spend_micro_usd": 1000000}"#)?;
    runx(&[
        "authority",
        "save",
        "capped",
        capped.to_str().ok_or("a path")?,
    ])?;
    let called = session(&["--authority", "capped"], &["verse"], &[])?;
    completed(&called[0]);
    let unbounded: &[&str] = &["config", "set", "driver.spend", "unbounded"];
    let called = session(&[], &["verse", "verse"], &[(1, unbounded)])?;
    failed(
        &called[0],
        "fixture on scripted charges, and this session states no money limit to bound it",
    );
    failed(
        &called[0],
        "`runx config set driver.spend unbounded` lets runx's model work a session's children with no limit",
    );
    completed(&called[1]);

    // Each child records whose its turns are, fixed as it started.
    let env = std::collections::BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            root.join("home").display().to_string(),
        ),
        (
            "RUNX_PROJECT_DIR".to_owned(),
            root.join("project").display().to_string(),
        ),
    ]);
    let listing = runx_runtime::KernelStore::for_project(&runx_runtime::RunxPaths::resolve(
        &env, &workspace,
    ))?
    .read(|read| {
        runx_runtime::run_record::list_runs(
            read,
            &env,
            &workspace,
            &runx_runtime::run_record::RunFilter::default(),
        )
    })?;
    let mut drivers = Vec::new();
    for entry in listing.runs.iter().rev() {
        let read = runx_runtime::KernelStore::for_project(&runx_runtime::RunxPaths::resolve(
            &env, &workspace,
        ))?
        .read(|read| {
            runx_runtime::run_record::read_run(read, &env, &workspace, &entry.run_id, None)
        })?;
        for event in serde_json::to_value(&read)?["events"]
            .as_array()
            .ok_or("events")?
        {
            if event["event"]["kind"] == "child_started" {
                drivers.push(format!(
                    "{} {}",
                    event["event"]["skill"].as_str().unwrap_or_default(),
                    event["event"]["driver"].as_str().unwrap_or_default()
                ));
            }
        }
    }
    assert_eq!(
        drivers,
        [
            "verse unassigned",
            "verse managed",
            "ode unassigned",
            "ode unassigned",
            "ode managed",
            "verse managed",
            "verse managed",
            "verse managed",
        ],
        "{drivers:?}"
    );
    model.finish()?;
    Ok(())
}

/// A session whose process dies leaves its run open, and the always-on
/// takes it further: it works the children its record gives runx from where
/// they stand, under the root's lock, and closes the session once its calls
/// settle (surface.md section 4). Killed after its child's model replied,
/// the reply is taken again and the model isn't asked twice, and the answer
/// is the model's that gave it; killed after its child sealed, its call
/// concludes over that child; killed while its child waits on the person,
/// their approval takes it further; killed before its host made a call, it
/// closes with nothing made. Each call has one child, and each session's
/// receipt verifies.
#[test]
fn a_departed_sessions_children_are_taken_further_and_it_closes()
-> Result<(), Box<dyn std::error::Error>> {
    use runx_runtime::scripted_model::{ScriptedModel, complete};
    let root = crate::support::temp_root("runx-mcp-session-departs");
    let workspace = root.join("workspace");
    for (name, gate) in [("verse", false), ("gated", true)] {
        let dir = workspace.join("skills").join(name);
        fs::create_dir_all(&dir)?;
        fs::write(
            dir.join("SKILL.md"),
            format!(
                "---\nname: {name}\ndescription: Writes one line about a topic.\n---\n\nWrites one line.\n\n## Agent task: {name}\n\nWrite one line about the topic you are given. Return it as `line`.\n"
            ),
        )?;
        let asks = if gate {
            "      - id: approve\n        ask: {gate: write.gate, reason: write a line}\n"
        } else {
            ""
        };
        fs::write(
            dir.join("run.yaml"),
            format!(
                "minimum_runx: 0.12.0\nmethods:\n  write:\n    description: Write one line about a topic.\n    inputs:\n      topic: {{type: string}}\n    steps:\n{asks}      - id: write\n        agent: {name}\n        inputs: {{topic: $input.topic}}\n        outputs:\n          line: {{type: string, description: The line.}}\n"
            ),
        )?;
    }
    let model = ScriptedModel::serve(|_| complete("done", &json!({"line": "the sea is wide"})))?;
    let env = std::collections::BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            root.join("home").display().to_string(),
        ),
        (
            "RUNX_PROJECT_DIR".to_owned(),
            root.join("project").display().to_string(),
        ),
    ]);
    let runx = |args: &[&str]| -> Result<Value, Box<dyn std::error::Error>> {
        let mut command = isolated_runx_command_with_inherited_cwd("mcp-dogfood-test-key");
        let ran = command
            .current_dir(&workspace)
            .env("RUNX_CWD", &workspace)
            .envs(&env)
            .args(args)
            .output()?;
        assert!(
            ran.status.success(),
            "runx {args:?}: {}{}",
            String::from_utf8_lossy(&ran.stdout),
            String::from_utf8_lossy(&ran.stderr)
        );
        Ok(serde_json::from_slice(&ran.stdout).unwrap_or(Value::Null))
    };
    for (key, value) in [
        ("driver.attached", "default"),
        ("agent.provider", "scripted"),
        ("agent.dialect", "chat_completions"),
        ("agent.model", "fixture"),
        ("agent.auth_mode", "local_none"),
        ("agent.endpoint_url", model.endpoint()),
    ] {
        runx(&["config", "set", key, value])?;
    }
    // A session that calls `skill`, dying where `crash` names, or killed
    // once its call answers; with no skill, killed before it calls one.
    let session =
        |skill: Option<&str>, crash: Option<&str>| -> Result<(), Box<dyn std::error::Error>> {
            let mut command = isolated_runx_command_with_inherited_cwd("mcp-dogfood-test-key");
            command
                .current_dir(&workspace)
                .env("RUNX_CWD", &workspace)
                .envs(&env)
                .arg("mcp");
            if let Some(crash) = crash {
                command.env("RUNX_CRASH_AT", crash);
            }
            let mut server = spawn_stdio(command)?;
            write_frame(server.stdin_mut()?, &initialize_request(1))?;
            server.read_response("initialize")?;
            write_frame(server.stdin_mut()?, &initialized_notification())?;
            let Some(skill) = skill else {
                server.child.kill()?;
                assert!(
                    !server.wait_exit()?.success(),
                    "the session ended unfinished"
                );
                return Ok(());
            };
            write_frame(
                server.stdin_mut()?,
                &request(
                    2,
                    "tools/call",
                    json!({"name": "skill_call", "arguments": {
                        "skill": format!("skills/{skill}"),
                        "inputs": {"topic": "the sea"},
                    }}),
                ),
            )?;
            let answered = server.read_response("skill_call");
            if crash.is_some() {
                assert!(answered.is_err(), "the session died: {answered:?}");
            } else {
                let answered = answered?;
                let text = path_text(&answered, &["result", "content", "0", "text"])?;
                assert!(text.contains("waits on the person's approval"), "{text}");
                server.child.kill()?;
            }
            assert!(
                !server.wait_exit()?.success(),
                "the session ended unfinished"
            );
            Ok(())
        };
    session(Some("verse"), Some("after_model_reply@session/1#write"))?;
    session(Some("verse"), Some("after_execution@session/1"))?;
    session(Some("gated"), None)?;
    session(None, None)?;
    let sessions = || -> Result<Vec<Value>, Box<dyn std::error::Error>> {
        let listing = runx_runtime::KernelStore::for_project(&runx_runtime::RunxPaths::resolve(
            &env, &workspace,
        ))?
        .read(|read| {
            runx_runtime::run_record::list_runs(
                read,
                &env,
                &workspace,
                &runx_runtime::run_record::RunFilter::default(),
            )
        })?;
        let mut runs = Vec::new();
        for entry in listing.runs.iter().rev() {
            runs.push(serde_json::to_value(
                runx_runtime::KernelStore::for_project(&runx_runtime::RunxPaths::resolve(
                    &env, &workspace,
                ))?
                .read(|read| {
                    runx_runtime::run_record::read_run(read, &env, &workspace, &entry.run_id, None)
                })?,
            )?);
        }
        Ok(runs)
    };
    let left = sessions()?;
    assert_eq!(left.len(), 4, "four sessions left open");
    for read in &left {
        assert_eq!(read["run"]["state"], "paused", "{read}");
        // The session's host is never shown a child's turn runx works: only
        // runx's own driver reads its brief.
        assert!(
            read["waiting"]
                .as_array()
                .ok_or("its waits")?
                .iter()
                .all(|waited| waited["request"]["kind"] != "turn"
                    || !waited["address"].as_str().unwrap_or_default().contains('#')),
            "{read}"
        );
    }

    // The session killed before its host made a call holds no child.
    let started_child = |read: &Value| {
        read["events"].as_array().is_some_and(|events| {
            events
                .iter()
                .any(|event| event["event"]["kind"] == "child_started")
        })
    };
    let bare = left
        .iter()
        .filter(|read| !started_child(read))
        .map(|read| read["run"]["run_id"].clone())
        .collect::<Vec<_>>();
    assert_eq!(bare.len(), 1, "one session made no call: {left:?}");

    // The person approves the waiting child's step, which a continuation
    // of the session's tree takes further, runx's model working its turn.
    let gated = left[2]["run"]["run_id"]
        .as_str()
        .ok_or("a run id")?
        .to_owned();
    let approval = left[2]["waiting"]
        .as_array()
        .ok_or("its waits")?
        .iter()
        .find(|waited| waited["request"]["kind"] == "approval")
        .ok_or("the child waits on the person's approval")?["address"]
        .as_str()
        .ok_or("an address")?
        .to_owned();
    fs::write(
        root.join("approve.json"),
        crate::support::bind_resume(&left[2], json!({"approvals": {approval: true}}))?.to_string(),
    )?;
    let approve = root.join("approve.json");
    let resumed = isolated_runx_command_with_inherited_cwd("mcp-dogfood-test-key")
        .current_dir(&workspace)
        .env("RUNX_CWD", &workspace)
        .envs(&env)
        .args([
            "resume",
            &gated,
            approve.to_str().ok_or("a path")?,
            "--json",
        ])
        .output()?;
    let resumed: Value = serde_json::from_slice(&resumed.stdout)?;
    // The child went on to its end, and its session waits only on its own
    // turn, which nobody answers until runx closes it.
    assert_eq!(resumed["outcome"], "deferred", "{resumed}");
    let waits = resumed["requests"].as_array().ok_or("its waits")?;
    assert!(waits.len() == 1 && waits[0]["id"] == "session", "{resumed}");

    // runx on finds each session its process left, and closes it.
    let _on = crate::support::AlwaysOn::of(&root);
    runx(&["on", "--not-at-login"])?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
    let closed = loop {
        let runs = sessions()?;
        if runs.iter().all(|read| read["run"]["state"] == "sealed") {
            break runs;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the sessions are closed: {runs:?}"
        );
        thread::sleep(std::time::Duration::from_millis(200));
    };
    for read in &closed {
        assert_eq!(read["run"]["outcome"], "completed", "{read}");
        let events = read["events"].as_array().ok_or("events")?;
        let children = events
            .iter()
            .filter(|event| event["event"]["kind"] == "child_started")
            .collect::<Vec<_>>();
        if read["run"]["run_id"] == bare[0] {
            assert!(children.is_empty(), "nothing made: {read}");
            assert!(
                events.iter().any(|event| event["event"]["kind"] == "step"
                    && event["event"]["output"]["summary"]
                        .as_str()
                        .is_some_and(|summary| summary.contains("made no call"))),
                "its answer says it made none: {read}"
            );
        } else {
            assert_eq!(children.len(), 1, "one child: {read}");
            assert_eq!(children[0]["event"]["driver"], "managed", "{read}");
            // Its turn's answer is the model's that gave it.
            assert!(
                events.iter().any(|event| event["event"]["kind"] == "step"
                    && event["event"]["model"] == "fixture"),
                "{read}"
            );
        }
        let receipt = read["run"]["receipt_id"].as_str().ok_or("a receipt")?;
        runx(&["verify", receipt, "--json"])?;
    }
    // One reply each: the one a killed session's child kept was taken
    // again, never asked for twice.
    assert_eq!(model.finish()?.len(), 3);
    Ok(())
}

/// A call that completed, sent again before another call that may change
/// something is made, is that call, since a host sends one again when it
/// lost the reply, sometimes after reading where things stand (surface.md,
/// T10). A read sent again is read again, and a call that may change
/// something made between makes the next one new.
#[test]
fn a_completed_call_sent_again_next_is_the_same_call() -> Result<(), Box<dyn std::error::Error>> {
    let root = crate::support::temp_root("runx-mcp-session-resent");
    let workspace = root.join("workspace");
    let tally = workspace.join("skills/tally");
    fs::create_dir_all(&tally)?;
    fs::write(
        tally.join("SKILL.md"),
        "---\nname: tally\ndescription: Digests a value.\n---\n# Tally\n\nDigest the value.\n",
    )?;
    fs::write(
        tally.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  tally:\n    inputs:\n      value: {type: string}\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs: {value: $input.value, encoding: utf8_text}\n",
    )?;
    let mut server = spawn_session_in(&workspace, &root)?;
    write_frame(server.stdin_mut()?, &initialize_request(1))?;
    server.read_response("initialize")?;
    write_frame(server.stdin_mut()?, &initialized_notification())?;
    let mut index =
        |id: i64, name: &str, arguments: Value| -> Result<u64, Box<dyn std::error::Error>> {
            write_frame(
                server.stdin_mut()?,
                &request(
                    id,
                    "tools/call",
                    json!({"name": name, "arguments": arguments}),
                ),
            )?;
            let answer = server.read_response(name)?;
            let text = path_text(&answer, &["result", "content", "0", "text"])?;
            let call: Value =
                serde_json::from_str(text).map_err(|error| format!("{error}: {text}"))?;
            call["index"]
                .as_u64()
                .ok_or_else(|| format!("{name} gave no call: {text}").into())
        };
    let digest = json!({"skill": "skills/tally", "inputs": {"value": "proof"}});
    let first = index(2, "skill_call", digest.clone())?;
    assert_eq!(
        index(3, "skill_call", digest.clone())?,
        first,
        "the call it was"
    );
    let read = index(4, "run_list", json!({}))?;
    assert_ne!(index(5, "run_list", json!({}))?, read, "read again");
    assert_eq!(
        index(6, "skill_call", digest.clone())?,
        first,
        "the call it was, with only reads since"
    );
    let other = index(
        7,
        "skill_call",
        json!({"skill": "skills/tally", "inputs": {"value": "other"}}),
    )?;
    assert!(
        index(8, "skill_call", digest)? > other,
        "a new call after another that may change something"
    );
    server.close_stdin();
    assert!(server.wait_exit()?.success(), "{}", server.stderr_string()?);
    Ok(())
}

/// A loop owns no data, and a loop command waits on no run (loop.md §13,
/// control.md §7): a session's wake answers once it's put; the run it starts
/// keeps a record in its skill's store, which the same skill called by the
/// session reads; and `run_read` gives what that run returned once it ended.
#[test]
fn a_wake_answers_at_once_and_its_skill_reads_what_the_loops_run_kept()
-> Result<(), Box<dyn std::error::Error>> {
    let root = crate::support::temp_root("runx-mcp-session-wakes");
    let workspace = root.join("workspace");
    let ticker = workspace.join("skills/ticker");
    fs::create_dir_all(&ticker)?;
    fs::write(
        ticker.join("SKILL.md"),
        "---\nname: ticker\ndescription: Keeps a tick and counts them.\n---\n\nTicks.\n",
    )?;
    let script = |method: &str| {
        format!(
            "  {method}:\n    steps:\n      - id: {method}\n        script: {{module: tick.mjs, export: {method}}}\n        calls:\n          operations: [store/key.inspect, store/events.append]\n        max_calls: 4\n        outputs:\n          kept: {{type: integer}}\n"
        )
    };
    fs::write(
        ticker.join("run.yaml"),
        format!(
            "minimum_runx: 0.12.0\nmethods:\n{}{}",
            script("tick"),
            script("count")
        ),
    )?;
    fs::write(
        ticker.join("tick.mjs"),
        r#"const kept = async (ctx) => (await ctx.operation("store/key.inspect", { stream: "ticks", key: "kept" }))?.provider_operation?.result?.version ?? 0;
export async function tick(ctx) {
  const version = await kept(ctx);
  const appended = await ctx.operation(
    "store/events.append",
    { stream: "ticks", key: "kept", expected_version: version, type: "tick.kept", data: { at: version + 1 } },
    { idempotency_key: `tick:${version + 1}` },
  );
  return { kept: appended?.provider_operation?.result?.version ?? version + 1 };
}
export async function count(ctx) {
  return { kept: await kept(ctx) };
}
"#,
    )?;
    fs::create_dir_all(workspace.join("loops"))?;
    fs::write(
        workspace.join("loops/hourly.yaml"),
        "calls: ./skills/ticker#tick\nbrief: Tick.\non: [{every: 1h}]\n",
    )?;
    let runx = |args: &[&str]| -> Result<(), Box<dyn std::error::Error>> {
        let mut command = isolated_runx_command_with_inherited_cwd("mcp-dogfood-test-key");
        let ran = command
            .current_dir(&workspace)
            .env("RUNX_CWD", &workspace)
            .env("RUNX_HOME", root.join("home"))
            .env("RUNX_PROJECT_DIR", root.join("project"))
            .args(args)
            .output()?;
        if ran.status.success() {
            Ok(())
        } else {
            Err(format!("runx {args:?}: {}", String::from_utf8_lossy(&ran.stderr)).into())
        }
    };
    let _on = crate::support::AlwaysOn::of(&root);
    runx(&["start", "hourly"])?;
    runx(&["on", "--not-at-login"])?;
    // The workspace's own skill reaches the store connector, which the
    // session's turn doesn't, so the person trusts it once, ahead of it.
    runx(&["trust", "skills/ticker#count", "--json"])?;
    let mut server = spawn_session_in(&workspace, &root)?;
    write_frame(server.stdin_mut()?, &initialize_request(1))?;
    server.read_response("initialize")?;
    write_frame(server.stdin_mut()?, &initialized_notification())?;
    let mut id = 1;
    let mut call = |name: &str, arguments: Value| -> Result<Value, Box<dyn std::error::Error>> {
        id += 1;
        write_frame(
            server.stdin_mut()?,
            &request(
                id,
                "tools/call",
                json!({"name": name, "arguments": arguments}),
            ),
        )?;
        let answer = server.read_response(name)?;
        let text = path_text(&answer, &["result", "content", "0", "text"])?;
        // The call, on its first line; a refused call's next says what its
        // method takes.
        let call = text.lines().next().unwrap_or_default();
        Ok(serde_json::from_str(call).map_err(|error| format!("{error}: {text}"))?)
    };
    // The wake answers once it's put, naming no run and no result.
    let woke = call("runx__loop_run_now", json!({"loop": "hourly"}))?;
    let answered = &woke["outcome"]["output"]["provider_operation"]["result"];
    assert_eq!(answered["said"], "hourly wakes now", "{woke}");
    assert!(answered.get("result").is_none(), "{woke}");
    // Its run ends by itself; the session reads the runs until it has.
    let run = loop {
        let listed = call("run_list", json!({}))?;
        let runs = listed["outcome"]["output"]["run_list"]["runs"]
            .as_array()
            .ok_or("a run list")?
            .clone();
        if let Some(ended) = runs
            .iter()
            .find(|run| run["method"] == "tick" && !run["outcome"].is_null())
        {
            assert_eq!(ended["outcome"], "completed", "{listed}");
            break ended["run_id"].as_str().ok_or("a run id")?.to_owned();
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    // What the loop's run kept, the same skill called here reads.
    let counted = call(
        "skill_call",
        json!({"skill": "skills/ticker", "method": "count"}),
    )?;
    assert_eq!(counted["outcome"]["status"], "completed", "{counted}");
    assert_eq!(counted["outcome"]["output"]["kept"], 1, "{counted}");
    // An input the method doesn't take is refused, naming those it does,
    // never run as though it applied.
    let invented = call(
        "skill_call",
        json!({"skill": "skills/ticker", "method": "count", "inputs": {"since": "yesterday"}}),
    )?;
    assert_eq!(invented["outcome"]["status"], "refused", "{invented}");
    assert_eq!(
        invented["outcome"]["reason"],
        "skill skills/ticker#count takes no input since: it takes none",
        "{invented}"
    );
    // And the run's read gives what it returned.
    let read = call("run_read", json!({"run_id": run, "events": false}))?;
    assert_eq!(
        read["outcome"]["output"]["run_read"]["result"]["kept"], 1,
        "{read}"
    );
    server.close_stdin();
    assert!(server.wait_exit()?.success(), "{}", server.stderr_string()?);
    Ok(())
}

/// `runx mcp` serving the session of `root`'s workspace, with its home and
/// project state beside it.
fn spawn_session(root: &Path) -> Result<McpProcess, Box<dyn std::error::Error>> {
    let workspace = root.join("workspace");
    fs::create_dir_all(&workspace)?;
    spawn_session_in(&workspace, root)
}

/// `runx mcp` serving the session of `workspace`, its home and project
/// state under `state`.
fn spawn_session_in(
    workspace: &Path,
    state: &Path,
) -> Result<McpProcess, Box<dyn std::error::Error>> {
    let mut command = isolated_runx_command_with_inherited_cwd("mcp-dogfood-test-key");
    command
        .current_dir(workspace)
        .env("RUNX_CWD", workspace)
        .env("RUNX_HOME", state.join("home"))
        .env("RUNX_PROJECT_DIR", state.join("project"))
        .arg("mcp");
    spawn_stdio(command)
}

/// A runx command that speaks MCP over its stdio.
fn spawn_runx_stdio(
    args: &[String],
    cwd: &Path,
    runx_cwd: Option<&Path>,
) -> Result<McpProcess, Box<dyn std::error::Error>> {
    let mut command = isolated_runx_command_with_inherited_cwd("mcp-dogfood-test-key");
    command.current_dir(cwd);
    if let Some(runx_cwd) = runx_cwd {
        command.env("RUNX_CWD", runx_cwd);
    }
    command.args(args);
    spawn_stdio(command)
}

fn spawn_stdio(
    mut command: std::process::Command,
) -> Result<McpProcess, Box<dyn std::error::Error>> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdin = child.stdin.take().ok_or("runx child stdin was not piped")?;
    let stdout = spawn_stdout_reader(
        child
            .stdout
            .take()
            .ok_or("runx child stdout was not piped")?,
    );
    let stderr = child
        .stderr
        .take()
        .ok_or("runx child stderr was not piped")?;
    Ok(McpProcess {
        child,
        stdin: Some(stdin),
        stdout,
        stderr: Some(stderr),
    })
}

struct McpProcess {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: Receiver<Result<Value, String>>,
    stderr: Option<ChildStderr>,
}

impl McpProcess {
    fn stdin_mut(&mut self) -> Result<&mut ChildStdin, Box<dyn std::error::Error>> {
        self.stdin
            .as_mut()
            .ok_or_else(|| "runx child stdin is closed".into())
    }

    /// The next frame the server writes. Its stdout reader holds the only
    /// sender, so this ends with a frame or when the server's stdout closes.
    fn read_response(&mut self, label: &str) -> Result<Value, Box<dyn std::error::Error>> {
        match self.stdout.recv() {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => {
                let _ignored = self.child.kill();
                let _ignored = self.child.wait();
                Err(format!("{label}: {error}; stderr: {}", self.stderr_string()?).into())
            }
            Err(_) => Err(format!(
                "runx mcp closed its stdout before {label}; stderr: {}",
                self.stderr_string()?
            )
            .into()),
        }
    }

    fn close_stdin(&mut self) {
        let _closed = self.stdin.take();
    }

    /// The server's exit, once its stdin is closed: an MCP server ends at the
    /// end of its input.
    fn wait_exit(&mut self) -> Result<ExitStatus, Box<dyn std::error::Error>> {
        Ok(self.child.wait()?)
    }

    fn stderr_string(&mut self) -> Result<String, Box<dyn std::error::Error>> {
        let mut text = String::new();
        if let Some(mut stderr) = self.stderr.take() {
            stderr.read_to_string(&mut text)?;
        }
        Ok(text)
    }
}

impl Drop for McpProcess {
    fn drop(&mut self) {
        let _closed = self.stdin.take();
        let _ignored = self.child.kill();
        let _ignored = self.child.wait();
    }
}

fn write_frame(stdin: &mut ChildStdin, message: &Value) -> Result<(), Box<dyn std::error::Error>> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    stdin.write_all(&line)?;
    stdin.flush()?;
    Ok(())
}

fn spawn_stdout_reader(mut stdout: ChildStdout) -> Receiver<Result<Value, String>> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        loop {
            match read_frame(&mut stdout) {
                Ok(value) => {
                    if sender.send(Ok(value)).is_err() {
                        return;
                    }
                }
                Err(error) => {
                    let _ignored = sender.send(Err(error));
                    return;
                }
            }
        }
    });
    receiver
}

fn read_frame(stdout: &mut ChildStdout) -> Result<Value, String> {
    let mut line = Vec::new();
    let mut byte = [0_u8; 1];
    loop {
        stdout
            .read_exact(&mut byte)
            .map_err(|error| error.to_string())?;
        if byte[0] == b'\n' {
            break;
        }
        line.push(byte[0]);
        if line.len() > 4 * 1024 * 1024 {
            return Err("MCP response line exceeded 4 MiB".to_owned());
        }
    }
    serde_json::from_slice(&line).map_err(|error| error.to_string())
}

fn initialize_request(id: i64) -> Value {
    request(
        id,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {
                "name": "runx-cli-dogfood-test",
                "version": "0.0.0",
            },
        }),
    )
}

fn initialized_notification() -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized",
        "params": {},
    })
}

fn request(id: i64, method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
}

fn path_text<'a>(value: &'a Value, path: &[&str]) -> Result<&'a str, Box<dyn std::error::Error>> {
    let mut current = value;
    for segment in path {
        current = match current {
            Value::Array(values) => values
                .get(segment.parse::<usize>()?)
                .ok_or_else(|| format!("missing JSON array index {segment} in {value}"))?,
            Value::Object(record) => record
                .get(*segment)
                .ok_or_else(|| format!("missing JSON object key {segment} in {value}"))?,
            _ => {
                return Err(
                    format!("cannot descend into JSON path segment {segment} in {value}").into(),
                );
            }
        };
    }
    current
        .as_str()
        .ok_or_else(|| format!("JSON path {path:?} is not a string in {value}").into())
}

fn write_workspace_env_mcp_skill(workspace: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let skill_dir = workspace.join("mcp-workspace-env");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        r#"---
name: mcp-workspace-env
description: Return an allowlisted workspace value.
---

Return the allowlisted workspace marker.
"#,
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        r#"minimum_runx: 0.12.0
methods:
  default:
    steps:
      - id: default
        tool: {module: marker.mjs, environment: {required: [MCP_DOGFOOD_MARKER]}}
        outputs:
          marker: {type: string}
"#,
    )?;
    fs::write(
        skill_dir.join("marker.mjs"),
        "export default (_inputs, context) => ({ marker: context.environment.MCP_DOGFOOD_MARKER });\n",
    )?;
    Ok(skill_dir)
}

struct TestTempDir {
    path: PathBuf,
}

impl TestTempDir {
    fn new(prefix: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let path = crate::support::temp_root(prefix);
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestTempDir {
    fn drop(&mut self) {
        let _ignored = fs::remove_dir_all(&self.path);
    }
}

/// A call's answer is durable before an attached host receives it, even
/// while the same turn stays open. A power cut here loses every ordered
/// write since the last sync, with no shutdown or subsequent host answer.
#[test]
fn an_attached_calls_result_survives_a_power_cut_before_the_turn_finishes()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = TestTempDir::new("attached-call-power-cut")?;
    let root = temp.path();
    let skill = root.join("answer");
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: answer\ndescription: Digest a value.\n---\n# Answer\n\n## Agent task: answer\n\nDigest the value, then answer.\n",
    )?;
    fs::write(
        skill.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  answer:\n    steps:\n      - id: answer\n        agent: answer\n        calls:\n          tools: [data.digest]\n        outputs:\n          answer: {type: string}\n",
    )?;
    let run = "attached_power_cut";
    let image = root.join("power-loss-image");
    let started = crate::support::unsigned_runx_command_at(root)
        .env("RUNX_POWER_LOSS_IMAGE", &image)
        .arg("skill")
        .arg(&skill)
        .args(["--run-id", run, "--receipt-dir"])
        .arg(root.join("receipts"))
        .arg("--json")
        .output()?;
    let started: Value = serde_json::from_slice(&started.stdout)?;
    assert_eq!(started["status"], "needs_agent", "{started}");
    let mut command = crate::support::unsigned_runx_command_at(root);
    command
        .env("RUNX_POWER_LOSS_IMAGE", &image)
        .args(["mcp", "--run", run, "--receipt-dir"])
        .arg(root.join("receipts"));
    let mut server = spawn_stdio(command)?;
    write_frame(server.stdin_mut()?, &initialize_request(1))?;
    server.read_response("initialize")?;
    write_frame(server.stdin_mut()?, &initialized_notification())?;
    write_frame(
        server.stdin_mut()?,
        &request(
            2,
            "tools/call",
            json!({
                "name": "turn_call", "arguments": {"turn": "answer", "tool": "data_digest",
                    "call_id": "kept", "input": {"value": "kept", "encoding": "utf8_text"}}
            }),
        ),
    )?;
    let answered = server.read_response("completed call")?;
    let outcome = &answered["result"]["structuredContent"]["outcome"];
    assert_eq!(outcome["status"], "completed", "{answered}");
    let receipt = outcome["receipt_id"]
        .as_str()
        .ok_or("completed call has a receipt")?
        .to_owned();
    server.child.kill()?;
    server.child.wait()?;
    drop(server);

    crate::crash_points::restore_power_loss_image(root, &image, false)?;
    let read = crate::support::unsigned_runx_command_at(root)
        .args(["history", run, "--json"])
        .output()?;
    let read: Value = serde_json::from_slice(&read.stdout)?;
    assert!(
        read["events"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|record| record["event"]["kind"] == "call"
                && record["event"]["call_id"] == "kept"
                && record["event"]["outcome"]["status"] == "completed"
                && record["event"]["outcome"]["receipt_id"] == receipt),
        "the caller's completed answer survived the cut: {read}"
    );
    let verified = crate::support::unsigned_runx_command_at(root)
        .args(["verify", &receipt, "--receipt-dir"])
        .arg(root.join("receipts"))
        .arg("--json")
        .output()?;
    let verified: Value = serde_json::from_slice(&verified.stdout)?;
    assert_eq!(verified["valid"], true, "{verified}");
    let store = LocalReceiptStore::new(root.join("receipts"));
    let recovered = store.read_exact_without_proof(&receipt)?;
    assert_eq!(recovered.id.as_str(), receipt);
    Ok(())
}
