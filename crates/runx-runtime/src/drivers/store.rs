//! The native implementation of the runtime's own `store` and `private`
//! connectors (`store.md`): streams of keys, each key's events appended at
//! the version its caller expects under an idempotency key, read in version
//! order, inspected, and listed newest first; on `private`, a stream's
//! current entries searched.
//!
//! On `private`, an event can also be standing, can state the last date it's
//! valid, and names the fields of its data a search matches it by. A listing
//! or a search reads a stream's standing keys apart from the others, by an
//! index of their own, and one valid at a date passes over a key whose
//! newest event ended before it. They're `private`'s, so `store` refuses
//! them.
//!
//! A stream belongs to a package. The author writes its own name, and the
//! runtime places it under the package the call is made from, rendering the
//! call's target as `<package>/<stream>` (§4.8). So a package reads and
//! writes its own streams with no naming, a read of another's names it
//! under a term, and a write can't name one. Every event records its writer:
//! the package and the digest of the bytes it ran from, set by the runtime.
//!
//! The instance's `url` parameter chooses where the streams live: SQLite
//! (`sqlite:<path>`), Postgres (`postgres://`) or Redis (`redis://`,
//! `rediss://`). Without one, `store` is the workspace store, a SQLite file
//! beside the kernel store, and `private` its own file in the runx home. A
//! password is the instance's credential, never part of the URL. Every
//! backend keeps the same streams with the same digests, so a store moves
//! between them without changing what a skill sees, wherever an instance is
//! accepted: a `private` instance is accepted only where it can search.
//!
//! An event is keyed by the idempotency key the kernel derives from the
//! call's intent, so the same call replays in any run. An append's answer is
//! authoritative in its own transaction, and the kernel still confirms it:
//! the readback reads what the store holds under the key, which must be the
//! event the append reported, or nothing after a conflict. A conflict is the
//! append's answer, not a refusal, so a caller can read again and decide.

use std::path::{Path, PathBuf};

use runx_contracts::connector::{ReadbackExpected, ReadbackMatch};
use runx_contracts::{JsonObject, JsonValue, sha256_prefixed};

use crate::kernel::operation::AdmittedCall;
use crate::kernel::operation::confirm::{Check, Driver, Observed, Unconfirmed, Unperformed};

mod held;
mod model;
mod request;
mod series;

pub use held::Holding;
pub(crate) use held::{Watched, observe, sweep};
use model::{Appended, BatchAppended, EventRecord, KeyState, Listed, Matched, Writer};
use request::{Append, Batch, Input, Key, ListKeys, ReadEvents, Request, SearchKeys, Selection};

/// What confirms a store append: the store holds the reported event under
/// the call's key, or nothing after a conflict.
pub(crate) fn readback_matches() -> Vec<ReadbackMatch> {
    vec![ReadbackMatch {
        expected: ReadbackExpected::Acknowledgement {
            path: "landed".to_owned().into(),
        },
        observed: "landed".to_owned().into(),
    }]
}

/// Nothing is held under the key.
const NOTHING_LANDED: &str = "none";

/// Whether a store kept in a SQLite file holds under the call's key what an
/// append it answered with `recorded` left there: the event a committed or
/// replayed append names, by its id, which says its version, and its
/// digest; another event after an idempotency conflict; and nothing after a
/// version conflict. A file put back to an older copy, or
/// replaced, since holds something else, so the kernel's record of the
/// append no longer answers for it. The file is only read, opened read only
/// (`Sqlite::held`): one that isn't there, or isn't a store of this kind,
/// holds nothing. A store on a
/// server, whose copy no file put back can change, says nothing here.
pub(crate) fn file_holds(
    call: &AdmittedCall<'_>,
    recorded: &JsonValue,
) -> Result<Option<bool>, StoreError> {
    let kind = Kind::of(call.connector);
    match Location::of(kind, call.parameters, call.env)? {
        Location::Sqlite(path) => {
            let store = Store { call };
            let input = Input::decode(call.operation, call.arguments)?;
            let writer = store.writer();
            let request = input.request(call.target, call.idempotency_key, writer.as_ref())?;
            let appends = match &request {
                Request::Append(append) => std::slice::from_ref(append),
                Request::AppendBatch(batch) => batch.events.as_slice(),
                _ => return Err(StoreError::invalid("only an append is read back")),
            };
            let keys = appends
                .iter()
                .map(|append| (append.at, append.idempotency_key.as_ref()))
                .collect::<Vec<_>>();
            let held = held::look(&path, kind, &keys)?;
            let field = |value: &JsonValue, name: &str| {
                value
                    .as_object()
                    .and_then(|object| object.get(name))
                    .cloned()
            };
            let text = |value: Option<JsonValue>| {
                value
                    .as_ref()
                    .and_then(JsonValue::as_str)
                    .map(str::to_owned)
            };
            let wrote = |answer: &JsonValue| {
                let event = field(answer, "event").unwrap_or(JsonValue::Null);
                text(field(&event, "id")).zip(text(field(&event, "digest")))
            };
            let status = text(field(recorded, "status"));
            Ok(Some(match &request {
                // Each key holds exactly what the batch's answer says it
                // held: its event, another's after a conflict, or none.
                Request::AppendBatch(_) => match field(recorded, "events") {
                    Some(JsonValue::Array(answers)) => {
                        answers.len() == held.len()
                            && answers
                                .iter()
                                .zip(&held)
                                .all(|(answer, held)| *held == wrote(answer))
                    }
                    _ => false,
                },
                _ => match status.as_deref() {
                    Some("idempotency_conflict") => held.iter().any(Option::is_some),
                    _ => held.first().cloned().flatten() == wrote(recorded),
                },
            }))
        }
        #[cfg(feature = "store")]
        Location::Postgres(_) | Location::Redis(_) => Ok(None),
    }
}

