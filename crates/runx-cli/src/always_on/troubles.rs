//! What the always-on can't do, by workspace, loop, feed, run and the path
//! it can't hear: held until it can, from when it began, and kept in its
//! directory for `runx status` and the views.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::Utc;
use runx_loops::{Feed, LoopName, Trouble};
use runx_runtime::{WorkspaceEnv, WorkspaceLocation};

use super::{Bell, Ringer, dir, running, write_atomic};

/// A trouble as a line of `runx status`.
pub(super) fn trouble_line(trouble: &Trouble) -> String {
    let workspace = trouble.location.workspace.display();
    let since = &trouble.since;
    if trouble.run.is_some() {
        return format!("in {workspace} (since {since}): {}", trouble.why);
    }
    if let Some(path) = &trouble.unheard {
        return format!(
            "runx can't hear {} change in {workspace} (since {since}): {}",
            path.display(),
            trouble.why
        );
    }
    match (&trouble.loop_name, &trouble.feed) {
        (Some(name), Some(feed)) => format!(
            "{name} in {workspace} can't read feed {feed} (since {since}): {}",
            trouble.why
        ),
        (Some(name), None) => format!(
            "{name} in {workspace} can't be served (since {since}): {}",
            trouble.why
        ),
        _ => format!(
            "{workspace} can't be served (since {since}): {}",
            trouble.why
        ),
    }
}

/// Say what the host couldn't do for `workspace` (and `name` and `feed`),
/// or, with no `why`, that it can again.
pub(super) fn troubled(
    bell: &Ringer,
    location: &WorkspaceLocation,
    name: Option<&LoopName>,
    feed: Option<(&Feed, Option<&AtomicBool>)>,
    why: Option<String>,
) {
    trouble(
        bell,
        Trouble {
            location: location.clone(),
            loop_name: name.map(ToString::to_string),
            feed: feed.map(|(feed, _)| feed.to_string()),
            feed_activation: feed.map(|(feed, _)| feed.activation.clone()),
            run_progress: None,
            run: None,
            unheard: None,
            why: String::new(),
            since: String::new(),
        },
        why,
        feed.and_then(|(_, stop)| stop),
        None,
    );
}

/// Say that the host can't take run `run` of `workspace` on after a person
/// answered it, or, with no `why`, that it could.
#[cfg(test)]
pub(super) fn run_troubled(
    bell: &Ringer,
    location: &WorkspaceLocation,
    run: &str,
    why: Option<String>,
) {
    let key = (location.clone(), run.to_owned());
    let observed = bell
        .0
        .lock()
        .ok()
        .and_then(|state| observed_run(&state, &key));
    let marker = why.as_ref().and_then(|_| {
        let workspace = WorkspaceEnv::load_located(location).ok()?;
        progress(&workspace, run).map(|(sequence, _)| sequence)
    });
    let marker = marker.or_else(|| observed.as_ref().and_then(|issue| issue.run_progress));
    trouble(
        bell,
        run_issue(location, run, marker),
        why,
        None,
        Some(observed.as_ref()),
    );
}

fn run_issue(location: &WorkspaceLocation, run: &str, run_progress: Option<u64>) -> Trouble {
    Trouble {
        location: location.clone(),
        loop_name: None,
        feed: None,
        feed_activation: None,
        run: Some(run.to_owned()),
        run_progress,
        unheard: None,
        why: String::new(),
        since: String::new(),
    }
}

/// An external driver may have resumed the run since this attempt
/// released its lock. Compare with the attempt's evidence, and only
/// replace the warning observed at reservation.
pub(super) fn drive_troubled(
    bell: &Ringer,
    key: &super::RunKey,
    observed: Option<&Arc<Trouble>>,
    why: String,
    marker: Option<u64>,
) {
    let marker = marker.or_else(|| observed.and_then(|warning| warning.run_progress));
    let issue = run_issue(&key.0, &key.1, marker);
    if marker.is_some()
        && WorkspaceEnv::load_located(&key.0)
            .is_ok_and(|workspace| reached_wait(&workspace, &issue))
    {
        resolved_run(bell, key, observed);
    } else {
        trouble(
            bell,
            issue,
            Some(format!("run {} can't go on: {why}", key.1)),
            None,
            Some(observed),
        );
    }
}

