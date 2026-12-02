#![allow(clippy::expect_used)]

use std::collections::BTreeMap;
#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::path::Path;
use std::sync::{Arc, Barrier};
use std::thread;

use runx_contracts::javascript_worker::InvocationLimits;
use runx_contracts::javascript_worker::MAX_STDERR_BYTES;

use super::process::BoundedStderr;
#[cfg(unix)]
use super::process::{worker_binary_name, worker_candidates};
use super::{JavaScriptWorkerSupervisor, WorkerInvocation, WorkerInvocationResult};

#[cfg(unix)]
#[test]
fn worker_candidates_include_the_real_binary_directory_for_a_dev_symlink() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().expect("temporary worker layout");
    let target_dir = temp.path().join("target/debug");
    let link_dir = temp.path().join("bin");
    fs::create_dir_all(&target_dir).expect("target directory");
    fs::create_dir_all(&link_dir).expect("link directory");

    let runx = target_dir.join("runx");
    let worker = target_dir.join(worker_binary_name());
    fs::write(&runx, b"runx").expect("runx binary fixture");
    fs::write(&worker, b"worker").expect("worker binary fixture");
    let link = link_dir.join("runx");
    symlink(&runx, &link).expect("runx dev symlink");

    let canonical_worker = fs::canonicalize(worker).expect("canonical worker fixture");
    assert!(worker_candidates(&link, worker_binary_name()).contains(&canonical_worker));
}

#[test]
fn bounded_stderr_never_retains_more_than_the_protocol_limit() {
    let mut capture = BoundedStderr::default();
    capture.push(&vec![b'x'; MAX_STDERR_BYTES + 10]);
    assert_eq!(capture.bytes.len(), MAX_STDERR_BYTES);
    assert!(capture.truncated);
}

#[test]
fn supervisors_own_independent_session_state() {
    let first = JavaScriptWorkerSupervisor::new(1);
    let second = JavaScriptWorkerSupervisor::new(1);
    assert_eq!(first.spawn_count(), 0);
    assert_eq!(second.spawn_count(), 0);
}

#[test]
fn concurrently_started_workers_close_while_their_siblings_stay_alive()
-> Result<(), Box<dyn std::error::Error>> {
    use super::session::{WorkerLaunchPlan, WorkerSession};

    let plan = WorkerLaunchPlan::prepare(
        None,
        runx_contracts::javascript_worker::frame_bytes(
            runx_contracts::javascript_worker::DEFAULT_IO_BYTES,
        ),
    )?;
    for _ in 0..32 {
        let barrier = Barrier::new(4);
        let mut sessions = thread::scope(|scope| {
            let starts = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        WorkerSession::start(&plan)
                    })
                })
                .collect::<Vec<_>>();
            starts
                .into_iter()
                .map(|start| start.join().expect("worker startup thread"))
                .collect::<Result<Vec<_>, _>>()
        })?;
        // Each session closes while its siblings still run: its reader sees
        // its own worker's pipes close, which no sibling holds open. A
        // session whose close waited on a live sibling would never be joined.
        while let Some(session) = sessions.pop() {
            thread::spawn(move || drop(session))
                .join()
                .expect("worker shutdown thread");
        }
    }
    Ok(())
}

#[test]
fn pooled_worker_never_reuses_a_session_for_a_different_runtime_path()
-> Result<(), Box<dyn std::error::Error>> {
    let supervisor = JavaScriptWorkerSupervisor::new(1);
    supervisor.invoke(invocation(
        "export default () => ({ ready: true });",
        InvocationLimits::default().cpu_milliseconds,
    ))?;
    let missing = tempfile::tempdir()?.path().join("missing-worker");
    let mut changed = invocation(
        "export default () => ({ should_not_run: true });",
        InvocationLimits::default().cpu_milliseconds,
    );
    changed.worker_path = Some(missing.to_string_lossy().into_owned());

    let error = supervisor
        .invoke(changed)
        .err()
        .ok_or("a different worker path unexpectedly reused the pooled process")?;
    assert!(
        error
            .to_string()
            .contains("cannot mix runtime worker paths")
    );
    Ok(())
}

