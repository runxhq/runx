//! Connections (`plans/connections.md`): a person's OAuth grant to one
//! provider account, held by this runx home. The home keeps its tokens,
//! sealed, and refreshes the access token as it's about to be used: through
//! runx.ai when runx's own app authenticates the client with a secret only
//! runx.ai holds, or with the provider directly when no secret is needed.
//!
//! One refresh at a time per connection, across every runx process in the
//! home: a refresh takes the connection's lock, writes the new tokens before
//! the new access token is used, and lets the lock go. A grant the provider
//! ended (`invalid_grant`) ends the connection, said once with the
//! provider's reason; anything else leaves it as it was, for the next use to
//! try again.

mod answer;
pub mod connect;
mod key;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub use answer::Tokens;
pub use key::{ConnectKey, connect_signature_words};

use crate::credentials::SecretString;
use crate::http::{HttpMethod, RuntimeHttpHeader, RuntimeHttpRequest, RuntimeHttpTransport};
use crate::paths::RunxPaths;
use crate::time::{iso8601_from_unix_millis, millis_of, wall_millis};

/// An access token with less than this left is refreshed before it's used.
const MARGIN_MILLIS: i64 = 60_000;
/// What a sealed token answer is named after.
const SEALED_KIND: &str = "connection";
/// The most a connection's record holds.
const RECORD_MOST: u64 = 64 * 1024;

/// Who refreshes a connection's tokens.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Issuer {
    /// runx.ai, which holds the secret of runx's own app, named `app` (such
    /// as `google`): each refresh is signed by this home's connect key and
    /// carries the ticket runx.ai gave when the connection was collected.
    RunxAi {
        api: String,
        app: String,
        ticket: String,
    },
    /// The provider's token endpoint, for an app that needs no secret
    /// (PKCE), or the person's own app, whose secret is a runx secret.
    Direct {
        token_url: String,
        client_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_secret: Option<String>,
    },
}

/// What runx schedules a connection's refreshes by, and what its revoke
/// ends, as its issuer said: each absent when unknown.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Facts {
    /// Each refresh gives a new refresh token and ends the old one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotates: Option<bool>,
    /// How long an old refresh token still works after a refresh, in
    /// seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grace_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_lifetime: Option<Lifetime>,
    /// The provider keeps one grant per account for the app, as Google does:
    /// revoking any token ends every connection the account made through it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub combined_grant: Option<bool>,
}

/// How long a refresh token lives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lifetime {
    pub kind: LifetimeKind,
    pub seconds: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifetimeKind {
    /// It ends after this long unused: each refresh starts it again.
    Idle,
    /// It ends this long after it was given, whatever happens.
    Fixed,
}

/// The provider account a connection holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub login: String,
}

/// A connection as this home keeps it: everything but its tokens, which
/// are sealed under `material`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    pub id: String,
    /// The connector it was made for.
    pub connector: String,
    pub account: Account,
    /// The scopes the provider granted, which can be fewer than asked.
    #[serde(default)]
    pub scopes: Vec<String>,
    pub issuer: Issuer,
    #[serde(default)]
    pub facts: Facts,
    /// The sealed token answer.
    material: String,
    /// When the access token ends, when the provider said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_until: Option<String>,
    /// When the refresh token was last given or used.
    pub refreshed_at: String,
    pub made_at: String,
    /// Why the provider ended it, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<Ended>,
}

/// A connection the provider ended, and why, in the provider's words.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ended {
    pub at: String,
    pub why: String,
}

/// Why a connection's token couldn't be given.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ConnectionFault {
    /// The provider ended the grant: the person connects again.
    #[error(
        "{connector}'s connection {id} was ended by its provider ({why}); connect it again with `runx connector use {connector} --connect`"
    )]
    Ended {
        id: String,
        connector: String,
        why: String,
    },
    /// The provider, runx.ai or the network failed now; the connection is
    /// as it was, and the next use tries again.
    #[error("refreshing {id}'s token failed for now: {why}")]
    Transient { id: String, why: String },
    /// This home's own files couldn't be read or written.
    #[error("{0}")]
    Home(String),
}

/// What a new connection is made from: its tokens as the provider answered,
/// and everything else it keeps.
pub struct Made {
    pub id: String,
    pub connector: String,
    pub account: Account,
    pub scopes: Vec<String>,
    pub issuer: Issuer,
    pub facts: Facts,
    pub tokens: Tokens,
    /// When the person made it.
    pub made_at: String,
}

