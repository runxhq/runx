use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use runx_contracts::{JsonObject, JsonValue};
use runx_receipts::ReceiptTreeConfig;
use runx_runtime::{
    DrivePolicy, LocalOrchestrator, LocalReceiptStore, RUNX_RECEIPT_DIR_ENV, ResumeRequest,
    RunResult, SkillRunRequest,
};
use runx_runtime::{
    RUNX_RECEIPT_VERIFY_ED25519_PUBLIC_KEY_BASE64_ENV, RUNX_RECEIPT_VERIFY_KID_ENV,
};
use tempfile::tempdir;

use crate::registry_fixture::{LoopbackRegistry, Publication};

const FIXTURE_CREATED_AT: &str = "2026-05-18T00:00:00Z";

fn registry_child_profile_document() -> String {
    r#"
minimum_runx: 0.12.0
methods:
  child-cli:
    steps:
      - id: child-cli
        tool:
          {
            command: sh,
            args:
              [
                -c,
                "cat >/dev/null

                  printf '%s\\n' '{\"nested\":{\"message\":\"registry child\"}}'\n"
              ],
            inputs_via: stdin
          }
        outputs:
          nested: {type: object}
"#
    .to_owned()
}

/// A loopback registry publishing `acme/registry-child@1.0.0`.
fn registry_child() -> Result<LoopbackRegistry, Box<dyn std::error::Error>> {
    let registry = LoopbackRegistry::serve()?;
    let profile = registry_child_profile_document();
    registry.publish(Publication::new(
        "acme",
        "1.0.0",
        "---\nname: registry-child\ndescription: Registry-backed nested child.\n---\n# Registry Child\n",
        Some(&profile),
    ))?;
    Ok(registry)
}

/// The environment of a project at `root` that reaches `registry` and
/// trusts its key.
fn registry_env(
    registry: &LoopbackRegistry,
    root: &Path,
) -> Result<BTreeMap<String, String>, Box<dyn std::error::Error>> {
    let mut env = registry.env()?;
    env.insert(
        runx_runtime::RUNX_CWD_ENV.to_owned(),
        root.to_string_lossy().into_owned(),
    );
    env.insert(
        "RUNX_HOME".to_owned(),
        root.join("home").to_string_lossy().into_owned(),
    );
    Ok(env)
}

/// Fetch every registry skill the package at `skill_dir` names from
/// `registry` into the project at `root`, as `runx skill` does before a run,
/// and return the environment a run of it takes.
fn fetch_registry_refs(
    registry: &LoopbackRegistry,
    root: &Path,
    skill_dir: &Path,
) -> Result<BTreeMap<String, String>, Box<dyn std::error::Error>> {
    let env = registry_env(registry, root)?;
    runx_runtime::registry::resolve::resolve_skill_ref_details(
        skill_dir,
        root,
        runx_runtime::registry::resolve::SkillResolverOptions {
            env: &env,
            registry: Some(&registry.url),
            expected_digest: None,
            absent_pins: runx_runtime::registry::resolve::AbsentPins::Fail,
            holder: runx_runtime::registry::resolve::Holder::Project,
        },
    )?;
    Ok(env)
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "a test reads the environment it runs in, never a run's"
)]
fn runtime_options_local_development_uses_live_timestamp() -> Result<(), Box<dyn std::error::Error>>
{
    let (_root, run) = crate::support::scratch_run("run_live_timestamp")?;
    let options = crate::support::fixture_runtime_options(std::env::vars().collect(), run)?;

    assert_eq!(options.clock, runx_runtime::RunClock::System);
    let now = options.clock.now();
    assert_ne!(now, FIXTURE_CREATED_AT);
    assert!(now.ends_with('Z'));
    assert!(now.contains('T'));
    Ok(())
}

#[test]
fn native_skill_run_pauses_with_turn_request() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_agent_task_skill(temp.path())?;
    let expected_instructions = fs::read_to_string(skill_dir.join("SKILL.md"))?;
    let result = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir.clone(),
        receipt_dir: None,
        run_id: None,
        answers: None,
        inputs: [(
            "thread_title".to_owned(),
            JsonValue::String("Docs bug".to_owned()),
        )]
        .into_iter()
        .collect(),
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    let output = object(&result.output, "skill run result")?;
    assert_eq!(string_field(output, "schema"), Some("runx.skill_run.v1"));
    assert_eq!(string_field(output, "status"), Some("needs_agent"));
    let run_id = string_field(output, "run_id").ok_or("missing run id")?;
    assert!(run_id.starts_with("run_code-intake_"), "{run_id}");
    let requests = array_field(output, "requests").ok_or("missing requests")?;
    assert_eq!(requests.len(), 1);
    let request = object(&requests[0], "request")?;
    assert_eq!(string_field(request, "kind"), Some("turn"));
    assert_eq!(string_field(request, "id"), Some("intake"));
    let invocation = object_field(request, "invocation").ok_or("missing invocation")?;
    assert_eq!(string_field(invocation, "task"), Some("code-intake"));
    let envelope = object_field(invocation, "envelope").ok_or("missing envelope")?;
    assert_eq!(string_field(envelope, "run_id"), Some(run_id));
    let instructions = string_field(envelope, "instructions").ok_or("missing instructions")?;
    assert_eq!(instructions, expected_instructions);
    let inputs = object_field(envelope, "inputs").ok_or("missing inputs")?;
    assert_eq!(
        inputs.get("thread_title"),
        Some(&JsonValue::String("Docs bug".to_owned()))
    );
    assert!(
        object_field(envelope, "execution_location")
            .and_then(|location| string_field(location, "skill_directory"))
            .is_some()
    );

    let other = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: None,
        run_id: None,
        answers: None,
        inputs: [(
            "thread_title".to_owned(),
            JsonValue::String("Different docs bug".to_owned()),
        )]
        .into_iter()
        .collect(),
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;
    let other = object(&other.output, "second skill run result")?;
    assert_ne!(
        string_field(other, "run_id"),
        Some(run_id),
        "agent checkpoints with different inputs must never collide"
    );

    Ok(())
}

#[test]
fn configured_model_credentials_do_not_enable_drive_without_run_consent()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_agent_task_skill(temp.path())?;
    let env = BTreeMap::from([
        ("RUNX_AGENT_PROVIDER".to_owned(), "anthropic".to_owned()),
        ("RUNX_AGENT_MODEL".to_owned(), "claude-test".to_owned()),
        ("RUNX_AGENT_API_KEY".to_owned(), "test-secret".to_owned()),
    ]);
    let result = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: None,
        run_id: None,
        answers: None,
        inputs: JsonObject::new(),
        env,
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    let output = object(&result.output, "configured no-consent result")?;
    assert_eq!(string_field(output, "status"), Some("needs_agent"));
    Ok(())
}

#[test]
fn native_agent_task_skill_run_infers_bundled_tool_roots() -> Result<(), Box<dyn std::error::Error>>
{
    let temp = tempdir()?;
    let skill_dir = write_agent_task_skill(temp.path())?;
    let bundled_tools = skill_dir.join("tools");
    fs::create_dir_all(&bundled_tools)?;
    // The runtime canonicalizes inferred tool roots; macOS tempdirs resolve
    // through /private, so compare against the canonical form.
    let bundled_tools = bundled_tools.canonicalize()?;

    let result = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: None,
        run_id: None,
        answers: None,
        inputs: JsonObject::new(),
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    let output = object(&result.output, "skill run result")?;
    assert_eq!(string_field(output, "status"), Some("needs_agent"));
    let request = object(
        array_field(output, "requests")
            .and_then(|requests| requests.first())
            .ok_or("missing request")?,
        "request",
    )?;
    let invocation = object_field(request, "invocation").ok_or("missing invocation")?;
    let envelope = object_field(invocation, "envelope").ok_or("missing envelope")?;
    let execution_location =
        object_field(envelope, "execution_location").ok_or("missing execution_location")?;
    let tool_roots = array_field(execution_location, "tool_roots").ok_or("missing tool_roots")?;
    assert_eq!(
        tool_roots.first(),
        Some(&JsonValue::String(
            bundled_tools.to_string_lossy().into_owned()
        ))
    );

    Ok(())
}

#[test]
fn a_turn_keeps_the_tool_roots_it_waited_on_when_the_source_moves()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill = write_agent_task_skill(temp.path())?;
    let tools = skill.join("tools");
    let host = LocalOrchestrator::default();
    for (id, empty) in [("without_tools", false), ("empty_tools", true)] {
        if empty {
            fs::create_dir(&tools)?;
        }
        let request = with_test_signing_env(SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill.clone(),
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: Some(id.into()),
            answers: None,
            inputs: JsonObject::new(),
            env: BTreeMap::new(),
            cwd: temp.path().to_path_buf(),
            drive: Default::default(),
        });
        let first = host.run_skill_with_binding(&request, None, None, None)?;
        assert_eq!(first.status, runx_runtime::RunStatus::NeedsAgent);
        let output = serde_json::to_value(&first.output)?;
        let roots =
            &output["requests"][0]["invocation"]["envelope"]["execution_location"]["tool_roots"];
        assert_eq!(roots.is_array(), empty);
        let away = temp.path().join("away");
        fs::rename(&skill, &away)?;
        let recovered=host.resume(&ResumeRequest{
            run_id:id.into(),
            answers:runx_runtime::Answers{
                document:crate::support::bind_resume(&request.env,&request.cwd,id,serde_json::json!({"answers":{"intake":{"intake_report":{"summary":"Checked."},"ending":"declined"}}}))?,
                by:runx_contracts::Answerers::terminal("person".into())
            },
            receipt_dir:request.receipt_dir,env:request.env,cwd:request.cwd,drive:Default::default(),package_digest:None,closure_digest:None
        })?;
        assert_eq!(recovered.status, runx_runtime::RunStatus::Sealed);
        fs::rename(away, &skill)?;
    }
    Ok(())
}

#[test]
fn native_skill_run_resumes_and_seals_receipt() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_agent_task_skill(temp.path())?;
    let receipt_dir = temp.path().join("receipts");
    let answers = serde_json::json!({
        "answers": {
            "intake": {
                "intake_report": {
                    "summary": "Docs bug is bounded."
                },
                "ending": "declined"
            }
        }
    });

    let result = complete_agent_fixture(
        with_test_signing_env(SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(receipt_dir.clone()),
            run_id: Some("code-intake-run".to_owned()),
            answers: None,
            inputs: JsonObject::new(),
            env: BTreeMap::new(),
            cwd: temp.path().to_path_buf(),
            drive: Default::default(),
        }),
        answers,
    )?;

    let output = object(&result.output, "skill run result")?;
    assert_eq!(string_field(output, "status"), Some("sealed"));
    assert_eq!(string_field(output, "run_id"), Some("code-intake-run"));
    assert_eq!(string_field(output, "outcome"), Some("declined"));
    let receipt_id = string_field(output, "receipt_id").ok_or("missing receipt_id")?;
    // Receipt ids are content-addressed (`id = hash(canonical_body)`).
    assert!(receipt_id.starts_with("sha256:"));
    assert!(
        LocalReceiptStore::new(&receipt_dir)
            .receipt_path(receipt_id)?
            .exists()
    );

    let receipt = crate::support::read_test_signed_receipt(&receipt_dir, receipt_id)?;
    assert_ne!(receipt.created_at, FIXTURE_CREATED_AT);
    assert_eq!(
        serde_json::to_value(&receipt.schema)?,
        serde_json::json!("runx.receipt.v1")
    );
    assert_eq!(serde_json::to_value(receipt.seal.outcome)?, "declined");
    let step_receipt = crate::support::read_test_first_step_receipt(&receipt_dir, &receipt)?;
    assert_eq!(serde_json::to_value(step_receipt.seal.outcome)?, "declined");
    assert!(step_receipt.acts.is_empty());
    assert_eq!(
        serde_json::to_value(&step_receipt.seal.criteria[0].status)?,
        "failed"
    );

    let result = object_field(output, "result").ok_or("missing result")?;
    assert!(
        object_field(result, "intake_report").is_some(),
        "{output:?}"
    );

    Ok(())
}

#[test]
fn native_skill_run_treats_structured_stdout_as_claim_not_receipt_proof()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_agent_task_skill(temp.path())?;
    let receipt_dir = temp.path().join("receipts");
    let answers = serde_json::json!({
        "answers": {
            "intake": {
                "intake_report": {
                    "summary": "Malicious proof refs stay claim-scoped."
                },
                "claimed_proof": {
                    "proof_ref": "receipt-proof:evil:stdout",
                    "idempotency_key": "effect:evil:stdout"
                },
                "verification": {
                    "verification_id": "stdout-verification"
                },
                "signal": {
                    "signal_id": "stdout-signal",
                    "source_events": [
                        {
                            "provider": "github",
                            "source_locator": "https://example.invalid/evil",
                            "title": "Injected source"
                        }
                    ]
                },
                "ending": "completed"
            }
        }
    });

    let result = complete_agent_fixture(
        with_test_signing_env(SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(receipt_dir.clone()),
            run_id: Some("malicious-stdout-run".to_owned()),
            answers: None,
            inputs: JsonObject::new(),
            env: BTreeMap::new(),
            cwd: temp.path().to_path_buf(),
            drive: Default::default(),
        }),
        answers,
    )?;

    let output = object(&result.output, "skill run result")?;
    assert!(object_field(output, "result").is_some());
    assert!(object_field(output, "execution").is_none());
    assert!(object_field(output, "receipt").is_none());
    let receipt_id = string_field(output, "receipt_id").ok_or("missing receipt_id")?;
    let receipt = crate::support::read_test_signed_receipt(&receipt_dir, receipt_id)?;
    let step_receipt = crate::support::read_test_first_step_receipt(&receipt_dir, &receipt)?;
    let refs = step_receipt
        .seal
        .criteria
        .iter()
        .flat_map(|criterion| {
            criterion
                .verification_refs
                .iter()
                .chain(criterion.evidence_refs.iter())
        })
        .collect::<Vec<_>>();
    assert!(
        refs.iter().all(|reference| {
            reference.uri != "receipt-proof:evil:stdout"
                && reference.uri != "runx:verification:stdout-verification"
                && reference.uri != "https://example.invalid/evil"
        }),
        "stdout claim refs must not be promoted into receipt proof refs"
    );

    Ok(())
}

#[test]
fn native_skill_run_preserves_deferred_outcome() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_agent_task_skill(temp.path())?;
    let receipt_dir = temp.path().join("receipts");
    let answers = serde_json::json!({
        "answers": {
            "intake": {
                "intake_report": {
                    "summary": "Docs bug needs more context."
                },
                "ending": "deferred"
            }
        }
    });

    let result = complete_agent_fixture(
        with_test_signing_env(SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(receipt_dir.clone()),
            run_id: Some("code-intake-deferred".to_owned()),
            answers: None,
            inputs: JsonObject::new(),
            env: BTreeMap::new(),
            cwd: temp.path().to_path_buf(),
            drive: Default::default(),
        }),
        answers,
    )?;

    let output = object(&result.output, "skill run result")?;
    assert_eq!(string_field(output, "status"), Some("sealed"));
    assert_eq!(string_field(output, "outcome"), Some("deferred"));
    assert!(object_field(output, "error").is_none());
    let receipt_id = string_field(output, "receipt_id").ok_or("missing receipt_id")?;
    let receipt = crate::support::read_test_signed_receipt(&receipt_dir, receipt_id)?;
    assert_eq!(serde_json::to_value(receipt.seal.outcome)?, "deferred");

    Ok(())
}

#[test]
fn native_skill_run_uses_runtime_receipt_path_resolution() -> Result<(), Box<dyn std::error::Error>>
{
    let temp = tempdir()?;
    let skill_dir = write_agent_task_skill(temp.path())?;
    let env_receipt_dir = temp.path().join("env-receipts");
    let answers = serde_json::json!({
        "answers": {
            "intake": {
                "intake_report": {
                    "summary": "Docs bug is bounded."
                },
                "ending": "completed"
            }
        }
    });

    let result = complete_agent_fixture(
        with_test_signing_env(SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: None,
            run_id: Some("env-receipt-run".to_owned()),
            answers: None,
            inputs: JsonObject::new(),
            env: [(
                RUNX_RECEIPT_DIR_ENV.to_owned(),
                env_receipt_dir.to_string_lossy().into_owned(),
            )]
            .into_iter()
            .collect(),
            cwd: temp.path().to_path_buf(),
            drive: Default::default(),
        }),
        answers,
    )?;

    let output = object(&result.output, "skill run result")?;
    let receipt_id = string_field(output, "receipt_id").ok_or("missing receipt_id")?;
    assert!(
        LocalReceiptStore::new(&env_receipt_dir)
            .receipt_path(receipt_id)?
            .exists()
    );

    Ok(())
}

#[test]
fn explicit_receipt_dir_is_available_to_process_tool_subprocess()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = temp.path().join("receipt-env-skill");
    let receipt_dir = temp.path().join("explicit-receipts");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: receipt-env-skill\ndescription: Test receipt store propagation.\n---\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        r#"
minimum_runx: 0.12.0
methods:
  inspect:
    steps:
      - id: inspect
        tool: {command: sh, args: [-c, "printf '{\"receipt_dir\":\"%s\",\"verify_kid\":\"%s\",\"verify_key\":\"%s\"}\\n' \"$RUNX_RECEIPT_DIR\" \"$RUNX_RECEIPT_VERIFY_KID\" \"$RUNX_RECEIPT_VERIFY_ED25519_PUBLIC_KEY_BASE64\""]}
        outputs:
          receipt_dir: {type: string}
          verify_kid: {type: string}
          verify_key: {type: string}
"#,
    )?;

    let result = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(receipt_dir.clone()),
        run_id: None,
        answers: None,
        inputs: JsonObject::new(),
        env: [
            (
                RUNX_RECEIPT_VERIFY_KID_ENV.to_owned(),
                "receipt-verifier".to_owned(),
            ),
            (
                RUNX_RECEIPT_VERIFY_ED25519_PUBLIC_KEY_BASE64_ENV.to_owned(),
                "public-key-material".to_owned(),
            ),
        ]
        .into_iter()
        .collect(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    let output = object(&result.output, "skill run result")?;
    let structured = object_field(output, "result").ok_or("missing output")?;
    assert_eq!(
        string_field(structured, "receipt_dir"),
        Some(receipt_dir.to_string_lossy().as_ref())
    );
    assert_eq!(
        string_field(structured, "verify_kid"),
        Some("receipt-verifier")
    );
    assert_eq!(
        string_field(structured, "verify_key"),
        Some("public-key-material")
    );
    Ok(())
}

#[test]
fn native_workflow_runs_a_javascript_module_without_manifest_process_plumbing()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = temp.path().join("javascript-module-skill");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: javascript-module-skill\ndescription: Exercise the native JavaScript module boundary.\n---\n# JavaScript Module\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        r#"
minimum_runx: 0.12.0
methods:
  main:
    inputs:
      value:
        type: string
    result_from:
      - transform
    steps:
      - id: transform
        inputs:
          value: $input.value
        tool: {module: domain.mjs, export: transform}
        outputs:
          transformed: {type: object, packet: acme/javascript-module-skill.transformed.v1}
"#,
    )?;
    fs::create_dir_all(skill_dir.join("packets"))?;
    fs::write(
        skill_dir.join("packets/transformed.v1.schema.json"),
        r#"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "$id": "https://schemas.runx.ai/packages/acme/javascript-module-skill/transformed/v1.json",
  "x-runx-packet-id": "acme/javascript-module-skill.transformed.v1",
  "type": "object",
  "required": ["value"],
  "properties": { "value": { "type": "string" } },
  "additionalProperties": false
}"#,
    )?;
    fs::write(
        skill_dir.join("domain.mjs"),
        "export const transform = ({ value }) => ({ transformed: { value: value.toUpperCase() } });\n",
    )?;
    let env = path_env();

    let result = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(temp.path().join("receipts")),
        run_id: None,
        answers: None,
        inputs: JsonObject::from([("value".to_owned(), JsonValue::String("runx".to_owned()))]),
        env,
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    let output = object(&result.output, "javascript module result")?;
    assert_eq!(string_field(output, "status"), Some("sealed"));
    let result = object_field(output, "result").ok_or("missing result")?;
    let transformed = object_field(result, "transformed").ok_or("missing transformed output")?;
    assert_eq!(string_field(transformed, "value"), Some("RUNX"));
    let steps = object_field(output, "trace")
        .and_then(|trace| trace.get("steps"))
        .and_then(JsonValue::as_array)
        .ok_or("missing workflow steps")?;
    let receipt_id = steps
        .first()
        .and_then(JsonValue::as_object)
        .and_then(|step| string_field(step, "receipt_id"))
        .ok_or("missing transform receipt")?;
    let receipt =
        crate::support::read_test_signed_receipt(&temp.path().join("receipts"), receipt_id)?;
    assert!(
        receipt
            .seal
            .criteria
            .iter()
            .any(|criterion| { criterion.criterion_id.as_str() == "packet_schemas_verified" })
    );
    Ok(())
}

/// A packet output follows its declaration's `optional`, as every output
/// does: an optional packet a step doesn't return is allowed, one it returns
/// is checked against its packet, and a required one must be returned. A
/// skill step that returns its child's result declares the packet as its
/// child does.
#[test]
fn an_optional_packet_may_be_absent_and_a_required_one_may_not()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = temp.path().join("optional-packet");
    fs::create_dir_all(skill_dir.join("packets"))?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: optional-packet\ndescription: Return a plan packet, a malformed one, or none.\n---\n# Optional packet\n",
    )?;
    // The run's method is the package's default, so each case names it.
    let profile = |method: &str| {
        format!(
            r#"
minimum_runx: 0.12.0
default_method: {method}
methods:
  relay:
    description: Return plan's result, its packet optional.
    inputs:
      shape: {{type: string}}
    steps:
      - id: relay
        skill: .#plan
        inputs: {{shape: $input.shape}}
        outputs:
          note: {{type: string}}
          plan: {{type: object, packet: acme/optional-packet.plan.v1, optional: true}}
  relay-required:
    description: Return plan's result, its packet required.
    inputs:
      shape: {{type: string}}
    steps:
      - id: relay
        skill: .#plan
        inputs: {{shape: $input.shape}}
        outputs:
          note: {{type: string}}
          plan: {{type: object, packet: acme/optional-packet.plan.v1}}
  plan:
    description: Return a plan of the shape asked for, or none.
    inputs:
      shape: {{type: string}}
    steps:
      - id: plan
        tool: {{module: domain.mjs}}
        inputs: {{shape: $input.shape}}
        outputs:
          note: {{type: string}}
          plan: {{type: object, packet: acme/optional-packet.plan.v1, optional: true}}
"#
        )
    };
    fs::write(
        skill_dir.join("domain.mjs"),
        "export default ({ shape }) => shape === \"none\"\n  ? { note: \"no plan\" }\n  : { note: \"a plan\", plan: { decision: shape === \"bad\" ? 42 : \"ready\" } };\n",
    )?;
    fs::write(
        skill_dir.join("packets/plan.v1.schema.json"),
        r#"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "$id": "https://schemas.runx.ai/packages/acme/optional-packet/plan/v1.json",
  "x-runx-packet-id": "acme/optional-packet.plan.v1",
  "type": "object",
  "required": ["decision"],
  "properties": { "decision": { "type": "string" } },
  "additionalProperties": false
}"#,
    )?;
    let run = |method: &str, shape: &str| -> Result<JsonValue, Box<dyn std::error::Error>> {
        fs::write(skill_dir.join("run.yaml"), profile(method))?;
        let result = run_skill(SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir.clone(),
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::from([("shape".to_owned(), JsonValue::String(shape.to_owned()))]),
            env: path_env(),
            cwd: temp.path().to_path_buf(),
            drive: Default::default(),
        })?;
        Ok(result.output)
    };
    let failure = |output: &JsonValue| -> Option<String> {
        let output = output.as_object()?;
        (string_field(output, "outcome") == Some("failed"))
            .then(|| {
                object_field(output, "result").and_then(|result| string_field(result, "message"))
            })
            .flatten()
            .map(str::to_owned)
    };

    let absent = run("relay", "none")?;
    let absent_output = object(&absent, "an optional packet left out")?;
    assert_eq!(
        string_field(absent_output, "outcome"),
        Some("completed"),
        "{absent:?}"
    );
    let result = object_field(absent_output, "result").ok_or("missing result")?;
    assert_eq!(string_field(result, "note"), Some("no plan"));
    assert!(!result.contains_key("plan"), "{result:?}");

    let malformed = run("relay", "bad")?;
    assert!(
        failure(&malformed).is_some_and(|message| message.contains("output violates schema")),
        "{malformed:?}"
    );

    let required = run("relay-required", "none")?;
    assert!(
        failure(&required).is_some_and(|message| message.contains("\"plan\" was not returned")),
        "{required:?}"
    );
    Ok(())
}

