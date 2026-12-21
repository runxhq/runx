//! Verify signed OIDC ID tokens using ring and the configured issuer's keys.

use std::collections::BTreeMap;

use ring::signature::{
    ECDSA_P256_SHA256_FIXED, ED25519, RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents,
    UnparsedPublicKey,
};
use serde::Deserialize;
use serde_json::Value;

use super::{Discovery, Identity};
use crate::link::{digest, seal};

#[derive(Deserialize)]
pub(super) struct Keys {
    keys: Vec<Key>,
}

#[derive(Deserialize)]
struct Header {
    alg: String,
    kid: Option<String>,
    crit: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Key {
    kid: Option<String>,
    alg: Option<String>,
    #[serde(rename = "use")]
    purpose: Option<String>,
    key_ops: Option<Vec<String>>,
    #[serde(flatten)]
    material: Material,
}

#[derive(Deserialize)]
#[serde(tag = "kty")]
enum Material {
    #[serde(rename = "RSA")]
    Rsa { n: String, e: String },
    #[serde(rename = "EC")]
    Ec { crv: String, x: String, y: String },
    #[serde(rename = "OKP")]
    Okp { crv: String, x: String },
    #[serde(other)]
    Unsupported,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Many(Vec<String>),
}

#[derive(Deserialize)]
struct Claims {
    iss: String,
    sub: String,
    aud: Audience,
    azp: Option<String>,
    nonce: String,
    iat: i64,
    exp: i64,
    nbf: Option<i64>,
    auth_time: Option<i64>,
    #[serde(flatten)]
    additional: BTreeMap<String, Value>,
}

pub(super) fn verify(
    token: &str,
    discovery: &Discovery,
    client: &str,
    nonce: &str,
    keys: &Keys,
) -> Option<Identity> {
    if token.len() > 32_768 {
        return None;
    }
    let (message, signature) = token.rsplit_once('.')?;
    let (header, claims) = message.split_once('.')?;
    let header: Header = serde_json::from_slice(&seal::decode(header)?).ok()?;
    if header.crit.is_some()
        || !discovery
            .id_token_signing_alg_values_supported
            .contains(&header.alg)
    {
        return None;
    }
    let signature = seal::decode(signature)?;
    let mut candidates = keys.keys.iter().filter(|key| {
        header
            .kid
            .as_ref()
            .is_none_or(|kid| key.kid.as_ref() == Some(kid))
            && key.alg.as_ref().is_none_or(|alg| alg == &header.alg)
            && key
                .purpose
                .as_deref()
                .is_none_or(|purpose| purpose == "sig")
            && key
                .key_ops
                .as_ref()
                .is_none_or(|ops| ops.iter().any(|op| op == "verify"))
            && key.supports(&header.alg)
    });
    let key = candidates.next()?;
    if candidates.next().is_some() || !key.verifies(message.as_bytes(), &signature)? {
        return None;
    }
    let claims: Claims = serde_json::from_slice(&seal::decode(claims)?).ok()?;
    let correct_audience = match &claims.aud {
        Audience::One(audience) => audience == client,
        Audience::Many(audiences) => audiences.as_slice() == [client],
    };
    let now = crate::time::wall_millis() / 1000;
    if claims.iss != discovery.issuer
        || !correct_audience
        || claims.azp.as_deref().is_some_and(|party| party != client)
        || claims.exp <= now
        || claims.iat > now + 30
        || claims.exp < claims.iat
        || claims.nbf.is_some_and(|nbf| nbf > now)
        || claims.auth_time.is_some_and(|at| at > now + 30)
        || digest(&claims.nonce) != digest(nonce)
        || claims.sub.is_empty()
        || claims.sub.len() > 255
    {
        return None;
    }
    Some(Identity {
        issued: claims.iat,
        subject: claims.sub,
        claims: claims.additional,
        expires: claims.exp,
        authenticated: claims.auth_time,
    })
}

impl Key {
    fn supports(&self, alg: &str) -> bool {
        match (&self.material, alg) {
            (Material::Rsa { .. }, "RS256") => true,
            (Material::Ec { crv, .. }, "ES256") => crv == "P-256",
            (Material::Okp { crv, .. }, "EdDSA") => crv == "Ed25519",
            _ => false,
        }
    }

