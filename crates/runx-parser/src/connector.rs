//! Connector manifest parsing and validation.
//!
//! Serde enforces shape (unknown fields, identifier grammars, non-empty
//! lists). This module enforces the rules that span fields: auth and
//! placement agreement, read/write invariants, implementation limits and the
//! multiplexed MCP tool rule. Checks that need other files (a process tool's
//! manifest and plugin) run in package validation and at runtime load.

use std::collections::{BTreeMap, BTreeSet};

use runx_contracts::connector::{
    AmountRule, ApprovalFloor, ConnectorAuth, ConnectorManifest, ConnectorOperation,
    ControlImplementation, CredentialDeclaration, CredentialName, DelegatedAuth, Digest, HttpAuth,
    HttpBodyEncoding, HttpImplementation, HttpMethod, HttpPageCursorLocation, HttpReadback,
    HttpRequest, Implementation, LocalAuth, McpServer, OperationAccess, OperationLease,
    OperationName, OperationVerb, Placement, PrincipalRequest, ProviderIdempotency,
    ReadbackExpected, ReadbackGuarantee, ReadbackMatch, ReferenceDeclaration, SessionAuth,
    Template, json_pointer_segments, manifest_digest, operation_digest,
};
use runx_contracts::schema::NonEmptyString;
use runx_contracts::{JsonObject, JsonValue, ReferenceType};

use crate::{ParseError, ValidationError};

/// The one connector whose operations are its host's commands and views.
pub const CONTROL_CONNECTOR: &str = "runx";
const MAX_HTTP_HOSTS: usize = 4;
const MAX_HTTP_RESULT_PATHS: usize = 25;
const MAX_HTTP_READ_REQUESTS: usize = 50;
const MAX_HTTP_READBACKS: usize = 10;
/// A connector process tool's name: lowercase dotted segments, each a
/// directory below the connector's `tools/`.
const PROCESS_TOOL_PATTERN: &str = "[a-z][a-z0-9_-]*(?:\\.[a-z][a-z0-9_-]*)+";

/// A manifest that passed every rule, with its digests computed once.
#[derive(Clone, Debug, PartialEq)]
pub struct ValidatedConnector {
    pub manifest: ConnectorManifest,
    pub manifest_digest: Digest,
    pub operation_digests: BTreeMap<OperationName, Digest>,
}

pub fn parse_connector_manifest(yaml: &str) -> Result<ConnectorManifest, ParseError> {
    crate::yaml::parse_yaml_document(yaml)
}

/// Validate a manifest.
///
/// # Errors
///
/// Returns every violated rule, each naming the field it concerns.
pub fn validate_connector_manifest(
    manifest: ConnectorManifest,
) -> Result<ValidatedConnector, Vec<ValidationError>> {
    let manifest = with_default_result_paths(manifest);
    let mut errors = Errors::default();
    validate_category(&manifest, &mut errors);
    validate_auth_and_placements(&manifest, &mut errors);
    validate_parameters(&manifest, &mut errors);
    for (name, operation) in &manifest.operations {
        validate_operation(&manifest, name, operation, &mut errors);
    }
    validate_mcp_multiplexing(&manifest, &mut errors);
    validate_feeds(&manifest, &mut errors);
    validate_references(&manifest.references, &mut errors);
    validate_effects(&manifest, &mut errors);
    validate_leases(&manifest, &mut errors);
    validate_enforced(&manifest, &mut errors);
    validate_purchase_binding(&manifest, &mut errors);
    errors.finish()?;

    let digest_error = |error: runx_contracts::connector::ConnectorDigestError| {
        vec![ValidationError::InvalidField {
            field: "manifest".to_owned(),
            message: error.to_string(),
        }]
    };
    let operation_digests = manifest
        .operations
        .iter()
        .map(|(name, operation)| {
            operation_digest(&manifest.name, name, operation).map(|digest| (name.clone(), digest))
        })
        .collect::<Result<BTreeMap<_, _>, _>>()
        .map_err(digest_error)?;
    Ok(ValidatedConnector {
        manifest_digest: manifest_digest(&manifest).map_err(digest_error)?,
        operation_digests,
        manifest,
    })
}

/// An HTTP operation with one result field takes the whole decoded answer
/// unless it says where the field comes from. The default is written into
/// the manifest, so every reader of it sees the same declaration.
fn with_default_result_paths(mut manifest: ConnectorManifest) -> ConnectorManifest {
    for operation in manifest.operations.values_mut() {
        if let (Some(Implementation::Http(http)), [field]) = (
            operation.implementation.as_mut(),
            operation.result_fields.as_slice(),
        ) && http.result_paths.is_empty()
        {
            http.result_paths.insert(
                field.as_str().to_owned(),
                NonEmptyString::from("acknowledgement"),
            );
        }
    }
    manifest
}

#[derive(Default)]
struct Errors(Vec<ValidationError>);

impl Errors {
    fn push(&mut self, field: &str, message: impl Into<String>) {
        self.0.push(ValidationError::InvalidField {
            field: field.to_owned(),
            message: message.into(),
        });
    }

    fn finish(self) -> Result<(), Vec<ValidationError>> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(self.0)
        }
    }
}

/// A feed is served by one of the connector's safe reads that declares it
/// charges nothing, since a host reads it again and again with no run around
/// it and no limit counting it (a read never asks anyone), and every
/// field it names is the read's: the cursor and the wait among its inputs,
/// the next cursor, the events, more and a gap among its result fields.
fn validate_feeds(manifest: &ConnectorManifest, errors: &mut Errors) {
    for (name, feed) in &manifest.feeds {
        let field = format!("feeds.{name}");
        let Some(operation) = manifest.operations.get(&feed.operation) else {
            errors.push(
                &format!("{field}.operation"),
                format!(
                    "{field}.operation names {}, which the connector doesn't declare.",
                    feed.operation
                ),
            );
            continue;
        };
        // No limit counts a feed's polls, so its read declares it's free.
        let declared_free = operation.cost.as_ref().and_then(|cost| cost.usd_micro) == Some(0);
        if !manifest.safe_read(operation) || !declared_free {
            errors.push(
                &format!("{field}.operation"),
                format!(
                    "{field} is read again and again with no run around it, so {} is a safe read that declares it charges nothing: a read runx carries out itself rather than a process, with cost usd_micro 0.",
                    feed.operation
                ),
            );
        }
        let inputs = operation
            .input_schema
            .as_ref()
            .and_then(|schema| schema.get("properties"))
            .and_then(JsonValue::as_object);
        for (part, input) in [
            ("cursor.input", Some(&feed.cursor.input)),
            ("wait", feed.wait.as_ref()),
        ] {
            if let Some(input) = input
                && !inputs.is_some_and(|properties| properties.contains_key(input.as_str()))
            {
                errors.push(
                    &format!("{field}.{part}"),
                    format!(
                        "{field}.{part} names {input}, which {}'s input_schema doesn't declare.",
                        feed.operation
                    ),
                );
            }
        }
        for (part, result) in [
            ("cursor.result", Some(&feed.cursor.result)),
            ("events.result", Some(&feed.events.result)),
            ("more", feed.more.as_ref()),
            ("gap", feed.gap.as_ref()),
        ] {
            if let Some(result) = result
                && !operation
                    .result_fields
                    .iter()
                    .any(|declared| declared == result)
            {
                errors.push(
                    &format!("{field}.{part}"),
                    format!("{field}.{part} names {result}, which {} doesn't list among its result_fields.", feed.operation),
                );
            }
        }
    }
}

/// A declared category must be a connector category of the registry taxonomy.
fn validate_category(manifest: &ConnectorManifest, errors: &mut Errors) {
    if let Some(category) = &manifest.category
        && let Err(reason) = runx_contracts::validate_registry_category(
            runx_contracts::TaxonomySubject::Connector,
            category.as_str(),
        )
    {
        errors.push("category", reason);
    }
}