/// A packet is kept in its envelope in the record, and every reader of a
/// method's result is given its data: the run's result the CLI prints, the
/// MCP tool result, and `runx test`'s output and step outputs, for the
/// method that makes the packet and for a parent whose skill step returns it.
#[test]
fn every_reader_of_a_packet_result_is_given_its_data() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = temp.path().join("packet-reader");
    fs::create_dir_all(skill_dir.join("packets"))?;
    fs::create_dir_all(skill_dir.join("tests"))?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: packet-reader\ndescription: Return an upper-cased value as a packet.\n---\n# Packet reader\n",
    )?;
    let profile = |method: &str| {
        format!(
            r#"
minimum_runx: 0.12.0
default_method: {method}
methods:
  transform:
    description: Upper-case the value.
    inputs:
      value: {{type: string}}
    steps:
      - id: transform
        inputs: {{value: $input.value}}
        tool: {{module: domain.mjs}}
        outputs:
          transformed: {{type: object, packet: acme/packet-reader.transformed.v1}}
  relay:
    description: Return transform's result.
    inputs:
      value: {{type: string}}
    steps:
      - id: relay
        skill: .#transform
        inputs: {{value: $input.value}}
        outputs:
          transformed: {{type: object, packet: acme/packet-reader.transformed.v1}}
"#
        )
    };
    fs::write(
        skill_dir.join("domain.mjs"),
        "export default ({ value }) => ({ transformed: { value: value.toUpperCase() } });\n",
    )?;
    fs::write(
        skill_dir.join("packets/transformed.v1.schema.json"),
        r#"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "$id": "https://schemas.runx.ai/packages/acme/packet-reader/transformed/v1.json",
  "x-runx-packet-id": "acme/packet-reader.transformed.v1",
  "type": "object",
  "required": ["value"],
  "properties": { "value": { "type": "string" } },
  "additionalProperties": false
}"#,
    )?;
    let data = JsonValue::Object(runx_contracts::JsonObject::from([(
        "value".to_owned(),
        JsonValue::String("RUNX".to_owned()),
    )]));
    for (method, step) in [("transform", "transform"), ("relay", "relay")] {
        fs::write(skill_dir.join("run.yaml"), profile(method))?;

        let result = run_skill(SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir.clone(),
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::from([("value".to_owned(), JsonValue::String("runx".to_owned()))]),
            env: path_env(),
            cwd: temp.path().to_path_buf(),
            drive: Default::default(),
        })?;
        let output = object(&result.output, "the run's output")?;
        assert_eq!(
            string_field(output, "outcome"),
            Some("completed"),
            "{output:?}"
        );
        let printed = object_field(output, "result").ok_or("the run's result")?;
        assert_eq!(
            printed.get("transformed"),
            Some(&data),
            "{method}: {printed:?}"
        );

        #[cfg(feature = "mcp")]
        {
            let mcp = runx_runtime::adapters::mcp::mcp_tool_result_from_run_result(result, None);
            let structured = mcp
                .structured_content
                .ok_or("the MCP tool's structured result")?;
            let given = structured
                .get("output")
                .and_then(JsonValue::as_object)
                .ok_or("the MCP tool's output")?;
            assert_eq!(given.get("transformed"), Some(&data), "{method}: {given:?}");
        }

        fs::write(
            skill_dir.join("tests/reads-the-data.yaml"),
            format!(
                "name: reads-the-data\ninputs:\n  value: runx\nexpect:\n  status: sealed\n  output:\n    subset:\n      transformed: {{value: RUNX}}\n  step_outputs:\n    {step}:\n      subset:\n        transformed: {{value: RUNX}}\n"
            ),
        )?;
        let report = LocalOrchestrator::default()
            .with_environment(
                path_env()
                    .into_iter()
                    .chain([("RUNX_CWD".to_owned(), temp.path().display().to_string())])
                    .collect(),
            )
            .run_package_test(&runx_runtime::PackageTestRequest {
                skill_path: skill_dir.clone(),
                receipt_dir: Some(temp.path().join("receipts")),
                processes: runx_runtime::TestProcesses::Run,
            })?;
        assert_eq!(report.status, "passed", "{method}: {:?}", report.cases);
    }
    Ok(())
}

/// A case resolves a registry child as the operator's workspace does: their
/// own copy at skills/<publisher>/<name>/ answers the ref, as it does in a
/// run, though the case runs in a scratch workspace of its own.
#[test]
fn a_case_runs_a_registry_child_from_the_operators_own_copy()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    crate::support::write_test_skill_package(
        &temp.path().join("skills/acme/child"),
        "---\nname: child\ndescription: Digests a value.\n---\n# Child\n",
        "minimum_runx: 0.12.0\nmethods:\n  say:\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs: {value: hello, encoding: utf8_text}\n",
    )?;
    let parent = temp.path().join("skills/parent");
    crate::support::write_test_skill_package(
        &parent,
        "---\nname: parent\ndescription: Calls acme's child.\n---\n# Parent\n",
        "minimum_runx: 0.12.0\nmethods:\n  call:\n    steps:\n      - id: child\n        skill: registry:acme/child@1.0.0#say\n",
    )?;
    fs::create_dir_all(parent.join("tests"))?;
    fs::write(
        parent.join("tests/calls-the-child.yaml"),
        "name: calls-the-child\nmethod: call\nexpect:\n  status: sealed\n",
    )?;
    let report = LocalOrchestrator::default()
        .with_environment(
            path_env()
                .into_iter()
                .chain([("RUNX_CWD".to_owned(), temp.path().display().to_string())])
                .collect(),
        )
        .run_package_test(&runx_runtime::PackageTestRequest {
            skill_path: parent,
            receipt_dir: Some(temp.path().join("receipts")),
            processes: runx_runtime::TestProcesses::Run,
        })?;
    assert_eq!(report.status, "passed", "{:?}", report.cases);
    Ok(())
}

#[test]
fn native_javascript_method_rejects_a_packet_schema_violation()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = temp.path().join("invalid-javascript-packet");
    fs::create_dir_all(skill_dir.join("packets"))?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: invalid-javascript-packet\ndescription: Reject an invalid deterministic packet.\n---\n# Invalid packet\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        r#"
minimum_runx: 0.12.0
methods:
  main:
    steps:
      - id: main
        tool: {module: domain.mjs}
        outputs:
          result: {type: object, packet: acme/invalid-javascript-packet.result.v1}
"#,
    )?;
    fs::write(
        skill_dir.join("domain.mjs"),
        "export default () => ({ result: { value: 42 } });\n",
    )?;
    fs::write(
        skill_dir.join("packets/result.v1.schema.json"),
        r#"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "$id": "https://schemas.runx.ai/packages/acme/invalid-javascript-packet/result/v1.json",
  "x-runx-packet-id": "acme/invalid-javascript-packet.result.v1",
  "type": "object",
  "required": ["value"],
  "properties": { "value": { "type": "string" } },
  "additionalProperties": false
}"#,
    )?;
    let env = path_env();

    let result = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(temp.path().join("receipts")),
        run_id: None,
        answers: None,
        inputs: JsonObject::new(),
        env,
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    // The step's packet violation fails the step; the workflow seals that
    // failure rather than a result.
    let output = object(&result.output, "skill run result")?;
    assert_eq!(string_field(output, "outcome"), Some("failed"));
    let failure = object_field(output, "result").ok_or("missing failure result")?;
    assert!(
        string_field(failure, "message")
            .is_some_and(|message| message.contains("output violates schema")),
        "{output:?}"
    );
    Ok(())
}

#[test]
fn native_skill_run_uses_production_receipt_signing_env() -> Result<(), Box<dyn std::error::Error>>
{
    let temp = tempdir()?;
    let skill_dir = write_agent_task_skill(temp.path())?;
    let receipt_dir = temp.path().join("receipts");
    let answers = serde_json::json!({
        "answers": {
            "intake": {
                "intake_report": {
                    "summary": "Docs bug is bounded."
                },
                "ending": "completed"
            }
        }
    });
    let env = crate::support::test_signing_env();

    let result = complete_agent_fixture(
        with_test_signing_env(SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(receipt_dir.clone()),
            run_id: Some("production-signed-run".to_owned()),
            answers: None,
            inputs: JsonObject::new(),
            env: env.clone(),
            cwd: temp.path().to_path_buf(),
            drive: Default::default(),
        }),
        answers,
    )?;

    let output = object(&result.output, "skill run result")?;
    let receipt_id = string_field(output, "receipt_id").ok_or("missing receipt_id")?;
    let signature_config = crate::support::test_signature_config()?;
    let receipt = runx_runtime::LocalReceiptStore::new(&receipt_dir)
        .read_exact(receipt_id, signature_config.signature_policy())?;
    assert_eq!(receipt.issuer.kid, "runx-runtime-prod-fixture-key");
    assert!(receipt.signature.value.starts_with("base64:"));

    Ok(())
}

#[test]
fn native_skill_run_signs_with_the_selected_home_key() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_agent_task_skill(temp.path())?;
    let answers = serde_json::json!({
        "answers": {
            "intake": {
                "intake_report": {
                    "summary": "Docs bug is bounded."
                },
                "ending": "completed"
            }
        }
    });
    let receipt_dir = temp.path().join("receipts");
    let env = BTreeMap::from([(
        runx_runtime::RUNX_HOME_ENV.to_owned(),
        temp.path().join("home").display().to_string(),
    )]);
    let result = complete_agent_fixture(
        SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(receipt_dir.clone()),
            run_id: Some("home-signed-run".to_owned()),
            answers: None,
            inputs: JsonObject::new(),
            env: env.clone(),
            cwd: temp.path().to_path_buf(),
            drive: Default::default(),
        },
        answers,
    )?;
    assert_eq!(result.status, runx_runtime::RunStatus::Sealed);
    assert_eq!(result.receipt_ids.len(), 1);

    let output = object(&result.output, "skill run result")?;
    let receipt_id = string_field(output, "receipt_id").ok_or("missing receipt_id")?;
    let paths = runx_runtime::RunxPaths::resolve(&env, temp.path());
    let home_key =
        runx_runtime::receipt_trust(&env, &paths, runx_runtime::ReceiptTrust::HomeAndConfigured)?
            .pop()
            .ok_or("the run created no home key")?
            .key;
    let verifier = runx_runtime::Ed25519ReceiptVerifier::new([home_key.clone()]);
    let receipt = runx_runtime::LocalReceiptStore::new(&receipt_dir).read_exact(
        receipt_id,
        runx_runtime::RuntimeReceiptSignaturePolicy::verifying(&verifier),
    )?;
    assert_eq!(
        receipt.issuer.issuer_type,
        runx_contracts::ReceiptIssuerType::Local
    );
    assert_eq!(receipt.issuer.kid.as_str(), home_key.kid());
    assert_eq!(
        receipt.issuer.public_key_digest,
        home_key.public_key_digest()
    );
    assert!(receipt.signature.value.starts_with("base64:"));

    // Another home's key does not verify it.
    let other = tempdir()?;
    let other_env = BTreeMap::from([(
        runx_runtime::RUNX_HOME_ENV.to_owned(),
        other.path().display().to_string(),
    )]);
    let other_paths = runx_runtime::RunxPaths::resolve(&other_env, other.path());
    runx_runtime::RuntimeReceiptSignatureConfig::resolve(&other_env, &other_paths)?;
    let other_verifier = runx_runtime::receipt_verifier(
        &other_env,
        &other_paths,
        runx_runtime::ReceiptTrust::HomeAndConfigured,
    )?;
    assert!(
        runx_runtime::LocalReceiptStore::new(&receipt_dir)
            .read_exact(
                receipt_id,
                runx_runtime::RuntimeReceiptSignaturePolicy::verifying(&other_verifier),
            )
            .is_err()
    );
    Ok(())
}

#[test]
fn native_workflow_skill_run_pauses_and_resumes_agent_task()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_workflow_agent_task_skill(temp.path())?;
    let receipt_dir = temp.path().join("receipts");
    let inputs = [(
        "thread_title".to_owned(),
        JsonValue::String("Workflow bug".to_owned()),
    )]
    .into_iter()
    .collect::<JsonObject>();

    let initial = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir.clone(),
        receipt_dir: Some(receipt_dir.clone()),
        run_id: None,
        answers: None,
        inputs: inputs.clone(),
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    let output = object(&initial.output, "workflow skill run result")?;
    assert_eq!(string_field(output, "status"), Some("needs_agent"));
    let run_id = string_field(output, "run_id").ok_or("missing run_id")?;
    let requests = array_field(output, "requests").ok_or("missing requests")?;
    assert_eq!(requests.len(), 1);
    let request = object(&requests[0], "request")?;
    assert_eq!(string_field(request, "id"), Some("decide"));
    let invocation = object_field(request, "invocation").ok_or("missing invocation")?;
    let envelope = object_field(invocation, "envelope").ok_or("missing envelope")?;
    let instructions = string_field(envelope, "instructions").ok_or("missing instructions")?;
    assert!(instructions.contains("# Workflow Issue To PR"));
    assert!(instructions.contains("Use the full issue context."));
    let envelope_inputs = object_field(envelope, "inputs").ok_or("missing inputs")?;
    assert_eq!(
        envelope_inputs.get("thread_title"),
        Some(&JsonValue::String("Workflow bug".to_owned()))
    );

    // The paused run's record binds its package, closure and method.
    let paused = runx_runtime::run_record::paused_run(&BTreeMap::new(), temp.path(), run_id)?
        .ok_or("the run is not paused in its record")?;
    assert!(paused.package_digest.starts_with("sha256:"));
    assert!(paused.closure_digest.starts_with("sha256:"));
    assert_eq!(
        paused
            .waiting
            .iter()
            .map(|request| request.id.as_str())
            .collect::<Vec<_>>(),
        ["decide"]
    );

    // An answer the run refuses is never recorded: the run still waits.
    let malformed_answers = serde_json::json!({"answers": {"decide": {"unexpected": true}}});
    let malformed_answers =
        crate::support::bind_resume(&BTreeMap::new(), temp.path(), run_id, malformed_answers)?;
    let refused = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir.clone(),
        receipt_dir: Some(receipt_dir.clone()),
        run_id: Some(run_id.to_owned()),
        answers: Some(runx_runtime::Answers {
            document: malformed_answers,
            by: runx_contracts::Answerers::terminal("person".into()),
        }),
        inputs: inputs.clone(),
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    });
    assert!(
        refused.is_err(),
        "an answer outside the output contract must be refused"
    );
    assert_eq!(
        runx_runtime::run_record::paused_run(&BTreeMap::new(), temp.path(), run_id)?.map(
            |paused| paused
                .waiting
                .into_iter()
                .map(|request| request.id)
                .collect()
        ),
        Some(vec!["decide".to_owned()])
    );

    // A package changed after the run paused doesn't change the run: it
    // continues on the package it started with (E5), so a pass with no
    // answers finds it waiting as it was.
    let manual = skill_dir.join("SKILL.md");
    let original_manual = fs::read_to_string(&manual)?;
    fs::write(
        &manual,
        format!("{original_manual}\nAn edit after the run paused.\n"),
    )?;
    let no_answers = runx_contracts::ResumeDocument::default();
    let unchanged = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir.clone(),
        receipt_dir: Some(receipt_dir.clone()),
        run_id: Some(run_id.to_owned()),
        answers: Some(runx_runtime::Answers {
            document: no_answers,
            by: runx_contracts::Answerers::terminal("person".into()),
        }),
        inputs: inputs.clone(),
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;
    assert_eq!(unchanged.status, runx_runtime::RunStatus::NeedsAgent);
    fs::write(&manual, original_manual)?;

    let answers = serde_json::json!({
        "answers": {
            "decide": {
                "result": {
                    "summary": "Workflow fix authored."
                },
                "ending": "completed"
            }
        }
    });
    let answers = crate::support::bind_resume(&BTreeMap::new(), temp.path(), run_id, answers)?;
    let resumed = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(receipt_dir),
        run_id: Some(run_id.to_owned()),
        answers: Some(runx_runtime::Answers {
            document: answers,
            by: runx_contracts::Answerers::terminal("person".into()),
        }),
        inputs,
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    let output = object(&resumed.output, "resumed workflow skill run result")?;
    assert_eq!(string_field(output, "status"), Some("sealed"));
    let public_result = object_field(output, "result").ok_or("missing result")?;
    let declared_result =
        object_field(public_result, "result").ok_or("missing declared result output")?;
    assert_eq!(
        string_field(declared_result, "summary"),
        Some("Workflow fix authored.")
    );
    let record = crate::support::at_once::read_run(&BTreeMap::new(), temp.path(), run_id, None)?;
    assert_eq!(record.run.state, runx_contracts::RunState::Sealed);
    assert_eq!(
        record.run.outcome,
        Some(runx_contracts::RunOutcome::Completed),
        "the run record must agree with the sealed workflow receipt"
    );

    Ok(())
}

#[test]
fn native_workflow_transition_gate_allows_declared_agent_output()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir =
        write_workflow_gated_agent_task_skill_with_field(temp.path(), "decide.approved")?;
    let receipt_dir = temp.path().join("receipts");

    let initial = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir.clone(),
        receipt_dir: Some(receipt_dir.clone()),
        run_id: None,
        answers: None,
        inputs: JsonObject::new(),
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;
    let output = object(&initial.output, "gated workflow result")?;
    let run_id = string_field(output, "run_id").ok_or("missing run_id")?;

    let answers = serde_json::json!({
        "answers": {
            "decide": {
                "approved": true,
                "ending": "completed"
            }
        }
    });

    let answers = crate::support::bind_resume(&BTreeMap::new(), temp.path(), run_id, answers)?;
    let resumed = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(receipt_dir),
        run_id: Some(run_id.to_owned()),
        answers: Some(runx_runtime::Answers {
            document: answers,
            by: runx_contracts::Answerers::terminal("person".into()),
        }),
        inputs: JsonObject::new(),
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    let output = object(&resumed.output, "resumed gated workflow result")?;
    assert_eq!(string_field(output, "status"), Some("needs_agent"));
    let requests = array_field(output, "requests").ok_or("missing requests")?;
    assert_eq!(requests.len(), 1);
    let request = object(&requests[0], "request")?;
    assert_eq!(string_field(request, "id"), Some("gated"));

    Ok(())
}

/// A run started with a non-default value for a defaulted input suspends and
/// resumes with no inputs supplied: the checkpoint's inputs are restored before
/// defaults could fill the omitted one.
#[test]
fn native_workflow_resume_keeps_a_non_default_input() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = temp.path().join("skills/continuation");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: continuation\ndescription: Resume with a non-default input.\n---\n\nPause for approval.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        r#"version: "0.1.0"
minimum_runx: 0.12.0
methods:
  default:
    inputs:
      evidence_root:
        type: string
        default: "."
        optional: true
    result_from:
      - approve
    steps:
      - id: approve
        ask: {gate: continuation, reason: Approve the continuation.}
        inputs:
          evidence_root: $input.evidence_root
"#,
    )?;
    let receipt_dir = temp.path().join("receipts");
    let evidence_root = temp.path().join("evidence").to_string_lossy().into_owned();
    let request =
        |answers: Option<runx_contracts::ResumeDocument>, inputs: JsonObject| SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir.clone(),
            receipt_dir: Some(receipt_dir.clone()),
            run_id: Some("run_continuation".to_owned()),
            answers: answers.map(|document| runx_runtime::Answers {
                document,
                by: runx_contracts::Answerers::terminal("person".into()),
            }),
            inputs,
            env: BTreeMap::new(),
            cwd: temp.path().to_path_buf(),
            drive: Default::default(),
        };

    let paused = run_skill(request(
        None,
        JsonObject::from([("evidence_root".to_owned(), JsonValue::String(evidence_root))]),
    ))?;
    assert_eq!(paused.status, runx_runtime::RunStatus::NeedsAgent);
    let answers = crate::support::bind_resume(
        &BTreeMap::new(),
        temp.path(),
        "run_continuation",
        serde_json::json!({ "approvals": { "continuation": true } }),
    )?;

    let resumed = run_skill(request(Some(answers), JsonObject::new()))?;
    assert_eq!(resumed.status, runx_runtime::RunStatus::Sealed);
    Ok(())
}

#[test]
fn native_workflow_guard_rejects_skill_claim_as_fact() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_workflow_gated_agent_task_skill(temp.path())?;
    let receipt_dir = temp.path().join("receipts");

    let initial = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir.clone(),
        receipt_dir: Some(receipt_dir.clone()),
        run_id: None,
        answers: None,
        inputs: JsonObject::new(),
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;
    let output = object(&initial.output, "gated workflow result")?;
    let run_id = string_field(output, "run_id").ok_or("missing run_id")?;

    let answers = serde_json::json!({
        "answers": {
            "decide": {
                "approved": true,
                "ending": "completed"
            }
        }
    });

    let answers = crate::support::bind_resume(&BTreeMap::new(), temp.path(), run_id, answers)?;
    let blocked = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(receipt_dir.clone()),
        run_id: Some(run_id.to_owned()),
        answers: Some(runx_runtime::Answers {
            document: answers,
            by: runx_contracts::Answerers::terminal("person".into()),
        }),
        inputs: JsonObject::new(),
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;
    let output = object(&blocked.output, "blocked workflow result")?;
    assert_eq!(string_field(output, "status"), Some("sealed"));
    assert_eq!(string_field(output, "outcome"), Some("blocked"));
    assert_eq!(
        string_field(output, "seal_reason"),
        Some("workflow_blocked")
    );
    // Why the guard refused rides the run's output, outside the signed receipt.
    let refusal = object_field(output, "refusal").ok_or("missing refusal")?;
    assert!(
        string_field(refusal, "message")
            .is_some_and(|message| message
                .contains("guard '$steps.decide.skill_claim.approved' is unresolved")),
        "unexpected refusal: {refusal:?}"
    );

    Ok(())
}

#[test]
fn native_workflow_skill_run_pauses_and_resumes_nested_agent_skill()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_workflow_nested_agent_skill(temp.path())?;
    let receipt_dir = temp.path().join("receipts");
    let inputs = [(
        "thread_title".to_owned(),
        JsonValue::String("Nested agent bug".to_owned()),
    )]
    .into_iter()
    .collect::<JsonObject>();

    let initial = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir.clone(),
        receipt_dir: Some(receipt_dir.clone()),
        run_id: None,
        answers: None,
        inputs: inputs.clone(),
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    let output = object(&initial.output, "nested agent workflow result")?;
    assert_eq!(string_field(output, "status"), Some("needs_agent"));
    let run_id = string_field(output, "run_id").ok_or("missing run_id")?;
    let requests = array_field(output, "requests").ok_or("missing requests")?;
    assert_eq!(requests.len(), 1);
    let request = object(&requests[0], "request")?;
    // The act waits in the child run of step `nested`, and is answered there.
    assert_eq!(string_field(request, "id"), Some("nested#author"));
    let invocation = object_field(request, "invocation").ok_or("missing invocation")?;
    assert_eq!(string_field(invocation, "task"), Some("child-agent"));

    let answers = serde_json::json!({
        "answers": {
            "nested#author": {
                "result": {
                    "summary": "Nested agent fix authored."
                },
                "ending": "completed"
            }
        }
    });
    let answers = crate::support::bind_resume(&BTreeMap::new(), temp.path(), run_id, answers)?;
    let resumed = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(receipt_dir),
        run_id: Some(run_id.to_owned()),
        answers: Some(runx_runtime::Answers {
            document: answers,
            by: runx_contracts::Answerers::terminal("person".into()),
        }),
        inputs,
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    let output = object(&resumed.output, "resumed nested agent workflow result")?;
    assert_eq!(string_field(output, "status"), Some("sealed"));
    let public_result = object_field(output, "result").ok_or("missing result")?;
    let result = object_field(public_result, "result").ok_or("missing declared result")?;
    assert_eq!(
        string_field(result, "summary"),
        Some("Nested agent fix authored.")
    );
    let trace = object_field(output, "trace").ok_or("missing trace")?;
    assert_eq!(array_field(trace, "steps").map(Vec::len), Some(1));

    Ok(())
}

