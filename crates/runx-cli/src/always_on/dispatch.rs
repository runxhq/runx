//! The host's slots and what takes one: a loop's pass, or a standalone run
//! queued so each workspace with ready work gets its turn, driven on its own
//! thread until it ends or runx gives way.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{DateTime, Utc};
use runx_contracts::{Answerers, RunDriver, RunState};
use runx_loops::LoopName;
use runx_runtime::orchestrator::DrivePolicy;
use runx_runtime::{ResumeRequest, WorkspaceEnv, WorkspaceLocation};

use super::recovery::recover_session;
use super::troubles::{drive_troubled, troubled};
use super::{Bell, Key, Ringer, RunKey, log};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Work {
    Drive,
    /// Never continues an open run, even if its record changed.
    Receipts,
}

/// Queue only the keys of durable submissions or inbox work. Each workspace
/// with ready work gets one turn before a workspace with a backlog goes again.
#[derive(Default)]
pub(super) struct RunQueue {
    workspaces: VecDeque<PathBuf>,
    by_workspace: BTreeMap<PathBuf, VecDeque<Arc<RunKey>>>,
    pending: BTreeMap<Arc<RunKey>, Work>,
}

impl RunQueue {
    fn push(&mut self, key: Arc<RunKey>, work: Work) -> bool {
        if let Some(queued) = self.pending.get_mut(&key) {
            if work == Work::Drive {
                *queued = work;
            }
            return false;
        }
        self.pending.insert(Arc::clone(&key), work);
        let workspace = &key.0.workspace;
        if let Some(queue) = self.by_workspace.get_mut(workspace) {
            queue.push_back(key);
        } else {
            self.workspaces.push_back(workspace.clone());
            self.by_workspace
                .insert(workspace.clone(), VecDeque::from([key]));
        }
        true
    }

    fn take(&mut self, active: &BTreeSet<Arc<RunKey>>) -> Option<(Arc<RunKey>, Work)> {
        for _ in 0..self.workspaces.len() {
            let workspace = self.workspaces.pop_front()?;
            let Some(queue) = self.by_workspace.get_mut(&workspace) else {
                continue;
            };
            // A live drive can acquire a pending wake while exiting. Keep it
            // until the drive releases its slot, and take other ready work.
            let ready = queue
                .iter()
                .position(|key| !active.contains(key))
                .and_then(|index| queue.remove(index));
            if queue.is_empty() {
                self.by_workspace.remove(&workspace);
            } else {
                self.workspaces.push_back(workspace);
            }
            if let Some(key) = ready {
                let work = self.pending.remove(&key)?;
                return Some((key, work));
            }
        }
        None
    }
}

/// How a pass ended: with when the loop is next due, if anything is, or
/// failed, as one that met a record moving under it does.
pub(super) enum PassEnd {
    Next(Option<DateTime<Utc>>),
    Failed,
}

/// One pass over one loop, on its own thread: what it found, its earliest
/// next time, is sent, then the bell rung. Going off, it claims no new wake.
pub(super) fn pass(key: Key, slot: ActiveRun, found: std::sync::mpsc::Sender<(Key, PassEnd)>) {
    std::thread::spawn(move || {
        let next = pass_loop(&key.0, &key.1, &slot.bell);
        let _ = found.send((key, next));
    });
}

