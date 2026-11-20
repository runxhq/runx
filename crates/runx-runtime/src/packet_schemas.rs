//! Canonical packet-schema catalog for runtime consumers.
//!
//! The parser owns document meaning. This module owns resolution, which
//! follows the id: a core packet resolves from the contracts compiled into
//! runx, and a package packet from the package its id names. That is the
//! package itself, the pinned copy a package carries of another's packet,
//! or, for a package outside any installed bundle, the owning package in the
//! workspace or added to the project. Execution, listing, and registry
//! publication consume this catalog instead of maintaining their own packet
//! registries.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use runx_contracts::PacketId;
use runx_parser::{
    OutputArtifacts, PacketSchemaError, SkillInput, SkillMethodDefinition, ValidatedPacketSchema,
    ValidatedSkillPackage, ValidatedTool, parse_packet_schema_document,
};
use thiserror::Error;

use crate::RuntimeError;
use crate::filesystem::{read_dir_sorted, read_to_string};

mod input_contracts;

pub(crate) use input_contracts::{
    hydrate_packet_input_contracts, hydrate_standalone_tool_input_contracts,
};

/// Build the exact root schema the agent's final-result tool must enforce.
/// An output with a packet refines its declared field; `result_as`'s packet
/// constrains the complete result unless that output is itself a declared field.
/// Native receipt verification independently enforces the same packet bytes.
pub(crate) fn agent_output_contract_schema(
    output: &BTreeMap<String, runx_contracts::OutputField>,
    artifacts: Option<&OutputArtifacts>,
    skill_directory: &Path,
) -> Result<runx_contracts::JsonValue, RuntimeError> {
    let mut root = runx_contracts::output_value_schema(Some(output));
    let Some(artifacts) = artifacts else {
        return Ok(root);
    };
    let named_bindings = artifacts
        .fields()
        .map(|(name, packet)| (name.clone(), packet.clone()))
        .collect::<BTreeMap<_, _>>();
    let wrapped_binding = artifacts
        .result_as
        .clone()
        .zip(artifacts.result_packet().cloned());
    if named_bindings.is_empty() && wrapped_binding.is_none() {
        return Ok(root);
    }

    let package_root = crate::skill_package::find_owning_package_root(skill_directory)
        .unwrap_or_else(|| skill_directory.to_path_buf());
    let catalog = PacketSchemaCatalog::for_package(
        &package_root,
        named_bindings
            .values()
            .chain(wrapped_binding.iter().map(|(_, packet)| packet)),
    )
    .map_err(|error| RuntimeError::failed("runx", format!("its packet schemas failed: {error}")))?;

    for (name, packet) in named_bindings {
        if !output.contains_key(&name) {
            return Err(RuntimeError::failed(
                "runx",
                format!(
                    "packet output '{name}' for '{packet}' is not declared by the agent output contract"
                ),
            ));
        }
        replace_output_property_schema(&mut root, &name, produced(&catalog, &packet)?)?;
    }
    if let Some((name, packet)) = wrapped_binding {
        let packet_schema = produced(&catalog, &packet)?;
        if output.contains_key(&name) {
            replace_output_property_schema(&mut root, &name, packet_schema)?;
        } else {
            merge_wrapped_packet_schema(&mut root, packet_schema)?;
        }
    }
    Ok(root)
}

fn merge_wrapped_packet_schema(
    root: &mut runx_contracts::JsonValue,
    packet: runx_contracts::JsonObject,
) -> Result<(), RuntimeError> {
    use runx_contracts::JsonValue;
    let JsonValue::Object(root) = root else {
        return Err(agent_packet_shape_error());
    };
    let Some(JsonValue::Object(properties)) = root.get("properties") else {
        return Err(agent_packet_shape_error());
    };
    let Some(JsonValue::Object(packet_properties)) = packet.get("properties") else {
        return Err(agent_packet_shape_error());
    };
    if packet.get("additionalProperties") == Some(&JsonValue::Bool(false))
        && let Some(name) = properties
            .keys()
            .find(|name| !packet_properties.contains_key(*name))
    {
        return Err(RuntimeError::failed(
            "runx",
            format!("wrapped packet schema does not declare agent output field '{name}'"),
        ));
    }
    if let Some(JsonValue::Array(required)) = packet.get("required") {
        for field in required {
            let Some(name) = field.as_str() else {
                return Err(agent_packet_shape_error());
            };
            if !properties.contains_key(name) {
                return Err(RuntimeError::failed(
                    "runx",
                    format!("wrapped packet requires undeclared agent output field '{name}'"),
                ));
            }
        }
    }
    // Keep the complete packet in its own schema scope. Flattening selected
    // keywords loses constraints and can rebase local references incorrectly.
    match root
        .entry("allOf".to_owned())
        .or_insert_with(|| JsonValue::Array(Vec::new()))
    {
        JsonValue::Array(constraints) => constraints.push(JsonValue::Object(packet)),
        _ => return Err(agent_packet_shape_error()),
    }
    Ok(())
}

fn intersect_output_schema(
    declared: runx_contracts::JsonValue,
    packet: runx_contracts::JsonObject,
) -> runx_contracts::JsonValue {
    use runx_contracts::{JsonObject, JsonValue};
    let mut combined = JsonObject::new();
    // A direct type remains useful to tool callers; both complete contracts
    // below enforce it independently, including any more specific constraints.
    if let Some(kind) = declared
        .as_object()
        .and_then(|schema| schema.get("type"))
        .or_else(|| packet.get("type"))
    {
        combined.insert("type".to_owned(), kind.clone());
    }
    combined.insert(
        "allOf".to_owned(),
        JsonValue::Array(vec![declared, JsonValue::Object(packet)]),
    );
    JsonValue::Object(combined)
}

