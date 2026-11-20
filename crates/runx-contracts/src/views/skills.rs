//! The skills each served workspace can call, as a person weighs them before
//! a loop runs one: who made it, how far the registry vouches for it, what
//! each method takes, and whether a run of it can stop for them or move
//! money.

use serde::{Deserialize, Serialize};

use super::Position;
use crate::TrustTier;
use crate::schema::{NonEmptyString, RunxSchema};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum SkillsViewSchema {
    #[serde(rename = "runx.skills.v1")]
    V1,
}

/// `runx://skills`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.skills.v1")]
pub struct SkillsView {
    pub schema: SkillsViewSchema,
    pub at: Position,
    /// The skills runx bundles, then each workspace's own and those a
    /// registry added to it, by name.
    pub skills: Vec<Skill>,
    /// The packages in a workspace that don't load, and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub broken: Vec<BrokenSkill>,
}

/// One skill a loop can call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct Skill {
    pub name: NonEmptyString,
    /// Who it is: `runx/<name>` for one runx bundles, `<publisher>/<name>`
    /// for one a registry signed, `project:<name>` for a workspace's own.
    pub package: NonEmptyString,
    /// The workspace that holds it; absent for one runx bundles, which every
    /// workspace can call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<NonEmptyString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<NonEmptyString>,
    /// How far the registry vouches for its publisher, as a decision here
    /// reads it now: `first_party` for one runx bundles, and for a signed
    /// one the statement kept in the home while it holds, else `community`.
    /// Absent for a workspace's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<TrustTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Its `mark.svg`, as the package admitted it: geometry and paint only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<String>,
    /// Whether it ships a loop to start from.
    pub template: bool,
    pub methods: Vec<SkillMethod>,
    /// The loops that call it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loops: Vec<SkillLoop>,
}

/// One method of a skill, and what a run of it can do, its child skills'
/// calls included.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillMethod {
    pub name: NonEmptyString,
    /// What it does, in its package's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    pub inputs: Vec<MethodInput>,
    /// Whether a run can stop and wait on a person: it asks, or its writes
    /// wait on an approval.
    pub pauses: bool,
    /// Whether a run can move money.
    pub spends: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct MethodInput {
    pub name: NonEmptyString,
    pub required: bool,
}

/// A loop that calls a skill.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillLoop {
    pub workspace: NonEmptyString,
    #[serde(rename = "loop")]
    pub loop_name: NonEmptyString,
}

/// A package in a workspace that doesn't load.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct BrokenSkill {
    pub workspace: NonEmptyString,
    /// Its directory, from the workspace.
    pub path: NonEmptyString,
    pub why: NonEmptyString,
}
