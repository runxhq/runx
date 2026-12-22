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

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::Write as _;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration as StdDuration;

use chrono::{DateTime, Utc};
use fs2::FileExt;
use runx_loops::{LoopName, Trouble};
use runx_runtime::{WorkspaceEnv, WorkspaceLocation};
use serde::{Deserialize, Serialize};

mod dispatch;
mod feeds;
mod listing;
mod port;
mod recovery;
mod sim;
mod status;
mod troubles;
mod turn;

pub use sim::follow_sim;
pub(crate) use status::{host, link_line, link_standing, model_serving, not_on_here, runx_status};

use dispatch::RunQueue;
use status::status_line;
use troubles::TroubleKey;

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

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Serving {
    #[serde(default)]
    link_policy: Option<String>,
    #[serde(default)]
    link_policy_error: Option<String>,
    #[serde(default)]
    draining: bool,
    pid: u32,
    port: u16,
    started_at: String,
    #[serde(default)]
    sim: bool,
}

fn retire_link(dir: &Path) -> Result<(), String> {
    if serving_record(dir)?.is_none() {
        return Ok(());
    }
    let _guard = runx_runtime::link::lock_service(dir.parent().ok_or("missing runx home")?)?;
    if let Some(mut record) = serving_record(dir)?
        && record.pid == std::process::id()
        && !record.draining
    {
        record.draining = true;
        write_atomic(
            &dir.join("state.json"),
            &serde_json::to_vec_pretty(&record).map_err(|e| e.to_string())?,
        )?;
    }
    Ok(())
}

fn read_serving(dir: &Path) -> Option<Serving> {
    serving_record(dir).ok().flatten()
}

fn serving_record(dir: &Path) -> Result<Option<Serving>, String> {
    match std::fs::read(dir.join("state.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| format!("reading the service record: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("reading the service record: {e}")),
    }
}

fn live_record(record: Option<&Serving>) -> Result<bool, String> {
    let Some(record) = record else {
        return Ok(false);
    };
    #[cfg(unix)]
    return runx_runtime::ended_within(record.pid, StdDuration::ZERO)
        .map(|ended| !ended)
        .map_err(|e| format!("checking the service process: {e}"));
    #[cfg(not(unix))]
    {
        let _ = record;
        Ok(true)
    }
}

