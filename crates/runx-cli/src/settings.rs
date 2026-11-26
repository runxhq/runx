//! runx's own settings as a view (`runx.settings.v1`, control §6): whether
//! the always-on runx is on, each model a driven turn may be worked on and
//! how the one served here answers, each served workspace's connections, the clients
//! linked to this runx and its relay. Nothing here probes a provider: a
//! connection is shown as runx keeps it.

use chrono::{DateTime, Duration};
use runx_contracts::views::{
    Connection, LastModelCall, ModelPrices, ModelServing, ModelSettings, Position, ServedWorkspace,
    SettingsView, SettingsViewSchema, UnreadyModel,
};
use runx_runtime::{Instances, KernelStore, WorkspaceEnv};

/// The settings of the runx home `home` serves from.
///
/// # Errors
///
/// Returns why its config, a workspace's store or its link couldn't be read.
pub(crate) fn settings_view(home: &WorkspaceEnv) -> Result<SettingsView, String> {
    let config = runx_runtime::load_runx_config_file(&home.paths().config_file())
        .map_err(|error| error.to_string())?;
    let mut at = Position::new();
    let mut workspaces = Vec::new();
    let mut connections = Vec::new();
    let mut newest_wake: Option<(String, String, WorkspaceEnv)> = None;
    let saved = runx_runtime::saved_authorities::list(home.paths()).unwrap_or_default();
    for (_, loaded) in crate::always_on::operator_workspaces(home)? {
        let Ok(workspace) = loaded else { continue };
        let id = crate::workspace::id(&workspace)?;
        workspaces.push(ServedWorkspace {
            id: id.as_str().into(),
            available_authorities: saved
                .iter()
                .filter(|(_, scope)| scope.workspaces.contains(&id))
                .map(|(name, _)| name.clone())
                .collect(),
            profile: config.workspace_profiles.get(&id).cloned(),
            name: workspace
                .cwd()
                .file_name()
                .map_or_else(|| id.clone(), |name| name.to_string_lossy().into_owned())
                .into(),
        });
        if let Some((started, run)) = newest_model_wake(&workspace, &id)?
            && newest_wake
                .as_ref()
                .is_none_or(|(newest, _, _)| started > *newest)
        {
            newest_wake = Some((started, run, workspace.clone()));
        }
        let store =
            KernelStore::for_project(workspace.paths()).map_err(|error| error.to_string())?;
        at.insert(
            store.path().display().to_string(),
            store.position().map_err(|error| error.to_string())?,
        );
        let reaches = loop_connectors(&workspace)?;
        for record in Instances::new(store)
            .list()
            .map_err(|error| error.to_string())?
            .into_iter()
            .filter(|record| !record.revoked)
        {
            let connector = record.instance.connector.to_string();
            let loops = reaches
                .iter()
                .filter(|(_, connectors)| connectors.contains(&connector))
                .map(|(name, _)| name.as_str().into())
                .collect();
            connections.push(Connection {
                workspace: id.as_str().into(),
                connector: record.instance.connector.to_string().into(),
                instance: record.instance.instance_id.to_string().into(),
                account: record
                    .instance
                    .account_id
                    .map(|account| account.to_string()),
                selected: record.selected,
                loops,
            });
        }
    }
    // The newest wake's last call is its model's, as its run recorded it.
    let last_call = newest_wake.and_then(|(_, run, workspace)| {
        let model =
            runx_runtime::run_record::worked_on(workspace.env(), workspace.cwd(), &run).ok()?;
        Some((model, last_model_call(&workspace, &run)?))
    });
    let mut models = Vec::new();
    let mut unready_models = Vec::new();
    for model in
        runx_runtime::effective_models(home.env(), home.cwd()).map_err(|error| error.to_string())?
    {
        let skills = model
            .skills
            .iter()
            .map(|skill| skill.as_str().into())
            .collect::<Vec<_>>();
        let why = match &model.readiness {
            runx_runtime::ModelReadiness::Ready => None,
            runx_runtime::ModelReadiness::NotSetUp => {
                // A model the person set nothing of is no trouble of theirs.
                if model
                    .fields
                    .iter()
                    .all(|field| field.source == runx_runtime::settings::SettingSource::Default)
                    && model.key_from.is_empty()
                {
                    continue;
                }
                Some(format!(
                    "not set up: set {}, {} and its key",
                    model.name.key(runx_runtime::ModelField::Provider),
                    model.name.key(runx_runtime::ModelField::Model)
                ))
            }
            runx_runtime::ModelReadiness::Refused { why } => Some(why.clone()),
        };
        if let Some(why) = why {
            unready_models.push(UnreadyModel {
                name: model.name.as_str().into(),
                why: why.into(),
                skills,
            });
            continue;
        }
        let Some(drive) = runx_runtime::load_drive_config(home.env(), home.cwd(), &model.name)
            .map_err(|error| error.to_string())?
        else {
            continue;
        };
        models.push(ModelSettings {
            name: model.name.as_str().into(),
            skills,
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
            // runx keeps one model up: the default's server.
            serving: model
                .name
                .is_default()
                .then(|| crate::always_on::model_serving(home))
                .flatten()
                .map(|state| ModelServing {
                    state: state.state.as_str().into(),
                    why: state.why,
                    at: state.at.as_str().into(),
                }),
            last_call: last_call
                .as_ref()
                .filter(|(worked_on, _)| *worked_on == model.name)
                .map(|(_, call)| call.clone()),
        });
    }
    Ok(SettingsView {
        schema: SettingsViewSchema::V1,
        at,
        runx: crate::always_on::runx_status(home),
        models,
        unready_models,
        workspaces,
        connections,
        clients: runx_runtime::link::linked_clients(home)?,
        link: crate::link::link_status(home)?,
    })
}

