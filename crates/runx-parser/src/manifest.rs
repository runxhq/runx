//! A package's `run.yaml`: its version, the oldest runtime that can run it,
//! its visibility, category and tags, the inputs its methods share, the
//! connectors only it can pin or choose, and its methods.

use std::collections::{BTreeMap, BTreeSet};

use runx_contracts::{JsonObject, JsonValue, Visibility};
use serde::{Deserialize, Serialize};

use crate::skill::{
    ConnectorRequirement, SkillMethodDefinition, bind_operation_steps, connector_requirements,
    validate_input_fields, validate_method_definition,
};
use crate::{
    ParseError, ValidationError, assert_execution_profile_yaml_subset, json_fields::JsonFieldReader,
};

const FIELDS: JsonFieldReader = JsonFieldReader::new("run.yaml");
const MANIFEST_FIELDS: &[&str] = &[
    "version",
    "minimum_runx",
    "default_method",
    "visibility",
    "category",
    "tags",
    "shared_inputs",
    "connectors",
    "methods",
];

/// The runx release version used for skill admission. The CLI release stamp
/// keeps it aligned with the runtime, including fixes shipped in patches.
pub const RUNX_VERSION: &str = "0.12.2";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RawMethodManifestIr {
    pub document: JsonObject,
    pub raw: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SkillMethodManifest {
    /// The skill's name, from its `SKILL.md`; it names every method's
    /// workflow.
    pub skill: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The oldest runx that can run the package.
    pub minimum_runx: String,
    /// The method a reference with no `#method` runs, when there's more than
    /// one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_method: Option<String>,
    /// Whether a host may offer the package to a person or an agent; an
    /// internal one runs only as part of the package that owns it. Absent
    /// where `run.yaml` doesn't say, which is public.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visibility: Option<Visibility>,
    /// The registry category it declares: a skill category of the registry
    /// taxonomy (`registry/taxonomy.json`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// The tags the registry searches it by.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// The connector operations the package's steps name, by requirement.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub connectors: BTreeMap<String, ConnectorRequirement>,
    /// Input definitions several methods take. Each method's inputs already
    /// hold the ones it names, so runtime consumers never resolve them again.
    #[serde(
        default,
        skip_serializing_if = "runx_contracts::DeclaredInputs::is_empty"
    )]
    pub shared_inputs: runx_contracts::DeclaredInputs,
    pub methods: BTreeMap<String, SkillMethodDefinition>,
    pub raw: RawMethodManifestIr,
}

impl SkillMethodManifest {
    /// Whether a host may offer it: as `run.yaml` states, else public.
    #[must_use]
    pub fn is_public(&self) -> bool {
        self.visibility
            .is_none_or(|visibility| visibility == Visibility::Public)
    }

    /// The method a reference with no `#method` runs: the package's one
    /// method, or its `default_method`.
    #[must_use]
    pub fn default_method(&self) -> Option<&SkillMethodDefinition> {
        match &self.default_method {
            Some(name) => self.methods.get(name),
            None if self.methods.len() == 1 => self.methods.values().next(),
            None => None,
        }
    }

    /// What `method` says it does, as a host is shown it: its own
    /// `description`, or `package`'s, the `SKILL.md` description, only when
    /// the package has this one method. A package with several methods tells
    /// each apart by its own words, so it never borrows the package's.
    #[must_use]
    pub fn method_description<'a>(
        &self,
        method: &'a SkillMethodDefinition,
        package: Option<&'a str>,
    ) -> Option<&'a str> {
        method
            .description
            .as_deref()
            .or_else(|| package.filter(|_| self.methods.len() == 1))
    }
}

pub fn parse_method_manifest_yaml(yaml: &str) -> Result<RawMethodManifestIr, ParseError> {
    assert_execution_profile_yaml_subset("run.yaml", yaml)?;
    let parsed: JsonValue =
        serde_norway::from_str(yaml).map_err(|error| ParseError::InvalidYaml {
            field: "run.yaml".to_owned(),
            message: error.to_string(),
        })?;
    let JsonValue::Object(document) = parsed else {
        return Err(ParseError::InvalidDocument {
            field: "run.yaml".to_owned(),
            message: "run.yaml must parse to an object.".to_owned(),
        });
    };
    Ok(RawMethodManifestIr {
        document,
        raw: yaml.to_owned(),
    })
}

