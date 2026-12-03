//! Service records: `runx.service.v1`.
//!
//! A service record holds one provider's facts once: its APIs and how each
//! takes a credential, who a credential belongs to, its OAuth authorization,
//! and the operations connectors reach. Each fact cites the page it came from,
//! and each page says when it was last checked. A connector keeps runx's own
//! layer and names the service operation each request calls; the connector
//! compiler joins the two. Nothing here is runx's: another product can read
//! the same record.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::Value;

use crate::connector::ids::identifier;
use crate::connector::{HttpMethod, OperationName, is_publisher_namespace};
use crate::schema::{IsoDate, NonEmptyString, NonEmptyVec, RunxSchema, SchemaMapKey};

/// A service's name: the registry namespace its connectors are published
/// under, such as `github` or `national-weather-service`.
pub const SERVICE_NAME_PATTERN: &str = "^[a-z0-9](?:[a-z0-9-]{0,62}[a-z0-9])?$";
/// A key inside one record: a source's id or an API's name.
pub const SERVICE_KEY_PATTERN: &str = "^[a-z][a-z0-9-]{0,63}$";

fn is_service_key(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

identifier!(
    /// A service's name: `github`, `google`, `national-weather-service`.
    ServiceName,
    SERVICE_NAME_PATTERN,
    64,
    is_publisher_namespace,
    "service name"
);
identifier!(
    /// A key inside one service record: a source's id or an API's name.
    ServiceKey,
    SERVICE_KEY_PATTERN,
    64,
    is_service_key,
    "service key"
);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum ServiceSchema {
    #[serde(rename = "runx.service.v1")]
    V1,
}

/// One provider's facts, each citing the page it came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.service.v1")]
pub struct ServiceRecord {
    pub schema: ServiceSchema,
    pub name: ServiceName,
    /// Its display name, such as "GitHub".
    pub title: NonEmptyString,
    /// The pages its facts come from, by id.
    pub sources: BTreeMap<ServiceKey, ServiceSource>,
    /// Each API it offers, by name.
    pub apis: BTreeMap<ServiceKey, ServiceApi>,
    /// The request that names the account a credential belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<ServiceIdentity>,
    /// How a person grants an app access to their account, when the service
    /// offers OAuth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization: Option<ServiceAuthorization>,
    /// The operations connectors reach, by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub operations: BTreeMap<OperationName, ServiceOperation>,
}

/// A page a fact comes from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ServiceSource {
    /// The page, an `https` URL.
    pub url: NonEmptyString,
    /// The day someone last read it and found it still says what the record
    /// cites it for.
    pub checked: IsoDate,
}

/// An API: where its requests go and how it takes a credential.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ServiceApi {
    /// The origin every request goes to, `https://api.github.com`. A label
    /// the account chooses is a `{name}` placeholder:
    /// `https://{account}.app.n8n.cloud`.
    pub origin: NonEmptyString,
    /// Each way it takes a credential. An API that needs none lists none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub takes: Vec<CredentialPresentation>,
    /// The API it serves the same operations as, on another origin, as a
    /// sandbox does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirrors: Option<ServiceKey>,
    pub source: ServiceKey,
}

/// How a request presents a credential.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum CredentialPresentation {
    /// `Authorization: Bearer <token>`.
    Bearer,
    /// The whole value of a named header.
    Header { name: NonEmptyString },
    /// HTTP basic authentication.
    Basic,
    /// A short-lived bearer token from the OAuth 2 client credentials grant
    /// at `token_endpoint`.
    Oauth2ClientCredentials { token_endpoint: NonEmptyString },
    /// An OAuth 1.0a signature.
    Oauth1,
    /// The request's whole URL is the secret, as a webhook's is.
    Url,
    /// A field of the JSON body, at `pointer` (RFC 6901).
    Body { pointer: NonEmptyString },
}