fn validate_auth_and_placements(manifest: &ConnectorManifest, errors: &mut Errors) {
    let auth = &manifest.auth;
    if auth.delegated.is_none()
        && auth.credentials.is_empty()
        && auth.session.is_none()
        && auth.none.is_none()
    {
        errors.push("auth", "declare at least one auth method");
    }
    if manifest.placements.hosted.is_none() && manifest.placements.local.is_none() {
        errors.push("placements", "declare at least one placement");
    }
    for (name, declaration) in &auth.credentials {
        match (credential_recipient(manifest, name), declaration.audience.is_empty()) {
            (CredentialRecipient::Store, false) => errors.push(
                &format!("auth.credentials.{name}.audience"),
                "a credential only a store uses goes to the store its instance pins; declare no audience",
            ),
            (CredentialRecipient::Network, true) => errors.push(
                &format!("auth.credentials.{name}.audience"),
                "declare the hosts the credential may be sent to",
            ),
            _ => {}
        }
        for field in declaration.fields.iter() {
            let distinctive = |prefix: &NonEmptyString| {
                prefix.as_str().len() >= 4
                    && prefix
                        .as_str()
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            };
            if !field.prefixes.is_empty()
                && (!field.secret || !field.prefixes.iter().all(distinctive))
            {
                errors.push(
                    &format!("auth.credentials.{name}.fields"),
                    format!(
                        "field {} declares prefixes only as a secret, each at least four letters, digits, _ or -",
                        field.name
                    ),
                );
            }
        }
    }
    if let Some(hosted) = &manifest.placements.hosted
        && !auth.credentials.contains_key(&hosted.credential)
    {
        errors.push(
            "placements.hosted.credential",
            format!(
                "credential {} is not declared under auth.credentials",
                hosted.credential
            ),
        );
    }
    if let Some(local) = &manifest.placements.local {
        for (index, method) in local.auth.iter().enumerate() {
            if local.auth[..index].contains(method) {
                errors.push("placements.local.auth", "auth methods must be unique");
            }
            let declared = match method {
                LocalAuth::Credentials => !auth.credentials.is_empty(),
                LocalAuth::Session => auth.session.is_some(),
                LocalAuth::Delegated => auth
                    .delegated
                    .as_ref()
                    .is_some_and(|delegated| delegated.credential.is_some()),
                LocalAuth::None => auth.none.is_some(),
            };
            if !declared {
                errors.push(
                    "placements.local.auth",
                    format!("{} is not declared under auth", local_auth_name(*method)),
                );
            }
        }
        let uses_mcp = manifest
            .operations
            .values()
            .any(|operation| matches!(operation.implementation, Some(Implementation::Mcp(_))));
        if uses_mcp && local.mcp_server.is_none() {
            errors.push(
                "placements.local.mcp_server",
                "operations with mcp implementations need the connector's mcp_server",
            );
        }
        if !uses_mcp && local.mcp_server.is_some() {
            errors.push(
                "placements.local.mcp_server",
                "mcp_server is declared but no operation uses it",
            );
        }
        if let Some(McpServer::StreamableHttp {
            url,
            auth: server_auth,
            headers,
        }) = &local.mcp_server
        {
            // The session's own protocol headers are the runtime's; a
            // manifest adds only headers the server reads.
            for (name, template) in headers {
                let field = format!("placements.local.mcp_server.headers.{name}");
                if name.is_empty()
                    || !name.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                    })
                    || ["accept", "content-type"].contains(&name.as_str())
                    || mcp_protocol_header(name)
                {
                    errors.push(
                        &field,
                        "a header name is a lowercase token the runtime does not set itself",
                    );
                }
                if template.binds_exchange() {
                    errors.push(
                        &field,
                        "a session header binds only the call's arguments or instance parameters",
                    );
                }
            }
            let host = url::Url::parse(url.as_str())
                .ok()
                .filter(|url| url.scheme() == "https")
                .and_then(|url| url.host_str().map(str::to_ascii_lowercase));
            match host {
                None => errors.push("placements.local.mcp_server.url", "expected an https URL"),
                Some(host) => validate_auth(
                    auth,
                    server_auth,
                    "placements.local.mcp_server.auth",
                    &[host.as_str()],
                    errors,
                ),
            }
            if server_auth.values().any(|presentation| {
                matches!(presentation, HttpAuth::Oauth2ClientCredentials { .. })
            }) {
                errors.push(
                    "placements.local.mcp_server.auth",
                    "OAuth2 app-token exchange is implemented only by declared HTTP requests",
                );
            }
            validate_template_headers(
                server_auth,
                headers,
                "placements.local.mcp_server.headers",
                errors,
            );
            for (credential, presentation) in server_auth {
                if matches!(
                    presentation,
                    HttpAuth::Oauth1
                        | HttpAuth::Oauth2ClientCredentials { .. }
                        | HttpAuth::Url { .. }
                        | HttpAuth::Body { .. }
                ) {
                    errors.push(
                        &format!("placements.local.mcp_server.auth.{credential}"),
                        "an MCP server authenticates with a bearer token or a declared credential header",
                    );
                }
            }
            // Every credential an MCP operation accepts must say how it
            // authenticates the session; one it does not would never reach
            // the server.
            for (name, operation) in &manifest.operations {
                if !matches!(operation.implementation, Some(Implementation::Mcp(_))) {
                    continue;
                }
                for credential in &operation.credentials {
                    if !server_auth.contains_key(credential) {
                        errors.push(
                            &format!("operations.{name}.credentials"),
                            format!(
                                "the MCP server does not say how credential {credential} authenticates"
                            ),
                        );
                    }
                }
            }
        }
        if let Some(McpServer::Stdio { command, args }) = &local.mcp_server {
            const MAX_ARGS: usize = 32;
            const MAX_ARG_BYTES: usize = 1024;
            if command.as_str().chars().any(char::is_whitespace) {
                errors.push(
                    "placements.local.mcp_server.command",
                    "a command is one program; put its arguments in args",
                );
            }
            if args.len() > MAX_ARGS
                || args
                    .iter()
                    .any(|arg| arg.as_str().len() > MAX_ARG_BYTES || arg.as_str().contains('\0'))
            {
                errors.push(
                    "placements.local.mcp_server.args",
                    format!("at most {MAX_ARGS} arguments of at most {MAX_ARG_BYTES} bytes each"),
                );
            }
        }
    }
    if auth.delegated.is_some() && !takes_connection(manifest) {
        errors.push(
            "auth.delegated",
            "delegated auth needs a local placement that takes a connection",
        );
    }
    if let Some(delegated) = &auth.delegated {
        validate_delegated_principal(manifest, &delegated.principal, errors);
    }
    if auth.session.is_some()
        && manifest
            .placements
            .local
            .as_ref()
            .is_none_or(|local| !local.auth.contains(&LocalAuth::Session))
    {
        errors.push(
            "auth.session",
            "session auth needs a local placement that accepts it",
        );
    }
    if let Some(SessionAuth::Command {
        command,
        credential,
        principal,
    }) = &auth.session
    {
        validate_command_session(auth, command, credential, principal, errors);
    }
    if let Some(DelegatedAuth {
        principal,
        credential: Some(credential),
    }) = &auth.delegated
    {
        validate_token_credential(auth, "auth.delegated", credential, principal, errors);
    }
    if let Some(SessionAuth::ManagedCommand { command, .. }) = &auth.session {
        if command
            .first()
            .is_some_and(|program| program.as_str().contains(['/', '\\']))
        {
            errors.push(
                "auth.session.command",
                "the program is a name found on PATH, not a path",
            );
        }
        for (name, operation) in &manifest.operations {
            if operation
                .implementation
                .as_ref()
                .is_some_and(|implementation| !matches!(implementation, Implementation::Process(_)))
                || !operation.credentials.is_empty()
            {
                errors.push(&format!("operations.{name}"), "a managed-command session serves only credential-free process implementations; its CLI owns the credential");
            }
        }
    }
    if let Some(SessionAuth::HostBrowser { process }) = &auth.session {
        validate_process_binding(process, "auth.session.process", errors);
        if process.readback.is_some() {
            errors.push(
                "auth.session.process.readback",
                "an identity probe is a read and declares no mutation readback",
            );
        }
    }
}

fn validate_process_binding(
    process: &runx_contracts::connector::ProcessImplementation,
    field: &str,
    errors: &mut Errors,
) {
    if !whole_match(PROCESS_TOOL_PATTERN).is_ok_and(|tool| tool.is_match(&process.tool)) {
        errors.push(
            &format!("{field}.tool"),
            "a process tool is a dotted name of lowercase segments, such as git.push",
        );
    }
    let mut seen = BTreeSet::new();
    for scope in &process.requires {
        if !seen.insert(scope.as_str()) {
            errors.push(
                &format!("{field}.requires"),
                format!("duplicate requirement {scope}"),
            );
        }
    }
}

/// Which boundary presents a credential. A trusted process owns its further
/// use, so a process-only declaration may document an audience but does not
/// need one. Network uses still require it; store-only uses still prohibit it.
enum CredentialRecipient {
    Store,
    Process,
    Network,
}

fn credential_recipient(
    manifest: &ConnectorManifest,
    credential: &CredentialName,
) -> CredentialRecipient {
    if matches!(
        &manifest.auth.session,
        Some(SessionAuth::Command { credential: used, .. }) if used == credential
    ) || matches!(
        &manifest.auth.delegated,
        Some(DelegatedAuth { credential: Some(used), .. }) if used == credential
    ) || manifest
        .placements
        .hosted
        .as_ref()
        .is_some_and(|hosted| hosted.credential == *credential)
    {
        return CredentialRecipient::Network;
    }
    let mut recipient = None;
    for operation in manifest
        .operations
        .values()
        .filter(|operation| operation.credentials.contains(credential))
    {
        if manifest.implements(operation, Placement::Hosted) {
            return CredentialRecipient::Network;
        }
        match operation.implementation.as_ref() {
            Some(Implementation::Store(_)) => {
                recipient.get_or_insert(CredentialRecipient::Store);
            }
            Some(Implementation::Process(_)) => recipient = Some(CredentialRecipient::Process),
            _ => return CredentialRecipient::Network,
        }
    }
    recipient.unwrap_or(CredentialRecipient::Network)
}

