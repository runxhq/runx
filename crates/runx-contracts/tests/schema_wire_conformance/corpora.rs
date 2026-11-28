use serde_json::{Value, json};

pub(super) fn tool_manifest_corpus() -> Vec<(&'static str, Value)> {
    let valid = json!({
        "schema": "runx.tool.manifest.v1",
        "name": "fs.read",
        "description": "Read a file",
        "process": {
            "command": "node",
            "args": ["tool.mjs"],
            "inputs_via": "stdin",
            "environment": {
                "optional": ["HOME"]
            }
        },
        "inputs": {
            "path": { "type": "string" }
        },
        "outputs": {
            "file_read": { "type": "object", "packet": "runx.fs.file_read.v1" }
        },
        "result_as": "file_read"
    });
    vec![
        ("valid tool manifest", valid.clone()),
        (
            "valid with version",
            set_field(valid.clone(), "version", json!("1.2.3")),
        ),
        ("missing schema", drop_field(valid.clone(), "schema")),
        ("missing process", drop_field(valid.clone(), "process")),
        (
            "process with a retired type",
            set_field(
                valid.clone(),
                "process",
                set_field(valid["process"].clone(), "type", json!("cli-tool")),
            ),
        ),
        (
            "bad input mode",
            set_field(
                valid.clone(),
                "process",
                set_field(valid["process"].clone(), "inputs_via", json!("stream")),
            ),
        ),
        (
            "missing process command",
            set_field(
                valid.clone(),
                "process",
                drop_field(valid["process"].clone(), "command"),
            ),
        ),
        (
            "additional property",
            set_field(valid.clone(), "bogus", json!(true)),
        ),
    ]
}

pub(super) fn list_corpus() -> Vec<(&'static str, Value)> {
    let valid = json!({
        "schema": "runx.list.v1",
        "root": "/tmp/runx",
        "requested_kind": "all",
        "items": [],
    });
    vec![
        ("minimal valid", valid.clone()),
        ("full valid", {
            let mut v = valid.clone();
            v["items"] = json!([{
                "kind": "tool",
                "name": "echo",
                "source": "local",
                "path": "tools/demo/echo/manifest.json",
                "status": "ok",
                "diagnostics": [],
                "scopes": ["repo:read"],
                "packets": [{ "name": "report", "packet": "runx.report.v1" }],
                "fixtures": 2,
                "test_cases": 1,
                "steps": 0,
                "wraps": "value",
            }]);
            v
        }),
        ("missing schema", drop_field(valid.clone(), "schema")),
        (
            "wrong schema",
            set_field(valid.clone(), "schema", json!("runx.old")),
        ),
        (
            "unknown requested_kind",
            set_field(valid.clone(), "requested_kind", json!("everything")),
        ),
        (
            "item unknown source",
            set_field(
                valid.clone(),
                "items",
                json!([{
                    "kind": "tool",
                    "name": "echo",
                    "source": "remote",
                    "path": "tools/demo/echo/manifest.json",
                    "status": "ok",
                }]),
            ),
        ),
        (
            "additional property",
            set_field(valid.clone(), "bogus", json!(true)),
        ),
    ]
}

pub(super) fn output_corpus() -> Vec<(&'static str, Value)> {
    // The per-value `OutputFieldSpec` commits `minProperties: 1` (a numeric bound
    // the emitter does not model); corpus spec values stay non-empty so both
    // validators agree.
    vec![
        ("empty map", json!({})),
        (
            "bare type values",
            json!({ "result": "string", "count": "integer" }),
        ),
        (
            "typed spec value",
            json!({ "report": { "type": "object", "required": true } }),
        ),
        (
            "spec with enum + packet",
            json!({ "status": { "type": "string", "enum": ["ok", "fail"], "packet": "runx.test.status.v1" } }),
        ),
        ("unknown bare type rejected", json!({ "result": "blob" })),
        (
            "spec unknown type rejected",
            json!({ "report": { "type": "blob" } }),
        ),
        (
            "spec additional property rejected",
            json!({ "report": { "type": "object", "bogus": true } }),
        ),
        ("not an object", json!("nope")),
    ]
}

fn agent_context_meta() -> Value {
    json!({
        "artifact_id": "art_1",
        "run_id": "run_1",
        "step_id": null,
        "producer": { "skill": "demo", "method": "local" },
        "created_at": "2026-01-01T00:00:00Z",
        "digest": "sha256:abc",
        "size_bytes": 12,
        "parent_artifact_id": null,
        "receipt_id": null,
        "redacted": false,
    })
}

pub(super) fn agent_context_envelope_corpus() -> Vec<(&'static str, Value)> {
    let valid = json!({
        "run_id": "run_1",
        "skill": "demo",
        "instructions_digest": "sha256:5fe4c181ed14ea09fbb32d86087a29f22a9dd0c35c5fc7c5bc7f6a4270d719ef",
        "instructions": "do the thing",
        "inputs": {},
        "requirements": {
            "execution_boundary": { "kind": "remote_provider" },
        },
        "current_context": [],
        "historical_context": [],
        "provenance": [],
        "trust_boundary": "trusted",
    });
    vec![
        ("minimal valid", valid.clone()),
        ("full valid (nested context + output spec)", {
            let mut v = valid.clone();
            v["step_id"] = json!("step_1");
            v["current_context"] = json!([{
                "type": "artifact",
                "version": "1",
                "data": { "k": 1 },
                "meta": agent_context_meta(),
            }]);
            v["historical_context"] = json!([{
                "type": null,
                "version": "1",
                "data": {},
                "meta": agent_context_meta(),
            }]);
            v["provenance"] = json!([{ "input": "a", "output": "b", "from_step": "s0" }]);
            v["context"] = json!({
                "memory": { "path": "MEMORY.md", "digest": "abc", "content": "x" },
            });
            v["voice_profile"] = json!({ "path": "voice.md", "digest": "abc", "content": "" });
            v["execution_location"] =
                json!({ "skill_directory": "/skills/demo", "tool_roots": ["/tools"] });
            v["output"] =
                json!({ "result": "string", "report": { "type": "object", "required": true } });
            v
        }),
        ("missing run_id", drop_field(valid.clone(), "run_id")),
        (
            "missing trust_boundary",
            drop_field(valid.clone(), "trust_boundary"),
        ),
        (
            "empty run_id",
            set_field(valid.clone(), "run_id", json!("")),
        ),
        (
            "empty instructions",
            set_field(valid.clone(), "instructions", json!("")),
        ),
        (
            "context entry bad version const",
            set_field(
                valid.clone(),
                "current_context",
                json!([{ "type": "x", "version": "2", "data": {}, "meta": agent_context_meta() }]),
            ),
        ),
        (
            "context entry missing meta",
            set_field(
                valid.clone(),
                "current_context",
                json!([{ "type": "x", "version": "1", "data": {} }]),
            ),
        ),
        (
            "output bad type name",
            set_field(valid.clone(), "output", json!({ "result": "blob" })),
        ),
        (
            "additional property",
            set_field(valid.clone(), "bogus", json!(true)),
        ),
    ]
}

