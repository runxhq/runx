//! What the native registry tools return.

use serde::{Deserialize, Serialize};

use crate::schema::RunxSchema;

/// What a registry package is: a skill or a connector.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum PackageKind {
    Skill,
    Connector,
}

/// Where a package is: the registry publishes it, the project authored it,
/// or runx bundles it in its binary, named `runx/<name>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum SkillSource {
    Registry,
    Project,
    Bundled,
}

/// One package `registry.search` found.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillHit {
    /// What a load and `registry.inspect` take: the registry package
    /// (`<publisher>/<name>@<version>`), or the project package's path in
    /// the workspace.
    pub package: String,
    pub kind: PackageKind,
    pub source: SkillSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_tier: Option<crate::TrustTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// A skill's methods, each with its purpose when its source states one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<SkillHitMethod>,
    /// Whether the skill ships a loop to start from. Absent where its
    /// source doesn't say, as a registry's hit doesn't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ships_loop: Option<bool>,
}

/// One method of a skill, as a model chooses it from an index: what it's
/// for, what it takes, and whether a run of it waits on the person or
/// spends, so a caller can run it from here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillHitMethod {
    pub name: String,
    /// What it does and when to use it, as its package states it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    /// Each input it takes, when its source states them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<crate::views::MethodInput>,
    /// Whether a run of it can wait on the person, for an approval or a
    /// question. Absent where its source doesn't say: a registry's hit and
    /// a load's index name a method and nothing of what it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pauses: Option<bool>,
    /// Whether a run of it can spend money. Absent where its source
    /// doesn't say, which is never a claim that it spends nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spends: Option<bool>,
}

/// What `registry.search` found for a query, in the project and the
/// registry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(
    id = "runx.registry.search.v1",
    url = "https://schemas.runx.ai/runx/registry/search/v1.json"
)]
pub struct RegistrySearchPacket {
    pub query: String,
    pub hits: Vec<SkillHit>,
    /// Why the registry couldn't be searched, when it couldn't: what the
    /// project and runx hold was searched all the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_unsearched: Option<String>,
}

/// One operation of a connector, as a caller decides on it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct InspectedOperation {
    pub operation: String,
    pub description: String,
    /// `read` or `mutate`, when the project holds the connector.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<String>,
    /// Whether every call waits on the person's approval of its exact input,
    /// when the project holds the connector.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_required: Option<bool>,
}

/// A connector as `registry.inspect` reports it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectorInspection {
    pub connector: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub description: String,
    pub source: SkillSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_tier: Option<crate::TrustTier>,
    pub operations: Vec<InspectedOperation>,
    /// Each operation as ready as the project leaves it; none for a
    /// connector the project does not hold.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub readiness: Vec<crate::Readiness>,
}

/// What `registry.inspect` reports: a skill's inspection
/// (`runx.skill.inspect.v1`), or a connector's.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(untagged)]
#[runx_schema(
    id = "runx.registry.inspection.v1",
    url = "https://schemas.runx.ai/runx/registry/inspection/v1.json"
)]
pub enum RegistryInspection {
    Skill(Box<crate::SkillInspection>),
    Connector(ConnectorInspection),
}