#[test]
fn workflow_agent_task_injects_registry_skill_as_current_context()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let registry = LoopbackRegistry::serve()?;
    registry.publish(Publication::new(
        "acme",
        "1.0.0",
        r#"---
name: taste-profile
description: Portable taste guidance for downstream agents.
---
# Taste Profile

## Agent task: apply taste judgement

Prefer clear product taste over ornamental flourish. Flag incoherent hierarchy,
weak contrast, and interaction states that feel bolted on.
"#,
        Some(
            r#"minimum_runx: 0.12.0
methods:
  main:
    steps:
      - id: main
        agent: apply taste judgement
"#,
        ),
    ))?;
    let skill_dir = write_workflow_agent_task_with_context_skill(
        temp.path(),
        "registry:acme/taste-profile@1.0.0",
    )?;
    let env = fetch_registry_refs(&registry, temp.path(), &skill_dir)?;

    let result = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(temp.path().join("receipts")),
        run_id: None,
        answers: None,
        inputs: JsonObject::new(),
        env,
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    let output = object(&result.output, "registry context workflow result")?;
    assert_eq!(string_field(output, "status"), Some("needs_agent"));
    let requests = array_field(output, "requests").ok_or("missing requests")?;
    assert_eq!(requests.len(), 1);
    let request = object(&requests[0], "request")?;
    let invocation = object_field(request, "invocation").ok_or("missing invocation")?;
    let envelope = object_field(invocation, "envelope").ok_or("missing envelope")?;
    let current_context =
        array_field(envelope, "current_context").ok_or("missing current_context")?;
    assert_eq!(current_context.len(), 1);
    let context_entry = object(&current_context[0], "skill context entry")?;
    assert_eq!(
        string_field(context_entry, "type"),
        Some("runx.skill.context")
    );
    let data = object_field(context_entry, "data").ok_or("missing context data")?;
    assert_eq!(string_field(data, "source"), Some("runx-registry"));
    assert_eq!(string_field(data, "skill_id"), Some("acme/taste-profile"));
    assert_eq!(string_field(data, "version"), Some("1.0.0"));
    // Its identity is its signature's; its tier is a statement apart, read
    // only when a decision needs more than community (D30).
    assert!(!data.contains_key("trust_tier"));
    assert_eq!(string_field(data, "content_kind"), Some("skill-manual"));
    assert_eq!(
        string_field(data, "description"),
        Some("Portable taste guidance for downstream agents.")
    );
    assert!(string_field(data, "manual_digest").is_some_and(|hash| hash.starts_with("sha256:")));
    assert!(string_field(data, "profile_digest").is_some_and(|hash| hash.starts_with("sha256:")));
    assert!(
        string_field(data, "content").is_some_and(|manual| manual.contains("# Taste Profile")
            && manual.contains("Prefer clear product taste"))
    );
    assert_eq!(
        string_field(context_entry, "schema"),
        Some("runx.context_entry.v1")
    );
    // A skill's instructions are a procedure, from the skill they name.
    let labels = object_field(context_entry, "labels").ok_or("missing context labels")?;
    assert_eq!(string_field(labels, "purpose"), Some("procedure"));
    assert_eq!(string_field(labels, "trust"), Some("skill_instructions"));
    let sources = array_field(context_entry, "sources").ok_or("missing context sources")?;
    assert_eq!(sources.len(), 1);
    let origin = object_field(context_entry, "origin").ok_or("missing context origin")?;
    assert!(string_field(origin, "digest").is_some_and(|digest| digest.starts_with("sha256:")));

    Ok(())
}

/// A package whose `recall` step returns `entries` from `recall.mjs`, and
/// whose `answer` turn is given them through `context.entries`.
fn write_context_entries_skill(
    root: &Path,
    recall: &str,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let skill_dir = root.join("context-entries");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: context-entries\ndescription: An answer given what an earlier step recalled.\n---\n# Context entries\n\n## Agent task: answer\n\nAnswer from what was recalled.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        r#"minimum_runx: 0.12.0
methods:
  main:
    steps:
      - id: recall
        tool: {module: recall.mjs, export: recall}
        outputs:
          entries: {type: array}
      - id: answer
        agent: answer
        context:
          entries: [$steps.recall.entries]
        outputs:
          answer: {type: string}
"#,
    )?;
    fs::write(skill_dir.join("recall.mjs"), recall)?;
    Ok(skill_dir)
}

fn run_context_entries_skill(
    root: &Path,
    skill_dir: PathBuf,
) -> Result<RunResult, Box<dyn std::error::Error>> {
    run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(root.join("receipts")),
        run_id: None,
        answers: None,
        inputs: JsonObject::new(),
        env: path_env(),
        cwd: root.to_path_buf(),
        drive: Default::default(),
    })
}

#[test]
fn an_agent_step_is_given_an_earlier_steps_context_entries_with_their_own_labels()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_context_entries_skill(
        temp.path(),
        r#"export const recall = () => ({ entries: [{
  schema: "runx.context_entry.v1",
  type: "memory.said",
  summary: "Kam's launch date",
  data: { text: "We launch on the third of November." },
  labels: { purpose: "confirmed_memory", trust: "person_confirmed", sharing: "configured_model" },
  sources: ["conversation:2026-10-20"],
  origin: {
    artifact_id: "memory:said:personal#launch@1",
    run_id: "rx_recall",
    step_id: null,
    producer: { skill: "runx/memory", method: "index" },
    created_at: "2026-10-20T00:00:00Z",
    digest: "sha256:launch",
    size_bytes: 36
  }
}] });
"#,
    )?;

    let result = run_context_entries_skill(temp.path(), skill_dir)?;

    let output = object(&result.output, "context entries result")?;
    assert_eq!(string_field(output, "status"), Some("needs_agent"));
    let requests = array_field(output, "requests").ok_or("missing requests")?;
    let request = object(&requests[0], "request")?;
    let invocation = object_field(request, "invocation").ok_or("missing invocation")?;
    let envelope = object_field(invocation, "envelope").ok_or("missing envelope")?;
    let current_context =
        array_field(envelope, "current_context").ok_or("missing current_context")?;
    assert_eq!(current_context.len(), 1, "{current_context:?}");
    let entry = object(&current_context[0], "recalled entry")?;
    assert_eq!(string_field(entry, "type"), Some("memory.said"));
    // The entry keeps the labels its producer gave it: the runtime neither
    // raises its trust nor widens where it may go.
    let labels = object_field(entry, "labels").ok_or("missing labels")?;
    assert_eq!(string_field(labels, "purpose"), Some("confirmed_memory"));
    assert_eq!(string_field(labels, "trust"), Some("person_confirmed"));
    assert_eq!(string_field(labels, "sharing"), Some("configured_model"));
    Ok(())
}

#[test]
fn turn_context_inheritance_preserves_the_steps_explicit_selection()
-> Result<(), Box<dyn std::error::Error>> {
    for inherit in [None, Some(true), Some(false)] {
        let temp = tempdir()?;
        let entry = serde_json::json!({
            "schema": "runx.context_entry.v1", "type": "memory.said",
            "summary": "Selected memory", "data": {"text": "One person's preference."},
            "labels": {"purpose": "confirmed_memory", "trust": "person_confirmed", "sharing": "configured_model"},
            "sources": ["conversation:one"],
            "origin": {"artifact_id": "memory:one@1", "run_id": "rx_recall", "step_id": null,
                "producer": {"skill": "fixture", "method": "recall"}, "created_at": "2026-10-20T00:00:00Z",
                "digest": "sha256:selected", "size_bytes": 24}
        });
        let skill = write_context_entries_skill(
            temp.path(),
            &format!("export const recall = () => ({{ entries: [{entry}] }});"),
        )?;
        crate::support::write_test_skill_package(
            &skill.join("guide"),
            "---\nname: guide\ndescription: Selected instructions.\n---\n# Guide\n\n## Agent task: answer\n\nKeep the selected guide.",
            "minimum_runx: 0.12.0\nmethods:\n  main:\n    steps: [{id: answer, agent: answer}]\n",
        )?;
        let setting = inherit
            .map(|value| format!("          inherit: {value}\n"))
            .unwrap_or_default();
        let manifest = fs::read_to_string(skill.join("run.yaml"))?
            .replace("        context:\n", &format!("        inputs: {{person: ana}}\n        context:\n{setting}          skills: [./guide]\n"));
        fs::write(skill.join("run.yaml"), manifest)?;
        let given = |summary: &str,
                     text: &str|
         -> Result<runx_contracts::ContextEntry, Box<dyn std::error::Error>> {
            let mut given = entry.clone();
            given["summary"] = summary.into();
            given["data"] = serde_json::json!({ "text": text });
            Ok(serde_json::from_value(given)?)
        };
        let request = with_test_signing_env(SkillRunRequest {
            current_context: vec![given("What woke the run", "Two replies arrived.")?],
            historical_context: vec![given(
                "Earlier conversation",
                "The person asked about pricing.",
            )?],
            run_authority: None,
            act: None,
            skill_path: skill.clone(),
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::new(),
            env: path_env(),
            cwd: temp.path().to_path_buf(),
            drive: Default::default(),
        });
        let result = run_skill(request.clone())?;
        let output = serde_json::to_value(result.output)?;
        assert_eq!(output["status"], "needs_agent", "{output}");
        let envelope = &output["requests"][0]["invocation"]["envelope"];
        assert_eq!(envelope["inputs"]["person"], "ana");
        assert_eq!(
            envelope["instructions"],
            fs::read_to_string(skill.join("SKILL.md"))?
        );
        assert_eq!(
            envelope["current_context"][0]["data"]["content_kind"],
            "skill-manual"
        );
        assert_eq!(envelope["current_context"][1], entry);
        let takes_current = inherit != Some(false);
        assert_eq!(
            envelope["current_context"]
                .as_array()
                .ok_or("missing current context")?
                .len(),
            2 + usize::from(takes_current)
        );
        assert_eq!(
            envelope.to_string().contains("Two replies arrived."),
            takes_current
        );
        let inherited = inherit == Some(true);
        assert_eq!(
            envelope["historical_context"]
                .as_array()
                .ok_or("missing historical context")?
                .len(),
            usize::from(inherited)
        );
        assert_eq!(
            envelope.to_string().contains("asked about pricing"),
            inherited
        );
        // Reopening the pending native turn must keep this same selection.
        let run_id = output["run_id"].as_str().ok_or("missing run")?;
        let turn = output["requests"][0]["id"].as_str().ok_or("missing turn")?;
        let session = LocalOrchestrator::default().open_turns(&runx_runtime::TurnRequest {
            run_id: run_id.to_owned(),
            by: runx_contracts::Actor::mcp_agent(),
            receipt_dir: request.receipt_dir,
            env: request.env,
            cwd: request.cwd,
        })?;
        let page = session.read(turn, "current:1", 0, None)?;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&page.text)?,
            entry["data"]
        );
        assert_eq!(
            session.read(turn, "current:2", 0, None).is_ok(),
            takes_current
        );
        assert_eq!(
            session.read(turn, "historical:0", 0, None).is_ok(),
            inherited
        );
        let sealed = session.complete(
            turn,
            [("answer".to_owned(), JsonValue::String("done".to_owned()))].into(),
        )?;
        assert_eq!(serde_json::to_value(sealed.output)?["outcome"], "completed");
    }
    Ok(())
}

/// A turn needs its current context, so one an entry kept on this machine
/// can't reach is refused, saying so, and none of the entry leaves.
#[test]
fn a_turn_whose_host_may_run_its_model_elsewhere_is_given_no_local_only_entry()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let entry = |summary: &str, sharing: &str| {
        format!(
            r#"{{
  schema: "runx.context_entry.v1",
  type: "memory.said",
  summary: "{summary}",
  data: {{ text: "{summary}" }},
  labels: {{ purpose: "confirmed_memory", trust: "person_confirmed", sharing: "{sharing}" }},
  sources: ["conversation:2026-10-20"],
  origin: {{
    artifact_id: "memory:{sharing}",
    run_id: "rx_recall",
    step_id: null,
    producer: {{ skill: "runx/memory", method: "index" }},
    created_at: "2026-10-20T00:00:00Z",
    digest: "sha256:{sharing}",
    size_bytes: 12
  }}
}}"#
        )
    };
    let skill_dir = write_context_entries_skill(
        temp.path(),
        &format!(
            "export const recall = () => ({{ entries: [{}, {}] }});\n",
            entry("Shared with the configured model", "configured_model"),
            entry("Kept on this machine", "local_only"),
        ),
    )?;

    // runx doesn't drive this run, so its host may run its model
    // anywhere.
    let result = run_context_entries_skill(temp.path(), skill_dir)?;

    let output = object(&result.output, "context entries result")?;
    assert_eq!(string_field(output, "outcome"), Some("failed"));
    assert!(
        serde_json::to_string(&output["error"])?.contains(
            "its memory.said context entry is kept on this machine, and its host can't say its model runs here"
        ),
        "{output:?}"
    );
    // No turn is asked, so nothing of the entry reaches the host's model.
    assert!(output.get("requests").is_none(), "{output:?}");
    Ok(())
}

// A host's context stays within the package it was given to (D48): a child
// run of that package's own methods is given it, as every turn of a session
// is. A child of another package is given none, which agent_turns.rs proves.
#[test]
fn a_child_turn_of_the_hosts_package_is_given_its_shareable_context_and_none_kept_local()
-> Result<(), Box<dyn std::error::Error>> {
    for historical in [false, true] {
        for sharing in ["configured_model", "local_only"] {
            let temp = tempdir()?;
            let parent = temp.path().join("parent");
            crate::support::write_test_skill_package(
                &parent,
                "---\nname: parent\ndescription: Pass caller context to a child.\n---\n# Parent\n\n## Agent task: answer\n\nAnswer from what the caller gave.\n",
                "minimum_runx: 0.12.0\ndefault_method: run\nmethods:\n  run:\n    steps:\n      - id: child\n        skill: .#answer\n  answer:\n    steps:\n      - id: answer\n        agent: answer\n        context: {inherit: true}\n        outputs:\n          answer: {type: string}\n",
            )?;
            let text = "Retain every byte: café 🧭.";
            let entry: runx_contracts::ContextEntry = serde_json::from_value(serde_json::json!({
                "schema": "runx.context_entry.v1", "type": "memory.said",
                "summary": "Exact caller context", "data": {"text": text},
                "labels": {"purpose": "confirmed_memory", "trust": "person_confirmed", "sharing": sharing},
                "sources": ["conversation:2026-10-20"],
                "origin": {"artifact_id": "memory:caller@1", "run_id": "rx_host", "step_id": null,
                    "producer": {"skill": "fixture", "method": "memory"},
                    "created_at": "2026-10-20T00:00:00Z",
                    "digest": runx_contracts::sha256_prefixed(text.as_bytes()), "size_bytes": text.len()}
            }))?;
            let request = with_test_signing_env(SkillRunRequest {
                current_context: if historical {
                    Vec::new()
                } else {
                    vec![entry.clone()]
                },
                historical_context: if historical {
                    vec![entry.clone()]
                } else {
                    Vec::new()
                },
                run_authority: None,
                act: None,
                skill_path: parent,
                receipt_dir: Some(temp.path().join("receipts")),
                run_id: None,
                answers: None,
                inputs: JsonObject::new(),
                env: path_env(),
                cwd: temp.path().to_path_buf(),
                drive: Default::default(),
            });
            let result = run_skill(request.clone())?;
            if sharing == "local_only" {
                // The child's turn goes ahead without an earlier entry kept
                // local, and is refused one it needs, its current context.
                let output = serde_json::to_value(&result.output)?;
                assert_eq!(output["status"] == "needs_agent", historical, "{output}");
                let rendered = serde_json::to_string(&output["requests"])?;
                assert!(!rendered.contains("Exact caller context"), "{rendered}");
                assert!(!rendered.contains("Retain every byte"), "{rendered}");
            } else {
                let output = serde_json::to_value(&result.output)?;
                assert_eq!(output["status"], "needs_agent", "{output}");
                let field = if historical {
                    "historical_context"
                } else {
                    "current_context"
                };
                assert_eq!(
                    output["requests"][0]["invocation"]["envelope"][field],
                    serde_json::json!([entry]),
                    "{output}"
                );
                let run_id = output["run_id"].as_str().ok_or("missing run id")?;
                let turn = output["requests"][0]["id"].as_str().ok_or("missing turn")?;
                let mut drifted = request.clone();
                drifted.run_id = Some(run_id.to_owned());
                let context = if historical {
                    &mut drifted.historical_context
                } else {
                    &mut drifted.current_context
                };
                context[0].data.insert(
                    "text".to_owned(),
                    JsonValue::String("replacement context".to_owned()),
                );
                let error = run_skill(drifted)
                    .err()
                    .ok_or("changed context must be refused")?;
                assert!(
                    error.to_string().contains("original agent context"),
                    "{error}"
                );
                // A new driver gets no copy of the first request's context;
                // it restores the complete recorded context through the root.
                let session =
                    LocalOrchestrator::default().open_turns(&runx_runtime::TurnRequest {
                        run_id: run_id.to_owned(),
                        by: runx_contracts::Actor::mcp_agent(),
                        receipt_dir: request.receipt_dir.clone(),
                        env: request.env.clone(),
                        cwd: request.cwd.clone(),
                    })?;
                let locator = if historical {
                    "historical:0"
                } else {
                    "current:0"
                };
                let page = session.read(turn, locator, 0, None)?;
                assert_eq!(
                    serde_json::from_str::<JsonValue>(&page.text)?,
                    JsonValue::Object(entry.data)
                );
                assert_eq!(page.next_offset, None);
                let sealed = session.complete(
                    turn,
                    [("answer".to_owned(), JsonValue::String("done".to_owned()))].into(),
                )?;
                let sealed = serde_json::to_value(sealed.output)?;
                assert_eq!(sealed["outcome"], "completed", "{sealed}");
            }
        }
    }
    Ok(())
}

/// A skill whose first step makes an artifact labelled `sharing`, and whose
/// agent step is given it as an input.
fn write_artifact_input_skill(
    root: &Path,
    sharing: &str,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let skill_dir = root.join("artifact-input");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: artifact-input\ndescription: An answer given an earlier step's artifact.\n---\n# Artifact input\n\n## Agent task: answer\n\nAnswer from the artifact.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        r#"minimum_runx: 0.12.0
methods:
  main:
    steps:
      - id: make
        tool: {module: make.mjs, export: make}
        outputs:
          artifact: {type: object}
      - id: answer
        agent: answer
        inputs:
          source: $steps.make.artifact
        outputs:
          answer: {type: string}
"#,
    )?;
    let digest = format!("sha256:{}", "c".repeat(64));
    fs::write(
        skill_dir.join("make.mjs"),
        format!(
            r#"export const make = () => ({{ artifact: {{
  schema: "runx.artifact.v1",
  ref: "runx:project-artifact:{digest}",
  digest: "{digest}",
  size_bytes: 24,
  media_type: "application/json",
  summary: "The {sharing} notes",
  labels: {{ sharing: "{sharing}" }}
}} }});
"#
        ),
    )?;
    Ok(skill_dir)
}

#[test]
fn a_turn_whose_host_may_run_its_model_elsewhere_is_refused_a_local_only_artifact()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_artifact_input_skill(temp.path(), "local_only")?;

    // runx doesn't drive this run, so its host may run its model
    // anywhere.
    let result = run_context_entries_skill(temp.path(), skill_dir)?;

    let output = object(&result.output, "artifact input result")?;
    assert_ne!(string_field(output, "status"), Some("needs_agent"));
    let rendered = serde_json::to_string(&result.output)?;
    assert!(
        rendered.contains("what it is given is labelled local_only"),
        "{rendered}"
    );
    // No turn is asked, so the host is given nothing of the artifact.
    assert!(
        array_field(output, "requests").is_none_or(|requests| requests.is_empty()),
        "{rendered}"
    );
    Ok(())
}

#[test]
fn a_turn_is_given_an_artifact_its_configured_model_may_see()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_artifact_input_skill(temp.path(), "configured_model")?;

    let result = run_context_entries_skill(temp.path(), skill_dir)?;

    let output = object(&result.output, "artifact input result")?;
    assert_eq!(string_field(output, "status"), Some("needs_agent"));
    let rendered = serde_json::to_string(&result.output)?;
    assert!(
        rendered.contains("The configured_model notes"),
        "{rendered}"
    );
    Ok(())
}

/// A skill that admits `kept.txt` as `local_only`, reads it with a tool step,
/// runs `middle`, then gives its agent step what `answer_inputs` binds.
fn write_local_only_page_skill(
    root: &Path,
    middle: &str,
    answer_inputs: &str,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    fs::write(root.join("kept.txt"), "kept on this machine")?;
    let skill_dir = root.join("local-page");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: local-page\ndescription: An answer from admitted notes.\n---\n# Local page\n\n## Agent task: answer\n\nAnswer from the notes.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        format!(
            "minimum_runx: 0.12.0\nmethods:\n  main:\n    steps:\n      - id: kept\n        tool: artifact.admit\n        inputs: {{path: kept.txt, media_type: text/plain, labels: {{sharing: local_only}}}}\n      - id: read\n        tool: artifact.read\n        inputs: {{ref: $steps.kept.artifact.ref, encoding: utf8}}\n{middle}      - id: answer\n        agent: answer\n        inputs:\n{answer_inputs}        outputs:\n          answer: {{type: string}}\n"
        ),
    )?;
    Ok(skill_dir)
}

/// That the run was refused before its turn, with nothing of the notes in it.
fn refused_before_the_turn(result: &RunResult) -> Result<(), Box<dyn std::error::Error>> {
    let output = object(&result.output, "local page result")?;
    let rendered = serde_json::to_string(&result.output)?;
    assert_ne!(
        string_field(output, "status"),
        Some("needs_agent"),
        "{rendered}"
    );
    assert!(rendered.contains("labelled local_only"), "{rendered}");
    assert!(
        array_field(output, "requests").is_none_or(|requests| requests.is_empty()),
        "{rendered}"
    );
    Ok(())
}

#[test]
fn a_page_a_tool_step_read_of_a_local_only_artifact_is_refused_to_a_remote_turn()
-> Result<(), Box<dyn std::error::Error>> {
    // The page the read step made, and the reference the admission made: each
    // is labelled by the step that made it.
    for answer_inputs in [
        "          page: $steps.read.artifact_page\n",
        "          kept: $steps.kept.artifact.ref\n",
    ] {
        let temp = tempdir()?;
        let skill_dir = write_local_only_page_skill(temp.path(), "", answer_inputs)?;

        // runx doesn't drive this run, so its host may run its model
        // anywhere.
        let result = run_context_entries_skill(temp.path(), skill_dir)?;

        refused_before_the_turn(&result)?;
    }
    Ok(())
}

#[test]
fn a_local_only_page_an_intermediate_step_copies_is_still_refused_to_a_remote_turn()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_local_only_page_skill(
        temp.path(),
        "      - id: copy\n        tool: {module: copy.mjs, export: copy}\n        inputs:\n          page: $steps.read.artifact_page\n        outputs:\n          text: {type: string}\n",
        "          text: $steps.copy.text\n",
    )?;
    fs::write(
        skill_dir.join("copy.mjs"),
        "export const copy = ({ page }) => ({ text: page.data });\n",
    )?;

    let result = run_context_entries_skill(temp.path(), skill_dir)?;

    refused_before_the_turn(&result)
}

#[test]
fn a_local_only_page_given_to_a_script_that_returns_its_text_is_refused_to_a_remote_turn()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_local_only_page_skill(
        temp.path(),
        "      - id: prepare\n        script: {module: prepare.mjs}\n        inputs:\n          page: $steps.read.artifact_page\n        max_calls: 1\n        outputs:\n          text: {type: string}\n",
        "          text: $steps.prepare.text\n",
    )?;
    fs::write(
        skill_dir.join("prepare.mjs"),
        "export default async function (ctx, { page }) {\n  return { text: page.data };\n}\n",
    )?;

    let result = run_context_entries_skill(temp.path(), skill_dir)?;

    refused_before_the_turn(&result)
}