#[test]
fn only_a_drained_script_output_returns_its_worker_to_the_pool()
-> Result<(), Box<dyn std::error::Error>> {
    use super::{ScriptEnding, ScriptPassInvocation};

    let supervisor = JavaScriptWorkerSupervisor::new(1);
    for drained in [false, true] {
        let (mut script, result) = supervisor.start_script(ScriptPassInvocation {
            entry_module: "main.mjs".to_owned(),
            export_name: "default".to_owned(),
            modules: BTreeMap::from([(
                "main.mjs".to_owned(),
                "export default () => 'text';".to_owned(),
            )]),
            inputs: serde_json::json!({}),
            references: Vec::new(),
            worker_path: None,
            limits: InvocationLimits {
                output_bytes: 1,
                ..InvocationLimits::default()
            },
            max_calls: 1,
            settled: Vec::new(),
            now: 0,
            context: serde_json::Value::Null,
        })?;
        assert!(matches!(
            result,
            WorkerInvocationResult::Passed {
                ending: ScriptEnding::ReturnedInParts { size_bytes: 6 },
                ..
            }
        ));
        if drained {
            assert_eq!(script.output_part(0)?, "\"text\"");
            script.output_drained();
        }
    }
    supervisor.invoke(invocation(
        "export default () => ({ ready: true });",
        InvocationLimits::default().cpu_milliseconds,
    ))?;
    assert_eq!(supervisor.spawn_count(), 2);
    Ok(())
}

/// The real worker returns before the first idle check. Its entire invocation
/// must still be charged against the CPU budget at the response boundary.
#[cfg(target_os = "macos")]
#[test]
fn a_reply_before_the_first_sample_still_spends_the_workers_cpu_budget()
-> Result<(), Box<dyn std::error::Error>> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    const INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);
    struct LongInterval(Arc<AtomicUsize>);
    impl super::watch::Clock for LongInterval {
        fn now(&self) -> std::time::Instant {
            std::time::Instant::now()
        }

        fn sample_interval(&self) -> std::time::Duration {
            self.0.fetch_add(1, Ordering::Relaxed);
            INTERVAL
        }
    }
    let samples = Arc::new(AtomicUsize::new(0));
    let supervisor =
        JavaScriptWorkerSupervisor::with_clock(1, Box::new(LongInterval(samples.clone())));
    let started = std::time::Instant::now();
    let completed = supervisor.invoke(invocation(
        "export default () => { let sum = 0; for (let i = 0; i < 900000; ++i) sum += i; return { sum }; };",
        Some(1),
    ))?;
    assert!(matches!(
        completed.result,
        WorkerInvocationResult::Failure { code: runx_contracts::javascript_worker::WorkerFailureCode::ResourceLimit, ref message, fate: runx_contracts::javascript_worker::WorkerFate::Discard, .. }
        if message.contains("exceeded its 1 ms CPU time limit")
    ));
    assert!(
        started.elapsed() < INTERVAL,
        "the first receive wait timed out"
    );
    assert_eq!(
        samples.load(Ordering::Relaxed),
        1,
        "the worker replied before the first timeout"
    );
    Ok(())
}

#[cfg(windows)]
#[test]
fn the_windows_cpu_clock_requires_a_queryable_process() {
    use super::watch::CpuClock;

    assert!(CpuClock::of(std::process::id()).spent().is_some());
    assert_eq!(CpuClock::of(0).spent(), None);
}

#[test]
fn a_worker_past_its_cpu_time_does_not_fail_a_healthy_sibling()
-> Result<(), Box<dyn std::error::Error>> {
    let supervisor = Arc::new(JavaScriptWorkerSupervisor::new(2));
    let barrier = Arc::new(Barrier::new(3));
    let slow = invoke_at(
        &supervisor,
        &barrier,
        invocation(
            "export default () => { let value = 0; for (let index = 0; index < 9000000; index += 1) value = (value + index) % 1000003; return { value }; };",
            Some(1),
        ),
    );
    let healthy = invoke_at(
        &supervisor,
        &barrier,
        invocation(
            "export default () => { let value = 0; for (let index = 0; index < 100000; index += 1) value = (value + index) % 1000003; return { healthy: true }; };",
            InvocationLimits::default().cpu_milliseconds,
        ),
    );
    barrier.wait();

    let slow = slow
        .join()
        .map_err(|_| "slow JavaScript invocation thread panicked")??;
    assert!(
        matches!(
            slow.result,
            WorkerInvocationResult::Failure {
                ref message,
                fate: runx_contracts::javascript_worker::WorkerFate::Discard,
                ..
            } if message.contains("exceeded its 1 ms CPU time limit")
        ),
        "an invocation past its CPU time is a typed CPU-limit failure"
    );
    let healthy = healthy
        .join()
        .map_err(|_| "healthy JavaScript invocation thread panicked")??;
    assert!(matches!(
        healthy.result,
        WorkerInvocationResult::Success(ref output)
            if output == &serde_json::json!({"healthy": true})
    ));
    assert_eq!(supervisor.spawn_count(), 2);
    assert_eq!(supervisor.peak_in_flight(), 2);

    let barrier = Arc::new(Barrier::new(3));
    let recovered = (0..2)
        .map(|_| {
            invoke_at(
                &supervisor,
                &barrier,
                invocation(
                    "export default () => { let value = 0; for (let index = 0; index < 100000; index += 1) value = (value + index) % 1000003; return { recovered: true }; };",
                    InvocationLimits::default().cpu_milliseconds,
                ),
            )
        })
        .collect::<Vec<_>>();
    barrier.wait();
    for invocation in recovered {
        let outcome = invocation
            .join()
            .map_err(|_| "recovery JavaScript invocation thread panicked")??;
        assert!(matches!(
            outcome.result,
            WorkerInvocationResult::Success(ref output)
                if output == &serde_json::json!({"recovered": true})
        ));
    }
    assert_eq!(supervisor.spawn_count(), 3);
    Ok(())
}

