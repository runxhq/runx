//! What runx says of itself: whether it's on for a workspace and serving
//! it, the lines `runx status` gives, and how its link stands.

use runx_loops::Trouble;
use runx_runtime::link::LinkStanding;
use runx_runtime::{WorkspaceEnv, WorkspaceLocation};

use super::sim::sim_said;
use super::troubles::{trouble_line, troubles};
use super::{dir, kept_port, login_unit, read_serving, running, serves, workspaces};

/// The always-on runx as a view of `workspace` reads it: whether it's on,
/// in its own words, and what it can't do for the workspace.
pub(crate) fn host(workspace: &WorkspaceEnv) -> runx_loops::Host {
    let here = super::served_location(workspace).ok();
    let troubles = troubles(workspace);
    runx_loops::Host {
        status: runx_contracts::views::HostStatus {
            on: on_here(workspace, &troubles).0,
            status: status_with(workspace, &troubles),
        },
        troubles: troubles
            .into_iter()
            .filter(|trouble| Some(&trouble.location) == here.as_ref())
            .collect(),
    }
}

/// The line saying runx isn't on for `workspace`, when it isn't: what a
/// command that asks for a wake says with its answer, since nothing wakes
/// until it is.
pub(crate) fn not_on_here(workspace: &WorkspaceEnv) -> Option<String> {
    if let Err(why) = super::service_status(&dir(workspace)) {
        return Some(format!("runx status is unknown: {why}"));
    }
    let (on, line) = on_here(workspace, &troubles(workspace));
    (!on).then_some(line)
}

/// Whether runx is on for `workspace`, running and serving it, and the line
/// that says how it stands: off; on; or on for other workspaces and not
/// this one, with what serves it.
fn on_here(workspace: &WorkspaceEnv, troubles: &[Trouble]) -> (bool, String) {
    let dir = dir(workspace);
    let active = match super::service_status(&dir) {
        Ok(active) => active,
        Err(why) => {
            return (
                running(&dir) && serves(workspace).unwrap_or(false),
                format!("runx status is unknown: {why}"),
            );
        }
    };
    let Some(serving) = read_serving(&dir).filter(|_| active) else {
        return (
            false,
            "runx is off: `runx on` runs your loops while this machine is awake".to_owned(),
        );
    };
    // What it serves is each listed workspace but those its pass keeps a
    // trouble for, said after it in their own words: counted from the list
    // and its troubles, so no read loads a workspace.
    let serving_what = match workspaces(&dir) {
        Ok(listed) => {
            let cant_serve = |location: &WorkspaceLocation| {
                troubles.iter().any(|trouble| {
                    trouble.location == *location
                        && trouble.loop_name.is_none()
                        && trouble.feed.is_none()
                        && trouble.run.is_none()
                })
            };
            format!(
                "serving {} workspace(s)",
                listed
                    .iter()
                    .filter(|location| !cant_serve(location))
                    .count()
            )
        }
        Err(why) => format!("serving what it can't tell: {why}"),
    };
    let served = serves(workspace);
    let here = match served {
        Ok(false) if workspace.paths().workspace_found() => {
            ", but not this workspace: `runx on` here serves it"
        }
        Ok(_) | Err(_) => "",
    };
    let sim = sim_said(workspace)
        .map(|said| {
            format!(
                ", in sim mode at {}{}",
                said.at,
                if said.holding {
                    ", holding for what waits on you"
                } else {
                    ""
                }
            )
        })
        .unwrap_or_default();
    (
        matches!(served, Ok(true)),
        format!(
            "runx is on (process {}, since {}), {serving_what}{here}{sim}",
            serving.pid, serving.started_at,
        ),
    )
}

/// A line saying whether runx is on, and when it is, how the local model it
/// keeps up stands; then whether it comes on at login.
pub(super) fn status_line(workspace: &WorkspaceEnv) -> String {
    status_with(workspace, &troubles(workspace))
}