pub(super) fn progress(workspace: &WorkspaceEnv, run: &str) -> Option<(u64, bool)> {
    crate::workspace::read_now(workspace, |read| {
        runx_runtime::run_record::run_progress(read, run)
    })
    .ok()
}

/// An offline resume may have reached a different wait. A queued answer
/// does not count, and a sealed run still needs its receipt check.
pub(super) fn reached_wait(workspace: &WorkspaceEnv, issue: &Trouble) -> bool {
    let (Some(at), Some(run)) = (issue.run_progress, issue.run.as_deref()) else {
        return false;
    };
    workspace.location() == issue.location
        && progress(workspace, run).is_some_and(|(now, waiting)| waiting && now > at)
}

fn run_key(key: &super::RunKey) -> TroubleKey {
    (key.0.clone(), None, None, Some(key.1.clone()), None)
}

pub(super) fn observed_run(state: &Bell, key: &super::RunKey) -> Option<Arc<Trouble>> {
    state.troubles.get(&run_key(key)).cloned()
}

/// A successful drive clears only the trouble it observed. A queued
/// probe is not evidence of another failure.
pub(super) fn resolved_run(bell: &Ringer, key: &super::RunKey, observed: Option<&Arc<Trouble>>) {
    clear_run(bell, key, observed, false);
}

fn clear_run(bell: &Ringer, key: &super::RunKey, observed: Option<&Arc<Trouble>>, if_idle: bool) {
    let Some(observed) = observed else { return };
    let Ok(mut state) = bell.0.lock() else { return };
    if if_idle && state.active_runs.contains(key) {
        return;
    }
    let key = run_key(key);
    // Each report is a distinct occurrence, even when text and time agree.
    if state
        .troubles
        .get(&key)
        .is_some_and(|current| Arc::ptr_eq(current, observed))
    {
        state.troubles.remove(&key);
        keep(&state);
    }
}

/// An open run needs only a read. Never reserve its driver just to
/// check a warning. A sealed run joins the normal export queue, which
/// verifies its copies before reporting a repair.
pub(super) fn reconcile_runs(bell: &Ringer, workspace: &WorkspaceEnv) {
    let location = workspace.location();
    let issues = {
        let Ok(state) = bell.0.lock() else { return };
        state
            .troubles
            .values()
            .filter(|issue| issue.location == location)
            .filter_map(|issue| Some((issue.run.clone()?, Arc::clone(issue))))
            .collect::<Vec<_>>()
    };
    for (run, issue) in issues {
        let key = (location.clone(), run);
        if reached_wait(workspace, &issue) {
            clear_run(bell, &key, Some(&issue), true);
        } else if crate::workspace::read_now(workspace, |read| {
            runx_runtime::run_record::run_standing(read, workspace.env(), workspace.cwd(), &key.1)
        })
        .is_ok_and(|standing| standing.run.state == runx_contracts::RunState::Sealed)
        {
            super::dispatch::enqueue(bell, key, super::dispatch::Work::Receipts);
        }
    }
}

/// The workspace index and watch paths are host diagnostics, independent
/// of any loop, run or feed reader.
pub(super) fn path_location(path: &Path) -> WorkspaceLocation {
    WorkspaceLocation {
        workspace: path.to_owned(),
        project: None,
        receipts: None,
    }
}

fn listed_here(what: &Trouble, list: &Path, registrations: &[WorkspaceLocation]) -> bool {
    if what.unheard.is_some() {
        return registrations
            .iter()
            .any(|location| location.workspace == what.location.workspace);
    }
    what.location.workspace == list || registrations.contains(&what.location)
}

/// Say that the host can't hear `path` of `workspace` change, or, with no
/// `why`, that it can again.
pub(super) fn unheard(bell: &Ringer, workspace: &Path, path: &Path, why: Option<String>) {
    trouble(
        bell,
        Trouble {
            location: path_location(workspace),
            loop_name: None,
            feed: None,
            feed_activation: None,
            run_progress: None,
            run: None,
            unheard: Some(path.to_path_buf()),
            why: String::new(),
            since: String::new(),
        },
        why,
        None,
        None,
    );
}