    fn verifies(&self, message: &[u8], signature: &[u8]) -> Option<bool> {
        let answer = match &self.material {
            Material::Rsa { n, e } => RsaPublicKeyComponents {
                n: seal::decode(n)?,
                e: seal::decode(e)?,
            }
            .verify(&RSA_PKCS1_2048_8192_SHA256, message, signature),
            Material::Ec { x, y, .. } => {
                let x = seal::decode(x)?;
                let y = seal::decode(y)?;
                if x.len() != 32 || y.len() != 32 {
                    return None;
                }
                let mut point = [0_u8; 65];
                point[0] = 4;
                point[1..33].copy_from_slice(&x);
                point[33..].copy_from_slice(&y);
                UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, point).verify(message, signature)
            }
            Material::Okp { x, .. } => {
                UnparsedPublicKey::new(&ED25519, seal::decode(x)?).verify(message, signature)
            }
            Material::Unsupported => return None,
        };
        Some(answer.is_ok())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::tests::{fixture_jwk, fixture_jwt, fixture_key};
    use super::*;

    #[test]
    fn admits_only_the_signed_identity_bound_to_this_request()
    -> Result<(), Box<dyn std::error::Error>> {
        let issuer = "https://example.test/identity";
        let discovery = serde_json::from_value(json!({
            "issuer": issuer, "authorization_endpoint": "https://example.test/auth",
            "token_endpoint": "https://example.test/token", "jwks_uri": "https://example.test/keys",
            "id_token_signing_alg_values_supported": ["EdDSA"],
        }))?;
        let key = fixture_key()?;
        let jwk = fixture_jwk(&key);
        let keys = serde_json::from_value(json!({"keys": [jwk.clone()]}))?;
        let header = json!({"alg": "EdDSA", "kid": "test"});
        let now = crate::time::wall_millis() / 1000;
        let claims = json!({"iss": issuer, "aud": "runx", "sub": "staff", "nonce": "once",
            "iat": now, "exp": now + 60, "auth_time": now, "azp": "runx"});
        let verify_token = |token: &str| verify(token, &discovery, "runx", "once", &keys);
        let valid = fixture_jwt(&key, &header, &claims);
        assert!(verify_token(&valid).is_some());

        for (field, value) in [
            ("iss", json!("https://different.example.test")),
            ("aud", json!(["runx", "other"])),
            ("nonce", json!("another-request")),
            ("exp", json!(now - 1)),
            ("iat", json!(now + 60)),
            ("nbf", json!(now + 60)),
            ("auth_time", json!(now + 60)),
            ("azp", json!("other")),
        ] {
            let mut changed = claims.clone();
            changed[field] = value;
            assert!(
                verify_token(&fixture_jwt(&key, &header, &changed)).is_none(),
                "{field}"
            );
        }
        let (body, encoded_signature) = valid.rsplit_once('.').ok_or("missing signature")?;
        let mut signature = seal::decode(encoded_signature).ok_or("malformed signature")?;
        signature[0] ^= 1;
        assert!(verify_token(&format!("{body}.{}", seal::encode(&signature))).is_none());
        for algorithm in ["none", "ES256"] {
            let untrusted_header = json!({"alg": algorithm, "kid": "test"});
            assert!(verify_token(&fixture_jwt(&key, &untrusted_header, &claims)).is_none());
        }
        let keyless = fixture_jwt(&key, &json!({"alg": "EdDSA"}), &claims);
        let second_key = fixture_key()?;
        let ambiguous = serde_json::from_value(json!({"keys": [jwk, fixture_jwk(&second_key)]}))?;
        assert!(verify(&keyless, &discovery, "runx", "once", &ambiguous).is_none());
        Ok(())
    }
}
