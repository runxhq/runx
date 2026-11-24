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

fn history(root: &Path, id: &str, after: Option<&str>) -> TestResult<runx_contracts::RunRead> {
    let mut command = crate::support::unsigned_runx_command_at(root);
    command.args(["history", id, "--json"]);
    if let Some(cursor) = after {
        command.args(["--after", cursor]);
    }
    let output = command.output()?;
    assert!(output.status.success(), "{output:?}");
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn clock_events(root: &Path) -> TestResult<Vec<Value>> {
    let db = rusqlite::Connection::open_with_flags(
        root.join(".runx/kernel-v2.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let mut clock = db.prepare(
        "SELECT data FROM kernel_events WHERE stream = 'run' AND event_type = 'clock' ORDER BY sequence",
    )?;
    let rows = clock.query_map([], |row| row.get::<_, Vec<u8>>(0))?;
    rows.map(|row| Ok(serde_json::from_slice(&row?)?)).collect()
}

#[test]
fn an_interrupted_clock_heavy_run_replays_its_reads_as_ranges() -> TestResult {
    use runx_contracts::RunEventFact;

    let root = crate::support::temp_root("script-reliability-clock-replay");
    write_skill(
        &root,
        r#"minimum_runx: 0.12.0
methods:
  collect:
    steps:
      - id: collect
        script: {module: main.mjs}
        max_calls: 2
        calls: {tools: [data.digest]}
        outputs: {started: {type: integer}, later: {type: integer}}
"#,
        r#"export default async function (ctx) {
  const started = ctx.now();
  await ctx.tool("data.digest", {value: "first"});
  const later = ctx.now();
  for (let read = 1; read < 2500; read++) {
    if (ctx.now() !== later) throw new Error("time changed within one exchange");
  }
  await ctx.tool("data.digest", {value: later});
  return {started, later};
}
"#,
    )?;
    let stopped = run(&root, "clock-replay")
        .env("RUNX_CRASH_AT", "before_admission@collect/2502")
        .output()?;
    assert!(
        !stopped.status.success() && stopped.stdout.is_empty(),
        "{stopped:?}"
    );
    // The record keeps each read as it always has.
    let clock = clock_events(&root)?;
    assert_eq!(clock.len(), 2501);
    assert!(
        clock
            .iter()
            .map(|read| read["index"].as_u64())
            .eq(std::iter::once(Some(0)).chain((2..2502).map(Some)))
    );
    assert!(
        clock[2..]
            .iter()
            .all(|read| read["millis"] == clock[1]["millis"])
    );

    let mut after = None;
    let mut readings = Vec::new();
    for _ in 0..8 {
        let page = history(&root, "clock-replay", after.as_deref())?;
        assert!(page.events.len() <= 500);
        readings.extend(
            page.events
                .into_iter()
                .filter_map(|record| match record.event {
                    RunEventFact::Clock { index, millis, .. } => Some((index, millis)),
                    _ => None,
                }),
        );
        if !page.more {
            break;
        }
        after = Some(page.cursor.to_string());
    }
    let started = clock[0]["millis"].as_i64().ok_or("missing first time")?;
    let later = clock[1]["millis"].as_i64().ok_or("missing second time")?;
    assert!(
        readings
            .into_iter()
            .eq(std::iter::once((0, started)).chain((2..2502).map(|index| (index, later))))
    );
    let counts = root.join("recover-counts.json");
    let result = completed(
        &run(&root, "clock-replay")
            .env("RUNX_PERF_COUNTS_PATH", &counts)
            .output()?,
    )?;
    assert_eq!(result["started"], started);
    assert_eq!(result["later"], later);
    assert_eq!(clock_events(&root)?, clock);
    // Four settlements reach the script: the record's 2,501 reads as two
    // ranges in the replay's pass, the first call's in a settle request,
    // and then the second call's, made fresh.
    let counts: Value = serde_json::from_slice(&fs::read(counts)?)?;
    assert_eq!(counts["script_settlements_delivered"], 4, "{counts}");
    Ok(())
}

#[test]
fn a_clock_limit_cannot_be_caught_to_make_more_calls() -> TestResult {
    // The same script reaches its limit alike when it runs through and when
    // a crash after its first call rebuilds it from the record.
    let ending = |crash: Option<&str>| -> TestResult<(Value, usize, u32)> {
        let root = crate::support::temp_root("script-reliability-clock-limit");
        write_skill(
            &root,
            r#"minimum_runx: 0.12.0
methods:
  collect:
    steps:
      - id: collect
        script: {module: main.mjs}
        max_calls: 2
        calls: {tools: [data.digest]}
        outputs: {done: {type: boolean}}
"#,
            r#"export default async function (ctx) {
  for (let read = 0; read < 6000; read++) ctx.now();
  await ctx.tool("data.digest", {value: "first"});
  try {
    for (let read = 0; read < 4001; read++) ctx.now();
  } catch {
    await ctx.tool("data.digest", {value: "must not run"});
  }
  return {done: true};
}
"#,
        )?;
        if let Some(crash) = crash {
            let stopped = run(&root, "clock-limit")
                .env("RUNX_CRASH_AT", crash)
                .output()?;
            assert!(
                !stopped.status.success() && stopped.stdout.is_empty(),
                "{stopped:?}"
            );
            assert_eq!(clock_events(&root)?.len(), 6000);
        }
        let ended = run(&root, "clock-limit").output()?;
        let result: Value = serde_json::from_slice(&ended.stdout)?;
        assert_eq!(result["outcome"], "failed", "{result}");
        let db = rusqlite::Connection::open_with_flags(
            root.join(".runx/kernel-v2.sqlite"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let calls: u32 = db.query_row(
            "SELECT count(DISTINCT json_extract(data, '$.index')) FROM kernel_events WHERE event_type = 'call'",
            [],
            |row| row.get(0),
        )?;
        Ok((
            result["error"]["message"].clone(),
            clock_events(&root)?.len(),
            calls,
        ))
    };
    let (message, reads, calls) = ending(None)?;
    assert!(
        message
            .as_str()
            .is_some_and(|message| message.contains("10000 clock reads")),
        "{message}"
    );
    // Every read up to the limit is recorded, and the call attempted after
    // the throw was caught never is.
    assert_eq!((reads, calls), (10_000, 1));
    assert_eq!(
        ending(Some("after_execution@collect/6000"))?,
        (message, reads, calls)
    );
    Ok(())
}

#[test]
fn parked_scripts_replay_only_when_more_javascript_needs_a_slot() -> TestResult {
    use std::collections::BTreeMap;

    use runx_contracts::{CallTarget, RunCallOutcome, RunEventFact};

    let root = crate::support::temp_root("script-reliability-pool-pressure");
    write_skill(
        &root,
        r#"minimum_runx: 0.12.0
default_method: collect
methods:
  collect:
    steps:
      - id: collect
        script: {module: main.mjs, export: collect}
        max_calls: 4
        concurrency: 4
        calls: {skills: ['.#child']}
        outputs: {count: {type: integer}}
  child:
    part: true
    inputs: {ordinal: {type: integer}}
    steps:
      - id: child
        script: {module: main.mjs, export: child}
        inputs: {ordinal: $input.ordinal}
        max_calls: 16
        calls: {tools: [data.digest]}
        outputs: {count: {type: integer}}
"#,
        r#"export async function collect(ctx) {
  const results = await Promise.all([0, 1, 2, 3].map(ordinal => ctx.skill(".#child", {ordinal})));
  return {count: results.reduce((total, result) => total + result.count, 0)};
}
export async function child(ctx, {ordinal}) {
  for (let index = 0; index < 16; index++) await ctx.tool("data.digest", {value: {ordinal, index}});
  return {count: 16};
}
"#,
    )?;
    let execute = |branches: u32| -> TestResult<_> {
        let id = format!("branches-{branches}");
        let counts = root.join(format!("{id}.json"));
        let output = run(&root, &id)
            .env("RUNX_MAX_CONCURRENCY", branches.to_string())
            .env("RUNX_PERF_COUNTS_PATH", &counts)
            .output()?;
        assert_eq!(completed(&output)?["count"], 64);
        let record = history(&root, &id, None)?;
        assert!(!record.more);
        let mut calls = BTreeMap::new();
        for entry in record.events {
            if let RunEventFact::Call {
                index,
                target: CallTarget::Tool { tool },
                input_digest,
                outcome,
                ..
            } = entry.event
                && tool.as_str() == "data.digest"
                && matches!(
                    *outcome,
                    RunCallOutcome::Completed {
                        succeeded: true,
                        ..
                    }
                )
            {
                let address = entry
                    .stream
                    .as_str()
                    .strip_prefix(&id)
                    .ok_or("bad call address")?;
                assert!(
                    calls
                        .insert((address.to_owned(), index), input_digest)
                        .is_none()
                );
            }
        }
        assert_eq!(calls.len(), 64);
        let counts: Value = serde_json::from_slice(&fs::read(counts)?)?;
        Ok((counts, calls))
    };
    let (sequential, calls) = execute(1_u32)?;
    let (parallel, concurrent_calls) = execute(4_u32)?;
    assert_eq!(calls, concurrent_calls);
    assert_eq!(sequential["script_passes"], 5, "{sequential}");
    assert!(
        matches!(parallel["script_passes"].as_u64(), Some(5 | 6)),
        "{parallel}"
    );
    assert_eq!(parallel["script_settlements_delivered"], 68, "{parallel}");
    Ok(())
}

#[test]
fn each_replayed_continuation_gets_its_own_cpu_budget() -> TestResult {
    // Each continuation spends about a fifth of the budget, so a busy
    // machine leaves it room, and the nine the recovery replays spend more
    // than one budget between them.
    let root = crate::support::temp_root("script-reliability-replay");
    write_skill(
        &root,
        r#"minimum_runx: 0.12.0
methods:
  collect:
    steps:
      - id: collect
        script: {module: main.mjs, cpu_seconds: 1}
        max_calls: 10
        calls: {tools: [data.digest]}
        outputs: {sum: {type: integer}}
"#,
        r#"function work(seed) {
  for (let index = 0; index < 1000; index++) seed = Math.imul(seed ^ index, 16777619);
  return seed;
}
export default async function (ctx) {
  let sum = 1;
  for (let batch = 0; batch < 10; batch++) {
    await ctx.tool("data.digest", {value: batch});
    for (let index = 0; index < 60; index++) sum = work(sum);
  }
  return {sum};
}
"#,
    )?;
    let interrupted = run(&root, "recover")
        .env("RUNX_CRASH_AT", "before_admission@collect/9")
        .output()?;
    assert!(!interrupted.status.success());
    assert!(interrupted.stdout.is_empty());
    let recovered = completed(&run(&root, "recover").output()?)?;
    assert_eq!(recovered["sum"], -672906175);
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
