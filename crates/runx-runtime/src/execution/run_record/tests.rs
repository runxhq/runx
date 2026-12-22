#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use runx_contracts::{ApprovalGate, JsonObject, JsonValue, ResolutionRequest};
use runx_core::state_machine::StepAdmissionWitness;

use super::*;
use crate::adapter::InvocationOutput;
use crate::execution::engine::StepRun;
use crate::receipts::{RunScope, RuntimeReceiptSignatureConfig, step_receipt, workflow_receipt};

use super::test_reads::{list_runs, read_run, run_judged, run_standing};

fn signature() -> RuntimeReceiptSignatureConfig {
    RuntimeReceiptSignatureConfig::fixture().expect("fixture signer")
}

fn store() -> (tempfile::TempDir, Arc<KernelStore>) {
    let root = tempfile::tempdir().expect("tempdir");
    let store = KernelStore::open(root.path()).expect("open");
    (root, store)
}

fn implementation() -> runx_contracts::RunImplementation {
    runx_contracts::RunImplementation {
        runtime: "sha256:runtime".into(),
        worker: Some("sha256:worker".into()),
    }
}

fn start(log: &RunLog, inputs: &JsonObject) {
    start_waiting(log, inputs, None);
}

/// Start the run, waiting on `setup` before it executes when there is one.
fn start_waiting(log: &RunLog, inputs: &JsonObject, setup: Option<&JsonValue>) {
    log.begin_submission(
        StartRequest {
            skill: "triage",
            skill_path: "skills/triage",
            execution_workspace: None,
            method: "default",
            description: None,
            package_digest: "sha256:package",
            closure_digest: "sha256:closure",
            bundled: None,
            inputs,
            input_paths: &crate::services::InputPaths::default(),
            context: &CallerContext::default(),
            run_authority: None,
            act: None,
            driver: RunDriver::Attached,
            model: &crate::ModelName::Default,
            prepared: None,
            purchase: None,
            implementation: &implementation(),
            ran_on: runx_contracts::RanOn::Local,
            created_at: "2026-10-09T00:00:00.000Z",
        },
        None,
        setup,
        &Default::default(),
    )
    .expect("begin");
}

fn waiting_ids(store: &KernelStore, run_id: &str) -> Vec<String> {
    waiting_requests(store, run_id)
        .unwrap()
        .into_iter()
        .map(|request| request.id)
        .collect()
}

fn step(run_id: &str, step_id: &str) -> StepRun {
    let output = InvocationOutput::runtime_success(
        JsonValue::Object(JsonObject::from([(
            "verdict".to_owned(),
            JsonValue::String("ok".to_owned()),
        )])),
        0,
    );
    let claim = output.value.as_object().cloned().expect("object");
    let receipt = step_receipt(
        RunScope {
            run_id,
            workflow_name: "triage",
        },
        step_id,
        1,
        &output,
        &claim,
        "2026-10-09T00:00:00.000Z",
        signature().signature_policy(),
    )
    .expect("receipt");
    StepRun {
        step_id: step_id.to_owned(),
        attempt: 1,
        skill: step_id.to_owned(),
        method: None,
        contract: claim,
        artifact_outputs: Default::default(),
        ephemeral_contract: Default::default(),
        outcome: output.into(),
        usage: None,
        admission_witness: StepAdmissionWitness::local_runtime(step_id, receipt.id.as_str()),
        receipt,
        nested_receipts: Vec::new(),
        recorded_nested: Vec::new(),
        refusal: None,
        declined: None,
        failure: None,
        settlement: None,
        labels: runx_contracts::ArtifactLabels::CONFIGURED_MODEL,
        input_digest: None,
        operation_read_identity: None,
    }
}

/// The act an agent step asks for: what opens its turn.
fn turn(id: &str) -> ResolutionRequest {
    let envelope = runx_contracts::AgentContextEnvelope {
        run_id: "run_turn_1".into(),
        step_id: Some("answer".into()),
        skill: "turn-demo".into(),
        act: None,
        instructions_digest: "sha256:instructions".into(),
        instructions: "Answer.".into(),
        inputs: JsonObject::new(),
        requirements: runx_contracts::AgentExecutionRequirements {
            environment: Vec::new(),
            execution_boundary: runx_contracts::ExecutionBoundaryObservation {
                kind: runx_contracts::ExecutionBoundaryKind::RemoteProvider,
            },
        },
        current_context: Vec::new(),
        historical_context: Vec::new(),
        provenance: Vec::new(),
        context: None,
        voice_profile: None,
        execution_location: None,
        output: None,
        output_schema: None,
        trust_boundary: "runtime-governed".into(),
    };
    ResolutionRequest::Turn {
        id: id.into(),
        invocation: Box::new(runx_contracts::TurnInvocation {
            id: id.into(),
            task: "answer".into(),
            envelope,
            allowance: Default::default(),
            requires: Default::default(),
            context_kinds: Default::default(),
        }),
    }
}

fn approval(id: &str) -> ResolutionRequest {
    ResolutionRequest::Approval {
        id: id.into(),
        gate: Box::new(ApprovalGate {
            id: id.into(),
            reason: "approve the send".into(),
            gate_type: None,
            summary: None,
            payload: None,
            payload_artifact: None,
            presented: None,
            revisable: Vec::new(),
        }),
    }
}

#[test]
fn a_standing_decision_interrupted_before_its_grant_recovers_only_that_wait() {
    let (_root, store) = store();
    let id = "run_interrupted";
    let log = RunLog::open(Arc::clone(&store), id).unwrap();
    start(&log, &JsonObject::new());
    let mut request = approval("send.approval");
    if let ResolutionRequest::Approval { gate, .. } = &mut request {
        gate.gate_type = Some(crate::kernel::admission::WRITE_GATE.into());
        gate.summary = Some(
            serde_json::from_value(serde_json::json!({"provider":"test","operation":"send"}))
                .unwrap(),
        );
    }
    log.record_request("send", 1, &request, false).unwrap();
    let by = runx_contracts::Actor::person_at_terminal("person".into());
    let rule: Vec<StandingApproval> =
        serde_json::from_value(serde_json::json!([{"operations":{"names":["test/send"]}}]))
            .unwrap();
    let pending = || crate::execution::skill_front::answers_waiting(&store, id).unwrap();
    assert!(pending().is_empty());
    // A legacy Standing commit with no individual grant.
    log.admit(0, Some((&rule, &by)), &[]).unwrap();
    assert!(pending().contains("send.approval"));
    log.admit(0, Some((&[], &by)), &[]).unwrap();
    assert!(pending().is_empty());
    log.admit(0, Some((&rule, &by)), &[]).unwrap();
    log.record_request("send", 2, &request, false).unwrap();
    assert!(pending().is_empty());
}

#[test]
fn a_run_replays_its_steps_suspension_and_answers() {
    let (_root, store) = store();
    let log = RunLog::open(Arc::clone(&store), "run_triage_1").unwrap();
    let inputs = JsonObject::from([("issue".to_owned(), JsonValue::String("42".to_owned()))]);
    start(&log, &inputs);
    log.record_step(&step("run_triage_1", "read"), &[]).unwrap();
    log.record_skipped(vec!["notify".to_owned()]).unwrap();
    log.record_request("send", 1, &approval("send.approval"), false)
        .unwrap();

    let record = log.load().unwrap().unwrap();
    assert_eq!(record.inputs, inputs);
    assert_eq!(record.facts.len(), 2);
    let Some(Suspension { step_id, hold, .. }) = &record.suspension else {
        panic!("the run is suspended");
    };
    assert_eq!(step_id, "send");
    let Hold::Request(request) = hold else {
        panic!("the step waits on its own request");
    };
    assert_eq!(request.id, "send.approval");
    assert_eq!(
        request.digest,
        request_digest(&approval("send.approval")).unwrap()
    );
    assert_eq!(waiting_ids(&store, "run_triage_1"), ["send.approval"]);

    // The step that consumes the answer records it; the run then no longer
    // waits on the host.
    log.record_step(
        &step("run_triage_1", "send"),
        &[Answer {
            request_id: "send.approval".to_owned(),
            request_digest: request.digest.clone(),
            value: JsonValue::Bool(true),
            by: runx_contracts::Actor::person_at_terminal("person".into()),
            input_digest: Some("sha256:asked".to_owned()),
            gate: Some("write".to_owned()),
        }],
    )
    .unwrap();
    let record = log.load().unwrap().unwrap();
    assert!(record.suspension.is_none());
    assert_eq!(record.answers.len(), 1);
    assert!(record.answers[0].by.is_person());
    assert_eq!(record.answers[0].request_digest, request.digest);
    assert_eq!(
        record.answers[0].input_digest.as_deref(),
        Some("sha256:asked")
    );
    assert_eq!(record.answers[0].gate.as_deref(), Some("write"));
    assert!(waiting_ids(&store, "run_triage_1").is_empty());
}

#[test]
fn a_replayed_step_knows_which_of_its_outputs_are_artifacts() {
    let (_root, store) = store();
    let log = RunLog::open(Arc::clone(&store), "run_triage_1").unwrap();
    start(&log, &JsonObject::new());
    let mut read = step("run_triage_1", "read");
    read.artifact_outputs = BTreeSet::from(["verdict".to_owned()]);
    log.record_step(&read, &[]).unwrap();

    let record = log.load().unwrap().unwrap();
    let Some(Replayed::Step(replayed)) = record.facts.first() else {
        panic!("the step replays");
    };
    assert_eq!(replayed.artifact_outputs, read.artifact_outputs);
}

#[test]
fn a_second_driver_of_the_same_run_is_refused() {
    let (_root, store) = store();
    let first = RunLog::open(Arc::clone(&store), "run_triage_2").unwrap();
    start(&first, &JsonObject::new());
    let second = RunLog::open(Arc::clone(&store), "run_triage_2").unwrap();
    first
        .record_step(&step("run_triage_2", "read"), &[])
        .unwrap();
    assert!(matches!(
        second.record_step(&step("run_triage_2", "read"), &[]),
        Err(RunRecordError::Contended { .. })
    ));
    assert!(matches!(
        RunLog::open(Arc::clone(&store), "run_triage_2")
            .unwrap()
            .begin(StartRequest {
                skill: "triage",
                skill_path: "skills/triage",
                execution_workspace: None,
                method: "default",
                description: None,
                package_digest: "sha256:package",
                closure_digest: "sha256:closure",
                bundled: None,
                inputs: &JsonObject::new(),
                input_paths: &crate::services::InputPaths::default(),
                context: &CallerContext::default(),
                run_authority: None,
                act: None,
                driver: RunDriver::Attached,
                model: &crate::ModelName::Default,
                prepared: None,
                purchase: None,
                implementation: &implementation(),
                ran_on: runx_contracts::RanOn::Local,
                created_at: "2026-10-09T00:00:00.000Z",
            }),
        Err(RunRecordError::Contended { .. })
    ));
}

#[test]
fn a_setup_choice_checked_before_another_landed_is_refused() {
    let (_root, store) = store();
    let digest = format!("sha256:{}", "a".repeat(64));
    let setup: JsonValue = serde_json::from_value(serde_json::json!({
        "kind": "setup",
        "id": "setup",
        "requirements": [{"kind": "connector", "readiness": {
            "requirement": "mail",
            "connector": "acme",
            "operation": "mail.send",
            "ready": false,
            "reasons": [],
            "setup": {
                "binding": {"connector": "acme", "manifest_digest": digest, "connector_digest": digest},
                "uses": ["default#send/mail"],
                "reason": "missing_instance",
                "scopes": [],
                "choices": [],
            },
        }}],
    }))
    .expect("json");
    setup
        .clone()
        .deserialize_into::<ResolutionRequest>()
        .expect("a setup request");
    let account = |account: &str| -> runx_contracts::admission::ConnectionSelection {
        serde_json::from_value(serde_json::json!({
            "instance_id": format!("acme.{account}"),
            "principal": "connect:acme",
            "account": account,
            "binding_digest": digest,
        }))
        .expect("a selection")
    };
    let uses: Vec<runx_contracts::schema::NonEmptyString> =
        serde_json::from_value(serde_json::json!(["default#send/mail"])).expect("uses");
    let log = RunLog::open(Arc::clone(&store), "run_setup").unwrap();
    start_waiting(&log, &JsonObject::new(), Some(&setup));
    let request = log.waiting().unwrap().remove(0).digest;

    // The person picks Ada's account here while another host takes Grace's.
    let checked = log
        .setup_binding(&request, &uses, &account("ada"))
        .unwrap()
        .expect("a binding to commit");
    RunLog::open(Arc::clone(&store), "run_setup")
        .unwrap()
        .bind_setup(&request, &uses, &account("grace"))
        .unwrap();
    // A later read moves this handle's version past Grace's binding, so the
    // commit must keep the version Ada's binding was checked against.
    log.waiting().unwrap();
    assert!(matches!(
        log.commit_binding(checked),
        Err(RunRecordError::Contended { .. })
    ));
    let again = log.bind_setup(&request, &uses, &account("ada"));
    assert!(
        matches!(&again, Err(RunRecordError::Invalid { reason, .. })
            if reason.contains("keep the account already selected")),
        "{again:?}"
    );
    assert_eq!(
        log.load().unwrap().unwrap().connections.get(&uses[0]),
        Some(&account("grace"))
    );
}

#[test]
fn a_sealed_run_holds_its_receipt_and_waits_on_nothing() {
    let (_root, store) = store();
    let log = RunLog::open(Arc::clone(&store), "run_triage_3").unwrap();
    start(&log, &JsonObject::new());
    let read = step("run_triage_3", "read");
    log.record_step(&read, &[]).unwrap();
    let receipt = workflow_receipt(
        RunScope {
            run_id: "run_triage_3",
            workflow_name: "triage",
        },
        &[read],
        "2026-10-09T00:00:00.000Z",
        signature().signature_policy(),
    )
    .unwrap();
    log.record_sealed(&receipt, None, None, None, None, None)
        .unwrap();

    let record = log.load().unwrap().unwrap();
    let sealed = record.sealed.expect("sealed");
    assert_eq!(sealed.receipt, receipt);
    assert_eq!(
        sealed.receipt.subject.reference.uri.as_str(),
        "runx:run:run_triage_3"
    );
    assert!(waiting_ids(&store, "run_triage_3").is_empty());
}

