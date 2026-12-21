//! Native verification of resolved agent results.
//!
//! The model sees the schema emitted by `runx-contracts`; this module enforces
//! the same declaration before a result can become a successful runtime output.
//! The checks it ran are the runtime's observations, which the receipt sealer
//! binds into the signed act and seal.

use runx_contracts::{JsonValue, ResolutionRequest};
use runx_parser::OutputArtifacts;

use crate::RuntimeError;
use crate::observations::ContractChecks;
use crate::output_contract::output_contract_checks;

#[cfg(test)]
pub(crate) fn agent_contract_checks(
    request: &ResolutionRequest,
    payload: &JsonValue,
) -> Result<ContractChecks, RuntimeError> {
    agent_contract_checks_with_artifacts(
        request,
        payload,
        None,
        crate::packet_schemas::PacketSource::Live(std::path::Path::new(".")),
    )
}

pub(crate) fn agent_contract_checks_with_artifacts(
    request: &ResolutionRequest,
    payload: &JsonValue,
    artifacts: Option<&OutputArtifacts>,
    packets_at: crate::packet_schemas::PacketSource<'_>,
) -> Result<ContractChecks, RuntimeError> {
    let ResolutionRequest::Turn { invocation, .. } = request else {
        return Err(RuntimeError::failed(
            "runx",
            "agent result verification requires a turn request".to_owned(),
        ));
    };
    let contract_payload = agent_output_contract_payload(payload);
    let open_output = runx_contracts::DeclaredOutputs::new();
    let output = invocation.envelope.output.as_ref().unwrap_or(&open_output);
    let mut checks = output_contract_checks(
        invocation.envelope.skill.as_ref(),
        &contract_payload,
        Some(output),
        artifacts,
        packets_at,
    )?;
    checks.voice_profile_digest = invocation
        .envelope
        .voice_profile
        .as_ref()
        .map(|profile| profile.digest.as_ref().to_owned());
    Ok(checks)
}

/// State in `payload`, a turn's answer, each field its contract allows one
/// value of, which its model was never offered, where it's absent.
pub(crate) fn fill_answer(
    request: &ResolutionRequest,
    payload: &mut JsonValue,
    artifacts: Option<&OutputArtifacts>,
    packets_at: crate::packet_schemas::PacketSource<'_>,
) -> Result<(), RuntimeError> {
    let ResolutionRequest::Turn { invocation, .. } = request else {
        return Ok(());
    };
    let Some(output) = invocation.envelope.output.as_ref() else {
        return Ok(());
    };
    let full = crate::packet_schemas::agent_output_contract_schema(output, artifacts, packets_at)?;
    crate::answer_schema::fill(payload, &full);
    Ok(())
}

/// Put `payload`, a turn's answer, in the order its contract writes it: the
/// order its model was offered it in, whatever order its host sent it in. A
/// field runx states for it takes its place there too.
pub(crate) fn in_written_order(request: &ResolutionRequest, payload: &mut JsonValue) {
    let ResolutionRequest::Turn { invocation, .. } = request else {
        return;
    };
    let Some(JsonValue::Object(offered)) = invocation.envelope.output_schema.as_ref() else {
        return;
    };
    let answer = std::mem::replace(payload, JsonValue::Null);
    *payload = answer.in_schema_order(offered);
}

pub(crate) fn agent_output_contract_payload(payload: &JsonValue) -> JsonValue {
    let JsonValue::Object(fields) = payload else {
        return payload.clone();
    };
    let mut declared = fields.clone();
    // runx's own fields, its ending among them, are read by the outcome
    // parser, which checks them; none is a skill output.
    for field in runx_contracts::RESERVED_ANSWER_FIELDS {
        declared.shift_remove(field);
    }
    JsonValue::Object(declared)
}

#[cfg(test)]
mod tests {

    use runx_contracts::{
        AgentContextEnvelope, JsonObject, JsonValue, OutputField, ResolutionRequest, TurnInvocation,
    };

    use super::{agent_contract_checks, in_written_order};

