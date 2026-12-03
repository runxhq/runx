//! runx's own settings as a person reads them: whether it's on, its models,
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
    /// Each model a driven turn may be worked on that makes a drive: the
    /// default first, then each the person named.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<ModelSettings>,
    /// Each model the person set up something of that makes no drive, and
    /// why, so a turn chosen to be worked on it fails in view.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unready_models: Vec<UnreadyModel>,
    /// Each workspace this runx serves.
    pub workspaces: Vec<ServedWorkspace>,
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
    /// In sim mode, where its clock stands and whether it holds for the
    /// person (contracts/sim-mode.md); absent on the wall clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sim: Option<SimClock>,
}

/// Sim mode's clock as the person reads it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct SimClock {
    /// The time runx takes as now: the due time it last moved to.
    pub at: NonEmptyString,
    /// Whether it holds there until the person answers what waits on them.
    pub holding: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelSettings {
    /// `default`, which `agent.*` sets up, or the name the person gave it,
    /// set up under `model.<name>.*`.
    pub name: NonEmptyString,
    /// The skills chosen to be worked on it, as `driver.skill` names them:
    /// `<package>` or `<package>#<method>`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<NonEmptyString>,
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
    /// The newest call a loop's wake made to the model in the last four
    /// weeks, as its run recorded it. Nothing probes a model, which on a
    /// priced one costs money.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_call: Option<LastModelCall>,
}

/// A model set up in part, or so that it makes no drive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct UnreadyModel {
    pub name: NonEmptyString,
    /// What it lacks, or why what's set is refused, naming its key.
    pub why: NonEmptyString,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<NonEmptyString>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct LastModelCall {
    /// When it ended.
    pub at: NonEmptyString,
    /// Whether the model replied.
    pub answered: bool,
    /// How long it took, in milliseconds.
    pub ms: u64,
    pub workspace: NonEmptyString,
    pub run: NonEmptyString,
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

/// A workspace runx serves: its id, and the name of its directory, which a
/// person knows it by.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ServedWorkspace {
    pub id: NonEmptyString,
    pub name: NonEmptyString,
    /// Saved authority names this workspace can use.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub available_authorities: Vec<String>,
    /// Operator-confirmed facts setup may suggest for this workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<WorkspaceProfile>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceProfile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person: Option<ProfileIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub company: Option<ProfileIdentity>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ProfileIdentity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<NonEmptyString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<NonEmptyString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phone: Option<NonEmptyString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<NonEmptyString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legal_name: Option<NonEmptyString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<NonEmptyString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo: Option<NonEmptyString>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct Connection {
    pub workspace: NonEmptyString,
    pub connector: NonEmptyString,
    pub instance: NonEmptyString,
    /// Who it acts as, as runx names it: a stored key or a variable on the
    /// host by its name, or a provider account.
    pub principal: NonEmptyString,
    /// The provider account it acts as, pinned when it was confirmed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// What the person granted it, where they chose: none says everything its
    /// authority can serve.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<NonEmptyString>,
    /// Whether it's the connector's default here.
    pub selected: bool,
    /// Why its provider ended its connection, when it did: the person
    /// connects it again with `runx connector use <connector> --connect`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<String>,
    /// The loops whose skill may call its connector, its child skills'
    /// included.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loops: Vec<NonEmptyString>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkedClient {
    pub id: NonEmptyString,
    pub name: NonEmptyString,
    pub linked_at: NonEmptyString,
}

/// How the home's link stands: carried by a relay or served by runx itself,
/// since when, or why not.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkStatus {
    /// The relay it dials, when a relay carries it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<NonEmptyString>,
    /// The address runx serves it at, when runx serves it itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub served: Option<NonEmptyString>,
    /// Connected to its relay, or serving, since then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connected_since: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}