/// The instance parameters a connector declares are a JSON Schema for an
/// object, and only a connector that declares them binds `$parameter`.
fn validate_parameters(manifest: &ConnectorManifest, errors: &mut Errors) {
    match &manifest.parameters {
        Some(schema) => {
            let valid = serde_json::to_value(schema)
                .map_err(|error| error.to_string())
                .and_then(|schema| {
                    jsonschema::draft202012::meta::validate(&schema)
                        .map_err(|error| error.to_string())
                });
            if let Err(reason) = valid {
                errors.push("parameters", format!("not a valid JSON Schema: {reason}"));
            }
            if schema.get("type").and_then(JsonValue::as_str) != Some("object") {
                errors.push("parameters", "instance parameters are an object");
            }
        }
        None => {
            for (name, operation) in &manifest.operations {
                let binds = operation
                    .target
                    .as_ref()
                    .is_some_and(|target| target.template.binds_parameter())
                    || matches!(&operation.implementation, Some(Implementation::Http(http))
                        if http.requests.iter().chain(
                            http.preconditions.iter().chain(&http.readbacks).map(|check| &check.request),
                        ).any(binds_parameter));
                if binds {
                    errors.push(
                        &format!("operations.{name}"),
                        "binds an instance parameter the connector does not declare",
                    );
                }
            }
        }
    }
}

/// A command session runs one program from `PATH`, stands in for a declared
/// one-field credential, and reads its principal inside that credential's
/// audience.
fn validate_command_session(
    auth: &ConnectorAuth,
    command: &[NonEmptyString],
    credential: &CredentialName,
    principal: &PrincipalRequest,
    errors: &mut Errors,
) {
    if command
        .first()
        .is_some_and(|program| program.as_str().contains(['/', '\\']))
    {
        errors.push(
            "auth.session.command",
            "the program is a name found on PATH, not a path",
        );
    }
    validate_token_credential(auth, "auth.session", credential, principal, errors);
}

/// A token a session or a connection gives stands in for one credential:
/// declared, with one field, and presented to its principal's host, which
/// the credential's audience names.
fn validate_token_credential(
    auth: &ConnectorAuth,
    at: &str,
    credential: &CredentialName,
    principal: &PrincipalRequest,
    errors: &mut Errors,
) {
    let Some(declaration) = auth.credentials.get(credential) else {
        errors.push(
            &format!("{at}.credential"),
            format!("credential {credential} is not declared"),
        );
        return;
    };
    if declaration.fields.len() != 1 {
        errors.push(
            &format!("{at}.credential"),
            format!("a token stands in for a one-field credential, and {credential} has several"),
        );
    }
    match https_host(principal) {
        Some(host)
            if declaration
                .audience
                .iter()
                .any(|allowed| allowed.as_str() == host) => {}
        Some(host) => errors.push(
            &format!("{at}.principal.url"),
            format!("host {host} is outside credential {credential}'s audience"),
        ),
        None => errors.push(
            &format!("{at}.principal.url"),
            "the principal URL must be https",
        ),
    }
}

/// A connection's principal request goes where the operations it serves go:
/// over https, to a host one of them declares. A connection is the person's
/// runx's, so those are the local placement's operations.
fn validate_delegated_principal(
    manifest: &ConnectorManifest,
    principal: &PrincipalRequest,
    errors: &mut Errors,
) {
    let declared: BTreeSet<&str> = manifest
        .operations
        .values()
        .filter(|operation| manifest.implements(operation, Placement::Local))
        .filter_map(|operation| match &operation.implementation {
            Some(Implementation::Http(http)) => Some(http),
            _ => None,
        })
        .flat_map(|http| http.allowed_hosts.iter().map(NonEmptyString::as_str))
        .collect();
    match https_host(principal) {
        Some(host) if declared.is_empty() || declared.contains(host.as_str()) => {}
        Some(host) => errors.push(
            "auth.delegated.principal.url",
            format!("host {host} is not one the connection's operations reach"),
        ),
        None => errors.push(
            "auth.delegated.principal.url",
            "the principal URL must be https",
        ),
    }
}

fn https_host(principal: &PrincipalRequest) -> Option<String> {
    url::Url::parse(principal.url.as_str())
        .ok()
        .filter(|url| url.scheme() == "https")
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
}