    fn request() -> Result<ResolutionRequest, serde_json::Error> {
        let envelope: AgentContextEnvelope = serde_json::from_value(serde_json::json!({
            "run_id": "run_1",
            "skill": "message-send",
            "instructions": "Plan a notification",
            "instructions_digest": "sha256:d264e5fb6c699b5793b06863a0c2d1e77beb6f01e8a7263da65a3986c3836c26",
            "inputs": {},
            "requirements": {
                "execution_boundary": { "kind": "remote_provider" }
            },
            "current_context": [],
            "historical_context": [],
            "provenance": [],
            "output": { "notify_plan": { "type": "object" } },
            "trust_boundary": "test"
        }))?;
        Ok(ResolutionRequest::Turn {
            id: "req_1".into(),
            invocation: Box::new(TurnInvocation {
                id: "act_1".into(),
                task: "notify".into(),
                envelope,
                allowance: Default::default(),
                requires: Default::default(),
                context_kinds: Default::default(),
            }),
        })
    }

    /// A host may send an answer's fields in any order. runx holds it in the
    /// order its model was offered it, at every depth, with a field runx
    /// stated for it in its place.
    #[test]
    fn an_answer_is_held_in_the_order_its_model_was_offered_it()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut request = request()?;
        let ResolutionRequest::Turn { invocation, .. } = &mut request else {
            return Err("a turn".into());
        };
        invocation.envelope.output_schema = Some(serde_json::from_str(
            r#"{"type":"object","properties":{"schema":{"const":"acme.draft.v1"},"draft":{"type":"object","properties":{"title":{"type":"string"},"body":{"type":"string"}}}}}"#,
        )?);
        let mut answer: JsonValue =
            serde_json::from_str(r#"{"draft":{"body":"b","title":"t"},"schema":"acme.draft.v1"}"#)?;
        in_written_order(&request, &mut answer);
        assert_eq!(
            serde_json::to_string(&answer)?,
            r#"{"schema":"acme.draft.v1","draft":{"title":"t","body":"b"}}"#
        );
        Ok(())
    }

    #[test]
    fn an_agent_answer_is_checked_against_its_contract_digest()
    -> Result<(), Box<dyn std::error::Error>> {
        let answer = JsonValue::Object(
            [(
                "notify_plan".to_owned(),
                JsonValue::Object(JsonObject::new()),
            )]
            .into_iter()
            .collect(),
        );

        let checks = agent_contract_checks(&request()?, &answer)?;

        assert!(
            checks
                .output_contract_digest
                .is_some_and(|digest| digest.starts_with("sha256:"))
        );
        Ok(())
    }

    #[test]
    fn undeclared_agent_output_is_rejected() -> Result<(), Box<dyn std::error::Error>> {
        let answer = JsonValue::Object(
            [
                (
                    "notify_plan".to_owned(),
                    JsonValue::Object(JsonObject::new()),
                ),
                (
                    "message".to_owned(),
                    JsonValue::String("private".to_owned()),
                ),
            ]
            .into_iter()
            .collect(),
        );

        assert!(agent_contract_checks(&request()?, &answer).is_err());
        Ok(())
    }

    #[test]
    fn transport_output_envelope_is_not_guessed_as_the_declared_payload()
    -> Result<(), Box<dyn std::error::Error>> {
        let answer = JsonValue::Object(
            [(
                "output".to_owned(),
                JsonValue::Object(
                    [(
                        "notify_plan".to_owned(),
                        JsonValue::Object(JsonObject::new()),
                    )]
                    .into_iter()
                    .collect(),
                ),
            )]
            .into_iter()
            .collect(),
        );

        assert!(agent_contract_checks(&request()?, &answer).is_err());
        Ok(())
    }

    #[test]
    fn runx_s_own_answer_fields_are_not_declared_skill_outputs()
    -> Result<(), Box<dyn std::error::Error>> {
        let answer: JsonValue = serde_json::from_value(serde_json::json!({
            "notify_plan": {},
            "ending": "completed",
            "ending_reason": "planned",
            "model": "claude-haiku-4-5",
            "requirements": ["fresh_context"],
        }))?;

        assert!(agent_contract_checks(&request()?, &answer).is_ok());
        Ok(())
    }

    #[test]
    fn fixture_contract_is_the_declared_object_field() -> Result<(), Box<dyn std::error::Error>> {
        let ResolutionRequest::Turn { invocation, .. } = request()? else {
            return Err("expected a turn request".into());
        };
        assert_eq!(
            invocation.envelope.output,
            Some(
                [(
                    "notify_plan".to_owned(),
                    OutputField {
                        schema: runx_contracts::JsonObject::from([(
                            "type".to_owned(),
                            JsonValue::String("object".to_owned()),
                        )]),
                        optional: false,
                        packet: None,
                    },
                )]
                .into_iter()
                .collect()
            )
        );
        Ok(())
    }
}
