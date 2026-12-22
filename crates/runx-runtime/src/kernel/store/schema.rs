//! Opening, identifying and versioning the kernel store database.

use std::path::Path;
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags, TransactionBehavior};

use super::{BUSY_TIMEOUT, KernelStoreError};

/// `RUNK`: marks a kernel store. A `store` connector's database never carries it.
const APPLICATION_ID: i64 = 0x5255_4e4b;
/// What a stored run means to this runx: its schema, how its events and
/// blobs encode, and how its record replays (run-across-upgrades §1). A run
/// a store holds goes on under any runx that keeps its version, and the
/// corpus of stored runs (`runx-cli/tests/corpus`) holds every build to it.
/// 0.12 raised it from 2 when `kernel_streams` and its `kind` became
/// `kernel_keys` and `stream`, from 3 when `kernel_receipts` indexed each
/// receipt by its id, from 4 when a run's start kept its method's description
/// and a model call its exact request, and from 5 when a stored run's names
/// became the registry's and the skills' own: `skill.search` and
/// `skill.inspect`, `run.yaml`'s `visibility`, `category`, `tags` and
/// `load: [{registry: …}]`, and each typed read of runx's views its own
/// permission. Version 7 records setup waits and revision-bound loop setup.
/// A store from an earlier runx is never read.
pub const STORE_VERSION: i64 = 7;

/// The earliest version this runx carries forward when it opens a store:
/// each version since adds only records a store of it never holds, so its
/// rows read as they are. A store from before it is never read.
const EARLIEST_CARRIED: i64 = 6;

/// A busy run writes several WAL frames for each event and updates the same
/// index pages repeatedly. Checkpointing at SQLite's default 1,000 frames
/// backfills those pages repeatedly on the thread recording the call. At
/// 16,384 frames (64 MiB of pages at the default page size), backfill happens
/// less often. SQLite still checkpoints when the last connection closes.
const WAL_CHECKPOINT_FRAMES: u32 = 16 * 1024;