/// `runx status`: the line, with each feed failure a loop's record holds
/// beside what the host reports, so one stays said while the host is off.
pub(super) fn status(workspace: &WorkspaceEnv) -> Result<String, String> {
    let mut issues = troubles(workspace);
    let result =
        super::service_status(&dir(workspace)).and_then(|_| local_feeds(workspace, &mut issues));
    let status = status_with(workspace, &issues);
    match result {
        Ok(()) => Ok(status + "\n"),
        Err(why) => Err(format!("{status}\n  {why}")),
    }
}

/// Enrich only the requesting project. A failed read cannot clear a
/// host notice, even if a different loop's record was available.
fn local_feeds(workspace: &WorkspaceEnv, issues: &mut Vec<Trouble>) -> Result<(), String> {
    if !workspace.paths().project().is_dir() {
        return Ok(());
    }
    let here = super::served_location(workspace)?;
    let loops = crate::loops::open(workspace)?;
    let names = loops.names_now().map_err(|error| error.to_string())?;
    issues.retain(|issue| {
        issue.location != here
            || issue.feed.is_none()
            || names
                .iter()
                .any(|name| issue.loop_name.as_deref() == Some(name.as_str()))
    });
    let mut errors = Vec::new();
    for name in names {
        let state = match loops.state_now(&name) {
            Ok(state) => state,
            Err(error) => {
                errors.push(error.to_string());
                continue;
            }
        };
        issues.retain(|issue| {
            issue.location != here
                || issue.feed.is_none()
                || issue.loop_name.as_deref() != Some(name.as_str())
                || issue.current_feed(&state)
        });
        for (feed, failure) in state.feeds_failing {
            issues.push(Trouble {
                location: here.clone(),
                feed_activation: None,
                loop_name: Some(name.to_string()),
                feed: Some(feed),
                run_progress: None,
                run: None,
                unheard: None,
                why: failure.why,
                since: failure.since,
            });
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n  "))
    }
}

fn status_with(workspace: &WorkspaceEnv, troubles: &[Trouble]) -> String {
    let dir = dir(workspace);
    // While it runs, how the local model it keeps up stands.
    let model = read_serving(&dir)
        .filter(|_| running(&dir))
        .and_then(|_| crate::local_model::read_state(&dir))
        .and_then(|state| crate::local_model::status_line(&state))
        .map(|line| format!("\n{line}"))
        .unwrap_or_default();
    let on = on_here(workspace, troubles).1 + &model;
    let binary = std::env::current_exe().unwrap_or_default();
    let troubles = troubles
        .iter()
        .map(|trouble| format!("\n  {}", trouble_line(trouble)))
        .collect::<String>();
    let link = if workspace.paths().home().join("link.json").exists() {
        format!("\n{}", link_line(workspace))
    } else {
        String::new()
    };
    format!(
        "{on}{troubles}{link}\n{}",
        crate::at_login::status_line(&dir, login_unit(workspace).as_ref(), &binary)
    )
}

/// How the link stands, as the always-on runx last said.
pub(super) const LINK: &str = "linked.json";

/// How this home's link stands: serving it, or connected to its relay, since
/// when, or why not.
pub(crate) fn link_line(workspace: &WorkspaceEnv) -> String {
    match super::service_status(&dir(workspace)) {
        Err(why) => return format!("link status is unknown: {why}"),
        Ok(false) => return "runx is off, so nothing reaches it: `runx on`".to_owned(),
        Ok(true) => (),
    }
    let served = matches!(
        runx_runtime::link::reach(workspace),
        Ok(Some(runx_runtime::link::Reach::Served(_)))
    );
    let LinkStanding {
        connected_since,
        why,
        ..
    } = link_standing(workspace);
    match (connected_since, why) {
        (Some(since), _) if served => format!("serving its link since {since}"),
        (Some(since), _) => format!("connected to its relay since {since}"),
        (None, Some(why)) if served => format!("not serving its link: {why}"),
        (None, Some(why)) => format!("not connected to its relay: {why}"),
        (None, None) if served => "starting to serve its link".to_owned(),
        (None, None) => "connecting to its relay".to_owned(),
    }
}

/// How the link stands, as the always-on runx last said of this link; nothing
/// while it's off, or while it hasn't yet said anything of this one.
pub(crate) fn link_standing(workspace: &WorkspaceEnv) -> LinkStanding {
    let dir = dir(workspace);
    let active = super::service_status(&dir);
    if !matches!(active, Ok(true)) {
        return LinkStanding {
            why: Some(active.err().map_or_else(
                || "runx is off".to_owned(),
                |why| format!("link status is unknown: {why}"),
            )),
            ..LinkStanding::default()
        };
    }
    let at = runx_runtime::link::reach(workspace)
        .ok()
        .flatten()
        .map(|reach| reach.address().to_owned());
    std::fs::read(dir.join(LINK))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<LinkStanding>(&bytes).ok())
        .filter(|standing| {
            standing.at == at
                && read_serving(&dir).is_some_and(|service| {
                    standing.current(workspace, service.pid)
                        && match service.link_policy {
                            Some(policy) => standing.browser_sign_in == Some(policy != "pairing"),
                            None => service.link_policy_error.is_some() && standing.why.is_some(),
                        }
                })
        })
        .unwrap_or_default()
}

