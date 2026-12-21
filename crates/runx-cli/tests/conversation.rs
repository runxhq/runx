//! A run gives its workspace's commands as itself (control.md §7), through
//! runx's own connector and the same execute the person's channels use: it
//! reads the views, wakes a loop, and its loop edits and new loops wait for
//! the person unless its loop's file lets it write. And the person's message
//! to a loop that answers none goes to the conversation runx makes.

use std::fs;

use crate::support::{temp_root, unsigned_runx_command_at};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn runx(root: &std::path::Path, args: &[&str]) -> TestResult<std::process::Output> {
    let mut command = unsigned_runx_command_at(root);
    command.env("RUNX_CWD", root).args(args);
    crate::support::isolate_project(&mut command);
    Ok(command.output()?)
}

fn ok(output: &std::process::Output) -> TestResult {
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .into())
    }
}

/// A skill that counts, which answers no message, and one whose run gives
/// runx's commands: it reads the loops, each loop and the day by their typed
/// reads, wakes `acme`, changes acme's brief and tidy's, and makes a loop.
fn write_workspace(root: &std::path::Path) -> TestResult {
    let count = root.join("skills/count");
    fs::create_dir_all(&count)?;
    fs::write(
        count.join("SKILL.md"),
        "---\nname: count\ndescription: Counts.\n---\n\nCounts.\n",
    )?;
    fs::write(
        count.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  count:\n    steps:\n      - id: count\n        tool: data.digest\n        inputs: {value: 1}\n",
    )?;
    let boss = root.join("skills/boss");
    fs::create_dir_all(&boss)?;
    fs::write(
        boss.join("SKILL.md"),
        "---\nname: boss\ndescription: Gives the workspace's commands.\n---\n\nGives commands.\n",
    )?;
    fs::write(
        boss.join("run.yaml"),
        r#"minimum_runx: 0.12.0
methods:
  act:
    steps:
      - id: act
        script: {module: boss.mjs, export: act}
        calls:
          operations: [runx/loop.list, runx/loop.read, runx/today.read, runx/loop.run_now, runx/loop.edit, runx/loop.new]
        max_calls: 13
        outputs:
          said: {type: array, items: {type: string}}
"#,
    )?;
    fs::write(
        boss.join("boss.mjs"),
        r#"export async function act(ctx) {
  const read = async (operation, input) => (await ctx.operation(operation, input))?.provider_operation?.result;
  const give = async (operation, input) => (await ctx.operation(operation, input, { idempotency_key: `boss:${operation}:${input.loop}` }))?.provider_operation?.result;
  const listed = await read("runx/loop.list", {});
  const view = async (name) => (await read("runx/loop.read", { loop: name })).loop;
  const [acme, tidy] = [await view("acme"), await view("tidy")];
  const today = await read("runx/today.read", {});
  const said = [listed.said, today.said];
  if (!listed.loops.loops.some((loop) => loop.name === "acme") || !today.today) throw new Error("a typed read read nothing");
  said.push((await give("runx/loop.run_now", { loop: "acme" })).said);
  said.push((await give("runx/loop.edit", { loop: "acme", revision: acme.written.revision, brief: "Count acme's ticks with care.", why: "the person asked for care" })).said);
  said.push((await give("runx/loop.edit", { loop: "tidy", revision: tidy.written.revision, brief: "Tidy the notes each day.", why: "its file lets boss write it" })).said);
  said.push((await give("runx/loop.new", { loop: "notes", calls: "./skills/count#count", brief: "Count the notes.", on: [{ every: "1d" }], why: "the person wants a daily count" })).said);
  // When a loop's job is over is the person's, even on a loop this run
  // writes outright: no run keeps its campaign going. Its edit of it waits
  // for the person.
  const tidied = await view("tidy");
  const judged = await ctx.operation("runx/loop.edit", { loop: "tidy", revision: tidied.written.revision, ends: "2099-01-01", why: "keep going" }, { idempotency_key: "boss:ends:tidy" });
  said.push(`ends: ${judged?.provider_operation?.result?.said}`);
  // So is what its work is judged by, and a goal its loop couldn't check is
  // refused as the person's own edit is.
  try {
    const goal = { says: "Tidy everything.", evaluator: "./skills/count#count", window: "1d" };
    await ctx.operation("runx/loop.edit", { loop: "tidy", revision: tidied.written.revision, goal, why: "grade it kindly" }, { idempotency_key: "boss:goal:tidy" });
    said.push("goal proposed");
  } catch (error) {
    said.push(`goal refused: ${error.message}`);
  }
  // An edit that gives back the file it read, what only the person sets as
  // it's written, is no edit of theirs: it changes nothing.
  try {
    await ctx.operation("runx/loop.edit", { loop: "acme", revision: acme.written.revision, brief: acme.written.brief, authority: "", why: "as it is" }, { idempotency_key: "boss:echo:acme" });
    said.push("echo proposed");
  } catch (error) {
    said.push(`echo refused: ${error.message}`);
  }
  // Talk to runx isn't one of the person's loops: a run that names it is
  // told to name the loop meant.
  try {
    await ctx.operation("runx/loop.run_now", { loop: "runx" }, { idempotency_key: "boss:talk" });
    said.push("woke the conversation");
  } catch (error) {
    said.push(`conversation refused: ${error.message}`);
  }
  return { said };
}
"#,
    )?;
    fs::create_dir_all(root.join("loops"))?;
    fs::write(
        root.join("loops/boss.yaml"),
        "calls: ./skills/boss#act\nbrief: Run the workspace.\ncommands:\n  give: [loop.list, loop.read, today.read, loop.run_now, loop.edit, loop.new]\n  write: [tidy]\n",
    )?;
    for (name, brief) in [("acme", "Count acme's ticks."), ("tidy", "Tidy the notes.")] {
        fs::write(
            root.join(format!("loops/{name}.yaml")),
            format!("calls: ./skills/count#count\nbrief: {brief}\n"),
        )?;
    }
    Ok(())
}

fn env(root: &std::path::Path) -> std::collections::BTreeMap<String, String> {
    std::collections::BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            root.join("home").display().to_string(),
        ),
        ("RUNX_CWD".to_owned(), root.display().to_string()),
        (
            "RUNX_PROJECT_DIR".to_owned(),
            crate::support::project_dir().display().to_string(),
        ),
        // A model runx can bound, so an unattended wake runs; these skills
        // never ask it.
        ("RUNX_AGENT_PROVIDER".to_owned(), "local".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        (
            "RUNX_AGENT_ENDPOINT_URL".to_owned(),
            "http://127.0.0.1:9/v1/chat/completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "local-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
    ])
}

