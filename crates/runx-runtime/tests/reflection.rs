//! Reflection (reflection.md), over a workspace laid out as a company's
//! repository: `AGENTS.md`, one skill and a rule kept in memory, committed,
//! its record made by real runs.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use runx_runtime::orchestrator::{DrivePolicy, LocalOrchestrator, SkillRunRequest};
use tempfile::tempdir;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const GREET: &str = "minimum_runx: 0.12.0\nmethods:\n  hello:\n    inputs: {name: {type: string}}\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs: {value: $input.name, encoding: utf8_text}\n  broken:\n    steps:\n      - id: compare\n        tool: data.compare\n        inputs: {expected: a, actual: b}\n      - id: insist\n        tool: data.digest\n        guard:\n          - {value: $steps.compare.comparison.equal, equals: true}\n        inputs: {value: never, encoding: utf8_text}\n  asks:\n    steps:\n      - id: confirm\n        ask: {gate: greet.confirm, reason: Say hello to the world?}\n        inputs: {quote: hello}\n";
const RULES: &str = "minimum_runx: 0.12.0\nmethods:\n  keep:\n    inputs: {text: {type: string}, level: {type: string, default: workspace, optional: true}}\n    steps:\n      - id: remember\n        skill: runx/memory#remember\n        inputs: {level: $input.level, text: $input.text, summary: Greetings name the team., purpose: mandate, date: 2026-11-16, sources: [conversation]}\n  index:\n    steps:\n      - id: index\n        skill: runx/memory#index\n        inputs: {levels: [{level: personal}, {level: workspace}]}\n";

#[expect(
    clippy::disallowed_methods,
    reason = "a test reads the environment it runs in, never a run's"
)]
fn env(root: &Path) -> BTreeMap<String, String> {
    let mut env = BTreeMap::from([
        ("RUNX_CWD".to_owned(), root.to_string_lossy().into_owned()),
        (
            "RUNX_REGISTRY_URL".to_owned(),
            "http://127.0.0.1:9".to_owned(),
        ),
        (
            "RUNX_HOME".to_owned(),
            root.join("home").to_string_lossy().into_owned(),
        ),
    ]);
    if let Ok(path) = std::env::var("PATH") {
        env.insert("PATH".to_owned(), path);
    }
    env
}

fn git(root: &Path, args: &[&str]) -> TestResult<String> {
    let output = Command::new("git")
        .args(["-c", "user.name=ada", "-c", "user.email=ada@example.com"])
        .args(args)
        .current_dir(root)
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

/// The workspace: AGENTS.md, a skill whose methods succeed, stop at a guard
/// and ask, and one that keeps a rule in memory, all committed.
fn brain(root: &Path) -> TestResult {
    for (name, run_yaml) in [("greet", GREET), ("rules", RULES)] {
        crate::support::write_test_skill_package(
            &root.join("skills").join(name),
            &format!("---\nname: {name}\ndescription: The {name} skill.\n---\n# {name}\n"),
            run_yaml,
        )?;
    }
    std::fs::write(root.join("AGENTS.md"), "# AGENTS.md\n\nBe brief.\n")?;
    git(root, &["init", "-q"])?;
    git(root, &["add", "-A"])?;
    git(root, &["commit", "-qm", "the workspace"])?;
    Ok(())
}

/// An orchestrator as a host gives one: the workspace's own effects, store
/// and private among them.
fn orchestrator(root: &Path) -> TestResult<LocalOrchestrator> {
    Ok(LocalOrchestrator::with_effects_and_environment(
        runx_runtime::RuntimeEffectRegistry::local()?,
        env(root),
    ))
}

fn run(
    root: &Path,
    skill: PathBuf,
    method: &str,
    inputs: serde_json::Value,
    authority: Option<serde_json::Value>,
) -> TestResult<serde_json::Value> {
    let ran = orchestrator(root)?.run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: authority.map(serde_json::from_value).transpose()?,
            act: None,
            skill_path: skill,
            receipt_dir: Some(root.join("receipts")),
            run_id: None,
            answers: None,
            inputs: serde_json::from_value(inputs)?,
            env: env(root),
            cwd: root.to_path_buf(),
            drive: DrivePolicy::HostDriven,
        },
        Some(method),
        None,
        None,
    )?;
    Ok(serde_json::to_value(&ran.output)?)
}

/// Answer the one approval a paused run waits on, and drive it to its seal.
fn answer(
    root: &Path,
    run: &serde_json::Value,
    decision: serde_json::Value,
) -> TestResult<serde_json::Value> {
    let run_id = run["run_id"]
        .as_str()
        .ok_or("a paused run's id")?
        .to_owned();
    let request = run["requests"][0]["id"]
        .as_str()
        .ok_or_else(|| format!("expected an approval, got {run}"))?;
    let answers = crate::support::bind_resume(
        &env(root),
        root,
        &run_id,
        serde_json::json!({"approvals": {request: decision}}),
    )?;
    let sealed = orchestrator(root)?.resume(&runx_runtime::ResumeRequest {
        run_id,
        answers: runx_runtime::Answers {
            document: answers,
            by: runx_contracts::Answerers::terminal("person".into()),
        },
        receipt_dir: Some(root.join("receipts")),
        env: env(root),
        cwd: root.to_path_buf(),
        drive: DrivePolicy::HostDriven,
        package_digest: None,
        closure_digest: None,
    })?;
    Ok(serde_json::to_value(&sealed.output)?)
}

#[test]
fn reflection_waits_for_approval_before_moving_its_checkpoint() -> TestResult {
    let temp = tempdir()?;
    let root = temp.path();
    brain(root)?;
    let before = survey(root)?;
    let waiting = run(
        root,
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/reflect"),
        "reflect",
        serde_json::json!({"reader": "nightly"}),
        None,
    )?;
    assert_eq!(waiting["status"], "needs_approval", "{waiting}");
    assert_eq!(waiting["requests"][0]["gate"]["type"], "reflect_checkpoint");
    assert_eq!(survey(root)?["mark"]["version"], before["mark"]["version"]);

    let declined = answer(root, &waiting, serde_json::json!(false))?;
    assert_eq!(declined["status"], "sealed", "{declined}");
    assert_eq!(survey(root)?["mark"]["version"], before["mark"]["version"]);
    assert_eq!(
        std::fs::read_to_string(root.join("AGENTS.md"))?,
        "# AGENTS.md\n\nBe brief.\n"
    );
    Ok(())
}