fn check_predecessor(dir: &Path) -> Result<(), String> {
    #[cfg(unix)]
    if live_record(serving_record(dir)?.as_ref())? {
        return Err(
            "The recorded runx is still alive without its service lock. Run runx off first.".into(),
        );
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// Whether one holds the home's lock now.
fn running(dir: &Path) -> bool {
    service_status(dir).unwrap_or_else(|_| live_record(read_serving(dir).as_ref()).unwrap_or(false))
}

// A free or missing lock can belong to a replaced path. Keep an uncertain
// observation distinct from a confirmed stop for callers that report it.
fn service_status(dir: &Path) -> Result<bool, String> {
    let held = service_running(dir)?;
    if held && serving_record(dir)?.is_none() {
        return Err("The service lock is held without its service record.".into());
    }
    if !held {
        check_predecessor(dir)?;
    }
    Ok(held)
}

fn clear_serving(dir: &Path) -> Result<(), String> {
    if serving_record(dir)?.is_none() {
        return Ok(());
    }
    let _guard = runx_runtime::link::lock_service(dir.parent().ok_or("missing runx home")?)?;
    if serving_record(dir)?.is_some_and(|record| record.pid == std::process::id()) {
        match std::fs::remove_file(dir.join("state.json")) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

fn service_running(dir: &Path) -> Result<bool, String> {
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.join("lock"))
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("checking the service lock: {e}")),
    };
    service_lock_held(&file)
}

fn service_lock_held(file: &std::fs::File) -> Result<bool, String> {
    // Status readers may overlap. Only the host holds this exclusively.
    match FileExt::try_lock_shared(file) {
        Ok(()) => FileExt::unlock(file)
            .map(|()| false)
            .map_err(|e| format!("releasing the service lock probe: {e}")),
        Err(e)
            if e.kind() == std::io::ErrorKind::WouldBlock
                || e.raw_os_error() == fs2::lock_contended_error().raw_os_error() =>
        {
            Ok(true)
        }
        Err(e) => Err(format!("checking the service lock: {e}")),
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
    let staged = stage_write(path, bytes)?;
    std::fs::rename(&staged, path).map_err(|error| format!("writing {}: {error}", path.display()))
}

fn stage_write(path: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    let staged = path.with_extension("tmp");
    std::fs::write(&staged, bytes)
        .map_err(|error| format!("writing {}: {error}", staged.display()))?;
    Ok(staged)
}

/// Where `workspace` lies as the always-on serves it: its directory, made
/// canonical, and its own state and receipt roots, so the host loads it
/// there and never where the host was started.
fn served_location(workspace: &WorkspaceEnv) -> Result<WorkspaceLocation, String> {
    let location = WorkspaceLocation::served(workspace.env(), workspace.cwd())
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
    register(workspace, None).map(drop)
}

/// Serve `workspace` where it is now in place of `from`, the path it was
/// served at before it moved, once its folder there is gone: what a rebind
/// says. Whether it was served at `from`; when it wasn't, nothing changes. A
/// folder still at `from` is another workspace, one it was copied from, and
/// stays served.
///
/// # Errors
///
/// Returns why it can't be served here, as [`serve_workspace`] does, and the
/// list stays as it was.
pub(crate) fn serve_moved(workspace: &WorkspaceEnv, from: &Path) -> Result<bool, String> {
    if from.exists() {
        return Ok(false);
    }
    register(workspace, Some(from))
}

/// Stop serving `gone`, a path whose folder is gone: what a forget says.
/// Whether it was served. A folder still there stays served.
///
/// # Errors
///
/// Returns why the list can't be read or written.
pub(crate) fn forget_gone(workspace: &WorkspaceEnv, gone: &Path) -> Result<bool, String> {
    let dir = dir(workspace);
    if gone.exists() || !workspaces(&dir)?.iter().any(|held| held.workspace == gone) {
        return Ok(false);
    }
    let lock = lock_list(&dir)?;
    let mut served = workspaces(&dir)?;
    let before = served.len();
    served.retain(|held| held.workspace != gone);
    let forgotten = served.len() != before;
    if forgotten {
        write_list(&dir, &served)?;
    }
    drop(lock);
    ring(workspace);
    Ok(forgotten)
}

/// Registration and link replacement have one writer lock. Recovery
/// resolves a pending joint publication before another list mutation.
fn lock_list(dir: &Path) -> Result<std::fs::File, String> {
    runx_runtime::link::lock_link(dir.parent().ok_or("missing runx home")?)
}

fn write_list(dir: &Path, served: &[WorkspaceLocation]) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(served).map_err(|error| error.to_string())?;
    write_atomic(&dir.join("workspaces.json"), &bytes)
}

/// Serve `workspace`, in place of `from` when it moved from there: whether
/// `from` was served, which, when it wasn't, leaves the list as it was.
fn register(workspace: &WorkspaceEnv, from: Option<&Path>) -> Result<bool, String> {
    let dir = dir(workspace);
    let guard = lock_list(&dir)?;
    if let Some(served) = prepare_registration(workspace, from)? {
        write_list(&dir, &served)?;
    } else if from.is_some() {
        return Ok(false);
    }
    drop(guard);
    ring(workspace);
    Ok(from.is_some())
}

/// Called with the home lock held by issue_code.
pub(crate) fn stage_link(
    workspace: &WorkspaceEnv,
) -> Result<Option<Vec<WorkspaceLocation>>, String> {
    prepare_registration(workspace, None)
}

fn prepare_registration(
    workspace: &WorkspaceEnv,
    from: Option<&Path>,
) -> Result<Option<Vec<WorkspaceLocation>>, String> {
    let dir = dir(workspace);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let location = served_location(workspace)?;
    let mut served = workspaces(&dir)?;
    if let Some(from) = from {
        let before = served.len();
        served.retain(|held| held.workspace != from);
        if served.len() == before {
            return Ok(None);
        }
    }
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
        return Ok(None);
    }
    if from.is_none() && served.contains(&location) {
        return Ok(None);
    }
    served.retain(|held| held.workspace != location.workspace);
    served.push(location);
    Ok(Some(served))
}

/// Tell the always-on runx something changed, when it's on.
pub(crate) fn ring(workspace: &WorkspaceEnv) {
    send(&dir(workspace), "ring");
}

