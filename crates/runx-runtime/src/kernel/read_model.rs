//! History held for readers (the workspace model's read models): what the
//! kernel store's history means to a reader, worked out once and kept, then
//! worked out again only where it moved.
//!
//! A [`Reducer`] works one model out of a store's history, by key: a run's
//! tree, a loop. Each model is kept with the position it stands at, and with
//! what working it out read, as the store recorded each read ([`Watch`]). A
//! pull gives the model at the moment a [`Read`] reads. It reads what moved
//! in the store since the model's family last looked, once for the whole
//! family, and works a model out again only when a commit moved something it
//! read, from where it stood, through a [`Fold`], which reads the store at
//! that moment and nothing else. A model is published only forward, watched
//! before any other reader can take it, and one reader at a time works a key
//! out. A reader whose moment stands before the model kept works its own
//! out, unpublished. A family holds as many models as its bound, the least
//! recently pulled let go first, so a model let go is worked out whole on its
//! next pull. Every fold runs in a read, which holds one of the store's
//! readers, so no more models are worked out at once than the store has
//! readers.
//!
//! What a view read is its [`Reading`]: each store at the moment it read it,
//! what each read depended on, a model's among it, and what it read that no
//! commit moves, so whoever shows a view knows what moves it. Liveness, the
//! clock and files are never in a model: whoever shows them reads them as
//! they show them.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use super::store::{KernelStore, KernelStoreError, MovedStream, Read, Reader, Source};

/// What a read of a store depended on, as the store records it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Watch {
    /// One stream of a kind.
    Stream { kind: String, key: String },
    /// A stream tree: a root and every stream below it.
    Tree { kind: String, root: String },
    /// Every stream of a kind, as a listing reads them.
    Kind { kind: String },
    /// The root streams of a kind, their keys holding no `/`, as a listing of
    /// roots reads them.
    Roots { kind: String },
    /// Which streams of a kind there are, as a listing of their keys reads
    /// them, those whose key's last segment is `last` alone when it's given:
    /// moved only by a stream that begins.
    Keys { kind: String, last: Option<String> },
}

impl Watch {
    /// Each watch a commit to `moved` moves.
    fn moved(moved: &MovedStream) -> Vec<Self> {
        let kind = || moved.stream.clone();
        let mut watches = vec![
            Self::Stream {
                kind: kind(),
                key: moved.key.clone(),
            },
            Self::Tree {
                kind: kind(),
                root: moved.tree.clone(),
            },
            Self::Kind { kind: kind() },
        ];
        if !moved.key.contains('/') {
            watches.push(Self::Roots { kind: kind() });
        }
        if moved.began {
            watches.push(Self::Keys {
                kind: kind(),
                last: None,
            });
            watches.push(Self::Keys {
                kind: kind(),
                last: Some(last_segment(&moved.key).to_owned()),
            });
        }
        watches
    }

    /// Whether a commit to `moved` moves what this watches.
    #[must_use]
    pub fn moved_by(&self, moved: &MovedStream) -> bool {
        match self {
            Self::Stream { kind, key } => moved.stream == *kind && moved.key == *key,
            Self::Tree { kind, root } => moved.stream == *kind && moved.tree == *root,
            Self::Kind { kind } => moved.stream == *kind,
            Self::Roots { kind } => moved.stream == *kind && !moved.key.contains('/'),
            Self::Keys { kind, last } => {
                moved.stream == *kind
                    && moved.began
                    && last
                        .as_deref()
                        .is_none_or(|last| last_segment(&moved.key) == last)
            }
        }
    }
}

/// The last `/`-separated segment of a stream's key.
fn last_segment(key: &str) -> &str {
    key.rsplit('/').next().unwrap_or(key)
}

/// What a reader read of each store, by the store's path; what it read that
/// no commit moves, as it read it; and whether it read anything neither
/// says, which only reading it again tells.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReadSet {
    stores: HashMap<PathBuf, StoreRead>,
    observed: HashMap<PathBuf, Observed>,
    /// The first instant to come, on runx's clock, at which what it shows
    /// changes with nothing else moving: a loop's next wake, a mark that
    /// comes due.
    deadline: Option<std::time::SystemTime>,
    polled: bool,
    /// Whether it read something live, which moves as it's read and which
    /// nothing tells of: what it shows is never held.
    live: bool,
}

/// What a reader read of one store: the opening it read, the position it
/// read it at, and what each of its reads depended on ([`Watch`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreRead {
    opening: u64,
    /// The position every read of it read at: none once one read outside a
    /// snapshot, at another position than the rest, or in another opening,
    /// when no one position says what it read.
    at: Option<u64>,
    watches: HashSet<Watch>,
}

impl StoreRead {
    fn merge(&mut self, other: Self) {
        if self.opening != other.opening || self.at != other.at {
            self.at = None;
        }
        self.watches.extend(other.watches);
    }