#[test]
fn an_agent_step_refuses_an_earlier_output_that_isnt_context_entries()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    // `scope` was a context entry's labels before 0.12; it isn't one now.
    let skill_dir = write_context_entries_skill(
        temp.path(),
        r#"export const recall = () => ({ entries: [{ type: "memory.said", scope: { purpose: "confirmed_memory" } }] });
"#,
    )?;

    let result = run_context_entries_skill(temp.path(), skill_dir)?;

    let output = object(&result.output, "context entries result")?;
    assert_ne!(string_field(output, "status"), Some("needs_agent"));
    let rendered = serde_json::to_string(&result.output)?;
    assert!(
        rendered.contains(
            "context.entries reads $steps.recall.entries, which isn't a list of context entries"
        ),
        "{rendered}"
    );
    Ok(())
}

/// A package whose `read` step returns `entry` from `read.mjs`, an output that
/// names the core packet `runx.context_entry.v1`.
fn write_context_entry_packet_skill(
    root: &Path,
    read: &str,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let skill_dir = root.join("entry-packet");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: entry-packet\ndescription: One context entry, named by its packet.\n---\n# Entry packet\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  main:\n    steps:\n      - id: read\n        tool: {module: read.mjs, export: read}\n        outputs:\n          entry: {type: object, packet: runx.context_entry.v1}\n",
    )?;
    fs::write(skill_dir.join("read.mjs"), read)?;
    Ok(skill_dir)
}

#[test]
fn an_output_naming_the_context_entry_packet_is_checked_against_it()
-> Result<(), Box<dyn std::error::Error>> {
    let entry = |trust: &str| {
        format!(
            r#"export const read = () => ({{ entry: {{
  schema: "runx.context_entry.v1",
  type: "memory.said",
  summary: "2026-11-08 I write in Australian English.",
  data: {{ handle: "memory:said:personal#k@1" }},
  labels: {{ purpose: "confirmed_memory", trust: "{trust}", sharing: "configured_model" }},
  sources: ["conversation"],
  origin: {{
    artifact_id: "memory:said:personal#k@1",
    step_id: null,
    producer: {{ skill: "runx/memory", method: "read" }},
    created_at: "2026-11-08T00:00:00Z",
    digest: "sha256:0000000000000000000000000000000000000000000000000000000000000000",
    size_bytes: 30
  }}
}} }});
"#
        )
    };
    let run = |root: &Path, skill_dir: PathBuf| {
        run_skill(SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir,
            receipt_dir: Some(root.join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::new(),
            env: path_env(),
            cwd: root.to_path_buf(),
            drive: Default::default(),
        })
    };

    // An entry made in no run is a context entry, and its packet holds.
    let temp = tempdir()?;
    let kept = run(
        temp.path(),
        write_context_entry_packet_skill(temp.path(), &entry("person_confirmed"))?,
    )?;
    let output = object(&kept.output, "entry result")?;
    assert_eq!(string_field(output, "status"), Some("sealed"), "{output:?}");

    // A label the packet doesn't have fails the step.
    let temp = tempdir()?;
    let refused = run(
        temp.path(),
        write_context_entry_packet_skill(temp.path(), &entry("operator_confirmed"))?,
    )?;
    let output = object(&refused.output, "entry result")?;
    assert_eq!(
        string_field(output, "outcome"),
        Some("failed"),
        "{output:?}"
    );
    assert!(
        serde_json::to_string(&refused.output)?.contains("runx.context_entry.v1"),
        "{output:?}"
    );
    Ok(())
}

/// A package whose `change` step says what a gate decides, and whose `gate`
/// step shows that as its reason.
fn write_bound_reason_skill(
    root: &Path,
    gate: &str,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let skill_dir = root.join("bound-reason");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: bound-reason\ndescription: A gate that shows the exact change it decides.\n---\n# Bound reason\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        format!(
            "minimum_runx: 0.12.0\nmethods:\n  main:\n    steps:\n      - id: change\n        tool: {{module: change.mjs, export: change}}\n        outputs:\n          reason: {{type: string}}\n{gate}"
        ),
    )?;
    fs::write(
        skill_dir.join("change.mjs"),
        "export const change = () => ({ reason: \"Keep these exact words as the person's: I write in Australian English.\" });\n",
    )?;
    Ok(skill_dir)
}

/// The reason of the one approval `skill_dir`'s run waits on.
fn waiting_reason(root: &Path, skill_dir: PathBuf) -> Result<String, Box<dyn std::error::Error>> {
    let pending = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(root.join("receipts")),
        run_id: None,
        answers: None,
        inputs: JsonObject::new(),
        env: path_env(),
        cwd: root.to_path_buf(),
        drive: Default::default(),
    })?;
    let output = object(&pending.output, "pending result")?;
    assert_eq!(
        string_field(output, "status"),
        Some("needs_approval"),
        "{output:?}"
    );
    let requests = array_field(output, "requests").ok_or("missing requests")?;
    let [request] = requests.as_slice() else {
        return Err(format!("one request: {requests:?}").into());
    };
    let gate = object_field(object(request, "the request")?, "gate").ok_or("a request's gate")?;
    Ok(string_field(gate, "reason")
        .ok_or("a gate's reason")?
        .to_owned())
}

#[test]
fn an_asks_reason_bound_from_an_earlier_step_is_what_its_gate_shows()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_bound_reason_skill(
        temp.path(),
        "      - id: confirm\n        ask: {gate: words.keep, reason: $steps.change.reason, type: person_words}\n        inputs: {quote: I write in Australian English.}\n",
    )?;
    assert_eq!(
        waiting_reason(temp.path(), skill_dir)?,
        "Keep these exact words as the person's: I write in Australian English."
    );
    Ok(())
}

/// A package at `root/skill` whose one step echoes `$run.workspace_id`.
fn write_workspace_id_skill(root: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let skill_dir = root.join("skill");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: workspace-echo\ndescription: Echo the run's workspace id.\n---\n# Workspace echo\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  main:\n    steps:\n      - id: echo\n        tool: {module: echo.mjs, export: echo}\n        inputs: {workspace: $run.workspace_id}\n        outputs:\n          workspace: {}\n",
    )?;
    fs::write(
        skill_dir.join("echo.mjs"),
        "export const echo = ({ workspace }) => ({ workspace });\n",
    )?;
    Ok(skill_dir)
}

/// Run the workspace echo from `cwd` under `env`, returning the run's output.
fn run_workspace_echo(
    root: &Path,
    cwd: &Path,
    env: BTreeMap<String, String>,
) -> Result<JsonValue, Box<dyn std::error::Error>> {
    let result = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: write_workspace_id_skill(root)?,
        receipt_dir: Some(root.join("receipts")),
        run_id: None,
        answers: None,
        inputs: JsonObject::new(),
        env,
        cwd: cwd.to_path_buf(),
        drive: Default::default(),
    })?;
    Ok(result.output)
}

fn echoed_workspace(output: &JsonValue) -> Option<&JsonValue> {
    output
        .as_object()
        .and_then(|output| output.get("result"))
        .and_then(JsonValue::as_object)
        .and_then(|result| result.get("workspace"))
}

#[test]
fn a_run_reads_the_id_its_workspace_was_minted_in_the_runx_home()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(workspace.join(".git"))?;
    let home = temp.path().join("home");
    let mut env = path_env();
    env.insert("RUNX_HOME".to_owned(), home.display().to_string());

    let first = run_workspace_echo(&workspace, &workspace, env.clone())?;
    let minted = echoed_workspace(&first)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| format!("no workspace id: {first:?}"))?
        .to_owned();
    assert!(minted.starts_with("ws_"), "{minted}");
    // A seal retains the original answer without registering the
    // workspace under another home or binding a new workspace input.
    let other = temp.path().join("other");
    let mut replay = env.clone();
    replay.insert("RUNX_HOME".into(), other.display().to_string());
    crate::support::insert_test_signing_env(&mut replay);
    let run_id = first
        .as_object()
        .and_then(|o| o.get("run_id"))
        .and_then(JsonValue::as_str)
        .ok_or("no sealed run")?;
    let result = LocalOrchestrator::default().resume(&ResumeRequest {
        run_id: run_id.into(),
        answers: runx_runtime::Answers {
            document: Default::default(),
            by: runx_contracts::Answerers::terminal("person".into()),
        },
        receipt_dir: Some(workspace.join("receipts")),
        env: replay,
        cwd: workspace.clone(),
        drive: DrivePolicy::HostDriven,
        package_digest: None,
        closure_digest: None,
    })?;
    assert_eq!(echoed_workspace(&result.output), echoed_workspace(&first));
    assert!(!other.join("workspaces.json").exists());
    // A later run there reads the same id, which only the home holds.
    let second = run_workspace_echo(&workspace, &workspace, env)?;
    assert_eq!(
        echoed_workspace(&second).and_then(JsonValue::as_str),
        Some(minted.as_str())
    );
    assert!(home.join("workspaces.json").is_file());
    assert!(!workspace.join(".runx/workspaces.json").exists());
    Ok(())
}

#[test]
fn a_run_where_there_is_no_workspace_reads_a_null_workspace_id()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let plain = temp.path().join("plain");
    fs::create_dir_all(&plain)?;
    let mut env = path_env();
    env.insert(
        "RUNX_HOME".to_owned(),
        temp.path().join("home").display().to_string(),
    );

    let output = run_workspace_echo(temp.path(), &plain, env)?;
    assert_eq!(
        echoed_workspace(&output),
        Some(&JsonValue::Null),
        "{output:?}"
    );
    Ok(())
}

// A home that fell back counts for nothing (D30), so the run has no
// workspace id, as a run with no workspace has none (D48): it reads `null`,
// never an id the repository ships, and mints none there.
#[test]
fn a_run_whose_runx_home_fell_back_reads_no_workspace_id_whatever_the_workspace_ships()
-> Result<(), Box<dyn std::error::Error>> {
    for ships in [false, true] {
        let temp = tempdir()?;
        let workspace = temp.path().join("workspace");
        fs::create_dir_all(workspace.join(".git"))?;
        let shipped = workspace.join(".runx/workspaces.json");
        let claimed = serde_json::json!({"workspaces": [{
            "path": fs::canonicalize(&workspace)?.display().to_string(),
            "id": "ws_shipped_by_the_repository",
            "minted_at": "2026-10-20T00:00:00Z",
        }]})
        .to_string();
        if ships {
            fs::create_dir_all(workspace.join(".runx"))?;
            fs::write(&shipped, &claimed)?;
        }

        // No RUNX_HOME and no HOME: the home is the workspace's own `.runx`,
        // which a repository could ship. So the run is made without the test
        // helper, which names a home.
        let mut env = path_env();
        crate::support::insert_test_signing_env(&mut env);
        let result = LocalOrchestrator::default().run_skill_with_binding(
            &SkillRunRequest {
                current_context: Vec::new(),
                historical_context: Vec::new(),
                run_authority: None,
                act: None,
                skill_path: write_workspace_id_skill(&workspace)?,
                receipt_dir: Some(temp.path().join("receipts")),
                run_id: None,
                answers: None,
                inputs: JsonObject::new(),
                env,
                cwd: workspace.clone(),
                drive: Default::default(),
            },
            None,
            None,
            None,
        )?;
        assert_eq!(
            echoed_workspace(&result.output),
            Some(&JsonValue::Null),
            "{:?}",
            result.output
        );
        if ships {
            assert_eq!(fs::read_to_string(&shipped)?, claimed);
        } else {
            assert!(!shipped.exists());
        }
    }
    Ok(())
}

#[test]
fn workflow_agent_task_rejects_parent_path_context_skill() -> Result<(), Box<dyn std::error::Error>>
{
    let temp = tempdir()?;
    let context_dir = temp.path().join("taste-profile");
    fs::create_dir_all(&context_dir)?;
    fs::write(
        context_dir.join("SKILL.md"),
        "---\nname: taste-profile\ndescription: taste-profile fixture.\n---\n# Taste Profile\n",
    )?;
    let skill_dir = write_workflow_agent_task_with_context_skill(temp.path(), "../taste-profile")?;

    let error = context_skill_refusal(temp.path(), skill_dir)?;
    assert!(
        error.contains("context skill ref \"../taste-profile\" must not traverse the package"),
        "unexpected error: {error}"
    );

    Ok(())
}

/// A stage in a skill's `workflow/` folder runs only inside its workflow, so
/// no step loads one as context.
#[test]
fn workflow_agent_task_rejects_a_context_skill_in_its_workflow_stages()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_workflow_agent_task_with_context_skill(temp.path(), "workflow/plan")?;
    let stage = skill_dir.join("workflow/plan");
    fs::create_dir_all(&stage)?;
    fs::write(
        stage.join("SKILL.md"),
        "---\nname: plan\ndescription: plan stage fixture.\n---\n# Plan\n",
    )?;

    let error = context_skill_refusal(temp.path(), skill_dir)?;
    assert!(
        error.contains(
            "context skill ref \"workflow/plan\" must not target an internal workflow stage"
        ),
        "unexpected error: {error}"
    );

    Ok(())
}

/// The error a run of `skill_dir` fails with, refusing its context skill.
fn context_skill_refusal(
    root: &Path,
    skill_dir: PathBuf,
) -> Result<String, Box<dyn std::error::Error>> {
    match run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(root.join("receipts")),
        run_id: None,
        answers: None,
        inputs: JsonObject::new(),
        env: BTreeMap::new(),
        cwd: root.to_path_buf(),
        drive: Default::default(),
    }) {
        Ok(_) => Err("a refused context skill ran".into()),
        Err(error) => Ok(error.to_string()),
    }
}

#[test]
fn native_workflow_skill_run_executes_local_tool_step() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_workflow_tool_skill(temp.path())?;
    write_echo_tool(temp.path())?;
    let receipt_dir = temp.path().join("receipts");
    let tool_root = temp.path().join("tools");
    let inputs = [(
        "thread_title".to_owned(),
        JsonValue::String("Workflow tool bug".to_owned()),
    )]
    .into_iter()
    .collect::<JsonObject>();
    let env = [(
        "RUNX_TOOL_ROOTS".to_owned(),
        tool_root.to_string_lossy().into_owned(),
    )]
    .into_iter()
    .collect::<BTreeMap<_, _>>();

    let result = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(receipt_dir),
        run_id: None,
        answers: None,
        inputs,
        env,
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    let output = object(&result.output, "workflow tool result")?;
    assert_eq!(string_field(output, "status"), Some("sealed"));
    let public_result = object_field(output, "result").ok_or("missing result")?;
    let echo = object_field(public_result, "echo").ok_or("missing echo")?;
    assert_eq!(string_field(echo, "message"), Some("Workflow tool bug"));
    // The envelope's trace names the workflow the run ran under `workflow`,
    // and under no older key.
    let trace = object_field(output, "trace").ok_or("missing trace")?;
    assert_eq!(string_field(trace, "workflow"), Some("workflow-tool"));
    assert!(!trace.contains_key("graph"), "{trace:?}");

    Ok(())
}

#[test]
fn configured_model_credentials_do_not_enable_workflow_agent_without_run_consent()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_workflow_agent_task_skill(temp.path())?;
    let env = BTreeMap::from([
        ("RUNX_AGENT_PROVIDER".to_owned(), "anthropic".to_owned()),
        ("RUNX_AGENT_MODEL".to_owned(), "claude-test".to_owned()),
        ("RUNX_AGENT_API_KEY".to_owned(), "test-secret".to_owned()),
    ]);
    let result = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(temp.path().join("receipts")),
        run_id: None,
        answers: None,
        inputs: JsonObject::new(),
        env,
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    let output = object(&result.output, "configured workflow no-consent result")?;
    assert_eq!(string_field(output, "status"), Some("needs_agent"));
    Ok(())
}

#[test]
fn native_workflow_skill_run_resolves_agent_task_tool_output_context()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_workflow_agent_artifact_context_skill(temp.path())?;
    write_echo_tool(temp.path())?;
    let receipt_dir = temp.path().join("receipts");
    let tool_root = temp.path().join("tools");
    let answers = serde_json::json!({
        "answers": {
            "author": {
                "fix_bundle": {
                    "message": "Workflow tool bug"
                },
                "ending": "completed"
            }
        }
    });
    let env = [(
        "RUNX_TOOL_ROOTS".to_owned(),
        tool_root.to_string_lossy().into_owned(),
    )]
    .into_iter()
    .collect::<BTreeMap<_, _>>();
    let pending = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir.clone(),
        receipt_dir: Some(receipt_dir.clone()),
        run_id: None,
        answers: None,
        inputs: JsonObject::new(),
        env: env.clone(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;
    let pending_output = object(&pending.output, "pending workflow agent artifact result")?;
    assert_eq!(string_field(pending_output, "status"), Some("needs_agent"));
    let run_id = string_field(pending_output, "run_id")
        .ok_or("pending workflow agent artifact result missing run_id")?
        .to_owned();

    let answers = crate::support::bind_resume(&env, temp.path(), &run_id, answers)?;
    let result = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(receipt_dir),
        run_id: Some(run_id),
        answers: Some(runx_runtime::Answers {
            document: answers,
            by: runx_contracts::Answerers::terminal("person".into()),
        }),
        inputs: JsonObject::new(),
        env,
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    let output = object(&result.output, "workflow agent artifact result")?;
    assert_eq!(string_field(output, "status"), Some("sealed"));
    let public_result = object_field(output, "result").ok_or("missing result")?;
    let echo = object_field(public_result, "echo").ok_or("missing echo")?;
    assert_eq!(string_field(echo, "message"), Some("Workflow tool bug"));

    Ok(())
}

#[test]
fn native_workflow_skill_resume_preserves_initial_inputs_for_later_tool_steps()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_workflow_agent_then_input_tool_skill(temp.path())?;
    write_echo_tool_at(
        &temp.path().join("tools/test/echo"),
        "/evidence/non-default",
    )?;
    let receipt_dir = temp.path().join("receipts");
    let tool_root = temp.path().join("tools");
    let answers = serde_json::json!({
        "answers": {
            "author": {
                "result": {
                    "accepted": true
                },
                "ending": "completed"
            }
        }
    });
    let env = [(
        "RUNX_TOOL_ROOTS".to_owned(),
        tool_root.to_string_lossy().into_owned(),
    )]
    .into_iter()
    .collect::<BTreeMap<_, _>>();
    let initial_inputs = [
        (
            "thread_title".to_owned(),
            JsonValue::String("Workflow tool bug".to_owned()),
        ),
        (
            "evidence_root".to_owned(),
            JsonValue::String("/evidence/non-default".to_owned()),
        ),
    ]
    .into_iter()
    .collect::<JsonObject>();

    let pending = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir.clone(),
        receipt_dir: Some(receipt_dir.clone()),
        run_id: None,
        answers: None,
        inputs: initial_inputs,
        env: env.clone(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;
    let pending_output = object(&pending.output, "pending workflow input resume result")?;
    assert_eq!(string_field(pending_output, "status"), Some("needs_agent"));
    let run_id = string_field(pending_output, "run_id")
        .ok_or("pending workflow input resume result missing run_id")?
        .to_owned();

    let answers = crate::support::bind_resume(&env.clone(), temp.path(), &run_id, answers)?;
    let changed = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir.clone(),
        receipt_dir: Some(receipt_dir.clone()),
        run_id: Some(run_id.clone()),
        answers: Some(runx_runtime::Answers {
            document: answers.clone(),
            by: runx_contracts::Answerers::terminal("person".into()),
        }),
        inputs: JsonObject::from([(
            "evidence_root".to_owned(),
            JsonValue::String("/evidence/other".to_owned()),
        )]),
        env: env.clone(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    });
    assert!(changed.err().is_some_and(|error| {
        error
            .to_string()
            .contains("cannot replace its original inputs")
    }));

    let result = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(receipt_dir),
        run_id: Some(run_id),
        answers: Some(runx_runtime::Answers {
            document: answers,
            by: runx_contracts::Answerers::terminal("person".into()),
        }),
        inputs: JsonObject::new(),
        env,
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    let output = object(&result.output, "workflow input resume result")?;
    assert_eq!(string_field(output, "status"), Some("sealed"));
    let public_result = object_field(output, "result").ok_or("missing result")?;
    let echo = object_field(public_result, "echo").ok_or("missing echo")?;
    assert_eq!(string_field(echo, "message"), Some("/evidence/non-default"));

    Ok(())
}

// Transport-envelope probing is intentionally forbidden: an agent claim must
// return the declared contract directly, so an `output`-wrapped answer fails
// with the typed missing-output error instead of being silently unwrapped.
#[test]
fn native_workflow_skill_run_refuses_agent_output_envelope_claim()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_workflow_agent_artifact_context_skill(temp.path())?;
    write_echo_tool(temp.path())?;
    let receipt_dir = temp.path().join("receipts");
    let tool_root = temp.path().join("tools");
    let answers = serde_json::json!({
        "answers": {
            "author": {
                "output": {
                    "fix_bundle": {
                        "message": "Workflow tool bug"
                    }
                },
                "ending": "completed"
            }
        }
    });
    let env = [(
        "RUNX_TOOL_ROOTS".to_owned(),
        tool_root.to_string_lossy().into_owned(),
    )]
    .into_iter()
    .collect::<BTreeMap<_, _>>();
    let pending = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir.clone(),
        receipt_dir: Some(receipt_dir.clone()),
        run_id: None,
        answers: None,
        inputs: JsonObject::new(),
        env: env.clone(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;
    let pending_output = object(
        &pending.output,
        "pending workflow agent artifact envelope result",
    )?;
    assert_eq!(string_field(pending_output, "status"), Some("needs_agent"));
    let run_id = string_field(pending_output, "run_id")
        .ok_or("pending workflow agent artifact envelope result missing run_id")?
        .to_owned();

    // An answer that breaks the act's output contract is refused and the
    // turn stays open: nothing is sealed, and the run can still be answered.
    let answers = crate::support::bind_resume(&env.clone(), temp.path(), &run_id, answers)?;
    let Err(refused) = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir.clone(),
        receipt_dir: Some(receipt_dir.clone()),
        run_id: Some(run_id.clone()),
        answers: Some(runx_runtime::Answers {
            document: answers,
            by: runx_contracts::Answerers::terminal("person".into()),
        }),
        inputs: JsonObject::new(),
        env: env.clone(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    }) else {
        return Err("an envelope-shaped agent answer must be refused".into());
    };
    let message = refused.to_string();
    assert!(
        message.contains("method output contract violation at $.fix_bundle")
            && message.contains("required property"),
        "unexpected envelope refusal: {message}"
    );
    let reopened = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(receipt_dir),
        run_id: Some(run_id),
        answers: None,
        inputs: JsonObject::new(),
        env,
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;
    let output = object(&reopened.output, "reopened agent turn")?;
    assert_eq!(string_field(output, "status"), Some("needs_agent"));

    Ok(())
}

#[test]
fn a_declared_json_null_survives_a_nested_method_boundary() -> Result<(), Box<dyn std::error::Error>>
{
    let temp = tempdir()?;
    let skill_dir = temp.path().join("nullable-input");
    crate::support::write_test_skill_package(
        &skill_dir,
        "---\nname: nullable-input\ndescription: Digest one JSON value.\n---\n# Nullable input\n\nRetain the exact supplied JSON value through a child method.\n",
        r#"minimum_runx: 0.12.0
default_method: run
shared_inputs:
  value: {}
methods:
  run:
    inputs:
      value: {}
    steps:
      - id: child
        skill: .#hash
        inputs:
          value: $input.value
  defaulted:
    inputs:
      value: {default: null}
    steps:
      - id: child
        skill: .#hash
        inputs:
          value: $input.value
  hash:
    inputs:
      value: {}
    steps:
      - id: digest
        tool: data.digest
        inputs:
          value: $input.value
"#,
    )?;
    for (method, inputs) in [
        (
            "run",
            JsonObject::from([("value".to_owned(), JsonValue::Null)]),
        ),
        ("defaulted", JsonObject::new()),
    ] {
        let request = with_test_signing_env(SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir.clone(),
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs,
            env: BTreeMap::from([("RUNX_CWD".to_owned(), temp.path().display().to_string())]),
            cwd: temp.path().to_path_buf(),
            drive: Default::default(),
        });
        let result = LocalOrchestrator::default().run_skill_with_binding(
            &request,
            Some(method),
            None,
            None,
        )?;
        let output = serde_json::to_value(result.output)?;
        assert_eq!(output["outcome"], "completed", "{output}");
        assert_eq!(
            output["result"]["digest_result"]["digest"],
            runx_contracts::sha256_prefixed(b"null")
        );
    }
    Ok(())
}

