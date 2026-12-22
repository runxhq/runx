#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeMap;

use runx_contracts::{JsonNumber, JsonObject, JsonValue};

use super::method_inputs_from_text;

/// A skill whose method declares a string code and an integer count.
fn skill() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("SKILL.md"),
        "---\nname: typed\ndescription: Reads typed inputs.\n---\n\n# Typed\n\n## Agent task: read\n\nRead the inputs.\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("run.yaml"),
        "version: 1.0.0\nminimum_runx: 0.12.0\nmethods:\n  run:\n    inputs:\n      code: {type: string}\n      count: {type: integer}\n    steps:\n      - id: read\n        agent: read\n",
    )
    .unwrap();
    root
}

fn texts(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
    entries
        .iter()
        .map(|(name, text)| ((*name).to_owned(), (*text).to_owned()))
        .collect()
}

#[test]
fn each_text_is_read_by_its_declared_type() {
    let skill = skill();
    let inputs = method_inputs_from_text(
        skill.path(),
        None,
        &texts(&[("code", "007"), ("count", "7")]),
    )
    .unwrap();
    assert_eq!(inputs["code"], JsonValue::String("007".to_owned()));
    assert_eq!(inputs["count"], JsonValue::Number(JsonNumber::U64(7)));
}

#[test]
fn a_text_that_is_not_its_type_or_not_declared_is_refused() {
    let skill = skill();
    let wrong = method_inputs_from_text(skill.path(), None, &texts(&[("count", "seven")]))
        .unwrap_err()
        .to_string();
    assert!(wrong.contains("input count is integer"), "{wrong}");
    let undeclared = method_inputs_from_text(skill.path(), None, &texts(&[("limit", "3")]))
        .unwrap_err()
        .to_string();
    assert!(
        undeclared.contains("method run declares no input limit; it takes code, count"),
        "{undeclared}"
    );
}

/// A run starts a worker exactly when its own method can run JavaScript: a
/// run of a named tool starts none and records none, and a run of a worker
/// tool starts one, which also runs the tool, and records its digest.
#[test]
fn a_run_starts_a_worker_only_when_its_method_can_run_javascript() {
    let root = tempfile::tempdir().unwrap();
    let env: BTreeMap<String, String> = [
        ("RUNX_CWD".to_owned(), root.path().display().to_string()),
        (
            "RUNX_HOME".to_owned(),
            root.path().join("home").display().to_string(),
        ),
    ]
    .into();
    let runs = [
        (
            "digest",
            "        tool: data.digest\n        inputs:\n          value: $input.value\n          encoding: utf8_text\n",
            0,
            None,
        ),
        (
            "echo",
            "        tool: {module: echo.mjs}\n        inputs:\n          value: $input.value\n        outputs:\n          value: {type: string}\n",
            1,
            Some(env!("RUNX_JS_WORKER_SOURCE_DIGEST")),
        ),
    ];
    for (name, step, spawned, worker) in runs {
        let skill = root.path().join(name);
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: A {name} step.\n---\n# {name}\n"),
        )
        .unwrap();
        std::fs::write(
            skill.join("run.yaml"),
            format!(
                "minimum_runx: 0.12.0\nmethods:\n  main:\n    inputs:\n      value: {{type: string}}\n    steps:\n      - id: main\n{step}"
            ),
        )
        .unwrap();
        if worker.is_some() {
            std::fs::write(
                skill.join("echo.mjs"),
                "export default ({ value }) => ({ value });\n",
            )
            .unwrap();
        }
        let javascript = crate::adapters::javascript::JavaScriptAdapter::new_session();
        let result = super::execute_bound_skill_run_with_overrides(
            &crate::execution::orchestrator::SkillRunRequest {
                current_context: Vec::new(),
                historical_context: Vec::new(),
                run_authority: None,
                act: None,
                skill_path: skill,
                receipt_dir: Some(root.path().join("receipts")),
                run_id: None,
                answers: None,
                inputs: [("value".to_owned(), JsonValue::String("hello".to_owned()))].into(),
                env: env.clone(),
                cwd: root.path().to_path_buf(),
                drive: Default::default(),
            },
            &super::SkillRunOverrides {
                javascript: Some(javascript.clone()),
                ..Default::default()
            },
            &crate::effects::RuntimeEffectRegistry::default(),
            None,
            None,
        )
        .unwrap();
        let output = result.output.as_object().unwrap();
        assert_eq!(
            output["status"].as_str(),
            Some("sealed"),
            "{name}: {output:?}"
        );
        assert_eq!(javascript.spawned_process_count(), spawned, "{name}");
        let run_id = output["run_id"].as_str().unwrap();
        let started =
            crate::execution::run_record::test_reads::read_run(&env, root.path(), run_id, None)
                .unwrap()
                .events
                .into_iter()
                .find_map(|record| match record.event {
                    runx_contracts::RunEventFact::Started { implementation, .. } => {
                        Some(implementation)
                    }
                    _ => None,
                })
                .unwrap();
        assert_eq!(started.worker.as_deref(), worker, "{name}");
    }
}

fn two_approval_run() -> (tempfile::TempDir, BTreeMap<String, String>, String) {
    let root = tempfile::tempdir().unwrap();
    let env: BTreeMap<String, String> = [
        ("RUNX_CWD".to_owned(), root.path().display().to_string()),
        (
            "RUNX_HOME".to_owned(),
            root.path().join("home").display().to_string(),
        ),
    ]
    .into();
    let skill = root.path().join("holds");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: holds\ndescription: Holds for a person twice.\n---\n# Holds\n",
    )
    .unwrap();
    std::fs::write(
        skill.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  main:\n    steps:\n      - id: hold\n        ask: {gate: holds.hold, reason: Hold here.}\n      - id: again\n        ask: {gate: holds.again, reason: Hold here again.}\n",
    )
    .unwrap();
    let orchestrator = crate::execution::orchestrator::LocalOrchestrator::default();
    let started = orchestrator
        .run_skill_with_binding(
            &crate::execution::orchestrator::SkillRunRequest {
                current_context: Vec::new(),
                historical_context: Vec::new(),
                run_authority: None,
                act: None,
                skill_path: skill,
                receipt_dir: Some(root.path().join("receipts")),
                run_id: None,
                answers: None,
                inputs: JsonObject::new(),
                env: env.clone(),
                cwd: root.path().to_path_buf(),
                drive: Default::default(),
            },
            None,
            None,
            None,
        )
        .unwrap();
    let run_id = started.output.as_object().unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    (root, env, run_id)
}