fn validate_operation(
    manifest: &ConnectorManifest,
    name: &OperationName,
    operation: &ConnectorOperation,
    errors: &mut Errors,
) {
    let field = format!("operations.{name}");
    let read = operation.access() == OperationAccess::Read;
    let auth = &manifest.auth;
    if let Some(presents) = &operation.presents
        && let Err(why) = presents.check()
    {
        errors.push(&format!("{field}.presents"), why);
    }
    // A person revises what they're shown, so only a drawn field revises.
    for revisable in &operation.revisable {
        if !operation
            .presents
            .as_ref()
            .is_some_and(|presents| presents.fields.contains_key(revisable))
        {
            errors.push(
                &format!("{field}.revisable"),
                format!("{revisable} isn't a field its presents draws"),
            );
        }
    }

    let mut seen_scopes = BTreeSet::new();
    for scope in operation.scopes.iter() {
        if !seen_scopes.insert(scope.as_str()) {
            errors.push(
                &format!("{field}.scopes"),
                format!("duplicate scope {scope}"),
            );
        }
    }
    let store = matches!(operation.implementation, Some(Implementation::Store(_)));
    match (&operation.target, store) {
        (None, false) => errors.push(
            &format!("{field}.target"),
            "an operation names the resource its terms' targets are checked against",
        ),
        (Some(_), true) => errors.push(
            &format!("{field}.target"),
            "a store operation states no target: the runtime renders the calling package's stream",
        ),
        _ => {}
    }
    if let Some(pattern) = operation
        .target
        .as_ref()
        .and_then(|target| target.pattern.as_ref())
        && let Err(error) = whole_match(pattern.as_str())
    {
        errors.push(
            &format!("{field}.target.pattern"),
            format!("not a valid regular expression: {error}"),
        );
    }
    if let Some(schema) = &operation.input_schema {
        let valid = serde_json::to_value(schema)
            .map_err(|error| error.to_string())
            .and_then(|schema| {
                jsonschema::draft202012::meta::validate(&schema).map_err(|error| error.to_string())
            });
        if let Err(reason) = valid {
            errors.push(
                &format!("{field}.input_schema"),
                format!("not a valid JSON Schema: {reason}"),
            );
        }
    }

    if read {
        if operation.approval == ApprovalFloor::Required && !operation.is_metered() {
            errors.push(
                &format!("{field}.approval"),
                "a read cannot require approval without a declared provider charge",
            );
        }
        if operation.amount.requires_amount() {
            errors.push(&format!("{field}.amount"), "a read carries no amount");
        }
    }

    if let AmountRule::Bound(binding) = &operation.amount {
        for (name, expression) in [("units", &binding.units), ("currency", &binding.currency)] {
            if expression.binds_parameter()
                || expression.binds_exchange()
                || expression.binds_result()
                || expression.binds_runx()
            {
                errors.push(
                    &format!("{field}.amount.{name}"),
                    "a financial amount binds only provider inputs or literal terms",
                );
            }
        }
    }

    for credential in &operation.credentials {
        if !auth.credentials.contains_key(credential) {
            errors.push(
                &format!("{field}.credentials"),
                format!("credential {credential} is not declared under auth.credentials"),
            );
        }
    }
    let local_uses_credentials = manifest
        .placements
        .local
        .as_ref()
        .is_some_and(|local| local.auth.contains(&LocalAuth::Credentials));
    if operation.implementation.is_some()
        && local_uses_credentials
        && operation.credentials.is_empty()
    {
        errors.push(
            &format!("{field}.credentials"),
            "name the credentials that may authorize this operation",
        );
    }
    // An approval alone never authorizes a write: a write to a provider takes
    // a credential, a session or a grant. A webhook whose URL is the
    // capability declares that URL as a credential presented as the URL.
    if !read
        && manifest.auth.unauthenticated()
        && !operation
            .implementation
            .as_ref()
            .is_some_and(Implementation::writes_runx_storage)
    {
        errors.push(
            &format!("{field}.verb"),
            "a write to a provider needs a credential, a session or a grant",
        );
    }
    let acknowledged = operation.guarantees.readback == ReadbackGuarantee::Unavailable;
    if acknowledged && read {
        errors.push(
            &format!("{field}.guarantees.readback"),
            "only a write can be unavailable for readback",
        );
    }

    // Under delegated auth an operation names the provider's scopes its
    // grant asks for: one a connection serves, in the person's runx. A stored
    // credential has none.
    if !operation.provider_scopes.is_empty() && !takes_connection(manifest) {
        errors.push(
            &format!("{field}.provider_scopes"),
            "provider scopes are a connection's, and no local placement of this connector takes one",
        );
    }

    if let Some(cost) = &operation.cost {
        if !cost.free_when.is_empty()
            && (!read
                || cost.free_when.iter().any(|condition| {
                    condition.is_empty() || condition.keys().any(|path| !path.starts_with('/'))
                }))
        {
            errors.push(
                &format!("{field}.cost.free_when"),
                "a free result condition applies only to reads and must match one or more JSON pointers",
            );
        }
        if cost
            .source_url
            .as_ref()
            .is_some_and(|url| !url.as_str().starts_with("https://"))
        {
            errors.push(
                &format!("{field}.cost.source_url"),
                "a price's source is an https page",
            );
        }
        // A quote covers this whole operation, including its bounded request
        // sequence. A paged metered read has no fixed request count.
        if let Some(Implementation::Http(http)) = &operation.implementation
            && operation.is_metered()
            && http.requests.iter().any(|request| request.pages.is_some())
        {
            errors.push(
                &format!("{field}.cost"),
                "a priced operation sends one request and cannot page",
            );
        }
    }

    let Some(implementation) = &operation.implementation else {
        return;
    };
    let validate_expected = |matches: &[ReadbackMatch], errors: &mut Errors| {
        for binding in matches {
            if let ReadbackExpected::Template { value } = &binding.expected
                && (value.binds_parameter()
                    || value.binds_result()
                    || value.binds_runx()
                    || value.binds_item()
                    || value.responses().iter().any(|name| *name != "write"))
            {
                errors.push(&format!("{field}.implementation.matches"), "expected templates bind only approved arguments and the projected write acknowledgement");
            }
        }
    };
    match implementation {
        Implementation::Http(http) => {
            for check in http.preconditions.iter().chain(&http.readbacks) {
                validate_expected(&check.matches, errors);
            }
        }
        Implementation::Mcp(mcp) => {
            if let Some(check) = &mcp.readback {
                validate_expected(&check.matches, errors);
            }
        }
        Implementation::Process(process) => {
            if process.result_from == runx_contracts::connector::ProcessResultSource::Readback
                && process.readback.is_none()
            {
                errors.push(
                    &format!("{field}.implementation.process.result_from"),
                    "a readback result requires a declared confirming readback",
                );
            }
            if let Some(check) = &process.readback {
                validate_expected(check.matches.as_slice(), errors);
            }
        }
        _ => {}
    }
    if let Some(placement) = &manifest.placements.hosted
        && manifest.implements(operation, Placement::Hosted)
        && let Implementation::Http(http) = implementation
    {
        // An operation on a held resource presents the credential the
        // purchase holds; any other, the placement's own.
        let presented = operation
            .credentials
            .iter()
            .find(|name| {
                manifest
                    .auth
                    .credentials
                    .get(*name)
                    .is_some_and(CredentialDeclaration::is_lease)
            })
            .unwrap_or(&placement.credential);
        let supported = http.auth.get(presented).is_some_and(|auth| {
            !matches!(
                auth,
                HttpAuth::Oauth1 | HttpAuth::Url { .. } | HttpAuth::Body { .. }
            )
        });
        if !supported {
            errors.push(
                &format!("{field}.implementation.http.auth"),
                "a hosted request presents its stored credential as bearer, a declared header or OAuth2 client credentials",
            );
        }
        if http
            .requests
            .iter()
            .any(|request| !request.responses().is_empty())
        {
            errors.push(
                &format!("{field}.implementation.http.requests"),
                "runx Connect renders a hosted operation's requests from the call alone",
            );
        }
        if http.requests.iter().any(|request| request.pages.is_some()) {
            errors.push(
                &format!("{field}.implementation.http.requests"),
                "runx Connect sends one request per declaration; a hosted read is not paged",
            );
        }
        if http.rate_limit.is_some() {
            errors.push(
                &format!("{field}.implementation.http.rate_limit"),
                "runx Connect answers with the status and body only; a hosted request cannot read a reset header",
            );
        }
        let requests = http.requests.iter().chain(
            http.preconditions
                .iter()
                .chain(&http.readbacks)
                .map(|check| &check.request),
        );
        if requests.into_iter().any(binds_parameter)
            || operation.target.as_ref().is_some_and(|target| target.template.binds_parameter())
            || http.auth.values().any(|auth| matches!(auth, HttpAuth::Oauth2ClientCredentials { token_url, .. } if token_url.binds_parameter()))
        {
            errors.push(
                &format!("{field}.implementation.http"),
                "runx Connect renders hosted requests without instance parameters; bind none",
            );
        }
    }
    let hosted_http = manifest.implements(operation, Placement::Hosted)
        && matches!(implementation, Implementation::Http(_));
    if manifest.placements.local.is_none() && !hosted_http {
        errors.push(
            &format!("{field}.implementation"),
            "no placement runs this implementation",
        );
        return;
    }
    match implementation {
        Implementation::Http(http) => {
            validate_http(manifest, &field, operation, http, errors);
        }
        Implementation::Mcp(mcp) => {
            if operation.input_schema.is_none() {
                errors.push(
                    &format!("{field}.input_schema"),
                    "mcp operations declare the input schema they accept",
                );
            }
            match (operation.access(), &mcp.readback, acknowledged) {
                (OperationAccess::Read, Some(_), _) => {
                    errors.push(
                        &format!("{field}.implementation.mcp.readback"),
                        "a read has no readback",
                    );
                }
                (OperationAccess::Mutate, None, false) => errors.push(
                    &format!("{field}.implementation.mcp.readback"),
                    "a write is confirmed by a readback tool call",
                ),
                (OperationAccess::Mutate, Some(_), true) => errors.push(
                    &format!("{field}.implementation.mcp.readback"),
                    "a write the provider cannot read back declares no readback",
                ),
                _ => {}
            }
        }
        Implementation::Process(process) => {
            validate_process_binding(process, &format!("{field}.implementation.process"), errors);
            match (operation.access(), &process.readback, acknowledged) {
                (OperationAccess::Read, Some(_), _) => errors.push(
                    &format!("{field}.implementation.process.readback"),
                    "a read has no readback",
                ),
                (OperationAccess::Mutate, None, false) => errors.push(
                    &format!("{field}.implementation.process.readback"),
                    "a write is confirmed by the tool's readback",
                ),
                (OperationAccess::Mutate, Some(_), true) => errors.push(
                    &format!("{field}.implementation.process.readback"),
                    "a write the provider cannot read back declares no readback",
                ),
                _ => {}
            }
        }
        Implementation::Store(_) => {
            if operation.input_schema.is_none() {
                errors.push(
                    &format!("{field}.input_schema"),
                    "store operations declare the input schema they accept",
                );
            }
            if acknowledged {
                errors.push(
                    &format!("{field}.guarantees.readback"),
                    "a store write is confirmed by reading it back",
                );
            }
        }
        Implementation::Artifact(_) => {
            if operation.input_schema.is_none() {
                errors.push(
                    &format!("{field}.input_schema"),
                    "artifact operations declare the input schema they accept",
                );
            }
            if acknowledged {
                errors.push(
                    &format!("{field}.guarantees.readback"),
                    "an artifact write is confirmed by reading it back",
                );
            }
            if !operation.credentials.is_empty() {
                errors.push(
                    &format!("{field}.credentials"),
                    "an artifact implementation acts as the signed-in runx account, never a credential",
                );
            }
        }
        Implementation::Control(control) => {
            let reads = operation.verb == OperationVerb::Read;
            match control {
                ControlImplementation::View(_) if !reads => errors.push(
                    &format!("{field}.verb"),
                    "a view is read: its operation's verb is read",
                ),
                ControlImplementation::Command(_) if reads => errors.push(
                    &format!("{field}.verb"),
                    "a command changes what its host holds: its operation's verb is write",
                ),
                _ => {}
            }
            if manifest.name.as_str() != CONTROL_CONNECTOR {
                errors.push(
                    &format!("{field}.implementation"),
                    "only runx's own connector gives its host's commands",
                );
            }
            if operation.input_schema.is_none() {
                errors.push(
                    &format!("{field}.input_schema"),
                    "a command declares the arguments it takes",
                );
            }
            // The host's answer is a command's confirmation: it commits what
            // it did and says the position after it.
            if operation.access() == OperationAccess::Mutate && !acknowledged {
                errors.push(
                    &format!("{field}.guarantees.readback"),
                    "a command is confirmed by its host's answer: acknowledged",
                );
            }
            if !operation.credentials.is_empty() {
                errors.push(
                    &format!("{field}.credentials"),
                    "a command is given as the run, never with a credential",
                );
            }
        }
        Implementation::Web(_) => {
            if operation.verb != OperationVerb::Read {
                errors.push(&format!("{field}.verb"), "a web implementation only reads");
            }
            if !operation.credentials.is_empty() {
                errors.push(
                    &format!("{field}.credentials"),
                    "a web implementation sends no credential",
                );
            }
        }
    }
}

/// A declared pattern as runx applies it: matched against the whole value.
pub fn whole_match(pattern: &str) -> Result<regex::Regex, regex::Error> {
    regex::Regex::new(&format!("^(?:{pattern})$"))
}

fn validate_references(references: &[ReferenceDeclaration], errors: &mut Errors) {
    for (index, reference) in references.iter().enumerate() {
        if let Err(error) = whole_match(reference.locator.as_str()) {
            errors.push(
                &format!("references[{index}].locator"),
                format!("not a valid regular expression: {error}"),
            );
        }
        // runx Connect compiles these too, as JavaScript expressions: keep to
        // the syntax both engines read alike, with no inline flags or named
        // groups.
        if reference.locator.as_str().replace("(?:", "").contains("(?") {
            errors.push(
                &format!("references[{index}].locator"),
                "use only (?: groups; inline flags and named groups read differently in runx Connect",
            );
        }
    }
}