#[test]
fn a_memory_diff_previews_and_requires_its_own_approval() -> TestResult {
    let temp = tempdir()?;
    let root = temp.path();
    brain(root)?;
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/memory");
    let observe = |text, review: serde_json::Value| {
        let mut inputs = serde_json::json!({"level": "workspace", "subject": "reflect/cause/example",
            "summary": "Queue delay", "text": text, "date": "2026-11-29", "sources": ["sha256:example"]});
        if !review.is_null() {
            inputs["review"] = review;
        }
        run(
            root,
            skill.clone(),
            "observe",
            inputs,
            Some(
                serde_json::json!({"delegations": [{"connector": "private", "terms": [{
                    "verbs": ["read", "write"], "bounds": {
                        "operations": ["private/*"], "scopes": ["store.read", "store.append"],
                        "targets": ["project:memory/observed:workspace:*"], "packages": ["project:memory"],
                    },
                }]}]}),
            ),
        )
    };
    let initial = observe("The queue was delayed.", serde_json::Value::Null)?;
    assert_eq!(initial["outcome"], "completed", "{initial}");
    let request = |mode| serde_json::json!({"mode": mode, "rationale": "The root cause was verified.", "expected_version": 1});
    let preview = observe("The queue recovered after a retry.", request("preview"))?;
    assert_eq!(preview["outcome"], "completed", "{preview}");
    let proposal = &preview["result"]["proposal"];
    let diff = proposal["files"][0]["diff"]
        .as_str()
        .ok_or("a proposed diff")?;
    assert!(
        diff.contains("-  \"text\": \"The queue was delayed.\""),
        "{diff}"
    );
    assert!(
        diff.contains("+  \"text\": \"The queue recovered after a retry.\""),
        "{diff}"
    );
    let pending = observe("The queue recovered after a retry.", request("approve"))?;
    let gate = &pending["requests"][0]["gate"];
    assert_eq!(pending["status"], "needs_approval", "{pending}");
    assert_eq!(gate["type"], "memory_observation");
    assert_eq!(gate["payload"], *proposal);
    assert_eq!(gate["presented"]["content"]["kind"], "change");
    let decline = answer(root, &pending, serde_json::json!(false))?;
    assert_eq!(decline["result"]["status"], "declined", "{decline}");
    assert_eq!(
        observe("The queue recovered after a retry.", request("preview"))?["result"]["proposal"],
        *proposal
    );
    let accepted = answer(
        root,
        &observe("The queue recovered after a retry.", request("approve"))?,
        serde_json::json!(true),
    )?;
    assert!(
        accepted["result"]["handle"]
            .as_str()
            .is_some_and(|handle| handle.ends_with("@2")),
        "{accepted}"
    );
    let stale = observe("The queue recovered after a retry.", request("approve"))?;
    assert_eq!(stale["outcome"], "failed", "{stale}");

    let at_version_two = serde_json::json!({
        "mode": "approve", "rationale": "A new measurement prompted this edit.", "expected_version": 2
    });
    let pending = observe("The queue needs a second retry.", at_version_two)?;
    assert_eq!(pending["status"], "needs_approval", "{pending}");
    let concurrent = observe(
        "The queue was cleared by the operator.",
        serde_json::Value::Null,
    )?;
    let handle = &concurrent["result"]["handle"];
    assert!(
        handle.as_str().is_some_and(|handle| handle.ends_with("@3")),
        "{concurrent}"
    );
    let outdated = answer(root, &pending, serde_json::json!(true))?;
    assert_eq!(outdated["outcome"], "failed", "{outdated}");
    let unchanged = observe(
        "The queue was cleared by the operator.",
        serde_json::json!({
            "mode": "preview", "rationale": "Verify the latest version.", "expected_version": 3
        }),
    )?;
    assert_eq!(unchanged["result"]["status"], "unchanged", "{unchanged}");
    assert_eq!(&unchanged["result"]["handle"], handle, "{unchanged}");
    Ok(())
}

#[test]
fn reflection_lesson_is_only_adopted_after_human_approval() -> TestResult {
    use chrono::{SecondsFormat, TimeDelta, Utc};

    let temp = tempdir()?;
    let root = temp.path();
    brain(root)?;
    // runx/reflect as a workspace has it, so a skill's step reading its lesson
    // reads the one it keeps.
    let reflect = runx_runtime::registry::resolve::resolve_skill_path(
        Path::new("runx/reflect"),
        root,
        &env(root),
    )?;
    let source = root.join("skills/measurement");
    crate::support::write_test_skill_package(
        &source,
        "---\nname: measurement\ndescription: Record a test measurement.\n---\n# measurement\n",
        "minimum_runx: 0.12.0\nmethods:\n  measure:\n    inputs: {measurement: {type: object}}\n    steps:\n      - id: measure\n        tool: {module: source.mjs, export: identity}\n        inputs: $input\n        outputs: {measurement: {type: object}}\n  apply:\n    inputs: {intervention: {type: object}}\n    steps:\n      - id: apply\n        tool: {module: source.mjs, export: identity}\n        inputs: $input\n        outputs: {intervention: {type: object}}\n  choose:\n    inputs: {key: {type: string}}\n    result_from: [choose]\n    steps:\n      - id: prior\n        skill: runx/reflect#lesson\n        inputs: $input\n      - id: choose\n        tool: {module: source.mjs, export: choose}\n        inputs: {lesson: $steps.prior.lesson}\n        outputs: {action: {type: string}}\n",
    )?;
    std::fs::write(
        source.join("source.mjs"),
        "export function identity(input) { return input; }\nexport function choose({ lesson }) {\n  return { action: lesson.status === \"approved\" && lesson.decision === \"reuse_in_cohort\" ? \"reuse\" : \"wait\" };\n}\n",
    )?;
    let stamp = |time: chrono::DateTime<Utc>| time.to_rfc3339_opts(SecondsFormat::Millis, true);
    let measured = |from: chrono::DateTime<Utc>, cohort: &str, value: i32, samples: u32| {
        run(
            root,
            source.clone(),
            "measure",
            serde_json::json!({"measurement": {
                "metric": "completion rate", "cohort": cohort, "from": stamp(from),
                "until": stamp(from + TimeDelta::milliseconds(1)), "samples": samples, "value": value,
            }}),
            None,
        )
    };
    let measure = |from, value| measured(from, "fixture cohort", value, 20);
    // A later run reads the lesson as a step, and acts on it once approved.
    let choice = || {
        run(
            root,
            source.clone(),
            "choose",
            serde_json::json!({"key": "checked-flow"}),
            None,
        )
        .map(|ran| ran["result"]["action"].clone())
    };
    let call = |method, input| run(root, reflect.clone(), method, input, None);
    let read_lesson = || call("lesson", serde_json::json!({"key": "checked-flow"}));
    let baseline = measure(Utc::now() - TimeDelta::seconds(1), 0)?;
    assert_eq!(baseline["outcome"], "completed", "{baseline}");
    let track = call(
        "track",
        serde_json::json!({
            "key": "checked-flow", "intervention": "Validate the flow on save", "baseline_run": baseline["run_id"],
            "direction": "increase", "minimum_improvement": 1, "minimum_samples": 10,
        }),
    )?;
    assert_eq!(track["status"], "needs_approval", "{track}");
    assert_eq!(read_lesson()?["result"]["lesson"]["status"], "untracked");
    let tracked = answer(root, &track, serde_json::json!(true))?;
    assert_eq!(tracked["outcome"], "completed", "{tracked}");
    let applied_at = Utc::now();
    let applied = run(
        root,
        source.clone(),
        "apply",
        serde_json::json!({"intervention": {
            "key": "checked-flow", "status": "applied", "applied_at": stamp(applied_at),
        }}),
        None,
    )?;
    let learn_from = |followup: &serde_json::Value| {
        call(
            "learn",
            serde_json::json!({"key": "checked-flow", "intervention_run": applied["run_id"], "followup_run": followup["run_id"]}),
        )
    };
    // A follow-up in another cohort measures something else, and one with
    // too few samples decides nothing and tells no one.
    let elsewhere = learn_from(&measured(applied_at, "another cohort", 2, 20)?)?;
    assert_eq!(elsewhere["outcome"], "failed", "{elsewhere}");
    let thin = learn_from(&measured(applied_at, "fixture cohort", 2, 3)?)?;
    assert_eq!(thin["result"]["lesson"]["status"], "inconclusive", "{thin}");
    assert_eq!(thin["result"]["loop"]["notices"], serde_json::json!([]));
    let followup = measure(applied_at, 2)?;
    let learn = || learn_from(&followup);
    let pending = learn()?;
    assert_eq!(pending["status"], "needs_approval", "{pending}");
    let gate = &pending["requests"][0]["gate"];
    assert_eq!(gate["type"], "reflect_lesson", "{gate}");
    assert_eq!(
        gate["summary"]["proposal"]["evidence"]["followup"]["run"], followup["run_id"],
        "{gate}"
    );
    assert_eq!(
        read_lesson()?["result"]["lesson"]["status"],
        "awaiting_measurement"
    );
    assert_eq!(choice()?, "wait");
    let declined = answer(root, &pending, serde_json::json!(false))?;
    assert_ne!(declined["outcome"], "completed", "{declined}");
    assert_eq!(
        read_lesson()?["result"]["lesson"]["status"],
        "awaiting_measurement"
    );
    let approved = answer(root, &learn()?, serde_json::json!(true))?;
    assert_eq!(approved["outcome"], "completed", "{approved}");
    let result = read_lesson()?["result"]["lesson"].clone();
    assert_eq!(result["status"], "approved", "{result}");
    assert_eq!(result["decision"], "reuse_in_cohort");
    assert_eq!(result["approval"]["approved"], true);
    assert_eq!(approved["result"]["lesson"], result, "{approved}");
    assert_eq!(choice()?, "reuse");
    assert_eq!(learn()?["result"]["loop"]["changed"], false);
    Ok(())
}