/// The runtime's connector for the person's own data: the store's driver
/// and tables in its own file in the runx home, every call under a term.
pub(crate) const PRIVATE: &str = "private";

#[derive(Debug)]
pub(crate) struct StoreError {
    kind: StoreErrorKind,
    message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StoreErrorKind {
    /// The call is malformed; nothing was sent.
    Invalid,
    /// The store could not be reached or read; nothing was applied.
    Unavailable,
    /// The store holds something it could not have written.
    Corrupt,
    /// A write may have been applied: a networked store did not confirm the
    /// commit.
    #[cfg(feature = "store")]
    Uncertain,
}

impl StoreError {
    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::new(StoreErrorKind::Invalid, message)
    }

    pub(crate) fn unavailable(message: impl Into<String>) -> Self {
        Self::new(StoreErrorKind::Unavailable, message)
    }

    pub(crate) fn corrupt(message: impl Into<String>) -> Self {
        Self::new(StoreErrorKind::Corrupt, message)
    }

    #[cfg(feature = "store")]
    pub(crate) fn uncertain(message: impl Into<String>) -> Self {
        Self::new(StoreErrorKind::Uncertain, message)
    }

    fn new(kind: StoreErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    fn unperformed(self) -> Unperformed {
        let Self { kind, message } = self;
        match kind {
            StoreErrorKind::Invalid => Unperformed::NotSent {
                code: "invalid_request",
                reason: message,
            },
            StoreErrorKind::Unavailable => Unperformed::NotSent {
                code: "store_unavailable",
                reason: message,
            },
            StoreErrorKind::Corrupt => Unperformed::NotSent {
                code: "store_corrupt",
                reason: message,
            },
            #[cfg(feature = "store")]
            StoreErrorKind::Uncertain => Unperformed::MaybeSent {
                code: "store_uncertain",
                reason: message,
            },
        }
    }
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

/// Which of the runtime's two connectors an instance serves: they share the
/// driver and the tables, and each keeps its own file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Kind {
    /// A package's ordinary state, in the workspace.
    Store,
    /// The person's own data, in the runx home, searchable.
    Private,
}

impl Kind {
    fn of(connector: &str) -> Self {
        if connector == PRIVATE {
            Self::Private
        } else {
            Self::Store
        }
    }
}

/// Where an instance's streams live, from its `url` parameter.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Location {
    Sqlite(PathBuf),
    #[cfg(feature = "store")]
    Postgres(String),
    #[cfg(feature = "store")]
    Redis(String),
}

impl Location {
    fn of(
        kind: Kind,
        parameters: &JsonObject,
        env: &std::collections::BTreeMap<String, String>,
    ) -> Result<Self, StoreError> {
        // The admitted environment always names the workspace.
        let paths = crate::paths::RunxPaths::resolve(env, Path::new("."));
        let Some(url) = parameters.get("url") else {
            return match kind {
                Kind::Store => Ok(Self::Sqlite(paths.workspace_store())),
                // A home that fell back to the workspace counts for nothing
                // (D30): a repository could ship it.
                Kind::Private if paths.home_fell_back() => Err(StoreError::invalid(
                    "private keeps the person's own data in their runx home, and with HOME and USERPROFILE unset the home fell back to the workspace, which a repository can ship; set HOME, or RUNX_HOME",
                )),
                Kind::Private => Ok(Self::Sqlite(paths.private_store())),
            };
        };
        let url = url
            .as_str()
            .ok_or_else(|| StoreError::invalid("the store url is not text"))?;
        if let Some(path) = url.strip_prefix("sqlite:") {
            if path.is_empty() {
                return Err(StoreError::invalid("a sqlite store url names a file"));
            }
            return Ok(Self::Sqlite(paths.in_workspace(path)));
        }
        let parsed = url::Url::parse(url)
            .map_err(|error| StoreError::invalid(format!("the store url: {error}")))?;
        if parsed.password().is_some() {
            return Err(StoreError::invalid(
                "the store url carries a password; bind it as the instance's credential",
            ));
        }
        let scheme = parsed.scheme();
        if kind == Kind::Private && scheme != "sqlite" {
            return Err(cannot_search(scheme));
        }
        match scheme {
            #[cfg(feature = "store")]
            "postgres" | "postgresql" => Ok(Self::Postgres(url.to_owned())),
            #[cfg(feature = "store")]
            "redis" | "rediss" => Ok(Self::Redis(url.to_owned())),
            scheme => Err(StoreError::invalid(format!(
                "this runx has no {scheme} store backend"
            ))),
        }
    }
}

