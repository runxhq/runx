//! The one way runx reaches a store, whatever keeps it: SQLite, Postgres or
//! Redis. A store's connection is opened and its schema made sure of once,
//! then held: a call or a view takes it, works, and gives it back for the
//! next. Every backend is held by the same rules:
//!
//! - a connection is taken by one user at a time, and given back only when
//!   what it did succeeded: one that failed is closed, never reused;
//! - before it's given again, its backend says it still reaches the store it
//!   made sure of, at that schema, in one step of its own: a SQLite path
//!   still naming the file it opened, marked as its kind at its version;
//!   Postgres and Redis reading their schema's version, which a closed
//!   connection fails. Opening anew costs a connection, its handshake and a
//!   schema check under the store's lock, and a store emptied or reset
//!   since is made sure of again;
//! - a store keeps at most [`IDLE_EACH`] idle and the process at most
//!   [`IDLE_ALL`], the one given back longest ago let go first, and a host
//!   that runs for long lets go of every one no one took between two sweeps.
//!   What's let go closes outside the hold's lock, so no one waits on it;
//! - a process holds only while it's [`Holding`], as a host that runs for
//!   long is: every other closes each connection as its work ends, and a
//!   host lets go of every one as it ends, so each store closes as its
//!   backend expects, a SQLite file whole without its log.
//!
//! Two uses aren't holds, and open here too, so no store is reached any
//! other way: a look ([`look`]) opens a SQLite file afresh and read only,
//! since what it checks is the file as it is now, put back or not; and an
//! observer ([`observe`]) is the always-on's own connection to a file, held
//! by whoever watches it, since it hears others' commits and so must make
//! none of its own.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::request::Key;
use super::{Backend, Kind, Location, StoreError};

#[cfg(feature = "store")]
mod postgres;
#[cfg(feature = "store")]
mod redis;
mod sqlite;

pub(crate) use sqlite::Watched;
#[cfg(test)]
pub(super) use sqlite::{keys_query, prefix_query};

/// The idle connections one store keeps: about as many as calls usually reach
/// one store at once.
const IDLE_EACH: usize = 4;
/// The idle connections the whole process keeps, however many stores it
/// reached: each is a file or a socket, and a server's slot.
const IDLE_ALL: usize = 32;

/// Where a store is, as its connections are held: which connector's tables it
/// keeps, where, and the digest of the password it's reached with.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Place {
    kind: Kind,
    location: Location,
    password: Option<[u8; 32]>,
}

impl Place {
    fn of(kind: Kind, location: Location, password: Option<&str>) -> Self {
        Self {
            kind,
            location,
            password: password.map(|password| {
                use sha2::Digest as _;
                sha2::Sha256::digest(password.as_bytes()).into()
            }),
        }
    }
}

/// A connection to a store, of whichever backend keeps it.
pub(super) enum Connection {
    Sqlite(sqlite::Sqlite),
    #[cfg(feature = "store")]
    Postgres(postgres::Postgres),
    #[cfg(feature = "store")]
    Redis(redis::Redis),
}

impl Connection {
    /// Open a connection to the store at `place`, its schema made sure of.
    fn open(place: &Place, password: Option<&str>) -> Result<Self, StoreError> {
        match &place.location {
            Location::Sqlite(path) => {
                if password.is_some() {
                    return Err(StoreError::invalid("a sqlite store takes no password"));
                }
                Ok(Self::Sqlite(sqlite::Sqlite::open(path, place.kind)?))
            }
            #[cfg(feature = "store")]
            Location::Postgres(url) => {
                Ok(Self::Postgres(postgres::Postgres::connect(url, password)?))
            }
            #[cfg(feature = "store")]
            Location::Redis(url) => Ok(Self::Redis(redis::Redis::connect(url, password)?)),
        }
    }

    /// Whether it still reaches the store it made sure of.
    fn stands(&mut self) -> bool {
        match self {
            Self::Sqlite(store) => store.stands(),
            #[cfg(feature = "store")]
            Self::Postgres(store) => store.stands(),
            #[cfg(feature = "store")]
            Self::Redis(store) => store.stands(),
        }
    }