/// A term reading and writing the workspace's memory, for every package a
/// call is made from.
fn memory(verbs: &[&str], packages: &[&str]) -> serde_json::Value {
    serde_json::json!({"delegations": [{"connector": "private", "terms": [{
        "verbs": verbs,
        "bounds": {
            "operations": ["private/*"],
            "scopes": ["store.read", "store.append"],
            "targets": ["runx/memory/said:workspace:*", "runx/memory/observed:workspace:*"],
            "packages": packages,
        },
    }]}]})
}

fn survey(root: &Path) -> TestResult<serde_json::Value> {
    let surveyed = run(
        root,
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/reflect"),
        "survey",
        serde_json::json!({"reader": "nightly", "until": "2099-01-01T00:00:00Z"}),
        Some(memory(&["read"], &["project:reflect", "runx/memory"])),
    )?;
    assert_eq!(surveyed["status"], "sealed", "{surveyed}");
    Ok(surveyed["result"].clone())
}

/// The workspace's record, made by real runs: a success, a run a guard
/// stopped, an ask declined with the person's reason, and a rule kept in
/// memory through `runx/memory#remember`. Returns the first three runs.
fn record(root: &Path) -> TestResult<[serde_json::Value; 3]> {
    brain(root)?;
    let greet = root.join("skills/greet");
    let hello = run(
        root,
        greet.clone(),
        "hello",
        serde_json::json!({"name": "team"}),
        None,
    )?;
    let broken = run(root, greet.clone(), "broken", serde_json::json!({}), None)?;
    let asked = run(root, greet, "asks", serde_json::json!({}), None)?;
    let declined = answer(
        root,
        &asked,
        serde_json::json!({"approved": false, "reason": "Only the team."}),
    )?;
    assert_eq!(declined["status"], "sealed", "{declined}");
    let keeping = run(
        root,
        root.join("skills/rules"),
        "keep",
        serde_json::json!({"text": "Every greeting names the team, never the whole world."}),
        Some(memory(
            &["read", "write"],
            &["project:rules", "runx/memory"],
        )),
    )?;
    let kept = answer(root, &keeping, serde_json::json!(true))?;
    assert_eq!(kept["outcome"], "completed", "{kept}");

    Ok([hello, broken, asked])
}

/// Survey lays out its checks from the record before anything is judged:
/// the stopped run, the decline with the person's reason, the rule the
/// repository doesn't hold and a success to sample, one check each beside
/// its own. The same record gives the same set, by digest, and a rule is held
/// once AGENTS.md holds its handle at HEAD.
#[test]
fn survey_lays_out_its_checks_from_the_record_before_anything_is_judged() -> TestResult {
    let temp = tempdir()?;
    let root = temp.path();
    let [hello, broken, asked] = record(root)?;
    let first = survey(root)?;
    let second = survey(root)?;
    assert_eq!(
        first["criteria"]["revision"], second["criteria"]["revision"],
        "{first}\n{second}"
    );
    assert_eq!(first["subject"]["revision"], second["subject"]["revision"]);
    assert_eq!(first["head"], git(root, &["rev-parse", "HEAD"])?);
    assert_eq!(first["read_to_end"], true);
    assert_eq!(first["mark"]["open"], serde_json::json!([]));

    let resisted = first["resistance"].as_array().ok_or("resistance")?;
    let of = |kind: &str| {
        resisted
            .iter()
            .find(|item| item["kind"] == kind)
            .cloned()
            .unwrap_or_default()
    };
    assert_eq!(of("sealed_blocked")["run"], broken["run_id"], "{first}");
    assert!(
        of("sealed_blocked")["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("guard")),
        "a sealed refusal keeps its native cause for diagnosis: {first}"
    );
    assert_eq!(of("declined_ask")["run"], asked["run_id"], "{first}");
    assert_eq!(of("declined_ask")["reason"], "Only the team.", "{first}");
    assert!(
        of("declined_ask")["evidence"]
            .as_str()
            .is_some_and(|receipt| receipt.starts_with("sha256:"))
    );
    assert_eq!(resisted.len(), 2, "{first}");
    let sampled = first["sampled"].as_array().ok_or("sampled")?;
    assert!(
        sampled.iter().any(|run| run["run"] == hello["run_id"]),
        "{first}"
    );
    let unheld = first["unheld"].as_array().ok_or("unheld")?;
    let handle = unheld
        .first()
        .and_then(|rule| rule["handle"].as_str())
        .ok_or("one unheld rule")?
        .to_owned();
    assert!(handle.starts_with("memory:said:workspace:"), "{handle}");
    // Its own check first, then one per item.
    let ids = first["criteria"]["criteria"]
        .as_array()
        .ok_or("criteria")?
        .iter()
        .map(|criterion| criterion["id"].as_str().unwrap_or_default().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(ids[0], "record_read");
    assert_eq!(
        ids.len(),
        1 + resisted.len() + unheld.len() + sampled.len(),
        "{ids:?}"
    );

    let rule = unheld.first().ok_or("one unheld rule")?;
    let (said, date) = (
        rule["text"].as_str().ok_or("its words")?,
        rule["date"].as_str().ok_or("its date")?,
    );

    // Edited by hand: the file keeps the handle and changes the words, so
    // the rule isn't held, its memory stays active, and the person sees both.
    std::fs::write(
        root.join("AGENTS.md"),
        format!(
            "# AGENTS.md\n\nBe brief.\n\n## Rules\n\n- Every greeting names the whole world. ({date}, {handle})\n"
        ),
    )?;
    git(root, &["commit", "-qam", "an edited rule"])?;
    let edited = survey(root)?;
    assert_eq!(edited["held"], serde_json::json!([]), "{edited}");
    assert_eq!(edited["unheld"], serde_json::json!([]), "{edited}");
    assert_eq!(edited["edited"][0]["handle"], handle.as_str(), "{edited}");
    assert_eq!(
        edited["edited"][0]["wording"],
        format!("- Every greeting names the whole world. ({date}, {handle})").as_str(),
        "{edited}"
    );

    // Promoted by hand here: AGENTS.md holds the rule's line at HEAD, as
    // promotion writes it, so the rule is held.
    std::fs::write(
        root.join("AGENTS.md"),
        format!("# AGENTS.md\n\nBe brief.\n\n## Rules\n\n- {said} ({date}, {handle})\n"),
    )?;
    git(root, &["commit", "-qam", "the rule"])?;
    let held = survey(root)?;
    assert_eq!(held["unheld"], serde_json::json!([]), "{held}");
    assert_eq!(held["edited"], serde_json::json!([]), "{held}");
    assert_eq!(held["held"][0]["handle"], handle.as_str(), "{held}");
    assert_ne!(held["subject"]["revision"], first["subject"]["revision"]);
    Ok(())
}

/// What the person said, as the run that answered them heard it, is survey's
/// to judge: about greet, it's judged against greet's runs in the window and
/// fixed in greet's package, and grouped by its cause.
#[test]
fn what_the_person_said_is_judged_against_the_runs_of_what_it_was_about() -> TestResult {
    let temp = tempdir()?;
    let root = temp.path();
    record(root)?;
    let listen = root.join("skills/listen");
    crate::support::write_test_skill_package(
        &listen,
        "---\nname: listen\ndescription: Hears the person.\n---\n# listen\n",
        "minimum_runx: 0.12.0\nmethods:\n  converse:\n    steps:\n      - id: answer\n        script: {module: listen.mjs, export: answer}\n        max_calls: 1\n        outputs:\n          heard: {type: array, items: {type: object}}\n",
    )?;
    std::fs::write(
        listen.join("listen.mjs"),
        "export function answer() {\n  return { heard: [{ about: \"greet\", said: \"greet's hello is too long\", on: \"greet\" }] };\n}\n",
    )?;
    let heard = run(root, listen, "converse", serde_json::json!({}), None)?;
    assert_eq!(heard["status"], "sealed", "{heard}");

    let surveyed = survey(root)?;
    let said = surveyed["resistance"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["kind"] == "said"))
        .ok_or_else(|| format!("no said item: {surveyed}"))?;
    assert_eq!(said["about"], "greet");
    assert_eq!(said["said"], "greet's hello is too long");
    assert_eq!(said["skill"], "greet", "{said}");
    assert_eq!(said["skill_path"], "skills/greet", "{said}");
    assert_eq!(said["run"], heard["run_id"], "{said}");
    // Greet's runs in the window, newest first: asks, broken and hello.
    let subject = said["subject"]["runs"]
        .as_array()
        .ok_or("its subject's runs")?;
    assert_eq!(subject.len(), 3, "{said}");
    assert!(
        surveyed["criteria"]["criteria"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|check| check["question"]
                .as_str()
                .is_some_and(|question| question.starts_with(
                    "Is what the person said about greet, \"greet's hello is too long\""
                ))),
        "{surveyed}"
    );
    assert!(
        surveyed["patterns"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|pattern| pattern["kind"] == "said"
                && pattern["skill"] == "greet"
                && pattern["count"] == 1),
        "{surveyed}"
    );
    Ok(())
}

/// `reflect#reflect` in the workspace at `root`, its turns worked by the
/// scripted model at `endpoint`, as runx drives them.
#[cfg(all(feature = "agent", feature = "scripted-model"))]
fn reflect(root: &Path, endpoint: &str) -> TestResult<serde_json::Value> {
    reflect_as(root, endpoint, "nightly")
}

/// `reflect#reflect` as `reader`, its turns worked by the scripted model,
/// over the window to now, as a loop's wake reads it.
#[cfg(all(feature = "agent", feature = "scripted-model"))]
fn reflect_as(root: &Path, endpoint: &str, reader: &str) -> TestResult<serde_json::Value> {
    let mut environment = env(root);
    environment.extend(runx_runtime::scripted_model::drive_env(
        endpoint,
        "fixture-model",
    ));
    let ran = LocalOrchestrator::with_effects_and_environment(
        runx_runtime::RuntimeEffectRegistry::local()?,
        environment.clone(),
    )
    .run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: Some(serde_json::from_value(reflecting())?),
            act: None,
            skill_path: Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/reflect"),
            receipt_dir: Some(root.join("receipts")),
            run_id: None,
            answers: None,
            inputs: serde_json::from_value(serde_json::json!({"reader": reader}))?,
            env: environment,
            cwd: root.to_path_buf(),
            drive: DrivePolicy::inline(Some(4))?,
        },
        Some("reflect"),
        None,
        None,
    )?;
    Ok(serde_json::to_value(&ran.output)?)
}

