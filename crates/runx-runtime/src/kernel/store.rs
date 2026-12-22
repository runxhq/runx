//! The protected kernel store: one SQLite database per project workspace.
//!
//! Every record is an event in a stream addressed by `(kind, key)`. A batch
//! appends to several streams in one transaction, each against the version
//! its writer read, all or nothing; this is how a fact and its consequence
//! are never committed apart. Commits are durable before they return. Each
//! stream carries a hash chain, so a rewritten or replayed history is
//! detected on read.
//!
//! Kernel streams (effects, approvals, resolutions, instances) are written
//! only through crate-private APIs.
//!
//! Values too large or too shared for an event live in content-addressed
//! blobs. A blob is written in the same transaction as the event that names
//! it and is verified against its digest on read, so a stream never refers to
//! bytes that were not committed with it.
//!
//! The file carries its own SQLite `application_id`. A `store` connector
//! binding cannot open it, and this store refuses any other database.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest as _, Sha256};
use thiserror::Error;

mod reads;
mod schema;

pub(crate) use reads::Reading;
pub use reads::{Noted, Reads, Wrote, noting};
pub use schema::STORE_VERSION;

/// The store's file name inside the project `.runx` directory.
pub const KERNEL_STORE_FILE: &str = "kernel-v2.sqlite";

const BUSY_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_KEY_BYTES: usize = 512;
const MAX_BATCH: usize = 1024;

/// A typed event in one stream kind. The event's tag is stored beside its
/// bytes so heads can be filtered without decoding.
pub trait StreamEvent: Serialize + DeserializeOwned {
    /// The stream kind this event belongs to.
    const KIND: &'static str;

    /// The event's variant name, recorded as its type.
    fn event_type(&self) -> &'static str;
}

/// What a writer read before appending.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expected {
    /// The stream must not exist yet.
    Absent,
    /// The stream's current version.
    Version(u64),
}

impl Expected {
    fn version(self) -> u64 {
        match self {
            Self::Absent => 0,
            Self::Version(version) => version,
        }
    }
}

/// Content-addressed bytes an event refers to by digest: as many as the work
/// that made them, since the store holds runx's own record of that work, and
/// what work brings in is bounded where it enters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blob {
    digest: String,
    data: Vec<u8>,
}

impl Blob {
    #[must_use]
    pub fn new(data: Vec<u8>) -> Self {
        Self {
            digest: runx_contracts::sha256_prefixed(&data),
            data,
        }
    }

    pub fn json<T: Serialize + ?Sized>(value: &T) -> Result<Self, KernelStoreError> {
        Ok(Self::new(
            serde_json::to_vec(value).map_err(KernelStoreError::encode)?,
        ))
    }

    #[must_use]
    pub fn digest(&self) -> &str {
        &self.digest
    }
}

/// One append in a batch.
pub struct Append {
    valid_before: Option<std::time::Instant>,
    kind: String,
    key: String,
    expected: Expected,
    event_type: std::borrow::Cow<'static, str>,
    data: Vec<u8>,
    blobs: Vec<Blob>,
    receipts: Vec<IndexedReceipt>,
}

/// A receipt a commit seals, by its id: the run it belongs to and the blob
/// that holds it, so a reader with only the id finds it in the record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IndexedReceipt {
    /// Only a root seal publishes the run tree's copies.
    pub(crate) export_for: Option<String>,
    pub(crate) id: String,
    pub(crate) run_id: String,
    pub(crate) digest: String,
}

impl Append {
    /// Commit these blobs with the event that names them.
    #[must_use]
    pub fn with_blobs(mut self, blobs: impl IntoIterator<Item = Blob>) -> Self {
        self.blobs.extend(blobs);
        self
    }

    /// Index these receipts, each among this append's blobs, by their ids,
    /// in the commit that seals them.
    #[must_use]
    pub(crate) fn with_receipts(
        mut self,
        receipts: impl IntoIterator<Item = IndexedReceipt>,
    ) -> Self {
        self.receipts.extend(receipts);
        self
    }

    /// An append to a host's own stream, under the kind `host:<name>`, so no
    /// host writes a kernel stream (the loop contract's E1).
    pub(crate) fn host(
        kind: String,
        key: String,
        expected: Expected,
        event_type: String,
        data: &serde_json::Value,
        valid_before: Option<std::time::Instant>,
    ) -> Result<Self, KernelStoreError> {
        if key.is_empty() || key.len() > MAX_KEY_BYTES || key.chars().any(char::is_control) {
            return Err(KernelStoreError::InvalidKey { kind, key });
        }
        let data = serde_json::to_vec(data).map_err(KernelStoreError::encode)?;
        Ok(Self {
            kind,
            key,
            expected,
            valid_before,
            event_type: std::borrow::Cow::Owned(event_type),
            data,
            blobs: Vec::new(),
            receipts: Vec::new(),
        })
    }

    /// A kernel append. Crate-private so hosts cannot write kernel streams.
    pub(crate) fn kernel<E: StreamEvent>(
        key: impl Into<String>,
        expected: Expected,
        event: &E,
    ) -> Result<Self, KernelStoreError> {
        Self::new(E::KIND.to_owned(), key.into(), expected, event)
    }

    fn new<E: StreamEvent>(
        kind: String,
        key: String,
        expected: Expected,
        event: &E,
    ) -> Result<Self, KernelStoreError> {
        if key.is_empty() || key.len() > MAX_KEY_BYTES || key.chars().any(char::is_control) {
            return Err(KernelStoreError::InvalidKey { kind, key });
        }
        let data = serde_json::to_vec(event).map_err(KernelStoreError::encode)?;
        Ok(Self {
            kind,
            key,
            expected,
            valid_before: None,
            event_type: std::borrow::Cow::Borrowed(event.event_type()),
            data,
            blobs: Vec::new(),
            receipts: Vec::new(),
        })
    }
}

/// One stored event as its stream holds it: checked against its chain, not
/// decoded.
pub(crate) struct StoredRow {
    pub(crate) version: u64,
    pub(crate) event_type: String,
    pub(crate) data: Vec<u8>,
    pub(crate) committed_at: String,
    /// Its place in the store's commit order.
    pub(crate) sequence: u64,
}

/// One stored event, decoded.
#[derive(Clone, Debug, PartialEq)]
pub struct Recorded<E> {
    pub version: u64,
    /// Its place in the store's commit order, which orders two streams'
    /// events whatever their times say.
    pub sequence: u64,
    pub committed_at: String,
    pub event: E,
}

/// A stream's current position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    pub key: String,
    pub version: u64,
    pub event_type: String,
    pub updated_at: String,
    /// Its newest event's place in the store's commit order.
    pub sequence: u64,
}

/// Where a listing of heads back to a time begins: the time, and the first
/// commit of any head that advanced at or after it, none when none did.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MovedSince<'a> {
    at: &'a str,
    from: Option<u64>,
}

/// One event of a stream tree: the stream it's in, and its place in the
/// store's commit order.
#[derive(Clone, Debug, PartialEq)]
pub struct TreeEvent<E> {
    pub key: String,
    pub recorded: Recorded<E>,
}

#[derive(Debug, Error)]
pub enum KernelStoreError {
    #[error("kernel store stream {kind}/{key} is at version {actual}, expected {expected}")]
    Conflict {
        kind: String,
        key: String,
        expected: u64,
        actual: u64,
    },
    #[error("kernel store stream tree {kind}/{root} moved since it was read")]
    Moved { kind: String, root: String },
    #[error("kernel store key {kind}/{key:?} is invalid")]
    InvalidKey { kind: String, key: String },
    #[error("kernel store blob {digest} is missing or does not match its digest")]
    BlobIntegrity { digest: String },
    #[error("kernel store batch must hold one to {MAX_BATCH} appends to distinct streams")]
    InvalidBatch,
    #[error("the admission decision expired before commit")]
    Expired,
    #[error("kernel store stream {kind}/{key} failed its integrity chain at version {version}")]
    Integrity {
        kind: String,
        key: String,
        version: u64,
    },
    #[error("kernel store event could not be encoded or decoded: {0}")]
    Codec(String),
    #[error("kernel store at {path} is not a runx kernel store")]
    Foreign { path: PathBuf },
    #[error(
        "kernel store at {path} is from an earlier runx, which this one doesn't read; move it aside to start a new store"
    )]
    BeforeThisRunx { path: PathBuf },
    #[error(
        "kernel store at {path} is kept by a later runx, which this one can't read; run that runx, or move the store aside"
    )]
    AfterThisRunx { path: PathBuf },
    #[error(
        "kernel store at {path} failed SQLite's check ({found}), so runx left it as an earlier runx kept it"
    )]
    Unsound { path: PathBuf, found: String },
    #[error("kernel store at {path} failed while {operation}: {source}")]
    Database {
        path: PathBuf,
        operation: &'static str,
        #[source]
        source: rusqlite::Error,
    },
    #[error("kernel store at {path} is unavailable: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl KernelStoreError {
    pub(crate) fn encode(error: serde_json::Error) -> Self {
        Self::Codec(error.to_string())
    }
}