    /// The opening of the store it read, apart from every other in the
    /// process.
    #[must_use]
    pub const fn opening(&self) -> u64 {
        self.opening
    }

    /// The position it read the store at, when one position says it.
    #[must_use]
    pub const fn at(&self) -> Option<u64> {
        self.at
    }

    /// Whether a commit to any of `moved` after where it read moves what it
    /// read.
    #[must_use]
    pub fn moved_by<'a>(&self, moved: impl IntoIterator<Item = &'a MovedStream>) -> bool {
        moved.into_iter().any(|moved| {
            self.at.is_none_or(|at| moved.sequence > at)
                && self.watches.iter().any(|watch| watch.moved_by(moved))
        })
    }

    /// Whether working it out depended on `watch`.
    #[must_use]
    pub fn watched(&self, watch: &Watch) -> bool {
        self.watches.contains(watch)
    }
}

/// Something a reader read that no commit moves, as it read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Observed {
    /// A file or a directory, by its stamp: none while there's none.
    File(Option<FileStamp>),
    /// Whether a process held a lock file.
    Lock(bool),
}

/// What says a file changed: its size and when it was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
}

/// The stamp of the file or directory at `path`, none when there's none.
#[must_use]
pub(crate) fn file_stamp(path: &Path) -> Option<FileStamp> {
    let metadata = std::fs::metadata(path).ok()?;
    Some(FileStamp {
        len: metadata.len(),
        modified: metadata.modified().ok(),
    })
}

/// Whether a process holds the lock file at `path` now: one that isn't
/// there is held by none.
///
/// # Errors
///
/// Returns why the file couldn't be opened or tried.
pub(crate) fn lock_held(path: &Path) -> std::io::Result<bool> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(std::fs::TryLockError::WouldBlock) => Ok(true),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}

impl ReadSet {
    fn add(&mut self, store: &Path, read: StoreRead) {
        match self.stores.get_mut(store) {
            Some(held) => held.merge(read),
            None => {
                self.stores.insert(store.to_path_buf(), read);
            }
        }
    }

    /// Whether everything it read that no commit moves still reads as it
    /// read, and its deadline hasn't come.
    #[must_use]
    pub fn observations_stand(&self) -> bool {
        self.deadline
            .is_none_or(|deadline| crate::time::now() < deadline)
            && self.observed.iter().all(|(path, observed)| match observed {
                Observed::File(stamp) => file_stamp(path) == *stamp,
                Observed::Lock(held) => lock_held(path).ok() == Some(*held),
            })
    }

    /// Whether it read something only reading it again tells of.
    #[must_use]
    pub const fn polled(&self) -> bool {
        self.polled
    }

    /// Whether it read something live, which is never held.
    #[must_use]
    pub const fn live(&self) -> bool {
        self.live
    }

    /// The first instant to come at which what it shows changes with
    /// nothing else moving.
    #[must_use]
    pub const fn deadline(&self) -> Option<std::time::SystemTime> {
        self.deadline
    }

    /// Whether it read anything no commit moves that asking again tells of:
    /// a file, a lock, or the clock.
    #[must_use]
    pub fn observes(&self) -> bool {
        !self.observed.is_empty() || self.deadline.is_some()
    }

    /// What it read of each store, by the store's path.
    pub fn stores(&self) -> impl Iterator<Item = (&Path, &StoreRead)> {
        self.stores
            .iter()
            .map(|(path, read)| (path.as_path(), read))
    }

    /// What it read of the store at `store`.
    #[must_use]
    pub fn read_of(&self, store: &Path) -> Option<&StoreRead> {
        self.stores.get(store)
    }

    /// What it read of the store at `store` stands at `now`: nothing it
    /// read there moved since it read it.
    #[cfg(feature = "mcp")]
    pub(crate) fn stands_at(&mut self, store: &Path, now: u64) {
        if let Some(read) = self.stores.get_mut(store) {
            read.at = Some(now);
        }
    }
}

/// What one view read, as it reads it: each store it read, at the one
/// moment it read it ([`Read`]), with what each read depended on; and what
/// it read that no commit moves. Whoever shows the view keeps it with what
/// the view showed, and knows from it what moves the view. A reading reads
/// one store at a time; one store read twice is read at two moments, and
/// what's shown of it then can't be said to stand at one.
#[derive(Default)]
pub struct Reading {
    read: RefCell<ReadSet>,
    /// Whether one of its reads of a store is open.
    open: Cell<bool>,
}

impl Reading {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Run `read` at one moment of `store`, for this reading.
    ///
    /// # Errors
    ///
    /// Returns why the read couldn't begin, or what `read` returned.
    pub fn read<T, E: From<KernelStoreError>>(
        &self,
        store: &Arc<KernelStore>,
        read: impl FnOnce(&Read<'_>) -> Result<T, E>,
    ) -> Result<T, E> {
        /// Closes the reading's open read however `read` ends.
        struct Open<'a>(&'a Cell<bool>);
        impl Drop for Open<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        debug_assert!(
            !self.open.get(),
            "a reading reads one store at a time: two threads each holding one store's reader and waiting on the other's would wait on each other"
        );
        self.open.set(true);
        let _open = Open(&self.open);
        let moment = Read::begin(store, Some(self))?;
        read(&moment)
    }

