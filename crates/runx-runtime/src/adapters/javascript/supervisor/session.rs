use std::collections::BTreeMap;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use runx_contracts::javascript_worker::{
    PROTOCOL_VERSION, WorkerFate, WorkerRequest, WorkerResponse, write_frame,
};

use crate::RuntimeError;

use super::process::{BoundedStderr, capture_stderr, resolve_worker_path, spawn_child, stop_child};
use super::response_reader::{WorkerFrameResult, read_responses};
use super::watch::{Clock, CpuClock, SAMPLE_EVERY, UNRESPONSIVE_AFTER, Verdict, Watch};
use super::{WorkerInvocationResult, lock, stopping, worker_error};

const MAX_RESIDENT_WORKERS: usize = 64;
static RESIDENT_WORKERS: AtomicUsize = AtomicUsize::new(0);

/// The process-wide slot is held from spawn through reap. The local pool
/// also accounts for this worker while it holds a parked script.
struct ResidentWorker;

impl ResidentWorker {
    fn acquire() -> Result<Self, RuntimeError> {
        RESIDENT_WORKERS
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                (count < MAX_RESIDENT_WORKERS).then_some(count + 1)
            })
            .map(|_| Self)
            .map_err(|_| {
                worker_error("this runx process is at its resident JavaScript worker limit")
            })
    }
}

impl Drop for ResidentWorker {
    fn drop(&mut self) {
        RESIDENT_WORKERS.fetch_sub(1, Ordering::Relaxed);
    }
}

pub(super) struct WorkerSession {
    _resident: ResidentWorker,
    child: Option<Child>,
    cpu: CpuClock,
    _active_process: crate::interrupt::ActiveProcessGroup,
    requests: Option<mpsc::SyncSender<WorkerRequest>>,
    responses: mpsc::Receiver<WorkerFrameResult>,
    stderr: Arc<Mutex<BoundedStderr>>,
    request_writer: Option<JoinHandle<()>>,
    response_reader: Option<JoinHandle<()>>,
    stderr_reader: Option<JoinHandle<()>>,
    pub(super) execution_boundary: runx_contracts::ExecutionBoundaryKind,
    terminated: bool,
    /// The digest of the sources the worker reports it was built from.
    pub(super) source_digest: String,
}

#[derive(PartialEq, Eq)]
pub(super) struct WorkerLaunchPlan {
    command: String,
    args: Vec<String>,
    cwd: std::path::PathBuf,
    pub(super) worker_path_override: Option<String>,
    pub(super) execution_boundary: runx_contracts::ExecutionBoundaryKind,
    /// The most one frame to or from its workers holds, which each is told
    /// at its handshake.
    pub(super) frame_bytes: usize,
}

impl WorkerLaunchPlan {
    pub(super) fn prepare(
        worker_path_override: Option<&str>,
        frame_bytes: usize,
    ) -> Result<Self, RuntimeError> {
        crate::process::ensure_windows_host_job()
            .map_err(|source| RuntimeError::io("installing Windows host process job", source))?;
        let worker_path = resolve_worker_path(worker_path_override)?;
        let process =
            crate::process_invocation::prepare_javascript_worker_invocation(&worker_path)?
                .into_execution_plan();
        if !process.env.is_empty() || !process.cleanup_paths.is_empty() {
            return Err(worker_error(
                "deterministic JavaScript worker process must not carry environment or host cleanup paths",
            ));
        }
        Ok(Self {
            command: process.command,
            args: process.args,
            cwd: process.cwd,
            worker_path_override: worker_path_override.map(str::to_owned),
            execution_boundary: process.boundary,
            frame_bytes,
        })
    }
}

/// The digest each worker binary this process started reported, by its
/// command: a worker whose report changes while this runx runs is refused,
/// so every worker a run's scripts run on is the one its record names.
fn reported() -> Result<std::sync::MutexGuard<'static, BTreeMap<String, String>>, RuntimeError> {
    static REPORTED: OnceLock<Mutex<BTreeMap<String, String>>> = OnceLock::new();
    lock(
        REPORTED.get_or_init(|| Mutex::new(BTreeMap::new())),
        "reading the JavaScript worker's sources",
    )
}

