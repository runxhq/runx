#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeMap;

use serde_json::json;

use super::*;
use crate::{JsonObject, JsonValue};

const SLACK: &str = r#"{
  "schema": "runx.connector.v1",
  "name": "slack",
  "title": "Slack",
  "description": "Search, read and post messages in Slack workspaces.",
  "auth": {
    "delegated": {"principal": {"url": "https://slack.com/api/auth.test", "id": "user_id", "login": "user"}, "credential": "bot_token"},
    "credentials": {"bot_token": {"kind": "api_key", "fields": [{"name": "token", "label": "Slack bot token"}], "audience": ["slack.com"]}}
  },
  "placements": {"hosted": {"credential": "bot_token"}, "local": {"auth": ["delegated"]}},
  "operations": {
    "channel.post": {
      "description": "Post a message to a channel.",
      "verb": "write",
      "scopes": ["channel.post"],
      "target": {"template": {"$argument": "/channel_locator"}, "pattern": "slack://[^/]+/[^/]+"},
      "approval": "required",
      "idempotency_key_format": "uuid",
      "result_fields": ["message_locator"],
      "provider_scopes": ["chat:write"]
    },
    "channel.post.read": {
      "description": "Read a posted message back.",
      "verb": "read",
      "scopes": ["channel.post.read"],
      "target": {"template": {"$argument": "/conversation_locator"}},
      "provider_scopes": ["channels:history"]
    }
  }
}"#;

fn slack() -> ConnectorManifest {
    serde_json::from_str(SLACK).expect("slack manifest parses")
}

/// Where an operation runs, against the cases `@runxhq/contracts`'
/// `connectorImplements` also runs, so the two never decide it apart.
#[test]
fn placements_implement_operations_as_the_shared_corpus_says() {
    let corpus: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../fixtures/contracts/connector-placement.json"
    ))
    .unwrap();
    for case in corpus["cases"].as_array().unwrap() {
        let mut manifest: serde_json::Value = serde_json::from_str(SLACK).unwrap();
        manifest["placements"] = case["placements"].clone();
        manifest["operations"] = json!({ "item.read": case["operation"].clone() });
        let manifest: ConnectorManifest = serde_json::from_value(manifest).unwrap();
        let operation = manifest.operations.values().next().unwrap();
        for (placement, name) in [(Placement::Local, "local"), (Placement::Hosted, "hosted")] {
            assert_eq!(
                manifest.implements(operation, placement),
                case["expected"][name] == true,
                "{}: {name}",
                case["name"]
            );
        }
        assert_eq!(
            manifest.hosted_http(operation).is_some(),
            case["expected"]["hosted"] == true
                && case["operation"]["implementation"]["http"].is_object(),
            "{}: hosted http",
            case["name"]
        );
    }
}

#[test]
fn financial_amounts_bind_provider_inputs_and_match_the_shared_corpus() {
    let corpus: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../fixtures/contracts/connector-amount.json"
    ))
    .unwrap();
    let rule: AmountRule = serde_json::from_value(corpus["binding"].clone()).unwrap();
    for case in corpus["cases"].as_array().unwrap() {
        let rule = if case["decimal"] == true {
            serde_json::from_value(corpus["decimal_binding"].clone()).unwrap()
        } else {
            rule.clone()
        };
        let arguments: JsonValue = serde_json::from_value(case["arguments"].clone()).unwrap();
        let resolved = rule.resolve(&arguments);
        if case["error"] == true {
            assert!(resolved.is_err(), "{}", case["name"]);
        } else {
            assert_eq!(
                serde_json::to_value(resolved.unwrap().unwrap()).unwrap(),
                case["expected"],
                "{}",
                case["name"]
            );
        }
    }
    let schema = AmountRule::json_schema();
    let validator = jsonschema::validator_for(&schema).unwrap();
    assert!(validator.is_valid(&corpus["binding"]));
    assert_eq!(
        serde_json::to_value(AmountRule::None).unwrap(),
        json!("none")
    );
    for unsafe_rule in [
        json!("required"),
        json!({"units":1}),
        json!({"units":1,"currency":"USD","extra":"term"}),
    ] {
        assert!(!validator.is_valid(&unsafe_rule));
        assert!(serde_json::from_value::<AmountRule>(unsafe_rule).is_err());
    }
}

