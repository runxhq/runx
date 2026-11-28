//! History held for readers (the workspace model's read models): what the
//! kernel store's history means to a reader, worked out once and kept, then
//! worked out again only where it moved.
//!
//! A [`Reducer`] works one model out of a store's history, by key: a run's
//! tree, a loop. Each model is kept with the position it stands at, and with
//! what working it out read, as the store recorded each read ([`Watch`]). A
//! pull brings a model to the position of this thread's snapshot of the
//! store. It reads what moved in the store since the model's family last
//! looked, once for the whole family, and works a model out again only when
//! a commit moved something it read, from where it stood. A model is
//! published only forward, one reader at a time works a key out, and a
//! family holds as many models as its bound, the least recently pulled let go
//! first, so a model let go is worked out whole on its next pull.
//!
//! What every read of a store depended on is recorded for the reader that
//! asked ([`recording`]), a model pulled from what's kept among it, so
//! whoever shows a view knows what moves it. Liveness, the clock and files
//! are never in a model: whoever shows them reads them as they show them.

use std::any::Any;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use super::store::{KernelStore, KernelStoreError, MovedStream};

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
    /// them: moved only by a stream that begins.
    Keys { kind: String },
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
            watches.push(Self::Keys { kind: kind() });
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
            Self::Keys { kind } => moved.stream == *kind && moved.began,
        }
    }
}

