use std::collections::BTreeMap;
use std::path::Path;

use runx_contracts::tools::{
    ToolCatalogSearchResult, ToolInput, ToolInspectOrigin, ToolInspectProvenance,
    ToolInspectReport, ToolInspectResult,
};
use runx_contracts::{
    JsonObject, JsonValue, PacketId, RunxListItem, RunxListItemKind, RunxListOutputPacket,
    RunxListSource, RunxListStatus, SkillCatalogEntry,
};
use runx_parser::OutputArtifacts;

use crate::effects::RuntimeEffectRegistry;
use crate::{CapabilityArtifacts, CapabilityContract};

use super::{NativeCapability, core_capabilities, definition};

pub(crate) fn artifacts(tool: &str, effects: &RuntimeEffectRegistry) -> Option<OutputArtifacts> {
    if let Some(tool) = definition(tool) {
        return artifact_contract(tool.definition().artifacts);
    }
    artifact_contract(effects.capability(tool)?.definition().artifacts)
}

/// Native tools without a packet expose the fields their typed result declares.
pub(crate) fn plain_outputs(tool: &str, effects: &RuntimeEffectRegistry) -> Option<JsonObject> {
    let contract: &dyn CapabilityContract = match definition(tool) {
        Some(tool) => tool,
        None => effects.capability(tool)?,
    };
    let schema = contract.output_schema();
    let fields = schema.get("properties")?.as_object()?;
    let required = schema.get("required").and_then(serde_json::Value::as_array);
    Some(
        fields
            .keys()
            .map(|name| {
                // The native result is already checked by its owning contract.
                // Projection only needs to know what fields can be addressed.
                let optional = !required
                    .is_some_and(|names| names.iter().any(|item| item.as_str() == Some(name)));
                (
                    name.clone(),
                    JsonValue::Object(JsonObject::from([(
                        "optional".to_owned(),
                        JsonValue::Bool(optional),
                    )])),
                )
            })
            .collect(),
    )
}

pub(crate) fn inspect(
    tool: &str,
    root: &Path,
    effects: &RuntimeEffectRegistry,
) -> Option<ToolInspectReport> {
    if let Some(tool) = definition(tool) {
        let definition = tool.definition();
        return Some(inspect_report(
            definition.id,
            definition.source,
            definition.summary,
            tool.catalog_inputs().ok()?,
            root,
        ));
    }

    let tool = effects.capability(tool)?;
    let definition = tool.definition();
    Some(inspect_report(
        definition.id,
        definition.source,
        definition.summary,
        tool.catalog_inputs().ok()?,
        root,
    ))
}

fn inspect_report(
    name: &str,
    source: &str,
    description: &str,
    inputs: BTreeMap<String, ToolInput>,
    root: &Path,
) -> ToolInspectReport {
    ToolInspectReport {
        tool: ToolInspectResult {
            name: name.to_owned(),
            description: Some(description.to_owned()),
            execution: "native".to_owned(),
            inputs,
            runtime: None,
            reference_path: format!("native:{name}"),
            skill_directory: root.to_string_lossy().into_owned(),
            provenance: ToolInspectProvenance {
                origin: ToolInspectOrigin::Native,
                source: Some(source.to_owned()),
                source_label: Some(source.to_owned()),
                namespace: name
                    .split_once('.')
                    .map(|(namespace, _)| namespace.to_owned()),
                external_name: name
                    .split_once('.')
                    .map(|(_, external_name)| external_name.to_owned()),
                catalog_id: Some(name.to_owned()),
                tool_id: Some(format!("native/{name}")),
                tags: Some(vec!["native".to_owned(), "runx".to_owned()]),
            },
        },
    }
}

pub(crate) fn search(
    query: &str,
    limit: usize,
    effects: &RuntimeEffectRegistry,
) -> Vec<ToolCatalogSearchResult> {
    let query = query.trim().to_ascii_lowercase();
    let core = core_capabilities().map(|tool| {
        let definition = tool.definition();
        search_result(definition.id, definition.source, definition.summary)
    });
    let extensions = effects.capabilities().into_iter().map(|tool| {
        let definition = tool.definition();
        search_result(definition.id, definition.source, definition.summary)
    });

    core.chain(extensions)
        .filter(|tool| query.is_empty() || searchable_tool_text(tool).contains(&query))
        .take(limit)
        .collect()
}

