#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeSet;

use runx_contracts::{JsonObject, JsonValue};

use super::*;

fn steps(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

fn object(json: serde_json::Value) -> JsonObject {
    serde_json::from_value(json).unwrap()
}

fn at(path: &[&str]) -> Vec<String> {
    path.iter().map(|segment| (*segment).to_owned()).collect()
}

#[test]
fn references_bind_at_any_depth_and_literals_stay() {
    let (template, bindings) = parse_call(
        &object(serde_json::json!({
            "claim_id": "$input.selection.claim_id",
            "request": {"artifacts": "$steps.packet.data.artifacts", "audience": "human"},
            "ids": ["$steps.packet.data.ids.0", 7],
            "note": "$$5 off",
        })),
        &steps(&["packet"]),
        "inputs",
    )
    .expect("values parse");

    assert_eq!(
        bindings,
        [
            Binding {
                at: at(&["claim_id"]),
                source: Source::Input {
                    path: at(&["selection", "claim_id"])
                },
            },
            Binding {
                at: at(&["ids", "0"]),
                source: Source::Step {
                    step: "packet".to_owned(),
                    path: at(&["data", "ids", "0"])
                },
            },
            Binding {
                at: at(&["request", "artifacts"]),
                source: Source::Step {
                    step: "packet".to_owned(),
                    path: at(&["data", "artifacts"])
                },
            },
        ]
    );
    assert_eq!(template["note"], JsonValue::String("$5 off".to_owned()));
    let request = template["request"]
        .as_object()
        .expect("the request stays an object");
    assert_eq!(request["audience"], JsonValue::String("human".to_owned()));
}

#[test]
fn a_whole_value_may_be_one_reference() {
    let (template, bindings) = parse_whole(
        &JsonValue::String("$input".to_owned()),
        &steps(&[]),
        "inputs",
    )
    .expect("parses");
    assert!(template.is_empty());
    assert_eq!(
        bindings,
        [Binding {
            at: Vec::new(),
            source: Source::Input { path: Vec::new() }
        }]
    );
    let (_, bindings) = parse_whole(
        &JsonValue::String("$steps.plan".to_owned()),
        &steps(&["plan"]),
        "inputs",
    )
    .expect("parses");
    assert_eq!(bindings[0].source.reference(), "$steps.plan");
    assert!(
        parse_whole(
            &JsonValue::String("plain".to_owned()),
            &steps(&[]),
            "inputs"
        )
        .is_err()
    );
}

#[test]
fn a_reference_names_an_earlier_step_and_a_known_form() {
    let refuse = |text: &str, expected: &str| {
        let error = parse_call(
            &object(serde_json::json!({"value": text})),
            &steps(&["plan"]),
            "inputs",
        )
        .expect_err("refused")
        .to_string();
        assert!(error.contains(expected), "{text}: {error}");
    };
    refuse(
        "$steps.later.data",
        "references unknown or later step 'later'",
    );
    refuse("$steps", "must name a step");
    refuse("$input..x", "empty path segment");
    refuse("$env.HOME", "is not a reference");
    refuse("$5 off", "is not a reference");
}

#[test]
fn only_an_operation_idempotency_key_reads_the_run_id() {
    let (template, bindings) = parse_call(
        &object(serde_json::json!({
            "input": {"seconds": "$input.seconds"},
            "idempotency_key": "$run.id",
        })),
        &steps(&[]),
        "steps.0",
    )
    .expect("the key reads the run's id");
    assert_eq!(
        bindings,
        [
            Binding {
                at: at(&["idempotency_key"]),
                source: Source::RunId,
            },
            Binding {
                at: at(&["input", "seconds"]),
                source: Source::Input {
                    path: at(&["seconds"])
                },
            },
        ]
    );
    assert_eq!(bindings[0].source.reference(), "$run.id");
    assert_eq!(
        template["idempotency_key"],
        JsonValue::String("$run.id".to_owned())
    );

    let refused =
        "reads $run.id, the run's own id, which only an operation's idempotency_key may read";
    let in_input = parse_call(
        &object(serde_json::json!({"input": {"key": "$run.id"}})),
        &steps(&[]),
        "steps.0",
    )
    .unwrap_err()
    .to_string();
    assert!(
        in_input.contains(&format!("steps.0.input.key {refused}")),
        "{in_input}"
    );
    let whole = JsonValue::String("$run.id".to_owned());
    for error in [
        parse_whole(&whole, &steps(&[]), "inputs").map(|_| ()),
        parse_act(
            &JsonValue::Object(object(serde_json::json!({"target": "$run.id"}))),
            &steps(&[]),
            "act",
        )
        .map(|_| ()),
        parse_operand(&whole, &steps(&[]), "when.value").map(|_| ()),
    ] {
        let error = error.unwrap_err().to_string();
        assert!(error.contains(refused), "{error}");
    }
    for text in ["$run", "$run.attempt", "$run.id.0"] {
        let error = parse_call(
            &object(serde_json::json!({"idempotency_key": text})),
            &steps(&[]),
            "steps.0",
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("write $run.id"), "{text}: {error}");
    }
}

#[test]
fn a_compared_literal_reads_nothing_and_writes_dollar_as_double_dollar() {
    let literal = parse_literal(
        &serde_json::from_value(serde_json::json!({"code": ["$$5", "plain", 1]})).unwrap(),
        "when.equals",
    )
    .unwrap();
    assert_eq!(
        literal,
        serde_json::from_value::<JsonValue>(serde_json::json!({"code": ["$5", "plain", 1]}))
            .unwrap()
    );
    for reference in ["$input.mode", "$steps.a.ok"] {
        let error = parse_literal(
            &serde_json::from_value(serde_json::json!({"code": [reference]})).unwrap(),
            "when.equals",
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("when.equals.code.0 is a literal compared with the value read"),
            "{error}"
        );
    }
}

#[test]
fn an_operand_is_one_reference_and_never_a_literal() {
    assert_eq!(
        parse_operand(
            &JsonValue::String("$input.mode".to_owned()),
            &steps(&[]),
            "when.value"
        )
        .unwrap(),
        Operand::Reference(Source::Input {
            path: at(&["mode"])
        })
    );
    for literal in [
        JsonValue::String("$$draft".to_owned()),
        JsonValue::String("draft".to_owned()),
        JsonValue::Bool(true),
    ] {
        let error = parse_operand(&literal, &steps(&[]), "when.value").unwrap_err();
        assert!(
            error.to_string().contains("a literal decides nothing"),
            "{error}"
        );
    }
}

/// Where a run works in memory is a value a step reads whole, and never a
/// condition: a list decides nothing.
#[test]
fn the_runs_memory_is_a_value_and_never_a_condition() {
    let (_, bindings) = parse_call(
        &object(serde_json::json!({"levels": "$run.memory"})),
        &steps(&[]),
        "inputs",
    )
    .expect("values parse");
    assert_eq!(
        bindings,
        [Binding {
            at: at(&["levels"]),
            source: Source::Memory,
        }]
    );
    assert_eq!(Source::Memory.reference(), "$run.memory");
    let error = parse_operand(
        &JsonValue::String("$run.memory".to_owned()),
        &steps(&[]),
        "when.value",
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("a literal decides nothing"),
        "{error}"
    );
    let error = parse_call(
        &object(serde_json::json!({"levels": "$run.memory.0"})),
        &steps(&[]),
        "inputs",
    )
    .unwrap_err();
    assert!(error.to_string().contains("$run.memory"), "{error}");
}