    /// The store, as every backend keeps one.
    pub(super) fn backend(&mut self) -> &mut dyn Backend {
        match self {
            Self::Sqlite(store) => store,
            #[cfg(feature = "store")]
            Self::Postgres(store) => store,
            #[cfg(feature = "store")]
            Self::Redis(store) => store,
        }
    }

    /// The store as a SQLite file keeps it, for what only a file does.
    pub(super) fn sqlite(&mut self) -> Result<&mut sqlite::Sqlite, StoreError> {
        match self {
            Self::Sqlite(store) => Ok(store),
            #[cfg(feature = "store")]
            Self::Postgres(_) | Self::Redis(_) => Err(StoreError::invalid(
                "only a store kept in a SQLite file is read here",
            )),
        }
    }
}

/// One store's idle connections, each with when it was given back, oldest
/// first, and whether any was taken since the last sweep.
#[derive(Default)]
struct Store {
    idle: Vec<(u64, Connection)>,
    taken: bool,
}

/// What a process holds: each store's idle connections, a count of givings
/// back, which orders them, and how many are holding.
struct Held {
    stores: BTreeMap<Place, Store>,
    given: u64,
    holding: usize,
}

impl Held {
    const fn new() -> Self {
        Self {
            stores: BTreeMap::new(),
            given: 0,
            holding: 0,
        }
    }

    /// The idle connection to `place` given back last, if any.
    fn take(&mut self, place: &Place) -> Option<Connection> {
        let store = self.stores.entry(place.clone()).or_default();
        store.taken = true;
        store.idle.pop().map(|(_, connection)| connection)
    }

    /// `connection` back among `place`'s idle, and what that let go of to
    /// stay within what a store and the process keep: itself when no one
    /// is holding.
    #[must_use]
    fn give_back(&mut self, place: Place, connection: Connection) -> Vec<Connection> {
        if self.holding == 0 {
            return vec![connection];
        }
        self.given += 1;
        let given = self.given;
        let store = self.stores.entry(place).or_default();
        store.idle.push((given, connection));
        let mut gone = Vec::new();
        if store.idle.len() > IDLE_EACH {
            gone.push(store.idle.remove(0).1);
        }
        while self.idle() > IDLE_ALL {
            gone.extend(self.let_go_oldest());
        }
        gone
    }

    /// What no one took since the sweep before, let go of.
    #[must_use]
    fn sweep(&mut self) -> Vec<Connection> {
        let mut gone = Vec::new();
        self.stores.retain(|_, store| {
            let taken = std::mem::replace(&mut store.taken, false);
            if !taken {
                gone.extend(store.idle.drain(..).map(|(_, connection)| connection));
            }
            taken
        });
        gone
    }

    fn idle(&self) -> usize {
        self.stores.values().map(|store| store.idle.len()).sum()
    }

    /// The connection given back longest ago, of any store, let go of.
    fn let_go_oldest(&mut self) -> Option<Connection> {
        let store = self
            .stores
            .values_mut()
            .filter(|store| !store.idle.is_empty())
            .min_by_key(|store| store.idle[0].0)?;
        Some(store.idle.remove(0).1)
    }
}

/// The process's hold.
static HELD: Mutex<Held> = Mutex::new(Held::new());

fn lock(hold: &Mutex<Held>) -> MutexGuard<'_, Held> {
    hold.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Run `work` on the store of `kind` at `location`, reached with `password`,
/// on a connection this process holds for it that still stands, or a new
/// one. The connection goes back to the hold when `work` succeeds, and is
/// closed when it fails, since a failure may be the connection's own.
///
/// # Errors
///
/// Returns why the store couldn't be reached, or why `work` failed.
pub(super) fn reach<T>(
    kind: Kind,
    location: Location,
    password: Option<&str>,
    work: impl FnOnce(&mut Connection) -> Result<T, StoreError>,
) -> Result<T, StoreError> {
    reach_in(&HELD, Place::of(kind, location, password), password, work)
}

