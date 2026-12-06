//! runx's views and commands over MCP on the always-on's port (control §6
//! and §7): an agent on this machine, holding the home's token, reads the
//! person's day as it changes and is refused what only a person gives.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use crate::support::port_client::PortClient;
use crate::support::{AlwaysOn, temp_root, unsigned_runx_command_at};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn runx(root: &Path, args: &[&str]) -> std::process::Command {
    let mut command = unsigned_runx_command_at(root);
    command
        .env("RUNX_CWD", root)
        // A local model, so an unattended wake may run; no step here asks it.
        .env("RUNX_AGENT_PROVIDER", "local")
        .env("RUNX_AGENT_DIALECT", "chat_completions")
        .env(
            "RUNX_AGENT_ENDPOINT_URL",
            "http://127.0.0.1:9/v1/chat/completions",
        )
        .env("RUNX_AGENT_MODEL", "local-model")
        .env("RUNX_AGENT_AUTH_MODE", "local_none")
        .args(args);
    crate::support::isolate_project(&mut command);
    command
}

fn write_asking_loop(root: &Path) -> TestResult {
    let skill = root.join("skills/asker");
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: asker\ndescription: Writes once it's approved.\n---\n\nWrites.\n",
    )?;
    fs::write(
        skill.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  write:\n    effects: ask\n    steps:\n      - id: write\n        tool: fs.write\n        inputs: {path: told.txt, contents: told}\n",
    )?;
    fs::create_dir_all(root.join("loops"))?;
    fs::write(
        root.join("loops/asking.yaml"),
        "calls: ./skills/asker#write\nbrief: Write it.\non: [{every: 1d}]\n",
    )?;
    Ok(())
}

/// A skill that pays through a connector of the workspace's own, and keeps
/// the person's words through the memory runx bundles, which no loop calls.
fn write_paying_skill(root: &Path) -> TestResult {
    let wallet = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/plugins/kernel/connectors/fixture/wallet/connector.yaml");
    let connector = root.join("connectors/fixture/wallet");
    fs::create_dir_all(&connector)?;
    fs::copy(wallet, connector.join("connector.yaml"))?;
    let skill = root.join("skills/payer");
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: payer\ndescription: Pays one resource.\n---\n\nPays.\n",
    )?;
    // Its page, which lays out what its methods return.
    fs::write(
        skill.join("view.html"),
        "<!doctype html><title>Payer</title><p>Paid.</p>\n",
    )?;
    fs::write(
        skill.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  pay:\n    description: Pay for one resource.\n    inputs:\n      url: {type: string}\n      note: {type: string, optional: true}\n    steps:\n      - id: pay\n        operation: fixture/wallet/payment.x402\n        idempotency_key: pay-1\n        inputs: {payment_signal: {resource: {url: $input.url}}}\n  keep:\n    steps:\n      - id: keep\n        skill: runx/memory#remember\n",
    )?;
    Ok(())
}

/// A skill that reads the forge's issues, the forge bound as a connection,
/// and a loop that calls the skill, not started.
fn write_reading_loop(root: &Path) -> TestResult {
    crate::support::copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/plugins/kernel/connectors/fixture/forge"),
        &root.join("connectors/fixture/forge"),
    )?;
    let skill = root.join("skills/reader");
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: reader\ndescription: Reads one issue.\n---\n\nReads.\n",
    )?;
    fs::write(
        skill.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  look:\n    inputs:\n      issue: {type: string}\n    steps:\n      - id: look\n        operation: fixture/forge/issue.read\n        inputs: {issue: $input.issue}\n",
    )?;
    fs::write(
        root.join("loops/reading.yaml"),
        "calls: ./skills/reader#look\nbrief: Read the issue.\ninputs: {issue: \"forge://acme/site/issues/1\"}\non: [{every: 1d}]\n",
    )?;
    let bound = runx(
        root,
        &[
            "connector",
            "use",
            "fixture/forge",
            "--credential",
            "token",
            "--json",
        ],
    )
    .env("FORGE_TOKEN", "fixture-token")
    .output()?;
    assert!(
        bound.status.success(),
        "{}{}",
        String::from_utf8_lossy(&bound.stdout),
        String::from_utf8_lossy(&bound.stderr)
    );
    Ok(())
}

/// What an agent found about the person, kept through the memory runx
/// bundles and then superseded: the handle of what stands.
fn observe_twice(root: &Path) -> TestResult<String> {
    let authority = json!({"delegations": [{"connector": "private", "terms": [{
        "verbs": ["read", "write"],
        "bounds": {
            "operations": ["private/*"],
            "scopes": ["store.read", "store.append"],
            "targets": ["runx/memory/observed:*"],
            "packages": ["runx/memory"],
        },
    }]}]})
    .to_string();
    let mut handle: Option<String> = None;
    for (text, date) in [
        ("Replies come from ops@ addresses, 3 of 4.", "2026-11-04"),
        ("Replies come from ops@ addresses, 7 of 11.", "2026-11-18"),
    ] {
        let mut inputs = json!({"level": "personal", "text": text, "summary": text, "date": date, "sources": ["11 runs of outreach"]});
        if let Some(handle) = &handle {
            inputs["supersedes"] = json!(handle);
        }
        fs::write(root.join("observe.json"), inputs.to_string())?;
        let ran = runx(
            root,
            &[
                "skill",
                "runx/memory#observe",
                "--inputs",
                "observe.json",
                "--run-authority",
                &authority,
                "--json",
            ],
        )
        .output()?;
        let ran: Value = serde_json::from_slice(&ran.stdout)?;
        assert_eq!(ran["outcome"], "completed", "{ran}");
        handle = ran["result"]["handle"].as_str().map(str::to_owned);
    }
    handle.ok_or_else(|| "an observation's handle".into())
}