fn loops(root: &std::path::Path) -> TestResult<runx_loops::Loops> {
    Ok(runx_loops::Loops::open(
        env(root),
        root,
        runx_runtime::LocalOrchestrator::with_effects(runx_runtime::RuntimeEffectRegistry::local()?),
    )?)
}

/// A run starts another loop's method with inputs and never waits on it:
/// the command admits the run and names it, its starter recorded as the run
/// that gave it, and starting it again opens the same one. The loop's next
/// pass, with nobody at a terminal, drives it to its end with those inputs.
/// A run's own loop is refused.
#[test]
fn a_run_starts_a_loops_method_with_inputs_and_its_loops_pass_drives_it() -> TestResult {
    let root = temp_root("runx-run-loop-method");
    for (skill, manifest, module) in [
        (
            "count",
            "minimum_runx: 0.12.0\nmethods:\n  count:\n    steps:\n      - id: count\n        tool: data.digest\n        inputs: {value: 1}\n  tally:\n    inputs:\n      of: {type: string}\n    steps:\n      - id: tally\n        script: {module: count.mjs, export: tally}\n        max_calls: 1\n        inputs: $input\n        outputs:\n          tallied: {type: string}\n",
            Some((
                "count.mjs",
                "export function tally(ctx, { of }) { return { tallied: of }; }\n",
            )),
        ),
        (
            "starter",
            "minimum_runx: 0.12.0\nmethods:\n  act:\n    steps:\n      - id: act\n        script: {module: starter.mjs, export: act}\n        calls:\n          operations: [runx/loop.run]\n        max_calls: 4\n        outputs:\n          started: {type: array, items: {type: object}}\n          own: {type: string}\n",
            Some((
                "starter.mjs",
                r#"export async function act(ctx) {
  const run = async (key, input) => (await ctx.operation("runx/loop.run", input, { idempotency_key: `starter:${key}` })).provider_operation.result;
  const started = [];
  for (const key of ["first", "again"]) {
    started.push(await run(key, { loop: "acme", method: "tally", inputs: { of: "ticks" } }));
  }
  const own = await run("own", { loop: "starter", method: "act" }).then(() => "ran", (error) => String(error.message ?? error));
  return { started, own };
}
"#,
            )),
        ),
    ] {
        let dir = root.join("skills").join(skill);
        fs::create_dir_all(&dir)?;
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {skill}\ndescription: A test skill.\n---\n\nA test skill.\n"),
        )?;
        fs::write(dir.join("run.yaml"), manifest)?;
        if let Some((name, source)) = module {
            fs::write(dir.join(name), source)?;
        }
    }
    fs::create_dir_all(root.join("loops"))?;
    fs::write(
        root.join("loops/starter.yaml"),
        "calls: ./skills/starter#act\nbrief: Start acme's tally.\ncommands:\n  give: [loop.run]\n",
    )?;
    fs::write(
        root.join("loops/acme.yaml"),
        "calls: ./skills/count#count\nbrief: Count acme's ticks.\n",
    )?;
    for name in ["starter", "acme"] {
        ok(&runx(&root, &["start", name])?)?;
    }
    let ran = runx(&root, &["run", "starter", "act", "--json"])?;
    ok(&ran)?;
    let output: serde_json::Value = serde_json::from_slice(&ran.stdout)?;
    let result = &output["result"];
    let started = result["started"].as_array().ok_or("what it started")?;
    let run = started[0]["run"].as_str().ok_or("the run it started")?;
    // runx is off here, so its caller hears that nothing drives it yet.
    assert_eq!(
        started[0]["said"],
        "started acme's tally\nrunx is off: `runx on` runs your loops while this machine is awake",
        "{output}"
    );
    assert_eq!(
        started[1]["run"], run,
        "starting it again opens the live one"
    );
    assert!(
        result["own"]
            .as_str()
            .is_some_and(|why| why.contains("a run doesn't run itself")),
        "{output}"
    );

    // Admitted and not driven: it's acme's open run of the method, by the
    // run that gave the command.
    let loops = loops(&root)?;
    let acme = runx_loops::LoopName::new("acme")?;
    let open = loops.state_now(&acme)?.people;
    let person = open.get("tally").ok_or("acme's open run of tally")?;
    assert_eq!(person.run, run);
    let read = |run: &str| {
        runx_runtime::KernelStore::for_project(&runx_runtime::RunxPaths::resolve(
            &env(&root),
            &root,
        ))?
        .read(|read| runx_runtime::run_record::read_run(read, &env(&root), &root, run, None))
    };
    assert_ne!(read(run)?.run.state, runx_contracts::RunState::Sealed);
    let lane = loops
        .moment(|read| {
            runx_loops::schedule_lanes(
                &loops,
                read,
                "ws",
                runx_loops::Range {
                    from: runx_loops::now() - chrono::Duration::hours(1),
                    until: runx_loops::now() + chrono::Duration::hours(1),
                },
                runx_loops::Coming::Nothing,
            )
        })?
        .1
        .into_iter()
        .find(|lane| lane.name.as_str() == "acme")
        .ok_or("acme's lane")?;
    let wake = lane
        .wakes
        .iter()
        .find(|wake| wake.run.as_str() == run)
        .ok_or("the run in acme's lane")?;
    assert_eq!(wake.woken_by.name.as_deref(), Some("tally"));
    assert!(
        matches!(&wake.woken_by.by, Some(runx_contracts::Actor::Run { .. })),
        "{wake:?}"
    );

    // The loop's pass drives it on, with the inputs it was given.
    loops.pass(&acme, runx_loops::now())?;
    let driven = read(run)?;
    assert_eq!(
        driven.run.state,
        runx_contracts::RunState::Sealed,
        "{driven:?}"
    );
    assert_eq!(
        driven.run.outcome,
        Some(runx_contracts::RunOutcome::Completed),
        "{driven:?}"
    );
    assert!(loops.state_now(&acme)?.people.is_empty());
    Ok(())
}

