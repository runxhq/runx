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
fn mcp_native_binary_dogfoods_streaming_skill_calls_and_receipts()
-> Result<(), Box<dyn std::error::Error>> {
    let receipt_dir = TestTempDir::new("runx-mcp-dogfood-receipts")?;
    let skill_dir = copy_mcp_echo_skill()?;
    let skill_path = skill_dir.path().to_path_buf();
    let mut server = spawn_mcp_server(&[
        skill_path.display().to_string(),
        "--receipt-dir".to_owned(),
        receipt_dir.path().display().to_string(),
    ])?;

    write_frame(server.stdin_mut()?, &initialize_request(1))?;
    let initialize = server.read_response("initialize")?;
    assert_eq!(
        path_text(&initialize, &["result", "protocolVersion"])?,
        "2025-06-18"
    );

    write_frame(server.stdin_mut()?, &initialized_notification())?;
    write_frame(server.stdin_mut()?, &request(2, "tools/list", json!({})))?;
    let tools = server.read_response("tools/list")?;
    assert_eq!(
        path_text(&tools, &["result", "tools", "0", "name"])?,
        "mcp-echo"
    );

    let mut receipt_ids = Vec::new();
    for index in 0..6 {
        let message = format!("dogfood message {index}");
        write_frame(
            server.stdin_mut()?,
            &request(
                10 + index,
                "tools/call",
                json!({
                    "name": "mcp-echo",
                    "arguments": {
                        "message": message,
                    },
                }),
            ),
        )?;
        let response = server.read_response(&format!("tools/call dogfood message {index}"))?;
        assert_eq!(
            path_text(
                &response,
                &["result", "structuredContent", "runx", "status"]
            )?,
            "sealed",
            "unexpected MCP dogfood response: {response}"
        );
        assert_eq!(
            path_text(&response, &["result", "content", "0", "text"])?,
            serde_json::json!({ "message": format!("dogfood message {index}") }).to_string()
        );
        receipt_ids.push(
            path_text(
                &response,
                &["result", "structuredContent", "runx", "receipt_id"],
            )?
            .to_owned(),
        );
    }

    let mut cli = isolated_runx_command_with_inherited_cwd("mcp-dogfood-test-key");
    let cli = cli
        .current_dir(repo_root()?)
        .arg("skill")
        .arg(&skill_path)
        .args(["--input", "message=dogfood message 0", "--receipt-dir"])
        .arg(receipt_dir.path())
        .arg("--json")
        .output()?;
    assert!(
        cli.status.success(),
        "{}",
        String::from_utf8_lossy(&cli.stdout)
    );
    let cli: Value = serde_json::from_slice(&cli.stdout)?;
    assert_eq!(cli["result"]["message"], "dogfood message 0");
    assert_eq!(cli["outcome"], "completed");

    // Admission is a package binding, not permission to execute whatever bytes
    // happen to replace the served package later in this session.
    fs::write(
        skill_path.join("SKILL.md"),
        "---\nname: mcp-echo\ndescription: mcp-echo fixture.\n---\nChanged after admission.\n",
    )?;
    write_frame(
        server.stdin_mut()?,
        &request(
            30,
            "tools/call",
            json!({
                "name": "mcp-echo", "arguments": {"message": "must not execute"},
            }),
        ),
    )?;
    let drift = server.read_response("package drift")?;
    assert_eq!(drift["result"]["isError"], true, "{drift}");
    assert!(
        drift["result"]["content"][0]["text"]
            .as_str()
            .is_some_and(|text| text.contains("digest"))
    );

    server.close_stdin();
    let status = server.wait_exit()?;
    assert!(
        status.success(),
        "runx mcp exited with {status}; stderr: {}",
        server.stderr_string()?
    );

    assert_eq!(receipt_ids.len(), 6);
    let receipt_store = LocalReceiptStore::new(receipt_dir.path());
    for receipt_id in receipt_ids {
        let receipt_path = receipt_store.receipt_path(&receipt_id)?;
        let receipt = read_json_file(&receipt_path)?;
        assert_eq!(
            path_text(&receipt, &["schema"])?,
            runx_contracts::RECEIPT_SCHEMA
        );
        assert_eq!(path_text(&receipt, &["id"])?, receipt_id);
        assert_eq!(path_text(&receipt, &["seal", "outcome"])?, "completed");
        assert!(
            receipt.get("seal").is_some(),
            "missing receipt seal in {}",
            receipt_path.display()
        );
    }
    Ok(())
}

