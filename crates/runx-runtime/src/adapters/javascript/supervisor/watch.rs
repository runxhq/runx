//! How far one invocation may go: the CPU time its worker spends, read from
//! the worker process's CPU clock outside its sandbox, and how long the worker
//! may spend none while answering nothing. A worker's invocation is pure
//! computation, so CPU time is what its limit protects; the machine's load
//! never counts against it.

use std::time::{Duration, Instant};

#[cfg(not(any(target_os = "macos", windows)))]
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

/// A worker that spends no CPU time and answers nothing this long is
/// discarded as unresponsive. It can't race a worker that's computing.
pub(super) const UNRESPONSIVE_AFTER: Duration = Duration::from_secs(60);

/// How often the supervisor reads the CPU clock of a worker that hasn't
/// answered yet.
pub(super) const SAMPLE_EVERY: Duration = Duration::from_millis(20);

/// The supervisor's sampling cadence and monotonic time for measuring idleness.
pub(crate) trait Clock: Send + Sync {
    fn now(&self) -> Instant;

    fn sample_interval(&self) -> Duration {
        SAMPLE_EVERY
    }
}

/// The system's monotonic clock.
pub(crate) struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// A worker process's CPU clock: the CPU time it has spent since it started.
pub(super) struct CpuClock {
    #[cfg(not(windows))]
    pid: u32,
    #[cfg(windows)]
    process: Option<winsafe::guard::CloseHandleGuard<winsafe::HPROCESS>>,
    #[cfg(target_os = "macos")]
    timebase: cidre::mach::TimeBaseInfo,
    #[cfg(target_os = "macos")]
    over_working_set: bool,
    /// None where the OS's processes can't be read, as with no `/proc`.
    #[cfg(not(any(target_os = "macos", windows)))]
    system: Option<System>,
}

impl CpuClock {
    pub(super) fn of(pid: u32) -> Self {
        Self {
            #[cfg(not(windows))]
            pid,
            #[cfg(windows)]
            process: winsafe::HPROCESS::OpenProcess(
                winsafe::co::PROCESS::QUERY_LIMITED_INFORMATION,
                false,
                pid,
            )
            .ok(),
            #[cfg(target_os = "macos")]
            timebase: cidre::mach::TimeBaseInfo::new(),
            #[cfg(target_os = "macos")]
            over_working_set: false,
            #[cfg(not(any(target_os = "macos", windows)))]
            system: System::new().ok(),
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn spent(&mut self) -> Option<Duration> {
        use libproc::libproc::pid_rusage::{RUsageInfoV0, pidrusage};
        let usage = pidrusage::<RUsageInfoV0>(i32::try_from(self.pid).ok()?).ok()?;
        self.over_working_set =
            usage.ri_phys_footprint > runx_contracts::javascript_worker::WORKER_WORKING_SET_BYTES;
        let ticks = u128::from(usage.ri_user_time) + u128::from(usage.ri_system_time);
        let nanos = (ticks * u128::from(self.timebase.numer))
            .checked_div(u128::from(self.timebase.denom))?;
        Some(Duration::from_nanos(nanos.try_into().ok()?))
    }

    /// macOS's CPU sample also reports the process's physical footprint.
    /// A successful worker can keep many freed pages in allocator caches.
    pub(super) fn over_working_set(&self) -> bool {
        #[cfg(target_os = "macos")]
        return self.over_working_set;
        #[cfg(not(target_os = "macos"))]
        false
    }

    /// The CPU time the process has spent, or none once it can't be read,
    /// as when it has exited.
    #[cfg(not(any(target_os = "macos", windows)))]
    pub(super) fn spent(&mut self) -> Option<Duration> {
        let pid = Pid::from_u32(self.pid);
        let system = self.system.as_mut()?;
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            true,
            ProcessRefreshKind::nothing().with_cpu(),
        );
        system
            .process(pid)
            .map(|process| Duration::from_millis(process.accumulated_cpu_time()))
    }

    #[cfg(windows)]
    pub(super) fn spent(&mut self) -> Option<Duration> {
        // Keep one query handle for the child. GetProcessTimes distinguishes
        // an unreadable clock from a valid reading of zero; each tick is 100 ns.
        let (_, _, kernel, user) = self.process.as_ref()?.GetProcessTimes().ok()?;
        let ticks = u64::from(kernel).checked_add(u64::from(user))?;
        Some(Duration::from_millis(ticks / 10_000))
    }
}

/// What one reading of a worker's CPU clock says of its invocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    Working,
    /// The worker replied without a valid final CPU reading.
    Unmeasured,
    /// The invocation has spent more CPU time than its limit.
    OverBudget,
    /// The worker has spent no CPU time and answered nothing for
    /// [`UNRESPONSIVE_AFTER`].
    Unresponsive,
}

/// One invocation's watch over its worker: the CPU time it may spend, if
/// limited, the CPU time it started at, and when the worker last spent any.
pub(super) struct Watch {
    budget: Option<Duration>,
    started: Duration,
    last: Duration,
    progressed_at: Instant,
}

impl Watch {
    pub(super) fn start(budget: Option<Duration>, cpu: Duration, now: Instant) -> Self {
        Self {
            budget,
            started: cpu,
            last: cpu,
            progressed_at: now,
        }
    }

    /// Missing or regressed readings show no progress while waiting. A reply
    /// requires a valid reading so the final CPU interval can be charged.
    pub(super) fn observe(
        &mut self,
        cpu: Option<Duration>,
        now: Instant,
        answered: bool,
    ) -> Verdict {
        let cpu = cpu.filter(|reading| *reading >= self.last);
        if answered && cpu.is_none() {
            return Verdict::Unmeasured;
        }
        let cpu = cpu.unwrap_or(self.last);
        if self
            .budget
            .is_some_and(|budget| cpu.saturating_sub(self.started) > budget)
        {
            return Verdict::OverBudget;
        }
        if cpu > self.last {
            self.last = cpu;
            self.progressed_at = now;
            return Verdict::Working;
        }
        if !answered && now.saturating_duration_since(self.progressed_at) >= UNRESPONSIVE_AFTER {
            Verdict::Unresponsive
        } else {
            Verdict::Working
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::{CpuClock, Verdict, Watch};
    use std::time::{Duration, Instant};

    #[test]
    fn windows_clock_rejects_a_handle_without_query_rights_at_reply()
    -> Result<(), Box<dyn std::error::Error>> {
        let process = winsafe::HPROCESS::OpenProcess(
            winsafe::co::PROCESS::SYNCHRONIZE,
            false,
            std::process::id(),
        )?;
        assert!(process.GetProcessTimes().is_err());
        let mut clock = CpuClock {
            process: Some(process),
        };
        let now = Instant::now();
        let mut watch = Watch::start(Some(Duration::from_millis(1)), Duration::ZERO, now);
        assert_eq!(watch.observe(clock.spent(), now, true), Verdict::Unmeasured);
        Ok(())
    }
}
