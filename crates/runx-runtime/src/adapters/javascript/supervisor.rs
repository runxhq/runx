use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use runx_contracts::javascript_worker::{
    InvocationLimits, PROTOCOL_VERSION, ScriptCall, ScriptEnding, ScriptOutputPartRequest,
    ScriptPassRequest, ScriptSettleRequest, ScriptSettlement, WorkerFate, WorkerInvocationRequest,
    WorkerRequest,
};

use crate::RuntimeError;

mod pool;

/// Keep a worker started ahead for the next pool that starts one (`pool::spare`).
pub(super) fn keep_a_spare() {
    pool::spare::keep();
}
mod process;
mod response_reader;
mod session;
mod watch;

use pool::WorkerPool;
use watch::{Clock, SystemClock};

#[derive(Debug)]
pub(super) struct WorkerInvocation {
    pub(super) entry_module: String,
    pub(super) export_name: String,
    pub(super) modules: BTreeMap<String, String>,
    pub(super) inputs: serde_json::Value,
    pub(super) environment: BTreeMap<String, String>,
    pub(super) worker_path: Option<String>,
    pub(super) limits: InvocationLimits,
}

/// One pass of a script step, as the supervisor sends it.
#[derive(Debug)]
pub(super) struct ScriptPassInvocation {
    pub(super) entry_module: String,
    pub(super) export_name: String,
    pub(super) modules: BTreeMap<String, String>,
    pub(super) inputs: serde_json::Value,
    pub(super) references: Vec<runx_contracts::javascript_worker::ScriptInputReference>,
    pub(super) worker_path: Option<String>,
    pub(super) limits: InvocationLimits,
    pub(super) max_calls: u32,
    pub(super) settled: Vec<ScriptSettlement>,
    pub(super) now: i64,
    pub(super) context: serde_json::Value,
}

pub(super) enum WorkerInvocationResult {
    Success(serde_json::Value),
    /// A script pass: the calls it made and how it ended.
    Passed {
        calls: Vec<ScriptCall>,
        ending: ScriptEnding,
    },
    /// A part of an output a script returned past what its answer carries.
    OutputPart(String),
    Failure {
        code: runx_contracts::javascript_worker::WorkerFailureCode,
        message: String,
        fate: WorkerFate,
    },
}

pub(super) struct WorkerInvocationOutcome {
    pub(super) result: WorkerInvocationResult,
    pub(super) execution_boundary: runx_contracts::ExecutionBoundaryKind,
}

pub(super) struct JavaScriptWorkerSupervisor {
    pool: WorkerPool,
    next_invocation: AtomicU64,
    /// What a worker's idleness is measured by.
    clock: Box<dyn Clock>,
}

impl JavaScriptWorkerSupervisor {
    pub(super) fn new(max_concurrency: usize) -> Self {
        Self::with_clock(max_concurrency, Box::new(SystemClock))
    }

    fn with_clock(max_concurrency: usize, clock: Box<dyn Clock>) -> Self {
        Self {
            pool: WorkerPool::new(max_concurrency),
            next_invocation: AtomicU64::new(1),
            clock,
        }
    }

    pub(super) fn invoke(
        &self,
        invocation: WorkerInvocation,
    ) -> Result<WorkerInvocationOutcome, RuntimeError> {
        self.invoke_inner(invocation, || {})
    }

    /// The digest the pool's worker for `worker_path` reports: the last one
    /// started, or one it starts now and keeps.
    pub(super) fn worker_digest(
        &self,
        worker_path: Option<&str>,
        frame_bytes: usize,
    ) -> Result<String, RuntimeError> {
        self.pool.digest(worker_path, frame_bytes)
    }

