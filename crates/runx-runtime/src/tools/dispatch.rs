use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use runx_contracts::tools::ToolInspectResult;
use runx_contracts::{JsonObject, JsonValue};
use runx_parser::OutputArtifacts;

use crate::RuntimeError;
use crate::adapter::{InvocationOutput, InvocationStatus};
use crate::adapter_pipeline::AdapterProjection;
use crate::credentials::CredentialDelivery;
use crate::effects::{EffectAdmission, RuntimeEffectRegistry};
use crate::kernel::operation::confirm::Unperformed;
use crate::observations::Observations;
use crate::tools::ToolError;

mod local;

/// The context needed to resolve and invoke one tool. Workflow steps and managed
/// agents share this exact native-or-local dispatch path.
pub(crate) struct ToolDispatchRequest<'a> {
    pub tool: Cow<'a, str>,
    pub inputs: Cow<'a, JsonObject>,
    pub resolved_inputs: Cow<'a, JsonObject>,
    pub env: &'a BTreeMap<String, String>,
    pub owner: Option<&'a crate::skill_package::AdmittedPackages>,
    pub skill_directory: &'a Path,
    pub credential_delivery: &'a CredentialDelivery,
    pub local_artifacts: &'a crate::services::LocalArtifactService,
    pub skill_name: &'a str,
    pub allow_explicit_manifest_path: bool,
    pub effect_admission: Option<&'a EffectAdmission>,
    /// How far the run's native file, git, command and authoring tools reach.
    pub reach: runx_contracts::Reach,
    pub input_paths: &'a crate::services::InputPaths,
    /// The call the tool is invoked for, when a run makes it.
    pub call: Option<&'a crate::tools::ToolCall>,
}

/// Inspect a tool through the same native and local tool roots used at
/// execution time, so a turn offers its real description and input contract.
pub(crate) fn inspect_tool(
    tool: &str,
    options: &crate::execution::engine::RuntimeOptions,
    skill_directory: &Path,
) -> Result<ToolInspectResult, RuntimeError> {
    local::inspect_tool(
        tool,
        &options.env,
        skill_directory,
        &options.effects,
        options.packages.as_ref(),
    )
}

/// What a named tool says it returns, which a tool step projects into its
/// workflow's context: the outputs a tool's manifest declares, and the
/// artifacts they keep. A native tool declares a packet or typed fields.
#[derive(Default)]
pub(crate) struct ToolResultContract {
    pub(crate) outputs: Option<JsonObject>,
    pub(crate) artifacts: Option<OutputArtifacts>,
}

/// Resolve what a tool step's tool says it returns.
pub(crate) fn resolve_tool_result(
    request: &ToolDispatchRequest<'_>,
    effects: &RuntimeEffectRegistry,
) -> Result<ToolResultContract, RuntimeError> {
    let tool = request.tool.as_ref();
    if let Some(artifacts) = crate::tools::native::artifacts(tool, effects) {
        return Ok(ToolResultContract {
            outputs: None,
            artifacts: Some(artifacts),
        });
    }
    if let Some(outputs) = crate::tools::native::plain_outputs(tool, effects) {
        return Ok(ToolResultContract {
            outputs: Some(outputs),
            artifacts: None,
        });
    }
    local::resolve_result(request, tool)
}

/// Dispatch one tool through the native registry, then the local tool
/// manifests. This is the only execution owner shared by workflow steps and
/// drive calls.
pub(crate) fn dispatch_tool(
    mut request: ToolDispatchRequest<'_>,
    effects: &RuntimeEffectRegistry,
    observed_at: &str,
    started: Instant,
) -> Result<InvocationOutput, RuntimeError> {
    let tool = request.tool.trim();
    if tool.is_empty() {
        return Ok(failure(
            crate::Failure::new("runx", "the call names no tool"),
            started,
        ));
    }
    if tool.len() != request.tool.len() {
        request.tool = Cow::Owned(tool.to_owned());
    }

    invoke_resolved_tool(&mut request, effects, observed_at, started)
}

/// Run a connector's tool package as a process from exactly `manifest`, the
/// installed copy the kernel checked: never a native or effect capability,
/// and never a tool found from the calling skill. Its receipt records that a
/// trusted host process ran it with the operation's credential.
pub(crate) fn dispatch_connector_tool(
    manifest: &Path,
    request: &ToolDispatchRequest<'_>,
    started: Instant,
) -> Result<InvocationOutput, Unperformed> {
    // This exact-manifest path reaches only ProcessToolAdapter. Its errors
    // precede launch; once launched it returns an output with a native
    // execution-boundary observation, even when supervision or parsing fails.
    local::invoke_manifest(manifest, request, started).map_err(|error| Unperformed::NotSent {
        code: "tool_not_started",
        reason: error.to_string(),
    })
}

