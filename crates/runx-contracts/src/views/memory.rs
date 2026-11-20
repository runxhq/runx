//! What runx keeps for the person, as they read it: their own words, kept
//! once they confirmed them, and what agents found, each by level, with its
//! date, its sources and its earlier versions.

use serde::{Deserialize, Serialize};

use super::Position;
use crate::schema::{NonEmptyString, RunxSchema};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum MemoryViewSchema {
    #[serde(rename = "runx.memory.v1")]
    V1,
}

/// `runx://memory`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.memory.v1")]
pub struct MemoryView {
    pub schema: MemoryViewSchema,
    pub at: Position,
    /// Every entry, newest kept first.
    pub entries: Vec<MemoryEntry>,
    /// A store a served workspace keeps memory in that this view couldn't
    /// read, and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unread: Vec<UnreadMemory>,
}

/// One entry, as its newest version stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct MemoryEntry {
    /// `memory:<stream>#<key>@<version>`, as a turn names it.
    pub handle: NonEmptyString,
    pub kind: MemoryKind,
    pub level: MemoryLevel,
    /// The workspace a workspace, project or brand entry belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<NonEmptyString>,
    /// The project's or brand's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<NonEmptyString>,
    /// `mandate` or `procedure`, which stand as rules, `confirmed_memory`,
    /// something the person said, or `observation`.
    pub purpose: NonEmptyString,
    /// The line an index shows for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    /// The words: the person's exactly, or what the agent found.
    pub text: String,
    /// The version the words are: the handle's, unless the entry was
    /// disabled after them.
    pub version: u64,
    /// When it was true, as its writer dated it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
    /// The last date it's true; past it, an index leaves it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<String>,
    /// What the person's words answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<MemoryAnswer>,
    /// When this version was kept: for the person's words, once they
    /// confirmed them.
    pub kept: NonEmptyString,
    /// Why it stopped applying, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled: Option<MemoryDisabled>,
    /// Its earlier versions, newest first: corrections of the person's
    /// words, or observations it superseded.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<MemoryVersion>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    /// The person's own words.
    Said,
    /// What an agent found.
    Observed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum MemoryLevel {
    Personal,
    Workspace,
    Project,
    Brand,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct MemoryAnswer {
    pub asked_by: String,
    pub question: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct MemoryDisabled {
    pub at: NonEmptyString,
    pub reason: String,
}

/// An earlier version of an entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct MemoryVersion {
    pub version: u64,
    pub kept: NonEmptyString,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
}

/// A store memory is kept in that couldn't be read here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct UnreadMemory {
    /// The workspace whose runs keep memory there.
    pub workspace: NonEmptyString,
    pub why: NonEmptyString,
}
