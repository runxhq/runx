#![allow(clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;

use std::collections::BTreeMap;

use runx_contracts::{JsonObject, JsonValue};

use super::{core_capabilities, definition, resends_safely, safe_read, workspace_lock_mode};
use crate::credentials::CredentialDelivery;
use crate::effects::RuntimeEffectRegistry;

/// Trust is the person's to state, with `runx trust`: no core tool a turn
/// calls, through runx's MCP surface or any other, states it.
#[test]
fn no_core_tool_states_a_persons_trust() {
    for capability in core_capabilities() {
        let id = capability.definition().id;
        assert!(!id.contains("trust"), "{id} is no way to state trust");
    }
}

#[test]
fn native_artifact_input_rejection_names_the_nested_bad_field() {
    let capability = definition("artifact.open").expect("native artifact reader");
    let inputs: JsonObject = serde_json::from_value(serde_json::json!({
        "artifact": {
            "schema": "runx.artifact.v1",
            "digest": format!("sha256:{}", "1".repeat(64)),
            "labels": {"sharing": "configured_model"},
            "media_type": "application/json",
            "path": "/not-read/source.json",
            "ref": format!("runx:project-artifact:sha256:{}", "1".repeat(64)),
            "size_bytes": 2,
            "produced_by": {"act_id": "invented"}
        }
    }))
    .expect("canonical tool input");
    let error = capability
        .normalize_inputs(&inputs)
        .expect_err("reject invented provenance")
        .to_string();
    assert!(error.contains("artifact.produced_by.act_id"), "{error}");
    assert!(error.contains("unknown field `act_id`"), "{error}");
}

#[test]
fn capability_registry_definitions_are_unique_and_valid() {
    let capabilities = core_capabilities().collect::<Vec<_>>();
    let ids = capabilities
        .iter()
        .map(|capability| capability.definition().id)
        .collect::<BTreeSet<_>>();

    assert_eq!(ids.len(), capabilities.len());
    for capability in capabilities {
        crate::capability::validate_capability_contract(capability)
            .unwrap_or_else(|error| panic!("{}: {error}", capability.definition().id));
        let output_schema = capability.output_schema();
        assert!(output_schema.is_object());
        assert_eq!(
            definition(capability.definition().id)
                .expect("registered capability should resolve")
                .definition(),
            capability.definition()
        );
    }
}

#[test]
fn capability_snapshot_is_sorted_and_pins_the_native_tools() {
    let snapshot = serde_json::to_value(super::native_capability_snapshot())
        .expect("snapshot should serialize");
    assert_eq!(
        snapshot.get("schema").and_then(serde_json::Value::as_str),
        Some("runx.native_capability_snapshot.v1")
    );
    let capabilities = snapshot
        .get("capabilities")
        .and_then(serde_json::Value::as_array)
        .expect("snapshot should contain capabilities");
    assert_eq!(capabilities.len(), super::core_capabilities().count());
    let ids = capabilities
        .iter()
        .filter_map(|capability| capability.get("id"))
        .filter_map(serde_json::Value::as_str)
        .collect::<Vec<_>>();
    assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
    for capability in capabilities {
        for field in [
            "id",
            "source",
            "effect",
            "approval",
            "artifacts",
            "execution_boundary",
        ] {
            assert!(capability.get(field).is_some(), "missing {field}");
        }
        if let Some(packet) = capability
            .pointer("/artifacts/packet")
            .and_then(serde_json::Value::as_str)
        {
            assert!(
                packet.starts_with("runx."),
                "runtime-owned packet must use the runx namespace: {packet}"
            );
        }
    }
}

#[test]
fn capability_registry_defaults_keep_declared_json_types() {
    let capability = definition("evidence.index_sources")
        .expect("native evidence capability should be registered");
    let default = capability
        .declared_inputs()
        .expect("declared inputs should derive from the typed definition")
        .get("max_sources")
        .and_then(|input| input.default.as_ref())
        .cloned()
        .expect("max_sources should have a typed default");

    assert_eq!(
        serde_json::to_value(default).expect("serialize default"),
        20
    );
}

#[test]
fn capability_registry_owns_inspect_search_and_artifacts() {
    let effects =
        RuntimeEffectRegistry::with_effect(crate::kernel::operation::OperationEffect::default())
            .expect("the operation effect should register");
    let inspected = super::inspect("runx.skill.apply", std::path::Path::new("."), &effects)
        .expect("native capability should inspect");
    assert_eq!(inspected.tool.execution, "native");
    assert!(super::artifacts("runx.skill.apply", &effects).is_some());
    assert!(
        super::search("skill", 20, &effects)
            .iter()
            .any(|tool| tool.name == "runx.skill.apply")
    );
    assert_eq!(super::execution_boundary("acme.lookup", &effects), None);
}

