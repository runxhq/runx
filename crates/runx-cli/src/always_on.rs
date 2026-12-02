//! The always-on runx (the loop contract §15): one per runx home, holding a
//! lock on a file in it, serving every workspace with a started loop, each
//! where it lies. Due loops and standalone runs share the host's active
//! slots. It sleeps until the earliest time anything can run,
//! and wakes sooner when a command here rings it, on a loopback port, after
//! changing something. A timed wait doesn't count the time a machine sleeps,
//! so it reads the wall clock again at least every minute: a sleeping
//! machine runs nothing, and on waking runx runs what came due, marked late.
//! Each feed a loop takes events from is read here on its own thread, held
//! open as long as its provider allows, and what arrives marks that loop due
//! (the loop contract's E4). Its port, kept in the home so its address stays
//! the same, also takes each loop's webhooks (§5.2): a request carrying a
//! loop's token puts its payload in that loop's inbox before it's answered.
//! `runx on` starts it, and asks once whether it comes on at login
//! (`at_login`); `runx off` asks it to stop, after which no loop claims a
//! wake and a wake in hand has a grace to end; `runx status` says what it's
//! doing. While it's on it keeps the configured local model up
//! (`local_model`). A home removed while it's on takes it off, within the
//! minute: it serves nothing there, and no one is left to say `runx off`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsString;
use std::io::Write as _;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration as StdDuration;

use chrono::{DateTime, Utc};
use fs2::FileExt;
use runx_contracts::{Answerers, RunDriver, RunState};
use runx_loops::{Feed, LoopName, Trouble};
use runx_runtime::link::LinkStanding;
use runx_runtime::orchestrator::DrivePolicy;
use runx_runtime::{ResumeRequest, WorkspaceEnv, WorkspaceLocation};
use serde::{Deserialize, Serialize};

/// The longest it waits before reading the wall clock again.
const MOST_WAIT: StdDuration = StdDuration::from_secs(60);

/// The file it notes it's running in, at most once in each `MOST_WAIT`.
const ALIVE: &str = "alive";
/// Where sim mode says the instant runx's clock stands at, and what it
/// holds for, for `runx status`, each runx of this home and stand-ins.
const SIM: &str = "sim.json";

/// How long since it last noted it was running before it wasn't: longer than
/// any turn of its loop takes, so only a stop or a sleeping machine is one.
const AWAY_AFTER: StdDuration = StdDuration::from_secs(180);
/// How long a feed's read may be held open while nothing arrives: within
/// the time a provider's call is given.
const FEED_WAIT: StdDuration = StdDuration::from_secs(50);
/// The least time between a feed's reads that found nothing, for a provider
/// that answers at once rather than holding the read.
const FEED_PACE: StdDuration = StdDuration::from_secs(30);
/// How long a feed that failed waits before it's read again, at first and
/// at most, doubling between.
const FEED_RETRY: (StdDuration, StdDuration) =
    (StdDuration::from_secs(30), StdDuration::from_secs(600));

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AlwaysOnPlan {
    /// Start it in the background, or with `foreground`, be it; with
    /// `at_login`, whether it comes on at login too.
    On {
        foreground: bool,
        at_login: Option<bool>,
        /// Sim mode (contracts/sim-mode.md): each due time runs at once, in
        /// order, as now, holding while the person has something to answer.
        sim: bool,
    },
    Off,
    Status,
}

pub fn parse_always_on_plan(args: &[OsString]) -> Result<AlwaysOnPlan, String> {
    let words = args
        .iter()
        .map(|arg| arg.to_str().ok_or("arguments must be UTF-8"))
        .collect::<Result<Vec<_>, _>>()?;
    let usage = || {
        "usage: runx on [--sim] [--foreground | --at-login | --not-at-login] | runx off | runx status"
            .to_owned()
    };
    match words.as_slice() {
        ["on", flags @ ..] => {
            let (mut foreground, mut at_login, mut sim) = (false, None, false);
            for flag in flags {
                match *flag {
                    "--sim" if !sim => sim = true,
                    "--foreground" if !foreground && at_login.is_none() => foreground = true,
                    "--at-login" if !foreground && at_login.is_none() => at_login = Some(true),
                    "--not-at-login" if !foreground && at_login.is_none() => at_login = Some(false),
                    _ => return Err(usage()),
                }
            }
            Ok(AlwaysOnPlan::On {
                foreground,
                at_login,
                sim,
            })
        }
        ["off"] => Ok(AlwaysOnPlan::Off),
        ["status"] => Ok(AlwaysOnPlan::Status),
        _ => Err(usage()),
    }
}

/// Where the always-on runx keeps its lock, its address, the workspaces it
/// serves and its log, in the runx home.
fn dir(workspace: &WorkspaceEnv) -> PathBuf {
    workspace.paths().home().join("always-on")
}

#[derive(Debug, Serialize, Deserialize)]
struct Serving {
    pid: u32,
    port: u16,
    started_at: String,
    #[serde(default)]
    sim: bool,
}

fn read_serving(dir: &Path) -> Option<Serving> {
    let bytes = std::fs::read(dir.join("state.json")).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Whether one holds the home's lock now.
fn running(dir: &Path) -> bool {
    let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lock"))
    else {
        return false;
    };
    match file.try_lock_exclusive() {
        Ok(()) => {
            let _ = FileExt::unlock(&file);
            false
        }
        Err(_) => true,
    }
}

/// The workspaces it serves, each where it lies: none before the first
/// starts a loop.
///
/// # Errors
///
/// Returns why the list is there but can't be read, which no one reads as
/// none, so nothing writes over it.
fn workspaces(dir: &Path) -> Result<Vec<WorkspaceLocation>, String> {
    let path = dir.join("workspaces.json");
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|error| format!("the workspaces runx serves, {}: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(format!(
            "reading the workspaces runx serves, {}: {error}",
            path.display()
        )),
    }
}

/// A workspace the always-on serves: where it lies, and it loaded there or
/// why it can't be.
pub(crate) type Listed = (PathBuf, Result<WorkspaceEnv, String>);

/// Every workspace the always-on runx of `workspace`'s home serves.
///
/// # Errors
///
/// Returns why the list of them can't be read.
pub(crate) fn listed(workspace: &WorkspaceEnv) -> Result<Vec<Listed>, String> {
    list_matching(workspace, None)
}

/// The operator surface may be scoped to one registered workspace while
/// the scheduler continues to serve all of them.
pub(crate) fn operator_workspaces(workspace: &WorkspaceEnv) -> Result<Vec<Listed>, String> {
    let scope = workspace.env().get("RUNX_CONTROL_WORKSPACE");
    let path = scope
        .map(|path| {
            Path::new(path)
                .canonicalize()
                .map_err(|error| format!("reading RUNX_CONTROL_WORKSPACE {path}: {error}"))
        })
        .transpose()?;
    list_matching(workspace, path.as_deref())
}

fn list_matching(workspace: &WorkspaceEnv, scope: Option<&Path>) -> Result<Vec<Listed>, String> {
    Ok(workspaces(&dir(workspace))?
        .into_iter()
        .filter(|location| scope.is_none_or(|path| path == location.workspace))
        .map(|location| {
            let loaded = WorkspaceEnv::load_located(&location).map_err(|error| error.to_string());
            (location.workspace, loaded)
        })
        .collect())
}

/// Every workspace the always-on runx of `workspace`'s home serves that
/// loads: one that doesn't is the trouble its loops' listing names.
///
/// # Errors
///
/// Returns why the list of them can't be read.
pub(crate) fn served(workspace: &WorkspaceEnv) -> Result<Vec<WorkspaceEnv>, String> {
    Ok(listed(workspace)?
        .into_iter()
        .filter_map(|(_, loaded)| loaded.ok())
        .collect())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let staged = path.with_extension("tmp");
    std::fs::write(&staged, bytes)
        .map_err(|error| format!("writing {}: {error}", staged.display()))?;
    std::fs::rename(&staged, path).map_err(|error| format!("writing {}: {error}", path.display()))
}

/// Where `workspace` lies as the always-on serves it: its directory, made
/// canonical, and its own state and receipt roots, so the host loads it
/// there and never where the host was started.
fn served_location(workspace: &WorkspaceEnv) -> Result<WorkspaceLocation, String> {
    let mut location = workspace.location();
    location.workspace = location
        .workspace
        .canonicalize()
        .map_err(|error| format!("reading {}: {error}", workspace.cwd().display()))?;
    Ok(location)
}

/// Whether the always-on runx of `workspace`'s home serves `workspace`: the
/// one check that every word saying so reads.
///
/// # Errors
///
/// Returns why the list it serves, or where `workspace` lies, can't be read.
pub(crate) fn serves(workspace: &WorkspaceEnv) -> Result<bool, String> {
    if !workspace.paths().workspace_found() {
        return Ok(false);
    }
    Ok(workspaces(&dir(workspace))?.contains(&served_location(workspace)?))
}

/// Serve `workspace` from now on: it joins the list, once, where it's set up
/// now, and the always-on runx is rung.
///
/// # Errors
///
/// Returns why it can't be: among them, the project runx is pinned to is
/// another served workspace's.
pub(crate) fn serve_workspace(workspace: &WorkspaceEnv) -> Result<(), String> {
    let dir = dir(workspace);
    std::fs::create_dir_all(&dir).map_err(|error| format!("making {}: {error}", dir.display()))?;
    let location = served_location(workspace)?;
    // Registration is one change at a time: two starts at once never lose
    // one. The home's workspace ids key a repository, every worktree one,
    // while a loop lives where it was started, so the host keeps its own.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("workspaces.lock"))
        .map_err(|error| format!("opening the workspaces' lock: {error}"))?;
    lock.lock_exclusive()
        .map_err(|error| format!("taking the workspaces' lock: {error}"))?;
    let mut served = workspaces(&dir)?;
    // A project is one workspace's state: another workspace pinned to it
    // would list and run that workspace's loops as its own.
    if let Some((owner, project)) = served.iter().find_map(|held| match &held.project {
        Some(project)
            if held.workspace != location.workspace && held.project == location.project =>
        {
            Some((&held.workspace, project))
        }
        _ => None,
    }) {
        return Err(format!(
            "runx serves the project at {} for {}: run this there, or give this folder a RUNX_PROJECT_DIR of its own",
            project.display(),
            owner.display(),
        ));
    }
    // runx set up in a folder makes the folder a workspace: turning runx
    // on there, linking it, or starting a loop is the person setting it up.
    let paths = workspace.paths();
    if !paths.set_up_workspace().map_err(|error| {
        format!(
            "making {} a workspace: {error}",
            paths.workspace().display()
        )
    })? {
        return Ok(());
    }
    if !served.contains(&location) {
        // A workspace is served once, as it's set up now: its project or
        // receipts named anew replace what it was served with.
        served.retain(|held| held.workspace != location.workspace);
        served.push(location);
        let bytes = serde_json::to_vec_pretty(&served).map_err(|error| error.to_string())?;
        write_atomic(&dir.join("workspaces.json"), &bytes)?;
    }
    drop(lock);
    ring(workspace);
    Ok(())
}

/// Tell the always-on runx something changed, when it's on.
pub(crate) fn ring(workspace: &WorkspaceEnv) {
    send(&dir(workspace), "ring");
}

/// Tell the host a connection was made, so it keeps it alive.
pub(crate) fn ring_connections(workspace: &WorkspaceEnv) {
    send(&dir(workspace), "ring/connections");
}

