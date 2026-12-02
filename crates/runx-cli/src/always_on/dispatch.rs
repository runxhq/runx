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
use super::troubles::{run_troubled, troubled};
use super::{Bell, Key, Ringer, RunKey, log};

/// Queue only the keys of durable submissions or inbox work. Each workspace
/// with ready work gets one turn before a workspace with a backlog goes again.
#[derive(Default)]
pub(super) struct RunQueue {
    workspaces: VecDeque<PathBuf>,
    by_workspace: BTreeMap<PathBuf, VecDeque<Arc<RunKey>>>,
    pending: BTreeSet<Arc<RunKey>>,
}

impl RunQueue {
    fn push(&mut self, key: Arc<RunKey>) -> bool {
        if !self.pending.insert(Arc::clone(&key)) {
            return false;
        }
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

    fn take(&mut self, active: &BTreeSet<Arc<RunKey>>) -> Option<Arc<RunKey>> {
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
                self.pending.remove(&key);
                return Some(key);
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
    let loops = WorkspaceEnv::load_located(location)
        .map_err(|error| error.to_string())
        .and_then(|workspace| crate::loops::open(&workspace))
        .map(|loops| {
            let loops = loops.served(giving_way(bell));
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
            troubled(bell, &location.workspace, Some(name), None, None);
            if let Some(run) = &passed.woke {
                log(&format!("{name} woke: {run}"));
            }
            for (run, ending) in &passed.settled {
                log(&format!("{name} settled {run}: {}", ending.outcome()));
            }
            if let Some(why) = &passed.couldnt {
                log(&format!("{name} couldn't run: {why}"));
            }
            PassEnd::Next(passed.next)
        }
        Err(error) => {
            log(&format!("{name}: {error}"));
            troubled(bell, &location.workspace, Some(name), None, Some(error));
            PassEnd::Failed
        }
    }
}

/// A loop pass or standalone drive holds one slot until its thread ends.
pub(super) struct ActiveRun {
    bell: Ringer,
    run: Option<Arc<RunKey>>,
}

impl ActiveRun {
    pub(super) fn start_pass(bell: &Ringer) -> Option<Self> {
        let mut state = bell.0.lock().ok()?;
        if !state.can_start() {
            return None;
        }
        state.active += 1;
        Some(Self {
            bell: Arc::clone(bell),
            run: None,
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
            state.active -= 1;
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
    let key = Arc::new(key);
    if let Ok(mut state) = bell.0.lock()
        && !state.draining
        && !state.off
        && state.queued.push(key)
    {
        state.dispatch_changed = true;
        bell.1.notify_all();
    }
}

pub(super) fn dispatch_run(bell: &Ringer) -> bool {
    let (key, slot) = {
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
        let Some(run) = queued.take(active_runs) else {
            return false;
        };
        state.active_runs.insert(Arc::clone(&run));
        state.active += 1;
        let slot = ActiveRun {
            bell: Arc::clone(bell),
            run: Some(Arc::clone(&run)),
        };
        (run, slot)
    };
    std::thread::spawn(move || {
        let (location, run) = key.as_ref();
        let giving_way = giving_way(&slot.bell);
        let driven = runx_runtime::interrupt::while_working(&giving_way, || {
            WorkspaceEnv::load_located(location)
                .map_err(|error| error.to_string())
                .and_then(|workspace| drive_run(&workspace, run))
        });
        // A drive runx's giving way stopped is where it was, in its record,
        // for the runx that comes next.
        if giving_way.load(Ordering::Acquire) {
            return;
        }
        if !matches!(driven, Ok(false)) {
            run_troubled(
                &slot.bell,
                &location.workspace,
                run,
                driven
                    .err()
                    .map(|why| format!("run {run} can't go on: {why}")),
            );
            if let Ok(mut state) = slot.bell.0.lock() {
                state.rung = true;
            }
        }
    });
    true
}

/// Open the record only after dispatch. A sealed run needs no further drive.
fn drive_run(workspace: &WorkspaceEnv, run: &str) -> Result<bool, String> {
    let started = crate::workspace::read_now(workspace, |read| {
        runx_runtime::run_record::run_standing(read, workspace.env(), workspace.cwd(), run)
    })?
    .run;
    if started.state == RunState::Sealed {
        return Ok(false);
    }
    let orchestrator =
        crate::runtime::local_orchestrator(workspace.env()).map_err(|error| error.to_string())?;
    if runx_runtime::run_record::is_session(workspace.env(), workspace.cwd(), run)
        .map_err(|error| error.to_string())?
    {
        return recover_session(&orchestrator, workspace, run);
    }
    let drive = match started.driver {
        RunDriver::Managed => DrivePolicy::Inline { max_rounds: None },
        RunDriver::Attached | RunDriver::Unassigned => DrivePolicy::HostDriven,
    };
    if crate::commands::is_skill_submission(run)
        && matches!(started.state, RunState::Running | RunState::Stopped)
        && started.driver == RunDriver::Managed
    {
        let result = orchestrator.run_skill_with_binding(
            &runx_runtime::SkillRunRequest {
                current_context: Vec::new(),
                historical_context: Vec::new(),
                run_authority: None,
                act: None,
                skill_path: workspace.paths().in_workspace(started.skill_path.as_str()),
                receipt_dir: None,
                run_id: Some(run.to_owned()),
                answers: None,
                inputs: runx_contracts::JsonObject::new(),
                env: workspace.env().clone(),
                cwd: workspace.cwd().to_path_buf(),
                drive,
            },
            Some(started.method.as_str()),
            Some(started.package_digest.as_str()),
            Some(started.closure_digest.as_str()),
        );
        return match result {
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
            result => result.map(|_| true).map_err(|error| error.to_string()),
        };
    }
    orchestrator
        .resume(&ResumeRequest {
            run_id: run.to_owned(),
            answers: runx_runtime::Answers {
                document: Default::default(),
                by: Answerers::runx(),
            },
            receipt_dir: None,
            env: workspace.env().clone(),
            cwd: workspace.cwd().to_path_buf(),
            drive,
            package_digest: None,
            closure_digest: None,
        })
        .map(|_| true)
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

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
            assert!(queue.push(Arc::clone(run)));
        }
        assert!(!queue.push(Arc::clone(&neighbor)));
        assert_eq!(queue.take(&active), Some(first));
        assert_eq!(queue.take(&active), Some(neighbor));
        assert_eq!(queue.take(&active), Some(second));
        assert_eq!(queue.take(&active), None);
        assert_eq!(queue.take(&Default::default()), Some(live));
        assert_eq!(queue.take(&Default::default()), None);
    }
}
