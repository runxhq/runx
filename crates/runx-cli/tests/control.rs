//! runx's views and commands over MCP on the always-on's port (control §6
//! and §7): an agent on this machine, holding the home's token, reads the
//! person's day as it changes and is refused what only a person gives.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use crate::support::port_client::PortClient;
use crate::support::{temp_root, unsigned_runx_command_at};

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
    let read = runx_runtime::run_record::read_run(&env, &root, &run, None)?;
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
        let mut client = PortClient::connect(port.parse()?, &token)?;
        let changed = client.watch()?;
        client.request("resources/subscribe", json!({"uri": "runx://today"}))?;
        while runx_runtime::run_record::read_run(&env, &root, &run, None)?
            .run
            .state
            != runx_runtime::RunState::Sealed
        {
            changed
                .recv()
                .map_err(|_| "the server stopped telling what changed")?;
        }
        Ok(())
    })();
    let off = runx(&root, &["off"]).output()?;
    assert_eq!(String::from_utf8_lossy(&off.stdout), "runx is off\n");
    driven?;
    assert_eq!(fs::read_to_string(root.join("told.txt"))?, "told");
    Ok(())
}

/// A served workspace runx can't read, one removed or whose store doesn't
/// read, is Not ready in the person's day, and every other workspace's day
/// is read as before; and a list of the served workspaces that can't be
/// read is refused, never written over.
#[test]
fn a_served_workspace_runx_cant_read_is_not_ready_and_the_rest_of_the_day_reads() -> TestResult {
    let root = temp_root("runx-unread");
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
        unready
            .iter()
            .all(|unready| unready["what"] == "store" && unready["loops"] == json!([])),
        "{today}"
    );
    assert!(
        unready
            .iter()
            .any(|unready| unready["name"] == gone_at.as_str()),
        "the removed workspace, where it lay: {today}"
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
    let changed = client.watch()?;
    // The server speaks 2025-06-18, whose subscription is resources/subscribe.
    client.request("resources/subscribe", json!({"uri": "runx://today"}))?;

    // The person's day, read again each time a store moves, until the
    // loop's wake waits on them.
    let today = loop {
        let today = client.read("runx://today")?.remove(0);
        if today["tally"]["waiting"] == 1 {
            break today;
        }
        changed
            .recv()
            .map_err(|_| "the server stopped telling what changed")?;
    };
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

    // runx's own settings: on, on its port, its model, and nothing linked.
    let settings = client.read("runx://settings")?.remove(0);
    assert_eq!(settings["runx"]["on"], true, "{settings}");
    assert_eq!(settings["runx"]["port"].to_string(), port, "{settings}");
    assert_eq!(settings["model"]["model"], "local-model", "{settings}");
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
    assert!(settings["model"].get("last_call").is_none(), "{settings}");
    assert!(settings.get("link").is_none(), "{settings}");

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
    assert!(skill("runx/revert").is_err(), "{skills}");
    let asker = skill("project:asker")?;
    assert_eq!(asker["workspace"], workspace.as_str(), "{asker}");
    assert_eq!(asker["calls"], "./skills/asker", "{asker}");
    assert!(asker.get("tier").is_none(), "{asker}");
    assert_eq!(
        asker["methods"],
        json!([{"name": "write", "inputs": [], "pauses": true, "spends": false}]),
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
            "pauses": true,
            "spends": false,
        }, {
            "name": "pay",
            "purpose": "Pay for one resource.",
            "inputs": [
                {"name": "note", "type": "string", "required": false},
                {"name": "url", "type": "string", "required": true},
            ],
            "pauses": true,
            "spends": true,
        }]),
        "{payer}"
    );
    assert!(payer.get("loops").is_none(), "{payer}");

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