/// Hold `what`'s trouble with `why`, from when it began, or let it go.
fn trouble(
    bell: &Ringer,
    what: Trouble,
    why: Option<String>,
    stopped: Option<&AtomicBool>,
    expected: Option<Option<&Arc<Trouble>>>,
) {
    let Ok(mut state) = bell.0.lock() else {
        return;
    };
    // Retirement clears this key under the same lock before a new
    // reader starts. Its predecessor can no longer publish or clear it.
    if stopped.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return;
    }
    // A retiring pass can finish after its replacement was registered.
    // A clear only ever addresses its own complete registration key.
    if why.is_some()
        && (what.loop_name.is_some() || what.run.is_some())
        && super::workspaces(&state.home)
            .is_ok_and(|registered| !registered.contains(&what.location))
    {
        return;
    }
    let key = (
        what.location.clone(),
        what.loop_name.clone(),
        what.feed.clone().zip(what.feed_activation.clone()),
        what.run.clone(),
        what.unheard.clone(),
    );
    if let Some(expected) = expected
        && expected.map(Arc::as_ptr) != state.troubles.get(&key).map(Arc::as_ptr)
    {
        return;
    }
    let changed = match why {
        Some(why) => {
            let since = state.troubles.get(&key).map_or_else(
                || Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                |held| held.since.clone(),
            );
            let trouble = Arc::new(Trouble { why, since, ..what });
            state.troubles.insert(key, trouble.clone()) != Some(trouble)
        }
        None => state.troubles.remove(&key).is_some(),
    };
    if changed {
        keep(&state);
    }
}

/// Let go of every trouble of a workspace the host no longer serves, as its
/// list (at `list`) holds `listed`: one taken off it, by a move's rebind or a
/// forget, is no one's trouble any more.
pub(super) fn unlisted(bell: &Ringer, list: &Path, listed: &[WorkspaceLocation]) {
    let Ok(mut state) = bell.0.lock() else {
        return;
    };
    let before = state.troubles.len();
    state
        .troubles
        .retain(|_, trouble| listed_here(trouble, list, listed));
    if state.troubles.len() != before {
        keep(&state);
    }
}

/// Keep the troubles held in the host's directory, for `runx status` and
/// the views.
fn keep(state: &Bell) {
    let troubles = state.troubles.values().map(Arc::as_ref).collect::<Vec<_>>();
    if let Ok(bytes) = serde_json::to_vec_pretty(&troubles) {
        let _ = write_atomic(&state.home.join(TROUBLES), &bytes);
    }
}

/// A trouble by its workspace, loop, feed, run and the path it can't hear.
pub(super) type TroubleKey = (
    WorkspaceLocation,
    Option<String>,
    Option<(String, String)>,
    Option<String>,
    Option<PathBuf>,
);

pub(super) const TROUBLES: &str = "troubles.json";

/// What the always-on runx serving `workspace` can't do now, when it's on.
pub(super) fn troubles(workspace: &WorkspaceEnv) -> Vec<Trouble> {
    let dir = dir(workspace);
    if !running(&dir) {
        return Vec::new();
    }
    read_listed(&dir)
}

/// Retain run failures through a handover. Open run recovery and receipt
/// repair recheck them separately. Loop and feed diagnostics are rebuilt.
pub(super) fn restore(state: &mut Bell) {
    for issue in read_listed(&state.home) {
        if let Some(run) = &issue.run {
            if WorkspaceEnv::load_located(&issue.location)
                .is_ok_and(|workspace| reached_wait(&workspace, &issue))
            {
                continue;
            }
            state.troubles.insert(
                (issue.location.clone(), None, None, Some(run.clone()), None),
                Arc::new(issue),
            );
        }
    }
    keep(state);
}