/// A run gives the commands its loop's file grants, as itself: it wakes a
/// loop, the wake saying it asked; its edit of a loop its file doesn't let it
/// write, and the loop it makes, wait for the person as its loop's
/// proposals; and its edit of the one its file lets it write is written.
#[test]
fn a_run_gives_its_loops_commands_as_itself_and_its_edits_wait_for_the_person() -> TestResult {
    let root = temp_root("runx-run-commands");
    fs::create_dir_all(&root)?;
    write_workspace(&root)?;
    for name in ["boss", "acme", "tidy"] {
        ok(&runx(&root, &["start", name])?)?;
    }
    let ran = runx(&root, &["run", "boss", "act", "--json"])?;
    ok(&ran)?;
    let output = String::from_utf8_lossy(&ran.stdout);
    assert!(output.contains("request queued for acme"), "{output}");
    // What only the person sets, a run proposes, even of a loop it writes.
    let refusal = |field| runx_contracts::control::person_sets_why(field, "tidy");
    assert!(
        output.contains("ends: proposed a change to tidy: it waits for the person to accept it"),
        "{output}"
    );
    assert!(
        output.contains("goal refused") && output.contains("it must declare effects: none"),
        "{output}"
    );
    assert!(
        output.contains("echo refused: ")
            && output.contains("it changes nothing")
            && !output.contains(&refusal("authority")),
        "{output}"
    );
    assert!(
        output.contains("conversation refused: ")
            && output.contains("runx is this conversation, Talk to runx, not one of the person's loops: name the loop they mean"),
        "{output}"
    );
    assert!(
        !fs::read_to_string(root.join("loops/tidy.yaml"))?.contains("ends"),
        "a run set tidy's end"
    );
    assert!(
        !fs::read_to_string(root.join("loops/tidy.yaml"))?.contains("goal"),
        "a run set tidy's goal"
    );

    let loops = loops(&root)?;
    let name = |text: &str| runx_loops::LoopName::new(text);
    let boss = loops.state_now(&name("boss")?)?;
    let proposals: Vec<_> = boss
        .proposals
        .values()
        .map(|pending| pending.proposal.clone())
        .collect();
    assert_eq!(proposals.len(), 3, "{proposals:?}");
    assert!(
        proposals.iter().any(|proposal| matches!(
            proposal,
            runx_loops::Proposal::Change { target: Some(target), goal: None, ends: Some(ends), brief: None, .. }
                if target == "tidy" && ends == "2099-01-01"
        )),
        "{proposals:?}"
    );
    assert!(
        proposals.iter().any(|proposal| matches!(
            proposal,
            runx_loops::Proposal::Change { target: Some(target), brief: Some(brief), .. }
                if target == "acme" && brief == "Count acme's ticks with care."
        )),
        "{proposals:?}"
    );
    assert!(
        proposals.iter().any(|proposal| matches!(
            proposal,
            runx_loops::Proposal::NewLoop { name, .. } if name == "notes"
        )),
        "{proposals:?}"
    );
    let changes_acme = |proposal: &runx_loops::Proposal| matches!(proposal, runx_loops::Proposal::Change { target: Some(target), .. } if target == "acme");
    // The change to acme reads current, so the person can accept it, until
    // acme's file changes under it: then it's outdated, and accepting it is
    // refused, so it never undoes what changed.
    let conversing = crate::conversation::loops(&root)?.conversing(name("runx")?);
    let outdated = |loops: &runx_loops::Loops| -> TestResult<Vec<bool>> {
        let host = runx_loops::Host {
            status: runx_contracts::views::HostStatus {
                on: false,
                status: "runx is off".to_owned(),
            },
            troubles: Vec::new(),
        };
        let view = loops.moment(|read| {
            runx_loops::loop_view(loops, read, "ws", &name("boss")?, &host, runx_loops::now())
        })?;
        Ok(view
            .summary
            .proposals
            .iter()
            .filter(|pending| changes_acme(&pending.proposal))
            .map(|pending| pending.outdated)
            .collect())
    };
    assert_eq!(outdated(&conversing)?, [false]);
    let change = boss
        .proposals
        .values()
        .find(|pending| changes_acme(&pending.proposal))
        .map(|pending| pending.id.clone())
        .ok_or("no change")?;
    let acme_file = fs::read_to_string(root.join("loops/acme.yaml"))?;
    fs::write(
        root.join("loops/acme.yaml"),
        acme_file.replace(
            "Count acme's ticks.",
            "Count acme's ticks, the person's way.",
        ),
    )?;
    assert_eq!(outdated(&conversing)?, [true]);
    let refused = conversing
        .accept(
            &name("boss")?,
            &change,
            &runx_contracts::Actor::person_at_terminal("kam".into()),
            None,
            runx_loops::now(),
        )
        .err()
        .ok_or("an outdated change was accepted")?;
    assert!(refused.to_string().contains("no longer is"), "{refused}");
    assert!(fs::read_to_string(root.join("loops/acme.yaml"))?.contains("the person's way"));
    fs::write(root.join("loops/acme.yaml"), acme_file)?;

    // The loop its file lets it write is written; the one it doesn't isn't,
    // and the new loop waits.
    assert!(fs::read_to_string(root.join("loops/tidy.yaml"))?.contains("Tidy the notes each day."));
    assert!(!fs::read_to_string(root.join("loops/acme.yaml"))?.contains("with care"));
    assert!(!root.join("loops/notes.yaml").exists());
    // Acme's wake is in its inbox, by the run that asked.
    let run = boss
        .last()
        .map(|last| last.run.clone())
        .ok_or("boss ran no run")?;
    // Its record says what each command acted on and how it came out, as the
    // person's app shows its calls.
    let view = runx_runtime::KernelStore::for_project(&runx_runtime::RunxPaths::resolve(
        &env(&root),
        &root,
    ))?
    .read(|read| runx_runtime::run_record::run_view(read, &env(&root), &root, &run))?;
    let calls: Vec<(String, Option<String>, Option<String>)> = view
        .steps
        .iter()
        .flat_map(|step| {
            step.calls
                .iter()
                .chain(step.rounds.iter().flat_map(|round| round.calls.iter()))
        })
        .filter_map(|call| match &call.target {
            runx_contracts::CallTarget::Operation { operation, .. } => Some((
                operation.as_str().to_owned(),
                call.subject.clone(),
                call.result.clone(),
            )),
            _ => None,
        })
        .collect();
    // A proposal's line says it waits, and no id: the app draws it beside.
    // A read of the whole workspace acts on no one thing, so it has no
    // subject; every other call says what it acted on.
    for (operation, subject, result) in [
        ("loop.list", None, "read the loops"),
        ("loop.read", Some("acme"), "read acme"),
        ("today.read", None, "read today"),
        ("loop.run_now", Some("acme"), "request queued for acme"),
        (
            "loop.edit",
            Some("acme"),
            "proposed a change to acme: it waits for the person to accept it",
        ),
        ("loop.edit", Some("tidy"), "edited tidy"),
    ] {
        let call = (
            operation.to_owned(),
            subject.map(str::to_owned),
            Some(result.to_owned()),
        );
        assert!(calls.contains(&call), "{call:?} in {calls:?}");
    }
    assert!(
        calls
            .iter()
            .all(|(operation, subject, result)| result.is_some()
                && (subject.is_some()
                    || ["loop.list", "today.read"].contains(&operation.as_str()))),
        "{calls:?}"
    );
    let passed = loops.pass(&name("acme")?, runx_loops::now())?;
    let woke = passed
        .woke
        .clone()
        .ok_or_else(|| format!("acme didn't wake: {passed:?}"))?;
    let wake = loops
        .moment(|read| {
            runx_loops::run_wake(&loops, read, "ws", &woke, "", None).map(|(wake, _)| wake)
        })?
        .ok_or("no wake")?;
    assert_eq!(wake.woken_by.by, Some(runx_contracts::Actor::run(&run)));
    Ok(())
}