/// The close may have committed before its receipt copy failed. A
/// failed attempt always wakes the host. Only a receipt error identifies
/// a seal that needs repair.
pub(crate) fn ring_failed_close(
    workspace: &WorkspaceEnv,
    run: &str,
    error: &runx_runtime::OrchestratorError,
) {
    if matches!(
        error,
        runx_runtime::OrchestratorError::SkillRun(
            runx_runtime::skill_front::SkillRunError::ReceiptStore(_)
        )
    ) && let Ok(body) = serde_json::to_vec(&(workspace.location(), run))
        && send_request(&dir(workspace), "ring", &body).is_ok()
    {
        return;
    }
    ring(workspace);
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
    let _ = send_request(&dir(workspace), "ring/submission", &body);
}

fn send(dir: &Path, word: &str) -> bool {
    send_request(dir, word, &[]).is_ok()
}

/// Say `word` to the always-on runx with `body`, carrying the home's token,
/// which only its user reads. Whether runx took it.
fn send_request(dir: &Path, word: &str, body: &[u8]) -> Result<(), String> {
    let serving = read_serving(dir).ok_or("runx has no service record")?;
    request_service(dir, &serving, word, body).map_err(|failure| match failure {
        ServiceFailure::Refused(why) | ServiceFailure::NoReply(why) => why,
    })
}

enum ServiceFailure {
    Refused(String),
    NoReply(String),
}

