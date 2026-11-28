use std::collections::{BTreeMap, BTreeSet};

use runx_contracts::{
    Actor, ApprovalGate, ExecutionEvent, JsonObject, JsonValue, ResolutionRequest,
    ResolutionResponse, sha256_prefixed,
};
use thiserror::Error;

use crate::{Host, RuntimeError};

#[derive(Debug, Error)]
pub enum ApprovalError {
    #[error(transparent)]
    Runtime(#[from] RuntimeError),
    #[error(
        "approval response payload from {by} must be a boolean or {{approved: bool, reason?: string}}, got {payload_type}"
    )]
    NonBooleanPayload {
        by: Actor,
        payload_type: &'static str,
    },
    #[error("only a person decides an approval, and this came from {by}")]
    PersonRequired { by: Actor },
    #[error("approval gate serialization failed while {context}: {source}")]
    Json {
        context: String,
        #[source]
        source: serde_json::Error,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum ApprovalResolution {
    Approved {
        by: Actor,
        idempotency_key: String,
        reason: Option<String>,
        /// What the person changed before approving, by the field its gate
        /// offered to revise (control.md §5).
        revise: Option<JsonObject>,
    },
    /// A person said no.
    Declined {
        by: Actor,
        idempotency_key: String,
        reason: Option<String>,
    },
    Pending {
        idempotency_key: String,
    },
}

impl ApprovalResolution {
    #[must_use]
    pub fn approved(&self) -> Option<bool> {
        match self {
            Self::Approved { .. } => Some(true),
            Self::Declined { .. } => Some(false),
            Self::Pending { .. } => None,
        }
    }

    #[must_use]
    /// Who decided it.
    pub fn by(&self) -> Option<&Actor> {
        match self {
            Self::Approved { by, .. } | Self::Declined { by, .. } => Some(by),
            Self::Pending { .. } => None,
        }
    }

    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Approved { reason, .. } | Self::Declined { reason, .. } => reason.as_deref(),
            Self::Pending { .. } => None,
        }
    }

    #[must_use]
    pub fn idempotency_key(&self) -> &str {
        match self {
            Self::Approved {
                idempotency_key, ..
            }
            | Self::Declined {
                idempotency_key, ..
            }
            | Self::Pending { idempotency_key } => idempotency_key,
        }
    }
}

#[derive(Debug, Default)]
pub struct LocalApprovalGateResolver {
    requested: BTreeSet<String>,
    resolved: BTreeMap<String, CachedApproval>,
}

impl LocalApprovalGateResolver {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn request_approval(
        &mut self,
        host: &mut dyn Host,
        id: impl Into<String>,
        gate: ApprovalGate,
    ) -> Result<ApprovalResolution, ApprovalError> {
        let id = id.into();
        let idempotency_key = approval_idempotency_key(&gate)?;
        if let Some(cached) = self.resolved.get(&idempotency_key) {
            return Ok(cached.resolution(idempotency_key));
        }

        self.report_requested(host, &id, &gate, &idempotency_key)?;
        let response = host.resolve(ResolutionRequest::Approval {
            id: id.clone().into(),
            gate: Box::new(gate.clone()),
        })?;
        let Some(response) = response else {
            return Ok(ApprovalResolution::Pending { idempotency_key });
        };

        self.resolve_response(host, &id, &gate, idempotency_key, response)
    }

    fn report_requested(
        &mut self,
        host: &mut dyn Host,
        id: &str,
        gate: &ApprovalGate,
        idempotency_key: &str,
    ) -> Result<(), ApprovalError> {
        if self.requested.insert(idempotency_key.to_owned()) {
            host.report(requested_event(id, gate, idempotency_key))?;
        }
        Ok(())
    }

    fn resolve_response(
        &mut self,
        host: &mut dyn Host,
        id: &str,
        gate: &ApprovalGate,
        idempotency_key: String,
        response: ResolutionResponse,
    ) -> Result<ApprovalResolution, ApprovalError> {
        let cached = CachedApproval::from_response(response)?;
        host.report(resolved_event(id, gate, &idempotency_key, &cached))?;
        let resolution = cached.resolution(idempotency_key.clone());
        self.resolved.insert(idempotency_key, cached);
        Ok(resolution)
    }
}

pub fn request_approval(
    host: &mut dyn Host,
    id: impl Into<String>,
    gate: ApprovalGate,
) -> Result<ApprovalResolution, ApprovalError> {
    LocalApprovalGateResolver::new().request_approval(host, id, gate)
}

/// What a declined approval says when the person gave no reason.
pub(crate) const DECLINED: &str = "the person declined it, so it didn't run";

/// The person's no, in their words or [`DECLINED`], when `response` is one:
/// read by the same rule every approval is.
pub(crate) fn declined(response: &ResolutionResponse) -> Option<String> {
    let decision = CachedApproval::from_response(response.clone()).ok()?;
    (!decision.approved).then(|| decision.reason.unwrap_or_else(|| DECLINED.to_owned()))
}

pub fn approval_idempotency_key(gate: &ApprovalGate) -> Result<String, ApprovalError> {
    let canonical =
        runx_contracts::to_canonical_bytes(gate).map_err(|source| ApprovalError::Json {
            context: "serializing approval gate".to_owned(),
            source: source.into(),
        })?;
    Ok(sha256_prefixed(&canonical))
}

/// The largest payload a gate carries inline; a larger one is a project
/// artifact.
const GATE_PAYLOAD_INLINE_BYTES: usize = 64 * 1024;

