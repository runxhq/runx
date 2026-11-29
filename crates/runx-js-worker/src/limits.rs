use thiserror::Error;

#[cfg(target_os = "windows")]
use crate::protocol::WORKER_WORKING_SET_BYTES;
#[cfg(target_os = "linux")]
use crate::protocol::{DEFAULT_HEAP_BYTES, WORKER_ADDRESS_SPACE_HEADROOM_BYTES};

#[derive(Debug, Error)]
pub(crate) enum WorkerLimitError {
    #[error("worker inherited an environment; the supervisor must spawn it with env_clear")]
    EnvironmentPresent,
    #[error("worker resource limits could not be installed: {0}")]
    Installation(String),
}

#[expect(
    clippy::disallowed_methods,
    reason = "the worker checks its supervisor started it with no environment"
)]
pub(crate) fn install() -> Result<(), WorkerLimitError> {
    if std::env::vars_os().next().is_some() {
        return Err(WorkerLimitError::EnvironmentPresent);
    }
    install_platform_limits()
}

#[cfg(unix)]
fn install_platform_limits() -> Result<(), WorkerLimitError> {
    set_unix_limit(rlimit::Resource::CORE, 0)?;
    set_unix_limit(rlimit::Resource::FSIZE, 0)?;
    set_unix_limit(rlimit::Resource::NOFILE, 32)?;
    #[cfg(target_os = "linux")]
    fit_address_space(DEFAULT_HEAP_BYTES)?;
    Ok(())
}

/// Bound the worker's address space to fit an invocation's heap: the heap
/// and the headroom its allocator and loader need. Only the soft limit moves,
/// so a later invocation with a larger heap can raise it again, as far as the
/// host's own hard limit.
#[cfg(target_os = "linux")]
pub(crate) fn fit_address_space(heap_bytes: u64) -> Result<(), WorkerLimitError> {
    let (_, hard) = rlimit::Resource::AS
        .get()
        .map_err(|error| WorkerLimitError::Installation(format!("AS: {error}")))?;
    let wanted = heap_bytes.saturating_add(WORKER_ADDRESS_SPACE_HEADROOM_BYTES);
    rlimit::Resource::AS
        .set(wanted.min(hard), hard)
        .map_err(|error| WorkerLimitError::Installation(format!("AS: {error}")))
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn fit_address_space(_heap_bytes: u64) -> Result<(), WorkerLimitError> {
    Ok(())
}

#[cfg(unix)]
fn set_unix_limit(resource: rlimit::Resource, value: u64) -> Result<(), WorkerLimitError> {
    resource
        .set(value, value)
        .map_err(|error| WorkerLimitError::Installation(format!("{resource:?}: {error}")))
}

#[cfg(windows)]
fn install_platform_limits() -> Result<(), WorkerLimitError> {
    use win32job::{ExtendedLimitInfo, Job, PriorityClass};

    let maximum = usize::try_from(WORKER_WORKING_SET_BYTES).map_err(|_| {
        WorkerLimitError::Installation("worker memory limit does not fit usize".to_owned())
    })?;
    let mut limits = ExtendedLimitInfo::new();
    limits
        .limit_working_memory(1024 * 1024, maximum)
        .limit_priority_class(PriorityClass::BelowNormal);
    let job = Job::create_with_limit_info(&mut limits)
        .map_err(|error| WorkerLimitError::Installation(error.to_string()))?;
    job.assign_current_process()
        .map_err(|error| WorkerLimitError::Installation(error.to_string()))?;
    let _job = Box::leak(Box::new(job));
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn install_platform_limits() -> Result<(), WorkerLimitError> {
    Err(WorkerLimitError::Installation(
        "this release target has no worker memory/process resource-limit backend".to_owned(),
    ))
}