/// Projections of the existing heads, which a store from before them gains
/// as it opens. The open runs: the runtime still judges a run from its
/// record, including when an answer has advanced its head. And each
/// stream's heads by when they last advanced, with their commit, so a
/// listing back to a time begins at the first commit of any head that
/// advanced since it, and reads no head before.
// Projection of outstanding copies for new seals only. Earlier records
// remain readable without inventing a destination for their receipts.
const HEAD_INDEXES: &str = "
CREATE TABLE IF NOT EXISTS kernel_pending_exports (
  registration TEXT NOT NULL,
  run_id TEXT NOT NULL,
  receipt_id TEXT NOT NULL,
  PRIMARY KEY (registration,run_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS kernel_open_runs ON kernel_keys (sequence, key)
 WHERE stream = 'run' AND instr(key, '/') = 0 AND event_type <> 'sealed';
CREATE INDEX IF NOT EXISTS kernel_keys_moved ON kernel_keys (stream, updated_at, sequence);
";

/// `sequence` is the store's commit order: one number per event across every
/// stream, assigned at commit, so it only grows and no two events share one.
/// A key's row holds its newest event's. `tree` is the root key of the event's
/// stream tree, its key up to the first `/`, so a tree's events after a commit
/// are one range of an index.
const SCHEMA: &str = "
CREATE TABLE kernel_keys (
  stream TEXT NOT NULL,
  key TEXT NOT NULL,
  version INTEGER NOT NULL CHECK (version > 0),
  event_type TEXT NOT NULL,
  chain TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  sequence INTEGER NOT NULL CHECK (sequence > 0),
  PRIMARY KEY (stream, key)
) WITHOUT ROWID;

CREATE TABLE kernel_events (
  stream TEXT NOT NULL,
  key TEXT NOT NULL,
  version INTEGER NOT NULL CHECK (version > 0),
  event_type TEXT NOT NULL,
  data BLOB NOT NULL,
  chain TEXT NOT NULL,
  committed_at TEXT NOT NULL,
  sequence INTEGER NOT NULL UNIQUE CHECK (sequence > 0),
  tree TEXT NOT NULL,
  PRIMARY KEY (stream, key, version)
) WITHOUT ROWID;

CREATE INDEX kernel_keys_recent ON kernel_keys (stream, sequence);
CREATE INDEX kernel_events_tree ON kernel_events (stream, tree, sequence);

CREATE TABLE kernel_blobs (
  digest TEXT NOT NULL PRIMARY KEY,
  data BLOB NOT NULL
);

CREATE TABLE kernel_receipts (
  receipt_id TEXT NOT NULL PRIMARY KEY,
  tree TEXT NOT NULL,
  digest TEXT NOT NULL
) WITHOUT ROWID;

CREATE INDEX kernel_receipts_tree ON kernel_receipts (tree, receipt_id);
";

pub(super) fn open(path: &Path) -> Result<Connection, KernelStoreError> {
    let database = |operation: &'static str| {
        move |source| KernelStoreError::Database {
            path: path.to_path_buf(),
            operation,
            source,
        }
    };
    let mut connection = Connection::open(path).map_err(database("opening"))?;
    restrict(path)?;
    connection
        .busy_timeout(BUSY_TIMEOUT)
        .map_err(database("setting the busy timeout"))?;
    connection.set_prepared_statement_cache_capacity(STATEMENTS);
    let (application_id, version) = connection
        .query_row(
            "SELECT application_id, user_version FROM pragma_application_id(), pragma_user_version()",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(database("reading the store marks"))?;
    match marked(path, application_id, version)? {
        Marks::Current => {}
        Marks::Empty => {
            if let Marks::Earlier(version) = initialize(&mut connection, path)? {
                carry_forward(&mut connection, path, version)?;
            }
        }
        Marks::Earlier(version) => carry_forward(&mut connection, path, version)?,
    }
    enable_wal(&connection).map_err(database("enabling WAL"))?;
    connection
        .pragma_update(None, "wal_autocheckpoint", WAL_CHECKPOINT_FRAMES)
        .map_err(database("setting the WAL checkpoint interval"))?;
    // Durable before acknowledged: a commit survives power loss, synced
    // with the full flush every store uses.
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(database("requiring durable commits"))?;
    crate::durable::sync_in_full(&connection).map_err(database("syncing in full"))?;
    // A current-format store from before an index keeps its events and its
    // version. SQLite builds each index atomically from the existing heads.
    let indexed: bool = connection
        .query_row(
            "SELECT count(*) = 3 FROM sqlite_schema
              WHERE (type = 'index' AND name IN ('kernel_open_runs', 'kernel_keys_moved'))
                 OR (type = 'table' AND name = 'kernel_pending_exports')",
            [],
            |row| row.get(0),
        )
        .map_err(database("checking the head indexes"))?;
    if !indexed {
        connection
            .execute_batch(HEAD_INDEXES)
            .map_err(database("indexing the heads"))?;
    }
    Ok(connection)
}

/// Switch the store to WAL, which takes its exclusive lock. While another
/// opener of the same new store holds its lock to initialize it, SQLite
/// answers busy at once rather than run the busy handler, since waiting
/// there could deadlock. The switch waits for that opener as the busy
/// timeout would.
fn enable_wal(connection: &Connection) -> rusqlite::Result<()> {
    let waits_until = Instant::now() + BUSY_TIMEOUT;
    loop {
        match connection.pragma_update(None, "journal_mode", "WAL") {
            Err(rusqlite::Error::SqliteFailure(error, _))
                if error.code == rusqlite::ErrorCode::DatabaseBusy
                    && Instant::now() < waits_until =>
            {
                std::thread::sleep(WAL_RETRY_EVERY);
            }
            switched => return switched,
        }
    }
}

/// How soon a WAL switch that found the new store locked tries again.
const WAL_RETRY_EVERY: Duration = Duration::from_millis(5);

/// How many statements a connection keeps prepared: more than the store
/// runs, so none is ever parsed and planned twice on one connection.
const STATEMENTS: usize = 64;

/// The writer has already identified the store and enabled WAL. The read
/// handle takes a snapshot without taking its lock or changing its settings.
pub(super) fn open_reader(path: &Path) -> rusqlite::Result<Connection> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(BUSY_TIMEOUT)?;
    connection.set_prepared_statement_cache_capacity(STATEMENTS);
    Ok(connection)
}

/// What the database at `path` is, by its marks.
#[derive(Debug)]
enum Marks {
    /// This runx's store, at its version.
    Current,
    /// An empty database, which this runx initializes.
    Empty,
    /// A store an earlier runx kept, at this version, which this runx
    /// carries forward.
    Earlier(i64),
}

/// The database at `path` by its marks, and why it's refused when it's no
/// store this runx reads.
fn marked(path: &Path, application_id: i64, version: i64) -> Result<Marks, KernelStoreError> {
    let path = path.to_path_buf();
    match (application_id, version) {
        (APPLICATION_ID, STORE_VERSION) => Ok(Marks::Current),
        (APPLICATION_ID, EARLIEST_CARRIED..STORE_VERSION) => Ok(Marks::Earlier(version)),
        (APPLICATION_ID, ..STORE_VERSION) => Err(KernelStoreError::BeforeThisRunx { path }),
        (APPLICATION_ID, _) => Err(KernelStoreError::AfterThisRunx { path }),
        (0, 0) => Ok(Marks::Empty),
        _ => Err(KernelStoreError::Foreign { path }),
    }
}

/// Carry the store at `path`, which an earlier runx kept at `version`, to
/// this runx's version. A copy of it as it stands is kept beside it first,
/// `<file>.v<version>-<time>`, to go back to with that runx, and a store that
/// fails SQLite's check is left as it is. Only the version mark changes,
/// under the store's write lock: another opener that carried it first leaves
/// nothing to do.
fn carry_forward(
    connection: &mut Connection,
    path: &Path,
    version: i64,
) -> Result<(), KernelStoreError> {
    let database = |operation: &'static str| {
        move |source| KernelStoreError::Database {
            path: path.to_path_buf(),
            operation,
            source,
        }
    };
    let checked: String = connection
        .query_row("PRAGMA quick_check", [], |row| row.get(0))
        .map_err(database("checking the earlier store"))?;
    if checked != "ok" {
        return Err(KernelStoreError::Unsound {
            path: path.to_path_buf(),
            found: checked,
        });
    }
    keep_copy(connection, path, version)?;
    let _open = crate::work_counts::OpenTransaction::begin();
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(database("locking the store to carry it forward"))?;
    let now: i64 = transaction
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(database("rechecking the schema version"))?;
    if now < STORE_VERSION {
        transaction
            .pragma_update(None, "user_version", STORE_VERSION)
            .map_err(database("marking the store's new version"))?;
    }
    transaction
        .commit()
        .map_err(database("carrying the store forward"))?;
    crate::work_counts::count(crate::work_counts::Work::DurableWrite);
    Ok(())
}

