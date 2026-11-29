//! What the runtime's own `store` and `private` connectors answer
//! (`store.md`): one shape per operation, each naming the stream and key it
//! covers, the backend that served it, and the digests a receipt binds.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::json::MAX_PORTABLE_INTEGER;
use crate::schema::{
    BoundedString, BoundedU64, BoundedVec, IsoDate, IsoDateTime, NonEmptyString, RunxSchema,
};
use crate::{Digest, JsonObject};

/// A key's version: an integer every JSON reader keeps exactly, so at most
/// 2^53 - 1, which the store refuses to pass.
pub type StoreVersion = BoundedU64<0, MAX_PORTABLE_INTEGER>;
/// A full stream, `<package>/<stream>`: non-empty, and within the 512
/// characters admission allows a rendered target.
pub type StoreStream = BoundedString<512>;
/// A key, within the 192 characters an operation's input allows.
pub type StoreKey = BoundedString<192>;
/// An event's type, within the 128 characters an append's input allows.
pub type StoreEventType = BoundedString<128>;
/// The name of a field of an event's `data`.
pub type StoreDataField = BoundedString<128>;

/// One shape per operation, so an answer says only what its operation does.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(untagged)]
#[runx_schema(
    id = "runx.store.result.v1",
    url = "https://schemas.runx.ai/runx/store/result/v1.json"
)]
pub enum StoreResult {
    Appended(StoreAppended),
    Conflicted(StoreConflicted),
    AppliedBatch(StoreBatchApplied),
    ConflictedBatch(StoreBatchConflicted),
    Read(StoreRead),
    Inspected(StoreInspected),
    Listed(StoreListed),
    Searched(StoreSearched),
    Series(StoreSeriesRead),
}

/// Every answer's schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum StoreResultSchema {
    #[serde(rename = "runx.store.result.v1")]
    V1,
}

/// The backend that served an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum StoreBackend {
    Sqlite,
    Postgres,
    Redis,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum StoreAppendOperation {
    #[serde(rename = "events.append")]
    EventsAppend,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum StoreReadOperation {
    #[serde(rename = "events.read")]
    EventsRead,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum StoreInspectOperation {
    #[serde(rename = "key.inspect")]
    KeyInspect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum StoreListOperation {
    #[serde(rename = "keys.list")]
    KeysList,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum StoreSearchOperation {
    #[serde(rename = "keys.search")]
    KeysSearch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum StoreSeriesOperation {
    #[serde(rename = "series.read")]
    SeriesRead,
}

/// An append that landed: `committed`, or `replayed`, the same idempotency
/// key with the same event, answered as the first time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum StoreAppliedStatus {
    Committed,
    Replayed,
}

/// An append that appended nothing: `version_conflict`, the key wasn't at
/// the expected version, retried after a read; or `idempotency_conflict`,
/// the idempotency key was used for a different event, checked first and
/// never retried.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum StoreConflictStatus {
    VersionConflict,
    IdempotencyConflict,
}

/// The event an append committed or replayed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreEventRef {
    pub id: String,
    pub digest: Digest,
}

/// Who wrote an event: the package and the digest of the exact bytes it ran
/// from, set by the runtime, never by a caller.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreWriter {
    pub package: NonEmptyString,
    pub digest: Digest,
}

/// One event of a key.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreEvent {
    /// A length-delimited encoding of stream, key and version.
    pub id: NonEmptyString,
    pub version: StoreVersion,
    /// Declared by the writer, never guessed.
    #[serde(rename = "type")]
    pub event_type: StoreEventType,
    pub data: JsonObject,
    /// Covers the writer, the type and the data, and whether the event is
    /// standing, its end date and what's searchable when it states them.
    pub digest: Digest,
    pub idempotency_key: NonEmptyString,
    /// When the store committed it; a fact's own date is in its data.
    pub committed_at: IsoDateTime,
    /// The package that wrote it and the digest of the exact bytes it ran
    /// from, set by the runtime: every event records one.
    pub writer: StoreWriter,
    /// On `private`, whether its key is standing while this is its newest
    /// event: a listing or a search reads the standing keys apart from the
    /// others.
    #[serde(default, skip_serializing_if = "crate::schema::is_default")]
    pub standing: bool,
    /// On `private`, the last date this event is valid: a listing or a
    /// search valid at a later date passes over its key while this is its
    /// newest event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<IsoDate>,
    /// On `private`, the fields of its `data` a search matches its key by
    /// while this is its newest event. An event that names none puts its key
    /// in no search.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::schema::deserialize_some_unique_bounded_items"
    )]
    #[runx_schema(unique_items)]
    pub searchable: Option<BoundedVec<StoreDataField, 1, 16>>,
}