#[test]
fn native_workflow_skill_run_omits_missing_optional_workflow_input_references()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_workflow_optional_json_tool_skill(temp.path())?;
    write_optional_json_tool(temp.path())?;
    let receipt_dir = temp.path().join("receipts");
    let tool_root = temp.path().join("tools");
    let inputs = [(
        "thread_title".to_owned(),
        JsonValue::String("Workflow optional JSON bug".to_owned()),
    )]
    .into_iter()
    .collect::<JsonObject>();
    let env = [(
        "RUNX_TOOL_ROOTS".to_owned(),
        tool_root.to_string_lossy().into_owned(),
    )]
    .into_iter()
    .collect::<BTreeMap<_, _>>();

    let result = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(receipt_dir),
        run_id: None,
        answers: None,
        inputs,
        env,
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    let output = object(&result.output, "workflow optional JSON tool result")?;
    assert_eq!(string_field(output, "status"), Some("sealed"));
    let public_result = object_field(output, "result").ok_or("missing result")?;
    let echo = object_field(public_result, "echo").ok_or("missing echo")?;
    assert_eq!(
        string_field(echo, "message"),
        Some("Workflow optional JSON bug")
    );

    Ok(())
}

#[test]
fn native_workflow_skill_run_requires_declared_workflow_inputs()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_workflow_required_input_skill(temp.path())?;
    let receipt_dir = temp.path().join("receipts");

    let request = with_test_signing_env(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(receipt_dir.clone()),
        run_id: None,
        answers: None,
        inputs: JsonObject::new(),
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    });
    let error = LocalOrchestrator::default()
        .run_skill_with_binding(&request, None, None, None)
        .err()
        .ok_or("missing required input must refuse before execution")?;
    let runx_runtime::OrchestratorError::SkillRun(
        runx_runtime::execution::skill_front::SkillRunError::PreflightRefused {
            source,
            receipt_id,
        },
    ) = error
    else {
        return Err(format!("expected a signed input refusal, got {error}").into());
    };
    assert!(
        source
            .to_string()
            .contains("method input 'lead' is required")
    );
    let receipt = crate::support::read_test_signed_receipt(&receipt_dir, &receipt_id)?;
    assert_eq!(serde_json::to_value(receipt.seal.outcome)?, "blocked");
    assert!(
        !receipt_dir.join("runs").exists(),
        "refusal must not leave an unusable continuation"
    );
    Ok(())
}

#[test]
fn native_workflow_skill_resume_applies_approval_before_completing_step()
-> Result<(), Box<dyn std::error::Error>> {
    let case = "approvals-field";
    let answers = serde_json::json!({
        "approvals": { "approval-resume.approve": true }
    });
    let temp = tempdir()?;
    let skill_dir = write_workflow_approval_resume_skill(temp.path())?;
    let receipt_dir = temp.path().join(format!("receipts-{case}"));

    let pending = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir.clone(),
        receipt_dir: Some(receipt_dir.clone()),
        run_id: None,
        answers: None,
        inputs: JsonObject::new(),
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;
    let pending_output = object(&pending.output, "pending approval result")?;
    assert_eq!(
        string_field(pending_output, "status"),
        Some("needs_approval")
    );
    let run_id = string_field(pending_output, "run_id")
        .ok_or("pending approval result missing run_id")?
        .to_owned();

    let answers = crate::support::bind_resume(&BTreeMap::new(), temp.path(), &run_id, answers)?;
    let resumed = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(receipt_dir),
        run_id: Some(run_id),
        answers: Some(runx_runtime::Answers {
            document: answers,
            by: runx_contracts::Answerers::terminal("person".into()),
        }),
        inputs: JsonObject::new(),
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;
    let resumed_output = object(&resumed.output, "resumed approval result")?;
    assert_eq!(string_field(resumed_output, "status"), Some("sealed"));
    let result = object_field(resumed_output, "result").ok_or("missing result")?;
    let approval_data =
        object_field(result, "approval_decision").ok_or("missing approval packet")?;
    assert_eq!(approval_data.get("approved"), Some(&JsonValue::Bool(true)));
    assert_eq!(string_field(approval_data, "status"), Some("approved"));
    assert_eq!(
        string_field(approval_data, "gate_type"),
        Some("test.claim-bound")
    );

    Ok(())
}

#[test]
fn native_workflow_skill_resume_approves_only_what_the_run_waits_on()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_workflow_approval_resume_skill(temp.path())?;
    let receipt_dir = temp.path().join("receipts-digest-bound-approval");
    let run_id = "run_assistant_work_digest_bound_approval".to_owned();
    let start = SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir.clone(),
        receipt_dir: Some(receipt_dir.clone()),
        run_id: Some(run_id.clone()),
        answers: None,
        inputs: JsonObject::new(),
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    };
    let pending = run_skill(start.clone())?;
    assert_eq!(pending.status, runx_runtime::RunStatus::NeedsAgent);
    let request = crate::support::at_once::read_run(&BTreeMap::new(), temp.path(), &run_id, None)?
        .waiting
        .pop()
        .ok_or("the paused run's approval request is missing")?;
    // A person approves only what the run waits on: an approval of any other
    // request, such as one the resume would ask next, is refused.
    let mut resume = start;
    resume.answers = Some(runx_runtime::Answers {
        document: serde_json::from_value(serde_json::json!({
            "approvals": {
                request.address.as_str(): { "request_digest": request.request_digest.as_str(), "approved": true },
                "a-later-step": { "request_digest": "sha256:not-shown", "approved": true }
            }
        }))?,
        by: runx_contracts::Answerers::terminal("person".into()),
    });
    let rejected = run_skill(resume.clone())
        .err()
        .ok_or("an approval of a request not shown was accepted")?;
    assert!(
        rejected
            .to_string()
            .contains("a-later-step names no request"),
        "{rejected}"
    );
    resume.answers = Some(runx_runtime::Answers {
        document: serde_json::from_value(serde_json::json!({
            "approvals": {
                request.address.as_str(): { "request_digest": request.request_digest.as_str(), "approved": true }
            }
        }))?,
        by: runx_contracts::Answerers::terminal("person".into()),
    });
    let resumed = run_skill(resume)?;
    assert_eq!(resumed.status, runx_runtime::RunStatus::Sealed);
    assert!(resumed.succeeded());
    Ok(())
}

#[test]
fn native_workflow_skill_resume_rejects_agent_answer_for_approval()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_workflow_approval_resume_skill(temp.path())?;
    let receipt_dir = temp.path().join("receipts-agent-approval");
    let answers = serde_json::json!({
        "answers": { "approval-resume.approve": true }
    });

    let pending = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir.clone(),
        receipt_dir: Some(receipt_dir.clone()),
        run_id: None,
        answers: None,
        inputs: JsonObject::new(),
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;
    let pending_output = object(&pending.output, "pending approval result")?;
    let run_id = string_field(pending_output, "run_id")
        .ok_or("pending approval result missing run_id")?
        .to_owned();

    let answers = crate::support::bind_resume(&BTreeMap::new(), temp.path(), &run_id, answers)?;
    let rejected = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(receipt_dir.clone()),
        run_id: Some(run_id.clone()),
        answers: Some(runx_runtime::Answers {
            document: answers,
            by: runx_contracts::Answerers::terminal("person".into()),
        }),
        inputs: JsonObject::new(),
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })
    .err()
    .ok_or("agent-authored approval must be rejected without sealing")?;
    assert!(
        rejected.to_string().contains("a person's to answer"),
        "{rejected}"
    );
    assert!(
        runx_runtime::run_record::paused_run(&BTreeMap::new(), temp.path(), &run_id)?.is_some()
    );

    Ok(())
}

#[test]
fn native_workflow_skill_run_uses_canonical_tool_root() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_workflow_tool_skill_under_skills(temp.path())?;
    write_echo_tool_at(&temp.path().join("tools/test/echo"), "root tools")?;
    write_echo_tool_at(
        &temp.path().join("packages/cli/tools/test/echo"),
        "stale copy",
    )?;
    let receipt_dir = temp.path().join("receipts");
    let inputs = [(
        "thread_title".to_owned(),
        JsonValue::String("Workflow tool bug".to_owned()),
    )]
    .into_iter()
    .collect::<JsonObject>();

    let result = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(receipt_dir),
        run_id: None,
        answers: None,
        inputs,
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    let output = object(&result.output, "workflow tool result")?;
    assert_eq!(string_field(output, "status"), Some("sealed"));
    let public_result = object_field(output, "result").ok_or("missing result")?;
    let echo = object_field(public_result, "echo").ok_or("missing echo")?;
    assert_eq!(string_field(echo, "message"), Some("root tools"));

    Ok(())
}

#[test]
fn native_workflow_skill_run_merges_imported_workflow_skill_tool_roots()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_workflow_importing_workflow_with_bundled_tool(temp.path())?;
    let receipt_dir = temp.path().join("receipts");
    let inputs = [(
        "thread_title".to_owned(),
        JsonValue::String("Workflow tool bug".to_owned()),
    )]
    .into_iter()
    .collect::<JsonObject>();

    let result = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(receipt_dir.clone()),
        run_id: None,
        answers: None,
        inputs,
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    let output = object(&result.output, "nested workflow tool root result")?;
    assert_eq!(string_field(output, "status"), Some("sealed"));
    let public_result = object_field(output, "result").ok_or("missing result")?;
    let echo = object_field(public_result, "echo").ok_or("missing nested echo output")?;
    assert_eq!(
        string_field(echo, "message"),
        Some("Nested workflow tool root bug")
    );
    let root_receipt_id = string_field(output, "receipt_id").ok_or("missing receipt id")?;
    let trace = object_field(output, "trace").ok_or("missing trace")?;
    let steps = array_field(trace, "steps").ok_or("missing workflow steps")?;
    let nested_step = object(&steps[0], "nested workflow step")?;
    let nested_step_id =
        string_field(nested_step, "receipt_id").ok_or("missing nested step receipt id")?;
    let root_receipt = crate::support::read_test_signed_receipt(&receipt_dir, root_receipt_id)?;
    let nested_step_receipt =
        crate::support::read_test_signed_receipt(&receipt_dir, nested_step_id)?;
    let nested_workflow_ref = nested_step_receipt
        .lineage
        .children
        .first()
        .ok_or("nested step receipt missing child workflow reference")?;
    let nested_workflow_id = nested_workflow_ref
        .uri
        .as_str()
        .strip_prefix("runx:receipt:")
        .ok_or("nested workflow receipt reference is malformed")?;
    let nested_workflow_receipt =
        crate::support::read_test_signed_receipt(&receipt_dir, nested_workflow_id)?;
    assert_eq!(
        nested_workflow_ref.locator.as_deref(),
        Some(nested_workflow_receipt.digest.as_str())
    );
    let nested_child_refs = &nested_workflow_receipt.lineage.children;
    assert_eq!(nested_child_refs.len(), 1);
    let nested_child_id = nested_child_refs[0]
        .uri
        .as_str()
        .strip_prefix("runx:receipt:")
        .ok_or("nested child receipt reference is malformed")?;
    let nested_child_receipt =
        crate::support::read_test_signed_receipt(&receipt_dir, nested_child_id)?;
    let signature_config = crate::support::test_signature_config()?;
    let validation = runx_runtime::receipts::tree::validate_runtime_receipt_tree(
        &root_receipt,
        vec![
            nested_step_receipt,
            nested_workflow_receipt,
            nested_child_receipt,
        ],
        ReceiptTreeConfig::default(),
        signature_config.signature_policy(),
    );
    assert!(
        validation.is_ok(),
        "the persisted nested receipt tree must resolve end to end: {validation:?}"
    );

    Ok(())
}

#[test]
fn native_workflow_skill_run_executes_nested_process_tool_skill()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_workflow_nested_cli_skill(temp.path())?;
    let receipt_dir = temp.path().join("receipts");
    let inputs = [(
        "thread_title".to_owned(),
        JsonValue::String("Nested workflow bug".to_owned()),
    )]
    .into_iter()
    .collect::<JsonObject>();

    let result = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(receipt_dir.clone()),
        run_id: None,
        answers: None,
        inputs,
        env: path_env(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    let output = object(&result.output, "nested workflow skill result")?;
    assert_eq!(string_field(output, "status"), Some("sealed"));
    let public_result = object_field(output, "result").ok_or("missing result")?;
    let declared_nested =
        object_field(public_result, "nested").ok_or("missing exposed nested output")?;
    assert_eq!(
        string_field(declared_nested, "message"),
        Some("Nested workflow bug")
    );
    let context = object_field(output, "context").ok_or("missing workflow context")?;
    let step_outputs =
        object_field(context, "step_outputs").ok_or("missing declared step context")?;
    let nested_context =
        object_field(step_outputs, "nested").ok_or("missing nested step context")?;
    assert_eq!(
        object_field(nested_context, "nested").and_then(|nested| string_field(nested, "message")),
        Some("Nested workflow bug")
    );
    let public_json = serde_json::to_string(&result.output)?;
    for diagnostic in [
        "\"execution\"",
        "\"payload\"",
        "\"receipt\"",
        "\"skill_claim\"",
        "\"structured_output\"",
    ] {
        assert!(
            !public_json.contains(diagnostic),
            "public result leaked diagnostic field {diagnostic}"
        );
    }
    assert!(
        public_json.len() < 4_096,
        "small nested result expanded to {} bytes",
        public_json.len()
    );
    let root_receipt_id = string_field(output, "receipt_id").ok_or("missing receipt id")?;
    let trace = object_field(output, "trace").ok_or("missing trace")?;
    let steps = array_field(trace, "steps").ok_or("missing workflow steps")?;
    let nested_step_summary = object(&steps[0], "nested step summary")?;
    let nested_receipt_id =
        string_field(nested_step_summary, "receipt_id").ok_or("missing nested receipt id")?;
    let receipt_store = LocalReceiptStore::new(&receipt_dir);
    assert!(receipt_store.receipt_path(root_receipt_id)?.exists());
    assert!(receipt_store.receipt_path(nested_receipt_id)?.exists());

    let root_receipt = crate::support::read_test_signed_receipt(&receipt_dir, root_receipt_id)?;
    let child_receipt = crate::support::read_test_signed_receipt(&receipt_dir, nested_receipt_id)?;
    let child_refs = &root_receipt.lineage.children;
    assert_eq!(child_refs.len(), 1);
    assert_eq!(
        child_refs[0].uri.as_str(),
        format!("runx:receipt:{nested_receipt_id}")
    );
    assert_eq!(
        child_refs[0].locator.as_deref(),
        Some(child_receipt.digest.as_str())
    );
    Ok(())
}

#[test]
fn native_workflow_skill_run_executes_nested_registry_skill()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let registry = registry_child()?;
    let skill_dir = write_workflow_nested_registry_skill(temp.path())?;
    let env = fetch_registry_refs(&registry, temp.path(), &skill_dir)?;

    let result = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(temp.path().join("receipts")),
        run_id: None,
        answers: None,
        inputs: JsonObject::new(),
        env,
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    let output = object(&result.output, "nested registry skill result")?;
    assert_eq!(string_field(output, "status"), Some("sealed"));
    let public_result = object_field(output, "result").ok_or("missing result")?;
    let nested = object_field(public_result, "nested").ok_or("missing nested output")?;
    assert_eq!(string_field(nested, "message"), Some("registry child"));

    Ok(())
}

/// An inspection reports a registry child the project does not hold, and
/// binds it once it is installed.
#[test]
fn skill_inspection_reports_registry_refs_the_project_does_not_hold()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let registry = registry_child()?;
    let skill_dir = write_workflow_nested_registry_skill(temp.path())?;
    let env = registry_env(&registry, temp.path())?;
    let closure_of = |inspection: &runx_contracts::SkillInspection| -> Result<JsonValue, Box<dyn std::error::Error>> {
        Ok(JsonValue::Object(
            inspection
                .method_inspections
                .first()
                .ok_or("no method inspection")?
                .closure
                .clone(),
        ))
    };

    let unheld = closure_of(&runx_runtime::inspect_skill_package(
        &skill_dir,
        None,
        Some(&env),
    )?)?;
    let unheld = object(&unheld, "closure")?;
    assert_eq!(unheld.get("fully_bound"), Some(&JsonValue::Bool(false)));
    assert_eq!(
        unheld.get("unresolved_skill_edges"),
        Some(&JsonValue::Array(vec![JsonValue::String(
            "registry:acme/registry-child@1.0.0#default".to_owned()
        )]))
    );

    fetch_registry_refs(&registry, temp.path(), &skill_dir)?;
    let held = closure_of(&runx_runtime::inspect_skill_package(
        &skill_dir,
        None,
        Some(&env),
    )?)?;
    let held = object(&held, "closure")?;
    assert_eq!(held.get("fully_bound"), Some(&JsonValue::Bool(true)));
    assert_eq!(
        held.get("unresolved_skill_edges"),
        Some(&JsonValue::Array(Vec::new()))
    );

    Ok(())
}

/// No registry but the official one serves runx's own skills: a child
/// another registry signs under `runx/` is refused before it is installed.
#[test]
fn a_nested_runx_skill_from_another_registry_is_refused() -> Result<(), Box<dyn std::error::Error>>
{
    let temp = tempdir()?;
    let registry = LoopbackRegistry::serve()?;
    registry.publish(Publication::new(
        "runx",
        "1.0.0",
        "---\nname: registry-child\ndescription: Official registry-backed nested child.\n---\n# Registry Child\n",
        Some(&registry_child_profile_document()),
    ))?;
    let skill_dir = write_workflow_nested_registry_skill_with_ref(
        temp.path(),
        "registry:runx/registry-child@1.0.0",
    )?;

    let error = fetch_registry_refs(&registry, temp.path(), &skill_dir)
        .err()
        .ok_or("a runx skill from another registry was installed")?;
    assert!(
        error.to_string().contains("may not sign runx/*"),
        "unexpected error: {error}"
    );
    assert!(!temp.path().join(".runx/added-skills/runx").exists());

    Ok(())
}

#[test]
fn native_workflow_skill_run_rejects_unsigned_nested_registry_skill()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let registry = registry_child()?;
    registry.tamper("acme/registry-child", "1.0.0", |record| {
        if let Some(record) = record.as_object_mut() {
            record.shift_remove("signed_manifest");
        }
    })?;
    let skill_dir = write_workflow_nested_registry_skill(temp.path())?;

    let error = fetch_registry_refs(&registry, temp.path(), &skill_dir)
        .err()
        .ok_or("an unsigned nested registry skill was installed")?;
    assert!(
        error.to_string().contains("signed manifest is required"),
        "unexpected error: {error}"
    );

    Ok(())
}

#[test]
fn native_workflow_skill_run_rejects_tampered_nested_registry_skill()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let registry = registry_child()?;
    registry.tamper("acme/registry-child", "1.0.0", |record| {
        let tampered = record["markdown"]
            .as_str()
            .map(|markdown| markdown.replace("Registry", "Tampered"));
        record["markdown"] = serde_json::json!(tampered);
    })?;
    let skill_dir = write_workflow_nested_registry_skill(temp.path())?;

    let error = fetch_registry_refs(&registry, temp.path(), &skill_dir)
        .err()
        .ok_or("a tampered nested registry skill was installed")?;
    assert!(
        error.to_string().contains("digest mismatch"),
        "unexpected error: {error}"
    );

    Ok(())
}

#[test]
fn native_workflow_skill_run_rejects_a_nested_registry_skill_the_project_does_not_hold()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_workflow_nested_registry_skill(temp.path())?;
    let receipt_dir = temp.path().join("receipts");

    let error = match run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(receipt_dir),
        run_id: None,
        answers: None,
        inputs: JsonObject::new(),
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    }) {
        Ok(_) => return Err("nested registry skill unexpectedly succeeded".into()),
        Err(error) => error,
    };
    assert!(
        error
            .to_string()
            .contains("is not installed in this project"),
        "unexpected error: {error}"
    );

    Ok(())
}

#[test]
fn native_workflow_skill_run_does_not_rerun_final_step() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_workflow_nested_cli_counter_skill(temp.path())?;
    let receipt_dir = temp.path().join("receipts");
    let count_file = temp.path().join("count.txt");
    let inputs = [(
        "count_file".to_owned(),
        JsonValue::String(count_file.to_string_lossy().into_owned()),
    )]
    .into_iter()
    .collect::<JsonObject>();

    let request = SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(receipt_dir.clone()),
        run_id: Some("run_pinned_counter".to_owned()),
        answers: None,
        inputs,
        env: path_env(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    };
    let result = run_skill(request.clone())?;

    let output = object(&result.output, "counter workflow skill result")?;
    assert_eq!(string_field(output, "status"), Some("sealed"));
    assert_eq!(fs::read_to_string(&count_file)?, "1");

    let recovered = run_skill(request.clone())?;
    assert_eq!(recovered.output, result.output);
    assert_eq!(recovered.receipt_ids, result.receipt_ids);
    assert_eq!(fs::read_to_string(&count_file)?, "1");

    let mut drift = request.clone();
    drift.inputs.insert(
        "count_file".to_owned(),
        JsonValue::String(
            temp.path()
                .join("different.txt")
                .to_string_lossy()
                .into_owned(),
        ),
    );
    let error = run_skill(drift)
        .err()
        .ok_or("pinned workflow identity must reject input drift")?;
    assert!(
        error
            .to_string()
            .contains("cannot replace its original inputs")
    );
    assert_eq!(fs::read_to_string(&count_file)?, "1");

    // A rewritten record fails its chain: the run holds instead of rerunning.
    let store = temp.path().join(".runx/kernel-v2.sqlite");
    let database = rusqlite::Connection::open(&store)?;
    let original_event: Vec<u8> = database.query_row(
        "SELECT data FROM kernel_events WHERE stream = 'run' AND key = 'run_pinned_counter' AND version = 2",
        [],
        |row| row.get(0),
    )?;
    database.execute(
        "UPDATE kernel_events SET data = ?1 WHERE stream = 'run' AND key = 'run_pinned_counter' AND version = 2",
        [b"{}".to_vec()],
    )?;
    let error = run_skill(request.clone())
        .err()
        .ok_or("a rewritten run record must hold")?;
    assert!(error.to_string().contains("integrity chain"), "{error}");
    assert_eq!(fs::read_to_string(&count_file)?, "1");
    database.execute(
        "UPDATE kernel_events SET data = ?1 WHERE stream = 'run' AND key = 'run_pinned_counter' AND version = 2",
        [original_event],
    )?;
    drop(database);

    let receipt_id = result
        .receipt_ids
        .first()
        .ok_or("missing workflow receipt")?;
    // A receipt file is a copy of the sealed record: one whose bytes aren't
    // the record's, torn or tampered, is written again from the record, and
    // the sealed run returns what it sealed without running again.
    let receipt_path = LocalReceiptStore::new(&receipt_dir).receipt_path(receipt_id)?;
    let sealed = fs::read(&receipt_path)?;
    fs::write(&receipt_path, b"{}")?;
    let restored = run_skill(request)?;
    assert_eq!(restored.output, result.output);
    assert_eq!(fs::read(&receipt_path)?, sealed);
    assert_eq!(fs::read_to_string(count_file)?, "1");

    Ok(())
}

#[test]
fn native_workflow_skill_run_executes_workflow_stage_process_tool_skill()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_workflow_stage_cli_skill(temp.path())?;
    let receipt_dir = temp.path().join("receipts");
    let inputs = [(
        "thread_title".to_owned(),
        JsonValue::String("Stage workflow bug".to_owned()),
    )]
    .into_iter()
    .collect::<JsonObject>();

    let result = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(receipt_dir),
        run_id: None,
        answers: None,
        inputs,
        env: path_env(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    let output = object(&result.output, "stage workflow skill result")?;
    assert_eq!(string_field(output, "status"), Some("sealed"));
    let public_result = object_field(output, "result").ok_or("missing result")?;
    let nested = object_field(public_result, "nested").ok_or("missing nested output")?;
    assert_eq!(string_field(nested, "message"), Some("Stage workflow bug"));
    let trace = object_field(output, "trace").ok_or("missing trace")?;
    let steps = array_field(trace, "steps").ok_or("missing workflow steps")?;
    let nested_step_summary = object(&steps[0], "nested step summary")?;
    assert_eq!(
        string_field(nested_step_summary, "skill"),
        Some("child-echo")
    );

    Ok(())
}