/// Keep a copy of the store at `path`, at `version`, beside it: its committed
/// rows, the write-ahead log's included, written whole under a name of its
/// own, then published without replacing a copy already kept. Its name says
/// the version and when, so a later carry never takes an earlier copy's.
fn keep_copy(connection: &Connection, path: &Path, version: i64) -> Result<(), KernelStoreError> {
    let io = |source| KernelStoreError::Io {
        path: path.to_path_buf(),
        source,
    };
    let at: String = crate::time::iso8601_from_unix_millis(crate::time::wall_millis())
        .chars()
        .take_while(|character| *character != '.')
        .filter(|character| !matches!(character, '-' | ':'))
        .collect();
    let file = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let kept = path.with_file_name(format!("{file}.v{version}-{at}Z"));
    let directory = path.parent().unwrap_or_else(|| Path::new("."));
    // Each opener writes its own copy: SQLite writes one into an empty file.
    let staged = tempfile::Builder::new()
        .prefix(&format!("{file}.v{version}-{at}Z."))
        .suffix(".partial")
        .tempfile_in(directory)
        .map_err(io)?
        .into_temp_path();
    connection
        .execute("VACUUM INTO ?1", [staged.to_string_lossy().as_ref()])
        .map_err(|source| KernelStoreError::Database {
            path: path.to_path_buf(),
            operation: "keeping a copy of the earlier store",
            source,
        })?;
    restrict(&staged)?;
    match std::fs::hard_link(&staged, &kept) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(io(error)),
    }
    staged.close().map_err(io)?;
    crate::durable::sync_directory(directory).map_err(io)?;
    Ok(())
}