/// An input a tool doesn't take is refused by name, with what it takes,
/// never dropped unread.
#[test]
fn capability_registry_dispatch_refuses_an_input_it_does_not_take() {
    let inputs = JsonObject::from([
        ("value".to_owned(), JsonValue::String("hello".to_owned())),
        ("undeclared".to_owned(), JsonValue::Bool(true)),
    ]);
    let result = super::invoke(super::NativeToolInvocation {
        tool: "data.digest",
        observed_at: "2026-07-20T00:00:00Z",
        inputs,
        env: &BTreeMap::new(),
        skill_directory: std::path::Path::new("."),
        credential_delivery: &CredentialDelivery::none(),
        local_artifacts: super::fixture_local_artifacts(),
        effect_admission: None,
        effects: &RuntimeEffectRegistry::default(),
        reach: runx_contracts::Reach::Inputs,
        input_paths: &crate::services::InputPaths::default(),
        call: None,
    })
    .expect("capability should resolve");

    assert_eq!(
        result.execution_boundary,
        runx_contracts::ExecutionBoundaryKind::NativeCapability
    );
    let refused = result
        .result
        .err()
        .map(|error| error.to_string())
        .unwrap_or_default();
    assert!(
        refused.starts_with(
            "it takes no input undeclared (data.digest). Next: give it only its inputs: "
        ),
        "{refused}"
    );
}

#[test]
fn capability_registry_exposes_one_input_schema() {
    let capability = definition("fs.read").expect("fs.read should be registered");
    let schema = capability
        .input_schema()
        .expect("typed schema should derive");
    let inputs = capability
        .declared_inputs()
        .expect("the declared inputs should derive");
    let properties = schema
        .get("properties")
        .and_then(serde_json::Value::as_object)
        .expect("input schema should expose properties");

    assert_eq!(
        properties.keys().cloned().collect::<BTreeSet<_>>(),
        inputs.keys().cloned().collect::<BTreeSet<_>>()
    );
}

#[test]
fn every_capability_offers_the_input_shape_it_decodes() {
    for capability in core_capabilities() {
        let id = capability.definition().id;
        let typed = capability
            .input_schema()
            .expect("typed schema should derive");
        let inputs = capability
            .declared_inputs()
            .expect("the declared inputs should derive");
        let offered = serde_json::to_value(runx_contracts::input_contract_schema(&inputs))
            .expect("offered schema should serialize");
        for (name, property) in typed
            .get("properties")
            .and_then(serde_json::Value::as_object)
            .expect("typed schema should expose properties")
        {
            // An optional property's value, when present, takes its choice other than null.
            let present = property
                .get("anyOf")
                .and_then(serde_json::Value::as_array)
                .and_then(|choices| {
                    choices.iter().find(|choice| {
                        choice.get("type").and_then(serde_json::Value::as_str) != Some("null")
                    })
                })
                .unwrap_or(property);
            let offered = &offered["properties"][name];
            for (keyword, value) in present.as_object().expect("a property is an object") {
                assert_eq!(&offered[keyword], value, "{id} {name} offers its {keyword}");
            }
        }
    }
}

#[test]
fn a_capability_input_offers_the_defaults_decoding_takes_written_out() {
    let offered = |id: &str| {
        let inputs = definition(id)
            .expect("capability should be registered")
            .declared_inputs()
            .expect("the declared inputs should derive");
        serde_json::to_value(runx_contracts::input_contract_schema(&inputs))
            .expect("offered schema should serialize")
    };
    let command = offered("command.execute");
    // The result carries the command's output unless the call asks otherwise.
    assert_eq!(
        command["properties"]["output_mode"]["default"],
        serde_json::json!("text")
    );
    assert_eq!(
        command["properties"]["args"],
        serde_json::json!({
            "type": "array",
            "items": { "type": "string" },
            "description": "Zero to 128 exact string arguments.",
        })
    );
    // An edit is an exact replacement or a range of the file's lines.
    let edit = offered("fs.edit");
    let forms = &edit["properties"]["edits"]["items"]["anyOf"];
    assert_eq!(
        forms[0]["properties"]["replace_all"],
        serde_json::json!({ "type": "boolean" })
    );
    assert_eq!(
        forms[1]["required"],
        serde_json::json!(["start_line", "line_count", "new"])
    );
}

