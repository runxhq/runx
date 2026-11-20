use runx_contracts::{
    JsonObject, JsonValue, SkillAuthoringContext, SkillAuthoringMode, SkillChangeBundle,
    SkillChangeDraft, SkillFileChanges,
};
use serde::{Deserialize, Serialize};

use crate::{CapabilityField, CapabilityInput};

#[derive(Clone, Debug, Serialize, Deserialize, runx_contracts::schema::RunxSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct InspectInput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) target_dir: Option<String>,
}

impl CapabilityInput for InspectInput {}

#[derive(Clone, Debug, Serialize, Deserialize, runx_contracts::schema::RunxSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ApplyInput {
    pub(super) target_dir: String,
    pub(super) mode: SkillAuthoringMode,
    pub(super) change_bundle: SkillChangeBundle,
}

impl CapabilityInput for ApplyInput {
    fn defaults() -> JsonObject {
        JsonObject::from([("mode".to_owned(), JsonValue::String("build".to_owned()))])
    }
}

/// A caller selects original run inputs by their sealed receipt, or supplies
/// an explicit standalone reproduction. No result or authority is replayed.
#[derive(Clone, Debug, Serialize, Deserialize, runx_contracts::schema::RunxSchema)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum Reproduction {
    Recorded {
        run_id: String,
        receipt_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call: Option<String>,
    },
    Supplied(runx_contracts::SkillReproduction),
}

#[derive(Clone, Debug, Serialize, Deserialize, runx_contracts::schema::RunxSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct BindInput {
    pub(super) authoring_context: SkillAuthoringContext,
    pub(super) mode: SkillAuthoringMode,
    pub(super) change_draft: SkillChangeDraft,
    /// Exact method inputs furnished by the caller for an authored regression.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) reproduction: Option<Reproduction>,
    /// For a package kept from a turn's script call: the call as
    /// `call.read` gave it, whose source the package's module is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) script_call: Option<runx_contracts::Artifact>,
}

impl CapabilityInput for BindInput {}

#[derive(Clone, Debug, Serialize, Deserialize, runx_contracts::schema::RunxSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ProveInput {
    pub(super) target_dir: String,
    pub(super) change_bundle: SkillChangeBundle,
}

impl CapabilityInput for ProveInput {}

pub(super) const PROVE_FIELDS: &[CapabilityField] = &[
    field("target_dir", "The bound package path in the workspace."),
    field(
        "change_bundle",
        "The bound candidate. Replay its new cases on the original package, then all cases on the candidate.",
    ),
];

#[derive(Clone, Debug, Serialize, Deserialize, runx_contracts::schema::RunxSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ValidateInput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) skill_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) candidate_files: Option<Vec<JsonValue>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) change: Option<SkillFileChanges>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) change_draft: Option<SkillChangeDraft>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) reproduction: Option<runx_contracts::SkillReproduction>,
}

impl CapabilityInput for ValidateInput {}

pub(super) const INSPECT_FIELDS: &[CapabilityField] = &[field(
    "target_dir",
    "Optional package path relative to the project root.",
)];

pub(super) const APPLY_FIELDS: &[CapabilityField] = &[
    field("target_dir", "Package path relative to the project root."),
    field(
        "mode",
        "design validates the change and writes nothing; build creates a package where none stands; improve changes one that does; test adds to its tests and fixtures.",
    ),
    field(
        "change_bundle",
        "Digest-bound, closed skill change contract.",
    ),
];

pub(super) const BIND_FIELDS: &[CapabilityField] = &[
    field(
        "authoring_context",
        "What the matching runx.skill.inspect call returned: the change binds its base digest.",
    ),
    field(
        "mode",
        "The authoring mode, which the change's decision must fit.",
    ),
    field(
        "change_draft",
        "The author's decision, summary, exact edits, structured tests, new files and deletions. Native code materializes the files against the inspected base.",
    ),
    field(
        "script_call",
        "For a package kept from a turn's script call, the call as call.read gave it: runx writes its source as the package's script.mjs, byte for byte, and refuses a draft that writes that file otherwise.",
    ),
    field(
        "reproduction",
        "A sealed run_id and receipt_id of this package, optionally with the address of a same-package call and its receipt, or a method with exact supplied inputs.",
    ),
];

pub(super) const VALIDATE_FIELDS: &[CapabilityField] = &[
    field(
        "skill_path",
        "Package path relative to the workspace or owning skill, or a registry reference, <publisher>/<name>@<version>, read into runx's cache.",
    ),
    field(
        "candidate_files",
        "Bounded standalone candidate package files.",
    ),
    field(
        "change",
        "A change to the package at skill_path: edits [{path, edits: [{start_line, line_count, new}]}], tests [{path, case}], writes [{path, contents}] and deletes [path]. Each path is from the package's root. Native code materializes the same changes as bind, validates the structured cases and replays the package beside where it lies. Validate a new case alone to see it fail, then the whole change to see it pass.",
    ),
    field(
        "change_draft",
        "The same draft accepted by runx.skill.bind, with its workspace-relative paths. Validate it without translating paths or serializing tests. Requires skill_path and excludes change and candidate_files.",
    ),
    field(
        "reproduction",
        "Caller-supplied method and exact inputs for the change_draft's regression.",
    ),
];

const fn field(name: &'static str, description: &'static str) -> CapabilityField {
    CapabilityField { name, description }
}
