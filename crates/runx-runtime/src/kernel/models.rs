//! What a store keeps of its history for those who read it again and again
//! (the workspace model's held models): each model worked out once, then
//! worked on again only where the store's log says its history moved.
//!
//! A model's history is one tree, by its root, in the stream kinds it reads:
//! a run's is its `run` tree, and its inbox for what's judged of it, rooted
//! at the run; a loop's is its host's streams, rooted at the loop.
//!
//! A process that reads a store again and again, and sweeps what it keeps,
//! has that opening of the store keep its models
//! ([`KernelStore::keep_models`]): the always-on, for each workspace it
//! serves. Every read of the opening then keeps what it asks for
//! ([`Read::model`]), whoever reads: a view, the scheduler, a pass, a run
//! reading its views. A store that doesn't keep models works each one out
//! at each read and keeps nothing: the one-shot CLI, a run in a process of
//! its own. Whoever keeps them sweeps them ([`KernelStore::sweep`])
//! on a clock that whoever reads again and again asks within, the
//! always-on each longest wait, never on how fast turns come; a model no
//! read asked for since the sweep before last is let go, so what's kept is
//! what's read.
//!
//! Every read of a store shares its models at once. They're locked only to
//! find a model and to keep one, never while a read reads or a model is
//! worked on. A read waits on another only for a model's first working out
//! that another read began at its moment or before, so it's never worked
//! out whole twice at once; and a model's work reads only through the read
//! it's given, asks for no other model's first working out, and so waits on
//! nothing a reader holds. A model is kept at the position it
//! was worked to, with the first commit to its tree after that, as far as
//! the log has been read. A model is kept in versions by position, back to
//! the oldest read under way, as SQLite keeps pages for its open snapshots.
//! A read takes the latest version worked to no later than its moment: as
//! it's kept, when its tree didn't move between them, and else to work on
//! from a copy, so a kept model is never worked out whole again, however
//! many reads at however many moments ask for it at once. A store's log is
//! only ever appended to, so what a position says, once read, it says ever
//! after.

use std::any::Any;
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use super::store::{KernelStore, KernelStoreError, Read, Reading, Source as _};

/// What one opening of a store keeps of its history: each model by its name
/// and key, with the tree its history is in; and what rings as a model's
/// first working out ends, for the reads waiting on it.
#[derive(Default)]
pub(crate) struct Models {
    kept: Mutex<Kept>,
    worked: Condvar,
}