#[test]
fn a_later_recorded_decline_survives_reopening_an_older_inbox() {
    use crate::execution::run_record::{self, Answer};
    let (root, env, run_id) = two_approval_run();
    let paths = crate::RunxPaths::resolve(&env, root.path());
    let log = super::run_log(&paths, &run_id).unwrap();
    let waiting = log.waiting().unwrap();
    let request = &waiting[0];
    let approve = crate::Answers {
        document: serde_json::from_value(serde_json::json!({"approvals":{
            request.id.as_str():{"request_digest":request.digest,"approved":true}
        }}))
        .unwrap(),
        by: runx_contracts::Answerers::terminal("person".into()),
    };
    let decision = |approved| {
        runx_contracts::JsonValue::Object(JsonObject::from([(
            "approved".to_owned(),
            runx_contracts::JsonValue::Bool(approved),
        )]))
    };
    let queue = || {
        run_record::inbox::deliver(log.store(), &run_id, &approve, log.standing().unwrap()).unwrap()
    };
    let reopen = || {
        let log = super::run_log(&paths, &run_id).unwrap();
        let (_, mut choices) =
            super::waiting_answers(log.store(), &run_id, 0, &log.waiting().unwrap()).unwrap();
        choices.join_recorded(log.admitted().unwrap());
        choices.get(&request.id, &request.digest).cloned()
    };
    queue();
    assert_eq!(reopen(), Some(decision(true)));
    let decline = Answer {
        request_id: request.id.clone(),
        request_digest: request.digest.clone(),
        value: decision(false),
        by: runx_contracts::Actor::person_at_terminal("person".into()),
        input_digest: None,
        gate: None,
    };
    log.record_answer(&decline).unwrap();
    assert_eq!(reopen(), Some(decision(false)));
    queue();
    assert_eq!(reopen(), Some(decision(true)));
    let (through, stale) = super::waiting_answers(log.store(), &run_id, 0, &waiting).unwrap();
    assert_eq!(stale.brought()[0].value, decision(true));
    // Reopening a recorded answer, with nothing new to publish, also
    // binds its later consumption to the inbox that selected the answer.
    log.admit(through, None, &stale.brought()).unwrap();
    let recovery = super::run_log(&paths, &run_id).unwrap();
    let (seen, mut cached) =
        super::waiting_answers(recovery.store(), &run_id, 0, &waiting).unwrap();
    cached.join_recorded(recovery.admitted().unwrap());
    assert!(cached.brought().is_empty());
    recovery.took_inbox(seen);
    let mut newer = approve.clone();
    newer
        .document
        .approvals
        .get_mut(request.id.as_str())
        .unwrap()
        .approved = Some(false);
    run_record::inbox::deliver(log.store(), &run_id, &newer, log.standing().unwrap()).unwrap();
    let before = log.standing().unwrap();
    let request_value =
        serde_json::from_value(serde_json::to_value(&request.value).unwrap()).unwrap();
    assert!(matches!(
        recovery.record_claim(
            "holds",
            1,
            &request_value,
            &recovery.admitted().unwrap(),
            crate::kernel::store::Durability::Durable,
            (run_record::Leaves::World, false)
        ),
        Err(run_record::RunRecordError::Contended { .. })
    ));
    assert_eq!(log.standing().unwrap(), before);
    assert!(matches!(
        log.admit(through, Some((&[], &decline.by)), &stale.brought()),
        Err(run_record::RunRecordError::Contended { .. })
    ));
    assert_eq!(log.standing().unwrap(), before);
    assert_eq!(reopen(), Some(decision(false)));
    let (through, current) = super::waiting_answers(log.store(), &run_id, 0, &waiting).unwrap();
    log.admit(through, Some((&[], &decline.by)), &current.brought())
        .unwrap();
    let committed = super::run_log(&paths, &run_id)
        .unwrap()
        .load()
        .unwrap()
        .unwrap();
    assert_eq!(committed.standing, Some(Vec::new()));
    assert_eq!(committed.admitted.len(), 1);
    assert_eq!(committed.admitted[0].value, decision(false));
    let result = crate::LocalOrchestrator::default()
        .resume(&crate::ResumeRequest {
            run_id: run_id.clone(),
            answers: crate::Answers {
                document: Default::default(),
                by: runx_contracts::Answerers::runx(),
            },
            receipt_dir: Some(root.path().join("receipts")),
            env,
            cwd: root.path().to_owned(),
            drive: Default::default(),
            package_digest: None,
            closure_digest: None,
        })
        .unwrap();
    let recovered = super::run_log(&paths, &run_id).unwrap();
    let record = recovered.load().unwrap().unwrap();
    assert!(record.admitted.is_empty());
    assert_eq!(record.answers.len(), 1);
    assert_eq!(record.answers[0].request_id, decline.request_id);
    assert_eq!(record.answers[0].value, decline.value);
    let pending = recovered.waiting().unwrap();
    assert_eq!(pending.len(), 1, "{:?}", result.output);
    assert_eq!(pending[0].id, "holds.again");
}

#[test]
fn a_resume_takes_its_run_whole_once() {
    let test = concat!(module_path!(), "::a_resume_takes_its_run_whole_once");
    let (root, env, run_id) = two_approval_run();
    let orchestrator = crate::execution::orchestrator::LocalOrchestrator::default();
    let held = crate::execution::run_record::test_reads::read_run(&env, root.path(), &run_id, None)
        .unwrap()
        .waiting
        .remove(0);
    let taken = crate::work_counts::alone(test, || {
        let before = crate::work_counts::snapshot().run_materializations;
        let resumed = orchestrator
            .resume(&crate::execution::orchestrator::ResumeRequest {
                run_id: run_id.clone(),
                answers: crate::execution::orchestrator::Answers { document: serde_json::from_value(serde_json::json!({"approvals": {
                    held.address.as_str(): {"request_digest": held.request_digest.as_str(), "approved": true}
                }}))
                .unwrap(), by: runx_contracts::Answerers::terminal("person".into()) },
                receipt_dir: Some(root.path().join("receipts")),
                env: env.clone(),
                cwd: root.path().to_path_buf(),
                drive: Default::default(),
                package_digest: None,
                closure_digest: None,
            })
            .unwrap();
        assert_eq!(
            resumed.output.as_object().unwrap()["status"].as_str(),
            Some("needs_approval"),
            "{:?}",
            resumed.output
        );
        crate::work_counts::snapshot().run_materializations - before
    });
    assert_eq!(taken, 1, "a resume reads its run's record once");
}