/// Wake the host for an admitted standalone submission from a run's own
/// connector. The run record owns the work even if the host is offline.
pub(crate) fn ring_submission(workspace: &WorkspaceEnv, run: String) {
    let Ok(body) = serde_json::to_vec(&(workspace.location(), run)) else {
        return;
    };
    send_request(&dir(workspace), "ring/submission", &body);
}

fn send(dir: &Path, word: &str) -> bool {
    send_request(dir, word, &[])
}

/// Say `word` to the always-on runx with `body`, carrying the home's token,
/// which only its user reads. Whether runx took it.
fn send_request(dir: &Path, word: &str, body: &[u8]) -> bool {
    let Some(serving) = read_serving(dir) else {
        return false;
    };
    let Ok(token) = std::fs::read_to_string(dir.join("token")) else {
        return false;
    };
    let token = token.trim();
    // A word counts once runx answers it: a request whose client is gone
    // before then is never taken.
    TcpStream::connect((Ipv4Addr::LOCALHOST, serving.port))
        .and_then(|mut stream| {
            let header = format!(
                "POST /{word} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nConnection: close\r\nAuthorization: Bearer {token}\r\n\r\n",
                body.len(),
            );
            let mut request = header.into_bytes();
            request.extend_from_slice(body);
            stream.write_all(&request)?;
            let mut answer = Vec::new();
            std::io::Read::read_to_end(&mut stream, &mut answer)?;
            Ok(answer)
        })
        .is_ok_and(|answer| answer.starts_with(b"HTTP/1.1 2"))
}

/// The address loop webhooks are taken at: `http://127.0.0.1:<port>`, once
/// the always-on runx has listened.
pub(crate) fn address(workspace: &WorkspaceEnv) -> Option<String> {
    kept_port(&dir(workspace)).map(|port| format!("http://127.0.0.1:{port}"))
}