fn pin(command: &str, digest: &str) -> Result<(), RuntimeError> {
    let mut reported = reported()?;
    match reported.get(command) {
        Some(known) if known != digest => Err(worker_error(format!(
            "the JavaScript worker at {command} reports other sources ({digest}) than when this runx first started it ({known})"
        ))),
        Some(_) => Ok(()),
        None => {
            reported.insert(command.to_owned(), digest.to_owned());
            Ok(())
        }
    }
}

/// A worker built from other sources than the one this runtime was built
/// beside, when it was, would run a run's JavaScript as another
/// implementation than the one the runtime names.
fn built_beside(digest: &str) -> Result<(), RuntimeError> {
    match crate::implementation::expected_worker() {
        Some(expected) if expected != digest => Err(worker_error(format!(
            "the JavaScript worker was built from other sources ({digest}) than this runx expects ({expected}); build them together"
        ))),
        _ => Ok(()),
    }
}

impl WorkerSession {
    pub(super) fn over_working_set(&self) -> bool {
        self.cpu.over_working_set()
    }

    pub(super) fn start(plan: &WorkerLaunchPlan) -> Result<Self, RuntimeError> {
        let resident = ResidentWorker::acquire()?;
        let mut command = Command::new(&plan.command);
        let cwd = crate::process::child_process_cwd(&plan.cwd);
        command
            .args(&plan.args)
            .current_dir(cwd.as_ref())
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        crate::process::configure_process_group(&mut command);
        let mut starting = spawn_child(command)?;
        let active_process =
            crate::interrupt::ActiveProcessGroup::register(starting.child_mut()?.id());
        let stdin =
            starting.child_mut()?.stdin.take().ok_or_else(|| {
                worker_error("deterministic JavaScript worker stdin was not piped")
            })?;
        let stdout =
            starting.child_mut()?.stdout.take().ok_or_else(|| {
                worker_error("deterministic JavaScript worker stdout was not piped")
            })?;
        let stderr_pipe =
            starting.child_mut()?.stderr.take().ok_or_else(|| {
                worker_error("deterministic JavaScript worker stderr was not piped")
            })?;
        // A worker greets as it starts, not in answer to the hello, so its
        // first invocation can be queued before the writer has taken the
        // hello: two requests are ever outstanding at most, since every
        // later one follows a response to the one before it.
        let (request_tx, request_rx) = mpsc::sync_channel(2);
        let (response_tx, response_rx) = mpsc::sync_channel(1);
        let stderr = Arc::new(Mutex::new(BoundedStderr::default()));
        let child = starting.take()?;
        let mut session = Self {
            _resident: resident,
            cpu: CpuClock::of(child.id()),
            child: Some(child),
            _active_process: active_process,
            requests: Some(request_tx),
            responses: response_rx,
            stderr: stderr.clone(),
            request_writer: None,
            response_reader: None,
            stderr_reader: None,
            execution_boundary: plan.execution_boundary,
            terminated: false,
            source_digest: String::new(),
        };
        let write_errors = response_tx.clone();
        let frame_bytes = plan.frame_bytes;
        session.request_writer = Some(
            thread::Builder::new()
                .name("runx-js-worker-writer".to_owned())
                .spawn(move || write_requests(stdin, request_rx, &write_errors, frame_bytes))
                .map_err(|source| RuntimeError::io("starting JavaScript worker writer", source))?,
        );
        session.response_reader = Some(
            thread::Builder::new()
                .name("runx-js-worker-reader".to_owned())
                .spawn(move || read_responses(stdout, response_tx, frame_bytes))
                .map_err(|source| RuntimeError::io("starting JavaScript worker reader", source))?,
        );
        let stderr_capture = stderr.clone();
        session.stderr_reader = Some(
            thread::Builder::new()
                .name("runx-js-worker-stderr".to_owned())
                .spawn(move || capture_stderr(stderr_pipe, &stderr_capture))
                .map_err(|source| {
                    RuntimeError::io("starting JavaScript worker stderr capture", source)
                })?,
        );
        // A worker greets when it has started, however long its host takes to
        // let it (a binary new to macOS waits on its first-launch check), and
        // one that exits instead is seen when its pipe closes. A stop ends the
        // wait either way.
        session.send_request(WorkerRequest::Hello {
            protocol_version: PROTOCOL_VERSION,
            frame_bytes,
        })?;
        let ready = loop {
            session.check_stop()?;
            match session.receive_response(SAMPLE_EVERY) {
                Ok(ready) => break ready,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(error) => {
                    return Err(session.failure_with_stderr(format!(
                        "deterministic JavaScript worker did not complete its handshake: {error}"
                    )));
                }
            }
        };
        let ready = ready.map_err(|message| session.failure_with_stderr(message))?;
        match ready {
            WorkerResponse::Ready {
                protocol_version,
                source_digest,
            } if protocol_version == PROTOCOL_VERSION => {
                built_beside(&source_digest)?;
                pin(&plan.command, &source_digest)?;
                session.source_digest = source_digest.into_string();
                Ok(session)
            }
            response => Err(worker_error(format!(
                "deterministic JavaScript worker handshake failed: {response:?}"
            ))),
        }
    }