fn directory(paths: &RunxPaths) -> PathBuf {
    paths.home().join("connections")
}

fn record_path(paths: &RunxPaths, id: &str) -> Result<PathBuf, ConnectionFault> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        return Err(ConnectionFault::Home(format!(
            "{id} isn't a connection's id"
        )));
    }
    Ok(directory(paths).join(format!("{id}.json")))
}

fn home_fault(
    path: &Path,
) -> impl FnOnce(crate::private_file::PrivateFileFault) -> ConnectionFault + '_ {
    move |fault| ConnectionFault::Home(format!("{}: {fault}", path.display()))
}

/// The connection `id`, when this home holds it.
///
/// # Errors
///
/// Returns why its record couldn't be read.
pub fn read(paths: &RunxPaths, id: &str) -> Result<Option<Connection>, ConnectionFault> {
    let path = record_path(paths, id)?;
    let Some(bytes) =
        crate::private_file::read_private(&path, RECORD_MOST).map_err(home_fault(&path))?
    else {
        return Ok(None);
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| ConnectionFault::Home(format!("{}: {error}", path.display())))
}

fn write(paths: &RunxPaths, connection: &Connection) -> Result<(), ConnectionFault> {
    let path = record_path(paths, &connection.id)?;
    crate::private_file::ensure_private_directory(&directory(paths))
        .map_err(home_fault(&directory(paths)))?;
    let bytes = serde_json::to_vec_pretty(connection)
        .map_err(|error| ConnectionFault::Home(error.to_string()))?;
    crate::private_file::replace_private(&path, &bytes).map_err(home_fault(&path))
}

/// Every connection this home holds.
///
/// # Errors
///
/// Returns why one couldn't be read.
pub fn list(paths: &RunxPaths) -> Result<Vec<Connection>, ConnectionFault> {
    let directory = directory(paths);
    let entries = match std::fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(ConnectionFault::Home(format!(
                "{}: {error}",
                directory.display()
            )));
        }
    };
    let mut connections = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
            continue;
        };
        if let Some(connection) = read(paths, id)? {
            connections.push(connection);
        }
    }
    connections.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(connections)
}

/// Keep a new connection: its tokens sealed, then its record.
///
/// # Errors
///
/// Returns why it couldn't be kept.
pub fn keep(paths: &RunxPaths, made: Made) -> Result<Connection, ConnectionFault> {
    let now = wall_millis();
    let material = seal(paths, &made.tokens)?;
    let connection = Connection {
        id: made.id,
        connector: made.connector,
        account: made.account,
        scopes: made.scopes,
        issuer: made.issuer,
        facts: made.facts,
        material,
        access_until: made.tokens.expires_at(now).map(iso8601_from_unix_millis),
        refreshed_at: iso8601_from_unix_millis(now),
        made_at: made.made_at,
        ended: None,
    };
    write(paths, &connection)?;
    Ok(connection)
}

/// Forget the connection `id`: its record, then its sealed tokens. Revoking
/// it at the provider is the caller's, before this.
///
/// # Errors
///
/// Returns why its files couldn't be removed.
pub fn forget(paths: &RunxPaths, id: &str) -> Result<bool, ConnectionFault> {
    let _held = Lock::take(paths, id)?;
    let Some(connection) = read(paths, id)? else {
        return Ok(false);
    };
    let path = record_path(paths, id)?;
    std::fs::remove_file(&path)
        .map_err(|error| ConnectionFault::Home(format!("{}: {error}", path.display())))?;
    let _ = crate::secrets::sealed::remove(paths, &connection.material);
    Ok(true)
}

/// What revoking a connection did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Revocation {
    /// Why its provider wasn't told, when it wasn't: it may still list
    /// runx's app, which the person can remove there.
    pub untold: Option<String>,
    /// The connections that shared its grant, ended with it.
    pub ended: Vec<Connection>,
}

