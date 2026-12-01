//! The SQLite backend: the workspace store, `private`'s own file in the
//! runx home, or a file an instance names.
//!
//! The database carries its own application id, one for `store` and one for
//! `private`, so it is never the kernel's protected store, another
//! program's file, or the other connector's: a `store` instance naming the
//! private file is refused, and so is the reverse. `private`'s file also
//! keeps a full-text index of the fields each key's newest event names
//! searchable, which `keys.search` ranks with BM25 (SQLite FTS5). Every file
//! keeps an index of each stream's keys by whether they're standing, which a
//! listing that names `standing` walks; an append replaces its key's entry
//! in each.

use std::path::Path;
use std::time::Duration;

use runx_contracts::JsonObject;
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use crate::drivers::store::model::{
    self, Appended, BatchAppended, EventRecord, KeyState, Listed, Matched, Writer,
};
use crate::drivers::store::request::{Append, Batch, Key, ListKeys, ReadEvents, SearchKeys};
use crate::drivers::store::{Backend, Kind, StoreError, Streams, append_batch_in, append_in};

/// "RUNS": a `store` file, distinct from the kernel store's "RUNK".
const STORE_APPLICATION_ID: i64 = 0x5255_4e53;
/// "RUNP": a `private` file.
const PRIVATE_APPLICATION_ID: i64 = 0x5255_4e50;
/// 0.12 raised it from 2. A store from before 0.12 is never read: it refuses
/// to open, and a released runx refuses a store whose version isn't its own
/// rather than misreading a changed event.
const SCHEMA_VERSION: i64 = 3;
/// How many statements a connection keeps prepared: more than the store runs.
const STATEMENTS: usize = 64;

/// An event with the stream and key it's on.
pub(in crate::drivers::store) type KeyedEvent = (String, String, EventRecord);
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

const SCHEMA: &str = r#"
CREATE TABLE store_events (
  stream TEXT NOT NULL,
  key TEXT NOT NULL,
  version INTEGER NOT NULL,
  idempotency_key TEXT NOT NULL,
  id TEXT NOT NULL,
  type TEXT NOT NULL,
  digest TEXT NOT NULL,
  data TEXT NOT NULL,
  committed_at TEXT NOT NULL,
  writer_package TEXT NOT NULL,
  writer_digest TEXT NOT NULL,
  standing INTEGER NOT NULL DEFAULT 0,
  valid_until TEXT,
  searchable TEXT,
  PRIMARY KEY (stream, key, version),
  UNIQUE (stream, key, idempotency_key)
);
CREATE TABLE store_keys (
  stream TEXT NOT NULL,
  key TEXT NOT NULL,
  version INTEGER NOT NULL,
  id TEXT NOT NULL,
  type TEXT NOT NULL,
  digest TEXT NOT NULL,
  idempotency_key TEXT NOT NULL,
  data TEXT NOT NULL,
  committed_at TEXT NOT NULL,
  writer_package TEXT NOT NULL,
  writer_digest TEXT NOT NULL,
  standing INTEGER NOT NULL DEFAULT 0,
  valid_until TEXT,
  searchable TEXT,
  chain_digest TEXT NOT NULL,
  PRIMARY KEY (stream, key)
);
CREATE INDEX store_keys_recent ON store_keys (stream, committed_at DESC, key ASC);
CREATE INDEX store_keys_standing_recent ON store_keys (stream, standing, committed_at DESC, key ASC);
"#;

/// What only `private`'s file keeps: the full-text index of each key's
/// newest event, one row per key by the key's rowid, shared by every stream
/// so scores compare across streams. Each stream's keys by whether they're
/// standing, newest commit first, are every file's, so the standing keys and
/// the others are each walked without visiting the other's.
const PRIVATE_SCHEMA: &str = r#"
CREATE VIRTUAL TABLE store_search USING fts5(text);
"#;

const EVENT_COLUMNS: &str = "id, version, type, digest, idempotency_key, committed_at, data, writer_package, writer_digest, standing, valid_until, searchable";

pub(in crate::drivers::store) struct Sqlite {
    connection: Connection,
    kind: Kind,
    /// Its database file.
    path: std::path::PathBuf,
    /// The file it opened, which a file put in its place isn't.
    file: same_file::Handle,
    /// Its write-ahead log and the log's index as it made sure of the
    /// store: a file put back without them has others, or none.
    logs: Logs,
}

/// A store file's write-ahead log and the log's index, each as the file it
/// is, if it is.
type Logs = [Option<same_file::Handle>; 2];

/// The logs of the store file at `path` as they are now.
fn logs_of(path: &Path) -> Logs {
    ["-wal", "-shm"].map(|suffix| {
        let mut log = path.as_os_str().to_owned();
        log.push(suffix);
        same_file::Handle::from_path(log).ok()
    })
}