/// The request that names whose credential it is, sent with the credential.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ServiceIdentity {
    /// An `https` URL on one of the record's APIs.
    pub url: NonEmptyString,
    /// Where the answer holds the account's stable id, as a dotted path.
    pub id: NonEmptyString,
    /// Where the answer holds the account's name, as a dotted path.
    pub login: NonEmptyString,
    /// The provider's own scopes it runs under, under OAuth, as an
    /// operation's are.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<ScopeSet>,
    pub source: ServiceKey,
}

/// OAuth 2: how a person grants an app access, and how the grant lives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ServiceAuthorization {
    /// Where the person consents (RFC 8414's names, here and below).
    pub authorization_endpoint: NonEmptyString,
    /// Where a code and a refresh token are exchanged.
    pub token_endpoint: NonEmptyString,
    /// Where a grant is revoked, when the provider offers it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation: Option<ServiceRevocation>,
    /// How the token endpoint authenticates the app.
    pub client_authentication: ClientAuthentication,
    /// Whether the provider checks a PKCE challenge (S256).
    pub pkce: bool,
    /// The authorize parameter the scopes go in. Slack takes a person's own
    /// scopes as `user_scope`.
    pub scope_parameter: ScopeParameter,
    pub scope_separator: ScopeSeparator,
    /// Parameters every authorization carries, such as Google's offline
    /// access.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub authorize_parameters: BTreeMap<String, String>,
    /// Scopes an authorization asks for so its grant gets a refresh token,
    /// such as Cloudflare's `offline_access`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub offline_scopes: Vec<NonEmptyString>,
    /// Where the token answer holds the person's token, as a dotted path,
    /// when not at its top: Slack's `authed_user`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_at: Option<NonEmptyString>,
    /// How a grant lives.
    pub grant: ServiceGrant,
    /// How a grant lives once an app turns on the provider's expiring
    /// tokens, where the provider offers them. Which an app uses is the
    /// app's own setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expiring_grant: Option<ServiceGrant>,
    /// The provider keeps one grant per account for the app: a new consent
    /// joins it, and revoking any of its tokens ends all of it.
    #[serde(default, skip_serializing_if = "crate::schema::is_default")]
    pub combined_grant: bool,
    /// The pages these facts come from.
    pub sources: NonEmptyVec<ServiceKey>,
}

/// Where and how a grant is revoked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ServiceRevocation {
    pub endpoint: NonEmptyString,
    pub protocol: RevokeProtocol,
}

/// How a provider takes a revoke.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum RevokeProtocol {
    /// RFC 7009: the token posted as a form, the app authenticated.
    Rfc7009,
    /// GitHub's: `DELETE` the app's grant, basic-authenticated as the app,
    /// with the token in a JSON body.
    Github,
    /// Slack's `auth.revoke`, called with the token itself.
    Slack,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClientAuthentication {
    /// `client_secret_basic`.
    Basic,
    /// `client_secret_post`.
    Post,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScopeParameter {
    Scope,
    UserScope,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum ScopeSeparator {
    #[serde(rename = " ")]
    Space,
    #[serde(rename = ",")]
    Comma,
}

/// How a grant lives: by its refresh token when the provider gives one, and
/// otherwise by its access token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ServiceGrant {
    /// The token answer carries a refresh token.
    pub refreshes: bool,
    /// Each refresh gives a new refresh token and ends the old one.
    #[serde(default, skip_serializing_if = "crate::schema::is_default")]
    pub rotates: bool,
    /// How long an old refresh token still works after a refresh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grace_seconds: Option<u32>,
    /// How long an access token lasts, when it ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_seconds: Option<u32>,
    /// When the grant ends, when it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifetime: Option<GrantLifetime>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct GrantLifetime {
    pub kind: GrantLifetimeKind,
    pub seconds: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum GrantLifetimeKind {
    /// It ends after this long unused.
    Idle,
    /// It ends this long after it's issued, used or not.
    Fixed,
}

/// One operation a connector reaches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ServiceOperation {
    /// The API it's on.
    pub api: ServiceKey,
    pub method: HttpMethod,
    /// The path on the API's origin, a `{name}` placeholder for each part the
    /// caller fills in: `/repos/{owner}/{repo}/issues/{issue_number}`.
    pub path: NonEmptyString,
    /// The provider's own scopes it runs under, under OAuth. Each set is one
    /// way to run it, needing all of its scopes; any one set lets it run, as
    /// far as its scopes reach. A provider that lists several scopes any of
    /// which will do has one set per scope.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<ScopeSet>,
    /// The pages these facts come from.
    pub sources: NonEmptyVec<ServiceKey>,
}

/// Scopes needed together.
pub type ScopeSet = NonEmptyVec<NonEmptyString>;

/// What makes a record's facts disagree with each other.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ServiceRecordError {
    #[error("{at} cites source '{source_id}', which the record doesn't list")]
    UnknownSource { at: String, source_id: String },
    #[error("operation '{operation}' is on API '{api}', which the record doesn't list")]
    UnknownApi { operation: String, api: String },
    #[error("source '{source_id}' cites no fact")]
    UncitedSource { source_id: String },
    #[error("{at} is not an https URL: {value}")]
    NotHttps { at: String, value: String },
    #[error("API '{api}' origin is not an https origin: {value}")]
    NotOrigin { api: String, value: String },
    #[error("operation '{operation}' path is not a path: {value}")]
    NotPath { operation: String, value: String },
    #[error("the identity request {url} is on none of the record's APIs")]
    IdentityOffApi { url: String },
    #[error("API '{api}' mirrors '{mirrored}', which is no API of the record's own")]
    UnknownMirror { api: String, mirrored: String },
}