/// An append that committed or replayed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreAppended {
    pub schema: StoreResultSchema,
    pub operation: StoreAppendOperation,
    /// The full stream, `<package>/<stream>`.
    pub stream: StoreStream,
    pub key: StoreKey,
    pub backend: StoreBackend,
    pub result_digest: Digest,
    pub status: StoreAppliedStatus,
    pub before_version: StoreVersion,
    pub version: StoreVersion,
    pub event: StoreEventRef,
    pub chain_digest: Digest,
}

/// An append that conflicted, appending nothing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreConflicted {
    pub schema: StoreResultSchema,
    pub operation: StoreAppendOperation,
    pub stream: StoreStream,
    pub key: StoreKey,
    pub backend: StoreBackend,
    pub result_digest: Digest,
    pub status: StoreConflictStatus,
    pub before_version: StoreVersion,
    pub version: StoreVersion,
    pub chain_digest: Digest,
}

/// The most events one append takes as `events`.
pub const MAX_BATCH_EVENTS: usize = 200;

/// Several events appended to one stream in one transaction (`events`),
/// every one committed, or every one replayed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreBatchApplied {
    pub schema: StoreResultSchema,
    pub operation: StoreAppendOperation,
    pub stream: StoreStream,
    pub backend: StoreBackend,
    pub result_digest: Digest,
    pub status: StoreAppliedStatus,
    /// Each event's answer, in the order the call gave them.
    pub events: BoundedVec<StoreBatchAppliedEvent, 1, MAX_BATCH_EVENTS>,
}

/// One event of an applied batch, committed or replayed as the batch was.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreBatchAppliedEvent {
    pub key: StoreKey,
    pub status: StoreAppliedStatus,
    pub before_version: StoreVersion,
    pub version: StoreVersion,
    pub event: StoreEventRef,
    pub chain_digest: Digest,
}

/// A batch that appended nothing: `version_conflict`, a key not at its
/// expected version, or `idempotency_conflict`, the call's key naming
/// another batch, with what each of its keys held.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreBatchConflicted {
    pub schema: StoreResultSchema,
    pub operation: StoreAppendOperation,
    pub stream: StoreStream,
    pub backend: StoreBackend,
    pub result_digest: Digest,
    pub status: StoreConflictStatus,
    pub events: BoundedVec<StoreBatchConflictedEvent, 1, MAX_BATCH_EVENTS>,
}

/// One event of a batch that appended nothing: `replayed`, its key holding
/// it already; `idempotency_conflict`, its key holding another; or
/// `version_conflict`, its key elsewhere; or `unwritten`, decided against
/// with the batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum StoreBatchConflictedEventStatus {
    Replayed,
    IdempotencyConflict,
    VersionConflict,
    Unwritten,
}

/// One event of a batch that appended nothing, with the event its key holds
/// under the batch's key, when it holds one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreBatchConflictedEvent {
    pub key: StoreKey,
    pub status: StoreBatchConflictedEventStatus,
    pub before_version: StoreVersion,
    pub version: StoreVersion,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<StoreEventRef>,
    pub chain_digest: Digest,
}

/// One page of a key's events, in version order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreRead {
    pub schema: StoreResultSchema,
    pub operation: StoreReadOperation,
    pub stream: StoreStream,
    pub key: StoreKey,
    pub backend: StoreBackend,
    pub result_digest: Digest,
    /// The key's version.
    pub version: StoreVersion,
    /// At most 500, a read's largest page.
    pub events: BoundedVec<StoreEvent, 0, 500>,
    /// The last version in this page, which the next read passes as
    /// `after_version`; with no events, the version read after.
    pub last_version: StoreVersion,
    pub has_more: bool,
    pub chain_digest: Digest,
}

/// A key's version, its newest event whole, and its chain.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreInspected {
    pub schema: StoreResultSchema,
    pub operation: StoreInspectOperation,
    pub stream: StoreStream,
    pub key: StoreKey,
    pub backend: StoreBackend,
    pub result_digest: Digest,
    pub version: StoreVersion,
    /// The key's newest event, or null at version 0.
    pub last_event: Option<StoreEvent>,
    pub chain_digest: Digest,
}

/// A listed key and its newest event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreListedKey {
    pub key: StoreKey,
    pub last_event: StoreEvent,
}

/// One page of a stream's keys, newest commit first.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreListed {
    pub schema: StoreResultSchema,
    pub operation: StoreListOperation,
    pub stream: StoreStream,
    pub backend: StoreBackend,
    pub result_digest: Digest,
    /// At most 100, a listing's largest page.
    pub keys: BoundedVec<StoreListedKey, 0, 100>,
    /// Where the next page starts, or null when there's no further page.
    pub next_cursor: Option<String>,
}