/// Revoke the connection `id` at its provider, through runx.ai when runx.ai
/// holds the app, then forget it here either way. A provider that keeps one
/// grant per account for the app ended the account's other connections
/// through it too, so they're ended here first.
///
/// # Errors
///
/// Returns why this home's files couldn't be read or removed.
pub fn revoke(
    paths: &RunxPaths,
    id: &str,
    transport: &(dyn RuntimeHttpTransport + Send + Sync),
    key: &dyn Fn() -> Result<ConnectKey, String>,
) -> Result<Revocation, ConnectionFault> {
    let Some(connection) = read(paths, id)? else {
        return Ok(Revocation::default());
    };
    let untold = match &connection.issuer {
        Issuer::RunxAi { api, ticket, .. } => {
            let held = tokens(paths, &connection)?;
            let token = held.refresh_token().unwrap_or(held.access_token());
            let body = serde_json::json!({"ticket": ticket, "token": token}).to_string();
            match key()
                .and_then(|key| key.signed(HttpMethod::Post, api, "/v1/connections/revoke", body))
            {
                Ok(request) => match transport.send(request) {
                    Ok(response) if (200..300).contains(&response.status) => None,
                    Ok(response) => Some(format!(
                        "runx.ai answered {}: {}",
                        response.status,
                        said(&response.body).unwrap_or_default()
                    )),
                    Err(error) => Some(error.to_string()),
                },
                Err(why) => Some(why),
            }
        }
        Issuer::Direct { .. } => Some("runx doesn't revoke at this provider".to_owned()),
    };
    let ended = if untold.is_none() && connection.facts.combined_grant == Some(true) {
        end_sharing(paths, &connection)?
    } else {
        Vec::new()
    };
    forget(paths, id)?;
    Ok(Revocation { untold, ended })
}

/// End each other connection that shares `revoked`'s grant: through the
/// same app at the same runx.ai, for the same account.
fn end_sharing(
    paths: &RunxPaths,
    revoked: &Connection,
) -> Result<Vec<Connection>, ConnectionFault> {
    let Issuer::RunxAi { api, app, .. } = &revoked.issuer else {
        return Ok(Vec::new());
    };
    let shares = |other: &Connection| {
        other.id != revoked.id
            && other.ended.is_none()
            && other.account.id == revoked.account.id
            && matches!(&other.issuer, Issuer::RunxAi { api: at, app: through, .. } if at == api && through == app)
    };
    let why = format!(
        "its grant was revoked with {}'s connection {}",
        revoked.connector, revoked.id
    );
    let mut ended = Vec::new();
    for other in list(paths)?.iter().filter(|other| shares(other)) {
        let _held = Lock::take(paths, &other.id)?;
        if let Some(mut other) = read(paths, &other.id)?.filter(|other| shares(other)) {
            mark_ended(paths, &mut other, why.clone())?;
            ended.push(other);
        }
    }
    Ok(ended)
}

/// The connection's tokens, unsealed now.
///
/// # Errors
///
/// Returns why they couldn't be unsealed.
pub fn tokens(paths: &RunxPaths, connection: &Connection) -> Result<Tokens, ConnectionFault> {
    let text = crate::secrets::sealed::load(paths, &connection.material)
        .map_err(|error| ConnectionFault::Home(error.to_string()))?;
    Tokens::parse(&text).map_err(ConnectionFault::Home)
}

fn seal(paths: &RunxPaths, tokens: &Tokens) -> Result<String, ConnectionFault> {
    crate::secrets::sealed::store(paths, &tokens.to_kept(), SEALED_KIND)
        .map_err(|error| ConnectionFault::Home(error.to_string()))
}

/// The connection's lock, held across every runx process in the home until
/// it's dropped.
struct Lock {
    _held: std::fs::File,
}

impl Lock {
    fn take(paths: &RunxPaths, id: &str) -> Result<Self, ConnectionFault> {
        let path = record_path(paths, id)?.with_extension("lock");
        crate::private_file::ensure_private_directory(&directory(paths))
            .map_err(home_fault(&directory(paths)))?;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|error| ConnectionFault::Home(format!("{}: {error}", path.display())))?;
        file.lock()
            .map_err(|error| ConnectionFault::Home(format!("{}: {error}", path.display())))?;
        Ok(Self { _held: file })
    }
}

/// How a connection's token is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    /// The access token, refreshed first when it has less than a minute
    /// left.
    Fresh,
    /// A new access token: the provider refused the last one, so it's
    /// refreshed whatever its expiry says.
    Renewed,
}

