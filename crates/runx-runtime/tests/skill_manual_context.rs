use std::fs;

use runx_contracts::{
    ExecutionEvent, JsonValue, ResolutionRequest, canonical_stable_json, sha256_prefixed,
};
#[cfg(feature = "agent")]
use runx_runtime::adapters::agent::{AgentExecutionTelemetry, DriveError};
use runx_runtime::{Host, InvocationOutput, Runtime, RuntimeError, SkillAdapter, SkillInvocation};

#[derive(Default)]
struct RecordingHost {
    requests: Vec<ResolutionRequest>,
}

impl Host for RecordingHost {
    fn report(&mut self, _event: ExecutionEvent) -> Result<(), RuntimeError> {
        Ok(())
    }

    fn resolve(
        &mut self,
        request: ResolutionRequest,
    ) -> Result<Option<runx_contracts::ResolutionResponse>, RuntimeError> {
        self.requests.push(request);
        Ok(None)
    }

    fn log(&mut self, _message: String) -> Result<(), RuntimeError> {
        Ok(())
    }
}

struct UnusedAdapter;

impl SkillAdapter for UnusedAdapter {
    fn invoke(&self, _request: SkillInvocation) -> Result<InvocationOutput, RuntimeError> {
        Ok(InvocationOutput::runtime_failure(
            JsonValue::Null,
            runx_runtime::Failure::new(
                "runx",
                "agent context test unexpectedly invoked the adapter",
            ),
            0,
        ))
    }
}

#[cfg(feature = "agent")]
struct MisidentifiedManagedFailureHost;

#[cfg(feature = "agent")]
impl Host for MisidentifiedManagedFailureHost {
    fn report(&mut self, _event: ExecutionEvent) -> Result<(), RuntimeError> {
        Ok(())
    }

    fn resolve(
        &mut self,
        request: ResolutionRequest,
    ) -> Result<Option<runx_contracts::ResolutionResponse>, RuntimeError> {
        let request_id = match request {
            ResolutionRequest::Turn { id, .. } => id.as_str().to_owned(),
            _ => "drive".to_owned(),
        };
        Err(RuntimeError::DriveResolution {
            step_id: "referenced-agent-method".to_owned(),
            request_id,
            source: Box::new(DriveError::bounded_failure(
                runx_contracts::SealReason::DriveRoundBudgetExhausted,
                "it made every round of calls it had and never answered",
                AgentExecutionTelemetry::default(),
            )),
        })
    }

    fn log(&mut self, _message: String) -> Result<(), RuntimeError> {
        Ok(())
    }
}

