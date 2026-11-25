use std::collections::BTreeMap;
use std::io::BufReader;
use std::process::{Command, Stdio};

use runx_js_worker::protocol::{
    DEFAULT_IO_BYTES, InvocationLimits, MAX_WORKER_POOL_SIZE, PROTOCOL_VERSION, ScriptEnding,
    ScriptOutputPartRequest, ScriptPassRequest, WorkerFailureCode, WorkerFate,
    WorkerInvocationRequest, WorkerRequest, WorkerResponse, frame_bytes, read_frame, write_frame,
};

/// The frames a runtime at the default input bound gives its worker.
const FRAME: usize = frame_bytes(DEFAULT_IO_BYTES);

#[test]
fn packaged_worker_performs_the_versioned_handshake_and_invocation()
-> Result<(), Box<dyn std::error::Error>> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_runx-js-worker"))
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or("worker stdin was not piped")?;
    let stdout = child.stdout.take().ok_or("worker stdout was not piped")?;
    let mut stdout = BufReader::new(stdout);

    write_frame(
        &mut stdin,
        &WorkerRequest::Hello {
            protocol_version: PROTOCOL_VERSION,
            frame_bytes: FRAME,
        },
        FRAME,
    )?;
    let ready = read_frame::<WorkerResponse>(&mut stdout, FRAME)?;
    if ready.is_none() {
        drop(stdin);
        let output = child.wait_with_output()?;
        return Err(format!(
            "worker exited before handshake: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    assert_eq!(
        ready,
        Some(WorkerResponse::Ready {
            protocol_version: PROTOCOL_VERSION,
            // The worker reports the sources it was built from.
            source_digest: env!("RUNX_JS_WORKER_SOURCE_DIGEST").into(),
        })
    );

    write_frame(
        &mut stdin,
        &WorkerRequest::Invoke(Box::new(WorkerInvocationRequest {
            protocol_version: PROTOCOL_VERSION,
            invocation_id: "process-test".to_owned(),
            entry_module: "main.mjs".to_owned(),
            export_name: "default".to_owned(),
            modules: BTreeMap::from([(
                "main.mjs".to_owned(),
                "export default ({ value }) => ({ value, now: Date.now() });".to_owned(),
            )]),
            inputs: serde_json::json!({"value": "runx"}),
            environment: BTreeMap::new(),
            limits: InvocationLimits::default(),
        })),
        FRAME,
    )?;
    assert_eq!(
        read_frame::<WorkerResponse>(&mut stdout, FRAME)?,
        Some(WorkerResponse::Result {
            protocol_version: PROTOCOL_VERSION,
            invocation_id: "process-test".to_owned(),
            output: serde_json::json!({"value": "runx", "now": 0})
        })
    );

    drop(stdin);
    assert!(child.wait()?.success());
    Ok(())
}

#[test]
fn a_drained_script_output_cannot_be_read_again_from_the_worker()
-> Result<(), Box<dyn std::error::Error>> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_runx-js-worker"))
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or("worker stdin was not piped")?;
    let mut stdout = BufReader::new(child.stdout.take().ok_or("worker stdout was not piped")?);
    let mut exchange = |request| {
        write_frame(&mut stdin, &request, FRAME)?;
        read_frame::<WorkerResponse>(&mut stdout, FRAME)
    };
    assert!(matches!(
        exchange(WorkerRequest::Hello {
            protocol_version: PROTOCOL_VERSION,
            frame_bytes: FRAME,
        })?,
        Some(WorkerResponse::Ready { .. })
    ));
    let invocation_id = "drain-test".to_owned();
    assert!(matches!(
        exchange(WorkerRequest::Pass(Box::new(ScriptPassRequest {
            protocol_version: PROTOCOL_VERSION,
            invocation_id: invocation_id.clone(),
            entry_module: "main.mjs".to_owned(),
            export_name: "default".to_owned(),
            modules: BTreeMap::from([(
                "main.mjs".to_owned(),
                "export default () => 'text';".to_owned()
            )]),
            inputs: serde_json::json!({}),
            references: Vec::new(),
            limits: InvocationLimits {
                output_bytes: 1,
                ..InvocationLimits::default()
            },
            max_calls: 1,
            settled: Vec::new(),
            now: 0,
            context: serde_json::Value::Null,
        })))?,
        Some(WorkerResponse::Passed {
            ending: ScriptEnding::ReturnedInParts { size_bytes: 6 },
            ..
        })
    ));
    let part = || {
        WorkerRequest::OutputPart(Box::new(ScriptOutputPartRequest {
            protocol_version: PROTOCOL_VERSION,
            invocation_id: invocation_id.clone(),
            offset: 0,
        }))
    };
    assert!(matches!(
        exchange(part())?,
        Some(WorkerResponse::OutputPart { json, .. }) if json == "\"text\""
    ));
    assert!(matches!(
        exchange(part())?,
        Some(WorkerResponse::Failure {
            code: WorkerFailureCode::InvalidRequest,
            fate: WorkerFate::Discard,
            ..
        })
    ));
    drop(stdin);
    assert!(child.wait()?.success());
    Ok(())
}