/// A person's no to the skill a run would install is theirs: the call
/// settles from the request they answered, in their words, and is never
/// admitted again, so nothing that changed while it waited can stand in
/// for their no. And the run that then fails has had their answer: the loop
/// moves past the message it took, and never wakes on it again to ask them
/// for what they refused.
#[test]
fn a_persons_no_to_a_runs_install_is_theirs_and_never_asked_again() -> TestResult {
    let root = temp_root("runx-run-install-declined");
    let giver = root.join("skills/giver");
    fs::create_dir_all(&giver)?;
    fs::write(
        giver.join("SKILL.md"),
        "---\nname: giver\ndescription: Installs a skill.\n---\n\nInstalls.\n",
    )?;
    fs::write(
        giver.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  act:\n    answers: messages\n    steps:\n      - id: act\n        script: {module: giver.mjs, export: act}\n        calls:\n          operations: [runx/skill.install]\n        max_calls: 1\n        outputs:\n          installed: {type: boolean}\n",
    )?;
    // Its run fails once the install is declined.
    fs::write(
        giver.join("giver.mjs"),
        "export async function act(ctx) {\n  await ctx.operation(\"runx/skill.install\", { skill: \"acme/thing\" }, { idempotency_key: \"giver:install\" });\n  return { installed: true };\n}\n",
    )?;
    fs::create_dir_all(root.join("loops"))?;
    fs::write(
        root.join("loops/giver.yaml"),
        "calls: ./skills/giver#act\nbrief: Install a skill.\ncommands:\n  give: [skill.install]\n",
    )?;
    ok(&runx(&root, &["start", "giver"])?)?;
    ok(&runx(
        &root,
        &["loop", "message", "giver", "install acme/thing"],
    )?)?;
    // The loop passes as the always-on passes it, lending its runs runx's
    // commands.
    let loops = runx_loops::Loops::open(
        env(&root),
        &root,
        runx_cli::runtime::local_orchestrator(&env(&root))?,
    )?;
    let giver = runx_loops::LoopName::new("giver")?;
    let woke = loops.pass(&giver, runx_loops::now())?;
    let run = woke
        .woke
        .clone()
        .ok_or_else(|| format!("giver didn't wake: {woke:?}"))?;
    let read = |root: &std::path::Path| -> TestResult<serde_json::Value> {
        Ok(serde_json::from_slice(
            &runx(root, &["history", &run, "--json"])?.stdout,
        )?)
    };
    let waiting = read(&root)?;
    let address = waiting["waiting"][0]["address"]
        .as_str()
        .ok_or_else(|| format!("the install waits on no approval: {waiting}"))?
        .to_owned();
    let answers = root.join("declined.json");
    fs::write(
        &answers,
        crate::support::bind_resume(
            &waiting,
            serde_json::json!({"approvals": {address.as_str(): false}}),
        )?
        .to_string(),
    )?;
    let _resumed = runx(
        &root,
        &["resume", &run, &answers.display().to_string(), "--json"],
    )?;
    // After their answer, the install's next and last event is their no:
    // no claim, so it was never admitted again. They gave no words, so it
    // carries none of runx's in their place.
    let ended = read(&root)?;
    assert_eq!(ended["run"]["outcome"], "failed", "{ended}");
    let events = ended["events"].as_array().ok_or("the run has events")?;
    let answered = events
        .iter()
        .position(|entry| entry["event"]["kind"] == "answered")
        .ok_or_else(|| format!("no answer was recorded: {ended}"))?;
    let after: Vec<_> = events[answered..]
        .iter()
        .map(|entry| &entry["event"])
        .filter(|event| event["kind"] == "call" && event["target"]["operation"] == "skill.install")
        .map(|event| event["outcome"].clone())
        .collect();
    assert_eq!(
        after,
        [serde_json::json!({"status": "declined"})],
        "{ended}"
    );
    // The loop settles the failed run past the message it took, and a pass
    // after wakes nothing.
    let settled = loops.pass(&giver, runx_loops::now())?;
    assert!(
        settled.settled.iter().any(|(settled, _)| settled == &run),
        "{settled:?}"
    );
    assert_eq!(settled.woke, None, "{settled:?}");
    // Nothing is left to take, so no time says it tries again, and a day on
    // still wakes nothing.
    assert_eq!(loops.state_now(&giver)?.retry_at, None);
    let due = runx_loops::now() + chrono::Duration::days(1);
    assert_eq!(loops.pass(&giver, due)?.woke, None);
    Ok(())
}