#[test]
fn native_output_contract_is_exact_and_rejects_invalid_inner_fields() {
    let capability = definition("data.digest").expect("data.digest should be registered");
    let schema = capability.output_schema();
    let digest_result = schema
        .get("properties")
        .and_then(serde_json::Value::as_object)
        .and_then(|properties| properties.get("digest_result"))
        .and_then(serde_json::Value::as_object)
        .expect("digest_result should have a typed schema");
    let algorithm = digest_result
        .get("properties")
        .and_then(serde_json::Value::as_object)
        .and_then(|properties| properties.get("algorithm"))
        .expect("algorithm should be declared");
    assert_eq!(
        algorithm.get("type").and_then(serde_json::Value::as_str),
        Some("string")
    );

    let invalid = JsonValue::Object(JsonObject::from([(
        "digest_result".to_owned(),
        JsonValue::Object(JsonObject::from([
            (
                "algorithm".to_owned(),
                JsonValue::Number(runx_contracts::JsonNumber::U64(1)),
            ),
            (
                "digest".to_owned(),
                JsonValue::String(
                    "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                        .to_owned(),
                ),
            ),
        ])),
    )]));
    assert!(capability.validate_output(&invalid).is_err());
}

#[test]
fn a_read_or_a_journaled_change_can_run_again_and_a_process_cannot() {
    for safe in [
        "fs.read",
        "fs.search",
        "git.log",
        "data.digest",
        "fs.write",
        "fs.edit",
    ] {
        assert!(resends_safely(safe), "{safe} can run again unseen");
    }
    for unsafe_tool in ["command.execute", "an.unknown.tool"] {
        assert!(
            !resends_safely(unsafe_tool),
            "{unsafe_tool} is not resent unseen"
        );
    }
    // Only what runs in runx's own process runs again unseen, and only a
    // read of that reruns with nobody asked (D33): a process's read rests on
    // its author's promise that it only read.
    for capability in core_capabilities() {
        let tool = capability.definition().id;
        let in_process = capability.execution_boundary()
            == runx_contracts::ExecutionBoundaryKind::NativeCapability;
        assert_eq!(resends_safely(tool), in_process, "{tool}");
        assert_eq!(
            safe_read(tool),
            in_process && !capability.definition().effect.mutating(),
            "{tool}"
        );
    }
}

/// A tool that reads the workspace shares its lock. Evidence computes over
/// the packets it's given, a local file's contents among them as an earlier
/// read returned them, so it reads no file and takes no lock.
#[test]
fn an_evidence_tool_takes_no_workspace_lock() {
    use crate::workspace_lock::LockMode;
    assert_eq!(workspace_lock_mode("fs.read"), Some(LockMode::Shared));
    for tool in ["evidence.index_sources", "evidence.verify_artifact"] {
        assert_eq!(workspace_lock_mode(tool), None, "{tool}");
    }
}

#[test]
fn every_tool_that_changes_something_describes_its_effect() {
    for capability in core_capabilities() {
        let definition = capability.definition();
        assert_eq!(
            capability.describes_effect(),
            definition.effect.mutating(),
            "{} describes its effect exactly when it changes something",
            definition.id
        );
    }
}