/// Whether the always-on runx is on, its version, port and since when, and
/// whether it comes on at login.
pub(crate) fn runx_status(workspace: &WorkspaceEnv) -> runx_contracts::views::RunxStatus {
    let dir = dir(workspace);
    let serving = read_serving(&dir).filter(|_| running(&dir));
    runx_contracts::views::RunxStatus {
        on: serving.is_some(),
        version: env!("CARGO_PKG_VERSION").into(),
        port: serving
            .as_ref()
            .map(|serving| serving.port)
            .or_else(|| kept_port(&dir)),
        since: serving.map(|serving| serving.started_at),
        at_login: crate::at_login::kept(&dir).unwrap_or(false),
        sim: sim_said(workspace).map(|said| runx_contracts::views::SimClock {
            at: said.at.into(),
            holding: said.holding,
        }),
    }
}

/// How the model served on this machine answers, as runx last found it.
pub(crate) fn model_serving(workspace: &WorkspaceEnv) -> Option<crate::local_model::ModelState> {
    crate::local_model::read_state(&dir(workspace))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Condvar, Mutex};

    use crate::always_on::listing::loops_listed;
    use crate::always_on::{Bell, Ringer, dir, serve_workspace};

    type Tested<T = ()> = Result<T, Box<dyn std::error::Error>>;

    /// Whether runx is on is said for the workspace asking: an always-on
    /// running for its home that doesn't serve it is off for it, and its
    /// line says what serves it. A served folder that's gone isn't counted
    /// as served, and nothing is made where it was.
    #[test]
    fn runx_is_on_for_a_workspace_only_while_it_serves_it() -> Tested {
        use fs2::FileExt as _;
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let (home, served, unserved, moved) = (
            root.join("home"),
            root.join("served"),
            root.join("unserved"),
            root.join("moved"),
        );
        for workspace in [&served, &unserved, &moved] {
            std::fs::create_dir_all(workspace.join("skills"))?;
        }
        let workspace = |cwd: &std::path::Path| {
            super::WorkspaceEnv::from_admitted(std::collections::BTreeMap::from([
                ("RUNX_HOME".to_owned(), home.display().to_string()),
                ("RUNX_CWD".to_owned(), cwd.display().to_string()),
            ]))
        };
        let (served, unserved, moved_env) = (
            workspace(&served)?,
            workspace(&unserved)?,
            workspace(&moved)?,
        );
        serve_workspace(&served)?;
        serve_workspace(&moved_env)?;
        // It runs: its state written, and its lock held.
        let dir = dir(&served);
        std::fs::write(
            dir.join("state.json"),
            r#"{"pid": 4242, "port": 9, "started_at": "2026-11-22T10:00:00Z"}"#,
        )?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("lock"))?;
        lock.lock_exclusive()?;
        std::fs::rename(&moved, root.join("elsewhere"))?;
        // Its pass lists what it serves, and keeps the moved one's refusal.
        let bell: Ringer = Arc::new((
            Mutex::new(Bell {
                home: dir.clone(),
                ..Bell::default()
            }),
            Condvar::new(),
        ));
        loops_listed(&dir, &bell, &Mutex::default()).ok_or("the list didn't read")?;

        // Status discards an old host's cache without opening any other
        // project. Its registration may by now point at a different store.
        let cache = dir.join(super::super::troubles::TROUBLES);
        let mut entries: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(&cache)?)?;
        for location in [&served, &unserved, &moved_env] {
            entries.push(serde_json::json!({
                "workspace":location.location().workspace, "loop":"prior", "feed":"mail/inbox",
                "feed_activation":"retired","why":"obsolete outage","since":"2026-11-17T00:00:00Z"
            }));
        }
        std::fs::write(cache, serde_json::to_vec(&entries)?)?;
        let foreign = unserved.paths().project().join("kernel-v2.sqlite");
        assert!(!foreign.exists());
        assert!(!super::status(&served)?.contains("obsolete outage"));
        let (here, there) = (super::host(&served), super::host(&unserved));
        assert!(!here.status.status.contains("obsolete outage"));
        assert!(!there.status.status.contains("obsolete outage"));
        assert!(!foreign.exists());
        assert!(here.status.on, "{}", here.status.status);
        assert!(!there.status.on, "{}", there.status.status);
        let first = |line: &str| line.lines().next().unwrap_or_default().to_owned();
        assert_eq!(
            first(&here.status.status),
            "runx is on (process 4242, since 2026-11-22T10:00:00Z), serving 1 workspace(s)"
        );
        assert_eq!(
            first(&there.status.status),
            "runx is on (process 4242, since 2026-11-22T10:00:00Z), serving 1 workspace(s), but not this workspace: `runx on` here serves it"
        );
        let gone = moved.display();
        assert!(
            here.status
                .status
                .contains(&format!("\n  {gone} can't be served (since "))
                && here
                    .status
                    .status
                    .contains(&format!("): {gone} is gone, so runx runs nothing there")),
            "said once, as the pass keeps it: {}",
            here.status.status
        );
        assert_eq!(here.status.status.matches("is gone").count(), 1);
        assert!(!moved.exists(), "nothing is made where it was");
        // The feed reader fails before the store opens. This other
        // workspace sees the outage, but never recreates the missing one.
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let name = runx_loops::LoopName::new("mail")?;
        let feed = runx_loops::Feed {
            activation: "first".into(),
            connector: "test/mail".into(),
            feed: "inbox".into(),
        };
        super::super::feeds::read_feed(
            ((moved_env.location(), name.clone()), feed.clone()),
            Arc::clone(&bell),
            Arc::clone(&stop),
        );
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !super::troubles(&served)
            .iter()
            .any(|issue| issue.feed.is_some())
            && std::time::Instant::now() < until
        {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let status = super::status(&served)?;
        stop.store(true, std::sync::atomic::Ordering::Release);
        bell.1.notify_all();
        assert_eq!(
            status.matches("can't read feed test/mail/inbox").count(),
            1,
            "{status}"
        );
        assert!(!moved.exists());
        std::fs::create_dir_all(unserved.paths().project().join("kernel-v2.sqlite"))?;
        let unavailable = super::status(&unserved)
            .err()
            .ok_or("a directory cannot be opened as a store")?;
        assert!(
            unavailable.contains("can't read feed test/mail/inbox"),
            "{unavailable}"
        );
        super::super::troubles::troubled(
            &bell,
            &moved_env.location(),
            Some(&name),
            Some((&feed, None)),
            None,
        );
        assert!(!super::status(&served)?.contains("can't read feed test/mail/inbox"));
        // Forgotten, it's off the list, and the next pass lets its trouble go.
        assert!(super::super::forget_gone(&served, &moved)?);
        loops_listed(&dir, &bell, &Mutex::default()).ok_or("the list didn't read")?;
        let here = super::host(&served);
        assert!(
            !here.status.status.contains("is gone"),
            "{}",
            here.status.status
        );
        Ok(())
    }
}