    /// Run one invocation: it may spend `cpu_budget` of the worker process's
    /// CPU time when it has one, and runs until it answers otherwise. The
    /// worker is discarded once it exits, or has spent no CPU time and
    /// answered nothing for [`UNRESPONSIVE_AFTER`] by `clock`.
    pub(super) fn invoke(
        &mut self,
        invocation_id: &str,
        request: WorkerRequest,
        cpu_budget: Option<Duration>,
        clock: &dyn Clock,
    ) -> Result<WorkerInvocationResult, RuntimeError> {
        if self.terminated {
            return Err(worker_error(
                "deterministic JavaScript worker session is closed",
            ));
        }
        let started = self.cpu.spent().ok_or_else(|| {
            self.failure_with_stderr("could not read the JavaScript worker's initial CPU time")
        })?;
        let mut watch = Watch::start(cpu_budget, started, clock.now());
        self.check_stop()?;
        self.send_request(request)?;
        let response = loop {
            let response = match self.receive_response(clock.sample_interval()) {
                Ok(Ok(response)) => Some(response),
                Ok(Err(message)) => return Err(self.failure_with_stderr(message)),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(self.failure_with_stderr(
                        "deterministic JavaScript worker exited without a response",
                    ));
                }
            };
            self.check_stop()?;
            let message = match watch.observe(self.cpu.spent(), clock.now(), response.is_some()) {
                Verdict::Unmeasured => {
                    return Err(self.failure_with_stderr(
                        "could not establish the JavaScript worker's final CPU time",
                    ));
                }
                Verdict::Working => match response {
                    Some(response) => break response,
                    None => continue,
                },
                Verdict::OverBudget => format!(
                    "deterministic JavaScript worker exceeded its {} ms CPU time limit",
                    cpu_budget.unwrap_or_default().as_millis()
                ),
                Verdict::Unresponsive => format!(
                    "deterministic JavaScript worker spent no CPU time and answered nothing for {} s, so it is discarded as unresponsive",
                    UNRESPONSIVE_AFTER.as_secs()
                ),
            };
            self.terminate();
            return Ok(WorkerInvocationResult::Failure {
                code: runx_contracts::javascript_worker::WorkerFailureCode::ResourceLimit,
                message: self.failure_message_with_stderr(message),
                fate: WorkerFate::Discard,
            });
        };
        match response {
            WorkerResponse::Result {
                protocol_version,
                invocation_id: response_id,
                output,
            } if protocol_version == PROTOCOL_VERSION && response_id == invocation_id => {
                Ok(WorkerInvocationResult::Success(output))
            }
            WorkerResponse::Passed {
                protocol_version,
                invocation_id: response_id,
                calls,
                ending,
            } if protocol_version == PROTOCOL_VERSION && response_id == invocation_id => {
                Ok(WorkerInvocationResult::Passed { calls, ending })
            }
            WorkerResponse::OutputPart {
                protocol_version,
                invocation_id: response_id,
                json,
            } if protocol_version == PROTOCOL_VERSION && response_id == invocation_id => {
                Ok(WorkerInvocationResult::OutputPart(json))
            }
            WorkerResponse::Failure {
                protocol_version,
                invocation_id: Some(response_id),
                code,
                message,
                fate,
                ..
            } if protocol_version == PROTOCOL_VERSION && response_id == invocation_id => {
                Ok(WorkerInvocationResult::Failure {
                    code,
                    message,
                    fate,
                })
            }
            response => Err(worker_error(format!(
                "deterministic JavaScript worker response mismatch: {response:?}"
            ))),
        }
    }

    fn receive_response(
        &mut self,
        timeout: Duration,
    ) -> Result<WorkerFrameResult, mpsc::RecvTimeoutError> {
        self.responses.recv_timeout(timeout)
    }

    fn check_stop(&mut self) -> Result<(), RuntimeError> {
        if stopping() {
            self.terminate();
            return Err(RuntimeError::JavaScriptWorkerStopped);
        }
        Ok(())
    }

    fn send_request(&self, request: WorkerRequest) -> Result<(), RuntimeError> {
        self.requests
            .as_ref()
            .ok_or_else(|| worker_error("deterministic JavaScript worker stdin is closed"))?
            .try_send(request)
            .map_err(|error| worker_error(format!("queuing a JavaScript worker request: {error}")))
    }

    fn stderr_text(&self) -> String {
        lock(&self.stderr, "reading JavaScript worker stderr")
            .map(|capture| capture.render())
            .unwrap_or_else(|error| error.to_string())
    }

    fn failure_with_stderr(&mut self, message: impl std::fmt::Display) -> RuntimeError {
        worker_error(self.failure_message_with_stderr(message))
    }

    fn failure_message_with_stderr(&mut self, message: impl std::fmt::Display) -> String {
        let mut message = message.to_string();
        if let Some(status) = self.exited_status() {
            message.push_str(&format!("; exit status: {status}"));
        }
        let stderr = self.stderr_text();
        if !stderr.is_empty() {
            message.push_str(&format!("; stderr: {stderr}"));
        }
        message
    }

    fn exited_status(&mut self) -> Option<String> {
        let child = self.child.as_mut()?;
        child
            .try_wait()
            .ok()
            .flatten()
            .map(|status| status.to_string())
    }

    pub(super) fn terminate(&mut self) {
        if self.terminated {
            return;
        }
        self.terminated = true;
        self.requests.take();
        if let Some(child) = self.child.as_mut() {
            stop_child(child);
        }
    }
}

impl Drop for WorkerSession {
    fn drop(&mut self) {
        self.terminate();
        if let Some(writer) = self.request_writer.take() {
            let _ = writer.join();
        }
        if let Some(reader) = self.response_reader.take() {
            let _ = reader.join();
        }
        if let Some(reader) = self.stderr_reader.take() {
            let _ = reader.join();
        }
    }
}

/// The supervisor keeps polling for stop and liveness even if the child
/// never reads its stdin. Terminating the child releases a blocked write.
fn write_requests(
    mut stdin: ChildStdin,
    requests: mpsc::Receiver<WorkerRequest>,
    responses: &mpsc::SyncSender<WorkerFrameResult>,
    frame_bytes: usize,
) {
    for request in requests {
        if let Err(error) = write_frame(&mut stdin, &request, frame_bytes) {
            let _ = responses.try_send(Err(format!(
                "writing to the JavaScript worker: {error}; the operator's max.js_input_mb bounds what one invocation is given"
            )));
            break;
        }
    }
}