    /// Run one pass of a script step from the beginning against its
    /// record. A script still waiting on its calls stays live on the worker
    /// that ran it, to take further settlements.
    pub(super) fn start_script(
        &self,
        pass: ScriptPassInvocation,
    ) -> Result<(LiveScript<'_>, WorkerInvocationResult), RuntimeError> {
        let invocation_id = self.invocation_id();
        let cpu_budget = pass.limits.cpu_milliseconds.map(Duration::from_millis);
        let request = WorkerRequest::Pass(Box::new(ScriptPassRequest {
            protocol_version: PROTOCOL_VERSION,
            invocation_id: invocation_id.clone(),
            entry_module: pass.entry_module,
            export_name: pass.export_name,
            modules: pass.modules,
            inputs: pass.inputs,
            references: pass.references,
            limits: pass.limits,
            max_calls: pass.max_calls,
            settled: pass.settled,
            now: pass.now,
            context: pass.context,
        }));
        let mut script = LiveScript {
            lease: self
                .pool
                .acquire(pass.worker_path.as_deref(), pass.limits.frame_bytes())?,
            invocation_id,
            cpu_budget,
            clock: self.clock.as_ref(),
            ended: false,
            discard: false,
        };
        let result = script.exchange(request)?;
        Ok((script, result))
    }

    fn invocation_id(&self) -> String {
        format!(
            "js-{}",
            self.next_invocation.fetch_add(1, Ordering::Relaxed)
        )
    }

    fn invoke_inner(
        &self,
        invocation: WorkerInvocation,
        after_acquire: impl FnOnce(),
    ) -> Result<WorkerInvocationOutcome, RuntimeError> {
        let invocation_id = self.invocation_id();
        let cpu_budget = invocation
            .limits
            .cpu_milliseconds
            .map(Duration::from_millis);
        let worker_path = invocation.worker_path;
        let frame_bytes = invocation.limits.frame_bytes();
        let request = WorkerRequest::Invoke(Box::new(WorkerInvocationRequest {
            protocol_version: PROTOCOL_VERSION,
            invocation_id: invocation_id.clone(),
            entry_module: invocation.entry_module,
            export_name: invocation.export_name,
            modules: invocation.modules,
            inputs: invocation.inputs,
            environment: invocation.environment,
            limits: invocation.limits,
        }));
        self.exchange(
            &invocation_id,
            request,
            cpu_budget,
            (worker_path.as_deref(), frame_bytes),
            after_acquire,
        )
    }

    /// Send `request` on a leased worker and read its answer, within
    /// `cpu_budget` of the worker's CPU time when it has one; a worker that
    /// failed in a way that leaves it unusable is discarded.
    fn exchange(
        &self,
        invocation_id: &str,
        request: WorkerRequest,
        cpu_budget: Option<Duration>,
        (worker_path, frame_bytes): (Option<&str>, usize),
        after_acquire: impl FnOnce(),
    ) -> Result<WorkerInvocationOutcome, RuntimeError> {
        let mut lease = self.pool.acquire(worker_path, frame_bytes)?;
        after_acquire();
        let (execution_boundary, result) = {
            let session = lease.session_mut()?;
            let execution_boundary = session.execution_boundary;
            let result = session.invoke(invocation_id, request, cpu_budget, self.clock.as_ref());
            (execution_boundary, result)
        };
        match result {
            Ok(response) => {
                let fate = match &response {
                    WorkerInvocationResult::Success(_)
                    | WorkerInvocationResult::Passed { .. }
                    | WorkerInvocationResult::OutputPart(_) => WorkerFate::Reuse,
                    WorkerInvocationResult::Failure { fate, .. } => *fate,
                };
                if fate == WorkerFate::Discard {
                    lease.poison();
                }
                Ok(WorkerInvocationOutcome {
                    result: response,
                    execution_boundary,
                })
            }
            Err(error) => {
                lease.poison();
                Err(error)
            }
        }
    }

    #[cfg(test)]
    fn invoke_after_acquire(
        &self,
        invocation: WorkerInvocation,
        after_acquire: impl FnOnce(),
    ) -> Result<WorkerInvocationOutcome, RuntimeError> {
        self.invoke_inner(invocation, after_acquire)
    }

    pub(super) fn spawn_count(&self) -> u64 {
        self.pool.spawn_count()
    }