/// Validate the `run.yaml` of the skill `skill`, the name its `SKILL.md`
/// holds.
pub fn validate_method_manifest(
    skill: &str,
    raw: RawMethodManifestIr,
) -> Result<SkillMethodManifest, ValidationError> {
    // Read before anything else, so a package in a newer format is refused
    // by the runtime it needs, not by a key this one doesn't know.
    let minimum_runx = validate_minimum_runx(raw.document.get("minimum_runx"))?;
    FIELDS.reject_unknown_fields(&raw.document, "run.yaml", MANIFEST_FIELDS)?;
    let shared_inputs_raw = FIELDS
        .optional_object(raw.document.get("shared_inputs"), "shared_inputs")?
        .unwrap_or_default();
    let shared_inputs = validate_input_fields(&shared_inputs_raw, "shared_inputs")?;
    let methods_record = FIELDS.required_object(raw.document.get("methods"), "methods")?;
    if methods_record.is_empty() {
        return Err(FIELDS.validation_error("methods names at least one method."));
    }
    let mut methods = BTreeMap::new();
    for (name, value) in methods_record {
        let JsonValue::Object(method) = value else {
            return Err(FIELDS.validation_error(format!("methods.{name} must be an object.")));
        };
        let inputs = method_inputs(name, method, &shared_inputs_raw)?;
        methods.insert(
            name.clone(),
            validate_method_definition(skill, name, method.clone(), &inputs)?,
        );
    }
    use runx_contracts::views::SkillLaunch;
    for (name, method) in &methods {
        let mut actions = BTreeSet::new();
        for prerequisite in &method.prerequisites {
            if let runx_contracts::MethodPrerequisite::LoopAction { method: action } = prerequisite
            {
                let valid = action.as_str() != name
                    && method.allows_launch(SkillLaunch::Loop)
                    && actions.insert(action.as_str())
                    && methods.get(action.as_str()).is_some_and(|action| {
                        action.allows_launch(SkillLaunch::LoopAction)
                            && !action.prerequisites.iter().any(|prerequisite| {
                                matches!(
                                    prerequisite,
                                    runx_contracts::MethodPrerequisite::LoopAction { .. }
                                )
                            })
                            && action.inputs.iter().all(|(key, field)| {
                                !field.required
                                    || field.default.is_some()
                                    || method.inputs.get(key).is_some_and(|input| {
                                        input.required || input.default.is_some()
                                    })
                            })
                    });
                if !valid {
                    return Err(FIELDS.validation_error(format!(
                        "methods.{name}.prerequisites: {action} must be a distinct loop action whose required inputs the loop supplies"
                    )));
                }
            }
            let runx_contracts::MethodPrerequisite::SkillRecord {
                input,
                configure,
                version_input,
                ..
            } = prerequisite
            else {
                continue;
            };
            // A configuration is a call of its skill, which writes the record
            // whoever runs it: so a person runs it as a standalone run.
            let valid = methods.get(configure.as_str()).is_some_and(|configured| {
                configure.as_str() != name
                    && configured.prerequisites.is_empty()
                    && configured.allows_launch(runx_contracts::views::SkillLaunch::Run)
                    && configured
                        .inputs
                        .get(input.as_str())
                        .is_some_and(|field| field.input_type == "string")
                    && configured
                        .inputs
                        .get(version_input.as_str())
                        .is_some_and(|field| field.input_type == "integer")
            });
            if !valid {
                return Err(FIELDS.validation_error(format!("methods.{name}.prerequisites: configure must name a separate setup method a person runs as a standalone run, with inputs {input} (string) and {version_input} (integer)")));
            }
        }
    }
    let default_method =
        FIELDS.optional_non_empty_string(raw.document.get("default_method"), "default_method")?;
    match &default_method {
        Some(_) if methods.len() == 1 => {
            return Err(FIELDS.validation_error(
                "default_method has no job in a package with one method: a reference with no #method runs it.",
            ));
        }
        Some(name) if !methods.contains_key(name) => {
            return Err(FIELDS.validation_error(format!(
                "default_method names {name}, which is not one of the package's methods."
            )));
        }
        _ => {}
    }
    let connectors = connector_requirements(raw.document.get("connectors"), &methods)?;
    bind_operation_steps(&mut methods, &connectors)?;
    // A paid method's buyer holds a lease in one of the package's own
    // connectors.
    for (name, method) in &methods {
        if let Some(lease) = method
            .offer
            .as_ref()
            .and_then(|offer| offer.requires_lease.as_ref())
            && !connectors.contains_key(lease.connector.as_str())
        {
            return Err(FIELDS.validation_error(format!(
                "methods.{name}.offer.requires_lease names connector {}, which no step of the package calls.",
                lease.connector
            )));
        }
    }
    Ok(SkillMethodManifest {
        skill: skill.to_owned(),
        version: FIELDS.optional_string(raw.document.get("version"), "version")?,
        minimum_runx,
        default_method,
        visibility: validate_visibility(raw.document.get("visibility"))?,
        category: validate_category(raw.document.get("category"))?,
        tags: validate_tags(raw.document.get("tags"))?,
        connectors,
        shared_inputs,
        methods,
        raw,
    })
}

