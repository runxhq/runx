//! A skill package's inspection (`runx.skill.inspect.v1`, N12): what `runx
//! skill inspect` and a turn's `skill.inspect` report of a package, by
//! method, without running it. The closure and the package's
//! semantic report keep the shapes their owners give them.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::schema::RunxSchema;
use crate::{EnvironmentRequirements, JsonObject, Readiness};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum SkillInspectionSchema {
    #[serde(rename = "runx.skill.inspect.v1")]
    V1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum SkillInspectionStatus {
    Ok,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.skill.inspect.v1")]
pub struct SkillInspection {
    pub schema: SkillInspectionSchema,
    pub status: SkillInspectionStatus,
    pub name: String,
    pub skill_path: String,
    pub manual_digest: String,
    /// The execution package digest, as a run records it; a listing's
    /// package digest is the registry's digest of the published files.
    pub package_digest: String,
    /// The distribution digest: the package digest of the package `runx
    /// registry package` makes of this one, which every published, bundled
    /// or served copy carries and a load of one binds. A source directory's
    /// differs from its package digest once packaging adds what the package
    /// carries; a copy that already is a distribution states its own. None
    /// when the package doesn't package, as a publish would refuse it, or
    /// when the inspection was given no environment to package it in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distribution_digest: Option<String>,
    /// The queries a host should or shouldn't select the package for, from
    /// its `eval_queries.json`, as the parser validated them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub eval_queries: Vec<crate::package_evals::EvalQuery>,
    /// Its evals, from its `evals/evals.json`, as the parser validated them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evals: Vec<crate::package_evals::PackageEval>,
    /// Each file its evals name, with its digest and text: what an attempt
    /// at an eval is given to work from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub eval_files: Vec<crate::package_evals::EvalFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Whether a host may offer it, as its `run.yaml` states; absent where
    /// it doesn't say, which is public.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<crate::Visibility>,
    /// Its registry category, a skill category of the registry's taxonomy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// The tags the registry searches it by.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Every method the package declares, by name.
    pub methods: Vec<String>,
    /// Each method with the closure it binds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub method_inspections: Vec<MethodInspectionEntry>,
    /// The method inspected: the one named, else the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<MethodInspection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closure: Option<JsonObject>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readiness: Option<InspectionReadiness>,
    /// Each operation the method may call, as ready as the project leaves it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connector_readiness: Vec<Readiness>,
    /// The environment the method reads, by name and availability, never by
    /// value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<EnvironmentReadiness>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub examples: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<InspectionResume>,
    /// Where the inspected package came from, when a resolver found it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_provenance: Option<JsonObject>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct MethodInspectionEntry {
    pub method: MethodInspection,
    pub closure: JsonObject,
}

/// A method's input and output JSON Schemas, derived from its fields, and the
/// canonical digest of each: what a paid method's listing, purchases and
/// receipts bind.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct MethodSchemas {
    pub input_schema: JsonObject,
    pub input_schema_digest: crate::Digest,
    pub output_schema: JsonObject,
    pub output_schema_digest: crate::Digest,
}

/// One method as a caller reads it: what it takes, what it returns, and
/// what it needs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct MethodInspection {
    pub name: String,
    /// What the method does, in its own words, or the package's `SKILL.md`
    /// description when the package has this one method.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Its inputs as one JSON schema, with the method's examples.
    pub input_schema: JsonObject,
    /// Its derived input and output schemas and their digests.
    pub schemas: MethodSchemas,
    pub inputs: Vec<InspectedInput>,
    pub outputs: Vec<InspectedOutput>,
    /// The packet each result output declares, by output name, the whole
    /// result's under the name of the output it is.
    pub packets: BTreeMap<String, crate::PacketId>,
    /// The environment variables the method reads, by name.
    pub environment: EnvironmentRequirements,
    /// The connector requirements of the skill, by key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connectors: Option<JsonObject>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct InspectedInput {
    pub name: String,
    #[serde(rename = "type")]
    pub input_type: String,
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub schema: JsonObject,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct InspectedOutput {
    pub name: String,
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub output_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum InspectionReadinessStatus {
    Ready,
    NeedsConnectorSetup,
    NeedsEnvironment,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct InspectionReadiness {
    pub status: InspectionReadinessStatus,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentReadiness {
    pub status: EnvironmentReadinessStatus,
    pub variables: Vec<crate::EnvironmentRequirementStatus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum EnvironmentReadinessStatus {
    Ready,
    NeedsEnvironment,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct InspectionResume {
    pub may_pause: bool,
    pub command: String,
}
