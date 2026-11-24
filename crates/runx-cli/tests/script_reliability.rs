use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn write_skill(root: &Path, profile: &str, module: &str) -> TestResult {
    let skill = root.join("script");
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: script-reliability\ndescription: JavaScript lifecycle fixture.\n---\n# JavaScript lifecycle fixture\n",
    )?;
    fs::write(skill.join("run.yaml"), profile)?;
    fs::write(skill.join("main.mjs"), module)?;
    Ok(())
}

fn run(root: &Path, id: &str) -> Command {
    let mut command = crate::support::unsigned_runx_command_at(root);
    command
        .arg("skill")
        .arg(root.join("script"))
        .args(["--run-id", id, "--json"]);
    command
}

fn completed(output: &Output) -> TestResult<Value> {
    let value: Value = serde_json::from_slice(&output.stdout)?;
    assert!(output.status.success(), "{value}");
    assert_eq!(value["outcome"], "completed", "{value}");
    Ok(value["result"].clone())
}

#[test]
fn each_replayed_continuation_gets_its_own_cpu_budget() -> TestResult {
    let root = crate::support::temp_root("script-reliability-replay");
    write_skill(
        &root,
        r#"minimum_runx: 0.12.0
methods:
  collect:
    steps:
      - id: collect
        script: {module: main.mjs}
        max_calls: 6
        calls: {tools: [data.digest]}
        outputs: {sum: {type: integer}}
"#,
        r#"function work(seed) {
  for (let index = 0; index < 1000; index++) seed = Math.imul(seed ^ index, 16777619);
  return seed;
}
export default async function (ctx) {
  let sum = 1;
  for (let batch = 0; batch < 6; batch++) {
    await ctx.tool("data.digest", {value: batch});
    for (let index = 0; index < 300; index++) sum = work(sum);
  }
  return {sum};
}
"#,
    )?;
    let interrupted = run(&root, "recover")
        .env("RUNX_CRASH_AT", "before_admission@collect/5")
        .output()?;
    assert!(!interrupted.status.success());
    assert!(interrupted.stdout.is_empty());
    let recovered = completed(&run(&root, "recover").output()?)?;
    assert_eq!(recovered["sum"], 627018945);
    Ok(())
}

#[test]
fn nested_scripts_make_progress_beyond_the_worker_pool_size() -> TestResult {
    let root = crate::support::temp_root("script-reliability-nested");
    let mut profile = String::from("minimum_runx: 0.12.0\ndefault_method: stage-1\nmethods:\n");
    for stage in 1..=7 {
        let call = if stage == 7 {
            "        inputs: {next: ''}\n".to_owned()
        } else {
            let child = format!(".#stage-{}", stage + 1);
            format!("        calls: {{skills: ['{child}']}}\n        inputs: {{next: '{child}'}}\n")
        };
        profile.push_str(&format!(
            "  stage-{stage}:\n    steps:\n      - id: work\n        script: {{module: main.mjs}}\n        max_calls: 1\n{call}        outputs: {{depth: {{type: integer}}}}\n"
        ));
    }
    write_skill(
        &root,
        &profile,
        r#"export default async function (ctx, {next}) {
  if (!next) return {depth: 1};
  const child = await ctx.skill(next, {});
  return {depth: child.depth + 1};
}
"#,
    )?;
    let result = completed(&run(&root, "nested").output()?)?;
    assert_eq!(result["depth"], 7);
    Ok(())
}