/// The access token of the connection `id`, refreshed first as `need` says.
///
/// # Errors
///
/// Returns why it couldn't be given: ended by its provider, failed for now,
/// or this home's files.
pub fn access_token(
    paths: &RunxPaths,
    id: &str,
    need: Need,
    transport: &(dyn RuntimeHttpTransport + Send + Sync),
    key: &dyn Fn() -> Result<ConnectKey, String>,
) -> Result<SecretString, ConnectionFault> {
    let _held = Lock::take(paths, id)?;
    let Some(mut connection) = read(paths, id)? else {
        return Err(ConnectionFault::Home(format!(
            "this runx home holds no connection {id}"
        )));
    };
    if let Some(ended) = &connection.ended {
        return Err(ConnectionFault::Ended {
            id: connection.id.clone(),
            connector: connection.connector.clone(),
            why: ended.why.clone(),
        });
    }
    let held = tokens(paths, &connection)?;
    let now = wall_millis();
    let fresh = connection
        .access_until
        .as_deref()
        .and_then(millis_of)
        .is_none_or(|until| until - now > MARGIN_MILLIS);
    if need == Need::Fresh && fresh {
        return Ok(SecretString::new(held.access_token().to_owned()));
    }
    let Some(refresh_token) = held.refresh_token() else {
        // Nothing to refresh with: a token that ended, or that the
        // provider refused, means connecting again.
        let why = if need == Need::Renewed {
            "the provider refused its access token, and it gave no refresh token"
        } else {
            "its access token ended, and the provider gave no refresh token"
        };
        return Err(end(paths, &mut connection, why.to_owned()));
    };
    let answered = match &connection.issuer {
        Issuer::RunxAi { api, ticket, .. } => {
            let key = key().map_err(ConnectionFault::Home)?;
            refresh_at_runx(transport, &key, api, ticket, refresh_token)
        }
        Issuer::Direct {
            token_url,
            client_id,
            client_secret,
        } => refresh_direct(
            transport,
            token_url,
            client_id,
            client_secret.as_deref(),
            refresh_token,
        ),
    };
    let tokens = match answered {
        Ok(tokens) => tokens.carrying(&held),
        Err(Refusal::Ended(why)) => return Err(end(paths, &mut connection, why)),
        Err(Refusal::Transient(why)) => {
            return Err(ConnectionFault::Transient {
                id: connection.id,
                why,
            });
        }
    };
    // The new tokens are written before the new access token is used, and
    // the old ones go only after: a runx that stops between holds one pair
    // or the other, never neither.
    let old = std::mem::replace(&mut connection.material, seal(paths, &tokens)?);
    let now = wall_millis();
    connection.access_until = tokens.expires_at(now).map(iso8601_from_unix_millis);
    connection.refreshed_at = iso8601_from_unix_millis(now);
    if let Some(scopes) = tokens.scopes() {
        connection.scopes = scopes;
    }
    write(paths, &connection)?;
    let _ = crate::secrets::sealed::remove(paths, &old);
    Ok(SecretString::new(tokens.access_token().to_owned()))
}

/// End `connection` with `why`: kept, so it's said until the person
/// connects again, and never refreshed again.
fn end(paths: &RunxPaths, connection: &mut Connection, why: String) -> ConnectionFault {
    if let Err(fault) = mark_ended(paths, connection, why.clone()) {
        return fault;
    }
    ConnectionFault::Ended {
        id: connection.id.clone(),
        connector: connection.connector.clone(),
        why,
    }
}

fn mark_ended(
    paths: &RunxPaths,
    connection: &mut Connection,
    why: String,
) -> Result<(), ConnectionFault> {
    connection.ended = Some(Ended {
        at: iso8601_from_unix_millis(wall_millis()),
        why,
    });
    write(paths, connection)
}

/// Why a refresh didn't give tokens.
enum Refusal {
    Ended(String),
    Transient(String),
}

fn refresh_at_runx(
    transport: &(dyn RuntimeHttpTransport + Send + Sync),
    key: &ConnectKey,
    api: &str,
    ticket: &str,
    refresh_token: &str,
) -> Result<Tokens, Refusal> {
    let path = "/v1/connections/refresh";
    let body = serde_json::json!({"ticket": ticket, "refresh_token": refresh_token}).to_string();
    let request = key
        .signed(HttpMethod::Post, api, path, body)
        .map_err(Refusal::Transient)?;
    let response = transport
        .send(request)
        .map_err(|error| Refusal::Transient(error.to_string()))?;
    match response.status {
        200 => {
            let answer: serde_json::Value = serde_json::from_str(&response.body)
                .map_err(|error| Refusal::Transient(format!("runx.ai's answer: {error}")))?;
            let tokens = answer
                .get("tokens")
                .cloned()
                .ok_or_else(|| Refusal::Transient("runx.ai's answer holds no tokens".to_owned()))?;
            Tokens::from_answer(tokens).map_err(Refusal::Transient)
        }
        400 if coded(&response.body).as_deref() == Some("connection_ended") => {
            Err(Refusal::Ended(said(&response.body).unwrap_or_else(|| {
                "the provider ended the grant".to_owned()
            })))
        }
        status => Err(Refusal::Transient(format!(
            "runx.ai answered {status}: {}",
            said(&response.body).unwrap_or_default()
        ))),
    }
}