/// A run's read shows the open turn of a child another driver works than
/// its root's as that child's skill and method alone, never its brief; the
/// turn of a child its root's driver works stays among what it waits on
/// (surface.md section 4, the child-driver review's finding 4).
#[test]
fn a_run_read_shows_a_child_turn_another_driver_works_as_its_skill_alone() {
    let root = tempfile::tempdir().unwrap();
    let env = BTreeMap::from([(
        crate::paths::RUNX_PROJECT_DIR_ENV.to_owned(),
        root.path().display().to_string(),
    )]);
    let store = KernelStore::for_project(&crate::RunxPaths::resolve(&env, root.path())).unwrap();
    let read = |run: &str, driver: RunDriver| {
        let parent = RunLog::open(Arc::clone(&store), run).unwrap();
        start(&parent, &JsonObject::new());
        let child = parent.child("drafts").unwrap();
        child
            .start_child(ChildStart {
                existing: false,
                parent: run,
                step_id: "drafts",
                skill: "verse",
                method: "write",
                inputs: &JsonObject::new(),
                input_paths: &crate::services::InputPaths::default(),
                act: None,
                implementation: &implementation(),
                must_match: true,
                reach: runx_contracts::Reach::default(),
                driver: Some(driver),
                model: crate::ModelName::Named("writer".into()),
                created_at: "2026-10-09T00:00:00.000Z",
            })
            .unwrap();
        child
            .record_request("write", 1, &turn("drafts#write"), false)
            .unwrap();
        parent
            .record_child_hold("drafts", 1, child.run_id())
            .unwrap();
        read_run(&env, root.path(), run, None).unwrap()
    };
    let opaque = read("run_opaque_1", RunDriver::Managed);
    assert!(opaque.waiting.is_empty(), "{:?}", opaque.waiting);
    assert_eq!(
        opaque.turns,
        [runx_contracts::WaitedTurn {
            id: "drafts#write".into(),
            skill: "verse".into(),
            method: "write".into(),
        }]
    );
    let hosts = read("run_opaque_2", RunDriver::Attached);
    for id in ["run_opaque_1", "run_opaque_2"] {
        let standing = store
            .read(|read| super::run_standing(read, &env, root.path(), id))
            .unwrap();
        assert_eq!(
            standing.turn_models.get("drafts#write"),
            Some(&crate::ModelName::Named("writer".into()))
        );
    }
    assert!(hosts.turns.is_empty());
    assert_eq!(
        hosts
            .waiting
            .iter()
            .map(|waited| waited.address.as_str())
            .collect::<Vec<_>>(),
        ["drafts#write"]
    );
}

/// A tree holding a child recorded before children kept their driver, and
/// one recorded after, reads both: the first is worked as its root is, the
/// second as it recorded. The older reader refuses the new record loudly,
/// never reading it as something else (surface.md section 4, the child-driver
/// review's finding 10).
#[test]
fn a_mixed_tree_reads_each_childs_driver_and_an_older_reader_refuses_the_new_one() {
    let (_root, store) = store();
    let parent = RunLog::open(Arc::clone(&store), "run_mixed_1").unwrap();
    start(&parent, &JsonObject::new());
    let child = |step: &str, driver: Option<RunDriver>| {
        parent
            .child(step)
            .unwrap()
            .start_child(ChildStart {
                existing: false,
                parent: "run_mixed_1",
                step_id: step,
                skill: step,
                method: "default",
                inputs: &JsonObject::new(),
                input_paths: &crate::services::InputPaths::default(),
                act: None,
                implementation: &implementation(),
                must_match: true,
                reach: runx_contracts::Reach::default(),
                driver,
                model: crate::ModelName::Default,
                created_at: "2026-10-09T00:00:00.000Z",
            })
            .unwrap();
    };
    child("before", None);
    child("after", Some(RunDriver::Managed));
    assert_eq!(
        super::worked_by(&store, "run_mixed_1/before")
            .unwrap()
            .map(|(driver, ..)| driver),
        Some(RunDriver::Attached),
        "a child recorded before is worked as its root is"
    );
    assert_eq!(
        super::worked_by(&store, "run_mixed_1/after")
            .unwrap()
            .map(|(driver, ..)| driver),
        Some(RunDriver::Managed)
    );
    let first = |stream: &str| match store.first::<RunEvent>(stream).unwrap().unwrap().event {
        RunEvent::ChildStarted(started) => serde_json::to_value(*started).unwrap(),
        _ => panic!("{stream} is a child"),
    };
    // The record before keeps its shape: no driver is written for it.
    assert!(first("run_mixed_1/before").get("driver").is_none());
    assert_eq!(first("run_mixed_1/after")["driver"], "managed");

    /// A child's first record as the runx before this one reads it.
    #[derive(Debug, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct Older {
        parent: String,
        step_id: String,
        skill: String,
        method: String,
        inputs: String,
        #[serde(default)]
        input_paths: serde_json::Value,
        #[serde(default)]
        act: Option<serde_json::Value>,
        implementation: serde_json::Value,
        reach: serde_json::Value,
        created_at: String,
    }
    assert!(serde_json::from_value::<Older>(first("run_mixed_1/before")).is_ok());
    let refused = serde_json::from_value::<Older>(first("run_mixed_1/after"))
        .unwrap_err()
        .to_string();
    assert!(refused.contains("unknown field `driver`"), "{refused}");
}

#[test]
fn a_child_run_holds_the_request_its_parent_step_waits_on() {
    let (_root, store) = store();
    let parent = RunLog::open(Arc::clone(&store), "run_triage_4").unwrap();
    start(&parent, &JsonObject::new());
    let child = parent.child("review").unwrap();
    assert_eq!(child.run_id(), "run_triage_4/review");
    assert!(
        child
            .start_child(ChildStart {
                existing: false,
                parent: "run_triage_4",
                step_id: "review",
                skill: "review",
                method: "default",
                inputs: &JsonObject::new(),
                input_paths: &crate::services::InputPaths::default(),
                act: None,
                implementation: &implementation(),
                must_match: true,
                reach: runx_contracts::Reach::default(),
                driver: None,
                model: crate::ModelName::Default,
                created_at: "2026-10-09T00:00:00.000Z",
            })
            .unwrap()
            .is_none()
    );
    child
        .record_request("approve", 1, &approval("review.approval"), false)
        .unwrap();
    parent
        .record_child_hold("review", 1, child.run_id())
        .unwrap();

    assert_eq!(waiting_ids(&store, "run_triage_4"), ["review.approval"]);
    let before = parent.execution_sequence().unwrap();
    child
        .record_request("confirm", 1, &approval("review.confirm"), false)
        .unwrap();
    let (sequence, waiting) = store
        .read(|read| super::run_progress(read, "run_triage_4"))
        .unwrap();
    assert!(waiting && sequence > before);
    // A child continues only under the parent step that started it.
    assert!(matches!(
        child.start_child(ChildStart {
            existing: true,
            parent: "run_triage_4",
            step_id: "other",
            skill: "review",
            method: "default",
            inputs: &JsonObject::new(),
            input_paths: &crate::services::InputPaths::default(),
            act: None,
            implementation: &implementation(),
            must_match: true,
            reach: runx_contracts::Reach::default(),
            driver: None,
            model: crate::ModelName::Default,
            created_at: "2026-10-09T00:00:00.000Z",
        }),
        Err(RunRecordError::IdentityMismatch { .. })
    ));
}

/// A child records the reach it runs under, so what it read can be compared
/// under the reach a later run would read it with.
#[test]
fn a_child_records_the_reach_it_runs_under() {
    let (_root, store) = store();
    let parent = RunLog::open(Arc::clone(&store), "run_reach").unwrap();
    start(&parent, &JsonObject::new());
    let child = parent.child("read").unwrap();
    child
        .start_child(ChildStart {
            existing: false,
            parent: "run_reach",
            step_id: "read",
            skill: "read",
            method: "default",
            inputs: &JsonObject::new(),
            input_paths: &crate::services::InputPaths::default(),
            act: None,
            implementation: &implementation(),
            must_match: true,
            reach: runx_contracts::Reach::Workspace,
            driver: None,
            model: crate::ModelName::Default,
            created_at: "2026-10-09T00:00:00.000Z",
        })
        .unwrap();
    let Origin::Child(started) = child.load().unwrap().unwrap().origin else {
        panic!("a child's record starts as a child's");
    };
    assert_eq!(started.reach, runx_contracts::Reach::Workspace);
}

#[test]
fn run_ids_are_minted_unique_and_validated() {
    let first = mint_run_id("Triage Issues").unwrap();
    let second = mint_run_id("Triage Issues").unwrap();
    assert_ne!(first, second);
    assert!(first.starts_with("run_triage-issues_"));
    assert!(validate_run_id(&first).is_ok());
    assert!(validate_run_id("hosted:job.42-a").is_ok());
    for invalid in ["", "run/child", "run id", "run\nid", "sha256:abc"] {
        assert!(
            validate_run_id(invalid).is_err(),
            "{invalid:?} must be refused"
        );
    }
}

#[test]
fn the_run_listing_shows_top_level_runs_newest_first() {
    let workspace = tempfile::tempdir().unwrap();
    let env = BTreeMap::from([(
        crate::paths::RUNX_PROJECT_DIR_ENV.to_owned(),
        workspace.path().join(".runx").display().to_string(),
    )]);
    let store = KernelStore::for_project(&crate::paths::RunxPaths::resolve(&env, workspace.path()))
        .unwrap();
    for run_id in ["run_triage_a", "run_triage_b"] {
        let log = RunLog::open(Arc::clone(&store), run_id).unwrap();
        start(&log, &JsonObject::new());
    }
    let paused = RunLog::open(Arc::clone(&store), "run_triage_a").unwrap();
    paused.load().unwrap();
    paused
        .record_request("send", 1, &approval("send.approval"), false)
        .unwrap();
    let child = paused.child("review").unwrap();
    child
        .start_child(ChildStart {
            existing: false,
            parent: "run_triage_a",
            step_id: "review",
            skill: "review",
            method: "default",
            inputs: &JsonObject::new(),
            input_paths: &crate::services::InputPaths::default(),
            act: None,
            implementation: &implementation(),
            must_match: true,
            reach: runx_contracts::Reach::default(),
            driver: None,
            model: crate::ModelName::Default,
            created_at: "2026-10-09T00:00:00.000Z",
        })
        .unwrap();

    let listing = list_runs(&env, workspace.path(), &RunFilter::default()).unwrap();
    let ids = listing
        .runs
        .iter()
        .map(|run| run.run_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(ids, ["run_triage_a", "run_triage_b"]);
    assert_eq!(listing.runs[0].state, RunState::Paused);
    assert_eq!(
        listing.runs[0].pending_request_id.as_deref(),
        Some("send.approval")
    );
    // Nothing drives it, so it reads as stopped, not running.
    assert_eq!(listing.runs[1].state, RunState::Stopped);

    let paused_only = list_runs(
        &env,
        workspace.path(),
        &RunFilter {
            state: Some("paused".to_owned()),
            ..RunFilter::default()
        },
    )
    .unwrap();
    assert_eq!(paused_only.runs.len(), 1);
    // A run that moved since a time is listed whenever it started; none
    // moved after a time yet to come.
    let moved_since = |since: &str| {
        list_runs(
            &env,
            workspace.path(),
            &RunFilter {
                moved_since: Some(since.to_owned()),
                ..RunFilter::default()
            },
        )
        .unwrap()
        .runs
        .len()
    };
    assert_eq!(moved_since("2000-01-01T00:00:00Z"), 2);
    assert_eq!(moved_since("2999-01-01T00:00:00Z"), 0);
    assert!(matches!(
        list_runs(
            &env,
            workspace.path(),
            &RunFilter {
                since: Some("yesterday".to_owned()),
                ..RunFilter::default()
            },
        ),
        Err(RunRecordError::InvalidFilter { .. })
    ));
}

/// A run's first event as another runx version wrote it, which this one
/// can't decode.
#[derive(serde::Serialize, serde::Deserialize)]
struct RetiredStart {
    test: String,
}

impl StreamEvent for RetiredStart {
    const KIND: &'static str = RunEvent::KIND;

    fn event_type(&self) -> &'static str {
        "started"
    }
}

#[test]
fn a_run_this_runx_cannot_read_is_listed_as_unreadable_and_the_listing_carries_on() {
    let workspace = tempfile::tempdir().unwrap();
    let env = BTreeMap::from([(
        crate::paths::RUNX_PROJECT_DIR_ENV.to_owned(),
        workspace.path().join(".runx").display().to_string(),
    )]);
    let store = KernelStore::for_project(&crate::paths::RunxPaths::resolve(&env, workspace.path()))
        .unwrap();
    start(
        &RunLog::open(Arc::clone(&store), "run_readable").unwrap(),
        &JsonObject::new(),
    );
    store
        .append(vec![
            Append::kernel(
                "run_retired",
                Expected::Absent,
                &RetiredStart {
                    test: "default".to_owned(),
                },
            )
            .unwrap(),
        ])
        .unwrap();

    let listing = list_runs(&env, workspace.path(), &RunFilter::default()).unwrap();
    assert_eq!(
        listing
            .runs
            .iter()
            .map(|run| run.run_id.as_str())
            .collect::<Vec<_>>(),
        ["run_readable"]
    );
    assert_eq!(
        listing
            .unreadable
            .iter()
            .map(|run| run.run_id.as_str())
            .collect::<Vec<_>>(),
        ["run_retired"]
    );
    assert!(
        listing.unreadable[0]
            .reason
            .contains("could not be encoded or decoded"),
        "{}",
        listing.unreadable[0].reason.as_str()
    );

    let by_id = |query: &str| {
        list_runs(
            &env,
            workspace.path(),
            &RunFilter {
                query: Some(query.to_owned()),
                ..RunFilter::default()
            },
        )
        .unwrap()
    };
    assert_eq!(by_id("retired").unreadable.len(), 1);
    assert!(by_id("readable").runs.len() == 1 && by_id("run_readable").unreadable.is_empty());
    let by_skill = list_runs(
        &env,
        workspace.path(),
        &RunFilter {
            skill: Some("triage".to_owned()),
            ..RunFilter::default()
        },
    )
    .unwrap();
    assert!(
        by_skill.runs.len() == 1 && by_skill.unreadable.is_empty(),
        "a filter that can't judge a run leaves it out"
    );
    let one = list_runs(
        &env,
        workspace.path(),
        &RunFilter {
            limit: Some(1),
            ..RunFilter::default()
        },
    )
    .unwrap();
    assert_eq!(
        one.runs.len() + one.unreadable.len(),
        1,
        "an unreadable run counts toward the limit"
    );
}

