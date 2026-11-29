//! The connectors a person can connect, as `runx://connectors` serves them
//! (skill-composition §7, piece 4): each one's manifest and mark, so every
//! screen draws a connector one way. Those runx carries come first, embedded
//! in the runtime or carried by the skills it bundles; then each workspace's
//! own.

use std::path::Path;

use runx_contracts::connector::{ConnectorManifest, Implementation};
use runx_contracts::views::{ConnectWay, ConnectorEntry};

use super::{ConnectorOrigin, ConnectorScope};
use crate::paths::RunxPaths;

/// A connector as its manifest and mark describe it, held by `workspace`
/// when it's that workspace's own.
pub(crate) fn entry(
    manifest: &ConnectorManifest,
    mark: Option<String>,
    workspace: Option<&str>,
) -> ConnectorEntry {
    let auth = &manifest.auth;
    let connects = [
        (auth.none.is_some(), ConnectWay::Nothing),
        (auth.session.is_some(), ConnectWay::Session),
        (!auth.credentials.is_empty(), ConnectWay::Key),
        (auth.delegated.is_some(), ConnectWay::Account),
    ]
    .into_iter()
    .filter_map(|(offered, way)| offered.then_some(way))
    .collect();
    let costs = manifest
        .operations
        .iter()
        .filter_map(|(name, operation)| {
            operation
                .cost
                .as_ref()
                .and_then(|cost| cost.usd_micro)
                .map(|quote| (name.clone(), quote))
        })
        .collect();
    let mut reaches = Vec::new();
    for operation in manifest.operations.values() {
        if let Some(Implementation::Http(http)) = &operation.implementation {
            for host in http.allowed_hosts.iter() {
                if !reaches.contains(host) {
                    reaches.push(host.clone());
                }
            }
        }
    }
    ConnectorEntry {
        name: manifest.name.clone(),
        title: manifest.title.clone(),
        description: manifest.description.clone(),
        mark,
        connects,
        costs,
        reaches,
        workspace: workspace.map(Into::into),
    }
}

/// The connectors runx carries: those embedded in the runtime, then those
/// the skills it bundles carry, each once.
pub fn carried_connectors() -> Result<Vec<ConnectorEntry>, String> {
    let mut entries = Vec::new();
    for (id, yaml) in super::runtime_capabilities::CONNECTORS {
        let manifest = runx_parser::parse_connector_manifest(yaml)
            .map_err(|error| format!("runtime capability {id}: {error}"))?;
        let mark = super::runtime_capabilities::ASSETS
            .iter()
            .find(|(asset, file, _)| asset == id && *file == runx_parser::mark::MARK_FILE)
            .map(|(_, _, svg)| (*svg).to_owned());
        entries.push(entry(&manifest, mark, None));
    }
    for (yaml, mark) in crate::registry::carried_connector_files()? {
        let manifest = runx_parser::parse_connector_manifest(&yaml)
            .map_err(|error| format!("a bundled skill's connector: {error}"))?;
        if !entries.iter().any(|known| known.name == manifest.name) {
            entries.push(entry(&manifest, mark, None));
        }
    }
    Ok(entries)
}

/// The `connectors/` a workspace's own connectors are in, the nearest of
/// `cwd` and its ancestors holding one, as a run there reaches them: what the
/// always-on hears a person edit.
#[must_use]
pub fn workspace_connectors_dir(cwd: &Path) -> Option<std::path::PathBuf> {
    super::plugin_root(cwd)
        .ok()
        .flatten()
        .map(|root| root.join("connectors"))
}

/// The connectors a workspace holds of its own: in its project's
/// `connectors/`, or added to it from a registry, with each one's mark.
pub fn workspace_connectors(
    env: &std::collections::BTreeMap<String, String>,
    cwd: &Path,
    workspace: &str,
) -> Result<Vec<ConnectorEntry>, String> {
    let paths = RunxPaths::resolve(env, cwd);
    let scope = ConnectorScope::in_project(cwd, &paths).map_err(|error| error.to_string())?;
    let mut entries = Vec::new();
    for connector in scope.reachable().map_err(|error| error.to_string())? {
        let directory = match &connector.origin {
            ConnectorOrigin::RuntimeCapability => continue,
            ConnectorOrigin::Plugin { root } => {
                root.join("connectors").join(connector.name.as_str())
            }
            ConnectorOrigin::Installed { directory } => directory.clone(),
        };
        let mark = std::fs::read_to_string(directory.join(runx_parser::mark::MARK_FILE)).ok();
        entries.push(entry(&connector.manifest, mark, Some(workspace)));
    }
    Ok(entries)
}