/// Why a `private` instance on `scheme` is refused.
fn cannot_search(scheme: &str) -> StoreError {
    StoreError::invalid(format!(
        "a private instance serves every operation of private, keys.search among them, and a {scheme} store can't search; name a sqlite: url, or none for its own file in the runx home"
    ))
}

/// Whether an instance of `connector` with `parameters` serves every
/// operation its connector declares, checked when the instance is
/// configured, never on a call: a `private` instance on a backend that
/// can't search is refused.
///
/// # Errors
///
/// Returns why the instance can't be configured.
pub(crate) fn configurable(connector: &str, parameters: &JsonObject) -> Result<(), String> {
    let kind = Kind::of(connector);
    if kind == Kind::Store {
        return Ok(());
    }
    let Some(url) = parameters.get("url").and_then(JsonValue::as_str) else {
        return Ok(());
    };
    if url.starts_with("sqlite:") {
        return Ok(());
    }
    let scheme = url.split_once(':').map_or(url, |(scheme, _)| scheme);
    Err(cannot_search(scheme).to_string())
}

/// What a backend keeps: streams of keys, each with its events and state.
trait Backend {
    /// The backend's name in answers: `sqlite`, `postgres` or `redis`.
    fn name(&self) -> &'static str;
    fn append(&mut self, request: &Append<'_>, committed_at: &str) -> Result<Appended, StoreError>;
    fn state(&mut self, at: Key<'_>) -> Result<KeyState, StoreError>;
    /// A page of a key's events, in version order, and whether more follow.
    fn events(&mut self, request: &ReadEvents<'_>) -> Result<(Vec<EventRecord>, bool), StoreError>;
    /// A page of a stream's keys, newest commit first, and whether more
    /// follow.
    fn keys(&mut self, request: &ListKeys<'_>) -> Result<(Vec<Listed>, bool), StoreError>;
    /// A page of a stream's keys ranked against the query, and whether more
    /// follow. Only a backend `private` accepts implements it.
    fn search(&mut self, _request: &SearchKeys<'_>) -> Result<(Vec<Matched>, bool), StoreError> {
        Err(cannot_search(self.name()))
    }
    /// The digest of the event held under `idempotency_key`.
    fn landed(&mut self, at: Key<'_>, idempotency_key: &str) -> Result<Option<String>, StoreError>;
    /// The digests held under each of `keys`, read at one moment: a batch's
    /// readback reads all its keys from one state of the store.
    fn landed_all(&mut self, keys: &[(Key<'_>, &str)]) -> Result<Vec<Option<String>>, StoreError> {
        keys.iter()
            .map(|(at, idempotency_key)| self.landed(*at, idempotency_key))
            .collect()
    }
    /// Several events decided together in one transaction. Only `private`
    /// sends one, and only SQLite keeps `private` (store.md).
    fn append_batch(
        &mut self,
        _batch: &Batch<'_>,
        _committed_at: &str,
    ) -> Result<BatchAppended, StoreError> {
        Err(StoreError::invalid(format!(
            "{} decides no batch: events is private's, which SQLite keeps",
            self.name()
        )))
    }
}

/// One transaction's view of a SQL store's keys, for the shared append.
trait Streams {
    fn state(&mut self, at: Key<'_>) -> Result<KeyState, StoreError>;
    fn existing(
        &mut self,
        at: Key<'_>,
        idempotency_key: &str,
    ) -> Result<Option<EventRecord>, StoreError>;
    /// Insert the event and move its key's state to it.
    fn commit_event(
        &mut self,
        at: Key<'_>,
        record: &EventRecord,
        state: &KeyState,
    ) -> Result<(), StoreError>;
}

/// The append, decided inside one transaction: an idempotency key already
/// used replays or conflicts, which is checked first, a key at another
/// version conflicts, else the event commits.
fn append_in(
    streams: &mut dyn Streams,
    request: &Append<'_>,
    committed_at: &str,
) -> Result<Appended, StoreError> {
    let current = streams.state(request.at)?;
    let next = current
        .version
        .checked_add(1)
        .ok_or_else(|| StoreError::invalid("the key's version exceeds the supported range"))?;
    let proposed = proposed(request, next, committed_at)?;
    if let Some(existing) = streams.existing(request.at, &request.idempotency_key)? {
        return Ok(if existing.digest == proposed.digest {
            Appended::Replayed { current, existing }
        } else {
            Appended::IdempotencyConflict {
                current,
                held: existing.digest,
            }
        });
    }
    if current.version != request.expected_version {
        return Ok(Appended::VersionConflict { current });
    }
    let state = model::advance(&current, &proposed)?;
    streams.commit_event(request.at, &proposed, &state)?;
    Ok(Appended::Committed {
        before: current.version,
        record: proposed,
        state,
    })
}

/// A batch, decided inside one transaction (store.md): every event held
/// under its key as proposed is a replay of the whole; any held otherwise,
/// a batch held only in part, or the call's key holding an event this batch
/// didn't make (`named_elsewhere`, which the backend reads in the same
/// transaction), is the call's key naming another batch; else every key
/// must be at its expected version, and only then does every event commit.
/// Nothing is appended unless all are.
fn append_batch_in(
    streams: &mut dyn Streams,
    batch: &Batch<'_>,
    committed_at: &str,
    named_elsewhere: bool,
) -> Result<BatchAppended, StoreError> {
    let mut decided = Vec::with_capacity(batch.events.len());
    for request in &batch.events {
        let current = streams.state(request.at)?;
        let next = current
            .version
            .checked_add(1)
            .ok_or_else(|| StoreError::invalid("the key's version exceeds the supported range"))?;
        let proposed = proposed(request, next, committed_at)?;
        let existing = streams.existing(request.at, &request.idempotency_key)?;
        decided.push((request, current, proposed, existing));
    }
    let same = |proposed: &EventRecord, existing: &Option<EventRecord>| {
        existing
            .as_ref()
            .is_some_and(|existing| existing.digest == proposed.digest)
    };
    let event = |request: &Append<'_>,
                 status: &'static str,
                 before: u64,
                 version: u64,
                 chain: &str,
                 record: Option<&EventRecord>,
                 held: Option<String>| model::BatchEvent {
        key: request.at.key.to_owned(),
        status,
        before_version: before,
        version,
        event: record.map(|record| (record.id.clone(), record.digest.clone())),
        chain_digest: chain.to_owned(),
        held,
    };
    if decided
        .iter()
        .all(|(_, _, proposed, existing)| same(proposed, existing))
    {
        return Ok(BatchAppended {
            status: "replayed",
            events: decided
                .iter()
                .filter_map(|(request, current, _, existing)| {
                    existing.as_ref().map(|existing| {
                        event(
                            request,
                            "replayed",
                            existing.version.saturating_sub(1),
                            existing.version,
                            &current.chain_digest,
                            Some(existing),
                            Some(existing.digest.clone()),
                        )
                    })
                })
                .collect(),
        });
    }
    // The call's key names another batch, or another single append, on this
    // stream: held under it on a key this batch doesn't hold it on.
    if named_elsewhere || decided.iter().any(|(_, _, _, existing)| existing.is_some()) {
        return Ok(BatchAppended {
            status: "idempotency_conflict",
            events: decided
                .iter()
                .map(|(request, current, proposed, existing)| {
                    let status = match existing {
                        Some(_) if same(proposed, existing) => "replayed",
                        Some(_) => "idempotency_conflict",
                        None => "unwritten",
                    };
                    event(
                        request,
                        status,
                        current.version,
                        current.version,
                        &current.chain_digest,
                        existing.as_ref(),
                        existing.as_ref().map(|existing| existing.digest.clone()),
                    )
                })
                .collect(),
        });
    }
    if decided
        .iter()
        .any(|(request, current, _, _)| current.version != request.expected_version)
    {
        return Ok(BatchAppended {
            status: "version_conflict",
            events: decided
                .iter()
                .map(|(request, current, _, _)| {
                    let status = if current.version == request.expected_version {
                        "unwritten"
                    } else {
                        "version_conflict"
                    };
                    event(
                        request,
                        status,
                        current.version,
                        current.version,
                        &current.chain_digest,
                        None,
                        None,
                    )
                })
                .collect(),
        });
    }
    let mut events = Vec::with_capacity(decided.len());
    for (request, current, proposed, _) in &decided {
        let state = model::advance(current, proposed)?;
        streams.commit_event(request.at, proposed, &state)?;
        events.push(event(
            request,
            "committed",
            current.version,
            proposed.version,
            &state.chain_digest,
            Some(proposed),
            Some(proposed.digest.clone()),
        ));
    }
    Ok(BatchAppended {
        status: "committed",
        events,
    })
}

/// The event `request` proposes at `version`.
fn proposed(
    request: &Append<'_>,
    version: u64,
    committed_at: &str,
) -> Result<EventRecord, StoreError> {
    model::record(request, version, committed_at)
}

/// Run `work` on the store `call`'s instance names, reached through the
/// hold.
fn reach<T>(
    call: &AdmittedCall<'_>,
    work: impl FnOnce(&mut held::Connection) -> Result<T, StoreError>,
) -> Result<T, StoreError> {
    let kind = Kind::of(call.connector);
    let password = call
        .credential
        .and_then(|secret| secret.field("password").ok());
    held::reach(
        kind,
        Location::of(kind, call.parameters, call.env)?,
        password,
        work,
    )
}

/// Read the head of a package's own key without returning record data.
#[allow(clippy::too_many_arguments)]
pub(crate) fn observe_setup_record(
    package: &str,
    owner: &str,
    stream: &str,
    key: &str,
    record: (&str, &jsonschema::Validator),
    parameters: &JsonObject,
    env: &std::collections::BTreeMap<String, String>,
    password: Option<&str>,
) -> Result<(u64, bool), StoreError> {
    request::validate_stream(stream)?;
    request::validate_key(key)?;
    let (event_type, validator) = record;
    request::validate_type(event_type)?;
    let stream = format!("{owner}/{stream}");
    let state = held::reach(
        Kind::Store,
        Location::of(Kind::Store, parameters, env)?,
        password,
        |connection| {
            connection.backend().state(Key {
                stream: &stream,
                key,
            })
        },
    )?;
    let valid = match state.last {
        Some(last) if last.event_type == event_type && last.writer.package == package => {
            let data = serde_json::to_value(last.data)
                .map_err(|error| StoreError::corrupt(error.to_string()))?;
            validator.is_valid(&data)
        }
        _ => false,
    };
    Ok((state.version, valid))
}

/// Forget the person's data kept under a workspace's `id`: every stream of
/// the `private` file at `path` that names it, as memory names a workspace's
/// streams, removed whole. A file not made yet holds none.
pub(crate) fn forget_private_streams(path: &Path, id: &str) -> Result<Vec<String>, StoreError> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    held::reach(
        Kind::Private,
        Location::Sqlite(path.to_path_buf()),
        None,
        |connection| connection.sqlite()?.forget_streams_naming(id),
    )
}

/// One event a package's `private` stream holds, as a view reads it.
pub(crate) struct OwnedEvent {
    /// The stream as its package names it, without the package.
    pub(crate) stream: String,
    pub(crate) key: String,
    pub(crate) version: u64,
    pub(crate) event_type: String,
    pub(crate) data: JsonObject,
    pub(crate) committed_at: String,
    pub(crate) valid_until: Option<String>,
}

/// The file the `private` instance `parameters` names keeps its streams in,
/// for `env`: what a view of the person's own data reads, and what the
/// always-on hears written. Only a SQLite store is a file.
pub(crate) fn private_file(
    env: &std::collections::BTreeMap<String, String>,
    parameters: &JsonObject,
) -> Result<PathBuf, StoreError> {
    let location = Location::of(Kind::Private, parameters, env)?;
    #[cfg(feature = "store")]
    let Location::Sqlite(path) = location else {
        return Err(StoreError::unavailable(
            "a view reads memory from a SQLite store, and this one is on a server, which only a run's call reaches with its password",
        ));
    };
    #[cfg(not(feature = "store"))]
    let Location::Sqlite(path) = location;
    Ok(path)
}

/// Every event of the `private` streams `owner` keeps, in the store
/// `parameters` names for `env`, by stream, key and version, with the store's
/// path and position: what a view of the person's own data reads, through no
/// call, as runx reading its own. A file not made yet holds none. Only a
/// SQLite store is read here.
pub(crate) fn private_events(
    env: &std::collections::BTreeMap<String, String>,
    parameters: &JsonObject,
    owner: &str,
) -> Result<(PathBuf, u64, Vec<OwnedEvent>), StoreError> {
    let path = private_file(env, parameters)?;
    if !path.exists() {
        return Ok((path, 0, Vec::new()));
    }
    let (position, events) = held::reach(
        Kind::Private,
        Location::Sqlite(path.clone()),
        None,
        |connection| connection.sqlite()?.owned_events(owner),
    )?;
    let prefix = format!("{owner}/");
    let events = events
        .into_iter()
        .filter_map(|(stream, key, record)| {
            Some(OwnedEvent {
                stream: stream.strip_prefix(&prefix)?.to_owned(),
                key,
                version: record.version,
                event_type: record.event_type,
                data: record.data,
                committed_at: record.committed_at,
                valid_until: record.valid_until,
            })
        })
        .collect();
    Ok((path, position, events))
}

/// Each standing key of `owner`'s `private` `streams`, by its newest event,
/// stream by stream, oldest commit first, in the store `parameters` names
/// for `env`: the person's rules a run reads as it starts, through no call,
/// as runx reading its own, under the run's own terms. A file not made yet
/// holds none. A server store is read only by a run's calls, with its
/// password, so a run there takes its rules from its own steps' recall, and
/// none are read here.
pub(crate) fn private_standing(
    env: &std::collections::BTreeMap<String, String>,
    parameters: &JsonObject,
    owner: &str,
    streams: &[String],
) -> Result<Vec<OwnedEvent>, StoreError> {
    let location = Location::of(Kind::Private, parameters, env)?;
    #[cfg(feature = "store")]
    let Location::Sqlite(path) = location else {
        return Ok(Vec::new());
    };
    #[cfg(not(feature = "store"))]
    let Location::Sqlite(path) = location;
    if !path.exists() || streams.is_empty() {
        return Ok(Vec::new());
    }
    let standing = held::reach(Kind::Private, Location::Sqlite(path), None, |connection| {
        let store = connection.sqlite()?;
        streams
            .iter()
            .map(|stream| {
                store
                    .standing_keys(&format!("{owner}/{stream}"))
                    .map(|keys| (stream, keys))
            })
            .collect::<Result<Vec<_>, StoreError>>()
    })?;
    let mut events = Vec::new();
    for (stream, keys) in standing {
        for (key, record) in keys {
            events.push(OwnedEvent {
                stream: stream.clone(),
                key,
                version: record.version,
                event_type: record.event_type,
                data: record.data,
                committed_at: record.committed_at,
                valid_until: record.valid_until,
            });
        }
    }
    Ok(events)
}

/// One event of a history a probe lays down: on a stream as it's stored,
/// under its package, written by `writer_package`.
#[cfg(feature = "probe-fixtures")]
pub struct HistoryEvent {
    pub stream: String,
    pub key: String,
    pub event_type: String,
    pub data: JsonObject,
    pub standing: bool,
    pub valid_until: Option<String>,
    pub searchable: Option<Vec<String>>,
    pub committed_at: String,
    pub writer_package: String,
}

/// Lay down `history` in the `private` store `env` names, in one
/// transaction, each event at the next version of its key, exactly as an
/// append writes it: how a probe gives memory a long record without a call per
/// event.
#[cfg(feature = "probe-fixtures")]
pub(crate) fn lay_down_private_history(
    env: &std::collections::BTreeMap<String, String>,
    history: &[HistoryEvent],
) -> Result<(), StoreError> {
    let location = Location::of(Kind::Private, &JsonObject::new(), env)?;
    // Without the `store` feature, SQLite is the only place a store can be.
    #[cfg(feature = "store")]
    let Location::Sqlite(path) = location else {
        return Err(StoreError::invalid(
            "a history is laid down in a sqlite store",
        ));
    };
    #[cfg(not(feature = "store"))]
    let Location::Sqlite(path) = location;
    let mut versions = std::collections::BTreeMap::<(&str, &str), u64>::new();
    let idempotency = history
        .iter()
        .enumerate()
        .map(|(index, event)| format!("history:{index}:{}", event.key))
        .collect::<Vec<_>>();
    let appends = history
        .iter()
        .zip(&idempotency)
        .map(|(event, idempotency_key)| {
            let version = versions
                .entry((event.stream.as_str(), event.key.as_str()))
                .or_insert(0);
            let expected_version = *version;
            *version += 1;
            (
                Append {
                    at: Key {
                        stream: &event.stream,
                        key: &event.key,
                    },
                    expected_version,
                    idempotency_key: idempotency_key.as_str().into(),
                    event_type: &event.event_type,
                    data: &event.data,
                    writer: Writer {
                        package: event.writer_package.clone(),
                        digest: sha256_prefixed(event.writer_package.as_bytes()),
                    },
                    standing: event.standing,
                    valid_until: event.valid_until.as_deref(),
                    searchable: event
                        .searchable
                        .as_ref()
                        .map(|fields| fields.iter().map(String::as_str).collect()),
                },
                event.committed_at.clone(),
            )
        })
        .collect::<Vec<_>>();
    held::reach(Kind::Private, Location::Sqlite(path), None, |connection| {
        connection.sqlite()?.append_history(&appends)
    })
}

/// A series read (`series.rs`): every day the stream keeps, by its newest
/// event, gives where spans end, when it was last measured and its first
/// day; then each day the read measures, and each day it was asked how
/// it's kept, is read whole and folded.
fn read_series(
    backend: &mut dyn Backend,
    name: &str,
    read: &request::Series<'_>,
    clock: &crate::RunClock,
) -> Result<JsonValue, StoreError> {
    let version = read.asked.version;
    let (mut edge, mut as_of, mut first_day) = (None::<i64>, None::<i64>, None::<i64>);
    let mut cursor = None::<String>;
    loop {
        let (page, more) = backend.keys(&ListKeys {
            stream: read.stream,
            types: Vec::new(),
            selection: Selection::default(),
            prefix: None,
            limit: 100,
            cursor: cursor.as_deref(),
        })?;
        for listed in &page {
            let Some(start) = series::day_of(&listed.key) else {
                continue;
            };
            if listed.last.data.get("version").and_then(JsonValue::as_u64) != Some(version) {
                continue;
            }
            let committed = crate::time::millis_of(&listed.last.committed_at).unwrap_or(start);
            let closed = listed.last.data.get("final").and_then(JsonValue::as_bool) == Some(true);
            let through = if closed {
                start + series::DAY
            } else {
                (committed.div_euclid(series::HOUR) * series::HOUR).min(start + series::DAY)
            };
            edge = Some(edge.map_or(through, |held: i64| held.max(through)));
            as_of = Some(as_of.map_or(committed, |held: i64| held.max(committed)));
            first_day = Some(first_day.map_or(start, |held: i64| held.min(start)));
        }
        match (more, page.last()) {
            (true, Some(last)) => cursor = Some(model::list_cursor(last)?),
            _ => break,
        }
    }
    let now = clock
        .now_millis()
        .ok_or_else(|| StoreError::invalid("the run's clock reads no time for a series"))?;
    let (fold_from, fold_to, plan_from, plan_to) = series::needed(&read.asked, edge, now)?;
    let mut days = std::collections::BTreeMap::new();
    let mut kept = Vec::new();
    let mut day = fold_from.min(plan_from);
    while day < fold_to.max(plan_to) {
        let key = series::key_of(day);
        let at = Key {
            stream: read.stream,
            key: &key,
        };
        let state = backend.state(at)?;
        let mut folded = None;
        if state.version > 0 {
            let (mut events, mut after) = (Vec::new(), 0);
            loop {
                let (page, more) = backend.events(&ReadEvents {
                    at,
                    limit: 500,
                    after_version: Some(after),
                })?;
                after = page.last().map_or(after, |event| event.version);
                let read_none = page.is_empty();
                events.extend(page);
                if !more || read_none {
                    break;
                }
            }
            folded = series::fold(day, &events, version);
        }
        if (plan_from..plan_to).contains(&day) {
            let state_name = match (&folded, state.version) {
                (_, 0) => "not_kept",
                (None, _) => "other_version",
                (Some(held), _) if held.closed => "final",
                _ => "open",
            };
            kept.push(series::Kept {
                start: day,
                version: state.version,
                state: state_name,
            });
        }
        if let Some(held) = folded {
            days.insert(day, held);
        }
        day += series::DAY;
    }
    let fields = series::answer(&read.asked, &days, edge, as_of, first_day, &kept)?;
    model::series_result(name, read.stream, fields)
}

/// The store, as the kernel drives it.
pub(crate) struct Store<'a> {
    pub call: &'a AdmittedCall<'a>,
}

impl Store<'_> {
    fn writer(&self) -> Option<Writer> {
        self.call.writer.map(|link| Writer {
            package: link.package.as_str().to_owned(),
            digest: link.digest.clone(),
        })
    }

    fn perform_call(&self) -> Result<JsonValue, StoreError> {
        let input = Input::decode(self.call.operation, self.call.arguments)?;
        let writer = self.writer();
        let request =
            input.request(self.call.target, self.call.idempotency_key, writer.as_ref())?;
        if Kind::of(self.call.connector) != Kind::Private && request.is_private() {
            return Err(StoreError::invalid(
                "valid_until, valid_at, searchable and prefix are private's: a store event is never dated or searchable, and a store's keys are never listed by their start",
            ));
        }
        // Refused before the store is reached, so a refusal costs no connection.
        if Kind::of(self.call.connector) != Kind::Private && matches!(request, Request::Search(_)) {
            return Err(StoreError::invalid(
                "keys.search searches private's streams only",
            ));
        }
        reach(self.call, |connection| {
            let backend = connection.backend();
            let name = backend.name();
            match request {
                Request::Append(append) => {
                    let committed_at = crate::time::now_iso8601();
                    let appended = backend.append(&append, &committed_at)?;
                    let mut result = model::appended_result(name, append.at, &appended)?;
                    if let JsonValue::Object(object) = &mut result {
                        object.insert(
                            "landed".to_owned(),
                            model::text(appended.landed().unwrap_or(NOTHING_LANDED)),
                        );
                    }
                    Ok(result)
                }
                Request::AppendBatch(batch) => {
                    let committed_at = crate::time::now_iso8601();
                    let appended = backend.append_batch(&batch, &committed_at)?;
                    let mut result = model::batch_result(name, batch.stream, &appended)?;
                    if let JsonValue::Object(object) = &mut result {
                        object.insert("landed".to_owned(), model::text(&appended.landed()));
                    }
                    Ok(result)
                }
                Request::Read(read) => {
                    let state = backend.state(read.at)?;
                    let (events, has_more) = backend.events(&read)?;
                    model::events_result(
                        name,
                        read.at,
                        &state,
                        &events,
                        read.after_version,
                        has_more,
                    )
                }
                Request::Inspect(at) => {
                    let state = backend.state(at)?;
                    model::inspected_result(name, at, &state)
                }
                Request::List(list) => {
                    let (keys, has_more) = backend.keys(&list)?;
                    model::listed_result(name, list.stream, &keys, has_more)
                }
                Request::Series(read) => read_series(backend, name, &read, self.call.clock),
                Request::Search(search) => {
                    let (matches, has_more) = backend.search(&search)?;
                    model::matched_result(name, search.stream, &matches, has_more)
                }
            }
        })
    }

    fn landed(&self) -> Result<JsonValue, StoreError> {
        let input = Input::decode(self.call.operation, self.call.arguments)?;
        let writer = self.writer();
        let landed =
            match input.request(self.call.target, self.call.idempotency_key, writer.as_ref())? {
                Request::Append(append) => reach(self.call, |connection| {
                    connection
                        .backend()
                        .landed(append.at, &append.idempotency_key)
                })?
                .unwrap_or_else(|| NOTHING_LANDED.to_owned()),
                Request::AppendBatch(batch) => {
                    let keys = batch
                        .events
                        .iter()
                        .map(|append| (append.at, append.idempotency_key.as_ref()))
                        .collect::<Vec<_>>();
                    let held = reach(self.call, |connection| {
                        connection.backend().landed_all(&keys)
                    })?;
                    model::batch_landed(held.iter().map(Option::as_deref))
                }
                _ => return Err(StoreError::invalid("only an append is read back")),
            };
        Ok(JsonValue::Object(JsonObject::from([(
            "landed".to_owned(),
            model::text(&landed),
        )])))
    }
}

fn observed(value: JsonValue) -> Observed {
    let evidence = runx_contracts::canonical_digest(&value).unwrap_or_default();
    Observed {
        value,
        evidence: vec![evidence],
    }
}

impl Driver for Store<'_> {
    fn perform(&self, _item: Option<usize>) -> Result<Observed, Unperformed> {
        self.perform_call()
            .map(observed)
            .map_err(StoreError::unperformed)
    }

    fn check(&self, check: Check, _write: &JsonValue) -> Result<Observed, Unconfirmed> {
        match check {
            Check::Readback { .. } => self
                .landed()
                .map(observed)
                .map_err(|error| error.to_string().into()),
            Check::Precondition(_) => Err("a store call has no precondition".into()),
        }
    }

    fn result(
        &self,
        write: &JsonValue,
        _confirmed: &[JsonValue],
    ) -> Result<(JsonValue, Option<String>), String> {
        let mut result = write.clone();
        if let JsonValue::Object(object) = &mut result {
            object.shift_remove("landed");
        }
        // The event the call landed on, or for a conflict the key's position
        // it was decided against, in the event id's encoding either way; for
        // a batch, the digest of its events' ids so, in order.
        let object = result.as_object();
        let field = |name: &str| object.and_then(|object| object.get(name));
        let stream = field("stream").and_then(JsonValue::as_str);
        let landed_on = |answer: &JsonObject, key: Option<&str>| {
            let event = answer
                .get("event")
                .and_then(JsonValue::as_object)
                .and_then(|event| event.get("id"))
                .and_then(JsonValue::as_str);
            match (
                event,
                stream,
                key,
                answer.get("version").and_then(model::unsigned),
            ) {
                (Some(id), ..) => Some(id.to_owned()),
                (None, Some(stream), Some(key), Some(version))
                    if self.call.operation == "events.append" =>
                {
                    Some(model::event_id(stream, key, version))
                }
                _ => None,
            }
        };
        let operation_id = match (object, field("events")) {
            (_, Some(JsonValue::Array(events))) => events
                .iter()
                .map(|event| {
                    let answer = event.as_object()?;
                    landed_on(answer, answer.get("key").and_then(JsonValue::as_str))
                })
                .collect::<Option<Vec<_>>>()
                .map(|ids| sha256_prefixed(ids.join("\n").as_bytes())),
            (Some(answer), _) => landed_on(answer, field("key").and_then(JsonValue::as_str)),
            (None, _) => None,
        };
        Ok((result, operation_id))
    }
}

#[cfg(test)]
mod tests;