/// Run `invocation` on its own thread, arriving at `barrier` once it holds a
/// worker, or at once when it couldn't get one. So a worker that can't start
/// fails the test with its own error, rather than leaving the barrier waiting
/// for a thread that will never arrive.
fn invoke_at(
    supervisor: &Arc<JavaScriptWorkerSupervisor>,
    barrier: &Arc<Barrier>,
    invocation: WorkerInvocation,
) -> thread::JoinHandle<Result<super::WorkerInvocationOutcome, crate::RuntimeError>> {
    let supervisor = Arc::clone(supervisor);
    let barrier = Arc::clone(barrier);
    thread::spawn(move || {
        let mut arrived = false;
        let outcome = supervisor.invoke_after_acquire(invocation, || {
            arrived = true;
            barrier.wait();
        });
        if !arrived {
            barrier.wait();
        }
        outcome
    })
}

fn invocation(source: &str, cpu_milliseconds: Option<u64>) -> WorkerInvocation {
    WorkerInvocation {
        entry_module: "main.mjs".to_owned(),
        export_name: "default".to_owned(),
        modules: BTreeMap::from([("main.mjs".to_owned(), source.to_owned())]),
        inputs: serde_json::json!({}),
        environment: BTreeMap::new(),
        worker_path: None,
        limits: InvocationLimits {
            cpu_milliseconds,
            ..InvocationLimits::default()
        },
    }
}

/// A clock that moves on 30 seconds each time it is read, so a worker that
/// spends nothing is idle past the unresponsive window within a few readings.
#[cfg(unix)]
struct Advancing {
    started: std::time::Instant,
    readings: std::sync::atomic::AtomicU32,
}

#[cfg(unix)]
impl super::watch::Clock for Advancing {
    fn now(&self) -> std::time::Instant {
        let readings = self
            .readings
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.started + std::time::Duration::from_secs(30 * u64::from(readings))
    }
}