#[cfg(feature = "agent")]
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "a test reads the environment it runs in, never a run's"
)]
fn workflow_execution_binds_managed_failure_to_the_owning_step()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    fs::write(
        temp.path().join("SKILL.md"),
        "---\nname: owner\ndescription: Failure identity fixture.\n---\n\n# Owner\n\n## Agent task: work\n\nDo the work.\n",
    )?;
    let workflow = crate::support::run_yaml_workflow(
        "owner",
        "minimum_runx: 0.12.0\nmethods:\n  work:\n    steps:\n      - id: owning-step\n        agent: work\n        outputs:\n          result: {type: object}\n",
    )?;
    let runtime = Runtime::new(
        UnusedAdapter,
        crate::support::fixture_runtime_options(
            std::env::vars().collect(),
            crate::support::run_in(temp.path(), "run_manual_context")?,
        )?,
    );

    let error = match runtime.run_workflow_with_host(
        temp.path(),
        workflow,
        &mut MisidentifiedManagedFailureHost,
    ) {
        Ok(_) => return Err("managed failure must propagate".into()),
        Err(error) => error,
    };

    assert!(matches!(
        error,
        RuntimeError::DriveResolution { step_id, .. } if step_id == "owning-step"
    ));
    Ok(())
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "a test reads the environment it runs in, never a run's"
)]
fn skill_manual_context_is_exact_digest_bound_and_progressive()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let adjacent_dir = temp.path().join("context/adjacent");
    fs::create_dir_all(&adjacent_dir)?;
    let root_manual = "---\nname: root-operator\ndescription: Root operating model\n---\n\n# Root operator\n\nKeep this exact line and trailing blank.\n\n## Agent task: judge\n\nJudge what the adjacent skill reports.\n\n";
    let adjacent_manual = "---\nname: adjacent\ndescription: Adjacent specialist\n---\n\n# Adjacent specialist\n\n## Agent task: operate\n\nLoad this only when invoked.\n";
    fs::write(temp.path().join("SKILL.md"), root_manual)?;
    fs::write(adjacent_dir.join("SKILL.md"), adjacent_manual)?;
    fs::write(
        adjacent_dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nvisibility: internal\nmethods:\n  operate:\n    steps:\n      - id: operate\n        agent: operate\n        outputs:\n          result: {type: object}\n",
    )?;
    let context = crate::support::run_yaml_workflow(
        "context-summary",
        "minimum_runx: 0.12.0\nmethods:\n  judge:\n    steps:\n      - id: judge\n        agent: judge\n        outputs:\n          result: {type: object}\n        context:\n          skills:\n            - ./context/adjacent\n",
    )?;
    let invoke = crate::support::run_yaml_workflow(
        "invoke-adjacent",
        "minimum_runx: 0.12.0\nmethods:\n  invoke:\n    steps:\n      - id: adjacent\n        skill: ./context/adjacent#operate\n",
    )?;
    let runtime = Runtime::new(
        UnusedAdapter,
        crate::support::fixture_runtime_options(
            std::env::vars().collect(),
            crate::support::run_in(temp.path(), "run_manual_context")?,
        )?,
    );

    let mut summary_host = RecordingHost::default();
    let result = runtime.run_workflow_with_host(temp.path(), context, &mut summary_host);
    assert!(
        matches!(
            result,
            Err(RuntimeError::ResolutionPending { ref step_id, .. }) if step_id == "judge"
        ),
        "unexpected context workflow result: {result:?}"
    );
    let summary_request = summary_host
        .requests
        .first()
        .ok_or("agent request missing")?;
    let envelope = agent_envelope(summary_request)?;
    assert_eq!(envelope.instructions.as_ref(), root_manual);
    assert_eq!(
        envelope.instructions_digest.as_ref(),
        sha256_prefixed(root_manual.as_bytes())
    );
    let adjacent_context = envelope
        .current_context
        .first()
        .ok_or("adjacent skill context missing")?;
    assert_eq!(
        adjacent_context.data.get("content_kind"),
        Some(&JsonValue::String("skill-manual".to_owned()))
    );
    assert_eq!(
        adjacent_context.data.get("manual_digest"),
        Some(&JsonValue::String(sha256_prefixed(
            adjacent_manual.as_bytes()
        )))
    );
    assert_eq!(
        adjacent_context.data.get("content"),
        Some(&JsonValue::String(adjacent_manual.to_owned()))
    );
    assert_eq!(
        adjacent_context.data.get("visibility"),
        Some(&JsonValue::String("internal".to_owned()))
    );
    let canonical = canonical_stable_json(&JsonValue::Object(adjacent_context.data.clone()))?;
    assert_eq!(
        adjacent_context.origin.digest.as_ref(),
        sha256_prefixed(canonical.as_bytes())
    );
    assert_eq!(adjacent_context.origin.size_bytes, canonical.len() as u64);
    assert!(!adjacent_context.data.contains_key("sha256"));

    let wire = serde_json::to_vec(summary_request)?;
    let resumed: ResolutionRequest = serde_json::from_slice(&wire)?;
    assert_eq!(agent_envelope(&resumed)?.instructions.as_ref(), root_manual);

    let invoking = Runtime::new(
        UnusedAdapter,
        crate::support::fixture_runtime_options(
            std::env::vars().collect(),
            crate::support::run_in(temp.path(), "run_manual_invoke")?,
        )?,
    );
    let mut invoked_host = RecordingHost::default();
    let result = invoking.run_workflow_with_host(temp.path(), invoke, &mut invoked_host);
    assert!(
        matches!(
            result,
            Err(RuntimeError::ResolutionPending { ref step_id, .. }) if step_id == "adjacent"
        ),
        "unexpected adjacent workflow result: {result:?}"
    );
    let invoked = invoked_host
        .requests
        .first()
        .ok_or("adjacent request missing")?;
    assert_eq!(
        agent_envelope(invoked)?.instructions.as_ref(),
        adjacent_manual
    );
    Ok(())
}

fn agent_envelope(
    request: &ResolutionRequest,
) -> Result<&runx_contracts::AgentContextEnvelope, Box<dyn std::error::Error>> {
    match request {
        ResolutionRequest::Turn { invocation, .. } => Ok(&invocation.envelope),
        _ => Err("expected agent resolution request".into()),
    }
}