/// What a reader read of each store, by the store's path; what it read that
/// no commit moves, as it read it; and whether it read anything neither
/// says, which only reading it again tells.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReadSet {
    stores: HashMap<PathBuf, HashSet<Watch>>,
    observed: HashMap<PathBuf, Observed>,
    /// The first instant, on runx's clock, at which what it shows changes
    /// with nothing else moving: a loop's next wake, a mark that comes due.
    deadline: Option<std::time::SystemTime>,
    polled: bool,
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
pub fn file_stamp(path: &Path) -> Option<FileStamp> {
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
pub fn lock_held(path: &Path) -> std::io::Result<bool> {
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
    fn add(&mut self, store: &Path, watch: Watch) {
        self.stores
            .entry(store.to_path_buf())
            .or_default()
            .insert(watch);
    }

    fn extend(&mut self, other: Self) {
        for (store, watches) in other.stores {
            self.stores.entry(store).or_default().extend(watches);
        }
        // What was first read stands for the read.
        for (path, observed) in other.observed {
            self.observed.entry(path).or_insert(observed);
        }
        self.deadline = earliest(self.deadline, other.deadline);
        self.polled |= other.polled;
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

    /// The stores it read, by path.
    pub fn stores(&self) -> impl Iterator<Item = &Path> {
        self.stores.keys().map(PathBuf::as_path)
    }

    /// Whether a commit to any of `moved`, in the store at `store`, moves
    /// what this read.
    #[must_use]
    pub fn moved_by(&self, store: &Path, moved: &[MovedStream]) -> bool {
        self.stores.get(store).is_some_and(|watches| {
            moved
                .iter()
                .any(|moved| watches.iter().any(|watch| watch.moved_by(moved)))
        })
    }
}

thread_local! {
    /// What each read this thread is making has read so far, the innermost
    /// last.
    static RECORDING: RefCell<Vec<ReadSet>> = const { RefCell::new(Vec::new()) };
    /// How many models this thread is working out.
    static FOLDING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Run `read`, and say what it read of every store with what it returned.
/// What it read is read by whatever read this thread was already making.
pub fn recording<T>(read: impl FnOnce() -> T) -> (T, ReadSet) {
    /// Takes its read's set off the thread however `read` ends, and gives
    /// it to the read around it.
    struct Recorded;
    impl Drop for Recorded {
        fn drop(&mut self) {
            let _ = ended();
        }
    }
    fn ended() -> ReadSet {
        RECORDING.with(|recording| {
            let mut recording = recording.borrow_mut();
            let set = recording.pop().unwrap_or_default();
            if let Some(outer) = recording.last_mut() {
                outer.extend(set.clone());
            }
            set
        })
    }
    RECORDING.with(|recording| recording.borrow_mut().push(ReadSet::default()));
    let unwinding = Recorded;
    let value = read();
    std::mem::forget(unwinding);
    (value, ended())
}

/// Record that a read of the store at `store` depended on `watch`, for each
/// read this thread is making.
pub(crate) fn observe(store: &Path, watch: impl FnOnce() -> Watch) {
    RECORDING.with(|recording| {
        if let Some(set) = recording.borrow_mut().last_mut() {
            set.add(store, watch());
        }
    });
}

/// Record that a read read the file or directory at `path`, as it is now.
pub fn observe_file(path: &Path) {
    observing(|set| {
        set.observed
            .entry(path.to_path_buf())
            .or_insert_with(|| Observed::File(file_stamp(path)));
    });
}

/// Record that a read found the lock file at `path` held, or not.
pub fn observe_lock(path: &Path, held: bool) {
    observing(|set| {
        set.observed
            .entry(path.to_path_buf())
            .or_insert(Observed::Lock(held));
    });
}

/// Record that what a read shows changes at `at`, on runx's clock, with
/// nothing else moving.
pub fn observe_deadline(at: std::time::SystemTime) {
    observing(|set| set.deadline = earliest(set.deadline, Some(at)));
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

/// Record that a read read something no commit moves and no observation
/// says, which only reading it again tells.
pub fn polled() {
    observing(|set| set.polled = true);
}

/// Record what a read observed, for each read this thread is making. A
/// model never holds what no commit moves, so nothing is observed while one
/// is worked out.
fn observing(record: impl FnOnce(&mut ReadSet)) {
    debug_assert_eq!(
        FOLDING.with(std::cell::Cell::get),
        0,
        "a model holds only what commits move: whoever shows it reads the rest"
    );
    RECORDING.with(|recording| {
        if let Some(set) = recording.borrow_mut().last_mut() {
            record(set);
        }
    });
}

fn observe_all(store: &Path, watches: &HashSet<Watch>) {
    RECORDING.with(|recording| {
        if let Some(set) = recording.borrow_mut().last_mut() {
            let held = set.stores.entry(store.to_path_buf()).or_default();
            held.extend(watches.iter().cloned());
        }
    });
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
    /// nothing of it has been worked out), to `to`, the position of this
    /// thread's snapshot of `store`: fold on what it consumes committed
    /// since `from`, or work it out again. It reads only through `store`.
    ///
    /// # Errors
    ///
    /// Returns why its history couldn't be read.
    fn advance(
        &self,
        store: &Arc<KernelStore>,
        key: &Self::Key,
        model: &mut Self::Model,
        from: u64,
        to: u64,
    ) -> Result<(), Self::Error>;
}

/// Model `key` of `reducer`, as the store at `store` holds it now: at least
/// at the position of this thread's snapshot of it, or one begun for the
/// pull. Up to `held` models of the reducer are kept for the store.
///
/// # Errors
///
/// Returns why the store or the model's history couldn't be read.
pub fn pull<R: Reducer>(
    reducer: &R,
    store: &Arc<KernelStore>,
    key: &R::Key,
    held: usize,
) -> Result<Arc<R::Model>, R::Error> {
    store.snapshot(|at| {
        let family = family::<R::Key, R::Model>(R::NAME, store.path(), held);
        let slot = family.slot(store, key, at)?;
        let mut kept = slot.kept.lock().unwrap_or_else(PoisonError::into_inner);
        // Nothing it read moved since it stood, or it stands past this
        // snapshot, which it can't be folded back to.
        if let Some(kept) = kept.as_ref()
            && (kept.at >= slot.moved.load(Ordering::SeqCst) || kept.at >= at)
        {
            observe_all(store.path(), &kept.watches);
            return Ok(Arc::clone(&kept.model));
        }
        let (from, mut model, mut watches) = kept.as_ref().map_or_else(
            || (0, R::Model::default(), HashSet::new()),
            |kept| (kept.at, (*kept.model).clone(), kept.watches.clone()),
        );
        FOLDING.with(|folding| folding.set(folding.get() + 1));
        let (advanced, read) = recording(|| reducer.advance(store, key, &mut model, from, at));
        FOLDING.with(|folding| folding.set(folding.get().saturating_sub(1)));
        advanced?;
        if let Some(read) = read.stores.get(store.path()) {
            watches.extend(read.iter().cloned());
        }
        let model = Arc::new(model);
        *kept = Some(Kept {
            model: Arc::clone(&model),
            at,
            watches: watches.clone(),
        });
        drop(kept);
        family.watching(key, &slot, &watches, at);
        observe_all(store.path(), &watches);
        Ok(model)
    })
}

/// Let every model of the store at `store` go: each is worked out whole on
/// its next pull.
pub fn forget(store: &Path) {
    families()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain(|(_, path), _| path != store);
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
    /// Key `key`'s slot, made if there's none, once every commit up to `at`
    /// is marked on the slots whose reads it moved.
    fn slot(
        &self,
        store: &KernelStore,
        key: &K,
        at: u64,
    ) -> Result<Arc<Slot<M>>, KernelStoreError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if at > state.through {
            if !state.slots.is_empty() {
                for moved in store.moved(state.through, at)? {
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
            state.slots.remove(&least);
            state.watching.retain(|_, keys| {
                keys.remove(&least);
                !keys.is_empty()
            });
        }
        Ok(slot)
    }

    /// Key `key`'s slot read `watches` working its model out at `at`. A
    /// commit the family looked at past `at` may have moved a watch it hadn't
    /// read before, so the slot is marked as moved there.
    fn watching(&self, key: &K, slot: &Arc<Slot<M>>, watches: &HashSet<Watch>, at: u64) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let held = state
            .slots
            .get(key)
            .is_some_and(|(kept, _)| Arc::ptr_eq(kept, slot));
        if !held {
            return;
        }
        for watch in watches {
            state
                .watching
                .entry(watch.clone())
                .or_default()
                .insert(key.clone());
        }
        if state.through > at {
            slot.moved.fetch_max(state.through, Ordering::SeqCst);
        }
    }
}

type Families = HashMap<(&'static str, PathBuf), Arc<dyn Any + Send + Sync>>;

fn families() -> &'static Mutex<Families> {
    static FAMILIES: OnceLock<Mutex<Families>> = OnceLock::new();
    FAMILIES.get_or_init(Mutex::default)
}

/// The family of models named `name` for the store at `store`, made
/// holding up to `held` if there's none.
fn family<K, M>(name: &'static str, store: &Path, held: usize) -> Arc<Family<K, M>>
where
    K: Send + Sync + 'static,
    M: Send + Sync + 'static,
{
    let mut families = families().lock().unwrap_or_else(PoisonError::into_inner);
    let family = families
        .entry((name, store.to_path_buf()))
        .or_insert_with(|| {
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
    use std::sync::Arc;

    use super::{Reducer, pull, recording};
    use crate::kernel::store::{Append, Expected, KernelStore, KernelStoreError};

    type Tested = Result<(), Box<dyn std::error::Error>>;

    const KIND: &str = "host:tests";

    /// Each stream's events, by version, as a model folds them on.
    struct Versions;

    impl Reducer for Versions {
        const NAME: &'static str = "tests.versions";
        type Key = String;
        type Model = Vec<u64>;
        type Error = KernelStoreError;

        fn advance(
            &self,
            store: &Arc<KernelStore>,
            key: &String,
            model: &mut Vec<u64>,
            _from: u64,
            _to: u64,
        ) -> Result<(), KernelStoreError> {
            let after = model.last().copied().unwrap_or(0);
            model.extend(
                store
                    .read_rows(KIND, key, after, None)?
                    .into_iter()
                    .map(|row| row.version),
            );
            Ok(())
        }
    }

    fn append(store: &KernelStore, key: &str) -> Result<(), KernelStoreError> {
        let version = store.version_of(KIND, key)?;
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
            &serde_json::json!({"n": version + 1}),
        )?])?;
        Ok(())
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
        let (inside, at) = store.snapshot(|at| {
            // Another thread commits while this one's snapshot is held.
            std::thread::spawn(move || append(&other, "a"))
                .join()
                .map_err(|_| KernelStoreError::Codec("the writer panicked".to_owned()))??;
            Ok::<_, KernelStoreError>((store.version_of(KIND, "a")?, at))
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
                let pulled = |key: &str| {
                    pull(&Versions, &store, &key.to_owned(), 8).map_err(|e| e.to_string())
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
                assert_eq!(*first, vec![1]);
                Ok(((*first).clone(), unmoved, elsewhere, (*moved).clone()))
            },
        )?;
        assert_eq!(measured.0, vec![1]);
        assert_eq!(measured.1, 1, "the position alone");
        assert_eq!(measured.2, 2, "the position and what moved");
        assert_eq!(measured.3, vec![1, 2]);
        Ok(())
    }

    /// A model folded on at every commit is the model worked out whole, and
    /// one let go past the family's bound is worked out whole again.
    #[test]
    fn a_model_folded_on_is_the_model_worked_out_whole() -> Tested {
        let root = tempfile::tempdir()?;
        let store = KernelStore::open(root.path())?;
        for _ in 0..5 {
            for key in ["a", "b", "c"] {
                append(&store, key)?;
                // Held one at a time, each pull lets the last one go.
                let held = pull(&Versions, &store, &key.to_owned(), 1)?;
                let cold = recording(|| {
                    let mut cold = Vec::new();
                    store.snapshot(|at| {
                        Versions.advance(&store, &key.to_owned(), &mut cold, 0, at)
                    })?;
                    Ok::<_, KernelStoreError>(cold)
                })
                .0?;
                assert_eq!(*held, cold, "{key}");
            }
        }
        Ok(())
    }

    /// What a pull read is recorded for the read that asked, a kept model's
    /// reads among it.
    #[test]
    fn a_pull_records_what_its_model_read() -> Tested {
        let root = tempfile::tempdir()?;
        let store = KernelStore::open(root.path())?;
        append(&store, "a")?;
        for _ in 0..2 {
            let (pulled, read) = recording(|| pull(&Versions, &store, &"a".to_owned(), 8));
            pulled?;
            let moved = store.moved(0, store.position()?)?;
            assert!(read.moved_by(store.path(), &moved));
        }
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
        assert_eq!(*pull(&Versions, &store, &"a".to_owned(), 8)?, vec![1]);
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
        assert_eq!(*pull(&Versions, &store, &"a".to_owned(), 8)?, vec![1, 2]);
        Ok(())
    }
}