pub(crate) fn inventory(effects: &RuntimeEffectRegistry) -> Vec<SkillCatalogEntry> {
    list_items(effects)
        .into_iter()
        .map(|tool| {
            let description = definition(&tool.name)
                .map(|definition| definition.definition().summary)
                .or_else(|| {
                    effects
                        .capability(&tool.name)
                        .map(|capability| capability.definition().summary)
                })
                .unwrap_or("runx-native tool");
            SkillCatalogEntry {
                name: tool.name.into(),
                kind: RunxListItemKind::Tool,
                description: Some(description.into()),
                path: tool.path.into(),
                status: RunxListStatus::Ok,
                fixtures: None,
                test_cases: None,
            }
        })
        .collect()
}

pub(crate) fn list_items(effects: &RuntimeEffectRegistry) -> Vec<RunxListItem> {
    let core = core_capabilities().map(list_native_tool);
    let extensions = effects.capabilities().into_iter().map(list_capability);
    core.chain(extensions).collect()
}

fn list_native_tool(tool: &dyn NativeCapability) -> RunxListItem {
    let definition = tool.definition();
    list_item(definition.id, packets(definition.artifacts))
}

fn list_capability(tool: &dyn CapabilityContract) -> RunxListItem {
    let definition = tool.definition();
    list_item(definition.id, packets(definition.artifacts))
}

fn list_item(name: &str, packets: Option<Vec<RunxListOutputPacket>>) -> RunxListItem {
    RunxListItem {
        kind: RunxListItemKind::Tool,
        name: name.to_owned(),
        source: RunxListSource::Bundled,
        path: format!("native:{name}"),
        status: RunxListStatus::Ok,
        visibility: None,
        description: None,
        methods: None,
        diagnostics: None,
        packets,
        fixtures: None,
        test_cases: None,
        steps: None,
    }
}

fn packets(artifacts: CapabilityArtifacts) -> Option<Vec<RunxListOutputPacket>> {
    match artifacts {
        CapabilityArtifacts::None => None,
        CapabilityArtifacts::Named { output, packet }
        | CapabilityArtifacts::Wrapped { output, packet } => Some(vec![RunxListOutputPacket {
            name: output.to_owned(),
            packet: PacketId::new(packet),
        }]),
    }
}

fn search_result(name: &str, source: &str, description: &str) -> ToolCatalogSearchResult {
    ToolCatalogSearchResult {
        tool_id: format!("native/{name}"),
        name: name.to_owned(),
        summary: Some(description.to_owned()),
        source: source.to_owned(),
        source_label: source.to_owned(),
        namespace: name
            .split_once('.')
            .map_or("runx", |(namespace, _)| namespace)
            .to_owned(),
        external_name: name
            .split_once('.')
            .map_or(name, |(_, external_name)| external_name)
            .to_owned(),
        tags: vec!["native".to_owned(), "runx".to_owned()],
        catalog_id: name.to_owned(),
    }
}

fn searchable_tool_text(tool: &ToolCatalogSearchResult) -> String {
    format!(
        "{} {}",
        tool.name,
        tool.summary.as_deref().unwrap_or_default()
    )
    .to_ascii_lowercase()
}

fn artifact_contract(artifacts: CapabilityArtifacts) -> Option<OutputArtifacts> {
    match artifacts {
        CapabilityArtifacts::None => None,
        CapabilityArtifacts::Named { output, packet } => named_artifact(output, packet),
        CapabilityArtifacts::Wrapped { output, packet } => wrapped_artifact(output, packet),
    }
}

/// A field of the result kept as an artifact of its packet.
fn named_artifact(output: &str, packet: &str) -> Option<OutputArtifacts> {
    Some(OutputArtifacts {
        result_as: None,
        packets: BTreeMap::from([(output.to_owned(), PacketId::new(packet)?)]),
    })
}

/// The whole result, as the output `result_as` names, with its packet.
fn wrapped_artifact(output: &str, packet: &str) -> Option<OutputArtifacts> {
    Some(OutputArtifacts {
        result_as: Some(output.to_owned()),
        packets: BTreeMap::from([(output.to_owned(), PacketId::new(packet)?)]),
    })
}
