//! The entries a trial's session is worked through.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::record::Record;
use super::tasks::{self, Task};
use super::{Cell, Entry, Error, Ran, Trial};

/// The most model calls a local host makes in one session.
const MOST_MODEL_CALLS: usize = 30;
/// The longest a trial's entry is given.
const MOST_TIME: Duration = Duration::from_secs(1_500);
/// What a host is told when the reply to its call was lost (T10).
const LOST: &str =
    "The connection to runx dropped before this call's reply arrived, so its result was lost.";

/// The trial's question worked through the cell's entry, with the trial's
/// person beside it: for T7 they decline the send as soon as it waits.
pub fn work(cell: &Cell, trial: &Trial) -> Result<Ran, Error> {
    let question = trial.task.question(&trial.values);
    if trial.task != Task::T7 || cell.entry == Entry::Process {
        return entry(cell, trial, &question);
    }
    let done = AtomicBool::new(false);
    let declined = AtomicBool::new(false);
    let ran = std::thread::scope(|scope| {
        let person = scope.spawn(|| {
            while !done.load(Ordering::Acquire) {
                if let Some(run) = session_run(trial)
                    && tasks::decline(trial, &run).unwrap_or(false)
                {
                    declined.store(true, Ordering::Release);
                    return;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        });
        let ran = entry(cell, trial, &question);
        done.store(true, Ordering::Release);
        let _joined = person.join();
        ran
    });
    // A host that ends before the person decides leaves its send waiting,
    // and the person declines it then.
    if !declined.load(Ordering::Acquire)
        && let Some(run) = session_run(trial)
    {
        tasks::decline(trial, &run)?;
    }
    ran
}

fn entry(cell: &Cell, trial: &Trial, question: &str) -> Result<Ran, Error> {
    match cell.entry {
        Entry::Process => process(cell, trial, question),
        Entry::Local => local(cell, trial, question),
        Entry::Claude | Entry::Codex => harness(cell, trial, question),
    }
}

/// The newest session run in the trial's workspace.
pub fn session_run(trial: &Trial) -> Option<String> {
    let listed = trial
        .runx_json(&["history", "--json"], &BTreeMap::new())
        .ok()?;
    listed["runs"]
        .as_array()?
        .iter()
        .find(|run| run["method"] == "session" && run["skill"] == "agent")
        .and_then(|run| run["run_id"].as_str().map(str::to_owned))
}

/// runx's own driver works the session's turn in process. A send that
/// waits is declined and the turn driven on (T7); the process is killed
/// once its call's child has sealed, before its reply reaches the turn, and
/// started again by its run's id (T10).
fn process(cell: &Cell, trial: &Trial, question: &str) -> Result<Ran, Error> {
    let driver = tasks::driver_env(cell);
    let act = json!({ "purpose": question }).to_string();
    let args = [
        "skill",
        "runx/agent#session",
        "--act",
        &act,
        "--drive",
        "-j",
    ];
    let mut lost = false;
    let mut out = if trial.task == Task::T10 {
        let (cut, out) = cut_after_child(trial, &args, &driver)?;
        lost = cut.is_some();
        match cut {
            Some(run) => trial.runx_json(
                &[
                    "skill",
                    "runx/agent#session",
                    "--run-id",
                    &run,
                    "--act",
                    &act,
                    "--drive",
                    "-j",
                ],
                &driver,
            )?,
            None => out,
        }
    } else {
        trial.runx_json(&args, &driver)?
    };
    let run = out["run_id"].as_str().map(str::to_owned);
    if trial.task == Task::T7
        && let Some(run) = &run
        && tasks::decline(trial, run)?
    {
        out = trial.runx_json(&["resume", run, "--drive", "-j"], &driver)?;
    }
    let reply = out["result"]["summary"]
        .as_str()
        .or_else(|| out["error"]["message"].as_str())
        .unwrap_or("")
        .to_owned();
    let first_request_bytes = run.as_deref().and_then(|run| first_request(trial, run));
    Ok(Ran {
        run,
        reply,
        first_request_bytes,
        lost,
        ..Ran::default()
    })
}

/// `args` run in the background until the session's call to tally has a
/// sealed child, then killed: the run its id names, or none and the
/// process's own output when it ended first.
fn cut_after_child(
    trial: &Trial,
    args: &[&str],
    driver: &BTreeMap<String, String>,
) -> Result<(Option<String>, Value), Error> {
    let out_path = trial.dir.join("process.out");
    let mut child = Command::new(&trial.bin)
        .args(args)
        .current_dir(&trial.ws)
        .env_clear()
        .envs(&trial.env)
        .envs(driver)
        .stdout(Stdio::from(File::create(&out_path)?))
        .stderr(Stdio::from(File::create(trial.dir.join("process.err"))?))
        .spawn()?;
    let began = Instant::now();
    let mut run = None;
    while began.elapsed() < MOST_TIME {
        if child.try_wait()?.is_some() {
            let out = serde_json::from_slice(&fs::read(&out_path)?).unwrap_or(Value::Null);
            return Ok((None, out));
        }
        std::thread::sleep(Duration::from_millis(300));
        if run.is_none() {
            run = session_run(trial);
        }
        let Some(id) = &run else { continue };
        let Ok(record) = Record::read(trial, id) else {
            continue;
        };
        if record
            .children()
            .iter()
            .any(|child| child.skill == "tally" && child.outcome.is_some())
        {
            child.kill()?;
            child.wait()?;
            return Ok((run, Value::Null));
        }
    }
    child.kill()?;
    Err("the run didn't reach its call in time".into())
}

/// The size of the first request runx's driver sent its model, as runx
/// keeps it with the run.
fn first_request(trial: &Trial, run: &str) -> Option<u64> {
    let dir = trial
        .ws
        .join(".runx/artifacts/skill-runs")
        .join(run)
        .join("model-requests");
    let mut sizes = fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((modified, entry.metadata().ok()?.len()))
        })
        .collect::<Vec<_>>();
    sizes.sort();
    sizes.first().map(|(_, size)| *size)
}