pub(super) fn receipt_corpus() -> Vec<(&'static str, Value)> {
    let valid = json!({
        "schema": "runx.receipt.v1",
        "id": "rcpt_1",
        "created_at": "2026-01-01T00:00:00Z",
        "canonicalization": "runx.receipt.c14n.v1",
        "issuer": {
            "type": "local",
            "kid": "fixture-key",
            "public_key_digest": "sha256:abc",
            "runx_version": "0.11.0",
        },
        "signature": { "alg": "Ed25519", "value": "sig:abc" },
        "digest": "sha256:abc",
        "subject": {
            "kind": "step",
            "ref": a_ref(),
            "outcome_digest": format!("sha256:{}", "3".repeat(64)),
        },
        "authority": {
            "actor_ref": a_ref(),
            "grant_refs": [],
            "scope_refs": [],
            "terms": [],
            "derivations": [],
            "enforcement": {},
        },
        "decisions": [],
        "acts": [],
        "seal": {
            "outcome": "completed",
            "criteria": [],
        },
        "lineage": { "children": [] },
    });
    vec![
        ("minimal valid", valid.clone()),
        (
            "valid with an act, the receipt it follows, its decision, seal criteria and lineage",
            {
                let mut v = valid.clone();
                v["acts"] = json!([{
                    "id": "act_1",
                    "form": "reply",
                    "intent": an_intent(),
                    "reason": "the caller's own words",
                    "criterion_bindings": [{
                        "criterion_id": "step_outcome",
                        "status": "verified",
                        "evidence_refs": [],
                        "verification_refs": [],
                    }],
                    "target_refs": [],
                    "artifact_refs": [],
                    "previous": a_ref(),
                }]);
                v["decisions"] = json!([{
                    "decision_id": "dec_1",
                    "choice": "continue",
                    "selected_act_id": "act_1",
                }]);
                v["seal"]["criteria"] = json!([{
                    "criterion_id": "step_outcome",
                    "status": "verified",
                    "evidence_refs": [],
                    "verification_refs": [],
                }]);
                v["authority"]["enforcement"] = json!({
                    "execution_boundary": { "kind": "remote_provider" },
                });
                v["lineage"] = json!({ "children": [a_ref()] });
                v
            },
        ),
        ("missing schema", drop_field(valid.clone(), "schema")),
        ("missing id", drop_field(valid.clone(), "id")),
        ("missing seal", drop_field(valid.clone(), "seal")),
        ("missing digest", drop_field(valid.clone(), "digest")),
        ("missing subject", drop_field(valid.clone(), "subject")),
        (
            "empty id rejected",
            set_field(valid.clone(), "id", json!("")),
        ),
        (
            "empty digest rejected",
            set_field(valid.clone(), "digest", json!("")),
        ),
        (
            "wrong schema const",
            set_field(valid.clone(), "schema", json!("runx.act.v1")),
        ),
        (
            "malformed created_at",
            set_field(valid.clone(), "created_at", json!("nope")),
        ),
        (
            "unknown issuer type",
            set_field(
                valid.clone(),
                "issuer",
                json!({ "type": "verifier", "kid": "k", "public_key_digest": "sha256:x", "runx_version": "0.11.0" }),
            ),
        ),
        (
            "removed signals field",
            set_field(valid.clone(), "signals", json!([])),
        ),
        ("missing decisions", drop_field(valid.clone(), "decisions")),
        ("missing lineage", drop_field(valid.clone(), "lineage")),
        (
            "an act whose legitimacy is prose, not an execution term",
            set_field(
                valid.clone(),
                "acts",
                json!([{
                    "id": "act_1",
                    "form": "reply",
                    "intent": { "purpose": "ship the change", "legitimacy": "trust me" },
                    "criterion_bindings": [],
                    "target_refs": [],
                    "artifact_refs": [],
                }]),
            ),
        ),
        (
            "missing subject outcome digest",
            set_field(
                valid.clone(),
                "subject",
                json!({ "kind": "step", "ref": a_ref() }),
            ),
        ),
        (
            "subject kind outside the vocabulary",
            set_field(
                valid.clone(),
                "subject",
                json!({
                    "kind": "skill",
                    "ref": a_ref(),
                    "outcome_digest": format!("sha256:{}", "3".repeat(64)),
                }),
            ),
        ),
        (
            "seal summary rejected",
            set_field(
                valid.clone(),
                "seal",
                json!({
                    "outcome": "completed",
                    "summary": "closed",
                    "criteria": [],
                }),
            ),
        ),
        (
            "seal reason outside the vocabulary",
            set_field(
                valid.clone(),
                "seal",
                json!({
                    "outcome": "completed",
                    "reason": "process_closed",
                    "criteria": [],
                }),
            ),
        ),
        (
            "unsigned metadata rejected",
            set_field(valid.clone(), "metadata", json!({ "skill_name": "forged" })),
        ),
        (
            "criterion outside the runtime's vocabulary",
            set_field(
                valid.clone(),
                "seal",
                json!({
                    "outcome": "completed",
                    "criteria": [{
                        "criterion_id": "c1",
                        "status": "verified",
                        "evidence_refs": [],
                        "verification_refs": [],
                    }],
                }),
            ),
        ),
        (
            "additional property",
            set_field(valid.clone(), "bogus", json!(true)),
        ),
    ]
}

