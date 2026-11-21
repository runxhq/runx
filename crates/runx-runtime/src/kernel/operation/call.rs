//! What an operation step passes: the call's arguments and how the caller
//! wants the result shaped. Everything else (verb, scopes, target, floors)
//! comes from the connector, and the instance from resolution.

use std::collections::BTreeSet;

use runx_contracts::connector::{ConnectorOperation, OperationAccess, OperationName};
use runx_contracts::{CallAct, JsonObject, OperationAmount};
use serde::Deserialize;

const MAX_PROJECTED: usize = 50;
const MAX_EPHEMERAL: usize = 16;
const MAX_TEXT: usize = 512;

/// One operation call, decoded from the step's materialized inputs: the call
/// an operation step binds, in its own words. A turn's call reaches it the
/// same way.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OperationCall {
    /// The connector a run-time requirement chose. Bound by the parser from
    /// the requirement's `choose`; never written by an author.
    #[serde(default)]
    pub connector: Option<String>,
    /// The operation chosen at run time, when the step's `operation` chooses
    /// one from its `from`.
    #[serde(default)]
    pub operation: Option<OperationName>,
    /// The operation's arguments: the payload the intent digests.
    #[serde(default)]
    pub inputs: JsonObject,
    /// The caller's request key. Required for mutations.
    #[serde(default)]
    pub idempotency_key: Option<String>,
    /// What a person is shown when the call is gated.
    #[serde(default)]
    pub approval: Option<ApprovalText>,
    #[serde(default)]
    pub amount: Option<OperationAmount>,
    /// What the result must hold.
    #[serde(default)]
    pub result: CallResult,
    /// The confirmed mutation this read verifies: the provider operation of
    /// the step it `confirms`. A failed readback holds the mutation for
    /// reconciliation instead of failing it.
    #[serde(default)]
    pub confirms: Option<JsonObject>,
    /// The act the call performs, as its caller states it. Bound into the
    /// admitted intent and sealed in the call's receipt; never sent to the
    /// provider.
    #[serde(default)]
    pub act: Option<CallAct>,
    /// The record a write claims before it acts: an append to the calling
    /// package's own store, at the version the caller decided at, made after
    /// approval and before anything is sent. Bound into the admitted intent.
    #[serde(default)]
    pub claim: Option<CallClaim>,
}

/// A claim: one event appended to the calling package's own stream at the
/// version its caller read, `store/events.append`'s own fields. A write that
/// finds the key moved is refused before it acts.
#[derive(Clone, Debug, PartialEq, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CallClaim {
    pub stream: String,
    pub key: String,
    pub expected_version: u64,
    #[serde(rename = "type")]
    pub event_type: String,
    #[serde(default)]
    pub data: JsonObject,
}

impl CallClaim {
    /// The claim as `store/events.append`'s inputs.
    pub(crate) fn inputs(&self) -> JsonObject {
        JsonObject::from([
            (
                "stream".to_owned(),
                runx_contracts::JsonValue::String(self.stream.clone()),
            ),
            (
                "key".to_owned(),
                runx_contracts::JsonValue::String(self.key.clone()),
            ),
            (
                "expected_version".to_owned(),
                runx_contracts::JsonValue::Number(runx_contracts::JsonNumber::U64(
                    self.expected_version,
                )),
            ),
            (
                "type".to_owned(),
                runx_contracts::JsonValue::String(self.event_type.clone()),
            ),
            (
                "data".to_owned(),
                runx_contracts::JsonValue::Object(self.data.clone()),
            ),
        ])
    }
}

/// An operation step's `result`: the fields it must and may hold, the values
/// it must equal, and the paths never persisted.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CallResult {
    #[serde(default)]
    pub required: Option<Vec<String>>,
    #[serde(default)]
    pub optional: Option<Vec<String>>,
    /// Result fields that must hold these values before the result is trusted.
    #[serde(default)]
    pub equals: Option<JsonObject>,
    /// Nested result paths delivered only to the immediate caller: their
    /// values stay out of workflow state and receipts.
    #[serde(default)]
    pub ephemeral: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ApprovalText {
    pub reason: String,
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub gate_type: Option<String>,
}

/// The validated result shape a call asked for.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ResultShape {
    pub required: Option<Vec<String>>,
    pub optional: Option<Vec<String>>,
    pub ephemeral: Vec<Vec<String>>,
}

impl OperationCall {
    pub(crate) fn decode(inputs: &JsonObject) -> Result<Self, String> {
        let call: Self = runx_contracts::JsonValue::Object(inputs.clone())
            .deserialize_into()
            .map_err(|error| format!("operation step inputs are invalid: {error}"))?;
        if let Some(approval) = &call.approval {
            bounded_text(&approval.reason, "approval.reason")?;
            if let Some(gate_type) = &approval.gate_type {
                bounded_text(gate_type, "approval.type")?;
            }
        }
        if let Some(amount) = &call.amount {
            bounded_text(&amount.unit, "amount.unit")?;
        }
        if let Some(key) = &call.idempotency_key {
            bounded_text(key, "idempotency_key")?;
        }
        if let Some(act) = &call.act {
            act.check()?;
        }
        if call.inputs.contains_key("idempotency_key") {
            return Err(
                "put idempotency_key at the top level of the call, alongside its arguments"
                    .to_owned(),
            );
        }
        Ok(call)
    }