#[test]
fn decimal_bindings_preserve_template_authority_and_dependency_analysis() {
    let template: Template = serde_json::from_value(
        json!({"$minor_units":{"decimal":{"$argument":"/value"},"scale":{"$argument":"/scale"}}}),
    )
    .unwrap();
    assert!(template.binds_argument());
    assert_eq!(
        template.argument_pointers(),
        std::collections::BTreeSet::from(["/value", "/scale"])
    );
    let response: Template = serde_json::from_value(
        json!({"$minor_units":{"decimal":{"$response":"write.json.amount"},"scale":2}}),
    )
    .unwrap();
    assert!(response.binds_exchange());
    assert_eq!(
        response.responses(),
        std::collections::BTreeSet::from(["write"])
    );
    for malformed in [
        json!({"$minor_units":{}}),
        json!({"$minor_units":{"decimal":"1.50"}}),
        json!({"$minor_units":{"decimal":"1.50","scale":2,"extra":true}}),
    ] {
        assert!(serde_json::from_value::<Template>(malformed).is_err());
    }
}

#[test]
fn payment_compatibility_is_family_neutral_and_matches_each_declared_restriction() {
    #[derive(Deserialize)]
    struct Corpus {
        payment: ConnectorPayment,
        cases: Vec<Case>,
    }
    #[derive(Deserialize)]
    struct Terms {
        family: String,
        method: Option<String>,
        network: Option<String>,
        currency: Option<String>,
    }
    #[derive(Deserialize)]
    struct Case {
        name: String,
        terms: Terms,
        expected: bool,
    }
    let corpus: Corpus = serde_json::from_str(include_str!(
        "../../../../fixtures/contracts/connector-payments.json"
    ))
    .unwrap();
    for case in corpus.cases {
        let matches = corpus
            .payment
            .get(case.terms.family.as_str())
            .is_some_and(|method| {
                method.matches(
                    case.terms.method.as_deref(),
                    case.terms.network.as_deref(),
                    case.terms.currency.as_deref(),
                )
            });
        assert_eq!(matches, case.expected, "{}", case.name);
    }
}

#[test]
fn payment_families_and_constraints_have_the_same_rust_and_schema_shape() {
    let schema = <ConnectorPayment as RunxSchema>::json_schema();
    let validator = jsonschema::validator_for(&schema).unwrap();
    for (value, accepted) in [
        (
            json!({"mpp": {"payment_methods": ["stripe"], "currencies": ["USD"]}}),
            true,
        ),
        (
            json!({"provider-method": {"networks": ["provider:test"]}}),
            true,
        ),
        (json!({"x402": {"networks": ["eip155:8453"]}}), true),
        (json!({"bad/family": {}}), false),
        (json!({"mpp": {"payment_methods": []}}), false),
        (json!({"mpp": {"networks": []}}), false),
        (json!({"mpp": {"currencies": ["usd"]}}), false),
        (json!({"mpp": {"anything": true}}), false),
    ] {
        assert_eq!(
            serde_json::from_value::<ConnectorPayment>(value.clone()).is_ok(),
            accepted,
            "Rust: {value}"
        );
        assert_eq!(validator.is_valid(&value), accepted, "schema: {value}");
    }
}

#[test]
fn identifiers_follow_their_grammar() {
    assert!(is_operation_name("channel.post"));
    assert!(is_operation_name("reports.run_realtime"));
    assert!(is_operation_name("sync.write_batch"));
    assert!(!is_operation_name("channel"));
    assert!(!is_operation_name("Channel.post"));
    assert!(!is_operation_name("channel..post"));
    assert!(!is_operation_name("_channel.post"));
    assert!(!is_operation_name(&format!("a.{}", "b".repeat(99))));

    // A connector name is a namespace, or a namespace and one surface; the
    // published schema and the check agree on every case.
    let pattern = jsonschema::validator_for(&<ConnectorName as RunxSchema>::json_schema()).unwrap();
    for (name, valid) in [
        ("stripe", true),
        ("github", true),
        ("google/calendar", true),
        ("google/search-console", true),
        ("wallet/evm", true),
        ("ausca/browser", true),
        ("x", true),
        ("4chan", true),
        ("acme/notion", true),
        ("national-weather-service", true),
        ("google/4k", false),
        ("google/c", false),
        ("google/calendar/events", false),
        ("google/", false),
        ("/calendar", false),
        ("versions", false),
        ("versions/evm", false),
        ("google/versions", false),
        ("versioned", true),
        ("google/versioning", true),
        // `versions` is reserved only as a whole namespace or surface.
        ("versionsx", true),
        ("xversions", true),
        ("versions-x/evm", true),
        ("google/versionsx", true),
        ("google/xversions", true),
        ("versions/versions", false),
        ("Slack", false),
        ("slack-", false),
        ("-slack", false),
        ("slack_bot", false),
        ("", false),
    ] {
        assert_eq!(is_connector_name(name), valid, "check: {name}");
        assert_eq!(pattern.is_valid(&json!(name)), valid, "pattern: {name}");
    }
    assert!(Digest::new(format!("sha256:{}", "a".repeat(64))).is_some());
    assert!(Digest::new(format!("sha256:{}", "A".repeat(64))).is_none());
    assert!(InstanceId::new("slack-acme.prod").is_some());
    assert!(EnvName::new("NITROSEND_API_KEY").is_some());
    assert!(EnvName::new("lower").is_none());
}