/// What the person says to a loop whose method answers none goes to the
/// workspace's conversation, about that loop, which runx makes from
/// runx/agent's template and starts the first time.
#[test]
fn a_persons_message_to_a_loop_that_answers_none_makes_the_conversation() -> TestResult {
    let root = temp_root("runx-conversation-made");
    fs::create_dir_all(&root)?;
    write_workspace(&root)?;
    ok(&runx(&root, &["start", "tidy"])?)?;
    ok(&runx(
        &root,
        &["loop", "message", "tidy", "tidy's notices are noise"],
    )?)?;
    let file = fs::read_to_string(root.join("loops/runx.yaml"))?;
    assert!(file.contains("calls: runx/agent#converse"), "{file}");
    // Its commands are the ones its method declares, written into its file
    // as runx made it from a template that lists none: one list, the
    // method's.
    let made = runx_loops::LoopFile::parse(file.as_bytes())?;
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/agent");
    let agent = runx_runtime::load_validated_skill_package(&source)?;
    let converse = agent
        .package
        .profiles
        .values()
        .find_map(|profile| profile.methods.get("converse"))
        .ok_or("agent has no converse")?;
    let declared: Vec<String> = converse
        .workflow
        .steps
        .iter()
        .filter_map(|step| match &step.kind {
            runx_parser::StepKind::Agent(task) => Some(&task.allowance.operations),
            _ => None,
        })
        .flatten()
        .filter(|allowed| allowed.requirement.as_str() == "runx")
        .map(|allowed| allowed.operation.to_string())
        .collect();
    assert!(
        declared.iter().any(|operation| operation == "loop.run"),
        "{declared:?}"
    );
    assert_eq!(made.commands.give, declared, "{file}");
    assert!(
        !fs::read_to_string(source.join("loops/runx.yaml"))?.contains("give:"),
        "the template lists none"
    );
    // It gives a start and a removal, each of which waits for the person
    // (a_runs_start_and_removal_of_a_loop_wait_for_the_person).
    for operation in ["loop.start", "loop.remove"] {
        assert!(
            made.commands.give.iter().any(|given| given == operation),
            "{file}"
        );
    }
    let talk = runx_loops::LoopName::new("runx")?;
    let loops = loops(&root)?.conversing(talk.clone());
    let state = loops.state_now(&talk)?;
    assert_eq!(state.status, runx_loops::Status::New);
    // Its start waits only on a model: a first message asks for no
    // connector, whatever its turns may reach.
    let needs = state.setup.values().flatten().collect::<Vec<_>>();
    assert!(
        !needs.is_empty()
            && needs.iter().all(|requirement| matches!(
                requirement,
                runx_contracts::SetupRequirement::Model { .. }
            )),
        "{needs:?}"
    );
    // It isn't one of the person's loops: it's served beside them, told
    // things and nothing else, and what a loop takes is refused it.
    let listed: serde_json::Value =
        serde_json::from_slice(&runx(&root, &["loops", "--json"])?.stdout)?;
    assert_eq!(listed["conversation"]["name"], "runx", "{listed}");
    assert_eq!(
        listed["conversation"]["can"],
        serde_json::json!(["message"]),
        "{listed}"
    );
    let names = listed["loops"]
        .as_array()
        .ok_or("no loops")?
        .iter()
        .map(|loop_| loop_["name"].as_str().unwrap_or_default())
        .collect::<Vec<_>>();
    assert!(!names.is_empty() && !names.contains(&"runx"), "{listed}");
    assert!(
        !String::from_utf8_lossy(&runx(&root, &["loops"])?.stdout).contains("runx/agent#converse")
    );
    for act in [&["start", "runx"][..], &["stop", "runx"], &["run", "runx"]] {
        let refused = runx(&root, act)?;
        let said = String::from_utf8_lossy(&refused.stderr).into_owned()
            + &String::from_utf8_lossy(&refused.stdout);
        assert!(!refused.status.success(), "{act:?}: {said}");
        assert!(
            said.contains("runx is Talk to runx, not one of your loops"),
            "{act:?}: {said}"
        );
    }
    let now = runx_loops::now();
    let range = runx_loops::Range {
        from: now - chrono::Duration::days(1),
        until: now + chrono::Duration::days(1),
    };
    let (_, lanes) = loops.moment(|read| {
        runx_loops::schedule_lanes(&loops, read, "ws", range, runx_loops::Coming::Nothing)
    })?;
    let lane = lanes
        .iter()
        .find(|lane| lane.name.as_str() == "runx")
        .ok_or("no lane for the conversation")?;
    assert!(
        lane.messages
            .iter()
            .any(|message| message.text == "tidy's notices are noise"
                && message.about.as_ref().map(|about| about.as_str()) == Some("tidy")),
        "{:?}",
        lane.messages
    );
    Ok(())
}

