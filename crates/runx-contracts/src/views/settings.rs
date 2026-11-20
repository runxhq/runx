//! runx's own settings as a person reads them: whether it's on, its model,
//! its connections, the clients linked to it and its relay.

use serde::{Deserialize, Serialize};

use super::Position;
use crate::schema::{NonEmptyString, RunxSchema};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum SettingsViewSchema {
    #[serde(rename = "runx.settings.v1")]
    V1,
}

/// `runx://settings`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.settings.v1")]
pub struct SettingsView {
    pub schema: SettingsViewSchema,
    pub at: Position,
    pub runx: RunxStatus,
    /// The model a driven turn calls; absent when none is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelSettings>,
    /// Each connector instance of each served workspace, as runx keeps it.
    pub connections: Vec<Connection>,
    /// The clients linked to this runx.
    pub clients: Vec<LinkedClient>,
    /// Its relay, when it's linked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<LinkStatus>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct RunxStatus {
    /// Whether the always-on runx is on.
    pub on: bool,
    pub version: NonEmptyString,
    /// The port it listens on, once it has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Since when it's been on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// Whether it comes on when the person logs in.
    pub at_login: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelSettings {
    pub provider: NonEmptyString,
    pub dialect: NonEmptyString,
    pub model: String,
    pub endpoint: String,
    /// The most a call may write, in tokens.
    pub output_cap: u32,
    /// What it costs, in micro-USD per million tokens, when it's priced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prices: Option<ModelPrices>,
    /// How the model served on this machine answers, when runx keeps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serving: Option<ModelServing>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelPrices {
    pub input: u64,
    pub output: u64,
    pub cached_input: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelServing {
    /// `answers`, `busy`, `starting`, `fails`, `waiting` or `none`.
    pub state: NonEmptyString,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    pub at: NonEmptyString,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct Connection {
    pub workspace: NonEmptyString,
    pub connector: NonEmptyString,
    pub instance: NonEmptyString,
    /// The provider account it acts as, pinned when it was confirmed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// Whether it's the connector's default here.
    pub selected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkedClient {
    pub id: NonEmptyString,
    pub name: NonEmptyString,
    pub linked_at: NonEmptyString,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkStatus {
    pub relay: NonEmptyString,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connected_since: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}