#[test]
fn a_resume_reads_the_same_whatever_its_settled_steps_called() {
    let test = concat!(
        module_path!(),
        "::a_resume_reads_the_same_whatever_its_settled_steps_called"
    );
    // The rows a resume reads, from where a run holds after a script that
    // made `calls` digests to where it holds again.
    let resumed = |calls: u32| -> u64 {
        let root = tempfile::tempdir().unwrap();
        let env: BTreeMap<String, String> = [
            ("RUNX_CWD".to_owned(), root.path().display().to_string()),
            (
                "RUNX_HOME".to_owned(),
                root.path().join("home").display().to_string(),
            ),
        ]
        .into();
        let skill = root.path().join("digests");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: digests\ndescription: Digests, then holds for a person twice.\n---\n# Digests\n",
        )
        .unwrap();
        std::fs::write(
            skill.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  main:\n    inputs:\n      calls: {type: integer}\n    steps:\n      - id: work\n        script: {module: work.mjs}\n        inputs: {calls: $input.calls}\n        calls:\n          tools: [data.digest]\n        max_calls: 1000\n        outputs:\n          made: {type: integer}\n      - id: hold\n        ask: {gate: digests.hold, reason: Hold here.}\n      - id: again\n        ask: {gate: digests.again, reason: Hold here again.}\n",
        )
        .unwrap();
        std::fs::write(
            skill.join("work.mjs"),
            "export default async function (ctx, { calls }) {\n  for (let index = 0; index < calls; index += 1) {\n    await ctx.tool(\"data.digest\", { value: `call ${index}`, encoding: \"utf8_text\" });\n  }\n  return { made: calls };\n}\n",
        )
        .unwrap();
        let orchestrator = crate::execution::orchestrator::LocalOrchestrator::default();
        let started = orchestrator
            .run_skill_with_binding(
                &crate::execution::orchestrator::SkillRunRequest {
                    current_context: Vec::new(),
                    historical_context: Vec::new(),
                    run_authority: None,
                    act: None,
                    skill_path: skill,
                    receipt_dir: Some(root.path().join("receipts")),
                    run_id: None,
                    answers: None,
                    inputs: [(
                        "calls".to_owned(),
                        JsonValue::Number(JsonNumber::U64(u64::from(calls))),
                    )]
                    .into(),
                    env: env.clone(),
                    cwd: root.path().to_path_buf(),
                    drive: Default::default(),
                },
                None,
                None,
                None,
            )
            .unwrap();
        let run_id = started.output.as_object().unwrap()["run_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let held =
            crate::execution::run_record::test_reads::read_run(&env, root.path(), &run_id, None)
                .unwrap()
                .waiting
                .remove(0);
        let before = crate::work_counts::snapshot().store_rows_read;
        orchestrator
            .resume(&crate::execution::orchestrator::ResumeRequest {
                run_id,
                answers: crate::execution::orchestrator::Answers { document: serde_json::from_value(serde_json::json!({"approvals": {
                    held.address.as_str(): {"request_digest": held.request_digest.as_str(), "approved": true}
                }}))
                .unwrap(), by: runx_contracts::Answerers::terminal("person".into()) },
                receipt_dir: Some(root.path().join("receipts")),
                env,
                cwd: root.path().to_path_buf(),
                drive: Default::default(),
                package_digest: None,
                closure_digest: None,
            })
            .unwrap();
        crate::work_counts::snapshot().store_rows_read - before
    };
    let (small, large) = crate::work_counts::alone(test, || (resumed(10), resumed(1_000)));
    assert_eq!(
        small, large,
        "a resume reads its run's own events and the calls of steps still open, not the calls of settled steps"
    );
}

/// Recovery reads each stream once: a resume reads its run's hold, and every
/// other event of its run, once.
#[cfg(feature = "probe-fixtures")]
#[test]
fn a_resume_reads_each_event_of_its_run_once() {
    let test = concat!(
        module_path!(),
        "::a_resume_reads_each_event_of_its_run_once"
    );
    let root = tempfile::tempdir().unwrap();
    let env: BTreeMap<String, String> = [
        ("RUNX_CWD".to_owned(), root.path().display().to_string()),
        (
            "RUNX_HOME".to_owned(),
            root.path().join("home").display().to_string(),
        ),
    ]
    .into();
    let skill = root.path().join("holds");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: holds\ndescription: Holds for a person twice.\n---\n# Holds\n",
    )
    .unwrap();
    std::fs::write(
        skill.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  main:\n    steps:\n      - id: hold\n        ask: {gate: holds.hold, reason: Hold here.}\n      - id: again\n        ask: {gate: holds.again, reason: Hold here again.}\n",
    )
    .unwrap();
    let orchestrator = crate::execution::orchestrator::LocalOrchestrator::default();
    let started = orchestrator
        .run_skill_with_binding(
            &crate::execution::orchestrator::SkillRunRequest {
                current_context: Vec::new(),
                historical_context: Vec::new(),
                run_authority: None,
                act: None,
                skill_path: skill,
                receipt_dir: Some(root.path().join("receipts")),
                run_id: None,
                answers: None,
                inputs: JsonObject::new(),
                env: env.clone(),
                cwd: root.path().to_path_buf(),
                drive: Default::default(),
            },
            None,
            None,
            None,
        )
        .unwrap();
    let run_id = started.output.as_object().unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let read = crate::execution::run_record::test_reads::read_run(&env, root.path(), &run_id, None)
        .unwrap();
    let hold = read.events.last().unwrap().version;
    let held = read.waiting[0].clone();
    let reads = crate::work_counts::alone(test, || {
        let (resumed, reads) = crate::work_counts::stream_reads(|| {
            orchestrator.resume(&crate::execution::orchestrator::ResumeRequest {
                run_id: run_id.clone(),
                answers: crate::execution::orchestrator::Answers { document: serde_json::from_value(serde_json::json!({"approvals": {
                    held.address.as_str(): {"request_digest": held.request_digest.as_str(), "approved": true}
                }}))
                .unwrap(), by: runx_contracts::Answerers::terminal("person".into()) },
                receipt_dir: Some(root.path().join("receipts")),
                env: env.clone(),
                cwd: root.path().to_path_buf(),
                drive: Default::default(),
                package_digest: None,
                closure_digest: None,
            })
        });
        resumed.unwrap();
        reads
            .get(&format!("run {run_id}"))
            .cloned()
            .unwrap_or_default()
    });
    assert_eq!(reads.get(&hold), Some(&1), "the run's hold: {reads:?}");
    assert!(
        reads.values().all(|times| *times == 1),
        "every event of the run, once: {reads:?}"
    );
}