#[test]
fn a_conversation_gives_only_its_commands_with_their_own_arguments() -> TestResult {
    use runx_runtime::scripted_model::{ScriptedModel, complete, tool_call};
    use serde_json::json;

    let root = temp_root("runx-conversation-arguments");
    fs::create_dir_all(&root)?;
    write_workspace(&root)?;
    ok(&runx(&root, &["start", "tidy"])?)?;
    let person = runx_contracts::Actor::person_at_terminal("fixture".into());
    let conversation = runx_loops::LoopName::new("runx")?;
    let tidy = runx_loops::LoopName::new("tidy")?;
    let mut round = 0;
    let model = ScriptedModel::serve(move |request| {
        let result = if round == 1 {
            tool_call(
                "confirm",
                "ask_human",
                &json!({"reason": "Continue the fixture run?"}),
            )
        } else if round < 3 {
            let tool = request["tools"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|tool| {
                    tool["function"]["description"]
                        .as_str()
                        .is_some_and(|description| description.starts_with("runx/loop.run:"))
                });
            tool_call(
                &format!("run-{round}"),
                tool.and_then(|tool| tool["function"]["name"].as_str())
                    .unwrap_or("absent"),
                &json!({"loop": "tidy", "method": "count", "inputs": {}}),
            )
        } else {
            complete("reply", &json!({"reply": "I ran tidy."}))
        };
        round += 1;
        result
    })?;
    let mut settings = env(&root);
    settings.insert("RUNX_AGENT_MODEL".to_owned(), "fixture".to_owned());
    settings.insert(
        "RUNX_AGENT_ENDPOINT_URL".to_owned(),
        model.endpoint().to_owned(),
    );
    let driver = runx_cli::runtime::local_orchestrator(&settings)?;
    let loops =
        runx_loops::Loops::open(settings.clone(), &root, driver)?.conversing(conversation.clone());
    loops.message(&tidy, &person, "Run tidy twice.")?;
    fs::write(
        root.join("loops/runx.yaml"),
        "calls: runx/agent#converse\nbrief: Answer the person.\ncommands: {give: [loop.list, loop.read, today.read, loop.run]}\n",
    )?;
    let passed = loops.pass(&conversation, runx_loops::now())?;
    let run = passed.woke.as_deref().ok_or("the conversation run")?;
    let paths = runx_runtime::RunxPaths::resolve(&settings, &root);
    let key = |index| -> TestResult<String> {
        let (read, _) =
            runx_runtime::run_record::read_call(&settings, &root, run, "converse", index, 0)?;
        let runx_contracts::RunCallOutcome::Completed {
            output, outputs, ..
        } = read.call.outcome
        else {
            return Err("the recorded command did not complete".into());
        };
        let packet = if let Some(packet) = output.get("provider_operation") {
            packet.clone()
        } else {
            let artifact = outputs
                .iter()
                .find(|field| field.output.as_str() == "provider_operation")
                .ok_or("the provider result")?;
            runx_runtime::read_json_artifact(&paths.artifacts(), &artifact.artifact)?
        };
        let packet: runx_contracts::ProviderOperationPacket = packet.deserialize_into()?;
        Ok(packet.idempotency_key.ok_or("the native request key")?)
    };
    let first_key = key(0)?;
    let read = runx_runtime::KernelStore::for_project(&runx_runtime::RunxPaths::resolve(
        &settings, &root,
    ))?
    .read(|read| runx_runtime::run_record::read_run(read, &settings, &root, run, None))?;
    let read = serde_json::to_value(read)?;
    let address = read["waiting"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| item["request"]["kind"] == "approval")
                .and_then(|item| item["address"].as_str())
        })
        .ok_or("the unanswered fixture question")?;
    // What waits on the person is in what they read of their loops, under
    // Talk to runx, with the command that answers it.
    let mut listing = unsigned_runx_command_at(&root);
    listing.envs(&settings).arg("loops");
    let listing = listing.output()?;
    ok(&listing)?;
    let listing = String::from_utf8_lossy(&listing.stdout);
    assert!(
        listing.contains("\nTalk to runx\n  waits on you since ")
            && listing.contains(&format!("(`runx resume {run}`)")),
        "{listing}"
    );
    let answers = crate::support::bind_resume(
        &read,
        json!({
            "approvals": {(address): true}
        }),
    )?;
    let answer_file = root.join("fixture-answer.json");
    fs::write(&answer_file, serde_json::to_vec(&answers)?)?;
    let mut resume = unsigned_runx_command_at(&root);
    resume
        .envs(&settings)
        .args(["resume", run])
        .arg(&answer_file)
        .arg("--drive");
    ok(&resume.output()?)?;
    assert_eq!(key(0)?, first_key);
    assert_ne!(key(2)?, first_key);
    let requests = model.finish()?;
    assert_eq!(requests.len(), 4);
    let offered = requests[0]["tools"].as_array().ok_or("first tool menu")?;
    assert!(offered.iter().all(|tool| {
        !tool["function"]["description"]
            .as_str()
            .is_some_and(|description| description.starts_with("runx/loop.edit:"))
    }));
    let spec = offered
        .iter()
        .find(|tool| {
            tool["function"]["description"]
                .as_str()
                .is_some_and(|description| description.starts_with("runx/loop.run:"))
        })
        .ok_or("a granted loop.run")?;
    let properties = spec["function"]["parameters"]["properties"]
        .as_object()
        .ok_or("command arguments")?;
    assert!(properties.contains_key("loop") && properties.contains_key("method"));
    assert!(!properties.contains_key("input") && !properties.contains_key("act"));
    assert!(!properties.contains_key("idempotency_key"));
    let replies = requests[3]["messages"]
        .as_array()
        .ok_or("model transcript")?;
    let command_results = replies
        .iter()
        .filter_map(|message| {
            (message["role"] == "tool")
                .then(|| message["content"].as_str())
                .flatten()
        })
        .map(|content| runx_runtime::scripted_model::tool_result(content).ok_or("a call's result"))
        .collect::<Result<Vec<_>, _>>()?;
    let command_results = command_results
        .iter()
        .filter(|result| result["target"]["operation"] == "loop.run")
        .collect::<Vec<_>>();
    assert_eq!(command_results.len(), 2, "{command_results:?}");
    assert!(
        command_results
            .iter()
            .all(|result| result["outcome"]["status"] == "completed"),
        "{command_results:?}"
    );
    assert!(loops.state_now(&tidy)?.people.contains_key("count"));
    Ok(())
}

#[test]
fn running_out_of_rounds_gives_each_reader_its_next_step() -> TestResult {
    use runx_runtime::scripted_model::{ScriptedModel, complete};
    use serde_json::json;

    let root = temp_root("runx-conversation-rounds");
    fs::create_dir_all(&root)?;
    write_workspace(&root)?;
    ok(&runx(&root, &["start", "tidy"])?)?;
    let model = ScriptedModel::serve(|_| complete("invalid", &json!({"reply": []})))?;
    let mut settings = env(&root);
    settings.insert(
        "RUNX_AGENT_ENDPOINT_URL".to_owned(),
        model.endpoint().to_owned(),
    );
    settings.insert("RUNX_AGENT_ROUNDS".to_owned(), "1".to_owned());
    let driver = runx_cli::runtime::local_orchestrator(&settings)?;
    let conversation = runx_loops::LoopName::new("runx")?;
    let loops =
        runx_loops::Loops::open(settings.clone(), &root, driver)?.conversing(conversation.clone());
    let person = runx_contracts::Actor::person_at_terminal("fixture".into());
    loops.message(
        &runx_loops::LoopName::new("tidy")?,
        &person,
        "What did tidy do?",
    )?;
    fs::write(
        root.join("loops/runx.yaml"),
        "calls: runx/agent#converse\nbrief: Answer the person.\ncommands: {give: [loop.list, loop.read, today.read]}\n",
    )?;
    let passed = loops.pass(&conversation, runx_loops::now())?;
    assert!(passed.woke.is_some(), "{passed:?}");
    let now = runx_loops::now();
    let (_, lanes) = loops.moment(|read| {
        runx_loops::schedule_lanes(
            &loops,
            read,
            "ws",
            runx_loops::Range {
                from: now - chrono::Duration::hours(1),
                until: now + chrono::Duration::hours(1),
            },
            runx_loops::Coming::Nothing,
        )
    })?;
    let message = lanes
        .iter()
        .flat_map(|lane| &lane.messages)
        .find(|message| message.text == "What did tidy do?")
        .ok_or("the conversation message")?;
    let answer = serde_json::to_value(&message.answer)?;
    let why = answer["why"]
        .as_str()
        .ok_or_else(|| format!("the unanswered message: {answer} ({passed:?})"))?;
    assert!(why.contains("ask for less at once"), "{why}");
    assert!(!why.contains("--drive-rounds"), "{why}");

    let mut cli = unsigned_runx_command_at(&root);
    cli.envs(settings).args([
        "skill",
        "runx/agent#converse",
        "--drive",
        "--drive-rounds",
        "1",
    ]);
    let output = cli.output()?;
    assert!(!output.status.success());
    let terminal = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        terminal.contains("before increasing --drive-rounds"),
        "{terminal}"
    );
    assert_eq!(model.finish()?.len(), 2);
    Ok(())
}