impl Sqlite {
    /// Append each event of `history` in one transaction, each at its own
    /// `committed_at` and at the version it expects, as a probe lays down a
    /// long record. A call appends one event in a transaction of its own.
    #[cfg(feature = "probe-fixtures")]
    pub(in crate::drivers::store) fn append_history(
        &mut self,
        history: &[(Append<'_>, String)],
    ) -> Result<(), StoreError> {
        let kind = self.kind;
        let _open = crate::work_counts::OpenTransaction::begin();
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| database("starting the history", &error))?;
        let mut streams = SqliteStreams(transaction, kind);
        for (append, committed_at) in history {
            match append_in(&mut streams, append, committed_at)? {
                Appended::Committed { .. } => {}
                _ => {
                    return Err(StoreError::invalid(
                        "a history's event didn't commit at the version it expected",
                    ));
                }
            }
        }
        streams
            .0
            .commit()
            .map_err(|error| database("committing the history", &error))?;
        synced(&self.path);
        Ok(())
    }

    pub(super) fn open(path: &Path, kind: Kind) -> Result<Self, StoreError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                StoreError::unavailable(format!("creating {}: {error}", parent.display()))
            })?;
        }
        let connection = Connection::open(path).map_err(|error| {
            StoreError::unavailable(format!("opening {}: {error}", path.display()))
        })?;
        // Held for many calls, so each statement is prepared once.
        connection.set_prepared_statement_cache_capacity(STATEMENTS);
        let file = same_file::Handle::from_path(path).map_err(|error| {
            StoreError::unavailable(format!("opening {}: {error}", path.display()))
        })?;
        restrict(path)?;
        connection
            .busy_timeout(BUSY_TIMEOUT)
            .map_err(|error| database("setting the busy timeout", &error))?;
        crate::durable::sync_in_full(&connection)
            .map_err(|error| database("syncing in full", &error))?;
        // What the person forgets is overwritten as it's removed, by every
        // connection to their store alike.
        if kind == Kind::Private {
            connection
                .pragma_update(None, "secure_delete", true)
                .map_err(|error| database("overwriting what's removed", &error))?;
        }
        let mut store = Self {
            connection,
            kind,
            path: path.to_path_buf(),
            file,
            logs: [None, None],
        };
        store.ensure_schema(path)?;
        store.logs = logs_of(path);
        Ok(store)
    }

    /// Whether it's still the store it made sure of: its path names the file
    /// and the logs it opened, a file put back by a copy keeping its own
    /// but never theirs, and the file is still this kind of store at this
    /// schema.
    pub(super) fn stands(&mut self) -> bool {
        let own = self.application_id();
        same_file::Handle::from_path(&self.path).is_ok_and(|now| now == self.file)
            && logs_of(&self.path) == self.logs
            && self
                .connection
                .prepare_cached(
                    "SELECT (SELECT application_id FROM pragma_application_id), \
                     (SELECT user_version FROM pragma_user_version)",
                )
                .and_then(|mut statement| {
                    statement
                        .query_row([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
                })
                .is_ok_and(|marked| marked == (own, SCHEMA_VERSION))
    }

    /// The id and digest of the event the store file at `path` holds under
    /// each of `keys`, read at one moment and without writing anything: the
    /// file opened read only, no permission, setting or schema touched, all
    /// keys read in one transaction, and a file that isn't a store of `kind`
    /// at this schema holding nothing.
    pub(super) fn held(
        path: &Path,
        kind: Kind,
        keys: &[(Key<'_>, &str)],
    ) -> Result<Vec<Option<(String, String)>>, StoreError> {
        let mut connection = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|error| StoreError::unavailable(format!("opening {}: {error}", path.display())))?;
        connection
            .busy_timeout(BUSY_TIMEOUT)
            .map_err(|error| database("setting the busy timeout", &error))?;
        let read = connection
            .transaction()
            .map_err(|error| database("starting a read", &error))?;
        let pragma = |name: &str| -> Result<i64, StoreError> {
            read.query_row(&format!("PRAGMA {name}"), [], |row| row.get(0))
                .map_err(|error| database(&format!("reading {name}"), &error))
        };
        let own = match kind {
            Kind::Store => STORE_APPLICATION_ID,
            Kind::Private => PRIVATE_APPLICATION_ID,
        };
        if pragma("application_id")? != own || pragma("user_version")? != SCHEMA_VERSION {
            return Ok(vec![None; keys.len()]);
        }
        keys.iter()
            .map(|(at, idempotency_key)| {
                Ok(existing(&read, *at, idempotency_key)?.map(|record| (record.id, record.digest)))
            })
            .collect()
    }

    /// Remove every stream that names `part` as one of its `:`-separated
    /// parts, whole: its events, its keys and their search rows, in one
    /// transaction. What's removed is overwritten and the log checkpointed,
    /// so none of it stays in the file. The streams removed, in order.
    pub(in crate::drivers::store) fn forget_streams_naming(
        &mut self,
        part: &str,
    ) -> Result<Vec<String>, StoreError> {
        const NAMES: &str = "instr(':' || stream || ':', ':' || ?1 || ':') > 0";
        let kind = self.kind;
        let _open = crate::work_counts::OpenTransaction::begin();
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| database("starting to forget", &error))?;
        let streams = transaction
            .prepare_cached(&format!(
                "SELECT DISTINCT stream FROM store_events WHERE {NAMES} ORDER BY stream"
            ))
            .and_then(|mut statement| {
                statement
                    .query_map(params![part], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(|error| database("reading the streams to forget", &error))?;
        if kind == Kind::Private {
            transaction
                .execute(
                    &format!(
                        "DELETE FROM store_search WHERE rowid IN (SELECT rowid FROM store_keys WHERE {NAMES})"
                    ),
                    params![part],
                )
                .map_err(|error| database("forgetting the search rows", &error))?;
        }
        for table in ["store_keys", "store_events"] {
            transaction
                .execute(&format!("DELETE FROM {table} WHERE {NAMES}"), params![part])
                .map_err(|error| database("forgetting the streams", &error))?;
        }
        transaction
            .commit()
            .map_err(|error| database("committing what's forgotten", &error))?;
        synced(&self.path);
        self.connection
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .map_err(|error| database("checkpointing the log", &error))?;
        Ok(streams)
    }

    /// Every event of every stream `owner` keeps, by stream, key and
    /// version, and the store's position: the highest event row it holds.
    pub(in crate::drivers::store) fn owned_events(
        &self,
        owner: &str,
    ) -> Result<(u64, Vec<KeyedEvent>), StoreError> {
        let position = self
            .connection
            .query_row(
                "SELECT COALESCE(MAX(rowid), 0) FROM store_events",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|error| database("reading the store's position", &error))?;
        let mut statement = self
            .connection
            .prepare_cached(&format!(
                "SELECT stream, key, {EVENT_COLUMNS} FROM store_events WHERE substr(stream, 1, length(?1)) = ?1 ORDER BY stream, key, version"
            ))
            .map_err(|error| database("reading a package's streams", &error))?;
        let events = statement
            .query_map(params![format!("{owner}/")], |row| {
                Ok((row.get(0)?, row.get(1)?, record_at(row, 2)?))
            })
            .and_then(Iterator::collect::<Result<Vec<_>, _>>)
            .map_err(|error| database("reading a package's streams", &error))?;
        Ok((u64::try_from(position).unwrap_or_default(), events))
    }

    /// Every standing key of `stream`, by its newest event, oldest commit
    /// first, from the keys table's own index: the person's rules there,
    /// which a run reads whole as it starts.
    pub(in crate::drivers::store) fn standing_keys(
        &self,
        stream: &str,
    ) -> Result<Vec<(String, EventRecord)>, StoreError> {
        let mut statement = self
            .connection
            .prepare_cached(&format!(
                "SELECT key, {EVENT_COLUMNS} FROM store_keys WHERE stream = ?1 AND standing = 1 ORDER BY committed_at ASC, key ASC"
            ))
            .map_err(|error| database("reading a stream's standing keys", &error))?;
        statement
            .query_map(params![stream], |row| Ok((row.get(0)?, record_at(row, 1)?)))
            .and_then(Iterator::collect::<Result<Vec<_>, _>>)
            .map_err(|error| database("reading a stream's standing keys", &error))
    }

    /// Mark this connection, as only it is: a temporary table is its own.
    #[cfg(test)]
    pub(in crate::drivers::store) fn mark(&self) {
        self.connection
            .execute_batch("CREATE TEMP TABLE IF NOT EXISTS held_mark (n)")
            .unwrap_or_default();
    }

    /// Whether this connection is one [`Self::mark`] marked.
    #[cfg(test)]
    pub(in crate::drivers::store) fn marked(&self) -> bool {
        self.connection
            .query_row(
                "SELECT count(*) FROM temp.sqlite_schema WHERE name = 'held_mark'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .is_ok_and(|count| count == 1)
    }

    /// The value of `pragma` on this store's connection.
    #[cfg(test)]
    pub(in crate::drivers::store) fn pragma(&self, pragma: &str) -> i64 {
        self.connection
            .pragma_query_value(None, pragma, |row| row.get(0))
            .unwrap_or(-1)
    }

    fn application_id(&self) -> i64 {
        match self.kind {
            Kind::Store => STORE_APPLICATION_ID,
            Kind::Private => PRIVATE_APPLICATION_ID,
        }
    }

    fn ensure_schema(&mut self, path: &Path) -> Result<(), StoreError> {
        let pragma = |connection: &Connection, name: &str| -> Result<i64, StoreError> {
            connection
                .query_row(&format!("PRAGMA {name}"), [], |row| row.get(0))
                .map_err(|error| database(&format!("reading {name}"), &error))
        };
        let application_id = pragma(&self.connection, "application_id")?;
        let user_version = pragma(&self.connection, "user_version")?;
        let own = self.application_id();
        let foreign = || {
            StoreError::invalid(match self.kind {
                Kind::Store => "the file is not a runx store; name a new file or a store",
                Kind::Private => "the file is not a private store; name a new file or one",
            })
        };
        match (application_id, user_version) {
            (id, SCHEMA_VERSION) if id == own => return Ok(()),
            // Only `store` was ever written before 0.12, and 0.12 reads none
            // of it.
            (STORE_APPLICATION_ID, 1 | 2) if own == STORE_APPLICATION_ID => {
                return Err(StoreError::invalid(format!(
                    "{} is a store from before runx 0.12, which 0.12 doesn't read; move the file aside to start a new store",
                    path.display()
                )));
            }
            (0, 0) => {}
            (id, version) if id == own => {
                return Err(StoreError::corrupt(format!(
                    "the store has schema version {version}, not {SCHEMA_VERSION}"
                )));
            }
            _ => return Err(foreign()),
        }
        let objects: i64 = self
            .connection
            .query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))
            .map_err(|error| database("reading the schema", &error))?;
        if objects != 0 {
            return Err(foreign());
        }
        self.connection
            .pragma_update(None, "journal_mode", "WAL")
            .map_err(|error| database("enabling the write-ahead log", &error))?;
        let kind = self.kind;
        let _open = crate::work_counts::OpenTransaction::begin();
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| database("starting the schema", &error))?;
        create(&transaction, kind)?;
        transaction
            .pragma_update(None, "application_id", own)
            .map_err(|error| database("marking the store", &error))?;
        version(transaction)?;
        synced(&self.path);
        Ok(())
    }
}

/// A store file held open only to say whether anything committed to it:
/// read only, so it writes nothing, and held, so while it's held the file's
/// log and shared memory stay, and a reader opening and closing the file
/// changes none of its files.
pub(crate) struct Watched {
    connection: Connection,
    /// The file it holds, as it was when it was opened.
    file: same_file::Handle,
    /// The file's data version as this connection last saw it, which a
    /// commit by any other connection, here or in another process, moves.
    version: i64,
}

impl Watched {
    /// Hold the store file at `path`.
    pub(super) fn open(path: &Path) -> Result<Self, StoreError> {
        let unavailable = |error: &dyn std::fmt::Display| {
            StoreError::unavailable(format!("opening {}: {error}", path.display()))
        };
        let file = same_file::Handle::from_path(path).map_err(|error| unavailable(&error))?;
        let connection = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|error| unavailable(&error))?;
        connection
            .busy_timeout(BUSY_TIMEOUT)
            .map_err(|error| database("setting the busy timeout", &error))?;
        let version = data_version(&connection)?;
        Ok(Self {
            connection,
            file,
            version,
        })
    }

    /// Whether `path` names the file it holds.
    pub(crate) fn holds(&self, path: &Path) -> bool {
        same_file::Handle::from_path(path).is_ok_and(|named| named == self.file)
    }

    /// Whether anything committed to the file it holds since it last said.
    pub(crate) fn committed(&mut self) -> Result<bool, StoreError> {
        let version = data_version(&self.connection)?;
        Ok(std::mem::replace(&mut self.version, version) != version)
    }
}

fn data_version(connection: &Connection) -> Result<i64, StoreError> {
    connection
        .query_row("PRAGMA data_version", [], |row| row.get(0))
        .map_err(|error| database("reading the data version", &error))
}

fn create(transaction: &Transaction<'_>, kind: Kind) -> Result<(), StoreError> {
    transaction
        .execute_batch(SCHEMA)
        .map_err(|error| database("creating the schema", &error))?;
    if kind == Kind::Private {
        transaction
            .execute_batch(PRIVATE_SCHEMA)
            .map_err(|error| database("creating private's indexes", &error))?;
    }
    Ok(())
}

fn version(transaction: Transaction<'_>) -> Result<(), StoreError> {
    transaction
        .pragma_update(None, "user_version", SCHEMA_VERSION)
        .map_err(|error| database("versioning the store", &error))?;
    transaction
        .commit()
        .map_err(|error| database("committing the schema", &error))
}

/// A commit the store at `database` just made, synced in full: one durable
/// write.
fn synced(database: &Path) {
    crate::work_counts::count(crate::work_counts::Work::DurableWrite);
    #[cfg(feature = "crash-points")]
    crate::crash::store_synced(database);
    #[cfg(not(feature = "crash-points"))]
    let _ = database;
}

#[cfg(unix)]
fn restrict(path: &Path) -> Result<(), StoreError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(|error| {
        StoreError::unavailable(format!("restricting {}: {error}", path.display()))
    })
}