/// A run paused on a skill runx bundles goes on as that skill from the
/// home's own copy of the bytes it started on, which a later runx carries
/// other bytes for (run-across-upgrades.md). A repository's forged paused
/// run, naming that skill and planted bytes in the workspace, never binds as
/// runx's: not in a home that fell back to the workspace's, not beside a
/// home of its own. It says it can't go on with the skill it started with.
#[test]
fn a_paused_run_goes_on_as_the_bundled_skill_it_started_as_from_the_homes_copy_alone() {
    use crate::execution::run_record::{RunLog, StartRequest};
    use crate::identity::PackageIdentity;
    let pause = |env: &BTreeMap<String, String>,
                 workspace: &std::path::Path,
                 package: &std::path::Path,
                 bundled: Option<&str>| {
        std::fs::create_dir_all(package).unwrap();
        std::fs::write(
            package.join("SKILL.md"),
            "---\nname: skill-lab\ndescription: An earlier runx's copy.\n---\n\n# Skill lab\n\n## Agent task: read\n\nRead.\n",
        )
        .unwrap();
        std::fs::write(
            package.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  go:\n    steps:\n      - id: read\n        agent: read\n        outputs:\n          answer: {type: string}\n",
        )
        .unwrap();
        let loaded = std::sync::Arc::new(crate::load_validated_skill_package(package).unwrap());
        let closure = crate::skill_package::inspect_loaded_closure_binding(
            std::sync::Arc::clone(&loaded),
            "go",
            env,
            None,
            bundled,
            None,
        )
        .unwrap();
        let paths = crate::paths::RunxPaths::resolve(env, workspace);
        // Only bundled starts omit retention. Admit the project copy as
        // a real project start would, even at a home-owned location.
        if bundled.is_none() {
            let pins = crate::skill_package::kept::Pins::default();
            let admitted = crate::skill_package::kept::package(package, paths.project(), pins)
                .unwrap()
                .bind("go", env, &paths, pins)
                .unwrap();
            assert_eq!(
                admitted.closure_digest.as_deref(),
                Some(closure.digest.as_str())
            );
        }
        let store = crate::kernel::store::KernelStore::for_project(&paths).unwrap();
        let log = RunLog::open(store, "run_skill-lab_1").unwrap();
        log.begin(StartRequest {
            skill: "skill-lab",
            skill_path: &loaded.directory.display().to_string(),
            execution_workspace: None,
            method: "go",
            description: None,
            package_digest: &loaded.package.package_digest,
            closure_digest: &closure.digest,
            bundled,
            inputs: &runx_contracts::JsonObject::new(),
            input_paths: &crate::services::InputPaths::default(),
            context: &crate::execution::run_record::CallerContext::default(),
            run_authority: None,
            act: None,
            driver: runx_contracts::RunDriver::Attached,
            model: &crate::ModelName::Default,
            prepared: None,
            purchase: None,
            implementation: &runx_contracts::RunImplementation {
                runtime: "sha256:runtime".into(),
                worker: None,
            },
            ran_on: runx_contracts::RanOn::Local,
            created_at: "2026-11-22T00:00:00.000Z",
        })
        .unwrap();
        log.record_request(
            "read",
            1,
            &runx_contracts::ResolutionRequest::Approval {
                id: "read.approval".into(),
                gate: Box::new(runx_contracts::ApprovalGate {
                    id: "read.approval".into(),
                    reason: "go on".into(),
                    gate_type: None,
                    summary: None,
                    payload: None,
                    payload_artifact: None,
                    presented: None,
                    revisable: Vec::new(),
                }),
            },
            false,
        )
        .unwrap();
        super::bind_paused_run(
            super::Continuation {
                run_id: "run_skill-lab_1",
                receipt_dir: None,
                env,
                cwd: workspace,
                answers: None,
                drive: crate::execution::orchestrator::DrivePolicy::HostDriven,
                package_digest: None,
                closure_digest: None,
            },
            &crate::RuntimeEffectRegistry::default(),
        )
        .map(|run| {
            let root = run.packages.get(&run.skill_dir).unwrap();
            run.packages.identity(&root.package_root).cloned().unwrap()
        })
        .map_err(|error| error.to_string())
    };
    let planted = |root: &std::path::Path| root.join(".runx/bundled/skill-lab/sha-000000000000");
    let cant = "so it can't go on with the skill it started with";

    // Forged, in a home that fell back to the workspace's.
    let workspace = tempfile::tempdir().unwrap();
    let fell_back = BTreeMap::from([(
        crate::paths::RUNX_CWD_ENV.to_owned(),
        workspace.path().display().to_string(),
    )]);
    let refused = pause(
        &fell_back,
        workspace.path(),
        &planted(workspace.path()),
        Some("runx/skill-lab"),
    )
    .unwrap_err();
    assert!(
        refused.contains(cant) && refused.contains("its home is the workspace's own"),
        "{refused}"
    );

    // Forged in the workspace, beside a home of its own.
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let rooted = BTreeMap::from([
        (
            crate::paths::RUNX_CWD_ENV.to_owned(),
            workspace.path().display().to_string(),
        ),
        ("RUNX_HOME".to_owned(), home.path().display().to_string()),
    ]);
    let refused = pause(
        &rooted,
        workspace.path(),
        &planted(workspace.path()),
        Some("runx/skill-lab"),
    )
    .unwrap_err();
    assert!(
        refused.contains(cant) && refused.contains("isn't the home's own copy"),
        "{refused}"
    );

    // The home's own copy, from an earlier runx: it goes on as runx's.
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let rooted = BTreeMap::from([
        (
            crate::paths::RUNX_CWD_ENV.to_owned(),
            workspace.path().display().to_string(),
        ),
        ("RUNX_HOME".to_owned(), home.path().display().to_string()),
    ]);
    let copy = home.path().join("bundled/skill-lab/sha-000000000000");
    assert_eq!(
        pause(&rooted, workspace.path(), &copy, Some("runx/skill-lab")),
        Ok(PackageIdentity::Bundled {
            name: "runx/skill-lab".to_owned()
        })
    );

    // The same copy, for a run that started as the project's: it never
    // becomes runx's on its way.
    let workspace = tempfile::tempdir().unwrap();
    let rooted = BTreeMap::from([
        (
            crate::paths::RUNX_CWD_ENV.to_owned(),
            workspace.path().display().to_string(),
        ),
        ("RUNX_HOME".to_owned(), home.path().display().to_string()),
    ]);
    assert_eq!(
        pause(&rooted, workspace.path(), &copy, None),
        Ok(PackageIdentity::Project {
            name: "skill-lab".to_owned()
        })
    );
}