#[test]
fn an_ended_replay_releases_its_worker_before_draining_a_child() -> TestResult {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    use runx_contracts::{RunEventFact, RunOutcome, RunRead};

    let root = crate::support::temp_root("script-reliability-ended-replay");
    let mut profile = String::from("minimum_runx: 0.12.0\ndefault_method: stage-1\nmethods:\n");
    for stage in 1..=3 {
        let child = format!(".#stage-{}", stage + 1);
        profile.push_str(&format!(
            "  stage-{stage}:\n    steps:\n      - id: work\n        script: {{module: main.mjs, export: outer}}\n        max_calls: 1\n        calls: {{skills: ['{child}']}}\n        inputs: {{next: '{child}'}}\n        outputs: {{done: {{type: boolean}}}}\n"
        ));
    }
    profile.push_str(
        r#"  stage-4:
    steps:
      - id: work
        script: {module: main.mjs, export: inner}
        max_calls: 2
        calls:
          tools: [data.digest]
          skills: ['.#leaf']
        outputs: {done: {type: boolean}}
  leaf:
    steps:
      - id: leaf
        tool: {module: main.mjs, export: leaf}
        outputs: {done: {type: boolean}}
"#,
    );
    write_skill(
        &root,
        &profile,
        r#"export async function outer(ctx, {next}) {
  return await ctx.skill(next, {});
}
export async function inner(ctx) {
  await Promise.all([
    ctx.tool("data.digest", {value: {}, encoding: "utf8_text"}),
    ctx.skill(".#leaf", {}),
  ]);
  return {done: true};
}
export function leaf() {
  return {done: true};
}
"#,
    )?;
    let interrupted = run(&root, "ended-replay")
        .env(
            "RUNX_CRASH_AT",
            "after_execution@work/0/work/0/work/0/work/1#leaf",
        )
        .output()?;
    assert!(
        !interrupted.status.success() && interrupted.stdout.is_empty(),
        "fixture did not stop with its child open: {}",
        String::from_utf8_lossy(&interrupted.stdout)
    );
    let child_events = || -> TestResult<Vec<RunEventFact>> {
        let output = crate::support::unsigned_runx_command_at(&root)
            .args(["history", "ended-replay", "--json"])
            .output()?;
        assert!(output.status.success(), "{output:?}");
        let history: RunRead = serde_json::from_slice(&output.stdout)?;
        assert!(!history.more, "expected a single page of run history");
        Ok(history
            .events
            .into_iter()
            .filter(|event| event.stream.as_str() == "ended-replay/work/0/work/0/work/0/work/1")
            .map(|event| event.event)
            .collect())
    };
    let open = child_events()?;
    assert!(
        matches!(open.as_slice(), [RunEventFact::ChildStarted { .. }]),
        "{open:?}",
    );
    let mut recovering = run(&root, "ended-replay")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(15);
    while recovering.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            recovering.kill()?;
            recovering.wait()?;
            return Err("the ended replay did not let its JavaScript child finish".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = recovering.wait_with_output()?;
    let sealed: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(sealed["status"], "sealed", "{sealed}");
    assert_eq!(sealed["outcome"], "failed", "{sealed}");
    assert_eq!(
        sealed["error"]["message"],
        "utf8_text encoding requires a string value (data.digest, at work/0/work/0/work/0/work/0).",
        "{sealed}",
    );
    let child = child_events()?;
    assert!(
        matches!(
            child.last(),
            Some(RunEventFact::Sealed {
                outcome: RunOutcome::Completed,
                ..
            })
        ),
        "{child:?}",
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn graceful_stop_of_an_active_script_leaves_the_run_open() -> TestResult {
    let root = crate::support::temp_root("script-reliability-stop");
    write_skill(
        &root,
        r#"minimum_runx: 0.12.0
methods:
  collect:
    steps:
      - id: collect
        script: {module: main.mjs, cpu_seconds: 30}
        max_calls: 1
        calls: {tools: [fs.write]}
        outputs: {completed: {type: boolean}}
"#,
        r#"function work() {
  for (let index = 0; index < 1000; index++) {}
}
export default async function (ctx) {
  await ctx.tool("fs.write", {path: "worker-started.txt", contents: "ready"});
  for (;;) work();
}
"#,
    )?;
    let stopped = stop_after(&mut run(&root, "stop"), &root.join("worker-started.txt"))?;
    let stopped: Value = serde_json::from_slice(&stopped.stdout)?;
    assert!(
        stopped["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("step collect")),
        "{stopped}"
    );
    let history = crate::support::unsigned_runx_command_at(&root)
        .args(["history", "stop", "--json"])
        .output()?;
    assert!(history.status.success());
    let history: Value = serde_json::from_slice(&history.stdout)?;
    assert_ne!(history["run"]["state"], "sealed", "{history}");
    Ok(())
}

#[cfg(unix)]
#[test]
fn graceful_stop_reaches_a_worker_that_stopped_reading_requests() -> TestResult {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;

    use runx_contracts::javascript_worker::{
        MAX_FRAME_BYTES, PROTOCOL_VERSION, WorkerRequest, write_frame,
    };

    let root = crate::support::temp_root("script-reliability-pipe");
    write_skill(
        &root,
        r#"minimum_runx: 0.12.0
methods:
  compute:
    inputs: {data: {type: string}}
    steps:
      - id: compute
        tool: {module: main.mjs}
        inputs: {data: $input.data}
        outputs: {size: {type: integer}}
"#,
        "export default ({data}) => ({size: data.length});",
    )?;
    let built_worker = Path::new(env!("CARGO_BIN_EXE_runx")).with_file_name("runx-js-worker");
    let mut worker = Command::new(built_worker)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    write_frame(
        &mut worker.stdin.take().ok_or("worker stdin not piped")?,
        &WorkerRequest::Hello {
            protocol_version: PROTOCOL_VERSION,
        },
        MAX_FRAME_BYTES,
    )?;
    let ready = worker.wait_with_output()?;
    assert!(ready.status.success());
    fs::write(root.join("ready"), ready.stdout)?;

    let marker = root.join("request-started");
    let worker = root.join("stalled-worker");
    fs::write(
        &worker,
        format!(
            "#!/bin/sh\n/bin/cat '{}'\n/bin/dd bs=1 count=4096 of=/dev/null 2>/dev/null\nprintf started > '{}'\nexec /bin/sleep 120\n",
            root.join("ready").display(),
            marker.display()
        ),
    )?;
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o755))?;
    let inputs = root.join("inputs.json");
    fs::write(
        &inputs,
        serde_json::json!({ "data": "x".repeat(900_000) }).to_string(),
    )?;
    stop_after(
        run(&root, "stop-pipe")
            .env("RUNX_JS_WORKER_PATH", worker)
            .args(["--inputs", "inputs.json"]),
        &marker,
    )
    .map(|_| ())
}

