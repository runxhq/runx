//! Portable native test data. The parser owns YAML and semantic admission.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::schema::RunxSchema;
use crate::{JsonObject, JsonValue, ReceiptSchema, RunOutcome, SealReason};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum TestExpectedStatus {
    Sealed,
    Failure,
    NeedsAgent,
    NeedsApproval,
    NeedsSetup,
    PolicyDenied,
    /// A person declined an approval the run waited on.
    Declined,
    Escalated,
}

impl TestExpectedStatus {
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Sealed => "sealed",
            Self::Failure => "failure",
            Self::NeedsAgent => "needs_agent",
            Self::NeedsApproval => "needs_approval",
            Self::NeedsSetup => "needs_setup",
            Self::PolicyDenied => "policy_denied",
            Self::Declined => "declined",
            Self::Escalated => "escalated",
        }
    }
}

/// One exact HTTP response available only while the native test executes.
/// Production skill inputs and environment never carry this contract.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TestHttpResponseFixture {
    pub status: u16,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

/// One exact HTTP request admitted only by deterministic test execution.
/// Matching the method, URL, and JSON body lets a fixture distinguish multiple
/// MCP operations that share one endpoint without weakening live transport.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TestHttpRequestFixture {
    pub method: String,
    pub url: String,
    pub body: TestHttpRequestBodyFixture,
}

/// Exact body identity for a request-sensitive test exchange. `none` is an
/// absent body; `{ json: ... }` is one structural JSON value, including null;
/// `{ text: ... }` is an exact UTF-8 wire body, including a form or XML.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields, untagged)]
pub enum TestHttpRequestBodyFixture {
    None(String),
    Json { json: JsonValue },
    Text { text: String },
}

/// One tool call the test answers in place of an MCP server: the exact
/// tool, arguments and session headers a call renders, and the result the
/// server gives (`content`, `structuredContent`, `isError`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TestMcpCallFixture {
    pub tool: String,
    #[serde(default)]
    pub arguments: JsonObject,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    pub result: JsonObject,
}

/// One exact connector process-tool call answered by the native test.
/// This fixture substitutes a result; it never starts the tool's host process.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TestProcessCallFixture {
    pub tool: String,
    #[serde(default)]
    pub arguments: JsonObject,
    pub result: JsonValue,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TestHttpExchangeFixture {
    pub request: TestHttpRequestFixture,
    pub response: TestHttpResponseFixture,
}

/// One hosted-provider grant exposed only to deterministic test execution.
/// This is authority-shaped test evidence, not a production credential or a
/// public method input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TestProviderGrantFixture {
    pub grant_id: String,
    pub provider: String,
    pub scopes: Vec<String>,
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, RunxSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum TestProviderAccess {
    Read,
    Mutate,
}

/// One exact provider operation and readback result admitted by the test.
/// The runtime still performs its normal admission, approval, custody,
/// finality, and receipt transitions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TestProviderOperationFixture {
    pub operation: String,
    pub target: String,
    pub access: TestProviderAccess,
    /// What the run must send the operation, matched `exact` or as a
    /// `subset` of its input. A call that sends anything else is refused, as
    /// one no operation matches is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<TestJsonExpectation>,
    pub result: JsonValue,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TestProviderResponsesFixture {
    pub principal_id: String,
    /// The grant the case's hosted instance is confirmed with. A case that
    /// acts only on what purchases hold names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<TestProviderGrantFixture>,
    /// The provider operations Connect answers. A case whose operations are
    /// refused before any request leaves declares none.
    #[serde(default)]
    pub operations: Vec<TestProviderOperationFixture>,
    /// The purchase Connect holds for the case's run, which a declared
    /// request sends as `{"$runx": "purchase"}`. Without one such a request
    /// fails closed, as it does for a run no purchase is bound to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purchase_id: Option<String>,
    /// What Connect already holds for the principal: it presents a lease
    /// only to an operation on that resource, and refuses one the principal
    /// does not hold.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leases: Vec<TestProviderLeaseFixture>,
}