    /// What a read of `store` at `at` depended on.
    pub(crate) fn record(&self, store: &KernelStore, at: u64, watches: HashSet<Watch>) {
        self.read.borrow_mut().add(
            store.path(),
            StoreRead {
                opening: store.id(),
                at: Some(at),
                watches,
            },
        );
    }

    /// It read the file or directory at `path`, as it is now.
    pub fn observe_file(&self, path: &Path) {
        self.read
            .borrow_mut()
            .observed
            .entry(path.to_path_buf())
            .or_insert_with(|| Observed::File(file_stamp(path)));
    }

    /// It found the lock file at `path` held, or not.
    pub(crate) fn observe_lock(&self, path: &Path, held: bool) {
        self.read
            .borrow_mut()
            .observed
            .entry(path.to_path_buf())
            .or_insert(Observed::Lock(held));
    }

    /// What it shows changes at `at`, on runx's clock, with nothing else
    /// moving: one that's come changes nothing more.
    pub fn observe_deadline(&self, at: std::time::SystemTime) {
        if at <= crate::time::now() {
            return;
        }
        let mut read = self.read.borrow_mut();
        read.deadline = earliest(read.deadline, Some(at));
    }

    /// It read something no commit moves and no observation says, which
    /// only reading it again tells.
    pub fn polled(&self) {
        self.read.borrow_mut().polled = true;
    }

    /// It read something live, which moves as it's read and which nothing
    /// tells of: what it shows is read again each time it's shown.
    pub fn live(&self) {
        self.read.borrow_mut().live = true;
    }

    /// What it read.
    #[must_use]
    pub fn finish(self) -> ReadSet {
        self.read.into_inner()
    }
}

fn earliest(
    left: Option<std::time::SystemTime>,
    right: Option<std::time::SystemTime>,
) -> Option<std::time::SystemTime> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (left, right) => left.or(right),
    }
}

/// A model being worked out at one moment of its store ([`Read`]): what it
/// reads is the store at that moment, and each read is the model's own
/// watch. It has no way to read a file, a lock or the clock: a model holds
/// only what commits move.
pub struct Fold<'a> {
    read: &'a Read<'a>,
    depended: RefCell<HashSet<Watch>>,
}

impl<'a> Fold<'a> {
    fn at(read: &'a Read<'a>) -> Self {
        Self {
            read,
            depended: RefCell::default(),
        }
    }

    /// The store's position it works the model out at.
    #[must_use]
    pub fn position(&self) -> u64 {
        self.read.at()
    }
}

impl Source for Fold<'_> {
    fn store(&self) -> &KernelStore {
        Source::store(self.read)
    }

    fn connection(&self) -> Result<Reader<'_>, KernelStoreError> {
        self.read.connection()
    }

    fn depends(&self, watch: impl FnOnce() -> Watch) {
        self.depended.borrow_mut().insert(watch());
    }
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for super::KernelStore {}
    impl Sealed for std::sync::Arc<super::KernelStore> {}
    impl Sealed for super::Read<'_> {}
    impl Sealed for super::Fold<'_> {}
}

/// Where a read of a store reads: its latest, as a writer reads what it
/// appends after; one moment, a [`Read`]; or a model worked out at one, a
/// [`Fold`]. A host's own streams are read through it
/// ([`crate::HostStreams`]); what it reads of the kernel's is read through
/// its owners.
pub trait At: sealed::Sealed {
    #[doc(hidden)]
    fn moment(&self) -> Moment<'_>;
}

/// What a read through an [`At`] reads on, and where what it depended on
/// goes.
#[doc(hidden)]
pub enum Moment<'a> {
    Latest(&'a KernelStore),
    Pinned {
        store: &'a KernelStore,
        connection: &'a rusqlite::Connection,
        at: u64,
        depended: &'a RefCell<HashSet<Watch>>,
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
            store: Source::store(self),
            connection: self.held(),
            at: self.at(),
            depended: self.depended(),
        }
    }
}

impl At for Fold<'_> {
    fn moment(&self) -> Moment<'_> {
        Moment::Pinned {
            store: Source::store(self.read),
            connection: self.read.held(),
            at: self.read.at(),
            depended: &self.depended,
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

    fn depends(&self, watch: impl FnOnce() -> Watch) {
        if let Self::Pinned { depended, .. } = self {
            depended.borrow_mut().insert(watch());
        }
    }
}

/// How one kind of model is worked out of a store's history.
pub trait Reducer {
    /// What names the kind of model, apart from every other reducer's.
    const NAME: &'static str;
    /// What names one model: a run's tree, a loop.
    type Key: Clone + Eq + Hash + Send + Sync + 'static;
    /// What the model holds.
    type Model: Clone + Default + Send + Sync + 'static;
    type Error: From<KernelStoreError>;