/// Initialize the empty database at `path`, or read the marks another opener
/// that initialized it first left, as any opened store's are read.
fn initialize(connection: &mut Connection, path: &Path) -> Result<Marks, KernelStoreError> {
    let database = |operation: &'static str| {
        move |source| KernelStoreError::Database {
            path: path.to_path_buf(),
            operation,
            source,
        }
    };
    let _open = crate::work_counts::OpenTransaction::begin();
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(database("locking initialization"))?;
    let tables: i64 = transaction
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table'",
            [],
            |row| row.get(0),
        )
        .map_err(database("inspecting tables"))?;
    let application_id: i64 = transaction
        .pragma_query_value(None, "application_id", |row| row.get(0))
        .map_err(database("rechecking the application id"))?;
    if application_id != 0 {
        // Another process initialized it while this one waited for the lock:
        // this runx reads it only as it reads any store it opens.
        let version: i64 = transaction
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(database("rechecking the schema version"))?;
        let marks = marked(path, application_id, version)?;
        transaction
            .commit()
            .map_err(database("closing initialization"))?;
        return Ok(marks);
    }
    if tables != 0 {
        return Err(KernelStoreError::Foreign {
            path: path.to_path_buf(),
        });
    }
    transaction
        .execute_batch(SCHEMA)
        .map_err(database("creating the schema"))?;
    transaction
        .execute_batch(HEAD_INDEXES)
        .map_err(database("indexing the heads"))?;
    transaction
        .pragma_update(None, "application_id", APPLICATION_ID)
        .map_err(database("marking the store"))?;
    transaction
        .pragma_update(None, "user_version", STORE_VERSION)
        .map_err(database("sealing the schema version"))?;
    transaction
        .commit()
        .map_err(database("committing the schema"))?;
    crate::work_counts::count(crate::work_counts::Work::DurableWrite);
    #[cfg(feature = "crash-points")]
    crate::crash::store_synced(path);
    Ok(Marks::Current)
}

#[cfg(unix)]
fn restrict(path: &Path) -> Result<(), KernelStoreError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(|source| {
        KernelStoreError::Io {
            path: path.to_path_buf(),
            source,
        }
    })
}

#[cfg(not(unix))]
fn restrict(_path: &Path) -> Result<(), KernelStoreError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    /// An opener that found the database empty and waited while another
    /// runx initialized it reads that runx's marks before it goes on, and
    /// refuses a store a later runx keeps.
    #[test]
    fn an_opener_that_waited_out_another_runxs_initialization_refuses_its_later_store() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("store.sqlite");
        let mut late = Connection::open(&path).unwrap();
        let other = Connection::open(&path).unwrap();
        other.execute_batch(SCHEMA).unwrap();
        other
            .pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        other
            .pragma_update(None, "user_version", STORE_VERSION + 1)
            .unwrap();
        drop(other);
        let refused = initialize(&mut late, &path).unwrap_err();
        assert!(
            matches!(refused, KernelStoreError::AfterThisRunx { .. }),
            "{refused}"
        );
    }

    /// Several openers of one new store, as a server's first concurrent
    /// calls are, all open it: switching it to WAL waits on the others
    /// rather than failing as locked.
    #[test]
    fn openers_of_one_new_store_all_open_it() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        for store in 0..30 {
            let path = root.path().join(format!("store-{store}.sqlite"));
            let together = std::sync::Barrier::new(32);
            std::thread::scope(|scope| -> Result<(), Box<dyn std::error::Error>> {
                let opened = (0..32)
                    .map(|_| {
                        scope.spawn(|| {
                            together.wait();
                            open(&path).map(drop)
                        })
                    })
                    .collect::<Vec<_>>();
                for opener in opened {
                    opener
                        .join()
                        .map_err(|_| "an opener of a new store panicked")??;
                }
                Ok(())
            })?;
        }
        Ok(())
    }
}
