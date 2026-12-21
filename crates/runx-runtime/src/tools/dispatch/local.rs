use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use runx_contracts::JsonObject;
use runx_contracts::tools::ToolInspectResult;

use super::{ToolDispatchRequest, configured_tool_roots, failure, tool_error, workspace_root};
use crate::RuntimeError;
use crate::adapter::{InvocationOutput, SkillAdapter, SkillInvocation};
use crate::effects::RuntimeEffectRegistry;
use crate::tools::{ToolError, ToolInspectOptions};

pub(super) fn inspect_tool(
    tool: &str,
    env: &BTreeMap<String, String>,
    skill_directory: &Path,
    effects: &RuntimeEffectRegistry,
    owner: Option<&crate::LoadedSkillPackage>,
) -> Result<ToolInspectResult, RuntimeError> {
    crate::tools::inspect::inspect_bound_tool(
        &ToolInspectOptions {
            root: workspace_root(env, skill_directory),
            tool: tool.to_owned(),
            source: None,
            search_from_directory: skill_directory.to_path_buf(),
            tool_roots: configured_tool_roots(env),
            allow_explicit_manifest_path: false,
        },
        effects,
        owner,
    )
    .map(|report| report.tool)
    .map_err(|error| tool_error(tool, error))
}

pub(super) fn resolve_result(
    request: &ToolDispatchRequest<'_>,
    tool: &str,
) -> Result<super::ToolResultContract, RuntimeError> {
    match crate::tools::inspect::resolve_tool_document(
        &inspect_options(request, tool),
        request.owner,
    ) {
        Ok(resolution) => Ok(super::ToolResultContract {
            outputs: resolution.tool.outputs,
            artifacts: resolution.tool.artifacts,
        }),
        Err(error) if lookup_miss(&error) => Ok(super::ToolResultContract::default()),
        Err(error) => Err(tool_error(request.skill_name, error)),
    }
}

pub(super) fn invoke(
    request: &ToolDispatchRequest<'_>,
    started: Instant,
) -> Result<Option<InvocationOutput>, RuntimeError> {
    let resolution = match crate::tools::inspect::resolve_tool_document(
        &inspect_options(request, request.tool.as_ref()),
        request.owner,
    ) {
        Ok(resolution) => resolution,
        Err(error) if lookup_miss(&error) => return Ok(None),
        Err(error) => return Err(tool_error(request.skill_name, error)),
    };
    run(resolution, request, started).map(Some)
}

/// Run the tool whose manifest is exactly `manifest`.
pub(super) fn invoke_manifest(
    manifest: &Path,
    request: &ToolDispatchRequest<'_>,
    started: Instant,
) -> Result<InvocationOutput, RuntimeError> {
    let document = crate::tools::manifest::read_document(manifest)
        .map_err(|error| tool_error(request.skill_name, error))?;
    run(
        crate::tools::LocalToolResolution {
            manifest_path: manifest.to_path_buf(),
            manifest_source: document.source,
            tool: document.tool,
        },
        request,
        started,
    )
}

fn run(
    resolution: crate::tools::LocalToolResolution,
    request: &ToolDispatchRequest<'_>,
    started: Instant,
) -> Result<InvocationOutput, RuntimeError> {
    if let Some(owner) = request
        .owner
        .filter(|p| resolution.manifest_path.starts_with(&p.package_root))
    {
        owner.confirm_on_disk(request.skill_name)?;
    }
    crate::execution::prepared_skill::verify_prepared_artifact_at_use(
        request.env,
        &resolution.manifest_path,
        None,
    )?;

    let artifacts = resolution.tool.artifacts.clone();
    let declared_inputs = resolution.tool.inputs.clone();
    let environment = resolution.tool.process.environment.clone();
    let tool_directory = manifest_directory(&resolution.manifest_path, request.skill_directory);
    let inputs = match crate::input_contract::materialize_tool_inputs(
        &declared_inputs,
        request.inputs.as_ref(),
        request.resolved_inputs.as_ref(),
    ) {
        Ok(inputs) => inputs,
        Err(error) => {
            return Ok(failure(error.into_runtime_error().failure(), started));
        }
    };
    let invocation = SkillInvocation {
        reach: request.reach,
        historical_context: Vec::new(),
        skill_name: resolution.tool.name,
        step_id: None,
        executable: crate::adapter::Executable::Process(resolution.tool.process),
        outputs: None,
        environment,
        artifacts,
        inputs,
        resolved_inputs: JsonObject::new(),
        current_context: Vec::new(),
        provenance: Vec::new(),
        skill_directory: tool_directory,
        env: request.env.clone(),
        credential_delivery: request.credential_delivery.clone(),
    };
    crate::execution::skill_front::ExecutableAdapter.invoke(invocation)
}

fn inspect_options(request: &ToolDispatchRequest<'_>, tool: &str) -> ToolInspectOptions {
    ToolInspectOptions {
        root: workspace_root(request.env, request.skill_directory),
        tool: tool.to_owned(),
        source: None,
        search_from_directory: request.skill_directory.to_path_buf(),
        tool_roots: configured_tool_roots(request.env),
        allow_explicit_manifest_path: request.allow_explicit_manifest_path,
    }
}

fn lookup_miss(error: &ToolError) -> bool {
    match error {
        ToolError::NotFound(_) | ToolError::Unqualified(_) => true,
        ToolError::InvalidRequest(_) | ToolError::Io { .. } | ToolError::InvalidManifest { .. } => {
            false
        }
    }
}

fn manifest_directory(manifest_path: &Path, fallback: &Path) -> PathBuf {
    manifest_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| fallback.to_path_buf())
}
