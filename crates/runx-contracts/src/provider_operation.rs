//! Provider operation readback packet contract.

use serde::{Deserialize, Serialize};

use crate::JsonValue;
use crate::schema::RunxSchema;

/// The provider-neutral packet emitted after a provider operation has been
/// projected and, for mutations, independently read back. Provider adapters
/// own the shape of `result`; runx owns this envelope and its identity fields.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.provider.operation.v1")]
pub struct ProviderOperationPacket {
    pub schema: String,
    pub status: String,
    pub provider: String,
    pub operation: String,
    pub target: String,
    pub result: JsonValue,
    pub transport: String,
    pub readback_uri: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub principal_uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grant_uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finality: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// What the operation meant when the call was admitted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_digest: Option<String>,
    /// The local implementation that ran; absent for hosted calls.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub implementation_digest: Option<String>,
    /// What a priced call cost; absent when the operation declares no cost.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost: Option<crate::connector::CallCost>,
    /// The act this call's key had already done, which the call returns,
    /// acting no further: a key means one intent (D34).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub already_done: Option<AlreadyDone>,
}

/// An act a key had already done: the receipt that sealed it and the plan
/// it was done with, which may not be the plan the later call carried.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct AlreadyDone {
    pub receipt_id: String,
    pub plan_digest: String,
}

impl ProviderOperationPacket {
    /// The packet an operation step's artifact is checked against.
    #[must_use]
    pub fn packet_id() -> crate::PacketId {
        crate::PacketId::core("runx.provider.operation.v1")
    }

    /// The packet as the model that made the call reads it. Every field is
    /// named here as shown to that model or as runx's own, with no rest, so
    /// a field the packet gains can't compile until it's decided which.
    #[must_use]
    pub fn viewed(&self) -> ProviderOperationView<'_> {
        let Self {
            // Shown: how it ended and whether that's final, what it acted on
            // and as which account, what the provider returned and named the
            // act, what it cost, and the act its key had already done.
            status,
            finality,
            target,
            account_id,
            operation_id,
            result,
            cost,
            already_done,
            // runx's own, in its record and in the call's exact result: the
            // packet's schema; the call's own target, which names the
            // provider, the operation and its access; its digests; where its
            // readback lies; its transport and host; the principal and grant
            // it ran under; and the key its call already holds.
            schema: _,
            provider: _,
            operation: _,
            access: _,
            plan_digest: _,
            result_digest: _,
            operation_digest: _,
            implementation_digest: _,
            readback_uri: _,
            transport: _,
            host: _,
            principal_uri: _,
            grant_uri: _,
            idempotency_key: _,
        } = self;
        ProviderOperationView {
            status,
            finality: finality.as_deref(),
            target,
            account_id: account_id.as_deref(),
            operation_id: operation_id.as_deref(),
            result,
            // A call that charged nothing has no cost to read.
            cost: cost.as_ref().filter(|cost| {
                cost.quoted_usd_micro.unwrap_or(0) > 0 || cost.settled_usd_micro.unwrap_or(0) > 0
            }),
            already_done: already_done.as_ref().map(|done| done.receipt_id.as_str()),
        }
    }
}

/// An operation's result as the model that called it reads it
/// ([`ProviderOperationPacket::viewed`]): never a contract of its own, since
/// the call's exact result, which a turn forwards as its answer, is the
/// packet whole.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ProviderOperationView<'a> {
    pub status: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finality: Option<&'a str>,
    pub target: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<&'a str>,
    pub result: &'a JsonValue,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost: Option<&'a crate::connector::CallCost>,
    /// The receipt of the act this call's key had already done.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub already_done: Option<&'a str>,
}

#[cfg(test)]
mod tests {
    use super::ProviderOperationPacket;
    use crate::schema::RunxSchema;

    #[test]
    fn the_packet_id_is_the_contract_schema_id() {
        assert_eq!(
            ProviderOperationPacket::json_schema()
                .get("x-runx-schema")
                .and_then(serde_json::Value::as_str),
            Some(ProviderOperationPacket::packet_id().as_str())
        );
    }
}