    pub(super) fn peak_in_flight(&self) -> usize {
        self.pool.peak_in_flight()
    }
}

/// A script holds a worker lease. While it waits, its worker is parked in
/// the pool, which lends it to another invocation only when the pool is
/// full. A script whose worker was lent is rebuilt from its record.
pub(super) struct LiveScript<'a> {
    lease: pool::WorkerLease<'a>,
    invocation_id: String,
    /// The CPU time each exchange with the script may spend, if limited.
    cpu_budget: Option<Duration>,
    clock: &'a dyn Clock,
    ended: bool,
    /// Its worker failed, and is ended with the script.
    discard: bool,
}

impl LiveScript<'_> {
    pub(super) fn park(&mut self) -> Result<(), RuntimeError> {
        self.lease.park()
    }

    pub(super) fn resume(&mut self) -> Result<bool, RuntimeError> {
        self.lease.resume()
    }

    /// Deliver further settlements, in the order they settled.
    pub(super) fn settle(
        &mut self,
        settled: Vec<ScriptSettlement>,
        now: i64,
    ) -> Result<WorkerInvocationResult, RuntimeError> {
        if self.ended {
            return Err(worker_error("the script has ended and takes no settlement"));
        }
        let request = WorkerRequest::Settle(Box::new(ScriptSettleRequest {
            protocol_version: PROTOCOL_VERSION,
            invocation_id: self.invocation_id.clone(),
            settled,
            now,
        }));
        self.exchange(request)
    }

    /// The part of the output the script returned from `offset` bytes into
    /// its JSON. The script has ended, and its worker drops the output after
    /// sending the last part.
    pub(super) fn output_part(&mut self, offset: u64) -> Result<String, RuntimeError> {
        let request = WorkerRequest::OutputPart(Box::new(ScriptOutputPartRequest {
            protocol_version: PROTOCOL_VERSION,
            invocation_id: self.invocation_id.clone(),
            offset,
        }));
        match self.exchange(request)? {
            WorkerInvocationResult::OutputPart(json) => Ok(json),
            WorkerInvocationResult::Failure { message, .. } => Err(worker_error(message)),
            _ => Err(worker_error(
                "the worker answered a request for an output's part with something else",
            )),
        }
    }

    /// The host received and decoded the whole output.
    pub(super) fn output_drained(&mut self) {
        self.discard = false;
    }

    fn exchange(&mut self, request: WorkerRequest) -> Result<WorkerInvocationResult, RuntimeError> {
        let result = self.lease.session_mut()?.invoke(
            &self.invocation_id,
            request,
            self.cpu_budget,
            self.clock,
        );
        match result {
            Ok(result) => {
                self.ended = !matches!(
                    result,
                    WorkerInvocationResult::Passed {
                        ending: ScriptEnding::Waiting,
                        ..
                    }
                );
                // A script may end before the host needs all it returned,
                // such as when replay diverges. Only pool a fully drained worker.
                if matches!(
                    result,
                    WorkerInvocationResult::Failure {
                        fate: WorkerFate::Discard,
                        ..
                    } | WorkerInvocationResult::Passed {
                        ending: ScriptEnding::ReturnedInParts { .. },
                        ..
                    }
                ) {
                    self.discard = true;
                }
                Ok(result)
            }
            Err(error) => {
                self.ended = true;
                self.discard = true;
                Err(error)
            }
        }
    }
}

impl Drop for LiveScript<'_> {
    fn drop(&mut self) {
        if !self.ended || self.discard {
            self.lease.poison();
        }
    }
}

fn lock<'a, T>(
    mutex: &'a Mutex<T>,
    context: &str,
) -> Result<std::sync::MutexGuard<'a, T>, RuntimeError> {
    mutex
        .lock()
        .map_err(|_| worker_error(format!("{context}: mutex poisoned")))
}

fn worker_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::JavaScriptWorker {
        message: message.into(),
    }
}

fn stopping() -> bool {
    crate::interrupt::stop_requested() || crate::interrupt::caller_cancelled()
}

#[cfg(test)]
mod tests;