fn agent_packet_shape_error() -> RuntimeError {
    RuntimeError::failed(
        "runx",
        "wrapped packet schema is not a mergeable object contract".to_owned(),
    )
}

/// The field a packet's schema carries its id in, when it carries one.
const PACKET_ID_FIELD: &str = "schema";

/// Whether a packet's schema carries its id, in [`PACKET_ID_FIELD`].
fn carries_id(schema: &runx_contracts::JsonObject) -> bool {
    matches!(
        schema.get("properties"),
        Some(runx_contracts::JsonValue::Object(properties)) if properties.contains_key(PACKET_ID_FIELD)
    )
}

/// The fields of `packet` the runtime names where a step's output becomes its
/// claim, never its producer: the packet's id, which its declaration states,
/// where its schema carries one, and a verdict's evaluator, who judged.
fn named_by_runtime(packet: &PacketId, schema: &runx_contracts::JsonObject) -> Vec<&'static str> {
    let mut named = Vec::new();
    if carries_id(schema) {
        named.push(PACKET_ID_FIELD);
    }
    if packet.as_str() == runx_contracts::VERDICT_SCHEMA {
        named.push(runx_contracts::VERDICT_EVALUATOR);
    }
    named
}

/// A packet's schema as its producer answers it, and as a step's output is
/// checked against it: the fields the runtime names aren't required of the
/// producer, and one it states that isn't the runtime's fails its step.
pub(crate) fn as_produced(
    packet: &PacketId,
    mut schema: runx_contracts::JsonObject,
) -> runx_contracts::JsonObject {
    let named = named_by_runtime(packet, &schema);
    if let Some(runx_contracts::JsonValue::Array(required)) = schema.get_mut("required") {
        required.retain(|field| !field.as_str().is_some_and(|field| named.contains(&field)));
    }
    schema
}

/// A packet's schema as a model is offered it: who judged is no choice of
/// the model's, so a verdict's evaluator isn't offered at all. Its id is its
/// declaration's, so a model may leave it out, and may state only that.
fn produced(
    catalog: &PacketSchemaCatalog,
    packet: &PacketId,
) -> Result<runx_contracts::JsonObject, RuntimeError> {
    let mut schema = as_produced(packet, packet_schema(catalog, packet)?);
    if packet.as_str() == runx_contracts::VERDICT_SCHEMA
        && let Some(runx_contracts::JsonValue::Object(properties)) = schema.get_mut("properties")
    {
        properties.remove(runx_contracts::VERDICT_EVALUATOR);
    }
    Ok(schema)
}

/// Name each packet's id in `claim`, the outputs `artifacts` keeps as
/// packets, in their envelopes, where a step's output becomes its claim:
/// runx states it from the declaration, so no producer has to. A packet
/// whose schema carries no id is left as it is, and one that states an id
/// its declaration doesn't name fails its step with why.
pub(crate) fn name_packet_ids(
    claim: &mut runx_contracts::JsonObject,
    artifacts: Option<&OutputArtifacts>,
    skill_directory: &Path,
) -> Result<(), String> {
    use runx_contracts::JsonValue;
    let Some(artifacts) = artifacts else {
        return Ok(());
    };
    let held = artifacts
        .packets
        .iter()
        .filter(|(output, _)| claim.contains_key(output.as_str()))
        .collect::<Vec<_>>();
    if held.is_empty() {
        return Ok(());
    }
    let package_root = crate::skill_package::find_owning_package_root(skill_directory)
        .unwrap_or_else(|| skill_directory.to_path_buf());
    let catalog = PacketSchemaCatalog::for_package(&package_root, held.iter().map(|(_, p)| *p))
        .map_err(|error| format!("packet schema catalog failed: {error}"))?;
    for (output, packet) in held {
        let schema = packet_schema(&catalog, packet).map_err(|error| error.to_string())?;
        if !carries_id(&schema) {
            continue;
        }
        let Some(JsonValue::Object(data)) =
            claim.get_mut(output).and_then(|envelope| match envelope {
                JsonValue::Object(envelope) => envelope.get_mut("data"),
                _ => None,
            })
        else {
            continue;
        };
        match data.get(PACKET_ID_FIELD) {
            None => {
                data.insert(
                    PACKET_ID_FIELD.to_owned(),
                    JsonValue::String(packet.as_str().to_owned()),
                );
            }
            Some(JsonValue::String(stated)) if stated == packet.as_str() => {}
            Some(stated) => {
                let stated = serde_json::to_string(stated).unwrap_or_default();
                return Err(format!(
                    "the packet it returns as {output} states {stated} as its id, and its declaration names {packet}; runx names a packet's id"
                ));
            }
        }
    }
    Ok(())
}

fn packet_schema(
    catalog: &PacketSchemaCatalog,
    packet: &PacketId,
) -> Result<runx_contracts::JsonObject, RuntimeError> {
    catalog
        .get(packet)
        .ok_or_else(|| RuntimeError::failed("runx", catalog.not_found(packet)))?
        .schema
        .value
        .as_object()
        .cloned()
        .ok_or_else(|| {
            RuntimeError::failed(
                "runx",
                format!("declared packet schema '{packet}' must be an object"),
            )
        })
}