#[test]
fn an_agent_reads_the_day_as_it_changes_and_is_refused_a_persons_acts() -> TestResult {
    let root = temp_root("runx-control");
    let _on = AlwaysOn::of(&root);
    fs::create_dir_all(&root)?;
    write_asking_loop(&root)?;
    write_paying_skill(&root)?;
    write_reading_loop(&root)?;
    let observed = observe_twice(&root)?;
    let started = runx(&root, &["start", "asking"]).output()?;
    assert!(
        started.status.success(),
        "{}",
        String::from_utf8_lossy(&started.stderr)
    );
    let woken = runx(&root, &["run", "asking"]).output()?;
    assert!(
        woken.status.success(),
        "{}",
        String::from_utf8_lossy(&woken.stderr)
    );
    // `runx on` returns once the always-on listens.
    let on = runx(&root, &["on", "--not-at-login"]).output()?;
    assert!(
        on.status.success(),
        "{}",
        String::from_utf8_lossy(&on.stderr)
    );
    let served = exercise(&root, &observed);
    let off = runx(&root, &["off"]).output()?;
    assert_eq!(String::from_utf8_lossy(&off.stdout), "runx is off\n");
    served
}

/// A person's answer reached a run's inbox while no runx drove it on, as
/// when the always-on stopped before its driver took the answer. The run is
/// no loop's, so no pass finds it: runx, on again, drives it on.
#[test]
fn an_answer_no_runx_took_is_driven_on_when_runx_is_on_again() -> TestResult {
    let root = temp_root("runx-answered");
    let _on = AlwaysOn::of(&root);
    fs::create_dir_all(&root)?;
    // A started loop, so runx serves the workspace.
    write_asking_loop(&root)?;
    let started = runx(&root, &["start", "asking"]).output()?;
    assert!(
        started.status.success(),
        "{}",
        String::from_utf8_lossy(&started.stderr)
    );
    let ran = runx(&root, &["skill", "./skills/asker#write", "--json"]).output()?;
    let ran: Value = serde_json::from_slice(&ran.stdout)?;
    assert_eq!(ran["status"], "needs_approval", "{ran}");
    let run = ran["run_id"].as_str().ok_or("a run")?.to_owned();

    // The person approves, into the run's inbox alone.
    let env = std::collections::BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            root.join("home").display().to_string(),
        ),
        ("RUNX_CWD".to_owned(), root.display().to_string()),
        (
            "RUNX_PROJECT_DIR".to_owned(),
            crate::support::project_dir().display().to_string(),
        ),
    ]);
    let read =
        runx_runtime::KernelStore::for_project(&runx_runtime::RunxPaths::resolve(&env, &root))?
            .read(|read| runx_runtime::run_record::read_run(read, &env, &root, &run, None))?;
    let asked = &read.waiting[0];
    runx_runtime::orchestrator::LocalOrchestrator::with_effects(
        runx_runtime::RuntimeEffectRegistry::local()?,
    )
    .deliver(&runx_runtime::orchestrator::ResumeRequest {
        run_id: run.clone(),
        answers: runx_runtime::orchestrator::Answers {
            document: runx_contracts::ResumeDocument {
                approvals: std::collections::BTreeMap::from([(
                    asked.address.to_string(),
                    runx_contracts::BoundApproval {
                        request_digest: asked.request_digest.clone(),
                        approved: Some(true),
                        reason: Some("write it".into()),
                        choice: None,
                        revise: None,
                        changes: None,
                        value: None,
                    },
                )]),
                ..Default::default()
            },
            by: runx_contracts::Answerers {
                person: Some(runx_contracts::Actor::person_at_terminal("kam".into())),
                agent: runx_contracts::Actor::agent_at_terminal(),
            },
        },
        receipt_dir: None,
        env: env.clone(),
        cwd: root.clone(),
        drive: runx_runtime::orchestrator::DrivePolicy::HostDriven,
        package_digest: None,
        closure_digest: None,
    })?;
    assert!(!root.join("told.txt").exists());

    let on = runx(&root, &["on", "--not-at-login"]).output()?;
    assert!(
        on.status.success(),
        "{}",
        String::from_utf8_lossy(&on.stderr)
    );
    let driven = (|| -> TestResult {
        let dir = root.join("home/always-on");
        let port = fs::read_to_string(dir.join("port"))?.trim().to_owned();
        let token = fs::read_to_string(dir.join("token"))?.trim().to_owned();
        // The run's store is the day's: each commit to it moves the day.
        PortClient::connect(port.parse()?, &token)?.until("runx://today", |_| {
            let state = runx_runtime::KernelStore::for_project(&runx_runtime::RunxPaths::resolve(
                &env, &root,
            ))?
            .read(|read| runx_runtime::run_record::read_run(read, &env, &root, &run, None))?
            .run
            .state;
            Ok((state == runx_runtime::RunState::Sealed).then_some(()))
        })
    })();
    let off = runx(&root, &["off"]).output()?;
    assert_eq!(String::from_utf8_lossy(&off.stdout), "runx is off\n");
    driven?;
    assert_eq!(fs::read_to_string(root.join("told.txt"))?, "told");
    Ok(())
}