#[cfg(not(unix))]
fn restrict(_path: &Path) -> Result<(), StoreError> {
    Ok(())
}

impl Backend for Sqlite {
    fn name(&self) -> &'static str {
        "sqlite"
    }

    fn append(&mut self, request: &Append<'_>, committed_at: &str) -> Result<Appended, StoreError> {
        let kind = self.kind;
        let _open = crate::work_counts::OpenTransaction::begin();
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| database("starting the append", &error))?;
        let mut streams = SqliteStreams(transaction, kind);
        let appended = append_in(&mut streams, request, committed_at)?;
        // SQLite either commits or reports that it did not.
        streams
            .0
            .commit()
            .map_err(|error| database("committing the append", &error))?;
        synced(&self.path);
        Ok(appended)
    }

    fn append_batch(
        &mut self,
        batch: &Batch<'_>,
        committed_at: &str,
    ) -> Result<BatchAppended, StoreError> {
        let kind = self.kind;
        let _open = crate::work_counts::OpenTransaction::begin();
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| database("starting the batch", &error))?;
        // What the call's key already holds on the stream, under itself or a
        // batch's keys made from it, that isn't this batch's own.
        let ours = batch
            .events
            .iter()
            .map(|append| (append.at.key, append.idempotency_key.as_ref()))
            .collect::<std::collections::BTreeSet<_>>();
        let named_elsewhere = {
            let mut statement = transaction
                .prepare_cached(
                    "SELECT key, idempotency_key FROM store_events WHERE stream = ?1 AND (idempotency_key = ?2 OR (idempotency_key >= ?3 AND idempotency_key < ?4))",
                )
                .map_err(|error| database("reading the call's key", &error))?;
            let held = statement
                .query_map(
                    params![
                        batch.stream,
                        batch.call_key,
                        format!("{}/", batch.call_key),
                        format!("{}0", batch.call_key),
                    ],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .and_then(Iterator::collect::<Result<Vec<_>, _>>)
                .map_err(|error| database("reading the call's key", &error))?;
            held.iter().any(|(key, idempotency_key)| {
                !ours.contains(&(key.as_str(), idempotency_key.as_str()))
            })
        };
        let mut streams = SqliteStreams(transaction, kind);
        // An error partway drops the transaction, so nothing is appended.
        let appended = append_batch_in(&mut streams, batch, committed_at, named_elsewhere)?;
        streams
            .0
            .commit()
            .map_err(|error| database("committing the batch", &error))?;
        synced(&self.path);
        Ok(appended)
    }

    fn state(&mut self, at: Key<'_>) -> Result<KeyState, StoreError> {
        state(&self.connection, at)
    }

    fn events(&mut self, request: &ReadEvents<'_>) -> Result<(Vec<EventRecord>, bool), StoreError> {
        let at = request.at;
        let (order, limit) = match request.after_version {
            Some(_) => ("ASC", request.limit + 1),
            // The latest page, read newest first and returned in version
            // order.
            None => ("DESC", request.limit),
        };
        let sql = format!(
            "SELECT {EVENT_COLUMNS} FROM store_events WHERE stream = ?1 AND key = ?2 AND version > ?3 ORDER BY version {order} LIMIT ?4"
        );
        let mut statement = self
            .connection
            .prepare_cached(&sql)
            .map_err(|error| database("reading events", &error))?;
        let mut events = statement
            .query_map(
                params![
                    at.stream,
                    at.key,
                    integer(request.after_version.unwrap_or(0))?,
                    integer(limit as u64)?,
                ],
                |row| {
                    crate::work_counts::count(crate::work_counts::Work::StoreEventRowRead);
                    record_at(row, 0)
                },
            )
            .and_then(Iterator::collect::<Result<Vec<_>, _>>)
            .map_err(|error| database("reading events", &error))?;
        if request.after_version.is_none() {
            events.reverse();
        }
        let has_more = request.after_version.is_some() && events.len() > request.limit;
        events.truncate(request.limit);
        Ok((events, has_more))
    }

    /// A page of a stream's keys, newest commit first, or in key order the
    /// keys a prefix begins. The listing steps an index row by row: the
    /// recency index or, when it names `standing`, the standing index, or for
    /// a prefix a range of the keys table's own primary key. It keeps the
    /// types it was asked for, the keys still valid at its date and, under a
    /// prefix, the standing it names itself, so every row it visits is a row
    /// it steps and counts, the ones it passes over included, and it stops
    /// once it holds the page and one more.
    fn keys(&mut self, request: &ListKeys<'_>) -> Result<(Vec<Listed>, bool), StoreError> {
        let cursor = model::decode_cursor(request.cursor)?;
        let mut values = vec![SqlValue::Text(request.stream.to_owned())];
        let sql = if let Some(prefix) = request.prefix {
            values.push(SqlValue::Text(prefix.to_owned()));
            values.push(SqlValue::Text(past(prefix)));
            if let Some(cursor) = cursor {
                values.push(SqlValue::Text(cursor.key));
            }
            prefix_query(values.len() > 3)
        } else {
            if let Some(standing) = request.selection.standing {
                values.push(SqlValue::Integer(i64::from(standing)));
            }
            let after_cursor = cursor.is_some();
            if let Some(cursor) = cursor {
                values.push(SqlValue::Text(cursor.committed_at.clone()));
                values.push(SqlValue::Text(cursor.committed_at));
                values.push(SqlValue::Text(cursor.key));
            }
            keys_query(request.selection.standing.is_some(), after_cursor)
        };
        let mut statement = self
            .connection
            .prepare_cached(&sql)
            .map_err(|error| database("reading keys", &error))?;
        let mut rows = statement
            .query(rusqlite::params_from_iter(values.iter()))
            .map_err(|error| database("reading keys", &error))?;
        let mut keys = Vec::new();
        while keys.len() <= request.limit {
            let Some(row) = rows
                .next()
                .map_err(|error| database("reading keys", &error))?
            else {
                break;
            };
            crate::work_counts::count(crate::work_counts::Work::StoreKeyRowVisited);
            let last = record_at(row, 1).map_err(|error| database("reading keys", &error))?;
            if (!request.types.is_empty() && !request.types.contains(&last.event_type.as_str()))
                || request.selection.ended(last.valid_until.as_deref())
                || request
                    .selection
                    .standing
                    .is_some_and(|standing| standing != last.standing)
            {
                crate::work_counts::count(crate::work_counts::Work::StoreKeyRowPassedOver);
                continue;
            }
            keys.push(Listed {
                key: row
                    .get(0)
                    .map_err(|error| database("reading keys", &error))?,
                last,
            });
        }
        let has_more = keys.len() > request.limit;
        keys.truncate(request.limit);
        Ok((keys, has_more))
    }

    fn search(&mut self, request: &SearchKeys<'_>) -> Result<(Vec<Matched>, bool), StoreError> {
        if self.kind != Kind::Private {
            return Err(StoreError::invalid("only private's streams are searched"));
        }
        crate::work_counts::count(crate::work_counts::Work::StoreSearchPage);
        let Some(query) = model::quoted_query(request.query) else {
            return Ok((Vec::new(), false));
        };
        let cursor = model::decode_search_cursor(request.cursor)?;
        // BM25 is lower for a better match; an answer's score is higher.
        let mut sql = format!(
            "SELECT k.key, -bm25(store_search) AS score, {} FROM store_search JOIN store_keys k ON k.rowid = store_search.rowid WHERE store_search MATCH ? AND k.stream = ?",
            EVENT_COLUMNS
                .split(", ")
                .map(|column| format!("k.{column}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let mut values = vec![
            SqlValue::Text(query),
            SqlValue::Text(request.stream.to_owned()),
        ];
        if !request.types.is_empty() {
            sql.push_str(" AND k.type IN (");
            sql.push_str(&vec!["?"; request.types.len()].join(","));
            sql.push(')');
            values.extend(
                request
                    .types
                    .iter()
                    .map(|value| SqlValue::Text((*value).to_owned())),
            );
        }
        if let Some(standing) = request.selection.standing {
            sql.push_str(" AND k.standing = ?");
            values.push(SqlValue::Integer(i64::from(standing)));
        }
        if let Some(valid_at) = request.selection.valid_at {
            sql.push_str(" AND (k.valid_until IS NULL OR k.valid_until >= ?)");
            values.push(SqlValue::Text(valid_at.to_owned()));
        }
        let mut sql = format!("SELECT * FROM ({sql})");
        if let Some(cursor) = cursor {
            sql.push_str(
                " WHERE score < ? OR (score = ? AND (committed_at < ? OR (committed_at = ? AND key > ?)))",
            );
            values.push(SqlValue::Real(cursor.score));
            values.push(SqlValue::Real(cursor.score));
            values.push(SqlValue::Text(cursor.committed_at.clone()));
            values.push(SqlValue::Text(cursor.committed_at));
            values.push(SqlValue::Text(cursor.key));
        }
        sql.push_str(" ORDER BY score DESC, committed_at DESC, key ASC LIMIT ?");
        values.push(SqlValue::Integer(integer(request.limit as u64 + 1)?));
        let mut statement = self
            .connection
            .prepare_cached(&sql)
            .map_err(|error| database("searching keys", &error))?;
        let mut matches = statement
            .query_map(rusqlite::params_from_iter(values.iter()), |row| {
                Ok(Matched {
                    key: row.get(0)?,
                    score: row.get(1)?,
                    last: record_at(row, 2)?,
                })
            })
            .and_then(Iterator::collect::<Result<Vec<_>, _>>)
            .map_err(|error| database("searching keys", &error))?;
        let has_more = matches.len() > request.limit;
        matches.truncate(request.limit);
        Ok((matches, has_more))
    }

    fn landed(&mut self, at: Key<'_>, idempotency_key: &str) -> Result<Option<String>, StoreError> {
        Ok(existing(&self.connection, at, idempotency_key)?.map(|record| record.digest))
    }

    fn landed_all(&mut self, keys: &[(Key<'_>, &str)]) -> Result<Vec<Option<String>>, StoreError> {
        let read = self
            .connection
            .transaction()
            .map_err(|error| database("starting a read", &error))?;
        keys.iter()
            .map(|(at, idempotency_key)| {
                Ok(existing(&read, *at, idempotency_key)?.map(|record| record.digest))
            })
            .collect()
    }
}

struct SqliteStreams<'a>(Transaction<'a>, Kind);

impl Streams for SqliteStreams<'_> {
    fn state(&mut self, at: Key<'_>) -> Result<KeyState, StoreError> {
        state(&self.0, at)
    }

    fn existing(
        &mut self,
        at: Key<'_>,
        idempotency_key: &str,
    ) -> Result<Option<EventRecord>, StoreError> {
        existing(&self.0, at, idempotency_key)
    }

    fn commit_event(
        &mut self,
        at: Key<'_>,
        record: &EventRecord,
        state: &KeyState,
    ) -> Result<(), StoreError> {
        insert_event(&self.0, at, record)?;
        upsert_key(&self.0, at, record, state)?;
        if self.1 == Kind::Private {
            // The key's entry is its newest event's searchable fields: an
            // append replaces it, and one that names none removes it.
            let rowid: i64 = self
                .0
                .query_row(
                    "SELECT rowid FROM store_keys WHERE stream = ?1 AND key = ?2",
                    params![at.stream, at.key],
                    |row| row.get(0),
                )
                .map_err(|error| database("finding the key to index", &error))?;
            self.0
                .execute("DELETE FROM store_search WHERE rowid = ?1", params![rowid])
                .map_err(|error| database("replacing the key's index entry", &error))?;
            if let Some(text) = model::searchable_text(record) {
                self.0
                    .execute(
                        "INSERT INTO store_search (rowid, text) VALUES (?1, ?2)",
                        params![rowid, text],
                    )
                    .map_err(|error| database("indexing the key", &error))?;
            }
        }
        Ok(())
    }
}

fn data_json(record: &EventRecord) -> Result<String, StoreError> {
    serde_json::to_string(&record.data)
        .map_err(|error| StoreError::invalid(format!("encoding the event: {error}")))
}

/// The fields an event names searchable, as their column holds them: a JSON
/// list, or nothing.
fn searchable_json(record: &EventRecord) -> Result<Option<String>, StoreError> {
    record
        .searchable
        .as_ref()
        .map(|fields| {
            serde_json::to_string(fields)
                .map_err(|error| StoreError::invalid(format!("encoding the event: {error}")))
        })
        .transpose()
}

fn writer_columns(record: &EventRecord) -> (&str, &str) {
    (
        record.writer.package.as_str(),
        record.writer.digest.as_str(),
    )
}

fn insert_event(
    connection: &Connection,
    at: Key<'_>,
    record: &EventRecord,
) -> Result<(), StoreError> {
    let (writer_package, writer_digest) = writer_columns(record);
    connection
        .execute(
            "INSERT INTO store_events (stream, key, version, idempotency_key, id, type, digest, data, committed_at, writer_package, writer_digest, standing, valid_until, searchable) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                at.stream,
                at.key,
                integer(record.version)?,
                record.idempotency_key,
                record.id,
                record.event_type,
                record.digest,
                data_json(record)?,
                record.committed_at,
                writer_package,
                writer_digest,
                record.standing,
                record.valid_until,
                searchable_json(record)?,
            ],
        )
        .map_err(|error| database("inserting the event", &error))?;
    Ok(())
}