/// A key a search matched, by its newest event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreMatch {
    pub key: StoreKey,
    pub score: f64,
    pub last_event: StoreEvent,
}

/// One page of a search of one stream's current entries, in score order
/// with ties by key.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreSearched {
    pub schema: StoreResultSchema,
    pub operation: StoreSearchOperation,
    pub stream: StoreStream,
    pub backend: StoreBackend,
    pub result_digest: Digest,
    /// At most 100, a search's largest page.
    pub matches: BoundedVec<StoreMatch, 0, 100>,
    pub next_cursor: Option<String>,
}

/// A series read over a span (`store.md`, a series): each measure over the
/// span asked against the span of the same length just before, its points,
/// the items in it, and how each of its days is kept. Its fields are null and
/// its lists empty when the stream keeps nothing yet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreSeriesRead {
    pub schema: StoreResultSchema,
    pub operation: StoreSeriesOperation,
    pub stream: StoreStream,
    pub backend: StoreBackend,
    pub result_digest: Digest,
    /// The end of the last whole hour measured, where every span ends.
    pub measured_through: Option<IsoDateTime>,
    /// When the newest measure was kept.
    pub as_of: Option<IsoDateTime>,
    /// The first day the stream keeps under the version asked.
    pub first_day: Option<IsoDate>,
    pub span: Option<StoreSeriesSpan>,
    pub measures: Vec<StoreSeriesMeasure>,
    /// Each measure's points over the span, by its key.
    pub points: BTreeMap<String, Vec<StoreSeriesPoint>>,
    /// Each list of items asked for, the items within the span, by its name.
    pub items: BTreeMap<String, Vec<JsonObject>>,
    /// Each day of the span, how it's kept, so a refresh fetches only what isn't.
    pub days: Vec<StoreSeriesDay>,
}

/// The span measured, in whole hours, and the span before it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreSeriesSpan {
    pub from: IsoDateTime,
    pub to: IsoDateTime,
    /// As a person reads it, in the offset it was asked in: "22 to 28 Nov".
    pub words: String,
    pub grain: StoreSeriesGrain,
    pub previous: StoreSeriesBounds,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreSeriesBounds {
    pub from: IsoDateTime,
    pub to: IsoDateTime,
    pub words: String,
}

/// What a span is charted in: each hour, or each UTC day.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum StoreSeriesGrain {
    Hour,
    Day,
}

/// How a measure adds up over a span.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum StoreSeriesKind {
    /// Its parts added.
    Sum,
    /// Lists of ids, each counted once.
    Distinct,
    /// A day's value averaged over the whole closed days.
    Average,
    /// A state, read at the span's end against its start.
    Standing,
    /// One sum of another, in percent; its change in points.
    Share,
}

/// One measure over the span. `change` is in percent, or for a share in
/// points, and given only when both spans are kept whole.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreSeriesMeasure {
    pub key: String,
    pub kind: StoreSeriesKind,
    pub value: Option<f64>,
    pub previous: Option<f64>,
    pub change: Option<f64>,
    /// Both spans kept whole.
    pub whole: bool,
    /// What it covered against what, and what isn't kept and why.
    pub words: String,
    /// What `value` covers, as a person reads it beside the value: "30 Oct
    /// to 28 Nov", "at the close of 28 Nov".
    pub value_words: String,
    /// What `previous` covers, beside it; none without a previous.
    pub previous_words: Option<String>,
    pub gaps: Vec<StoreSeriesGap>,
}

/// Part of a span a measure has nothing for, and why.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreSeriesGap {
    pub from: IsoDateTime,
    pub to: IsoDateTime,
    pub why: StoreSeriesGapReason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum StoreSeriesGapReason {
    /// No day is kept there under the version asked.
    NotKept,
    /// The measure is kept by whole UTC days, and the span covers part of one.
    ByDayOnly,
    /// Its hours there weren't measured.
    NotByTheHour,
}

/// One point: `at` an hour ("2026-11-29T21") or a UTC date, `value` null
/// where it isn't kept whole.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreSeriesPoint {
    pub at: String,
    pub value: Option<f64>,
}

