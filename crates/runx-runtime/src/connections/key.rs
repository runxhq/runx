//! This home's connect key: an Ed25519 key it keeps for runx.ai alone. A
//! connection gives runx.ai its public half when it starts, and every
//! later request for that connection is signed by it, so a refresh token
//! taken from somewhere gets nothing from runx.ai without this key.

use base64::Engine as _;
use ring::signature::{Ed25519KeyPair, KeyPair as _};

use crate::http::{HttpMethod, RuntimeHttpHeader, RuntimeHttpRequest};
use crate::paths::RunxPaths;

/// The words a runx signs for a request to runx.ai: when, the method and
/// path, and the SHA-256 of the body.
#[must_use]
pub fn connect_signature_words(time: &str, method: &str, path: &str, body: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, body);
    format!(
        "runx-connect-1\n{time}\n{method} {path}\n{}",
        runx_contracts::hex_lower(digest.as_ref())
    )
}

/// The home's connect key.
pub struct ConnectKey(Ed25519KeyPair);

impl ConnectKey {
    /// The home's key, made the first time it's needed.
    ///
    /// # Errors
    ///
    /// Returns why it couldn't be read or made.
    pub fn of(paths: &RunxPaths) -> Result<Self, String> {
        let path = paths.home().join("connections").join("key.p8");
        let encoded = match crate::private_file::read_private(&path, 4_096)
            .map_err(|fault| format!("{}: {fault}", path.display()))?
        {
            Some(kept) => String::from_utf8(kept).map_err(|error| error.to_string())?,
            None => {
                let made = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new())
                    .map_err(|_| "no randomness for a connect key".to_owned())?;
                let encoded =
                    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(made.as_ref());
                crate::private_file::ensure_private_directory(
                    path.parent().unwrap_or(paths.home()),
                )
                .map_err(|fault| format!("{}: {fault}", path.display()))?;
                // Two processes making it at once keep the first one written.
                if !crate::private_file::create_private_new(&path, encoded.as_bytes())
                    .map_err(|fault| format!("{}: {fault}", path.display()))?
                {
                    return Self::of(paths);
                }
                encoded
            }
        };
        Self::from_pkcs8(encoded.trim())
    }

    /// A key kept as base64url PKCS#8.
    ///
    /// # Errors
    ///
    /// Returns why it isn't an Ed25519 key.
    pub fn from_pkcs8(encoded: &str) -> Result<Self, String> {
        let pkcs8 = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| "the connect key isn't base64url".to_owned())?;
        Ed25519KeyPair::from_pkcs8(&pkcs8)
            .map(Self)
            .map_err(|_| "the connect key isn't an Ed25519 key".to_owned())
    }

    /// Its public half, base64url.
    #[must_use]
    pub fn public(&self) -> String {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(self.0.public_key().as_ref())
    }

    /// A JSON request to runx.ai's `api` at `path`, signed now.
    ///
    /// # Errors
    ///
    /// Returns why `api` isn't an address.
    pub fn signed(
        &self,
        method: HttpMethod,
        api: &str,
        path: &str,
        body: String,
    ) -> Result<RuntimeHttpRequest, String> {
        let time = crate::time::iso8601_from_unix_millis(crate::time::wall_millis());
        let words = connect_signature_words(&time, method.as_str(), path, body.as_bytes());
        let signature = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(self.0.sign(words.as_bytes()).as_ref());
        Ok(RuntimeHttpRequest {
            method,
            url: format!("{}{path}", api.trim_end_matches('/')),
            headers: vec![
                RuntimeHttpHeader::new("content-type", "application/json"),
                RuntimeHttpHeader::new("accept", "application/json"),
                RuntimeHttpHeader::new("runx-key", self.public()),
                RuntimeHttpHeader::new("runx-time", time),
                RuntimeHttpHeader::secret("runx-signature", signature),
            ],
            body: Some(body.into()),
        })
    }
}
