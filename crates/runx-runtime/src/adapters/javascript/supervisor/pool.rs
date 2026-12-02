use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use crate::RuntimeError;

use super::session::{WorkerLaunchPlan, WorkerSession};
use super::watch::SAMPLE_EVERY;
use super::{WorkerFate, lock, stopping, worker_error};

pub(super) struct WorkerPool {
    state: Mutex<PoolState>,
    available: Condvar,
    launch_plan: Mutex<Option<Arc<WorkerLaunchPlan>>>,
    maximum: usize,
    spawn_count: AtomicU64,
    peak_in_flight: AtomicUsize,
}

#[derive(Default)]
struct PoolState {
    idle: Vec<WorkerSession>,
    /// The workers of scripts that wait on their calls, longest waiting
    /// first, each by the park that gave it to the pool.
    parked: VecDeque<(u64, WorkerSession)>,
    parks: u64,
    /// The source digest the last worker started reported.
    digest: Option<String>,
    total: usize,
    starting: usize,
    in_flight: usize,
}

impl PoolState {
    fn unpark(&mut self, park: u64) -> Option<WorkerSession> {
        let index = self.parked.iter().position(|(parked, _)| *parked == park)?;
        self.parked.remove(index).map(|(_, session)| session)
    }
}

impl WorkerPool {
    pub(super) fn new(maximum: usize) -> Self {
        Self {
            state: Mutex::new(PoolState::default()),
            available: Condvar::new(),
            launch_plan: Mutex::new(None),
            maximum,
            spawn_count: AtomicU64::new(0),
            peak_in_flight: AtomicUsize::new(0),
        }
    }

