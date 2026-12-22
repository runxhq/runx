//! A plain skill: a `SKILL.md` with no `run.yaml` methods. It is a manual, so
//! using it is an agent's turn that reads the manual whole as its guidance
//! and does the work with its tools (`plans/0.12/contracts/turn-brief.md`).
//! Run directly, it runs as runx's own agent's turn that may change the
//! workspace, `runx/agent#write`: the agent's whole tools, every call
//! admitted against the authority its run is given, which is its bound. No
//! narrower method is chosen for it.

use std::path::{Path, PathBuf};

use runx_contracts::{CallAct, ContextEntry, JsonObject, JsonValue};
use serde_json::json;

use crate::execution::orchestrator::SkillRunRequest;

use super::{SkillRunError, invalid};

/// The bundled skill a plain skill runs as, and its method.
pub(crate) const AGENT: &str = "runx/agent";
pub(crate) const METHOD: &str = "write";

/// The one input `runx/agent#write` takes itself: what its turn may read
/// outside the workspace.
const AGENT_INPUT: &str = "paths";

/// The run `request` makes of the plain skill `loaded`: runx's agent's
/// `write`, its manual given whole as the turn's guidance, what its caller
/// gave it besides `paths` given as data, and what's asked its caller's act,
/// else its manual's own description of what it's for. A method named is
/// refused, since a manual has none.
///
/// # Errors
///
/// Refuses a method named, and says why runx's agent or the manual couldn't
/// be read.
pub(crate) fn as_agent_turn(
    request: &SkillRunRequest,
    loaded: &crate::LoadedSkillPackage,
    method: Option<&str>,
    registry: Option<&crate::registry::SignedPackage>,
) -> Result<SkillRunRequest, SkillRunError> {
    agent_turn(
        request,
        loaded,
        method,
        registry,
        &crate::time::now_iso8601(),
        || agent_directory(&request.env, &request.cwd),
    )
}

/// A manual is admitted as the bundled agent. On a repeat submission,
/// reconstruct that exact turn using its recorded time and installation.
/// No part of the submitted context chooses the agent or grants authority.
pub(super) fn recorded_turn(
    request: &SkillRunRequest,
    method: Option<&str>,
    paths: &crate::RunxPaths,
    started: &crate::execution::run_record::Started,
    record: &crate::execution::run_record::RunRecord,
    registry: Option<&crate::registry::SignedPackage>,
) -> Result<SkillRunRequest, SkillRunError> {
    if started.bundled.as_deref() != Some(AGENT) || started.method != METHOD {
        return Err(invalid("submitted path does not name the recorded skill"));
    }
    let guidance = record
        .context
        .current
        .first()
        .ok_or_else(|| invalid("this run has no recorded manual"))?;
    let loaded = crate::load_validated_skill_package(&request.skill_path)?;
    crate::identity::check_registry(&loaded, registry, &request.env).map_err(invalid)?;
    if loaded.manifest().is_some() {
        return Err(invalid("this submission does not name a manual"));
    }
    let turn = agent_turn(
        request,
        &loaded,
        method,
        registry,
        guidance.origin.created_at.as_str(),
        || super::recorded_directory(paths, started, record.sealed.is_some()),
    )?;
    let agent = crate::skill_package::kept::declaration(paths, started)?;
    let definition = agent
        .manifest()
        .and_then(|m| m.methods.get(METHOD))
        .ok_or_else(|| invalid("missing recorded agent method"))?;
    let inputs = crate::input_contract::materialize_complete_method_inputs(
        &definition.inputs,
        &definition.input_constraints,
        &turn.inputs,
    )
    .map_err(|error| error.into_runtime_error())?;
    if inputs != record.inputs
        || turn.current_context != record.context.current
        || turn.historical_context != record.context.historical
        || turn.act != started.act
    {
        return Err(invalid(
            "the submitted manual, inputs or context differ from the recorded turn",
        ));
    }
    Ok(turn)
}