#[test]
fn packaged_worker_serves_back_to_back_invocations() -> Result<(), Box<dyn std::error::Error>> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_runx-js-worker"))
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or("worker stdin was not piped")?;
    let stdout = child.stdout.take().ok_or("worker stdout was not piped")?;
    let mut stdout = BufReader::new(stdout);

    write_frame(
        &mut stdin,
        &WorkerRequest::Hello {
            protocol_version: PROTOCOL_VERSION,
            frame_bytes: FRAME,
        },
        FRAME,
    )?;
    assert!(matches!(
        read_frame::<WorkerResponse>(&mut stdout, FRAME)?,
        Some(WorkerResponse::Ready { .. })
    ));

    let rounds = 1_000_000_u64;
    for value in 0..MAX_WORKER_POOL_SIZE {
        write_frame(
            &mut stdin,
            &WorkerRequest::Invoke(Box::new(WorkerInvocationRequest {
                protocol_version: PROTOCOL_VERSION,
                invocation_id: format!("invoke-{value}"),
                entry_module: "main.mjs".to_owned(),
                export_name: "default".to_owned(),
                modules: BTreeMap::from([(
                    "main.mjs".to_owned(),
                    "export default ({ value, rounds }) => { let digest = 0; for (let i = 0; i < rounds; i += 1) digest = (digest + i) % 1000003; return { value, digest }; };".to_owned(),
                )]),
                inputs: serde_json::json!({"value": value, "rounds": rounds}),
                environment: BTreeMap::new(),
                limits: InvocationLimits::default(),
            })),
            FRAME,
        )?;
    }

    // One worker is one wall-time kill boundary, so requests are served in
    // order. Native pool slots provide concurrency across worker processes.
    let mut outputs = BTreeMap::new();
    for _ in 0..MAX_WORKER_POOL_SIZE {
        let Some(response) = read_frame::<WorkerResponse>(&mut stdout, FRAME)? else {
            drop(stdin);
            drop(stdout);
            let output = child.wait_with_output()?;
            return Err(format!(
                "worker exited while draining queued invocations: {}",
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        };
        match response {
            WorkerResponse::Result {
                invocation_id,
                output,
                ..
            } => {
                assert!(outputs.insert(invocation_id, output).is_none());
            }
            response => return Err(format!("unexpected queued response: {response:?}").into()),
        }
    }
    let mut digest = 0_u64;
    for value in 0..rounds {
        digest = (digest + value) % 1_000_003;
    }
    let expected = (0..MAX_WORKER_POOL_SIZE)
        .map(|value| {
            (
                format!("invoke-{value}"),
                serde_json::json!({"value": value, "digest": digest}),
            )
        })
        .collect::<BTreeMap<_, _>>();
    assert_eq!(outputs, expected);

    drop(stdin);
    assert!(child.wait()?.success());
    Ok(())
}

#[test]
fn packaged_worker_rejects_a_protocol_version_mismatch() -> Result<(), Box<dyn std::error::Error>> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_runx-js-worker"))
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or("worker stdin was not piped")?;
    let stdout = child.stdout.take().ok_or("worker stdout was not piped")?;
    let mut stdout = BufReader::new(stdout);

    write_frame(
        &mut stdin,
        &WorkerRequest::Hello {
            protocol_version: PROTOCOL_VERSION + 1,
            frame_bytes: FRAME,
        },
        FRAME,
    )?;
    assert!(matches!(
        read_frame::<WorkerResponse>(&mut stdout, FRAME)?,
        Some(WorkerResponse::Failure {
            protocol_version: PROTOCOL_VERSION,
            invocation_id: None,
            fate: WorkerFate::Discard,
            ..
        })
    ));

    drop(stdin);
    assert!(child.wait()?.success());
    Ok(())
}

#[test]
fn packaged_worker_rejects_an_inherited_environment() -> Result<(), Box<dyn std::error::Error>> {
    let output = Command::new(env!("CARGO_BIN_EXE_runx-js-worker"))
        .env_clear()
        .env("RUNX_UNTRUSTED_INHERITED_VALUE", "must-not-enter-worker")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()?;

    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("inherited an environment"),
        "worker did not explain the fail-closed environment rejection"
    );
    Ok(())
}

/// A worker whose runtime is killed goes with it rather than run on with no
/// one bounding it. A shell stands in for the runtime: it starts the worker,
/// which answers its handshake, and is killed. The worker alone then holds
/// its output open, so the output ends when the worker does.
#[cfg(unix)]
#[test]
fn a_worker_exits_once_the_runtime_that_started_it_is_gone()
-> Result<(), Box<dyn std::error::Error>> {
    use std::io::Read;

    let mut runtime = Command::new("/bin/sh")
        // A background job's input is /dev/null unless redirected, so the
        // shell hands the worker its own input explicitly.
        .args(["-c", "exec 3<&0; env -i \"$0\" 0<&3 3<&- & wait"])
        .arg(env!("CARGO_BIN_EXE_runx-js-worker"))
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    // The test keeps the worker's input open, so the worker never reads an end.
    let mut stdin = runtime.stdin.take().ok_or("runtime stdin was not piped")?;
    let mut stdout = BufReader::new(
        runtime
            .stdout
            .take()
            .ok_or("runtime stdout was not piped")?,
    );
    write_frame(
        &mut stdin,
        &WorkerRequest::Hello {
            protocol_version: PROTOCOL_VERSION,
            frame_bytes: FRAME,
        },
        FRAME,
    )?;
    assert!(
        matches!(
            read_frame::<WorkerResponse>(&mut stdout, FRAME)?,
            Some(WorkerResponse::Ready { .. })
        ),
        "the worker answered its handshake"
    );
    runtime.kill()?;
    runtime.wait()?;
    let mut rest = Vec::new();
    stdout.read_to_end(&mut rest)?;
    assert!(rest.is_empty());
    drop(stdin);
    Ok(())
}