fn request_service(
    dir: &Path,
    serving: &Serving,
    word: &str,
    body: &[u8],
) -> Result<(), ServiceFailure> {
    let token = std::fs::read_to_string(dir.join("token"))
        .map_err(|e| ServiceFailure::NoReply(e.to_string()))?;
    let token = token.trim();
    let mut answer = Vec::new();
    let received = TcpStream::connect((Ipv4Addr::LOCALHOST, serving.port))
        .and_then(|mut stream| {
            stream.set_read_timeout(Some(ON_WITHIN))?;
            stream.set_write_timeout(Some(ON_WITHIN))?;
            let header = format!(
                "POST /{word} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nConnection: close\r\nAuthorization: Bearer {token}\r\n\r\n",
                body.len(),
            );
            let mut request = header.into_bytes();
            request.extend_from_slice(body);
            stream.write_all(&request)?;
            std::io::Read::read_to_end(&mut stream, &mut answer)
        });
    // A refusal still counts if the stream broke after its status line.
    let reply = String::from_utf8_lossy(&answer);
    if let Some((status, _)) = reply.split_once("\r\n")
        && status.starts_with("HTTP/1.1 ")
        && !status.starts_with("HTTP/1.1 2")
    {
        let why = reply
            .split_once("\r\n\r\n")
            .map(|(_, body)| body.trim())
            .filter(|body| !body.is_empty())
            .unwrap_or(status);
        return Err(ServiceFailure::Refused(format!(
            "runx refused {word}: {why}"
        )));
    }
    received.map_err(|e| ServiceFailure::NoReply(e.to_string()))?;
    if answer.starts_with(b"HTTP/1.1 2") {
        return Ok(());
    }
    Err(ServiceFailure::NoReply(format!(
        "runx refused {word}: no service reply"
    )))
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

pub fn run_native_always_on(plan: AlwaysOnPlan, workspace: &WorkspaceEnv) -> ExitCode {
    let result = match plan {
        AlwaysOnPlan::On {
            foreground: true,
            sim,
            ..
        } => turn::serve(workspace, sim),
        AlwaysOnPlan::On {
            foreground: false,
            at_login,
            sim,
        } => serve_workspace(workspace).and_then(|()| start(workspace, at_login, sim)),
        AlwaysOnPlan::Off => stop(workspace),
        AlwaysOnPlan::Status => status::status(workspace),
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
    let active = service_status(&dir)?;
    let login = crate::at_login::settle(&dir, at_login, login_unit(workspace))?
        .map(|line| format!("{line}\n"))
        .unwrap_or_default();
    if active && service_running(&dir)? {
        if !live_record(serving_record(&dir)?.as_ref())? {
            return Err("The service lock is held without a live service record.".into());
        }
        return Ok(login + &status_line(workspace) + "\n");
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(LOG))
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
        if service_running(&dir)? && live_record(serving_record(&dir)?.as_ref())? {
            return Ok(login + &status_line(workspace) + "\n");
        }
        match heard.recv_timeout(until.saturating_duration_since(std::time::Instant::now())) {
            Ok(false) => {}
            Ok(true) | Err(_) => break,
        }
    }
    if service_running(&dir)? && live_record(serving_record(&dir)?.as_ref())? {
        return Ok(login + &status_line(workspace) + "\n");
    }
    Err(format!(
        "runx didn't come on; its log is {}",
        dir.join(LOG).display()
    ))
}

/// The file in its directory its output is written to, as it serves.
pub(crate) const LOG: &str = "log";

/// How long `runx on` waits for the runx it starts to come on.
const ON_WITHIN: StdDuration = StdDuration::from_secs(5);
/// How long `runx off` waits for runx to finish the wake it's in.
const OFF_WITHIN: StdDuration = StdDuration::from_secs(60);

fn stop(workspace: &WorkspaceEnv) -> Result<String, String> {
    stop_within(dir(workspace), OFF_WITHIN)
}

fn stop_within(dir: std::path::PathBuf, within: StdDuration) -> Result<String, String> {
    let draining = "runx is finishing the wake it's in. Its shutdown could not be confirmed.";
    let held = service_running(&dir)?;
    let serving = serving_record(&dir)?;
    // A removed or replaced lock file is not evidence that its previous
    // holder exited. Address the very same process that we will watch.
    if !live_record(serving.as_ref())? {
        if held {
            return Err("The service lock is held without a live service record.".into());
        }
        return Ok("runx is off\n".to_owned());
    }
    let serving = serving.ok_or("runx has no service record")?;
    match request_service(&dir, &serving, "off", &[]) {
        Ok(()) => {}
        Err(ServiceFailure::Refused(why)) => return Err(why),
        // Retirement precedes the wake that stops the HTTP server. It can
        // close before the reply arrives. A retiring or cleared record
        // warrants the same exit check as an acknowledged stop.
        Err(ServiceFailure::NoReply(why)) => {
            if let Some(current) = serving_record(&dir)?
                && (current.pid != serving.pid
                    || current.port != serving.port
                    || current.started_at != serving.started_at
                    || (!current.draining && live_record(Some(&current))?))
            {
                return Err(why);
            }
        }
    }
    // It's off once its process ended, its port and every file it held
    // closed with it, as the OS tells: the lock it lets go of first says
    // only that it's ending.
    #[cfg(unix)]
    {
        let ended = runx_runtime::ended_within(serving.pid, within)
            .map_err(|error| format!("watching runx end: {error}"))?;
        if ended && (service_running(&dir)? || live_record(serving_record(&dir)?.as_ref())?) {
            return Err("Another runx is active.".into());
        }
        if !ended {
            return Err(draining.into());
        }
        Ok("runx is off\n".to_owned())
    }
    #[cfg(not(unix))]
    {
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
        match off.recv_timeout(within) {
            Ok(()) if serving_record(&dir)?.is_none() => Ok("runx is off\n".to_owned()),
            Ok(()) => Err("Could not confirm runx stopped.".into()),
            Err(_) => Err(draining.into()),
        }
    }
}

#[test]
fn status_readers_are_not_service_owners() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let dir = root.path();
    let reader = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(dir.join("lock"))?;
    let host = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.join("lock"))?;
    FileExt::lock_shared(&reader)?;
    assert!(!service_running(dir)?);
    assert!(!service_lock_held(&host)?);
    FileExt::unlock(&reader)?;
    host.try_lock_exclusive()?;
    assert!(service_running(dir)?);
    FileExt::unlock(&host)?;
    assert!(!service_running(dir)?);
    Ok(())
}

#[cfg(all(test, unix))]
fn receive_off(server: &TcpListener) -> std::io::Result<TcpStream> {
    let (mut channel, _) = server.accept()?;
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        let mut one = [0; 1];
        std::io::Read::read_exact(&mut channel, &mut one)?;
        bytes.push(one[0]);
    }
    assert!(bytes.starts_with(b"POST /off "));
    assert!(String::from_utf8_lossy(&bytes).contains("Authorization: Bearer test"));
    Ok(channel)
}

