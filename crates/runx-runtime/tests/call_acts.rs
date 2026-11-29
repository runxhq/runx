#![allow(clippy::expect_used, clippy::unwrap_used)]

//! A governed call's act, end to end: the invoker states `$run.act`, an operation
//! step binds it into its call's `act:`, and the call's own receipt seals the
//! act with the authority admission derived and the effect its operation
//! declares. A call in a child run is decided at its address.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use runx_contracts::{ActForm, DecisionChoice, Receipt, ReferenceType};
use runx_runtime::{TestReplayError, TestReplayOutput, run_test_fixture};

/// An act's legitimacy as its receipt states it.
fn legitimacy(act: &runx_contracts::ReceiptAct) -> String {
    serde_json::to_value(&act.intent.legitimacy)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

const SKILL: &str = r#"
minimum_runx: 0.12.0
default_method: stated
methods:
  stated:
    inputs:
      channel_locator: {type: string}
      text: {type: string}
      thread: {type: string}
      previous: {type: string, optional: true}
      form: {type: string, optional: true}
    steps:
      - id: post
        operation: fixture/chat/channel.post
        idempotency_key: post-1
        approval: {reason: Approve this exact post., type: chat_message}
        inputs: {channel_locator: $input.channel_locator, text: $input.text}
        act:
          form: $input.form
          purpose: $run.act.purpose
          reason: $run.act.reason
          target: $input.thread
          previous: $input.previous
  forwarded:
    inputs:
      channel_locator: {type: string}
      text: {type: string}
    steps:
      - id: post
        operation: fixture/chat/channel.post
        idempotency_key: post-1
        approval: {reason: Approve this exact post., type: chat_message}
        inputs: {channel_locator: $input.channel_locator, text: $input.text}
        act: $run.act
  turn:
    steps:
      - id: turn
        agent: turn
        calls:
          operations: [fixture/chat/channel.post]
        inputs: $input
        outputs:
          answer: {type: string}
"#;

const MANUAL: &str = "---\nname: call-acts\ndescription: call-acts fixture.\n---\n# Call acts\n\n## Agent task: turn\n\nTurn.\n";

const PREVIOUS: &str = "sha256:1111111111111111111111111111111111111111111111111111111111111111";
const EFFECT: &str = "chat://T123/C456/1750000000.000001";

struct Case<'a> {
    name: &'a str,
    method: &'a str,
    inputs: &'a str,
    act: &'a str,
    status: &'a str,
}

#[expect(
    clippy::disallowed_methods,
    reason = "a test reads the environment it runs in, never a run's"
)]
fn run(root: &Path, case: &Case<'_>) -> Result<TestReplayOutput, TestReplayError> {
    crate::support::plugin_with_fixture_connectors(root, &["fixture/chat", "fixture/forge"])
        .unwrap();
    let skill = root.join("call-acts");
    std::fs::create_dir_all(skill.join("tests")).unwrap();
    std::fs::write(skill.join("SKILL.md"), MANUAL).unwrap();
    std::fs::write(skill.join("run.yaml"), SKILL).unwrap();
    let path: PathBuf = skill.join("tests").join(format!("{}.yaml", case.name));
    std::fs::write(
        &path,
        format!(
            r#"name: {name}
method: {method}
inputs:
  channel_locator: chat://T123/C456
  text: Deploy finished.
{inputs}
host:
{act}
  approvals:
    post: true
providers:
  hosted:
    principal_id: operator-fixture
    grant:
      grant_id: call-acts-fixture
      provider: fixture/chat
      scopes: [channel.post]
    operations:
      - operation: channel.post
        target: chat://T123/C456
        access: mutate
        result:
          message_locator: {EFFECT}
          conversation_locator: chat://T123/C456
expect:
  status: {status}
"#,
            name = case.name,
            method = case.method,
            inputs = case.inputs,
            act = case.act,
            status = case.status,
        ),
    )
    .unwrap();
    let env = std::env::var("PATH")
        .ok()
        .map(|path| BTreeMap::from([("PATH".to_owned(), path)]))
        .unwrap_or_default();
    run_test_fixture(path, env)
}

fn post(output: &TestReplayOutput) -> &Receipt {
    &output
        .steps
        .iter()
        .find(|step| step.step_id == "post")
        .expect("the post step ran")
        .receipt
}

