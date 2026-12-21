//! Runs no loop drives, found again after a host restart: the recovery the
//! always-on does before it dispatches, beside the loops that own the rest.

use std::collections::BTreeSet;

use runx_runtime::run_record::RunWaits;

use crate::{LoopError, Loops};

impl Loops {
    // Removal can be interrupted after Removed but before Settled. Every
    // host restart must recover these even when all runs are already sealed.
    pub(crate) fn finish_removed_check(
        &self,
        name: &crate::LoopName,
        state: &mut crate::state::LoopState,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), LoopError> {
        if state.removed
            && let Some(check) = &state.goal.checking
        {
            self.close_check(&check.run)?;
            self.settle_check(name, state, now, &mut crate::pass::Passed::default())?;
        }
        Ok(())
    }
}

/// Runs that no loop drives, ready to continue after a host restart:
/// the person answered, or the host can drive a submitted run.
/// A run that can't be read is reported through `unreadable`. If loop
/// ownership is unreadable, recover only explicit standalone submissions.
///
/// # Errors
///
/// Returns why the runs couldn't be listed.
pub fn ready_standalone_runs(
    loops: &Loops,
    is_submission: impl Fn(&str) -> bool,
    mut unreadable: impl FnMut(Option<&str>, LoopError),
) -> Result<Vec<String>, LoopError> {
    let candidates = runx_runtime::run_record::open_run_ids(&loops.env, &loops.cwd)
        .map_err(|error| LoopError::Runtime(error.to_string()))?;
    let mut unfinished = Vec::new();
    let ready = loops.moment(|read| {
        let mut loop_owned = || {
            let mut owned = BTreeSet::new();
            for name in loops.recorded_names(read)? {
                let state = loops.state(read, &name)?;
                if state.removed
                    && let Some(check) = &state.goal.checking
                {
                    unfinished.push((name.clone(), check.run.clone()));
                }
                owned.extend(state.open_wakes().map(|live| live.run.clone()));
                owned.extend(state.people.values().map(|person| person.run.clone()));
                owned.extend(
                    state
                        .goal
                        .checking
                        .as_ref()
                        .map(|checking| checking.run.clone()),
                );
            }
            Ok(owned)
        };
        let owned = match loop_owned() {
            Ok(owned) => Some(owned),
            Err(why) => {
                unreadable(None, why);
                None
            }
        };
        let mut ready = Vec::new();
        for run in candidates {
            let submission = is_submission(&run);
            if owned
                .as_ref()
                .map_or(!submission, |owned| owned.contains(&run))
            {
                continue;
            }
            match loops.waiting(read, &run) {
                Ok(RunWaits::Answered) => ready.push(run),
                Ok(RunWaits::Orphaned | RunWaits::Turn) if submission => ready.push(run),
                Err(why) => unreadable(Some(&run), why),
                _ => {}
            }
        }
        Ok(ready)
    })?;
    for (name, run) in unfinished {
        let result = loops.state_now(&name).and_then(|mut state| {
            if state
                .goal
                .checking
                .as_ref()
                .is_some_and(|check| check.run == run)
            {
                loops.finish_removed_check(&name, &mut state, crate::now())?;
            }
            Ok(())
        });
        if let Err(error) = result {
            unreadable(Some(&run), error);
        }
    }
    Ok(ready)
}