/// How durable a commit is when its append returns. A commit nothing
/// outside the process learns of before the next durable one is ordered: a
/// run's progress between the points it reaches the world and those it
/// answers its host, which are durable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Durability {
    /// On the disk: SQLite syncs its log at the commit, with the full flush.
    Durable,
    /// In order: written to the log after every earlier commit, so a power
    /// cut loses it only with every later one, and durable with the next
    /// durable commit, which syncs the log through it.
    Ordered,
}

/// A read that must still stand at the instant the write commits.
pub(super) enum Standing<'a> {
    Tree(&'a str, &'a str, u64),
    Stream(&'a str, &'a str, u64),
}

impl Durability {
    fn synchronous(self) -> &'static str {
        match self {
            Self::Durable => "FULL",
            Self::Ordered => "NORMAL",
        }
    }
}

/// The protected store for one project workspace. Open it through [`KernelStore::open`]
/// or [`KernelStore::for_project`], which share one store per database within
/// the process. A single writer orders commits. Reads use WAL connections of
/// their own, opened as reads need them up to one for each thread the machine
/// runs at once, so a read never waits on another while a core is free, and
/// each sees the last committed state during a full flush. Every connection
/// closes with the last holder. A workspace is one kernel: its instances,
/// standing approvals and effect custody travel together.
pub struct KernelStore {
    path: PathBuf,
    pub(super) readers: Readers,
    writer: Mutex<Connection>,
    /// The sequences this process committed to the store, in order, as
    /// runs of one after another, kept once something asks whether another
    /// process committed ([`KernelStore::moved_elsewhere`]), and none before.
    committed: Mutex<Option<Vec<(u64, u64)>>>,
    /// What this opening keeps of its history for its readers, once a
    /// process that sweeps them has it keep them.
    pub(super) models: OnceLock<super::models::Models>,
}

/// A store's idle read connections. A read takes one, or opens one when none
/// is idle, and gives it back as it ends, so a read never waits on another:
/// one begun while others are held, on its thread or any, has its own. As
/// many as the machine runs threads at once stay idle, and more given back
/// close; a sweep closes them all once none was taken since the sweep
/// before. Each holds its statements and its page cache.
pub(crate) struct Readers {
    idle: Mutex<Idle>,
}

/// The idle connections, and whether any was taken since the last sweep.
struct Idle {
    connections: Vec<Connection>,
    taken: bool,
}

impl Readers {
    const fn new() -> Self {
        Self {
            idle: Mutex::new(Idle {
                connections: Vec::new(),
                taken: false,
            }),
        }
    }

    fn idle(&self) -> std::sync::MutexGuard<'_, Idle> {
        self.idle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// An idle connection, if one is.
    fn take(&self) -> Option<Connection> {
        let mut idle = self.idle();
        idle.taken = true;
        idle.connections.pop()
    }

    /// Close every idle connection when none was taken since the sweep
    /// before.
    pub(super) fn sweep(&self) {
        let gone = {
            let mut idle = self.idle();
            if std::mem::replace(&mut idle.taken, false) {
                Vec::new()
            } else {
                std::mem::take(&mut idle.connections)
            }
        };
        drop(gone);
    }

    /// How many are idle.
    #[cfg(test)]
    pub(super) fn idle_count(&self) -> usize {
        self.idle().connections.len()
    }
}

/// The idle readers a store keeps: as many as the machine runs threads at
/// once, since no more read at once for long.
fn readers_kept() -> usize {
    static KEPT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *KEPT.get_or_init(|| std::thread::available_parallelism().map_or(1, std::num::NonZero::get))
}

/// A read connection for one read: lent from the store's readers until it
/// drops, or the one a [`Read`] holds.
pub(crate) enum Reader<'a> {
    Lent {
        readers: &'a Readers,
        connection: Option<Connection>,
    },
    Pinned(&'a Connection),
}

impl<'a> Reader<'a> {
    /// `connection`, lent from `readers` for one read, which is counted.
    fn lent(readers: &'a Readers, connection: Connection) -> Self {
        crate::work_counts::count(crate::work_counts::Work::StoreRead);
        Self::Lent {
            readers,
            connection: Some(connection),
        }
    }

    /// The connection a read holds, for one read through it, which is
    /// counted.
    pub(crate) fn pinned(connection: &'a Connection) -> Self {
        crate::work_counts::count(crate::work_counts::Work::StoreRead);
        Self::Pinned(connection)
    }
}

impl std::ops::Deref for Reader<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        match self {
            Self::Lent { connection, .. } => connection
                .as_ref()
                .unwrap_or_else(|| unreachable!("a reader holds its connection until it drops")),
            Self::Pinned(connection) => connection,
        }
    }
}

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        if let Self::Lent {
            readers,
            connection,
        } = self
            && let Some(connection) = connection.take()
        {
            readers.give_back(connection);
        }
    }
}

impl Readers {
    /// A connection back among the idle, for the next read, or closed, out
    /// of the lock, when as many as are kept are idle.
    fn give_back(&self, connection: Connection) {
        let mut idle = self.idle();
        if idle.connections.len() < readers_kept() {
            idle.connections.push(connection);
            return;
        }
        drop(idle);
        drop(connection);
    }
}

impl std::fmt::Debug for KernelStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("KernelStore")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// What's told, with its store's path and the streams it wrote, each time
/// what a kernel store's views show moves in this process.
type Hearer = Arc<dyn Fn(&Path, &[Wrote]) + Send + Sync>;

fn hearer() -> &'static RwLock<Option<Hearer>> {
    static HEARER: OnceLock<RwLock<Option<Hearer>>> = OnceLock::new();
    HEARER.get_or_init(|| RwLock::new(None))
}

/// Tell whoever hears this process's moves that `wrote` moved the store at
/// `path`.
fn tell(path: &Path, wrote: &[Wrote]) {
    let hearer = hearer()
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some(hearer) = hearer {
        hearer(path, wrote);
    }
}

/// Tell whoever hears this process's moves that the store of the project
/// directory `project` moved with nothing committed: a driver of its run
/// `run_id`, whose record is kept in the stream kind `kind`, began or ended
/// here, which every view showing whether that run is driven reads with it.
pub(crate) fn driver_moved(project: &Path, kind: &str, run_id: &str) {
    if let Ok(root) = project.canonicalize() {
        tell(
            &root.join(KERNEL_STORE_FILE),
            &[Wrote::driven(kind, run_id)],
        );
    }
}

fn open_stores() -> &'static Mutex<HashMap<PathBuf, Weak<KernelStore>>> {
    static STORES: OnceLock<Mutex<HashMap<PathBuf, Weak<KernelStore>>>> = OnceLock::new();
    STORES.get_or_init(|| Mutex::new(HashMap::new()))
}

impl KernelStore {
    /// The store of the project directory. Receipt destinations are output
    /// configuration, not the identity of standing kernel state.
    pub fn for_project(paths: &crate::paths::RunxPaths) -> Result<Arc<Self>, KernelStoreError> {
        Self::open(paths.project())
    }

