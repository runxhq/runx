//! Service record parsing: `runx.service.v1` from YAML, checked whole.

use std::collections::BTreeSet;

use serde_json::Value;

use runx_contracts::connector::{
    ConnectorManifest, HttpAuth, Implementation, PrincipalRequest, SessionAuth, Template,
};
use runx_contracts::schema::NonEmptyString;
use runx_contracts::service::{CredentialPresentation, ServiceRecord};

use crate::{ParseError, ValidationError};

pub fn parse_service_record(yaml: &str) -> Result<ServiceRecord, ParseError> {
    crate::yaml::parse_yaml_document(yaml)
}

/// A record whose facts agree: every one cites a listed page, every page is
/// cited, and every URL, origin and path is one.
///
/// # Errors
///
/// Returns every disagreement, each naming what it concerns.
pub fn validate_service_record(
    record: ServiceRecord,
) -> Result<ServiceRecord, Vec<ValidationError>> {
    match record.check() {
        Ok(()) => Ok(record),
        Err(errors) => Err(errors
            .into_iter()
            .map(|error| ValidationError::InvalidField {
                field: format!("service '{}'", record.name),
                message: error.to_string(),
            })
            .collect()),
    }
}

/// Whether `manifest` states only what its service record holds: each HTTP
/// request calls one of the record's operations, with its method, on its
/// path, toward hosts the record's APIs serve, presenting a credential as
/// that API takes one; the account a credential belongs to is read as the
/// record's identity request reads it; and each operation's provider scopes
/// run what it calls and ask for nothing it doesn't.
///
/// # Errors
///
/// Returns every disagreement, each naming the field it concerns.
pub fn check_connector_against_service(
    manifest: &ConnectorManifest,
    record: &ServiceRecord,
) -> Result<(), Vec<ValidationError>> {
    let mut errors = Vec::new();
    let mut push = |field: String, message: String| {
        errors.push(ValidationError::InvalidField { field, message });
    };
    if manifest.service.as_ref() != Some(&record.name) {
        push(
            "service".to_owned(),
            format!("names no service, or not '{}'", record.name),
        );
    }
    // Every host a connector names is one the record's APIs serve: a host that
    // only overlaps one (`*.example.com` beside `api.example.com`) also names others.
    let served = |host: &str| {
        record
            .apis
            .values()
            .any(|api| host_within(origin_host(api.origin.as_str()), host))
    };
    if let Some(delegated) = &manifest.auth.delegated {
        check_principal(
            "auth.delegated.principal",
            &delegated.principal,
            record,
            &mut push,
        );
    }
    if let Some(SessionAuth::Command { principal, .. }) = &manifest.auth.session {
        check_principal("auth.session.principal", principal, record, &mut push);
    }
    for (name, credential) in &manifest.auth.credentials {
        for host in &credential.audience {
            if !served(host.as_str()) {
                push(
                    format!("auth.credentials.{name}.audience"),
                    format!("'{host}' is served by none of the record's APIs"),
                );
            }
        }
    }
    for (name, operation) in &manifest.operations {
        let at = format!("operations.{name}");
        let mut called = Vec::new();
        for call in &operation.calls {
            match record.operation(call.as_str()) {
                Some(found) => called.push(found),
                None => push(
                    format!("{at}.calls"),
                    format!("'{call}' is no operation of the record's"),
                ),
            }
        }
        if let Some(Implementation::Http(http)) = &operation.implementation {
            for host in http.allowed_hosts.iter() {
                if !served(host.as_str()) {
                    push(
                        format!("{at}.implementation.http.allowed_hosts"),
                        format!("'{host}' is served by none of the record's APIs"),
                    );
                }
            }
            let requests = http
                .requests
                .iter()
                .chain(http.preconditions.iter().map(|readback| &readback.request))
                .chain(http.readbacks.iter().map(|readback| &readback.request));
            for request in requests {
                let field = format!("{at}.implementation.http.requests.{}", request.id);
                let Some(call) = &request.calls else {
                    push(
                        field,
                        "names no operation of the record's it calls".to_owned(),
                    );
                    continue;
                };
                let Some((api, service_operation)) = record.operation(call.as_str()) else {
                    push(
                        field,
                        format!("calls '{call}', no operation of the record's"),
                    );
                    continue;
                };
                if request.http_method != service_operation.method {
                    push(
                        field.clone(),
                        format!(
                            "calls '{call}', a {:?}, with {:?}",
                            service_operation.method, request.http_method
                        ),
                    );
                }
                let url_is_secret = http
                    .auth
                    .values()
                    .any(|presentation| matches!(presentation, HttpAuth::Url { .. }));
                if !url_shapes_agree(
                    &request.url,
                    api.origin.as_str(),
                    service_operation.path.as_str(),
                    url_is_secret,
                ) {
                    push(
                        field.clone(),
                        format!(
                            "its URL isn't '{call}''s {}{}",
                            api.origin, service_operation.path
                        ),
                    );
                }
                if !http
                    .allowed_hosts
                    .iter()
                    .any(|host| host_matches(origin_host(api.origin.as_str()), host.as_str()))
                {
                    push(
                        format!("{at}.implementation.http.allowed_hosts"),
                        format!("lets no request reach '{call}''s {}", api.origin),
                    );
                }
                for (credential, presentation) in &http.auth {
                    if !api
                        .takes
                        .iter()
                        .any(|takes| presents_as(presentation, takes))
                    {
                        push(
                            format!("{at}.implementation.http.auth.{credential}"),
                            format!("presents it as '{call}''s API doesn't take one"),
                        );
                    }
                }
                called.push((api, service_operation));
            }
        }
        if operation.provider_scopes.is_empty() {
            continue;
        }
        if called.is_empty() {
            push(
                format!("{at}.provider_scopes"),
                "asks for provider scopes but calls none of the record's operations".to_owned(),
            );
            continue;
        }
        let asked: BTreeSet<&str> = operation
            .provider_scopes
            .iter()
            .map(NonEmptyString::as_str)
            .collect();
        for (_, service_operation) in &called {
            if !service_operation.scopes.is_empty()
                && !service_operation
                    .scopes
                    .iter()
                    .any(|set| set.iter().all(|scope| asked.contains(scope.as_str())))
            {
                push(
                    format!("{at}.provider_scopes"),
                    format!(
                        "run none of the scope sets '{}' takes",
                        service_operation.path
                    ),
                );
            }
        }
        let offered: BTreeSet<&str> = called
            .iter()
            .flat_map(|(_, service_operation)| {
                service_operation.scopes.iter().flat_map(|set| set.iter())
            })
            .chain(
                record
                    .identity
                    .iter()
                    .flat_map(|identity| identity.scopes.iter().flat_map(|set| set.iter())),
            )
            .chain(
                record
                    .authorization
                    .iter()
                    .flat_map(|authorization| authorization.offline_scopes.iter()),
            )
            .map(NonEmptyString::as_str)
            .collect();
        for scope in &asked {
            if !offered.contains(scope) {
                push(
                    format!("{at}.provider_scopes"),
                    format!("'{scope}' runs nothing it calls"),
                );
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn check_principal(
    field: &str,
    principal: &PrincipalRequest,
    record: &ServiceRecord,
    push: &mut impl FnMut(String, String),
) {
    match &record.identity {
        None => push(
            field.to_owned(),
            "the record has no identity request".to_owned(),
        ),
        Some(identity) => {
            if principal.url.as_str() != identity.url.as_str()
                || principal.id.as_str() != identity.id.as_str()
                || principal.login.as_str() != identity.login.as_str()
            {
                push(
                    field.to_owned(),
                    format!(
                        "isn't the record's identity request: {} with id '{}' and login '{}'",
                        identity.url, identity.id, identity.login
                    ),
                );
            }
        }
    }
}

/// Whether a connector's presentation is one the API takes.
fn presents_as(presentation: &HttpAuth, takes: &CredentialPresentation) -> bool {
    match (presentation, takes) {
        (HttpAuth::Bearer { .. }, CredentialPresentation::Bearer)
        | (HttpAuth::Oauth1, CredentialPresentation::Oauth1)
        | (HttpAuth::Url { .. }, CredentialPresentation::Url)
        | (
            HttpAuth::Oauth2ClientCredentials { .. },
            CredentialPresentation::Oauth2ClientCredentials { .. },
        ) => true,
        (HttpAuth::Header { name, .. }, CredentialPresentation::Header { name: taken }) => {
            name.as_str().eq_ignore_ascii_case(taken.as_str())
        }
        (HttpAuth::Body { pointer, .. }, CredentialPresentation::Body { pointer: taken }) => {
            pointer.as_str() == taken.as_str()
        }
        _ => false,
    }
}

/// An origin's host: `api.github.com` of `https://api.github.com`.
fn origin_host(origin: &str) -> &str {
    origin.strip_prefix("https://").unwrap_or(origin)
}

/// Whether every host a connector's host names is the record's host: one
/// named whole, since a record names each label and a leading `*.` admits any
/// number of them.
fn host_within(record: &str, connector: &str) -> bool {
    !connector.starts_with("*.") && host_matches(record, connector)
}

/// Whether a record's host (its `{name}` labels any one label) and a
/// connector's (a leading `*.` any labels) can name the same host.
fn host_matches(record: &str, connector: &str) -> bool {
    let record: Vec<&str> = record.split('.').collect();
    if let Some(suffix) = connector.strip_prefix("*.") {
        let suffix: Vec<&str> = suffix.split('.').collect();
        return record.len() > suffix.len()
            && record[record.len() - suffix.len()..]
                .iter()
                .zip(&suffix)
                .all(|(label, wanted)| label.starts_with('{') || label == wanted);
    }
    let connector: Vec<&str> = connector.split('.').collect();
    record.len() == connector.len()
        && record
            .iter()
            .zip(&connector)
            .all(|(label, wanted)| label.starts_with('{') || label == wanted)
}

/// One piece of a URL: literal text, or a part a call fills in.
enum Piece {
    Literal(String),
    Hole,
}

/// A URL template as literal text and holes, up to its query.
fn url_pieces(url: &Template) -> Vec<Piece> {
    let value = serde_json::to_value(url).unwrap_or(Value::Null);
    let parts = match &value {
        Value::String(text) => vec![Value::String(text.clone())],
        Value::Object(object) => match object.get("$concat") {
            Some(Value::Array(parts)) => parts.clone(),
            _ => vec![Value::Null],
        },
        _ => vec![Value::Null],
    };
    let mut pieces = Vec::new();
    for part in parts {
        match part {
            Value::String(text) => {
                if let Some((before, _)) = text.split_once('?') {
                    pieces.push(Piece::Literal(before.to_owned()));
                    break;
                }
                pieces.push(Piece::Literal(text));
            }
            _ => pieces.push(Piece::Hole),
        }
    }
    pieces
}

/// Whether a request's URL and a record's operation name the same place.
/// The hosts agree, a `{name}` label any one label and a filled-in host any
/// host; then path segment by segment, a segment that is only a filled-in
/// part covers one or more whole placeholder segments (`owner/repo` for
/// `{owner}/{repo}`), and any other covers one segment, its text and holes
/// fitting the record's text and placeholders. A URL that comes whole from an
/// earlier answer can't be checked, and agrees. Where the credential is the
/// URL itself, the request's URL is the prefix every such URL starts with.
fn url_shapes_agree(url: &Template, origin: &str, path: &str, url_is_secret: bool) -> bool {
    const HOLE: char = '\u{0}';
    let pieces = url_pieces(url);
    if let [Piece::Hole] = pieces.as_slice() {
        return true;
    }
    let mut text: String = pieces
        .iter()
        .map(|piece| match piece {
            Piece::Literal(text) => text.clone(),
            Piece::Hole => HOLE.to_string(),
        })
        .collect();
    let Ok(placeholder) = regex::Regex::new(r"\{[^}]*\}") else {
        return false;
    };
    if url_is_secret {
        let filled = placeholder
            .replace_all(&format!("{origin}{path}"), "x")
            .into_owned();
        return !text.contains(HOLE) && filled.starts_with(&text);
    }
    if text.starts_with(HOLE) {
        text = format!("https://{text}");
    }
    let Some(rest) = text.strip_prefix("https://") else {
        return false;
    };
    let (host, request_path) = match rest.find('/') {
        Some(at) => (&rest[..at], &rest[at..]),
        None => (rest, "/"),
    };
    let record_host = origin_host(origin);
    let host_agrees = if host.contains(HOLE) {
        fits(host, &placeholder.replace_all(record_host, "x"), HOLE)
    } else {
        host_matches(record_host, host)
    };
    if !host_agrees {
        return false;
    }
    let request: Vec<&str> = request_path.split('/').skip(1).collect();
    let record: Vec<&str> = path.split('/').skip(1).collect();
    let is_placeholder = |segment: &str| {
        segment.starts_with('{')
            && segment.ends_with('}')
            && placeholder.find_iter(segment).count() == 1
    };
    let segment_agrees = |request: &str, record: &str| {
        if is_placeholder(record) {
            return request.contains(HOLE);
        }
        let record_pattern = format!(
            "^{}$",
            placeholder
                .split(record)
                .map(regex::escape)
                .collect::<Vec<_>>()
                .join("[^/]+")
        );
        regex::Regex::new(&record_pattern)
            .is_ok_and(|pattern| pattern.is_match(&request.replace(HOLE, "a")))
            || fits(request, &placeholder.replace_all(record, "x"), HOLE)
    };
    let mut memo = std::collections::HashMap::new();
    walk(
        0,
        0,
        &request,
        &record,
        &is_placeholder,
        &segment_agrees,
        &mut memo,
        HOLE,
    )
}

/// Whether `pattern`, its holes any text, matches `sample` whole.
fn fits(pattern: &str, sample: &str, hole: char) -> bool {
    let pattern = format!(
        "^{}$",
        pattern
            .split(hole)
            .map(regex::escape)
            .collect::<Vec<_>>()
            .join(".+")
    );
    regex::Regex::new(&pattern).is_ok_and(|pattern| pattern.is_match(sample))
}

#[allow(clippy::too_many_arguments)]
fn walk(
    at: usize,
    from: usize,
    request: &[&str],
    record: &[&str],
    is_placeholder: &impl Fn(&str) -> bool,
    segment_agrees: &impl Fn(&str, &str) -> bool,
    memo: &mut std::collections::HashMap<(usize, usize), bool>,
    hole: char,
) -> bool {
    if let Some(known) = memo.get(&(at, from)) {
        return *known;
    }
    let agrees = match request.get(at) {
        None => from == record.len(),
        Some(segment) if *segment == hole.to_string() => {
            let mut agrees = false;
            let mut end = from;
            while end < record.len() && is_placeholder(record[end]) {
                end += 1;
                if walk(
                    at + 1,
                    end,
                    request,
                    record,
                    is_placeholder,
                    segment_agrees,
                    memo,
                    hole,
                ) {
                    agrees = true;
                    break;
                }
            }
            agrees
        }
        Some(segment) => {
            from < record.len()
                && segment_agrees(segment, record[from])
                && walk(
                    at + 1,
                    from + 1,
                    request,
                    record,
                    is_placeholder,
                    segment_agrees,
                    memo,
                    hole,
                )
        }
    };
    memo.insert((at, from), agrees);
    agrees
}
