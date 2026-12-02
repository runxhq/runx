//! A run's browser, live (control.md §12): the host reads the run's tab from
//! the browser executor serving its binding, and gives the person's input to
//! it, over the executor's own socket, which only this user can reach. The
//! executor keeps its socket on Unix only, so elsewhere there's none to read.

#[cfg(unix)]
use std::io::{Read as _, Write as _};
#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use runx_contracts::control::BrowserEvent;
use runx_contracts::views::{BrowserTab, BrowserView, BrowserViewSchema};
use runx_runtime::WorkspaceEnv;
use runx_runtime::control::CALL_ANSWER_WITHIN;
use serde::Deserialize;

/// The view `runx://runs/{workspace}/{run}/browser?after=<frame>` names, as
/// workspace id, run and frame; none for any other address.
pub(crate) fn address(uri: &str) -> Option<(&str, &str, u64)> {
    let (path, query) = uri.split_once('?').unwrap_or((uri, ""));
    let (workspace, run) = path
        .strip_prefix("runx://runs/")?
        .strip_suffix("/browser")?
        .split_once('/')?;
    let after = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("after="))
        .map_or(Some(0), |after| after.parse().ok())?;
    (!workspace.is_empty() && !run.is_empty() && !run.contains('/'))
        .then_some((workspace, run, after))
}

/// Run `run`'s tab: its frame after `after`, waiting for the tab to repaint
/// as long as a call is answered in, and that frame again, without its
/// image, if it hasn't.
pub(crate) fn view(workspace: &WorkspaceEnv, run: &str, after: u64) -> Result<BrowserView, String> {
    let scope = runx_runtime::browser_workflow_scope(&workspace.paths().artifacts(), run);
    let wait = CALL_ANSWER_WITHIN.as_millis();
    for socket in executors()? {
        let (status, body) = exchange(
            &socket,
            "GET",
            &format!("/view/{scope}?after={after}&wait={wait}"),
            None,
        )?;
        if status != 200 {
            return Err(refused(&body));
        }
        let read: Read = serde_json::from_slice(&body).map_err(|error| error.to_string())?;
        if let Some(tab) = read.tab() {
            return Ok(BrowserView {
                schema: BrowserViewSchema::V1,
                run: run.to_owned(),
                live: true,
                tab: Some(tab),
            });
        }
    }
    Ok(BrowserView {
        schema: BrowserViewSchema::V1,
        run: run.to_owned(),
        live: false,
        tab: None,
    })
}

/// Give the person's `event` to run `run`'s tab.
pub(crate) fn input(
    workspace: &WorkspaceEnv,
    run: &str,
    event: &BrowserEvent,
) -> Result<(), String> {
    let scope = runx_runtime::browser_workflow_scope(&workspace.paths().artifacts(), run);
    let body = serde_json::to_vec(event).map_err(|error| error.to_string())?;
    let mut refusal = None;
    for socket in executors()? {
        match exchange(
            &socket,
            "POST",
            &format!("/view/{scope}/input"),
            Some(&body[..]),
        )? {
            (200, _) => return Ok(()),
            (_, body) => refusal = Some(refused(&body)),
        }
    }
    Err(refusal.unwrap_or_else(|| format!("run {run} has no browser open")))
}

/// What an executor answers a view's read with.
#[derive(Deserialize)]
struct Read {
    live: bool,
    url: Option<String>,
    title: Option<String>,
    frame: Option<u64>,
    image: Option<String>,
    width: Option<f64>,
    height: Option<f64>,
}

impl Read {
    fn tab(self) -> Option<BrowserTab> {
        if !self.live {
            return None;
        }
        Some(BrowserTab {
            url: self.url?,
            title: self.title.unwrap_or_default(),
            frame: self.frame?,
            image: self.image,
            width: self.width?,
            height: self.height?,
        })
    }
}

fn refused(body: &[u8]) -> String {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("refused")
                .and_then(|why| why.as_str())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "the browser executor refused it".to_owned())
}

/// Each running browser executor's socket: in the directory only this user
/// can open, owned by them, as the connector's own tool trusts it.
#[cfg(unix)]
fn executors() -> Result<Vec<PathBuf>, String> {
    let uid = rustix::process::getuid().as_raw();
    let tmp = std::fs::canonicalize("/tmp").map_err(|error| error.to_string())?;
    let dir = tmp.join(format!("runx-browser-{uid}"));
    let Ok(meta) = std::fs::symlink_metadata(&dir) else {
        return Ok(Vec::new());
    };
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Ok(Vec::new());
    }
    let mut sockets = Vec::new();
    for entry in std::fs::read_dir(&dir)
        .map_err(|error| error.to_string())?
        .flatten()
    {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if path.extension().is_some_and(|ext| ext == "sock")
            && meta.file_type().is_socket()
            && meta.uid() == uid
        {
            sockets.push(path);
        }
    }
    sockets.sort();
    Ok(sockets)
}

/// No executor keeps a socket here.
#[cfg(not(unix))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "it answers as the Unix lookup does"
)]
fn executors() -> Result<Vec<PathBuf>, String> {
    Ok(Vec::new())
}

/// No executor answers here, as none is listed.
#[cfg(not(unix))]
fn exchange(
    _socket: &PathBuf,
    _method: &str,
    _path: &str,
    _body: Option<&[u8]>,
) -> Result<(u16, Vec<u8>), String> {
    Err("a browser executor keeps its socket on Unix only".to_owned())
}

/// One request on an executor's socket. An executor answers a view's read
/// by the wait it was given, so one silent for twice that is gone.
#[cfg(unix)]
fn exchange(
    socket: &PathBuf,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> Result<(u16, Vec<u8>), String> {
    let gone = |error: std::io::Error| {
        format!(
            "the browser executor at {} didn't answer: {error}",
            socket.display()
        )
    };
    let mut stream = UnixStream::connect(socket).map_err(gone)?;
    stream
        .set_read_timeout(Some(CALL_ANSWER_WITHIN * 2))
        .map_err(gone)?;
    let body = body.unwrap_or_default();
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: executor\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(body))
        .map_err(gone)?;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).map_err(gone)?;
    let split = answer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or("the browser executor's answer has no head")?;
    let status = std::str::from_utf8(&answer[..split])
        .ok()
        .and_then(|head| head.split(' ').nth(1))
        .and_then(|code| code.parse().ok())
        .ok_or("the browser executor's answer has no status")?;
    // The executor frames each answer by its length and closes.
    Ok((status, answer[split + 4..].to_vec()))
}

#[cfg(test)]
mod tests {
    use super::address;

    #[test]
    fn a_runs_browser_is_addressed_by_its_workspace_and_run() {
        assert_eq!(
            address("runx://runs/ws_1/run_a/browser"),
            Some(("ws_1", "run_a", 0))
        );
        assert_eq!(
            address("runx://runs/ws_1/run_a/browser?after=12"),
            Some(("ws_1", "run_a", 12))
        );
        assert_eq!(address("runx://runs/ws_1/run_a"), None);
        assert_eq!(address("runx://runs/ws_1/run_a/browser?after=x"), None);
        assert_eq!(address("runx://runs/ws_1/a/b/browser"), None);
    }
}