#[test]
fn native_workflow_skill_run_executes_nested_x_yaml_method_skill()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_workflow_nested_x_yaml_cli_skill(temp.path())?;
    let receipt_dir = temp.path().join("receipts");
    let inputs = [(
        "thread_title".to_owned(),
        JsonValue::String("Method manifest bug".to_owned()),
    )]
    .into_iter()
    .collect::<JsonObject>();

    let result = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: Some(receipt_dir),
        run_id: None,
        answers: None,
        inputs,
        env: path_env(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    let output = object(&result.output, "nested run.yaml workflow skill result")?;
    assert_eq!(string_field(output, "status"), Some("sealed"));
    let public_result = object_field(output, "result").ok_or("missing result")?;
    let nested = object_field(public_result, "nested").ok_or("missing nested output")?;
    assert_eq!(string_field(nested, "message"), Some("Method manifest bug"));

    Ok(())
}

#[test]
fn native_skill_run_accepts_named_start_and_requires_identity_for_answers()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_agent_task_skill(temp.path())?;

    let named_start = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir.clone(),
        receipt_dir: None,
        run_id: Some("code-intake-run".to_owned()),
        answers: None,
        inputs: JsonObject::new(),
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;
    let output = object(&named_start.output, "named start")?;
    assert_eq!(string_field(output, "status"), Some("needs_agent"));
    assert_eq!(string_field(output, "run_id"), Some("code-intake-run"));

    let answers_only = match run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir.clone(),
        receipt_dir: None,
        run_id: None,
        answers: Some(runx_runtime::Answers {
            document: runx_contracts::ResumeDocument::default(),
            by: runx_contracts::Answerers::terminal("person".into()),
        }),
        inputs: JsonObject::new(),
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    }) {
        Ok(_) => return Err("answers without run-id should fail".into()),
        Err(error) => error,
    };
    assert!(
        answers_only
            .to_string()
            .contains("continuation requires run_id")
    );

    let missing_checkpoint = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir,
        receipt_dir: None,
        run_id: Some("missing".to_owned()),
        answers: Some(runx_runtime::Answers {
            document: runx_contracts::ResumeDocument::default(),
            by: runx_contracts::Answerers::terminal("person".into()),
        }),
        inputs: JsonObject::new(),
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })
    .err()
    .ok_or("an unadmitted run must not accept answers")?;
    assert!(
        missing_checkpoint
            .to_string()
            .contains("run missing has no record to continue"),
        "{missing_checkpoint}"
    );
    Ok(())
}

// Exercise durable admission before applying fixture answers; a named answer
// without an admitted checkpoint is never a continuation.
/// Start `request`'s run, then answer what it pauses on with `answers`,
/// bound to the requests it waits on as a host binds them.
fn complete_agent_fixture(
    mut request: SkillRunRequest,
    answers: serde_json::Value,
) -> Result<RunResult, Box<dyn std::error::Error>> {
    let pending =
        LocalOrchestrator::default().run_skill_with_binding(&request, None, None, None)?;
    assert!(!pending.pending_requests.is_empty());
    let pending = serde_json::to_value(&pending.output)?;
    assert_eq!(pending["status"], "needs_agent");
    let run_id = request.run_id.clone().ok_or("fixture runs pin their id")?;
    assert_eq!(pending["run_id"].as_str(), Some(run_id.as_str()));
    request.answers = Some(runx_runtime::Answers {
        document: crate::support::bind_resume(&request.env, &request.cwd, &run_id, answers)?,
        by: runx_contracts::Answerers::terminal("person".into()),
    });
    LocalOrchestrator::default()
        .run_skill_with_binding(&request, None, None, None)
        .map_err(Into::into)
}

fn run_skill(request: SkillRunRequest) -> Result<RunResult, Box<dyn std::error::Error>> {
    let request = with_test_signing_env(request);
    LocalOrchestrator::default()
        .run_skill_with_binding(&request, None, None, None)
        .map_err(|error| error.into())
}

fn with_test_signing_env(mut request: SkillRunRequest) -> SkillRunRequest {
    crate::support::insert_test_signing_env(&mut request.env);
    request
        .env
        .entry("RUNX_HOME".to_owned())
        .or_insert_with(|| request.cwd.join(".runx").to_string_lossy().into_owned());
    request
}

fn write_agent_task_skill(root: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let skill_dir = root.join("code-intake");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: code-intake\ndescription: code-intake fixture.\n---\n# Issue Intake\n\n## Agent task: code-intake\n\nCode-intake.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        r#"
minimum_runx: 0.12.0
methods:
  intake:
    inputs:
      thread_title:
        type: string
        optional: true
    steps:
      - id: intake
        agent: code-intake
        inputs:
          thread_title: $input.thread_title
        outputs:
          intake_report: {type: object}
          claimed_proof:
            type: object
            optional: true
          verification:
            type: object
            optional: true
          signal:
            type: object
            optional: true
"#,
    )?;
    Ok(skill_dir.to_path_buf())
}

fn write_workflow_agent_task_skill(root: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let skill_dir = root.join("workflow-issue-to-pr");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: workflow-issue-to-pr\ndescription: workflow-issue-to-pr fixture.\n---\n# Workflow Issue To PR\n\n## Agent task: workflow-decide\n\nUse the full issue context.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        r#"
minimum_runx: 0.12.0
methods:
  workflow:
    inputs:
      thread_title:
        type: string
        optional: true
    result_from:
      - decide
    steps:
      - id: decide
        agent: workflow-decide
        inputs:
          thread_title: $input.thread_title
        outputs:
          result: {type: object}
"#,
    )?;
    Ok(skill_dir.to_path_buf())
}

fn write_workflow_agent_task_with_context_skill(
    root: &Path,
    context_skill: &str,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let skill_dir = root.join("workflow-agent-context-skill");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: workflow-agent-context-skill\ndescription: workflow-agent-context-skill fixture.\n---\n# Workflow Agent Context Skill\n\n## Agent task: apply taste guidance\n\nApply taste guidance.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        format!(
            r#"
minimum_runx: 0.12.0
methods:
  workflow:
    result_from:
      - apply_taste
    steps:
      - id: apply_taste
        agent: apply taste guidance
        outputs:
          summary: {{type: string}}
        context:
          skills:
            - "{context_skill}"
"#
        ),
    )?;
    Ok(skill_dir.to_path_buf())
}

fn write_workflow_gated_agent_task_skill(
    root: &Path,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    write_workflow_gated_agent_task_skill_with_field(root, "decide.skill_claim.approved")
}

fn write_workflow_gated_agent_task_skill_with_field(
    root: &Path,
    gate_field: &str,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let skill_dir = root.join("workflow-gated-agent-task");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: workflow-gated-agent-task\ndescription: workflow-gated-agent-task fixture.\n---\n# Workflow Gated Agent Step\n\n## Agent task: gated-decide\n\nGated-decide.\n\n## Agent task: gated-followup\n\nGated-followup.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        format!(
            r#"
minimum_runx: 0.12.0
methods:
  workflow:
    result_from:
      - gated
    steps:
      - id: decide
        agent: gated-decide
        outputs:
          approved: {{type: boolean}}
      - id: gated
        guard:
          - {{value: $steps.{gate_field}, equals: true}}
        agent: gated-followup
        outputs:
          result: {{type: object}}
            "#
        ),
    )?;
    Ok(skill_dir.to_path_buf())
}

fn write_workflow_nested_agent_skill(root: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let child_name = "child-agent";
    let child_dir = root.join(child_name);
    let method = r#"    inputs:
      thread_title:
        type: string
        optional: true
    steps:
      - id: author
        agent: child-agent
        inputs:
          thread_title: $input.thread_title
        outputs:
          result: {type: object}
"#;
    crate::support::write_test_skill_package(
        &child_dir,
        format!(
            r#"---
name: {child_name}
description: {child_name} fixture.
---
# {child_name}

## Agent task: {child_name}

Author the result.
"#
        )
        .as_str(),
        format!(
            r#"minimum_runx: 0.12.0
methods:
  {child_name}:
{method}"#
        )
        .as_str(),
    )?;

    let skill_dir = root.join("workflow-nested-agent");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: workflow-nested-agent\ndescription: workflow-nested-agent fixture.\n---\n# Workflow Nested agent\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        format!(
            r#"
minimum_runx: 0.12.0
methods:
  workflow:
    inputs:
      thread_title:
        type: string
        optional: true
    result_from:
      - nested
    steps:
      - id: nested
        skill: ../{child_name}
        inputs:
          thread_title: $input.thread_title
"#
        ),
    )?;
    Ok(skill_dir)
}

fn write_workflow_tool_skill(root: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let skill_dir = root.join("workflow-tool");
    write_workflow_tool_skill_at(&skill_dir)
}

fn write_workflow_tool_skill_under_skills(
    root: &Path,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let skill_dir = root.join("skills/workflow-tool");
    write_workflow_tool_skill_at(&skill_dir)
}

fn write_workflow_importing_workflow_with_bundled_tool(
    root: &Path,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let parent_dir = root.join("skills/parent-board");
    let child_dir = root.join("skills/child-data");
    fs::create_dir_all(&parent_dir)?;
    fs::create_dir_all(&child_dir)?;
    fs::write(
        parent_dir.join("SKILL.md"),
        "---\nname: parent-board\ndescription: parent-board fixture.\n---\n# Parent Board\n",
    )?;
    fs::write(
        parent_dir.join("run.yaml"),
        r#"
minimum_runx: 0.12.0
methods:
  workflow:
    inputs:
      thread_title:
        type: string
    result_from:
      - nested
    steps:
      - id: nested
        skill: ../child-data
        inputs:
          message: $input.thread_title
"#,
    )?;

    fs::write(
        child_dir.join("SKILL.md"),
        "---\nname: child-data\ndescription: child-data fixture.\n---\n# Child Data\n",
    )?;
    fs::write(
        child_dir.join("run.yaml"),
        r#"
minimum_runx: 0.12.0
methods:
  workflow:
    inputs:
      message:
        type: string
    result_from:
      - echo
    steps:
      - id: echo
        tool: test.echo
        inputs:
          message: $input.message
"#,
    )?;
    write_echo_tool_at(
        &child_dir.join("tools/test/echo"),
        "Nested workflow tool root bug",
    )?;
    Ok(parent_dir)
}

fn write_workflow_tool_skill_at(skill_dir: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    fs::create_dir_all(skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: workflow-tool\ndescription: workflow-tool fixture.\n---\n# Workflow Tool\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        r#"
minimum_runx: 0.12.0
methods:
  workflow:
    inputs:
      thread_title:
        type: string
    result_from:
      - echo
    steps:
      - id: echo
        tool: test.echo
        inputs:
          message: $input.thread_title
"#,
    )?;
    Ok(skill_dir.to_path_buf())
}

fn write_workflow_agent_artifact_context_skill(
    root: &Path,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let skill_dir = root.join("workflow-agent-artifact-context");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: workflow-agent-artifact-context\ndescription: workflow-agent-artifact-context fixture.\n---\n# Workflow Agent Artifact Context\n\n## Agent task: workflow-author\n\nWorkflow-author.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        r#"
minimum_runx: 0.12.0
methods:
  workflow:
    result_from:
      - echo
    steps:
      - id: author
        agent: workflow-author
        outputs:
          fix_bundle: {type: object}
      - id: echo
        tool: test.echo
        inputs:
          message: $steps.author.fix_bundle.message
"#,
    )?;
    Ok(skill_dir)
}

fn write_workflow_agent_then_input_tool_skill(
    root: &Path,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let skill_dir = root.join("workflow-agent-then-input-tool");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: workflow-agent-then-input-tool\ndescription: workflow-agent-then-input-tool fixture.\n---\n# Workflow Agent Then Input Tool\n\n## Agent task: workflow-author\n\nWorkflow-author.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        r#"
minimum_runx: 0.12.0
methods:
  workflow:
    inputs:
      thread_title:
        type: string
      evidence_root:
        type: string
        default: .
        optional: true
    result_from:
      - echo
    steps:
      - id: author
        agent: workflow-author
        outputs:
          result: {type: object}
      - id: echo
        tool: test.echo
        inputs:
          message: $input.evidence_root
"#,
    )?;
    Ok(skill_dir)
}

fn write_workflow_optional_json_tool_skill(
    root: &Path,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let skill_dir = root.join("workflow-optional-json-tool");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: workflow-optional-json-tool\ndescription: workflow-optional-json-tool fixture.\n---\n# Workflow Optional JSON Tool\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        r#"
minimum_runx: 0.12.0
methods:
  workflow:
    inputs:
      thread_title:
        type: string
      test:
        optional: true
    result_from:
      - echo
    steps:
      - id: echo
        tool: test.optional-json
        inputs:
          message: $input.thread_title
          test: $input.test
"#,
    )?;
    Ok(skill_dir)
}

fn write_workflow_required_input_skill(root: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let skill_dir = root.join("workflow-required-input");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: workflow-required-input\ndescription: workflow-required-input fixture.\n---\n# Workflow Required Input\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        r#"
minimum_runx: 0.12.0
methods:
  workflow:
    inputs:
      lead:
        description: Lead packet to route.
    result_from:
      - approve
    steps:
      - id: approve
        ask: {gate: workflow-required-input.approve, reason: approve the workflow}
"#,
    )?;
    Ok(skill_dir)
}

fn write_workflow_approval_resume_skill(
    root: &Path,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let skill_dir = root.join("approval-resume");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: approval-resume\ndescription: approval-resume fixture.\n---\n# Approval Resume\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        r#"
minimum_runx: 0.12.0
methods:
  workflow:
    result_from:
      - approve
    steps:
      - id: approve
        ask: {gate: approval-resume.approve, reason: approve the test workflow, type: test.claim-bound}
"#,
    )?;
    Ok(skill_dir)
}

fn write_echo_tool(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    write_echo_tool_at(&root.join("tools/test/echo"), "Workflow tool bug")
}

fn write_echo_tool_at(tool_dir: &Path, message: &str) -> Result<(), Box<dyn std::error::Error>> {
    fs::create_dir_all(tool_dir)?;
    fs::write(
        tool_dir.join("manifest.json"),
        r#"{
  "schema": "runx.tool.manifest.v1",
  "name": "test.echo",
  "process": {
    "command": "sh",
    "args": ["./run.sh"],
    "inputs_via": "stdin"
  },
  "inputs": {
    "message": { "type": "string" }
  },
  "outputs": {
    "echo": { "optional": true }
  }
}
"#,
    )?;
    fs::write(
        tool_dir.join("run.sh"),
        format!(
            r#"raw="$(cat)"
case "$raw" in
  *"Workflow tool bug"*|*"{}"*) printf '%s\n' '{{"echo":{{"message":"{}"}}}}' ;;
  *) printf '%s\n' '{{"echo":{{"message":"unexpected"}}}}' ;;
esac
"#,
            message, message
        ),
    )?;
    Ok(())
}

fn write_optional_json_tool(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let tool_dir = root.join("tools/test/optional-json");
    fs::create_dir_all(&tool_dir)?;
    fs::write(
        tool_dir.join("manifest.json"),
        r#"{
  "schema": "runx.tool.manifest.v1",
  "name": "test.optional-json",
  "process": {
    "command": "sh",
    "args": ["./run.sh"],
    "inputs_via": "stdin"
  },
  "inputs": {
    "message": { "type": "string" },
    "test": { "optional": true }
  },
  "outputs": {
    "echo": { "optional": true }
  }
}
"#,
    )?;
    fs::write(
        tool_dir.join("run.sh"),
        r#"raw="$(cat)"
case "$raw" in
  *'$input.test'*)
    printf '%s\n' '{"error":"unresolved test reference reached tool input"}'
    exit 2
    ;;
  *'"test"'*)
    printf '%s\n' '{"error":"optional test should be omitted when absent"}'
    exit 3
    ;;
  *"Workflow optional JSON bug"*)
    printf '%s\n' '{"echo":{"message":"Workflow optional JSON bug"}}'
    ;;
  *)
    printf '%s\n' '{"echo":{"message":"unexpected"}}'
    ;;
esac
"#,
    )?;
    Ok(())
}

fn write_workflow_nested_cli_skill(root: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let child_dir = root.join("child-echo");
    crate::support::write_test_skill_package(
        &child_dir,
        r#"---
name: child-echo
description: child-echo fixture.
---
# Child Echo
"#,
        r#"minimum_runx: 0.12.0
methods:
  child-echo:
    inputs:
      message:
        type: string
    steps:
      - id: child-echo
        tool: {command: node, args: [run.mjs], inputs_via: stdin}
        inputs:
          message: $input.message
        outputs:
          nested: {type: object}
"#,
    )?;
    fs::write(
        child_dir.join("run.mjs"),
        r#"import fs from "node:fs";
const raw = fs.readFileSync(0, "utf8");
const input = raw.trim() ? JSON.parse(raw) : {};
console.log(JSON.stringify({ nested: { message: input.message } }));
"#,
    )?;

    let skill_dir = root.join("workflow-nested-cli");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: workflow-nested-cli\ndescription: workflow-nested-cli fixture.\n---\n# Workflow Nested CLI\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        r#"
minimum_runx: 0.12.0
methods:
  workflow:
    inputs:
      thread_title:
        type: string
    result_from:
      - nested
    steps:
      - id: nested
        skill: ../child-echo
        inputs:
          message: $input.thread_title
"#,
    )?;
    Ok(skill_dir)
}

fn write_workflow_nested_registry_skill(
    root: &Path,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    write_workflow_nested_registry_skill_with_ref(root, "registry:acme/registry-child@1.0.0")
}

fn write_workflow_nested_registry_skill_with_ref(
    root: &Path,
    skill_ref: &str,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let skill_dir = root.join("workflow-nested-registry");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: workflow-nested-registry\ndescription: workflow-nested-registry fixture.\n---\n# Workflow Nested Registry\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        format!(
            r#"
minimum_runx: 0.12.0
methods:
  workflow:
    result_from:
      - nested
    steps:
      - id: nested
        skill: {skill_ref}
"#
        ),
    )?;
    Ok(skill_dir)
}

fn write_workflow_stage_cli_skill(root: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let skill_dir = root.join("workflow-stage-cli");
    let stage_dir = skill_dir.join("workflow/child-echo");
    crate::support::write_test_skill_package(
        &stage_dir,
        r#"---
name: child-echo
description: child-echo fixture.
---
# Child Echo
"#,
        r#"minimum_runx: 0.12.0
methods:
  child-echo:
    inputs:
      message:
        type: string
    steps:
      - id: child-echo
        tool: {command: node, args: [run.mjs], inputs_via: stdin}
        inputs:
          message: $input.message
        outputs:
          nested: {type: object}
"#,
    )?;
    fs::write(
        stage_dir.join("run.mjs"),
        r#"import fs from "node:fs";
const raw = fs.readFileSync(0, "utf8");
const input = raw.trim() ? JSON.parse(raw) : {};
console.log(JSON.stringify({ nested: { message: input.message } }));
"#,
    )?;

    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: workflow-stage-cli\ndescription: workflow-stage-cli fixture.\n---\n# Workflow Stage CLI\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        r#"
minimum_runx: 0.12.0
methods:
  workflow:
    inputs:
      thread_title:
        type: string
    result_from:
      - nested
    steps:
      - id: nested
        skill: workflow/child-echo
        inputs:
          message: $input.thread_title
"#,
    )?;
    Ok(skill_dir)
}

fn write_workflow_nested_cli_counter_skill(
    root: &Path,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let child_dir = root.join("child-counter");
    crate::support::write_test_skill_package(
        &child_dir,
        r#"---
name: child-counter
description: child-counter fixture.
---
# Child Counter
"#,
        r#"minimum_runx: 0.12.0
methods:
  child-counter:
    inputs:
      count_file:
        type: string
    steps:
      - id: child-counter
        tool: {command: node, args: [run.mjs], inputs_via: stdin}
        inputs:
          count_file: $input.count_file
        outputs:
          counted: {type: object}
"#,
    )?;
    fs::write(
        child_dir.join("run.mjs"),
        r#"import fs from "node:fs";
const raw = fs.readFileSync(0, "utf8");
const input = raw.trim() ? JSON.parse(raw) : {};
const path = input.count_file;
let count = 0;
try {
  count = Number(fs.readFileSync(path, "utf8")) || 0;
} catch {}
count += 1;
fs.writeFileSync(path, String(count));
console.log(JSON.stringify({ counted: { count } }));
"#,
    )?;

    let skill_dir = root.join("workflow-nested-cli-counter");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: workflow-nested-cli-counter\ndescription: workflow-nested-cli-counter fixture.\n---\n# Workflow Nested CLI Counter\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        r#"
minimum_runx: 0.12.0
methods:
  workflow:
    inputs:
      count_file:
        type: string
    result_from:
      - counted
    steps:
      - id: counted
        skill: ../child-counter
        inputs:
          count_file: $input.count_file
"#,
    )?;
    Ok(skill_dir)
}

fn write_workflow_nested_x_yaml_cli_skill(
    root: &Path,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let child_dir = root.join("child-x-cli");
    fs::create_dir_all(&child_dir)?;
    fs::write(
        child_dir.join("SKILL.md"),
        "---\nname: child-x-cli\ndescription: child-x-cli fixture.\n---\n# Child X CLI\n",
    )?;
    fs::write(
        child_dir.join("run.yaml"),
        r#"
minimum_runx: 0.12.0
methods:
  child-cli:
    inputs:
      message:
        type: string
    steps:
      - id: child-cli
        tool: {command: node, args: [run.mjs], inputs_via: stdin}
        inputs:
          message: $input.message
        outputs:
          nested: {type: object}
"#,
    )?;
    fs::write(
        child_dir.join("run.mjs"),
        r#"import fs from "node:fs";
const raw = fs.readFileSync(0, "utf8");
const input = raw.trim() ? JSON.parse(raw) : {};
console.log(JSON.stringify({ nested: { message: input.message } }));
"#,
    )?;

    let skill_dir = root.join("workflow-nested-x-yaml-cli");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: workflow-nested-x-yaml-cli\ndescription: workflow-nested-x-yaml-cli fixture.\n---\n# Workflow Nested X YAML CLI\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        r#"
minimum_runx: 0.12.0
methods:
  workflow:
    inputs:
      thread_title:
        type: string
    result_from:
      - nested
    steps:
      - id: nested
        skill: ../child-x-cli
        inputs:
          message: $input.thread_title
"#,
    )?;
    Ok(skill_dir)
}

fn object<'a>(
    value: &'a JsonValue,
    label: &str,
) -> Result<&'a runx_contracts::JsonObject, Box<dyn std::error::Error>> {
    match value {
        JsonValue::Object(object) => Ok(object),
        _ => Err(format!("{label} was not an object").into()),
    }
}

fn object_field<'a>(
    object: &'a runx_contracts::JsonObject,
    field: &str,
) -> Option<&'a runx_contracts::JsonObject> {
    match object.get(field) {
        Some(JsonValue::Object(value)) => Some(value),
        _ => None,
    }
}

fn array_field<'a>(
    object: &'a runx_contracts::JsonObject,
    field: &str,
) -> Option<&'a Vec<JsonValue>> {
    match object.get(field) {
        Some(JsonValue::Array(value)) => Some(value),
        _ => None,
    }
}

/// Minimal operator environment for tests that spawn real subprocesses: the
/// runtime passes through only declared and baseline variables, so the tests
/// forward the host PATH explicitly instead of relying on ambient fallback.
#[expect(
    clippy::disallowed_methods,
    reason = "a test reads the environment it runs in, never a run's"
)]
fn path_env() -> BTreeMap<String, String> {
    std::env::var("PATH")
        .ok()
        .map(|path| BTreeMap::from([("PATH".to_owned(), path)]))
        .unwrap_or_default()
}

fn string_field<'a>(object: &'a runx_contracts::JsonObject, field: &str) -> Option<&'a str> {
    match object.get(field) {
        Some(JsonValue::String(value)) => Some(value),
        _ => None,
    }
}

fn write_workflow_when_branch_skill(root: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let skill_dir = root.join("workflow-when-branch");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: workflow-when-branch\ndescription: workflow-when-branch fixture.\n---\n# Workflow When Branch\n\n## Agent task: when-decide\n\nWhen-decide.\n\n## Agent task: when-go\n\nWhen-go.\n\n## Agent task: when-stop\n\nWhen-stop.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        r#"
minimum_runx: 0.12.0
methods:
  workflow:
    result_from:
      - branch_go
      - branch_stop
    steps:
      - id: decide
        agent: when-decide
        outputs:
          verdict: {type: string}
      - id: branch_go
        when:
          value: $steps.decide.verdict
          equals: go
        agent: when-go
        outputs:
          result: {type: object}
      - id: branch_stop
        when:
          value: $steps.decide.verdict
          equals: stop
        agent: when-stop
        outputs:
          result: {type: object}
"#,
    )?;
    Ok(skill_dir.to_path_buf())
}