#[test]
fn waits_past_the_call_limit_never_enter_the_record() -> TestResult {
    let root = crate::support::temp_root("script-reliability-call-limit");
    write_skill(
        &root,
        r#"minimum_runx: 0.12.0
methods:
  collect:
    steps:
      - id: collect
        script: {module: main.mjs}
        max_calls: 1
        outputs: {completed: {type: boolean}}
"#,
        r#"export default async function (ctx) {
  const until = ctx.now() + 60_000;
  await Promise.all([ctx.wait({until}), ctx.wait({until})]);
  return {completed: true};
}
"#,
    )?;
    let output = run(&root, "call-limit").output()?;
    let failed: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(failed["outcome"], "failed", "{failed}");
    let history = crate::support::unsigned_runx_command_at(&root)
        .args(["history", "call-limit", "--json"])
        .output()?;
    assert!(history.status.success());
    let history: Value = serde_json::from_slice(&history.stdout)?;
    assert!(
        history["events"]
            .as_array()
            .ok_or("run history has no events")?
            .iter()
            .all(|event| event["event"]["kind"] != "call"),
        "{history}"
    );
    Ok(())
}

#[cfg(unix)]
fn stop_after(command: &mut Command, marker: &Path) -> TestResult<Output> {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let pid = rustix::process::Pid::from_raw(i32::try_from(child.id())?).ok_or("invalid pid")?;
    let started = Instant::now() + Duration::from_secs(10);
    loop {
        if marker.is_file() {
            break;
        }
        if child.try_wait()?.is_some() || Instant::now() >= started {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::INT);
            let output = child.wait_with_output()?;
            return Err(format!(
                "script did not reach {}: {}\n{}",
                marker.display(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            )
            .into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    rustix::process::kill_process(pid, rustix::process::Signal::TERM)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            rustix::process::kill_process(pid, rustix::process::Signal::INT)?;
            child.wait()?;
            return Err("graceful stop left the worker running".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output()?;
    assert_eq!(
        output.status.code(),
        Some(143),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    Ok(output)
}