fn reach_in<T>(
    hold: &Mutex<Held>,
    place: Place,
    password: Option<&str>,
    work: impl FnOnce(&mut Connection) -> Result<T, StoreError>,
) -> Result<T, StoreError> {
    let mut connection = loop {
        // Taken under the lock, checked outside it: a check may be a round
        // trip, and no other store's user waits on it.
        let idle = lock(hold).take(&place);
        let Some(mut idle) = idle else {
            break Connection::open(&place, password)?;
        };
        if idle.stands() {
            break idle;
        }
    };
    let done = work(&mut connection)?;
    let gone = lock(hold).give_back(place, connection);
    drop(gone);
    Ok(done)
}

/// What the SQLite file at `path`, a store of `kind`, holds under each of
/// `keys`: read afresh and read only, never held, since a look checks the file
/// as it is now. A file that isn't there, or isn't a store of `kind` at this
/// schema, holds nothing.
///
/// # Errors
///
/// Returns why the file couldn't be read.
pub(super) fn look(
    path: &Path,
    kind: Kind,
    keys: &[(Key<'_>, &str)],
) -> Result<Vec<Option<(String, String)>>, StoreError> {
    if !path.is_file() {
        return Ok(vec![None; keys.len()]);
    }
    sqlite::Sqlite::held(path, kind, keys)
}

/// A connection to the store file at `path` that only hears commits to it,
/// held by whoever watches it.
///
/// # Errors
///
/// Returns why the file couldn't be opened.
pub(crate) fn observe(path: &Path) -> Result<sqlite::Watched, StoreError> {
    sqlite::Watched::open(path)
}

/// Let go of every idle connection to a store no one took since the sweep
/// before.
pub(crate) fn sweep() {
    let gone = lock(&HELD).sweep();
    drop(gone);
}

/// While one lives, this process holds stores' connections between the
/// calls that reach them, as a host that runs for long does; as the last
/// drops, every idle one is let go, so each store closes as its backend
/// expects. Whoever holds sweeps.
#[must_use = "a process holds only while its holding lives"]
pub struct Holding(());

impl Holding {
    /// Hold stores' connections until this drops.
    pub fn begin() -> Self {
        lock(&HELD).holding += 1;
        Self(())
    }
}

impl Drop for Holding {
    fn drop(&mut self) {
        let gone = {
            let mut held = lock(&HELD);
            held.holding = held.holding.saturating_sub(1);
            if held.holding == 0 {
                std::mem::take(&mut held.stores)
            } else {
                BTreeMap::new()
            }
        };
        drop(gone);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{Connection, Held, IDLE_ALL, IDLE_EACH, Kind, Location, Mutex, Place, StoreError};

    fn place(path: &std::path::Path) -> Place {
        Place::of(Kind::Store, Location::Sqlite(path.to_path_buf()), None)
    }

    /// Whether the connection is the one marked.
    fn marked(connection: &mut Connection) -> Result<bool, StoreError> {
        Ok(connection.sqlite()?.marked())
    }

    /// Mark the connection, as only it is: a temporary table is its own.
    fn mark(connection: &mut Connection) -> Result<(), StoreError> {
        connection.sqlite()?.mark();
        Ok(())
    }

    /// A hold of the test's own, holding.
    fn holding() -> Mutex<Held> {
        let mut held = Held::new();
        held.holding = 1;
        Mutex::new(held)
    }

    fn reach<T>(
        hold: &Mutex<Held>,
        at: &Place,
        work: impl FnOnce(&mut Connection) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        super::reach_in(hold, at.clone(), None, work)
    }

    /// A store's connection is opened once and given again to each piece of
    /// work after, while one that failed is closed.
    #[test]
    fn a_connection_is_given_again_only_after_its_work_succeeded() {
        let root = tempfile::tempdir().unwrap();
        let hold = holding();
        let at = place(&root.path().join("store.sqlite"));
        reach(&hold, &at, mark).unwrap();
        assert!(reach(&hold, &at, marked).unwrap());
        let failed = reach(&hold, &at, |connection| {
            mark(connection)?;
            Err::<(), _>(StoreError::invalid("the work failed"))
        });
        assert!(failed.is_err());
        assert!(!reach(&hold, &at, marked).unwrap());
    }

    /// A process that isn't holding closes each connection as its work
    /// ends.
    #[test]
    fn a_process_not_holding_keeps_no_connection() {
        let root = tempfile::tempdir().unwrap();
        let hold = Mutex::new(Held::new());
        let at = place(&root.path().join("store.sqlite"));
        reach(&hold, &at, mark).unwrap();
        assert!(!reach(&hold, &at, marked).unwrap());
        assert_eq!(hold.into_inner().unwrap().idle(), 0);
    }

    /// A connection held for a store isn't given again once its path names
    /// another file, or a file that isn't the store at this schema: the
    /// store is made sure of again, or refused.
    #[test]
    fn a_held_connection_is_given_again_only_while_it_reaches_the_store_it_made_sure_of() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("store.sqlite");
        let hold = holding();
        let at = place(&path);

        reach(&hold, &at, mark).unwrap();
        for file in ["store.sqlite", "store.sqlite-wal", "store.sqlite-shm"] {
            let _ = std::fs::remove_file(root.path().join(file));
        }
        assert!(
            !reach(&hold, &at, marked).unwrap(),
            "a removed file is made anew"
        );
        assert!(path.is_file());

        // Put back by a copy, which keeps the file and leaves no logs.
        reach(&hold, &at, mark).unwrap();
        let copy = root.path().join("copy.sqlite");
        std::fs::copy(&path, &copy).unwrap();
        std::fs::copy(&copy, &path).unwrap();
        for log in ["store.sqlite-wal", "store.sqlite-shm"] {
            std::fs::remove_file(root.path().join(log)).unwrap();
        }
        assert!(
            !reach(&hold, &at, marked).unwrap(),
            "a file put back is opened anew"
        );

        reach(&hold, &at, mark).unwrap();
        rusqlite::Connection::open(&path)
            .unwrap()
            .pragma_update(None, "user_version", 4)
            .unwrap();
        let refused = reach(&hold, &at, marked).err().unwrap();
        assert!(
            refused.to_string().contains("schema version 4"),
            "{refused}"
        );
    }

    /// A store keeps at most `IDLE_EACH` idle and the process `IDLE_ALL`,
    /// the one given back longest ago let go first; a sweep lets go of the
    /// stores no one took since the one before.
    #[test]
    fn the_hold_keeps_what_it_may_and_lets_go_of_the_oldest_first() {
        let root = tempfile::tempdir().unwrap();
        let mut held = holding().into_inner().unwrap();
        let open = |name: String| {
            let at = place(&root.path().join(name));
            let connection = Connection::open(&at, None).unwrap();
            (at, connection)
        };

        let (one, first) = open("one.sqlite".to_owned());
        assert!(held.give_back(one.clone(), first).is_empty());
        for _ in 0..IDLE_EACH {
            let gone = held.give_back(one.clone(), Connection::open(&one, None).unwrap());
            assert!(gone.len() <= 1);
        }
        assert_eq!(held.stores[&one].idle.len(), IDLE_EACH);
        assert_eq!(
            held.stores[&one].idle[0].0, 2,
            "the first given back went first"
        );

        let others = (0..IDLE_ALL)
            .map(|n| open(format!("{n}.sqlite")))
            .collect::<Vec<_>>();
        let mut places = Vec::new();
        for (at, connection) in others {
            let _ = held.give_back(at.clone(), connection);
            places.push(at);
        }
        assert_eq!(held.idle(), IDLE_ALL);
        assert!(!held.stores.contains_key(&one) || held.stores[&one].idle.is_empty());
        assert!(places.iter().all(|at| held.stores[at].idle.len() == 1));

        let kept = places[0].clone();
        assert!(held.take(&kept).is_some());
        let gone = held.sweep();
        assert_eq!(gone.len(), IDLE_ALL - 1);
        assert_eq!(held.stores.keys().collect::<Vec<_>>(), [&kept]);
        assert!(held.sweep().is_empty());
        assert!(held.stores.is_empty());
    }
}