fn replace_output_property_schema(
    root: &mut runx_contracts::JsonValue,
    name: &str,
    schema: runx_contracts::JsonObject,
) -> Result<(), RuntimeError> {
    let runx_contracts::JsonValue::Object(root) = root else {
        return Err(RuntimeError::failed(
            "runx",
            "agent output schema has no properties object".to_owned(),
        ));
    };
    let Some(runx_contracts::JsonValue::Object(properties)) = root.get_mut("properties") else {
        return Err(RuntimeError::failed(
            "runx",
            "agent output schema has no properties object".to_owned(),
        ));
    };
    let declared = properties
        .remove(name)
        .ok_or_else(agent_packet_shape_error)?;
    properties.insert(name.to_owned(), intersect_output_schema(declared, schema));
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PacketSchemaEntry {
    pub(crate) path: PathBuf,
    pub(crate) source: String,
    pub(crate) schema: ValidatedPacketSchema,
}

#[derive(Debug, Error)]
pub(crate) enum PacketSchemaCatalogError {
    #[error(transparent)]
    Runtime(#[from] RuntimeError),
    #[error(transparent)]
    Parse(#[from] PacketSchemaError),
    #[error("{0}")]
    PackageBundle(String),
    #[error("packet schema is not valid UTF-8: {path}")]
    InvalidSource { path: PathBuf },
    #[error("native packet schema {file_name} is invalid: {message}")]
    Native { file_name: String, message: String },
    #[error(
        "packet schema id '{packet_id}' resolves to conflicting documents at {existing_path} and {path}"
    )]
    Conflict {
        packet_id: PacketId,
        existing_path: PathBuf,
        path: PathBuf,
    },
}

#[derive(Clone, Default)]
pub(crate) struct PacketSchemaCatalog {
    // A package extends the shared native catalog without copying any schema bytes.
    entries: Arc<BTreeMap<PacketId, Arc<PacketSchemaEntry>>>,
    /// Where each requested id that resolved nowhere was looked for.
    searched: BTreeMap<PacketId, Vec<PathBuf>>,
}

/// The schemas runx publishes, served by their `$id` when a package packet
/// refers to one, as memory's entries refer to `runx.context_entry.v1`. Each
/// is the published document, whose own references are to the others, so a
/// reference resolves without anything fetched; any other is refused.
pub(crate) struct PublishedSchemaRetriever {
    documents: BTreeMap<String, serde_json::Value>,
}

impl PublishedSchemaRetriever {
    /// The published schemas, built once for the process.
    pub(crate) fn shared() -> Result<&'static Self, PacketSchemaCatalogError> {
        static SHARED: std::sync::OnceLock<PublishedSchemaRetriever> = std::sync::OnceLock::new();
        if let Some(retriever) = SHARED.get() {
            return Ok(retriever);
        }
        let artifacts = runx_contracts::generated_schema_artifacts();
        let published = runx_contracts::publish_schema_artifacts(&artifacts).map_err(|error| {
            PacketSchemaCatalogError::Native {
                file_name: runx_contracts::DEFINITIONS_FILE.to_owned(),
                message: error.to_string(),
            }
        })?;
        let documents = published
            .documents()
            .filter_map(|(_, document)| {
                let id = document.get("$id")?.as_str()?;
                Some((id.to_owned(), document.clone()))
            })
            .collect();
        Ok(SHARED.get_or_init(|| Self { documents }))
    }
}

impl PublishedSchemaRetriever {
    /// The published schema whose `$id` is `id`.
    pub(crate) fn document(&self, id: &str) -> Option<&serde_json::Value> {
        self.documents.get(id)
    }
}

impl jsonschema::Retrieve for &'static PublishedSchemaRetriever {
    fn retrieve(
        &self,
        uri: &jsonschema::Uri<String>,
    ) -> Result<serde_json::Value, Box<dyn std::error::Error + Send + Sync>> {
        let id = uri.as_str();
        self.documents
            .get(id.split('#').next().unwrap_or(id))
            .cloned()
            .ok_or_else(|| {
                format!("{id} is no schema runx publishes, and nothing else is fetched").into()
            })
    }
}

impl PacketSchemaCatalog {
    /// The core packets: the reusable contracts the native runx contract
    /// catalog owns. A core packet's bytes are exactly its published
    /// `schemas/` document, and no package carries a copy. What a value is
    /// validated against is that document with its references to the other
    /// published definitions expanded: the inline schema its type emits.
    pub(crate) fn native_public() -> Result<Self, PacketSchemaCatalogError> {
        // The contracts are compiled in, so the catalog is the same for the
        // whole process. Package additions copy only the index on first write.
        static NATIVE: std::sync::OnceLock<PacketSchemaCatalog> = std::sync::OnceLock::new();
        if let Some(catalog) = NATIVE.get() {
            return Ok(catalog.clone());
        }
        let catalog = Self::build_native_public()?;
        Ok(NATIVE.get_or_init(|| catalog).clone())
    }

    fn build_native_public() -> Result<Self, PacketSchemaCatalogError> {
        let mut catalog = Self::default();
        let artifacts = runx_contracts::generated_schema_artifacts();
        let published = runx_contracts::publish_schema_artifacts(&artifacts).map_err(|error| {
            PacketSchemaCatalogError::Native {
                file_name: runx_contracts::DEFINITIONS_FILE.to_owned(),
                message: error.to_string(),
            }
        })?;
        for artifact in artifacts {
            let Some(packet_id) = artifact.packet_id() else {
                continue;
            };
            let native_error = |message: String| PacketSchemaCatalogError::Native {
                file_name: artifact.file_name.to_owned(),
                message,
            };
            let source = published
                .text(artifact.file_name)
                .ok_or_else(|| native_error("is not published".to_owned()))?
                .map_err(|error| native_error(error.to_string()))?;
            let value = serde_json::from_value(artifact.schema.clone())
                .map_err(|error| native_error(error.to_string()))?;
            let digest = runx_contracts::sha256_prefixed(source.as_bytes());
            catalog.insert(PacketSchemaEntry {
                path: PathBuf::from("[runx-native-packets]").join(artifact.file_name),
                source,
                schema: ValidatedPacketSchema {
                    packet_id,
                    value,
                    digest,
                },
            })?;
        }
        Ok(catalog)
    }

