//! Pure parsing and validation for a package's tests: `tests/<name>.yaml`.

use std::collections::BTreeMap;

use runx_contracts::{JsonObject, ReceiptSchema, RunOutcome, SealReason};
use serde::Deserialize;
use thiserror::Error;

use crate::{ParseError, parse_yaml_document};

pub use runx_contracts::test_fixture::{
    ReceiptExpectation, TestExpectation, TestExpectedStatus, TestFixture, TestHost,
    TestHttpExchangeFixture, TestHttpRequestBodyFixture, TestHttpRequestFixture,
    TestHttpResponseFixture, TestJsonExpectation, TestMcpCallFixture, TestProcessCallFixture,
    TestProviderAccess, TestProviderGrantFixture, TestProviderLeaseFixture,
    TestProviderOperationFixture, TestProviderResponsesFixture, TestProviders, TestSetup,
    TestTurnCall, TestTurnCalls,
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTestFixture {
    name: String,
    #[serde(default)]
    method: Option<String>,
    #[serde(rename = "loop", default)]
    starts_loop: bool,
    #[serde(default)]
    package: Option<String>,
    #[serde(default)]
    workspace: Option<String>,
    #[serde(default)]
    setup: TestSetup,
    #[serde(default)]
    inputs: JsonObject,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    host: TestHost,
    #[serde(default)]
    providers: TestProviders,
    expect: RawTestExpectation,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTestExpectation {
    status: Option<TestExpectedStatus>,
    receipt: Option<RawReceiptExpectation>,
    steps: Option<Vec<String>>,
    http_request_counts: Option<Vec<usize>>,
    output: Option<TestJsonExpectation>,
    #[serde(default)]
    step_outputs: BTreeMap<String, TestJsonExpectation>,
}

#[derive(Debug, Deserialize)]
struct RawReceiptExpectation {
    #[serde(default = "default_receipt_schema")]
    schema: ReceiptSchema,
    body_digest: Option<String>,
    receipt_id: Option<String>,
    receipt_digest: Option<String>,
    subject_uri: Option<String>,
    state: Option<String>,
    outcome: Option<RunOutcome>,
    reason: Option<SealReason>,
    act_ids: Option<Vec<String>>,
    decision_ids: Option<Vec<String>>,
    child_receipt_uris: Option<Vec<String>>,
    child_receipt_count: Option<usize>,
    verification_uris: Option<Vec<String>>,
    #[serde(flatten)]
    extra: BTreeMap<String, serde::de::IgnoredAny>,
}

#[derive(Debug, Error)]
pub enum TestFixtureError {
    #[error("failed to parse the test's YAML: {0}")]
    Parse(#[from] ParseError),
    #[error("the test's {field} is required")]
    Required { field: String },
    #[error("the test's {field} must not be empty")]
    Empty { field: &'static str },
    #[error("invalid test {field}: {message}")]
    Invalid { field: String, message: String },
    #[error("unknown receipt expectation field {field_path}")]
    UnknownReceiptField { field_path: String },
}

pub fn parse_test_fixture(contents: &str) -> Result<TestFixture, TestFixtureError> {
    validate_fixture(parse_yaml_document::<RawTestFixture>(contents)?)
}

/// Validate what answers a run, wherever a test is written.
pub fn validate_test_host(host: TestHost) -> Result<TestHost, TestFixtureError> {
    for (id, script) in &host.turns {
        if host.answers.contains_key(id) {
            return Err(TestFixtureError::Invalid {
                field: format!("host.turns.{id}"),
                message: "a turn is answered or worked, not both".to_owned(),
            });
        }
        for (index, call) in script.calls.iter().enumerate() {
            if call.tool.trim().is_empty() {
                return Err(TestFixtureError::Invalid {
                    field: format!("host.turns.{id}.calls[{index}].tool"),
                    message: "must name a tool the turn offers".to_owned(),
                });
            }
            if let Some(expect) = &call.expect {
                check_json_expectation(expect, &format!("host.turns.{id}.calls[{index}].expect"))?;
            }
        }
    }
    Ok(host)
}

/// Validate what a run reaches, wherever a test is written.
pub fn validate_test_providers(
    providers: TestProviders,
) -> Result<TestProviders, TestFixtureError> {
    Ok(TestProviders {
        http: validate_http_exchanges(providers.http, "providers.http")?,
        mcp: validate_mcp_calls(providers.mcp, "providers.mcp")?,
        processes: validate_process_calls(providers.processes)?,
        hosted: providers
            .hosted
            .map(|fixture| validate_test_provider_responses(fixture, "providers.hosted"))
            .transpose()?,
    })
}

fn validate_fixture(fixture: RawTestFixture) -> Result<TestFixture, TestFixtureError> {
    require_non_empty(&fixture.name, "name")?;
    if let Some(method) = &fixture.method {
        require_non_empty(method, "method")?;
        if fixture.starts_loop {
            return Err(TestFixtureError::Invalid {
                field: "method".to_owned(),
                message: "a case that starts its skill's loop runs the method that loop calls"
                    .to_owned(),
            });
        }
    }
    // A fixture directory is named as fixtures/<directory>, never above it,
    // in names every platform reads the same: no separator but `/`, and no
    // drive or stream prefix.
    let fixture_directory = |value: &str| {
        value.strip_prefix("fixtures/").is_some_and(|rest| {
            !rest.is_empty()
                && rest.split('/').all(|segment| {
                    !segment.is_empty()
                        && !matches!(segment, "." | "..")
                        && !segment.contains(['\\', ':', '\0'])
                })
        })
    };
    if let Some(package) = &fixture.package
        && !fixture_directory(package)
    {
        return Err(TestFixtureError::Invalid {
            field: "package".to_owned(),
            message: "names a fixture package as fixtures/<directory>".to_owned(),
        });
    }
    if let Some(workspace) = &fixture.workspace
        && !fixture_directory(workspace)
    {
        return Err(TestFixtureError::Invalid {
            field: "workspace".to_owned(),
            message: "names a staged fixture directory as fixtures/<directory>".to_owned(),
        });
    }
    Ok(TestFixture {
        name: fixture.name,
        method: fixture.method,
        starts_loop: fixture.starts_loop,
        package: fixture.package,
        workspace: fixture.workspace,
        setup: validate_setup(fixture.setup)?,
        inputs: fixture.inputs,
        env: validate_test_env(fixture.env)?,
        host: validate_test_host(fixture.host)?,
        providers: validate_test_providers(fixture.providers)?,
        expect: validate_expectation(fixture.expect)?,
    })
}

/// The environment the runtime owns for a test's isolation, which a test
/// cannot set.
const RUNTIME_OWNED_TEST_ENV: &[&str] = &[
    "RUNX_CWD",
    "RUNX_RECEIPT_DIR",
    runx_contracts::javascript_worker::WORKER_PATH_ENV,
];

fn validate_test_env(
    env: BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, TestFixtureError> {
    if let Some(key) = env
        .keys()
        .find(|key| RUNTIME_OWNED_TEST_ENV.contains(&key.as_str()))
    {
        return Err(TestFixtureError::Invalid {
            field: format!("env.{key}"),
            message: "is owned by the isolated test runtime and cannot be overridden".to_owned(),
        });
    }
    Ok(env)
}

fn validate_test_provider_responses(
    fixture: TestProviderResponsesFixture,
    field: &str,
) -> Result<TestProviderResponsesFixture, TestFixtureError> {
    use std::collections::BTreeSet;

    const MAX_OPERATIONS: usize = 32;
    let invalid = |field: String, message: &str| TestFixtureError::Invalid {
        field,
        message: message.to_owned(),
    };
    if fixture.principal_id.trim().is_empty() || fixture.principal_id.len() > 256 {
        return Err(invalid(
            format!("{field}.principal_id"),
            "must be a non-empty principal id no longer than 256 characters",
        ));
    }
    if let Some(grant) = &fixture.grant
        && (grant.grant_id.trim().is_empty()
            || grant.provider.trim().is_empty()
            || grant.scopes.is_empty()
            || grant.scopes.iter().any(|scope| scope.trim().is_empty()))
    {
        return Err(invalid(
            format!("{field}.grant"),
            "grant_id, provider, and every declared scope must be non-empty",
        ));
    }
    if fixture.leases.iter().any(|lease| {
        lease.connector.trim().is_empty()
            || lease.credential.trim().is_empty()
            || lease.target.trim().is_empty()
    }) {
        return Err(invalid(
            format!("{field}.leases"),
            "each lease names its connector, credential and target",
        ));
    }
    if fixture.operations.len() > MAX_OPERATIONS {
        return Err(invalid(
            format!("{field}.operations"),
            "must contain at most 32 operations",
        ));
    }
    let mut operations = BTreeSet::new();
    for (index, operation) in fixture.operations.iter().enumerate() {
        let operation_field = format!("{field}.operations[{index}]");
        if operation.operation.trim().is_empty() || operation.target.trim().is_empty() {
            return Err(invalid(
                operation_field,
                "operation and target must be non-empty",
            ));
        }
        let identity = (
            operation.operation.as_str(),
            operation.target.as_str(),
            operation.access,
        );
        if !operations.insert(identity) {
            return Err(invalid(
                operation_field,
                "duplicates an earlier operation, target, and access tuple",
            ));
        }
        if let Some(input) = &operation.input {
            check_json_expectation(input, &format!("{operation_field}.input"))?;
        }
    }
    Ok(fixture)
}

fn validate_mcp_calls(
    calls: Vec<TestMcpCallFixture>,
    field: &str,
) -> Result<Vec<TestMcpCallFixture>, TestFixtureError> {
    const MAX_CALLS: usize = 32;
    let invalid = |message: String| TestFixtureError::Invalid {
        field: field.to_owned(),
        message,
    };
    if calls.len() > MAX_CALLS {
        return Err(invalid(format!("must contain at most {MAX_CALLS} calls")));
    }
    if calls.iter().any(|call| call.tool.trim().is_empty()) {
        return Err(invalid("every call names its tool".to_owned()));
    }
    Ok(calls)
}

fn validate_process_calls(
    calls: Vec<TestProcessCallFixture>,
) -> Result<Vec<TestProcessCallFixture>, TestFixtureError> {
    let invalid = |message: &str| TestFixtureError::Invalid {
        field: "providers.processes".to_owned(),
        message: message.to_owned(),
    };
    if calls.len() > 32 {
        return Err(invalid("must contain at most 32 calls"));
    }
    for (index, call) in calls.iter().enumerate() {
        if call.tool.trim().is_empty() || call.tool.len() > 256 {
            return Err(invalid("every call names a tool of at most 256 bytes"));
        }
        if serde_json::to_vec(&call.arguments).map_or(true, |bytes| bytes.len() > 65536)
            || serde_json::to_vec(&call.result).map_or(true, |bytes| bytes.len() > 2 * 1024 * 1024)
        {
            return Err(invalid(
                "call arguments exceed 64 KiB or its result exceeds 2 MiB",
            ));
        }
        if calls[..index]
            .iter()
            .any(|prior| prior.tool == call.tool && prior.arguments == call.arguments)
        {
            return Err(invalid("duplicates an earlier tool and argument tuple"));
        }
    }
    Ok(calls)
}

/// Exact exchanges: the method, URL and JSON body identify each request, so
/// an exchange may answer a mutation without the test reaching the network.
/// A request declared more than once is answered by its exchanges in order.
fn validate_http_exchanges(
    mut exchanges: Vec<TestHttpExchangeFixture>,
    field: &str,
) -> Result<Vec<TestHttpExchangeFixture>, TestFixtureError> {
    const MAX_EXCHANGES: usize = 32;
    const MAX_REQUEST_BODY_BYTES: usize = 1_048_576;
    if exchanges.len() > MAX_EXCHANGES {
        return Err(TestFixtureError::Invalid {
            field: field.to_owned(),
            message: format!("must contain at most {MAX_EXCHANGES} exchanges"),
        });
    }
    for (index, exchange) in exchanges.iter_mut().enumerate() {
        let request_field = format!("{field}[{index}].request");
        if !matches!(
            exchange.request.method.as_str(),
            "GET" | "POST" | "PUT" | "PATCH" | "DELETE"
        ) {
            return Err(TestFixtureError::Invalid {
                field: format!("{request_field}.method"),
                message: "must be GET, POST, PUT, PATCH, or DELETE".to_owned(),
            });
        }
        exchange.request.url =
            validate_test_http_url(&exchange.request.url, &format!("{request_field}.url"))?;
        match &exchange.request.body {
            TestHttpRequestBodyFixture::None(value) if value == "none" => {}
            TestHttpRequestBodyFixture::None(_) => {
                return Err(TestFixtureError::Invalid {
                    field: format!("{request_field}.body"),
                    message: "must be `none` or an object with one `json` or `text` field"
                        .to_owned(),
                });
            }
            TestHttpRequestBodyFixture::Json { json } => {
                let encoded =
                    serde_json::to_string(json).map_err(|error| TestFixtureError::Invalid {
                        field: format!("{request_field}.body.json"),
                        message: error.to_string(),
                    })?;
                if encoded.len() > MAX_REQUEST_BODY_BYTES {
                    return Err(TestFixtureError::Invalid {
                        field: format!("{request_field}.body.json"),
                        message: format!(
                            "must be no larger than {MAX_REQUEST_BODY_BYTES} UTF-8 bytes"
                        ),
                    });
                }
            }
            TestHttpRequestBodyFixture::Text { text } => {
                if text.len() > MAX_REQUEST_BODY_BYTES {
                    return Err(TestFixtureError::Invalid {
                        field: format!("{request_field}.body.text"),
                        message: format!(
                            "must be no larger than {MAX_REQUEST_BODY_BYTES} UTF-8 bytes"
                        ),
                    });
                }
            }
        }
        validate_test_http_response(&exchange.response, &format!("{field}[{index}].response"))?;
    }
    Ok(exchanges)
}

fn validate_test_http_url(url: &str, field: &str) -> Result<String, TestFixtureError> {
    if url.chars().count() > 2048
        || url
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(invalid_test_http_url(field));
    }
    let Ok(parsed) = url::Url::parse(url) else {
        return Err(invalid_test_http_url(field));
    };
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
    {
        return Err(invalid_test_http_url(field));
    }
    Ok(parsed.to_string())
}

fn invalid_test_http_url(field: &str) -> TestFixtureError {
    TestFixtureError::Invalid {
        field: field.to_owned(),
        message: "must be an exact absolute HTTP(S) URL no longer than 2048 characters".to_owned(),
    }
}

fn validate_test_http_response(
    response: &TestHttpResponseFixture,
    field: &str,
) -> Result<(), TestFixtureError> {
    const MAX_BODY_BYTES: usize = 1_048_576;
    const MAX_HEADERS: usize = 64;
    if !(100..=599).contains(&response.status) {
        return Err(TestFixtureError::Invalid {
            field: format!("{field}.status"),
            message: "must be an HTTP status from 100 through 599".to_owned(),
        });
    }
    if response.headers.len() > MAX_HEADERS {
        return Err(TestFixtureError::Invalid {
            field: format!("{field}.headers"),
            message: format!("must contain at most {MAX_HEADERS} headers"),
        });
    }
    if response.headers.iter().any(|(name, value)| {
        name.is_empty()
            || name.len() > 256
            || value.len() > 8192
            || name.contains('\r')
            || name.contains('\n')
            || value.contains('\r')
            || value.contains('\n')
    }) {
        return Err(TestFixtureError::Invalid {
            field: format!("{field}.headers"),
            message: "header names and values must be bounded single-line strings".to_owned(),
        });
    }
    if response.body.len() > MAX_BODY_BYTES {
        return Err(TestFixtureError::Invalid {
            field: format!("{field}.body"),
            message: format!("must be no larger than {MAX_BODY_BYTES} UTF-8 bytes"),
        });
    }
    Ok(())
}

fn validate_setup(setup: TestSetup) -> Result<TestSetup, TestFixtureError> {
    const MAX_RECEIPTS: usize = 32;
    if setup.receipts.len() > MAX_RECEIPTS {
        return Err(TestFixtureError::Invalid {
            field: "setup.receipts".to_owned(),
            message: format!("must contain at most {MAX_RECEIPTS} receipt files"),
        });
    }
    let mut seen = std::collections::BTreeSet::new();
    for (index, path) in setup.receipts.iter().enumerate() {
        let field = format!("setup.receipts[{index}]");
        if path.is_empty()
            || path.len() > 512
            || path.starts_with('/')
            || path.contains('\\')
            || !path.ends_with(".json")
            || path
                .split('/')
                .any(|segment| segment.is_empty() || matches!(segment, "." | ".."))
        {
            return Err(TestFixtureError::Invalid {
                field,
                message: "must be a normalized package-relative .json path".to_owned(),
            });
        }
        if !seen.insert(path.clone()) {
            return Err(TestFixtureError::Invalid {
                field,
                message: "must not duplicate another receipt path".to_owned(),
            });
        }
    }
    for connector in setup.parameters.keys() {
        if !setup.sessions.contains(connector)
            && !setup.credentials.contains(connector)
            && !setup.connections.contains(connector)
        {
            return Err(TestFixtureError::Invalid {
                field: "setup.parameters".to_owned(),
                message: "must name an explicitly configured session, credential or connection"
                    .to_owned(),
            });
        }
    }
    // A connector runs under one selected instance: a session, a
    // credential or a connection, named once.
    let mut connectors = std::collections::BTreeSet::new();
    for (field, connector) in setup
        .sessions
        .iter()
        .enumerate()
        .map(|(index, connector)| (format!("setup.sessions[{index}]"), connector))
        .chain(
            setup
                .credentials
                .iter()
                .enumerate()
                .map(|(index, connector)| (format!("setup.credentials[{index}]"), connector)),
        )
        .chain(
            setup
                .connections
                .iter()
                .enumerate()
                .map(|(index, connector)| (format!("setup.connections[{index}]"), connector)),
        )
    {
        if !runx_contracts::connector::is_connector_name(connector) {
            return Err(TestFixtureError::Invalid {
                field,
                message: "must name a connector".to_owned(),
            });
        }
        if !connectors.insert(connector) {
            return Err(TestFixtureError::Invalid {
                field,
                message: "names a connector twice".to_owned(),
            });
        }
    }
    Ok(setup)
}

fn validate_expectation(
    expectation: RawTestExpectation,
) -> Result<TestExpectation, TestFixtureError> {
    Ok(TestExpectation {
        status: expectation.status,
        receipt: expectation
            .receipt
            .map(validate_receipt_expectation)
            .transpose()?,
        steps: expectation.steps,
        http_request_counts: expectation.http_request_counts,
        output: expectation
            .output
            .map(|output| check_json_expectation(&output, "expect.output").map(|()| output))
            .transpose()?,
        step_outputs: expectation
            .step_outputs
            .into_iter()
            .map(|(step, output)| {
                check_json_expectation(&output, &format!("expect.step_outputs.{step}"))
                    .map(|()| (step, output))
            })
            .collect::<Result<_, _>>()?,
    })
}

/// Each pointer an expectation's `absent` names is a JSON pointer into the
/// value (RFC 6901), so it starts at the root.
fn check_json_expectation(
    expectation: &TestJsonExpectation,
    field: &str,
) -> Result<(), TestFixtureError> {
    if let TestJsonExpectation::Subset { absent, .. } = expectation
        && let Some(pointer) = absent.iter().find(|pointer| !pointer.starts_with('/'))
    {
        return Err(TestFixtureError::Invalid {
            field: format!("{field}.absent"),
            message: format!("{pointer:?} is not a JSON pointer, which starts with /"),
        });
    }
    Ok(())
}

fn validate_receipt_expectation(
    receipt: RawReceiptExpectation,
) -> Result<ReceiptExpectation, TestFixtureError> {
    if let Some(field) = receipt.extra.keys().next() {
        return Err(TestFixtureError::UnknownReceiptField {
            field_path: format!("expect.receipt.{field}"),
        });
    }
    Ok(ReceiptExpectation {
        schema: receipt.schema,
        body_digest: receipt.body_digest,
        receipt_id: receipt.receipt_id,
        receipt_digest: receipt.receipt_digest,
        subject_uri: receipt.subject_uri,
        state: receipt.state,
        outcome: receipt.outcome,
        reason: receipt.reason,
        act_ids: receipt.act_ids,
        decision_ids: receipt.decision_ids,
        child_receipt_uris: receipt.child_receipt_uris,
        child_receipt_count: receipt.child_receipt_count,
        verification_uris: receipt.verification_uris,
    })
}

fn require_non_empty(value: &str, field: &'static str) -> Result<(), TestFixtureError> {
    if value.is_empty() {
        Err(TestFixtureError::Empty { field })
    } else {
        Ok(())
    }
}

fn default_receipt_schema() -> ReceiptSchema {
    ReceiptSchema::V1
}

#[cfg(test)]
mod tests;