/// The port the always-on runx listens on, kept from the first time it did.
fn kept_port(dir: &Path) -> Option<u16> {
    std::fs::read_to_string(dir.join("port"))
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Listen on the loopback at the port kept in `dir`, or, the first time, at
/// one the system gives, kept from then on: the address a tunnel in front of
/// a webhook, or a paired browser, knows stays the same.
fn listen(dir: &Path) -> Result<TcpListener, String> {
    if let Some(port) = kept_port(dir) {
        return TcpListener::bind((Ipv4Addr::LOCALHOST, port)).map_err(|error| {
            format!(
                "listening on the loopback at its port {port}: {error}. Free the port, or remove {} for a new one, which changes the address its webhooks are sent to",
                dir.join("port").display()
            )
        });
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .map_err(|error| format!("listening on the loopback: {error}"))?;
    let port = listener
        .local_addr()
        .map_err(|error| error.to_string())?
        .port();
    write_atomic(&dir.join("port"), port.to_string().as_bytes())?;
    Ok(listener)
}

/// This runx home's login unit, on a system runx writes one for.
fn login_unit(workspace: &WorkspaceEnv) -> Option<crate::at_login::Unit> {
    let os = crate::at_login::Os::current()?;
    let user = crate::at_login::UserDirs::from_env(workspace.env())?;
    let binary = std::env::current_exe().ok()?;
    Some(crate::at_login::unit(
        os,
        &user,
        workspace.paths().home(),
        &binary,
    ))
}

/// The always-on runx as a view of `workspace` reads it: whether it's on,
/// in its own words, and what it can't do for the workspace.
pub(crate) fn host(workspace: &WorkspaceEnv) -> runx_loops::Host {
    let here = workspace.location().workspace;
    let troubles = troubles(workspace);
    runx_loops::Host {
        status: runx_contracts::views::HostStatus {
            on: on_here(workspace, &troubles).0,
            status: status_with(workspace, &troubles),
        },
        troubles: troubles
            .into_iter()
            .filter(|trouble| trouble.workspace == here)
            .collect(),
    }
}

/// What every view was last told it all moved for: what runx kept of
/// itself, the day, when, and the loops it served.
struct Told {
    state: Vec<(std::path::PathBuf, u64, Option<std::time::SystemTime>)>,
    day: runx_loops::Range,
    at: DateTime<Utc>,
    served: BTreeSet<Key>,
}

impl Told {
    /// Whether what every view shows may have moved since without a store
    /// moving: what runx keeps of itself changed, the day turned, the loops
    /// it serves changed, or a loop's time came.
    fn stale(
        &self,
        state: &[(std::path::PathBuf, u64, Option<std::time::SystemTime>)],
        day: &runx_loops::Range,
        at: DateTime<Utc>,
        served: &BTreeMap<Key, Served>,
    ) -> bool {
        self.state != state
            || self.day != *day
            || !served.keys().eq(self.served.iter())
            || served
                .values()
                .any(|entry| entry.next > self.at && entry.next <= at)
    }
}

/// What runx keeps of itself in `dir`, two levels deep, as its views read it:
/// each entry's path, size and when it was written, its heartbeat aside,
/// which moves as it turns and is read for its age.
fn own_state(dir: &Path) -> Vec<(std::path::PathBuf, u64, Option<std::time::SystemTime>)> {
    let mut state = Vec::new();
    let list = |at: &Path, state: &mut Vec<_>| -> Vec<std::path::PathBuf> {
        let mut dirs = Vec::new();
        for entry in std::fs::read_dir(at).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.file_name().is_some_and(|name| name == ALIVE) {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if metadata.is_dir() {
                dirs.push(path.clone());
            }
            state.push((path, metadata.len(), metadata.modified().ok()));
        }
        dirs
    };
    for inner in list(dir, &mut state) {
        list(&inner, &mut state);
    }
    state.sort();
    state
}

/// The line saying runx isn't on for `workspace`, when it isn't: what a
/// command that asks for a wake says with its answer, since nothing wakes
/// until it is.
pub(crate) fn not_on_here(workspace: &WorkspaceEnv) -> Option<String> {
    let (on, line) = on_here(workspace, &troubles(workspace));
    (!on).then_some(line)
}

/// Whether runx is on for `workspace`, running and serving it, and the line
/// that says how it stands: off; on; or on for other workspaces and not
/// this one, with what serves it.
fn on_here(workspace: &WorkspaceEnv, troubles: &[Trouble]) -> (bool, String) {
    let dir = dir(workspace);
    let Some(serving) = read_serving(&dir).filter(|_| running(&dir)) else {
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
                    trouble.workspace == location.workspace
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
                    ", holding for your answer"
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
pub(crate) fn status_line(workspace: &WorkspaceEnv) -> String {
    status_with(workspace, &troubles(workspace))
}

/// `runx status`: the line, with each feed failure a loop's record holds
/// beside what the host reports, so one stays said while the host is off.
fn status(workspace: &WorkspaceEnv) -> Result<String, String> {
    let mut issues = troubles(workspace);
    if workspace.paths().project().is_dir() {
        let loops = crate::loops::open(workspace)?;
        let root = workspace.paths().workspace();
        for name in loops.names_now().map_err(|error| error.to_string())? {
            let state = loops.state_now(&name).map_err(|error| error.to_string())?;
            for (feed, failure) in state.feeds_failing {
                let recorded = Trouble {
                    workspace: root.to_path_buf(),
                    loop_name: Some(name.to_string()),
                    feed: Some(feed),
                    run: None,
                    unheard: None,
                    why: failure.why,
                    since: failure.since,
                };
                match issues.iter_mut().find(|issue| {
                    issue.workspace == recorded.workspace
                        && issue.loop_name == recorded.loop_name
                        && issue.feed == recorded.feed
                }) {
                    Some(held) => *held = recorded,
                    None => issues.push(recorded),
                }
            }
        }
    }
    Ok(status_with(workspace, &issues) + "\n")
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

pub fn run_native_always_on(plan: AlwaysOnPlan, workspace: &WorkspaceEnv) -> ExitCode {
    let result = match plan {
        AlwaysOnPlan::On {
            foreground: true,
            sim,
            ..
        } => serve(workspace, sim),
        AlwaysOnPlan::On {
            foreground: false,
            at_login,
            sim,
        } => serve_workspace(workspace).and_then(|()| start(workspace, at_login, sim)),
        AlwaysOnPlan::Off => stop(workspace),
        AlwaysOnPlan::Status => status(workspace),
    };
    match result {
        Ok(said) => crate::cli_io::write_stdout_code(&said, 0),
        Err(error) => crate::cli_io::write_stderr_code(&format!("runx: {error}\n"), 1),
    }
}

/// Start the always-on runx in the background, its output in its log, after
/// settling whether it comes on at login.
fn start(workspace: &WorkspaceEnv, at_login: Option<bool>, sim: bool) -> Result<String, String> {
    let dir = dir(workspace);
    std::fs::create_dir_all(&dir).map_err(|error| format!("making {}: {error}", dir.display()))?;
    let login = crate::at_login::settle(&dir, at_login, login_unit(workspace))?
        .map(|line| format!("{line}\n"))
        .unwrap_or_default();
    if running(&dir) {
        return Ok(login + &status_line(workspace) + "\n");
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("log"))
        .map_err(|error| format!("opening its log: {error}"))?;
    let program = std::env::current_exe().map_err(|error| format!("finding runx: {error}"))?;
    let mut command = std::process::Command::new(program);
    command
        .args(["on", "--foreground"])
        .args(sim.then_some("--sim"))
        .current_dir(workspace.cwd())
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone().map_err(|error| error.to_string())?)
        .stderr(log);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        // Its own process group, so the terminal's signals don't end it.
        command.process_group(0);
    }
    // It's on once its port serves, token and all, and it holds the home's
    // lock: looked at again as each of the home's files changes, and for
    // the last time once the runx started ends, as one that found another
    // on does.
    let (moved, heard) = std::sync::mpsc::channel::<bool>();
    let mut watcher = {
        let moved = moved.clone();
        notify::recommended_watcher(move |_| {
            let _ = moved.send(false);
        })
        .map_err(|error| format!("watching {}: {error}", dir.display()))?
    };
    notify::Watcher::watch(&mut watcher, &dir, notify::RecursiveMode::NonRecursive)
        .map_err(|error| format!("watching {}: {error}", dir.display()))?;
    let mut started = command
        .spawn()
        .map_err(|error| format!("starting runx: {error}"))?;
    std::thread::spawn(move || {
        let _ = started.wait();
        let _ = moved.send(true);
    });
    let until = std::time::Instant::now() + ON_WITHIN;
    loop {
        if read_serving(&dir).is_some() && running(&dir) {
            return Ok(login + &status_line(workspace) + "\n");
        }
        match heard.recv_timeout(until.saturating_duration_since(std::time::Instant::now())) {
            Ok(false) => {}
            Ok(true) | Err(_) => break,
        }
    }
    if read_serving(&dir).is_some() && running(&dir) {
        return Ok(login + &status_line(workspace) + "\n");
    }
    Err(format!(
        "runx didn't come on; its log is {}",
        dir.join("log").display()
    ))
}

/// How long `runx on` waits for the runx it starts to come on.
const ON_WITHIN: StdDuration = StdDuration::from_secs(5);
/// How long `runx off` waits for runx to finish the wake it's in.
const OFF_WITHIN: StdDuration = StdDuration::from_secs(60);

fn stop(workspace: &WorkspaceEnv) -> Result<String, String> {
    let dir = dir(workspace);
    let serving = read_serving(&dir);
    if !running(&dir) || !send(&dir, "off") {
        return Ok("runx is off\n".to_owned());
    }
    // It's off once its process ended, its port and every file it held
    // closed with it, as the OS tells: the lock it lets go of first says
    // only that it's ending.
    #[cfg(unix)]
    if let Some(serving) = serving {
        let ended = runx_runtime::ended_within(serving.pid, OFF_WITHIN)
            .map_err(|error| format!("watching runx end: {error}"))?;
        return Ok(if ended {
            "runx is off\n".to_owned()
        } else {
            "runx is finishing the wake it's in, then goes off\n".to_owned()
        });
    }
    #[cfg(not(unix))]
    let _ = serving;
    // Without its process to watch, it's off once the home's lock is free.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lock"))
        .map_err(|error| format!("opening its lock: {error}"))?;
    let (freed, off) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        if lock.lock_exclusive().is_ok() {
            let _ = FileExt::unlock(&lock);
            let _ = freed.send(());
        }
    });
    Ok(match off.recv_timeout(OFF_WITHIN) {
        Ok(()) => "runx is off\n".to_owned(),
        Err(_) => "runx is finishing the wake it's in, then goes off\n".to_owned(),
    })
}

#[derive(Default)]
struct Bell {
    /// A command here changed something: every loop not in a pass is passed.
    rung: bool,
    /// The OS told of something a view, what waits on the person or a loop
    /// reads: a turn, which passes no loop for it.
    heard: bool,
    /// A slot opened or a standalone run was queued.
    dispatch_changed: bool,
    /// A connection was made or refreshed: when each is kept alive is read
    /// again.
    connections: bool,
    /// Loops a feed put events in the inbox of: each is passed.
    due: BTreeSet<Key>,
    off: bool,
    max_active: usize,
    active: usize,
    active_runs: BTreeSet<Arc<RunKey>>,
    queued: RunQueue,
    /// Going off or giving way to a new binary: no new work starts.
    draining: bool,
    /// Set as it drains: a run being driven admits no further step, and
    /// stays where it is for the runx that comes next to drive on, so a
    /// long run holds the drain only through the step it's in.
    giving_way: Arc<AtomicBool>,
    /// What it couldn't do, until it does, by workspace, loop and feed,
    /// kept in `troubles.json` in its directory as it changes.
    troubles: BTreeMap<TroubleKey, Trouble>,
    home: PathBuf,
    /// When it last wasn't running, from and until: off, stopped or asleep.
    /// A clock's wake that came due in between is late for that.
    away: Option<(DateTime<Utc>, DateTime<Utc>)>,
}

/// When the next of this home's connections is due a refresh to keep it
/// alive, when any is.
fn keep_alive_next(workspace: &WorkspaceEnv) -> Option<DateTime<Utc>> {
    let connections = runx_runtime::connections::list(workspace.paths()).ok()?;
    let now = Utc::now().timestamp_millis();
    runx_runtime::connections::keep_alive_due(&connections, now)
        .into_values()
        .min()
        .and_then(DateTime::<Utc>::from_timestamp_millis)
}

/// Refresh each connection whose time to be kept alive came, saying any its
/// provider ended.
fn keep_connections_alive(workspace: &WorkspaceEnv) {
    use runx_runtime::connections::{ConnectionFault, keep_alive, keep_alive_due, list};
    let paths = workspace.paths();
    let Ok(connections) = list(paths) else {
        return;
    };
    let now = Utc::now().timestamp_millis();
    for (id, due) in keep_alive_due(&connections, now) {
        if due > now {
            continue;
        }
        match keep_alive(paths, workspace.env(), &id) {
            Ok(()) => {}
            Err(fault @ ConnectionFault::Ended { .. }) => log(&fault.to_string()),
            Err(fault) => log(&format!("keeping {id} alive: {fault}")),
        }
    }
}

/// A trouble as a line of `runx status`.
fn trouble_line(trouble: &Trouble) -> String {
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
fn troubled(
    bell: &Ringer,
    workspace: &Path,
    name: Option<&LoopName>,
    feed: Option<&Feed>,
    why: Option<String>,
) {
    trouble(
        bell,
        Trouble {
            workspace: workspace.to_path_buf(),
            loop_name: name.map(ToString::to_string),
            feed: feed.map(ToString::to_string),
            run: None,
            unheard: None,
            why: String::new(),
            since: String::new(),
        },
        why,
    );
}

/// Say that the host can't take run `run` of `workspace` on after a person
/// answered it, or, with no `why`, that it could.
fn run_troubled(bell: &Ringer, workspace: &Path, run: &str, why: Option<String>) {
    trouble(
        bell,
        Trouble {
            workspace: workspace.to_path_buf(),
            loop_name: None,
            feed: None,
            run: Some(run.to_owned()),
            unheard: None,
            why: String::new(),
            since: String::new(),
        },
        why,
    );
}

/// Say that the host can't hear `path` of `workspace` change, or, with no
/// `why`, that it can again.
fn unheard(bell: &Ringer, workspace: &Path, path: &Path, why: Option<String>) {
    trouble(
        bell,
        Trouble {
            workspace: workspace.to_path_buf(),
            loop_name: None,
            feed: None,
            run: None,
            unheard: Some(path.to_path_buf()),
            why: String::new(),
            since: String::new(),
        },
        why,
    );
}

/// Hold `what`'s trouble with `why`, from when it began, or let it go.
fn trouble(bell: &Ringer, what: Trouble, why: Option<String>) {
    let Ok(mut state) = bell.0.lock() else {
        return;
    };
    let key = (
        what.workspace.display().to_string(),
        what.loop_name.clone(),
        what.feed.clone(),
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
        let troubles = state.troubles.values().collect::<Vec<_>>();
        if let Ok(bytes) = serde_json::to_vec_pretty(&troubles) {
            let _ = write_atomic(&state.home.join(TROUBLES), &bytes);
        }
    }
}

/// A trouble by its workspace, loop, feed, run and the path it can't hear.
type TroubleKey = (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<PathBuf>,
);

const TROUBLES: &str = "troubles.json";

/// How the link stands, as the always-on runx last said.
const LINK: &str = "linked.json";

/// How this home's link stands: serving it, or connected to its relay, since
/// when, or why not.
pub(crate) fn link_line(workspace: &WorkspaceEnv) -> String {
    if !running(&dir(workspace)) {
        return "runx is off, so nothing reaches it: `runx on`".to_owned();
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
    if !running(&dir) {
        return LinkStanding {
            why: Some("runx is off".to_owned()),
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
        .filter(|standing| standing.at == at)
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

/// Come on, if runx is off, so it holds the link; and take a new code now.
pub(crate) fn start_for_link(workspace: &WorkspaceEnv) -> Result<(), String> {
    if !running(&dir(workspace)) {
        start(workspace, None, false)?;
    }
    ring(workspace);
    Ok(())
}

/// What the always-on runx serving `workspace` can't do now, when it's on.
pub(crate) fn troubles(workspace: &WorkspaceEnv) -> Vec<Trouble> {
    let dir = dir(workspace);
    if !running(&dir) {
        return Vec::new();
    }
    std::fs::read(dir.join(TROUBLES))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Hold the store of each workspace at `locations`, and let go of those no
/// longer among them. Each store held keeps the models it's read for, swept
/// each longest wait, so every read of it in this process works out only
/// what moved.
/// A workspace held anew has the window its model reads asked of its
/// provider now, once a process, never on a turn's path. Whether what's held
/// changed.
fn hold_stores(
    stores: &mut BTreeMap<WorkspaceLocation, Arc<runx_runtime::KernelStore>>,
    locations: &[WorkspaceLocation],
) -> bool {
    let held = stores.len();
    stores.retain(|location, _| locations.contains(location));
    let mut changed = stores.len() != held;
    for location in locations {
        if !stores.contains_key(location)
            && let Ok(workspace) = WorkspaceEnv::load_located(location)
            && let Ok(store) = runx_runtime::KernelStore::for_project(
                &runx_runtime::RunxPaths::resolve(workspace.env(), workspace.cwd()),
            )
        {
            store.keep_models();
            stores.insert(location.clone(), store);
            changed = true;
            // The conversation's model: the one chosen for it, else the default.
            std::thread::spawn(move || {
                let (env, cwd) = (workspace.env(), workspace.cwd());
                let model = runx_runtime::chosen_model(env, cwd, "runx/agent", "converse")
                    .unwrap_or_default();
                let _room = runx_runtime::ConversationRoom::for_model(env, cwd, &model);
            });
        }
    }
    changed
}

/// What waits on the person, worked out on a thread of its own so no pass
/// waits on it: rung on a turn after what it read may have moved, and the
/// first instant to come at which what it read shows something else with
/// nothing moving.
struct Attention {
    ring: std::sync::mpsc::Sender<()>,
    deadline: Arc<Mutex<Option<std::time::SystemTime>>>,
}

/// Each ring, however many came while it read, has it read the day across
/// what runx serves again, and give the link what it finds while the link
/// has someone to tell: the link tells its browsers, served or relayed, only
/// when that changed. Why it couldn't is said once for each reason.
fn attender(home: WorkspaceEnv, link: runx_runtime::link::LinkHolder) -> Attention {
    let (ring, rung) = std::sync::mpsc::channel::<()>();
    let deadline = Arc::new(Mutex::new(None));
    let next = Arc::clone(&deadline);
    let attending = move || {
        let mut unattended: Option<String> = None;
        while rung.recv().is_ok() {
            while rung.try_recv().is_ok() {}
            // With no link, nothing is read, and no deadline is waited for:
            // a link made is runx's own state moving.
            if runx_runtime::link::reach(&home).ok().flatten().is_none() {
                if let Ok(mut deadline) = next.lock() {
                    *deadline = None;
                }
                continue;
            }
            let attended = crate::control::attention(&home, runx_loops::now());
            if let Ok(mut deadline) = next.lock() {
                *deadline = attended.as_ref().ok().and_then(|(_, until)| *until);
            }
            let why = attended.map(|(waiting, _)| link.attend(waiting)).err();
            if why != unattended {
                if let Some(why) = &why {
                    log(&format!("reading what waits on the person: {why}"));
                }
                unattended = why;
            }
        }
    };
    if let Err(error) = std::thread::Builder::new()
        .name("runx-attention".to_owned())
        .spawn(attending)
    {
        log(&format!("reading what waits on the person: {error}"));
    }
    Attention { ring, deadline }
}

fn log(line: &str) {
    let _ = crate::cli_io::write_stdout(&format!(
        "{} {line}\n",
        Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    ));
}

/// Be the always-on runx, in this process, until asked to stop.
fn serve(workspace: &WorkspaceEnv, sim: bool) -> Result<String, String> {
    let max_active = runx_runtime::settings::Count::ActiveRuns
        .read(workspace.env())
        .map(|count| usize::try_from(count.get()).unwrap_or(usize::MAX))
        .map_err(|error| error.to_string())?;
    let dir = dir(workspace);
    std::fs::create_dir_all(&dir).map_err(|error| format!("making {}: {error}", dir.display()))?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lock"))
        .map_err(|error| format!("opening its lock: {error}"))?;
    if lock.try_lock_exclusive().is_err() {
        return Ok(status_line(workspace) + "\n");
    }
    // runx says it's on once its port serves, token and all: what a runx
    // that ended without going off left says nothing until then.
    let _ = std::fs::remove_file(dir.join("state.json"));
    // While it serves, stores' connections are held between the calls that
    // reach them, and as it ends, however it ends, each is let go.
    let _holding = runx_runtime::Holding::begin();
    // Each served workspace's store, held open while it's served, from
    // before anything can read it: a view, a command, a pass or what waits
    // on the person never opens it again.
    let mut stores: BTreeMap<WorkspaceLocation, Arc<runx_runtime::KernelStore>> = BTreeMap::new();
    let _ = hold_stores(&mut stores, &workspaces(&dir).unwrap_or_default());
    let listener = listen(&dir)?;
    let port_number = listener
        .local_addr()
        .map_err(|error| error.to_string())?
        .port();
    let mut model = Some(crate::local_model::Keeper::start(
        &dir,
        workspace.env().clone(),
        workspace.cwd().to_path_buf(),
    ));
    // A host starting knows of no trouble until it meets one.
    let _ = std::fs::remove_file(dir.join(TROUBLES));
    let simulating = sim;
    let mut sim = sim.then(|| Sim::start(&dir)).transpose()?;
    let provider_clock = if simulating {
        runx_runtime::simulation::SimulationProvider::configured(workspace)?
    } else {
        None
    };
    let bell = Arc::new((
        Mutex::new(Bell {
            home: dir.clone(),
            max_active,
            ..Bell::default()
        }),
        Condvar::new(),
    ));
    // What another process commits, a person edits and a driver's end are
    // heard from the OS: what every served workspace's views read that
    // nothing in this process tells of.
    let watch = crate::watch::Watch::new(
        workspace.paths().config_file(),
        workspace.paths().home().to_path_buf(),
    );
    // Each served workspace's loops as last listed, listed again once its
    // store or its loops' files moved: what a turn serves, and what a
    // webhook's token is looked up in.
    let listings: Listings = Arc::default();
    let port = serve_port(
        workspace,
        listener,
        &bell,
        &dir,
        Arc::new(watch.answerer()),
        Arc::clone(&listings),
    )?;
    // Whoever watches a view hears it moved as each run records what it does,
    // in any store this process writes, and as each driver here begins and
    // ends, not only as the pass driving it ends: the views that read that
    // store, and those that name none.
    // What waits on the person is read again on the turn after.
    let stores_moved = Arc::new(AtomicBool::new(true));
    let moved_here = port.teller();
    let heard = Arc::clone(&stores_moved);
    runx_runtime::KernelStore::on_moved(move |path| {
        heard.store(true, Ordering::Relaxed);
        moved_here(runx_runtime::adapters::mcp::Moved::Store(
            runx_runtime::KernelStore::key_of(path),
        ));
    });
    // What the OS tells of, as a commit here does, and a turn after it.
    {
        let (told, moved, ringer) = (port.teller(), Arc::clone(&stores_moved), Arc::clone(&bell));
        watch.hear(move |heard| heard_from_os(heard, &told, &moved, &ringer));
    }
    let serving = Serving {
        pid: std::process::id(),
        port: port_number,
        started_at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        sim: simulating,
    };
    write_atomic(
        &dir.join("state.json"),
        &serde_json::to_vec_pretty(&serving).map_err(|error| error.to_string())?,
    )?;
    log(&format!("on, process {}, port {port_number}", serving.pid));
    // Heard from once it's on: watching what it serves waits on nothing of
    // its coming on.
    watch.serve(&stores);
    recover_runs(workspace, &bell);
    // The link: served, or the relay's connection, held while runx is on, and
    // a session of the port's control server for each linked client's.
    let link = {
        let home = workspace.clone();
        runx_runtime::link::hold(
            &port,
            workspace.clone(),
            dir.join(LINK),
            Arc::new(move || crate::person::actor(&home)),
            Arc::new(|line: &str| log(line)),
            APP,
        )
    };
    // runx weighs the skills it bundles once a process; doing it now spares
    // the first read of runx://skills the wait. A failure here is the view's
    // to say when it's read.
    std::thread::spawn(|| {
        let _weighed = runx_runtime::bundled_skills();
    });
    let binary = Binary::now();
    let mut served: BTreeMap<Key, Served> = BTreeMap::new();
    runx_runtime::adapters::javascript::keep_a_spare_worker();
    let attention = attender(workspace.clone(), link.clone());
    // What every view was last told it all moved for, and what tells a store's
    // views it moved.
    let mut told: Option<Told> = None;
    let tell = port.teller();
    // When what no read asked for was last let go.
    let mut swept_at: Option<DateTime<Utc>> = None;
    // Each feed being read, by its loop, and the word that stops it.
    let mut readers: BTreeMap<(Key, Feed), Arc<AtomicBool>> = BTreeMap::new();
    // What each loop's pass found, sent before it rings the bell.
    let (found, ended) = std::sync::mpsc::channel::<(Key, PassEnd)>();
    let take_ended = |served: &mut BTreeMap<Key, Served>| {
        let now = runx_loops::now();
        for (key, next) in ended.try_iter() {
            if let Some(entry) = served.get_mut(&key) {
                entry.ended(next, now, simulating);
            }
        }
    };
    let in_pass = |served: &BTreeMap<Key, Served>| served.values().any(|entry| entry.in_pass);
    let mut rung = true;
    // When the next connection is kept alive, read as it starts and each
    // time one is made or refreshed.
    let mut connections_moved = true;
    let mut keep_alive: Option<DateTime<Utc>> = None;
    let keeping = Arc::new(AtomicBool::new(false));
    // With just one slot, a due loop and a queued run take turns.
    let mut prefer_run = false;
    // When it last ran, as the last runx here noted it, then as this one
    // turns; and when this one last noted it.
    let mut ran_at = last_alive(&dir);
    let mut noted_at: Option<DateTime<Utc>> = None;
    // When it last looked for a session whose process left it open.
    let mut sessions_at: Option<DateTime<Utc>> = None;
    let mut clock_problem: Option<String> = None;
    loop {
        let now = Utc::now();
        if let Some(from) = ran_at.filter(|ran_at| away_between(*ran_at, now)) {
            log(&format!(
                "wasn't running from {} until now",
                from.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            ));
            if let Ok(mut state) = bell.0.lock() {
                state.away = Some((from, now));
            }
        }
        ran_at = Some(now);
        if noted_at.is_none_or(|noted_at| {
            (now - noted_at)
                .to_std()
                .is_ok_and(|since| since >= MOST_WAIT)
        }) {
            let _ = std::fs::write(dir.join(ALIVE), runx_loops::stamp(now));
            noted_at = Some(now);
        }
        // A session's process can end without a word, killed or crashed, so
        // what it left open is looked for while runx is on, not only as it
        // starts (surface.md section 4).
        if sessions_at.is_none_or(|sessions_at| {
            (now - sessions_at)
                .to_std()
                .is_ok_and(|since| since >= MOST_WAIT)
        }) {
            recover_sessions(workspace, &bell);
            sessions_at = Some(now);
        }
        take_ended(&mut served);
        // A store this process commits to tells its views as it commits, and
        // the OS tells of the rest: what another process committed, a driver
        // that began or ended, a file a person edits. Every view is told it
        // all moved when what runx keeps of itself moved (what it serves,
        // its troubles, the link, sim mode's clock), the day turned or a
        // loop's time came; and a view whose deadline came is told as a turn
        // passes.
        let state = own_state(&dir);
        let day = runx_loops::home::day_of(now);
        let at = runx_loops::now();
        let mut attend = stores_moved.swap(false, Ordering::Relaxed);
        if told
            .as_ref()
            .is_none_or(|told| told.stale(&state, &day, at, &served))
        {
            port.changed();
            attend = true;
            told = Some(Told {
                state,
                day,
                at,
                served: served.keys().cloned().collect(),
            });
        }
        tell(runx_runtime::adapters::mcp::Moved::Observed);
        // What no read of a served store asked for in this longest wait or
        // the one before is let go, so a model nothing reads holds no memory.
        // It frees memory, and changes nothing anyone sees.
        if swept_at.is_none_or(|swept_at| {
            (now - swept_at)
                .to_std()
                .is_ok_and(|since| since >= MOST_WAIT)
        }) {
            swept_at = Some(now);
            for store in stores.values() {
                store.sweep();
            }
            runx_runtime::sweep_held();
        }
        link.kick();
        // What waits on the person is worked out again, apart, when a store
        // moved, anything did, or its deadline came.
        attend |= attention
            .deadline
            .lock()
            .ok()
            .and_then(|deadline| *deadline)
            .is_some_and(|deadline| deadline <= std::time::SystemTime::from(at));
        if attend {
            let _ = attention.ring.send(());
        }
        if !holds_home(&dir, &lock)
            && let Ok(mut state) = bell.0.lock()
        {
            log("its home is gone: going off");
            state.off = true;
            bell.1.notify_all();
        }
        if off(&bell) {
            drain(&bell);
            // Each run that ends rings the bell as it lets go.
            pause(&bell, OFF_GRACE, |state| state.active == 0);
            if active(&bell) {
                log("off: a run still being driven is left for recovery");
            }
            if sim.take().is_some() {
                runx_runtime::stand_clock_at(None);
            }
            break;
        }
        // A new runx binary takes over once no pass and no answered run is
        // in hand, so nothing runs on a half-upgraded runx; a run being
        // driven stops before its next step, and it and the waiting runs are
        // records it drives on.
        let upgrading = binary.changed();
        if upgrading && drain(&bell) {
            log(
                "a new runx binary is in place: it starts once each run being driven ends the step it's in",
            );
        }
        if upgrading && !active(&bell) {
            let _ = std::fs::remove_file(dir.join("state.json"));
            log("a new runx binary is in place: starting it");
            // The model runx serves stops, and the new runx starts it.
            if let Some(model) = model.take() {
                model.stop();
            }
            drop(lock);
            return Err(binary.replace(sim.is_some()));
        }
        if prefer_run && dispatch_run(&bell) {
            prefer_run = false;
        }
        if !upgrading && let Some(listed) = loops_listed(&dir, &bell, &listings) {
            let now = runx_loops::now();
            served.retain(|key, entry| entry.in_pass || listed.contains_key(key));
            let locations = listed
                .keys()
                .map(|(location, _)| location.clone())
                .collect::<Vec<_>>();
            // Heard as what it serves changes: a turn never waits on hearing.
            if hold_stores(&mut stores, &locations) {
                watch.serve(&stores);
            }
            // Each feed a served loop takes events from is read on its own;
            // a feed no loop takes any longer stops after its read.
            let feeding = listed
                .iter()
                .flat_map(|(key, feeds)| feeds.iter().map(|feed| (key.clone(), feed.clone())))
                .collect::<BTreeSet<_>>();
            let readers_before = readers.len();
            readers.retain(|reading, stop: &mut Arc<AtomicBool>| {
                let keep = feeding.contains(reading);
                if !keep {
                    stop.store(true, Ordering::Relaxed);
                }
                keep
            });
            // A feed stopped hears it on the bell it waits on.
            if readers.len() < readers_before {
                bell.1.notify_all();
            }
            if provider_clock.is_none() {
                for reading in &feeding {
                    if !readers.contains_key(reading) {
                        let stop = Arc::new(AtomicBool::new(false));
                        readers.insert(reading.clone(), Arc::clone(&stop));
                        read_feed(reading.clone(), Arc::clone(&bell), stop);
                    }
                }
            }
            for key in listed.into_keys() {
                let entry = served.entry(key).or_insert(Served {
                    in_pass: false,
                    next: now,
                });
                if rung {
                    entry.next = entry.next.min(now);
                }
            }
            if sim.is_none() {
                let mut due: Vec<_> = served
                    .iter_mut()
                    .filter(|(_, entry)| !entry.in_pass && entry.next <= now)
                    .collect();
                due.sort_by_key(|(_, entry)| entry.next);
                for (key, entry) in due {
                    let Some(slot) = ActiveRun::start_pass(&bell) else {
                        break;
                    };
                    entry.started();
                    prefer_run = true;
                    pass(key.clone(), slot, found.clone());
                }
            }
            // Drain the simulated provider and its feed pages before jumping
            // to a later instant. A wall-time feed reader may not have taken
            // these events yet, even if the provider has delivered them.
            if let Some(sim) = sim.as_mut() {
                let held = sim.holding();
                let idle = !in_pass(&served) && (!active(&bell) || provider_clock.is_none());
                let holding = idle && sim.holds(workspace, now)?;
                if holding != held {
                    port.changed();
                }
                let mut provider_due = None;
                if let Some(provider) = &provider_clock
                    && idle
                    && !holding
                {
                    let synced = provider
                        .settle(sim.at.timestamp_millis())
                        .and_then(|due| {
                            due.map(|millis| {
                                DateTime::from_timestamp_millis(millis).ok_or_else(|| {
                                    "simulation provider returned a deadline past any time"
                                        .to_owned()
                                })
                            })
                            .transpose()
                        })
                        .and_then(|due| {
                            take_sim_feeds(&feeding, &mut served, sim.at)?;
                            Ok(due)
                        });
                    match synced {
                        Ok(due) => {
                            provider_due = due;
                            clock_problem.take();
                        }
                        Err(why) => {
                            if clock_problem.as_ref() != Some(&why) {
                                log(&format!("simulation clock held: {why}"));
                            }
                            clock_problem = Some(why);
                        }
                    }
                }
                let loop_due = served
                    .iter()
                    .filter(|(_, entry)| !entry.in_pass && entry.next < DateTime::<Utc>::MAX_UTC)
                    .min_by_key(|(_, entry)| entry.next)
                    .map(|(key, entry)| (key.clone(), entry.next));
                let next = loop_due
                    .as_ref()
                    .map(|(_, due)| *due)
                    .into_iter()
                    .chain(provider_due)
                    .min();
                sim.expect(next)?;
                if idle && !holding && clock_problem.is_none() {
                    if let Some(provider_time) = provider_due
                        && loop_due.as_ref().is_none_or(|(_, at)| *at >= provider_time)
                    {
                        sim.advance(provider_time)?;
                    } else if let Some((key, due)) = loop_due
                        && let Some(slot) = ActiveRun::start_pass(&bell)
                    {
                        sim.advance(due)?;
                        if let Some(entry) = served.get_mut(&key) {
                            entry.started();
                        }
                        prefer_run = true;
                        pass(key, slot, found.clone());
                    }
                }
            }
        }
        while dispatch_run(&bell) {
            prefer_run = false;
        }
        // The next loop due, and the first instant a view held, or what
        // waits on the person, shows something else with nothing moving.
        let shown_until = port
            .deadline()
            .into_iter()
            .chain(
                attention
                    .deadline
                    .lock()
                    .ok()
                    .and_then(|deadline| *deadline),
            )
            .min()
            .map(DateTime::<Utc>::from);
        // Each connection is kept alive before its idle window closes, on a
        // thread of its own, which rings the bell as it ends.
        if std::mem::take(&mut connections_moved) {
            keep_alive = keep_alive_next(workspace);
        }
        if keep_alive.is_some_and(|at| at <= Utc::now()) && !keeping.swap(true, Ordering::AcqRel) {
            keep_alive = None;
            let (home, keeping, bell) =
                (workspace.clone(), Arc::clone(&keeping), Arc::clone(&bell));
            std::thread::spawn(move || {
                keep_connections_alive(&home);
                keeping.store(false, Ordering::Release);
                let (state, signal) = &*bell;
                if let Ok(mut state) = state.lock() {
                    state.connections = true;
                }
                signal.notify_all();
            });
        }
        let earliest = served
            .values()
            .filter(|entry| !entry.in_pass)
            .map(|entry| entry.next)
            .chain(shown_until)
            .chain(keep_alive)
            .min();
        // In sim mode nothing waits on the wall clock: the next due time is
        // taken at once, unless a pass is in hand, the person has something
        // to answer, or nothing is due, when it waits for the bell.
        let (state, signal) = &*bell;
        let held = state.lock().map_err(|_| "its bell broke".to_owned())?;
        let wait = match &sim {
            _ if !held.can_start() => MOST_WAIT,
            Some(_) if clock_problem.is_some() => StdDuration::from_secs(1),
            Some(sim)
                if !in_pass(&served)
                    && !sim.holding()
                    && sim.next.is_some()
                    && (provider_clock.is_none() || held.active == 0) =>
            {
                StdDuration::ZERO
            }
            Some(_) => MOST_WAIT,
            None => earliest
                .map(|next| (next - Utc::now()).to_std().unwrap_or(StdDuration::ZERO))
                .unwrap_or(MOST_WAIT)
                .min(MOST_WAIT),
        };
        let mut held = signal
            .wait_timeout_while(held, wait, |bell| {
                !bell.rung
                    && !bell.heard
                    && !bell.dispatch_changed
                    && !bell.connections
                    && !bell.off
                    && bell.due.is_empty()
            })
            .map_err(|_| "its bell broke".to_owned())?
            .0;
        rung = std::mem::take(&mut held.rung);
        connections_moved |= std::mem::take(&mut held.connections);
        held.heard = false;
        held.dispatch_changed = false;
        let now = runx_loops::now();
        for key in std::mem::take(&mut held.due) {
            if let Some(entry) = served.get_mut(&key) {
                entry.next = entry.next.min(now);
            }
        }
    }
    if let Some(model) = model.take() {
        model.stop();
    }
    drop(watch);
    let _ = std::fs::remove_file(dir.join("state.json"));
    log("off");
    Ok(String::new())
}

/// Whether `lock`, the file this runx locked, is still its home's lock: a
/// home removed, or put back new, has none of this runx's.
fn holds_home(dir: &Path, lock: &std::fs::File) -> bool {
    let Ok(there) = std::fs::metadata(dir.join("lock")) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        lock.metadata()
            .is_ok_and(|held| (held.dev(), held.ino()) == (there.dev(), there.ino()))
    }
    #[cfg(not(unix))]
    {
        // Here a file held open can't be removed or replaced, so its being
        // there is enough.
        let _ = (lock, there);
        true
    }
}

/// When the always-on runx in `dir` last noted it was running.
fn last_alive(dir: &Path) -> Option<DateTime<Utc>> {
    let noted = std::fs::read_to_string(dir.join(ALIVE)).ok()?;
    DateTime::parse_from_rfc3339(noted.trim())
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

/// Whether runx wasn't running between `ran_at`, when it last was, and `now`.
fn away_between(ran_at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    (now - ran_at)
        .to_std()
        .is_ok_and(|since| since > AWAY_AFTER)
}

/// The runx binary this process runs, as it was on disk when it started.
struct Binary {
    path: Option<PathBuf>,
    stamp: Option<(std::time::SystemTime, u64)>,
}

impl Binary {
    fn stamp(path: &Path) -> Option<(std::time::SystemTime, u64)> {
        let metadata = std::fs::metadata(path).ok()?;
        Some((metadata.modified().ok()?, metadata.len()))
    }

    fn now() -> Self {
        let path = std::env::current_exe().ok();
        let stamp = path.as_deref().and_then(Self::stamp);
        Self { path, stamp }
    }

    /// Whether the binary on disk is no longer the one this process runs.
    fn changed(&self) -> bool {
        match (&self.path, &self.stamp) {
            (Some(path), Some(stamp)) => Self::stamp(path).is_some_and(|now| now != *stamp),
            _ => false,
        }
    }

    /// Run the new binary in this process's place, as `runx on --foreground`,
    /// in sim mode when this one is. Returns only why it couldn't.
    fn replace(&self, sim: bool) -> String {
        let Some(path) = &self.path else {
            return "runx can't find its own binary to start the new one".to_owned();
        };
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            let error = std::process::Command::new(path)
                .args(["on", "--foreground"])
                .args(sim.then_some("--sim"))
                .exec();
            format!("starting the new runx: {error}")
        }
        #[cfg(not(unix))]
        {
            let _ = (path, sim);
            "runx can't take over in place here: run `runx off` and `runx on`".to_owned()
        }
    }
}

/// How long `off` lets the wake a pass is in reach a suspension or its end.
const OFF_GRACE: StdDuration = StdDuration::from_secs(30);

type Ringer = Arc<(Mutex<Bell>, Condvar)>;

/// Whether `off` was asked for.
fn off(bell: &Ringer) -> bool {
    bell.0.lock().map_or(true, |state| state.off)
}

/// A loop the host serves, by where its workspace lies and its name.
type Key = (WorkspaceLocation, LoopName);
type RunKey = (WorkspaceLocation, String);

/// Queue only the keys of durable submissions or inbox work. Each workspace
/// with ready work gets one turn before a workspace with a backlog goes again.
#[derive(Default)]
struct RunQueue {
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
enum PassEnd {
    Next(Option<DateTime<Utc>>),
    Failed,
}

/// A loop the host serves: whether a pass of it is in hand, and when it's
/// next due.
struct Served {
    in_pass: bool,
    next: DateTime<Utc>,
}

impl Served {
    fn started(&mut self) {
        self.in_pass = true;
        // Keep any new wake signaled during the pass, even when the pass
        // had already decided when it would next need to run.
        self.next = DateTime::<Utc>::MAX_UTC;
    }

    /// Its pass ended: a failed one, or one that found nothing next, is
    /// looked at again within the longest wait. In sim mode, where time
    /// moves only to what's due, one that found nothing next is due again
    /// only when rung; a failed one is still tried again.
    fn ended(&mut self, end: PassEnd, now: DateTime<Utc>, simulating: bool) {
        self.in_pass = false;
        let again = now + chrono::Duration::from_std(MOST_WAIT).unwrap_or(chrono::Duration::MAX);
        let next = match end {
            PassEnd::Next(Some(next)) => next,
            PassEnd::Next(None) if simulating => DateTime::<Utc>::MAX_UTC,
            PassEnd::Next(None) | PassEnd::Failed => again,
        };
        self.next = self.next.min(next);
    }
}

fn take_sim_feeds(
    feeding: &BTreeSet<(Key, Feed)>,
    served: &mut BTreeMap<Key, Served>,
    at: DateTime<Utc>,
) -> Result<(), String> {
    for ((location, loop_name), feed) in feeding {
        let workspace = WorkspaceEnv::load_located(location).map_err(|error| error.to_string())?;
        let loops = crate::loops::open(&workspace)?;
        loop {
            let page = loops
                .poll(loop_name, feed, StdDuration::ZERO)
                .map_err(|error| error.to_string())?;
            if page.taken != 0
                && let Some(entry) = served.get_mut(&(location.clone(), loop_name.clone()))
            {
                entry.next = entry.next.min(at);
            }
            if !page.more {
                break;
            }
        }
    }
    Ok(())
}

/// Sim mode (contracts/sim-mode.md): runx's clock, which starts at the
/// wall clock's time and moves only to the next due time, and whether it
/// holds for the person. Said in its file whenever either changes.
struct Sim {
    dir: PathBuf,
    at: DateTime<Utc>,
    holding: bool,
    /// The earliest time anything served is next due; none when nothing is.
    next: Option<DateTime<Utc>>,
}

/// What sim mode's file says.
#[derive(Debug, Serialize, Deserialize)]
struct SimSaid {
    at: String,
    millis: i64,
    holding: bool,
    /// The next due time, so a stand-in knows when nothing is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next: Option<String>,
}

impl Sim {
    fn start(dir: &Path) -> Result<Self, String> {
        let path = dir.join(SIM);
        let at = match std::fs::read(&path) {
            Ok(bytes) => {
                let checkpoint: SimSaid = serde_json::from_slice(&bytes)
                    .map_err(|error| format!("reading {}: {error}", path.display()))?;
                DateTime::from_timestamp_millis(checkpoint.millis)
                    .ok_or_else(|| format!("{} holds an invalid clock", path.display()))?
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Utc::now(),
            Err(error) => return Err(format!("reading {}: {error}", path.display())),
        };
        let sim = Self {
            dir: dir.to_path_buf(),
            at,
            holding: false,
            next: None,
        };
        sim.say()?;
        Ok(sim)
    }

    /// Take `due` as now, never moving back.
    fn advance(&mut self, due: DateTime<Utc>) -> Result<(), String> {
        if due > self.at {
            self.at = due;
            self.say()?;
        }
        Ok(())
    }

    /// Whether the person has something to answer or act on, which holds
    /// the clock until they do: an open request, an unanswered proposal, or
    /// a loop's latest notice with a required action, until that loop runs again, as
    /// the person's run of the action does; nothing else can wake it while
    /// the clock holds. What can't be read holds it too, since what waits
    /// can't be known.
    fn holds(&mut self, home: &WorkspaceEnv, now: DateTime<Utc>) -> Result<bool, String> {
        use runx_runtime::link::NoticeKind;
        let answering = crate::control::attention(home, now).map_or(true, |(waiting, _)| {
            waiting
                .iter()
                .any(|item| matches!(item.kind, NoticeKind::Waits | NoticeKind::Proposal))
        });
        let holding = answering || acting(home).unwrap_or(true);
        if holding != self.holding {
            self.holding = holding;
            self.say()?;
        }
        Ok(holding)
    }

    fn holding(&self) -> bool {
        self.holding
    }

    /// What's next due, said when it changes.
    fn expect(&mut self, next: Option<DateTime<Utc>>) -> Result<(), String> {
        if next != self.next {
            self.next = next;
            self.say()?;
        }
        Ok(())
    }

    fn say(&self) -> Result<(), String> {
        let millis = self.at.timestamp_millis();
        let said = SimSaid {
            at: self.at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            millis,
            holding: self.holding,
            next: self
                .next
                .map(|next| next.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
        };
        let bytes = serde_json::to_vec_pretty(&said).map_err(|error| error.to_string())?;
        write_atomic(&self.dir.join(SIM), &bytes)?;
        runx_runtime::stand_clock_at(Some(millis));
        Ok(())
    }
}

/// Whether a loop's latest run asks the person to act before time moves.
fn acting(home: &WorkspaceEnv) -> Result<bool, String> {
    for workspace in served(home)? {
        let loops = crate::loops::open(&workspace)?;
        for name in loops.names_now().map_err(|error| error.to_string())? {
            let state = loops.state_now(&name).map_err(|error| error.to_string())?;
            let Some(last) = state.last() else { continue };
            if state.live.is_none()
                && state.people.is_empty()
                && state.notices.iter().any(|notice| {
                    notice.run.as_deref() == Some(last.run.as_str())
                        && notice
                            .action
                            .as_ref()
                            .is_some_and(|action| !action.advisory)
                })
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// What sim mode says while the always-on runx serving `workspace` is in it.
fn sim_said(workspace: &WorkspaceEnv) -> Option<SimSaid> {
    let dir = dir(workspace);
    (running(&dir) && read_serving(&dir).is_some_and(|serving| serving.sim))
        .then(|| std::fs::read(dir.join(SIM)).ok())
        .flatten()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

/// A runx of a home whose always-on runx is in sim mode reads the instant it
/// stands at, so what the person does lands at that time too.
pub fn follow_sim(workspace: &WorkspaceEnv) {
    if let Some(said) = sim_said(workspace) {
        runx_runtime::stand_clock_at(Some(said.millis));
    }
}

/// A workspace's loops and the feeds each takes, as listed at its store's
/// position with its loops' files as they stood: both are all a listing
/// reads, so it's listed again only once either moved.
struct Listing {
    store: Arc<runx_runtime::KernelStore>,
    position: u64,
    /// Its loops' files, and the directory as it stood.
    written: (PathBuf, Option<Written>),
    loops: Vec<(Key, Vec<Feed>)>,
    /// Each webhook token's digest, with the loop and the webhook it's
    /// taken on.
    tokens: BTreeMap<String, (LoopName, String)>,
}

/// Each served workspace's loops as last listed, by where it lies.
type Listings = Arc<Mutex<BTreeMap<WorkspaceLocation, Listing>>>;

/// A directory as it stood: what a file added to it, removed from it or
/// renamed in it moves.
type Written = (Option<std::time::SystemTime>, u64);

fn written(dir: &Path) -> Option<Written> {
    std::fs::metadata(dir)
        .ok()
        .map(|metadata| (metadata.modified().ok(), metadata.len()))
}

impl Listing {
    /// Whether what it was listed from still stands.
    fn stands(&self) -> bool {
        self.store
            .position()
            .is_ok_and(|position| position == self.position)
            && written(&self.written.0) == self.written.1
    }

    /// The loops of the workspace at `location` as listed now.
    fn of(location: &WorkspaceLocation) -> Result<Self, String> {
        let workspace = WorkspaceEnv::load_located(location).map_err(|error| error.to_string())?;
        let loops = crate::loops::open(&workspace)?;
        // Where it reads from, taken first: what moves while it lists is
        // listed again.
        let store = Arc::clone(loops.store());
        let position = store.position().map_err(|error| error.to_string())?;
        let files = loops.cwd().join(runx_loops::LOOPS_DIR);
        let stood = written(&files);
        let mut listing = Self {
            store,
            position,
            written: (files, stood),
            loops: Vec::new(),
            tokens: BTreeMap::new(),
        };
        for name in loops.names_now().map_err(|error| error.to_string())? {
            let sources = loops.sources(&name).map_err(|error| error.to_string())?;
            for (webhook, digest) in sources.webhooks {
                listing.tokens.insert(digest, (name.clone(), webhook));
            }
            listing
                .loops
                .push(((location.clone(), name), sources.feeds));
        }
        Ok(listing)
    }
}

/// The loops of the workspace at `location`: as `listings` holds them while
/// what they were listed from stands, else listed now and held; and whether
/// they were listed now.
fn listing<'a>(
    listings: &'a mut BTreeMap<WorkspaceLocation, Listing>,
    location: &WorkspaceLocation,
) -> Result<(&'a Listing, bool), String> {
    let anew = !listings.get(location).is_some_and(Listing::stands);
    if anew {
        match Listing::of(location) {
            Ok(listed) => {
                listings.insert(location.clone(), listed);
            }
            Err(error) => {
                listings.remove(location);
                return Err(error);
            }
        }
    }
    listings
        .get(location)
        .map(|listed| (listed, anew))
        .ok_or_else(|| format!("{} wasn't listed", location.workspace.display()))
}

/// Every loop of every workspace served, by where it lies, with the feeds
/// it takes events from; none listed while the list of workspaces can't be
/// read, which is the home's trouble. Each workspace's loops are listed
/// again only once its store or its loops' files moved since `listings`
/// holds them.
fn loops_listed(
    dir: &Path,
    bell: &Ringer,
    listings: &Mutex<BTreeMap<WorkspaceLocation, Listing>>,
) -> Option<BTreeMap<Key, Vec<Feed>>> {
    let list = dir.join("workspaces.json");
    let locations = match workspaces(dir) {
        Ok(locations) => {
            troubled(bell, &list, None, None, None);
            locations
        }
        Err(error) => {
            log(&error);
            troubled(bell, &list, None, None, Some(error));
            return None;
        }
    };
    let mut listings = listings.lock().unwrap_or_else(PoisonError::into_inner);
    listings.retain(|location, _| locations.contains(location));
    let mut listed = BTreeMap::new();
    for location in locations {
        match listing(&mut listings, &location) {
            Ok((listing, anew)) => {
                if anew {
                    troubled(bell, &location.workspace, None, None, None);
                }
                listed.extend(listing.loops.iter().cloned());
            }
            Err(error) => {
                log(&format!("{}: {error}", location.workspace.display()));
                troubled(bell, &location.workspace, None, None, Some(error));
            }
        }
    }
    Some(listed)
}

/// Read one loop's feed on its own thread until `stop` or `off`: each page
/// held open as long as its provider allows, the loop marked due when one
/// put events in its inbox, a page that found nothing followed by the next
/// no sooner than the pace, and a read that failed tried again later, said
/// once until it reads again.
fn read_feed(reading: (Key, Feed), bell: Ringer, stop: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let ((location, name), feed) = &reading;
        let stopped = || stop.load(Ordering::Relaxed) || off(&bell);
        let stopped_in = |state: &Bell| stop.load(Ordering::Relaxed) || state.off;
        let mut loops = None;
        let mut failing: Option<(String, StdDuration)> = None;
        while !stopped() {
            let started = std::time::Instant::now();
            let read = match loops.take() {
                Some(loops) => Ok(loops),
                None => WorkspaceEnv::load_located(location)
                    .map_err(|error| error.to_string())
                    .and_then(|workspace| crate::loops::open(&workspace)),
            }
            .and_then(|opened: runx_loops::Loops| {
                let polled = opened
                    .poll(name, feed, FEED_WAIT)
                    .map_err(|error| error.to_string());
                loops = Some(opened);
                polled
            });
            match read {
                Ok(polled) => {
                    if failing.take().is_some() {
                        log(&format!("{name} reads feed {feed} again"));
                        troubled(&bell, &location.workspace, Some(name), Some(feed), None);
                    }
                    if polled.taken > 0 {
                        log(&format!("{name}: {} new from feed {feed}", polled.taken));
                        let (state, signal) = &*bell;
                        if let Ok(mut state) = state.lock() {
                            state.due.insert((location.clone(), name.clone()));
                        }
                        signal.notify_all();
                    }
                    if !polled.more {
                        pause(
                            &bell,
                            FEED_PACE.saturating_sub(started.elapsed()),
                            stopped_in,
                        );
                    }
                }
                Err(why) => {
                    let wait = match &failing {
                        Some((said, wait)) if *said == why => (*wait * 2).min(FEED_RETRY.1),
                        _ => {
                            log(&format!("{name} couldn't read feed {feed}: {why}"));
                            troubled(
                                &bell,
                                &location.workspace,
                                Some(name),
                                Some(feed),
                                Some(why.clone()),
                            );
                            FEED_RETRY.0
                        }
                    };
                    failing = Some((why, wait));
                    loops = None;
                    pause(&bell, wait, stopped_in);
                }
            }
        }
    });
}

/// Wait `wait` on the bell, or less once `stopped` says so of it: the bell
/// rings as the host goes off and as a feed is stopped, so nothing wakes in
/// steps to look for either.
fn pause(bell: &Ringer, wait: StdDuration, stopped: impl Fn(&Bell) -> bool) {
    let (state, signal) = &**bell;
    if let Ok(state) = state.lock() {
        let _ = signal.wait_timeout_while(state, wait, |state| !stopped(state));
    }
}

/// One pass over one loop, on its own thread: what it found, its earliest
/// next time, is sent, then the bell rung. Going off, it claims no new wake.
fn pass(key: Key, slot: ActiveRun, found: std::sync::mpsc::Sender<(Key, PassEnd)>) {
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

/// Tell what the OS heard: whoever watches a view it moves, and a turn
/// after, so what waits on the person is read again on it. A loop whose own
/// file moved is passed; anything moving passes every loop. A path that
/// can't be heard is a trouble until it can.
fn heard_from_os(
    heard: crate::watch::Heard,
    tell: &impl Fn(runx_runtime::adapters::mcp::Moved),
    moved: &AtomicBool,
    bell: &Ringer,
) {
    use crate::watch::Heard;
    use runx_runtime::adapters::mcp::Moved;
    let (state, signal) = &**bell;
    match heard {
        Heard::Store(key) => tell(Moved::Store(key)),
        Heard::Files {
            key,
            location,
            loops,
        } => {
            tell(Moved::Files(key));
            if let Ok(mut state) = state.lock() {
                state
                    .due
                    .extend(loops.into_iter().map(|name| (location.clone(), name)));
            }
        }
        Heard::Anything => {
            tell(Moved::Anything);
            if let Ok(mut state) = state.lock() {
                state.rung = true;
            }
        }
        Heard::Watched {
            workspace,
            path,
            refused,
        } => {
            if let Some(why) = &refused {
                log(&format!("can't hear {} change: {why}", path.display()));
            }
            unheard(bell, &workspace, &path, refused);
            return;
        }
    }
    moved.store(true, Ordering::Relaxed);
    if let Ok(mut state) = state.lock() {
        state.heard = true;
    }
    signal.notify_all();
}

impl Bell {
    fn can_start(&self) -> bool {
        !self.draining && !self.off && self.active < self.max_active
    }
}

/// A loop pass or standalone drive holds one slot until its thread ends.
struct ActiveRun {
    bell: Ringer,
    run: Option<Arc<RunKey>>,
}

impl ActiveRun {
    fn start_pass(bell: &Ringer) -> Option<Self> {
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
fn drain(bell: &Ringer) -> bool {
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

fn active(bell: &Ringer) -> bool {
    bell.0.lock().is_ok_and(|state| state.active > 0)
}

fn enqueue_run(bell: &Ringer, workspace: &WorkspaceEnv, run: String) {
    enqueue_key(bell, (workspace.location(), run));
}

fn enqueue_key(bell: &Ringer, key: RunKey) {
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

fn dispatch_run(bell: &Ringer) -> bool {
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

/// Take a departed session further and close it (surface.md section 4): a
/// continuation with nothing of the session's own works the children its
/// record gives runx, under the root's lock, and once every call the session
/// made has settled its turn is answered with what its host made, and it
/// seals. A session whose process still holds it is that process's.
fn recover_session(
    orchestrator: &runx_runtime::LocalOrchestrator,
    workspace: &WorkspaceEnv,
    run: &str,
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
    match orchestrator.resume(&ResumeRequest {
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
    }) {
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

/// Enqueue each session of a served workspace its process left open with
/// work runx can do itself: children to take further, or settled calls to
/// close it over.
fn recover_sessions(home: &WorkspaceEnv, bell: &Ringer) {
    let served = match served(home) {
        Ok(served) => served,
        Err(why) => {
            log(&format!("finding departed sessions: {why}"));
            return;
        }
    };
    for workspace in served {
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
            match runx_runtime::run_record::departed_session(workspace.env(), workspace.cwd(), &run)
            {
                Ok(true) => enqueue_run(bell, &workspace, run),
                Ok(false) => {}
                Err(why) => run_troubled(
                    bell,
                    workspace.cwd(),
                    &run,
                    Some(format!("session {run} can't be read: {why}")),
                ),
            }
        }
    }
}

/// Recover standalone submissions and unapplied answers from their records.
/// A loop's own runs are recovered by its pass.
fn recover_runs(home: &WorkspaceEnv, bell: &Ringer) {
    let served = match served(home) {
        Ok(served) => served,
        Err(why) => {
            log(&format!("finding what was answered: {why}"));
            return;
        }
    };
    for workspace in served {
        let ready = crate::loops::open(&workspace).and_then(|loops| {
            runx_loops::ready_standalone_runs(
                &loops,
                crate::commands::is_skill_submission,
                |run, why| {
                    if let Some(run) = run {
                        run_troubled(
                            bell,
                            workspace.cwd(),
                            run,
                            Some(format!("run {run} can't go on: {why}")),
                        );
                    } else {
                        log(&format!(
                            "finding loop ownership in {}: {why}",
                            workspace.cwd().display()
                        ));
                    }
                },
            )
            .map_err(|error| error.to_string())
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

/// The most a request to the always-on runx may carry.
/// The app runx serves at `/app/`, carried in runx (`build.rs`).
static APP: runx_runtime::link::App = include!(concat!(env!("OUT_DIR"), "/app.rs"));

const BODY_MOST: usize = 1 << 20;

/// Serve the always-on's one port: runx's views and commands over MCP at
/// `/mcp`, to a client holding the home's token, which runx knows as an
/// agent on this machine; and its rings and loops' webhooks beside them.
fn serve_port(
    workspace: &WorkspaceEnv,
    listener: TcpListener,
    bell: &Ringer,
    dir: &Path,
    answered: crate::control::Answered,
    listings: Listings,
) -> Result<runx_runtime::adapters::mcp::ControlPort, String> {
    let token = token(dir)?;
    let drives = Arc::clone(bell);
    let drive: crate::control::Drive = Arc::new(move |workspace, executed| {
        if let Some(run) = executed.drive {
            enqueue_run(&drives, workspace, run);
        }
    });
    let control = runx_runtime::adapters::mcp::Control::new(
        crate::control::listing(),
        Arc::new(crate::control::Host::new(
            workspace.clone(),
            drive,
            answered,
        )),
    );
    let (ringer, home_dir) = (Arc::clone(bell), dir.to_path_buf());
    let token_digest = runx_loops::digest(token.as_bytes());
    let routes: runx_runtime::adapters::mcp::PlainRoutes = Arc::new(move |request| {
        let (status, body) = route(
            &request.method,
            &request.path,
            &request.headers,
            &request.body,
            &ringer,
            &home_dir,
            &token_digest,
            &listings,
        );
        runx_runtime::adapters::mcp::PlainResponse { status, body }
    });
    // A client holding the home's token is an agent on this machine.
    let agent = runx_contracts::Answerers {
        person: None,
        agent: runx_contracts::Actor::mcp_agent(),
    };
    runx_runtime::adapters::mcp::serve_control_port(
        listener, control, agent, token, routes, BODY_MOST,
    )
    .map_err(|error| error.to_string())
}

/// The token a client on this machine reaches `/mcp` with, kept in the home
/// for its user alone and made the first time it's needed.
fn token(dir: &Path) -> Result<String, String> {
    let path = dir.join("token");
    if let Ok(token) = std::fs::read_to_string(&path) {
        return Ok(token.trim().to_owned());
    }
    let token = runx_runtime::adapters::mcp::generate_mcp_http_bearer_token()
        .map_err(|error| error.to_string())?;
    let mut file = std::fs::OpenOptions::new();
    file.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
    file.open(&path)
        .and_then(|mut file| std::io::Write::write_all(&mut file, token.as_bytes()))
        .map_err(|error| format!("keeping its token at {}: {error}", path.display()))?;
    Ok(token)
}

/// One request on the always-on runx's port: `ring`, `off` and a
/// submission's wake from a command here, each carrying the home's token,
/// or a webhook's payload, put in its loop's inbox before it's answered.
/// Anything else is answered 404.
#[allow(clippy::too_many_arguments)]
fn route(
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: &[u8],
    bell: &Ringer,
    dir: &Path,
    control_token_digest: &str,
    listings: &Mutex<BTreeMap<WorkspaceLocation, Listing>>,
) -> (u16, String) {
    if method != "POST" {
        return (405, "only POST is taken here\n".to_owned());
    }
    let (state, signal) = &**bell;
    // A command here reads the home's token from the home, as only its
    // user can: another process that reaches the port can't stop or wake
    // what it serves.
    if matches!(
        path,
        "/ring" | "/off" | "/ring/submission" | "/ring/connections"
    ) && !headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("authorization")
            && value
                .strip_prefix("Bearer ")
                .is_some_and(|token| runx_loops::digest(token.as_bytes()) == control_token_digest)
    }) {
        return (401, "control authorization required\n".to_owned());
    }
    if path == "/ring" || path == "/off" {
        if let Ok(mut state) = state.lock() {
            state.rung = true;
            state.off |= path == "/off";
        }
        signal.notify_all();
        return (204, String::new());
    }
    if path == "/ring/connections" {
        if let Ok(mut state) = state.lock() {
            state.connections = true;
        }
        signal.notify_all();
        return (204, String::new());
    }
    if path == "/ring/submission" {
        let Ok(key) = serde_json::from_slice::<RunKey>(body) else {
            return (
                400,
                "a submission wake names a workspace and run\n".to_owned(),
            );
        };
        if !crate::commands::is_skill_submission(&key.1) {
            return (
                400,
                "a submission wake names a submitted skill run\n".to_owned(),
            );
        }
        match workspaces(dir) {
            Ok(locations) if locations.contains(&key.0) => enqueue_key(bell, key),
            Ok(_) => return (404, "workspace is not served by this host\n".to_owned()),
            Err(why) => return (503, format!("{why}\n")),
        }
        return (204, String::new());
    }
    let Some(token) = path
        .strip_prefix("/webhook/")
        .filter(|token| !token.is_empty())
    else {
        return (404, "nothing here\n".to_owned());
    };
    let token_digest = runx_loops::digest(token.as_bytes());
    let locations = match workspaces(dir) {
        Ok(locations) => locations,
        Err(why) => return (503, format!("{why}\n")),
    };
    // Looked up among each served workspace's tokens as listed, each
    // listed again only once its store or its loops' files moved, so a
    // token no loop takes costs no loop's record. A workspace that can't be
    // read is its own trouble: the token may be another's, so it's looked
    // for there, and only if none takes it is the request refused for what
    // couldn't be read.
    let mut unread = Vec::new();
    let mut found = None;
    {
        let mut listings = listings.lock().unwrap_or_else(PoisonError::into_inner);
        for location in locations {
            match listing(&mut listings, &location) {
                Ok((listed, _)) => {
                    if let Some((name, webhook)) = listed.tokens.get(&token_digest) {
                        found = Some((location, name.clone(), webhook.clone()));
                        break;
                    }
                }
                Err(why) => {
                    log(&format!("{}: {why}", location.workspace.display()));
                    unread.push(format!("{}: {why}", location.workspace.display()));
                }
            }
        }
    }
    if let Some((location, name, webhook)) = found {
        let loops = match WorkspaceEnv::load_located(&location)
            .map_err(|error| error.to_string())
            .and_then(|workspace| crate::loops::open(&workspace))
        {
            Ok(loops) => loops,
            Err(why) => return (503, format!("{}: {why}\n", location.workspace.display())),
        };
        return match loops.take_webhook(&name, &webhook, &token_digest, headers, body) {
            Ok(true) => {
                log(&format!("{name}: a request on webhook {webhook}"));
                if let Ok(mut state) = state.lock() {
                    state.due.insert((location, name));
                }
                signal.notify_all();
                (202, "taken\n".to_owned())
            }
            Ok(false) => (200, "taken before\n".to_owned()),
            Err(why) => (400, format!("{why}\n")),
        };
    }
    if !unread.is_empty() {
        return (
            503,
            format!(
                "no workspace runx could read takes requests with that token, and it couldn't read {}\n",
                unread.join("; ")
            ),
        );
    }
    (
        404,
        "no loop here takes requests with that token\n".to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::sync::{Arc, Condvar, Mutex};

    use super::{Bell, Ringer, Trouble, away_between, trouble_line};

    #[test]
    fn it_wasnt_running_once_its_last_note_is_older_than_any_turn_of_its_loop() {
        let now = chrono::Utc::now();
        assert!(!away_between(now - chrono::Duration::seconds(170), now));
        assert!(away_between(now - chrono::Duration::seconds(181), now));
        // A clock set back never reads as time away.
        assert!(!away_between(now + chrono::Duration::hours(1), now));
    }

    type Tested<T = ()> = Result<T, Box<dyn std::error::Error>>;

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
            connector: "mail".to_owned(),
            feed: "events".to_owned(),
        };
        let kept = || -> Tested<Vec<Trouble>> {
            Ok(serde_json::from_slice(&std::fs::read(
                home.path().join(super::TROUBLES),
            )?)?)
        };
        super::troubled(
            &bell,
            workspace,
            Some(&name),
            Some(&feed),
            Some("no term covers it".to_owned()),
        );
        let first = kept()?;
        assert_eq!(first.len(), 1);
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
            Some(&feed),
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
        super::troubled(&bell, workspace, Some(&name), Some(&feed), None);
        super::troubled(&bell, workspace, Some(&name), None, None);
        assert!(kept()?.is_empty(), "what works again is no trouble");
        Ok(())
    }

    /// A workspace's loops as listed stand until its store commits or a
    /// loop's file is added to its loops or taken from them, and no longer.
    #[test]
    fn a_listing_of_a_workspaces_loops_stands_until_its_store_or_its_files_move() -> Tested {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let workspace = root.join("work");
        std::fs::create_dir_all(workspace.join("skills"))?;
        let env = super::WorkspaceEnv::from_admitted(std::collections::BTreeMap::from([
            (
                "RUNX_HOME".to_owned(),
                root.join("home").display().to_string(),
            ),
            ("RUNX_CWD".to_owned(), workspace.display().to_string()),
        ]))?;
        super::serve_workspace(&env)?;
        let location = super::workspaces(&super::dir(&env))?
            .into_iter()
            .next()
            .ok_or("it serves the workspace")?;
        let listing = super::Listing::of(&location)?;
        assert!(listing.loops.is_empty());
        assert!(listing.stands(), "nothing moved");

        std::fs::create_dir_all(workspace.join(runx_loops::LOOPS_DIR))?;
        std::fs::write(
            workspace.join(runx_loops::LOOPS_DIR).join("ticks.yaml"),
            "calls: ./skills/ticker#tick\non: [{every: 1h}]\n",
        )?;
        assert!(!listing.stands(), "a loop's file was added");
        let listing = super::Listing::of(&location)?;
        assert_eq!(listing.loops.len(), 1);
        assert!(listing.stands());

        // Another process's commit to the store.
        rusqlite::Connection::open(listing.store.path())?.execute(
            "INSERT INTO kernel_events
               (stream, key, version, event_type, data, chain, committed_at, sequence, tree)
             VALUES ('elsewhere', 'k', 1, 'noted', x'', '', '', ?1, 'k')",
            [i64::try_from(listing.position)? + 1],
        )?;
        assert!(!listing.stands(), "the store moved");
        assert!(super::Listing::of(&location)?.stands());
        Ok(())
    }

    /// A webhook's request is taken by the loop whose token it carries, as
    /// each served workspace's loops were last listed, listed again once its
    /// store moved: a token rotated away is taken nowhere at once, and the
    /// new one is.
    #[test]
    fn a_webhook_is_taken_by_the_loop_whose_token_it_carries_as_listed() -> Tested {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let workspace = root.join("work");
        let skill = workspace.join("skills/ticker");
        std::fs::create_dir_all(&skill)?;
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: ticker\ndescription: Digests a word.\n---\n\nTicks.\n",
        )?;
        std::fs::write(
            skill.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  tick:\n    steps:\n      - id: tick\n        tool: data.digest\n        inputs: {value: tick}\n",
        )?;
        std::fs::create_dir_all(workspace.join(runx_loops::LOOPS_DIR))?;
        std::fs::write(
            workspace.join(runx_loops::LOOPS_DIR).join("inbound.yaml"),
            "calls: ./skills/ticker#tick\nbrief: Take mail.\non: [{webhook: mail}]\n",
        )?;
        let env = super::WorkspaceEnv::from_admitted(std::collections::BTreeMap::from([
            (
                "RUNX_HOME".to_owned(),
                root.join("home").display().to_string(),
            ),
            ("RUNX_CWD".to_owned(), workspace.display().to_string()),
        ]))?;
        super::serve_workspace(&env)?;
        let loops = crate::loops::open(&env)?;
        let name = runx_loops::LoopName::new("inbound")?;
        let person = runx_contracts::Actor::person_at_terminal("kam".into());
        loops.rotate_token(&name, None, &runx_loops::digest(b"first"))?;
        loops.start(&name, &person, runx_loops::now())?;

        let dir = super::dir(&env);
        let bell: Ringer = Arc::new((Mutex::new(Bell::default()), Condvar::new()));
        let listings = Mutex::default();
        let send = |token: &str, body: &[u8]| {
            super::route(
                "POST",
                &format!("/webhook/{token}"),
                &[],
                body,
                &bell,
                &dir,
                "",
                &listings,
            )
        };
        assert_eq!(send("first", br#"{"n": 1}"#).0, 202);
        assert_eq!(send("first", br#"{"n": 1}"#).0, 200, "taken before");
        assert_eq!(send("none", br#"{"n": 1}"#).0, 404);

        loops.rotate_token(&name, None, &runx_loops::digest(b"second"))?;
        assert_eq!(send("first", br#"{"n": 2}"#).0, 404, "rotated away");
        assert_eq!(send("second", br#"{"n": 2}"#).0, 202);
        Ok(())
    }

    /// A workspace is served once, as it's set up now, and a project runx is
    /// pinned to is one workspace's: another folder pinned to it is refused
    /// and left as it was, so no workspace lists or runs another's loops.
    #[test]
    fn a_project_is_served_for_one_workspace_and_a_workspace_once() -> Tested {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let (first, second) = (root.join("first"), root.join("second"));
        std::fs::create_dir_all(first.join("skills"))?;
        std::fs::create_dir_all(&second)?;
        let pinned = |cwd: &std::path::Path, project: &std::path::Path| {
            super::WorkspaceEnv::from_admitted(std::collections::BTreeMap::from([
                (
                    "RUNX_HOME".to_owned(),
                    root.join("home").display().to_string(),
                ),
                ("RUNX_CWD".to_owned(), cwd.display().to_string()),
                ("RUNX_PROJECT_DIR".to_owned(), project.display().to_string()),
            ]))
        };
        let shared = root.join("project");
        let first_env = pinned(&first, &shared)?;
        super::serve_workspace(&first_env)?;

        let refused = super::serve_workspace(&pinned(&second, &shared)?)
            .err()
            .ok_or("the second folder pinned to the project is refused")?;
        assert!(refused.contains(&first.display().to_string()), "{refused}");
        assert!(
            !second.join(".runx").exists(),
            "the folder is left as it was"
        );

        let moved = root.join("moved-project");
        super::serve_workspace(&pinned(&first, &moved)?)?;
        let served = super::workspaces(&super::dir(&first_env))?;
        assert_eq!(served.len(), 1, "{served:?}");
        assert_eq!(served[0].project.as_deref(), Some(moved.as_path()));
        Ok(())
    }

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
        super::serve_workspace(&served)?;
        super::serve_workspace(&moved_env)?;
        // It runs: its state written, and its lock held.
        let dir = super::dir(&served);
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
        super::loops_listed(&dir, &bell, &Mutex::default()).ok_or("the list didn't read")?;

        let (here, there) = (super::host(&served), super::host(&unserved));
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
        Ok(())
    }

    /// The always-on's port, served for the home `dir`, which serves no
    /// workspace.
    fn port(bell: &Ringer, dir: &std::path::Path) -> Tested<u16> {
        // Only plain routes and a refused MCP call reach it: no home is read.
        std::fs::create_dir_all(dir.join("skills"))?;
        let workspace = super::WorkspaceEnv::load_located(&runx_runtime::WorkspaceLocation {
            workspace: dir.to_path_buf(),
            project: None,
            receipts: None,
        })?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        super::serve_port(
            &workspace,
            listener,
            bell,
            dir,
            Arc::new(|| {}),
            Arc::default(),
        )?;
        Ok(port)
    }

    /// What the always-on runx answers `request`, sent to its port.
    fn answered(request: &str, port: u16) -> Tested<String> {
        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
        client.write_all(request.as_bytes())?;
        let mut said = String::new();
        client.read_to_string(&mut said)?;
        Ok(said)
    }

    /// A request to the port, closing once answered.
    fn post(path: &str, body: &str) -> String {
        format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    /// The bell as the requests left it: rung, and off.
    fn rung(bell: &Ringer) -> Tested<(bool, bool)> {
        let state = bell.0.lock().map_err(|_| "the bell broke")?;
        Ok((state.rung, state.off))
    }

    #[test]
    fn its_port_takes_its_bell_and_refuses_what_it_doesn_t_serve() -> Tested {
        let home = tempfile::tempdir()?;
        let bell: Ringer = Arc::new((Mutex::new(Bell::default()), Condvar::new()));
        let port = port(&bell, home.path())?;
        // Only a command carrying the home's token rings it or stops it.
        for word in ["/ring", "/off"] {
            let refused = answered(&post(word, ""), port)?;
            assert!(refused.starts_with("HTTP/1.1 401 "), "{refused}");
        }
        assert_eq!(rung(&bell)?, (false, false));
        let token = std::fs::read_to_string(home.path().join("token"))?;
        let signed = |word: &str| {
            format!(
                "POST {word} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\nConnection: close\r\nAuthorization: Bearer {}\r\n\r\n",
                token.trim()
            )
        };
        let ring = answered(&signed("/ring"), port)?;
        assert!(ring.starts_with("HTTP/1.1 204 "), "{ring}");
        assert_eq!(rung(&bell)?, (true, false));
        answered(&signed("/off"), port)?;
        assert_eq!(rung(&bell)?, (true, true));

        let unknown = answered(&post("/webhook/no-such-token", "{}"), port)?;
        assert!(unknown.starts_with("HTTP/1.1 404 "), "{unknown}");
        assert!(unknown.ends_with("no loop here takes requests with that token\n"));
        let big = answered(
            &format!(
                "POST /webhook/t HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                super::BODY_MOST + 1
            ),
            port,
        )?;
        assert!(big.starts_with("HTTP/1.1 400 "), "{big}");
        let read = answered(
            "GET /webhook/t HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            port,
        )?;
        assert!(read.starts_with("HTTP/1.1 405 "), "{read}");
        // MCP takes only a client holding the home's token.
        let anyone = answered(&post("/mcp", "{}"), port)?;
        assert!(anyone.starts_with("HTTP/1.1 401 "), "{anyone}");
        Ok(())
    }
}