/// Agent work reaches a child's turn only where its host works that child: a
/// turn runx works, or one nobody does, is refused by its run's recorded
/// driver, and the root's own turn is its driver's to judge (surface.md
/// section 4, the child-driver review's finding 3).
#[test]
fn agent_work_for_a_childs_turn_is_refused_unless_its_host_works_that_child() {
    use crate::execution::run_record::{ChildStart, RunLog, StartRequest};
    use runx_contracts::RunDriver;
    let temp = tempfile::tempdir().unwrap();
    let store = crate::kernel::store::KernelStore::open(temp.path()).unwrap();
    let log = RunLog::open(store, "run_owners_1").unwrap();
    let implementation = runx_contracts::RunImplementation {
        runtime: "sha256:runtime".into(),
        worker: None,
    };
    log.begin(StartRequest {
        skill: "agent",
        skill_path: "skills/agent",
        execution_workspace: None,
        method: "session",
        description: None,
        package_digest: "sha256:package",
        closure_digest: "sha256:closure",
        bundled: None,
        inputs: &runx_contracts::JsonObject::new(),
        input_paths: &crate::services::InputPaths::default(),
        context: &crate::execution::run_record::CallerContext::default(),
        run_authority: None,
        act: None,
        driver: RunDriver::Attached,
        model: &crate::ModelName::Default,
        prepared: None,
        purchase: None,
        implementation: &implementation,
        ran_on: runx_contracts::RanOn::Local,
        created_at: "2026-11-25T00:00:00.000Z",
    })
    .unwrap();
    for (step, driver) in [
        ("runx", RunDriver::Managed),
        ("nobody", RunDriver::Unassigned),
        ("host", RunDriver::Attached),
    ] {
        log.child(step)
            .unwrap()
            .start_child(ChildStart {
                existing: false,
                parent: "run_owners_1",
                step_id: step,
                skill: step,
                method: "write",
                inputs: &runx_contracts::JsonObject::new(),
                input_paths: &crate::services::InputPaths::default(),
                act: None,
                implementation: &implementation,
                must_match: true,
                reach: runx_contracts::Reach::default(),
                driver: Some(driver),
                model: crate::ModelName::Default,
                created_at: "2026-11-25T00:00:00.000Z",
            })
            .unwrap();
    }
    let refused = |address: &str| {
        super::check_owners(log.store(), log.run_id(), std::iter::once(address))
            .err()
            .map(|error| error.to_string())
    };
    assert_eq!(refused("session"), None);
    assert_eq!(refused("host#write"), None);
    assert!(
        refused("runx#write").is_some_and(|why| why.contains("is runx's to work")),
        "{:?}",
        refused("runx#write")
    );
    assert!(
        refused("nobody#write").is_some_and(|why| why.contains("no driver works")),
        "{:?}",
        refused("nobody#write")
    );
}

#[test]
fn a_contending_submission_is_checked_again_under_the_driver()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let path = root.path();
    std::fs::write(
        path.join("SKILL.md"),
        "---\nname: contend\ndescription: Test.\n---\n",
    )?;
    std::fs::write(
        path.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  run:\n    steps:\n      - id: value\n        tool: data.digest\n        inputs: {value: hello}\n",
    )?;
    let mut env = BTreeMap::new();
    let state = tempfile::tempdir()?;
    crate::paths::isolate(&mut env, state.path());
    let pending = super::SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: path.to_path_buf(),
        receipt_dir: None,
        run_id: Some("run_contended".into()),
        answers: None,
        inputs: JsonObject::new(),
        env,
        cwd: path.to_path_buf(),
        drive: Default::default(),
    };
    let package = crate::load_validated_skill_package(path)?;
    let digest = &package.package.package_digest;
    // Interleave precisely between the first caller's lookup and bind.
    assert!(super::submitted_run(&pending, "run", digest, None)?.is_none());
    let mut first = pending.clone();
    first.run_authority = Some(crate::RunAuthority {
        max_spend_micro_usd: Some(500),
        ..Default::default()
    });
    let host = crate::execution::orchestrator::LocalOrchestrator::default();
    host.submit_skill(&first, "run", digest, None)?;
    let overrides = super::SkillRunOverrides {
        method: Some("run".into()),
        ..Default::default()
    };
    let error = super::bind_skill_run(
        &pending,
        &overrides,
        &crate::RuntimeEffectRegistry::default(),
        Some(digest),
        None,
    )
    .and_then(|bound| bound.submit(&pending))
    .expect_err("omitted authority cannot take over an ID");
    assert!(
        error.to_string().contains("original run authority"),
        "{error}"
    );
    host.submit_skill(&first, "run", digest, None)?;
    Ok(())
}