/// `visibility: public` or `internal`.
fn validate_visibility(value: Option<&JsonValue>) -> Result<Option<Visibility>, ValidationError> {
    match FIELDS.optional_string(value, "visibility")?.as_deref() {
        None => Ok(None),
        Some("public") => Ok(Some(Visibility::Public)),
        Some("internal") => Ok(Some(Visibility::Internal)),
        Some(_) => Err(FIELDS.validation_error("visibility must be public or internal.")),
    }
}

/// `category:`, a skill category of the registry taxonomy.
fn validate_category(value: Option<&JsonValue>) -> Result<Option<String>, ValidationError> {
    let category = FIELDS.optional_non_empty_string(value, "category")?;
    if let Some(category) = &category {
        runx_contracts::validate_registry_category(
            runx_contracts::TaxonomySubject::Skill,
            category,
        )
        .map_err(|reason| FIELDS.validation_error(format!("category: {reason}")))?;
    }
    Ok(category)
}

/// `tags:`, each written once, with no surrounding whitespace.
fn validate_tags(value: Option<&JsonValue>) -> Result<Vec<String>, ValidationError> {
    let tags = FIELDS
        .optional_string_array(value, "tags")?
        .unwrap_or_default();
    let mut seen = BTreeSet::new();
    for tag in &tags {
        if tag.trim().is_empty() || tag.trim() != tag {
            return Err(FIELDS.validation_error(
                "tags entries must be non-empty and carry no surrounding whitespace.",
            ));
        }
        if !seen.insert(tag.as_str()) {
            return Err(FIELDS.validation_error(format!("tags repeats '{tag}'.")));
        }
    }
    Ok(tags)
}

/// `minimum_runx: <major>.<minor>.<patch>`, no newer than this runx.
fn validate_minimum_runx(value: Option<&JsonValue>) -> Result<String, ValidationError> {
    let minimum = FIELDS.required_string(value, "minimum_runx")?;
    let version = |text: &str| -> Option<(u64, u64, u64)> {
        let mut parts = text.split('.').map(|part| {
            (!part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| part.parse::<u64>().ok())
                .flatten()
        });
        let parsed = (parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(parsed)
    };
    let Some(needed) = version(&minimum) else {
        return Err(FIELDS.validation_error(format!(
            "minimum_runx {minimum:?} names a runx release as <major>.<minor>.<patch>."
        )));
    };
    let release = RUNX_VERSION.split('+').next().unwrap_or_default();
    let (number, prerelease) = release
        .split_once('-')
        .map_or((release, false), |(number, _)| (number, true));
    let Some(this) = version(number) else {
        return Err(FIELDS.validation_error(format!("invalid runx version {RUNX_VERSION:?}.")));
    };
    if needed > this || (needed == this && prerelease) {
        return Err(FIELDS.validation_error(format!(
            "this package needs runx {minimum} or newer, and this is runx {RUNX_VERSION}: upgrade runx to run it."
        )));
    }
    Ok(minimum)
}

/// A method's inputs as written, each one naming a shared input taken from
/// `shared_inputs`, with any key beside it overriding that key.
fn method_inputs(
    method_name: &str,
    method: &JsonObject,
    shared: &JsonObject,
) -> Result<JsonObject, ValidationError> {
    let Some(inputs) = method.get("inputs") else {
        return Ok(JsonObject::new());
    };
    let inputs = FIELDS.required_object(Some(inputs), &format!("methods.{method_name}.inputs"))?;
    let mut resolved = JsonObject::new();
    for (name, declaration) in inputs {
        let field = format!("methods.{method_name}.inputs.{name}");
        let declaration = FIELDS.required_object(Some(declaration), &field)?;
        let mut input = match shared.get(name) {
            Some(JsonValue::Object(definition)) => definition.clone(),
            Some(_) => {
                return Err(
                    FIELDS.validation_error(format!("shared_inputs.{name} must be an object."))
                );
            }
            None => JsonObject::new(),
        };
        input.extend(
            declaration
                .iter()
                .map(|(key, value)| (key.clone(), value.clone())),
        );
        resolved.insert(name.clone(), JsonValue::Object(input));
    }
    Ok(resolved)
}
