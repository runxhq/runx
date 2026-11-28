//! What a person has seen up to (control §8): a record in each workspace's
//! store, under the host `people`, one stream per person. What changed after
//! it is new to them.

use chrono::{DateTime, Utc};
use runx_contracts::Actor;
use runx_runtime::{HostAppend, HostName, HostStreams, WorkspaceEnv};

const HOST: &str = "people";

fn streams(workspace: &WorkspaceEnv) -> Result<HostStreams, String> {
    let host = HostName::new(HOST).map_err(|error| error.to_string())?;
    HostStreams::open(workspace.env(), workspace.cwd(), host).map_err(|error| error.to_string())
}

fn key(person: &Actor) -> Result<String, String> {
    match person {
        Actor::Person { id, .. } => Ok(format!("{id}/seen")),
        _ => Err("only a person sees".to_owned()),
    }
}

/// Mark that `person` has seen `workspace` up to `through`.
///
/// # Errors
///
/// Returns why `through` isn't a time or the mark couldn't be kept.
pub(crate) fn mark(workspace: &WorkspaceEnv, person: &Actor, through: &str) -> Result<(), String> {
    DateTime::parse_from_rfc3339(through)
        .map_err(|error| format!("seen through {through}: {error}"))?;
    let streams = streams(workspace)?;
    let key = key(person)?;
    let version = streams
        .version(streams.store(), &key)
        .map_err(|error| error.to_string())?;
    let data = serde_json::from_value(serde_json::json!({ "through": through }))
        .map_err(|error| error.to_string())?;
    streams
        .append(vec![HostAppend {
            key,
            expected: Some(version),
            event_type: "seen".to_owned(),
            data,
        }])
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// What `person` has seen `workspace` up to at the moment `read` reads,
/// when they've marked it.
///
/// # Errors
///
/// Returns why the mark couldn't be read.
pub(crate) fn through(
    read: &runx_runtime::Read<'_>,
    workspace: &WorkspaceEnv,
    person: &Actor,
) -> Result<Option<DateTime<Utc>>, String> {
    let streams = streams(workspace)?;
    let key = key(person)?;
    let version = streams
        .version(read, &key)
        .map_err(|error| error.to_string())?;
    let Some(last) = version.checked_sub(1) else {
        return Ok(None);
    };
    let read = streams
        .read_after(read, &key, last, 1)
        .map_err(|error| error.to_string())?;
    Ok(read.first().and_then(|record| {
        serde_json::to_value(&record.data)
            .ok()?
            .get("through")?
            .as_str()
            .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
            .map(|at| at.with_timezone(&Utc))
    }))
}
