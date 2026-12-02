//! The skills each served workspace can call, as a person weighs them before
//! a loop runs one: who made it, how far the registry vouches for it, what
//! each method takes, and whether a run of it can stop for them or move
//! money.

use std::collections::BTreeMap;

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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct Skill {
    pub name: NonEmptyString,
    /// Who it is: `runx/<name>` for one runx bundles, `<publisher>/<name>`
    /// for one a registry signed, `project:<name>` for a workspace's own.
    pub package: NonEmptyString,
    /// What a loop file writes to call it, before `#<method>`: the package
    /// for one runx bundles, the exact version for an installed registry skill,
    /// or a workspace path such as `./skills/brief`.
    pub calls: NonEmptyString,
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
    /// The loop it ships to start from, when it ships one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<LoopTemplate>,
    /// The digest of the page it ships, its `view.html`, which lays out what
    /// its methods return: a workspace's own reads it whole at
    /// `runx://views/{workspace}/{its path}`. Absent when it ships none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<NonEmptyString>,
    /// The execution package digest of the package as runx loads it now,
    /// which a run of it records as its own. A standalone run names it, so
    /// it runs only the package the person chose.
    pub package_digest: NonEmptyString,
    /// The method a bare skill reference selects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_method: Option<NonEmptyString>,
    pub methods: Vec<SkillMethod>,
    /// The loops that call it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loops: Vec<SkillLoop>,
}

/// Where a method can enter a new operator run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum SkillLaunch {
    Run,
    Loop,
    LoopAction,
}

/// One method of a skill, and what a run of it can do, its child skills'
/// calls included.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillMethod {
    pub name: NonEmptyString,
    /// What it does, in its package's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    /// The entry points the manifest declares. An empty list is a
    /// composition-only method. Absent on packages with legacy entry rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launches: Option<Vec<SkillLaunch>>,
    /// Allowed connector names at the supplied input paths.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub connector_choices: BTreeMap<String, Vec<NonEmptyString>>,
    pub inputs: Vec<MethodInput>,
    /// The JSON Schema a run's inputs are checked against: every input as a
    /// field, which are required, the constraints across them, and no other
    /// field. `inputs` lists each one alone.
    pub input_schema: crate::JsonObject,
    /// Output names declared by the method's own steps.
    pub step_outputs: Vec<NonEmptyString>,
    /// Whether a run can stop and wait on a person: it asks, or its writes
    /// wait on an approval.
    pub pauses: bool,
    /// Whether a run can move money.
    pub spends: bool,
    /// Whether a run can open a model's turn, which spends on its model and
    /// can act as the person's agent.
    pub turns: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct MethodInput {
    pub name: NonEmptyString,
    /// Its JSON type: `string`, `number`, `integer`, `boolean`, `array` or
    /// `object`.
    #[serde(rename = "type")]
    pub input_type: NonEmptyString,
    pub required: bool,
    /// What it's for, in its package's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// The loop a skill ships to start from, as a loop made from it writes it:
/// what a new loop from it is prefilled with, and what it is for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct LoopTemplate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calls: Option<crate::loops::CallsText>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brief: Option<String>,
    #[serde(default, skip_serializing_if = "crate::JsonObject::is_empty")]
    pub inputs: crate::JsonObject,
    /// What wakes it, each as the file writes it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub on: Vec<crate::loops::WakeText>,
    /// What it's for, judged apart from its work (loop.md §19), as its file
    /// writes it. Absent, it repeats its method.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<WrittenGoal>,
    /// When its job is over (§20), as its file writes it. Absent, it runs
    /// until the person stops it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ends: Option<String>,
    /// runx's own commands its runs give.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gives: Vec<String>,
}

/// A loop's goal as its file writes it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct WrittenGoal {
    /// The goal in the person's words.
    pub says: String,
    /// The method that judges it, `<skill>#<method>`.
    pub evaluator: String,
    /// How far back each check looks.
    pub window: String,
    /// What a met goal does to the loop.
    pub met: crate::loops::GoalMet,
    /// The method of the loop's skill a miss starts, when it names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revise: Option<String>,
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum SkillPageSchema {
    #[serde(rename = "runx.skill_page.v1")]
    V1,
}

/// `runx://views/{workspace}/{path}`: the page a workspace's skill ships,
/// whole, as its package holds it. runx draws none of it: a client frames
/// the page and hands it what the skill's own methods return.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.skill_page.v1")]
pub struct SkillPage {
    pub schema: SkillPageSchema,
    pub workspace: NonEmptyString,
    /// The skill, as a loop file calls it, such as `./skills/brief`.
    pub calls: NonEmptyString,
    /// The package the page came from, as a standalone run of it names it.
    pub package_digest: NonEmptyString,
    /// The page's own digest, as the skills view gives it.
    pub page_digest: NonEmptyString,
    /// The page, `view.html`, as text.
    pub page: String,
}