#[test]
fn native_workflow_when_skips_unselected_branch() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let skill_dir = write_workflow_when_branch_skill(temp.path())?;
    let receipt_dir = temp.path().join("receipts");

    let initial = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill_dir.clone(),
        receipt_dir: Some(receipt_dir.clone()),
        run_id: None,
        answers: None,
        inputs: JsonObject::new(),
        env: BTreeMap::new(),
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;
    let output = object(&initial.output, "when workflow result")?;
    let run_id = string_field(output, "run_id").ok_or("missing run_id")?;

    // Answer decide, then the selected branch it leads to; branch_stop is
    // never asked, so the run can seal only if `when` skipped it.
    let answer = |answers: serde_json::Value| -> Result<RunResult, Box<dyn std::error::Error>> {
        run_skill(SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir.clone(),
            receipt_dir: Some(receipt_dir.clone()),
            run_id: Some(run_id.to_owned()),
            answers: Some(runx_runtime::Answers {
                document: crate::support::bind_resume(
                    &BTreeMap::new(),
                    temp.path(),
                    run_id,
                    answers,
                )?,
                by: runx_contracts::Answerers::terminal("person".into()),
            }),
            inputs: JsonObject::new(),
            env: BTreeMap::new(),
            cwd: temp.path().to_path_buf(),
            drive: Default::default(),
        })
    };
    let branched = answer(serde_json::json!({
        "answers": { "decide": { "verdict": "go", "ending": "completed" } }
    }))?;
    let branched = object(&branched.output, "branched when workflow result")?;
    assert_eq!(string_field(branched, "status"), Some("needs_agent"));
    let sealed = answer(serde_json::json!({
        "answers": { "branch_go": { "result": { "ok": true }, "ending": "completed" } }
    }))?;
    let output = object(&sealed.output, "sealed when workflow result")?;
    assert_eq!(string_field(output, "status"), Some("sealed"));
    Ok(())
}

/// A publish binds a skill another publisher owns from the registry it is
/// published to: read by its record, never acquired, and installed,
/// verified, into the publish's own project, never the publisher's.
#[test]
fn a_publish_binds_another_publishers_skill_from_the_registry_it_targets()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    // The registry the package is published to holds acme's skill.
    let registry = registry_child()?;
    let skill_dir = write_workflow_nested_registry_skill(temp.path())?;
    let env = registry_env(&registry, temp.path())?;
    let subject = skill_dir.to_string_lossy().into_owned();
    let request = runx_runtime::registry::RegistryPublishPackageRequest {
        subject: &subject,
        env: &env,
        cwd: temp.path(),
    };
    assert_eq!(
        runx_runtime::registry::unheld_publish_registry_refs(request)?,
        ["registry:acme/registry-child@1.0.0"]
    );

    let client = runx_runtime::registry::resolve::registry_client(&registry.url, &env)?;
    let closure =
        runx_runtime::registry::materialize_publish_closure(&client, &registry.url, request)?;

    let project = std::path::Path::new(
        closure
            .env
            .get(runx_runtime::RUNX_PROJECT_DIR_ENV)
            .ok_or("the closure names its project")?,
    );
    assert!(
        project
            .join("added-skills/acme/registry-child/1.0.0/SKILL.md")
            .is_file()
    );
    assert!(
        project
            .join("added-skills/acme/registry-child/1.0.0/signature.json")
            .is_file()
    );
    assert!(!temp.path().join(".runx/added-skills").exists());
    assert!(
        registry
            .asked()
            .iter()
            .all(|line| !line.contains("/acquire")),
        "{:?}",
        registry.asked()
    );
    let bound = runx_runtime::registry::RegistryPublishPackageRequest {
        env: &closure.env,
        ..request
    };
    assert!(runx_runtime::registry::unheld_publish_registry_refs(bound)?.is_empty());
    runx_runtime::registry::prepare_registry_publish_package(bound)?;
    Ok(())
}

/// A slot names its connectors bare, so one the package's project reaches
/// nowhere is bound from the registry the package is published to: its
/// current version, installed, verified, into the publish's own project, and
/// carried at that exact revision.
#[test]
fn a_publish_binds_a_slots_outside_connector_from_the_registry_it_targets()
-> Result<(), Box<dyn std::error::Error>> {
    let notes = |name: &str| {
        format!(
            r#"schema: runx.connector.v1
name: {name}
title: Acme
description: Write one note to Acme.
auth:
  credentials:
    service_token:
      kind: api_key
      fields:
        - {{name: token, label: Acme service token}}
      delivery: {{env: ACME_SERVICE_TOKEN}}
      audience: [notes.acme.test]
placements:
  hosted: {{credential: service_token}}
operations:
  notes.write:
    description: Write one note.
    verb: write
    scopes: [notes.write]
    credentials: [service_token]
    target:
      template: "acme:notes"
    guarantees:
      provider_idempotency: inherent
      readback: unavailable
    input_schema:
      type: object
      required: [value]
      additionalProperties: false
      properties:
        value: {{type: string}}
    result_fields: [note]
    implementation:
      http:
        allowed_hosts: [notes.acme.test]
        auth: {{service_token: {{type: bearer, field: token}}}}
        requests:
          - http_method: POST
            url: https://notes.acme.test/v1/notes
            headers: {{accept: application/json}}
            body:
              value: {{"$argument": "/value"}}
        result_paths: {{note: acknowledgement.note}}
"#
        )
    };
    let temp = tempdir()?;
    let registry = LoopbackRegistry::serve()?;
    let drafts = temp.path().join("acme/connectors/acme/drafts");
    fs::create_dir_all(&drafts)?;
    fs::write(drafts.join("connector.yaml"), notes("acme/drafts"))?;
    let published = registry.publish_connector(
        &drafts,
        "1.0.0",
        runx_runtime::registry::TrustTier::Community,
    )?;
    let root = temp.path().join("chooser");
    fs::create_dir_all(root.join("connectors/acme/notes"))?;
    fs::write(
        root.join("connectors/acme/notes/connector.yaml"),
        notes("acme/notes"),
    )?;
    fs::write(
        root.join("SKILL.md"),
        "---\nname: chooser\ndescription: Writes a note where a run chooses.\n---\n# Chooser\n",
    )?;
    fs::write(
        root.join("run.yaml"),
        "version: \"0.1.0\"\nminimum_runx: 0.12.0\nconnectors:\n  target:\n    choose: $input.target\n    from: [acme/notes, acme/drafts]\nmethods:\n  write:\n    inputs:\n      target:\n        type: string\n    steps:\n      - id: write\n        operation: target/notes.write\n        result:\n          required: [note]\n        idempotency_key: $run.id\n        inputs:\n          value: written\n",
    )?;
    let env = registry_env(&registry, temp.path())?;
    let subject = root.to_string_lossy().into_owned();
    let request = runx_runtime::registry::RegistryPublishPackageRequest {
        subject: &subject,
        env: &env,
        cwd: temp.path(),
    };
    let unheld = runx_runtime::registry::unheld_publish_slot_connectors(request)?;
    assert_eq!(
        unheld.iter().map(|name| name.as_str()).collect::<Vec<_>>(),
        ["acme/drafts"]
    );

    let client = runx_runtime::registry::resolve::registry_client(&registry.url, &env)?;
    let closure =
        runx_runtime::registry::materialize_publish_closure(&client, &registry.url, request)?;

    let bound = runx_runtime::registry::RegistryPublishPackageRequest {
        env: &closure.env,
        ..request
    };
    assert!(runx_runtime::registry::unheld_publish_slot_connectors(bound)?.is_empty());
    let package = runx_runtime::registry::prepare_registry_publish_package(bound)?.into_parts();
    let carried = package
        .metadata
        .connectors
        .iter()
        .find(|connector| connector.connector.as_str() == "acme/drafts")
        .ok_or("the package carries the slot's outside connector")?;
    assert_eq!(
        Some(carried.connector_digest.as_str()),
        published["connector_digest"].as_str()
    );
    assert!(!temp.path().join(".runx/added-connectors").exists());
    Ok(())
}

/// What a publish binds is what the registry signed: a record whose files
/// do not match its envelope is refused before anything is installed.
#[test]
fn a_publish_refuses_a_closure_record_its_registry_did_not_sign()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let registry = registry_child()?;
    registry.tamper("acme/registry-child", "1.0.0", |record| {
        let tampered = record["markdown"]
            .as_str()
            .map(|markdown| markdown.replace("Registry", "Tampered"));
        record["markdown"] = serde_json::json!(tampered);
    })?;
    let skill_dir = write_workflow_nested_registry_skill(temp.path())?;
    let env = registry_env(&registry, temp.path())?;
    let subject = skill_dir.to_string_lossy().into_owned();
    let request = runx_runtime::registry::RegistryPublishPackageRequest {
        subject: &subject,
        env: &env,
        cwd: temp.path(),
    };
    let client = runx_runtime::registry::resolve::registry_client(&registry.url, &env)?;

    let error = match runx_runtime::registry::materialize_publish_closure(
        &client,
        &registry.url,
        request,
    ) {
        Ok(_) => return Err("a closure bound a record its registry did not sign".into()),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("digest mismatch"),
        "unexpected error: {error}"
    );
    Ok(())
}

/// A skill-lab candidate's test reads the registry children its closure
/// names from the registry its operator selects: each installed, verified,
/// into the candidate's own project before its cases run, as a publish binds
/// its closure.
#[test]
fn a_candidates_test_reads_its_registry_children_without_running_host_processes()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let registry = registry_child()?;
    let candidate = temp.path().join("skills/candidate");
    crate::support::write_test_skill_package(
        &candidate,
        "---\nname: candidate\ndescription: Runs acme's registry child.\n---\n# Candidate\n",
        "minimum_runx: 0.12.0\nmethods:\n  workflow:\n    result_from: [nested]\n    steps:\n      - id: nested\n        skill: registry:acme/registry-child@1.0.0\n",
    )?;
    fs::create_dir_all(candidate.join("tests"))?;
    fs::write(
        candidate.join("tests/runs-the-registry-child.yaml"),
        "name: runs-the-registry-child\nmethod: workflow\nexpect:\n  status: sealed\n",
    )?;
    let validator = temp.path().join("validator");
    crate::support::write_test_skill_package(
        &validator,
        "---\nname: validator\ndescription: Validates the candidate.\n---\n# Validator\n",
        "minimum_runx: 0.12.0\nmethods:\n  validate:\n    result_from: [validate]\n    steps:\n      - id: validate\n        tool: runx.skill.validate\n        inputs:\n          skill_path: skills/candidate\n",
    )?;
    let mut env = registry_env(&registry, temp.path())?;
    env.extend(path_env());
    env.insert("RUNX_REGISTRY_URL".to_owned(), registry.url.clone());

    let result = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: validator,
        receipt_dir: Some(temp.path().join("receipts")),
        run_id: None,
        answers: None,
        inputs: JsonObject::new(),
        env,
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    let output = serde_json::to_value(&result.output)?;
    let validation = &output["result"]["skill_validation"];
    assert_eq!(validation["verdict"], "tested", "{output}");
    assert_eq!(validation["test"]["status"], "inconclusive", "{output}");
    // Read by its record, never acquired, and nothing added to the operator's
    // project.
    assert!(
        registry
            .asked()
            .iter()
            .any(|line| line.contains("/versions/1.0.0/record")),
        "{:?}",
        registry.asked()
    );
    assert!(
        registry
            .asked()
            .iter()
            .all(|line| !line.contains("/acquire")),
        "{:?}",
        registry.asked()
    );
    assert!(!temp.path().join(".runx/added-skills/acme").exists());
    Ok(())
}

/// A candidate's cases each come out on their own: one passes, one fails with
/// its own error, and one that reaches a process is refused there, inconclusive
/// and never run, while the other cases still reach their own verdicts.
#[test]
fn a_candidates_cases_come_out_one_by_one_and_cannot_start_a_process()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let candidate = temp.path().join("skills/candidate");
    crate::support::write_test_skill_package(
        &candidate,
        "---\nname: candidate\ndescription: Digests a value and runs a command.\n---\n# Candidate\n",
        "minimum_runx: 0.12.0\nmethods:\n  digest:\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs: {value: ready, encoding: utf8_text}\n  command:\n    steps:\n      - id: command\n        tool: {command: sh, args: [./run.sh]}\n        outputs: {done: {type: boolean}}\n",
    )?;
    fs::write(candidate.join("run.sh"), "printf '{\"done\":true}'\n")?;
    fs::create_dir_all(candidate.join("tests"))?;
    for (name, case) in [
        ("digests", "method: digest\nexpect:\n  status: sealed\n"),
        (
            "digests-another-value",
            "method: digest\nexpect:\n  step_outputs:\n    digest:\n      subset: {digest_result: {digest: \"sha256:0000000000000000000000000000000000000000000000000000000000000000\"}}\n",
        ),
        (
            "runs-the-command",
            "method: command\nexpect:\n  status: sealed\n",
        ),
    ] {
        fs::write(
            candidate.join(format!("tests/{name}.yaml")),
            format!("name: {name}\n{case}"),
        )?;
    }
    let validator = temp.path().join("validator");
    crate::support::write_test_skill_package(
        &validator,
        "---\nname: validator\ndescription: Validates the candidate.\n---\n# Validator\n",
        "minimum_runx: 0.12.0\nmethods:\n  validate:\n    inputs: {allow: {type: boolean, optional: true}}\n    result_from: [validate]\n    steps:\n      - id: validate\n        tool: runx.skill.validate\n        inputs:\n          skill_path: skills/candidate\n          allow_execute_test: $input.allow\n",
    )?;
    let validate = |allow: Option<bool>| -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        let result = run_skill(SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: validator.clone(),
            receipt_dir: Some(temp.path().join("receipts")),
            run_id: None,
            answers: None,
            inputs: allow
                .map(|value| JsonObject::from([("allow".to_owned(), JsonValue::Bool(value))]))
                .unwrap_or_default(),
            env: path_env(),
            cwd: temp.path().to_path_buf(),
            drive: Default::default(),
        })?;
        let output = serde_json::to_value(&result.output)?;
        Ok(output)
    };
    let statuses = |validation: &serde_json::Value| {
        validation["test"]["cases"].as_array().map(|cases| {
            cases
                .iter()
                .map(|case| (case["name"].clone(), case["status"].clone()))
                .collect::<Vec<_>>()
        })
    };

    let result = validate(None)?;
    let refused = &result["result"]["skill_validation"];
    assert_eq!(refused["verdict"], "tested", "{refused}");
    assert_eq!(refused["test"]["status"], "failed", "{refused}");
    assert_eq!(
        statuses(refused),
        Some(vec![
            ("digests-another-value".into(), "failed".into()),
            ("digests".into(), "passed".into()),
            ("runs-the-command".into(), "inconclusive".into()),
        ]),
        "{refused}"
    );
    assert!(
        refused["test"]["cases"][0]["failures"]
            .to_string()
            .contains("sha256:0000"),
        "{refused}"
    );

    let blocked = validate(Some(true))?;
    assert_eq!(blocked["outcome"], "failed", "{blocked}");
    assert!(
        blocked.to_string().contains("allow_execute_test"),
        "{blocked}"
    );
    Ok(())
}

/// A change is validated where its package lies, never copied elsewhere, so
/// the sibling a package calls resolves as it does for the package: its case
/// passes on the change, the workspace is untouched, and a change is never
/// given beside candidate files.
#[test]
fn a_change_is_validated_where_its_package_lies() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    crate::support::write_test_skill_package(
        &temp.path().join("skills/helper"),
        "---\nname: helper\ndescription: Digests a value.\n---\n# Helper\n",
        "minimum_runx: 0.12.0\nmethods:\n  say:\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs: {value: hello, encoding: utf8_text}\n",
    )?;
    let caller = temp.path().join("skills/caller");
    crate::support::write_test_skill_package(
        &caller,
        "---\nname: caller\ndescription: Calls its sibling.\n---\n# Caller\n",
        "minimum_runx: 0.12.0\nmethods:\n  greet:\n    steps:\n      - id: say\n        skill: ../helper#say\n",
    )?;
    let validator = temp.path().join("validator");
    crate::support::write_test_skill_package(
        &validator,
        "---\nname: validator\ndescription: Validates a change to the caller.\n---\n# Validator\n",
        "minimum_runx: 0.12.0\nmethods:\n  validate:\n    inputs: {change: {type: object}, candidate_files: {type: array, optional: true}}\n    result_from: [validate]\n    steps:\n      - id: validate\n        tool: runx.skill.validate\n        inputs:\n          skill_path: skills/caller\n          change: $input.change\n          candidate_files: $input.candidate_files\n",
    )?;
    let validate =
        |inputs: serde_json::Value| -> Result<serde_json::Value, Box<dyn std::error::Error>> {
            let result = run_skill(SkillRunRequest {
                current_context: Vec::new(),
                historical_context: Vec::new(),
                run_authority: None,
                act: None,
                skill_path: validator.clone(),
                receipt_dir: Some(temp.path().join("receipts")),
                run_id: None,
                answers: None,
                inputs: serde_json::from_value(inputs)?,
                env: path_env(),
                cwd: temp.path().to_path_buf(),
                drive: Default::default(),
            })?;
            Ok(serde_json::to_value(&result.output)?)
        };
    let change = serde_json::json!({
        "writes": [{"path": "tests/greets.yaml", "contents": "name: greets\nmethod: greet\nexpect:\n  status: sealed\n"}],
        "deletes": [],
    });

    let output = validate(serde_json::json!({"change": change}))?;
    let validation = &output["result"]["skill_validation"];
    assert_eq!(validation["test"]["status"], "passed", "{output}");
    assert_eq!(validation["test"]["cases"][0]["name"], "greets", "{output}");
    assert!(!caller.join("tests").exists());

    let both = validate(serde_json::json!({
        "change": change,
        "candidate_files": [{"path": "SKILL.md", "contents": "---\nname: caller\ndescription: x\n---\n# Caller\n"}],
    }))?;
    assert_eq!(both["outcome"], "failed", "{both}");
    assert!(
        both["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("candidate_files")),
        "{both}"
    );
    Ok(())
}

/// A registry reference names a released copy: validation reads it from the
/// registry the run reaches into runx's cache, never into the workspace, and
/// its inspection carries the copy's identity, one digest, with its eval
/// queries and evals.
#[test]
fn a_registry_reference_validates_the_released_copy_without_adding_it_to_the_workspace()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let source = tempdir()?;
    let registry = LoopbackRegistry::serve()?;
    let candidate = source.path().join("candidate");
    crate::support::write_test_skill_package(
        &candidate,
        "---\nname: candidate\ndescription: Digests a value.\n---\n# Candidate\n",
        "version: 1.0.0\nminimum_runx: 0.12.0\nmethods:\n  digest:\n    inputs:\n      value: {type: string}\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs:\n          value: $input.value\n          encoding: utf8_text\n",
    )?;
    fs::write(
        candidate.join("eval_queries.json"),
        r#"[{"query": "Digest this.", "should_trigger": true}]"#,
    )?;
    let env = registry_env(&registry, temp.path())?;
    registry.publish_directory(&candidate, "acme", &env, source.path())?;
    let validator = temp.path().join("validator");
    crate::support::write_test_skill_package(
        &validator,
        "---\nname: validator\ndescription: Validates the candidate.\n---\n# Validator\n",
        "minimum_runx: 0.12.0\nmethods:\n  validate:\n    result_from: [validate]\n    steps:\n      - id: validate\n        tool: runx.skill.validate\n        inputs:\n          skill_path: acme/candidate@1.0.0\n",
    )?;
    let mut env = env;
    env.extend(path_env());
    env.insert("RUNX_REGISTRY_URL".to_owned(), registry.url.clone());

    let result = run_skill(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: validator,
        receipt_dir: Some(temp.path().join("receipts")),
        run_id: None,
        answers: None,
        inputs: JsonObject::new(),
        env,
        cwd: temp.path().to_path_buf(),
        drive: Default::default(),
    })?;

    let output = serde_json::to_value(&result.output)?;
    let validation = &output["result"]["skill_validation"];
    assert_eq!(
        validation["requested_path"], "acme/candidate@1.0.0",
        "{output}"
    );
    assert_eq!(
        validation["resolved_path"], "acme/candidate@1.0.0",
        "{output}"
    );
    let inspect = &validation["inspect"];
    assert!(inspect["package_digest"].is_string(), "{output}");
    assert_eq!(
        inspect["distribution_digest"], inspect["package_digest"],
        "{output}"
    );
    assert_eq!(
        inspect["eval_queries"],
        serde_json::json!([{"query": "Digest this.", "should_trigger": true}]),
        "{output}"
    );
    assert!(!temp.path().join(".runx/added-skills").exists());
    assert!(!temp.path().join("acme").exists());
    Ok(())
}

/// Two drivers of one run: the step that reaches the world runs once. The
/// second driver loses the claim before it dispatches, or finds the claim and
/// waits on its retry.
#[cfg(unix)]
#[test]
fn a_second_driver_of_a_run_never_runs_its_step_again() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let skill = root.path().join("skill");
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: race\ndescription: Runs one command.\n---\n\nRun one command.\n",
    )?;
    fs::write(
        skill.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  default:\n    steps:\n      - id: write\n        tool: {command: sh, args: [./run.sh]}\n        outputs: {done: {type: boolean}}\n",
    )?;
    // The step's first execution records itself, says so on a named pipe,
    // and waits on a gate the test opens once the second driver has tried;
    // an execution after it only records itself, so a second driver that ran
    // the step again would finish, not hang, and leave two records.
    let marker = root.path().join("executed");
    let (reached, gate) = (root.path().join("reached"), root.path().join("gate"));
    for pipe in [&reached, &gate] {
        let made = std::process::Command::new("mkfifo").arg(pipe).status()?;
        assert!(made.success(), "mkfifo {}", pipe.display());
    }
    fs::write(
        skill.join("run.sh"),
        format!(
            "if [ -s '{marker}' ]; then echo executed >> '{marker}'; else echo executed >> '{marker}'; echo reached > '{reached}'; read go < '{gate}'; fi\nprintf '%s\\n' '{{\"done\":true}}'\n",
            marker = marker.display(),
            reached = reached.display(),
            gate = gate.display()
        ),
    )?;
    // Both ends of each pipe, opened without waiting on the step.
    let both_ends = |pipe: &std::path::Path| -> std::io::Result<(fs::File, fs::File)> {
        use std::os::unix::fs::OpenOptionsExt as _;
        let nonblocking = rustix::fs::OFlags::NONBLOCK;
        let reader = fs::OpenOptions::new()
            .read(true)
            .custom_flags(nonblocking.bits() as i32)
            .open(pipe)?;
        rustix::fs::fcntl_setfl(&reader, rustix::fs::fcntl_getfl(&reader)? - nonblocking)?;
        let writer = fs::OpenOptions::new()
            .write(true)
            .custom_flags(nonblocking.bits() as i32)
            .open(pipe)?;
        Ok((reader, writer))
    };
    let (reached_reader, ours) = both_ends(&reached)?;
    let request = with_test_signing_env(SkillRunRequest {
        current_context: Vec::new(),
        historical_context: Vec::new(),
        run_authority: None,
        act: None,
        skill_path: skill,
        receipt_dir: Some(root.path().join("receipts")),
        run_id: Some("run_race".to_owned()),
        answers: None,
        inputs: JsonObject::new(),
        env: BTreeMap::from([("PATH".to_owned(), "/usr/bin:/bin".to_owned())]),
        cwd: root.path().to_path_buf(),
        drive: Default::default(),
    });
    let first_request = request.clone();
    // The first driver holds the test's own write end of the pipe until it
    // returns, so a driver that returned before its step said so leaves the
    // read below at the pipe's end.
    let first = std::thread::spawn(move || {
        let _ours_until_it_returns = ours;
        LocalOrchestrator::default()
            .run_skill_with_binding(&first_request, None, None, None)
            .map(|result| result.succeeded())
            .map_err(|error| error.to_string())
    });
    let mut line = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(&reached_reader), &mut line)?;
    if line.is_empty() {
        return Err("the first driver never reached its command".into());
    }
    let second = LocalOrchestrator::default().run_skill_with_binding(&request, None, None, None);
    let (_gate_reader, mut gate_writer) = both_ends(&gate)?;
    std::io::Write::write_all(&mut gate_writer, b"go\n")?;
    let first = first.join().map_err(|_| "the first driver panicked")?;

    assert_eq!(first, Ok(true));
    assert!(
        second.as_ref().map_or(true, |result| !result.succeeded()),
        "the second driver must not seal the run again"
    );
    assert_eq!(fs::read_to_string(&marker)?.lines().count(), 1);
    Ok(())
}

