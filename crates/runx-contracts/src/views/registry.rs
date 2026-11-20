//! The registry runx installs from, searched as a person browses it before
//! adding a skill: one page of what it lists for a query, with where each
//! skill is installed already. A search reads the registry when it's read,
//! so it holds no store's position.

use serde::{Deserialize, Serialize};

use crate::TrustTier;
use crate::maturity::MaturityTier;
use crate::schema::{NonEmptyString, RunxSchema};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum RegistryViewSchema {
    #[serde(rename = "runx.registry.v1")]
    V1,
}

/// `runx://registry?q=&cursor=&limit=`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.registry.v1")]
pub struct RegistryView {
    pub schema: RegistryViewSchema,
    /// The registry searched, by its address.
    pub registry: NonEmptyString,
    /// What was searched for; empty for the registry's own order.
    pub q: String,
    pub skills: Vec<RegistrySkill>,
    /// The cursor the next page is read with, when there's more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<NonEmptyString>,
}

/// One skill the registry lists.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct RegistrySkill {
    /// `<publisher>/<name>`: what `skill_install` takes, and what a loop file
    /// calls it by.
    pub package: NonEmptyString,
    pub name: NonEmptyString,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub publisher: RegistryPublisher,
    /// How far the registry says it vouches for the publisher. runx checks
    /// the registry's signed statement of it when it installs the skill, and
    /// `runx://skills` shows the tier as runx reads it then.
    pub tier: TrustTier,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maturity: Option<MaturityTier>,
    /// Its current version.
    pub version: NonEmptyString,
    /// Where the registry serves its mark, a mark the registry checked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark_url: Option<String>,
    /// Each served workspace it's installed in, and the version there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub installed: Vec<InstalledSkill>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct RegistryPublisher {
    /// Its namespace: the first part of each package it publishes.
    pub slug: NonEmptyString,
    pub name: NonEmptyString,
    /// Whether the registry verified who it is.
    pub verified: bool,
}

/// A served workspace a registry skill is installed in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct InstalledSkill {
    pub workspace: NonEmptyString,
    pub version: NonEmptyString,
}