#[test]
fn the_invokers_act_is_sealed_in_the_call_receipt_with_admitted_authority_and_effect() {
    let root = tempfile::tempdir().unwrap();
    let output = run(
        root.path(),
        &Case {
            name: "stated",
            method: "stated",
            inputs: &format!(
                "  thread: forge://acme/app/issues/7\n  form: reply\n  previous: \"{PREVIOUS}\""
            ),
            act: "  act:\n    purpose: Tell the channel the deploy finished\n    reason: The release went out cleanly.",
            status: "sealed",
        },
    )
    .expect("the case seals");
    let receipt = post(&output);
    assert_eq!(receipt.acts.len(), 1, "one act per call receipt");
    let act = &receipt.acts[0];
    assert_eq!(act.form, ActForm::Reply);
    assert_eq!(
        act.intent.purpose.as_str(),
        "Tell the channel the deploy finished"
    );
    assert_eq!(act.reason.as_deref(), Some("The release went out cleanly."));
    // Legitimacy is the execution term admission derived, never prose.
    let term = receipt.authority.terms.first().expect("the admitted term");
    assert_eq!(
        legitimacy(act),
        format!("runx:authority_term:{}", term.term_id)
    );
    // Who acted is admission's: the term's principal, under its grant.
    assert_eq!(
        Some(&term.principal_ref),
        receipt.authority.actor_ref.as_ref()
    );
    // Admission observes the approval and derives the term at the run's
    // clock, which a test replay fixes, so the receipt is the same each run.
    let derivation = receipt
        .authority
        .derivations
        .first()
        .expect("the term's derivation");
    let at = receipt.created_at.as_str();
    assert_eq!(derivation.derived_at.as_str(), at);
    assert!(
        derivation
            .proofs
            .iter()
            .all(|proof| proof.checked_at.as_str() == at)
    );
    assert!(!term.approvals.is_empty());
    assert!(
        term.approvals
            .iter()
            .all(|approval| approval.approved_at.as_ref().map(|at| at.as_str()) == Some(at))
    );
    assert!(
        receipt
            .authority
            .grant_refs
            .iter()
            .any(|grant| grant.reference_type == ReferenceType::Grant)
    );
    // The act names the connector operation it ran, exactly as admission
    // bound it, inside the signed body.
    let operation = act.operation.as_ref().expect("the admitted operation");
    let chat = runx_runtime::ConnectorScope::at(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/plugins/kernel"),
    )
    .unwrap()
    .connector("fixture/chat")
    .unwrap();
    assert_eq!(operation.connector, chat.name);
    assert_eq!(operation.manifest_digest, chat.manifest_digest);
    assert_eq!(operation.connector_digest, chat.connector_digest);
    assert_eq!(operation.operation.as_str(), "channel.post");
    let mut altered = receipt.clone();
    if let Some(sealed) = altered.acts[0].operation.as_mut() {
        sealed.connector_digest = sealed.manifest_digest.clone();
    }
    assert_ne!(
        runx_receipts::canonical_receipt_body_digest(&altered).unwrap(),
        receipt.digest.as_str(),
        "the signature covers the operation the act names"
    );
    // The target is classified by the connectors' declared references.
    let target = act.target_refs.first().expect("the act's target");
    assert_eq!(target.uri.as_str(), "forge://acme/app/issues/7");
    assert_eq!(target.reference_type, ReferenceType::Thread);
    // The effect is the one the operation declares, of its declared kind.
    let effect = act
        .artifact_refs
        .iter()
        .find(|reference| reference.uri.as_str() == EFFECT)
        .expect("the declared effect");
    assert_eq!(effect.reference_type, ReferenceType::Thread);
    assert_eq!(effect.provider.as_deref(), Some("fixture/chat"));
    // The receipt the act follows is the act's own statement, never the
    // receipt's committed lineage.
    assert_eq!(
        act.previous
            .as_ref()
            .map(|previous| previous.uri.to_string()),
        Some(format!("runx:receipt:{PREVIOUS}"))
    );
    assert!(receipt.lineage.children.is_empty());
}

#[test]
fn a_whole_act_forwards_the_invokers_and_an_absent_one_leaves_the_operations_observation() {
    let root = tempfile::tempdir().unwrap();
    let forwarded = run(
        root.path(),
        &Case {
            name: "forwarded",
            method: "forwarded",
            inputs: "",
            act: "  act:\n    purpose: Forward the invoker's act\n    decision: monitor",
            status: "sealed",
        },
    )
    .expect("the case seals");
    let receipt = post(&forwarded);
    assert_eq!(
        receipt.acts[0].intent.purpose.as_str(),
        "Forward the invoker's act"
    );
    // The decision is the act's: the invoker's, carried by the act it forwards.
    assert_eq!(receipt.decisions[0].choice, DecisionChoice::Monitor);
    assert_eq!(receipt.decisions[0].selected_act_id, receipt.acts[0].id);

    let absent = run(
        root.path(),
        &Case {
            name: "absent",
            method: "forwarded",
            inputs: "",
            act: "",
            status: "sealed",
        },
    )
    .expect("the case seals");
    let receipt = post(&absent);
    let act = &receipt.acts[0];
    assert_eq!(act.form, ActForm::Observation);
    // Unstated, its purpose is what the operation declares it does.
    assert_eq!(act.intent.purpose.as_str(), "Post a message to a channel.");
    let term = receipt.authority.terms.first().expect("the admitted term");
    assert_eq!(
        legitimacy(act),
        format!("runx:authority_term:{}", term.term_id),
        "a governed call is legitimate by its term, stated act or not"
    );
    assert!(act.target_refs.is_empty());
    assert!(
        act.artifact_refs
            .iter()
            .any(|reference| reference.uri.as_str() == EFFECT),
        "an effect is the call's, whether or not its act is stated"
    );
    assert!(
        receipt.decisions.is_empty(),
        "no decision is sealed when none is stated"
    );
}