    /// Bring `model`, which stood at the store's position `from` (zero when
    /// nothing of it has been worked out), to `to`, the position `fold`
    /// reads at: fold on what it consumes committed since `from`, or work it
    /// out again. It reads only through `fold`.
    ///
    /// # Errors
    ///
    /// Returns why its history couldn't be read.
    fn advance(
        &self,
        fold: &Fold<'_>,
        key: &Self::Key,
        model: &mut Self::Model,
        from: u64,
        to: u64,
    ) -> Result<(), Self::Error>;
}

/// Model `key` of `reducer`, as the store `read` reads holds it at the
/// moment it reads. Up to `held` models of the reducer are kept for the
/// store, and what the model depended on is what `read` depended on.
///
/// # Errors
///
/// Returns why the store or the model's history couldn't be read.
pub fn pull<R: Reducer>(
    reducer: &R,
    read: &Read<'_>,
    key: &R::Key,
    held: usize,
) -> Result<Arc<R::Model>, R::Error> {
    let at = read.at();
    let family = family::<R::Key, R::Model>(R::NAME, Source::store(read).id(), held);
    let slot = family.slot(read, key)?;
    let mut kept = slot.kept.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(stood) = kept.as_ref() {
        // It stands at this moment, or nothing it read moved between.
        if stood.at == at || (stood.at < at && slot.moved.load(Ordering::SeqCst) <= stood.at) {
            read.depends_on(&stood.watches);
            return Ok(Arc::clone(&stood.model));
        }
        // It stands past this moment, and nothing kept says which of what
        // it read moved before it: it's worked out here for this reader
        // alone, and what's kept stays.
        if stood.at > at {
            drop(kept);
            crate::work_counts::count(crate::work_counts::Work::ModelWorkedOutBehind);
            let mut model = R::Model::default();
            let watches = work_out(reducer, read, key, &mut model, 0)?;
            read.depends_on(&watches);
            return Ok(Arc::new(model));
        }
    }
    // Folded on from where it stood, or worked out whole. It's taken while
    // it's worked, so a fold that fails leaves nothing half worked to be
    // read, and the next pull works it out whole.
    let (from, mut model, mut watches) = kept.take().map_or_else(
        || (0, R::Model::default(), HashSet::new()),
        |stood| (stood.at, Arc::unwrap_or_clone(stood.model), stood.watches),
    );
    watches.extend(work_out(reducer, read, key, &mut model, from)?);
    // What it read is watched, and a commit the family looked at past `at`
    // marked, before another reader can take it.
    family.watching(key, &slot, &watches, at);
    read.depends_on(&watches);
    let model = Arc::new(model);
    *kept = Some(Kept {
        model: Arc::clone(&model),
        at,
        watches,
    });
    Ok(model)
}

/// Bring `model` from `from` to where `read` reads by `reducer`, and say
/// what it read.
fn work_out<R: Reducer>(
    reducer: &R,
    read: &Read<'_>,
    key: &R::Key,
    model: &mut R::Model,
    from: u64,
) -> Result<HashSet<Watch>, R::Error> {
    let fold = Fold::at(read);
    reducer.advance(&fold, key, model, from, read.at())?;
    Ok(fold.depended.into_inner())
}

/// Let every model of `store` go: each is worked out whole on its next pull.
pub fn forget(store: &KernelStore) {
    let_go(store.id());
}

/// Let every model of the store opened as `id` go, as it closes.
pub(crate) fn let_go(id: u64) {
    families()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain(|(_, of), _| *of != id);
}

/// A model as it's kept: the position it stands at, and what working it out
/// read of its store.
struct Kept<M> {
    model: Arc<M>,
    at: u64,
    watches: HashSet<Watch>,
}

/// One key's model, and the latest position a commit may have moved what it
/// read at.
struct Slot<M> {
    moved: AtomicU64,
    kept: Mutex<Option<Kept<M>>>,
}

/// A slot, and the turn it was last pulled at.
type Pulled<M> = (Arc<Slot<M>>, u64);

/// Every model of one reducer kept for one store, by key `K`.
struct Family<K, M> {
    held: usize,
    state: Mutex<FamilyState<K, M>>,
}

struct FamilyState<K, M> {
    /// Every commit up to here that moved what a slot read is marked on it.
    through: u64,
    /// Each key's slot, with the turn it was last pulled at.
    slots: HashMap<K, Pulled<M>>,
    /// Which slots read each watch.
    watching: HashMap<Watch, HashSet<K>>,
    /// Each pull's turn, so the least recently pulled is let go first.
    turn: u64,
}