/// A served ref resolves as `runx skill` resolves it: a bundled skill by name.
#[test]
fn mcp_serves_a_skill_ref_not_only_a_path() -> Result<(), Box<dyn std::error::Error>> {
    let mut server = spawn_mcp_server(&["skill-lab".to_owned()])?;
    write_frame(server.stdin_mut()?, &initialize_request(1))?;
    server.read_response("initialize")?;
    write_frame(server.stdin_mut()?, &initialized_notification())?;
    write_frame(server.stdin_mut()?, &request(2, "tools/list", json!({})))?;
    let tools = server.read_response("tools/list")?;
    assert_eq!(
        path_text(&tools, &["result", "tools", "0", "name"])?,
        "skill-lab"
    );
    Ok(())
}

/// A tool's description is its method's own: a server given github's plan
/// offers plan's words, and one given the package offers its default
/// method's, never SKILL.md's.
#[test]
fn an_mcp_tool_carries_its_methods_own_description() -> Result<(), Box<dyn std::error::Error>> {
    let expected = crate::support::github_method_descriptions()?;
    for (served, method) in [("skills/github", "github"), ("skills/github#plan", "plan")] {
        let mut server = spawn_mcp_server(&[served.to_owned()])?;
        write_frame(server.stdin_mut()?, &initialize_request(1))?;
        server.read_response("initialize")?;
        write_frame(server.stdin_mut()?, &initialized_notification())?;
        write_frame(server.stdin_mut()?, &request(2, "tools/list", json!({})))?;
        let tools = server.read_response("tools/list")?;
        let description = expected
            .iter()
            .find(|(name, _)| name == method)
            .map(|(_, description)| description.as_str())
            .ok_or("an expected method")?;
        assert_eq!(
            path_text(&tools, &["result", "tools", "0", "description"])?,
            description,
            "{served}"
        );
    }
    Ok(())
}