    /// An idle worker, else a new one under the pool's ceiling, else the
    /// worker of the script that has waited longest. That script is rebuilt
    /// from its record when its calls settle.
    pub(super) fn acquire(
        &self,
        worker_path_override: Option<&str>,
        frame_bytes: usize,
    ) -> Result<WorkerLease<'_>, RuntimeError> {
        let launch_plan = self.launch_plan(worker_path_override, frame_bytes)?;
        loop {
            let mut state = lock(&self.state, "locking JavaScript worker pool")?;
            // A caller stopped while it waited takes no worker.
            if stopping() {
                return Err(RuntimeError::JavaScriptWorkerStopped);
            }
            if let Some(session) = state.idle.pop() {
                self.record_in_flight(&mut state);
                return Ok(WorkerLease::new(self, session));
            }
            if self.has_room(&state) {
                let (session, mut state) = self.start(state, &launch_plan)?;
                self.record_in_flight(&mut state);
                return Ok(WorkerLease::new(self, session));
            }
            // The worker ends the waiting script at the first request that
            // isn't its settlement, so its process serves this one as it is.
            // One over its working set is reaped first, and its slot freed
            // only once it has gone.
            if let Some((_, session)) = state.parked.pop_front() {
                if !session.over_working_set() {
                    self.record_in_flight(&mut state);
                    return Ok(WorkerLease::new(self, session));
                }
                drop(state);
                drop(session);
                let mut state = lock(&self.state, "reaping a parked JavaScript worker")?;
                state.total = state.total.saturating_sub(1);
                continue;
            }
            self.wait(state)?;
        }
    }

    /// The source digest the pool's workers report: the last one started,
    /// or one started now and kept idle. It never takes a parked worker.
    pub(super) fn digest(
        &self,
        worker_path_override: Option<&str>,
        frame_bytes: usize,
    ) -> Result<String, RuntimeError> {
        let launch_plan = self.launch_plan(worker_path_override, frame_bytes)?;
        loop {
            let state = lock(&self.state, "reading the JavaScript worker digest")?;
            if stopping() {
                return Err(RuntimeError::JavaScriptWorkerStopped);
            }
            if let Some(digest) = &state.digest {
                return Ok(digest.clone());
            }
            if self.has_room(&state) {
                let (session, mut state) = self.start(state, &launch_plan)?;
                let digest = session.source_digest.clone();
                state.idle.push(session);
                self.available.notify_one();
                return Ok(digest);
            }
            self.wait(state)?;
        }
    }

    fn has_room(&self, state: &PoolState) -> bool {
        state.total.saturating_add(state.starting) < self.maximum
    }

    /// Start a worker in a slot `state` has room for, holding the slot while
    /// the worker starts and the pool's lock is released.
    fn start<'s>(
        &'s self,
        mut state: MutexGuard<'s, PoolState>,
        launch_plan: &Arc<WorkerLaunchPlan>,
    ) -> Result<(WorkerSession, MutexGuard<'s, PoolState>), RuntimeError> {
        state.starting = state.starting.saturating_add(1);
        drop(state);
        let started =
            spare::take(launch_plan).map_or_else(|| WorkerSession::start(launch_plan), Ok);
        spare::refill(launch_plan);
        let mut state = lock(&self.state, "recording JavaScript worker startup")?;
        state.starting = state.starting.saturating_sub(1);
        self.available.notify_all();
        let session = started?;
        state.digest = Some(session.source_digest.clone());
        state.total = state.total.saturating_add(1);
        self.spawn_count.fetch_add(1, Ordering::Relaxed);
        Ok((session, state))
    }

    fn wait(&self, state: MutexGuard<'_, PoolState>) -> Result<(), RuntimeError> {
        drop(
            self.available
                .wait_timeout(state, SAMPLE_EVERY)
                .map_err(|_| {
                    worker_error("waiting for JavaScript worker capacity: mutex poisoned")
                })?,
        );
        Ok(())
    }

    /// The plan every worker of the pool starts by: one worker path, and
    /// one frame size, which a run's operator settings fix for its run.
    fn launch_plan(
        &self,
        worker_path_override: Option<&str>,
        frame_bytes: usize,
    ) -> Result<Arc<WorkerLaunchPlan>, RuntimeError> {
        let mut cached = lock(&self.launch_plan, "locking JavaScript worker launch plan")?;
        if let Some(plan) = cached.as_ref() {
            if plan.worker_path_override.as_deref() != worker_path_override {
                return Err(worker_error(
                    "one JavaScript worker pool cannot mix runtime worker paths",
                ));
            }
            if plan.frame_bytes != frame_bytes {
                return Err(worker_error(
                    "one JavaScript worker pool cannot mix frame sizes",
                ));
            }
            return Ok(plan.clone());
        }
        let plan = Arc::new(WorkerLaunchPlan::prepare(
            worker_path_override,
            frame_bytes,
        )?);
        *cached = Some(plan.clone());
        Ok(plan)
    }

    fn record_in_flight(&self, state: &mut PoolState) {
        state.in_flight = state.in_flight.saturating_add(1);
        self.peak_in_flight
            .fetch_max(state.in_flight, Ordering::Relaxed);
    }

    /// Take back a worker a lease held, `in_flight` unless it was parked.
    fn release(&self, mut session: WorkerSession, fate: WorkerFate, in_flight: bool) {
        let reuse = fate == WorkerFate::Reuse && !session.over_working_set();
        if !reuse {
            session.terminate();
        }
        if let Ok(mut state) = self.state.lock() {
            if in_flight {
                state.in_flight -= 1;
            }
            if reuse {
                state.idle.push(session);
            } else {
                state.total = state.total.saturating_sub(1);
            }
            self.available.notify_one();
        }
    }

    pub(super) fn spawn_count(&self) -> u64 {
        self.spawn_count.load(Ordering::Relaxed)
    }

    pub(super) fn peak_in_flight(&self) -> usize {
        self.peak_in_flight.load(Ordering::Relaxed)
    }
}

pub(super) struct WorkerLease<'a> {
    pool: &'a WorkerPool,
    worker: Leased,
    fate: WorkerFate,
}

/// Where a lease's worker is. A session is boxed, so the lease is as small
/// parked as working.
enum Leased {
    Working(Box<WorkerSession>),
    /// In the pool, by its park, while the lease's script waits.
    Parked(u64),
    /// Lent to another invocation while the lease's script waited.
    Evicted,
}

impl<'a> WorkerLease<'a> {
    fn new(pool: &'a WorkerPool, session: WorkerSession) -> Self {
        Self {
            pool,
            worker: Leased::Working(Box::new(session)),
            fate: WorkerFate::Reuse,
        }
    }

    pub(super) fn session_mut(&mut self) -> Result<&mut WorkerSession, RuntimeError> {
        match &mut self.worker {
            Leased::Working(session) => Ok(session),
            Leased::Parked(_) | Leased::Evicted => Err(worker_error(
                "a JavaScript worker lease exchanged while its worker was parked",
            )),
        }
    }