fn pass_loop(location: &WorkspaceLocation, name: &LoopName, bell: &Ringer) -> PassEnd {
    let retry_drive = Arc::new(AtomicBool::new(false));
    let loops = WorkspaceEnv::load_located(location)
        .map_err(|error| error.to_string())
        .and_then(|workspace| crate::loops::open(&workspace))
        .map(|loops| {
            let host = Arc::clone(bell);
            let selected = location.clone();
            let failed = Arc::clone(&retry_drive);
            let loops = loops.served(giving_way(bell)).observing_drives(move |run| {
                let key = Arc::new((selected.clone(), run.to_owned()));
                let Some(slot) = ActiveRun::in_pass(&host, Arc::clone(&key)) else {
                    // A receipt probe does not drive the run or ring the
                    // loop. Keep the failed-pass retry in either case.
                    failed.store(true, Ordering::Release);
                    return None;
                };
                let observed = host
                    .0
                    .lock()
                    .ok()
                    .and_then(|state| super::troubles::observed_run(&state, &key));
                let failed = Arc::clone(&failed);
                Some(Box::new(move |result| {
                    match result {
                        Ok(()) => {
                            super::troubles::resolved_run(&slot.bell, &key, observed.as_ref())
                        }
                        Err((why, progress)) => {
                            drive_troubled(&slot.bell, &key, observed.as_ref(), why, progress);
                            failed.store(true, Ordering::Release);
                        }
                    }
                    drop(slot);
                }))
            });
            match bell.0.lock().ok().and_then(|state| state.away) {
                Some((from, until)) => loops.away(from, until),
                None => loops,
            }
        });
    let passed = match loops {
        Ok(loops) => loops
            .pass(name, runx_loops::now())
            .map_err(|error| error.to_string()),
        Err(error) => Err(error),
    };
    match passed {
        Ok(passed) => {
            troubled(bell, location, Some(name), None, None);
            if let Some(run) = &passed.woke {
                log(&format!("{name} woke: {run}"));
            }
            for (run, ending) in &passed.settled {
                log(&format!("{name} settled {run}: {}", ending.outcome()));
            }
            if let Some(why) = &passed.couldnt {
                log(&format!("{name} couldn't run: {why}"));
            }
            if retry_drive.load(Ordering::Acquire) {
                PassEnd::Failed
            } else {
                PassEnd::Next(passed.next)
            }
        }
        Err(error) => {
            log(&format!("{name}: {error}"));
            troubled(bell, location, Some(name), None, Some(error));
            PassEnd::Failed
        }
    }
}

/// A loop pass or standalone drive holds one slot until its thread ends.
pub(super) struct ActiveRun {
    bell: Ringer,
    run: Option<Arc<RunKey>>,
    counted: bool,
}

impl ActiveRun {
    /// The pass already holds a worker slot. Reserve only the run key
    /// until its observation, attempt and report are complete.
    fn in_pass(bell: &Ringer, key: Arc<RunKey>) -> Option<Self> {
        let mut state = bell.0.lock().ok()?;
        if state.draining || state.off || !state.active_runs.insert(Arc::clone(&key)) {
            return None;
        }
        Some(Self {
            bell: Arc::clone(bell),
            run: Some(key),
            counted: false,
        })
    }

    pub(super) fn start_pass(bell: &Ringer) -> Option<Self> {
        let mut state = bell.0.lock().ok()?;
        if !state.can_start() {
            return None;
        }
        state.active += 1;
        Some(Self {
            bell: Arc::clone(bell),
            run: None,
            counted: true,
        })
    }
}

/// Stop dispatch, and every run being driven before its next step, so what's
/// in hand can drain. Whether this began the drain.
pub(super) fn drain(bell: &Ringer) -> bool {
    bell.0.lock().is_ok_and(|mut state| {
        state.giving_way.store(true, Ordering::Release);
        !std::mem::replace(&mut state.draining, true)
    })
}

/// The word a drive here heeds that runx is giving way.
fn giving_way(bell: &Ringer) -> Arc<AtomicBool> {
    bell.0.lock().map_or_else(
        |_| Arc::new(AtomicBool::new(true)),
        |state| Arc::clone(&state.giving_way),
    )
}

impl Drop for ActiveRun {
    fn drop(&mut self) {
        if let Ok(mut state) = self.bell.0.lock() {
            if self.counted {
                state.active -= 1;
            }
            if let Some(run) = &self.run {
                state.active_runs.remove(run);
            }
            state.dispatch_changed = true;
        }
        self.bell.1.notify_all();
    }
}

pub(super) fn active(bell: &Ringer) -> bool {
    bell.0.lock().is_ok_and(|state| state.active > 0)
}

pub(super) fn enqueue_run(bell: &Ringer, workspace: &WorkspaceEnv, run: String) {
    enqueue_key(bell, (workspace.location(), run));
}

pub(super) fn enqueue_key(bell: &Ringer, key: RunKey) {
    enqueue(bell, key, Work::Drive);
}