    /// The packets the package at `package_root` resolves for `packet_ids`:
    /// every core packet, and each named package packet from where its id
    /// says it lives (R5).
    pub(crate) fn for_package<'a>(
        package_root: &Path,
        packet_ids: impl IntoIterator<Item = &'a PacketId>,
    ) -> Result<Self, PacketSchemaCatalogError> {
        let mut catalog = Self::native_public()?;
        catalog.resolve_all(package_root, packet_ids)?;
        Ok(catalog)
    }

    /// As [`Self::for_package`], starting from the packets the parser
    /// admitted with the package and the documents `admitted` already
    /// resolved for it, so hydration and publication resolve the same
    /// immutable bytes instead of rereading files.
    pub(crate) fn for_validated_package<'a>(
        package: &ValidatedSkillPackage,
        package_root: &Path,
        admitted: impl IntoIterator<Item = &'a PacketSchemaEntry>,
        packet_ids: impl IntoIterator<Item = &'a PacketId>,
    ) -> Result<Self, PacketSchemaCatalogError> {
        let mut catalog = Self::native_public()?;
        for entry in admitted {
            catalog.insert(entry.clone())?;
        }
        for packet in package.packets.values() {
            let path = package_root.join(&packet.path);
            let source = package
                .file_text(&packet.path)
                .ok_or_else(|| PacketSchemaCatalogError::InvalidSource { path: path.clone() })?
                .to_owned();
            catalog.insert(PacketSchemaEntry {
                path,
                source,
                schema: packet.schema.clone(),
            })?;
        }
        catalog.resolve_all(package_root, packet_ids)?;
        Ok(catalog)
    }

    fn resolve_all<'a>(
        &mut self,
        package_root: &Path,
        packet_ids: impl IntoIterator<Item = &'a PacketId>,
    ) -> Result<(), PacketSchemaCatalogError> {
        let mut lookup = None;
        for packet_id in packet_ids {
            if self.entries.contains_key(packet_id) || self.searched.contains_key(packet_id) {
                continue;
            }
            let lookup = match &lookup {
                Some(lookup) => lookup,
                None => lookup.insert(PacketLookup::for_package(package_root)?),
            };
            self.resolve(packet_id, lookup)?;
        }
        Ok(())
    }

    fn resolve(
        &mut self,
        packet_id: &PacketId,
        lookup: &PacketLookup,
    ) -> Result<(), PacketSchemaCatalogError> {
        let mut searched = Vec::new();
        for candidates in lookup.candidates(packet_id)? {
            let mut found = false;
            for path in candidates {
                let declares = if path.is_file() {
                    read_packet_schema(&path)?.filter(|entry| &entry.schema.packet_id == packet_id)
                } else {
                    None
                };
                searched.push(path);
                if let Some(entry) = declares {
                    self.insert(entry)?;
                    found = true;
                }
            }
            if found {
                return Ok(());
            }
        }
        self.searched.insert(packet_id.clone(), searched);
        Ok(())
    }

    pub(crate) fn insert(
        &mut self,
        entry: PacketSchemaEntry,
    ) -> Result<(), PacketSchemaCatalogError> {
        let packet_id = &entry.schema.packet_id;
        if let Some(existing) = self.entries.get(packet_id) {
            if existing.schema.value != entry.schema.value {
                return Err(PacketSchemaCatalogError::Conflict {
                    packet_id: packet_id.clone(),
                    existing_path: existing.path.clone(),
                    path: entry.path,
                });
            }
            return Ok(());
        }
        self.searched.remove(packet_id);
        Arc::make_mut(&mut self.entries).insert(packet_id.clone(), Arc::new(entry));
        Ok(())
    }

    pub(crate) fn get(&self, packet_id: &PacketId) -> Option<&PacketSchemaEntry> {
        self.entries.get(packet_id).map(Arc::as_ref)
    }

    /// Why a requested id is not in the catalog.
    pub(crate) fn not_found(&self, packet_id: &PacketId) -> String {
        if packet_id.is_core() {
            return format!("'{packet_id}' is not a core packet this runx carries");
        }
        let searched = self
            .searched
            .get(packet_id)
            .map(|paths| {
                paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        format!("declared packet schema '{packet_id}' was not found; searched {searched}")
    }
}

/// Where one package looks for the packets other packages own.
struct PacketLookup {
    package_root: PathBuf,
    /// Each package enclosing this one whose bytes cover it, nearest first:
    /// a stage with its own manual, composed by relative path, reads the
    /// packets the packages carrying it own.
    enclosing: Vec<PathBuf>,
    /// The workspace and project-added packages, for a package outside any
    /// installed bundle. An installed package resolves only what its bundle
    /// carries.
    owners: Option<(PathBuf, PathBuf)>,
}

impl PacketLookup {
    fn for_package(package_root: &Path) -> Result<Self, PacketSchemaCatalogError> {
        let bundled = crate::registry::package_bundle::package_bundle_root(package_root)
            .map_err(PacketSchemaCatalogError::PackageBundle)?
            .is_some();
        // The package's own workspace, never the execution workspace an
        // isolated run sets: what a packet means never depends on where the
        // package runs.
        let paths = crate::RunxPaths::resolve(&BTreeMap::new(), package_root);
        Ok(Self {
            package_root: package_root.to_path_buf(),
            enclosing: enclosing_packages(package_root),
            owners: (!bundled).then(|| (paths.skills(), paths.added_skills())),
        })
    }

    /// Candidate paths in precedence order, each group a source that settles
    /// the id when any of its paths declares it: the package's own packet
    /// and its pinned copy, then each enclosing package's own packet, nearest
    /// first, then the owning package in the workspace, as the person's own
    /// copy of `<publisher>/<package>` at `skills/<publisher>/<package>/` (as
    /// the skill resolver takes it) and then at `skills/<package>/`, then
    /// every version of the owning package added to the project.
    fn candidates(
        &self,
        packet_id: &PacketId,
    ) -> Result<Vec<Vec<PathBuf>>, PacketSchemaCatalogError> {
        let (Some((publisher, package)), Some(file_name), Some(pinned)) = (
            packet_id.owner(),
            packet_id.file_name(),
            packet_id.pinned_path(),
        ) else {
            return Ok(Vec::new());
        };
        let packets = self.package_root.join("packets");
        let mut candidates = vec![vec![packets.join(&file_name), packets.join(pinned)]];
        candidates.extend(
            self.enclosing
                .iter()
                .map(|package| vec![package.join("packets").join(&file_name)]),
        );
        if let Some((skills, added_skills)) = &self.owners {
            candidates.push(vec![
                skills
                    .join(publisher)
                    .join(package)
                    .join("packets")
                    .join(&file_name),
            ]);
            candidates.push(vec![skills.join(package).join("packets").join(&file_name)]);
            let versions = added_skills.join(publisher).join(package);
            candidates.push(
                read_dir_sorted(&versions)?
                    .into_iter()
                    .filter(|entry| entry.is_dir)
                    .map(|entry| entry.path.join("packets").join(&file_name))
                    .collect(),
            );
        }
        Ok(candidates)
    }
}

/// The packages enclosing the one at `package_root` whose bytes cover it,
/// nearest first. An ancestor with a manual is one, unless it is a catalog
/// root's manual, which wraps no package (`discover_workspace_skill_package_dirs`);
/// the walk stops where a directory between them is one a package leaves out
/// of its bytes, at a catalog root, and past a published bundle's root, which
/// owns the packages it carries and is the outermost.
fn enclosing_packages(package_root: &Path) -> Vec<PathBuf> {
    let mut enclosing = Vec::new();
    let mut directory = package_root;
    while let Some(parent) = directory.parent() {
        let left_out = directory
            .file_name()
            .and_then(|name| name.to_str())
            .is_none_or(crate::skill_package::ignored_package_entry);
        if left_out {
            break;
        }
        if parent.join("SKILL.md").is_file() {
            let catalog_root =
                parent.join("skills").is_dir() && !parent.join(runx_parser::PROFILE_FILE).is_file();
            if catalog_root {
                break;
            }
            enclosing.push(parent.to_path_buf());
            if parent
                .join(crate::registry::package_bundle::PACKAGE_BUNDLE_FILE)
                .is_file()
            {
                break;
            }
        }
        directory = parent;
    }
    enclosing
}

pub(crate) fn read_packet_schema(
    path: &Path,
) -> Result<Option<PacketSchemaEntry>, PacketSchemaCatalogError> {
    let source = read_to_string(path)?;
    packet_schema_entry(path.to_path_buf(), source)
}

/// A schema file's entry, parsed once per exact path and bytes: every output
/// check of a run reads the same packet files, and a changed file is another
/// source.
pub(crate) fn packet_schema_entry(
    path: PathBuf,
    source: String,
) -> Result<Option<PacketSchemaEntry>, PacketSchemaCatalogError> {
    use sha2::{Digest, Sha256};
    use std::sync::{Mutex, OnceLock};

    type Parsed = BTreeMap<(PathBuf, [u8; 32]), Option<PacketSchemaEntry>>;
    const RETAINED: usize = 1024;
    static PARSED: OnceLock<Mutex<Parsed>> = OnceLock::new();

    let key = (
        path.clone(),
        <[u8; 32]>::from(Sha256::digest(source.as_bytes())),
    );
    let cache = PARSED.get_or_init(Mutex::default);
    if let Some(entry) = cache.lock().ok().and_then(|cache| cache.get(&key).cloned()) {
        return Ok(entry);
    }
    let label = path.to_string_lossy().into_owned();
    let entry = parse_packet_schema_document(label, &source)?.map(|schema| PacketSchemaEntry {
        path,
        source,
        schema,
    });
    if let Ok(mut cache) = cache.lock() {
        if cache.len() >= RETAINED {
            cache.clear();
        }
        cache.insert(key, entry.clone());
    }
    Ok(entry)
}

pub(crate) fn declared_method_packet_ids(method: &SkillMethodDefinition) -> BTreeSet<PacketId> {
    let mut packet_ids = BTreeSet::new();
    extend_input_packet_ids(&method.inputs, &mut packet_ids);
    for step in &method.workflow.steps {
        extend_packet_ids(step.artifacts.as_ref(), &mut packet_ids);
    }
    packet_ids
}

pub(crate) fn declared_tool_packet_ids(tool: &ValidatedTool) -> BTreeSet<PacketId> {
    let mut packet_ids = declared_artifact_packet_ids(tool.artifacts.as_ref());
    extend_input_packet_ids(&tool.inputs, &mut packet_ids);
    packet_ids
}

pub(crate) fn declared_input_packet_ids(
    inputs: &BTreeMap<String, SkillInput>,
) -> BTreeSet<PacketId> {
    inputs
        .values()
        .filter_map(|input| input.packet.clone())
        .collect()
}

pub(crate) fn declared_artifact_packet_ids(
    artifacts: Option<&OutputArtifacts>,
) -> BTreeSet<PacketId> {
    let mut packet_ids = BTreeSet::new();
    extend_packet_ids(artifacts, &mut packet_ids);
    packet_ids
}

fn extend_packet_ids(artifacts: Option<&OutputArtifacts>, packet_ids: &mut BTreeSet<PacketId>) {
    let Some(artifacts) = artifacts else {
        return;
    };
    packet_ids.extend(artifacts.packets.values().cloned());
}

fn extend_input_packet_ids(
    inputs: &BTreeMap<String, SkillInput>,
    packet_ids: &mut BTreeSet<PacketId>,
) {
    packet_ids.extend(inputs.values().filter_map(|input| input.packet.clone()));
}

#[cfg(test)]
mod tests {
    use super::{PacketSchemaCatalog, PacketSchemaCatalogError, packet_schema_entry};
    use runx_contracts::PacketId;
    use std::fs;
    use std::path::{Path, PathBuf};

    fn packet(id: &str, shape: &str) -> Result<String, &'static str> {
        let packet_id = PacketId::new(id).ok_or("packet id")?;
        Ok(format!(
            r#"{{"$id":"{}","x-runx-packet-id":"{id}","type":"{shape}"}}"#,
            packet_id.schema_url()
        ))
    }

    fn write_skill(root: &Path, name: &str) -> Result<PathBuf, std::io::Error> {
        let package = root.join("skills").join(name);
        fs::create_dir_all(package.join("packets"))?;
        fs::write(
            package.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Test.\n---\n"),
        )?;
        Ok(package)
    }

    #[test]
    fn catalog_accepts_identical_documents_and_rejects_conflicts()
    -> Result<(), Box<dyn std::error::Error>> {
        let source = packet("acme/test.plan.v1", "object")?;
        let mut catalog = PacketSchemaCatalog::default();
        catalog.insert(
            packet_schema_entry(PathBuf::from("first.json"), source.clone())?
                .ok_or("first schema missing")?,
        )?;
        catalog.insert(
            packet_schema_entry(PathBuf::from("second.json"), source)?
                .ok_or("second schema missing")?,
        )?;

        let conflict = packet_schema_entry(
            PathBuf::from("conflict.json"),
            packet("acme/test.plan.v1", "string")?,
        )?
        .ok_or("conflicting schema missing")?;
        assert!(matches!(
            catalog.insert(conflict),
            Err(PacketSchemaCatalogError::Conflict { .. })
        ));
        Ok(())
    }

    #[test]
    fn core_packets_are_the_published_schema_bytes() -> Result<(), Box<dyn std::error::Error>> {
        let catalog = PacketSchemaCatalog::native_public()?;
        let id = PacketId::new("runx.provider.operation.v1").ok_or("id")?;
        let entry = catalog.get(&id).ok_or("core packet missing")?;
        let published = fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../schemas/provider-operation.schema.json"),
        )?;
        assert_eq!(entry.source, published);
        assert_eq!(
            entry.schema.digest,
            runx_contracts::sha256_prefixed(published.as_bytes())
        );
        Ok(())
    }

    #[test]
    fn a_package_extends_the_catalog_without_copying_core_schemas()
    -> Result<(), Box<dyn std::error::Error>> {
        let core = PacketSchemaCatalog::native_public()?;
        let mut package = PacketSchemaCatalog::native_public()?;
        let id = PacketId::new("runx.context_entry.v1").ok_or("core id")?;
        let extra = PacketId::new("acme/test.plan.v1").ok_or("package id")?;
        package.insert(
            packet_schema_entry(
                PathBuf::from("plan.json"),
                packet(extra.as_str(), "object")?,
            )?
            .ok_or("package schema missing")?,
        )?;
        assert!(core.get(&extra).is_none());
        assert!(package.get(&extra).is_some());
        assert!(std::ptr::eq(
            core.get(&id).ok_or("core schema missing")?,
            package.get(&id).ok_or("package lost the core schema")?,
        ));
        Ok(())
    }

    #[test]
    fn a_context_entry_is_a_core_packet_whose_bytes_are_published()
    -> Result<(), Box<dyn std::error::Error>> {
        let catalog = PacketSchemaCatalog::native_public()?;
        let id = PacketId::new("runx.context_entry.v1").ok_or("id")?;
        let entry = catalog
            .get(&id)
            .ok_or("runx.context_entry.v1 is no core packet")?;
        let published = fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../schemas/context-entry.schema.json"),
        )?;
        assert_eq!(entry.source, published);
        Ok(())
    }

    #[test]
    fn a_package_packet_resolves_from_the_package_its_id_names()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = tempfile::tempdir()?;
        let reader = write_skill(workspace.path(), "cold-outreach")?;
        let owner = write_skill(workspace.path(), "lead-qualify")?;
        let qualification = packet("acme/lead-qualify.qualification.v1", "object")?;
        fs::write(
            owner.join("packets/qualification.v1.schema.json"),
            &qualification,
        )?;
        // The execution workspace and any workspace build output are never
        // packet sources.
        fs::create_dir_all(workspace.path().join("dist/packets"))?;
        fs::write(
            workspace.path().join("dist/packets/stale.schema.json"),
            packet("acme/lead-qualify.stale.v1", "object")?,
        )?;

        let id = PacketId::new("acme/lead-qualify.qualification.v1").ok_or("id")?;
        let stale = PacketId::new("acme/lead-qualify.stale.v1").ok_or("id")?;
        let catalog = PacketSchemaCatalog::for_package(&reader, [&id, &stale])?;
        assert_eq!(
            catalog.get(&id).map(|entry| &entry.source),
            Some(&qualification)
        );
        assert!(catalog.get(&stale).is_none());
        assert!(catalog.not_found(&stale).contains("lead-qualify"));
        Ok(())
    }

    /// A stage with its own manual, composed by relative path, is a package
    /// of its own, and reads the packets its enclosing packages own: in the
    /// workspace and inside an installed bundle, whose bytes cover it. A
    /// packet beyond the outermost package's bytes is never read.
    #[test]
    fn a_nested_package_reads_the_packets_its_enclosing_packages_own()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = tempfile::tempdir()?;
        let id = PacketId::new("acme/nitro.provider_evidence.v1").ok_or("id")?;
        let evidence = packet("acme/nitro.provider_evidence.v1", "object")?;
        let nested = |root: &Path| -> Result<PathBuf, std::io::Error> {
            let stage = root.join("workflow/provider-operation");
            fs::create_dir_all(&stage)?;
            fs::write(
                stage.join("SKILL.md"),
                "---\nname: provider-operation\ndescription: Test.\n---\n",
            )?;
            Ok(stage)
        };

        let source = workspace.path().join("skills/nitro");
        fs::create_dir_all(source.join("packets"))?;
        fs::write(
            source.join("SKILL.md"),
            "---\nname: nitro\ndescription: Test.\n---\n",
        )?;
        fs::write(
            source.join("packets/provider_evidence.v1.schema.json"),
            &evidence,
        )?;
        let stage = nested(&source)?;
        let catalog = PacketSchemaCatalog::for_package(&stage, [&id])?;
        assert_eq!(catalog.get(&id).map(|entry| &entry.source), Some(&evidence));

        let installed = workspace.path().join(".runx/added-skills/acme/nitro/1.0.0");
        fs::create_dir_all(installed.join("packets"))?;
        fs::write(
            installed.join("SKILL.md"),
            "---\nname: nitro\ndescription: Test.\n---\n",
        )?;
        fs::write(
            installed.join("runx.package.json"),
            r#"{"schema":"runx.registry.package_bundle.v1","dependencies":[],"connectors":[]}"#,
        )?;
        fs::write(
            installed.join("packets/provider_evidence.v1.schema.json"),
            &evidence,
        )?;
        let stage = nested(&installed)?;
        let catalog = PacketSchemaCatalog::for_package(&stage, [&id])?;
        assert_eq!(catalog.get(&id).map(|entry| &entry.source), Some(&evidence));

        // Under a directory a package leaves out of its bytes, the bundle
        // above covers nothing, and a bundle reads nothing else.
        let left_out = installed.join("node_modules/vendor");
        fs::create_dir_all(&left_out)?;
        let stage = nested(&left_out)?;
        let catalog = PacketSchemaCatalog::for_package(&stage, [&id])?;
        assert!(catalog.get(&id).is_none(), "{}", catalog.not_found(&id));
        Ok(())
    }

    /// Nitrosend's layout: packages at `skills/<publisher>/<package>`, and a
    /// stage with its own manual nested in one. The stage reads the packet
    /// its enclosing package owns, and any other package in the workspace
    /// reads it from the person's own copy of `<publisher>/<package>`, where
    /// the skill resolver finds that package.
    #[test]
    fn nitrosends_nested_stage_and_its_neighbours_read_its_packets()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = tempfile::tempdir()?;
        fs::create_dir_all(workspace.path().join(".git"))?;
        let id = PacketId::new("nitrosend/nitrosend.provider_evidence.v1").ok_or("id")?;
        let evidence = packet("nitrosend/nitrosend.provider_evidence.v1", "object")?;
        let owner = workspace.path().join("skills/nitrosend/nitrosend");
        fs::create_dir_all(owner.join("packets"))?;
        fs::write(
            owner.join("SKILL.md"),
            "---\nname: nitrosend\ndescription: Test.\n---\n",
        )?;
        fs::write(
            owner.join("packets/provider_evidence.v1.schema.json"),
            &evidence,
        )?;
        let stage = owner.join("workflow/provider-operation");
        fs::create_dir_all(&stage)?;
        fs::write(
            stage.join("SKILL.md"),
            "---\nname: provider-operation\ndescription: Test.\n---\n",
        )?;
        let catalog = PacketSchemaCatalog::for_package(&stage, [&id])?;
        let found = catalog.get(&id).ok_or_else(|| catalog.not_found(&id))?;
        assert_eq!(
            found.path,
            owner.join("packets/provider_evidence.v1.schema.json")
        );

        let neighbour = workspace.path().join("skills/nitrosend/support");
        fs::create_dir_all(&neighbour)?;
        fs::write(
            neighbour.join("SKILL.md"),
            "---\nname: support\ndescription: Test.\n---\n",
        )?;
        let catalog = PacketSchemaCatalog::for_package(&neighbour, [&id])?;
        let found = catalog.get(&id).ok_or_else(|| catalog.not_found(&id))?;
        assert_eq!(
            found.path,
            owner.join("packets/provider_evidence.v1.schema.json")
        );
        Ok(())
    }

    #[test]
    fn an_installed_package_resolves_only_what_its_bundle_carries()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = tempfile::tempdir()?;
        let owner = write_skill(workspace.path(), "lead-qualify")?;
        fs::write(
            owner.join("packets/qualification.v1.schema.json"),
            packet("acme/lead-qualify.qualification.v1", "object")?,
        )?;
        let installed = workspace
            .path()
            .join(".runx/added-skills/acme/cold-outreach/1.0.0");
        fs::create_dir_all(installed.join("packets/acme/lead-qualify"))?;
        fs::write(
            installed.join("SKILL.md"),
            "---\nname: cold-outreach\ndescription: Test.\n---\n",
        )?;
        fs::write(
            installed.join("runx.package.json"),
            r#"{"schema":"runx.registry.package_bundle.v1","dependencies":[],"connectors":[]}"#,
        )?;
        let id = PacketId::new("acme/lead-qualify.qualification.v1").ok_or("id")?;

        let catalog = PacketSchemaCatalog::for_package(&installed, [&id])?;
        assert!(
            catalog.get(&id).is_none(),
            "a bundle never reads the workspace"
        );

        let pinned = packet("acme/lead-qualify.qualification.v1", "object")?;
        fs::write(
            installed.join("packets/acme/lead-qualify/qualification.v1.schema.json"),
            &pinned,
        )?;
        let catalog = PacketSchemaCatalog::for_package(&installed, [&id])?;
        assert_eq!(catalog.get(&id).map(|entry| &entry.source), Some(&pinned));
        Ok(())
    }

    /// A packet's id is its declaration's, so runx names it and no producer
    /// has to: a model is offered it but not asked for it, the claim gets it,
    /// a wrong one fails the step with why, and a packet that carries no id
    /// gets none. Who judged a verdict isn't offered at all.
    #[test]
    fn runx_names_a_packets_id_from_its_declaration() -> Result<(), Box<dyn std::error::Error>> {
        use runx_contracts::{JsonObject, JsonValue, OutputField};
        use runx_parser::OutputArtifacts;
        use std::collections::BTreeMap;

        let workspace = tempfile::tempdir()?;
        let skill = write_skill(workspace.path(), "plain")?;
        let note = PacketId::new("acme/plain.note.v1").ok_or("id")?;
        fs::write(
            skill.join("packets/note.v1.schema.json"),
            format!(
                r#"{{"$id":"{}","x-runx-packet-id":"{note}","type":"object","properties":{{"text":{{"type":"string"}}}},"additionalProperties":false}}"#,
                note.schema_url()
            ),
        )?;
        let draft = PacketId::new("runx.skill.change_draft.v1").ok_or("id")?;
        let verdict = PacketId::new("runx.verdict.v1").ok_or("id")?;
        let artifacts = OutputArtifacts {
            result_as: None,
            packets: BTreeMap::from([
                ("change_draft".to_owned(), draft.clone()),
                ("verdict".to_owned(), verdict),
                ("note".to_owned(), note),
            ]),
        };
        let object = || OutputField {
            schema: JsonObject::from([("type".to_owned(), JsonValue::String("object".to_owned()))]),
            optional: false,
            packet: None,
        };
        let output = BTreeMap::from([
            ("change_draft".to_owned(), object()),
            ("verdict".to_owned(), object()),
            ("note".to_owned(), object()),
        ]);
        let offered = serde_json::to_value(super::agent_output_contract_schema(
            &output,
            Some(&artifacts),
            &skill,
        )?)?;
        let draft_schema = &offered["properties"]["change_draft"]["allOf"][1];
        assert!(draft_schema["properties"].get("schema").is_some());
        assert!(
            !draft_schema["required"]
                .as_array()
                .ok_or("required")?
                .contains(&serde_json::json!("schema"))
        );
        let verdict_schema = &offered["properties"]["verdict"]["allOf"][1];
        assert!(verdict_schema["properties"].get("evaluator").is_none());

        let envelope = |data: serde_json::Value| -> Result<JsonValue, serde_json::Error> {
            serde_json::from_value(serde_json::json!({ "data": data }))
        };
        let mut claim = JsonObject::from([
            (
                "change_draft".to_owned(),
                envelope(serde_json::json!({"decision": "no_change"}))?,
            ),
            (
                "note".to_owned(),
                envelope(serde_json::json!({"text": "kept"}))?,
            ),
        ]);
        super::name_packet_ids(&mut claim, Some(&artifacts), &skill)?;
        let named = serde_json::to_value(&claim)?;
        assert_eq!(
            named["change_draft"]["data"]["schema"],
            "runx.skill.change_draft.v1"
        );
        assert_eq!(named["note"]["data"], serde_json::json!({"text": "kept"}));

        let mut wrong = JsonObject::from([(
            "change_draft".to_owned(),
            envelope(serde_json::json!({"schema": "runx.skill.change_draft.v2"}))?,
        )]);
        let error = super::name_packet_ids(&mut wrong, Some(&artifacts), &skill)
            .err()
            .ok_or("a wrong id is refused")?;
        assert_eq!(
            error,
            "the packet it returns as change_draft states \"runx.skill.change_draft.v2\" as its id, and its declaration names runx.skill.change_draft.v1; runx names a packet's id"
        );
        Ok(())
    }
}