/// How one day of the span is kept, with its key's version, which an append
/// to it expects.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreSeriesDay {
    pub day: IsoDate,
    pub state: StoreSeriesDayState,
    pub version: StoreVersion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum StoreSeriesDayState {
    /// Closed and measured whole: never fetched again.
    Final,
    /// Measured, and measured again until it's final.
    Open,
    /// Kept under another version of the view's measures only.
    OtherVersion,
    NotKept,
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::StoreResult;
    use crate::schema::RunxSchema;

    const DIGEST: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000000";
    /// 2^53 − 1, the largest integer every JSON reader keeps exactly.
    const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

    fn event() -> Value {
        json!({
            "id": "6:runx/x,1:k,1", "version": 1, "type": "notes.kept", "data": {},
            "digest": DIGEST, "idempotency_key": "runx:sha256:abc",
            "committed_at": "2026-11-09T00:00:00.000Z",
            "writer": {"package": "runx/notes", "digest": DIGEST},
        })
    }

    fn appended(status: &str) -> Value {
        json!({
            "schema": "runx.store.result.v1", "operation": "events.append",
            "stream": "runx/notes/said", "key": "k", "backend": "sqlite",
            "result_digest": DIGEST, "status": status, "before_version": 0, "version": 1,
            "event": {"id": "6:runx/x,1:k,1", "digest": DIGEST}, "chain_digest": DIGEST,
        })
    }

    fn read(events: Vec<Value>) -> Value {
        json!({
            "schema": "runx.store.result.v1", "operation": "events.read",
            "stream": "runx/notes/said", "key": "k", "backend": "sqlite",
            "result_digest": DIGEST, "version": 1, "events": events, "last_version": 1,
            "has_more": false, "chain_digest": DIGEST,
        })
    }

    fn with(mut value: Value, path: &[&str], field: Value) -> Value {
        let mut at = &mut value;
        for key in &path[..path.len() - 1] {
            at = &mut at[*key];
        }
        at[path[path.len() - 1]] = field;
        value
    }

    fn admits(validator: &jsonschema::Validator, value: &Value) -> bool {
        let valid = validator.is_valid(value);
        assert_eq!(
            valid,
            serde_json::from_value::<StoreResult>(value.clone()).is_ok(),
            "the schema and decoding agree on {value}"
        );
        valid
    }

    /// store.md's rules the code means, carried by the generated schema:
    /// versions within 2^53 − 1, every event with its writer, an event only
    /// with a status that has one,
    /// a non-empty stream, a key and a type within their input bounds, a
    /// non-empty event id and idempotency key, a date-time commit and a page
    /// within its operation's limit.
    #[test]
    fn a_store_result_keeps_store_mds_rules() -> Result<(), String> {
        let schema = StoreResult::json_schema();
        let validator = crate::schema_options()
            .build(&schema)
            .map_err(|error| error.to_string())?;
        let admits = |value: &Value| admits(&validator, value);
        assert!(admits(&appended("committed")));
        assert!(admits(&read(vec![event()])));
        for status in ["version_conflict", "idempotency_conflict"] {
            assert!(!admits(&appended(status)), "a conflict carries no event");
        }
        let conflicted = appended("version_conflict")
            .as_object()
            .map(|object| {
                let mut object = object.clone();
                object.shift_remove("event");
                Value::Object(object)
            })
            .unwrap_or_default();
        assert!(admits(&conflicted));
        let refused = [
            with(
                appended("committed"),
                &["version"],
                json!(MAX_SAFE_INTEGER + 1),
            ),
            with(
                appended("committed"),
                &["before_version"],
                json!(MAX_SAFE_INTEGER + 1),
            ),
            with(
                read(vec![event()]),
                &["last_version"],
                json!(MAX_SAFE_INTEGER + 1),
            ),
            read(vec![with(
                event(),
                &["version"],
                json!(MAX_SAFE_INTEGER + 1),
            )]),
            with(appended("committed"), &["stream"], json!("")),
            with(appended("committed"), &["key"], json!("")),
            with(appended("committed"), &["key"], json!("k".repeat(193))),
            read(vec![with(event(), &["type"], json!("t".repeat(129)))]),
            read(vec![with(event(), &["type"], json!(""))]),
            read(vec![with(event(), &["id"], json!(""))]),
            read(vec![with(event(), &["idempotency_key"], json!(""))]),
            read(vec![with(event(), &["committed_at"], json!("yesterday"))]),
            read(vec![event(); 501]),
            // Every event records its writer: there's no migration, so no
            // event from before writers were recorded.
            read(vec![
                event()
                    .as_object()
                    .map(|object| {
                        let mut object = object.clone();
                        object.shift_remove("writer");
                        Value::Object(object)
                    })
                    .unwrap_or_default(),
            ]),
        ];
        for value in &refused {
            assert!(!admits(value), "{value}");
        }
        assert!(admits(&with(
            appended("committed"),
            &["version"],
            json!(MAX_SAFE_INTEGER)
        )));
        assert!(admits(&read(vec![event(); 500])));
        Ok(())
    }
}