/// A run's start of a loop and its removal of one are the person's to make:
/// each waits for them as its loop's proposal, with the run's reason, and
/// their accept is their own start or removal, on the file the run read. A
/// run's wake of a stopped loop is refused, naming the call that proposes
/// its start. A start without a reason, of a loop that runs already, and a
/// removal of the run's own loop are each refused, saying why.
#[test]
fn a_runs_start_and_removal_of_a_loop_wait_for_the_person() -> TestResult {
    let root = temp_root("runx-run-start-remove");
    let keeper = root.join("skills/keeper");
    fs::create_dir_all(&keeper)?;
    fs::write(
        keeper.join("SKILL.md"),
        "---\nname: keeper\ndescription: Starts and removes loops.\n---\n\nStarts and removes loops.\n",
    )?;
    fs::write(
        keeper.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  act:\n    steps:\n      - id: act\n        script: {module: keeper.mjs, export: act}\n        calls:\n          operations: [runx/loop.read, runx/loop.run_now, runx/loop.start, runx/loop.remove]\n        max_calls: 10\n        outputs:\n          said: {type: array, items: {type: string}}\n",
    )?;
    fs::write(
        keeper.join("keeper.mjs"),
        r#"export async function act(ctx) {
  const give = async (key, operation, input) => {
    try {
      return (await ctx.operation(operation, input, { idempotency_key: `keeper:${key}` })).provider_operation.result.said;
    } catch (error) {
      return `refused: ${error.message}`;
    }
  };
  const acme = (await ctx.operation("runx/loop.read", { loop: "acme" })).provider_operation.result.loop;
  return {
    said: [
      await give("wake", "runx/loop.run_now", { loop: "acme" }),
      await give("start", "runx/loop.start", { loop: "acme", expected_revision: acme.written.revision, why: "the person asked to start acme again" }),
      await give("unsaid", "runx/loop.start", { loop: "acme" }),
      await give("running", "runx/loop.start", { loop: "tidy", why: "start it" }),
      await give("remove", "runx/loop.remove", { loop: "tidy", why: "the person asked to delete tidy" }),
      await give("own", "runx/loop.remove", { loop: "keeper", why: "go" }),
    ],
  };
}
"#,
    )?;
    let count = root.join("skills/count");
    fs::create_dir_all(&count)?;
    fs::write(
        count.join("SKILL.md"),
        "---\nname: count\ndescription: Counts.\n---\n\nCounts.\n",
    )?;
    fs::write(
        count.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  count:\n    steps:\n      - id: count\n        tool: data.digest\n        inputs: {value: 1}\n",
    )?;
    fs::create_dir_all(root.join("loops"))?;
    fs::write(
        root.join("loops/keeper.yaml"),
        "calls: ./skills/keeper#act\nbrief: Keep the loops.\ncommands:\n  give: [loop.read, loop.run_now, loop.start, loop.remove]\n",
    )?;
    for (name, brief) in [("acme", "Count acme's ticks."), ("tidy", "Tidy the notes.")] {
        fs::write(
            root.join(format!("loops/{name}.yaml")),
            format!("calls: ./skills/count#count\nbrief: {brief}\n"),
        )?;
    }
    for name in ["keeper", "acme", "tidy"] {
        ok(&runx(&root, &["start", name])?)?;
    }
    ok(&runx(&root, &["stop", "acme"])?)?;

    let ran = runx(&root, &["run", "keeper", "act", "--json"])?;
    ok(&ran)?;
    let output: serde_json::Value = serde_json::from_slice(&ran.stdout)?;
    let said: Vec<&str> = output["result"]["said"]
        .as_array()
        .ok_or("what it said")?
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert!(
        said[0].contains(
            "acme is stopped, and only the person runs a stopped loop: runx/loop.start proposes starting it again, for them to accept, or they run it once with `runx run acme` themselves"
        ),
        "{output}"
    );
    assert_eq!(
        said[1], "proposed starting acme again: it waits for the person to accept it",
        "{output}"
    );
    assert!(said[2].contains(runx_loops::GIVE_WHY), "{output}");
    assert!(said[3].contains("tidy is running already"), "{output}");
    assert_eq!(
        said[4], "proposed removing tidy: it waits for the person to accept it",
        "{output}"
    );
    assert!(
        said[5].contains("a run doesn't start or remove itself"),
        "{output}"
    );

    // Nothing is started or removed until the person accepts.
    let loops = loops(&root)?;
    let name = |text: &str| runx_loops::LoopName::new(text);
    assert!(matches!(
        loops.state_now(&name("acme")?)?.status,
        runx_loops::Status::Stopped { .. }
    ));
    assert!(root.join("loops/tidy.yaml").exists());
    let proposals = loops.state_now(&name("keeper")?)?.proposals;
    let id = |starts: bool| {
        proposals
            .values()
            .find(|pending| match &pending.proposal {
                runx_loops::Proposal::Start { target, why } => {
                    starts && target == "acme" && why == "the person asked to start acme again"
                }
                runx_loops::Proposal::Remove { target, .. } => !starts && target == "tidy",
                _ => false,
            })
            .map(|pending| pending.id.clone())
            .ok_or(format!("{proposals:?}"))
    };
    let (start, removal) = (id(true)?, id(false)?);
    assert_eq!(proposals.len(), 2, "{proposals:?}");
    // The person sees what each acts on, as the file the run read writes it.
    let host = runx_loops::Host {
        status: runx_contracts::views::HostStatus {
            on: false,
            status: "runx is off".to_owned(),
        },
        troubles: Vec::new(),
    };
    let briefs = |proposals: &[runx_contracts::views::LoopProposal]| {
        let mut briefs = proposals
            .iter()
            .filter_map(|pending| pending.acts_on.as_ref())
            .map(|on| (on.calls.ends_with("count#count"), on.brief.clone()))
            .collect::<Vec<_>>();
        briefs.sort();
        briefs
    };
    let view = loops.moment(|read| {
        runx_loops::loop_view(
            &loops,
            read,
            "ws",
            &name("keeper")?,
            &host,
            runx_loops::now(),
        )
    })?;
    assert_eq!(
        briefs(&view.summary.proposals),
        [
            (true, Some("Count acme's ticks.".to_owned())),
            (true, Some("Tidy the notes.".to_owned()))
        ],
        "{:?}",
        view.summary.proposals
    );

    // Their accept is their own start, and their own removal.
    let accepted = runx(&root, &["loop", "accept", "keeper", &start])?;
    ok(&accepted)?;
    assert!(
        String::from_utf8_lossy(&accepted.stdout).contains("started acme as keeper's run proposed")
    );
    let acme = loops.state_now(&name("acme")?)?;
    assert_eq!(acme.status, runx_loops::Status::Running, "{acme:?}");
    let accepted = runx(&root, &["loop", "accept", "keeper", &removal])?;
    ok(&accepted)?;
    assert!(
        String::from_utf8_lossy(&accepted.stdout)
            .contains("removed tidy as keeper's run proposed; its record stays")
    );
    assert!(!root.join("loops/tidy.yaml").exists());
    assert!(loops.state_now(&name("keeper")?)?.proposals.is_empty());
    // Removed, what it was stays said in the person's day: its record keeps
    // the file the run read.
    let now = runx_loops::now();
    let day = runx_loops::Range {
        from: now - chrono::Duration::hours(1),
        until: now + chrono::Duration::hours(1),
    };
    let decided = loops
        .moment(|read| runx_loops::today_part(&loops, read, "ws", &host, day, None, now))?
        .decided
        .into_iter()
        .filter_map(|decided| match decided.what {
            runx_contracts::views::DecidedWhat::Proposal { proposal, .. } => Some(proposal),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        briefs(&decided),
        [
            (true, Some("Count acme's ticks.".to_owned())),
            (true, Some("Tidy the notes.".to_owned()))
        ],
        "{decided:?}"
    );
    Ok(())
}