#[test]
fn a_secret_reference_names_a_manager_runx_reads_and_never_a_value() {
    let reference = SecretReference::new("aws-sm://team/keys#TOKEN").unwrap();
    assert_eq!(
        (reference.scheme(), reference.locator(), reference.field()),
        ("aws-sm", "team/keys", Some("TOKEN"))
    );
    let arn = SecretReference::new("aws-ps://arn:aws:ssm:us-east-1:1:parameter/x").unwrap();
    assert_eq!(
        (arn.locator(), arn.field()),
        ("arn:aws:ssm:us-east-1:1:parameter/x", None)
    );
    // 1Password's own references name items as people do, spaces and all.
    let item = SecretReference::new("op://Private/Apollo API/credential").unwrap();
    assert_eq!(
        (item.scheme(), item.locator(), item.field()),
        ("op", "Private/Apollo API/credential", None)
    );
    for refused in [
        "sk-live-123",
        "gcp-sm://projects/p/secrets/s",
        "aws-sm://",
        "aws-sm://name#",
        "aws-sm://name#a#b",
        "aws-sm://name#a b",
        "vault://secret/x\ty",
        "vault://secret/x\ny",
        "op:// Private/item/field",
        "op://Private/item/field ",
        "keychain://",
    ] {
        assert!(SecretReference::new(refused).is_none(), "{refused}");
    }
    // The schema's pattern admits exactly the schemes the parser does, and a
    // refusal names each.
    for scheme in SECRET_SCHEMES {
        assert!(
            SECRET_REFERENCE_EXPECTED.contains(&format!("{scheme}://")),
            "{scheme}"
        );
    }
    assert!(SECRET_REFERENCE_PATTERN.starts_with(&format!("^({})://", SECRET_SCHEMES.join("|"))));
}

fn operation<'a>(manifest: &'a ConnectorManifest, name: &str) -> &'a ConnectorOperation {
    &manifest.operations[&OperationName::new(name).expect("operation name")]
}

#[test]
fn delete_is_a_verb_of_its_own_and_a_mutation() {
    // A grant serving a delete is a destructive one, so the verb isn't
    // folded into write.
    let verb: OperationVerb = serde_json::from_value(json!("delete")).expect("delete is a verb");
    assert_eq!(verb, OperationVerb::Delete);
    assert_eq!(verb.as_str(), "delete");
    assert_eq!(verb.access(), OperationAccess::Mutate);
    assert_eq!(verb.authority_verb(), AuthorityVerb::Delete);
    assert_eq!(serde_json::to_value(verb).expect("encode"), json!("delete"));
}

#[test]
fn manifest_round_trips_and_rejects_unknown_fields() {
    let manifest = slack();
    let operation = operation(&manifest, "channel.post");
    assert_eq!(operation.access(), OperationAccess::Mutate);
    assert_eq!(operation.approval, ApprovalFloor::Required);
    assert!(manifest.implements(operation, Placement::Hosted));
    assert!(!manifest.implements(operation, Placement::Local));

    let encoded = serde_json::to_string(&manifest).expect("encode");
    let decoded: ConnectorManifest = serde_json::from_str(&encoded).expect("decode");
    assert_eq!(decoded, manifest);

    let unknown = SLACK.replace(
        "\"title\": \"Slack\",",
        "\"title\": \"Slack\", \"lane\": \"x\",",
    );
    assert!(serde_json::from_str::<ConnectorManifest>(&unknown).is_err());
    let bad_operation = SLACK.replace("\"channel.post.read\": {", "\"Channel.Read\": {");
    assert!(serde_json::from_str::<ConnectorManifest>(&bad_operation).is_err());
}

