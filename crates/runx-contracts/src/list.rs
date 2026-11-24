//! Native list command report contracts.
use serde::{Deserialize, Serialize};

use crate::schema::RunxSchema;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, RunxSchema)]
pub enum RunxListSchema {
    #[serde(rename = "runx.list.v1")]
    V1,
}

impl PartialEq<&str> for RunxListSchema {
    fn eq(&self, other: &&str) -> bool {
        matches!((self, *other), (Self::V1, "runx.list.v1"))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "lowercase")]
pub enum RunxListRequestedKind {
    All,
    Tools,
    Skills,
    Packets,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "lowercase")]
pub enum RunxListItemKind {
    Tool,
    Skill,
    Packet,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RunxListSource {
    Local,
    Workspace,
    Dependencies,
    /// In the runx binary.
    Bundled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "lowercase")]
pub enum RunxListStatus {
    Ok,
    Invalid,
}

/// Whether a host may offer a skill to a person or an agent, as its
/// `run.yaml`'s `visibility` states it. An internal skill, such as a workflow
/// stage, runs only as part of the skill that owns it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    Public,
    Internal,
}

impl Visibility {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Internal => "internal",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
/// An output kept as an artifact, and its packet.
pub struct RunxListOutputPacket {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub packet: Option<crate::PacketId>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct RunxListItem {
    pub kind: RunxListItemKind,
    pub name: String,
    pub source: RunxListSource,
    pub path: String,
    pub status: RunxListStatus,
    /// A skill's visibility; public when its manifest declares none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visibility: Option<Visibility>,
    /// A skill's description, from the frontmatter of its own `SKILL.md`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// A skill's methods, each with its purpose when its `run.yaml` states
    /// one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub methods: Option<Vec<crate::SkillHitMethod>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The outputs it keeps as artifacts, each with its packet.
    pub packets: Option<Vec<RunxListOutputPacket>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fixtures: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_cases: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.list.v1")]
pub struct RunxListReport {
    pub schema: RunxListSchema,
    pub root: String,
    pub requested_kind: RunxListRequestedKind,
    pub items: Vec<RunxListItem>,
}
