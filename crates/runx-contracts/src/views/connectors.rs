//! The connectors a person can connect, as every screen draws one: its own
//! mark, its name, what a call of each operation costs, the ways it can be
//! connected and where its calls go, all read from its manifest
//! (skill-composition §7, piece 4).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::connector::{ConnectorName, OperationName};
use crate::schema::{NonEmptyString, RunxSchema};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum ConnectorsViewSchema {
    #[serde(rename = "runx.connectors.v1")]
    V1,
}

/// `runx://connectors`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.connectors.v1")]
pub struct ConnectorsView {
    pub schema: ConnectorsViewSchema,
    /// Those runx carries, then each served workspace's own, by name.
    pub connectors: Vec<ConnectorEntry>,
}

/// One connector, as its manifest and mark describe it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectorEntry {
    pub name: ConnectorName,
    pub title: NonEmptyString,
    pub description: NonEmptyString,
    /// Its `mark.svg`, which a screen draws as an image; absent where it
    /// ships none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<String>,
    /// Each way it can be connected, simplest first.
    pub connects: Vec<ConnectWay>,
    /// What a call of each operation that states a price quotes, in
    /// micro-USD; an operation that states none is left out, never called
    /// free.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub costs: BTreeMap<OperationName, u64>,
    /// The hosts its calls go to, as its implementations allow them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reaches: Vec<NonEmptyString>,
    /// The workspace whose own connector it is; absent for one runx carries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<NonEmptyString>,
}

/// A way a connector can be connected.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, RunxSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ConnectWay {
    /// Nothing to connect: a public API.
    Nothing,
    /// A session on this machine, such as runx's browser or a signed-in CLI.
    Session,
    /// A key the person supplies.
    Key,
    /// Signing in to their account through runx Connect.
    Account,
}