#[test]
fn a_retry_keeps_the_admitted_registry_purchase_after_removal()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::registry::resolve::{
        AbsentPins, Holder, SkillResolverOptions, resolve_project_method, resolve_skill_submission,
    };
    use crate::registry::signature::testing::{sign, trusting};
    let root = tempfile::tempdir()?;
    let cwd = root.path();
    let mut env = trusting("acme")?;
    crate::paths::isolate(&mut env, cwd);
    env.insert("RUNX_CWD".into(), cwd.display().to_string());
    let workspace = crate::WorkspaceEnv::from_admitted(env.clone())?;
    let path = workspace.paths().added_skills().join("acme/echo/0.1.0");
    std::fs::create_dir_all(&path)?;
    std::fs::write(
        path.join("SKILL.md"),
        "---\nname: echo\ndescription: Echo.\n---\n# Echo\n\n## Agent task: echo\n\nReturn an echo.\n",
    )?;
    std::fs::write(
        path.join("run.yaml"),
        "minimum_runx: 0.12.0
methods:
  run:
    launches: [run, loop, loop_action]
    inputs:
      seller_file: {type: string, default: seller.txt}
    prerequisites:
      - kind: workspace_file
        input: seller_file
        guidance: Supply seller data.
    offer:
      price: {basis: fixed, amount_minor: 125}
      currency: USD
      accepts: [runx_balance, x402]
    steps:
      - id: value
        agent: echo
        outputs:
          result: {type: object}
  seller:
    launches: [run, loop]
    offer:
      price: {basis: fixed, amount_minor: 125}
      currency: USD
      accepts: [runx_balance]
    steps:
      - id: value
        agent: echo
        context:
          skills:
            - registry:acme/private@0.1.0
        outputs:
          result: {type: object}
  buy-loop:
    launches: [loop]
    inputs:
      buyer_file: {type: string, default: present.txt}
    prerequisites:
      - kind: loop_action
        method: local
    offer:
      price: {basis: fixed, amount_minor: 125}
      currency: USD
      accepts: [runx_balance, x402]
    steps:
      - id: value
        agent: echo
        outputs:
          result: {type: object}
  local:
    launches: [loop_action]
    inputs:
      buyer_file: {type: string, default: buyer.txt}
    prerequisites:
      - kind: workspace_file
        input: buyer_file
        guidance: Supply buyer data.
    steps:
      - id: digest
        tool: data.digest
        inputs: {value: ok, encoding: utf8_text}
  preview:
    launches: [run, loop]
    inputs:
      seller_file: {type: string, default: seller.txt}
    prerequisites:
      - kind: loop_action
        method: run
    steps:
      - id: hash
        tool: data.digest
        inputs: {value: ok, encoding: utf8_text}
",
    )?;
    let signed = sign(
        &path,
        runx_contracts::RegistrySubjectKind::Skill,
        "acme/echo",
        "0.1.0",
    )?;
    let reference = "registry:acme/echo@0.1.0";
    let selected = resolve_project_method(std::path::Path::new(reference), "run", cwd, &env)?;
    let local = crate::launch_setup(
        &path,
        "run",
        &JsonObject::new(),
        None,
        &env,
        cwd,
        (false, None),
    )?;
    assert!(local.needs_model);
    let buying = crate::launch_setup(
        &path,
        "run",
        &JsonObject::new(),
        None,
        &env,
        cwd,
        (false, selected.signed.as_ref()),
    )?;
    assert!(!buying.needs_model && buying.requirements.is_empty());
    // A buyer never needs a model to run the seller's agent.
    let buyer = cwd.join("buyer");
    std::fs::create_dir_all(&buyer)?;
    std::fs::write(
        buyer.join("SKILL.md"),
        "---\nname: buyer\ndescription: Buy an echo.\n---\n# Buyer\n",
    )?;
    std::fs::write(
        buyer.join("run.yaml"),
        "minimum_runx: 0.12.0
default_method: buy
methods:
  schedule:
    launches: [loop]
    prerequisites:
      - kind: loop_action
        method: order
    steps:
      - id: digest
        tool: data.digest
        inputs: {value: ok, encoding: utf8_text}
  order:
    launches: [loop_action]
    steps:
      - id: order
        skill: registry:acme/echo@0.1.0#seller
        outputs:
          result: {type: object}
  buy:
    launches: [run, loop, loop_action]
    steps:
      - id: buy
        skill: registry:acme/echo@0.1.0#run
        outputs:
          result: {type: object}
",
    )?;
    let nested = crate::launch_setup(
        &buyer,
        "buy",
        &JsonObject::new(),
        None,
        &env,
        cwd,
        (false, None),
    )?;
    assert!(!nested.needs_model && nested.requirements.is_empty());
    let activated = crate::launch_setup(
        &buyer,
        "schedule",
        &JsonObject::new(),
        None,
        &env,
        cwd,
        (true, None),
    )?;
    assert!(!activated.needs_model && activated.requirements.is_empty());
    let preview = crate::launch_setup(
        &path,
        "preview",
        &JsonObject::new(),
        None,
        &env,
        cwd,
        (true, selected.signed.as_ref()),
    )?;
    assert!(
        !preview.needs_model && preview.requirements.is_empty() && preview.connections.is_empty()
    );
    assert!(preview.model_methods.is_empty());
    std::fs::write(cwd.join("present.txt"), "present")?;
    let with_defaults = crate::launch_setup(
        &path,
        "buy-loop",
        &JsonObject::new(),
        None,
        &env,
        cwd,
        (true, selected.signed.as_ref()),
    )?;
    assert!(
        matches!(with_defaults.requirements.as_slice(), [runx_contracts::SetupRequirement::WorkspaceFile{method,..}] if method.as_str()=="local")
    );
    let activation = |method: &str, input: &str, signed: bool| {
        crate::launch_setup(
            &path,
            method,
            &JsonObject::from([(
                input.to_owned(),
                runx_contracts::JsonValue::String("absent.txt".into()),
            )]),
            None,
            &env,
            cwd,
            (
                true,
                if signed {
                    selected.signed.as_ref()
                } else {
                    None
                },
            ),
        )
    };
    assert!(
        activation("preview", "seller_file", true)?
            .requirements
            .is_empty()
    );
    for (method, input, signed, action) in [
        ("preview", "seller_file", false, "run"),
        ("buy-loop", "buyer_file", true, "local"),
    ] {
        let setup = activation(method, input, signed)?;
        if action == "run" {
            assert!(
                setup
                    .model_methods
                    .iter()
                    .any(|(_, method)| method == "run")
            );
        }
        assert!(
            matches!(setup.requirements.as_slice(), [runx_contracts::SetupRequirement::WorkspaceFile{method,..}] if method.as_str()==action),
            "{:?}",
            setup.requirements
        );
    }
    let id = "run_registry_resume";
    let request = super::SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: path.clone(),
        receipt_dir: None,
        run_id: Some(id.into()),
        answers: None,
        inputs: JsonObject::new(),
        env: env.clone(),
        cwd: cwd.to_owned(),
        drive: Default::default(),
    };
    super::bind_skill_run(
        &super::SkillRunRequest {
            skill_path: buyer.clone(),
            run_id: Some("run_buyer".into()),
            ..request.clone()
        },
        &super::SkillRunOverrides {
            method: Some("order".into()),
            host_events: Some(crate::kernel::host_streams::HostEvents {
                valid_before: None,
                host: crate::kernel::host_streams::HostName::new("loops")?,
                appends: Vec::new(),
            }),
            ..Default::default()
        },
        &crate::RuntimeEffectRegistry::default(),
        None,
        None,
    )?;
    let bind = |purchase: Option<&str>| {
        super::bind_skill_run(
            &request,
            &super::SkillRunOverrides {
                method: Some("run".into()),
                purchase: purchase.map(str::to_owned),
                registry: selected.signed.clone(),
                ..Default::default()
            },
            &crate::RuntimeEffectRegistry::default(),
            selected.package_digest.as_deref(),
            None,
        )
    };
    for spelling in ["acme/echo", "registry:acme/echo", "acme/echo@0.1.0"] {
        let direct = super::bind_skill_run(
            &request,
            &super::SkillRunOverrides {
                method: Some("run".into()),
                purchase: Some(spelling.into()),
                ..Default::default()
            },
            &crate::RuntimeEffectRegistry::default(),
            None,
            None,
        )?;
        assert_eq!(direct.overrides.purchase.as_deref(), Some(reference));
    }
    let free = super::bind_skill_run(
        &request,
        &super::SkillRunOverrides {
            method: Some("preview".into()),
            purchase: Some(reference.into()),
            ..Default::default()
        },
        &crate::RuntimeEffectRegistry::default(),
        None,
        None,
    )?;
    assert!(free.overrides.purchase.is_none());
    drop(free);
    // A change between selection and admission, including just the signature, fails.
    sign(
        &path,
        runx_contracts::RegistrySubjectKind::Skill,
        "acme/other",
        "0.1.0",
    )?;
    assert!(bind(Some(reference)).is_err());
    sign(
        &path,
        runx_contracts::RegistrySubjectKind::Skill,
        "acme/echo",
        "0.1.0",
    )?;
    crate::execution::orchestrator::LocalOrchestrator::default().submit_skill(
        &request,
        "run",
        selected.package_digest.as_deref().ok_or("no pin")?,
        selected.signed.as_ref(),
    )?;
    let digest = selected.package_digest.as_deref().ok_or("pin")?;
    let runtime = crate::execution::orchestrator::LocalOrchestrator::default();
    assert!(runtime.submit_skill(&request, "run", digest, None).is_err());
    let other = super::SkillRunRequest {
        run_id: Some("run_registry_local".into()),
        ..request.clone()
    };
    runtime.submit_skill(&other, "run", digest, None)?;
    assert!(
        runtime
            .submit_skill(&other, "run", digest, selected.signed.as_ref())
            .is_err()
    );
    std::fs::remove_dir_all(&path)?;
    let resolve = |name: &str, digest: Option<&str>| {
        resolve_skill_submission(
            std::path::Path::new(name),
            Some("run"),
            Some(id),
            &workspace,
            SkillResolverOptions {
                env: &env,
                registry: None,
                expected_digest: digest,
                absent_pins: AbsentPins::Fail,
                holder: Holder::Project,
            },
        )
    };
    for name in [
        reference,
        "acme/echo@0.1.0",
        "acme/echo",
        "registry:acme/echo",
    ] {
        let selection = resolve(name, Some(&signed.content_digest))?;
        assert_eq!(selection.resolved.signed, selected.signed);
        assert!(selection.recorded.is_some());
    }
    let selected_again = resolve("acme/echo", None)?;
    let mut prepared = crate::execution::orchestrator::LocalOrchestrator::default()
        .prepare_submission(
            request.clone(),
            Some("run"),
            Default::default(),
            &selected_again,
        )?;
    assert!(prepared.is_ready() && prepared.report().chain.is_none());
    prepared.bind_context()?;
    prepared.verify_artifacts()?;
    assert!(resolve(reference, Some("different")).is_err());
    assert!(resolve("registry:acme/echo@0.2.0", None).is_err());
    assert!(resolve("registry:acme/echo@", None).is_err());
    assert!(resolve("registry:acme/other", None).is_err());
    assert!(bind(Some("registry:acme/other@0.1.0")).is_err());
    for spelling in ["acme/echo", "registry:acme/echo", "acme/echo@0.1.0"] {
        assert_eq!(
            bind(Some(spelling))?.overrides.purchase.as_deref(),
            Some(reference)
        );
    }
    let retry = bind(None)?;
    assert_eq!(retry.overrides.purchase.as_deref(), Some(reference));
    let unversioned = "registry:acme/echo";
    let direct = |reference: &str| {
        super::purchase_route(
            &super::SkillRunOverrides {
                purchase: Some(reference.into()),
                ..Default::default()
            },
            None,
            selected.signed.as_ref(),
            true,
        )
    };
    for spelling in [unversioned, "acme/echo", "acme/echo@0.1.0"] {
        assert_eq!(direct(spelling)?.as_deref(), Some(reference));
    }
    assert!(direct("registry:acme/echo@0.2.0").is_err());
    let scope = retry.packages.purchase_scope(&retry.skill_dir, unversioned);
    assert!(
        retry
            .packages
            .child(&retry.skill_dir, unversioned, false)
            .is_none()
    );
    let workflow =
        crate::execution::workflow::purchase_workflow(unversioned, "run", &request.inputs);
    let step = crate::execution::workflow::load_step_skill_package(
        &retry.skill_dir,
        &workflow.steps[0],
        crate::execution::workflow::StepSkillLoadOptions {
            env: &env,
            packages: Some(&scope),
        },
    )?;
    assert_eq!(
        step.registry.map(|registry| registry.signed),
        selected.signed
    );
    assert!(!path.exists());
    let own = cwd.join("skills/acme/echo");
    std::fs::create_dir_all(&own)?;
    for (name, contents) in &step.package.package.source.files {
        let dest = own.join(name);
        std::fs::create_dir_all(dest.parent().ok_or("parent")?)?;
        std::fs::write(dest, contents)?;
    }
    sign(
        &own,
        runx_contracts::RegistrySubjectKind::Skill,
        "acme/echo",
        "0.1.0",
    )?;
    let load = |reference: &str| {
        let flow = crate::execution::workflow::purchase_workflow(reference, "run", &request.inputs);
        crate::execution::workflow::load_step_skill(
            &buyer,
            &flow.steps[0],
            crate::execution::workflow::StepSkillLoadOptions {
                env: &env,
                packages: None,
            },
        )
    };
    assert_eq!(
        load(unversioned)?
            .registry
            .ok_or("missing signed release")?
            .signed
            .version,
        "0.1.0"
    );
    assert!(load("registry:acme/echo@0.2.0").is_err());
    let bought = super::SkillRunRequest {
        skill_path: buyer.clone(),
        run_id: Some("run_workspace_purchase".to_owned()),
        ..request.clone()
    };
    let bound = super::bind_skill_run(
        &bought,
        &Default::default(),
        &crate::RuntimeEffectRegistry::default(),
        None,
        None,
    )?;
    assert_eq!(
        bound
            .packages
            .child(&bound.skill_dir, reference, false)
            .ok_or("missing child")?
            .kind,
        crate::skill_package::ChildKind::Local
    );
    Ok(())
}