/// A model's name and key.
type Place = (&'static str, String);

/// The models as they stand: how far the log's commits have been read into
/// them, how many sweeps there have been, the moment of each read under
/// way with how many began at it, each model, each model's first working
/// out under way with the moment it's worked to, and how many reads wait on
/// one.
#[derive(Default)]
struct Kept {
    at: u64,
    sweeps: u64,
    reading: BTreeMap<u64, usize>,
    models: HashMap<Place, Held>,
    first: HashMap<Place, u64>,
    waiting: usize,
}

thread_local! {
    /// Whether this thread is working on a model: a read it makes then never
    /// waits on another's first working out, so work never waits on work.
    static WORKING: Cell<bool> = const { Cell::new(false) };
}

/// One model kept: the stream kinds and the root of the tree its history is
/// in; how many sweeps there had been when a read last asked for it; and
/// its versions, by the position each was worked to.
struct Held {
    kinds: Vec<String>,
    root: String,
    asked: u64,
    versions: Vec<Version>,
}

/// A model as one read worked it: the position it was worked to, and the
/// first commit to its tree after that, as far as the models have read the
/// log.
struct Version {
    model: Arc<dyn Any + Send + Sync>,
    at: u64,
    moved: Option<u64>,
}

/// A model as the models held it for a read.
enum Taken<M> {
    None,
    Standing(Arc<M>),
    Moved(Arc<M>),
}

impl Models {
    fn kept(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A read at position `at` begins: the models are brought to it, each
    /// version whose tree a commit after where they stood, up to `at`,
    /// touched marked moved at the first such commit, and the read is under
    /// way until it ends ([`Self::end_read`]). `moved` reads those commits
    /// after a position: each stream kind and root they touched, with the
    /// first position touching it.
    pub(crate) fn begin_read(
        &self,
        at: u64,
        moved: impl FnOnce(u64) -> Result<Vec<(String, String, u64)>, KernelStoreError>,
    ) -> Result<(), KernelStoreError> {
        let mut kept = self.kept();
        if at > kept.at && !kept.models.is_empty() {
            let mut trees = HashMap::<String, Vec<(String, u64)>>::new();
            for (kind, root, first) in moved(kept.at)? {
                trees.entry(root).or_default().push((kind, first));
            }
            for held in kept.models.values_mut() {
                let first = trees.get(&held.root).and_then(|moves| {
                    moves
                        .iter()
                        .filter(|(kind, _)| held.kinds.contains(kind))
                        .map(|(_, first)| *first)
                        .min()
                });
                if let Some(first) = first {
                    for version in &mut held.versions {
                        version.moved = Some(version.moved.map_or(first, |moved| moved.min(first)));
                    }
                }
            }
        }
        kept.at = kept.at.max(at);
        *kept.reading.entry(at).or_default() += 1;
        Ok(())
    }

    /// The read at `at` that began ([`Self::begin_read`]) ended.
    pub(crate) fn end_read(&self, at: u64) {
        let mut kept = self.kept();
        if let Some(reading) = kept.reading.get_mut(&at) {
            *reading -= 1;
            if *reading == 0 {
                kept.reading.remove(&at);
            }
        }
    }

    /// Let go every model no read asked for since the sweep before last, and
    /// every version no read under way or to come can take: a reader that
    /// asks for what it shows once between two sweeps, whenever in each it
    /// asks, keeps it.
    fn sweep(&self) {
        let mut kept = self.kept();
        kept.sweeps += 1;
        let (sweeps, floor) = (kept.sweeps, kept.floor());
        kept.models.retain(|_, held| {
            prune(&mut held.versions, floor);
            held.asked + 1 >= sweeps
        });
    }
}

/// Let go every version of a model that no read at `floor` or later takes:
/// those before the latest worked to no later than `floor`.
fn prune(versions: &mut Vec<Version>, floor: u64) {
    if let Some(first) = versions.iter().rposition(|version| version.at <= floor) {
        versions.drain(..first);
    }
}

impl Kept {
    /// The earliest moment a read under way or to come reads at: the oldest
    /// read's under way, and else the latest the models stand at.
    fn floor(&self) -> u64 {
        self.reading.keys().next().copied().unwrap_or(self.at)
    }

    /// Model `name` of `key` for a read at `at`, from the latest version kept
    /// that was worked to no later than `at`: as it's kept, while its tree
    /// didn't move by then, and else to be worked on from a copy, leaving it
    /// kept for every other read meanwhile. None when no version was worked
    /// to so early.
    fn take<M: Send + Sync + 'static>(
        &mut self,
        name: &'static str,
        key: &str,
        at: u64,
    ) -> Taken<M> {
        let Some(held) = self.models.get_mut(&(name, key.to_owned())) else {
            return Taken::None;
        };
        let Some(version) = held.versions.iter().rev().find(|version| version.at <= at) else {
            return Taken::None;
        };
        let standing = version.moved.is_none_or(|moved| moved > at);
        let Ok(model) = Arc::clone(&version.model).downcast::<M>() else {
            return Taken::None;
        };
        held.asked = self.sweeps;
        if standing {
            Taken::Standing(model)
        } else {
            Taken::Moved(model)
        }
    }

    /// Keep `model`, worked to `at`, as a version of it, unless one worked to
    /// `at` is kept, and let go the versions no read can take any longer.
    /// Commits the models have read past `at` may have moved its tree, which
    /// isn't known, so then it's taken to have.
    fn keep<M: Send + Sync + 'static>(
        &mut self,
        name: &'static str,
        key: &str,
        (kinds, root): (&[&str], &str),
        at: u64,
        model: Arc<M>,
    ) {
        let version = Version {
            model,
            at,
            moved: (at < self.at).then_some(at + 1),
        };
        let (sweeps, floor) = (self.sweeps, self.floor());
        match self.models.get_mut(&(name, key.to_owned())) {
            Some(held) => {
                if let Err(place) = held.versions.binary_search_by_key(&at, |kept| kept.at) {
                    held.versions.insert(place, version);
                }
                held.asked = sweeps;
                prune(&mut held.versions, floor);
            }
            None => {
                self.models.insert(
                    (name, key.to_owned()),
                    Held {
                        kinds: kinds.iter().map(|kind| (*kind).to_owned()).collect(),
                        root: root.to_owned(),
                        asked: sweeps,
                        versions: vec![version],
                    },
                );
            }
        }
    }
}

