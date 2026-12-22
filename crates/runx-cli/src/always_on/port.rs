//! The always-on's one port: runx's views and commands over MCP, beside the
//! rings a command here sends and its loops' webhooks.

use std::collections::BTreeMap;
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use runx_runtime::{WorkspaceEnv, WorkspaceLocation};

use super::dispatch::{enqueue_key, enqueue_run};
use super::listing::{Listing, Listings, listing};
use super::{Ringer, RunKey, log, workspaces};

/// The most a request to the always-on runx may carry.
const BODY_MOST: usize = 1 << 20;

/// Serve the always-on's one port: runx's views and commands over MCP at
/// `/mcp`, to a client holding the home's token, which runx knows as an
/// agent on this machine; and its rings and loops' webhooks beside them.
pub(super) fn serve_port(
    workspace: &WorkspaceEnv,
    listener: TcpListener,
    bell: &Ringer,
    dir: &Path,
    answered: crate::control::Answered,
    listings: Listings,
    policy: runx_runtime::link::BrowserPolicy,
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
            policy,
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
        if path == "/off"
            && let Err(why) = super::retire_link(dir)
        {
            return (503, why);
        }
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

    use crate::always_on::{Bell, Ringer, dir, serve_workspace};

    type Tested<T = ()> = Result<T, Box<dyn std::error::Error>>;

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
        serve_workspace(&env)?;
        let loops = crate::loops::open(&env)?;
        let name = runx_loops::LoopName::new("inbound")?;
        let person = runx_contracts::Actor::person_at_terminal("kam".into());
        loops.rotate_token(&name, None, &runx_loops::digest(b"first"))?;
        loops.start(&name, &person, runx_loops::now())?;

        let dir = dir(&env);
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

    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "the isolated test process receives the same temporary signing home as the host it replaces"
    )]
    fn a_failed_close_rings_and_a_replacement_host_restores_the_seal() -> Tested {
        use crate::always_on::{dispatch, pause, troubles};
        use std::fs;
        // Registration deliberately stores no signing credentials. Restart
        // with the same isolated home, just as the operator does.
        const CHILD: &str = "RUNX_TEST_CLOSE_HANDOVER";
        if std::env::var_os(CHILD).is_none() {
            for mode in ["online", "offline"] {
                let home = tempfile::tempdir()?;
                let result=std::process::Command::new(std::env::current_exe()?)
                .args(["--exact","always_on::port::tests::a_failed_close_rings_and_a_replacement_host_restores_the_seal","--nocapture"])
                .env(CHILD,mode)
                .env("RUNX_HOME",home.path())
                .status()?;
                assert!(result.success());
                assert!(home.path().join("always-on/troubles.json").exists());
            }
            return Ok(());
        }
        let online = std::env::var(CHILD)? == "online";
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let skill = root.join("skills/receipt");
        fs::create_dir_all(&skill)?;
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: receipt\ndescription: Test.\n---\n",
        )?;
        fs::write(
            skill.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  run:\n    steps:\n      - id: value\n        tool: data.digest\n        inputs: {value: hello}\n",
        )?;
        let copies = root.join("receipts");
        let workspace = super::WorkspaceEnv::from_admitted(std::collections::BTreeMap::from([
            ("RUNX_CWD".into(), root.display().to_string()),
            ("RUNX_HOME".into(), std::env::var("RUNX_HOME")?),
            ("RUNX_RECEIPT_DIR".into(), copies.display().to_string()),
        ]))?;
        let home = dir(&workspace);
        serve_workspace(&workspace)?;
        let state = || Bell {
            home: home.clone(),
            max_active: 1,
            ..Default::default()
        };
        if !online {
            let agent = root.join("skills/agent-wait");
            fs::create_dir_all(&agent)?;
            fs::write(
                agent.join("SKILL.md"),
                "---\nname: agent-wait\ndescription: Wait.\n---\n# Wait\n\n## Agent task: wait\n\nProvide a result.\n",
            )?;
            fs::write(
                agent.join("run.yaml"),
                "minimum_runx: 0.12.0\nmethods:\n  run:\n    steps:\n      - id: wait\n        agent: wait\n        outputs:\n          result: {type: object}\n",
            )?;
            let run = "run_recovered_offline";
            let package = runx_runtime::load_validated_skill_package(&agent)?;
            let orchestrator = crate::runtime::local_orchestrator(workspace.env())?;
            orchestrator.submit_skill(
                &runx_runtime::SkillRunRequest {
                    run_id: Some(run.into()),
                    skill_path: agent,
                    env: workspace.env().clone(),
                    cwd: root.clone(),
                    inputs: Default::default(),
                    answers: None,
                    receipt_dir: None,
                    current_context: Vec::new(),
                    historical_context: Vec::new(),
                    run_authority: None,
                    act: None,
                    drive: Default::default(),
                },
                "run",
                &package.package.package_digest,
                None,
            )?;
            let past: Ringer = Arc::new((Mutex::new(state()), Condvar::new()));
            troubles::run_troubled(
                &past,
                &workspace.location(),
                run,
                Some("cannot resume".into()),
            );
            drop(past);
            let mut before = state();
            troubles::restore(&mut before);
            let earlier = before.troubles.values().next().ok_or("lost warning")?;
            assert!(earlier.run_progress.is_some());
            let mut legacy = serde_json::to_value(earlier.as_ref())?;
            legacy["run_progress"] = legacy["execution_sequence"].take();
            let old: runx_loops::Trouble = serde_json::from_value(legacy)?;
            assert!(old.run_progress.is_none());
            let held: Ringer = Arc::new((Mutex::new(state()), Condvar::new()));
            let key = (workspace.location(), run.to_owned());
            troubles::drive_troubled(&held, &key, None, "original".into(), earlier.run_progress);
            let observed =
                troubles::observed_run(&*held.0.lock().map_err(|_| "broken bell")?, &key);
            troubles::drive_troubled(
                &held,
                &key,
                observed.as_ref(),
                "cannot open workspace".into(),
                None,
            );
            troubles::reconcile_runs(&held, &workspace);
            assert!(!dispatch::dispatch_run(&held));
            assert_eq!(
                troubles::observed_run(&*held.0.lock().map_err(|_| "broken bell")?, &key)
                    .and_then(|issue| issue.run_progress),
                earlier.run_progress
            );
            assert!(!troubles::reached_wait(&workspace, earlier));
            orchestrator.resume(&runx_runtime::ResumeRequest {
                run_id: run.into(),
                answers: runx_runtime::Answers {
                    document: Default::default(),
                    by: runx_contracts::Answerers::runx(),
                },
                receipt_dir: None,
                env: workspace.env().clone(),
                cwd: root.clone(),
                drive: runx_runtime::orchestrator::DrivePolicy::HostDriven,
                package_digest: None,
                closure_digest: None,
            })?;
            assert!(troubles::reached_wait(&workspace, earlier));
            {
                let mut state = held.0.lock().map_err(|_| "broken bell")?;
                state.active_runs.insert(Arc::new(key.clone()));
            }
            troubles::reconcile_runs(&held, &workspace);
            {
                let mut state = held.0.lock().map_err(|_| "broken bell")?;
                assert!(troubles::observed_run(&state, &key).is_some());
                state.active_runs.remove(&key);
            }
            troubles::reconcile_runs(&held, &workspace);
            assert!(
                held.0
                    .lock()
                    .map_err(|_| "broken bell")?
                    .troubles
                    .is_empty()
            );
            let key = (workspace.location(), run.to_owned());
            let late: Ringer = Arc::new((Mutex::new(state()), Condvar::new()));
            troubles::drive_troubled(
                &late,
                &key,
                None,
                "late failure".into(),
                earlier.run_progress,
            );
            assert!(
                late.0
                    .lock()
                    .map_err(|_| "broken bell")?
                    .troubles
                    .is_empty()
            );
            let mut restored = state();
            troubles::restore(&mut restored);
            assert!(restored.troubles.is_empty());
        }
        let bell: Ringer = Arc::new((Mutex::new(state()), Condvar::new()));
        if online {
            let address = port(&bell, &home)?;
            fs::write(
                home.join("state.json"),
                serde_json::to_vec(&serde_json::json!({
                    "pid":std::process::id(),"port":address,"started_at":chrono::Utc::now()
                }))?,
            )?;
        }
        let run = "run_close_error";
        let package = runx_runtime::load_validated_skill_package(&skill)?;
        crate::runtime::local_orchestrator(workspace.env())?.submit_skill(
            &runx_runtime::SkillRunRequest {
                run_id: Some(run.into()),
                skill_path: skill,
                env: workspace.env().clone(),
                cwd: root.clone(),
                inputs: Default::default(),
                answers: None,
                receipt_dir: None,
                current_context: Vec::new(),
                historical_context: Vec::new(),
                run_authority: None,
                act: None,
                drive: Default::default(),
            },
            "run",
            &package.package.package_digest,
            None,
        )?;
        fs::write(&copies, "blocked")?;
        let close = runx_contracts::control::from_tool(
            "run_close",
            serde_json::from_value(serde_json::json!({"run":run}))?,
        )?;
        assert!(
            crate::commands::execute(
                &close,
                &workspace,
                &runx_contracts::Answerers::terminal("test".into()),
                chrono::Utc::now()
            )
            .is_err()
        );
        assert!(runx_runtime::run_record::sealed_head(
            workspace.paths(),
            run
        )?);
        assert_eq!(rung(&bell)?.0, online);
        let mut next = state();
        troubles::restore(&mut next);
        // No host registered a failure. Discovery comes from the same
        // transaction as the seal, independently of port delivery.
        assert!(next.troubles.is_empty());
        use runx_runtime::skill_front::pending_receipt_exports;
        assert_eq!(pending_receipt_exports(&workspace)?, [run]);
        let mut other = workspace.env().clone();
        other.remove("RUNX_RECEIPT_DIR");
        assert!(pending_receipt_exports(&super::WorkspaceEnv::from_admitted(other)?)?.is_empty());
        let key = Arc::new((workspace.location(), run.to_owned()));
        next.active_runs.insert(Arc::clone(&key));
        let next: Ringer = Arc::new((Mutex::new(next), Condvar::new()));
        for blocked in [true, false] {
            if !blocked {
                fs::remove_file(&copies)?;
            }
            crate::always_on::recovery::recover_exports(&workspace, &next);
            if blocked {
                // The notification must survive an earlier drive exiting.
                assert!(!dispatch::dispatch_run(&next));
                let observed = || -> Tested<Option<std::sync::Arc<runx_loops::Trouble>>> {
                    let held = next.0.lock().map_err(|_| "broken bell")?;
                    Ok(troubles::observed_run(&held, &key))
                };
                troubles::run_troubled(&next, &key.0, run, Some("earlier drive".into()));
                let first = observed()?;
                troubles::run_troubled(&next, &key.0, run, Some("earlier drive".into()));
                let prior = observed()?;
                assert_eq!(first, prior);
                troubles::resolved_run(&next, &key, first.as_ref());
                assert!(observed()?.is_some());
                troubles::resolved_run(&next, &key, prior.as_ref());
                assert!(observed()?.is_none());
                troubles::run_troubled(&next, &key.0, run, Some("publication pending".into()));
                troubles::resolved_run(&next, &key, prior.as_ref());
                assert_eq!(next.0.lock().map_err(|_| "broken bell")?.troubles.len(), 1);
                assert!(
                    next.0
                        .lock()
                        .map_err(|_| "broken bell")?
                        .active_runs
                        .remove(&key)
                );
            }
            assert!(dispatch::dispatch_run(&next));
            pause(&next, std::time::Duration::from_secs(10), |state| {
                state.active == 0
            });
            assert!(!dispatch::active(&next));
            assert!(!dispatch::dispatch_run(&next));
            assert_eq!(
                pending_receipt_exports(&workspace)?.len(),
                usize::from(blocked)
            );
            let state = next.0.lock().map_err(|_| "broken bell")?;
            if blocked {
                assert!(
                    state
                        .troubles
                        .values()
                        .any(|issue| issue.why.contains("publishing receipts")
                            && issue.why.contains("not a directory"))
                );
            }
            assert_eq!(
                state.troubles.len(),
                usize::from(blocked),
                "{:?}",
                state
                    .troubles
                    .values()
                    .map(|issue| &issue.why)
                    .collect::<Vec<_>>()
            );
        }
        assert!(copies.is_dir());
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
            runx_runtime::link::BrowserPolicy::load(&workspace),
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