/// One lease Connect holds for the test's principal: the seller's connector,
/// the `kind: lease` credential, and the leased resource's target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TestProviderLeaseFixture {
    pub connector: String,
    pub credential: String,
    pub target: String,
}

/// An agent turn the host works: the calls it makes in order, then the
/// output it ends the turn with.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TestTurnCalls {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calls: Vec<TestTurnCall>,
    pub output: JsonObject,
}

/// One call a scripted turn makes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TestTurnCall {
    /// The tool the turn offers for the call, by the name its status lists.
    pub tool: String,
    #[serde(default, skip_serializing_if = "JsonObject::is_empty")]
    pub input: JsonObject,
    /// What the call must return: its result, matched exactly or as a subset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<TestJsonExpectation>,
}

/// What answers the run: the act it is invoked with, the agent turns it
/// answers or works, and the approvals it decides.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TestHost {
    /// The act the run is invoked with, which its steps read as `$run.act`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub act: Option<crate::CallAct>,
    /// Agent turn outputs, by request id.
    #[serde(default, skip_serializing_if = "JsonObject::is_empty")]
    pub answers: JsonObject,
    /// Agent turns the host works call by call, by request id. A turn is
    /// answered or worked, not both.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub turns: BTreeMap<String, TestTurnCalls>,
    /// Approval decisions, by the address of the request each decides: an
    /// operation step's id or an ask's gate at the root, `<child>#<id>` below.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub approvals: BTreeMap<String, bool>,
}

/// What the run reaches, exactly, with anything else refused, never sent.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TestProviders {
    /// The exact HTTP exchanges the run may make.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub http: Vec<TestHttpExchangeFixture>,
    /// The MCP tool calls the run may make.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp: Vec<TestMcpCallFixture>,
    /// Exact local connector process-tool results. Unmatched calls fail
    /// closed; they never fall through to a real process.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub processes: Vec<TestProcessCallFixture>,
    /// The hosted provider the run's operations reach.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hosted: Option<TestProviderResponsesFixture>,
}

/// One test: the method it runs, in this package or a fixture package, what
/// answers it, what it reaches, and what it expects.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TestFixture {
    pub name: String,
    /// The method it runs; the package's default when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// It starts its skill's own loop: the method that loop calls, with the
    /// loop's inputs and each this case gives in their place, as a loop made
    /// from it runs. It names no method then.
    #[serde(
        rename = "loop",
        default,
        skip_serializing_if = "crate::schema::is_default"
    )]
    pub starts_loop: bool,
    /// A fixture package under `fixtures/` it runs instead of this one, by
    /// its package-relative directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// A directory of its staged `fixtures/` it runs in as its workspace root,
    /// as `fixtures/<directory>`: a workspace laid out as a project's, its
    /// paths read from there as a run's are from the person's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default)]
    pub setup: TestSetup,
    #[serde(default)]
    pub inputs: JsonObject,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub host: TestHost,
    #[serde(default)]
    pub providers: TestProviders,
    pub expect: TestExpectation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TestSetup {
    /// Parameters pinned when the fixture confirms a session or credential instance.
    #[serde(default)]
    pub parameters: BTreeMap<String, JsonObject>,
    #[serde(default)]
    pub receipts: Vec<String>,
    /// Connectors whose local session the case confirms and selects before
    /// it runs, the way `runx connector use <connector> --session` would.
    /// Each is named as the skill's `connectors:` block keys it: a connector
    /// id, or a qualified `<publisher>/<id>` ref.
    #[serde(default)]
    pub sessions: Vec<String>,
    /// Connectors whose credential the case stores from its environment and
    /// selects, the way `runx connector use --credential` would: the one
    /// declared credential whose variable the case sets. Named as `sessions`
    /// names them.
    #[serde(default)]
    pub credentials: Vec<String>,
    /// Connectors the case connects and selects, the way `runx connector use
    /// --connect` would: a stand-in connection to a test account, whose
    /// token the case's recorded process calls and responses take. Named as
    /// `sessions` names them.
    #[serde(default)]
    pub connections: Vec<String>,
    /// The run's authority, as a host states it (authority.md), which the
    /// test gives its run. A test that states none runs with none, so a
    /// `private` call, which always needs a term, can only be refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority: Option<JsonObject>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct TestExpectation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<TestExpectedStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<ReceiptExpectation>,
    /// The steps that ran, in order, asserted when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<String>>,
    /// Exact requests answered by each HTTP exchange, in declaration order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_request_counts: Option<Vec<usize>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<TestJsonExpectation>,
    #[serde(default)]
    pub step_outputs: BTreeMap<String, TestJsonExpectation>,
}