    pub(crate) fn request_key(
        &self,
        operation: &ConnectorOperation,
    ) -> Result<Option<&str>, String> {
        if self.idempotency_key.is_none() && operation.requires_request_key() {
            let kind = match operation.access() {
                OperationAccess::Mutate => "a mutation",
                OperationAccess::Read => "a provider-deduplicated read",
            };
            return Err(format!(
                "{kind} needs an idempotency_key at the top level of the call"
            ));
        }
        Ok(self.idempotency_key.as_deref())
    }

    pub(crate) fn shape(&self) -> Result<ResultShape, String> {
        let required = projected(self.result.required.as_deref(), "result.required")?;
        let optional = projected(self.result.optional.as_deref(), "result.optional")?;
        if let (Some(required), Some(optional)) = (&required, &optional)
            && optional.iter().any(|field| required.contains(field))
        {
            return Err("result.required and result.optional must not overlap".to_owned());
        }
        let projected_fields = required
            .iter()
            .chain(optional.iter())
            .flatten()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        let ephemeral = ephemeral_paths(self.result.ephemeral.as_deref(), &projected_fields)?;
        let total = required.as_ref().map_or(0, Vec::len)
            + optional.as_ref().map_or(0, Vec::len)
            + ephemeral.len();
        if total > MAX_PROJECTED {
            return Err(format!(
                "result.required, result.optional and result.ephemeral must contain at most {MAX_PROJECTED} entries in total"
            ));
        }
        if let Some(expected) = &self.result.equals
            && (expected.is_empty()
                || expected.len() > MAX_PROJECTED
                || expected.keys().any(|field| !valid_field(field)))
        {
            return Err("result.equals must hold 1 to 50 safe top-level fields".to_owned());
        }
        Ok(ResultShape {
            required,
            optional,
            ephemeral,
        })
    }
}

fn projected(fields: Option<&[String]>, name: &str) -> Result<Option<Vec<String>>, String> {
    let Some(fields) = fields else {
        return Ok(None);
    };
    if fields.is_empty() || fields.len() > MAX_PROJECTED {
        return Err(format!("{name} must contain 1 to {MAX_PROJECTED} entries"));
    }
    let mut seen = BTreeSet::new();
    let mut projected = Vec::with_capacity(fields.len());
    for field in fields {
        let field = field.trim();
        if !valid_field(field) {
            return Err(format!("{name} entries must be safe top-level field names"));
        }
        if seen.insert(field) {
            projected.push(field.to_owned());
        }
    }
    Ok(Some(projected))
}

fn ephemeral_paths(
    paths: Option<&[String]>,
    projected: &BTreeSet<&str>,
) -> Result<Vec<Vec<String>>, String> {
    let Some(paths) = paths else {
        return Ok(Vec::new());
    };
    if paths.is_empty() || paths.len() > MAX_EPHEMERAL {
        return Err(format!(
            "result.ephemeral must contain 1 to {MAX_EPHEMERAL} entries"
        ));
    }
    let mut parsed: Vec<Vec<String>> = Vec::with_capacity(paths.len());
    for raw in paths {
        let segments = raw
            .trim()
            .strip_prefix('/')
            .filter(|path| !path.is_empty())
            .map(|path| path.split('/').map(str::to_owned).collect::<Vec<_>>())
            .filter(|segments| {
                (2..=8).contains(&segments.len())
                    && segments.iter().all(|segment| valid_field(segment))
            })
            .ok_or("result.ephemeral entries must name 2 to 8 safe object fields")?;
        if !projected.contains(segments[0].as_str()) {
            return Err(
                "each ephemeral result path must descend from a projected result field".to_owned(),
            );
        }
        if parsed
            .iter()
            .any(|existing| is_prefix(existing, &segments) || is_prefix(&segments, existing))
        {
            return Err("result.ephemeral paths must be unique and non-overlapping".to_owned());
        }
        parsed.push(segments);
    }
    Ok(parsed)
}

fn is_prefix(left: &[String], right: &[String]) -> bool {
    left.len() <= right.len() && left.iter().zip(right).all(|(left, right)| left == right)
}

pub(crate) fn valid_field(field: &str) -> bool {
    !field.is_empty()
        && field.len() <= 100
        && field
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn bounded_text(value: &str, field: &str) -> Result<(), String> {
    if value.trim().is_empty() || value.len() > MAX_TEXT || value.chars().any(char::is_control) {
        Err(format!("{field} must be a safe non-empty value"))
    } else {
        Ok(())
    }
}