    /// Tell `heard` each time what a kernel store's views show moves in this
    /// process, with that store's path and the streams that moved: a batch
    /// committed, once the commit is made and its writer let go, with each
    /// stream it wrote; or a driver of one of its runs began or ended here,
    /// with that run's. A host that serves views of these stores tells
    /// whoever watches them that they moved as each run records what it
    /// does, not only as the pass that drives it ends, and only those whose
    /// reads it touched. The last one set is told.
    pub fn on_moved(heard: impl Fn(&Path, &[Wrote]) + Send + Sync + 'static) {
        *hearer()
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(heard));
    }

    /// Open, creating if needed, the store inside `root`.
    pub fn open(root: &Path) -> Result<Arc<Self>, KernelStoreError> {
        std::fs::create_dir_all(root).map_err(|source| KernelStoreError::Io {
            path: root.to_path_buf(),
            source,
        })?;
        let root = root.canonicalize().map_err(|source| KernelStoreError::Io {
            path: root.to_path_buf(),
            source,
        })?;
        let path = root.join(KERNEL_STORE_FILE);
        let stores = open_stores();
        if let Some(store) = stores
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&path)
            .and_then(Weak::upgrade)
        {
            return Ok(store);
        }
        // Opening can wait on SQLite or build an index. Keep the registry
        // available to other workspaces and publish just one writer.
        let connection = schema::open(&path)?;
        crate::work_counts::count(crate::work_counts::Work::StoreOpen);
        let mut stores = stores
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(store) = stores.get(&path).and_then(Weak::upgrade) {
            return Ok(store);
        }
        stores.retain(|_, store| store.strong_count() > 0);
        let store = Arc::new(Self {
            path: path.clone(),
            readers: Readers::new(),
            writer: Mutex::new(connection),
            committed: Mutex::new(None),
            models: OnceLock::new(),
        });
        stores.insert(path, Arc::downgrade(&store));
        Ok(store)
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// What names this store to whoever reads a view of it: the digest of
    /// its path, the same for every reader of the same store, and holding
    /// nothing of where it lies, so no view carries a person's directories.
    #[must_use]
    pub fn key(&self) -> String {
        Self::key_of(&self.path)
    }

    /// The key of the store at `path`, as [`Self::key`] names it: what's
    /// told of a commit is its store's path.
    #[must_use]
    pub fn key_of(path: &Path) -> String {
        runx_contracts::sha256_prefixed(path.as_os_str().as_encoded_bytes())
    }

    /// The store this process holds open at `path`, if it holds one.
    #[must_use]
    pub fn held_at(path: &Path) -> Option<Arc<Self>> {
        open_stores()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(path)
            .and_then(Weak::upgrade)
    }

    /// The authoritative project state directory this store was opened in.
    #[must_use]
    pub(crate) fn project_dir(&self) -> PathBuf {
        let mut project = self.path.clone();
        project.pop();
        project
    }

    /// Append every event or none, durably: the commit is on the disk before
    /// this returns. Each stream must still be at the version its writer
    /// expected; any mismatch refuses the whole batch.
    pub(crate) fn append(&self, batch: Vec<Append>) -> Result<Vec<u64>, KernelStoreError> {
        self.append_as(batch, Durability::Durable)
    }

    /// Append every event or none, as `durability` says.
    pub(crate) fn append_as(
        &self,
        batch: Vec<Append>,
        durability: Durability,
    ) -> Result<Vec<u64>, KernelStoreError> {
        self.commit(batch, durability, None)
    }

    /// Append every event durably, or none, only while `root`'s stream tree
    /// of `E` stands at `sequence`, its last commit as it was read: a commit
    /// to the tree since refuses the batch as moved, so what was decided from
    /// that read is decided again from what the tree holds now.
    pub(crate) fn append_while<E: StreamEvent>(
        &self,
        root: &str,
        sequence: u64,
        batch: Vec<Append>,
    ) -> Result<Vec<u64>, KernelStoreError> {
        self.commit(
            batch,
            Durability::Durable,
            Some(Standing::Tree(E::KIND, root, sequence)),
        )
    }

    /// Write the batch, then tell whoever hears this process's commits what
    /// it wrote.
    pub(super) fn commit(
        &self,
        batch: Vec<Append>,
        durability: Durability,
        standing: Option<Standing<'_>>,
    ) -> Result<Vec<u64>, KernelStoreError> {
        // The limit is on independent writes. A series is one
        // indivisible admission, even when it covers many requests.
        if batch.len() > MAX_BATCH {
            return Err(KernelStoreError::InvalidBatch);
        }
        for (index, append) in batch.iter().enumerate() {
            if batch[..index]
                .iter()
                .any(|other| other.kind == append.kind && other.key == append.key)
            {
                return Err(KernelStoreError::InvalidBatch);
            }
        }
        self.commit_series(batch, durability, standing)
    }

    /// Commit successive events together only while the input stream is
    /// unchanged. Each append must expect the preceding event's version.
    pub(crate) fn append_series_while<E: StreamEvent>(
        &self,
        key: &str,
        through: u64,
        batch: Vec<Append>,
        durability: Durability,
    ) -> Result<Vec<u64>, KernelStoreError> {
        self.commit_series(
            batch,
            durability,
            Some(Standing::Stream(E::KIND, key, through)),
        )
    }

    fn commit_series(
        &self,
        batch: Vec<Append>,
        durability: Durability,
        standing: Option<Standing<'_>>,
    ) -> Result<Vec<u64>, KernelStoreError> {
        let wrote = batch.iter().map(Wrote::of).collect::<Vec<_>>();
        let versions = self.write(batch, durability, standing)?;
        tell(&self.path, &wrote);
        Ok(versions)
    }

    fn write(
        &self,
        batch: Vec<Append>,
        durability: Durability,
        standing: Option<Standing<'_>>,
    ) -> Result<Vec<u64>, KernelStoreError> {
        if batch.is_empty() {
            return Err(KernelStoreError::InvalidBatch);
        }
        let committed_at = crate::time::now_iso8601();
        let mut connection = self.lock();
        // A connection's sync level holds for each commit it makes after,
        // and can't change inside a transaction.
        connection
            .pragma_update(None, "synchronous", durability.synchronous())
            .map_err(|source| self.database("choosing the commit's durability", source))?;
        let _open = crate::work_counts::OpenTransaction::begin();
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| self.database("starting a batch", source))?;
        if let Some(Standing::Stream(kind, key, expected)) = standing {
            let actual = transaction
                .prepare_cached("SELECT version FROM kernel_keys WHERE stream = ?1 AND key = ?2")
                .and_then(|mut stmt| stmt.query_row(params![kind, key], |row| row.get::<_, i64>(0)))
                .optional()
                .map_err(|source| self.database("checking a stream head", source))?
                .unwrap_or_default() as u64;
            if actual != expected {
                return Err(KernelStoreError::Conflict {
                    kind: kind.to_owned(),
                    key: key.to_owned(),
                    expected,
                    actual,
                });
            }
        }
        if let Some(Standing::Tree(kind, root, sequence)) = standing {
            let last = transaction
                .prepare_cached(
                    "SELECT COALESCE(MAX(sequence), 0) FROM kernel_events WHERE stream = ?1 AND tree = ?2",
                )
                .and_then(|mut statement| statement.query_row(params![kind, root], |row| row.get::<_, i64>(0)))
                .map_err(|source| self.database("reading a stream tree's last commit", source))?
                as u64;
            if last != sequence {
                return Err(KernelStoreError::Moved {
                    kind: kind.to_owned(),
                    root: root.to_owned(),
                });
            }
        }
        // The batch commits after every earlier one, so its events follow
        // every committed event, in the batch's order.
        let committed = transaction
            .prepare_cached("SELECT COALESCE(MAX(sequence), 0) FROM kernel_events")
            .and_then(|mut statement| statement.query_row([], |row| row.get::<_, i64>(0)))
            .map_err(|source| self.database("reading the commit sequence", source))?
            as u64;
        let mut versions = Vec::with_capacity(batch.len());
        for (sequence, append) in (committed + 1..).zip(&batch) {
            let head: Option<(u64, String)> = transaction
                .prepare_cached(
                    "SELECT version, chain FROM kernel_keys WHERE stream = ?1 AND key = ?2",
                )
                .and_then(|mut statement| {
                    statement.query_row(params![append.kind, append.key], |row| {
                        Ok((row.get::<_, i64>(0)? as u64, row.get(1)?))
                    })
                })
                .optional()
                .map_err(|source| self.database("reading a stream head", source))?;
            let (actual, previous_chain) = head.unwrap_or((0, String::new()));
            if actual != append.expected.version() {
                return Err(KernelStoreError::Conflict {
                    kind: append.kind.clone(),
                    key: append.key.clone(),
                    expected: append.expected.version(),
                    actual,
                });
            }
            let version = actual + 1;
            let chain = chain_link(&previous_chain, &append.event_type, &append.data);
            transaction
                .prepare_cached(
                    "INSERT INTO kernel_events
                       (stream, key, version, event_type, data, chain, committed_at, sequence, tree)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                )
                .and_then(|mut statement| {
                    statement.execute(params![
                        append.kind,
                        append.key,
                        version as i64,
                        append.event_type.as_ref(),
                        append.data,
                        chain,
                        committed_at,
                        sequence as i64,
                        tree_of(&append.key)
                    ])
                })
                .map_err(|source| self.database("appending an event", source))?;
            transaction
                .prepare_cached(
                    "INSERT INTO kernel_keys
                       (stream, key, version, event_type, chain, updated_at, sequence)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT (stream, key) DO UPDATE SET
                       version = excluded.version, event_type = excluded.event_type,
                       chain = excluded.chain, updated_at = excluded.updated_at,
                       sequence = excluded.sequence",
                )
                .and_then(|mut statement| {
                    statement.execute(params![
                        append.kind,
                        append.key,
                        version as i64,
                        append.event_type.as_ref(),
                        chain,
                        committed_at,
                        sequence as i64
                    ])
                })
                .map_err(|source| self.database("advancing a stream head", source))?;
            for blob in &append.blobs {
                transaction
                    .prepare_cached(
                        "INSERT INTO kernel_blobs (digest, data) VALUES (?1, ?2)
                         ON CONFLICT (digest) DO NOTHING",
                    )
                    .and_then(|mut statement| statement.execute(params![blob.digest, blob.data]))
                    .map_err(|source| self.database("storing a blob", source))?;
            }
            for receipt in &append.receipts {
                transaction
                    .prepare_cached(
                        "INSERT INTO kernel_receipts (receipt_id, tree, digest) VALUES (?1, ?2, ?3)
                         ON CONFLICT (receipt_id) DO NOTHING",
                    )
                    .and_then(|mut statement| {
                        statement.execute(params![
                            receipt.id,
                            tree_of(&receipt.run_id),
                            receipt.digest
                        ])
                    })
                    .map_err(|source| self.database("indexing a receipt", source))?;
                if let Some(registration) = &receipt.export_for {
                    transaction.execute(
                        "INSERT INTO kernel_pending_exports (registration,run_id,receipt_id) VALUES (?1,?2,?3)",
                        params![registration,receipt.run_id,receipt.id],
                    ).map_err(|source|self.database("recording a pending receipt export",source))?;
                }
            }
            versions.push(version);
        }
        // Startup, the writer lock and serializing the batch may have
        // outlasted the host's decision. Dropping the transaction here
        // rolls back both the claim and the run, including their blobs.
        let now = std::time::Instant::now();
        if batch
            .iter()
            .any(|append| append.valid_before.is_some_and(|limit| now >= limit))
        {
            return Err(KernelStoreError::Expired);
        }
        transaction
            .commit()
            .map_err(|source| self.database("committing a batch", source))?;
        // Kept once it's committed: the sequences of a batch that didn't
        // commit are the next commit's, whichever process makes it.
        self.committed_through(committed + 1, committed + batch.len() as u64);
        crate::work_counts::count(crate::work_counts::Work::StoreWrite);
        if durability == Durability::Durable {
            crate::work_counts::count(crate::work_counts::Work::DurableWrite);
            #[cfg(feature = "crash-points")]
            crate::crash::store_synced(&self.path);
        }
        Ok(versions)
    }

    /// Whether another process committed to the store after sequence
    /// `after` and through `through`: whether any sequence between them is
    /// one this process didn't commit, wherever it fell among this
    /// process's own, or the store went back, to another history. A
    /// sequence is a commit's for good, so a commit here landing while it's
    /// asked is never taken for another's; one not yet kept is, which only
    /// tells again. What this process committed through `after` is
    /// forgotten, so an asker asks on from where it last asked through; one
    /// asking from further back takes what was forgotten for another's
    /// commit, and is told again, never missing one.
    #[must_use]
    pub fn moved_elsewhere(&self, after: u64, through: u64) -> bool {
        let mut committed = self
            .committed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let ranges = committed.get_or_insert_with(Vec::new);
        if through < after {
            // Another history, the file replaced: what this process
            // committed to the one before says nothing of it.
            ranges.clear();
            return true;
        }
        ranges.retain(|&(_, last)| last > after);
        let here: u64 = ranges
            .iter()
            .map(|&(first, last)| {
                let (first, last) = (first.max(after + 1), last.min(through));
                (last + 1).saturating_sub(first)
            })
            .sum();
        through.saturating_sub(after) > here
    }

    /// The sequences `first` through `last`, just committed here, kept for
    /// [`KernelStore::moved_elsewhere`] once something asks it.
    fn committed_through(&self, first: u64, last: u64) {
        let mut committed = self
            .committed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(ranges) = committed.as_mut() else {
            return;
        };
        match ranges.last_mut() {
            Some((_, end)) if *end + 1 == first => *end = last,
            _ => ranges.push((first, last)),
        }
    }

    /// The store's position: the sequence of its latest commit, which every
    /// commit after it passes (control.md §6). A view read at one position
    /// is what the store held through it; a [`Read`] holds its own.
    ///
    /// # Errors
    ///
    /// Returns why the store can't be read.
    pub fn position(&self) -> Result<u64, KernelStoreError> {
        let (readers, connection) = self.lease()?;
        position_on(&Reader::lent(readers, connection), self)
    }

    /// A read connection of the store's own.
    fn lease(&self) -> Result<(&Readers, Connection), KernelStoreError> {
        let idle = self.readers.take();
        let connection = match idle {
            Some(connection) => connection,
            None => schema::open_reader(&self.path)
                .map_err(|source| self.database("opening a reader", source))?,
        };
        Ok((&self.readers, connection))
    }

    /// Only a matching registration can acknowledge its published copies.
    pub(crate) fn exported(
        &self,
        registration: &str,
        run: &str,
        receipt: &str,
    ) -> Result<(), KernelStoreError> {
        self.lock().execute(
            "DELETE FROM kernel_pending_exports WHERE registration=?1 AND run_id=?2 AND receipt_id=?3",
            params![registration,run,receipt],
        ).map_err(|source|self.database("acknowledging a receipt export",source))?;
        Ok(())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn database(&self, operation: &'static str, source: rusqlite::Error) -> KernelStoreError {
        KernelStoreError::Database {
            path: self.path.clone(),
            operation,
            source,
        }
    }
}