pub(super) fn enqueue(bell: &Ringer, key: RunKey, work: Work) {
    let key = Arc::new(key);
    if let Ok(mut state) = bell.0.lock()
        && !state.draining
        && !state.off
        && state.queued.push(key, work)
    {
        state.dispatch_changed = true;
        bell.1.notify_all();
    }
}

pub(super) fn dispatch_run(bell: &Ringer) -> bool {
    let (key, work, slot, observed) = {
        let Ok(mut state) = bell.0.lock() else {
            return false;
        };
        if !state.can_start() {
            return false;
        }
        let Bell {
            queued,
            active_runs,
            ..
        } = &mut *state;
        let Some((run, work)) = queued.take(active_runs) else {
            return false;
        };
        state.active_runs.insert(Arc::clone(&run));
        state.active += 1;
        let slot = ActiveRun {
            bell: Arc::clone(bell),
            run: Some(Arc::clone(&run)),
            counted: true,
        };
        let observed = super::troubles::observed_run(&state, &run);
        (run, work, slot, observed)
    };
    std::thread::spawn(move || {
        let (location, run) = key.as_ref();
        let giving_way = giving_way(&slot.bell);
        // A repair is only for this exact registration. It never drives an
        // open run, even if the workspace has since been replaced.
        if work == Work::Receipts {
            let home = match slot.bell.0.lock() {
                Ok(state) => state.home.clone(),
                Err(_) => return,
            };
            if !super::workspaces(&home).is_ok_and(|locations| locations.contains(location)) {
                return;
            }
        }
        let mut progress = None;
        let driven = runx_runtime::interrupt::while_working(&giving_way, || {
            WorkspaceEnv::load_located(location)
                .map_err(|error| error.to_string())
                .and_then(|workspace| match work {
                    Work::Drive => drive_run(&workspace, run, &mut progress),
                    Work::Receipts => {
                        runx_runtime::skill_front::recover_receipt_export(&workspace, run)
                            .map(|sealed| {
                                sealed
                                    || observed.as_deref().is_some_and(|issue| {
                                        super::troubles::reached_wait(&workspace, issue)
                                    })
                            })
                            .map_err(|error| error.to_string())
                    }
                })
        });
        // A completed drive remains evidence during handover. Contention
        // and a wake handed to another driver do not resolve a failure.
        match driven {
            // A failed probe says nothing about progress on the recorded
            // drive. Never replace its evidence with a failed observation.
            Err(why) if work == Work::Receipts && observed.is_some() => {
                log(&format!("checking receipt recovery for {run}: {why}"));
            }
            Err(why) => drive_troubled(&slot.bell, &key, observed.as_ref(), why, progress),
            Ok(true) => super::troubles::resolved_run(&slot.bell, &key, observed.as_ref()),
            Ok(false) => {}
        }
        // A competing driver or close may have changed a loop's next
        // deadline. A seal alone never proves its receipt writes succeeded.
        if work == Work::Drive
            && let Ok(mut state) = slot.bell.0.lock()
        {
            state.rung = true;
        }
    });
    true
}