impl<K: Clone + Eq + Hash, M> Family<K, M> {
    /// Key `key`'s slot, made if there's none, once every commit up to where
    /// `read` reads is marked on the slots whose reads it moved.
    fn slot(&self, read: &Read<'_>, key: &K) -> Result<Arc<Slot<M>>, KernelStoreError> {
        let at = read.at();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if at > state.through {
            if !state.slots.is_empty() {
                for moved in read.moved(state.through, at)? {
                    for watch in Watch::moved(&moved) {
                        let Some(keys) = state.watching.get(&watch) else {
                            continue;
                        };
                        for key in keys {
                            if let Some((slot, _)) = state.slots.get(key) {
                                slot.moved.fetch_max(moved.sequence, Ordering::SeqCst);
                            }
                        }
                    }
                }
            }
            state.through = at;
        }
        state.turn += 1;
        let turn = state.turn;
        // A new slot may have moved at any commit the family has looked at.
        let through = state.through;
        let slot = Arc::clone(
            &state
                .slots
                .entry(key.clone())
                .and_modify(|(_, last)| *last = turn)
                .or_insert_with(|| {
                    (
                        Arc::new(Slot {
                            moved: AtomicU64::new(through),
                            kept: Mutex::new(None),
                        }),
                        turn,
                    )
                })
                .0,
        );
        while state.slots.len() > self.held {
            let Some(least) = state
                .slots
                .iter()
                .min_by_key(|(_, (_, last))| *last)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            state.let_go(&least);
        }
        Ok(slot)
    }

    /// Key `key`'s slot read `watches` working its model out at `at`, called
    /// while the slot's model is locked, so no reader takes the model before
    /// it's watched. A commit the family looked at past `at` may have moved a
    /// watch it hadn't read before, and a slot let go is marked by no commit
    /// after, so the slot is marked as moved wherever the family has looked:
    /// every reader holding it reads at or before there.
    fn watching(&self, key: &K, slot: &Arc<Slot<M>>, watches: &HashSet<Watch>, at: u64) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let held = state
            .slots
            .get(key)
            .is_some_and(|(kept, _)| Arc::ptr_eq(kept, slot));
        if held {
            for watch in watches {
                state
                    .watching
                    .entry(watch.clone())
                    .or_default()
                    .insert(key.clone());
            }
        }
        if !held || state.through > at {
            slot.moved.fetch_max(state.through, Ordering::SeqCst);
        }
    }
}

impl<K: Eq + Hash, M> FamilyState<K, M> {
    /// Let key `key`'s slot go: no commit marks it after, and its model is
    /// worked out whole on its next pull.
    fn let_go(&mut self, key: &K) {
        self.slots.remove(key);
        self.watching.retain(|_, keys| {
            keys.remove(key);
            !keys.is_empty()
        });
    }
}

/// Each family, by its reducer's name and the opening of the store it's
/// kept for.
type Families = HashMap<(&'static str, u64), Arc<dyn Any + Send + Sync>>;

fn families() -> &'static Mutex<Families> {
    static FAMILIES: OnceLock<Mutex<Families>> = OnceLock::new();
    FAMILIES.get_or_init(Mutex::default)
}