/// An effect is what a write produced: a kind the connector's own references
/// declare, when it declares any, rendered from the call and its
/// result. `$result` is read by an effect and by nothing the call renders
/// before it has one.
fn validate_effects(manifest: &ConnectorManifest, errors: &mut Errors) {
    let declared = manifest
        .references
        .iter()
        .map(|reference| &reference.kind)
        .collect::<Vec<_>>();
    for (name, operation) in &manifest.operations {
        let field = format!("operations.{name}");
        if call_templates(manifest, operation).any(Template::binds_result) {
            errors.push(
                &field,
                "only an effect reads $result; the call has no result while it is made",
            );
        }
        let Some(effect) = &operation.effect else {
            continue;
        };
        let field = format!("{field}.effect");
        if operation.access() == OperationAccess::Read {
            errors.push(
                &field,
                "a read produces nothing; only a write declares an effect",
            );
        }
        if !declared.is_empty() && !declared.contains(&&effect.kind) {
            errors.push(
                &format!("{field}.kind"),
                format!(
                    "the connector's references declare no {} locator to check it against",
                    ReferenceType::from(effect.kind).as_str()
                ),
            );
        }
        let locator = &effect.locator;
        if locator.binds_exchange() && !(effect.each.is_some() && !binds_response(locator)) {
            errors.push(
                &format!("{field}.locator"),
                "a locator reads $item only under each, and never $response",
            );
        }
        if locator.is_literal() {
            errors.push(
                &format!("{field}.locator"),
                "a locator is rendered from the call's arguments and result",
            );
        }
        if let Some(each) = &effect.each
            && each.result_pointer().is_none()
        {
            errors.push(
                &format!("{field}.each"),
                "each names the result array the effect repeats over, as one $result binding",
            );
        }
    }
}

/// A lease is a credential the provider issues for one resource a call
/// creates (S10, N11). runx Connect takes it from the seller's answer to the
/// operation that takes it, keeps it per resource for the resource's owner,
/// and presents it only to the hosted requests of operations on that
/// resource, so the kernel never sees it.
fn validate_leases(manifest: &ConnectorManifest, errors: &mut Errors) {
    let auth = &manifest.auth;
    let leased = |credential: &CredentialName| {
        auth.credentials
            .get(credential)
            .is_some_and(CredentialDeclaration::is_lease)
    };
    let mut any_lease = false;
    for (name, declaration) in &auth.credentials {
        let field = format!("auth.credentials.{name}");
        match (declaration.is_lease(), declaration.delivery.is_some()) {
            (true, true) => errors.push(
                &format!("{field}.delivery"),
                "a lease never leaves runx Connect; declare no delivery",
            ),
            (false, false) => errors.push(
                &format!("{field}.delivery"),
                "declare the variable the local placement delivers the credential in",
            ),
            _ => {}
        }
        if !declaration.is_lease() {
            continue;
        }
        any_lease = true;
        if manifest
            .placements
            .hosted
            .as_ref()
            .is_some_and(|hosted| hosted.credential == *name)
        {
            errors.push(
                "placements.hosted.credential",
                "a lease is held per resource; the placement names the connector's own credential",
            );
        }
        let taken = manifest.operations.values().any(|operation| {
            matches!(&operation.lease, Some(OperationLease::Take(take)) if &take.take == name)
        });
        if !taken {
            errors.push(&field, "a lease is filled by an operation that takes it");
        }
    }
    if any_lease && manifest.placements.local.is_some() {
        errors.push(
            "placements.local",
            "a connector with leases runs only through runx Connect",
        );
    }

    for (name, operation) in &manifest.operations {
        let field = format!("operations.{name}");
        let http = match &operation.implementation {
            Some(Implementation::Http(http))
                if manifest.implements(operation, Placement::Hosted) =>
            {
                Some(http)
            }
            _ => None,
        };
        if operation.credentials.iter().any(leased) {
            if operation.credentials.len() != 1 {
                errors.push(
                    &format!("{field}.credentials"),
                    "an operation on a leased resource is authorized by its lease alone",
                );
            }
            if !operation
                .target
                .as_ref()
                .is_some_and(|target| acts_on_arguments(&target.template))
            {
                errors.push(
                    &format!("{field}.target"),
                    "an operation on a leased resource renders its target from the call's arguments alone, so the lease is found before the call",
                );
            }
            match http {
                None => errors.push(
                    &field,
                    "an operation on a leased resource runs hosted declared requests",
                ),
                Some(http) => {
                    for (credential, presentation) in &http.auth {
                        if leased(credential)
                            && !matches!(
                                presentation,
                                HttpAuth::Bearer { .. } | HttpAuth::Header { .. }
                            )
                        {
                            errors.push(
                                &format!("{field}.implementation.http.auth.{credential}"),
                                "runx Connect presents a lease only as a header",
                            );
                        }
                    }
                }
            }
        }

        let Some(lease) = &operation.lease else {
            continue;
        };
        let field = format!("{field}.lease");
        let credential = lease.credential();
        if !leased(credential) {
            errors.push(
                &format!("{field}.{}", lease.action().as_str()),
                format!("credential {credential} is not declared with kind lease"),
            );
        }
        if operation.access() == OperationAccess::Read {
            errors.push(&field, "a read changes no lease");
        }
        let Some(http) = http else {
            errors.push(
                &field,
                "runx Connect applies a lease to the answer of hosted declared requests",
            );
            continue;
        };
        if let Some(expires_at) = lease.expires_at()
            && expires_at.result_pointer().is_none()
        {
            errors.push(
                &format!("{field}.expires_at"),
                "a lease states its expiry as one $result binding",
            );
        }
        let OperationLease::Take(take) = lease else {
            if !operation
                .target
                .as_ref()
                .is_some_and(|target| acts_on_arguments(&target.template))
            {
                errors.push(
                    &format!("operations.{name}.target"),
                    "a lease is renewed or released on the target the call's arguments name",
                );
            }
            continue;
        };
        if !operation.target.as_ref().is_some_and(|target| {
            target.template.is_literal() || acts_on_arguments(&target.template)
        }) {
            errors.push(
                &format!("operations.{name}.target"),
                "the operation that takes a lease renders its own target without instance parameters",
            );
        }
        let target = &take.target;
        if !target.binds_result()
            || target.binds_argument()
            || target.binds_parameter()
            || target.binds_exchange()
            || target.binds_runx()
        {
            errors.push(
                &format!("{field}.target"),
                "a taken lease's target is rendered from the call's public result",
            );
        }
        if !http.readbacks.is_empty() {
            errors.push(
                &field,
                "a readback would read the leased value again; the operation that takes a lease declares none",
            );
        }
        let declared = auth
            .credentials
            .get(&take.take)
            .map(|declaration| {
                declaration
                    .fields
                    .iter()
                    .map(|field| &field.name)
                    .collect::<BTreeSet<_>>()
            })
            .unwrap_or_default();
        if take.fields.keys().collect::<BTreeSet<_>>() != declared {
            errors.push(
                &format!("{field}.fields"),
                format!(
                    "a take fills every field of credential {}, and only those",
                    take.take
                ),
            );
        }
        for (credential_field, binding) in &take.fields {
            let path = binding
                .response_reference()
                .and_then(|reference| reference.strip_prefix("write."));
            let Some(path) = path else {
                errors.push(
                    &format!("{field}.fields.{credential_field}"),
                    "a leased field is one $response binding on what the write returned (write.<path>)",
                );
                continue;
            };
            let leased_path = format!("acknowledgement.{path}");
            let overlaps = |read: &str| {
                read == leased_path
                    || leased_path.starts_with(&format!("{read}."))
                    || read.starts_with(&format!("{leased_path}."))
            };
            if http
                .result_paths
                .values()
                .any(|read| overlaps(read.as_str()))
                || http
                    .operation_id_path
                    .as_ref()
                    .is_some_and(|read| overlaps(&format!("acknowledgement.{read}")))
            {
                errors.push(
                    &format!("{field}.fields.{credential_field}"),
                    "the call's result reads the leased value; point result_paths at the public answer only",
                );
            }
        }
    }
}

/// A target rendered from the call's arguments alone, which admission can
/// render before it knows which authority serves the call.
fn acts_on_arguments(template: &Template) -> bool {
    template.binds_argument()
        && !template.binds_parameter()
        && !template.binds_exchange()
        && !template.binds_result()
        && !template.binds_runx()
}

/// `enforced` means the provider deduplicates by the key the call carries,
/// which is what makes resending an uncertain write safe. A declared request
/// must therefore send that key, and a write repeated per item cannot carry
/// one key for every item.
fn validate_enforced(manifest: &ConnectorManifest, errors: &mut Errors) {
    for (name, operation) in &manifest.operations {
        let enforced = operation.guarantees.provider_idempotency == ProviderIdempotency::Enforced;
        let field = format!("operations.{name}.guarantees.provider_idempotency");
        // A metered read may deduplicate its billed call. Ordinary reads
        // have no provider effect for this guarantee to describe.
        if operation.access() == OperationAccess::Read {
            if enforced && !operation.is_metered() {
                errors.push(
                    &field,
                    "a read changes nothing for its provider to deduplicate",
                );
            }
            if (!operation.is_metered() || !enforced)
                && call_templates(manifest, operation).any(Template::binds_idempotency_key)
            {
                errors.push(
                    &format!("operations.{name}"),
                    "a read has no idempotency key: it binds no {\"$runx\": \"idempotency_key\"}",
                );
            }
            if !operation.is_metered() {
                continue;
            }
        }
        if !enforced {
            continue;
        }
        let sends_key = match &operation.implementation {
            Some(Implementation::Http(http)) => {
                if http.requests.iter().any(|request| request.each.is_some()) {
                    errors.push(
                        &field,
                        "a write repeated per item sends one call key for every item, so its provider cannot enforce it",
                    );
                }
                http.requests
                    .iter()
                    .flat_map(HttpRequest::templates)
                    .any(Template::binds_idempotency_key)
            }
            Some(Implementation::Mcp(mcp)) => mcp.arguments.binds_idempotency_key(),
            _ => true,
        };
        if !sends_key {
            errors.push(
                &field,
                "enforced deduplication needs the request to send the call's key: bind {\"$runx\": \"idempotency_key\"}",
            );
        }
    }
}