#[test]
fn operation_digest_binds_authority_not_copy_or_implementation() {
    let manifest = slack();
    let name = OperationName::new("channel.post").expect("name");
    let digest = |manifest: &ConnectorManifest| {
        operation_digest(&manifest.name, &name, operation(manifest, "channel.post"))
            .expect("digest")
    };
    let base = digest(&manifest);

    let mut copy_edit = manifest.clone();
    copy_edit
        .operations
        .values_mut()
        .for_each(|operation| operation.description = "Different words.".into());
    assert_eq!(digest(&copy_edit), base);

    let mut provider_scopes = manifest.clone();
    provider_scopes
        .operations
        .values_mut()
        .for_each(|operation| operation.provider_scopes = vec!["other:scope".into()]);
    assert_eq!(digest(&provider_scopes), base);

    let mut widened = manifest.clone();
    widened.operations.values_mut().for_each(|operation| {
        operation.scopes = vec!["channel.post".into(), "admin".into()].into();
    });
    assert_ne!(digest(&widened), base);

    let mut floor = manifest.clone();
    floor
        .operations
        .values_mut()
        .for_each(|operation| operation.approval = ApprovalFloor::None);
    assert_ne!(digest(&floor), base);

    assert_ne!(
        manifest_digest(&copy_edit).expect("m"),
        manifest_digest(&manifest).expect("m")
    );
}