pub(super) fn operational_policy_corpus() -> Vec<(&'static str, Value)> {
    let valid = json!({
        "schema": "runx.operational_policy.v1",
        "schema_version": "runx.operational_policy.v1",
        "policy_id": "provider.intake",
        "sources": [{
            "source_id": "slack.intake",
            "provider": "slack",
            "allowed_locators": ["C123"],
            "allowed_actions": ["issue-intake"],
            "source_thread": {
                "required": true,
                "publish_mode": "reply",
                "missing_behavior": "fail_closed",
            },
        }],
        "automations": [{
            "automation_id": "local.default",
            "kind": "local",
            "state": "available",
            "allowed_actions": ["issue-intake"],
            "target_repos": ["acme/widgets"],
            "scafld_required": true,
        }],
        "owner_routes": [{
            "route_id": "default.route",
            "owners": ["alice"],
            "target_repos": ["acme/widgets"],
        }],
        "targets": [{
            "repo": "acme/widgets",
            "automation_ids": ["local.default"],
            "allowed_actions": ["issue-intake"],
            "default_owner_route": "default.route",
            "scafld_required": true,
        }],
        "dedupe": {
            "strategy": "source_digest",
            "key_fields": ["source_id"],
            "on_duplicate": "reuse",
        },
        "outcomes": {
            "observe_provider": true,
            "verification_required": true,
            "close_source_issue": "when_verified",
            "publish_final_source_thread_update": true,
        },
        "permissions": {
            "auto_merge": false,
            "mutate_target_repo": true,
            "require_human_merge_gate": true,
        },
    });
    vec![
        ("minimal valid", valid.clone()),
        ("full valid (created_at + optionals)", {
            let mut v = valid.clone();
            v["created_at"] = json!("2026-01-01T00:00:00Z");
            v["sources"][0]["minimum_confidence"] = json!(0.5);
            v["sources"][0]["adapter_policy"] = json!({
                "sentry": { "production_only": true, "unresolved_only": true },
            });
            v["owner_routes"][0]["labels"] = json!(["bug"]);
            v["owner_routes"][0]["project"] = json!("Roadmap");
            v["targets"][0]["base_branch"] = json!("main");
            v
        }),
        ("missing schema", drop_field(valid.clone(), "schema")),
        (
            "missing schema_version",
            drop_field(valid.clone(), "schema_version"),
        ),
        ("missing policy_id", drop_field(valid.clone(), "policy_id")),
        ("missing dedupe", drop_field(valid.clone(), "dedupe")),
        (
            "empty policy_id rejected",
            set_field(valid.clone(), "policy_id", json!("")),
        ),
        (
            "wrong schema const",
            set_field(valid.clone(), "schema", json!("runx.other.v1")),
        ),
        (
            "unknown dedupe strategy",
            set_field(
                valid.clone(),
                "dedupe",
                json!({
                    "strategy": "magic",
                    "key_fields": ["source_id"],
                    "on_duplicate": "reuse",
                }),
            ),
        ),
        (
            "malformed created_at",
            set_field(valid.clone(), "created_at", json!("nope")),
        ),
        (
            "additional property",
            set_field(valid.clone(), "bogus", json!(true)),
        ),
    ]
}

fn authority_term() -> Value {
    json!({
        "term_id": "term_1",
        "principal_ref": a_ref(),
        "resource_ref": a_ref(),
        "verbs": ["read", "write"],
        "bounds": {},
        "issued_by_ref": a_ref(),
    })
}

pub(super) fn orchestrator_execution_context_corpus() -> Vec<(&'static str, Value)> {
    vec![
        ("caller origin", json!({ "caller": "runx-cli" })),
        (
            "full binding",
            json!({
                "workflow": "workflow:demo",
                "platform": "n8n",
                "event_id": "evt_demo_001",
                "idempotency_key": "evt_demo_001",
                "handoff_scope": "orchestrator.n8n.workflow.invoke",
                "handoff_audience": "n8n:workflow:demo",
                "environment": "local",
            }),
        ),
        (
            "provider extension",
            json!({ "principal": "operator:1", "trace_id": 42 }),
        ),
        ("invalid known field type", json!({ "caller": 42 })),
    ]
}

pub(super) fn orchestrator_handoff_context_corpus() -> Vec<(&'static str, Value)> {
    let valid = json!({
        "status": "ready",
        "platform": "n8n",
        "event_id": "evt_demo_001",
        "idempotency": { "key": "evt_demo_001", "receiver_should_dedupe": true },
        "handoff": {
            "scope": "orchestrator.n8n.workflow.invoke",
            "audience": "n8n:workflow:demo",
            "source": "runx",
        },
        "delivery": {
            "event_id": "evt_demo_001",
            "handoff_scope": "orchestrator.n8n.workflow.invoke",
            "handoff_audience": "n8n:workflow:demo",
            "execution_context": { "caller": "runx-cli", "platform": "n8n" },
            "payload": { "hello": "workflow" },
            "source": "runx",
            "idempotency_key": "evt_demo_001",
        },
        "receiver_validation": {
            "require_scope": "orchestrator.n8n.workflow.invoke",
            "require_audience": "n8n:workflow:demo",
            "require_event_id": "evt_demo_001",
            "reject_duplicate_event_id": true,
        },
        "receipt_expectations": {
            "context_artifact": "handoff_context",
            "outbound_effect_must_be_receipted": true,
            "receiver_response_must_be_captured": true,
            "delivered_credential_material_absent": true,
        },
    });
    vec![
        ("valid preflight", valid.clone()),
        ("missing delivery", drop_field(valid.clone(), "delivery")),
        (
            "invalid delivery payload source type",
            set_field(valid.clone(), "delivery", json!({ "source": 42 })),
        ),
        (
            "additional property",
            set_field(valid, "credential", json!("secret")),
        ),
    ]
}