/// A driven turn goes on from the replies its model gave, as each call that
/// replied kept its own. One recorded by a runx that kept no reply can't be
/// gone on from without asking the model that round again, which could make
/// an act it chose twice, so the turn is refused, saying which round lacks
/// its reply and what the person can do. A call that got no reply leaves
/// nothing to go on from, and still counts as a call.
#[test]
fn a_turn_whose_model_call_kept_no_reply_is_refused_rather_than_asked_again() {
    let workspace = tempfile::tempdir().unwrap();
    let env = BTreeMap::from([(
        crate::paths::RUNX_PROJECT_DIR_ENV.to_owned(),
        workspace.path().join(".runx").display().to_string(),
    )]);
    let store = KernelStore::for_project(&crate::paths::RunxPaths::resolve(&env, workspace.path()))
        .unwrap();
    let log = RunLog::open(Arc::clone(&store), "run_unreplied").unwrap();
    start(&log, &JsonObject::new());
    let call = |outcome: serde_json::Value| -> runx_contracts::ModelCall {
        serde_json::from_value(serde_json::json!({
            "round": 1,
            "model": "fixture-model",
            "started_at": "2026-11-21T00:00:00Z",
            "ended_at": "2026-11-21T00:00:01Z",
            "outcome": outcome,
        }))
        .unwrap()
    };
    log.record_model_call(
        "answer",
        1,
        &call(serde_json::json!({"as": "unavailable", "detail": "down"})),
        None,
    )
    .unwrap();
    let history = log.model_history("answer", 1).unwrap();
    assert_eq!((history.calls, history.replies.len()), (1, 0));
    log.record_model_call(
        "answer",
        1,
        &call(serde_json::json!({"as": "replied"})),
        None,
    )
    .unwrap();
    let refused = log.model_history("answer", 1).err().unwrap().to_string();
    assert!(
        refused.contains(
            "round 1 of its turn was recorded by a runx that kept no reply from its model, so the turn can't go on without asking its model that round again: close the run, and start it again"
        ),
        "{refused}"
    );
}

#[test]
fn a_call_leaves_the_run_paused_at_its_turn() {
    let workspace = tempfile::tempdir().unwrap();
    let env = BTreeMap::from([(
        crate::paths::RUNX_PROJECT_DIR_ENV.to_owned(),
        workspace.path().join(".runx").display().to_string(),
    )]);
    let store = KernelStore::for_project(&crate::paths::RunxPaths::resolve(&env, workspace.path()))
        .unwrap();
    let log = RunLog::open(Arc::clone(&store), "run_turn_1").unwrap();
    start(&log, &JsonObject::new());
    let turn_request = turn("answer");
    log.record_request("answer", 1, &turn_request, false)
        .unwrap();
    let turn = waiting_requests(&store, "run_turn_1").unwrap().remove(0);
    let initial = log.execution_sequence().unwrap();
    let target = CallTarget::Tool {
        tool: "data.digest".into(),
    };
    let input = JsonObject::from([("value".to_owned(), JsonValue::String("a".to_owned()))]);
    let completed = CallOutcome::Completed(Box::new(step("run_turn_1", "answer/0")));
    let pending = CallOutcome::Pending(PendingRequest {
        id: "answer/1".to_owned(),
        value: serde_json::from_value(serde_json::to_value(approval("answer/1")).unwrap()).unwrap(),
        digest: "sha256:ask".to_owned(),
        changes: false,
    });
    for (index, outcome) in [(0, &completed), (1, &pending)] {
        log.record_call(&CallRecord {
            step_id: "answer",
            attempt: 1,
            turn: Some(&turn),
            index,
            call_id: None,
            target: &target,
            context: &[],
            input: &input,
            outcome,
            outputs: &[],
            standing: None,
            answers: &[],
            cancelled: false,
            inline_bound: None,
            reuse: None,
            reuse_identity: None,
            durability: crate::kernel::store::Durability::Ordered,
            effect: Leaves::World,
            links: false,
            given: runx_contracts::ArtifactLabels::CONFIGURED_MODEL,
        })
        .unwrap();
    }

    let (sequence, waiting) = store
        .read(|read| super::run_progress(read, "run_turn_1"))
        .unwrap();
    assert!(waiting && sequence > initial);
    let listing = list_runs(&env, workspace.path(), &RunFilter::default()).unwrap();
    assert_eq!(listing.runs[0].state, RunState::Paused);
    assert_eq!(
        listing.runs[0].pending_request_id.as_deref(),
        Some("answer")
    );
    let record = log.load().unwrap().unwrap();
    assert_eq!(
        record.suspension.map(|held| held.step_id),
        Some("answer".to_owned())
    );
    assert_eq!(log.calls("answer", 1).unwrap().len(), 2);
    assert_eq!(
        waiting_ids(&store, "run_turn_1"),
        ["answer", "answer/1"],
        "a paused turn waits on its act and on each pending call"
    );

    // A later event for the same index settles the pending call.
    log.record_call(&CallRecord {
        step_id: "answer",
        attempt: 1,
        turn: Some(&turn),
        index: 1,
        call_id: None,
        target: &target,
        context: &[],
        input: &input,
        outcome: &CallOutcome::Completed(Box::new(step("run_turn_1", "answer/1"))),
        outputs: &[],
        standing: None,
        answers: &[],
        cancelled: false,
        inline_bound: None,
        reuse: None,
        reuse_identity: None,
        durability: crate::kernel::store::Durability::Ordered,
        effect: Leaves::World,
        links: false,
        given: runx_contracts::ArtifactLabels::CONFIGURED_MODEL,
    })
    .unwrap();
    let calls = log.calls("answer", 1).unwrap();
    assert_eq!(calls.len(), 2);
    assert!(
        calls
            .iter()
            .all(|call| matches!(call.outcome, CallOutcome::Completed(_)))
    );
    assert_eq!(waiting_ids(&store, "run_turn_1"), ["answer"]);

    // A reader that has not seen a step's latest call is contended.
    let stale = RunLog::open(Arc::clone(&store), "run_turn_1").unwrap();
    assert_eq!(stale.calls("answer", 1).unwrap().len(), 2);
    log.record_call(&CallRecord {
        step_id: "answer",
        attempt: 1,
        turn: Some(&turn),
        index: 2,
        call_id: None,
        target: &target,
        context: &[],
        input: &input,
        outcome: &CallOutcome::Refused("not in the turn's allowance".to_owned()),
        outputs: &[],
        standing: None,
        answers: &[],
        cancelled: false,
        inline_bound: None,
        reuse: None,
        reuse_identity: None,
        durability: crate::kernel::store::Durability::Ordered,
        effect: Leaves::World,
        links: false,
        given: runx_contracts::ArtifactLabels::CONFIGURED_MODEL,
    })
    .unwrap();
    assert!(matches!(
        stale.calls("answer", 1),
        Err(RunRecordError::Contended { .. })
    ));
}

#[test]
fn a_paused_run_waits_on_every_open_request_in_its_tree() {
    let (_root, store) = store();
    let log = RunLog::open(Arc::clone(&store), "run_tree_1").unwrap();
    start(&log, &JsonObject::new());
    log.record_request("answer", 1, &turn("answer"), false)
        .unwrap();
    let root_turn = waiting_requests(&store, "run_tree_1").unwrap().remove(0);

    // Call 0 runs a child skill: its own turn is open, and its ask waits.
    let child = log.child("answer/0").unwrap();
    assert_eq!(child.address("report"), "answer/0#report");
    assert_eq!(local_request_id("answer/0#report/0"), "report/0");
    assert_eq!(local_request_id("answer"), "answer");
    child
        .start_child(ChildStart {
            existing: false,
            parent: "run_tree_1",
            step_id: "answer/0",
            skill: "report",
            method: "default",
            inputs: &JsonObject::new(),
            input_paths: &crate::services::InputPaths::default(),
            act: None,
            implementation: &implementation(),
            must_match: true,
            reach: runx_contracts::Reach::default(),
            driver: None,
            model: crate::ModelName::Default,
            created_at: "2026-10-09T00:00:00.000Z",
        })
        .unwrap();
    child
        .record_request("report", 1, &turn(&child.address("report")), false)
        .unwrap();
    let child_turn = waiting_requests(&store, child.run_id()).unwrap().remove(0);
    let ask = approval(&child.address("report/0"));
    child
        .record_call(&CallRecord {
            step_id: "report",
            attempt: 1,
            turn: Some(&child_turn),
            index: 0,
            call_id: None,
            target: &CallTarget::Ask,
            context: &[],
            input: &JsonObject::new(),
            outcome: &CallOutcome::Pending(PendingRequest {
                id: child.address("report/0"),
                value: serde_json::from_value(serde_json::to_value(&ask).unwrap()).unwrap(),
                digest: request_digest(&ask).unwrap(),
                changes: false,
            }),
            outputs: &[],
            standing: None,
            answers: &[],
            cancelled: false,
            inline_bound: None,
            reuse: None,
            reuse_identity: None,
            durability: crate::kernel::store::Durability::Ordered,
            effect: Leaves::World,
            links: false,
            given: runx_contracts::ArtifactLabels::CONFIGURED_MODEL,
        })
        .unwrap();
    log.record_call(&CallRecord {
        step_id: "answer",
        attempt: 1,
        turn: Some(&root_turn),
        index: 0,
        call_id: None,
        target: &CallTarget::Skill {
            skill: "./report".into(),
            method: None,
            bound: None,
        },
        context: &[],
        input: &JsonObject::new(),
        outcome: &CallOutcome::Child(child.run_id().to_owned()),
        outputs: &[],
        standing: None,
        answers: &[],
        cancelled: false,
        inline_bound: None,
        reuse: None,
        reuse_identity: None,
        durability: crate::kernel::store::Durability::Ordered,
        effect: Leaves::World,
        links: false,
        given: runx_contracts::ArtifactLabels::CONFIGURED_MODEL,
    })
    .unwrap();

    let standing = store
        .read(|read| super::run_standing(read, &BTreeMap::new(), _root.path(), "run_tree_1"))
        .unwrap();
    assert!(!standing.turn_models.contains_key("answer"));
    assert!(!standing.turn_models.contains_key("answer/0#report"));
    assert_eq!(
        waiting_ids(&store, "run_tree_1"),
        ["answer", "answer/0#report", "answer/0#report/0"],
        "the run waits on its turn, its child's turn, and the child's ask"
    );
}

#[test]
fn a_run_whose_child_sealed_before_its_step_was_recorded_stays_paused() {
    let workspace = tempfile::tempdir().unwrap();
    let env = BTreeMap::from([(
        crate::paths::RUNX_PROJECT_DIR_ENV.to_owned(),
        workspace.path().join(".runx").display().to_string(),
    )]);
    let store = KernelStore::for_project(&crate::paths::RunxPaths::resolve(&env, workspace.path()))
        .unwrap();
    let parent = RunLog::open(Arc::clone(&store), "run_held_1").unwrap();
    start(&parent, &JsonObject::new());
    let child = parent.child("review").unwrap();
    child
        .start_child(ChildStart {
            existing: false,
            parent: "run_held_1",
            step_id: "review",
            skill: "review",
            method: "default",
            inputs: &JsonObject::new(),
            input_paths: &crate::services::InputPaths::default(),
            act: None,
            implementation: &implementation(),
            must_match: true,
            reach: runx_contracts::Reach::default(),
            driver: None,
            model: crate::ModelName::Default,
            created_at: "2026-10-09T00:00:00.000Z",
        })
        .unwrap();
    child
        .record_request(
            "approve",
            1,
            &approval(&child.address("review.approval")),
            false,
        )
        .unwrap();
    parent
        .record_child_hold("review", 1, child.run_id())
        .unwrap();
    assert_eq!(
        waiting_ids(&store, "run_held_1"),
        ["review#review.approval"]
    );

    // The child seals; the process stops before the parent records its step.
    let read = step(child.run_id(), "approve");
    child.record_step(&read, &[]).unwrap();
    let receipt = workflow_receipt(
        RunScope {
            run_id: child.run_id(),
            workflow_name: "review",
        },
        &[read],
        "2026-10-09T00:00:00.000Z",
        signature().signature_policy(),
    )
    .unwrap();
    child
        .record_sealed(&receipt, None, None, None, None, None)
        .unwrap();

    assert!(waiting_ids(&store, "run_held_1").is_empty());
    let paused = paused_run(&env, workspace.path(), "run_held_1")
        .unwrap()
        .expect("the parent is still paused, so a continuation can take it further");
    assert!(paused.waiting.is_empty());
    let waits = store
        .read(|read| -> Result<_, super::RunRecordError> {
            let standing = super::run_standing(read, &env, workspace.path(), "run_held_1")?;
            Ok(standing.waits(super::run_judged(read, &standing)?.as_ref()))
        })
        .unwrap();
    assert_eq!(waits, super::RunWaits::Orphaned);
}