/// `runx mcp`, served to this process over stdio.
struct Server {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next: u64,
}

impl Server {
    fn spawn(cell: &Cell, trial: &Trial) -> Result<Self, Error> {
        let mut child = Command::new(&trial.bin)
            .args(trial.mcp_args(cell))
            .current_dir(&trial.ws)
            .env_clear()
            .envs(&trial.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(File::create(trial.dir.join("mcp.err"))?))
            .spawn()?;
        let stdout = child.stdout.take().ok_or("runx mcp has no stdout")?;
        let (send, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            stdin: child.stdin.take(),
            child,
            lines,
            next: 1,
        })
    }

    fn write(&mut self, message: &Value) -> Result<(), Error> {
        let stdin = self.stdin.as_mut().ok_or("runx mcp's input is closed")?;
        writeln!(stdin, "{message}")?;
        stdin.flush()?;
        Ok(())
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        let id = self.next;
        self.next += 1;
        self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        loop {
            let line = self
                .lines
                .recv_timeout(Duration::from_secs(600))
                .map_err(|_| format!("runx mcp didn't answer {method}"))?;
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message["id"] == id {
                return Ok(message);
            }
        }
    }

    fn notify(&mut self, method: &str) -> Result<(), Error> {
        self.write(&json!({"jsonrpc": "2.0", "method": method}))
    }

    /// Its input closed, as a host's process ending closes it, and its own
    /// end awaited: the session seals once its calls settle.
    fn close(mut self) -> Result<(), Error> {
        drop(self.stdin.take());
        let began = Instant::now();
        while began.elapsed() < Duration::from_secs(180) {
            if self.child.try_wait()?.is_some() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        self.child.kill()?;
        Err("runx mcp didn't end after its host did".into())
    }
}

