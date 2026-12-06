//! What a read read of a kernel store, and what a commit wrote to it, so
//! whoever watches what a view shows is told only when a commit touches
//! what the view read. Every read of a store's history is written once
//! ([`super::Source`]), and notes what it reads there: a stream tree, by its
//! kind and root; every stream of a kind; or which streams of a kind there
//! are. A commit says each stream it wrote, and whether it opened it. A
//! store's log is only ever appended to, so a commit moves a read exactly
//! when it wrote to what the read read: a tree it read, a kind it read
//! whole, or a stream it opened where the read listed its kind.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use super::{KernelStore, tree_of};

/// What reads read of one kernel store: each stream tree, by kind and then
/// root; each kind every stream of which was read; and each kind whose
/// streams were listed, with the last segment of the keys listed when only
/// those were.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reads {
    trees: BTreeMap<String, BTreeSet<String>>,
    kinds: BTreeSet<String>,
    lists: BTreeMap<String, BTreeSet<Option<String>>>,
}

/// A stream a commit wrote: its kind, its key, and whether the commit opened
/// it. A driver of a run that began or ended wrote, as whoever reads the run
/// sees it, the run's own stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wrote {
    pub(crate) kind: String,
    pub(crate) key: String,
    pub(crate) opened: bool,
}

/// One read's part of what reads read.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Reading<'a> {
    /// A stream tree, by its kind and root.
    Tree(&'a str, &'a str),
    /// Every stream of a kind.
    Kind(&'a str),
    /// Which streams of a kind there are, those whose key's last segment is
    /// this alone when it's given.
    Keys(&'a str, Option<&'a str>),
}

impl Reads {
    /// Whether a commit that wrote `wrote` moves what was read.
    #[must_use]
    pub fn moved_by(&self, wrote: &[Wrote]) -> bool {
        wrote.iter().any(|wrote| {
            self.kinds.contains(&wrote.kind)
                || self
                    .trees
                    .get(&wrote.kind)
                    .is_some_and(|roots| roots.contains(tree_of(&wrote.key)))
                || (wrote.opened
                    && self.lists.get(&wrote.kind).is_some_and(|lasts| {
                        let last = wrote.key.rsplit('/').next();
                        lasts
                            .iter()
                            .any(|only| only.is_none() || only.as_deref() == last)
                    }))
        })
    }

    /// Whether nothing of the store's streams was read: only where it stood.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.trees.is_empty() && self.kinds.is_empty() && self.lists.is_empty()
    }

    pub(crate) fn note(&mut self, reading: Reading<'_>) {
        match reading {
            Reading::Tree(kind, root) => {
                if !self
                    .trees
                    .get(kind)
                    .is_some_and(|roots| roots.contains(root))
                {
                    self.trees
                        .entry(kind.to_owned())
                        .or_default()
                        .insert(root.to_owned());
                }
            }
            Reading::Kind(kind) => {
                if !self.kinds.contains(kind) {
                    self.kinds.insert(kind.to_owned());
                }
            }
            Reading::Keys(kind, last) => {
                if !self
                    .lists
                    .get(kind)
                    .is_some_and(|lasts| lasts.iter().any(|only| only.as_deref() == last))
                {
                    self.lists
                        .entry(kind.to_owned())
                        .or_default()
                        .insert(last.map(str::to_owned));
                }
            }
        }
    }

    fn extend(&mut self, other: Self) {
        for (kind, roots) in other.trees {
            self.trees.entry(kind).or_default().extend(roots);
        }
        self.kinds.extend(other.kinds);
        for (kind, lasts) in other.lists {
            self.lists.entry(kind).or_default().extend(lasts);
        }
    }
}

impl Wrote {
    /// What `append` writes.
    pub(crate) fn of(append: &super::Append) -> Self {
        Self {
            kind: append.kind.clone(),
            key: append.key.clone(),
            opened: append.expected.version() == 0,
        }
    }

    /// A driver of the run `run_id`, in the stream kind `kind` its record is
    /// kept in, began or ended.
    pub(crate) fn driven(kind: &str, run_id: &str) -> Self {
        Self {
            kind: kind.to_owned(),
            key: run_id.to_owned(),
            opened: false,
        }
    }
}

/// What every read on this thread read of each store, by its path, while
/// something asks ([`noting`]).
#[derive(Debug, Default)]
pub struct Noted(HashMap<PathBuf, Reads>);

impl Noted {
    /// What was read of each store, by its key ([`KernelStore::key`]).
    #[must_use]
    pub fn by_store(self) -> BTreeMap<String, Reads> {
        self.0
            .into_iter()
            .map(|(path, reads)| (KernelStore::key_of(&path), reads))
            .collect()
    }

    /// Have whatever asks what this thread reads, around the reads that
    /// noted these, take them as its own.
    pub fn keep(self) {
        NOTING.with_borrow_mut(|noting| {
            if let Some(noted) = noting {
                for (path, reads) in self.0 {
                    noted.0.entry(path).or_default().extend(reads);
                }
            }
        });
    }
}

thread_local! {
    /// What this thread's reads read, while something asks.
    static NOTING: RefCell<Option<Noted>> = const { RefCell::new(None) };
}

/// Run `read`, and say what every read of a kernel store it made on this
/// thread read: those through a moment of a store and those of its latest,
/// and the models they took. What it read is its own: whatever asks around
/// it takes it only when it's kept ([`Noted::keep`]).
pub fn noting<T>(read: impl FnOnce() -> T) -> (T, Noted) {
    /// Puts back what was asking before, however `read` ends.
    struct Around(Option<Option<Noted>>);
    impl Drop for Around {
        fn drop(&mut self) {
            if let Some(before) = self.0.take() {
                NOTING.set(before);
            }
        }
    }
    let mut around = Around(Some(NOTING.replace(Some(Noted::default()))));
    let value = read();
    let noted = NOTING
        .replace(around.0.take().unwrap_or_default())
        .unwrap_or_default();
    (value, noted)
}

/// Note what one read of the store at `path` read, while something asks.
pub(crate) fn note(path: &Path, reading: Reading<'_>) {
    NOTING.with_borrow_mut(|noting| {
        let Some(Noted(noted)) = noting else {
            return;
        };
        match noted.get_mut(path) {
            Some(reads) => reads.note(reading),
            None => noted.entry(path.to_owned()).or_default().note(reading),
        }
    });
}

/// Note that a read of the store at `path` began, though it may read none of
/// its streams: a view of only where a store stands is moved by no commit.
pub(crate) fn began(path: &Path) {
    NOTING.with_borrow_mut(|noting| {
        if let Some(Noted(noted)) = noting
            && !noted.contains_key(path)
        {
            noted.insert(path.to_owned(), Reads::default());
        }
    });
}