/// The inputs a turn was given, from the context its request carries.
#[cfg(all(feature = "agent", feature = "scripted-model"))]
fn turn_inputs(request: &serde_json::Value) -> serde_json::Value {
    runx_runtime::scripted_model::run_context(request)
        .map(|context| context["inputs"].clone())
        .unwrap_or_default()
}

/// Reflection on scripted answers: an approval decline is kept from the
/// record; other failures and sampled successes get fresh turns. A
/// diagnosis citing what the record doesn't hold is dropped. A success that
/// did the wrong thing is repaired as a failure is: its fix is drafted, and it
/// is kept as an observation. The window is decided by the one rule: what
/// nothing has kept yet is not met, and the loop repeats exactly.
#[cfg(all(feature = "agent", feature = "scripted-model"))]
#[test]
fn reflection_judges_the_window_repairs_a_wrong_result_and_drops_a_finding_the_record_lacks()
-> TestResult {
    let temp = tempdir()?;
    let root = temp.path();
    record(root)?;
    let model = reflection_model(Diagnoses::MisdirectTheStoppedRun)?;
    let endpoint = model.endpoint().to_owned();
    // The rule's promotion waits on the person; approved once, it's in the
    // workspace's AGENTS.md. The first reflection moves its reader's mark, so
    // the same record is judged again by another reader, which writes nothing.
    let first = drive(root, &endpoint, reflect(root, &endpoint)?, |_| {
        serde_json::json!(true)
    })?;
    let second = drive(
        root,
        &endpoint,
        reflect_as(root, &endpoint, "again")?,
        |_| serde_json::json!(true),
    )?;
    assert_eq!(first["outcome"], "completed", "{first}");
    assert_eq!(second["outcome"], "completed", "{second}");
    let requests = model.finish()?;
    assert!(requests.iter().map(turn_inputs).all(|inputs| {
        inputs["resistance"]["kind"] != "declined_ask"
            && !inputs["failure"]["evidence"]
                .to_string()
                .contains("Only the team.")
    }));

    let findings = first["result"]["findings"].as_array().ok_or("findings")?;
    let finding = |criterion: &str| {
        findings
            .iter()
            .find(|entry| entry["criterion"] == criterion)
            .cloned()
            .unwrap_or_default()
    };
    let resistance = |kind: &str| {
        first["context"]["step_outputs"]["survey"]["resistance"]
            .as_array()
            .and_then(|items| items.iter().position(|item| item["kind"] == kind))
            .map(|index| format!("resisted_{}", index + 1))
            .unwrap_or_default()
    };
    assert!(
        finding(&resistance("sealed_blocked"))["dropped"]
            .as_str()
            .is_some_and(|why| why.contains("doesn't hold")),
        "{first}"
    );
    let decline = finding(&resistance("declined_ask"));
    assert_eq!(decline["finding"]["action"], "observe", "{decline}");
    assert_eq!(decline["finding"]["cause"], "Only the team.", "{decline}");
    assert_eq!(
        decline["finding"]["evidence"][0],
        decline["observation"]["events"][0]["event"]["receipt_id"],
        "{decline}"
    );
    assert_eq!(finding("sampled_1")["finding"]["met"], false, "{first}");
    // The wrong result went the way a failure goes: a fix was drafted, and it
    // was kept as an observation.
    assert!(
        first["result"]["proposals"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|entry| entry["criterion"] == "sampled_1"
                && entry["dropped"]
                    == "the author returned no_change: The record shows nothing in greet to fix."),
        "{first}"
    );
    assert!(
        first["result"]["observed"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|entry| entry["criterion"] == "sampled_1" && entry["handle"].is_string()),
        "{first}"
    );

    let verdict = &first["result"]["verdict"];
    assert_eq!(verdict["verdict"], "not_met", "{verdict}");
    let answer = |id: &str| {
        verdict["assessments"]
            .as_array()
            .and_then(|all| all.iter().find(|entry| entry["id"] == id).cloned())
            .unwrap_or_default()
    };
    assert_eq!(answer("record_read")["verdict"], "met");
    assert_eq!(answer("sampled_1")["verdict"], "met");
    // Promoted, and observed: a decline is kept as what it found.
    assert_eq!(answer("unheld_1")["verdict"], "met");
    assert_eq!(answer(&resistance("declined_ask"))["verdict"], "met");
    // Its diagnosis dropped, the stopped run is kept as nothing.
    assert_eq!(answer(&resistance("sealed_blocked"))["verdict"], "not_met");
    assert_eq!(verdict["evaluator"]["method"], "reflect", "{verdict}");
    assert_eq!(first["result"]["decision"]["verdict"], "not_met", "{first}");

    // The same record and the same answers give the same judgement.
    assert_eq!(first["result"]["findings"], second["result"]["findings"]);
    assert_eq!(
        verdict["assessments"],
        second["result"]["verdict"]["assessments"]
    );
    let next = survey(root)?;
    let waiting = next["resistance"]
        .as_array()
        .ok_or("resistance on the next reflection")?;
    assert_eq!(
        waiting.len(),
        1,
        "the unresolved run survives the reader's mark: {next}"
    );
    assert_eq!(waiting[0]["kind"], "sealed_blocked");
    // The report keeps the section that cites what the reflection holds and
    // drops the one that doesn't, saying why; its headline leads the notice,
    // what code counted under it.
    let report = &first["result"]["report"];
    assert_eq!(
        report["headline"], "Greet's broken method is stopped by its guard every time it runs.",
        "{report}"
    );
    assert_eq!(
        report["sections"].as_array().map(Vec::len),
        Some(1),
        "{report}"
    );
    assert_eq!(report["sections"][0]["title"], "The guard stops broken");
    assert_eq!(
        report["dropped"][0]["title"], "An unfounded claim",
        "{report}"
    );
    assert!(
        report["dropped"][0]["why"]
            .as_str()
            .is_some_and(|why| why.contains("doesn't hold")),
        "{report}"
    );
    let notice = first["result"]["loop"]["notices"][0]["text"]
        .as_str()
        .ok_or("the loop's notice")?;
    assert!(
        notice.starts_with("Greet's broken method is stopped by its guard every time it runs.\n"),
        "{notice}"
    );
    assert!(notice.contains("1 run still needs reflection"), "{notice}");
    // The reader's mark remembers each cause it saw: the next window knows
    // the stopped run's came before.
    assert_eq!(next["patterns"][0]["kind"], "sealed_blocked", "{next}");
    assert_eq!(next["patterns"][0]["before"]["windows"], 1, "{next}");
    let recovery = reflection_model(Diagnoses::Faithful)?;
    let endpoint = recovery.endpoint().to_owned();
    let recovered = drive(root, &endpoint, reflect(root, &endpoint)?, |_| {
        serde_json::json!(true)
    })?;
    recovery.finish()?;
    assert_eq!(
        recovered["result"]["verdict"]["verdict"], "met",
        "{recovered}"
    );
    assert_eq!(
        survey(root)?["resistance"],
        serde_json::json!([]),
        "once resolved, the same run is no longer owed"
    );
    Ok(())
}