/// A page of one kind's heads, newest commit first: one range of the heads
/// by commit, from `?2` to before `?3`, whatever filters it.
const RECENT_HEADS: &str = "
SELECT key, version, event_type, updated_at, sequence
  FROM kernel_keys INDEXED BY kernel_keys_recent
 WHERE stream = ?1 AND sequence >= ?2 AND sequence < ?3
   AND (?4 = 0 OR instr(key, '/') = 0) AND (?5 IS NULL OR updated_at >= ?5)
 ORDER BY sequence DESC LIMIT ?6";

/// The stream kind runs are recorded in, which the queries of open runs and
/// their receipts read.
const RUN_KIND: &str = "run";

const OPEN_RUN_HEADS: &str = "
SELECT head.key, head.version, head.event_type, head.updated_at, head.sequence
  FROM kernel_keys AS head INDEXED BY kernel_open_runs
 WHERE head.stream = 'run' AND instr(head.key, '/') = 0 AND head.event_type <> 'sealed'
   AND EXISTS (SELECT 1 FROM kernel_events AS start
                WHERE start.stream = head.stream AND start.key = head.key
                  AND start.version = 1 AND start.event_type = 'started')
 ORDER BY head.sequence";

/// Where a read of a store's history reads: the store's latest, a reader
/// leased for each read, as the writer side reads it; or one moment of it, a
/// [`Read`]. Each read is written once, here.
pub(crate) trait Source {
    /// The store it reads.
    fn store(&self) -> &KernelStore;

    /// The connection a read reads on.
    ///
    /// # Errors
    ///
    /// Returns why no reader could be had.
    fn connection(&self) -> Result<Reader<'_>, KernelStoreError>;

    /// Note what one read here read, for whatever asks what this thread
    /// reads ([`noting`]).
    fn note(&self, reading: Reading<'_>) {
        reads::note(&self.store().path, reading);
    }

    /// Every event in a kernel stream, verified against its chain.
    fn read_stream<E: StreamEvent>(&self, key: &str) -> Result<Vec<Recorded<E>>, KernelStoreError> {
        self.read_kind(E::KIND, key)
    }

    /// The current event for a hot-path projection. The head and its
    /// predecessor link are checked; use `read` to audit the whole chain.
    fn latest<E: StreamEvent>(&self, key: &str) -> Result<Option<Recorded<E>>, KernelStoreError> {
        self.latest_kind(E::KIND, key)
    }