fn read_listed(dir: &Path) -> Vec<Trouble> {
    // Match the host's own registrations. A status read must never open
    // another project's store. Discard legacy entries with no owner.
    let issues: Vec<serde_json::Value> = std::fs::read(dir.join(TROUBLES))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let registrations = super::workspaces(dir);
    let list = dir.join("workspaces.json");
    issues
        .into_iter()
        .filter_map(|entry| serde_json::from_value::<Trouble>(entry).ok())
        .filter(|issue| {
            registrations
                .as_ref()
                .map_or(true, |locations| listed_here(issue, &list, locations))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Condvar, Mutex};

    use super::{Trouble, trouble_line};
    use crate::always_on::{Bell, Ringer};

    type Tested<T = ()> = Result<T, Box<dyn std::error::Error>>;

    /// What the host can't do is in its directory, said once with the time
    /// it began however often it's met again, and gone once it works, so
    /// `runx status` and `runx loops` show it, never its log alone.
    #[test]
    fn what_the_host_can_t_do_is_kept_until_it_can() -> Tested {
        let home = tempfile::tempdir()?;
        let bell: Ringer = Arc::new((
            Mutex::new(Bell {
                home: home.path().to_path_buf(),
                ..Bell::default()
            }),
            Condvar::new(),
        ));
        let workspace = &super::path_location(std::path::Path::new("/work/acme"));
        super::super::write_list(home.path(), std::slice::from_ref(workspace))?;
        let name = runx_loops::LoopName::new("outreach")?;
        let feed = runx_loops::Feed {
            activation: "original".into(),
            connector: "mail".to_owned(),
            feed: "events".to_owned(),
        };
        let active = std::sync::atomic::AtomicBool::new(false);
        let retired = std::sync::atomic::AtomicBool::new(true);
        let kept = || -> Tested<Vec<Trouble>> {
            Ok(serde_json::from_slice(&std::fs::read(
                home.path().join(super::TROUBLES),
            )?)?)
        };
        super::troubled(
            &bell,
            workspace,
            Some(&name),
            Some((&feed, Some(&active))),
            Some("no term covers it".to_owned()),
        );
        super::troubled(
            &bell,
            workspace,
            Some(&name),
            Some((&feed, Some(&retired))),
            None,
        );
        let first = kept()?;
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].feed_activation.as_deref(), Some("original"));
        let next = runx_loops::Feed {
            activation: "replacement".into(),
            ..feed.clone()
        };
        super::troubled(
            &bell,
            workspace,
            Some(&name),
            Some((&next, Some(&active))),
            None,
        );
        assert_eq!(kept()?, first);
        assert_eq!(
            trouble_line(&first[0]),
            format!(
                "outreach in /work/acme can't read feed mail/events (since {}): no term covers it",
                first[0].since
            )
        );
        super::troubled(
            &bell,
            workspace,
            Some(&name),
            Some((&feed, Some(&active))),
            Some("no term covers it".to_owned()),
        );
        assert_eq!(
            kept()?,
            first,
            "met again, it's the one trouble since it began"
        );
        super::troubled(
            &bell,
            workspace,
            Some(&name),
            None,
            Some("its store is locked".to_owned()),
        );
        assert_eq!(kept()?.len(), 2);
        super::troubled(
            &bell,
            workspace,
            Some(&name),
            Some((&feed, Some(&active))),
            None,
        );
        super::troubled(&bell, workspace, Some(&name), None, None);
        super::troubled(
            &bell,
            workspace,
            Some(&name),
            Some((&feed, Some(&retired))),
            Some("late".into()),
        );
        assert!(kept()?.is_empty(), "what works again is no trouble");
        let replacement = runx_runtime::WorkspaceLocation {
            project: Some("/other/store".into()),
            ..workspace.clone()
        };
        let locations = std::slice::from_ref(&replacement);
        super::troubled(&bell, workspace, Some(&name), None, Some("before".into()));
        super::super::write_list(home.path(), locations)?;
        super::unlisted(&bell, &home.path().join("workspaces.json"), locations);
        assert!(kept()?.is_empty());
        super::troubled(
            &bell,
            &replacement,
            Some(&name),
            None,
            Some("current".into()),
        );
        super::run_troubled(&bell, &replacement, "same", Some("run".into()));
        super::troubled(
            &bell,
            &replacement,
            Some(&name),
            Some((&feed, Some(&active))),
            Some("store unavailable".into()),
        );
        let current = kept()?;
        let mut next = super::Bell {
            home: home.path().to_owned(),
            ..Default::default()
        };
        super::restore(&mut next);
        let recovered = kept()?;
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].location, replacement);
        assert_eq!(recovered[0].run.as_deref(), Some("same"));
        // Continue checking the original bell's registration fencing.
        super::keep(&*bell.0.lock().map_err(|_| "bell poisoned")?);
        assert_eq!(current.len(), 3);
        for why in [Some(String::from("retired")), None] {
            super::troubled(&bell, workspace, Some(&name), None, why.clone());
            super::run_troubled(&bell, workspace, "same", why.clone());
            super::troubled(
                &bell,
                workspace,
                Some(&name),
                Some((&feed, Some(&active))),
                why,
            );
            assert_eq!(kept()?, current);
        }
        Ok(())
    }
}
