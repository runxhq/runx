//! runx's own settings as a view (`runx.settings.v1`, control §6): whether
//! the always-on runx is on, the model a driven turn calls and how the one
//! served here answers, each served workspace's connections, the clients
//! linked to this runx and its relay. Nothing here probes a provider: a
//! connection is shown as runx keeps it.

use runx_contracts::views::{
    Connection, ModelPrices, ModelServing, ModelSettings, Position, SettingsView,
    SettingsViewSchema,
};
use runx_runtime::{Instances, KernelStore, WorkspaceEnv};

/// The settings of the runx home `home` serves from.
///
/// # Errors
///
/// Returns why its config, a workspace's store or its link couldn't be read.
pub(crate) fn settings_view(home: &WorkspaceEnv) -> Result<SettingsView, String> {
    let mut at = Position::new();
    let mut connections = Vec::new();
    for workspace in crate::always_on::served(home) {
        let id = crate::workspace::id(&workspace)?;
        let store =
            KernelStore::for_project(workspace.paths()).map_err(|error| error.to_string())?;
        at.insert(
            store.path().display().to_string(),
            store.position().map_err(|error| error.to_string())?,
        );
        for record in Instances::new(store)
            .list()
            .map_err(|error| error.to_string())?
            .into_iter()
            .filter(|record| !record.revoked)
        {
            connections.push(Connection {
                workspace: id.as_str().into(),
                connector: record.instance.connector.to_string().into(),
                instance: record.instance.instance_id.to_string().into(),
                account: record
                    .instance
                    .account_id
                    .map(|account| account.to_string()),
                selected: record.selected,
            });
        }
    }
    let model = runx_runtime::load_drive_config(home.env(), home.cwd())
        .map_err(|error| error.to_string())?
        .map(|drive| ModelSettings {
            provider: drive.provider.clone(),
            dialect: drive.dialect.as_str().into(),
            model: drive.model.clone(),
            endpoint: drive.endpoint_url.clone(),
            output_cap: drive.limits.output_tokens,
            prices: drive.pricing.map(|pricing| ModelPrices {
                input: pricing.input,
                output: pricing.output,
                cached_input: pricing.cached_input,
            }),
            serving: crate::always_on::model_serving(home).map(|state| ModelServing {
                state: state.state.as_str().into(),
                why: state.why,
                at: state.at.as_str().into(),
            }),
        });
    Ok(SettingsView {
        schema: SettingsViewSchema::V1,
        at,
        runx: crate::always_on::runx_status(home),
        model,
        connections,
        clients: crate::link::linked_clients(home)?,
        link: crate::link::link_status(home)?,
    })
}