    /// The event that opened a kernel stream, checked against its chain link.
    fn first<E: StreamEvent>(&self, key: &str) -> Result<Option<Recorded<E>>, KernelStoreError> {
        self.note(Reading::Tree(E::KIND, tree_of(key)));
        let row = self
            .connection()?
            .cached_row(
                "SELECT event_type, data, chain, committed_at, sequence FROM kernel_events
                 WHERE stream = ?1 AND key = ?2 AND version = 1",
                params![E::KIND, key],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Vec<u8>>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, i64>(4)? as u64,
                    ))
                },
            )
            .optional()
            .map_err(|source| self.store().database("reading the first event", source))?;
        let Some((event_type, data, chain, committed_at, sequence)) = row else {
            return Ok(None);
        };
        crate::work_counts::count(crate::work_counts::Work::StoreRowRead);
        #[cfg(feature = "probe-fixtures")]
        crate::work_counts::stream_event_read(E::KIND, key, 1);
        let invalid = || KernelStoreError::Integrity {
            kind: E::KIND.to_owned(),
            key: key.to_owned(),
            version: 1,
        };
        if chain_link("", &event_type, &data) != chain {
            return Err(invalid());
        }
        let event: E = serde_json::from_slice(&data).map_err(KernelStoreError::encode)?;
        if event.event_type() != event_type {
            return Err(invalid());
        }
        Ok(Some(Recorded {
            version: 1,
            sequence,
            committed_at,
            event,
        }))
    }

    /// The current version of a kernel stream; zero when it does not exist.
    fn version<E: StreamEvent>(&self, key: &str) -> Result<u64, KernelStoreError> {
        self.version_of(E::KIND, key)
    }

    /// Stream heads of one kernel kind, in key order after `after`.
    fn heads<E: StreamEvent>(
        &self,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Head>, KernelStoreError> {
        self.heads_of(E::KIND, after, limit)
    }

    /// The heads of `root`'s stream and of every stream below it, keyed
    /// `<root>/...`, in key order. A root key holds no `/`, so the range
    /// `[<root>/, <root>0)` holds exactly its descendants.
    fn tree_heads<E: StreamEvent>(&self, root: &str) -> Result<Vec<Head>, KernelStoreError> {
        self.note(Reading::Tree(E::KIND, root));
        let connection = self.connection()?;
        let mut statement = connection
            .prepare_cached(
                "SELECT key, version, event_type, updated_at, sequence FROM kernel_keys
                 WHERE stream = ?1 AND (key = ?2 OR (key >= ?3 AND key < ?4)) ORDER BY key",
            )
            .map_err(|source| {
                self.store()
                    .database("preparing a stream tree listing", source)
            })?;
        statement
            .query_map(
                params![E::KIND, root, format!("{root}/"), format!("{root}0")],
                head_row,
            )
            .and_then(Iterator::collect)
            .map_err(|source| self.store().database("listing a stream tree", source))
    }

    /// The heads of the streams whose key begins with `prefix`, in key
    /// order: what one call's streams hold, read without the rest of its
    /// run's tree.
    fn heads_from<E: StreamEvent>(&self, prefix: &str) -> Result<Vec<Head>, KernelStoreError> {
        // A prefix within a root names streams of its tree alone.
        self.note(if prefix.contains('/') {
            Reading::Tree(E::KIND, tree_of(prefix))
        } else {
            Reading::Kind(E::KIND)
        });
        let connection = self.connection()?;
        // Every key that begins with `prefix` sorts before the first key
        // that doesn't, so the listing reads that range alone.
        let mut statement = connection
            .prepare_cached(
                "SELECT key, version, event_type, updated_at, sequence FROM kernel_keys
                 WHERE stream = ?1 AND key >= ?2 AND (?3 IS NULL OR key < ?3)
                   AND substr(key, 1, length(?2)) = ?2 ORDER BY key",
            )
            .map_err(|source| self.store().database("preparing a stream listing", source))?;
        statement
            .query_map(params![E::KIND, prefix, past_prefix(prefix)], head_row)
            .and_then(Iterator::collect)
            .map_err(|source| self.store().database("listing streams", source))
    }

    /// The keys of `root`'s stream and the streams below it that hold an
    /// event of `event_type`, in key order.
    fn tree_keys_with<E: StreamEvent>(
        &self,
        root: &str,
        event_type: &str,
    ) -> Result<Vec<String>, KernelStoreError> {
        self.note(Reading::Tree(E::KIND, root));
        let connection = self.connection()?;
        let mut statement = connection
            .prepare_cached(
                "SELECT DISTINCT key FROM kernel_events
                 WHERE stream = ?1 AND event_type = ?2 AND (key = ?3 OR (key >= ?4 AND key < ?5))
                 ORDER BY key",
            )
            .map_err(|source| {
                self.store()
                    .database("preparing a stream tree search", source)
            })?;
        statement
            .query_map(
                params![
                    E::KIND,
                    event_type,
                    root,
                    format!("{root}/"),
                    format!("{root}0")
                ],
                |row| {
                    crate::work_counts::count(crate::work_counts::Work::StoreRowRead);
                    row.get::<_, String>(0)
                },
            )
            .and_then(Iterator::collect)
            .map_err(|source| self.store().database("searching a stream tree", source))
    }

    /// Every event of a kernel stream after version `after`, verified against
    /// its chain from there.
    fn read_all_after<E: StreamEvent>(
        &self,
        key: &str,
        after: u64,
    ) -> Result<Vec<Recorded<E>>, KernelStoreError> {
        self.read_range(E::KIND, key, after, None)
    }

    /// At most `limit` events of `root`'s stream tree committed after
    /// `after`, in the order they were committed, each checked against the
    /// link before it in its own stream's chain. What it reads is what the
    /// tree committed since `after`, however much the tree already holds.
    fn tree_after<E: StreamEvent>(
        &self,
        root: &str,
        after: u64,
        limit: usize,
    ) -> Result<Vec<TreeEvent<E>>, KernelStoreError> {
        self.note(Reading::Tree(E::KIND, root));
        let connection = self.connection()?;
        let mut statement = connection
            .prepare_cached(
                "SELECT e.key, e.version, e.event_type, e.data, e.chain, e.committed_at, e.sequence,
                        (SELECT p.chain FROM kernel_events p
                         WHERE p.stream = e.stream AND p.key = e.key AND p.version = e.version - 1)
                 FROM kernel_events e
                 WHERE e.stream = ?1 AND e.tree = ?2 AND e.sequence > ?3
                 ORDER BY e.sequence LIMIT ?4",
            )
            .map_err(|source| self.store().database("preparing a stream tree read", source))?;
        let rows = statement
            .query_map(params![E::KIND, root, after as i64, limit as i64], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)? as u64,
                    row.get::<_, String>(2)?,
                    row.get::<_, Vec<u8>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, i64>(6)? as u64,
                    row.get::<_, Option<String>>(7)?,
                ))
            })
            .map_err(|source| self.store().database("reading a stream tree", source))?;
        let mut events = Vec::new();
        for row in rows {
            let (key, version, event_type, data, chain, committed_at, sequence, previous) =
                row.map_err(|source| self.store().database("reading a stream tree", source))?;
            crate::work_counts::count(crate::work_counts::Work::StoreRowRead);
            #[cfg(feature = "probe-fixtures")]
            crate::work_counts::stream_event_read(E::KIND, &key, version);
            let integrity = || KernelStoreError::Integrity {
                kind: E::KIND.to_owned(),
                key: key.clone(),
                version,
            };
            if (version > 1 && previous.is_none())
                || chain_link(previous.as_deref().unwrap_or(""), &event_type, &data) != chain
            {
                return Err(integrity());
            }
            let event: E = serde_json::from_slice(&data).map_err(KernelStoreError::encode)?;
            if event.event_type() != event_type {
                return Err(integrity());
            }
            events.push(TreeEvent {
                key,
                recorded: Recorded {
                    version,
                    sequence,
                    committed_at,
                    event,
                },
            });
        }
        Ok(events)
    }

    /// The last commit in `root`'s stream tree; zero when it holds none.
    fn tree_sequence<E: StreamEvent>(&self, root: &str) -> Result<u64, KernelStoreError> {
        self.note(Reading::Tree(E::KIND, root));
        let sequence = self
            .connection()?
            .cached_row(
                "SELECT COALESCE(MAX(sequence), 0) FROM kernel_events WHERE stream = ?1 AND tree = ?2",
                params![E::KIND, root],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|source| self.store().database("reading a stream tree's last commit", source))?;
        crate::work_counts::count(crate::work_counts::Work::StoreRowRead);
        Ok(sequence as u64)
    }

    /// At most `limit` events of a kernel stream after version `after`.
    fn read_after<E: StreamEvent>(
        &self,
        key: &str,
        after: u64,
        limit: usize,
    ) -> Result<Vec<Recorded<E>>, KernelStoreError> {
        self.read_range(E::KIND, key, after, Some(limit))
    }

    /// Where a listing of one kernel kind's heads back to `at`, a time as
    /// the store writes one, begins: the first commit of any head that
    /// advanced at or after it, read from the heads by when they advanced.
    /// Not every head after that commit advanced since `at`, since a writer
    /// stamps its time before it commits.
    fn moved_since<'a, E: StreamEvent>(
        &self,
        at: &'a str,
    ) -> Result<MovedSince<'a>, KernelStoreError> {
        self.note(Reading::Kind(E::KIND));
        let from = self
            .connection()?
            .cached_row(
                "SELECT MIN(sequence) FROM kernel_keys INDEXED BY kernel_keys_moved
                  WHERE stream = ?1 AND updated_at >= ?2",
                params![E::KIND, at],
                |row| row.get::<_, Option<i64>>(0),
            )
            .map_err(|source| {
                self.store()
                    .database("finding the heads moved since", source)
            })?;
        crate::work_counts::count(crate::work_counts::Work::StoreRowRead);
        Ok(MovedSince {
            at,
            from: from.map(|sequence| sequence as u64),
        })
    }

    /// Stream heads of one kernel kind, its root streams alone when `roots`
    /// says so, their keys holding no `/`: most recently advanced first by the
    /// store's commit order, strictly before the `before` head when one is
    /// given, and only those advanced since a time when `since` gives one,
    /// reading from the first commit of any of them and no row before. Each
    /// page is one range of the heads by commit, however deep the cursor.
    /// Heads advanced in one instant still page once each.
    fn recent_heads<E: StreamEvent>(
        &self,
        before: Option<&Head>,
        limit: usize,
        since: Option<&MovedSince<'_>>,
        roots: bool,
    ) -> Result<Vec<Head>, KernelStoreError> {
        self.note(Reading::Kind(E::KIND));
        let from = match since {
            Some(MovedSince { from: None, .. }) => return Ok(Vec::new()),
            Some(MovedSince {
                from: Some(from), ..
            }) => *from as i64,
            None => 0,
        };
        let connection = self.connection()?;
        let mut statement = connection.prepare_cached(RECENT_HEADS).map_err(|source| {
            self.store()
                .database("preparing a recent head listing", source)
        })?;
        statement
            .query_map(
                params![
                    E::KIND,
                    from,
                    before.map_or(i64::MAX, |head| head.sequence as i64),
                    roots,
                    since.map(|since| since.at),
                    limit.min(1000) as i64,
                ],
                head_row,
            )
            .and_then(Iterator::collect)
            .map_err(|source| self.store().database("listing recent stream heads", source))
    }

    /// Root runs still open, from the partial head index in one snapshot.
    /// A head may be an answer, so the caller must still judge readiness.
    fn open_run_keys(&self) -> Result<Vec<String>, KernelStoreError> {
        Ok(self
            .open_run_heads()?
            .into_iter()
            .map(|head| head.key)
            .collect())
    }

    /// The heads of root runs still open, oldest activity first, from the
    /// partial head index.
    fn open_run_heads(&self) -> Result<Vec<Head>, KernelStoreError> {
        self.note(Reading::Kind(RUN_KIND));
        let connection = self.connection()?;
        let mut statement = connection
            .prepare_cached(OPEN_RUN_HEADS)
            .map_err(|source| self.store().database("preparing open run heads", source))?;
        statement
            .query_map([], head_row)
            .and_then(Iterator::collect)
            .map_err(|source| self.store().database("listing open run heads", source))
    }

    /// The bytes committed under `digest`, verified against it.
    fn blob(&self, digest: &str) -> Result<Vec<u8>, KernelStoreError> {
        self.blob_up_to(digest, i64::MAX)?
            .ok_or_else(|| KernelStoreError::BlobIntegrity {
                digest: digest.to_owned(),
            })
    }

    /// Read and verify a blob only if it fits. SQLite can read a blob's length
    /// without transferring its content. A missing row is still an integrity error.
    fn blob_up_to(&self, digest: &str, limit: i64) -> Result<Option<Vec<u8>>, KernelStoreError> {
        let data = self
            .connection()?
            .cached_row(
                "SELECT CASE WHEN length(data) <= ?2 THEN data END FROM kernel_blobs WHERE digest = ?1",
                params![digest, limit],
                |row| row.get::<_, Option<Vec<u8>>>(0),
            )
            .optional()
            .map_err(|source| self.store().database("reading a blob", source))?;
        crate::work_counts::count(crate::work_counts::Work::StoreRowRead);
        match data {
            Some(None) => Ok(None),
            Some(Some(bytes)) if runx_contracts::sha256_prefixed(&bytes) == digest => {
                Ok(Some(bytes))
            }
            _ => Err(KernelStoreError::BlobIntegrity {
                digest: digest.to_owned(),
            }),
        }
    }

    /// Every receipt the record holds of the run tree the receipt `id`
    /// belongs to, by id with the blob that holds it; none when the record
    /// holds no receipt by that id.
    fn receipts_beside(&self, id: &str) -> Result<Vec<(String, String)>, KernelStoreError> {
        let connection = self.connection()?;
        let tree = connection
            .cached_row(
                "SELECT tree FROM kernel_receipts WHERE receipt_id = ?1",
                params![id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|source| self.store().database("finding a receipt", source))?;
        crate::work_counts::count(crate::work_counts::Work::StoreRowRead);
        // A receipt is indexed by the commit to its run's tree that seals it.
        let Some(tree) = tree else {
            self.note(Reading::Kind(RUN_KIND));
            return Ok(Vec::new());
        };
        self.note(Reading::Tree(RUN_KIND, &tree));
        let mut statement = connection
            .prepare_cached("SELECT receipt_id, digest FROM kernel_receipts WHERE tree = ?1 ORDER BY receipt_id")
            .map_err(|source| self.store().database("listing a run's receipts", source))?;
        let rows = statement
            .query_map(params![tree], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|source| self.store().database("listing a run's receipts", source))?;
        let mut receipts = Vec::new();
        for row in rows {
            receipts.push(
                row.map_err(|source| self.store().database("listing a run's receipts", source))?,
            );
            crate::work_counts::count(crate::work_counts::Work::StoreRowRead);
        }
        Ok(receipts)
    }

    /// Retained receipt ids from sealed root runs. Open runs still publish
    /// receipt projections through their normal completion path.
    fn sealed_receipt_ids(&self) -> Result<Vec<String>, KernelStoreError> {
        self.note(Reading::Kind(RUN_KIND));
        let connection = self.connection()?;
        let mut query = connection
            .prepare_cached(
                "SELECT receipt_id FROM kernel_receipts AS receipt
                 JOIN kernel_keys AS head ON head.stream = 'run' AND head.key = receipt.tree
                 WHERE head.event_type = 'sealed' ORDER BY receipt_id",
            )
            .map_err(|source| {
                self.store()
                    .database("preparing sealed receipt inventory", source)
            })?;
        query
            .query_map([], |row| row.get(0))
            .and_then(Iterator::collect)
            .map_err(|source| self.store().database("listing sealed receipts", source))
    }

    fn export_pending(
        &self,
        registration: &str,
        run: &str,
        receipt: &str,
    ) -> Result<bool, KernelStoreError> {
        self.note(Reading::Kind(RUN_KIND));
        self.connection()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM kernel_pending_exports WHERE registration=?1 AND run_id=?2 AND receipt_id=?3)",
            params![registration,run,receipt],|row|row.get(0)
        ).map_err(|source|self.store().database("checking a pending receipt export",source))
    }

    fn pending_exports(&self, registration: &str) -> Result<Vec<String>, KernelStoreError> {
        self.note(Reading::Kind(RUN_KIND));
        let connection = self.connection()?;
        let mut query = connection
            .prepare_cached(
                "SELECT run_id FROM kernel_pending_exports WHERE registration=?1 ORDER BY run_id",
            )
            .map_err(|source| self.store().database("preparing pending exports", source))?;
        query
            .query_map(params![registration], |row| row.get(0))
            .and_then(Iterator::collect)
            .map_err(|source| self.store().database("listing pending exports", source))
    }

    /// A seal may have published only part of its tree. Until the final
    /// acknowledgement, retirement must leave the entire tree intact.
    fn pending_receipt_copy(&self, id: &str) -> Result<bool, KernelStoreError> {
        self.note(Reading::Kind(RUN_KIND));
        self.connection()?
            .cached_row(
                "SELECT EXISTS(SELECT 1 FROM kernel_receipts AS copy
                JOIN kernel_receipts AS root ON copy.tree = root.tree
                JOIN kernel_pending_exports AS pending ON pending.receipt_id = root.receipt_id
                WHERE copy.receipt_id = ?1)",
                params![id],
                |row| row.get(0),
            )
            .map_err(|source| self.store().database("checking receipt retention", source))
    }

    fn sealed_receipt_blob(&self, id: &str) -> Result<Option<String>, KernelStoreError> {
        self.note(Reading::Kind(RUN_KIND));
        self.connection()?
            .cached_row(
                "SELECT digest FROM kernel_receipts AS receipt
                 JOIN kernel_keys AS head ON head.stream = 'run' AND head.key = receipt.tree
                 WHERE receipt_id = ?1 AND head.event_type = 'sealed'",
                params![id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|source| self.store().database("finding a sealed receipt", source))
    }

    /// A blob decoded as JSON.
    fn blob_json<T: DeserializeOwned>(&self, digest: &str) -> Result<T, KernelStoreError> {
        serde_json::from_slice(&self.blob(digest)?).map_err(KernelStoreError::encode)
    }

    fn read_kind<E: StreamEvent>(
        &self,
        kind: &str,
        key: &str,
    ) -> Result<Vec<Recorded<E>>, KernelStoreError> {
        self.read_range(kind, key, 0, None)
    }

    /// The events of a stream after version `after`, at most `limit`, each
    /// checked against the chain from the event at `after`, or from the
    /// stream's start. A ranged read trusts its anchor's stored link, as
    /// `latest` trusts its head's; reading from the start audits the chain.
    fn read_range<E: StreamEvent>(
        &self,
        kind: &str,
        key: &str,
        after: u64,
        limit: Option<usize>,
    ) -> Result<Vec<Recorded<E>>, KernelStoreError> {
        self.read_rows(kind, key, after, limit)?
            .into_iter()
            .map(|row| {
                let event: E =
                    serde_json::from_slice(&row.data).map_err(KernelStoreError::encode)?;
                if event.event_type() != row.event_type {
                    return Err(KernelStoreError::Integrity {
                        kind: kind.to_owned(),
                        key: key.to_owned(),
                        version: row.version,
                    });
                }
                Ok(Recorded {
                    version: row.version,
                    sequence: row.sequence,
                    committed_at: row.committed_at,
                    event,
                })
            })
            .collect()
    }

    /// At most `limit` events of any stream after version `after`, each
    /// checked against its stream's chain, as stored.
    fn read_rows(
        &self,
        kind: &str,
        key: &str,
        after: u64,
        limit: Option<usize>,
    ) -> Result<Vec<StoredRow>, KernelStoreError> {
        self.note(Reading::Tree(kind, tree_of(key)));
        let connection = self.connection()?;
        let mut statement = connection
            .prepare_cached(
                "SELECT version, event_type, data, chain, committed_at, sequence FROM kernel_events
                 WHERE stream = ?1 AND key = ?2 AND version >= ?3 ORDER BY version LIMIT ?4",
            )
            .map_err(|source| self.store().database("preparing a stream read", source))?;
        let anchored = after > 0;
        // SQLite reads a negative limit as none; an anchored read also
        // returns its anchor.
        let limit = limit.map_or(-1, |limit| (limit + usize::from(anchored)) as i64);
        let rows = statement
            .query_map(params![kind, key, after.max(1) as i64, limit], |row| {
                Ok((
                    row.get::<_, i64>(0)? as u64,
                    row.get::<_, String>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, i64>(5)? as u64,
                ))
            })
            .map_err(|source| self.store().database("reading a stream", source))?;
        let integrity = |version| KernelStoreError::Integrity {
            kind: kind.to_owned(),
            key: key.to_owned(),
            version,
        };
        let mut chain = String::new();
        let mut expected = after.max(1);
        let mut events = Vec::new();
        for row in rows {
            let (version, event_type, data, stored_chain, committed_at, sequence) =
                row.map_err(|source| self.store().database("reading a stream", source))?;
            crate::work_counts::count(crate::work_counts::Work::StoreRowRead);
            if version != expected {
                return Err(integrity(version));
            }
            expected += 1;
            // The anchor of a ranged read is checked, never read again.
            if !(anchored && version == after) {
                #[cfg(feature = "probe-fixtures")]
                crate::work_counts::stream_event_read(kind, key, version);
                if chain_link(&chain, &event_type, &data) != stored_chain {
                    return Err(integrity(version));
                }
                events.push(StoredRow {
                    version,
                    event_type,
                    data,
                    committed_at,
                    sequence,
                });
            }
            chain = stored_chain;
        }
        if anchored && expected == after {
            return Err(integrity(after));
        }
        Ok(events)
    }

    fn latest_kind<E: StreamEvent>(
        &self,
        kind: &str,
        key: &str,
    ) -> Result<Option<Recorded<E>>, KernelStoreError> {
        self.note(Reading::Tree(kind, tree_of(key)));
        let connection = self.connection()?;
        latest_kind_on(&connection, self.store().path(), kind, key)
    }

    /// Each tree committed to after position `after` through `through`, by
    /// its stream kind and its root, once, with the first position that
    /// touched it: what a store's models are told moved, whichever process
    /// committed.
    ///
    /// # Errors
    ///
    /// Returns why the store couldn't be read.
    fn moved_trees(
        &self,
        after: u64,
        through: u64,
    ) -> Result<Vec<(String, String, u64)>, KernelStoreError> {
        let connection = self.connection()?;
        let mut statement = connection
            .prepare_cached(
                "SELECT stream, tree, MIN(sequence) FROM kernel_events
                 WHERE sequence > ?1 AND sequence <= ?2 GROUP BY stream, tree",
            )
            .map_err(|source| self.store().database("preparing what moved", source))?;
        statement
            .query_map(params![after as i64, through as i64], |row| {
                crate::work_counts::count(crate::work_counts::Work::StoreRowRead);
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    u64::try_from(row.get::<_, i64>(2)?).unwrap_or(0),
                ))
            })
            .and_then(Iterator::collect)
            .map_err(|source| self.store().database("reading what moved", source))
    }

    fn version_of(&self, kind: &str, key: &str) -> Result<u64, KernelStoreError> {
        self.note(Reading::Tree(kind, tree_of(key)));
        self.connection()?
            .cached_row(
                "SELECT version FROM kernel_keys WHERE stream = ?1 AND key = ?2",
                params![kind, key],
                |row| {
                    crate::work_counts::count(crate::work_counts::Work::StoreRowRead);
                    row.get::<_, i64>(0)
                },
            )
            .optional()
            .map(|version| version.map_or(0, |version| version as u64))
            .map_err(|source| self.store().database("reading a stream version", source))
    }

    /// At most `limit` keys of the streams of `kind`, those whose key's last
    /// segment is `last` alone when it's given, in key order after `after`:
    /// which streams there are, read without their heads.
    fn keys_of(
        &self,
        kind: &str,
        last: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<String>, KernelStoreError> {
        self.note(Reading::Keys(kind, last));
        let connection = self.connection()?;
        let mut statement = connection
            .prepare_cached(
                "SELECT key FROM kernel_keys WHERE stream = ?1 AND key > ?2
                 AND (?4 IS NULL OR substr(key, -length(?4) - 1) = '/' || ?4)
                 ORDER BY key LIMIT ?3",
            )
            .map_err(|source| self.store().database("preparing a key listing", source))?;
        statement
            .query_map(
                params![kind, after.unwrap_or(""), limit.min(1000) as i64, last],
                |row| {
                    crate::work_counts::count(crate::work_counts::Work::StoreRowRead);
                    row.get(0)
                },
            )
            .and_then(Iterator::collect)
            .map_err(|source| self.store().database("listing stream keys", source))
    }

    fn heads_of(
        &self,
        kind: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Head>, KernelStoreError> {
        self.note(Reading::Kind(kind));
        let connection = self.connection()?;
        let mut statement = connection
            .prepare_cached(
                "SELECT key, version, event_type, updated_at, sequence FROM kernel_keys
                 WHERE stream = ?1 AND key > ?2 ORDER BY key LIMIT ?3",
            )
            .map_err(|source| self.store().database("preparing a head listing", source))?;
        statement
            .query_map(
                params![kind, after.unwrap_or(""), limit.min(1000) as i64],
                head_row,
            )
            .and_then(Iterator::collect)
            .map_err(|source| self.store().database("listing stream heads", source))
    }
}

impl Source for KernelStore {
    fn store(&self) -> &KernelStore {
        self
    }

    fn connection(&self) -> Result<Reader<'_>, KernelStoreError> {
        let (readers, connection) = self.lease()?;
        Ok(Reader::lent(readers, connection))
    }
}