/// A search finds what the workspace holds by the words of a question, in
/// any order, and says the registry couldn't be searched rather than losing
/// what's here when it can't be reached.
#[test]
fn a_search_finds_what_is_held_by_its_words_when_the_registry_is_down()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let workspace = root.path().join("ws");
    let skill = workspace.join("skills/plan-price");
    std::fs::create_dir_all(&skill)?;
    std::fs::create_dir_all(workspace.join(".git"))?;
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: plan-price\ndescription: The yearly cost of a plan, billed annually.\n---\n# Plan price\n",
    )?;
    std::fs::write(
        skill.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  annual:\n    description: Price a plan for a year.\n    inputs:\n      plan: {type: string, description: The plan's name.}\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs: {value: $input.plan}\n",
    )?;
    let env = BTreeMap::from([
        (
            "HOME".to_owned(),
            root.path().join("home").display().to_string(),
        ),
        (
            "RUNX_HOME".to_owned(),
            root.path().join("home/.runx").display().to_string(),
        ),
        ("RUNX_CWD".to_owned(), workspace.display().to_string()),
        // Nothing listens here, so the registry can't be reached.
        (
            "RUNX_REGISTRY_URL".to_owned(),
            "http://127.0.0.1:9".to_owned(),
        ),
    ]);
    let search = |query: &str| -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        let result = super::invoke(super::NativeToolInvocation {
            tool: "skill.search",
            observed_at: "2026-11-24T00:00:00Z",
            inputs: JsonObject::from([("query".to_owned(), JsonValue::String(query.to_owned()))]),
            env: &env,
            skill_directory: &workspace,
            credential_delivery: &CredentialDelivery::none(),
            local_artifacts: super::fixture_local_artifacts(),
            effect_admission: None,
            effects: &RuntimeEffectRegistry::default(),
            reach: runx_contracts::Reach::Inputs,
            input_paths: &crate::services::InputPaths::default(),
            call: None,
        })
        .ok_or("skill.search is a native tool")?;
        Ok(serde_json::to_value(result.result?)?)
    };
    let packages = |found: &serde_json::Value| -> Vec<String> {
        let packet = found.get("skill_search").unwrap_or(found);
        packet["hits"]
            .as_array()
            .map(|hits| {
                hits.iter()
                    .filter_map(|hit| hit["package"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };

    // The project's own, by words its description holds in another order.
    let found = search("annual cost of the Studio plan")?;
    assert_eq!(
        packages(&found).first().map(String::as_str),
        Some("skills/plan-price"),
        "{found}"
    );
    let packet = found.get("skill_search").unwrap_or(&found);
    assert!(
        packet["registry_unsearched"]
            .as_str()
            .is_some_and(|why| !why.is_empty()),
        "{found}"
    );
    let method = &packet["hits"][0]["methods"][0];
    assert_eq!(method["name"], "annual", "{found}");
    assert_eq!(
        method["inputs"][0]["name"], "plan",
        "the inputs come with the hit: {found}"
    );

    // runx's own, by what it does; its parts are never offered.
    let found = search("review a skill package")?;
    assert!(
        packages(&found)
            .iter()
            .any(|package| package == "runx/skill-review"),
        "{found}"
    );
    let everything = search("")?;
    for part in ["runx/memory", "runx/agent", "runx/reflect", "runx/revert"] {
        assert!(
            !packages(&everything).iter().any(|package| package == part),
            "{part}: {everything}"
        );
    }
    Ok(())
}

/// What the workspace holds, as skill_call's words end with: each skill a
/// person is offered, by name, methods and summary, and past about 150 tokens, how
/// many more search finds.
#[test]
fn skill_calls_words_name_what_the_workspace_holds_within_their_bound()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let workspace = root.path().join("ws");
    std::fs::create_dir_all(workspace.join(".git"))?;
    let skill = |name: &str, summary: &str| -> Result<(), Box<dyn std::error::Error>> {
        let dir = workspace.join("skills").join(name);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {summary}\n---\n# {name}\n"),
        )?;
        std::fs::write(
            dir.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  run:\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs: {value: x}\n",
        )?;
        Ok(())
    };
    let env = BTreeMap::from([
        (
            "RUNX_HOME".to_owned(),
            root.path().join("home").display().to_string(),
        ),
        ("RUNX_CWD".to_owned(), workspace.display().to_string()),
    ]);
    assert_eq!(super::holds(&env, &workspace), None, "it holds nothing yet");
    skill("notify", "Emails one person a short note.")?;
    skill("tally", "Gives the digest of one text.")?;
    assert_eq!(
        super::holds(&env, &workspace).as_deref(),
        Some(
            "The workspace's own skills, each run by this call as its skill: skills/notify (run: Emails one person a short note); skills/tally (run: Gives the digest of one text)."
        )
    );
    // A method its skill offers only to a loop is never named: the call
    // refuses it, and its loop runs it.
    let keeper = workspace.join("skills/keeper");
    std::fs::create_dir_all(&keeper)?;
    std::fs::write(
        keeper.join("SKILL.md"),
        "---\nname: keeper\ndescription: Keeps a count.\n---\n# keeper\n",
    )?;
    std::fs::write(
        keeper.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  read:\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs: {value: x}\n  keep:\n    launches: [loop]\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs: {value: x}\n",
    )?;
    let held = super::holds(&env, &workspace).ok_or("it holds keeper")?;
    assert!(held.contains("keeper (read: Keeps a count)"), "{held}");
    std::fs::remove_dir_all(&keeper)?;
    for n in 0..30 {
        skill(
            &format!("ledger-{n:02}"),
            "Reconciles one day's ledger against the bank's statement.",
        )?;
    }
    let held = super::holds(&env, &workspace).ok_or("it holds skills")?;
    assert!(held.len() <= 600, "{} characters: {held}", held.len());
    assert!(held.ends_with(" more, which skill_search finds."), "{held}");
    Ok(())
}