    pub(super) fn poison(&mut self) {
        self.fate = WorkerFate::Discard;
    }

    /// Give the worker to the pool while the script waits. It stays the
    /// lease's until another acquisition finds the pool full.
    pub(super) fn park(&mut self) -> Result<(), RuntimeError> {
        let mut state = lock(&self.pool.state, "parking a JavaScript worker")?;
        let session = match std::mem::replace(&mut self.worker, Leased::Evicted) {
            Leased::Working(session) => *session,
            other => {
                self.worker = other;
                return Err(worker_error(
                    "a JavaScript worker lease parked a worker it wasn't working",
                ));
            }
        };
        let park = state.parks;
        state.parks += 1;
        state.in_flight -= 1;
        state.parked.push_back((park, session));
        self.worker = Leased::Parked(park);
        self.pool.available.notify_one();
        Ok(())
    }

    /// Take the worker back from the pool. False once the pool has lent it
    /// elsewhere: the script's worker is gone, and its record rebuilds it.
    pub(super) fn resume(&mut self) -> Result<bool, RuntimeError> {
        let park = match self.worker {
            Leased::Working(_) => return Ok(true),
            Leased::Parked(park) => park,
            Leased::Evicted => return Ok(false),
        };
        let mut state = lock(&self.pool.state, "resuming a JavaScript worker")?;
        let Some(session) = state.unpark(park) else {
            self.worker = Leased::Evicted;
            return Ok(false);
        };
        self.pool.record_in_flight(&mut state);
        self.worker = Leased::Working(Box::new(session));
        Ok(true)
    }
}

impl Drop for WorkerLease<'_> {
    fn drop(&mut self) {
        match std::mem::replace(&mut self.worker, Leased::Evicted) {
            Leased::Working(session) => self.pool.release(*session, self.fate, true),
            Leased::Parked(park) => {
                let parked = self
                    .pool
                    .state
                    .lock()
                    .ok()
                    .and_then(|mut state| state.unpark(park));
                if let Some(session) = parked {
                    self.pool.release(session, self.fate, false);
                }
            }
            Leased::Evicted => {}
        }
    }
}

/// A worker started ahead and never used, kept by a process that asks for
/// one, the always-on: the next pool that would start a worker by the same
/// plan takes it instead and has another started behind it. It's a run's own
/// as any worker a pool starts is: none has ever run a script on it.
pub(crate) mod spare {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};

    use super::super::session::{WorkerLaunchPlan, WorkerSession};

    static KEEP: AtomicBool = AtomicBool::new(false);
    static STARTING: AtomicBool = AtomicBool::new(false);
    static SPARE: Mutex<Option<(Arc<WorkerLaunchPlan>, WorkerSession)>> = Mutex::new(None);

    /// Keep a spare from now on, once a pool has started its first worker.
    pub(crate) fn keep() {
        KEEP.store(true, Ordering::Relaxed);
    }

    /// The spare, when it was started by `plan`.
    pub(super) fn take(plan: &WorkerLaunchPlan) -> Option<WorkerSession> {
        let mut spare = SPARE.lock().unwrap_or_else(PoisonError::into_inner);
        if spare.as_ref().is_some_and(|(by, _)| **by == *plan) {
            return spare.take().map(|(_, session)| session);
        }
        None
    }

    /// Start a spare by `plan` behind the pool, when one is kept and none is
    /// held or starting.
    pub(super) fn refill(plan: &Arc<WorkerLaunchPlan>) {
        if !KEEP.load(Ordering::Relaxed)
            || SPARE
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_some()
            || STARTING.swap(true, Ordering::AcqRel)
        {
            return;
        }
        let plan = Arc::clone(plan);
        let started = std::thread::Builder::new()
            .name("runx-js-spare".to_owned())
            .spawn(move || {
                if let Ok(session) = WorkerSession::start(&plan) {
                    *SPARE.lock().unwrap_or_else(PoisonError::into_inner) = Some((plan, session));
                }
                STARTING.store(false, Ordering::Release);
            });
        if started.is_err() {
            STARTING.store(false, Ordering::Release);
        }
    }
}