impl Source for Arc<KernelStore> {
    fn store(&self) -> &KernelStore {
        self
    }

    fn connection(&self) -> Result<Reader<'_>, KernelStoreError> {
        Source::connection(&**self)
    }
}

/// The store's position as `connection` reads it.
/// A query of one row, its statement prepared once on its connection and
/// kept there, so a read parses and plans no SQL it has run before.
trait CachedRow {
    fn cached_row<T>(
        &self,
        sql: &str,
        params: impl rusqlite::Params,
        row: impl FnOnce(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T>;
}

impl CachedRow for Connection {
    fn cached_row<T>(
        &self,
        sql: &str,
        params: impl rusqlite::Params,
        row: impl FnOnce(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        self.prepare_cached(sql)?.query_row(params, row)
    }
}

fn position_on(connection: &Connection, store: &KernelStore) -> Result<u64, KernelStoreError> {
    connection
        .cached_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM kernel_events",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map(|sequence| u64::try_from(sequence).unwrap_or(0))
        .map_err(|source| store.database("reading the store's position", source))
}

/// One moment of a store's history, as a reader reads it
/// ([`KernelStore::read`]): every read through it reads in one read
/// transaction, at the store's position as it began, whatever commits
/// meanwhile. It holds one of the store's readers until it ends, so whoever
/// reads through it never waits on another thread's read, and shares the
/// models the store keeps, if it keeps them ([`Read::model`]).
pub struct Read<'a> {
    store: &'a Arc<KernelStore>,
    connection: Option<Connection>,
    /// Its position, once its transaction began and read it.
    at: Option<u64>,
    models: Option<&'a super::models::Models>,
    /// The first instant to come at which what a view read through it shows
    /// changes with nothing else moving.
    deadline: std::cell::Cell<Option<std::time::SystemTime>>,
}

impl<'a> Read<'a> {
    /// A moment of `store`, with `models` brought to it: those it keeps, or
    /// none.
    pub(super) fn begin(
        store: &'a Arc<KernelStore>,
        models: Option<&'a super::models::Models>,
    ) -> Result<Self, KernelStoreError> {
        let (_, connection) = store.lease()?;
        // Held before its transaction begins, so a connection that can't
        // begin one is closed as the read drops.
        let mut read = Self {
            store,
            connection: Some(connection),
            at: None,
            models: None,
            deadline: std::cell::Cell::new(None),
        };
        let connection = read.held();
        connection
            .execute_batch("BEGIN DEFERRED")
            .map_err(|source| store.database("beginning a read", source))?;
        // The transaction's first read fixes the moment it reads.
        crate::work_counts::count(crate::work_counts::Work::StoreRead);
        let at = position_on(connection, store)?;
        read.at = Some(at);
        reads::began(&store.path);
        if let Some(models) = models {
            models.begin_read(at, |after| read.moved_trees(after, at))?;
            read.models = Some(models);
        }
        Ok(read)
    }

    /// The models its store keeps, if it keeps them.
    pub(crate) const fn models(&self) -> Option<&'a super::models::Models> {
        self.models
    }

    /// The connection it reads on.
    pub(crate) fn held(&self) -> &Connection {
        self.connection
            .as_ref()
            .unwrap_or_else(|| unreachable!("a read holds its connection until it ends"))
    }

    /// The store's position it reads at.
    #[must_use]
    pub fn at(&self) -> u64 {
        self.at.unwrap_or_default()
    }

    /// The store it reads.
    #[must_use]
    pub fn store(&self) -> &Arc<KernelStore> {
        self.store
    }

    /// What a view read through it shows changes at `at`, on runx's clock,
    /// with nothing else moving: one that's come changes nothing more.
    pub fn observe_deadline(&self, at: std::time::SystemTime) {
        if at <= crate::time::now() {
            return;
        }
        let earliest = self.deadline.get().map_or(at, |deadline| deadline.min(at));
        self.deadline.set(Some(earliest));
    }

    /// The first instant to come at which what a view read through it shows
    /// changes with nothing else moving.
    #[must_use]
    pub fn deadline(&self) -> Option<std::time::SystemTime> {
        self.deadline.get()
    }
}

impl Source for Read<'_> {
    fn store(&self) -> &KernelStore {
        self.store
    }