fn agent_turn(
    request: &SkillRunRequest,
    loaded: &crate::LoadedSkillPackage,
    method: Option<&str>,
    registry: Option<&crate::registry::SignedPackage>,
    now: &str,
    directory: impl FnOnce() -> Result<PathBuf, SkillRunError>,
) -> Result<SkillRunRequest, SkillRunError> {
    let name = loaded.package.skill.name.as_str();
    if let Some(method) = method {
        return Err(invalid(format!(
            "skill {name} is a manual with no run.yaml methods, so it has no method {method}: run it without one, and runx's agent works it with its manual as guidance"
        )));
    }
    let guidance =
        crate::execution::skill_context::plain_skill_guidance(loaded, registry, &request.env, now)?;
    let mut inputs = JsonObject::new();
    let mut given = JsonObject::new();
    for (input, value) in &request.inputs {
        if input == AGENT_INPUT {
            inputs.insert(input.clone(), value.clone());
        } else {
            given.insert(input.clone(), value.clone());
        }
    }
    let mut current_context = vec![guidance];
    if !given.is_empty() {
        current_context.push(given_entry(name, given, now)?);
    }
    current_context.extend(request.current_context.iter().cloned());
    let act = match &request.act {
        Some(act) => act.clone(),
        None => described(name, loaded.package.skill.description.as_deref())?,
    };
    Ok(SkillRunRequest {
        current_context,
        act: Some(act),
        skill_path: directory()?,
        inputs,
        ..request.clone()
    })
}

/// The directory of runx's own agent, as this runtime bundles it.
pub(crate) fn agent_directory(
    env: &std::collections::BTreeMap<String, String>,
    cwd: &Path,
) -> Result<PathBuf, SkillRunError> {
    let paths = crate::paths::RunxPaths::resolve(env, cwd);
    crate::registry::materialize_bundled_skill(AGENT, &paths, None)
        .map_err(invalid)?
        .map(|installed| installed.destination)
        .ok_or_else(|| invalid("runx's own agent isn't bundled with this runtime"))
}

/// What's asked of a plain skill run with no act: what its manual says it's
/// for.
fn described(name: &str, description: Option<&str>) -> Result<CallAct, SkillRunError> {
    let mut purpose = match description.map(str::trim).filter(|text| !text.is_empty()) {
        Some(description) => format!("Use skill {name}: {description}"),
        None => format!("Use skill {name} as its manual says."),
    };
    let mut end = purpose.len().min(runx_contracts::CALL_ACT_TEXT_MAX);
    while !purpose.is_char_boundary(end) {
        end -= 1;
    }
    purpose.truncate(end);
    serde_json::from_value(json!({ "purpose": purpose }))
        .map_err(|error| invalid(format!("skill {name}'s purpose can't be stated: {error}")))
}

/// What a plain skill's caller gave it, which it declares no inputs for:
/// data its turn reads, never an instruction.
fn given_entry(name: &str, given: JsonObject, now: &str) -> Result<ContextEntry, SkillRunError> {
    let data = JsonValue::Object(given);
    let bytes =
        runx_contracts::to_canonical_bytes(&data).map_err(|error| invalid(error.to_string()))?;
    serde_json::from_value(json!({
        "schema": "runx.context_entry.v1",
        "type": "runx.skill.given",
        "summary": format!("What the caller gave skill {name}"),
        "data": data,
        "labels": { "purpose": "observation", "trust": "untrusted_evidence", "sharing": "configured_model" },
        "sources": [],
        "origin": {
            "artifact_id": format!("runx:skill:{name}:given"),
            "step_id": null,
            "producer": { "skill": "runx", "method": "plain-skill" },
            "created_at": now,
            "digest": runx_contracts::sha256_prefixed(&bytes),
            "size_bytes": bytes.len(),
        },
    }))
    .map_err(|error| invalid(format!("what skill {name} was given can't be written: {error}")))
}
