//! What runx takes on again from its records: standalone runs and answers
//! left unapplied, as it comes on, and while it's on, each session whose
//! process left it open with work runx can do itself.

use runx_contracts::Answerers;
use runx_runtime::orchestrator::DrivePolicy;
use runx_runtime::{ResumeRequest, WorkspaceEnv};

use super::dispatch::enqueue_run;
use super::troubles::{drive_troubled, observed_run, progress};
use super::{Ringer, log, served};

/// Take a departed session further and close it (surface.md section 4): a
/// continuation with nothing of the session's own works the children its
/// record gives runx, under the root's lock, and once every call the session
/// made has settled its turn is answered with what its host made, and it
/// seals. A session whose process still holds it is that process's.
pub(super) fn recover_session(
    orchestrator: &runx_runtime::LocalOrchestrator,
    workspace: &WorkspaceEnv,
    run: &str,
    progress: &mut Option<u64>,
) -> Result<bool, String> {
    let driven = |error: &runx_runtime::orchestrator::OrchestratorError| {
        matches!(
            error,
            runx_runtime::orchestrator::OrchestratorError::SkillRun(error)
                if matches!(
                    error.runtime_error(),
                    Some(runx_runtime::RuntimeError::RunRecord(
                        runx_runtime::run_record::RunRecordError::Driven { .. }
                    ))
                )
        )
    };
    match orchestrator.resume_observing_progress(
        &ResumeRequest {
            run_id: run.to_owned(),
            answers: runx_runtime::Answers {
                document: Default::default(),
                by: Answerers::runx(),
            },
            receipt_dir: None,
            env: workspace.env().clone(),
            cwd: workspace.cwd().to_path_buf(),
            drive: DrivePolicy::HostDriven,
            package_digest: None,
            closure_digest: None,
        },
        progress,
    ) {
        Ok(run)
            if matches!(
                run.status,
                runx_runtime::RunStatus::Accepted | runx_runtime::RunStatus::Failed
            ) =>
        {
            return Ok(false);
        }
        Ok(_) => {}
        Err(error) if driven(&error) => return Ok(false),
        Err(error) => return Err(error.to_string()),
    }
    let session = match orchestrator.open_turns(&runx_runtime::orchestrator::TurnRequest {
        run_id: run.to_owned(),
        by: runx_contracts::Actor::Runx,
        receipt_dir: None,
        env: workspace.env().clone(),
        cwd: workspace.cwd().to_path_buf(),
    }) {
        Ok(session) => session,
        Err(error) if driven(&error) => return Ok(false),
        Err(error) => return Err(error.to_string()),
    };
    if let Some(turn) = session.own_turn().map_err(|error| error.to_string())? {
        session
            .close(&turn, None)
            .map_err(|error| error.to_string())?;
    }
    Ok(true)
}

/// The record keeps failed or interrupted exports even if a wake was lost
/// or a loop settled the claim before publication finished.
pub(super) fn recover_exports(workspace: &WorkspaceEnv, bell: &Ringer) {
    match runx_runtime::skill_front::pending_receipt_exports(workspace) {
        Ok(pending) => {
            for run in pending {
                super::dispatch::enqueue(
                    bell,
                    (workspace.location(), run),
                    super::dispatch::Work::Receipts,
                );
            }
        }
        Err(why) => log(&format!(
            "finding pending receipt copies in {}: {why}",
            workspace.cwd().display()
        )),
    }
}

/// Enqueue each session of a served workspace its process left open with
/// work runx can do itself: children to take further, or settled calls to
/// close it over.
pub(super) fn recover_sessions(home: &WorkspaceEnv, bell: &Ringer) {
    let served = match served(home) {
        Ok(served) => served,
        Err(why) => {
            log(&format!("finding departed sessions: {why}"));
            return;
        }
    };
    for workspace in served {
        recover_exports(&workspace, bell);
        super::troubles::reconcile_runs(bell, &workspace);
        let open = match runx_runtime::run_record::open_run_ids(workspace.env(), workspace.cwd()) {
            Ok(open) => open,
            Err(why) => {
                log(&format!(
                    "finding departed sessions in {}: {why}",
                    workspace.cwd().display()
                ));
                continue;
            }
        };
        for run in open {
            let key = (workspace.location(), run);
            let observed = bell
                .0
                .lock()
                .ok()
                .and_then(|state| observed_run(&state, &key));
            let marker = progress(&workspace, &key.1).map(|(sequence, _)| sequence);
            match runx_runtime::run_record::departed_session(
                workspace.env(),
                workspace.cwd(),
                &key.1,
            ) {
                Ok(true) => enqueue_run(bell, &workspace, key.1),
                Ok(false) => {}
                Err(why) => drive_troubled(
                    bell,
                    &key,
                    observed.as_ref(),
                    format!("session can't be read: {why}"),
                    marker,
                ),
            }
        }
    }
}

/// Recover standalone submissions and unapplied answers from their records.
/// A loop's own runs are recovered by its pass.
pub(super) fn recover_runs(home: &WorkspaceEnv, bell: &Ringer) {
    let served = match served(home) {
        Ok(served) => served,
        Err(why) => {
            log(&format!("finding what was answered: {why}"));
            return;
        }
    };
    for workspace in served {
        let ready = crate::loops::open(&workspace).and_then(|loops| {
            let mut failures = Vec::new();
            let mut ready = runx_loops::ready_standalone_runs(
                &loops,
                crate::commands::is_skill_submission,
                |run, why| {
                    if let Some(run) = run {
                        failures.push((run.to_owned(), why));
                    } else {
                        log(&format!(
                            "finding loop ownership in {}: {why}",
                            workspace.cwd().display()
                        ));
                    }
                },
            )
            .map_err(|error| error.to_string())?;
            // A transient error can disappear during discovery. Reapply
            // the same ownership and readiness rules to a fresh snapshot.
            let mut retry_selection = false;
            for (run, why) in failures {
                let key = (workspace.location(), run);
                let observed = bell
                    .0
                    .lock()
                    .ok()
                    .and_then(|state| super::troubles::observed_run(&state, &key));
                // Bind the diagnostic to the very read that still fails.
                // An offline repair can reach a new wait after discovery.
                let failure = loops
                    .moment(|read| {
                        Ok(loops.waiting(read, &key.1).err().map(|error| {
                            let marker = runx_runtime::run_record::run_progress(read, &key.1)
                                .ok()
                                .map(|(sequence, _)| sequence);
                            (error, marker)
                        }))
                    })
                    .unwrap_or(Some((why, None)));
                if let Some((why, marker)) = failure {
                    super::troubles::drive_troubled(
                        bell,
                        &key,
                        observed.as_ref(),
                        why.to_string(),
                        marker,
                    );
                } else {
                    retry_selection = true;
                }
            }
            if retry_selection {
                ready = runx_loops::ready_standalone_runs(
                    &loops,
                    crate::commands::is_skill_submission,
                    |_, why| log(&format!("rechecking standalone runs: {why}")),
                )
                .map_err(|error| error.to_string())?;
            }
            Ok(ready)
        });
        match ready {
            Ok(runs) => {
                for run in runs {
                    enqueue_run(bell, &workspace, run);
                }
            }
            Err(why) => log(&format!(
                "finding ready paused runs in {}: {why}",
                workspace.cwd().display()
            )),
        }
    }
}