fn upsert_key(
    connection: &Connection,
    at: Key<'_>,
    record: &EventRecord,
    state: &KeyState,
) -> Result<(), StoreError> {
    let (writer_package, writer_digest) = writer_columns(record);
    connection
        .execute(
            "INSERT INTO store_keys (stream, key, version, id, type, digest, idempotency_key, data, committed_at, writer_package, writer_digest, standing, valid_until, searchable, chain_digest) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15) ON CONFLICT (stream, key) DO UPDATE SET version = excluded.version, id = excluded.id, type = excluded.type, digest = excluded.digest, idempotency_key = excluded.idempotency_key, data = excluded.data, committed_at = excluded.committed_at, writer_package = excluded.writer_package, writer_digest = excluded.writer_digest, standing = excluded.standing, valid_until = excluded.valid_until, searchable = excluded.searchable, chain_digest = excluded.chain_digest",
            params![
                at.stream,
                at.key,
                integer(record.version)?,
                record.id,
                record.event_type,
                record.digest,
                record.idempotency_key,
                data_json(record)?,
                record.committed_at,
                writer_package,
                writer_digest,
                record.standing,
                record.valid_until,
                searchable_json(record)?,
                state.chain_digest,
            ],
        )
        .map_err(|error| database("moving the key", &error))?;
    Ok(())
}