fn binds_response(template: &Template) -> bool {
    !template.responses().is_empty()
}

/// Every template the call renders while it is made: its target, and its
/// implementation's requests, readbacks, tool arguments and session headers.
fn call_templates<'a>(
    manifest: &'a ConnectorManifest,
    operation: &'a ConnectorOperation,
) -> impl Iterator<Item = &'a Template> {
    operation
        .target
        .iter()
        .map(|target| &target.template)
        .chain(implementation_templates(manifest, operation))
}

/// The implementation's requests, readbacks, tool arguments and session
/// headers.
fn implementation_templates<'a>(
    manifest: &'a ConnectorManifest,
    operation: &'a ConnectorOperation,
) -> impl Iterator<Item = &'a Template> {
    let mut templates = Vec::new();
    match &operation.implementation {
        Some(Implementation::Http(http)) => {
            templates.extend(http.requests.iter().flat_map(HttpRequest::templates));
            templates.extend(
                http.preconditions
                    .iter()
                    .chain(&http.readbacks)
                    .flat_map(|readback| readback.request.templates()),
            );
        }
        Some(Implementation::Mcp(mcp)) => {
            templates.push(&mcp.arguments);
            templates.extend(mcp.readback.iter().map(|readback| &readback.arguments));
            if let Some(McpServer::StreamableHttp { headers, .. }) = manifest
                .placements
                .local
                .as_ref()
                .and_then(|local| local.mcp_server.as_ref())
            {
                templates.extend(headers.values());
            }
        }
        _ => {}
    }
    templates.into_iter()
}

/// The purchase a call runs under is known only to runx Connect,
/// which renders a hosted operation's declared requests. The kernel renders
/// everything else and never holds it, so a binding there could never render.
fn validate_purchase_binding(manifest: &ConnectorManifest, errors: &mut Errors) {
    const CONNECT_ONLY: &str = "only runx Connect supplies the purchase: bind {\"$runx\": \"purchase\"} only in a hosted operation's declared requests";
    for (name, operation) in &manifest.operations {
        let field = format!("operations.{name}");
        if operation
            .target
            .as_ref()
            .is_some_and(|target| target.template.binds_purchase())
        {
            errors.push(&format!("{field}.target"), CONNECT_ONLY);
        }
        if let Some(effect) = &operation.effect
            && std::iter::once(&effect.locator)
                .chain(&effect.each)
                .any(Template::binds_purchase)
        {
            errors.push(&format!("{field}.effect"), CONNECT_ONLY);
        }
        if manifest.hosted_http(operation).is_none()
            && implementation_templates(manifest, operation).any(Template::binds_purchase)
        {
            errors.push(&format!("{field}.implementation"), CONNECT_ONLY);
        }
    }
}

fn binds_item(request: &HttpRequest) -> bool {
    request.templates().any(Template::binds_item)
}

fn binds_parameter(request: &HttpRequest) -> bool {
    request.templates().any(Template::binds_parameter)
}

/// How each credential authenticates: a declared credential, presented by
/// fields its declaration names, to hosts inside its audience.
fn validate_auth(
    auth: &ConnectorAuth,
    presentations: &BTreeMap<CredentialName, HttpAuth>,
    field: &str,
    hosts: &[&str],
    errors: &mut Errors,
) {
    for (credential, presentation) in presentations {
        let field = format!("{field}.{credential}");
        if let HttpAuth::Header { name, .. } = presentation
            && !credential_header_name(name.as_str())
        {
            errors.push(&field, "a credential header must be a valid HTTP token and cannot control the transport or session");
        }
        let Some(declaration) = auth.credentials.get(credential) else {
            errors.push(&field, format!("credential {credential} is not declared"));
            continue;
        };
        if let HttpAuth::Oauth2ClientCredentials {
            token_url,
            client_id,
            client_secret,
            ..
        } = presentation
        {
            if token_url.binds_exchange()
                || token_url.binds_item()
                || token_url.binds_runx()
                || token_url.binds_result()
            {
                errors.push(&field, "an OAuth2 token endpoint may bind only admitted arguments and instance parameters");
            }
            let rendered = token_url.render_string(&Default::default()).ok();
            let endpoint = rendered
                .as_deref()
                .and_then(|value| url::Url::parse(value).ok())
                .filter(|url| {
                    url.scheme() == "https"
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.query().is_none()
                        && url.fragment().is_none()
                        && url.port().is_none()
                });
            if token_url.is_literal()
                && !endpoint
                    .as_ref()
                    .and_then(url::Url::host_str)
                    .is_some_and(|host| {
                        hosts.contains(&host)
                            && declaration
                                .audience
                                .iter()
                                .any(|allowed| allowed.as_str() == host)
                    })
            {
                errors.push(&field, "an OAuth2 token endpoint must be an allowed https URL inside the credential's audience, without userinfo, query, fragment or a custom port");
            }
            if client_id == client_secret {
                errors.push(
                    &field,
                    "OAuth2 client id and secret must name distinct declared fields",
                );
            }
        }
        for name in presentation.fields() {
            if !declaration
                .fields
                .iter()
                .any(|declared| declared.name.as_str() == name)
            {
                errors.push(
                    &field,
                    format!("credential {credential} declares no field {name}"),
                );
            }
        }
        for host in hosts {
            if !declaration
                .audience
                .iter()
                .any(|audience| audience.as_str() == *host)
            {
                errors.push(
                    &field,
                    format!("host {host} is outside credential {credential}'s audience"),
                );
            }
        }
    }
}

/// Headers that frame the message, route it or hold the connection. The
/// transport sets them from the request and its destination, so no manifest
/// does: not a request template, a session header or a credential.
const TRANSPORT_HEADERS: &[&str] = &[
    "host",
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "content-length",
    "expect",
];

fn transport_header(name: &str) -> bool {
    TRANSPORT_HEADERS
        .iter()
        .any(|reserved| name.eq_ignore_ascii_case(reserved))
}

/// Headers the MCP protocol sets on a session's requests: the session, its
/// version and event stream, and the standard request headers (method, name
/// and each promoted parameter). No manifest sets them.
fn mcp_protocol_header(name: &str) -> bool {
    const PARAMETER: &str = "mcp-param-";
    [
        "mcp-session-id",
        "mcp-protocol-version",
        "last-event-id",
        "mcp-method",
        "mcp-name",
    ]
    .iter()
    .any(|reserved| name.eq_ignore_ascii_case(reserved))
        || name
            .get(..PARAMETER.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(PARAMETER))
}

fn credential_header_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
        && !transport_header(name)
        && !mcp_protocol_header(name)
        && ![
            "accept",
            "content-type",
            "cookie",
            "set-cookie",
            "proxy-authorization",
            "proxy-authenticate",
        ]
        .iter()
        .any(|reserved| name.eq_ignore_ascii_case(reserved))
}

/// A template sets neither what the transport sets nor what a credential's
/// presentation owns.
fn validate_template_headers(
    auth: &BTreeMap<CredentialName, HttpAuth>,
    headers: &BTreeMap<String, Template>,
    field: &str,
    errors: &mut Errors,
) {
    for name in headers.keys() {
        if transport_header(name) {
            errors.push(
                &format!("{field}.{name}"),
                "the transport sets this header from the request and its destination",
            );
        }
        if ["authorization", "proxy-authorization", "cookie"]
            .iter()
            .any(|reserved| name.eq_ignore_ascii_case(reserved))
            || auth
                .values()
                .filter_map(HttpAuth::header_name)
                .any(|header| name.eq_ignore_ascii_case(header))
        {
            errors.push(&format!("{field}.{name}"), "authentication headers are owned by credential presentation, not request templates");
        }
    }
}

/// Whether `each` names an argument array the input schema bounds, so the
/// contract, not the runtime, says how many requests one call sends.
fn bounded_argument_array(schema: Option<&JsonObject>, each: &Template) -> bool {
    let (Some(schema), Some(pointer)) = (schema, each.argument_pointer()) else {
        return false;
    };
    let Some(path) = pointer.strip_prefix('/') else {
        return false;
    };
    let mut node = schema;
    for segment in path.split('/') {
        let segment = segment.replace("~1", "/").replace("~0", "~");
        let Some(next) = node
            .get("properties")
            .and_then(JsonValue::as_object)
            .and_then(|properties| properties.get(&segment))
            .and_then(JsonValue::as_object)
        else {
            return false;
        };
        node = next;
    }
    node.get("type").and_then(JsonValue::as_str) == Some("array")
        && node
            .get("maxItems")
            .is_some_and(|max| matches!(max, JsonValue::Number(_)))
}