/// A run owed at the reader's mark that the workspace no longer holds, its
/// kernel store set aside as a proof's was, is owed no longer: survey says
/// why and goes on, where its read used to fail the whole reflection.
#[cfg(all(feature = "agent", feature = "scripted-model"))]
#[test]
fn a_run_owed_at_the_mark_that_the_workspace_has_lost_is_owed_no_longer() -> TestResult {
    let temp = tempdir()?;
    let root = temp.path();
    let [_, broken, _] = record(root)?;
    let model = reflection_model(Diagnoses::MisdirectTheStoppedRun)?;
    let endpoint = model.endpoint().to_owned();
    let first = drive(root, &endpoint, reflect(root, &endpoint)?, |_| {
        serde_json::json!(true)
    })?;
    model.finish()?;
    assert_eq!(first["outcome"], "completed", "{first}");
    let owed = survey(root)?;
    assert_eq!(owed["resistance"][0]["run"], broken["run_id"], "{owed}");

    let project = root.join(".runx");
    for file in [
        "kernel-v2.sqlite",
        "kernel-v2.sqlite-wal",
        "kernel-v2.sqlite-shm",
    ] {
        let path = project.join(file);
        if path.exists() {
            std::fs::rename(&path, project.join(format!("aside-{file}")))?;
        }
    }
    let next = survey(root)?;
    assert_eq!(next["resistance"], serde_json::json!([]), "{next}");
    assert_eq!(next["mark"]["open"], serde_json::json!([]), "{next}");
    assert_eq!(next["gone"][0]["run_id"], broken["run_id"], "{next}");
    assert!(
        next["gone"][0]["reason"]
            .as_str()
            .is_some_and(|why| why.contains("has no record in this workspace")),
        "{next}"
    );
    Ok(())
}

/// What skill-lab's author drafts for one objective: the fix and its case
/// for the stopped run, and no change for any other, such as a decline.
#[cfg(all(feature = "agent", feature = "scripted-model"))]
fn drafted(objective: &str, target_dir: &str) -> serde_json::Value {
    if objective.contains("sealed_blocked") {
        return fixed_greet(target_dir);
    }
    serde_json::json!({
        "decision": "no_change",
        "summary": "The record shows nothing in greet to fix.",
        "edits": [], "tests": [], "writes": [], "deletes": [],
    })
}

/// The author's draft for the stopped run: the compare made to agree, and a
/// case that expects both steps, which the old revision's guard stops.
#[cfg(all(feature = "agent", feature = "scripted-model"))]
fn fixed_greet(target_dir: &str) -> serde_json::Value {
    let path = format!("{target_dir}/run.yaml");
    serde_json::json!({
        "decision": "write",
        "summary": "Make broken's compare agree, so its guard lets insist run.",
        "edits": [
            {"path": path, "edits": [
                {"start_line": 2, "end_line": 1, "new": "visibility: internal\n"},
                {"start_line": 13, "end_line": 13, "new": "        inputs: {expected: b, actual: b}\n"},
            ]},
        ],
        "tests": [
            {"path": format!("{target_dir}/tests/broken-insists.yaml"), "case": {
                "name": "broken-insists", "method": "broken", "expect": {"status": "sealed", "steps": ["compare", "insist"]},
            }},
            {"path": format!("{target_dir}/tests/hello-still-digests.yaml"), "case": {
                "name": "hello-still-digests", "method": "hello", "inputs": {"name": "Team"}, "expect": {"status": "sealed", "steps": ["digest"]},
            }},
        ],
        "writes": [],
        "deletes": [],
    })
}

/// How a scripted reflection's diagnoses are given.
#[cfg(all(feature = "agent", feature = "scripted-model"))]
#[derive(Clone, Copy, PartialEq)]
enum Diagnoses {
    /// Each cites its own evidence, in the same words every time.
    Faithful,
    /// The stopped run's cites a receipt no record holds, and the sampled
    /// success is found to have done the wrong thing.
    MisdirectTheStoppedRun,
    /// Each is put in words of its own, as a model's are.
    Reworded,
}

