//! The OAuth code exchange and OIDC identity verification for one configured issuer.

mod token;

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use oauth2::basic::{
    BasicErrorResponse, BasicRevocationErrorResponse, BasicTokenIntrospectionResponse,
    BasicTokenType,
};
use oauth2::{
    AuthType, AuthUrl, AuthorizationCode, Client, ClientId, ClientSecret, CsrfToken,
    EndpointNotSet, EndpointSet, ExtraTokenFields, PkceCodeChallenge, PkceCodeVerifier,
    RedirectUrl, Scope, StandardRevocableToken, StandardTokenResponse, TokenUrl,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

#[derive(Debug, Deserialize, Serialize)]
struct TokenFields {
    id_token: String,
}
impl ExtraTokenFields for TokenFields {}

type Oidc = Client<
    BasicErrorResponse,
    StandardTokenResponse<TokenFields, BasicTokenType>,
    BasicTokenIntrospectionResponse,
    StandardRevocableToken,
    BasicRevocationErrorResponse,
    EndpointSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointSet,
>;

pub(super) struct Provider {
    pub issuer: String,
    pub origins: Vec<String>,
    pub client_id: String,
    pub client_secret: Option<ClientSecret>,
    pub additional_scopes: Vec<String>,
    pub callback: String,
    pub send: Transport,
}

#[derive(Deserialize)]
struct Discovery {
    issuer: String,
    authorization_endpoint: Url,
    token_endpoint: Url,
    jwks_uri: Url,
    id_token_signing_alg_values_supported: Vec<String>,
    token_endpoint_auth_methods_supported: Option<Vec<String>>,
}

pub(super) struct Pending {
    client: Oidc,
    verifier: PkceCodeVerifier,
    nonce: String,
    discovery: Discovery,
}

pub(super) struct Identity {
    pub issued: i64,
    pub subject: String,
    pub claims: BTreeMap<String, Value>,
    pub expires: i64,
    pub authenticated: Option<i64>,
}

type HttpFuture =
    Pin<Box<dyn Future<Output = Result<oauth2::HttpResponse, std::io::Error>> + Send>>;

pub(super) type Transport = Arc<dyn Fn(oauth2::HttpRequest) -> HttpFuture + Send + Sync>;

impl Provider {
    pub fn guarded(origins: &[String]) -> Transport {
        let origins: Arc<[String]> = Arc::from(origins);
        Arc::new(move |request| {
            let origins = Arc::clone(&origins);
            Box::pin(async move { Self::send(&origins, request).await })
        })
    }

    pub async fn start(&self, max_age: Option<i64>) -> Result<(Url, CsrfToken, Pending), String> {
        let refused = || "runx couldn't discover its configured sign-in provider.".to_owned();
        let mut endpoint = Url::parse(&self.issuer).map_err(|_| refused())?;
        endpoint.set_path(&format!(
            "{}/.well-known/openid-configuration",
            endpoint.path().trim_end_matches('/')
        ));
        let discovery: Discovery = self.get(&endpoint).await.map_err(|_| refused())?;
        if discovery.issuer != self.issuer {
            return Err(refused());
        }
        Self::check(&self.origins, &discovery.authorization_endpoint)?;
        Self::check(&self.origins, &discovery.token_endpoint)?;
        Self::check(&self.origins, &discovery.jwks_uri)?;
        let mut client: Oidc = Client::new(ClientId::new(self.client_id.clone()))
            .set_auth_uri(AuthUrl::from_url(discovery.authorization_endpoint.clone()))
            .set_token_uri(TokenUrl::from_url(discovery.token_endpoint.clone()))
            .set_redirect_uri(RedirectUrl::new(self.callback.clone()).map_err(|_| refused())?);
        client = match &self.client_secret {
            None => client.set_auth_type(AuthType::RequestBody),
            Some(secret) => {
                let methods = discovery.token_endpoint_auth_methods_supported.as_deref();
                let auth = if methods.is_none_or(|methods| {
                    methods.iter().any(|method| method == "client_secret_basic")
                }) {
                    AuthType::BasicAuth
                } else if methods.is_some_and(|methods| {
                    methods.iter().any(|method| method == "client_secret_post")
                }) {
                    AuthType::RequestBody
                } else {
                    return Err(
                        "The issuer doesn't support the configured client secret.".to_owned()
                    );
                };
                client.set_auth_type(auth).set_client_secret(secret.clone())
            }
        };
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let nonce = super::mint("nonce")?;
        let authorization = client
            .authorize_url(CsrfToken::new_random)
            .add_scope(Scope::new("openid".to_owned()))
            .add_scopes(self.additional_scopes.iter().cloned().map(Scope::new))
            .add_extra_param("nonce", nonce.clone())
            .set_pkce_challenge(challenge);
        let authorization = match max_age {
            Some(seconds) => authorization.add_extra_param("max_age", seconds.to_string()),
            None => authorization,
        };
        let (url, state) = authorization.url();
        Ok((
            url,
            state,
            Pending {
                client,
                verifier,
                nonce,
                discovery,
            },
        ))
    }

    pub async fn finish(&self, pending: Pending, code: String) -> Result<Identity, String> {
        let refused =
            || "runx couldn't verify this sign-in with its configured provider.".to_owned();
        let response = pending
            .client
            .exchange_code(AuthorizationCode::new(code))
            .set_pkce_verifier(pending.verifier)
            .request_async(&self.transport())
            .await
            .map_err(|_| refused())?;
        let keys: token::Keys = self
            .get(&pending.discovery.jwks_uri)
            .await
            .map_err(|_| refused())?;
        token::verify(
            &response.extra_fields().id_token,
            &pending.discovery,
            &self.client_id,
            &pending.nonce,
            &keys,
        )
        .ok_or_else(refused)
    }

    async fn get<T: serde::de::DeserializeOwned>(
        &self,
        endpoint: &Url,
    ) -> Result<T, std::io::Error> {
        let request = http::Request::builder()
            .uri(endpoint.as_str())
            .header(http::header::ACCEPT, "application/json")
            .body(Vec::new())
            .map_err(std::io::Error::other)?;
        let response = self.transport()(request).await?;
        if response.status() != http::StatusCode::OK {
            return Err(std::io::Error::other(
                "The identity endpoint declined the request.",
            ));
        }
        serde_json::from_slice(response.body()).map_err(std::io::Error::other)
    }

    fn transport(&self) -> impl Fn(oauth2::HttpRequest) -> HttpFuture + Send + Sync + use<> {
        let send = Arc::clone(&self.send);
        move |request| {
            let send = Arc::clone(&send);
            Box::pin(async move { send(request).await })
        }
    }

    pub(super) fn check(origins: &[String], endpoint: &Url) -> Result<(), String> {
        if endpoint.scheme() != "https"
            || endpoint.fragment().is_some()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || !origins.contains(&endpoint.origin().ascii_serialization())
        {
            return Err("An identity endpoint is outside the configured HTTPS origins.".to_owned());
        }
        crate::http::validate_http_url(endpoint.as_str(), false)
            .map_err(|_| "An identity endpoint is outside the public network.".to_owned())
    }

    async fn send(
        origins: &[String],
        request: oauth2::HttpRequest,
    ) -> Result<oauth2::HttpResponse, std::io::Error> {
        let error =
            || std::io::Error::other("The identity endpoint did not return a usable response.");
        let (parts, body) = request.into_parts();
        let url = Url::parse(&parts.uri.to_string()).map_err(|_| error())?;
        Self::check(origins, &url).map_err(std::io::Error::other)?;
        let client = crate::http::identity_http_client().map_err(std::io::Error::other)?;
        let mut reply = client
            .request(parts.method, url)
            .headers(parts.headers)
            .body(body)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|_| error())?;
        let mut builder = http::Response::builder().status(reply.status());
        if let Some(headers) = builder.headers_mut() {
            *headers = reply.headers().clone();
        }
        let mut body = Vec::new();
        while let Some(chunk) = reply.chunk().await.map_err(|_| error())? {
            if body.len() + chunk.len() > 256 * 1024 {
                return Err(error());
            }
            body.extend_from_slice(&chunk);
        }
        builder.body(body).map_err(|_| error())
    }
}
#[cfg(test)]
pub(super) mod tests {
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair as _};
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    use super::*;

    pub(in crate::link::sign_in) fn fixture_transport(
        send: impl Fn(oauth2::HttpRequest) -> Result<oauth2::HttpResponse, std::io::Error>
        + Send
        + Sync
        + 'static,
    ) -> Transport {
        Arc::new(move |request| Box::pin(std::future::ready(send(request))))
    }

    pub(in crate::link::sign_in) fn fixture_key() -> Result<Ed25519KeyPair, &'static str> {
        let private = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .map_err(|_| "couldn't make test key")?;
        Ed25519KeyPair::from_pkcs8(private.as_ref()).map_err(|_| "couldn't read test key")
    }

    pub(in crate::link::sign_in) fn fixture_jwk(key: &Ed25519KeyPair) -> Value {
        json!({"kid": "test", "kty": "OKP", "crv": "Ed25519", "alg": "EdDSA", "use": "sig",
            "x": crate::link::seal::encode(key.public_key().as_ref())})
    }

    pub(in crate::link::sign_in) fn fixture_jwt(
        key: &Ed25519KeyPair,
        header: &Value,
        claims: &Value,
    ) -> String {
        let encode = crate::link::seal::encode;
        let message = format!(
            "{}.{}",
            encode(header.to_string().as_bytes()),
            encode(claims.to_string().as_bytes())
        );
        let signature = key.sign(message.as_bytes());
        format!("{message}.{}", encode(signature.as_ref()))
    }

    #[tokio::test]
    async fn two_issuers_use_the_same_discovery_code_exchange_and_signature_verifier()
    -> Result<(), Box<dyn std::error::Error>> {
        for issuer in ["https://one.example.test", "https://two.example.test/oidc"] {
            check(issuer, false).await?;
            check(issuer, true).await?;
        }
        Ok(())
    }

    async fn check(issuer: &str, wrong_audience: bool) -> Result<(), Box<dyn std::error::Error>> {
        let key = fixture_key()?;
        let issuer = Url::parse(issuer)?;
        let confidential = issuer.path() == "/oidc";
        let two = issuer.clone();
        let nonce = Arc::new(Mutex::new(String::new()));
        let received = Arc::clone(&nonce);
        let provider = Provider {
            origins: vec![issuer.origin().ascii_serialization()],
            issuer: issuer.to_string(),
            client_id: "runx-browser".to_owned(),
            client_secret: confidential
                .then(|| ClientSecret::new("synthetic-test-value".to_owned())),
            additional_scopes: confidential
                .then(|| "groups".to_owned())
                .into_iter()
                .collect(),
            callback: "https://runx.example.test/link/sign-in/callback".to_owned(),
            send: fixture_transport(move |request| {
                let endpoint = request.uri().path();
                let base = two.as_str().trim_end_matches('/');
                let body = if endpoint.ends_with("/.well-known/openid-configuration") {
                    json!({
                        "issuer": two,
                        "authorization_endpoint": format!("{base}/authorize"),
                        "token_endpoint": format!("{base}/token"),
                        "jwks_uri": format!("{base}/keys"),
                        "response_types_supported": ["code"],
                        "subject_types_supported": ["public"],
                        "id_token_signing_alg_values_supported": ["EdDSA"],
                        "token_endpoint_auth_methods_supported": if confidential { ["client_secret_post"] } else { ["none"] },
                    })
                } else if endpoint.ends_with("/keys") {
                    json!({ "keys": [fixture_jwk(&key)] })
                } else if endpoint.ends_with("/token") {
                    let fields: BTreeMap<_, _> = url::form_urlencoded::parse(request.body())
                        .into_owned()
                        .collect();
                    assert_eq!(fields.get("code").map(String::as_str), Some("test-code"));
                    assert_eq!(
                        fields.get("client_id").map(String::as_str),
                        Some("runx-browser")
                    );
                    assert_eq!(
                        fields.get("client_secret").map(String::as_str),
                        confidential.then_some("synthetic-test-value"),
                    );
                    assert!(
                        fields
                            .get("code_verifier")
                            .is_some_and(|value| !value.is_empty())
                    );
                    let time = crate::time::wall_millis() / 1000;
                    let claims = json!({
                        "iss": two,
                        "aud": if wrong_audience { "unrelated" } else { "runx-browser" },
                        "sub": "staff-subject", "iat": time, "exp": time + 1800, "auth_time": time,
                        "nonce": *received.lock().map_err(|_| std::io::Error::other("poisoned test nonce"))?,
                        "groups": ["staff"],
                    });
                    json!({"access_token": "unused-test-token", "token_type": "bearer",
                        "id_token": fixture_jwt(&key, &json!({"alg": "EdDSA", "kid": "test"}), &claims)})
                } else {
                    return Err(std::io::Error::other("Unexpected provider endpoint"));
                };
                http::Response::builder()
                    .header(http::header::CONTENT_TYPE, "application/json")
                    .body(body.to_string().into_bytes())
                    .map_err(std::io::Error::other)
            }),
        };
        let (start, _, pending) = provider.start(confidential.then_some(300)).await?;
        assert!(
            start
                .query_pairs()
                .any(|(name, value)| name == "code_challenge_method" && value == "S256")
        );
        let scopes = if confidential {
            "openid groups"
        } else {
            "openid"
        };
        assert!(
            start
                .query_pairs()
                .any(|(name, value)| name == "scope" && value == scopes)
        );
        assert_eq!(
            start
                .query_pairs()
                .find(|(name, _)| name == "max_age")
                .map(|(_, value)| value.into_owned()),
            confidential.then(|| "300".to_owned()),
        );
        *nonce.lock().map_err(|_| "poisoned test nonce")? = start
            .query_pairs()
            .find(|(key, _)| key == "nonce")
            .ok_or("absent nonce")?
            .1
            .into_owned();
        let signed_in = provider.finish(pending, "test-code".to_owned()).await;
        if wrong_audience {
            assert!(signed_in.is_err());
        } else {
            let identity = signed_in?;
            assert_eq!(identity.subject, "staff-subject");
            assert_eq!(identity.claims.get("groups"), Some(&json!(["staff"])));
        }
        Ok(())
    }
}