/// Preserve the dispatch boundary when a connector tool fails. A local
/// validation failure delivered no request; a launched process may have.
pub(crate) fn connector_tool_result(output: InvocationOutput) -> Result<JsonValue, Unperformed> {
    if output.succeeded() {
        return Ok(output.value);
    }
    let reason = output
        .failure_message()
        .unwrap_or_else(|| "connector tool failed".to_owned());
    Err(if output.observations.boundary().is_some() {
        Unperformed::MaybeSent {
            code: "tool_failed",
            reason,
        }
    } else {
        Unperformed::NotSent {
            code: "tool_not_started",
            reason,
        }
    })
}

fn invoke_resolved_tool(
    request: &mut ToolDispatchRequest<'_>,
    effects: &RuntimeEffectRegistry,
    observed_at: &str,
    started: Instant,
) -> Result<InvocationOutput, RuntimeError> {
    if crate::tools::native::is_core_tool(request.tool.as_ref())
        || effects.capability(request.tool.as_ref()).is_some()
    {
        return invoke_native_tool(request, effects, observed_at, started);
    }
    Ok(match local::invoke(request, started)? {
        Some(output) => output,
        None => missing_imported_tool(request.tool.as_ref(), started),
    })
}

fn invoke_native_tool(
    request: &mut ToolDispatchRequest<'_>,
    effects: &RuntimeEffectRegistry,
    observed_at: &str,
    started: Instant,
) -> Result<InvocationOutput, RuntimeError> {
    let inputs = std::mem::replace(&mut request.inputs, Cow::Owned(JsonObject::new())).into_owned();
    let Some(invocation) =
        crate::tools::native::invoke(crate::tools::native::NativeToolInvocation {
            tool: request.tool.as_ref(),
            observed_at,
            inputs,
            env: request.env,
            skill_directory: request.skill_directory,
            credential_delivery: request.credential_delivery,
            local_artifacts: request.local_artifacts,
            effect_admission: request.effect_admission,
            effects,
            reach: request.reach,
            input_paths: request.input_paths,
            call: request.call,
        })
    else {
        return Err(RuntimeError::failed(
            request.tool.to_string(),
            "registered native capability disappeared during dispatch".to_owned(),
        ));
    };
    let mut output = match invocation.result {
        Ok(payload) => success(payload, started),
        Err(error @ RuntimeError::ProviderEffectUnknown { .. })
        | Err(error @ RuntimeError::ProviderReadbackPending { .. })
        | Err(error @ RuntimeError::EffectState { .. }) => return Err(error),
        Err(error) => failure(error.failure(), started),
    };
    if let Some(ephemeral) = invocation.ephemeral {
        output.set_ephemeral(ephemeral);
    }
    if let Some(observation) = request.credential_delivery.public_observation() {
        output.observations.record_credential(observation)?;
    }
    output.observations.boundary = Some(invocation.execution_boundary);
    Ok(output)
}

pub(crate) fn configured_tool_roots(env: &BTreeMap<String, String>) -> Vec<PathBuf> {
    env.get("RUNX_TOOL_ROOTS")
        .map(|value| {
            std::env::split_paths(value)
                .filter(|path| !path.as_os_str().is_empty())
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn workspace_root(env: &BTreeMap<String, String>, fallback: &Path) -> PathBuf {
    crate::RunxPaths::resolve(env, fallback)
        .workspace()
        .to_path_buf()
}

pub(super) fn tool_error(skill_name: &str, error: ToolError) -> RuntimeError {
    RuntimeError::failed(skill_name.to_owned(), error.to_string())
}

fn success(value: JsonValue, started: Instant) -> InvocationOutput {
    AdapterProjection::from_started(started).runtime_output(
        InvocationStatus::Success,
        value,
        None,
        Observations::default(),
    )
}

pub(super) fn failure(said: crate::Failure, started: Instant) -> InvocationOutput {
    AdapterProjection::from_started(started).failure(said, Observations::default())
}

fn missing_imported_tool(tool: &str, started: Instant) -> InvocationOutput {
    failure(
        crate::Failure::new(
            "runx",
            format!("no configured tool root holds the imported tool {tool}"),
        ),
        started,
    )
}

#[cfg(test)]
mod containment_tests;
#[cfg(test)]
mod tests;