pub(super) fn authority_term_corpus() -> Vec<(&'static str, Value)> {
    let valid = authority_term();
    vec![
        ("minimal valid", valid.clone()),
        ("missing term_id", drop_field(valid.clone(), "term_id")),
        (
            "empty term_id rejected",
            set_field(valid.clone(), "term_id", json!("")),
        ),
        (
            "a resource family, which 0.12 dropped",
            set_field(valid.clone(), "resource_family", json!("connector")),
        ),
        (
            "additional property",
            set_field(valid, "authority_ref", json!("authority:payment:test")),
        ),
    ]
}

pub(super) fn authority_subset_proof_corpus() -> Vec<(&'static str, Value)> {
    let valid = json!({
        "parent_authority_ref": a_ref(),
        "comparison_algorithm": "runx.subset.v1",
        "result": "subset",
        "compared_terms": [
            { "child_term_id": "c1", "parent_term_id": "p1", "relation": "subset" },
        ],
        "checked_at": "2026-01-01T00:00:00Z",
    });
    vec![
        ("minimal valid", valid.clone()),
        (
            "with proof_ref",
            set_field(valid.clone(), "proof_ref", a_ref()),
        ),
        (
            "missing comparison_algorithm",
            drop_field(valid.clone(), "comparison_algorithm"),
        ),
        ("missing result", drop_field(valid.clone(), "result")),
        (
            "missing checked_at",
            drop_field(valid.clone(), "checked_at"),
        ),
        (
            "empty comparison_algorithm",
            set_field(valid.clone(), "comparison_algorithm", json!("")),
        ),
        (
            "unknown result value",
            set_field(valid.clone(), "result", json!("superset")),
        ),
        (
            "comparison empty child_term_id",
            set_field(
                valid.clone(),
                "compared_terms",
                json!([{ "child_term_id": "", "parent_term_id": "p1", "relation": "subset" }]),
            ),
        ),
        (
            "comparison unknown relation",
            set_field(
                valid.clone(),
                "compared_terms",
                json!([{ "child_term_id": "c1", "parent_term_id": "p1", "relation": "disjoint" }]),
            ),
        ),
        (
            "malformed checked_at",
            set_field(valid.clone(), "checked_at", json!("nope")),
        ),
        (
            "additional property",
            set_field(valid.clone(), "bogus", json!(true)),
        ),
    ]
}

fn drop_field(mut value: Value, field: &str) -> Value {
    remove_field(&mut value, field);
    value
}

fn remove_field(value: &mut Value, field: &str) {
    if let Some(object) = value.as_object_mut() {
        object.shift_remove(field);
    }
}

pub(super) fn set_field(mut value: Value, field: &str, replacement: Value) -> Value {
    value[field] = replacement;
    value
}

pub(super) fn question_corpus() -> Vec<(&'static str, Value)> {
    let valid = json!({ "id": "q1", "prompt": "What?", "required": true, "type": "string" });
    vec![
        ("minimal valid", valid.clone()),
        (
            "full valid",
            set_field(valid.clone(), "description", json!("a hint")),
        ),
        ("missing id", drop_field(valid.clone(), "id")),
        ("missing prompt", drop_field(valid.clone(), "prompt")),
        ("missing type", drop_field(valid.clone(), "type")),
        ("empty id", set_field(valid.clone(), "id", json!(""))),
        (
            "empty prompt",
            set_field(valid.clone(), "prompt", json!("")),
        ),
        ("empty type", set_field(valid.clone(), "type", json!(""))),
        (
            "required as string",
            set_field(valid.clone(), "required", json!("yes")),
        ),
        (
            "additional property",
            set_field(valid.clone(), "bogus", json!(true)),
        ),
    ]
}

pub(super) fn approval_gate_corpus() -> Vec<(&'static str, Value)> {
    let valid = json!({ "id": "g1", "reason": "needs approval" });
    vec![
        ("minimal valid", valid.clone()),
        ("full valid", {
            let mut v = valid.clone();
            v["type"] = json!("filesystem_write");
            v["summary"] = json!({ "k": 1 });
            v
        }),
        ("missing id", drop_field(valid.clone(), "id")),
        ("missing reason", drop_field(valid.clone(), "reason")),
        ("empty id", set_field(valid.clone(), "id", json!(""))),
        (
            "empty reason",
            set_field(valid.clone(), "reason", json!("")),
        ),
        (
            "summary as array",
            set_field(valid.clone(), "summary", json!([1, 2])),
        ),
        (
            "additional property",
            set_field(valid.clone(), "bogus", json!(true)),
        ),
    ]
}

pub(super) fn resolution_response_corpus() -> Vec<(&'static str, Value)> {
    let person =
        json!({ "kind": "person", "id": "person_1", "client": "terminal", "proof": "local_user" });
    let valid = json!({ "by": person, "payload": { "answer": "yes" } });
    vec![
        ("valid person", valid.clone()),
        (
            "valid agent",
            set_field(
                valid.clone(),
                "by",
                json!({ "kind": "agent", "client": "mcp", "proof": "none" }),
            ),
        ),
        (
            "valid runx",
            set_field(valid.clone(), "by", json!({ "kind": "runx" })),
        ),
        (
            "payload as string accepted",
            set_field(valid.clone(), "payload", json!("text")),
        ),
        (
            "payload as null accepted",
            set_field(valid.clone(), "payload", json!(null)),
        ),
        ("missing by", drop_field(valid.clone(), "by")),
        ("missing payload", drop_field(valid.clone(), "payload")),
        (
            "unknown kind",
            set_field(valid.clone(), "by", json!({ "kind": "robot" })),
        ),
        (
            "a person without a client",
            set_field(
                valid.clone(),
                "by",
                json!({ "kind": "person", "id": "person_1", "proof": "local_user" }),
            ),
        ),
        (
            "unknown proof",
            set_field(
                valid.clone(),
                "by",
                json!({ "kind": "agent", "client": "mcp", "proof": "trust_me" }),
            ),
        ),
        (
            "additional property",
            set_field(valid.clone(), "bogus", json!(true)),
        ),
    ]
}