fn validate_http(
    manifest: &ConnectorManifest,
    field: &str,
    operation: &ConnectorOperation,
    http: &HttpImplementation,
    errors: &mut Errors,
) {
    let field = format!("{field}.implementation.http");
    let read = operation.access() == OperationAccess::Read;
    if let Some(result) = &http.result_on {
        let result_field = format!("{field}.result_on");
        if !read
            || http.requests.len() != 1
            || http
                .requests
                .iter()
                .any(|request| request.each.is_some() || request.pages.is_some())
            || !http.preconditions.is_empty()
            || !http.readbacks.is_empty()
        {
            errors.push(
                &result_field,
                "a matched result requires one plain HTTP read",
            );
        }
        if !matches!(result.status, 400 | 404 | 409 | 410 | 422) {
            errors.push(
                &result_field,
                "use an application status of 400, 404, 409, 410 or 422",
            );
        }
        if result.fields.is_empty()
            || result.fields.len() > MAX_HTTP_RESULT_PATHS
            || result.fields.iter().any(|(name, value)| {
                name.is_empty()
                    || !matches!(
                        value,
                        JsonValue::Bool(_) | JsonValue::Number(_) | JsonValue::String(_)
                    )
            })
        {
            errors.push(
                &result_field,
                "match one or more named scalar fields explicitly",
            );
        }
    }
    for request in http
        .requests
        .iter()
        .chain(http.preconditions.iter().map(|readback| &readback.request))
        .chain(http.readbacks.iter().map(|readback| &readback.request))
    {
        if request.body_encoding == runx_contracts::connector::HttpBodyEncoding::Form {
            if request.body.is_none() {
                errors.push(
                    &format!("{field}.{}.body_encoding", request.id),
                    "a form encoding needs a body",
                );
            }
            if http
                .auth
                .values()
                .any(|auth| matches!(auth, HttpAuth::Body { .. }))
            {
                errors.push(
                    &format!("{field}.auth"),
                    "body credentials require JSON encoding",
                );
            }
        }
        validate_template_headers(
            &http.auth,
            &request.headers,
            &format!("{field}.{}.headers", request.id),
            errors,
        );
    }
    for step in http.decode.iter().chain(
        http.preconditions
            .iter()
            .chain(&http.readbacks)
            .flat_map(|check| check.decode.iter().flatten()),
    ) {
        if let runx_contracts::connector::DecodeStep::Project { fields }
        | runx_contracts::connector::DecodeStep::Each { fields, .. } = step
            && (fields.is_empty()
                || fields.len() > MAX_HTTP_RESULT_PATHS
                || fields.keys().any(|field| field.is_empty()))
        {
            errors.push(
                &format!("{field}.decode"),
                format!("a projection names one to {MAX_HTTP_RESULT_PATHS} nonempty fields"),
            );
        }
    }
    for host in http.allowed_hosts.iter() {
        let domain = host.as_str().strip_prefix("*.").unwrap_or(host.as_str());
        if domain.contains('*') || domain.split('.').filter(|label| !label.is_empty()).count() < 2 {
            errors.push(
                &format!("{field}.allowed_hosts"),
                format!("{host} is not a host or *.domain under a registrable domain"),
            );
        }
    }
    if http.allowed_hosts.len() > MAX_HTTP_HOSTS {
        errors.push(
            &format!("{field}.allowed_hosts"),
            format!("at most {MAX_HTTP_HOSTS} hosts"),
        );
    }
    if http.result_paths.is_empty() {
        errors.push(
            &format!("{field}.result_paths"),
            "say where each result field comes from; only an operation with one result field takes the whole answer",
        );
    }
    if http.result_paths.len() > MAX_HTTP_RESULT_PATHS {
        errors.push(
            &format!("{field}.result_paths"),
            format!("at most {MAX_HTTP_RESULT_PATHS} result paths"),
        );
    }
    let mut ids = BTreeSet::new();
    for request in http.requests.iter() {
        if request.id.as_str() == "write" {
            errors.push(
                &format!("{field}.requests"),
                "request id write is reserved for readbacks",
            );
        }
        for named in request.responses() {
            if !ids.contains(named) {
                errors.push(
                    &format!("{field}.requests"),
                    format!(
                        "request {} reads the answer of {named}, which is not an earlier request",
                        request.id
                    ),
                );
            }
        }
        if !ids.insert(request.id.as_str()) {
            errors.push(
                &format!("{field}.requests"),
                format!(
                    "duplicate request id {}; name each request when an exchange has more than one",
                    request.id
                ),
            );
        }
        if read && !matches!(request.http_method, HttpMethod::Get | HttpMethod::Post) {
            errors.push(
                &format!("{field}.requests"),
                "a read issues GET or POST requests only",
            );
        }
        let binds_item = binds_item(request);
        if let Some(each) = &request.each
            && !bounded_argument_array(operation.input_schema.as_ref(), each)
        {
            errors.push(
                &format!("{field}.requests"),
                format!("request {} repeats over an $argument array whose input schema declares maxItems", request.id),
            );
        }
        if request.each.is_none() && binds_item {
            errors.push(
                &format!("{field}.requests"),
                format!(
                    "request {} binds $item but does not repeat with each",
                    request.id
                ),
            );
        }
        if let Some(pages) = &request.pages {
            if !read {
                errors.push(
                    &format!("{field}.requests"),
                    format!("request {} pages only as a declared read", request.id),
                );
            }
            if pages.next.location == HttpPageCursorLocation::Body {
                if request.body_encoding == HttpBodyEncoding::Form {
                    errors.push(
                        &format!("{field}.requests"),
                        "a body page cursor requires JSON encoding",
                    );
                }
                if request.body.is_none() {
                    errors.push(
                        &format!("{field}.requests"),
                        "a body page cursor needs a request body",
                    );
                }
                match json_pointer_segments(pages.next.param.as_str()) {
                    None => errors.push(
                        &format!("{field}.requests"),
                        "a body page cursor names an object member with a JSON pointer",
                    ),
                    Some(segments) => {
                        if http
                            .auth
                            .values()
                            .filter_map(HttpAuth::body_pointer)
                            .any(|credential| {
                                segments.starts_with(&credential)
                                    || credential.starts_with(&segments)
                            })
                        {
                            errors.push(
                                &format!("{field}.requests"),
                                "a page cursor cannot overlap a credential-owned body member",
                            );
                        }
                    }
                }
            }
            if pages
                .limit
                .as_ref()
                .is_some_and(|limit| limit.binds_exchange() || limit.binds_item())
            {
                errors.push(
                    &format!("{field}.requests"),
                    format!(
                        "request {} takes its page limit from the call, not an answer",
                        request.id
                    ),
                );
            }
        }
    }
    if let Some(rate_limit) = &http.rate_limit
        && !rate_limit
            .reset_header
            .as_str()
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        errors.push(
            &format!("{field}.rate_limit.reset_header"),
            "a header name is a lowercase token",
        );
    }
    if read {
        if http.requests.len() > MAX_HTTP_READ_REQUESTS {
            errors.push(
                &format!("{field}.requests"),
                format!("at most {MAX_HTTP_READ_REQUESTS} requests"),
            );
        }
        if !http.readbacks.is_empty() {
            errors.push(&format!("{field}.readbacks"), "a read has no readbacks");
        }
    } else {
        if http.requests.len() != 1 {
            errors.push(
                &format!("{field}.requests"),
                "a mutation dispatches exactly one provider request",
            );
        }
        let acknowledged = operation.guarantees.readback == ReadbackGuarantee::Unavailable;
        if acknowledged && !http.readbacks.is_empty() {
            errors.push(
                &format!("{field}.readbacks"),
                "a write the provider cannot read back declares no readbacks",
            );
        }
        if !acknowledged && (http.readbacks.is_empty() || http.readbacks.len() > MAX_HTTP_READBACKS)
        {
            errors.push(
                &format!("{field}.readbacks"),
                format!("a mutation needs one to {MAX_HTTP_READBACKS} independent readbacks"),
            );
        }
    }
    // Every request in the exchange has its own id, so one id names one
    // declaration wherever the request is rendered.
    for precondition in &http.preconditions {
        if !precondition.request.responses().is_empty() {
            errors.push(
                &format!("{field}.preconditions"),
                format!(
                    "precondition {} runs before the write and reads no answer",
                    precondition.request.id
                ),
            );
        }
    }
    for readback in http.preconditions.iter().chain(&http.readbacks) {
        if readback
            .request
            .responses()
            .iter()
            .any(|named| *named != "write")
        {
            errors.push(
                &format!("{field}.readbacks"),
                format!(
                    "checking read {} reads only the write's answer",
                    readback.request.id
                ),
            );
        }
        if readback.request.each.is_some() || readback.request.pages.is_some() {
            errors.push(
                &format!("{field}.readbacks"),
                "a precondition or readback sends one request",
            );
        }
        if readback.matches.is_empty() && readback.expected_status.is_none() {
            errors.push(
                &format!("{field}.readbacks"),
                format!(
                    "checking read {} must match a value or expect a status",
                    readback.request.id
                ),
            );
        }
        if readback.request.http_method != HttpMethod::Get {
            errors.push(
                &format!("{field}.readbacks"),
                format!("checking read {} must be a GET", readback.request.id),
            );
        }
        if readback.request.id.as_str() == "write" || !ids.insert(readback.request.id.as_str()) {
            errors.push(
                &format!("{field}.readbacks"),
                format!(
                    "duplicate request id {}; name each request when an exchange has more than one",
                    readback.request.id
                ),
            );
        }
    }
    // A repeated write is read back once per item, so only its readbacks may
    // bind the item; a precondition runs once, before any item is sent.
    let repeats = !read && http.requests.iter().any(|request| request.each.is_some());
    if http.preconditions.iter().any(|check| check.by_key) {
        errors.push(
            &format!("{field}.preconditions"),
            "only a readback can find a write by its key",
        );
    }
    for (index, readback) in http
        .readbacks
        .iter()
        .enumerate()
        .filter(|(_, check)| check.by_key)
    {
        if index != 0
            || read
            || repeats
            || readback.expected_status.is_some()
            || !readback.request.responses().is_empty()
            || readback.matches.is_empty()
            || readback
                .matches
                .iter()
                .any(|binding| !matches!(binding.expected, ReadbackExpected::Argument { .. }))
        {
            errors.push(&format!("{field}.readbacks"),
                "by_key requires the first readback of a single write to match original arguments without an acknowledgement");
        }
    }
    let item_bound = |readback: &HttpReadback| {
        binds_item(&readback.request)
            || readback
                .matches
                .iter()
                .any(|binding| matches!(binding.expected, ReadbackExpected::Item { .. }))
    };
    if http.preconditions.iter().any(item_bound) {
        errors.push(
            &format!("{field}.preconditions"),
            "a precondition runs once, before any item, and binds no item",
        );
    }
    if !repeats && http.readbacks.iter().any(item_bound) {
        errors.push(
            &format!("{field}.readbacks"),
            "a readback binds the item only when the write repeats with each",
        );
    }
    for readback in &http.readbacks {
        if readback.expected_status.is_some() && readback.decode.is_some() {
            errors.push(
                &format!("{field}.readbacks"),
                "a status-only readback has no decoder",
            );
        }
    }
    // The instance's credential picks how a request authenticates, so each
    // credential the operation accepts says how, and no other does.
    let accepted = operation.credentials.iter().collect::<BTreeSet<_>>();
    if accepted != http.auth.keys().collect::<BTreeSet<_>>() {
        errors.push(
            &format!("{field}.auth"),
            "auth says how each of the operation's credentials authenticates, and no other",
        );
    }
    for (credential, presentation) in &http.auth {
        validate_body_credential(
            operation,
            http,
            presentation,
            &format!("{field}.auth.{credential}"),
            errors,
        );
    }
    let hosts = http
        .allowed_hosts
        .iter()
        .map(NonEmptyString::as_str)
        .collect::<Vec<_>>();
    validate_auth(
        &manifest.auth,
        &http.auth,
        &format!("{field}.auth"),
        &hosts,
        errors,
    );
}