#[test]
fn the_watch_stops_an_invocation_past_its_cpu_time_or_idle_past_the_unresponsive_window() {
    use std::time::{Duration, Instant};

    use super::watch::{UNRESPONSIVE_AFTER, Verdict, Watch};

    let start = Instant::now();
    let second = Duration::from_secs(1);
    // With no budget, a worker that keeps spending is working however much it spends.
    let mut unlimited = Watch::start(None, 5 * second, start);
    assert_eq!(
        unlimited.observe(Some(5 * second + 3_600 * second), start, false),
        Verdict::Working
    );
    // Spending within its budget, a worker is working however long it takes.
    let mut spinning = Watch::start(Some(2 * second), 5 * second, start);
    assert_eq!(
        spinning.observe(Some(6 * second), start + 10 * UNRESPONSIVE_AFTER, false),
        Verdict::Working
    );
    // One reading past its budget, counted from the invocation's start, stops it.
    assert_eq!(
        spinning.observe(Some(7 * second + Duration::from_millis(1)), start, false),
        Verdict::OverBudget
    );
    let mut replied = Watch::start(Some(2 * second), 5 * second, start);
    assert_eq!(
        replied.observe(Some(6 * second), start, false),
        Verdict::Working
    );
    assert_eq!(
        replied.observe(Some(5 * second), start, true),
        Verdict::Unmeasured
    );
    assert_eq!(replied.observe(None, start, true), Verdict::Unmeasured);
    assert_eq!(
        replied.observe(Some(6 * second), start + UNRESPONSIVE_AFTER, true),
        Verdict::Working
    );
    // A worker that spends nothing is unresponsive only once the window has
    // passed since it last spent any.
    let mut blocked = Watch::start(Some(2 * second), second, start);
    assert_eq!(
        blocked.observe(Some(second), start + UNRESPONSIVE_AFTER - second, false),
        Verdict::Working
    );
    assert_eq!(
        blocked.observe(None, start + UNRESPONSIVE_AFTER, false),
        Verdict::Unresponsive
    );
    // Spending any CPU time restarts the window.
    let mut waking = Watch::start(Some(2 * second), second, start);
    let later = start + UNRESPONSIVE_AFTER - second;
    assert_eq!(
        waking.observe(Some(second + Duration::from_millis(5)), later, false),
        Verdict::Working
    );
    assert_eq!(
        waking.observe(None, start + UNRESPONSIVE_AFTER, false),
        Verdict::Working
    );
    assert_eq!(
        waking.observe(None, later + UNRESPONSIVE_AFTER, false),
        Verdict::Unresponsive
    );
}

/// A worker that completes its handshake and then blocks reading its pipe
/// spends no CPU time and answers nothing: the supervisor discards it as
/// unresponsive once its clock says the window has passed.
#[cfg(unix)]
#[test]
fn a_worker_blocked_on_its_pipe_is_discarded_as_unresponsive()
-> Result<(), Box<dyn std::error::Error>> {
    use runx_contracts::javascript_worker::WorkerFate;

    let temp = tempfile::tempdir()?;
    let worker = temp.path().join("blocked-worker");
    write_worker_greeting(&worker, env!("RUNX_JS_WORKER_SOURCE_DIGEST"))?;

    let supervisor = JavaScriptWorkerSupervisor::with_clock(
        1,
        Box::new(Advancing {
            started: std::time::Instant::now(),
            readings: std::sync::atomic::AtomicU32::new(0),
        }),
    );
    let mut blocked = invocation(
        "export default () => ({ never: true });",
        InvocationLimits::default().cpu_milliseconds,
    );
    blocked.worker_path = Some(worker.to_string_lossy().into_owned());
    let outcome = supervisor.invoke(blocked)?;
    assert!(
        matches!(
            outcome.result,
            WorkerInvocationResult::Failure {
                ref message,
                fate: WorkerFate::Discard,
                ..
            } if message.contains("spent no CPU time and answered nothing for 60 s")
        ),
        "a blocked worker is discarded as unresponsive"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_refused_worker_does_not_pin_its_path_to_the_wrong_digest()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let worker = temp.path().join("worker");
    write_worker_greeting(&worker, &format!("sha256:{}", "a".repeat(64)))?;

    let supervisor = JavaScriptWorkerSupervisor::new(1);
    let mut request = invocation("export default () => ({ ready: true });", Some(1_000));
    request.worker_path = Some(worker.to_string_lossy().into_owned());
    let error = supervisor
        .invoke(request)
        .err()
        .ok_or("a worker from a different revision was accepted")?;
    assert!(error.to_string().contains("this runx expects"), "{error}");

    fs::copy(super::process::resolve_worker_path(None)?, &worker)?;
    let mut corrected = invocation("export default () => ({ ready: true });", Some(1_000));
    corrected.worker_path = Some(worker.to_string_lossy().into_owned());
    let outcome = supervisor.invoke(corrected)?;
    assert!(matches!(outcome.result, WorkerInvocationResult::Success(_)));
    Ok(())
}

#[cfg(unix)]
fn write_worker_greeting(path: &Path, digest: &str) -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;

    use runx_contracts::javascript_worker::PROTOCOL_VERSION;

    let ready = format!(
        r#"{{"type":"ready","protocol_version":{PROTOCOL_VERSION},"source_digest":"{digest}"}}"#
    );
    let length = u32::try_from(ready.len())?.to_be_bytes();
    let prefix = length
        .iter()
        .map(|byte| format!("\\{byte:03o}"))
        .collect::<String>();
    fs::write(
        path,
        format!("#!/bin/sh\nprintf '{prefix}%s' '{ready}'\n/bin/cat >/dev/null\n"),
    )?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    Ok(())
}