/// The newest wake of a loop in `workspace` in the last four weeks that
/// called the model: when it started, and its run.
fn newest_model_wake(
    workspace: &WorkspaceEnv,
    id: &str,
) -> Result<Option<(String, String)>, String> {
    let now = runx_loops::now();
    let loops = crate::loops::open(workspace)?;
    let (_, lanes) = runx_loops::schedule_lanes(
        &loops,
        id,
        runx_loops::Range {
            from: now - Duration::days(28),
            until: now,
        },
    )
    .map_err(|error| error.to_string())?;
    Ok(lanes
        .iter()
        .flat_map(|lane| &lane.wakes)
        .filter(|wake| wake.usage.as_ref().is_some_and(|usage| usage.calls > 0))
        .max_by(|left, right| left.started.cmp(&right.started))
        .map(|wake| (wake.started.to_string(), wake.run.to_string())))
}

/// The last call to the model `run` recorded: how it came out, and how long
/// it took. None when its record doesn't read, which its own view says.
fn last_model_call(workspace: &WorkspaceEnv, run: &str) -> Option<LastModelCall> {
    let view = runx_runtime::run_record::run_view(workspace.env(), workspace.cwd(), run).ok()?;
    let call = view
        .steps
        .iter()
        .flat_map(|step| &step.rounds)
        .flat_map(|round| &round.model_calls)
        .max_by(|left, right| left.ended_at.cmp(&right.ended_at))?;
    let instant = |at: &str| DateTime::parse_from_rfc3339(at).ok();
    let ms = instant(call.ended_at.as_str())?
        .signed_duration_since(instant(call.started_at.as_str())?)
        .num_milliseconds();
    Some(LastModelCall {
        at: call.ended_at.clone(),
        answered: matches!(
            call.outcome,
            runx_contracts::ModelCallOutcome::Replied
                | runx_contracts::ModelCallOutcome::Cut { .. }
        ),
        ms: u64::try_from(ms).unwrap_or_default(),
        workspace: crate::workspace::id(workspace).ok()?.as_str().into(),
        run: run.into(),
    })
}

/// Each loop in `workspace` whose file reads, with the connectors its
/// skill's method may call. A loop whose skill doesn't weigh here reaches
/// none, and its own view says why.
fn loop_connectors(
    workspace: &WorkspaceEnv,
) -> Result<Vec<(String, std::collections::BTreeSet<String>)>, String> {
    let loops = crate::loops::open(workspace)?;
    let mut reaches = Vec::new();
    for name in loops.names().map_err(|error| error.to_string())? {
        let state = loops.state(&name).map_err(|error| error.to_string())?;
        let Ok(Some(file)) = loops.file(&name, &state) else {
            continue;
        };
        let connectors = runx_runtime::skill_connectors(
            workspace.env(),
            workspace.cwd(),
            &file.calls.skill,
            &file.calls.method,
        )
        .unwrap_or_default();
        reaches.push((name.as_str().to_owned(), connectors));
    }
    Ok(reaches)
}