/// Carry `value`, what executes once `gate` is approved, on the gate: its
/// stable digest as `summary.payload_digest`, the value itself inline, or
/// over 64 KiB as a project artifact of run `run_id` whose bytes are its
/// canonical JSON, so a host recomputes the digest before it offers Approve,
/// and, when `presents` says how, the value as a person reads it, drawn from
/// the value itself.
pub(crate) fn carry_payload(
    gate: &mut ApprovalGate,
    value: JsonValue,
    presents: Option<&runx_contracts::Presents>,
    artifacts: &std::path::Path,
    run_id: &str,
) -> Result<(), String> {
    gate.presented = presents.map(|presents| presents.present(&value));
    let bytes = runx_contracts::to_canonical_bytes(&value).map_err(|error| error.to_string())?;
    gate.summary.get_or_insert_with(JsonObject::new).insert(
        "payload_digest".to_owned(),
        JsonValue::String(sha256_prefixed(&bytes)),
    );
    if bytes.len() <= GATE_PAYLOAD_INLINE_BYTES {
        gate.payload = Some(value);
        return Ok(());
    }
    let labels = runx_contracts::ArtifactLabels::of_value(&value);
    gate.payload_artifact = Some(crate::services::persist_canonical_json_artifact(
        artifacts,
        run_id,
        "approvals",
        gate.id.as_str(),
        &value,
        labels,
    )?);
    Ok(())
}

#[derive(Clone, Debug)]
struct CachedApproval {
    by: Actor,
    approved: bool,
    reason: Option<String>,
    revise: Option<JsonObject>,
}

impl CachedApproval {
    // The single choke point for an approval decision. The boolean stays the
    // decision: a bare `true`/`false` or
    // `{ "approved": bool, "reason"?: string }` from a person is accepted.
    // Anyone else, and every other shape (including an object whose
    // `approved` is not strictly a boolean), fails closed.
    fn from_response(response: ResolutionResponse) -> Result<Self, ApprovalError> {
        let payload_type = payload_type(&response.payload);
        let by = response.by;
        if !by.is_person() {
            return Err(ApprovalError::PersonRequired { by });
        }
        let reject = || ApprovalError::NonBooleanPayload {
            by: by.clone(),
            payload_type,
        };
        match response.payload {
            JsonValue::Bool(approved) => Ok(Self {
                by,
                approved,
                reason: None,
                revise: None,
            }),
            JsonValue::Object(object) => {
                let Some(JsonValue::Bool(approved)) = object.get("approved") else {
                    return Err(reject());
                };
                let reason = match object.get("reason") {
                    None | Some(JsonValue::Null) => None,
                    Some(JsonValue::String(reason)) if !reason.trim().is_empty() => {
                        Some(reason.clone())
                    }
                    Some(_) => return Err(reject()),
                };
                // Only a yes revises: a decline changes nothing.
                let revise = match object.get("revise") {
                    None | Some(JsonValue::Null) => None,
                    Some(JsonValue::Object(revise)) if *approved && !revise.is_empty() => {
                        Some(revise.clone())
                    }
                    Some(_) => return Err(reject()),
                };
                Ok(Self {
                    by,
                    approved: *approved,
                    reason,
                    revise,
                })
            }
            _ => Err(reject()),
        }
    }

    fn resolution(&self, idempotency_key: String) -> ApprovalResolution {
        if self.approved {
            ApprovalResolution::Approved {
                by: self.by.clone(),
                idempotency_key,
                reason: self.reason.clone(),
                revise: self.revise.clone(),
            }
        } else {
            ApprovalResolution::Declined {
                by: self.by.clone(),
                idempotency_key,
                reason: self.reason.clone(),
            }
        }
    }
}

fn requested_event(id: &str, gate: &ApprovalGate, idempotency_key: &str) -> ExecutionEvent {
    ExecutionEvent::ResolutionRequested {
        message: format!("approval {} requested", gate.id),
        data: Some(JsonValue::Object(event_data(id, gate, idempotency_key))),
    }
}

fn resolved_event(
    id: &str,
    gate: &ApprovalGate,
    idempotency_key: &str,
    approval: &CachedApproval,
) -> ExecutionEvent {
    let mut data = event_data(id, gate, idempotency_key);
    data.insert("by".to_owned(), actor_value(&approval.by));
    data.insert("approved".to_owned(), JsonValue::Bool(approval.approved));
    if let Some(reason) = &approval.reason {
        data.insert("reason".to_owned(), JsonValue::String(reason.clone()));
    }
    let decision = if approval.approved {
        "approved"
    } else {
        "declined"
    };
    ExecutionEvent::ResolutionResolved {
        message: format!("approval {} {decision}", gate.id),
        data: Some(JsonValue::Object(data)),
    }
}

fn event_data(id: &str, gate: &ApprovalGate, idempotency_key: &str) -> JsonObject {
    let mut data = JsonObject::new();
    data.insert("request_id".to_owned(), JsonValue::String(id.to_owned()));
    data.insert(
        "gate_id".to_owned(),
        JsonValue::String(gate.id.as_str().to_owned()),
    );
    if let Some(gate_type) = &gate.gate_type {
        data.insert("gate_type".to_owned(), JsonValue::String(gate_type.clone()));
    }
    data.insert(
        "idempotency_key".to_owned(),
        JsonValue::String(idempotency_key.to_owned()),
    );
    data
}

/// An actor as an event's data holds it.
pub(crate) fn actor_value(by: &Actor) -> JsonValue {
    JsonValue::from_serialize(by).unwrap_or(JsonValue::Null)
}

fn payload_type(payload: &JsonValue) -> &'static str {
    match payload {
        JsonValue::Null => "null",
        JsonValue::Bool(_) => "boolean",
        JsonValue::Number(_) => "number",
        JsonValue::String(_) => "string",
        JsonValue::Array(_) => "array",
        JsonValue::Object(_) => "object",
    }
}