fn state(connection: &Connection, at: Key<'_>) -> Result<KeyState, StoreError> {
    let row = connection
        .query_row(
            &format!("SELECT chain_digest, {EVENT_COLUMNS} FROM store_keys WHERE stream = ?1 AND key = ?2"),
            params![at.stream, at.key],
            |row| Ok((row.get::<_, String>(0)?, record_at(row, 1)?)),
        )
        .optional()
        .map_err(|error| database("reading the key", &error))?;
    let Some((chain_digest, last)) = row else {
        return model::empty_state();
    };
    Ok(KeyState {
        version: last.version,
        last: Some(last),
        chain_digest,
    })
}

fn existing(
    connection: &Connection,
    at: Key<'_>,
    idempotency_key: &str,
) -> Result<Option<EventRecord>, StoreError> {
    connection
        .query_row(
            &format!("SELECT {EVENT_COLUMNS} FROM store_events WHERE stream = ?1 AND key = ?2 AND idempotency_key = ?3"),
            params![at.stream, at.key, idempotency_key],
            |row| record_at(row, 0),
        )
        .optional()
        .map_err(|error| database("reading the event under the key", &error))
}

/// The query a page of a stream's keys steps, newest commit first, among
/// its standing keys or the others when `by_standing`, after a cursor when it
/// has one. It filters nothing else and limits nothing, so the listing that
/// steps it sees every row it visits.
pub(in crate::drivers::store) fn keys_query(by_standing: bool, after_cursor: bool) -> String {
    let mut sql = format!("SELECT key, {EVENT_COLUMNS} FROM store_keys WHERE stream = ?");
    if by_standing {
        sql.push_str(" AND standing = ?");
    }
    if after_cursor {
        sql.push_str(" AND (committed_at < ? OR (committed_at = ? AND key > ?))");
    }
    sql.push_str(" ORDER BY committed_at DESC, key ASC");
    sql
}