#[test]
fn templates_bind_arguments_parameters_and_runtime_values() {
    let template: Template = serde_json::from_str(
        r#"{"url": {"$concat": ["https://api.example.com/", {"$parameter": "/workspace"}, "/", {"$argument": "/id"}]},
            "key": {"$runx": "idempotency_key"},
            "ack": {"$response": "write.json.id"},
            "literal": [1, true, null]}"#,
    )
    .expect("template parses");
    let arguments: JsonValue = serde_json::from_str(r#"{"id": 42}"#).expect("args");
    let parameters: JsonObject =
        JsonObject::from([("workspace".to_owned(), JsonValue::String("acme".to_owned()))]);
    let responses = BTreeMap::from([(
        "write".to_owned(),
        JsonObject::from([(
            "json".to_owned(),
            serde_json::from_str::<JsonValue>(r#"{"id": "m-1"}"#).expect("response"),
        )]),
    )]);
    let rendered = template
        .render(&TemplateInputs {
            arguments: Some(&arguments),
            parameters: Some(&parameters),
            responses: Some(&responses),
            idempotency_key: Some("runx:sha256:abc"),
            ..TemplateInputs::default()
        })
        .expect("renders");
    let expected: JsonValue = serde_json::from_str(
        r#"{"url": "https://api.example.com/acme/42", "key": "runx:sha256:abc", "ack": "m-1", "literal": [1, true, null]}"#,
    )
    .expect("expected");
    assert_eq!(rendered, expected);

    let missing = template.render(&TemplateInputs {
        arguments: Some(&arguments),
        ..TemplateInputs::default()
    });
    assert!(matches!(missing, Err(TemplateError::Unavailable { .. })));
}

#[test]
fn an_item_binding_renders_only_for_a_repeated_request() {
    let template: Template =
        serde_json::from_str(r#"{"$concat": ["https://api.example.com/vulns/", {"$item": ""}]}"#)
            .expect("template");
    assert!(template.binds_item());
    let item = JsonValue::String("GHSA-1".to_owned());
    assert_eq!(
        template
            .render_string(&TemplateInputs {
                item: Some(&item),
                ..TemplateInputs::default()
            })
            .expect("renders"),
        "https://api.example.com/vulns/GHSA-1"
    );
    assert!(matches!(
        template.render(&TemplateInputs::default()),
        Err(TemplateError::Unavailable { .. })
    ));
    let plain: Template = serde_json::from_str(r#"{"$argument": "/id"}"#).expect("template");
    assert!(!plain.binds_item());
}

/// The TS renderer answers the same (packages/contracts/src/connector.test.ts).
#[test]
fn the_purchase_renders_only_where_it_is_supplied() {
    let template: Template = serde_json::from_str(
        r#"{"purchase": {"$runx": "purchase"}, "key": {"$runx": "idempotency_key"}}"#,
    )
    .expect("template");
    assert!(template.binds_purchase());
    assert!(template.binds_idempotency_key());
    let purchase: Template = serde_json::from_str(r#"{"$runx": "purchase"}"#).expect("template");
    assert!(!purchase.binds_idempotency_key());
    let expected: JsonValue =
        serde_json::from_str(r#"{"purchase": "purchase_1", "key": "runx:sha256:abc"}"#)
            .expect("expected");
    assert_eq!(
        template
            .render(&TemplateInputs {
                idempotency_key: Some("runx:sha256:abc"),
                purchase_id: Some("purchase_1"),
                ..TemplateInputs::default()
            })
            .expect("renders"),
        expected
    );
    // The kernel holds the call's key but never the purchase.
    assert!(matches!(
        template.render(&TemplateInputs {
            idempotency_key: Some("runx:sha256:abc"),
            ..TemplateInputs::default()
        }),
        Err(TemplateError::Unavailable { binding: "$runx", reference }) if reference == "purchase"
    ));
}

/// The TS renderer answers the same (packages/contracts/src/connector.test.ts).
#[test]
fn an_effect_reads_the_call_result_and_a_repeated_element() {
    let locator: Template = serde_json::from_str(
        r#"{"$concat": ["github://", {"$argument": "/repository"}, "/issues/", {"$item": "/number"}]}"#,
    )
    .expect("template");
    let arguments: JsonValue =
        serde_json::from_str(r#"{"repository": "acme/app"}"#).expect("arguments");
    let item: JsonValue = serde_json::from_str(r#"{"number": 7}"#).expect("item");
    assert_eq!(
        locator
            .render_string(&TemplateInputs {
                arguments: Some(&arguments),
                item: Some(&item),
                ..TemplateInputs::default()
            })
            .expect("renders"),
        "github://acme/app/issues/7"
    );
    let id: Template = serde_json::from_str(r#"{"$result": "/post/id"}"#).expect("template");
    assert!(id.binds_result());
    assert_eq!(id.result_pointer(), Some("/post/id"));
    let result: JsonValue = serde_json::from_str(r#"{"post": {"id": "19"}}"#).expect("result");
    assert_eq!(
        id.render_string(&TemplateInputs {
            result: Some(&result),
            ..TemplateInputs::default()
        })
        .expect("renders"),
        "19"
    );
    assert!(matches!(
        id.render(&TemplateInputs::default()),
        Err(TemplateError::Unavailable { .. })
    ));
}

#[test]
fn malformed_templates_fail_to_parse() {
    for malformed in [
        r#"{"$argument": 3}"#,
        r#"{"$argument": "no-slash"}"#,
        r#"{"$runx": "secret"}"#,
        r#"{"$concat": []}"#,
        r#"{"$response": "write"}"#,
        r#"{"$argument": "/a", "extra": 1}"#,
        r#"{"$unknown": "/a"}"#,
    ] {
        assert!(
            serde_json::from_str::<Template>(malformed).is_err(),
            "{malformed} should not parse"
        );
    }
}

#[test]
fn literal_fields_expose_mcp_discriminators() {
    let arguments: Template =
        serde_json::from_str(r#"{"action": "status", "plan": {"$argument": "/plan"}}"#)
            .expect("arguments");
    let literal = arguments.literal_fields();
    assert_eq!(literal.len(), 1);
    assert_eq!(
        literal.get("action"),
        Some(&&JsonValue::String("status".to_owned()))
    );
}

#[test]
fn connector_digest_binds_the_manifest_and_each_tool_it_runs() {
    let manifest = Digest::of(b"manifest");
    let push = Digest::of(b"push tool");
    let read = Digest::of(b"read tool");
    let base =
        connector_digest(&manifest, [("push", &push), ("read", &read)], None).expect("digest");

    // The tool list is a set by name; the order it arrives in is not identity.
    assert_eq!(
        connector_digest(&manifest, [("read", &read), ("push", &push)], None).expect("digest"),
        base
    );
    // A changed tool or an added one changes the connector; so does its manifest.
    let changed = Digest::of(b"push tool, edited");
    assert_ne!(
        connector_digest(&manifest, [("push", &changed), ("read", &read)], None).expect("digest"),
        base
    );
    assert_ne!(
        connector_digest(&manifest, [("push", &push)], None).expect("digest"),
        base
    );
    assert_ne!(
        connector_digest(
            &Digest::of(b"other"),
            [("push", &push), ("read", &read)],
            None
        )
        .expect("digest"),
        base
    );
    // A tool-less connector is its manifest alone, still not the manifest digest.
    let bare = connector_digest(&manifest, [], None).expect("digest");
    assert_ne!(bare, manifest);
    assert_eq!(
        bare.as_str(),
        stable_digest(&serde_json::json!({ "manifest": manifest, "tools": {} }))
            .expect("digest")
            .as_str()
    );
    assert!(connector_digest(&manifest, [("push", &push), ("push", &read)], None).is_err());
    // The service record it was checked against is part of it.
    let record = Digest::of(b"service record");
    let checked = connector_digest(&manifest, [("push", &push), ("read", &read)], Some(&record))
        .expect("digest");
    assert_ne!(checked, base);
    assert_ne!(
        connector_digest(
            &manifest,
            [("push", &push), ("read", &read)],
            Some(&Digest::of(b"edited"))
        )
        .expect("digest"),
        checked
    );
}