impl ServiceRecord {
    /// Every fact cites a listed page and every page is cited; every URL is
    /// `https`; each API is an origin; each operation is a path on a listed
    /// API; the identity request goes to one of the APIs.
    pub fn check(&self) -> Result<(), Vec<ServiceRecordError>> {
        let mut errors = Vec::new();
        let mut cited = BTreeSet::new();
        let mut cite = |at: String, source: &ServiceKey, errors: &mut Vec<ServiceRecordError>| {
            if self.sources.contains_key(source) {
                cited.insert(source.as_str().to_owned());
            } else {
                errors.push(ServiceRecordError::UnknownSource {
                    at,
                    source_id: source.to_string(),
                });
            }
        };
        let https = |at: String, value: &str, errors: &mut Vec<ServiceRecordError>| {
            if !is_https_url(value) {
                errors.push(ServiceRecordError::NotHttps {
                    at,
                    value: value.to_owned(),
                });
            }
        };
        for (id, source) in &self.sources {
            https(format!("source '{id}'"), source.url.as_str(), &mut errors);
        }
        for (name, api) in &self.apis {
            cite(format!("API '{name}'"), &api.source, &mut errors);
            if !is_https_origin(api.origin.as_str()) {
                errors.push(ServiceRecordError::NotOrigin {
                    api: name.to_string(),
                    value: api.origin.to_string(),
                });
            }
            if let Some(mirrored) = &api.mirrors
                && (mirrored == name
                    || self
                        .apis
                        .get(mirrored)
                        .is_none_or(|target| target.mirrors.is_some()))
            {
                errors.push(ServiceRecordError::UnknownMirror {
                    api: name.to_string(),
                    mirrored: mirrored.to_string(),
                });
            }
            for presentation in &api.takes {
                if let CredentialPresentation::Oauth2ClientCredentials { token_endpoint } =
                    presentation
                {
                    https(
                        format!("API '{name}' token endpoint"),
                        token_endpoint.as_str(),
                        &mut errors,
                    );
                }
            }
        }
        if let Some(identity) = &self.identity {
            cite(
                "the identity request".to_owned(),
                &identity.source,
                &mut errors,
            );
            https(
                "the identity request".to_owned(),
                identity.url.as_str(),
                &mut errors,
            );
            if !self
                .apis
                .values()
                .any(|api| origin_serves(api.origin.as_str(), identity.url.as_str()))
            {
                errors.push(ServiceRecordError::IdentityOffApi {
                    url: identity.url.to_string(),
                });
            }
        }
        if let Some(authorization) = &self.authorization {
            for source in authorization.sources.iter() {
                cite("the authorization".to_owned(), source, &mut errors);
            }
            https(
                "the authorization endpoint".to_owned(),
                authorization.authorization_endpoint.as_str(),
                &mut errors,
            );
            https(
                "the token endpoint".to_owned(),
                authorization.token_endpoint.as_str(),
                &mut errors,
            );
            if let Some(revocation) = &authorization.revocation {
                https(
                    "the revocation endpoint".to_owned(),
                    revocation.endpoint.as_str(),
                    &mut errors,
                );
            }
        }
        for (name, operation) in &self.operations {
            for source in operation.sources.iter() {
                cite(format!("operation '{name}'"), source, &mut errors);
            }
            if !self.apis.contains_key(&operation.api) {
                errors.push(ServiceRecordError::UnknownApi {
                    operation: name.to_string(),
                    api: operation.api.to_string(),
                });
            }
            if !is_path(operation.path.as_str()) {
                errors.push(ServiceRecordError::NotPath {
                    operation: name.to_string(),
                    value: operation.path.to_string(),
                });
            }
        }
        for id in self.sources.keys() {
            if !cited.contains(id.as_str()) {
                errors.push(ServiceRecordError::UncitedSource {
                    source_id: id.to_string(),
                });
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// The record's digest: its canonical JSON, so its YAML's layout and
    /// comments don't change it.
    ///
    /// # Errors
    ///
    /// Returns an error when the record doesn't serialize.
    pub fn digest(
        &self,
    ) -> Result<crate::connector::Digest, crate::connector::ConnectorDigestError> {
        crate::connector::stable_digest(self)
    }

    /// The API an operation is on, and the operation.
    #[must_use]
    pub fn operation(&self, name: &str) -> Option<(&ServiceApi, &ServiceOperation)> {
        let operation = self.operations.get(name)?;
        Some((self.apis.get(&operation.api)?, operation))
    }
}

/// `https://` and then a host, a path or both, with no whitespace.
fn is_https_url(value: &str) -> bool {
    value
        .strip_prefix("https://")
        .is_some_and(|rest| !rest.is_empty() && !rest.chars().any(char::is_whitespace))
}

/// `https://` and a host whose labels are lowercase letters, digits and
/// hyphens, or `{name}` placeholders, with no path, query or port.
fn is_https_origin(value: &str) -> bool {
    value.strip_prefix("https://").is_some_and(|host| {
        !host.is_empty()
            && host.split('.').count() >= 2
            && host.split('.').all(|label| {
                let placeholder = label
                    .strip_prefix('{')
                    .and_then(|inner| inner.strip_suffix('}'))
                    .is_some_and(|name| {
                        !name.is_empty()
                            && name
                                .bytes()
                                .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
                    });
                placeholder
                    || (!label.is_empty()
                        && !label.starts_with('-')
                        && !label.ends_with('-')
                        && label.bytes().all(|byte| {
                            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                        }))
            })
    })
}

/// Whether `url` is a request to `origin`, a placeholder label matching any
/// one label.
fn origin_serves(origin: &str, url: &str) -> bool {
    let (Some(origin_host), Some(rest)) = (
        origin.strip_prefix("https://"),
        url.strip_prefix("https://"),
    ) else {
        return false;
    };
    let url_host = rest.split(['/', '?']).next().unwrap_or_default();
    let origin_labels: Vec<&str> = origin_host.split('.').collect();
    let url_labels: Vec<&str> = url_host.split('.').collect();
    origin_labels.len() == url_labels.len()
        && origin_labels
            .iter()
            .zip(&url_labels)
            .all(|(origin, url)| origin.starts_with('{') || origin == url)
}

/// `/` and then printable characters with no whitespace, `?` or `#`.
fn is_path(value: &str) -> bool {
    value.starts_with('/')
        && value
            .chars()
            .all(|character| character.is_ascii_graphic() && character != '?' && character != '#')
}

#[cfg(test)]
mod tests;