fn refresh_direct(
    transport: &(dyn RuntimeHttpTransport + Send + Sync),
    token_url: &str,
    client_id: &str,
    client_secret: Option<&str>,
    refresh_token: &str,
) -> Result<Tokens, Refusal> {
    let mut form = url::form_urlencoded::Serializer::new(String::new());
    form.append_pair("grant_type", "refresh_token");
    form.append_pair("refresh_token", refresh_token);
    form.append_pair("client_id", client_id);
    if let Some(secret) = client_secret {
        form.append_pair("client_secret", secret);
    }
    let response = transport
        .send(RuntimeHttpRequest {
            method: HttpMethod::Post,
            url: token_url.to_owned(),
            headers: vec![
                RuntimeHttpHeader::new("content-type", "application/x-www-form-urlencoded"),
                RuntimeHttpHeader::new("accept", "application/json"),
            ],
            body: Some(form.finish().into()),
        })
        .map_err(|error| Refusal::Transient(error.to_string()))?;
    let answer: serde_json::Value = serde_json::from_str(&response.body).unwrap_or_default();
    // RFC 6749 5.2: a grant the provider no longer honours is
    // `invalid_grant`, whatever the status it comes with.
    if answer.get("error").and_then(serde_json::Value::as_str) == Some("invalid_grant") {
        return Err(Refusal::Ended(
            answer
                .get("error_description")
                .and_then(serde_json::Value::as_str)
                .map_or_else(
                    || "invalid_grant".to_owned(),
                    |why| format!("invalid_grant: {why}"),
                ),
        ));
    }
    if response.status != 200 {
        return Err(Refusal::Transient(format!(
            "the provider answered {}",
            response.status
        )));
    }
    Tokens::from_answer(answer).map_err(Refusal::Transient)
}

fn coded(body: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()?
        .get("code")?
        .as_str()
        .map(str::to_owned)
}

fn said(body: &str) -> Option<String> {
    let value = serde_json::from_str::<serde_json::Value>(body).ok()?;
    value
        .get("why")
        .or_else(|| value.get("error"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

/// Refresh the connection `id` now, to keep it alive, over the wire its
/// issuer takes: runx.ai's API, or the provider.
///
/// # Errors
///
/// Returns why it couldn't be refreshed: ended by its provider, failed for
/// now, or this home's files.
pub fn keep_alive(
    paths: &RunxPaths,
    env: &BTreeMap<String, String>,
    id: &str,
) -> Result<(), ConnectionFault> {
    let Some(connection) = read(paths, id)? else {
        return Ok(());
    };
    let unreachable = |why: String| ConnectionFault::Transient {
        id: id.to_owned(),
        why,
    };
    let transport: Box<dyn RuntimeHttpTransport + Send + Sync> = match &connection.issuer {
        Issuer::RunxAi { api, .. } => {
            let (_, local) = crate::hosted_api::hosted_address(api)
                .map_err(|error| unreachable(error.to_string()))?;
            Box::new(
                crate::hosted_api_transport(local)
                    .map_err(|error| unreachable(error.to_string()))?,
            )
        }
        Issuer::Direct { .. } => Box::new(
            crate::http::ReqwestHttpTransport::for_provider_operation(
                crate::hosted_private_network_allowed(false, env),
            )
            .map_err(|error| unreachable(error.to_string()))?,
        ),
    };
    access_token(paths, id, Need::Renewed, transport.as_ref(), &|| {
        ConnectKey::of(paths)
    })
    .map(drop)
}

/// Each connection whose refresh token idles out, by id, with when to
/// refresh it to keep it alive: halfway through what's left of its window,
/// so a refresh that fails for now has time to be tried again.
#[must_use]
pub fn keep_alive_due(connections: &[Connection], now: i64) -> BTreeMap<String, i64> {
    connections
        .iter()
        .filter(|connection| connection.ended.is_none())
        .filter_map(|connection| {
            let lifetime = connection.facts.refresh_lifetime.as_ref()?;
            if lifetime.kind != LifetimeKind::Idle {
                return None;
            }
            let last = millis_of(&connection.refreshed_at)?;
            let window = i64::try_from(lifetime.seconds).ok()?.saturating_mul(1_000);
            let closes = last.saturating_add(window);
            Some((connection.id.clone(), now + (closes - now).max(0) / 2))
        })
        .collect()
}

#[cfg(test)]
mod tests;