/// Open the record only after dispatch. A sealed run needs no further drive.
fn drive_run(
    workspace: &WorkspaceEnv,
    run: &str,
    progress: &mut Option<u64>,
) -> Result<bool, String> {
    let started = crate::workspace::read_now(workspace, |read| {
        runx_runtime::run_record::run_standing(read, workspace.env(), workspace.cwd(), run)
    })?
    .run;
    if started.state == RunState::Sealed {
        return runx_runtime::skill_front::recover_receipt_export(workspace, run)
            .map_err(|e| e.to_string());
    }
    let orchestrator =
        crate::runtime::local_orchestrator(workspace.env()).map_err(|error| error.to_string())?;
    if runx_runtime::run_record::is_session(workspace.env(), workspace.cwd(), run)
        .map_err(|error| error.to_string())?
    {
        return recover_session(&orchestrator, workspace, run, progress);
    }
    let drive = match started.driver {
        RunDriver::Managed => DrivePolicy::Inline { max_rounds: None },
        RunDriver::Attached | RunDriver::Unassigned => DrivePolicy::HostDriven,
    };
    let result = orchestrator.resume_observing_progress(
        &ResumeRequest {
            run_id: run.to_owned(),
            answers: runx_runtime::Answers {
                document: Default::default(),
                by: Answerers::runx(),
            },
            receipt_dir: None,
            env: workspace.env().clone(),
            cwd: workspace.cwd().to_path_buf(),
            drive,
            package_digest: Some(started.package_digest.as_str().to_owned()),
            closure_digest: Some(started.closure_digest.as_str().to_owned()),
        },
        progress,
    );
    match result {
        Err(runx_runtime::orchestrator::OrchestratorError::SkillRun(error))
            if matches!(
                error.runtime_error(),
                Some(runx_runtime::RuntimeError::RunRecord(
                    runx_runtime::run_record::RunRecordError::Driven { .. }
                ))
            ) =>
        {
            Ok(false)
        }
        result => result
            .map(|run| {
                !matches!(
                    run.status,
                    runx_runtime::RunStatus::Accepted | runx_runtime::RunStatus::Failed
                )
            })
            .map_err(|error| error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::Work;
    use std::sync::Arc;

    #[test]
    fn a_loop_reserves_only_its_own_run_until_it_reports() -> Result<(), Box<dyn std::error::Error>>
    {
        use std::sync::{Condvar, Mutex};
        let bell = Arc::new((
            Mutex::new(super::Bell {
                max_active: 2,
                ..Default::default()
            }),
            Condvar::new(),
        ));
        let location = super::WorkspaceLocation {
            workspace: "/example".into(),
            project: None,
            receipts: None,
        };
        let a = Arc::new((location.clone(), "a".to_owned()));
        let b = Arc::new((location, "b".to_owned()));
        let pass = super::ActiveRun::start_pass(&bell).ok_or("no pass slot")?;
        let held = super::ActiveRun::in_pass(&bell, Arc::clone(&a)).ok_or("no reservation")?;
        assert!(super::ActiveRun::in_pass(&bell, Arc::clone(&a)).is_none());
        let take = || -> Result<_, Box<dyn std::error::Error>> {
            let mut state = bell.0.lock().map_err(|_| "broken bell")?;
            let super::Bell {
                queued,
                active_runs,
                ..
            } = &mut *state;
            Ok(queued.take(active_runs))
        };
        super::enqueue_key(&bell, (*a).clone());
        super::enqueue_key(&bell, (*b).clone());
        assert_eq!(take()?, Some((b, Work::Drive)));
        assert!(take()?.is_none());
        drop(held);
        assert_eq!(take()?, Some((a, Work::Drive)));
        assert!(super::active(&bell));
        drop(pass);
        assert!(!super::active(&bell));
        Ok(())
    }

    #[test]
    fn a_workspace_does_not_wait_behind_another_workspaces_backlog() {
        let key = |workspace: &str, run: &str| {
            Arc::new((
                super::WorkspaceLocation {
                    workspace: workspace.into(),
                    project: None,
                    receipts: None,
                },
                run.to_owned(),
            ))
        };
        let mut queue = super::RunQueue::default();
        let live = key("/first", "live");
        let neighbor = key("/second", "neighbor");
        let first = key("/first", "first");
        let second = key("/first", "second");
        let active = std::collections::BTreeSet::from([Arc::clone(&live)]);
        for run in [&live, &first, &second, &neighbor] {
            assert!(queue.push(Arc::clone(run), Work::Receipts));
        }
        assert!(!queue.push(Arc::clone(&neighbor), Work::Drive));
        assert!(!queue.push(Arc::clone(&neighbor), Work::Receipts));
        assert_eq!(queue.take(&active), Some((first, Work::Receipts)));
        assert_eq!(queue.take(&active), Some((neighbor, Work::Drive)));
        assert_eq!(queue.take(&active), Some((second, Work::Receipts)));
        assert_eq!(queue.take(&active), None);
        assert_eq!(
            queue.take(&Default::default()),
            Some((live, Work::Receipts))
        );
        assert_eq!(queue.take(&Default::default()), None);
    }
}