/// A run that connects a connector not connected yet waits on the person
/// connecting it in runx's own form: its setup names that connector, with
/// what a call costs and how it's connected, and the run is never given a
/// key or asked to approve before it.
#[test]
fn a_runs_connect_of_a_connector_not_connected_waits_on_its_setup() -> TestResult {
    let root = temp_root("runx-run-connect");
    let paid = root.join("connectors/paid");
    fs::create_dir_all(&paid)?;
    fs::write(
        paid.join("connector.yaml"),
        "schema: runx.connector.v1\nname: paid\ntitle: Paid\ndescription: A priced search.\nauth:\n  credentials:\n    api_key:\n      kind: api_key\n      fields: [{name: api_key, label: key}]\n      delivery: {env: PAID_API_KEY}\n      audience: [paid.fixture.invalid]\nplacements:\n  local:\n    auth: [credentials]\noperations:\n  search.query:\n    description: Search.\n    verb: read\n    scopes: [search.read]\n    credentials: [api_key]\n    cost: {usd_micro: 14000, per: request, source: docs, source_url: 'https://paid.fixture.invalid/pricing'}\n    target: {template: 'https://paid.fixture.invalid/search'}\n    input_schema: {type: object, additionalProperties: false, required: [query], properties: {query: {type: string}}}\n    result_fields: [search]\n    implementation:\n      http:\n        allowed_hosts: [paid.fixture.invalid]\n        auth: {api_key: {type: bearer, field: api_key}}\n        requests:\n          - http_method: GET\n            url: https://paid.fixture.invalid/search\n            query: {q: {$argument: /query}}\n",
    )?;
    let connecter = root.join("skills/connecter");
    fs::create_dir_all(&connecter)?;
    fs::write(
        connecter.join("SKILL.md"),
        "---\nname: connecter\ndescription: Connects a connector.\n---\n\nConnects.\n",
    )?;
    fs::write(
        connecter.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  act:\n    answers: messages\n    steps:\n      - id: act\n        script: {module: connecter.mjs, export: act}\n        calls:\n          operations: [runx/connector.connect]\n        max_calls: 1\n        outputs:\n          connected: {type: boolean}\n",
    )?;
    fs::write(
        connecter.join("connecter.mjs"),
        "export async function act(ctx) {\n  await ctx.operation(\"runx/connector.connect\", { connector: \"paid\", operation: \"search.query\" }, { idempotency_key: \"connecter:paid\" });\n  return { connected: true };\n}\n",
    )?;
    fs::create_dir_all(root.join("loops"))?;
    fs::write(
        root.join("loops/connecter.yaml"),
        "calls: ./skills/connecter#act\nbrief: Connect what the person asks for.\ncommands:\n  give: [connector.connect]\n",
    )?;
    ok(&runx(&root, &["start", "connecter"])?)?;
    ok(&runx(
        &root,
        &["loop", "message", "connecter", "use paid for my searches"],
    )?)?;
    let loops = runx_loops::Loops::open(
        env(&root),
        &root,
        runx_cli::runtime::local_orchestrator(&env(&root))?,
    )?;
    let name = runx_loops::LoopName::new("connecter")?;
    let woke = loops.pass(&name, runx_loops::now())?;
    let run = woke
        .woke
        .clone()
        .ok_or_else(|| format!("connecter didn't wake: {woke:?}"))?;
    let read: serde_json::Value =
        serde_json::from_slice(&runx(&root, &["history", &run, "--json"])?.stdout)?;
    let request = &read["waiting"][0]["request"];
    assert_eq!(request["kind"], "setup", "{read:#}");
    let readiness = &request["requirements"][0]["readiness"];
    assert_eq!(readiness["connector"], "paid", "{read:#}");
    assert_eq!(readiness["cost"]["usd_micro"], 14000, "{read:#}");
    assert!(
        readiness["setup"]["choices"]
            .as_array()
            .is_some_and(|choices| choices
                .iter()
                .any(|choice| choice["kind"] == "bind_credential")),
        "connected by its key, in runx's form: {read:#}"
    );
    Ok(())
}