pub(super) fn turn_invocation_corpus() -> Vec<(&'static str, Value)> {
    let valid = json!({
        "id": "inv_1",
        "task": "draft",
        "envelope": agent_context_envelope(),
        "allowance": {},
    });
    vec![
        ("valid invocation", valid.clone()),
        (
            "valid turn allowance",
            set_field(
                valid.clone(),
                "allowance",
                json!({
                    "operations": [{"requirement": "github", "operation": "issue.read"}],
                    "tools": ["fs.read"],
                    "skills": ["./triage"],
                    "asks": true,
                }),
            ),
        ),
        (
            "allowance asks not a boolean",
            set_field(valid.clone(), "allowance", json!({"asks": "yes"})),
        ),
        ("missing allowance", drop_field(valid.clone(), "allowance")),
        (
            "allowance empty tool",
            set_field(valid.clone(), "allowance", json!({"tools": [""]})),
        ),
        (
            "allowance operation without requirement",
            set_field(
                valid.clone(),
                "allowance",
                json!({"operations": [{"operation": "issue.read"}]}),
            ),
        ),
        ("missing id", drop_field(valid.clone(), "id")),
        ("empty id", set_field(valid.clone(), "id", json!(""))),
        ("empty task", set_field(valid.clone(), "task", json!(""))),
        ("missing envelope", drop_field(valid.clone(), "envelope")),
        (
            "invalid envelope",
            set_field(
                valid.clone(),
                "envelope",
                drop_field(agent_context_envelope(), "trust_boundary"),
            ),
        ),
        (
            "additional property",
            set_field(valid.clone(), "bogus", json!(true)),
        ),
    ]
}

fn agent_context_envelope() -> Value {
    json!({
        "run_id": "run_1",
        "skill": "demo",
        "instructions_digest": "sha256:5fe4c181ed14ea09fbb32d86087a29f22a9dd0c35c5fc7c5bc7f6a4270d719ef",
        "instructions": "do the thing",
        "inputs": {},
        "requirements": {
            "execution_boundary": { "kind": "remote_provider" },
        },
        "current_context": [],
        "historical_context": [],
        "provenance": [],
        "trust_boundary": "trusted",
    })
}

/// An act's envelope as its turn's agent reads it: its brief, with none of
/// what runx keeps for itself.
fn turn_view_envelope() -> Value {
    json!({
        "skill": "demo",
        "instructions": "do the thing",
        "inputs": {},
        "current_context": [],
        "historical_context": [],
    })
}

fn turn_invocation() -> Value {
    json!({
        "id": "answer",
        "task": "answer",
        "envelope": agent_context_envelope(),
        "allowance": { "tools": ["data.digest"], "asks": true },
    })
}

fn turn_call() -> Value {
    json!({
        "index": 0,
        "target": { "kind": "tool", "tool": "data.digest" },
        "input_digest": "sha256:input",
        "outcome": {
            "status": "completed",
            "output": { "digest": "sha256:abc" },
            "receipt_id": "rx_call",
        },
    })
}

/// A call as its agent reads it: its receipt, and no input digest.
fn turn_call_view() -> Value {
    json!({
        "index": 0,
        "target": { "kind": "tool", "tool": "data.digest" },
        "outcome": {
            "status": "completed",
            "output": { "digest": "sha256:abc" },
            "receipt_id": "rx_call",
        },
    })
}

pub(super) fn turn_call_corpus() -> Vec<(&'static str, Value)> {
    let valid = turn_call();
    vec![
        ("valid completed tool call", valid.clone()),
        (
            "valid refused operation call",
            json!({
                "index": 1,
                "target": { "kind": "operation", "requirement": "mail", "operation": "send" },
                "input_digest": "sha256:input",
                "outcome": { "status": "refused", "reason": "not in the turn's allowance" },
            }),
        ),
        (
            "valid failed skill call without receipt",
            json!({
                "index": 2,
                "target": { "kind": "skill", "skill": "./triage" },
                "input_digest": "sha256:input",
                "outcome": { "status": "failed", "reason": "the child skill failed" },
            }),
        ),
        (
            "valid pending ask",
            json!({
                "index": 3,
                "target": { "kind": "ask" },
                "input_digest": "sha256:input",
                "outcome": {
                    "status": "pending",
                    "waiting": [{
                        "kind": "approval",
                        "id": "answer/3",
                        "gate": { "id": "answer/3", "reason": "Send it?" },
                    }],
                },
            }),
        ),
        (
            "valid pending skill call waiting on its child's turn",
            json!({
                "index": 4,
                "target": { "kind": "skill", "skill": "./report" },
                "input_digest": "sha256:input",
                "outcome": {
                    "status": "pending",
                    "waiting": [{
                        "kind": "turn",
                        "id": "answer/4#report",
                        "invocation": turn_invocation(),
                    }],
                },
            }),
        ),
        ("missing outcome", drop_field(valid.clone(), "outcome")),
        (
            "missing input digest",
            drop_field(valid.clone(), "input_digest"),
        ),
        (
            "unknown target kind",
            set_field(valid.clone(), "target", json!({ "kind": "shell" })),
        ),
        (
            "tool target without its tool",
            set_field(valid.clone(), "target", json!({ "kind": "tool" })),
        ),
        (
            "completed without receipt",
            set_field(
                valid.clone(),
                "outcome",
                json!({ "status": "completed", "output": {} }),
            ),
        ),
        (
            "refused with empty reason",
            set_field(
                valid.clone(),
                "outcome",
                json!({ "status": "refused", "reason": "" }),
            ),
        ),
        (
            "pending without what it waits on",
            set_field(valid.clone(), "outcome", json!({ "status": "pending" })),
        ),
        (
            "additional property",
            set_field(valid.clone(), "bogus", json!(true)),
        ),
    ]
}