#[cfg(all(test, unix))]
#[test]
fn an_acknowledgment_does_not_confirm_shutdown() -> Result<(), Box<dyn std::error::Error>> {
    let ack = "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n";
    let refusal = "HTTP/1.1 503 Service Unavailable\r\nConnection: close\r\n\r\nretirement failed";
    for (draining, reply, reason) in [
        (false, ack, "could not be confirmed"),
        (true, "", "could not be confirmed"),
        (true, refusal, "runx refused off: retirement failed"),
        (false, "", "no service reply"),
    ] {
        let root = tempfile::tempdir()?;
        let dir = root.path();
        let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        std::fs::write(dir.join("token"), "test")?;
        let record = serde_json::json!({"pid":std::process::id(),"port":server.local_addr()?.port(),"started_at":"test","draining":draining});
        std::fs::write(dir.join("state.json"), record.to_string())?;
        let ack = std::thread::spawn(move || -> std::io::Result<()> {
            let mut channel = receive_off(&server)?;
            channel.write_all(reply.as_bytes())
        });
        let result = stop_within(dir.to_path_buf(), StdDuration::from_millis(20));
        ack.join().map_err(|_| "service failed")??;
        assert!(result.is_err_and(|why| why.contains(reason)));
    }
    Ok(())
}

#[cfg(all(test, unix))]
#[test]
fn a_lost_reply_during_shutdown_still_waits_for_exit() -> Result<(), Box<dyn std::error::Error>> {
    for cleared in [false, true] {
        let root = tempfile::tempdir()?;
        let dir = root.path();
        let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let lock = std::fs::File::create(dir.join("lock"))?;
        lock.lock_exclusive()?;
        std::fs::write(dir.join("token"), "test")?;
        // Keep a real process alive until after the connection closes.
        let mut child = std::process::Command::new("cat")
            .stdin(std::process::Stdio::piped())
            .spawn()?;
        let pid = child.id();
        let mut record =
            serde_json::json!({"pid":pid,"port":server.local_addr()?.port(),"started_at":"test"});
        let state = dir.join("state.json");
        std::fs::write(&state, record.to_string())?;
        let retire = std::thread::spawn(move || -> std::io::Result<()> {
            let channel = receive_off(&server)?;
            if cleared {
                std::fs::remove_file(&state)?;
            } else {
                record["draining"] = serde_json::Value::Bool(true);
                std::fs::write(&state, record.to_string())?;
            }
            drop(channel);
            std::thread::sleep(StdDuration::from_millis(50));
            if !cleared {
                std::fs::remove_file(&state)?;
            }
            drop(lock);
            assert!(child.wait()?.success());
            Ok(())
        });
        let result = stop_within(dir.to_path_buf(), StdDuration::from_secs(5));
        let ended = runx_runtime::ended_within(pid, StdDuration::ZERO)?;
        retire.join().map_err(|_| "service failed")??;
        assert_eq!(result?, "runx is off\n");
        assert!(ended);
    }
    Ok(())
}

/// Prove mode agreement before registration, and check the same service at
/// commit under the lock shared with service startup.
pub(crate) fn prepare_link(
    workspace: &WorkspaceEnv,
) -> Result<impl FnOnce() -> Result<(), String> + '_, String> {
    let policy = runx_runtime::link::link_policy(workspace)?;
    let dir = dir(workspace);
    if !service_running(&dir)? {
        start(workspace, None, false)?;
    }
    let why = "Check browser sign-in configuration and restart the serving process before linking.";
    if !service_running(&dir)? {
        return Err(why.to_owned());
    }
    let service = read_serving(&dir)
        .filter(|s| !s.draining && s.link_policy.as_ref() == Some(&policy))
        .ok_or(why)?;
    Ok(move || {
        if !service_running(&dir)?
            || read_serving(&dir).as_ref() != Some(&service)
            || runx_runtime::link::link_policy(workspace)? != policy
        {
            return Err(why.to_owned());
        }
        Ok(())
    })
}

fn log(line: &str) {
    let _ = crate::cli_io::write_stdout(&format!(
        "{} {line}\n",
        Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    ));
}

/// A loop the host serves, by where its workspace lies and its name.
type Key = (WorkspaceLocation, LoopName);
type RunKey = (WorkspaceLocation, String);

/// What the always-on's parts share, under one lock: what rang it, its
/// slots and queue, and what it can't do.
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

impl Bell {
    fn can_start(&self) -> bool {
        !self.draining && !self.off && self.active < self.max_active
    }
}

type Ringer = Arc<(Mutex<Bell>, Condvar)>;

/// Whether `off` was asked for.
fn off(bell: &Ringer) -> bool {
    bell.0.lock().map_or(true, |state| state.off)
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

#[cfg(test)]
mod tests {
    type Tested<T = ()> = Result<T, Box<dyn std::error::Error>>;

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
}
