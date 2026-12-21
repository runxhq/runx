use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use runx_contracts::{JsonObject, PacketId};
use runx_parser::{
    SkillPackageError, ValidatedSkillPackage, ValidatedTool, validate_input_examples,
};

use super::{PacketSchemaEntry, PacketSchemas, declared_input_packet_ids};

/// Resolve every packet-valued input exactly once at package admission. All
/// downstream consumers then use the ordinary input schema path; packet
/// references do not create a parallel validator or inspection surface.
pub(crate) fn hydrate_packet_input_contracts(
    package: &mut ValidatedSkillPackage,
    package_root: &Path,
    retained: Option<&BTreeMap<std::path::PathBuf, PacketSchemaEntry>>,
) -> Result<BTreeMap<PacketId, PacketSchemaEntry>, SkillPackageError> {
    if !package_uses_packet_inputs(package) {
        return Ok(BTreeMap::new());
    }

    let packet_ids = package_input_packet_ids(package);
    // Resolve the nearest enclosing owner from already verified package
    // bytes. A replacement on disk cannot shadow that owner on recovery.
    let mut admitted = Vec::new();
    if let Some(retained) = retained {
        for id in &packet_ids {
            if package.packets.contains_key(id) {
                continue;
            }
            if let Some(name) = id.file_name()
                && let Some(entry) = package_root
                    .ancestors()
                    .skip(1)
                    .filter_map(|parent| retained.get(&parent.join("packets").join(&name)))
                    .find(|entry| &entry.schema.packet_id == id)
            {
                admitted.push(entry);
            }
        }
    }
    let schemas =
        PacketSchemas::for_validated_package(package, package_root, admitted, &packet_ids)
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
    packet_ids
        .into_iter()
        .map(|packet_id| {
            let entry = schemas.get(&packet_id).cloned().ok_or_else(|| {
                SkillPackageError::invalid(
                    "packet schemas",
                    format!("admitted input packet schema '{packet_id}' disappeared"),
                )
            })?;
            Ok((packet_id, entry))
        })
        .collect()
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

fn package_uses_packet_inputs(package: &ValidatedSkillPackage) -> bool {
    package.profiles.values().any(|manifest| {
        inputs_use_packets(&manifest.shared_inputs)
            || manifest
                .methods
                .values()
                .any(|method| inputs_use_packets(&method.inputs))
    }) || package
        .tools
        .values()
        .any(|tool| inputs_use_packets(&tool.tool.inputs))
}

fn inputs_use_packets(inputs: &runx_contracts::DeclaredInputs) -> bool {
    inputs.values().any(|input| input.packet.is_some())
}

fn package_input_packet_ids(package: &ValidatedSkillPackage) -> BTreeSet<PacketId> {
    let mut packet_ids = BTreeSet::new();
    for manifest in package.profiles.values() {
        packet_ids.extend(declared_input_packet_ids(&manifest.shared_inputs));
        for method in manifest.methods.values() {
            packet_ids.extend(declared_input_packet_ids(&method.inputs));
        }
    }
    for package_tool in package.tools.values() {
        packet_ids.extend(declared_input_packet_ids(&package_tool.tool.inputs));
    }
    packet_ids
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