impl Read<'_> {
    /// Model `name` of `key`, whose history is the tree `tree`: the stream
    /// kinds it reads and their root, at this read's moment. Kept by the
    /// store while nothing of its tree moved; otherwise `work` brings it
    /// from where it stood, or from its default, to this moment. `work`
    /// reads only through the read it's given. One another read is working
    /// out first, to this moment or before, is waited for. A store that
    /// keeps no models has it worked out from its default, and keeps
    /// nothing.
    ///
    /// # Errors
    ///
    /// Returns what `work` returned.
    pub fn model<M, E>(
        &self,
        name: &'static str,
        tree: (&[&str], &str),
        key: &str,
        work: impl FnOnce(&Self, &mut M) -> Result<(), E>,
    ) -> Result<Arc<M>, E>
    where
        M: Clone + Default + Send + Sync + 'static,
    {
        // What it shows is read from its tree, kept or not.
        for kind in tree.0 {
            self.note(Reading::Tree(kind, tree.1));
        }
        let Some(models) = self.models() else {
            let mut model = M::default();
            work(self, &mut model)?;
            return Ok(Arc::new(model));
        };
        let at = self.at();
        let mut kept = models.kept();
        let (taken, first) = loop {
            match kept.take::<M>(name, key, at) {
                Taken::None => {
                    let place = (name, key.to_owned());
                    match kept.first.get(&place) {
                        // Another read works it out first, to this moment or
                        // before: wait for it, unless this thread works on a
                        // model itself, and take what it keeps.
                        Some(&to) if to <= at && !WORKING.get() => {
                            kept.waiting += 1;
                            kept = models
                                .worked
                                .wait(kept)
                                .unwrap_or_else(PoisonError::into_inner);
                            kept.waiting -= 1;
                        }
                        Some(_) => break (Taken::None, None),
                        None => {
                            kept.first.insert(place.clone(), at);
                            break (Taken::None, Some(place));
                        }
                    }
                }
                taken => break (taken, None),
            }
        };
        drop(kept);
        let mut model = match taken {
            Taken::Standing(model) => return Ok(model),
            Taken::Moved(model) => M::clone(&model),
            Taken::None => M::default(),
        };
        let mut working = Working {
            models,
            first,
            was: WORKING.replace(true),
        };
        work(self, &mut model)?;
        let model = Arc::new(model);
        let mut kept = models.kept();
        kept.keep(name, key, tree, at, Arc::clone(&model));
        working.ended(&mut kept);
        drop(kept);
        Ok(model)
    }
}

/// A model this thread works on, and its first working out when it is one:
/// as the work ends, whether it kept the model or failed, this thread works
/// on what it worked on before, and the reads waiting on a first working out
/// are rung.
struct Working<'a> {
    models: &'a Models,
    first: Option<Place>,
    was: bool,
}

impl Working<'_> {
    /// Its first working out ended, having kept its model in `kept`.
    fn ended(&mut self, kept: &mut Kept) {
        if let Some(place) = self.first.take() {
            kept.first.remove(&place);
            self.models.worked.notify_all();
        }
    }
}

impl Drop for Working<'_> {
    fn drop(&mut self) {
        WORKING.set(self.was);
        if let Some(place) = self.first.take() {
            self.models.kept().first.remove(&place);
            self.models.worked.notify_all();
        }
    }
}

impl KernelStore {
    /// Keep the models this opening of the store is read for, from now on:
    /// for a process that reads it again and again, and sweeps them.
    pub fn keep_models(&self) {
        self.models.get_or_init(Models::default);
    }

    /// A sweep of what this opening keeps for its readers: the models no
    /// read asked for since the sweep before last, and its idle connections
    /// when none was taken since the sweep before, are let go. Whoever
    /// keeps them sweeps them on a clock every reader that reads again and
    /// again asks within.
    pub fn sweep(&self) {
        if let Some(models) = self.models.get() {
            models.sweep();
        }
        self.readers.sweep();
    }