/// A step and the effect it settles commit together: a step record that is
/// refused leaves the act unsettled, so a replay recovers its attempt rather
/// than sending it again, and the record that lands settles it.
#[test]
fn a_step_settles_its_effect_in_the_same_transaction() {
    use crate::kernel::custody::{Attempt, EffectCustody};

    let (_root, store) = store();
    let digest = |text: &str| runx_contracts::connector::Digest::of(text.as_bytes());
    let intent = runx_contracts::OperationIntent {
        connector: runx_contracts::connector::ConnectorName::new("slack").unwrap(),
        manifest_digest: digest("manifest"),
        connector_digest: digest("connector"),
        operation: runx_contracts::connector::OperationName::new("channel.post").unwrap(),
        operation_digest: digest("operation"),
        instance_id: runx_contracts::connector::InstanceId::new("slack-acme").unwrap(),
        target: "slack://T123/C456".into(),
        payload_digest: digest("payload"),
        request_key_digest: Some(digest("deliver-1")),
        amount: None,
        approval_digest: None,
        act_digest: None,
        claim_digest: None,
    };
    let custody = EffectCustody::for_act(Arc::clone(&store), &intent, &digest("intent"), "run-1");
    custody
        .attempt(
            &Attempt {
                intent_digest: "sha256:intent",
                authority_term_id: "term-1",
                mandate_ref: None,
                idempotency_key: "runx:sha256:intent",
                instance_binding: "sha256:binding",
                attempt: 1,
                approval: None,
                implementation_digest: None,
                admitted_at: 0,
                sequence: 0,
                claim: None,
                pinned: crate::kernel::custody::Pinned::default(),
            },
            &[],
            None,
        )
        .unwrap();
    let first = RunLog::open(Arc::clone(&store), "run_triage_9").unwrap();
    start(&first, &JsonObject::new());
    let stale = RunLog::open(Arc::clone(&store), "run_triage_9").unwrap();
    first.record_skipped(vec!["other".to_owned()]).unwrap();

    let mut run = step("run_triage_9", "deliver");
    run.settlement = Some(custody.settlement(run.receipt.id.to_string(), &[], None));
    assert!(matches!(
        stale.record_step(&run, &[]),
        Err(RunRecordError::Contended { .. })
    ));
    assert!(
        custody.pending().unwrap().is_some(),
        "a refused step settles nothing"
    );

    first.record_step(&run, &[]).unwrap();
    assert!(
        custody.pending().unwrap().is_none(),
        "the recorded step settled its act"
    );
}

/// What a cancel reads of a call's earlier drives: a claim under the call
/// that may change the world counts, a read's doesn't, whichever drive made
/// it, and nothing outside the call's address does.
#[test]
fn a_calls_claims_are_read_from_its_whole_history() {
    let (_root, store) = store();
    let log = RunLog::open(Arc::clone(&store), "run_claims").unwrap();
    start(&log, &JsonObject::new());
    let claim = |child: &RunLog, effect: bool| {
        let retry = crate::execution::engine::unsettled_retry(
            child.address("send/retry"),
            "step send",
            runx_contracts::RetryResend::Safe,
        );
        child
            .record_claim(
                "send",
                1,
                &retry,
                &[],
                crate::kernel::store::Durability::Durable,
                (
                    if effect {
                        Leaves::World
                    } else {
                        Leaves::Nothing
                    },
                    false,
                ),
            )
            .unwrap();
    };
    let read = log.child("answer/0").unwrap();
    start(&read, &JsonObject::new());
    claim(&read, false);
    assert!(!log.in_flight().unwrap());
    assert!(
        !log.claimed_under("answer/0").unwrap(),
        "a read changes nothing"
    );
    let wrote = log.child("answer/1").unwrap();
    start(&wrote, &JsonObject::new());
    claim(&wrote, true);
    assert!(
        log.in_flight().unwrap(),
        "a child commit invalidates the custody check"
    );
    assert!(log.claimed_under("answer/1").unwrap());
    assert!(!log.claimed_under("answer/0").unwrap());
    assert!(!log.claimed_under("answer/2").unwrap());
    wrote
        .record_step(&step(wrote.run_id(), "send"), &[])
        .unwrap();
    let test = concat!(
        module_path!(),
        "::a_calls_claims_are_read_from_its_whole_history"
    );
    let rows = crate::work_counts::alone(test, || {
        rows_read(|| {
            assert!(
                !log.in_flight().unwrap(),
                "the completed step settled its claim"
            );
        })
    });
    assert_eq!(rows, 4, "the head, new event and its two blobs are enough");
}

/// A claim's id is its event's place on the run's stream, and a step
/// claimed again where its run stands claimed retries that claim: the new
/// claim carries what the earlier one's links named, in its own batch, so a
/// crash before the retry attempts anything can't lose the uncertainty.
#[test]
fn a_retried_steps_claim_carries_the_links_of_the_claim_it_retries() {
    use crate::kernel::claim_link::{Entry, Role, attempted, entries};
    let (_root, store) = store();
    let log = RunLog::open(Arc::clone(&store), "run_retried").unwrap();
    start(&log, &JsonObject::new());
    let retry = crate::execution::engine::unsettled_retry(
        log.address("send/retry"),
        "step send",
        runx_contracts::RetryResend::Unsafe,
    );
    let claim = || {
        log.record_claim(
            "send",
            1,
            &retry,
            &[],
            crate::kernel::store::Durability::Durable,
            (Leaves::World, false),
        )
        .unwrap()
    };
    let first = claim();
    let record = log.load().unwrap().unwrap();
    assert_eq!(
        record.suspension.as_ref().map(|held| held.version),
        Some(first.version),
        "the claim's id is where its event stands"
    );
    let sent = Entry {
        custody: "sha256:act".to_owned(),
        attempted: 1,
        sequence: 0,
    };
    store
        .append(vec![attempted(&store, &first, Role::Act, &sent).unwrap()])
        .unwrap();
    let second = claim();
    assert_ne!(second, first);
    assert_eq!(
        entries(&store, &second, Role::Act).unwrap(),
        std::slice::from_ref(&sent)
    );
    // A claim made where the run doesn't stand claimed carries nothing.
    log.record_request("ask", 1, &approval("ask"), false)
        .unwrap();
    let fresh = claim();
    assert!(entries(&store, &fresh, Role::Act).unwrap().is_empty());
}

#[test]
fn a_claimed_step_no_step_event_settled_waits_on_its_retry() {
    let (_root, store) = store();
    let log = RunLog::open(Arc::clone(&store), "run_triage_9").unwrap();
    start(&log, &JsonObject::new());
    let retry = crate::execution::engine::unsettled_retry(
        log.address("send/retry"),
        "step send",
        runx_contracts::RetryResend::Safe,
    );
    log.record_claim(
        "send",
        1,
        &retry,
        &[],
        crate::kernel::store::Durability::Durable,
        (Leaves::World, false),
    )
    .unwrap();

    // The driver stopped after the claim: the step may have run.
    let record = log.load().unwrap().unwrap();
    let Some(Suspension { step_id, hold, .. }) = &record.suspension else {
        panic!("an unsettled claim holds the run");
    };
    assert_eq!(step_id, "send");
    let Hold::Claimed(request) = hold else {
        panic!("it waits on its retry");
    };
    assert_eq!(request.id, log.address("send/retry"));
    assert_eq!(record.retries, 0, "a claim is not a readback retry");
    assert_eq!(
        waiting_ids(&store, "run_triage_9"),
        [log.address("send/retry")]
    );

    // A step that settles after its claim leaves nothing waiting.
    log.record_step(&step("run_triage_9", "send"), &[]).unwrap();
    assert!(log.load().unwrap().unwrap().suspension.is_none());
}

#[test]
fn what_acted_before_a_wait_is_a_claim_a_charge_or_an_answer_never_the_waits_own_claim() {
    let (_root, store) = store();
    let claim = |log: &RunLog, step: &str, attempt: u32| {
        let retry = crate::execution::engine::unsettled_retry(
            log.address(&format!("{step}/retry")),
            &format!("step {step}"),
            runx_contracts::RetryResend::Safe,
        );
        log.record_claim(
            step,
            attempt,
            &retry,
            &[],
            crate::kernel::store::Durability::Durable,
            (Leaves::World, false),
        )
        .unwrap();
    };
    // An operation claims its step before its approval asks: that claim is
    // the wait's own, and nothing of it has run. An earlier attempt's may
    // have.
    let sent = RunLog::open(Arc::clone(&store), "run_sent").unwrap();
    start(&sent, &JsonObject::new());
    assert!(!sent.acted_before("send", 1).unwrap());
    claim(&sent, "send", 1);
    assert!(!sent.acted_before("send", 1).unwrap());
    assert!(sent.acted_before("send", 2).unwrap());
    // A model's call charged.
    let charged = RunLog::open(Arc::clone(&store), "run_charged").unwrap();
    start(&charged, &JsonObject::new());
    let call: runx_contracts::ModelCall = serde_json::from_value(serde_json::json!({
        "round": 1,
        "model": "fixture-model",
        "started_at": "2026-11-21T00:00:00Z",
        "ended_at": "2026-11-21T00:00:01Z",
        "outcome": {"as": "replied"},
    }))
    .unwrap();
    charged.record_model_call("draft", 1, &call, None).unwrap();
    assert!(charged.acted_before("send", 1).unwrap());
    // A person's answer may have left something, a trust among it.
    let trusted = RunLog::open(Arc::clone(&store), "run_trusted").unwrap();
    start(&trusted, &JsonObject::new());
    trusted
        .record_answer(&Answer {
            request_id: "load/trust".to_owned(),
            request_digest: request_digest(&approval("load/trust")).unwrap(),
            value: JsonValue::Bool(true),
            by: runx_contracts::Actor::person_at_terminal("person".into()),
            input_digest: None,
            gate: None,
        })
        .unwrap();
    assert!(trusted.acted_before("send", 1).unwrap());
    // A sibling whose id begins the same is its own.
    assert!(
        !RunLog::open(Arc::clone(&store), "run_sen")
            .unwrap()
            .acted_before("send", 1)
            .unwrap()
    );
}

#[test]
fn an_admitted_answer_waits_in_the_record_until_a_step_uses_it() {
    let (_root, store) = store();
    let log = RunLog::open(Arc::clone(&store), "run_triage_10").unwrap();
    start(&log, &JsonObject::new());
    log.record_request("send", 1, &approval("send.approval"), false)
        .unwrap();
    let digest = request_digest(&approval("send.approval")).unwrap();
    let answer = Answer {
        request_id: "send.approval".to_owned(),
        request_digest: digest.clone(),
        value: JsonValue::Bool(true),
        by: runx_contracts::Actor::person_at_terminal("person".into()),
        input_digest: None,
        gate: None,
    };
    let ready = || crate::execution::skill_front::answers_waiting(&store, "run_triage_10").unwrap();
    let before = log.execution_sequence();
    assert!(ready().is_empty());
    log.record_answer(&answer).unwrap();
    assert!(ready().contains("send.approval"));
    assert_eq!(log.execution_sequence(), before);

    // The answer leaves the run where it waits, and any later driver finds
    // it in the record.
    assert_eq!(waiting_ids(&store, "run_triage_10"), ["send.approval"]);
    assert_eq!(log.admitted().unwrap(), std::slice::from_ref(&answer));
    let record = log.load().unwrap().unwrap();
    assert!(matches!(
        record.suspension,
        Some(Suspension {
            hold: Hold::Request(_),
            ..
        })
    ));

    // The step that uses it consumes it.
    log.record_step(&step("run_triage_10", "send"), &[answer])
        .unwrap();
    assert!(log.admitted().unwrap().is_empty());
    assert!(ready().is_empty());
}

/// A call of step `step_id` settled by `outcome`, as a turn or a script
/// records it.
fn record_call(log: &RunLog, step_id: &str, index: u32, outcome: &CallOutcome) {
    record_call_in(log, step_id, 1, index, &JsonObject::new(), outcome);
}

/// Record call `index` of attempt `attempt` of step `step_id`, made with
/// `input`.
fn record_call_in(
    log: &RunLog,
    step_id: &str,
    attempt: u32,
    index: u32,
    input: &JsonObject,
    outcome: &CallOutcome,
) {
    log.record_call(&CallRecord {
        step_id,
        attempt,
        turn: None,
        index,
        call_id: None,
        target: &CallTarget::Tool {
            tool: "fs.write".into(),
        },
        context: &[],
        input,
        outcome,
        outputs: &[],
        standing: None,
        answers: &[],
        cancelled: false,
        inline_bound: None,
        reuse: None,
        reuse_identity: None,
        durability: crate::kernel::store::Durability::Durable,
        effect: Leaves::World,
        links: false,
        given: runx_contracts::ArtifactLabels::CONFIGURED_MODEL,
    })
    .unwrap();
}

fn pending(request: &ResolutionRequest) -> CallOutcome {
    let value = serde_json::to_value(request).unwrap();
    CallOutcome::Pending(PendingRequest {
        id: value["id"].as_str().unwrap().to_owned(),
        digest: request_digest(request).unwrap(),
        value: serde_json::from_value(value).unwrap(),
        changes: false,
    })
}

fn persons_answer(request: &ResolutionRequest, id: &str) -> Answer {
    Answer {
        request_id: id.to_owned(),
        request_digest: request_digest(request).unwrap(),
        value: serde_json::from_value(serde_json::json!({"approved": true})).unwrap(),
        by: runx_contracts::Actor::person_at_terminal("person".into()),
        input_digest: None,
        gate: None,
    }
}

/// A question or an approval a turn's own call asks is the call's event,
/// with no hold of the step's behind it. The asker loop's run of 20
/// November asked three questions that way and its glance said it had
/// waited on nobody, with two of its answers naming no request.
#[test]
fn a_glance_counts_what_a_call_asks_as_asked() {
    let (_root, store) = store();
    let log = RunLog::open(Arc::clone(&store), "run_glance_1").unwrap();
    start(&log, &JsonObject::new());
    let glance = || {
        store
            .read(|read| glance::fold(read, "run_glance_1"))
            .unwrap()
    };

    let first = approval("ask/1");
    record_call(&log, "ask", 1, &pending(&first));
    assert_eq!(
        glance().asked.keys().collect::<Vec<_>>(),
        ["ask/1"],
        "it asks from when its call asked"
    );
    log.record_answer(&persons_answer(&first, "ask/1")).unwrap();
    // The turn goes on and its next call asks again, with no new hold.
    let second = approval("ask/2");
    record_call(&log, "ask", 2, &pending(&second));
    let asked_twice = glance();
    assert_eq!(asked_twice.waited.len(), 1, "{asked_twice:?}");
    assert_eq!(asked_twice.asked.keys().collect::<Vec<_>>(), ["ask/2"]);
    log.record_answer(&persons_answer(&second, "ask/2"))
        .unwrap();

    let answered = glance();
    assert!(answered.asked.is_empty(), "{answered:?}");
    assert_eq!(answered.waited.len(), 2, "{answered:?}");
    assert_eq!(
        answered
            .answers
            .iter()
            .map(|answer| answer.request.as_ref())
            .collect::<Vec<_>>(),
        [Some(&first), Some(&second)],
        "each answer names the request it answered"
    );
}