/// What a value must be: `{exact: <value>, at?: <pointer>}`, or `{subset: <object>, absent?:
/// [<pointer>, ...]}`. Anything else is refused saying which shape it takes,
/// with the keys it was given.
#[derive(Clone, Debug, PartialEq, Serialize, RunxSchema)]
#[serde(deny_unknown_fields, untagged)]
pub enum TestJsonExpectation {
    Exact {
        exact: JsonValue,
        /// Optional JSON pointer to the value. Omit to compare the whole result.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<String>,
    },
    /// The fields `subset` names have those values, and nothing is at each
    /// JSON pointer `absent` names. A `null` in `subset` is a value the field
    /// has, so a field that must not be there at all is named in `absent`.
    Subset {
        subset: JsonObject,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        absent: Vec<String>,
    },
}

impl<'de> Deserialize<'de> for TestJsonExpectation {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(ExpectationVisitor)
    }
}

/// Reads an expectation key by key, so a key written twice is refused and
/// never the last one silently kept.
struct ExpectationVisitor;

impl<'de> serde::de::Visitor<'de> for ExpectationVisitor {
    type Value = TestJsonExpectation;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(
            "an expectation, {exact: <value>, at?: <pointer>} or {subset: <object>, absent?: [<pointer>]}",
        )
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        use serde::de::Error;
        let mut given = JsonObject::new();
        while let Some(key) = map.next_key::<String>()? {
            if given.contains_key(&key) {
                return Err(A::Error::custom(format!(
                    "an expectation names {key} once; this one names it twice"
                )));
            }
            given.insert(key, map.next_value::<JsonValue>()?);
        }
        let keys = given
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        let shape = || {
            A::Error::custom(format!(
                "an expectation is {{exact: <value>, at?: <pointer>}} or {{subset: <object>, absent?: [<pointer>]}}; this one has {keys}"
            ))
        };
        match (given.shift_remove("exact"), given.shift_remove("subset")) {
            (Some(exact), None) => {
                let at = match given.shift_remove("at") {
                    None => None,
                    Some(JsonValue::String(at)) if at.starts_with('/') => Some(at),
                    Some(_) => {
                        return Err(A::Error::custom("at is a JSON pointer starting with /"));
                    }
                };
                if !given.is_empty() {
                    return Err(shape());
                }
                Ok(TestJsonExpectation::Exact { exact, at })
            }
            (None, Some(JsonValue::Object(subset))) => {
                let pointers = || A::Error::custom("absent lists JSON pointers, each a string");
                let absent = match given.shift_remove("absent") {
                    None => Vec::new(),
                    Some(JsonValue::Array(listed)) => listed
                        .into_iter()
                        .map(|pointer| match pointer {
                            JsonValue::String(pointer) => Ok(pointer),
                            _ => Err(pointers()),
                        })
                        .collect::<Result<_, _>>()?,
                    Some(_) => return Err(pointers()),
                };
                if given.is_empty() {
                    Ok(TestJsonExpectation::Subset { subset, absent })
                } else {
                    Err(shape())
                }
            }
            (None, Some(_)) => Err(A::Error::custom(
                "subset is an object; use exact for a scalar value",
            )),
            _ => Err(shape()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ReceiptExpectation {
    #[serde(default = "default_receipt_schema")]
    pub schema: ReceiptSchema,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<RunOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<SealReason>,
    /// Each list is asserted when present, an empty one included: `[]`
    /// asserts there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub act_ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_receipt_uris: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_receipt_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_uris: Option<Vec<String>>,
}

fn default_receipt_schema() -> ReceiptSchema {
    ReceiptSchema::V1
}