    /// Run `read` at one moment of this store, working out every model it
    /// asks for afresh and keeping none, whatever the store keeps: what each
    /// kept model is proven against.
    ///
    /// # Errors
    ///
    /// Returns why the read couldn't begin, or what `read` returned.
    #[cfg(any(test, feature = "probe-fixtures"))]
    pub fn read_afresh<T, E: From<KernelStoreError>>(
        self: &Arc<Self>,
        read: impl FnOnce(&Read<'_>) -> Result<T, E>,
    ) -> Result<T, E> {
        let moment = Read::begin(self, None)?;
        read(&moment)
    }

    /// How many models it keeps.
    #[cfg(any(test, feature = "probe-fixtures"))]
    #[must_use]
    pub fn models_kept(&self) -> usize {
        self.models
            .get()
            .map_or(0, |models| models.kept().models.len())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::Arc;

    use serde_json::json;

    use crate::kernel::store::Source as _;
    use crate::kernel::store::{Append, Expected, KernelStore, KernelStoreError, Read};

    type Tested = Result<(), Box<dyn std::error::Error>>;

    const KIND: &str = "host:models";

    fn append(store: &KernelStore, kind: &str, key: &str) -> Tested {
        let version = store.version_of(kind, key)?;
        let expected = if version == 0 {
            Expected::Absent
        } else {
            Expected::Version(version)
        };
        store.append(vec![Append::host(
            kind.to_owned(),
            key.to_owned(),
            expected,
            "said".to_owned(),
            &json!({"n": version + 1}),
            None,
        )?])?;
        Ok(())
    }

    /// The model of `root`'s tree in `KIND`: how many events its streams
    /// hold, counted each time it's worked on.
    fn count(
        read: &Read<'_>,
        root: &str,
        worked: &Cell<u32>,
    ) -> Result<Arc<u64>, KernelStoreError> {
        read.model(
            "test.count",
            (&[KIND], root),
            root,
            |read, count: &mut u64| {
                worked.set(worked.get() + 1);
                *count = read.version_of(KIND, &format!("{root}/a"))?;
                Ok(())
            },
        )
    }

    /// A store that keeps its models, in a directory of its own.
    fn store() -> Result<(tempfile::TempDir, Arc<KernelStore>), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let store = KernelStore::open(root.path())?;
        store.keep_models();
        Ok((root, store))
    }

    #[test]
    fn a_model_is_kept_until_its_own_tree_moves() -> Tested {
        let (_root, store) = store()?;
        append(&store, KIND, "one/a")?;
        let worked = Cell::new(0);
        let read = |root: &str| store.read(|read| count(read, root, &worked));
        assert_eq!(*read("one")?, 1);
        // Taken as it's kept, it's still noted as read from its tree.
        let (kept, noted) = crate::kernel::store::noting(|| read("one"));
        assert_eq!(*kept?, 1);
        assert_eq!(worked.get(), 1, "read again with nothing moved, it's kept");
        let moved = |key: &str| {
            [crate::kernel::store::Wrote {
                kind: KIND.to_owned(),
                key: key.to_owned(),
                opened: true,
            }]
        };
        let reads = noted.by_store().remove(&store.key()).ok_or("noted")?;
        assert!(reads.moved_by(&moved("one/b")) && !reads.moved_by(&moved("two/a")));
        // Another root, and the same root in another kind, move nothing of it.
        append(&store, KIND, "two/a")?;
        append(&store, "host:other", "one/a")?;
        assert_eq!(*read("one")?, 1);
        assert_eq!(worked.get(), 1, "what moved isn't its tree");
        append(&store, KIND, "one/a")?;
        assert_eq!(*read("one")?, 2);
        assert_eq!(worked.get(), 2, "its tree moved: it's worked on again");
        Ok(())
    }

    #[test]
    fn a_store_that_keeps_no_models_works_each_out_at_each_read() -> Tested {
        let root = tempfile::tempdir()?;
        let store = KernelStore::open(root.path())?;
        append(&store, KIND, "one/a")?;
        let worked = Cell::new(0);
        for _ in 0..2 {
            assert_eq!(*store.read(|read| count(read, "one", &worked))?, 1);
        }
        assert_eq!(worked.get(), 2, "each read works it out");
        assert_eq!(store.models_kept(), 0);
        Ok(())
    }

    #[test]
    fn a_model_whose_work_fails_is_not_kept() -> Tested {
        let (_root, store) = store()?;
        append(&store, KIND, "one/a")?;
        let failed = store.read(|read| {
            read.model("test.failing", (&[KIND], "one"), "one", |_, _: &mut u64| {
                Err(KernelStoreError::Codec("it failed".to_owned()))
            })
        });
        assert!(failed.is_err());
        assert_eq!(store.models_kept(), 0, "nothing half worked is kept");
        Ok(())
    }

    /// Reads at different moments share the models: one never takes a model
    /// worked to after its moment, nor keeps its own over a later one.
    #[test]
    fn a_read_never_shows_a_model_worked_to_after_its_moment() -> Tested {
        let (_root, store) = store()?;
        append(&store, KIND, "one/a")?;
        let worked = Cell::new(0);
        store.read(|earlier| {
            append(&store, KIND, "one/a")?;
            // A later read, begun and ended while the earlier one is open,
            // keeps the model at its moment.
            assert_eq!(*store.read(|later| count(later, "one", &worked))?, 2);
            assert_eq!(*count(earlier, "one", &worked)?, 1, "as of its own moment");
            Ok::<_, Box<dyn std::error::Error>>(())
        })?;
        assert_eq!(worked.get(), 2);
        assert_eq!(*store.read(|read| count(read, "one", &worked))?, 2);
        assert_eq!(worked.get(), 2, "the later model is the one kept");
        Ok(())
    }

    /// A read begun before a model was folded on twice, asking for it after,
    /// has the version kept at its own moment: none is worked out whole
    /// again.
    #[test]
    fn a_read_begun_before_a_model_moved_has_its_own_moments_version() -> Tested {
        let (_root, store) = store()?;
        append(&store, KIND, "one/a")?;
        let worked = Cell::new(0);
        store.read(|read| count(read, "one", &worked))?;
        store.read(|earlier| {
            for n in [2, 3] {
                append(&store, KIND, "one/a")?;
                assert_eq!(*store.read(|later| count(later, "one", &worked))?, n);
            }
            assert_eq!(*count(earlier, "one", &worked)?, 1, "as of its own moment");
            Ok::<_, Box<dyn std::error::Error>>(())
        })?;
        assert_eq!(worked.get(), 3, "the earlier read worked nothing");
        Ok(())
    }

    #[test]
    fn a_sweep_lets_go_what_no_read_asked_for_since_the_sweep_before_last() -> Tested {
        let (_root, store) = store()?;
        append(&store, KIND, "one/a")?;
        append(&store, KIND, "two/a")?;
        let worked = Cell::new(0);
        let read = |root: &str| store.read(|read| count(read, root, &worked));
        read("one")?;
        read("two")?;
        for _ in 0..3 {
            read("two")?;
            store.sweep();
        }
        assert_eq!(
            store.models_kept(),
            1,
            "only what was asked for between sweeps is kept"
        );
        assert_eq!(worked.get(), 2);
        read("one")?;
        assert_eq!(worked.get(), 3, "what was let go is worked out whole again");
        Ok(())
    }

    /// A read that asks for a model another read is working out first, at
    /// its moment, waits for it and takes what it keeps: the model is worked
    /// out whole once, however many ask for it at once.
    #[test]
    fn a_model_another_read_works_out_first_is_waited_for() -> Tested {
        use std::sync::atomic::{AtomicU32, Ordering};

        let (_root, store) = store()?;
        append(&store, KIND, "one/a")?;
        let worked = AtomicU32::new(0);
        let (begun, working) = std::sync::mpsc::channel();
        let (go, held) = std::sync::mpsc::channel::<()>();
        let read = |begun: Option<std::sync::mpsc::Sender<()>>,
                    held: Option<std::sync::mpsc::Receiver<()>>| {
            store.read(|read| {
                read.model("test.held", (&[KIND], "one"), "one", |_, n: &mut u32| {
                    *n = worked.fetch_add(1, Ordering::SeqCst) + 1;
                    if let (Some(begun), Some(held)) = (&begun, &held) {
                        let _ = begun.send(());
                        let _ = held.recv();
                    }
                    Ok::<(), KernelStoreError>(())
                })
            })
        };
        let (first, second) = std::thread::scope(|scope| {
            let first = scope.spawn(|| read(Some(begun), Some(held)));
            let _ = working.recv();
            let second = scope.spawn(|| read(None, None));
            // The first is held in its work until the second waits on it.
            while store.models.get().map_or(0, |models| models.kept().waiting) == 0 {
                std::thread::yield_now();
            }
            let _ = go.send(());
            (first.join(), second.join())
        });
        let (Ok(first), Ok(second)) = (first, second) else {
            return Err("a read panicked".into());
        };
        assert_eq!((*first?, *second?), (1, 1), "the second took the first's");
        assert_eq!(worked.load(Ordering::SeqCst), 1);
        Ok(())
    }
}
