use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use runx_contracts::{JsonObject, PacketId};
use runx_parser::{
    SkillPackageError, ValidatedSkillPackage, ValidatedTool, validate_input_examples,
};

use super::{PacketSchemaEntry, PacketSchemas, declared_input_packet_ids};

/// Resolve each declared packet at package admission, including step outputs. All
/// downstream consumers then use the ordinary input schema path; packet
/// references do not create a parallel validator or inspection surface.
pub(crate) fn hydrate_packet_contracts(
    package: &mut ValidatedSkillPackage,
    package_root: &Path,
    retained: Option<&BTreeMap<std::path::PathBuf, PacketSchemaEntry>>,
) -> Result<BTreeMap<PacketId, PacketSchemaEntry>, SkillPackageError> {
    let packet_ids = package_packet_ids(package);
    if packet_ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let schemas = match retained {
        Some(entries) => PacketSchemas::admitted(package, package_root, entries.values()),
        None => PacketSchemas::for_validated_package(package, package_root, [], &packet_ids),
    }
    .map_err(package_error)?;

    for (profile_path, manifest) in &mut package.profiles {
        hydrate_inputs(
            &mut manifest.shared_inputs,
            &format!("{profile_path} shared_inputs"),
            &schemas,
        )?;
        for (method_name, method) in &mut manifest.methods {
            let declared_by = format!("{profile_path} method {method_name}");
            hydrate_inputs(&mut method.inputs, &declared_by, &schemas)?;
            validate_input_examples(
                &format!("methods.{method_name}.examples"),
                &method.examples,
                &method.inputs,
                &method.input_constraints,
            )
            .map_err(|source| SkillPackageError::Validation {
                path: profile_path.clone(),
                source,
            })?;
        }
    }
    for (manifest_path, package_tool) in &mut package.tools {
        hydrate_inputs(
            &mut package_tool.tool.inputs,
            &format!("tool {manifest_path}"),
            &schemas,
        )?;
    }
    // Input declarations were required above. An unresolved output
    // remains a contract error if its producing step is actually used.
    Ok(packet_ids
        .into_iter()
        .filter_map(|id| schemas.get(&id).cloned().map(|entry| (id, entry)))
        .collect())
}

pub(crate) fn hydrate_standalone_tool_input_contracts(
    tool: &mut ValidatedTool,
    manifest_path: &Path,
) -> Result<(), SkillPackageError> {
    if !inputs_use_packets(&tool.inputs) {
        return Ok(());
    }
    let tool_directory = manifest_path.parent().ok_or_else(|| {
        SkillPackageError::invalid(
            manifest_path.to_string_lossy(),
            "tool manifest has no owning directory",
        )
    })?;
    let schemas =
        PacketSchemas::for_package(tool_directory, &declared_input_packet_ids(&tool.inputs))
            .map_err(package_error)?;
    hydrate_inputs(
        &mut tool.inputs,
        &format!("tool {}", manifest_path.display()),
        &schemas,
    )
}

fn inputs_use_packets(inputs: &runx_contracts::DeclaredInputs) -> bool {
    inputs.values().any(|input| input.packet.is_some())
}

pub(crate) fn package_packet_ids(package: &ValidatedSkillPackage) -> BTreeSet<PacketId> {
    let mut packet_ids = BTreeSet::new();
    for manifest in package.profiles.values() {
        packet_ids.extend(declared_input_packet_ids(&manifest.shared_inputs));
        for method in manifest.methods.values() {
            packet_ids.extend(super::declared_method_packet_ids(method));
        }
    }
    for package_tool in package.tools.values() {
        packet_ids.extend(super::declared_tool_packet_ids(&package_tool.tool));
    }
    packet_ids
}

/// An explicit retry checks the selected method. Other methods,
/// tools and outputs need no live schema provider to read this result.
pub(crate) fn hydrate_admitted_inputs(
    package: &mut ValidatedSkillPackage,
    root: &Path,
    entries: &BTreeMap<std::path::PathBuf, PacketSchemaEntry>,
    profile: &str,
    method: &str,
) -> Result<BTreeMap<PacketId, PacketSchemaEntry>, SkillPackageError> {
    let schemas =
        PacketSchemas::admitted(package, root, entries.values()).map_err(package_error)?;
    let definition = package
        .profiles
        .get_mut(profile)
        .and_then(|p| p.methods.get_mut(method))
        .ok_or_else(|| SkillPackageError::invalid(profile, "missing admitted method"))?;
    hydrate_inputs(&mut definition.inputs, method, &schemas)?;
    Ok(declared_input_packet_ids(&definition.inputs)
        .into_iter()
        .filter_map(|id| schemas.get(&id).cloned().map(|entry| (id, entry)))
        .collect())
}

fn hydrate_inputs(
    inputs: &mut runx_contracts::DeclaredInputs,
    declared_by: &str,
    schemas: &PacketSchemas,
) -> Result<(), SkillPackageError> {
    for (name, input) in inputs {
        let Some(packet_id) = input.packet.as_ref() else {
            continue;
        };
        let entry = schemas.get(packet_id).ok_or_else(|| {
            SkillPackageError::invalid(
                declared_by,
                format!("input '{name}': {}", schemas.not_found(packet_id)),
            )
        })?;
        let schema = entry.schema.value.as_object().cloned().ok_or_else(|| {
            SkillPackageError::invalid(
                declared_by,
                format!("packet schema '{packet_id}' must be a JSON Schema object"),
            )
        })?;
        validate_packet_schema(declared_by, name, packet_id, &schema)?;
        input.schema = Some(schema);
    }
    Ok(())
}

fn validate_packet_schema(
    declared_by: &str,
    input: &str,
    packet_id: &PacketId,
    schema: &JsonObject,
) -> Result<(), SkillPackageError> {
    let schema = serde_json::to_value(schema).map_err(|source| {
        SkillPackageError::invalid(
            declared_by,
            format!(
                "input '{input}' packet schema '{packet_id}' could not be serialized: {source}"
            ),
        )
    })?;
    jsonschema::draft202012::meta::validate(&schema).map_err(|source| {
        SkillPackageError::invalid(
            declared_by,
            format!("input '{input}' packet schema '{packet_id}' is invalid: {source}"),
        )
    })
}

fn package_error(error: impl std::fmt::Display) -> SkillPackageError {
    SkillPackageError::invalid("packet schemas", error.to_string())
}