/// The family of models named `name` for the store opened as `store`, made
/// holding up to `held` if there's none.
fn family<K, M>(name: &'static str, store: u64, held: usize) -> Arc<Family<K, M>>
where
    K: Send + Sync + 'static,
    M: Send + Sync + 'static,
{
    let mut families = families().lock().unwrap_or_else(PoisonError::into_inner);
    let family = families.entry((name, store)).or_insert_with(|| {
        Arc::new(Family::<K, M> {
            held: held.max(1),
            state: Mutex::new(FamilyState {
                through: 0,
                slots: HashMap::new(),
                watching: HashMap::new(),
                turn: 0,
            }),
        })
    });
    Arc::clone(family)
        .downcast::<Family<K, M>>()
        .unwrap_or_else(|_| unreachable!("each reducer names its family apart from every other"))
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Barrier, PoisonError};

    use serde_json::json;

    use super::{Fold, Reading, Reducer, Slot, family, pull};
    use crate::kernel::store::Source as _;
    use crate::kernel::store::{Append, Expected, KernelStore, KernelStoreError};

    type Tested = Result<(), Box<dyn std::error::Error>>;

    const KIND: &str = "host:tests";

    /// Each stream's events, by version, as a model folds them on.
    #[derive(Default)]
    struct Versions {
        /// How many of its folds went on from a model kept.
        folded_on: AtomicU64,
    }

    impl Reducer for Versions {
        const NAME: &'static str = "tests.versions";
        type Key = String;
        type Model = Vec<u64>;
        type Error = KernelStoreError;

        fn advance(
            &self,
            fold: &Fold<'_>,
            key: &String,
            model: &mut Vec<u64>,
            from: u64,
            _to: u64,
        ) -> Result<(), KernelStoreError> {
            if from > 0 {
                self.folded_on.fetch_add(1, Ordering::SeqCst);
            }
            let after = model.last().copied().unwrap_or(0);
            model.extend(
                fold.read_rows(KIND, key, after, None)?
                    .into_iter()
                    .map(|row| row.version),
            );
            Ok(())
        }
    }

    /// Stream `key`'s events by version, each followed by those of the
    /// stream it says to follow: a model that reads a stream first where
    /// its history first names it. While it's armed, its next fold waits at
    /// a gate: it says it's inside, then waits to be let through.
    struct Following {
        armed: AtomicBool,
        inside: Barrier,
        through: Barrier,
    }

    impl Following {
        fn gated() -> Self {
            Self {
                armed: AtomicBool::new(true),
                inside: Barrier::new(2),
                through: Barrier::new(2),
            }
        }
    }

    impl Reducer for Following {
        const NAME: &'static str = "tests.following";
        type Key = String;
        type Model = Vec<(String, u64)>;
        type Error = KernelStoreError;

        fn advance(
            &self,
            fold: &Fold<'_>,
            key: &String,
            model: &mut Vec<(String, u64)>,
            _from: u64,
            _to: u64,
        ) -> Result<(), KernelStoreError> {
            if self.armed.swap(false, Ordering::SeqCst) {
                self.inside.wait();
                self.through.wait();
            }
            model.clear();
            for row in fold.read_rows(KIND, key, 0, None)? {
                model.push((key.clone(), row.version));
                let said: serde_json::Value = serde_json::from_slice(&row.data)
                    .map_err(|error| KernelStoreError::Codec(error.to_string()))?;
                if let Some(followed) = said["follow"].as_str() {
                    model.extend(
                        fold.read_rows(KIND, followed, 0, None)?
                            .into_iter()
                            .map(|row| (followed.to_owned(), row.version)),
                    );
                }
            }
            Ok(())
        }
    }

    /// Commit `said` to stream `key`, which stands at `version`: the writer
    /// alone, never a reader.
    fn commit(
        store: &KernelStore,
        key: &str,
        version: u64,
        said: &serde_json::Value,
    ) -> Result<(), KernelStoreError> {
        let expected = if version == 0 {
            Expected::Absent
        } else {
            Expected::Version(version)
        };
        store.append(vec![Append::host(
            KIND.to_owned(),
            key.to_owned(),
            expected,
            "said".to_owned(),
            said,
        )?])?;
        Ok(())
    }

    fn append(store: &KernelStore, key: &str) -> Result<(), KernelStoreError> {
        let version = store.version_of(KIND, key)?;
        commit(store, key, version, &json!({"n": version + 1}))
    }

    /// Stream `key`'s versions, worked out whole now.
    fn cold(store: &Arc<KernelStore>, key: &str) -> Result<Vec<u64>, KernelStoreError> {
        store.read(|read| {
            let mut cold = Vec::new();
            Versions::default().advance(
                &Fold::at(read),
                &key.to_owned(),
                &mut cold,
                0,
                read.at(),
            )?;
            Ok(cold)
        })
    }

    /// The slot key `key`'s model of `R` is kept in for `store`.
    fn slot_of<R: Reducer>(store: &KernelStore, key: &R::Key) -> Option<Arc<Slot<R::Model>>> {
        let family = family::<R::Key, R::Model>(R::NAME, store.id(), 8);
        let state = family.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.slots.get(key).map(|(slot, _)| Arc::clone(slot))
    }

    /// Whether two pulls of one store can be made at once: a store has a
    /// reader for each thread the machine runs at once, and each pull holds
    /// one, so on one core no two pulls of a store overlap.
    fn pulls_overlap() -> bool {
        std::thread::available_parallelism().is_ok_and(|threads| threads.get() >= 2)
    }

    fn store_reads() -> u64 {
        crate::work_counts::snapshot().store_reads
    }

    /// A snapshot reads the store at one moment: a commit made while it's
    /// held is read after it ends.
    #[test]
    fn a_snapshot_reads_one_moment() -> Tested {
        let root = tempfile::tempdir()?;
        let store = KernelStore::open(root.path())?;
        append(&store, "a")?;
        let other = Arc::clone(&store);
        let (inside, at) = store.read(|read| {
            // Another thread commits while this read is held, with the
            // writer alone, so it never waits on the reader held here.
            std::thread::spawn(move || commit(&other, "a", 1, &json!({"n": 2})))
                .join()
                .map_err(|_| KernelStoreError::Codec("the writer panicked".to_owned()))??;
            Ok::<_, KernelStoreError>((read.version_of(KIND, "a")?, read.at()))
        })?;
        assert_eq!((inside, at), (1, 1));
        assert_eq!(store.version_of(KIND, "a")?, 2);
        assert_eq!(store.position()?, 2);
        Ok(())
    }

    /// A model is worked out again only where a commit moved what it read:
    /// a pull with nothing moved reads the store's position alone, and one
    /// after a commit elsewhere reads what moved besides.
    #[test]
    fn a_model_is_worked_out_again_only_where_it_moved() -> Tested {
        let measured = crate::work_counts::alone(
            concat!(
                module_path!(),
                "::a_model_is_worked_out_again_only_where_it_moved"
            ),
            || -> Result<(Vec<u64>, u64, u64, Vec<u64>), String> {
                let root = tempfile::tempdir().map_err(|e| e.to_string())?;
                let store = KernelStore::open(root.path()).map_err(|e| e.to_string())?;
                let versions = Versions::default();
                let pulled = |key: &str| {
                    store
                        .read(|read| pull(&versions, read, &key.to_owned(), 8))
                        .map_err(|e| e.to_string())
                };
                append(&store, "a").map_err(|e| e.to_string())?;
                let first = pulled("a")?;
                let before = store_reads();
                pulled("a")?;
                let unmoved = store_reads() - before;
                append(&store, "b").map_err(|e| e.to_string())?;
                let before = store_reads();
                pulled("a")?;
                let elsewhere = store_reads() - before;
                append(&store, "a").map_err(|e| e.to_string())?;
                let moved = pulled("a")?;
                Ok(((*first).clone(), unmoved, elsewhere, (*moved).clone()))
            },
        )?;
        assert_eq!(measured.0, vec![1]);
        assert_eq!(measured.1, 1, "the position alone");
        assert_eq!(measured.2, 2, "the position and what moved");
        assert_eq!(measured.3, vec![1, 2]);
        Ok(())
    }

    /// A model folded on at every commit is the model worked out whole.
    /// Every key is held, so each pull after a key's first folds on from
    /// where its model stood.
    #[test]
    fn a_model_folded_on_is_the_model_worked_out_whole() -> Tested {
        let root = tempfile::tempdir()?;
        let store = KernelStore::open(root.path())?;
        let versions = Versions::default();
        for _ in 0..5 {
            for key in ["a", "b", "c"] {
                append(&store, key)?;
                let held = store.read(|read| pull(&versions, read, &key.to_owned(), 8))?;
                assert_eq!(*held, cold(&store, key)?, "{key}");
            }
        }
        assert_eq!(versions.folded_on.load(Ordering::SeqCst), 3 * 4);
        Ok(())
    }

    /// A model let go past its family's bound is worked out whole on its
    /// next pull, and is the model worked out whole.
    #[test]
    fn a_model_let_go_past_its_bound_is_worked_out_whole_again() -> Tested {
        let root = tempfile::tempdir()?;
        let store = KernelStore::open(root.path())?;
        let versions = Versions::default();
        for _ in 0..3 {
            for key in ["a", "b"] {
                append(&store, key)?;
                // Held one at a time, each pull lets the other key's go.
                let held = store.read(|read| pull(&versions, read, &key.to_owned(), 1))?;
                assert_eq!(*held, cold(&store, key)?, "{key}");
            }
        }
        assert_eq!(
            versions.folded_on.load(Ordering::SeqCst),
            0,
            "each model was let go before its next pull"
        );
        Ok(())
    }

    /// A reader that takes a model while another works it out reads a
    /// commit, past the other's snapshot, to a stream the model read for the
    /// first time: the model is watched before the reader can take it. One
    /// let go while it's worked out is marked as moved wherever its family
    /// has looked, since no commit marks it after.
    #[test]
    fn a_model_is_watched_before_another_reader_can_take_it() -> Tested {
        if !pulls_overlap() {
            return Ok(());
        }
        for let_go in [false, true] {
            let root = tempfile::tempdir()?;
            let store = KernelStore::open(root.path())?;
            commit(&store, "a", 0, &json!({"follow": "b"}))?;
            commit(&store, "b", 0, &json!({}))?;
            let following = Following::gated();
            let key = "a".to_owned();
            let (first, second) =
                std::thread::scope(|scope| -> Result<_, Box<dyn std::error::Error>> {
                    // The first reader works the model out at position 2,
                    // reading b for the first time, and waits there.
                    let first = scope.spawn(|| store.read(|read| pull(&following, read, &key, 8)));
                    following.inside.wait();
                    commit(&store, "b", 1, &json!({}))?;
                    let slot = slot_of::<Following>(&store, &key).ok_or("the model's slot")?;
                    // The second reader, at position 3, takes the slot: it's held
                    // by the family, both readers and this test.
                    let second = scope.spawn(|| store.read(|read| pull(&following, read, &key, 8)));
                    while Arc::strong_count(&slot) < 4 {
                        std::thread::yield_now();
                    }
                    if let_go {
                        family::<String, Vec<(String, u64)>>(Following::NAME, store.id(), 8)
                            .state
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .let_go(&key);
                    }
                    following.through.wait();
                    let first = first.join().map_err(|_| "the first reader panicked")??;
                    let second = second.join().map_err(|_| "the second reader panicked")??;
                    Ok(((*first).clone(), (*second).clone()))
                })?;
            let read = |said: &[(&str, u64)]| {
                said.iter()
                    .map(|(key, version)| ((*key).to_owned(), *version))
                    .collect::<Vec<_>>()
            };
            assert_eq!(first, read(&[("a", 1), ("b", 1)]), "let go: {let_go}");
            assert_eq!(
                second,
                read(&[("a", 1), ("b", 1), ("b", 2)]),
                "let go: {let_go}"
            );
        }
        Ok(())
    }

    /// A reader whose snapshot began before another moved the model on
    /// reads the model at its own snapshot, and the model kept stays where
    /// the other moved it.
    #[test]
    fn a_reader_behind_the_model_kept_reads_its_own_moment() -> Tested {
        if !pulls_overlap() {
            return Ok(());
        }
        let root = tempfile::tempdir()?;
        let store = KernelStore::open(root.path())?;
        append(&store, "a")?;
        let versions = Versions::default();
        let key = "a".to_owned();
        let (began, moved_on) = (Barrier::new(2), Barrier::new(2));
        let (behind, ahead) =
            std::thread::scope(|scope| -> Result<_, Box<dyn std::error::Error>> {
                let behind = scope.spawn(|| {
                    store.read(|read| {
                        began.wait();
                        moved_on.wait();
                        pull(&versions, read, &key, 8)
                    })
                });
                began.wait();
                append(&store, "a")?;
                let ahead = store.read(|read| pull(&versions, read, &key, 8))?;
                moved_on.wait();
                let behind = behind.join().map_err(|_| "the reader behind panicked")??;
                Ok(((*behind).clone(), (*ahead).clone()))
            })?;
        assert_eq!(behind, vec![1]);
        assert_eq!(ahead, vec![1, 2]);
        let slot = slot_of::<Versions>(&store, &key).ok_or("the model's slot")?;
        let kept_at = slot
            .kept
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|kept| kept.at);
        assert_eq!(kept_at, Some(2));
        Ok(())
    }

    /// What a pull read is recorded for the read that asked, a kept model's
    /// reads among it.
    #[test]
    fn a_pull_records_what_its_model_read() -> Tested {
        let root = tempfile::tempdir()?;
        let store = KernelStore::open(root.path())?;
        append(&store, "a")?;
        let versions = Versions::default();
        for _ in 0..2 {
            let reading = Reading::new();
            reading.read(&store, |read| pull(&versions, read, &"a".to_owned(), 8))?;
            let read = reading.finish();
            let read = read
                .read_of(store.path())
                .ok_or("what it read of the store")?;
            assert!(read.watched(&super::Watch::Stream {
                kind: KIND.to_owned(),
                key: "a".to_owned(),
            }));
            assert_eq!(read.at(), Some(store.position()?));
        }
        Ok(())
    }

    /// A store set aside and opened again where it was is another: nothing
    /// of the models kept of the one before is read in it.
    #[test]
    fn a_store_opened_again_where_one_was_set_aside_is_another() -> Tested {
        let root = tempfile::tempdir()?;
        let store = KernelStore::open(root.path())?;
        append(&store, "a")?;
        let versions = Versions::default();
        assert_eq!(
            *store.read(|read| pull(&versions, read, &"a".to_owned(), 8))?,
            vec![1]
        );
        let path = store.path().to_path_buf();
        drop(store);
        for suffix in ["", "-wal", "-shm"] {
            let file = std::path::PathBuf::from(format!("{}{suffix}", path.display()));
            if file.exists() {
                std::fs::rename(&file, format!("{}.aside", file.display()))?;
            }
        }
        let again = KernelStore::open(root.path())?;
        assert_eq!(
            *again.read(|read| pull(&versions, read, &"a".to_owned(), 8))?,
            Vec::<u64>::new()
        );
        Ok(())
    }

    /// The test binary, run as another process, commits to the store at
    /// `RUNX_READ_MODEL_APPEND_TO`. Run alone, it does nothing.
    #[test]
    fn another_process_commits() -> Tested {
        if let Some(root) = std::env::var_os("RUNX_READ_MODEL_APPEND_TO") {
            append(&*KernelStore::open(Path::new(&root))?, "a")?;
        }
        Ok(())
    }

    /// A commit another process makes is read by the next pull.
    #[test]
    fn a_pull_reads_what_another_process_committed() -> Tested {
        let root = tempfile::tempdir()?;
        let store = KernelStore::open(root.path())?;
        append(&store, "a")?;
        let versions = Versions::default();
        assert_eq!(
            *store.read(|read| pull(&versions, read, &"a".to_owned(), 8))?,
            vec![1]
        );
        let committed = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "kernel::read_model::tests::another_process_commits",
                "--test-threads=1",
            ])
            .env("RUNX_READ_MODEL_APPEND_TO", root.path())
            .output()?;
        assert!(
            committed.status.success(),
            "{}",
            String::from_utf8_lossy(&committed.stderr)
        );
        assert_eq!(
            *store.read(|read| pull(&versions, read, &"a".to_owned(), 8))?,
            vec![1, 2]
        );
        Ok(())
    }
}