    fn connection(&self) -> Result<Reader<'_>, KernelStoreError> {
        Ok(Reader::pinned(self.held()))
    }
}

impl Drop for Read<'_> {
    /// Its transaction ends and its connection goes back to the readers, and
    /// the models it read with no longer keep a version for its moment.
    fn drop(&mut self) {
        if let (Some(models), Some(at)) = (self.models, self.at) {
            models.end_read(at);
        }
        let Some(connection) = self.connection.take() else {
            return;
        };
        // A connection that can't end its transaction is closed; a read
        // that needs one opens another.
        if connection.execute_batch("COMMIT").is_ok() {
            self.store.readers.give_back(connection);
        }
    }
}

impl KernelStore {
    /// Run `read` at one moment of this store, with the models it keeps, if
    /// it keeps them ([`KernelStore::keep_models`]).
    ///
    /// # Errors
    ///
    /// Returns why the read couldn't begin, or what `read` returned.
    pub fn read<T, E: From<KernelStoreError>>(
        self: &Arc<Self>,
        read: impl FnOnce(&Read<'_>) -> Result<T, E>,
    ) -> Result<T, E> {
        let moment = Read::begin(self, self.models.get())?;
        read(&moment)
    }
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for super::KernelStore {}
    impl Sealed for std::sync::Arc<super::KernelStore> {}
    impl Sealed for super::Read<'_> {}
}

/// Where a read of a store reads: its latest, as a writer reads what it
/// appends after; or one moment, a [`Read`]. A host's own streams are read
/// through it ([`crate::HostStreams`]); what it reads of the kernel's is
/// read through its owners.
pub trait At: sealed::Sealed {
    #[doc(hidden)]
    fn moment(&self) -> Moment<'_>;
}

/// What a read through an [`At`] reads on.
#[doc(hidden)]
pub enum Moment<'a> {
    Latest(&'a KernelStore),
    Pinned {
        store: &'a KernelStore,
        connection: &'a Connection,
        at: u64,
    },
}

impl Moment<'_> {
    /// The store's position it reads at: the latest's, or its moment's.
    pub(crate) fn position(&self) -> Result<u64, KernelStoreError> {
        match self {
            Self::Latest(store) => store.position(),
            Self::Pinned { at, .. } => Ok(*at),
        }
    }
}