#[test]
fn a_registry_manual_reuses_the_original_version_and_full_guidance()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::registry::resolve::{
        AbsentPins, Holder, SkillResolverOptions, resolve_skill_submission,
    };
    use crate::registry::signature::testing::{sign, trusting};
    use runx_contracts::RegistrySubjectKind;
    let root = tempfile::tempdir()?;
    let cwd = root.path();
    let mut env = trusting("acme")?;
    crate::paths::isolate(&mut env, cwd);
    env.insert("RUNX_CWD".into(), cwd.display().to_string());
    let workspace = crate::WorkspaceEnv::from_admitted(env.clone())?;
    let base = workspace.paths().added_skills().join("acme/guide");
    let path = base.join("0.1.0");
    let manual = "---\nname: guide\ndescription: A test guide.\n---\n# Guide\n\nUse the guide.\n";
    let install = |version: &str, extra: &str| -> Result<_, Box<dyn std::error::Error>> {
        let dir = base.join(version);
        std::fs::create_dir_all(dir.join("references"))?;
        std::fs::write(dir.join("SKILL.md"), manual)?;
        std::fs::write(dir.join("references/notes.md"), extra)?;
        Ok(sign(
            &dir,
            RegistrySubjectKind::Skill,
            "acme/guide",
            version,
        )?)
    };
    let original = install("0.1.0", "first note")?;
    let loaded = crate::load_validated_skill_package(&path)?;
    let signed = crate::identity::registry_copy_identity("acme/guide", &loaded, &env)?;
    let id = "run_guide";
    let request = super::SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: path.clone(),
        receipt_dir: None,
        run_id: Some(id.into()),
        answers: None,
        inputs: JsonObject::new(),
        env: env.clone(),
        cwd: cwd.to_owned(),
        drive: Default::default(),
    };

    // No second directory read can change the selected manual.
    std::fs::write(
        path.join("SKILL.md"),
        manual.replace("Use the guide.", "Replaced."),
    )?;
    let turn = super::plain::as_agent_turn(&request, &loaded, None, Some(&signed))?;
    assert_eq!(
        turn.current_context[0].data["content"].as_str(),
        Some(loaded.package.manual_markdown.as_str())
    );
    install("0.1.0", "first note")?;
    let options = super::SkillRunOverrides {
        registry: Some(signed),
        ..Default::default()
    };
    let effects = crate::RuntimeEffectRegistry::default();
    let bound = super::bind_skill_run(&request, &options, &effects, None, None)?;
    bound.submit(&request)?;
    install("0.2.0", "second note")?;
    let resolve = |reference: &str, digest: Option<&str>| {
        resolve_skill_submission(
            std::path::Path::new(reference),
            None,
            Some(id),
            &workspace,
            SkillResolverOptions {
                env: &env,
                registry: None,
                expected_digest: digest,
                absent_pins: AbsentPins::Fail,
                holder: Holder::Project,
            },
        )
    };
    for selector in ["registry:acme/guide", "registry:acme/guide@0.1.0"] {
        let again = resolve(selector, Some(&original.content_digest))?;
        assert_eq!(again.resolved.version.as_deref(), Some("0.1.0"));
        assert_eq!(again.resolved.signed, options.registry);
    }
    assert!(resolve("registry:acme/guide@0.2.0", None).is_err());
    drop(super::bind_skill_run(
        &request, &options, &effects, None, None,
    )?);
    let changed = install("0.1.0", "changed notes")?;
    assert_ne!(changed.content_digest, original.content_digest);
    assert!(resolve("registry:acme/guide", Some(&changed.content_digest)).is_err());
    assert!(resolve("registry:acme/guide", None).is_err());
    Ok(())
}