/// A credential presented in the body is placed at its pointer in every
/// request the implementation sends: each declares a literal JSON object that
/// holds the pointer's parent and never sets the pointer, and no input the
/// operation takes is named by it, so the call can neither supply nor
/// displace the credential.
fn validate_body_credential(
    operation: &ConnectorOperation,
    http: &HttpImplementation,
    presentation: &HttpAuth,
    field: &str,
    errors: &mut Errors,
) {
    let HttpAuth::Body { pointer, .. } = presentation else {
        return;
    };
    let Some(segments) = presentation.body_pointer() else {
        errors.push(
            &format!("{field}.pointer"),
            format!("{pointer} is not a JSON pointer to a member, such as /key"),
        );
        return;
    };
    let Some((last, parent)) = segments.split_last() else {
        return;
    };
    for request in http
        .requests
        .iter()
        .chain(http.preconditions.iter().map(|readback| &readback.request))
        .chain(http.readbacks.iter().map(|readback| &readback.request))
    {
        match request
            .body
            .as_ref()
            .and_then(|body| body.literal_object(parent))
        {
            None => errors.push(
                field,
                format!(
                    "request {} declares no literal JSON object at the parent of {pointer}, so it cannot carry the credential",
                    request.id
                ),
            ),
            Some(object) if object.contains_key(last) => errors.push(
                field,
                format!("request {} already sets {pointer}", request.id),
            ),
            Some(_) => {}
        }
    }
    let named = segments.first().is_some_and(|first| {
        operation
            .input_schema
            .as_ref()
            .and_then(|schema| schema.get("properties"))
            .is_some_and(|properties| match properties {
                runx_contracts::JsonValue::Object(properties) => properties.contains_key(first),
                _ => false,
            })
    });
    if named {
        errors.push(
            field,
            format!("an input named by {pointer} would collide with the credential"),
        );
    }
}

/// Operations that share one MCP tool must each fix the discriminating
/// arguments as literals, and no two may fix the same literals. Otherwise a
/// read could be steered into a write through its input.
fn validate_mcp_multiplexing(manifest: &ConnectorManifest, errors: &mut Errors) {
    let mut by_tool: BTreeMap<
        &str,
        Vec<(
            &OperationName,
            &ConnectorOperation,
            &runx_contracts::connector::McpImplementation,
        )>,
    > = BTreeMap::new();
    for (name, operation) in &manifest.operations {
        if let Some(Implementation::Mcp(mcp)) = &operation.implementation {
            by_tool
                .entry(mcp.tool.as_str())
                .or_default()
                .push((name, operation, mcp));
        }
    }
    for (tool, operations) in by_tool
        .into_iter()
        .filter(|(_, operations)| operations.len() > 1)
    {
        // Steering matters only where a read and a write share a tool.
        if operations
            .iter()
            .all(|(_, operation, _)| operation.access() == OperationAccess::Read)
        {
            continue;
        }
        // A read whose arguments bind nothing always sends the same call, so
        // no input steers it; it needs no discriminator. No two operations
        // may send the same fixed call.
        for (index, (name, _, mcp)) in operations.iter().enumerate() {
            for (other_name, _, other) in operations.iter().skip(index + 1) {
                if mcp.arguments.is_literal() && mcp.arguments == other.arguments {
                    errors.push(
                        &format!("operations.{other_name}.implementation.mcp.arguments"),
                        format!("{other_name} and {name} send tool {tool} the same call"),
                    );
                }
            }
        }
        let literals = operations
            .iter()
            .map(|(name, operation, mcp)| {
                (
                    *name,
                    operation.access() == OperationAccess::Read && mcp.arguments.is_literal(),
                    discriminating_fields(operation, &mcp.arguments),
                    mcp.arguments.runx_fields(),
                )
            })
            .collect::<Vec<_>>();
        let discriminators = literals
            .iter()
            .flat_map(|(_, _, fields, _)| fields.keys().copied())
            .collect::<BTreeSet<_>>();
        for (name, _, fields, runx) in &literals {
            for key in &discriminators {
                // runx fills its own provider key; no input steers it.
                if !fields.contains_key(key) && !runx.contains(key) {
                    errors.push(
                        &format!("operations.{name}.implementation.mcp.arguments"),
                        format!("{key} discriminates tool {tool} and must be a literal here"),
                    );
                }
            }
        }
        if discriminators.is_empty() {
            // Nothing tells the calls apart, so only one operation may take
            // input; a read that binds nothing sends its fixed call.
            let steerable = literals
                .iter()
                .filter(|(_, fixed_read, _, _)| !fixed_read)
                .map(|(name, _, _, _)| *name)
                .collect::<Vec<_>>();
            for other_name in steerable.iter().skip(1) {
                errors.push(
                    &format!("operations.{other_name}.implementation.mcp.arguments"),
                    format!(
                        "{other_name} and {} call tool {tool} with nothing to tell them apart",
                        steerable[0]
                    ),
                );
            }
            continue;
        }
        for (index, (name, _, fields, _)) in literals.iter().enumerate() {
            for (other_name, _, other, _) in literals.iter().skip(index + 1) {
                if discriminators
                    .iter()
                    .all(|key| fields.get(key) == other.get(key))
                {
                    errors.push(
                        &format!("operations.{other_name}.implementation.mcp.arguments"),
                        format!("{other_name} and {name} call tool {tool} with the same literals"),
                    );
                }
            }
        }
    }
}

/// The tool arguments an operation fixes for every call: the template's
/// literal members and, where the template passes an input object through
/// whole, the members the input schema requires as a `const`. The kernel
/// validates input against the schema before it renders, so both are fixed.
fn discriminating_fields<'a>(
    operation: &'a ConnectorOperation,
    arguments: &'a Template,
) -> BTreeMap<&'a str, &'a JsonValue> {
    let mut fields = arguments.literal_fields();
    let Some(pointer) = arguments.argument_pointer() else {
        return fields;
    };
    let mut schema = operation.input_schema.as_ref();
    for segment in pointer.split('/').skip(1) {
        schema = schema
            .and_then(|schema| schema.get("properties"))
            .and_then(JsonValue::as_object)
            .and_then(|properties| properties.get(segment))
            .and_then(JsonValue::as_object);
    }
    let Some(schema) = schema else {
        return fields;
    };
    let required = schema
        .get("required")
        .and_then(JsonValue::as_array)
        .map(|required| {
            required
                .iter()
                .filter_map(JsonValue::as_str)
                .collect::<BTreeSet<_>>()
        })
        .unwrap_or_default();
    for (key, property) in schema
        .get("properties")
        .and_then(JsonValue::as_object)
        .into_iter()
        .flatten()
    {
        if let Some(value) = property
            .as_object()
            .and_then(|property| property.get("const"))
            && required.contains(key.as_str())
        {
            fields.insert(key.as_str(), value);
        }
    }
    fields
}

/// Whether the connector's local placement takes a connection: the
/// person's OAuth grant, which the runx holds.
fn takes_connection(manifest: &ConnectorManifest) -> bool {
    manifest
        .placements
        .local
        .as_ref()
        .is_some_and(|local| local.auth.contains(&LocalAuth::Delegated))
}

fn local_auth_name(method: LocalAuth) -> &'static str {
    match method {
        LocalAuth::Credentials => "credentials",
        LocalAuth::Session => "session",
        LocalAuth::Delegated => "delegated with a credential",
        LocalAuth::None => "none",
    }
}

#[cfg(test)]
mod tests;
