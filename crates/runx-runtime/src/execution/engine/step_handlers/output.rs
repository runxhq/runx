//! Step output projection helpers. Translate the invocation's typed claim and
//! declared run-outputs / artifact-emits into the typed step projection that
//! downstream workflow state machines and receipt sealers consume.

use runx_contracts::JsonObject;
use runx_parser::{OutputArtifacts, WorkflowStep};

use crate::RuntimeError;
use crate::adapter::InvocationOutput;
use crate::execution::output_projection::{StepOutputProjection, project_step_claim};
use crate::output_contract::{project_artifact_outputs, project_declared_output_claim};

use super::verdict::{Evaluating, name_verdicts};

/// Project a step's output from its producing method contract.
///
/// The addressable surface is sourced from the contract, never from the step
/// kind: declared `run.outputs` plus the effective artifact packets. The
/// effective artifact contract is the step's own inline `artifacts` when present,
/// otherwise `extra_artifacts` (the invoked sub-skill / tool method contract).
///
/// Every step kind's output becomes its claim here, so here runx names what
/// no producer states: each packet's id, its packets resolving from
/// `packets_at`, and each verdict's evaluator, as `evaluating` says, before
/// anything is sealed.
pub(super) fn build_step_output_projection(
    step: &WorkflowStep,
    output: &InvocationOutput,
    extra_outputs: Option<&JsonObject>,
    extra_artifacts: Option<&OutputArtifacts>,
    packets_at: crate::packet_schemas::PacketSource<'_>,
    evaluating: &Evaluating<'_>,
) -> Result<StepOutputProjection, RuntimeError> {
    // A failed invocation produced diagnostics, not its declared success
    // contract. Preserve that failure for sealing instead of replacing it with
    // a secondary "declared output was not returned" projection error.
    if !output.succeeded() {
        return Ok(project_step_claim(JsonObject::new(), None));
    }
    let declared_outputs = step.outputs.as_ref().or(extra_outputs);
    let artifacts = step.artifacts.as_ref().or(extra_artifacts);
    let mut claim =
        project_declared_output_claim(&step.id, &output.value, declared_outputs, artifacts)
            .map_err(|error| error.at_workflow_step(&step.id))?;
    crate::packet_schemas::name_packet_ids(&mut claim, artifacts, packets_at)
        .map_err(|reason| RuntimeError::step_failed(step.id.clone(), reason))?;
    name_verdicts(&mut claim, artifacts, evaluating, &step.id)?;
    Ok(project_step_claim(claim, artifacts))
}

/// Return only the step outputs declared by its method or artifact contract.
/// Effect supervisors must inspect this same addressable surface that downstream
/// workflow steps consume, never the adapter's transport-level stdout shape.
pub(super) fn contract_output_claim(projection: &StepOutputProjection) -> &JsonObject {
    &projection.outputs
}

/// Project only caller-only values that are actually present. Ephemeral output
/// is an overlay, so it never owes the complete durable output contract.
pub(super) fn build_ephemeral_step_output(
    step: &WorkflowStep,
    output: &InvocationOutput,
    extra_outputs: Option<&JsonObject>,
    extra_artifacts: Option<&OutputArtifacts>,
) -> JsonObject {
    let Some(value) = output.ephemeral.as_value() else {
        return JsonObject::new();
    };
    let fields = value.as_object();
    let declared_outputs = step.outputs.as_ref().or(extra_outputs);
    let mut projected = JsonObject::new();
    if let (Some(fields), Some(declared)) = (fields, declared_outputs) {
        for name in declared.keys() {
            if let Some(value) = fields.get(name) {
                projected.insert(name.clone(), value.clone());
            }
        }
    }
    projected.extend(project_artifact_outputs(
        value,
        step.artifacts.as_ref().or(extra_artifacts),
    ));
    projected
}

#[cfg(test)]
mod tests {
    use runx_contracts::{JsonObject, JsonValue};
    use runx_parser::WorkflowStep;

    use super::super::verdict::Evaluating;
    use super::build_step_output_projection;
    use crate::RuntimeError;
    use crate::adapter::InvocationOutput;

    #[test]
    fn failed_invocation_preserves_its_diagnostic_instead_of_enforcing_success_outputs()
    -> Result<(), Box<dyn std::error::Error>> {
        let step = declared_output_step()?;
        let output = InvocationOutput::runtime_failure(
            JsonValue::Object(JsonObject::from([(
                "provider_error".to_owned(),
                JsonValue::String("credits depleted".to_owned()),
            )])),
            crate::Failure::new("the provider", "credits depleted"),
            4,
        );

        let projection = build_step_output_projection(
            &step,
            &output,
            None,
            None,
            crate::packet_schemas::PacketSource::Live(std::path::Path::new(".")),
            &Evaluating::Child,
        )?;

        assert!(projection.outputs.is_empty());
        assert_eq!(
            output.failure_message().as_deref(),
            Some("credits depleted (the provider).")
        );
        Ok(())
    }

    #[test]
    fn successful_invocation_still_owes_every_declared_output()
    -> Result<(), Box<dyn std::error::Error>> {
        let step = declared_output_step()?;
        let output = InvocationOutput::runtime_success(JsonValue::Null, 4);

        let error = match build_step_output_projection(
            &step,
            &output,
            None,
            None,
            crate::packet_schemas::PacketSource::Live(std::path::Path::new(".")),
            &Evaluating::Child,
        ) {
            Err(error) => error,
            Ok(_) => return Err("success without the declared output did not fail".into()),
        };

        assert!(matches!(
            error,
            RuntimeError::Failed(failure)
                if failure.reason.contains("declared run output \"result\" was not returned")
        ));
        Ok(())
    }

    #[test]
    fn successful_invocation_may_omit_an_optional_declared_output()
    -> Result<(), Box<dyn std::error::Error>> {
        let workflow = crate::execution::workflow::testing::method_workflow(
            "optional-output-contract",
            r#"
minimum_runx: 0.12.0
methods:
  run:
    steps:
      - id: produce
        tool: {module: produce.mjs, export: run}
        outputs:
          result:
            type: object
            optional: true
"#,
        )?;
        let step = workflow
            .steps
            .into_iter()
            .next()
            .ok_or("validated output-contract workflow omitted its step")?;
        let output = InvocationOutput::runtime_success(JsonValue::Object(JsonObject::new()), 4);

        let projection = build_step_output_projection(
            &step,
            &output,
            None,
            None,
            crate::packet_schemas::PacketSource::Live(std::path::Path::new(".")),
            &Evaluating::Child,
        )?;

        assert!(projection.outputs.is_empty());
        Ok(())
    }

    fn declared_output_step() -> Result<WorkflowStep, Box<dyn std::error::Error>> {
        let workflow = crate::execution::workflow::testing::method_workflow(
            "output-contract",
            r#"
minimum_runx: 0.12.0
methods:
  run:
    steps:
      - id: produce
        tool: {module: produce.mjs, export: run}
        outputs:
          result: {type: object}
"#,
        )?;
        workflow
            .steps
            .into_iter()
            .next()
            .ok_or_else(|| "validated output-contract workflow omitted its step".into())
    }
}