/// The scripted model a whole reflection runs on: each diagnosis as
/// `diagnoses` gives it, each sampled run did what its purpose asks unless
/// misdirected, and skill-lab writes the fix and its case for the stopped run.
#[cfg(all(feature = "agent", feature = "scripted-model"))]
fn reflection_model(
    diagnoses: Diagnoses,
) -> TestResult<runx_runtime::scripted_model::ScriptedModel> {
    use runx_runtime::scripted_model::ScriptedModel;
    let diagnosed = std::sync::atomic::AtomicUsize::new(0);
    Ok(ScriptedModel::serve(move |request| {
        let inputs = turn_inputs(request);
        let offered = request["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|tool| tool["function"]["name"] == "turn_complete")
            .map(|tool| tool["function"]["parameters"]["properties"].clone())
            .unwrap_or_default();
        let complete = |output: serde_json::Value| {
            runx_runtime::scripted_model::complete("call-final", &output)
        };
        if offered.get("selection").is_some() {
            return complete(
                serde_json::json!({"selection": {"basis": "Broken makes the decision.", "methods": ["broken"], "paths": ["run.yaml"]}}),
            );
        }
        if offered.get("edits").is_some() && offered.get("decision").is_some() {
            let objective = inputs["objective"].as_str().unwrap_or_default();
            let target_dir = inputs["target_dir"].as_str().unwrap_or_default();
            let mut repair = drafted(objective, target_dir);
            let correction = &inputs["failure"]["evidence"]["correction"];
            if diagnoses == Diagnoses::Reworded
                && repair["decision"] == "write"
                && !correction.is_object()
            {
                repair["tests"][0]["case"]["expect"] = serde_json::json!({
                    "status": "sealed", "output": {"subset": {"unproduced": true}},
                });
            } else if correction.is_object() {
                assert_eq!(
                    correction["candidate"]["tests"][0]["case"]["expect"]["output"]["subset"]["unproduced"],
                    true
                );
                assert!(correction["cases"].is_array());
                assert!(inputs["failure"]["evidence"]["events"].is_array());
            }
            let edits = repair["edits"].as_array().cloned().unwrap_or_default();
            let mut replacements = Vec::new();
            for file in edits {
                for mut edit in file["edits"].as_array().cloned().unwrap_or_default() {
                    edit["path"] = file["path"].clone();
                    replacements.push(edit);
                }
            }
            repair["edits"] = serde_json::json!(replacements);
            if repair.get("regression").is_none() {
                repair["regression"] = serde_json::Value::Null;
            }
            if let Some(fields) = repair.as_object_mut() {
                fields.shift_remove("schema");
            }
            return complete(repair);
        }
        // The report: one section on the window's first cause, citing its
        // evidence, and one citing a receipt nothing holds.
        if offered.get("headline").is_some() {
            let cause = inputs["facts"]["patterns"][0]["evidence"][0].clone();
            return complete(serde_json::json!({
                "headline": "Greet's broken method is stopped by its guard every time it runs.",
                "sections": [
                    {"title": "The guard stops broken", "body": "Every run of broken stops at its guard.", "evidence": [cause]},
                    {"title": "An unfounded claim", "body": "Something the record never showed.", "evidence": ["sha256:0000000000000000000000000000000000000000000000000000000000000000"]},
                ],
            }));
        }
        if let Some(resistance) = inputs.get("resistance") {
            // Misdirected, the stopped run's diagnosis cites a receipt no
            // record holds.
            let evidence = if diagnoses == Diagnoses::MisdirectTheStoppedRun
                && resistance["kind"] == "sealed_blocked"
            {
                serde_json::json!([
                    "sha256:0000000000000000000000000000000000000000000000000000000000000000"
                ])
            } else {
                serde_json::json!([resistance["evidence"]])
            };
            return complete(serde_json::json!({"finding": {
                "action": "repair",
                "summary": format!("The {} stopped the run.", resistance["kind"].as_str().unwrap_or_default()),
                "cause": if diagnoses == Diagnoses::Reworded {
                    format!(
                        "The record shows it, as diagnosis {} reads it.",
                        diagnosed.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                    )
                } else {
                    "The record shows it.".to_owned()
                },
                "evidence": evidence,
            }}));
        }
        let address = inputs["run"]["events"][0]["address"].clone();
        if diagnoses == Diagnoses::MisdirectTheStoppedRun {
            return complete(
                serde_json::json!({"finding": {"met": false, "summary": "It digested one name, where the purpose asks it to greet the team.", "evidence": [address]}}),
            );
        }
        complete(
            serde_json::json!({"finding": {"met": true, "summary": "It did what its purpose asks.", "evidence": [address]}}),
        )
    })?)
}

/// Resume a paused reflection with `decision` for the change it waits on,
/// its turns still worked by the scripted model at `endpoint`.
#[cfg(all(feature = "agent", feature = "scripted-model"))]
fn decide_change(
    root: &Path,
    paused: &serde_json::Value,
    endpoint: &str,
    decision: serde_json::Value,
) -> TestResult<serde_json::Value> {
    let mut environment = env(root);
    environment.extend(runx_runtime::scripted_model::drive_env(
        endpoint,
        "fixture-model",
    ));
    let run_id = paused["run_id"]
        .as_str()
        .ok_or("a paused run's id")?
        .to_owned();
    let request = paused["requests"][0]["id"]
        .as_str()
        .ok_or("the change it waits on")?;
    let answers = crate::support::bind_resume(
        &environment,
        root,
        &run_id,
        serde_json::json!({"approvals": {request: decision}}),
    )?;
    let sealed = LocalOrchestrator::with_effects_and_environment(
        runx_runtime::RuntimeEffectRegistry::local()?,
        environment.clone(),
    )
    .resume(&runx_runtime::ResumeRequest {
        run_id,
        answers: runx_runtime::Answers {
            document: answers,
            by: runx_contracts::Answerers::terminal("person".into()),
        },
        receipt_dir: Some(root.join("receipts")),
        env: environment,
        cwd: root.to_path_buf(),
        drive: DrivePolicy::inline(Some(4))?,
        package_digest: None,
        closure_digest: None,
    })?;
    Ok(serde_json::to_value(&sealed.output)?)
}

/// Reflection's term: it reads the workspace's memory, writes its
/// observations, and appends to its rules only for memory's disable, which
/// closes a rule the repository holds.
#[cfg(all(feature = "agent", feature = "scripted-model"))]
fn reflecting() -> serde_json::Value {
    let packages = ["project:reflect", "runx/memory"];
    serde_json::json!({"delegations": [{"connector": "private", "terms": [
        {"verbs": ["read"], "bounds": {"operations": ["private/*"], "scopes": ["store.read"],
            "targets": ["runx/memory/said:workspace:*", "runx/memory/observed:workspace:*"], "packages": packages}},
        {"verbs": ["write"], "bounds": {"operations": ["private/*"], "scopes": ["store.append"],
            "targets": ["runx/memory/said:workspace:*", "runx/memory/observed:workspace:*"], "packages": packages}},
    ]}]})
}

/// Drive a reflection to its seal, answering each change it waits on with
/// what `decide` says of it.
#[cfg(all(feature = "agent", feature = "scripted-model"))]
fn drive(
    root: &Path,
    endpoint: &str,
    mut output: serde_json::Value,
    decide: impl Fn(&serde_json::Value) -> serde_json::Value,
) -> TestResult<serde_json::Value> {
    let mut asked = 0;
    while output["status"] == "needs_approval" {
        asked += 1;
        if asked > 32 {
            return Err(format!("still waiting after 32 answers: {output}").into());
        }
        let decision = decide(&output["requests"][0]);
        output = decide_change(root, &output, endpoint, decision)?;
    }
    Ok(output)
}

/// The whole loop on scripted answers. Approved, the fix and its case are
/// written once the new case is proven to fail on the old revision and pass
/// on the fix, the rule goes into AGENTS.md word for word, an observation is
/// kept and the mark moves; once the person commits, the next reflection asks
/// only to close the rule, at memory's own gate, its reason naming the commit,
/// and its window is met. Declined with a reason, nothing is written, and
/// another reader over the same record isn't asked about that change again,
/// nor a later run about a close the person declined.
#[cfg(all(feature = "agent", feature = "scripted-model"))]
#[test]
fn reflection_keeps_what_it_proves_once_the_person_approves_it() -> TestResult {
    let model = reflection_model(Diagnoses::Reworded)?;
    let endpoint = model.endpoint().to_owned();

    let approved = tempdir()?;
    let root = approved.path();
    record(root)?;
    let sealed = drive(root, &endpoint, reflect(root, &endpoint)?, |_| {
        serde_json::json!(true)
    })?;
    assert_eq!(sealed["outcome"], "completed", "{sealed}");
    let result = &sealed["result"];
    let proposals = result["proposals"].as_array().ok_or("proposals")?;
    let fix = proposals
        .iter()
        .find(|entry| entry["applied"].is_object())
        .ok_or("an applied fix")?;
    assert_eq!(fix["proof"]["before"]["broken-insists"], "failed", "{fix}");
    assert_eq!(fix["proof"]["after"]["broken-insists"], "passed", "{fix}");
    assert_eq!(
        fix["proof"]["before"]["hello-still-digests"], "passed",
        "{fix}"
    );
    assert_eq!(
        fix["proof"]["after"]["hello-still-digests"], "passed",
        "{fix}"
    );
    assert_eq!(proposals.len(), 1, "{proposals:?}");
    assert!(
        std::fs::read_to_string(root.join("skills/greet/run.yaml"))?
            .contains("{expected: b, actual: b}")
    );
    assert!(root.join("skills/greet/tests/broken-insists.yaml").exists());
    let handle = result["promotion"]["promoted"][0]["handle"]
        .as_str()
        .ok_or("a promoted rule")?
        .to_owned();
    let instructions = std::fs::read_to_string(root.join("AGENTS.md"))?;
    assert!(instructions.contains(&format!("## Rules\n\n- Every greeting names the team, never the whole world. (2026-11-16, {handle})")), "{instructions}");
    let answers = result["verdict"]["assessments"]
        .as_array()
        .ok_or("assessments")?;
    let answered = |id: &str| {
        answers
            .iter()
            .find(|entry| entry["id"] == id)
            .map(|entry| entry["verdict"].clone())
            .unwrap_or_default()
    };
    assert_eq!(
        answered(fix["criterion"].as_str().unwrap_or_default()),
        "met",
        "{sealed}"
    );
    assert_eq!(answered("unheld_1"), "met", "{sealed}");
    assert!(
        result["observed"]
            .as_array()
            .is_some_and(|kept| kept.iter().any(|entry| entry["handle"].is_string())),
        "{sealed}"
    );
    assert_eq!(result["kept"]["mark"]["moved"], true, "{sealed}");
    // What it tells a loop that reflects, in words code writes.
    assert_eq!(result["loop"]["changed"], true, "{sealed}");
    let notice = result["loop"]["notices"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(
        notice.contains("1 fix proven by its case and applied")
            && notice.contains("1 rule written into AGENTS.md"),
        "{notice}"
    );

    git(root, &["commit", "-qam", "reflection's fix and rule"])?;
    let asked = std::cell::RefCell::new(Vec::new());
    let next = drive(root, &endpoint, reflect(root, &endpoint)?, |request| {
        asked.borrow_mut().push(request.to_string());
        serde_json::json!(true)
    })?;
    assert_eq!(next["outcome"], "completed", "{next}");
    // The one thing it asks is the close, at memory's own gate.
    let asked = asked.into_inner();
    assert!(
        asked.iter().any(|ask| ask.contains("memory.disable"))
            && asked.iter().all(|ask| [
                "memory.disable",
                "memory.observation",
                "reflect.checkpoint"
            ]
            .iter()
            .any(|name| ask.contains(name))),
        "{asked:?}"
    );
    let survey = &next["context"]["step_outputs"]["survey"];
    assert_eq!(survey["resistance"], serde_json::json!([]), "{next}");
    assert_eq!(survey["unheld"], serde_json::json!([]), "{next}");
    let head = git(root, &["rev-parse", "HEAD"])?;
    let closed = &next["result"]["kept"]["closed"][0];
    assert_eq!(closed["handle"], handle.as_str(), "{next}");
    assert!(closed["closed"].is_string(), "{next}");
    assert!(
        closed["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains(&head)),
        "{next}"
    );
    assert_eq!(next["result"]["verdict"]["verdict"], "met", "{next}");

    let declined = tempdir()?;
    let root = declined.path();
    record(root)?;
    let fix_or_rule = |request: &serde_json::Value| {
        // The fix is propose's write; the rule is promote's.
        if request["id"]
            .as_str()
            .is_some_and(|id| id.starts_with("propose/"))
        {
            serde_json::json!({"approved": false, "reason": "Fix the caller, not greet."})
        } else {
            serde_json::json!(true)
        }
    };
    let sealed = drive(root, &endpoint, reflect(root, &endpoint)?, fix_or_rule)?;
    let proposals = sealed["result"]["proposals"]
        .as_array()
        .ok_or("proposals")?;
    assert!(
        proposals
            .iter()
            .any(|entry| entry["declined"] == "Fix the caller, not greet."),
        "{sealed}"
    );
    assert!(
        !std::fs::read_to_string(root.join("skills/greet/run.yaml"))?
            .contains("{expected: b, actual: b}")
    );
    assert!(!root.join("skills/greet/tests").exists());
    // Another reader over the same record asks nothing: the decline stands
    // for that evidence.
    let weekly = drive(
        root,
        &endpoint,
        reflect_as(root, &endpoint, "weekly")?,
        |_| serde_json::json!(true),
    )?;
    assert_eq!(weekly["outcome"], "completed", "{weekly}");
    assert!(
        weekly["result"]["proposals"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|entry| entry["declined"] == "Fix the caller, not greet."
                && entry["again"] == false),
        "{weekly}"
    );
    // The person commits the rule and declines its close: the rule stays in
    // memory, and a later run doesn't ask again.
    git(root, &["commit", "-qam", "reflection's rule"])?;
    let kept = drive(root, &endpoint, reflect(root, &endpoint)?, |request| {
        if request["gate"]["type"] == "reflect_checkpoint" {
            serde_json::json!(true)
        } else {
            serde_json::json!({"approved": false, "reason": "Keep it in memory too."})
        }
    })?;
    assert_eq!(
        kept["result"]["kept"]["closed"][0]["declined"], "Keep it in memory too.",
        "{kept}"
    );
    let again = drive(root, &endpoint, reflect(root, &endpoint)?, |_| {
        serde_json::json!(true)
    })?;
    assert_eq!(again["outcome"], "completed", "{again}");
    // The person's decline is theirs, not memory's resistance to judge.
    assert_eq!(
        again["context"]["step_outputs"]["survey"]["resistance"],
        serde_json::json!([]),
        "{again}"
    );
    assert_eq!(
        again["result"]["kept"]["closed"][0]["again"], false,
        "{again}"
    );
    let requests = model.finish()?;
    let correction = requests
        .iter()
        .map(turn_inputs)
        .map(|inputs| inputs["failure"]["evidence"]["correction"].clone())
        .find(|value| value["cases"].is_array())
        .ok_or("the author received the native replay results")?;
    assert_eq!(
        correction["cases"][0]["name"], "broken-insists",
        "{correction}"
    );
    assert_eq!(correction["cases"][0]["status"], "failed", "{correction}");
    assert!(
        correction["cases"][0]["failures"]
            .to_string()
            .contains("unproduced"),
        "{correction}"
    );
    Ok(())
}

/// A package the workspace doesn't own is never changed by its reflection:
/// a stopped run of one that lies outside the workspace is diagnosed, its fix
/// is dropped saying whose it is, before anything is drafted, and the repair
/// is kept as an observation for its owner.
#[cfg(all(feature = "agent", feature = "scripted-model"))]
#[test]
fn a_fix_for_a_package_the_workspace_doesn_t_own_is_kept_for_its_owner() -> TestResult {
    let model = reflection_model(Diagnoses::Faithful)?;
    let endpoint = model.endpoint().to_owned();
    let temp = tempdir()?;
    let root = temp.path();
    brain(root)?;
    let elsewhere = tempdir()?;
    let theirs = elsewhere.path().join("greet");
    crate::support::write_test_skill_package(
        &theirs,
        "---\nname: greet\ndescription: The greet skill.\n---\n# greet\n",
        GREET,
    )?;
    let broken = run(root, theirs.clone(), "broken", serde_json::json!({}), None)?;
    assert_eq!(broken["outcome"], "blocked", "{broken}");

    let sealed = drive(root, &endpoint, reflect(root, &endpoint)?, |_| {
        serde_json::json!(true)
    })?;
    assert_eq!(sealed["outcome"], "completed", "{sealed}");
    model.finish()?;
    let result = &sealed["result"];
    let proposal = &result["proposals"][0];
    assert!(
        proposal["dropped"].as_str().is_some_and(|why| why
            .starts_with("its package lies outside this workspace, at ")
            && why.contains(&theirs.display().to_string())),
        "{sealed}"
    );
    assert_eq!(proposal["target_dir"], serde_json::Value::Null, "{sealed}");
    assert_eq!(std::fs::read_to_string(theirs.join("run.yaml"))?, GREET);
    assert!(!theirs.join("tests").exists());
    let criterion = proposal["criterion"].as_str().ok_or("its check")?;
    assert!(
        result["observed"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|entry| entry["criterion"] == criterion && entry["handle"].is_string()),
        "{sealed}"
    );
    let met = result["verdict"]["assessments"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|entry| entry["id"] == criterion && entry["verdict"] == "met");
    assert!(met, "{sealed}");
    let notice = result["loop"]["notices"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(
        notice
            .contains("0 fixes proven by their cases and applied, 0 declined, 1 observation kept"),
        "{notice}"
    );
    Ok(())
}

/// An installed package is fixed in the person's own copy of it, which runx
/// runs in its place: with none, its fix is kept for its publisher and says
/// how to make one; once the person copies it, the next reflection proves and
/// applies the fix there, and the installed package is never touched.
#[cfg(all(feature = "agent", feature = "scripted-model"))]
#[test]
fn an_installed_package_is_fixed_in_the_persons_own_copy() -> TestResult {
    let model = reflection_model(Diagnoses::Faithful)?;
    let endpoint = model.endpoint().to_owned();
    let temp = tempdir()?;
    let root = temp.path();
    brain(root)?;
    let installed = root.join(".runx/added-skills/acme/greet/1.0.0");
    crate::support::write_test_skill_package(
        &installed,
        "---\nname: greet\ndescription: The greet skill.\n---\n# greet\n",
        GREET,
    )?;
    let broken = run(
        root,
        installed.clone(),
        "broken",
        serde_json::json!({}),
        None,
    )?;
    assert_eq!(broken["outcome"], "blocked", "{broken}");

    let kept = drive(
        root,
        &endpoint,
        reflect_as(root, &endpoint, "before")?,
        |_| serde_json::json!(true),
    )?;
    assert_eq!(kept["outcome"], "completed", "{kept}");
    assert!(
        kept["result"]["proposals"][0]["dropped"]
            .as_str()
            .is_some_and(|why| why.contains("copy it to skills/acme/greet/")),
        "{kept}"
    );

    // The person makes their own copy, which runx now runs in its place.
    let copy = root.join("skills/acme/greet");
    std::fs::create_dir_all(&copy)?;
    for file in ["SKILL.md", "run.yaml"] {
        std::fs::copy(installed.join(file), copy.join(file))?;
    }
    let fixed = drive(
        root,
        &endpoint,
        reflect_as(root, &endpoint, "after")?,
        |_| serde_json::json!(true),
    )?;
    assert_eq!(fixed["outcome"], "completed", "{fixed}");
    model.finish()?;
    let applied = fixed["result"]["proposals"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|entry| entry["applied"].is_object())
        .ok_or("an applied fix")?;
    assert_eq!(applied["target_dir"], "skills/acme/greet", "{fixed}");
    assert!(std::fs::read_to_string(copy.join("run.yaml"))?.contains("{expected: b, actual: b}"));
    assert!(copy.join("tests/broken-insists.yaml").exists());
    assert_eq!(std::fs::read_to_string(installed.join("run.yaml"))?, GREET);
    Ok(())
}

/// Reflection's walls, whatever its term allows: it reads no personal
/// memory, so a person's own rule is never promoted or named, and it never
/// keeps or corrects a person's words. After a whole reflection the person
/// approves, every said: entry is where it was; once the person commits the
/// rule, the next closes it only at memory's own gate, and the person's own
/// rule is still at its first version.
#[cfg(all(feature = "agent", feature = "scripted-model"))]
#[test]
fn reflection_reads_no_personal_memory_and_never_keeps_or_corrects_a_persons_words() -> TestResult {
    let model = reflection_model(Diagnoses::Faithful)?;
    let endpoint = model.endpoint().to_owned();
    let temp = tempdir()?;
    let root = temp.path();
    record(root)?;
    let everything = ["runx/memory/said:*", "runx/memory/observed:*"];
    let mine = run(
        root,
        root.join("skills/rules"),
        "keep",
        serde_json::json!({"text": "I greet in Australian English.", "level": "personal"}),
        Some(
            serde_json::json!({"delegations": [{"connector": "private", "terms": [{"verbs": ["read", "write"],
            "bounds": {"operations": ["private/*"], "scopes": ["store.read", "store.append"], "targets": everything, "packages": ["project:rules", "runx/memory"]}}]}]}),
        ),
    )?;
    let personal = answer(root, &mine, serde_json::json!(true))?;
    let personal = personal["result"]["handle"]
        .as_str()
        .ok_or("the person's own rule")?
        .to_owned();
    // Every level the term could reach, read and write.
    let widened = serde_json::json!({"delegations": [{"connector": "private", "terms": [{"verbs": ["read", "write"],
        "bounds": {"operations": ["private/*"], "scopes": ["store.read", "store.append"], "targets": everything, "packages": ["project:reflect", "runx/memory"]}}]}]});
    let mut environment = env(root);
    environment.extend(runx_runtime::scripted_model::drive_env(
        &endpoint,
        "fixture-model",
    ));
    // A whole reflection under it, the person approving everything asked.
    let asked = std::cell::RefCell::new(Vec::new());
    let reflection = || -> TestResult<serde_json::Value> {
        let started = LocalOrchestrator::with_effects_and_environment(
            runx_runtime::RuntimeEffectRegistry::local()?,
            environment.clone(),
        )
        .run_skill_with_binding(
            &SkillRunRequest {
                current_context: Vec::new(),
                historical_context: Vec::new(),
                run_authority: Some(serde_json::from_value(widened.clone())?),
                act: None,
                skill_path: Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/reflect"),
                receipt_dir: Some(root.join("receipts")),
                run_id: None,
                answers: None,
                inputs: serde_json::from_value(
                    serde_json::json!({"reader": "nightly", "until": "2099-01-01T00:00:00Z"}),
                )?,
                env: environment.clone(),
                cwd: root.to_path_buf(),
                drive: DrivePolicy::inline(Some(4))?,
            },
            Some("reflect"),
            None,
            None,
        )?;
        drive(
            root,
            &endpoint,
            serde_json::to_value(&started.output)?,
            |request| {
                asked.borrow_mut().push(request.to_string());
                serde_json::json!(true)
            },
        )
    };
    let index = || {
        run(
            root,
            root.join("skills/rules"),
            "index",
            serde_json::json!({}),
            Some(
                serde_json::json!({"delegations": [{"connector": "private", "terms": [{"verbs": ["read"],
                "bounds": {"operations": ["private/*"], "scopes": ["store.read"], "targets": everything, "packages": ["project:rules", "runx/memory"]}}]}]}),
            ),
        )
    };
    let sealed = reflection()?;
    assert_eq!(sealed["outcome"], "completed", "{sealed}");
    assert!(
        !sealed.to_string().contains(&personal),
        "a person's own rule was read: {sealed}"
    );
    assert!(!std::fs::read_to_string(root.join("AGENTS.md"))?.contains("Australian English"));
    // No said: entry moved: each is current at its first version.
    let first = index()?;
    let entries = first["result"]["entries"].to_string();
    assert!(
        entries.contains(&personal),
        "the person's own rule is current: {first}"
    );
    assert!(!entries.contains("memory.disabled"), "{first}");
    let promoted = sealed["result"]["promotion"]["promoted"][0]["handle"]
        .as_str()
        .ok_or("the workspace's rule")?
        .to_owned();
    assert!(promoted.ends_with("@1"), "{promoted}");

    // The person commits the rule, approves the next window, and confirms its
    // close at memory's own gate. The person's own rule is still current, at
    // its first version.
    git(root, &["commit", "-qam", "the workspace's rule"])?;
    asked.borrow_mut().clear();
    let next = reflection()?;
    assert_eq!(next["outcome"], "completed", "{next}");
    let asked = asked.into_inner();
    assert!(
        asked.iter().any(|ask| ask.contains("memory.disable"))
            && asked.iter().all(|ask| [
                "memory.disable",
                "memory.observation",
                "reflect.checkpoint"
            ]
            .iter()
            .any(|name| ask.contains(name))),
        "{asked:?}"
    );
    assert_eq!(
        next["result"]["kept"]["closed"][0]["handle"],
        promoted.as_str(),
        "{next}"
    );
    let after = index()?;
    let entries = after["result"]["entries"].to_string();
    assert!(
        entries.contains(&personal),
        "the person's own rule is current: {after}"
    );
    assert!(
        !entries.contains(&promoted),
        "the workspace's rule is closed: {after}"
    );
    model.finish()?;
    Ok(())
}