pub(super) fn turn_status_corpus() -> Vec<(&'static str, Value)> {
    // The status shows what the act allows only as its tools, and its
    // envelope as the turn's brief.
    let valid = json!({
        "invocation": set_field(
            drop_field(turn_invocation(), "allowance"),
            "envelope",
            turn_view_envelope(),
        ),
        "tools": [{
            "name": "data_digest",
            "description": "Digest a value.",
            "target": { "kind": "tool", "tool": "data.digest" },
            "input_schema": { "type": "object" },
        }],
        "calls": [turn_call_view()],
    });
    vec![
        ("valid status", valid.clone()),
        (
            "a call carrying runx's record",
            set_field(valid.clone(), "calls", json!([turn_call()])),
        ),
        (
            "valid status without calls",
            set_field(valid.clone(), "calls", json!([])),
        ),
        (
            "missing invocation",
            drop_field(valid.clone(), "invocation"),
        ),
        (
            "invocation repeating the act's allowance",
            set_field(valid.clone(), "invocation", turn_invocation()),
        ),
        ("missing tools", drop_field(valid.clone(), "tools")),
        ("missing calls", drop_field(valid.clone(), "calls")),
        (
            "tool without its target",
            set_field(
                valid.clone(),
                "tools",
                json!([{ "name": "data_digest", "description": "Digest a value.", "input_schema": {} }]),
            ),
        ),
        (
            "invalid call",
            set_field(valid.clone(), "calls", json!([{ "index": 0 }])),
        ),
        (
            "additional property",
            set_field(valid.clone(), "run_id", json!("rx_1")),
        ),
    ]
}

pub(super) fn resolution_request_corpus() -> Vec<(&'static str, Value)> {
    let input = json!({
        "kind": "input",
        "id": "q_1",
        "questions": [{ "id": "name", "prompt": "Name?", "required": true, "type": "string" }],
    });
    let approval = json!({
        "kind": "approval",
        "id": "ap_1",
        "gate": { "id": "g1", "reason": "needs approval" },
    });
    let turn = json!({
        "kind": "turn",
        "id": "aa_1",
        "invocation": {
            "id": "inv_1",
            "task": "draft",
            "envelope": agent_context_envelope(),
            "allowance": {},
        },
    });
    vec![
        ("valid input request", input.clone()),
        ("valid approval request", approval.clone()),
        ("valid turn request", turn.clone()),
        (
            "input missing questions",
            drop_field(input.clone(), "questions"),
        ),
        (
            "input empty id rejected",
            set_field(input.clone(), "id", json!("")),
        ),
        (
            "unknown kind rejected",
            set_field(input.clone(), "kind", json!("teleport")),
        ),
        (
            "approval empty gate reason rejected",
            set_field(
                approval.clone(),
                "gate",
                json!({ "id": "g1", "reason": "" }),
            ),
        ),
        (
            "approval missing gate",
            drop_field(approval.clone(), "gate"),
        ),
        (
            "turn missing invocation",
            drop_field(turn.clone(), "invocation"),
        ),
        (
            "input additional property rejected",
            set_field(input.clone(), "bogus", json!(true)),
        ),
        (
            "question additional property rejected",
            set_field(
                input.clone(),
                "questions",
                json!([{ "id": "name", "prompt": "Name?", "required": true, "type": "string", "bogus": 1 }]),
            ),
        ),
    ]
}

fn an_intent() -> Value {
    json!({
        "purpose": "ship the change",
        "legitimacy": "runx:authority_term:term_1",
    })
}

pub(super) fn decision_corpus() -> Vec<(&'static str, Value)> {
    let valid = json!({
        "decision_id": "dec_1",
        "choice": "continue",
        "selected_act_id": "act_1",
    });
    vec![
        ("valid", valid.clone()),
        (
            "missing selected_act_id",
            drop_field(valid.clone(), "selected_act_id"),
        ),
        (
            "empty decision_id rejected",
            set_field(valid.clone(), "decision_id", json!("")),
        ),
        (
            "empty selected_act_id rejected by minLength",
            set_field(valid.clone(), "selected_act_id", json!("")),
        ),
        (
            "removed choice variant",
            set_field(valid.clone(), "choice", json!("open")),
        ),
        (
            "removed proposed_intent field",
            set_field(valid.clone(), "proposed_intent", an_intent()),
        ),
        (
            "additional property",
            set_field(valid.clone(), "bogus", json!(true)),
        ),
    ]
}

pub(super) fn source_packet_corpus() -> Vec<(&'static str, Value)> {
    let valid = json!({
        "schema": "runx.source_packet.v1",
        "packet_id": "src_pkt_001",
        "source_ref": a_ref(),
        "signal_type": "chat_message",
        "title": "Incoming customer message",
        "observed_at": "2026-05-28T12:00:00Z",
        "redaction_status": "redacted",
    });
    let full = json!({
        "schema": "runx.source_packet.v1",
        "packet_id": "src_pkt_full",
        "source_ref": a_ref(),
        "authenticity": {
            "host_ref": a_ref(),
            "trust_level": "verified_signature",
        },
        "signal_type": "alert",
        "title": "Production alert observed",
        "observed_at": "2026-05-28T12:05:00Z",
        "body_preview": "Latency spike on /charges",
        "redaction_status": "redacted",
        "workflow_inputs": { "severity": "high", "service": "charges" },
        "adapter_payload": { "raw_id": "1234", "channel": "ops" },
        "digest": {
            "algorithm": "sha256",
            "canonicalization": "json-c14n",
            "value": "abc",
            "derived_from": [a_ref()],
        },
        "related_refs": [a_ref()],
        "extensions": { "trace": "t-1" },
    });
    vec![
        ("minimal valid", valid.clone()),
        ("full valid", full),
        ("adapter-provided signal_type", {
            let mut v = valid.clone();
            v["signal_type"] = json!("adapter_specific_event");
            v
        }),
        ("missing schema", {
            let mut v = valid.clone();
            remove_field(&mut v, "schema");
            v
        }),
        ("missing packet_id", {
            let mut v = valid.clone();
            remove_field(&mut v, "packet_id");
            v
        }),
        ("missing source_ref", {
            let mut v = valid.clone();
            remove_field(&mut v, "source_ref");
            v
        }),
        ("missing signal_type", {
            let mut v = valid.clone();
            remove_field(&mut v, "signal_type");
            v
        }),
        ("missing title", {
            let mut v = valid.clone();
            remove_field(&mut v, "title");
            v
        }),
        ("missing observed_at", {
            let mut v = valid.clone();
            remove_field(&mut v, "observed_at");
            v
        }),
        ("missing redaction_status", {
            let mut v = valid.clone();
            remove_field(&mut v, "redaction_status");
            v
        }),
        ("empty packet_id rejected", {
            let mut v = valid.clone();
            v["packet_id"] = json!("");
            v
        }),
        ("empty signal_type rejected", {
            let mut v = valid.clone();
            v["signal_type"] = json!("");
            v
        }),
        ("empty title rejected", {
            let mut v = valid.clone();
            v["title"] = json!("");
            v
        }),
        ("unknown redaction_status", {
            let mut v = valid.clone();
            v["redaction_status"] = json!("not_a_status");
            v
        }),
        ("malformed observed_at", {
            let mut v = valid.clone();
            v["observed_at"] = json!("not-a-timestamp");
            v
        }),
        ("additional property", {
            let mut v = valid.clone();
            v["bogus"] = json!(true);
            v
        }),
    ]
}