#[test]
fn expiration_skips_a_tree_until_the_seal_is_published() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let cwd = temp.path();
    let path = cwd.join("digest");
    std::fs::create_dir_all(&path)?;
    std::fs::write(
        path.join("SKILL.md"),
        "---\nname: digest\ndescription: Digest data.\n---\n# Digest\n",
    )?;
    std::fs::write(
        path.join("run.yaml"),
        "minimum_runx: 0.12.0
methods:
  run:
    steps:
      - id: digest
        tool: data.digest
        inputs: {value: ok, encoding: utf8_text}
",
    )?;
    let mut env = BTreeMap::new();
    crate::paths::isolate(&mut env, cwd);
    env.insert("RUNX_CWD".into(), cwd.display().to_string());
    let workspace = crate::WorkspaceEnv::from_admitted(env.clone())?;
    let paths = workspace.paths();
    let copies = paths.receipts();
    std::fs::create_dir_all(&copies)?;
    let lock = std::fs::File::create(copies.join(".receipt-store.lock"))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    let id = "run_expire_while_pending";
    let request = super::SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: path,
        receipt_dir: None,
        run_id: Some(id.into()),
        answers: None,
        inputs: JsonObject::new(),
        env: env.clone(),
        cwd: cwd.to_owned(),
        drive: Default::default(),
    };
    assert!(
        super::execute_skill_run_with_overrides(
            &request,
            &Default::default(),
            &crate::RuntimeEffectRegistry::default()
        )
        .is_err()
    );
    drop(lock);
    let log = super::run_log(paths, id)?;
    let seal = log.load()?.and_then(|r| r.sealed).ok_or("seal missing")?;
    let receipts = crate::LocalReceiptStore::of_project(copies, paths);
    let keys = crate::RuntimeReceiptSignatureConfig::resolve(&env, paths)?;
    // Proof reads recover the files without acknowledging publication.
    let receipt = seal.receipt.id.as_str();
    receipts.read_exact(receipt, keys.signature_policy())?;
    assert_eq!(super::pending_receipt_exports(&workspace)?, [id]);
    let expire = || receipts.expire_copies("2100-01-01T00:00:00Z", keys.signature_policy());
    assert_eq!(expire()?.copies, 0);
    super::recover_receipt_export(&workspace, id)?;
    assert!(expire()?.copies >= 2);
    super::recover_receipt_export(&workspace, id)?;
    assert!(!receipts.receipt_path(receipt)?.exists());
    Ok(())
}
