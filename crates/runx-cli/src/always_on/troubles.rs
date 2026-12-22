//! What the always-on can't do, by workspace, loop, feed, run and the path
//! it can't hear: held until it can, from when it began, and kept in its
//! directory for `runx status` and the views.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::Utc;
use runx_loops::{Feed, LoopName, Trouble};
use runx_runtime::{WorkspaceEnv, WorkspaceLocation};

use super::{Bell, Ringer, dir, running, write_atomic};

/// A trouble as a line of `runx status`.
pub(super) fn trouble_line(trouble: &Trouble) -> String {
    let workspace = trouble.workspace.display();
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
    workspace: &Path,
    name: Option<&LoopName>,
    feed: Option<(&Feed, Option<&AtomicBool>)>,
    why: Option<String>,
) {
    trouble(
        bell,
        Trouble {
            workspace: workspace.to_path_buf(),
            loop_name: name.map(ToString::to_string),
            feed: feed.map(|(feed, _)| feed.to_string()),
            feed_activation: feed.map(|(feed, _)| feed.activation.clone()),
            run: None,
            unheard: None,
            why: String::new(),
            since: String::new(),
        },
        why,
        feed.and_then(|(_, stop)| stop),
    );
}

/// Say that the host can't take run `run` of `workspace` on after a person
/// answered it, or, with no `why`, that it could.
pub(super) fn run_troubled(bell: &Ringer, workspace: &Path, run: &str, why: Option<String>) {
    trouble(
        bell,
        Trouble {
            workspace: workspace.to_path_buf(),
            loop_name: None,
            feed: None,
            feed_activation: None,
            run: Some(run.to_owned()),
            unheard: None,
            why: String::new(),
            since: String::new(),
        },
        why,
        None,
    );
}

/// Say that the host can't hear `path` of `workspace` change, or, with no
/// `why`, that it can again.
pub(super) fn unheard(bell: &Ringer, workspace: &Path, path: &Path, why: Option<String>) {
    trouble(
        bell,
        Trouble {
            workspace: workspace.to_path_buf(),
            loop_name: None,
            feed: None,
            feed_activation: None,
            run: None,
            unheard: Some(path.to_path_buf()),
            why: String::new(),
            since: String::new(),
        },
        why,
        None,
    );
}

/// Hold `what`'s trouble with `why`, from when it began, or let it go.
fn trouble(bell: &Ringer, what: Trouble, why: Option<String>, stopped: Option<&AtomicBool>) {
    let Ok(mut state) = bell.0.lock() else {
        return;
    };
    // Retirement clears this key under the same lock before a new
    // reader starts. Its predecessor can no longer publish or clear it.
    if stopped.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return;
    }
    let key = (
        what.workspace.display().to_string(),
        what.loop_name.clone(),
        what.feed.clone().zip(what.feed_activation.clone()),
        what.run.clone(),
        what.unheard.clone(),
    );
    let changed = match why {
        Some(why) => {
            let since = state.troubles.get(&key).map_or_else(
                || Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                |held| held.since.clone(),
            );
            let trouble = Trouble { why, since, ..what };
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
    state.troubles.retain(|_, trouble| {
        trouble.workspace == list
            || listed
                .iter()
                .any(|location| location.workspace == trouble.workspace)
    });
    if state.troubles.len() != before {
        keep(&state);
    }
}

/// Keep the troubles held in the host's directory, for `runx status` and
/// the views.
fn keep(state: &Bell) {
    let troubles = state.troubles.values().collect::<Vec<_>>();
    if let Ok(bytes) = serde_json::to_vec_pretty(&troubles) {
        let _ = write_atomic(&state.home.join(TROUBLES), &bytes);
    }
}

/// A trouble by its workspace, loop, feed, run and the path it can't hear.
pub(super) type TroubleKey = (
    String,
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
    let mut issues: Vec<Trouble> = std::fs::read(dir.join(TROUBLES))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    // A poll can finish between an edit and the next listing. The old
    // thread still has a live stop flag but no longer owns the feed.
    if issues.iter().any(|issue| issue.feed.is_some()) {
        let listed = super::workspaces(&dir).unwrap_or_default();
        issues.retain(|issue| {
            if issue.feed.is_none() {
                return true;
            }
            let check = |env: &WorkspaceEnv| {
                // Never recreate a forgotten project to read its status.
                env.paths().workspace().is_dir()
                    && env.paths().project().is_dir()
                    && match crate::loops::open(env) {
                        Ok(loops) => current_feed(&loops, issue),
                        Err(_) => true,
                    }
            };
            if issue.workspace == workspace.location().workspace {
                return check(workspace);
            }
            listed
                .iter()
                .find(|item| item.workspace == issue.workspace && item.workspace.is_dir())
                .and_then(|item| WorkspaceEnv::load_located(item).ok())
                .is_some_and(|env| check(&env))
        });
    }
    issues
}

fn current_feed(loops: &runx_loops::Loops, issue: &Trouble) -> bool {
    let (Some(name), Some(key), Some(activation)) =
        (&issue.loop_name, &issue.feed, &issue.feed_activation)
    else {
        return false;
    };
    let Ok(name) = LoopName::new(name) else {
        return false;
    };
    match loops.sources(&name) {
        Ok(sources) => sources
            .feeds
            .iter()
            .any(|feed| &feed.activation == activation && &feed.to_string() == key),
        Err(_) => true, // An unreadable store cannot disprove the outage.
    }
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
        let workspace = std::path::Path::new("/work/acme");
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
        Ok(())
    }
}