#[test]
fn an_act_outside_its_shape_refuses_the_call_before_admission() {
    let root = tempfile::tempdir().unwrap();
    // Nothing is admitted, so nothing reaches the provider and no call
    // receipt is sealed.
    for (name, inputs, act, refused) in [
        (
            "revision",
            "  thread: forge://acme/app/issues/7\n  form: revision",
            "  act:\n    purpose: Revise the channel",
            "revision",
        ),
        (
            "no-purpose",
            "  thread: forge://acme/app/issues/7",
            "",
            "purpose",
        ),
    ] {
        let error = run(
            root.path(),
            &Case {
                name,
                method: "stated",
                inputs,
                act,
                status: "sealed",
            },
        )
        .expect_err("the call is refused")
        .to_string();
        assert!(
            error.contains("operation step inputs are invalid") && error.contains(refused),
            "{error}"
        );
    }
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "a test reads the environment it runs in, never a run's"
)]
fn a_turns_operation_call_seals_the_act_it_carries() {
    let root = tempfile::tempdir().unwrap();
    crate::support::plugin_with_fixture_connectors(root.path(), &["fixture/chat", "fixture/forge"])
        .unwrap();
    let skill = root.path().join("call-acts");
    std::fs::create_dir_all(skill.join("tests")).unwrap();
    std::fs::write(skill.join("SKILL.md"), MANUAL).unwrap();
    std::fs::write(skill.join("run.yaml"), SKILL).unwrap();
    let path = skill.join("tests").join("turn.yaml");
    std::fs::write(
        &path,
        format!(
            r#"name: turn
method: turn
host:
  turns:
    turn:
      calls:
        - tool: fixture_chat__channel_post
          input:
            input: {{channel_locator: chat://T123/C456, text: Deploy finished., idempotency_key: post-1}}
          expect:
            subset:
              outcome: {{status: refused, reason: "put idempotency_key at the top level of the call, alongside its arguments"}}
        - tool: fixture_chat__channel_post
          input:
            input: {{channel_locator: chat://T123/C456, text: Deploy finished.}}
          expect:
            subset:
              outcome: {{status: refused, reason: "a mutation needs an idempotency_key at the top level of the call"}}
        - tool: fixture_chat__channel_post
          input:
            input: {{channel_locator: chat://T123/C456, text: Deploy finished.}}
            idempotency_key: post-1
            purpose: Tell the channel
          expect:
            subset:
              outcome: {{status: refused, reason: "purpose is act's: give it as act.purpose"}}
        - tool: fixture_chat__channel_post
          input:
            input: {{channel_locator: chat://T123/C456, text: Deploy finished., purpose: Tell the channel}}
            idempotency_key: post-1
          expect:
            subset:
              outcome: {{status: refused, reason: "purpose is act's, not input's: give it as act.purpose"}}
        - tool: fixture_chat__channel_post
          input:
            input: {{channel_locator: chat://T123/C456, text: Deploy finished.}}
            idempotency_key: post-1
            act: '{{"purpose": "Tell the channel"}}'
          expect:
            subset:
              outcome: {{status: refused, reason: 'act is an object, not text: give it as {{"purpose": ...}}'}}
        - tool: fixture_chat__channel_post
          input:
            input: {{channel_locator: chat://T123/C456, text: Deploy finished.}}
            idempotency_key: post-1
            mood: cheerful
          expect:
            subset:
              outcome: {{status: refused, reason: "this call takes input, idempotency_key and act, not mood"}}
        - tool: fixture_chat__channel_post
          input:
            input: {{channel_locator: chat://T123/C456, text: Deploy finished.}}
            idempotency_key: post-1
            act: {{form: reply, purpose: Tell the channel, reason: In the agent's own words.}}
          expect:
            subset:
              outcome: {{status: completed}}
      output: {{answer: posted}}
  approvals:
    turn/6: true
providers:
  hosted:
    principal_id: operator-fixture
    grant:
      grant_id: call-acts-fixture
      provider: fixture/chat
      scopes: [channel.post]
    operations:
      - operation: channel.post
        target: chat://T123/C456
        access: mutate
        result:
          message_locator: {EFFECT}
          conversation_locator: chat://T123/C456
expect:
  status: sealed
"#
        ),
    )
    .unwrap();
    let env = std::env::var("PATH")
        .ok()
        .map(|path| BTreeMap::from([("PATH".to_owned(), path)]))
        .unwrap_or_default();
    let output = run_test_fixture(path, env).expect("the turn seals");
    let call = output
        .steps
        .iter()
        .flat_map(|step| step.nested_receipts.iter())
        .find(|receipt| receipt.subject.reference.uri.as_str().ends_with("#turn/6"))
        .expect("the call's own receipt");
    let act = &call.acts[0];
    assert_eq!(act.form, ActForm::Reply);
    assert_eq!(act.intent.purpose.as_str(), "Tell the channel");
    assert_eq!(act.reason.as_deref(), Some("In the agent's own words."));
    assert!(legitimacy(act).starts_with("runx:authority_term:"));
    assert!(
        act.artifact_refs
            .iter()
            .any(|reference| reference.uri.as_str() == EFFECT)
    );
}

/// A parent whose skill step hands its child run a post, decided by
/// `approvals`.
#[expect(
    clippy::disallowed_methods,
    reason = "a test reads the environment it runs in, never a run's"
)]
fn delegate(root: &Path, approvals: &str) -> Result<TestReplayOutput, TestReplayError> {
    crate::support::plugin_with_fixture_connectors(root, &["fixture/chat"]).unwrap();
    let parent = root.join("delegating");
    let child = parent.join("child");
    std::fs::create_dir_all(parent.join("tests")).unwrap();
    std::fs::create_dir_all(&child).unwrap();
    std::fs::write(
        child.join("SKILL.md"),
        "---\nname: posting\ndescription: Posts what it is given.\n---\n# Posting\n",
    )
    .unwrap();
    std::fs::write(
        child.join("run.yaml"),
        r#"minimum_runx: 0.12.0
methods:
  post:
    inputs:
      text: {type: string}
    steps:
      - id: post
        operation: fixture/chat/channel.post
        idempotency_key: post-1
        approval: {reason: Approve this exact post., type: chat_message}
        inputs: {channel_locator: chat://T123/C456, text: $input.text}
        act: $run.act
"#,
    )
    .unwrap();
    std::fs::write(
        parent.join("SKILL.md"),
        "---\nname: delegating\ndescription: Hands a post to its child.\n---\n# Delegating\n",
    )
    .unwrap();
    std::fs::write(
        parent.join("run.yaml"),
        r#"minimum_runx: 0.12.0
methods:
  delegate:
    steps:
      - id: send
        skill: ./child
        inputs: {text: Deploy finished.}
        act:
          purpose: Announce the deploy
          reason: $run.act.reason
"#,
    )
    .unwrap();
    let path = parent.join("tests").join("delegate.yaml");
    std::fs::write(
        &path,
        format!(
            r#"name: delegate
host:
  act: {{purpose: Run the release, reason: Release 0.8.2 shipped.}}
  approvals: {approvals}
providers:
  hosted:
    principal_id: operator-fixture
    grant:
      grant_id: call-acts-fixture
      provider: fixture/chat
      scopes: [channel.post]
    operations:
      - operation: channel.post
        target: chat://T123/C456
        access: mutate
        result:
          message_locator: {EFFECT}
          conversation_locator: chat://T123/C456
expect:
  status: sealed
"#
        ),
    )
    .unwrap();
    let env = std::env::var("PATH")
        .ok()
        .map(|path| BTreeMap::from([("PATH".to_owned(), path)]))
        .unwrap_or_default();
    run_test_fixture(path, env)
}

#[test]
fn a_skill_step_gives_its_child_run_the_act_its_calls_read_as_dollar_act() {
    let root = tempfile::tempdir().unwrap();
    let output = delegate(root.path(), r#"{"send#post": true}"#).expect("the delegated post seals");
    let call = output
        .steps
        .iter()
        .flat_map(|step| step.nested_receipts.iter())
        .find(|receipt| receipt.subject.reference.uri.as_str().ends_with("#post"))
        .expect("the child call's receipt");
    let act = &call.acts[0];
    // The parent's step states the purpose; the invoker's reason reaches the
    // child's call through the act the step gives it, never through inputs.
    assert_eq!(act.intent.purpose.as_str(), "Announce the deploy");
    assert_eq!(act.reason.as_deref(), Some("Release 0.8.2 shipped."));
}

#[test]
fn a_child_runs_approval_is_decided_only_by_its_address() {
    let root = tempfile::tempdir().unwrap();
    // The child's `post` is `send#post` to the case; its id alone decides
    // nothing, so the post waits for a decision and nothing is sent.
    let error = delegate(root.path(), "{post: true}")
        .expect_err("the child's post is not approved")
        .to_string();
    assert!(error.contains("unanswered: send#post"), "{error}");
}