impl At for KernelStore {
    fn moment(&self) -> Moment<'_> {
        Moment::Latest(self)
    }
}

impl At for Arc<KernelStore> {
    fn moment(&self) -> Moment<'_> {
        Moment::Latest(self)
    }
}

impl At for Read<'_> {
    fn moment(&self) -> Moment<'_> {
        Moment::Pinned {
            store: self.store,
            connection: self.held(),
            at: self.at(),
        }
    }
}

impl Source for Moment<'_> {
    fn store(&self) -> &KernelStore {
        match self {
            Self::Latest(store) | Self::Pinned { store, .. } => store,
        }
    }

    fn connection(&self) -> Result<Reader<'_>, KernelStoreError> {
        match self {
            Self::Latest(store) => Source::connection(*store),
            Self::Pinned { connection, .. } => Ok(Reader::pinned(connection)),
        }
    }
}

fn head_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Head> {
    crate::work_counts::count(crate::work_counts::Work::StoreRowRead);
    Ok(Head {
        key: row.get(0)?,
        version: row.get::<_, i64>(1)? as u64,
        event_type: row.get(2)?,
        updated_at: row.get(3)?,
        sequence: row.get::<_, i64>(4)? as u64,
    })
}

/// The first key past every key that begins with `prefix`: its last char
/// stepped up, or none where no key follows them all.
fn past_prefix(prefix: &str) -> Option<String> {
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        let next = match last {
            '\u{D7FF}' => Some('\u{E000}'),
            last => char::from_u32(u32::from(last) + 1),
        };
        if let Some(next) = next {
            chars.push(next);
            return Some(chars.into_iter().collect());
        }
    }
    None
}

/// The root key of `key`'s stream tree: its key up to the first `/`.
pub(crate) fn tree_of(key: &str) -> &str {
    key.split_once('/').map_or(key, |(root, _)| root)
}

fn latest_kind_on<E: StreamEvent>(
    connection: &Connection,
    path: &Path,
    kind: &str,
    key: &str,
) -> Result<Option<Recorded<E>>, KernelStoreError> {
    let row = connection
        .cached_row(
            "SELECT s.version, s.event_type, s.chain, e.event_type, e.data, e.chain, e.committed_at,
                    (SELECT p.chain FROM kernel_events p
                     WHERE p.stream = s.stream AND p.key = s.key AND p.version = s.version - 1),
                    e.sequence
             FROM kernel_keys s
             LEFT JOIN kernel_events e ON e.stream = s.stream AND e.key = s.key
                  AND e.version = s.version
             WHERE s.stream = ?1 AND s.key = ?2",
            params![kind, key],
            |row| {
                Ok((
                    row.get::<_, i64>(0)? as u64,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<Vec<u8>>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<i64>>(8)?,
                ))
            },
        )
        .optional()
        .map_err(|source| KernelStoreError::Database {
            path: path.to_path_buf(),
            operation: "reading the latest event",
            source,
        })?;
    let Some((
        version,
        event_type,
        head_chain,
        stored_type,
        data,
        event_chain,
        committed_at,
        previous,
        sequence,
    )) = row
    else {
        return Ok(None);
    };
    crate::work_counts::count(crate::work_counts::Work::StoreRowRead);
    #[cfg(feature = "probe-fixtures")]
    crate::work_counts::stream_event_read(kind, key, version);
    let invalid = || KernelStoreError::Integrity {
        kind: kind.to_owned(),
        key: key.to_owned(),
        version,
    };
    let (Some(data), Some(event_chain), Some(committed_at), Some(sequence)) =
        (data, event_chain, committed_at, sequence)
    else {
        return Err(invalid());
    };
    if version > 1 && previous.is_none() {
        return Err(invalid());
    }
    if stored_type.as_deref() != Some(event_type.as_str())
        || event_chain != head_chain
        || chain_link(previous.as_deref().unwrap_or(""), &event_type, &data) != head_chain
    {
        return Err(invalid());
    }
    let event: E = serde_json::from_slice(&data).map_err(KernelStoreError::encode)?;
    if event.event_type() != event_type {
        return Err(invalid());
    }
    Ok(Some(Recorded {
        version,
        sequence: sequence as u64,
        committed_at,
        event,
    }))
}

/// Check only the committed heads of the given root runs. The browser
/// executor may outlive the driver and needs neither a writer nor run data.
pub(crate) fn sealed_root_keys(
    path: &Path,
    roots: &[&str],
) -> Result<Vec<String>, KernelStoreError> {
    let database = |source| KernelStoreError::Database {
        path: path.to_path_buf(),
        operation: "reading browser run heads",
        source,
    };
    let connection = schema::open_reader(path).map_err(database)?;
    crate::work_counts::count(crate::work_counts::Work::StoreRead);
    let mut statement = connection.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM kernel_keys WHERE stream = 'run' AND key = ?1 AND event_type = 'sealed')",
    ).map_err(database)?;
    let mut sealed = Vec::new();
    for root in roots {
        if statement
            .query_row([root], |row| row.get(0))
            .map_err(database)?
        {
            sealed.push((*root).to_owned());
        }
    }
    Ok(sealed)
}

/// `sha256(previous || 0 || type || 0 || data)`, hex.
fn chain_link(previous: &str, event_type: &str, data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(previous.as_bytes());
    hasher.update([0]);
    hasher.update(event_type.as_bytes());
    hasher.update([0]);
    hasher.update(data);
    runx_contracts::hex_lower(&hasher.finalize())
}

#[cfg(test)]
mod tests;