fn a_ref() -> Value {
    json!({ "type": "act", "uri": "runx:act:1" })
}

pub(super) fn doctor_corpus() -> Vec<(&'static str, Value)> {
    let summary = json!({ "errors": 0, "warnings": 0, "infos": 0 });
    vec![
        (
            "minimal valid",
            json!({
                "schema": "runx.doctor.v1",
                "status": "success",
                "summary": summary,
                "diagnostics": [],
            }),
        ),
        (
            "full valid",
            json!({
                "schema": "runx.doctor.v1",
                "status": "failure",
                "summary": summary,
                "diagnostics": [{
                    "id": "d1",
                    "instance_id": "i1",
                    "severity": "warning",
                    "title": "t",
                    "message": "m",
                    "target": {},
                    "location": { "path": "p", "json_pointer": "/a" },
                    "evidence": { "e": 1 },
                    "repairs": [{
                        "id": "r1",
                        "kind": "edit_json",
                        "confidence": "high",
                        "risk": "low",
                        "path": "p",
                        "requires_human_review": false,
                    }],
                }],
            }),
        ),
        (
            "missing status",
            json!({ "schema": "runx.doctor.v1", "summary": summary, "diagnostics": [] }),
        ),
        (
            "missing summary",
            json!({ "schema": "runx.doctor.v1", "status": "success", "diagnostics": [] }),
        ),
        (
            "missing schema",
            json!({ "status": "success", "summary": summary, "diagnostics": [] }),
        ),
        (
            "unknown status variant",
            json!({
                "schema": "runx.doctor.v1",
                "status": "maybe",
                "summary": summary,
                "diagnostics": [],
            }),
        ),
        (
            "additional property",
            json!({
                "schema": "runx.doctor.v1",
                "status": "success",
                "summary": summary,
                "diagnostics": [],
                "bogus": true,
            }),
        ),
        (
            "diagnostic missing required field",
            json!({
                "schema": "runx.doctor.v1",
                "status": "failure",
                "summary": summary,
                "diagnostics": [{
                    "id": "d1",
                    "severity": "error",
                    "title": "t",
                    "message": "m",
                    "target": {},
                    "location": { "path": "p" },
                    "repairs": [],
                }],
            }),
        ),
        ("not an object", json!("nope")),
    ]
}

pub(super) fn artifact_corpus() -> Vec<(&'static str, Value)> {
    let digest = format!("sha256:{}", "a".repeat(64));
    let valid = json!({
        "schema": "runx.artifact.v1",
        "ref": format!("runx:project-artifact:{digest}"),
        "digest": digest,
        "size_bytes": 12,
        "media_type": "text/plain",
        "labels": { "sharing": "configured_model" },
    });
    vec![
        ("minimal valid", valid.clone()),
        ("full valid", {
            let mut v = valid.clone();
            v["created_at"] = json!("2026-01-01T00:00:00Z");
            v["produced_by"] = json!({
                "receipt_ref": a_ref(),
                "act": { "receipt_ref": a_ref(), "act_id": "act_1" },
            });
            v["path"] = json!("/project/.runx/artifacts/value.json");
            v["summary"] = json!("a summary");
            v["sources"] = json!([a_ref()]);
            v["labels"] = json!({ "sharing": "local_only" });
            v
        }),
        ("missing schema", {
            let mut v = valid.clone();
            remove_field(&mut v, "schema");
            v
        }),
        ("missing ref", {
            let mut v = valid.clone();
            remove_field(&mut v, "ref");
            v
        }),
        ("missing hash", {
            let mut v = valid.clone();
            remove_field(&mut v, "digest");
            v
        }),
        ("missing labels", {
            let mut v = valid.clone();
            remove_field(&mut v, "labels");
            v
        }),
        ("empty ref", {
            let mut v = valid.clone();
            v["ref"] = json!("");
            v
        }),
        ("empty media_type", {
            let mut v = valid.clone();
            v["media_type"] = json!("");
            v
        }),
        ("malformed created_at", {
            let mut v = valid.clone();
            v["created_at"] = json!("nope");
            v
        }),
        ("malformed hash value", {
            let mut v = valid.clone();
            v["digest"] = json!("sha256:");
            v
        }),
        ("unknown sharing", {
            let mut v = valid.clone();
            v["labels"] = json!({ "sharing": "anyone" });
            v
        }),
        ("removed redaction_refs", {
            let mut v = valid.clone();
            v["redaction_refs"] = json!([]);
            v
        }),
        ("removed extensions", {
            let mut v = valid.clone();
            v["extensions"] = json!({ "k": 1 });
            v
        }),
        ("additional property", {
            let mut v = valid.clone();
            v["bogus"] = json!(true);
            v
        }),
    ]
}

