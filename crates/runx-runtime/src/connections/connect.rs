//! Making a connection through runx.ai (`plans/connections.md`, "Between
//! runx and runx.ai"). This home makes a PKCE verifier and keeps it, starts
//! the connection at runx.ai with the verifier's challenge and its connect
//! key, and collects once the person consents: runx.ai exchanges the code
//! with the app's secret and this home's verifier, and answers with the
//! tokens, which it never stores.

use base64::Engine as _;
use ring::rand::SecureRandom as _;
use serde::{Deserialize, Serialize};

use super::{ConnectKey, Facts, Tokens};
use crate::http::{HttpMethod, RuntimeHttpTransport};
use crate::paths::RunxPaths;

/// A connection waiting on the person, as this home keeps it until it's
/// collected or its time passes. Its `Debug` leaves the verifier out.
#[derive(Clone, Serialize, Deserialize)]
pub struct Pending {
    /// runx.ai's id for it, which the connection keeps.
    pub id: String,
    pub connector: String,
    /// The runx scopes it was asked for; none asks for the whole connector.
    pub scopes: Vec<String>,
    /// runx.ai's API it was started at.
    pub api: String,
    pub authorization_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    verifier: String,
}

impl std::fmt::Debug for Pending {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Pending")
            .field("id", &self.id)
            .field("connector", &self.connector)
            .finish_non_exhaustive()
    }
}

/// What collecting a pending connection found.
pub enum Collected {
    /// The person hasn't consented yet: ask again after this long.
    Waiting { poll_after_ms: Option<u64> },
    /// Consented: the tokens, the ticket a refresh carries, runx.ai's app it
    /// was made through, and what runx schedules refreshes by.
    Ready {
        tokens: Tokens,
        ticket: String,
        app: String,
        facts: Facts,
    },
    /// Its time passed, or the person refused; it's forgotten here.
    Ended(String),
}

fn pending_path(paths: &RunxPaths, id: &str) -> Result<std::path::PathBuf, String> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        return Err(format!("{id} isn't a connection's id"));
    }
    Ok(paths
        .home()
        .join("connections")
        .join("pending")
        .join(format!("{id}.json")))
}

/// The pending connection `id`, when this home started it.
///
/// # Errors
///
/// Returns why it couldn't be read.
pub fn pending(paths: &RunxPaths, id: &str) -> Result<Option<Pending>, String> {
    let path = pending_path(paths, id)?;
    let Some(bytes) = crate::private_file::read_private(&path, 64 * 1024)
        .map_err(|fault| format!("{}: {fault}", path.display()))?
    else {
        return Ok(None);
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// Forget the pending connection `id`.
pub fn forget_pending(paths: &RunxPaths, id: &str) {
    if let Ok(path) = pending_path(paths, id) {
        let _ = std::fs::remove_file(path);
    }
}

/// What starting a connection sends runx.ai: the connector and the scopes
/// asked for, the verifier's challenge, and this home's connect key.
#[must_use]
pub fn start_body(
    connector: &serde_json::Value,
    scopes: &[String],
    challenge: &str,
    key: &str,
) -> String {
    serde_json::json!({
        "connector": connector,
        "scopes": scopes,
        "code_challenge": challenge,
        "code_challenge_method": "S256",
        "key": key,
    })
    .to_string()
}

/// A new PKCE verifier and its S256 challenge.
///
/// # Errors
///
/// Returns why there was no randomness.
pub fn verifier() -> Result<(String, String), String> {
    let mut bytes = [0_u8; 32];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "no randomness for a verifier".to_owned())?;
    let verifier = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()).as_ref());
    Ok((verifier, challenge))
}

/// Keep a connection runx.ai started, from its answer `{connection,
/// authorization_url, expires_at}`.
///
/// # Errors
///
/// Returns why the answer isn't runx.ai's, or it couldn't be kept.
pub fn keep_pending(
    paths: &RunxPaths,
    connector: &str,
    scopes: Vec<String>,
    api: &str,
    verifier: String,
    answer: &serde_json::Value,
) -> Result<Pending, String> {
    let text = |key: &str| {
        answer
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    let (Some(id), Some(authorization_url)) = (text("connection"), text("authorization_url"))
    else {
        return Err("runx.ai's answer names no connection or authorization URL".to_owned());
    };
    let pending = Pending {
        id,
        connector: connector.to_owned(),
        scopes,
        api: api.to_owned(),
        authorization_url,
        expires_at: text("expires_at"),
        verifier,
    };
    let path = pending_path(paths, &pending.id)?;
    if let Some(parent) = path.parent() {
        crate::private_file::ensure_private_directory(parent)
            .map_err(|fault| format!("{}: {fault}", parent.display()))?;
    }
    let bytes = serde_json::to_vec_pretty(&pending).map_err(|error| error.to_string())?;
    crate::private_file::replace_private(&path, &bytes)
        .map_err(|fault| format!("{}: {fault}", path.display()))?;
    Ok(pending)
}

/// Ask runx.ai for `pending`'s tokens, signed by this home's key.
///
/// # Errors
///
/// Returns why runx.ai couldn't be asked, or its answer read.
pub fn collect(
    paths: &RunxPaths,
    transport: &(dyn RuntimeHttpTransport + Send + Sync),
    key: &ConnectKey,
    pending: &Pending,
) -> Result<Collected, String> {
    let path = format!("/v1/connections/{}/collect", pending.id);
    let body = serde_json::json!({"code_verifier": pending.verifier}).to_string();
    let response = transport
        .send(key.signed(HttpMethod::Post, &pending.api, &path, body)?)
        .map_err(|error| format!("asking runx.ai for the connection: {error}"))?;
    let answer: serde_json::Value = serde_json::from_str(&response.body).unwrap_or_default();
    match response.status {
        200 => {
            let tokens = answer
                .get("tokens")
                .cloned()
                .ok_or("runx.ai's answer holds no tokens")?;
            let text = |key: &str| answer.get(key).and_then(serde_json::Value::as_str);
            let ticket = text("ticket")
                .ok_or("runx.ai's answer holds no ticket")?
                .to_owned();
            let app = text("app")
                .ok_or("runx.ai's answer names no app")?
                .to_owned();
            let facts = answer
                .get("facts")
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|error| format!("runx.ai's facts: {error}"))?
                .unwrap_or_default();
            Ok(Collected::Ready {
                tokens: Tokens::from_answer(tokens)?,
                ticket,
                app,
                facts,
            })
        }
        202 => Ok(Collected::Waiting {
            poll_after_ms: answer
                .get("poll_after_ms")
                .and_then(serde_json::Value::as_u64),
        }),
        404 | 410 => {
            forget_pending(paths, &pending.id);
            Ok(Collected::Ended(
                answer
                    .get("why")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("the connection's time passed before it was collected")
                    .to_owned(),
            ))
        }
        status => Err(format!(
            "runx.ai answered {status}: {}",
            answer
                .get("why")
                .or_else(|| answer.get("error"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
        )),
    }
}