/// The query a page of the keys a prefix begins steps, in key order, as a
/// range on the keys table's primary key, after a cursor's key when it has
/// one. Like [`keys_query`], it filters nothing else and limits nothing.
pub(in crate::drivers::store) fn prefix_query(after_cursor: bool) -> String {
    let mut sql = format!(
        "SELECT key, {EVENT_COLUMNS} FROM store_keys WHERE stream = ? AND key >= ? AND key < ?"
    );
    if after_cursor {
        sql.push_str(" AND key > ?");
    }
    sql.push_str(" ORDER BY key ASC");
    sql
}

/// The least text past every key `prefix` begins: the prefix with its last
/// byte's successor, since keys order bytewise. A prefix is hex, so the
/// successor is ASCII too.
fn past(prefix: &str) -> String {
    let mut past = prefix.as_bytes().to_vec();
    if let Some(last) = past.last_mut() {
        *last = last.saturating_add(1);
    }
    String::from_utf8_lossy(&past).into_owned()
}

/// The event whose [`EVENT_COLUMNS`] start at `offset`.
fn record_at(row: &rusqlite::Row<'_>, offset: usize) -> rusqlite::Result<EventRecord> {
    let corrupt = |index: usize, error: Box<dyn std::error::Error + Send + Sync>| {
        rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, error)
    };
    let data = row.get::<_, String>(offset + 6)?;
    let data = serde_json::from_str::<JsonObject>(&data)
        .map_err(|error| corrupt(offset + 6, Box::new(error)))?;
    let writer = Writer {
        package: row.get(offset + 7)?,
        digest: row.get(offset + 8)?,
    };
    Ok(EventRecord {
        id: row.get(offset)?,
        version: u64::try_from(row.get::<_, i64>(offset + 1)?)
            .map_err(|error| corrupt(offset + 1, Box::new(error)))?,
        event_type: row.get(offset + 2)?,
        digest: row.get(offset + 3)?,
        idempotency_key: row.get(offset + 4)?,
        committed_at: row.get(offset + 5)?,
        data,
        writer,
        standing: row.get(offset + 9)?,
        valid_until: row.get(offset + 10)?,
        searchable: row
            .get::<_, Option<String>>(offset + 11)?
            .map(|fields| serde_json::from_str::<Vec<String>>(&fields))
            .transpose()
            .map_err(|error| corrupt(offset + 11, Box::new(error)))?,
    })
}

fn integer(value: u64) -> Result<i64, StoreError> {
    i64::try_from(value).map_err(|_| StoreError::invalid("a number exceeds the store's range"))
}

fn database(operation: &str, error: &rusqlite::Error) -> StoreError {
    StoreError::unavailable(format!("the SQLite store failed {operation}: {error}"))
}