#[test]
fn mcp_native_binary_reports_mid_session_framing_fault() -> Result<(), Box<dyn std::error::Error>> {
    let skill_path = repo_root()?.join("fixtures/skills/mcp-echo");
    let mut server = spawn_mcp_server(&[skill_path.display().to_string()])?;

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
    let skill_dir = write_workspace_env_mcp_skill(workspace.path())?;
    let mut server =
        spawn_mcp_server_at(&[skill_dir.display().to_string()], workspace.path(), None)?;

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
                "name": "mcp-workspace-env",
                "arguments": {},
            }),
        ),
    )?;
    let response = server.read_response("tools/call workspace env")?;
    assert_eq!(
        path_text(&response, &["result", "content", "0", "text"])?,
        serde_json::json!({ "marker": "initial-snapshot" }).to_string()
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
fn mcp_continuations_survive_server_exit_and_resume_through_the_cli()
-> Result<(), Box<dyn std::error::Error>> {
    for agent in [false, true] {
        let workspace = TestTempDir::new("runx-mcp-continuation")?;
        let root = workspace.path();
        let receipts = root.join("receipts with spaces");
        let skill = if agent {
            let path = crate::support::write_agent_task_skill(root)?;
            let manifest = fs::read_to_string(path.join("run.yaml"))?.replacen(
                "        optional: true\n",
                "",
                1,
            );
            fs::write(path.join("run.yaml"), manifest)?;
            path
        } else {
            let path = root.join("approval");
            fs::create_dir_all(&path)?;
            fs::write(
                path.join("SKILL.md"),
                "---\nname: approval\ndescription: approval fixture.\n---\n# Approval\n",
            )?;
            fs::write(
                path.join("run.yaml"),
                r#"minimum_runx: 0.12.0
methods:
  main:
    inputs:
      thread_title: {type: string}
    result_from: [approve]
    steps:
      - id: approve
        ask: {gate: approval, reason: Approve this thread.}
        inputs:
          thread_title: $input.thread_title
"#,
            )?;
            path
        };
        let mut run_ids = std::collections::BTreeSet::new();
        for _ in 0..2 {
            let mut server = spawn_mcp_server_at(
                &[
                    skill.display().to_string(),
                    "--receipt-dir".to_owned(),
                    receipts.display().to_string(),
                ],
                root,
                None,
            )?;
            write_frame(server.stdin_mut()?, &initialize_request(1))?;
            server.read_response("initialize")?;
            write_frame(server.stdin_mut()?, &initialized_notification())?;
            write_frame(
                server.stdin_mut()?,
                &request(
                    2,
                    "tools/call",
                    json!({
                        "name": if agent { "code-intake" } else { "approval" },
                        "arguments": { "thread_title": "Preserve this original input" },
                    }),
                ),
            )?;
            let response = server.read_response("continuation")?;
            let pending = &response["result"]["structuredContent"]["runx"];
            let waits_on = if agent {
                "needs_agent"
            } else {
                "needs_approval"
            };
            assert_eq!(pending["status"], waits_on, "{response}");
            assert!(
                pending["requests"]
                    .to_string()
                    .contains("Preserve this original input"),
                "{response}"
            );
            let run_id = pending["run_id"].as_str().ok_or("missing durable run id")?;
            assert!(
                run_ids.insert(run_id.to_owned()),
                "server restart reused a run identity"
            );
            // Agent work is done through the turn tools any skill server
            // serves for the run; a person approves through `runx resume`,
            // pointed at the receipts.
            let text = response["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or_default();
            if agent {
                assert!(
                    text.contains("turn_complete") && text.contains(run_id),
                    "{text}"
                );
            } else {
                assert!(text.contains("--receipt-dir '"), "{text}");
            }
            let request_id = pending["requests"][0]["id"]
                .as_str()
                .ok_or("missing request id")?;
            let answers = if agent {
                json!({"answers": {request_id: {"intake_report": {"summary": "Original input reviewed"}}}})
            } else {
                json!({"approvals": {request_id: true}})
            };
            let answers_path = root.join("answers.json");
            server.close_stdin();
            assert!(server.wait_exit()?.success());

            // The person answers at their terminal, from the runx home that
            // knows them.
            let command = || {
                let mut command = isolated_runx_command_with_inherited_cwd("mcp-dogfood-test-key");
                command
                    .current_dir(root)
                    .env("RUNX_CWD", root)
                    .env("RUNX_HOME", root.join("home"));
                command
            };
            let read = command().args(["history", run_id, "--json"]).output()?;
            assert!(read.status.success());
            let read: Value = serde_json::from_slice(&read.stdout)?;
            assert_eq!(read["run"]["state"], "paused");
            let answers = crate::support::bind_resume(&read, answers)?;

            // An approval of a request the run was not paused on is refused.
            let mut wrong = answers.clone();
            wrong["approvals"]["not-asked"] =
                json!({"request_digest": "sha256:not-asked", "approved": true});
            fs::write(&answers_path, serde_json::to_vec(&wrong)?)?;
            let refused = command()
                .args(["resume", run_id])
                .arg(&answers_path)
                .arg("--receipt-dir")
                .arg(&receipts)
                .arg("--json")
                .output()?;
            assert_eq!(refused.status.code(), Some(1));
            fs::write(&answers_path, serde_json::to_vec(&answers)?)?;
            let resumed = command()
                .args(["resume", run_id])
                .arg(&answers_path)
                .arg("--receipt-dir")
                .arg(&receipts)
                .arg("--json")
                .output()?;
            assert!(
                resumed.status.success(),
                "stdout={} stderr={}",
                String::from_utf8_lossy(&resumed.stdout),
                String::from_utf8_lossy(&resumed.stderr)
            );
            let resumed: Value = serde_json::from_slice(&resumed.stdout)?;
            assert_eq!(resumed["outcome"], "completed");
            assert_eq!(resumed["run_id"], run_id);
            let receipt_id = resumed["receipt_id"].as_str().ok_or("missing receipt id")?;
            let verified = command()
                .args(["verify", receipt_id, "--receipt-dir"])
                .arg(&receipts)
                .arg("--json")
                .output()?;
            assert!(
                verified.status.success(),
                "{}",
                String::from_utf8_lossy(&verified.stdout)
            );
            let verified: Value = serde_json::from_slice(&verified.stdout)?;
            assert_eq!(verified["valid"], true);
            let read = command().args(["history", run_id, "--json"]).output()?;
            assert!(read.status.success());
            let read: Value = serde_json::from_slice(&read.stdout)?;
            assert_eq!(read["run"]["state"], "sealed");
        }
    }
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
    // the catalog's `data.digest` beside them.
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
catalog:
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

/// A host's cancellation of a direct skill call stops its JavaScript worker
/// at once. With every worker of the pool busy, the cancelled call gives its
/// worker back and a call queued behind the pool runs; the cancelled run stays
/// open, as a stopped run does, rather than computing on to its CPU limit and
/// sealing failed.
#[cfg(unix)]
#[test]
fn a_cancelled_skill_call_gives_its_javascript_worker_back()
-> Result<(), Box<dyn std::error::Error>> {
    let workspace = TestTempDir::new("runx-skill-cancel-workspace")?;
    let skill_dir = workspace.path().join("busy");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: busy\ndescription: Computes until it is stopped.\n---\n# Busy\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        r#"minimum_runx: 0.12.0
default_method: work
methods:
  work:
    inputs: {reached: {type: string}, busy: {type: boolean}}
    steps:
      - id: work
        script: {module: main.mjs, cpu_seconds: 30}
        inputs: {reached: $input.reached, busy: $input.busy}
        max_calls: 1
        calls: {skills: ['.#reached']}
        outputs: {done: {type: boolean}}
  reached:
    part: true
    inputs: {reached: {type: string}}
    steps:
      - id: reached
        tool: {command: sh, args: [-c, 'echo reached > "$0"; printf "{\"reached\":true}"', "{{reached}}"]}
        inputs: {reached: $input.reached}
        outputs: {reached: {type: boolean}}
"#,
    )?;
    fs::write(
        skill_dir.join("main.mjs"),
        r#"function work() {
  for (let index = 0; index < 1000; index++) {}
}
export default async function (ctx, {reached, busy}) {
  if (!busy) return {done: true};
  await ctx.skill(".#reached", {reached});
  for (;;) work();
}
"#,
    )?;
    let mut server = spawn_runx_stdio(
        &["mcp".to_owned(), skill_dir.display().to_string()],
        workspace.path(),
        Some(workspace.path()),
    )?;
    write_frame(server.stdin_mut()?, &initialize_request(1))?;
    server.read_response("initialize")?;
    write_frame(server.stdin_mut()?, &initialized_notification())?;
    write_frame(server.stdin_mut()?, &request(2, "tools/list", json!({})))?;
    let listed = server.read_response("tools/list")?;
    let tool = listed["result"]["tools"][0]["name"]
        .as_str()
        .ok_or("the skill is listed as a tool")?
        .to_owned();

    // Four calls fill the pool, each saying so once its script computes.
    let reached = crate::support::rendezvous::Pipe::new(workspace.path().join("reached"))?;
    let mut computing = reached.watch(server.child.id())?;
    let path = reached.path().display().to_string();
    for id in 3..7 {
        write_frame(
            server.stdin_mut()?,
            &request(
                id,
                "tools/call",
                json!({"name": tool, "arguments": {"reached": path, "busy": true}}),
            ),
        )?;
    }
    for _ in 3..7 {
        if computing.line()?.is_none() {
            return Err(format!(
                "runx mcp exited before its scripts computed; stderr: {}",
                server.stderr_string()?
            )
            .into());
        }
    }
    write_frame(
        server.stdin_mut()?,
        &json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 3, "reason": "stopped by the person"}}),
    )?;
    write_frame(
        server.stdin_mut()?,
        &request(
            7,
            "tools/call",
            json!({"name": tool, "arguments": {"reached": path, "busy": false}}),
        ),
    )?;
    let queued = server.read_response("the call queued behind the pool")?;
    assert_eq!(queued["id"], 7, "{queued}");
    assert_eq!(
        path_text(&queued, &["result", "structuredContent", "runx", "outcome"])?,
        "completed",
        "{queued}"
    );
    // Only the queued call's run has sealed: the cancelled one stopped open.
    let listing = isolated_runx_command_with_inherited_cwd("mcp-dogfood-test-key")
        .current_dir(workspace.path())
        .env("RUNX_CWD", workspace.path())
        .args(["history", "--state", "sealed", "--json"])
        .output()?;
    let listing: Value = serde_json::from_slice(&listing.stdout)?;
    let sealed = listing["runs"]
        .as_array()
        .ok_or("the history lists runs")?
        .iter()
        .filter_map(|run| run["run_id"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        sealed,
        [path_text(
            &queued,
            &["result", "structuredContent", "runx", "run_id"]
        )?],
        "the cancelled run sealed instead of stopping: {listing}"
    );
    for id in 4..7 {
        write_frame(
            server.stdin_mut()?,
            &json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id, "reason": "done"}}),
        )?;
    }
    server.close_stdin();
    server.wait_exit()?;
    Ok(())
}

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
    let receipt_dir = TestTempDir::new("runx-mcp-current-protocol-receipts")?;
    let skill_dir = copy_mcp_echo_skill()?;
    let mut server = spawn_mcp_server(&[
        skill_dir.path().display().to_string(),
        "--receipt-dir".to_owned(),
        receipt_dir.path().display().to_string(),
    ])?;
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
        "mcp-echo",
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
            let mut command = isolated_runx_command_with_inherited_cwd("mcp-dogfood-test-key");
            command
                .current_dir(&workspace)
                .env("RUNX_CWD", &workspace)
                .env("RUNX_HOME", root.join("home"))
                .env("RUNX_PROJECT_DIR", root.join("project"))
                .arg("mcp");
            let mut server = spawn_stdio(command)?;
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
        ("registry_search", json!({"query": "count"})),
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
        "registry_search",
        "registry_inspect",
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
        found["outcome"]["output"]["registry_search"]["hits"][0]["package"], "skills/count",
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
    let workspace = root.join("workspace");
    fs::create_dir_all(&workspace)?;
    let mut command = isolated_runx_command_with_inherited_cwd("mcp-dogfood-test-key");
    command
        .current_dir(&workspace)
        .env("RUNX_CWD", &workspace)
        .env("RUNX_HOME", root.join("home"))
        .env("RUNX_PROJECT_DIR", root.join("project"))
        .arg("mcp");
    let mut server = spawn_stdio(command)?;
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

fn spawn_mcp_server(args: &[String]) -> Result<McpProcess, Box<dyn std::error::Error>> {
    let repo_root = repo_root()?;
    spawn_mcp_server_at(args, &repo_root, Some(&repo_root))
}

fn spawn_mcp_server_at(
    args: &[String],
    cwd: &Path,
    runx_cwd: Option<&Path>,
) -> Result<McpProcess, Box<dyn std::error::Error>> {
    let mut command_args = vec!["mcp".to_owned()];
    command_args.extend_from_slice(args);
    spawn_runx_stdio(&command_args, cwd, runx_cwd)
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

fn read_json_file(path: &Path) -> Result<Value, Box<dyn std::error::Error>> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn copy_mcp_echo_skill() -> Result<TestTempDir, Box<dyn std::error::Error>> {
    let skill_dir = TestTempDir::new("runx-mcp-dogfood-skill")?;
    let fixture = repo_root()?.join("fixtures/skills/mcp-echo");
    for file in ["SKILL.md", "run.yaml", "echo.mjs"] {
        fs::copy(fixture.join(file), skill_dir.path().join(file))?;
    }
    Ok(skill_dir)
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

fn repo_root() -> Result<PathBuf, Box<dyn std::error::Error>> {
    Ok(Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?)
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