/// A home removed while runx is on takes it off: nothing is left there for
/// it to serve, and no one to say `runx off`. Rung, it sees so at once.
#[test]
fn a_removed_home_takes_runx_off() -> TestResult {
    use std::io::BufRead as _;

    let root = temp_root("runx-home-gone");
    fs::create_dir_all(&root)?;
    let mut on = Killed(
        runx(&root, &["on", "--foreground"])
            .stdout(std::process::Stdio::piped())
            .spawn()?,
    );
    let mut said = std::io::BufReader::new(on.0.stdout.take().ok_or("its log")?).lines();
    let port = loop {
        let line = said.next().ok_or("it ended before it was on")??;
        if let Some((_, port)) = line.split_once(", port ") {
            break port.trim().parse::<u16>()?;
        }
    };
    // runx goes on writing into its home after it says it's on, so a removal
    // can meet a file it just made: it's removed again until it's gone.
    loop {
        match fs::remove_dir_all(root.join("home")) {
            Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            removed => break removed?,
        }
    }
    let mut ring = std::net::TcpStream::connect(("127.0.0.1", port))?;
    std::io::Write::write_all(
        &mut ring,
        b"POST /ring HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    )?;
    let rest = said.collect::<Result<Vec<_>, _>>()?;
    assert!(on.0.wait()?.success(), "{rest:?}");
    assert!(
        rest.iter()
            .any(|line| line.ends_with("its home is gone: going off")),
        "{rest:?}"
    );
    assert!(
        rest.last().is_some_and(|line| line.ends_with(" off")),
        "{rest:?}"
    );
    Ok(())
}

/// A runx process a test started, ended with the test however it ends.
struct Killed(std::process::Child);

impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A served workspace runx can't read, one removed or whose store doesn't
/// read, is Not ready in the person's day, and every other workspace's day
/// is read as before; and a list of the served workspaces that can't be
/// read is refused, never written over.
#[test]
fn a_served_workspace_runx_cant_read_is_not_ready_and_the_rest_of_the_day_reads() -> TestResult {
    let root = temp_root("runx-unread");
    let _on = AlwaysOn::of(&root);
    let (work, gone, broken) = (root.join("work"), root.join("gone"), root.join("broken"));
    // One home serving three workspaces, each keeping its own store.
    let runx_in = |workspace: &Path, args: &[&str]| {
        let mut command = runx(workspace, args);
        command
            .env("RUNX_HOME", root.join("home"))
            .env("RUNX_PROJECT_DIR", workspace.join(".runx"));
        command
    };
    for workspace in [&work, &gone, &broken] {
        write_asking_loop(workspace)?;
        let started = runx_in(workspace, &["start", "asking"]).output()?;
        assert!(
            started.status.success(),
            "{}",
            String::from_utf8_lossy(&started.stderr)
        );
    }
    let gone_at = gone.canonicalize()?.display().to_string();
    fs::remove_dir_all(&gone).map_err(|error| format!("removing gone: {error}"))?;
    for file in ["kernel-v2.sqlite-wal", "kernel-v2.sqlite-shm"] {
        let _ = fs::remove_file(broken.join(".runx").join(file));
    }
    fs::write(broken.join(".runx/kernel-v2.sqlite"), "no store")
        .map_err(|error| format!("breaking the store: {error}"))?;

    let on = runx_in(&work, &["on", "--not-at-login"]).output()?;
    assert!(
        on.status.success(),
        "{}",
        String::from_utf8_lossy(&on.stderr)
    );
    let read = (|| -> TestResult<Value> {
        let dir = root.join("home/always-on");
        let port = fs::read_to_string(dir.join("port"))
            .map_err(|error| format!("its port: {error}"))?
            .trim()
            .to_owned();
        let token = fs::read_to_string(dir.join("token"))
            .map_err(|error| format!("its token: {error}"))?
            .trim()
            .to_owned();
        Ok(PortClient::connect(port.parse()?, &token)?
            .read("runx://today")?
            .remove(0))
    })();
    let off = runx_in(&work, &["off"]).output()?;
    assert_eq!(String::from_utf8_lossy(&off.stdout), "runx is off\n");
    let today = read?;
    let unready = today["unready"].as_array().ok_or("unready")?;
    assert_eq!(unready.len(), 2, "{today}");
    assert!(
        unready.iter().all(|unready| unready["loops"] == json!([])),
        "{today}"
    );
    // The removed workspace, where it lay, with its load's refusal; the
    // broken store by its workspace's id.
    let removed = unready
        .iter()
        .find(|unready| unready["name"] == gone_at.as_str())
        .ok_or_else(|| format!("the removed workspace, where it lay: {today}"))?;
    assert_eq!(removed["what"], "workspace", "{today}");
    assert_eq!(
        removed["why"],
        format!(
            "{gone_at} is gone, so runx runs nothing there: run `runx workspace rebind {gone_at}` where it is now, or `runx workspace forget {gone_at}`"
        ),
        "{today}"
    );
    assert!(
        unready
            .iter()
            .any(|unready| unready["what"] == "store" && unready["name"] != gone_at.as_str()),
        "the broken store: {today}"
    );
    assert_eq!(today["tally"]["unready"], 2, "{today}");
    assert_eq!(
        today["at"].as_object().map(serde_json::Map::len),
        Some(1),
        "the readable workspace's day is read: {today}"
    );

    let list = root.join("home/always-on/workspaces.json");
    fs::write(&list, "not a list")?;
    let refused = runx_in(&work, &["start", "asking"]).output()?;
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("the workspaces runx serves"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert_eq!(fs::read_to_string(&list)?, "not a list");
    Ok(())
}

fn exercise(root: &Path, observed: &str) -> TestResult {
    let dir = root.join("home/always-on");
    let port = fs::read_to_string(dir.join("port"))?.trim().to_owned();
    let token = fs::read_to_string(dir.join("token"))?.trim().to_owned();
    let mut client = PortClient::connect(port.parse()?, &token)?;

    // The person's day, read again each time a store moves, until the
    // loop's wake waits on them.
    let today = client.until("runx://today", |mut today| {
        let today = today.remove(0);
        Ok((today["tally"]["waiting"] == 1).then_some(today))
    })?;
    let waiting = &today["waiting"][0];
    assert_eq!(waiting["loop"], "asking", "{today}");
    assert_eq!(
        waiting["requests"][0]["waited"]["request"]["kind"], "approval",
        "{today}"
    );
    let workspace = waiting["workspace"]
        .as_str()
        .ok_or("a workspace id")?
        .to_owned();
    let run = waiting["run"].as_str().ok_or("a run")?.to_owned();

    // The loops, one document a workspace, and the loop and its run in full.
    let loops = client.read("runx://loops")?;
    assert_eq!(loops.len(), 1);
    assert_eq!(loops[0]["workspace"], workspace.as_str());
    assert_eq!(loops[0]["loops"][0]["name"], "asking");
    assert_eq!(loops[0]["loops"][0]["waiting"], 1);
    assert_eq!(loops[0]["loops"][0]["wakes_on"], json!(["every 1d"]));
    let looped = client.read(&format!("runx://loops/{workspace}/asking"))?;
    assert_eq!(looped[0]["summary"]["live"]["run"], run.as_str());
    // The loop's file as written, which an edit names by its revision.
    assert_eq!(
        looped[0]["written"]["calls"], "./skills/asker#write",
        "{}",
        looped[0]
    );
    assert!(
        looped[0]["written"]["revision"].is_string(),
        "{}",
        looped[0]
    );
    let ran = client.read(&format!("runx://runs/{workspace}/{run}"))?;
    assert_eq!(ran[0]["run"]["state"], "paused");
    // The run knows the loop wake it is, and since when it waits on the person.
    assert_eq!(ran[0]["wake"]["loop"], "asking", "{}", ran[0]);
    assert_eq!(ran[0]["wake"]["woken_by"]["kind"], "manual", "{}", ran[0]);
    assert!(ran[0]["waiting_since"].is_string(), "{}", ran[0]);

    // runx's own settings: on, on its port, its models, and nothing linked.
    let settings = client.read("runx://settings")?.remove(0);
    assert_eq!(settings["runx"]["on"], true, "{settings}");
    assert_eq!(settings["runx"]["port"].to_string(), port, "{settings}");
    assert_eq!(settings["models"][0]["name"], "default", "{settings}");
    assert_eq!(settings["models"][0]["model"], "local-model", "{settings}");
    assert_eq!(settings["clients"], json!([]), "{settings}");
    let name = root
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("a root name")?;
    assert_eq!(
        settings["workspaces"],
        json!([{"id": workspace, "name": name}]),
        "{settings}"
    );
    // The forge is a connection, which the reading loop's skill calls.
    assert_eq!(
        settings["connections"][0]["connector"], "fixture/forge",
        "{settings}"
    );
    assert_eq!(
        settings["connections"][0]["loops"],
        json!(["reading"]),
        "{settings}"
    );
    // No wake here called the model, so there's no last call to show.
    assert!(
        settings["models"][0].get("last_call").is_none(),
        "{settings}"
    );
    assert!(settings.get("link").is_none(), "{settings}");

    // The connectors a person can connect, each drawn one way: those runx
    // carries, with their marks, prices, ways in and hosts, then the
    // workspace's own.
    let connectors = client.read("runx://connectors")?.remove(0);
    let connector = |name: &str| {
        connectors["connectors"]
            .as_array()
            .and_then(|all| all.iter().find(|entry| entry["name"] == name))
            .cloned()
            .ok_or(format!("no {name} in {connectors}"))
    };
    let browser = connector("browser")?;
    assert!(
        browser["mark"]
            .as_str()
            .is_some_and(|mark| mark.starts_with("<svg")),
        "{browser}"
    );
    assert_eq!(browser["connects"], json!(["session"]), "{browser}");
    assert_eq!(browser["costs"]["search.query"], 0, "{browser}");
    let exa = connector("exa")?;
    assert_eq!(exa["connects"], json!(["key"]), "{exa}");
    assert_eq!(exa["costs"]["search.query"], 14000, "{exa}");
    assert_eq!(exa["reaches"], json!(["api.exa.ai"]), "{exa}");
    assert!(exa.get("workspace").is_none(), "{exa}");
    let forge = connector("fixture/forge")?;
    assert_eq!(forge["workspace"], json!(workspace), "{forge}");

    // The skills a loop here can call: runx's own, vouched for as its own,
    // and the workspace's, each method weighed and joined to its loops.
    let skills = client.read("runx://skills")?.remove(0);
    let skill = |package: &str| {
        skills["skills"]
            .as_array()
            .and_then(|skills| skills.iter().find(|skill| skill["package"] == package))
            .cloned()
            .ok_or(format!("no {package} in {skills}"))
    };
    // runx's own reflection is offered by the loop it ships; its revert is
    // neither offered nor called here.
    let reflect = skill("runx/reflect")?;
    assert_eq!(reflect["tier"], "first_party", "{reflect}");
    assert_eq!(reflect["calls"], "runx/reflect", "{reflect}");
    // The loop it ships, to start one from.
    assert!(
        reflect["template"]["calls"]
            .as_str()
            .is_some_and(|calls| calls.starts_with("runx/reflect#")),
        "{reflect}"
    );
    assert!(reflect.get("workspace").is_none(), "{reflect}");
    assert!(
        reflect["methods"]
            .as_array()
            .is_some_and(|methods| methods.iter().any(|method| {
                method["name"] == "reflect"
                    && method["step_outputs"]
                        .as_array()
                        .is_some_and(|outputs| outputs.contains(&json!("loop")))
            })),
        "{reflect}"
    );
    assert!(skill("runx/revert").is_err(), "{skills}");
    let asker = skill("project:asker")?;
    assert_eq!(asker["workspace"], workspace.as_str(), "{asker}");
    assert_eq!(asker["calls"], "./skills/asker", "{asker}");
    assert!(asker.get("tier").is_none(), "{asker}");
    assert_eq!(
        asker["methods"],
        json!([{
            "name": "write", "inputs": [], "pauses": true, "spends": false, "turns": false,
            "input_schema": {"type": "object", "properties": {}, "required": [], "additionalProperties": false},
            "step_outputs": [],
        }]),
        "{asker}"
    );
    assert_eq!(
        asker["loops"],
        json!([{"workspace": workspace, "loop": "asking"}]),
        "{asker}"
    );
    let payer = skill("project:payer")?;
    assert_eq!(
        payer["methods"],
        json!([{
            "name": "keep",
            "inputs": [],
            "input_schema": {"type": "object", "properties": {}, "required": [], "additionalProperties": false},
            "step_outputs": [],
            "pauses": true,
            "spends": false,
            "turns": false,
        }, {
            "name": "pay",
            "purpose": "Pay for one resource.",
            "inputs": [
                {"name": "url", "type": "string", "required": true},
                {"name": "note", "type": "string", "required": false},
            ],
            "input_schema": {"type": "object", "properties": {"note": {"type": "string"}, "url": {"type": "string"}}, "required": ["url"], "additionalProperties": false},
            "step_outputs": [],
            "pauses": true,
            "spends": true,
            "turns": false,
        }]),
        "{payer}"
    );
    assert!(payer.get("loops").is_none(), "{payer}");
    // Its page: the skills view names it by digest, and it reads whole at
    // the skill's path. A path that holds no skill reads nothing.
    let digest = payer["view"]
        .as_str()
        .ok_or(format!("no page in {payer}"))?;
    assert!(digest.starts_with("sha256:"), "{payer}");
    let page = client
        .read(&format!("runx://views/{workspace}/skills/payer"))?
        .remove(0);
    assert_eq!(page["schema"], "runx.skill_page.v1", "{page}");
    assert_eq!(page["calls"], "./skills/payer", "{page}");
    assert_eq!(page["page_digest"], digest, "{page}");
    assert_eq!(page["package_digest"], payer["package_digest"], "{page}");
    assert_eq!(
        page["page"], "<!doctype html><title>Payer</title><p>Paid.</p>\n",
        "{page}"
    );
    assert!(
        client
            .read(&format!("runx://views/{workspace}/skills/nothing"))
            .is_err()
    );

    // What runx keeps for the person: the observation as it stands now,
    // with the one it superseded.
    let memory = client.read("runx://memory")?.remove(0);
    let entries = memory["entries"].as_array().ok_or("entries")?;
    assert_eq!(entries.len(), 1, "{memory}");
    let entry = &entries[0];
    assert_eq!(entry["handle"], observed, "{memory}");
    assert_eq!(entry["kind"], "observed", "{memory}");
    assert_eq!(entry["level"], "personal", "{memory}");
    assert_eq!(entry["purpose"], "observation", "{memory}");
    assert_eq!(
        entry["text"], "Replies come from ops@ addresses, 7 of 11.",
        "{memory}"
    );
    assert_eq!(entry["date"], "2026-11-18", "{memory}");
    assert_eq!(entry["version"], 2, "{memory}");
    assert_eq!(entry["sources"], json!(["11 runs of outreach"]), "{memory}");
    assert_eq!(entry["history"][0]["version"], 1, "{memory}");
    assert_eq!(
        entry["history"][0]["text"], "Replies come from ops@ addresses, 3 of 4.",
        "{memory}"
    );
    assert!(memory.get("unread").is_none(), "{memory}");

    // An agent is refused what's a person's, by the channel, never by the
    // command's own words.
    let refused = client.call(
        "loop_run_now",
        json!({"workspace": workspace, "loop": "asking"}),
    )?;
    assert_eq!(refused["isError"], true, "{refused}");
    assert!(
        refused.to_string().contains("a person's to give"),
        "{refused}"
    );
    // Making a loop is a person's act too.
    let made = client.call(
        "loop_new",
        json!({
            "workspace": workspace,
            "loop": "another",
            "calls": "./skills/asker#write",
            "brief": "Write it again.",
            "on": [{"every": "1d"}],
        }),
    )?;
    assert_eq!(made["isError"], true, "{made}");
    assert!(made.to_string().contains("a person's to give"), "{made}");
    assert!(!root.join("loops/another.yaml").exists());
    let digest = waiting["requests"][0]["waited"]["request_digest"].clone();
    let address = waiting["requests"][0]["waited"]["address"]
        .as_str()
        .ok_or("an address")?
        .to_owned();
    let approval = client.call(
        "answer",
        json!({
            "workspace": workspace,
            "run": run,
            "answers": {"approvals": {address: {"request_digest": digest, "approved": true}}},
        }),
    )?;
    assert_eq!(approval["isError"], true, "{approval}");
    assert!(!root.join("told.txt").exists());
    Ok(())
}

/// A loop that ticks every hour, asking nothing of the person.
pub(super) fn write_ticking_loop(root: &Path) -> TestResult {
    let skill = root.join("skills/ticker");
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: ticker\ndescription: Digests a word.\n---\n\nTicks.\n",
    )?;
    fs::write(
        skill.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  tick:\n    steps:\n      - id: tick\n        tool: data.digest\n        inputs: {value: tick}\n",
    )?;
    fs::create_dir_all(root.join("loops"))?;
    fs::write(
        root.join("loops/hourly.yaml"),
        "calls: ./skills/ticker#tick\nbrief: Tick.\non: [{every: 1h}]\n",
    )?;
    Ok(())
}

/// What sim mode says of the clock, while the always-on runx is in it.
fn sim_said(root: &Path) -> TestResult<Option<Value>> {
    match fs::read(root.join("home/always-on/sim.json")) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Watch the always-on's day until `done` holds of what sim mode says.
pub(super) fn watch_sim(root: &Path, done: impl Fn(&Value) -> bool) -> TestResult<Value> {
    watch_sim_until(root, |said| Ok(done(said).then(|| said.clone())))
}

fn watch_sim_until<T>(
    root: &Path,
    mut observed: impl FnMut(&Value) -> TestResult<Option<T>>,
) -> TestResult<T> {
    let dir = root.join("home/always-on");
    let port = fs::read_to_string(dir.join("port"))?.trim().to_owned();
    let token = fs::read_to_string(dir.join("token"))?.trim().to_owned();
    // Each due time a loop passes commits to its store, and moves the day.
    PortClient::connect(port.parse()?, &token)?.until("runx://today", |_| match sim_said(root)? {
        Some(said) => observed(&said),
        None => Ok(None),
    })
}

/// In sim mode nothing waits on the clock: each due time runs at once, in
/// order, as now, so an hourly loop passes hours in moments, and every runx
/// of the home reads the same time (contracts/sim-mode.md).
#[test]
fn sim_mode_takes_each_due_time_as_now_without_waiting() -> TestResult {
    let root = temp_root("runx-sim");
    let _on = AlwaysOn::of(&root);
    fs::create_dir_all(&root)?;
    write_ticking_loop(&root)?;
    let started = runx(&root, &["start", "hourly"]).output()?;
    assert!(
        started.status.success(),
        "{}",
        String::from_utf8_lossy(&started.stderr)
    );
    let on = runx(&root, &["on", "--sim", "--not-at-login"]).output()?;
    assert!(
        on.status.success(),
        "{}",
        String::from_utf8_lossy(&on.stderr)
    );
    let ran = (|| -> TestResult<(i64, Value, String)> {
        let first = sim_said(&root)?.ok_or("sim mode says where its clock stands")?;
        let from = first["millis"].as_i64().ok_or("an instant")?;
        let hours = 3 * 3_600_000;
        // Until the ticker has run at three hours on: its clock reaching that
        // time comes before the wake due then has run.
        let later = watch_sim_until(&root, |said| {
            if !said["millis"].as_i64().is_some_and(|at| at >= from + hours) {
                return Ok(None);
            }
            let loops: Value =
                serde_json::from_slice(&runx(&root, &["loops", "--json"]).output()?.stdout)?;
            let ran = match loops["loops"][0]["last"]["at"].as_str() {
                Some(last) => {
                    chrono::DateTime::parse_from_rfc3339(last)?.timestamp_millis() >= from + hours
                }
                None => false,
            };
            Ok(ran.then(|| said.clone()))
        })?;
        let status = runx(&root, &["status"]).output()?;
        Ok((
            from,
            later,
            String::from_utf8_lossy(&status.stdout).into_owned(),
        ))
    })();
    let off = runx(&root, &["off"]).output()?;
    assert_eq!(String::from_utf8_lossy(&off.stdout), "runx is off\n");
    let (from, later, status) = ran?;
    assert_eq!(later["holding"], false, "{later}");
    assert!(status.contains("in sim mode at "), "{status}");
    // The ticker's runs read the time each was due as now.
    let loops: Value = serde_json::from_slice(&runx(&root, &["loops", "--json"]).output()?.stdout)?;
    let last = loops["loops"][0]["last"]["at"]
        .as_str()
        .ok_or_else(|| format!("the loop ran: {loops}"))?;
    let last = chrono::DateTime::parse_from_rfc3339(last)?.timestamp_millis();
    assert!(last >= from + 3 * 3_600_000, "{loops}");
    // Off, the saved instant remains available for a later simulated start.
    let checkpoint = sim_said(&root)?.ok_or("a saved simulation instant")?;
    assert!(checkpoint["millis"].as_i64() >= later["millis"].as_i64());
    let status = runx(&root, &["status"]).output()?;
    assert!(String::from_utf8_lossy(&status.stdout).starts_with("runx is off"));
    Ok(())
}

/// Sim mode holds while the person has something to answer: the clock
/// stays where the request was asked, and an hourly loop beside it waits
/// with it, until they answer.
#[test]
fn sim_mode_holds_while_the_person_has_something_to_answer() -> TestResult {
    let root = temp_root("runx-sim-hold");
    let _on = AlwaysOn::of(&root);
    fs::create_dir_all(&root)?;
    write_asking_loop(&root)?;
    write_ticking_loop(&root)?;
    for name in ["asking", "hourly"] {
        let started = runx(&root, &["start", name]).output()?;
        assert!(
            started.status.success(),
            "{}",
            String::from_utf8_lossy(&started.stderr)
        );
    }
    let on = runx(&root, &["on", "--sim", "--not-at-login"]).output()?;
    assert!(
        on.status.success(),
        "{}",
        String::from_utf8_lossy(&on.stderr)
    );
    let held = (|| -> TestResult<(Value, String, Value)> {
        let held = watch_sim(&root, |said| said["holding"] == true)?;
        let status = runx(&root, &["status"]).output()?;
        let still = sim_said(&root)?.ok_or("still in sim mode")?;
        Ok((
            held,
            String::from_utf8_lossy(&status.stdout).into_owned(),
            still,
        ))
    })();
    let off = runx(&root, &["off"]).output()?;
    assert_eq!(String::from_utf8_lossy(&off.stdout), "runx is off\n");
    let (held, status, still) = held?;
    assert!(status.contains("holding for what waits on you"), "{status}");
    // Holding, the hourly loop never moved the clock past the request.
    assert_eq!(still["millis"], held["millis"], "{still}");
    assert!(!root.join("told.txt").exists());
    Ok(())
}

/// A loop whose hourly wake ends asking the person to review, by a notice
/// whose action is its `review` method.
fn write_noting_loop(root: &Path, advisory: bool) -> TestResult {
    let skill = root.join("skills/noter");
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: noter\ndescription: Asks for a review.\n---\n\nNotes.\n",
    )?;
    fs::write(
        skill.join("noter.mjs"),
        format!(
            "export const cycle = () => ({{ loop: {{ changed: true, notices: [{{ text: \"Drafts wait.\", action: {{ method: \"review\", label: \"Review\"{} }} }}] }} }});\nexport const review = () => ({{ reviewed: true }});\n",
            if advisory { ", advisory: true" } else { "" }
        ),
    )?;
    fs::write(
        skill.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  cycle:\n    steps:\n      - id: cycle\n        tool: {module: noter.mjs, export: cycle}\n        outputs:\n          loop: {type: object}\n  review:\n    steps:\n      - id: review\n        tool: {module: noter.mjs, export: review}\n        outputs:\n          reviewed: {type: boolean}\n",
    )?;
    fs::create_dir_all(root.join("loops"))?;
    fs::write(
        root.join("loops/noting.yaml"),
        "calls: ./skills/noter#cycle\nbrief: Ask for a review.\non: [{every: 1h}]\n",
    )?;
    Ok(())
}

/// A loop's latest notice with an action holds sim mode until the person
/// acts on it, by running that action, as they would on reading it.
#[test]
fn sim_mode_holds_on_a_notice_until_the_person_runs_its_action() -> TestResult {
    let root = temp_root("runx-sim-notice");
    let _on = AlwaysOn::of(&root);
    fs::create_dir_all(&root)?;
    write_noting_loop(&root, false)?;
    let started = runx(&root, &["start", "noting"]).output()?;
    assert!(
        started.status.success(),
        "{}",
        String::from_utf8_lossy(&started.stderr)
    );
    let on = runx(&root, &["on", "--sim", "--not-at-login"]).output()?;
    assert!(
        on.status.success(),
        "{}",
        String::from_utf8_lossy(&on.stderr)
    );
    let acted = (|| -> TestResult<(Value, Value, Value)> {
        let held = watch_sim(&root, |said| said["holding"] == true)?;
        let still = sim_said(&root)?.ok_or("still in sim mode")?;
        let reviewed = runx(&root, &["run", "noting", "review", "--json"]).output()?;
        assert!(
            reviewed.status.success(),
            "{}",
            String::from_utf8_lossy(&reviewed.stderr)
        );
        let from = held["millis"].as_i64().ok_or("an instant")?;
        let moved = watch_sim(&root, |said| {
            said["millis"].as_i64().is_some_and(|at| at > from)
        })?;
        Ok((held, still, moved))
    })();
    let off = runx(&root, &["off"]).output()?;
    assert_eq!(String::from_utf8_lossy(&off.stdout), "runx is off\n");
    let (held, still, moved) = acted?;
    // Held, the clock stayed where the notice was given.
    assert_eq!(still["millis"], held["millis"], "{still}");
    // Acted on, it moved to the loop's next wake.
    assert!(
        moved["millis"].as_i64() > held["millis"].as_i64(),
        "{moved}"
    );
    Ok(())
}

/// A loop that can't run holds sim mode where it couldn't, rather than
/// running its retries forward without end; the person's run of it, once
/// it can, lets the clock move on.
#[test]
fn sim_mode_holds_on_a_loop_that_couldnt_run_until_the_person_runs_it() -> TestResult {
    let root = temp_root("runx-sim-couldnt");
    let _on = AlwaysOn::of(&root);
    fs::create_dir_all(&root)?;
    write_ticking_loop(&root)?;
    let started = runx(&root, &["start", "hourly"]).output()?;
    assert!(
        started.status.success(),
        "{}",
        String::from_utf8_lossy(&started.stderr)
    );
    // Its skill gone, no wake of it can run.
    let (skill, aside) = (root.join("skills/ticker"), root.join("ticker-aside"));
    fs::rename(&skill, &aside)?;
    let on = runx(&root, &["on", "--sim", "--not-at-login"]).output()?;
    assert!(
        on.status.success(),
        "{}",
        String::from_utf8_lossy(&on.stderr)
    );
    let ran = (|| -> TestResult<(Value, Value, Value)> {
        let held = watch_sim(&root, |said| said["holding"] == true)?;
        let still = sim_said(&root)?.ok_or("still in sim mode")?;
        fs::rename(&aside, &skill)?;
        let woke = runx(&root, &["run", "hourly"]).output()?;
        assert!(
            woke.status.success(),
            "{}",
            String::from_utf8_lossy(&woke.stderr)
        );
        let from = held["millis"].as_i64().ok_or("an instant")?;
        let moved = watch_sim(&root, |said| {
            said["millis"].as_i64().is_some_and(|at| at > from)
        })?;
        Ok((held, still, moved))
    })();
    let off = runx(&root, &["off"]).output()?;
    assert_eq!(String::from_utf8_lossy(&off.stdout), "runx is off\n");
    let (held, still, moved) = ran?;
    // Held, the clock stayed where the loop couldn't run.
    assert_eq!(still["millis"], held["millis"], "{still}");
    // Run once it could, the loop let the clock move to its next wake.
    assert!(
        moved["millis"].as_i64() > held["millis"].as_i64(),
        "{moved}"
    );
    Ok(())
}

#[test]
fn advisory_action_stays_visible_while_sim_time_continues() -> TestResult {
    let root = temp_root("runx-sim-advisory");
    let _on = AlwaysOn::of(&root);
    fs::create_dir_all(&root)?;
    write_noting_loop(&root, true)?;
    write_ticking_loop(&root)?;
    for name in ["noting", "hourly"] {
        let output = runx(&root, &["start", name]).output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let on = runx(&root, &["on", "--sim", "--not-at-login"]).output()?;
    assert!(
        on.status.success(),
        "{}",
        String::from_utf8_lossy(&on.stderr)
    );
    let checked = (|| -> TestResult {
        let notice_view = || -> TestResult<Value> {
            let output = runx(&root, &["loop", "show", "noting", "--json"]).output()?;
            if !output.status.success() {
                return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
            }
            Ok(serde_json::from_slice(&output.stdout)?)
        };
        let has_advisory = |view: &Value| {
            view["notices"].as_array().is_some_and(|notices| {
                notices.iter().any(|notice| {
                    notice["action"]["method"] == "review" && notice["action"]["advisory"] == true
                })
            })
        };
        let millis = watch_sim_until(&root, |said| {
            let view = notice_view()?;
            Ok(said["millis"].as_i64().filter(|_| has_advisory(&view)))
        })?;
        let moved = watch_sim(&root, |said| {
            said["millis"]
                .as_i64()
                .is_some_and(|at| at >= millis + 3_600_000)
        })?;
        assert_eq!(moved["holding"], false, "{moved}");
        let view = notice_view()?;
        assert!(has_advisory(&view), "{view}");
        Ok(())
    })();
    let _off = runx(&root, &["off"]).output()?;
    checked
}