/// What a step asked is over once the step's own event follows, and a
/// call's once the call ends: neither still asks anything.
#[test]
fn a_glance_asks_nothing_a_step_or_a_call_has_put_behind_it() {
    let (_root, store) = store();
    let log = RunLog::open(Arc::clone(&store), "run_glance_2").unwrap();
    start(&log, &JsonObject::new());
    let glance = || {
        store
            .read(|read| glance::fold(read, "run_glance_2"))
            .unwrap()
    };
    let retry_of = |at: &str| {
        crate::execution::engine::unsettled_retry(
            log.address(&format!("{at}/retry")),
            &format!("step {at}"),
            runx_contracts::RetryResend::Unsafe,
        )
    };

    // A step claimed before it reached the world waits on its retry until
    // its step event says how it went.
    log.record_claim(
        "send",
        1,
        &retry_of("send"),
        &[],
        crate::kernel::store::Durability::Durable,
        (Leaves::World, false),
    )
    .unwrap();
    assert_eq!(glance().asked.len(), 1);
    log.record_step(&step("run_glance_2", "send"), &[]).unwrap();
    assert!(glance().asked.is_empty(), "{:?}", glance());

    // A call that asked its approval and was then refused asks no one.
    record_call(&log, "script", 0, &pending(&approval("script/0")));
    assert_eq!(glance().asked.keys().collect::<Vec<_>>(), ["script/0"]);
    record_call(
        &log,
        "script",
        0,
        &CallOutcome::Refused("its host took the write back".to_owned()),
    );
    let ended = glance();
    assert!(ended.asked.is_empty(), "{ended:?}");
    assert!(ended.waited.is_empty(), "nobody answered it: {ended:?}");
}

#[test]
fn a_bounded_retry_records_when_it_is_due() {
    let (_root, store) = store();
    let log = RunLog::open(Arc::clone(&store), "run_triage_11").unwrap();
    start(&log, &JsonObject::new());
    let retry = ResolutionRequest::Retry {
        id: "provider-readback-send-1".into(),
        reason: "Independent provider readback is pending".into(),
        retry_after_seconds: 300,
        resend: runx_contracts::RetryResend::Safe,
    };
    let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_760_000_000);
    log.record_retry("send", &retry, now).unwrap();
    let record = log.load().unwrap().unwrap();
    let Some(Suspension {
        hold: Hold::Retry { due_at, .. },
        ..
    }) = &record.suspension
    else {
        panic!("the run waits on its bounded retry");
    };
    assert_eq!(
        due_at.as_deref(),
        Some(crate::time::iso8601_from_unix_seconds(1_760_000_300).as_str())
    );
    assert_eq!(record.retries, 1);
}

fn project_env(workspace: &tempfile::TempDir) -> (BTreeMap<String, String>, Arc<KernelStore>) {
    let env = BTreeMap::from([(
        crate::paths::RUNX_PROJECT_DIR_ENV.to_owned(),
        workspace.path().join(".runx").display().to_string(),
    )]);
    let store = KernelStore::for_project(&crate::paths::RunxPaths::resolve(&env, workspace.path()))
        .unwrap();
    (env, store)
}

fn kinds(read: &runx_contracts::RunRead) -> Vec<(String, u64, String)> {
    read.events
        .iter()
        .map(|record| {
            let kind = serde_json::to_value(&record.event).unwrap()["kind"]
                .as_str()
                .unwrap()
                .to_owned();
            (record.stream.as_str().to_owned(), record.version, kind)
        })
        .collect()
}

#[test]
fn a_read_after_its_cursor_returns_only_new_events_in_every_stream() {
    let workspace = tempfile::tempdir().unwrap();
    let (env, store) = project_env(&workspace);
    let parent = RunLog::open(Arc::clone(&store), "run_read_1").unwrap();
    start(&parent, &JsonObject::new());
    parent
        .record_request("send", 1, &approval("send.approval"), false)
        .unwrap();

    let first = read_run(&env, workspace.path(), "run_read_1", None).unwrap();
    assert_eq!(
        kinds(&first),
        [
            ("run_read_1".to_owned(), 1, "started".to_owned()),
            ("run_read_1".to_owned(), 2, "suspended".to_owned()),
        ]
    );
    assert_eq!(first.run.state, RunState::Paused);
    assert!(!first.run.driven);
    assert!(!first.more);
    assert_eq!(first.waiting.len(), 1);
    assert_eq!(first.waiting[0].address, "send.approval");

    // A child that starts after the first read is read from its beginning.
    let child = parent.child("review").unwrap();
    child
        .start_child(ChildStart {
            existing: false,
            parent: "run_read_1",
            step_id: "review",
            skill: "review",
            method: "default",
            inputs: &JsonObject::new(),
            input_paths: &crate::services::InputPaths::default(),
            act: None,
            implementation: &implementation(),
            must_match: true,
            reach: runx_contracts::Reach::default(),
            driver: None,
            model: crate::ModelName::Default,
            created_at: "2026-10-09T00:00:00.000Z",
        })
        .unwrap();
    parent
        .record_step(&step("run_read_1", "send"), &[])
        .unwrap();

    let second = read_run(
        &env,
        workspace.path(),
        "run_read_1",
        Some(first.cursor.as_str()),
    )
    .unwrap();
    // In the order the tree committed them: the child started before the
    // parent's step was recorded.
    assert_eq!(
        kinds(&second),
        [
            (
                "run_read_1/review".to_owned(),
                1,
                "child_started".to_owned()
            ),
            ("run_read_1".to_owned(), 3, "step".to_owned()),
        ]
    );
    let third = read_run(
        &env,
        workspace.path(),
        "run_read_1",
        Some(second.cursor.as_str()),
    )
    .unwrap();
    assert!(third.events.is_empty(), "nothing is read twice");
    assert_eq!(third.run.state, RunState::Stopped);
}

#[test]
fn a_read_refuses_another_runs_cursor_a_damaged_one_and_an_unknown_run() {
    let workspace = tempfile::tempdir().unwrap();
    let (env, store) = project_env(&workspace);
    for run_id in ["run_read_a", "run_read_b"] {
        start(
            &RunLog::open(Arc::clone(&store), run_id).unwrap(),
            &JsonObject::new(),
        );
    }
    let other = read_run(&env, workspace.path(), "run_read_b", None).unwrap();
    assert!(matches!(
        read_run(
            &env,
            workspace.path(),
            "run_read_a",
            Some(other.cursor.as_str())
        ),
        Err(RunRecordError::CursorRunMismatch { .. })
    ));
    assert!(matches!(
        read_run(&env, workspace.path(), "run_read_a", Some("not a cursor")),
        Err(RunRecordError::InvalidCursor)
    ));
    assert!(matches!(
        read_run(&env, workspace.path(), "run_missing", None),
        Err(RunRecordError::UnknownRun { .. })
    ));
}

#[test]
fn a_long_record_is_read_in_pages() {
    let workspace = tempfile::tempdir().unwrap();
    let (env, store) = project_env(&workspace);
    let log = RunLog::open(Arc::clone(&store), "run_read_long").unwrap();
    start(&log, &JsonObject::new());
    for index in 0..520 {
        log.record_skipped(vec![format!("step-{index}")]).unwrap();
    }
    let first = read_run(&env, workspace.path(), "run_read_long", None).unwrap();
    assert_eq!(first.events.len(), 500);
    assert!(first.more);
    let rest = read_run(
        &env,
        workspace.path(),
        "run_read_long",
        Some(first.cursor.as_str()),
    )
    .unwrap();
    assert_eq!(rest.events.len(), 21);
    assert!(!rest.more);
    assert_eq!(rest.events[0].version, 501);
}

#[test]
fn a_poll_reads_what_changed_since_its_cursor_not_the_tree() {
    let test = concat!(
        module_path!(),
        "::a_poll_reads_what_changed_since_its_cursor_not_the_tree"
    );
    // The events a poll returns after one new event, and the rows it reads,
    // in a run with `children` child runs whose earlier events the cursor
    // already covers.
    let poll = |children: usize| -> (usize, u64) {
        let workspace = tempfile::tempdir().unwrap();
        let (env, store) = project_env(&workspace);
        let parent = RunLog::open(Arc::clone(&store), "run_poll").unwrap();
        start(&parent, &JsonObject::new());
        let mut last = None;
        for index in 0..children {
            let step_id = format!("step-{index}");
            let child = parent.child(&step_id).unwrap();
            child
                .start_child(ChildStart {
                    existing: false,
                    parent: "run_poll",
                    step_id: &step_id,
                    skill: "review",
                    method: "default",
                    inputs: &JsonObject::new(),
                    input_paths: &crate::services::InputPaths::default(),
                    act: None,
                    implementation: &implementation(),
                    must_match: true,
                    reach: runx_contracts::Reach::default(),
                    driver: None,
                    model: crate::ModelName::Default,
                    created_at: "2026-10-09T00:00:00.000Z",
                })
                .unwrap();
            last = Some(child);
        }
        parent
            .record_request("send", 1, &approval("send.approval"), false)
            .unwrap();
        let cursor = read_to_the_end(&env, workspace.path(), "run_poll");
        last.unwrap()
            .record_skipped(vec!["later".to_owned()])
            .unwrap();
        counted_poll(&env, workspace.path(), "run_poll", &cursor)
    };
    let ((small_events, small_rows), (large_events, large_rows)) =
        crate::work_counts::alone(test, || (poll(10), poll(1_000)));
    assert_eq!((small_events, large_events), (1, 1));
    assert_eq!(
        small_rows, large_rows,
        "a poll reads what changed, not what exists"
    );
}

#[test]
fn a_poll_at_a_turn_reads_what_changed_since_its_cursor_not_the_turn() {
    let test = concat!(
        module_path!(),
        "::a_poll_at_a_turn_reads_what_changed_since_its_cursor_not_the_turn"
    );
    // The events a poll returns after one new call, what the run waits on,
    // and the rows the poll reads, at a turn whose first call still waits on
    // its approval and which made `calls` calls the cursor already covers.
    let poll = |calls: u32| -> (usize, Vec<String>, u64) {
        let workspace = tempfile::tempdir().unwrap();
        let (env, store) = project_env(&workspace);
        let log = RunLog::open(Arc::clone(&store), "run_turn_poll").unwrap();
        start(&log, &JsonObject::new());
        log.record_request("answer", 1, &turn("answer"), false)
            .unwrap();
        let turn = waiting_requests(&store, "run_turn_poll").unwrap().remove(0);
        let ask = approval("answer/0");
        let pending = CallOutcome::Pending(PendingRequest {
            id: "answer/0".to_owned(),
            value: serde_json::from_value(serde_json::to_value(&ask).unwrap()).unwrap(),
            digest: request_digest(&ask).unwrap(),
            changes: false,
        });
        let target = CallTarget::Tool {
            tool: "data.digest".into(),
        };
        let call = |index: u32, outcome: &CallOutcome| {
            log.record_call(&CallRecord {
                step_id: "answer",
                attempt: 1,
                turn: Some(&turn),
                index,
                call_id: None,
                target: &target,
                context: &[],
                input: &JsonObject::new(),
                outcome,
                outputs: &[],
                standing: None,
                answers: &[],
                cancelled: false,
                inline_bound: None,
                reuse: None,
                reuse_identity: None,
                durability: crate::kernel::store::Durability::Ordered,
                effect: Leaves::World,
                links: false,
                given: runx_contracts::ArtifactLabels::CONFIGURED_MODEL,
            })
            .unwrap();
        };
        call(0, &pending);
        for index in 1..calls {
            call(
                index,
                &CallOutcome::Completed(Box::new(step(
                    "run_turn_poll",
                    &format!("answer/{index}"),
                ))),
            );
        }
        let cursor = read_to_the_end(&env, workspace.path(), "run_turn_poll");
        call(
            calls,
            &CallOutcome::Completed(Box::new(step("run_turn_poll", &format!("answer/{calls}")))),
        );
        let (events, rows) = counted_poll(&env, workspace.path(), "run_turn_poll", &cursor);
        (events, waiting_ids(&store, "run_turn_poll"), rows)
    };
    let (small, large) = crate::work_counts::alone(test, || (poll(10), poll(1_000)));
    assert_eq!((small.0, large.0), (1, 1));
    assert_eq!(small.1, ["answer", "answer/0"]);
    assert_eq!(large.1, small.1, "the turn still waits on its first call");
    assert_eq!(
        small.2, large.2,
        "a poll at a turn reads what changed, not the turn"
    );
}

/// A run of `run_id` waiting at its turn `answer`, which made `calls` calls,
/// each completed, and the call that records one more.
fn turn_of_calls(store: &Arc<KernelStore>, run_id: &str, calls: u32) -> (RunLog, impl Fn(u32)) {
    let log = RunLog::open(Arc::clone(store), run_id).unwrap();
    start(&log, &JsonObject::new());
    log.record_request("answer", 1, &turn("answer"), false)
        .unwrap();
    let turn = waiting_requests(store, run_id).unwrap().remove(0);
    let recording = log.clone();
    let run_id = run_id.to_owned();
    let call = move |index: u32| {
        recording
            .record_call(&CallRecord {
                step_id: "answer",
                attempt: 1,
                turn: Some(&turn),
                index,
                call_id: None,
                target: &CallTarget::Tool {
                    tool: "data.digest".into(),
                },
                context: &[],
                input: &JsonObject::new(),
                outcome: &CallOutcome::Completed(Box::new(step(
                    &run_id,
                    &format!("answer/{index}"),
                ))),
                outputs: &[],
                standing: None,
                answers: &[],
                cancelled: false,
                inline_bound: None,
                reuse: None,
                reuse_identity: None,
                durability: crate::kernel::store::Durability::Ordered,
                effect: Leaves::World,
                links: false,
                given: runx_contracts::ArtifactLabels::CONFIGURED_MODEL,
            })
            .unwrap();
    };
    for index in 0..calls {
        call(index);
    }
    (log, call)
}

/// The rows of the store `measure` read.
fn rows_read(measure: impl FnOnce()) -> u64 {
    let before = crate::work_counts::snapshot().store_rows_read;
    measure();
    crate::work_counts::snapshot().store_rows_read - before
}

#[test]
fn a_run_taken_whole_reads_none_of_its_calls() {
    let test = concat!(
        module_path!(),
        "::a_run_taken_whole_reads_none_of_its_calls"
    );
    // The rows a new log reads to take whole a run whose turn made `calls`
    // calls.
    let whole = |calls: u32| -> u64 {
        let (_directory, store) = store();
        drop(turn_of_calls(&store, "run_whole", calls));
        let log = RunLog::open(store, "run_whole").unwrap();
        rows_read(|| {
            log.load().unwrap();
        })
    };
    let (small, large) = crate::work_counts::alone(test, || (whole(10), whole(1_000)));
    assert_eq!(
        small, large,
        "a step's calls are on its own stream, which only the step reads"
    );
}