pub(super) fn reference_corpus() -> Vec<(&'static str, Value)> {
    vec![
        (
            "minimal valid",
            json!({ "type": "tracking_item", "uri": "runx:tracking_item:1" }),
        ),
        (
            "full valid",
            json!({
                "type": "act",
                "uri": "runx:act:1",
                "provider": "github",
                "locator": "owner/repo#1",
                "label": "an act",
                "observed_at": "2026-01-01T00:00:00.000Z",
                "proof_kind": "effect_evidence",
            }),
        ),
        (
            "a schema marker the reader refuses",
            json!({ "schema": "runx.reference.v1", "type": "act", "uri": "x" }),
        ),
        ("missing uri", json!({ "type": "act" })),
        ("missing type", json!({ "uri": "x" })),
        (
            "unknown type variant",
            json!({ "type": "not_a_type", "uri": "x" }),
        ),
        ("empty uri", json!({ "type": "act", "uri": "" })),
        (
            "malformed observed_at",
            json!({ "type": "act", "uri": "x", "observed_at": "not-a-timestamp" }),
        ),
        (
            "additional property",
            json!({ "type": "act", "uri": "x", "bogus": true }),
        ),
        (
            "bad proof_kind",
            json!({ "type": "act", "uri": "x", "proof_kind": "wire" }),
        ),
    ]
}

fn run_event() -> Value {
    json!({
        "stream": "run_1/review",
        "version": 3,
        "committed_at": "2026-10-14T00:00:01Z",
        "event": {
            "kind": "call",
            "step_id": "draft",
            "attempt": 1,
            "turn": "review#draft",
            "index": 0,
            "target": { "kind": "tool", "tool": "data.digest" },
            "input_digest": "sha256:input",
            "outcome": { "status": "claimed", "address": "review#draft/0/retry", "request_digest": "sha256:retry" },
        },
    })
}

pub(super) fn run_event_corpus() -> Vec<(&'static str, Value)> {
    let valid = run_event();
    let event = |value: Value| set_field(valid.clone(), "event", value);
    vec![
        ("valid claimed call", valid.clone()),
        (
            "valid step",
            event(
                json!({ "kind": "step", "step_id": "send", "attempt": 1, "succeeded": true, "receipt_id": "sha256:step" }),
            ),
        ),
        (
            "valid suspension on a child",
            event(
                json!({ "kind": "suspended", "step_id": "review", "attempt": 1, "hold": { "kind": "child", "run_id": "run_1/review" } }),
            ),
        ),
        (
            "valid seal",
            event(json!({ "kind": "sealed", "outcome": "superseded", "receipt_id": "sha256:run" })),
        ),
        (
            "an event never carries an output",
            event(
                json!({ "kind": "sealed", "outcome": "completed", "receipt_id": "sha256:run", "output": {} }),
            ),
        ),
        (
            "valid refused call with its reason",
            event(json!({
                "kind": "call", "step_id": "draft", "attempt": 1, "turn": "draft", "index": 0,
                "target": { "kind": "ask" }, "input_digest": "sha256:input",
                "outcome": { "status": "refused", "reason": "not allowed" },
            })),
        ),
        (
            "valid completed call with its pinned id and output artifacts",
            event(json!({
                "kind": "call", "step_id": "draft", "attempt": 1, "turn": "draft", "index": 1,
                "target": { "kind": "tool", "tool": "fs.read" }, "input_digest": "sha256:input",
                "call_id": "toolu_1",
                "outcome": {
                    "status": "completed", "succeeded": true, "receipt_id": "sha256:step",
                    "outputs": [{
                        "output": "file_read",
                        "artifact": {
                            "schema": "runx.artifact.v1",
                            "ref": "runx:project-artifact:sha256:eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
                            "digest": "sha256:eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
                            "size_bytes": 12,
                            "media_type": "application/json",
                            "path": "/project/.runx/artifacts/skill-runs/run_1/calls/draft_1-file_read-out.json",
                            "labels": { "sharing": "configured_model" },
                        },
                    }],
                },
            })),
        ),
        (
            "a refused call without its reason",
            event(json!({
                "kind": "call", "step_id": "draft", "attempt": 1, "turn": "draft", "index": 0,
                "target": { "kind": "ask" }, "input_digest": "sha256:input",
                "outcome": { "status": "refused" },
            })),
        ),
        ("unknown kind", event(json!({ "kind": "replayed" }))),
        ("missing stream", drop_field(valid.clone(), "stream")),
    ]
}

pub(super) fn run_read_corpus() -> Vec<(&'static str, Value)> {
    let valid = json!({
        "schema": "runx.run_read.v1",
        "run": {
            "run_id": "run_1",
            "skill": "reply",
            "skill_path": "skills/reply",
            "method": "reply",
            "state": "paused",
            "package_digest": "sha256:package",
            "closure_digest": "sha256:closure",
            "driver": "attached",
            "driven": false,
            "created_at": "2026-10-14T00:00:00Z",
            "updated_at": "2026-10-14T00:00:01Z",
        },
        "waiting": [{
            "address": "send.approval",
            "request_digest": "sha256:approval",
            "request": { "kind": "approval", "id": "send.approval", "gate": { "id": "send.approval", "reason": "Send it?" } },
        }],
        "events": [run_event()],
        "cursor": "eyJydW4iOiJydW5fMSJ9",
        "more": false,
    });
    vec![
        ("valid paused read", valid.clone()),
        (
            "valid sealed read",
            set_field(
                valid.clone(),
                "run",
                json!({
                    "run_id": "run_1", "skill": "reply", "skill_path": "skills/reply", "method": "reply", "state": "sealed",
                    "outcome": "completed", "receipt_id": "sha256:run",
                    "package_digest": "sha256:package", "closure_digest": "sha256:closure",
                    "driver": "managed", "driven": false,
                    "created_at": "2026-10-14T00:00:00Z", "updated_at": "2026-10-14T00:00:02Z",
                }),
            ),
        ),
        ("missing cursor", drop_field(valid.clone(), "cursor")),
        (
            "wrong schema",
            set_field(valid.clone(), "schema", json!("runx.run_read.v2")),
        ),
        (
            "a waited request without its digest",
            set_field(
                valid.clone(),
                "waiting",
                json!([{ "address": "send.approval", "request": { "kind": "approval", "id": "send.approval", "gate": { "id": "send.approval", "reason": "Send it?" } } }]),
            ),
        ),
        (
            "additional property",
            set_field(valid.clone(), "output", json!({})),
        ),
    ]
}