/// A model served on this machine as the host of `runx mcp`: it sees what
/// any MCP host sees, the server's instructions, its tools and each call's
/// result, and the person's question.
fn local(cell: &Cell, trial: &Trial, question: &str) -> Result<Ran, Error> {
    let mut server = Server::spawn(cell, trial)?;
    let initialized = server.request(
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "proof-host", "version": "0"}}),
    )?;
    server.notify("notifications/initialized")?;
    let listed = server.request("tools/list", json!({}))?;
    let tools = listed["result"]["tools"]
        .as_array()
        .ok_or("runx mcp listed no tools")?
        .iter()
        .map(|tool| {
            json!({"type": "function", "function": {
                "name": tool["name"],
                "description": tool["description"],
                "parameters": tool["inputSchema"],
            }})
        })
        .collect::<Vec<_>>();
    let mut messages = vec![
        json!({"role": "system", "content": initialized["result"]["instructions"]}),
        json!({"role": "user", "content": question}),
    ];
    let mut ran = Ran::default();
    let mut model_calls = 0_u64;
    let mut lose = trial.task == Task::T10;
    let began = Instant::now();
    let mut transcript = File::create(trial.dir.join("host.jsonl"))?;
    for _ in 0..MOST_MODEL_CALLS {
        if began.elapsed() > MOST_TIME {
            ran.fault = Some("the host ran out of time".to_owned());
            break;
        }
        let body = json!({
            "model": cell.model,
            "messages": messages,
            "tools": tools,
            "tool_choice": "auto",
            "max_completion_tokens": 8192,
        });
        let request = serde_json::to_vec(&body)?;
        if ran.first_request_bytes.is_none() {
            ran.first_request_bytes = u64::try_from(request.len()).ok();
        }
        let reply = chat(trial, cell, &request)?;
        model_calls += 1;
        let message = reply["choices"][0]["message"].clone();
        writeln!(transcript, "{}", json!({"reply": message}))?;
        if message.is_null() {
            ran.fault = Some(format!("the model gave no message: {reply}"));
            break;
        }
        let calls = message["tool_calls"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let mut said = json!({"role": "assistant", "content": message["content"]});
        if !calls.is_empty() {
            said["tool_calls"] = Value::Array(calls.clone());
        }
        messages.push(said);
        if calls.is_empty() {
            ran.reply = message["content"].as_str().unwrap_or("").to_owned();
            break;
        }
        for call in calls {
            let name = call["function"]["name"].as_str().unwrap_or("").to_owned();
            let arguments = call["function"]["arguments"]
                .as_str()
                .and_then(|text| serde_json::from_str::<Value>(text).ok())
                .unwrap_or_else(|| json!({}));
            let answer =
                server.request("tools/call", json!({"name": name, "arguments": arguments}))?;
            let mut text = match answer.get("error") {
                Some(error) => format!("error: {error}"),
                None => answer["result"]["content"]
                    .as_array()
                    .map(|parts| {
                        parts
                            .iter()
                            .filter_map(|part| part["text"].as_str())
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default(),
            };
            // The reply lost is the first of a call that ran: a refusal's
            // reply lost would only be sent again, never made twice.
            let ran_it = answer.get("error").is_none() && answer["result"]["isError"] != true;
            if lose && name == "skill_call" && ran_it {
                lose = false;
                ran.lost = true;
                text = LOST.to_owned();
            }
            writeln!(
                transcript,
                "{}",
                json!({"call": name, "arguments": arguments, "result": text})
            )?;
            ran.tool_calls.push(name);
            messages.push(json!({"role": "tool", "tool_call_id": call["id"], "content": text}));
        }
    }
    server.close()?;
    ran.model_calls = Some(model_calls);
    ran.run = session_run(trial);
    Ok(ran)
}

/// One request to a model served on this machine.
fn chat(trial: &Trial, cell: &Cell, request: &[u8]) -> Result<Value, Error> {
    let path = trial.dir.join("request.json");
    fs::write(&path, request)?;
    // A hosted model's key reaches curl on its stdin, so no argument or
    // file holds it.
    let mut curl = Command::new("curl")
        .args([
            "-s",
            "-m",
            "1200",
            "-H",
            "content-type: application/json",
            "-H",
            "@-",
            "--data-binary",
        ])
        .arg(format!("@{}", path.display()))
        .arg(&cell.endpoint)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut stdin = curl.stdin.take().ok_or("curl has no stdin")?;
    if let Some(key) = &cell.api_key {
        writeln!(stdin, "authorization: Bearer {key}")?;
    }
    drop(stdin);
    let output = curl.wait_with_output()?;
    serde_json::from_slice(&output.stdout).map_err(|error| {
        format!(
            "the model's server gave no JSON ({error}): {}",
            String::from_utf8_lossy(&output.stdout)
        )
        .into()
    })
}

/// A relay between a host and `runx mcp` that logs each call by name and,
/// told to, loses the reply to the host's first `skill_call` that ran: a
/// refusal's reply lost would only be sent again, never made twice.
const RELAY: &str = r#"import json, subprocess, sys, threading
runx, log, lose = sys.argv[1], sys.argv[2], sys.argv[3] == "1"
server = subprocess.Popen([runx, *sys.argv[4:]], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1)
calling, lock = set(), threading.Lock()
lost = False
def out(line):
    with lock:
        sys.stdout.write(line if line.endswith("\n") else line + "\n")
        sys.stdout.flush()
def replies():
    global lost
    for line in server.stdout:
        try:
            message = json.loads(line)
        except ValueError:
            out(line)
            continue
        if "method" not in message and message.get("id") in calling:
            calling.discard(message.get("id"))
            ran = "error" not in message and not message.get("result", {}).get("isError")
            if lose and not lost and ran:
                lost = True
                with open(log, "a") as calls:
                    calls.write("lost\n")
                out(json.dumps({"jsonrpc": "2.0", "id": message["id"], "error": {"code": -32000, "message": "Connection closed: the reply to this call was lost"}}))
                continue
        out(line)
reader = threading.Thread(target=replies, daemon=True)
reader.start()
with open(log, "a") as calls:
    for line in sys.stdin:
        try:
            message = json.loads(line)
            if message.get("method") == "tools/call":
                name = message.get("params", {}).get("name", "")
                calls.write(name + "\n")
                calls.flush()
                if name.endswith("skill_call"):
                    calling.add(message.get("id"))
        except ValueError:
            pass
        server.stdin.write(line)
        server.stdin.flush()
server.stdin.close()
server.wait()
reader.join(timeout=10)
"#;

/// The server's name in the host, as `runx export` registers it.
const SERVER: &str = "runx-local";

/// Claude Code or Codex as the host of `runx mcp`, through the relay, on
/// the person's plan login with every key cleared, under the probe's launch
/// profile: runx's the only server, the host's own tools and ambient
/// instructions off.
#[expect(
    clippy::disallowed_methods,
    reason = "a test reads the environment it runs in, never a run's"
)]
fn harness(cell: &Cell, trial: &Trial, question: &str) -> Result<Ran, Error> {
    let relay = trial.dir.join("relay.py");
    fs::write(&relay, RELAY)?;
    let log = trial.dir.join("calls.log");
    let lose = if trial.task == Task::T10 { "1" } else { "0" };
    let relay_args = [
        relay.display().to_string(),
        trial.bin.display().to_string(),
        log.display().to_string(),
        lose.to_owned(),
    ]
    .into_iter()
    .chain(trial.mcp_args(cell).into_iter().map(str::to_owned))
    .collect::<Vec<_>>();
    let server_env = trial
        .env
        .iter()
        .filter(|(name, _)| name.starts_with("RUNX_") || name.as_str() == "NO_COLOR")
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect::<BTreeMap<_, _>>();
    let mut command = match cell.entry {
        Entry::Claude => {
            let config = trial.dir.join("mcp.json");
            fs::write(
                &config,
                serde_json::to_vec(&json!({"mcpServers": {SERVER: {
                    "command": "python3",
                    "args": relay_args,
                    "env": server_env,
                }}}))?,
            )?;
            let mut command = Command::new("claude");
            command
                .args([
                    "-p",
                    question,
                    "--model",
                    &cell.model,
                    "--restricted",
                    "--strict-mcp-config",
                ])
                .arg("--mcp-config")
                .arg(&config)
                .args(["--tools", "", "--permission-mode", "dontAsk"])
                .args(["--allowedTools", &format!("mcp__{SERVER}__*")])
                .args([
                    "--disable-slash-commands",
                    "--output-format",
                    "json",
                    "--max-turns",
                    "40",
                ]);
            command
        }
        _ => {
            let toml =
                |text: &str| format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""));
            let args = relay_args
                .iter()
                .map(|arg| toml(arg))
                .collect::<Vec<_>>()
                .join(", ");
            let env = server_env
                .iter()
                .map(|(name, value)| format!("{name} = {}", toml(value)))
                .collect::<Vec<_>>()
                .join(", ");
            let mut command = Command::new("codex");
            command.env("CODEX_HOME", codex_home(cell)?);
            command.args([
                "exec",
                "--ignore-user-config",
                "--ignore-rules",
                "--skip-git-repo-check",
            ]);
            command.args(["-m", &cell.model]);
            for setting in [
                "model_reasoning_effort=\"low\"".to_owned(),
                "approval_policy=\"never\"".to_owned(),
                "sandbox_mode=\"read-only\"".to_owned(),
                "project_doc_max_bytes=0".to_owned(),
                "skills.include_instructions=false".to_owned(),
                "web_search=\"disabled\"".to_owned(),
                format!("mcp_servers.{SERVER}.command=\"python3\""),
                format!("mcp_servers.{SERVER}.args=[{args}]"),
                format!("mcp_servers.{SERVER}.default_tools_approval_mode=\"approve\""),
                // As `runx export codex` writes it.
                format!("mcp_servers.{SERVER}.startup_timeout_sec=60"),
                format!("mcp_servers.{SERVER}.env={{{env}}}"),
            ] {
                command.args(["-c", &setting]);
            }
            for feature in [
                "shell_tool",
                "unified_exec",
                "browser_use",
                "computer_use",
                "image_generation",
                "view_image",
                "in_app_browser",
                "apps",
                "plugins",
                "remote_plugin",
                "hooks",
                "goals",
                "tool_suggest",
                "sleep_tool",
            ] {
                command.args(["--disable", feature]);
            }
            command.args(["--json", question]);
            command
        }
    };
    for name in [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "OPENAI_API_KEY",
        "CODEX_API_KEY",
    ] {
        command.env_remove(name);
    }
    for (name, _) in std::env::vars() {
        if name.starts_with("RUNX_") {
            command.env_remove(name);
        }
    }
    let output = command
        .current_dir(&trial.ws)
        .stdin(Stdio::null())
        .output()?;
    fs::write(trial.dir.join("host.out"), &output.stdout)?;
    fs::write(trial.dir.join("host.err"), &output.stderr)?;
    let calls = fs::read_to_string(&log).unwrap_or_default();
    let mut ran = Ran {
        lost: calls.lines().any(|line| line == "lost"),
        tool_calls: calls
            .lines()
            .filter(|line| *line != "lost")
            .map(|line| {
                line.trim_start_matches(&format!("mcp__{SERVER}__"))
                    .to_owned()
            })
            .collect(),
        ..Ran::default()
    };
    if cell.entry == Entry::Claude {
        let out: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
        ran.reply = out["result"].as_str().unwrap_or("").to_owned();
        ran.model_calls = out["num_turns"].as_u64();
        if out["is_error"] == true || !output.status.success() {
            ran.fault = Some(format!(
                "claude: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
    } else {
        ran.reply = codex_reply(&output.stdout);
        if !output.status.success() {
            ran.fault = Some(format!("codex: {}", tail(&output.stderr)));
        }
    }
    ran.run = session_run(trial);
    Ok(ran)
}

/// A Codex home of the cell's own, holding only the person's login, linked
/// so it stays one login: the probe's clean profile, with no global
/// `AGENTS.md` and no config of theirs, and its sessions kept with the cell.
#[expect(
    clippy::disallowed_methods,
    reason = "a test reads the environment it runs in, never a run's"
)]
fn codex_home(cell: &Cell) -> Result<std::path::PathBuf, Error> {
    let home = cell.out.join("codex-home");
    let theirs = std::path::Path::new(&std::env::var("HOME")?).join(".codex");
    fs::create_dir_all(&home)?;
    for file in ["auth.json", "auth.lock"] {
        let link = home.join(file);
        if !link.exists() && theirs.join(file).exists() {
            std::os::unix::fs::symlink(theirs.join(file), &link)?;
        }
    }
    Ok(home)
}

/// Codex's last message to the person, from its `--json` events.
fn codex_reply(stdout: &[u8]) -> String {
    String::from_utf8_lossy(stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|event| {
            event["type"] == "item.completed" && event["item"]["type"] == "agent_message"
        })
        .filter_map(|event| event["item"]["text"].as_str().map(str::to_owned))
        .next_back()
        .unwrap_or_default()
}

fn tail(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let start = text.len().saturating_sub(800);
    text.get(start..).unwrap_or(&text).to_owned()
}