#[test]
fn call_read_keeps_the_pin_and_inherited_sharing() {
    use runx_contracts::{ArtifactLabels, RunCallOutcome};

    let workspace = tempfile::tempdir().unwrap();
    let (env, store) = project_env(&workspace);
    let run = "run_evidence";
    let log = RunLog::open(store, run).unwrap();
    start(&log, &JsonObject::new());
    let mut private = step(run, "answer/0");
    private.labels = ArtifactLabels::LOCAL_ONLY;
    record_call(
        &log,
        "answer",
        0,
        &CallOutcome::Completed(Box::new(private)),
    );
    for (step_id, index) in [("answer", 1), ("answer/1", 0), ("answer/1", 1)] {
        let made = step(run, &format!("{step_id}/{index}"));
        assert_eq!(made.labels, ArtifactLabels::CONFIGURED_MODEL);
        record_call(
            &log,
            step_id,
            index,
            &CallOutcome::Completed(Box::new(made)),
        );
    }
    let (view, sharing) = read_call(&env, workspace.path(), run, "answer", 1, 1).unwrap();
    assert_eq!(sharing, ArtifactLabels::LOCAL_ONLY);
    assert_eq!(view.calls.len(), 1);
    assert_eq!(view.calls[0].address.as_str(), "answer/1/1");
    let RunCallOutcome::Completed { receipt_id, .. } = &view.call.outcome else {
        panic!("the call completed");
    };
    let (pinned, sharing) = read_call_pinned(
        &env,
        workspace.path(),
        run,
        "answer",
        1,
        1,
        Some(receipt_id.as_str()),
    )
    .unwrap();
    assert_eq!(pinned, view);
    assert_eq!(sharing, ArtifactLabels::LOCAL_ONLY);
    assert!(
        read_call_pinned(
            &env,
            workspace.path(),
            run,
            "answer",
            1,
            1,
            Some("an-unrelated-receipt")
        )
        .is_err()
    );
    let (_, child_sharing) = read_call(&env, workspace.path(), run, "answer/1", 0, 0).unwrap();
    assert_eq!(child_sharing, ArtifactLabels::LOCAL_ONLY);
}

#[test]
fn a_driver_reads_its_run_again_only_from_where_it_last_read() {
    let test = concat!(
        module_path!(),
        "::a_driver_reads_its_run_again_only_from_where_it_last_read"
    );
    // The rows a driver reads to take its run and its turn's calls again
    // after one more call, at a turn that made `calls` calls it already read.
    let again = |calls: u32| -> (usize, u64) {
        let (_directory, store) = store();
        let (log, call) = turn_of_calls(&store, "run_again", calls);
        log.load().unwrap();
        log.calls("answer", 1).unwrap();
        call(calls);
        let mut made = 0;
        let rows = rows_read(|| {
            log.load().unwrap();
            made = log.calls("answer", 1).unwrap().len();
        });
        (made, rows)
    };
    let (small, large) = crate::work_counts::alone(test, || (again(10), again(1_000)));
    assert_eq!((small.0, large.0), (11, 1_001));
    assert_eq!(
        small.1, large.1,
        "a driver reads what was committed since it last read, not the run"
    );
}

/// The cursor of a read of `run_id` that reached its last event.
fn read_to_the_end(env: &BTreeMap<String, String>, cwd: &std::path::Path, run_id: &str) -> String {
    let mut cursor: Option<String> = None;
    loop {
        let read = read_run(env, cwd, run_id, cursor.as_deref()).unwrap();
        let reached = read.cursor.as_str().to_owned();
        if !read.more {
            return reached;
        }
        cursor = Some(reached);
    }
}

/// The events a poll of `run_id` after `cursor` returns, and the rows of
/// the store it reads.
fn counted_poll(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
    cursor: &str,
) -> (usize, u64) {
    let before = crate::work_counts::snapshot().store_rows_read;
    let read = read_run(env, cwd, run_id, Some(cursor)).unwrap();
    let rows = crate::work_counts::snapshot().store_rows_read - before;
    (read.events.len(), rows)
}

#[test]
fn a_driving_process_reads_as_driven() {
    let workspace = tempfile::tempdir().unwrap();
    let (env, store) = project_env(&workspace);
    start(
        &RunLog::open(Arc::clone(&store), "run_read_driven").unwrap(),
        &JsonObject::new(),
    );
    let paths = crate::paths::RunxPaths::resolve(&env, workspace.path());
    let _driver = DriverLock::acquire(&paths, "run_read_driven").unwrap();
    assert!(
        read_run(&env, workspace.path(), "run_read_driven", None)
            .unwrap()
            .run
            .driven
    );
}