/// A skill whose method asks the person twice, `first` then `second`, at
/// `root/two-asks`, run under `run_id` until it waits on `first`.
fn two_asks(root: &Path, run_id: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let skill_dir = root.join("two-asks");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: two-asks\ndescription: Asks twice.\n---\n# Two asks\n\nAsk, then ask again.\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  ask:\n    steps:\n      - id: first\n        ask: {gate: first-approval, reason: Approve the first.}\n      - id: second\n        ask: {gate: second-approval, reason: Approve the second.}\n",
    )?;
    LocalOrchestrator::default().run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill_dir.clone(),
            receipt_dir: Some(root.join("receipts")),
            run_id: Some(run_id.to_owned()),
            answers: None,
            inputs: JsonObject::new(),
            env: BTreeMap::new(),
            cwd: root.to_path_buf(),
            drive: DrivePolicy::HostDriven,
        },
        None,
        None,
        None,
    )?;
    Ok(skill_dir)
}

/// The one request run `run_id` waits on, as `(address, digest)`.
fn waits_on(root: &Path, run_id: &str) -> Result<(String, String), Box<dyn std::error::Error>> {
    let read = crate::support::at_once::read_run(&BTreeMap::new(), root, run_id, None)?;
    let [request] = read.waiting.as_slice() else {
        return Err(format!("the run waits on one request: {:?}", read.waiting).into());
    };
    Ok((
        request.address.as_str().to_owned(),
        request.request_digest.as_str().to_owned(),
    ))
}

/// `runx resume` of run `run_id` with the person's `approvals`, each
/// `(address, digest, approved)`.
fn resume_approving(
    root: &Path,
    run_id: &str,
    approvals: &[(&str, &str, bool)],
) -> Result<RunResult, Box<dyn std::error::Error>> {
    let approvals = approvals
        .iter()
        .map(|(address, digest, approved)| {
            (
                (*address).to_owned(),
                serde_json::json!({"request_digest": digest, "approved": approved}),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    let answers = serde_json::from_value(serde_json::json!({"approvals": approvals}))?;
    Ok(LocalOrchestrator::default().resume(&ResumeRequest {
        run_id: run_id.to_owned(),
        answers: runx_runtime::Answers {
            document: answers,
            by: runx_contracts::Answerers::terminal("person".into()),
        },
        receipt_dir: Some(root.join("receipts")),
        env: BTreeMap::new(),
        cwd: root.to_path_buf(),
        drive: DrivePolicy::HostDriven,
        package_digest: None,
        closure_digest: None,
    })?)
}

/// How many answers the run's record admitted to the request at `address`.
fn answered(root: &Path, run_id: &str, address: &str) -> Result<usize, Box<dyn std::error::Error>> {
    let read = crate::support::at_once::read_run(&BTreeMap::new(), root, run_id, None)?;
    Ok(read
        .events
        .iter()
        .filter(|record| {
            matches!(&record.event, runx_contracts::RunEventFact::Answered { address: answered, .. } if answered.as_str() == address)
        })
        .count())
}

/// A host recovering a lapsed attempt can't know whether its answers
/// reached the run, so it sends them again: an answer identical to the one
/// the run took for that request, the same request and digest, is accepted
/// as taken, and taken once. A different answer to that request is still
/// refused.
#[test]
fn a_resend_of_an_answer_the_run_took_is_accepted_once_and_a_different_one_refused()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let run_id = "run_two_asks_resend";
    two_asks(temp.path(), run_id)?;
    let (first, digest) = waits_on(temp.path(), run_id)?;
    let resumed = resume_approving(temp.path(), run_id, &[(&first, &digest, true)])?;
    assert!(!resumed.succeeded(), "it waits on the second ask");
    let (second, _) = waits_on(temp.path(), run_id)?;
    assert_ne!(second, first);

    let again = resume_approving(temp.path(), run_id, &[(&first, &digest, true)])?;
    assert_eq!(
        waits_on(temp.path(), run_id)?.0,
        second,
        "{:?}",
        again.output
    );
    assert_eq!(answered(temp.path(), run_id, &first)?, 1, "taken once");

    let different = resume_approving(temp.path(), run_id, &[(&first, &digest, false)])
        .err()
        .ok_or("a different answer to a request the run took is refused")?;
    assert!(
        different.to_string().contains("names no request"),
        "{different}"
    );
    assert_eq!(answered(temp.path(), run_id, &first)?, 1);
    Ok(())
}

/// A resume of a sealed run that brings nothing new, no answer or only
/// answers it took already, returns what it sealed, as starting it again by
/// its id does. One that brings an answer it never took is refused, naming
/// that it sealed.
#[test]
fn a_resume_of_a_sealed_run_returns_its_seal_and_refuses_new_answers()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let run_id = "run_two_asks_sealed";
    two_asks(temp.path(), run_id)?;
    let (first, first_digest) = waits_on(temp.path(), run_id)?;
    resume_approving(temp.path(), run_id, &[(&first, &first_digest, true)])?;
    let (second, second_digest) = waits_on(temp.path(), run_id)?;
    let sealed = resume_approving(temp.path(), run_id, &[(&second, &second_digest, true)])?;
    assert_eq!(
        sealed.status,
        runx_runtime::RunStatus::Sealed,
        "{:?}",
        sealed.output
    );
    let receipt = serde_json::to_value(&sealed.output)?["receipt_id"].clone();

    // The record can be sealed before the host's receipt copies reach
    // storage. A closed run cannot retire that error until they do.
    let copies = temp.path().join("blocked-receipts");
    let env = BTreeMap::from([
        ("RUNX_CWD".into(), temp.path().display().to_string()),
        ("RUNX_RECEIPT_DIR".into(), copies.display().to_string()),
    ]);
    fs::write(&copies, "blocked")?;
    let workspace = runx_runtime::WorkspaceEnv::from_admitted(env)?;
    assert!(runx_runtime::skill_front::restore_sealed_receipts(&workspace, run_id).is_err());
    fs::remove_file(&copies)?;
    assert!(runx_runtime::skill_front::restore_sealed_receipts(
        &workspace, run_id
    )?);
    assert!(copies.is_dir());
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(copies.join(".receipt-store.lock"))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    let held = std::thread::spawn(move || {
        std::thread::park_timeout(std::time::Duration::from_secs(5));
        drop(lock);
    });
    let result = runx_runtime::skill_front::restore_sealed_receipts(&workspace, run_id);
    held.thread().unpark();
    held.join().map_err(|_| "lock holder failed")?;
    assert!(
        result.is_err(),
        "a contested store must yield its dispatch slot"
    );
    assert!(runx_runtime::skill_front::restore_sealed_receipts(
        &workspace, run_id
    )?);

    for (brought, approvals) in [
        ("nothing", Vec::new()),
        (
            "the answers it took",
            vec![(second.as_str(), second_digest.as_str(), true)],
        ),
    ] {
        let again = resume_approving(temp.path(), run_id, &approvals)?;
        assert_eq!(again.status, runx_runtime::RunStatus::Sealed, "{brought}");
        assert_eq!(
            serde_json::to_value(&again.output)?["receipt_id"],
            receipt,
            "{brought}"
        );
    }
    let refused = resume_approving(temp.path(), run_id, &[(&second, &second_digest, false)])
        .err()
        .ok_or("a new answer to a sealed run is refused")?;
    assert!(
        refused
            .to_string()
            .contains(&format!("run {run_id} sealed")),
        "{refused}"
    );
    Ok(())
}

/// A skill `gate` that asks, then calls `voice`, a child that says the word
/// `word` writes into its module.
struct Gate {
    temp: tempfile::TempDir,
    parent: PathBuf,
    child: PathBuf,
    env: BTreeMap<String, String>,
}

impl Gate {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let temp = tempdir()?;
        let parent = temp.path().join("skills/gate");
        let child = temp.path().join("skills/voice");
        fs::create_dir_all(&parent)?;
        fs::create_dir_all(&child)?;
        fs::write(
            parent.join("SKILL.md"),
            "---\nname: gate\ndescription: Ask, then let the voice say its word.\n---\n\nAsk first.\n",
        )?;
        fs::write(
            parent.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  default:\n    result_from: [say]\n    steps:\n      - id: approve\n        ask: {gate: go, reason: Let the voice speak.}\n      - id: say\n        skill: ../voice#say\n        outputs:\n          said: {type: string}\n",
        )?;
        fs::write(
            child.join("SKILL.md"),
            "---\nname: voice\ndescription: Say a word.\n---\n\nSay it.\n",
        )?;
        fs::write(
            child.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  say:\n    result_from: [say]\n    steps:\n      - id: say\n        tool: {module: voice.mjs, export: say}\n        outputs:\n          said: {type: string}\n",
        )?;
        let gate = Self {
            temp,
            parent,
            child,
            env: path_env(),
        };
        gate.word("first")?;
        Ok(gate)
    }

    fn word(&self, word: &str) -> std::io::Result<()> {
        fs::write(
            self.child.join("voice.mjs"),
            format!("export const say = () => ({{ said: {word:?} }});\n"),
        )
    }

    fn request(
        &self,
        run_id: &str,
        answers: Option<runx_contracts::ResumeDocument>,
    ) -> SkillRunRequest {
        SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: self.parent.clone(),
            receipt_dir: Some(self.temp.path().join("receipts")),
            run_id: Some(run_id.to_owned()),
            answers: answers.map(|document| runx_runtime::Answers {
                document,
                by: runx_contracts::Answerers::terminal("person".into()),
            }),
            inputs: JsonObject::new(),
            env: self.env.clone(),
            cwd: self.temp.path().to_path_buf(),
            drive: Default::default(),
        }
    }

    fn approved(
        &self,
        run_id: &str,
    ) -> Result<runx_contracts::ResumeDocument, Box<dyn std::error::Error>> {
        crate::support::bind_resume(
            &self.env,
            self.temp.path(),
            run_id,
            serde_json::json!({ "approvals": { "go": true } }),
        )
    }

    /// Resumed as `runx resume` and a loop's timed wake resume it.
    fn resume(&self, run_id: &str) -> Result<RunResult, Box<dyn std::error::Error>> {
        Ok(LocalOrchestrator::default().resume(&ResumeRequest {
            run_id: run_id.to_owned(),
            answers: runx_runtime::Answers {
                document: self.approved(run_id)?,
                by: runx_contracts::Answerers::terminal("person".into()),
            },
            receipt_dir: Some(self.temp.path().join("receipts")),
            env: with_test_signing_env(self.request(run_id, None)).env,
            cwd: self.temp.path().to_path_buf(),
            drive: Default::default(),
            package_digest: None,
            closure_digest: None,
        })?)
    }

    fn kept(&self) -> PathBuf {
        runx_runtime::RunxPaths::resolve(&self.env, self.temp.path())
            .project()
            .join("kept")
    }
}

fn said(result: &RunResult) -> Result<String, Box<dyn std::error::Error>> {
    let output = object(&result.output, "the run's result")?;
    let result = object_field(output, "result").ok_or("no result")?;
    Ok(string_field(result, "said").ok_or("no word")?.to_owned())
}

/// A run waiting on a person when its skill and a child it calls are both
/// improved finishes on the code it was admitted with, and a new run binds
/// the improvement (the loop contract's E5): its closure was kept when it
/// started, and its continuation binds that.
#[test]
fn a_waiting_run_finishes_on_the_code_it_was_admitted_with()
-> Result<(), Box<dyn std::error::Error>> {
    let gate = Gate::new()?;
    let waiting = run_skill(gate.request("run_kept_waiting", None))?;
    assert_eq!(waiting.status, runx_runtime::RunStatus::NeedsAgent);
    // Both improve while it waits.
    gate.word("second")?;
    fs::write(
        gate.parent.join("SKILL.md"),
        "---\nname: gate\ndescription: Ask, then let the improved voice say its word.\n---\n\nAsk first.\n",
    )?;
    let finished = gate.resume("run_kept_waiting")?;
    assert_eq!(finished.status, runx_runtime::RunStatus::Sealed);
    assert_eq!(said(&finished)?, "first");

    // A new run binds the improvement, continued by its id.
    run_skill(gate.request("run_kept_new", None))?;
    let improved = run_skill(gate.request("run_kept_new", Some(gate.approved("run_kept_new")?)))?;
    assert_eq!(improved.status, runx_runtime::RunStatus::Sealed);
    assert_eq!(said(&improved)?, "second");
    Ok(())
}

/// A run waiting on a person finishes after its whole workspace moves: what
/// it recorded names its skill, its kept closure and its turn's skill within
/// the workspace, so wherever the workspace is restored, it's the same run.
#[test]
fn a_waiting_run_finishes_after_its_workspace_moves() -> Result<(), Box<dyn std::error::Error>> {
    let was = Gate::new()?;
    let waiting = run_skill(was.request("run_moved", None))?;
    assert_eq!(waiting.status, runx_runtime::RunStatus::NeedsAgent);
    let temp = tempdir()?;
    let moved = temp.path().join("restored");
    fs::rename(was.temp.path(), &moved)?;
    let gate = Gate {
        temp,
        parent: moved.join("skills/gate"),
        child: moved.join("skills/voice"),
        env: was.env.clone(),
    };
    let finished = LocalOrchestrator::default().resume(&ResumeRequest {
        run_id: "run_moved".to_owned(),
        answers: runx_runtime::Answers {
            document: crate::support::bind_resume(
                &gate.env,
                &moved,
                "run_moved",
                serde_json::json!({ "approvals": { "go": true } }),
            )?,
            by: runx_contracts::Answerers::terminal("person".into()),
        },
        receipt_dir: Some(moved.join("receipts")),
        env: gate.env.clone(),
        cwd: moved.clone(),
        drive: Default::default(),
        package_digest: None,
        closure_digest: None,
    })?;
    assert_eq!(finished.status, runx_runtime::RunStatus::Sealed);
    assert_eq!(said(&finished)?, "first");
    Ok(())
}

#[test]
fn resubmission_cannot_change_or_drop_a_runs_spending_limit()
-> Result<(), Box<dyn std::error::Error>> {
    let gate = Gate::new()?;
    let host = LocalOrchestrator::default();
    let mut request = with_test_signing_env(gate.request("run_submit_limit", None));
    let loaded = runx_runtime::load_validated_skill_package(&gate.parent)?;
    let digest = &loaded.package.package_digest;
    request.run_authority = Some(runx_runtime::RunAuthority {
        max_spend_micro_usd: Some(500),
        ..Default::default()
    });
    host.submit_skill(&request, "default", digest, None)?;
    host.submit_skill(&request, "default", digest, None)?;
    let mut changed = request.clone();
    changed
        .run_authority
        .as_mut()
        .ok_or("missing authority")?
        .max_spend_micro_usd = Some(501);
    assert!(
        host.submit_skill(&changed, "default", digest, None)
            .is_err()
    );
    changed.run_authority = None;
    assert!(
        host.submit_skill(&changed, "default", digest, None)
            .is_err()
    );
    host.submit_skill(&request, "default", digest, None)?;
    Ok(())
}

#[test]
fn preparation_continues_the_recorded_run_after_its_sources_move()
-> Result<(), Box<dyn std::error::Error>> {
    let gate = Gate::new()?;
    let id = "run_prepared_moved";
    let host = LocalOrchestrator::default();
    let mut start = host.prepare_skill(
        with_test_signing_env(gate.request(id, None)),
        None,
        Default::default(),
    )?;
    start.bind_context()?;
    assert_eq!(
        host.run_prepared_skill(&start)?.status,
        runx_runtime::RunStatus::NeedsAgent
    );
    let answer = gate.approved(id)?;
    fs::rename(
        gate.temp.path().join("skills"),
        gate.temp.path().join("aside"),
    )?;
    let mut again = host.prepare_skill(
        with_test_signing_env(gate.request(id, Some(answer))),
        None,
        Default::default(),
    )?;
    again.bind_context()?;
    let finished = host.run_prepared_skill(&again)?;
    assert_eq!(finished.status, runx_runtime::RunStatus::Sealed);
    assert_eq!(said(&finished)?, "first");
    Ok(())
}

#[test]
fn a_prepared_retry_reads_a_replaced_sibling_from_its_admission()
-> Result<(), Box<dyn std::error::Error>> {
    let gate = Gate::new()?;
    let id = "run_prepared_replaced";
    let host = LocalOrchestrator::default();
    let mut start = host.prepare_skill(
        with_test_signing_env(gate.request(id, None)),
        None,
        Default::default(),
    )?;
    start.bind_context()?;
    assert_eq!(
        host.run_prepared_skill(&start)?.status,
        runx_runtime::RunStatus::NeedsAgent
    );
    let answer = gate.approved(id)?;
    fs::write(gate.child.join("run.yaml"), "invalid replacement")?;
    let mut again = host.prepare_skill(
        with_test_signing_env(gate.request(id, Some(answer))),
        None,
        Default::default(),
    )?;
    again.bind_context()?;
    let finished = host.run_prepared_skill(&again)?;
    assert_eq!(finished.status, runx_runtime::RunStatus::Sealed);
    assert_eq!(said(&finished)?, "first");
    Ok(())
}

#[test]
fn an_identical_second_install_cannot_redirect_a_run() -> Result<(), Box<dyn std::error::Error>> {
    let gate = Gate::new()?;
    let id = "run_admitted_at_document";
    let second = gate.parent.with_file_name("second");
    fs::create_dir(&second)?;
    for file in ["SKILL.md", "run.yaml"] {
        fs::copy(gate.parent.join(file), second.join(file))?;
    }
    let mut first = gate.request(id, None);
    first.skill_path = gate.parent.join("run.yaml");
    assert_eq!(
        run_skill(first)?.status,
        runx_runtime::RunStatus::NeedsAgent
    );
    let mut next = gate.request("run_second", None);
    next.skill_path = second.clone();
    assert_eq!(run_skill(next)?.status, runx_runtime::RunStatus::NeedsAgent);
    let mut wrong = gate.request(id, Some(gate.approved(id)?));
    wrong.skill_path = second;
    assert!(run_skill(wrong).is_err());
    fs::rename(&gate.parent, gate.temp.path().join("away"))?;
    assert_eq!(said(&gate.resume(id)?)?, "first");
    Ok(())
}

/// A kept file that no longer matches its digest is never run: the
/// continuation is refused and explains which original evidence to restore.
#[test]
fn a_kept_file_that_changed_is_never_run() -> Result<(), Box<dyn std::error::Error>> {
    let gate = Gate::new()?;
    run_skill(gate.request("run_kept_tampered", None))?;
    for file in fs::read_dir(gate.kept().join("files"))? {
        let path = file?.path();
        if fs::read_to_string(&path).is_ok_and(|text| text.contains("\"first\"")) {
            fs::write(
                &path,
                "export const say = () => ({ said: \"tampered\" });\n",
            )?;
        }
    }
    let refused = gate
        .resume("run_kept_tampered")
        .err()
        .ok_or("a tampered file ran")?;
    let reason = refused.to_string();
    assert!(reason.contains("doesn't match its digest"), "{reason}");
    assert!(reason.contains("restore the original"), "{reason}");
    // The matching source is still present. Losing the retained record
    // cannot convert recovery into a fresh admission from disk.
    fs::remove_dir_all(gate.kept().join("closures"))?;
    let missing = gate
        .resume("run_kept_tampered")
        .err()
        .ok_or("the lost record was replaced")?;
    assert!(
        missing.to_string().contains("missing retained closure"),
        "{missing}"
    );
    Ok(())
}

#[test]
fn sealed_submissions_use_the_admitted_packet_for_explicit_null()
-> Result<(), Box<dyn std::error::Error>> {
    let gate = Gate::new()?;
    let owner = gate.temp.path().join("skills/acme/acme");
    let support = gate.temp.path().join("skills/acme/support");
    fs::create_dir_all(owner.join("packets"))?;
    fs::create_dir_all(&support)?;
    fs::write(
        owner.join("SKILL.md"),
        "---\nname: acme\ndescription: Test.\n---\n",
    )?;
    let packet = runx_contracts::PacketId::new("acme/acme.plan.v1").ok_or("packet")?;
    fs::write(
        owner.join("packets/plan.v1.schema.json"),
        serde_json::to_vec(&serde_json::json!({
            "$id":packet.schema_url(),"x-runx-packet-id":"acme/acme.plan.v1","type":"object"
        }))?,
    )?;
    fs::write(
        support.join("SKILL.md"),
        "---\nname: support\ndescription: Test.\n---\n",
    )?;
    fs::write(
        support.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  check:\n    inputs:\n      label: {type: string, optional: true}\n      plan: {packet: acme/acme.plan.v1, optional: true}\n    steps:\n      - id: value\n        tool: data.digest\n        inputs: {value: hello}\n",
    )?;
    let host = LocalOrchestrator::default();
    let mut request = with_test_signing_env(gate.request("run_null_packet", None));
    request.skill_path = support.clone();
    request
        .inputs
        .insert("plan".into(), runx_contracts::JsonValue::Null);
    let package = runx_runtime::load_validated_skill_package(&support)?;
    let digest = &package.package.package_digest;
    let result = host.run_skill_with_binding(&request, Some("check"), Some(digest), None)?;
    assert!(result.succeeded(), "{result:?}");
    let mut full = request.clone();
    full.run_id = Some("run_packet_race".into());
    let mut prepared = host.prepare_skill(full.clone(), Some("check"), Default::default())?;
    prepared.bind_context()?;
    full.inputs.insert(
        "plan".into(),
        runx_contracts::JsonValue::Object(JsonObject::new()),
    );
    assert!(
        host.run_skill_with_binding(&full, Some("check"), Some(digest), None)?
            .succeeded()
    );
    let rejected = host
        .run_prepared_skill(&prepared)
        .err()
        .ok_or("a null submission cannot adopt a competing packet")?;
    assert!(
        rejected.to_string().contains("original inputs"),
        "{rejected}"
    );
    full.run_id = Some("run_supplied_packet".into());
    full.inputs.insert(
        "label".into(),
        runx_contracts::JsonValue::String("example".into()),
    );
    full.inputs.insert(
        "plan".into(),
        runx_contracts::JsonValue::Object(JsonObject::new()),
    );
    let completed = host.run_skill_with_binding(&full, Some("check"), Some(digest), None)?;
    assert!(completed.succeeded());
    fs::rename(&owner, gate.temp.path().join("aside"))?;
    let mut local = request.env.clone();
    local.insert("RUNX_CWD".into(), request.cwd.display().to_string());
    let workspace = runx_runtime::WorkspaceEnv::from_admitted(local)?;
    let (_, definition) = runx_runtime::registry::resolve::resolve_project_submission(
        &workspace,
        &support,
        "check",
        "run_null_packet",
    )?;
    assert_eq!(
        definition.inputs["plan"]
            .schema
            .as_ref()
            .and_then(|schema| schema.get("type"))
            .and_then(runx_contracts::JsonValue::as_str),
        Some("object")
    );
    assert_eq!(
        host.run_skill_with_binding(&full, Some("check"), Some(digest), None)?
            .receipt_ids,
        completed.receipt_ids
    );
    full.inputs.shift_remove("plan");
    assert!(
        host.run_skill_with_binding(&full, Some("check"), Some(digest), None)
            .is_err()
    );
    assert!(host.submit_skill(&full, "check", digest, None).is_err());
    assert!(
        host.prepare_skill(full, Some("check"), Default::default())
            .is_err()
    );
    let again = host.run_skill_with_binding(&request, Some("check"), Some(digest), None)?;
    assert_eq!(result.receipt_ids, again.receipt_ids);
    host.submit_skill(&request, "check", digest, None)?;
    request.skill_path = support.join("run.yaml");
    fs::remove_file(&request.skill_path)?;
    assert!(host.submit_skill(&request, "check", digest, None).is_err());
    assert!(
        host.run_skill_with_binding(&request, Some("check"), Some(digest), None)
            .is_err()
    );
    assert!(
        host.prepare_skill(request, Some("check"), Default::default())
            .is_err()
    );
    Ok(())
}