/// A call that asked to reuse a result records what it asked and what it
/// was answered, once, and the run's read shows it, so reuse that never
/// fires shows up; a call that asked for none shows none.
#[test]
fn a_calls_reuse_decision_is_recorded_once_and_read_back() {
    let workspace = tempfile::tempdir().unwrap();
    let (env, store) = project_env(&workspace);
    let log = RunLog::open(Arc::clone(&store), "run_reuse_1").unwrap();
    start(&log, &JsonObject::new());
    let target = CallTarget::Tool {
        tool: "data.digest".into(),
    };
    let input = JsonObject::from([("value".to_owned(), JsonValue::String("a".to_owned()))]);
    let reuse = runx_contracts::RunCallReuse {
        max_age_seconds: 604_800,
        model: None,
        decision: runx_contracts::ReuseDecision::Recomputed {
            reason: runx_contracts::RecomputeReason::TooOld,
        },
    };
    for (index, reuse) in [(0, Some(&reuse)), (1, None)] {
        log.record_call(&CallRecord {
            step_id: "batch",
            attempt: 1,
            turn: None,
            index,
            call_id: None,
            target: &target,
            context: &[],
            input: &input,
            outcome: &CallOutcome::Completed(Box::new(step(
                "run_reuse_1",
                &format!("batch/{index}"),
            ))),
            outputs: &[],
            standing: None,
            answers: &[],
            cancelled: false,
            inline_bound: None,
            reuse,
            reuse_identity: None,
            durability: crate::kernel::store::Durability::Ordered,
            effect: Leaves::World,
            links: false,
            given: runx_contracts::ArtifactLabels::CONFIGURED_MODEL,
        })
        .unwrap();
    }
    let read = read_run(&env, workspace.path(), "run_reuse_1", None).unwrap();
    let shown = read
        .events
        .iter()
        .filter_map(|record| match &record.event {
            runx_contracts::RunEventFact::Call { reuse, .. } => Some(reuse.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(shown, [Some(reuse), None]);
}

#[test]
fn a_run_syncs_only_where_it_reaches_the_world_or_answers_its_host() {
    let test = concat!(
        module_path!(),
        "::a_run_syncs_only_where_it_reaches_the_world_or_answers_its_host"
    );
    // The durable writes of a run's progress, of its hold, of a claim before
    // what reaches the world, and of its seal; then of a child run's hold
    // and seal, which answer no host of their own.
    let measured = crate::work_counts::alone(test, || {
        let (_directory, store) = store();
        let durable = || crate::work_counts::snapshot().durable_writes;
        let log = RunLog::open(Arc::clone(&store), "run_synced").unwrap();
        let mut at = durable();
        let mut since = || {
            let now = durable();
            let counted = now - at;
            at = now;
            counted
        };
        start(&log, &JsonObject::new());
        log.record_clock("read", 1, 0, 1_760_000_000_000).unwrap();
        let read = step("run_synced", "read");
        log.record_step(&read, &[]).unwrap();
        let progress = since();
        log.record_request("ask", 1, &approval("ask"), false)
            .unwrap();
        let held = since();
        let retry = crate::execution::engine::unsettled_retry(
            log.address("send/retry"),
            "step send",
            runx_contracts::RetryResend::Safe,
        );
        log.record_claim(
            "send",
            1,
            &retry,
            &[],
            Durability::Durable,
            (Leaves::World, false),
        )
        .unwrap();
        let claimed = since();
        log.record_sealed(&read.receipt, None, None, None, None, None)
            .unwrap();
        let sealed = since();
        let child = log.child("nested").unwrap();
        child
            .start_child(ChildStart {
                existing: false,
                parent: "run_synced",
                step_id: "nested",
                skill: "child",
                method: "default",
                inputs: &JsonObject::new(),
                input_paths: &crate::services::InputPaths::default(),
                act: None,
                implementation: &implementation(),
                must_match: false,
                driver: None,
                model: crate::ModelName::Default,
                created_at: "2026-10-09T00:00:00.000Z",
                reach: runx_contracts::Reach::default(),
            })
            .unwrap();
        child
            .record_request("ask", 1, &approval("ask"), false)
            .unwrap();
        child
            .record_sealed(&read.receipt, None, None, None, None, None)
            .unwrap();
        let child_run = since();
        (progress, held, claimed, sealed, child_run)
    });
    assert_eq!(measured, (0, 1, 1, 1, 0));
}

#[test]
fn a_calls_packet_is_written_once_its_artifact_which_the_record_names_and_replay_reads() {
    let (_directory, store) = store();
    let log = RunLog::open(Arc::clone(&store), "run_held").unwrap();
    start(&log, &JsonObject::new());
    let mut made = step("run_held", "script/0");
    let data: JsonValue =
        serde_json::from_value(serde_json::json!({"lines": ["held once"]})).unwrap();
    made.contract.insert(
        "page".to_owned(),
        serde_json::from_value(serde_json::json!({"schema": "runx.page.v1", "data": data.clone()}))
            .unwrap(),
    );
    made.artifact_outputs = BTreeSet::from(["page".to_owned()]);
    let artifact = crate::services::persist_json_artifact(
        &store.project_dir().join(crate::paths::ARTIFACTS_DIR),
        "run_held",
        "calls",
        "script/0-page",
        &data,
        made.labels,
    )
    .unwrap();
    let outputs = [runx_contracts::RunCallOutput {
        output: "page".into(),
        artifact,
    }];
    log.record_call(&CallRecord {
        step_id: "script",
        attempt: 1,
        turn: None,
        index: 0,
        call_id: None,
        target: &CallTarget::Tool {
            tool: "data.digest".into(),
        },
        input: &JsonObject::new(),
        context: &[],
        outcome: &CallOutcome::Completed(Box::new(made.clone())),
        outputs: &outputs,
        standing: None,
        answers: &[],
        cancelled: false,
        inline_bound: Some(64 * 1024),
        reuse: None,
        reuse_identity: None,
        durability: crate::kernel::store::Durability::Ordered,
        effect: Leaves::World,
        links: false,
        given: runx_contracts::ArtifactLabels::CONFIGURED_MODEL,
    })
    .unwrap();

    // The record keeps the packet's place and the field it holds inline.
    let event = store
        .read_stream::<RunEvent>(&calls_key("run_held", "script", 1))
        .unwrap()
        .remove(0)
        .event;
    let RunEvent::Call(call) = event else {
        panic!("the call's event");
    };
    let CallOutcomeEvent::Completed { record, .. } = &call.outcome else {
        panic!("a completed call");
    };
    let held: RecordedStep = store.blob_json(record).unwrap();
    let page = held.contract.get("page").and_then(JsonValue::as_object);
    assert_eq!(
        page.and_then(|page| page.get("data")),
        Some(&JsonValue::Null)
    );
    assert_eq!(
        held.contract.get("verdict"),
        Some(&JsonValue::String("ok".to_owned()))
    );

    let replay = RunLog::open(Arc::clone(&store), "run_held").unwrap();
    let (bounded, _) = replay.script_step_calls("script", 1).unwrap();
    let CallOutcome::Completed(compact) = &bounded[0].outcome else {
        panic!("the script call replays completed");
    };
    assert_eq!(compact.contract, held.contract);
    assert_eq!(bounded[0].outputs, outputs);

    // A reader requesting the complete value still gets the original packet.
    let replayed = replay.calls("script", 1).unwrap();
    let CallOutcome::Completed(run) = &replayed[0].outcome else {
        panic!("the call replays completed");
    };
    assert_eq!(run.contract, made.contract);
}

/// What a run changed is read from its claims: a claim on the world a step
/// settled is done, one nothing settled is unknown, and a package's own store
/// state and a free read count as neither.
#[test]
fn a_runs_changes_are_its_claims_on_the_world_and_how_they_settled() {
    let workspace = tempfile::tempdir().unwrap();
    let (env, store) = project_env(&workspace);
    let log = RunLog::open(Arc::clone(&store), "run_changes").unwrap();
    start(&log, &JsonObject::new());
    for (step_id, leaves) in [
        ("send", Leaves::World),
        ("keep", Leaves::OwnState),
        ("look", Leaves::Nothing),
    ] {
        let retry = crate::execution::engine::unsettled_retry(
            log.address(&format!("{step_id}/retry")),
            &format!("step {step_id}"),
            runx_contracts::RetryResend::Safe,
        );
        log.record_claim(
            step_id,
            1,
            &retry,
            &[],
            crate::kernel::store::Durability::Durable,
            (leaves, false),
        )
        .unwrap();
    }
    let read = || changes(&env, workspace.path(), "run_changes").unwrap();
    assert_eq!(
        read(),
        RunChanges {
            done: 0,
            unknown: 1
        }
    );
    // The step went to its gate: what it claimed hadn't reached the world.
    log.record_request("send", 1, &approval("send.approval"), false)
        .unwrap();
    assert_eq!(read(), RunChanges::default());
    let retry = crate::execution::engine::unsettled_retry(
        log.address("send/retry"),
        "step send",
        runx_contracts::RetryResend::Safe,
    );
    log.record_claim(
        "send",
        1,
        &retry,
        &[],
        crate::kernel::store::Durability::Durable,
        (Leaves::World, false),
    )
    .unwrap();
    log.record_step(&step("run_changes", "send"), &[]).unwrap();
    assert_eq!(
        read(),
        RunChanges {
            done: 1,
            unknown: 0
        }
    );
    // Sent with its end unknown, a retry waits on the person. Another step
    // asked its approval, and its claim came after: a step claims only once
    // it's past its gate, so it was approved and may have sent before the
    // process died.
    let retry_of = |step_id: &str| {
        crate::execution::engine::unsettled_retry(
            log.address(&format!("{step_id}/retry")),
            &format!("step {step_id}"),
            runx_contracts::RetryResend::Unsafe,
        )
    };
    let claim = |step_id: &str| {
        log.record_claim(
            step_id,
            1,
            &retry_of(step_id),
            &[],
            crate::kernel::store::Durability::Durable,
            (Leaves::World, false),
        )
        .unwrap();
    };
    claim("mail");
    log.record_request("mail", 1, &retry_of("mail"), false)
        .unwrap();
    log.record_request("post", 1, &approval("post.approval"), false)
        .unwrap();
    claim("post");
    // Approved at its gate, sent, and its end unknown: a retry waits.
    log.record_request("ship", 1, &approval("ship.approval"), false)
        .unwrap();
    claim("ship");
    log.record_request("ship", 1, &retry_of("ship"), false)
        .unwrap();
    // A script's calls claim before admission too. Its approval gate proves
    // nothing was dispatched, even if the run later seals blocked. A new
    // claim after approval, or a retry request, still means an unknown effect.
    let call = |index, outcome: &CallOutcome| {
        log.record_call(&CallRecord {
            step_id: "script",
            attempt: 1,
            turn: None,
            index,
            call_id: None,
            target: &CallTarget::Tool {
                tool: "fs.write".into(),
            },
            context: &[],
            input: &JsonObject::new(),
            outcome,
            outputs: &[],
            standing: None,
            answers: &[],
            cancelled: false,
            inline_bound: None,
            reuse: None,
            reuse_identity: None,
            durability: crate::kernel::store::Durability::Durable,
            effect: Leaves::World,
            links: false,
            given: runx_contracts::ArtifactLabels::CONFIGURED_MODEL,
        })
        .unwrap();
    };
    let pending = |request: ResolutionRequest| {
        let value = serde_json::to_value(&request).unwrap();
        PendingRequest {
            id: value["id"].as_str().unwrap().to_owned(),
            digest: request_digest(&request).unwrap(),
            value: serde_json::from_value(value).unwrap(),
            changes: false,
        }
    };
    let retry = CallOutcome::Claimed(pending(retry_of("script")));
    for index in 0..3 {
        call(index, &retry);
        call(
            index,
            &CallOutcome::Pending(pending(approval("script.approval"))),
        );
    }
    assert_eq!(read().unknown, 3, "only the fixed-step claims remain");
    call(1, &retry);
    call(2, &retry);
    call(2, &CallOutcome::Pending(pending(retry_of("script"))));
    assert_eq!(read().unknown, 5, "dispatched calls remain unresolved");
    let mut receipt = workflow_receipt(
        RunScope {
            run_id: "run_changes",
            workflow_name: "changes",
        },
        &[step("run_changes", "send")],
        "2026-10-09T00:00:00.000Z",
        signature().signature_policy(),
    )
    .unwrap();
    // The person closes the run. How it ended settles none of its claims:
    // each that may have reached the world stays unknown (Codex, upgrade
    // review, finding 12).
    receipt.seal.outcome = runx_contracts::RunOutcome::Declined;
    log.record_sealed(&receipt, None, None, None, None, None)
        .unwrap();
    assert_eq!(
        read(),
        RunChanges {
            done: 1,
            unknown: 5
        }
    );
}

/// A run an earlier runx started goes on under this one, unless it has an
/// act in flight whose end runx doesn't know. Then it's stranded: this runx
/// says so from its record before anything moves, refuses its answer before
/// writing it, so nothing is delivered that no driver could take, and refuses
/// to start it again by its id before binding anything. A run this runx
/// started isn't, and neither is one that has ended, whose answer is refused
/// as ended.
#[test]
fn a_run_an_earlier_runx_started_with_an_act_in_flight_is_stranded_and_its_answer_refused() {
    let root = tempfile::tempdir().expect("tempdir");
    let env = BTreeMap::from([
        ("RUNX_CWD".to_owned(), root.path().display().to_string()),
        (
            "RUNX_HOME".to_owned(),
            root.path().join("home").display().to_string(),
        ),
    ]);
    let store =
        KernelStore::for_project(&crate::RunxPaths::resolve(&env, root.path())).expect("store");
    let older = RunLog::open(Arc::clone(&store), "run_older").expect("open");
    start(&older, &JsonObject::new());
    let asked = approval("write.approval");
    older
        .record_request("write", 1, &asked, false)
        .expect("request");
    // Waiting at a gate with nothing under way, it goes on under this runx.
    assert_eq!(
        stranded(&env, root.path(), "run_older").expect("read"),
        None
    );
    // An act it sent, whose end runx doesn't know, holds it to its own runx.
    let retry = crate::execution::engine::unsettled_retry(
        older.address("send/retry"),
        "step send",
        runx_contracts::RetryResend::Unsafe,
    );
    older
        .record_claim(
            "send",
            1,
            &retry,
            &[],
            crate::kernel::store::Durability::Durable,
            (Leaves::World, false),
        )
        .expect("claim");
    let found = stranded(&env, root.path(), "run_older")
        .expect("read")
        .expect("stranded");
    assert_eq!(found.started_by, "sha256:runtime");

    let answering = |log: &RunLog| crate::execution::orchestrator::Answers {
        document: runx_contracts::ResumeDocument {
            approvals: BTreeMap::from([(
                log.address("write.approval"),
                runx_contracts::BoundApproval {
                    request_digest: request_digest(&asked).expect("digest").into(),
                    approved: Some(true),
                    reason: None,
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
    };
    let refused = crate::execution::skill_front::deliver_answers(
        "run_older",
        &env,
        root.path(),
        &answering(&older),
    )
    .err()
    .map(|error| error.to_string())
    .unwrap_or_default();
    assert!(refused.contains("an act of its was under way"), "{refused}");
    assert_eq!(
        store
            .version::<inbox::InboxEvent>("run_older")
            .expect("inbox"),
        0,
        "nothing was delivered"
    );
    // Its skill isn't even there: the refusal comes before anything binds.
    let again = crate::execution::skill_front::bind_skill_run(
        &crate::SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: root.path().join("skills/triage"),
            receipt_dir: None,
            run_id: Some("run_older".to_owned()),
            answers: None,
            inputs: JsonObject::new(),
            env: env.clone(),
            cwd: root.path().to_path_buf(),
            drive: crate::execution::orchestrator::DrivePolicy::default(),
        },
        &crate::execution::skill_front::SkillRunOverrides::default(),
        &crate::RuntimeEffectRegistry::default(),
        None,
        None,
    )
    .err()
    .map(|error| error.to_string())
    .unwrap_or_default();
    assert!(again.contains("an act of its was under way"), "{again}");

    let current = RunLog::open(Arc::clone(&store), "run_current").expect("open");
    current
        .begin(StartRequest {
            skill: "triage",
            skill_path: "skills/triage",
            execution_workspace: None,
            method: "default",
            description: None,
            package_digest: "sha256:package",
            closure_digest: "sha256:closure",
            bundled: None,
            inputs: &JsonObject::new(),
            input_paths: &crate::services::InputPaths::default(),
            context: &CallerContext::default(),
            run_authority: None,
            act: None,
            driver: RunDriver::Attached,
            model: &crate::ModelName::Default,
            prepared: None,
            purchase: None,
            implementation: &crate::implementation::runtime_alone(),
            ran_on: runx_contracts::RanOn::Local,
            created_at: "2026-10-09T00:00:00.000Z",
        })
        .expect("begin");
    assert_eq!(
        stranded(&env, root.path(), "run_current").expect("read"),
        None
    );
    current
        .record_request("write", 1, &asked, false)
        .expect("request");
    let receipt = workflow_receipt(
        RunScope {
            run_id: "run_current",
            workflow_name: "triage",
        },
        &[],
        "2026-10-09T00:00:00.000Z",
        signature().signature_policy(),
    )
    .expect("receipt");
    current
        .record_sealed(&receipt, None, None, None, None, None)
        .expect("seal");
    let ended = crate::execution::skill_front::deliver_answers(
        "run_current",
        &env,
        root.path(),
        &answering(&current),
    )
    .err()
    .map(|error| error.to_string())
    .unwrap_or_default();
    assert!(ended.contains("has ended"), "{ended}");
    assert_eq!(
        store
            .version::<inbox::InboxEvent>("run_current")
            .expect("inbox"),
        0,
        "nothing was delivered to the run that ended"
    );
}

/// A call a script made to its own package replays as a package test with
/// what a model gave its child's turns: an agent host's answers, or runx's
/// own drive's of its model, which runx records as its own and keeps a model
/// call beside. An answer recorded as runx's with no model call beside it is
/// no model's, and the call isn't replayed. A child that runs a skill as a
/// step carries that skill's answers up on the step, and each is judged by
/// the turn that asked it, in the skill's own run.
#[test]
fn a_call_replays_with_what_a_model_gave_its_turns_whoever_drove_them() {
    for (by, modelled, composed, replays) in [
        (runx_contracts::Actor::mcp_agent(), false, false, true),
        (runx_contracts::Actor::Runx, true, false, true),
        (runx_contracts::Actor::Runx, false, false, false),
        (runx_contracts::Actor::Runx, true, true, true),
        (runx_contracts::Actor::Runx, false, true, false),
    ] {
        let workspace = tempfile::tempdir().unwrap();
        let env = BTreeMap::from([(
            crate::paths::RUNX_PROJECT_DIR_ENV.to_owned(),
            workspace.path().join(".runx").display().to_string(),
        )]);
        let paths = crate::paths::RunxPaths::resolve(&env, workspace.path());
        let store = KernelStore::for_project(&paths).unwrap();
        let root = RunLog::open(Arc::clone(&store), "run_relay").unwrap();
        start(&root, &JsonObject::new());
        let inputs = JsonObject::from([("reply".to_owned(), JsonValue::String("Yes.".to_owned()))]);
        let child = root.child("relay/1").unwrap();
        child
            .start_child(ChildStart {
                existing: false,
                parent: "run_relay",
                step_id: "relay/1",
                skill: "triage",
                method: "read",
                inputs: &inputs,
                input_paths: &crate::services::InputPaths::default(),
                act: None,
                implementation: &implementation(),
                must_match: true,
                reach: runx_contracts::Reach::default(),
                driver: None,
                model: crate::ModelName::Default,
                created_at: "2026-10-09T00:00:00.000Z",
            })
            .unwrap();
        let call: runx_contracts::ModelCall = serde_json::from_value(serde_json::json!({
            "round": 1,
            "model": "fixture-model",
            "started_at": "2026-11-21T00:00:00Z",
            "ended_at": "2026-11-21T00:00:01Z",
            "outcome": {"as": "replied"},
        }))
        .unwrap();
        let said: JsonValue = serde_json::from_value(
            serde_json::json!({"interpretation": {"disposition": "interest"}}),
        )
        .unwrap();
        let answer = Answer {
            request_id: if composed {
                "relay/1/extract#extract"
            } else {
                "relay/1#extract"
            }
            .to_owned(),
            request_digest: "sha256:request".to_owned(),
            value: said.clone(),
            by: by.clone(),
            input_digest: Some("sha256:input".to_owned()),
            gate: None,
        };
        // Composed, the turn is asked in the skill the child runs as its
        // step, where its model call is kept.
        let asking = if composed {
            let nested = child.child("extract").unwrap();
            nested
                .start_child(ChildStart {
                    existing: false,
                    parent: child.run_id(),
                    step_id: "extract",
                    skill: "extract",
                    method: "extract",
                    inputs: &inputs,
                    input_paths: &crate::services::InputPaths::default(),
                    act: None,
                    implementation: &implementation(),
                    must_match: true,
                    reach: runx_contracts::Reach::default(),
                    driver: None,
                    model: crate::ModelName::Default,
                    created_at: "2026-10-09T00:00:00.000Z",
                })
                .unwrap();
            nested
                .record_step(
                    &step(nested.run_id(), "extract"),
                    std::slice::from_ref(&answer),
                )
                .unwrap();
            nested
        } else {
            child.clone()
        };
        if modelled {
            asking.record_model_call("extract", 1, &call, None).unwrap();
        }
        let extract = step(child.run_id(), "extract");
        child
            .record_step(&extract, std::slice::from_ref(&answer))
            .unwrap();
        let sealed = workflow_receipt(
            RunScope {
                run_id: child.run_id(),
                workflow_name: "triage",
            },
            &[extract],
            "2026-10-09T00:00:00.000Z",
            signature().signature_policy(),
        )
        .unwrap();
        child
            .record_sealed(&sealed, None, None, None, None, None)
            .unwrap();
        let mut called = step("run_relay", "relay");
        called.nested_receipts = vec![sealed];
        let pinned = called.receipt.id.to_string();
        root.record_call(&CallRecord {
            step_id: "relay",
            attempt: 1,
            turn: None,
            index: 1,
            call_id: None,
            target: &CallTarget::Skill {
                skill: ".#read".into(),
                method: None,
                bound: None,
            },
            context: &[],
            input: &inputs,
            outcome: &CallOutcome::Completed(Box::new(called)),
            outputs: &[],
            standing: None,
            answers: &[],
            cancelled: false,
            inline_bound: None,
            reuse: None,
            reuse_identity: None,
            durability: crate::kernel::store::Durability::Ordered,
            effect: Leaves::World,
            links: false,
            given: runx_contracts::ArtifactLabels::CONFIGURED_MODEL,
        })
        .unwrap();

        let replayed = reproduction(
            &paths,
            "run_relay",
            &pinned,
            "skills/triage",
            Some("relay/1"),
        );
        if replays {
            let (reproduced, host) = replayed.unwrap_or_else(|error| panic!("{by:?}: {error}"));
            assert_eq!(reproduced.method, "read", "{by:?}");
            let turn = if composed {
                "extract#extract"
            } else {
                "extract"
            };
            assert_eq!(host.answers.get(turn), Some(&said), "{by:?}");
        } else {
            let Err(refused) = replayed else {
                panic!("an answer no model gave is refused");
            };
            let refused = refused.to_string();
            assert!(
                refused.contains("an answer other than a model's output"),
                "{refused}"
            );
        }
    }
}

/// What the person did reaches the call that waited on them from any depth:
/// an approval a run two below it consumed is read as its own.
#[test]
fn what_the_person_did_is_read_from_a_run_at_any_depth_below() {
    let (_root, store) = store();
    let parent = RunLog::open(Arc::clone(&store), "run_deep").unwrap();
    start(&parent, &JsonObject::new());
    let begin = |log: &RunLog, parent: &str, step_id: &str| {
        log.start_child(ChildStart {
            existing: false,
            parent,
            step_id,
            skill: step_id,
            method: "default",
            inputs: &JsonObject::new(),
            input_paths: &crate::services::InputPaths::default(),
            act: None,
            implementation: &implementation(),
            must_match: true,
            reach: runx_contracts::Reach::default(),
            driver: None,
            model: crate::ModelName::Default,
            created_at: "2026-10-09T00:00:00.000Z",
        })
        .unwrap();
    };
    let child = parent.child("review").unwrap();
    begin(&child, "run_deep", "review");
    let grandchild = child.child("send").unwrap();
    begin(&grandchild, "run_deep/review", "send");
    // The run two below consumes the person's approval, and each run above
    // records the step that ran the one below it.
    grandchild
        .record_step(
            &step("run_deep/review/send", "approve"),
            &[Answer {
                request_id: "send.approval".to_owned(),
                request_digest: request_digest(&approval("send.approval")).unwrap(),
                value: JsonValue::Object(JsonObject::from([(
                    "approved".to_owned(),
                    JsonValue::Bool(true),
                )])),
                by: runx_contracts::Actor::person_at_terminal("person".into()),
                input_digest: None,
                gate: None,
            }],
        )
        .unwrap();
    child
        .record_step(&step("run_deep/review", "send"), &[])
        .unwrap();
    assert_eq!(
        person_did(&store, "run_deep/review").unwrap(),
        ["The person approved it."]
    );
    // A run nothing below answered in says nothing.
    assert!(
        person_did(&store, "run_deep/review/none")
            .unwrap()
            .is_empty()
    );
}

/// Every model of run `run_id` of the workspace at `workspace`, read at one
/// moment of its store: with what the store keeps when `kept`, and worked
/// out afresh when not.
fn models(
    env: &BTreeMap<String, String>,
    workspace: &std::path::Path,
    run_id: &str,
    kept: bool,
) -> (
    RunGlance,
    RunStanding,
    Arc<RunJudged>,
    runx_contracts::views::RunView,
) {
    let store =
        KernelStore::for_project(&crate::paths::RunxPaths::resolve(env, workspace)).unwrap();
    let read = |read: &crate::kernel::store::Read<'_>| -> Result<_, RunRecordError> {
        let standing = super::run_standing(read, env, workspace, run_id)?;
        let judged = super::run_judged(read, &standing)?;
        Ok((
            super::glance(read, run_id)?,
            standing,
            judged,
            super::run_view(read, env, workspace, run_id)?,
        ))
    };
    if kept {
        store.read(read)
    } else {
        store.read_afresh(read)
    }
    .unwrap()
}

/// Each model of a run, folded on as its record moves, is the model worked
/// out whole from the record at every point: as it starts, asks, is
/// answered, ends a step and seals.
#[test]
fn a_runs_models_folded_on_are_its_models_worked_out_whole() {
    let workspace = tempfile::tempdir().unwrap();
    let (env, store) = project_env(&workspace);
    let at = workspace.path();
    let log = RunLog::open(Arc::clone(&store), "run_models").unwrap();
    // Kept across every point, so each read folds on from the one before.
    store.keep_models();
    let same = |when: &str| {
        let held = models(&env, at, "run_models", true);
        assert!(store.models_kept() > 0, "{when}: the models are kept");
        assert_eq!(held, models(&env, at, "run_models", false), "{when}");
    };
    start(&log, &JsonObject::new());
    same("started");
    let asked = approval("ask/1");
    record_call(&log, "ask", 1, &pending(&asked));
    same("its call asks");
    // The same call made again in a later attempt, with another input.
    let input = |path: &str| {
        JsonObject::from_iter([("path".to_owned(), JsonValue::String(path.to_owned()))])
    };
    record_call_in(
        &log,
        "copy",
        1,
        1,
        &input("a.txt"),
        &pending(&approval("copy/1")),
    );
    same("a call's first attempt");
    record_call_in(
        &log,
        "copy",
        2,
        1,
        &input("b.txt"),
        &pending(&approval("copy/1")),
    );
    same("the call made again");
    log.record_answer(&persons_answer(&asked, "ask/1")).unwrap();
    same("the person answers");
    let read = step("run_models", "ask");
    log.record_step(&read, &[]).unwrap();
    same("its step ends");
    let receipt = workflow_receipt(
        RunScope {
            run_id: "run_models",
            workflow_name: "models",
        },
        &[read],
        "2026-10-09T00:00:00.000Z",
        signature().signature_policy(),
    )
    .unwrap();
    log.record_sealed(&receipt, None, None, None, None, None)
        .unwrap();
    same("it seals");
}

/// Whether a driver holds a run is read as the run is shown, never kept
/// with its models: a run its driver held, read again once the driver lets
/// it go, with nothing committed between, is driven by nobody and waits on
/// the person.
#[test]
fn a_run_its_driver_let_go_is_shown_driven_by_nobody() {
    let workspace = tempfile::tempdir().unwrap();
    let (env, store) = project_env(&workspace);
    let at = workspace.path();
    let log = RunLog::open(Arc::clone(&store), "run_driven").unwrap();
    start(&log, &JsonObject::new());
    log.record_request("send", 1, &approval("send.approval"), false)
        .unwrap();
    let paths = crate::paths::RunxPaths::resolve(&env, at);
    let waits = || {
        let standing = run_standing(&env, at, "run_driven").unwrap();
        let judged = run_judged(&env, at, &standing).unwrap();
        (standing.run.driven, standing.waits(&judged))
    };
    let lock = DriverLock::acquire(&paths, "run_driven").unwrap();
    assert_eq!(waits(), (true, RunWaits::Driving));
    let position = store.position().unwrap();
    drop(lock);
    assert_eq!(store.position().unwrap(), position, "nothing was committed");
    assert_eq!(waits(), (false, RunWaits::Person));
}

/// The test binary, run as another process, holds the driver lock of run
/// `RUNX_HOLD_LOCK_RUN` in the workspace at `RUNX_HOLD_LOCK_AT`, says so on
/// its error output (the tests' own lines go to the other),
/// and holds it until it's killed. Run alone, it does nothing.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "a test reads the environment it runs in, never a run's"
)]
fn another_process_drives_a_run() {
    let (Some(at), Ok(run)) = (
        std::env::var_os("RUNX_HOLD_LOCK_AT"),
        std::env::var("RUNX_HOLD_LOCK_RUN"),
    ) else {
        return;
    };
    let at = std::path::PathBuf::from(at);
    let env = BTreeMap::from([(
        crate::paths::RUNX_PROJECT_DIR_ENV.to_owned(),
        at.join(".runx").display().to_string(),
    )]);
    let _lock = DriverLock::acquire(&crate::paths::RunxPaths::resolve(&env, &at), &run).unwrap();
    std::io::Write::write_all(&mut std::io::stderr(), b"held\n").unwrap();
    // Held until this process is killed: its input never ends first.
    let _ = std::io::Read::read_to_end(&mut std::io::stdin(), &mut Vec::new());
}

/// A run another process drives is shown driven, and once that process is
/// killed, with nothing committed, what showed it driven no longer stands
/// and the run is shown driven by nobody.
#[test]
fn a_run_whose_driver_was_killed_is_shown_driven_by_nobody() {
    use std::io::BufRead as _;
    let workspace = tempfile::tempdir().unwrap();
    let (env, store) = project_env(&workspace);
    let at = workspace.path();
    let log = RunLog::open(Arc::clone(&store), "run_killed").unwrap();
    start(&log, &JsonObject::new());
    log.record_request("send", 1, &approval("send.approval"), false)
        .unwrap();
    let mut driver = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "execution::run_record::tests::another_process_drives_a_run",
            "--test-threads=1",
            "--nocapture",
        ])
        .env("RUNX_HOLD_LOCK_AT", at)
        .env("RUNX_HOLD_LOCK_RUN", "run_killed")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = std::io::BufReader::new(driver.stderr.take().unwrap()).lines();
    assert!(
        said.any(|line| line.is_ok_and(|line| line == "held")),
        "the driver took its lock"
    );
    // The view's models are kept across both reads, as the always-on keeps
    // them: whether a driver holds the run is read as it's shown, never kept.
    store.keep_models();
    let driven = || {
        store
            .read(|read| super::run_view(read, &env, at, "run_killed"))
            .unwrap()
            .run
            .driven
    };
    assert!(driven(), "shown driven while its driver holds it");
    let position = store.position().unwrap();
    driver.kill().unwrap();
    driver.wait().unwrap();
    assert_eq!(store.position().unwrap(), position, "nothing was committed");
    assert!(store.models_kept() > 0, "its models are still kept");
    assert!(!driven(), "shown driven by nobody, from the same models");
}

/// A run its driver sealed is shown driven while the driver holds it still,
/// and driven by nobody once the driver lets it go: whoever waits for a
/// sealed run's driver to let go before reading its result reads it then.
#[test]
fn a_sealed_run_is_shown_driven_while_its_driver_holds_it() {
    let workspace = tempfile::tempdir().unwrap();
    let (env, store) = project_env(&workspace);
    let at = workspace.path();
    let log = RunLog::open(Arc::clone(&store), "run_sealing").unwrap();
    start(&log, &JsonObject::new());
    let paths = crate::paths::RunxPaths::resolve(&env, at);
    let lock = DriverLock::acquire(&paths, "run_sealing").unwrap();
    let read = step("run_sealing", "ask");
    log.record_step(&read, &[]).unwrap();
    let receipt = workflow_receipt(
        RunScope {
            run_id: "run_sealing",
            workflow_name: "models",
        },
        &[read],
        "2026-10-09T00:00:00.000Z",
        signature().signature_policy(),
    )
    .unwrap();
    log.record_sealed(&receipt, None, None, None, None, None)
        .unwrap();
    let shown = || {
        let standing = run_standing(&env, at, "run_sealing").unwrap();
        (standing.run.state, standing.run.driven)
    };
    assert_eq!(shown(), (RunState::Sealed, true));
    drop(lock);
    assert_eq!(shown(), (RunState::Sealed, false));
}

/// A run's models no read asked for in the last two turns are let go when
/// their keeper sweeps, and worked out whole again as a cold read gives
/// them; a model a read asks for in every turn is kept however the sweeps
/// fall.
#[test]
fn a_model_no_read_asks_for_is_let_go_and_worked_out_whole_again() {
    let workspace = tempfile::tempdir().unwrap();
    let (env, store) = project_env(&workspace);
    let at = workspace.path();
    for run in ["run_swept_a", "run_swept_b"] {
        let log = RunLog::open(Arc::clone(&store), run).unwrap();
        start(&log, &JsonObject::new());
        record_call(&log, "ask", 1, &pending(&approval("ask/1")));
    }
    store.keep_models();
    let held = models(&env, at, "run_swept_a", true);
    let kept_of_one = store.models_kept();
    for _ in 0..3 {
        models(&env, at, "run_swept_b", true);
        store.sweep();
    }
    assert_eq!(
        store.models_kept(),
        kept_of_one,
        "run_swept_b's alone are kept"
    );
    assert_eq!(
        models(&env, at, "run_swept_a", true),
        held,
        "run_swept_a's, worked out whole again"
    );
    assert_eq!(held, models(&env, at, "run_swept_a", false));
}

#[test]
fn workspace_evidence_has_one_strict_representation() {
    let (_root, store) = store();
    let log = RunLog::open(store, "run_relative").unwrap();
    start(&log, &JsonObject::new());
    let document = serde_json::to_value(log.start_and_seal().unwrap().0.unwrap()).unwrap();
    for value in [
        serde_json::Value::Null,
        serde_json::json!(true),
        serde_json::json!("relative"),
    ] {
        let mut malformed = document.clone();
        malformed["execution_workspace"] = value;
        assert!(serde_json::from_value::<super::Started>(malformed).is_err());
    }
    for value in [
        serde_json::Value::Null,
        serde_json::json!(true),
        serde_json::json!("/original"),
    ] {
        let mut malformed = document.clone();
        malformed["project_relative"] = value;
        malformed["execution_workspace"] = serde_json::json!(".");
        assert!(serde_json::from_value::<super::Started>(malformed).is_err());
    }
}

#[test]
fn confirming_an_earlier_start_does_not_answer_the_approval() {
    for relative in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().canonicalize().unwrap();
        let env = BTreeMap::from([("RUNX_CWD".into(), cwd.display().to_string())]);
        let paths = crate::RunxPaths::resolve(&env, &cwd);
        let store = KernelStore::for_project(&paths).unwrap();
        let source = RunLog::open(Arc::clone(&store), "run_fixture").unwrap();
        start(&source, &JsonObject::new());
        let mut started = source.start_and_seal().unwrap().0.unwrap();
        started.skill_path = if relative {
            "skills/triage".to_owned()
        } else {
            cwd.join("skills/triage").display().to_string()
        };
        let digest = started.closure_digest.clone();
        let id = "run_original";
        let log = RunLog::open(Arc::clone(&store), id).unwrap();
        log.append_first(RunEvent::Started(started), vec![])
            .unwrap();
        log.record_request("send", 1, &approval("send.approval"), false)
            .unwrap();
        let pending = waiting_ids(&store, id);
        assert!(!pending.is_empty());
        assert!(confirm_workspace(&paths, id, &cwd, "wrong").is_err());
        assert!(confirm_workspace(&paths, id, &cwd.join("other"), &digest).is_err());
        {
            let _driver = DriverLock::acquire(&paths, id).unwrap();
            assert!(confirm_workspace(&paths, id, &cwd, &digest).is_err());
        }
        confirm_workspace(&paths, id, &cwd, &digest).unwrap();
        assert!(confirm_workspace(&paths, id, &cwd, &digest).is_err());
        assert_eq!(waiting_ids(&store, id), pending);
        let reopened = RunLog::open(store, id).unwrap();
        let confirmed = reopened.start_and_seal().unwrap().0.unwrap();
        assert_eq!(
            confirmed.execution_workspace.as_deref(),
            Some(cwd.as_path())
        );
        assert_eq!(confirmed.closure_digest, digest);
    }
}
