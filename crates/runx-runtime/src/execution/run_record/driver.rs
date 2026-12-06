//! A run's driver lock: whether a process is driving a run now.
//!
//! Whatever drives a run, however it was started or named, holds an
//! exclusive lock on `.runx/drivers/<digest>.lock` while it does, which the
//! OS releases however the process ends: a run's binding takes it, and so
//! does a close. A second driver is refused before it runs a step, in this
//! process or another. A reader looking whether a driver holds it holds it
//! shared for as long as it looks, and so does one waiting for a driver to
//! end, the moment it ends; a driver that finds only that tries again, so a
//! look never refuses a driver. A driver that ends normally
//! removes the file while it still holds the lock; one that is killed or
//! interrupted leaves it unlocked, and the run's next driver takes it. A
//! driver that locked a file another driver had just removed holds nothing,
//! so after locking it checks that the path still names the file it locked,
//! and takes the path again if not: two drivers can never hold one run
//! across a handoff. The lock is also the liveness signal a host waits on
//! after a restart. A driver in this process tells whoever hears the
//! store's moves as it begins and ends; only another process's is looked
//! for ([`drivers_elsewhere`]) and waited on ([`released`]).

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use super::RunRecordError;
use crate::kernel::store::StreamEvent as _;
use crate::paths::RunxPaths;

#[derive(Debug)]
pub struct DriverLock {
    file: File,
    path: PathBuf,
    run_id: String,
    /// Where its file really is, while it's among those this process holds.
    held: Option<PathBuf>,
}

/// The driver locks this process holds, each by where its file really is.
fn held_here() -> MutexGuard<'static, BTreeSet<PathBuf>> {
    static HELD: OnceLock<Mutex<BTreeSet<PathBuf>>> = OnceLock::new();
    HELD.get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Tell whoever hears this process's moves that the run `run_id` of the
/// store whose driver's lock is at `path` moved.
fn told(path: &Path, run_id: &str) {
    if let Some(project) = path.parent().and_then(Path::parent) {
        crate::kernel::store::driver_moved(project, super::RunEvent::KIND, run_id);
    }
}

impl DriverLock {
    /// Hold `run_id`'s driver lock, or refuse while another driver holds it.
    pub fn acquire(paths: &RunxPaths, run_id: &str) -> Result<Self, RunRecordError> {
        let path = lock_path(paths, run_id);
        let failed = unavailable(run_id);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(&failed)?;
        }
        loop {
            let file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
                .map_err(&failed)?;
            match file.try_lock() {
                Ok(()) if names(&path, &file).map_err(&failed)? => {
                    // Counted as held here once it's held, so one looking for
                    // another process's drivers may take it for one, and
                    // never takes another's for this process's.
                    let held = fs::canonicalize(&path).ok();
                    if let Some(held) = &held {
                        held_here().insert(held.clone());
                    }
                    told(&path, run_id);
                    return Ok(Self {
                        file,
                        path,
                        run_id: run_id.to_owned(),
                        held,
                    });
                }
                // The file was removed after this open: lock what the path
                // names now.
                Ok(()) => {}
                Err(TryLockError::WouldBlock) if driver_holds(&file).map_err(&failed)? => {
                    return Err(RunRecordError::Driven {
                        run_id: run_id.to_owned(),
                    });
                }
                // Only a reader looking whether a driver holds it, for as
                // long as it looks: try again.
                Err(TryLockError::WouldBlock) => std::thread::yield_now(),
                Err(TryLockError::Error(error)) => return Err(failed(error)),
            }
        }
    }

    /// The run this lock drives.
    #[must_use]
    pub fn run_id(&self) -> &str {
        &self.run_id
    }
}

/// Whether a driver holds the lock `file` is open on, which refused it: a
/// driver's hold is exclusive, and a reader looking whether one holds it
/// ([`driven`]) holds it shared, which this shares.
fn driver_holds(file: &File) -> io::Result<bool> {
    match file.try_lock_shared() {
        Ok(()) => file.unlock().map(|()| false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

/// Whether `path` still names the open `file`.
fn names(path: &Path, file: &File) -> io::Result<bool> {
    let held = same_file::Handle::from_file(file.try_clone()?)?;
    match same_file::Handle::from_path(path) {
        Ok(named) => Ok(named == held),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

impl Drop for DriverLock {
    fn drop(&mut self) {
        let _removed = fs::remove_file(&self.path);
        let _released = self.file.unlock();
        if let Some(held) = self.held.take() {
            held_here().remove(&held);
        }
        told(&self.path, &self.run_id);
    }
}

/// Whether a process holds `run_id`'s driver lock now: read wherever it's
/// shown, never kept, since a driver can end with no commit.
pub(crate) fn driven(paths: &RunxPaths, run_id: &str) -> Result<bool, RunRecordError> {
    lock_held(&lock_path(paths, run_id)).map_err(unavailable(run_id))
}

/// Whether a process holds the lock file at `path` now: one that isn't
/// there is held by none.
fn lock_held(path: &Path) -> std::io::Result<bool> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(fs::TryLockError::WouldBlock) => Ok(true),
        Err(fs::TryLockError::Error(error)) => Err(error),
    }
}

/// The runs another process drives now in the project `store` is kept in,
/// each by the name of its driver's lock file, observed at once: a driver
/// here tells of itself as it begins and ends, and another process's that
/// ends with no commit, killed or interrupted, says so only here.
///
/// # Errors
///
/// Returns why the drivers' directory, or a lock in it, couldn't be read.
pub fn drivers_elsewhere(store: &crate::KernelStore) -> io::Result<BTreeSet<String>> {
    let entries = match fs::read_dir(drivers(&store.project_dir())) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(error) => return Err(error),
    };
    let here = held_here().clone();
    let mut held = BTreeSet::new();
    for entry in entries {
        let path = entry?.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "lock")
            && !here.contains(&path)
            && lock_held(&path)?
            && let Some(name) = path.file_stem().and_then(|name| name.to_str())
        {
            held.insert(name.to_owned());
        }
    }
    Ok(held)
}

/// Wait until no process drives the run whose driver's lock file in the
/// project `store` is kept in is named `name`: what returns as its driver
/// lets go, however the driver ended, killed among them, which says so
/// nowhere else. A file that isn't there is held by none.
///
/// # Errors
///
/// Returns why the lock couldn't be opened or waited on.
pub fn released(store: &crate::KernelStore, name: &str) -> io::Result<()> {
    let path = drivers(&store.project_dir()).join(format!("{name}.lock"));
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    file.lock_shared()?;
    file.unlock()
}

/// The directory a project's driver locks are in.
fn drivers(project: &Path) -> PathBuf {
    project.join("drivers")
}

/// A run id may hold characters a file name cannot, so the name is a digest.
fn lock_path(paths: &RunxPaths, run_id: &str) -> PathBuf {
    let digest = runx_contracts::sha256_hex(run_id.as_bytes());
    drivers(paths.project()).join(format!("{}.lock", &digest[..32]))
}

fn unavailable(run_id: &str) -> impl Fn(io::Error) -> RunRecordError + '_ {
    move |source| RunRecordError::DriverLock {
        run_id: run_id.to_owned(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_lock_reads_as_driven_and_refuses_a_second_driver() -> Result<(), RunRecordError> {
        let root = tempfile::tempdir().unwrap_or_else(|error| unreachable!("tempdir: {error}"));
        let paths = RunxPaths::resolve(&Default::default(), root.path());
        let driven = |run: &str| driven(&paths, run);
        assert!(!driven("run_a")?);
        let lock = DriverLock::acquire(&paths, "run_a")?;
        assert!(driven("run_a")?);
        assert!(!driven("run_b")?);
        assert!(matches!(
            DriverLock::acquire(&paths, "run_a"),
            Err(RunRecordError::Driven { .. })
        ));
        drop(lock);
        assert!(!driven("run_a")?);
        assert!(!lock_path(&paths, "run_a").exists());
        Ok(())
    }

    /// A reader looking whether a run is driven holds its lock shared for
    /// as long as it looks: a driver taking the lock then isn't refused as
    /// if another driver held it.
    #[test]
    fn a_reader_looking_whether_a_run_is_driven_is_no_driver()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let paths = RunxPaths::resolve(&Default::default(), root.path());
        let path = lock_path(&paths, "run_a");
        fs::create_dir_all(path.parent().ok_or("a parent")?)?;
        let taking = File::create(&path)?;
        let looking = File::open(&path)?;
        looking.lock_shared()?;
        assert!(!driver_holds(&taking)?, "a reader's look is no driver");
        drop(looking);
        let lock = DriverLock::acquire(&paths, "run_a")?;
        assert!(driver_holds(&taking)?);
        drop(lock);
        Ok(())
    }

    /// Every run another process drives now is observed at once: a driver
    /// here tells of itself, and one killed with no commit leaves its file
    /// unlocked, driven by none.
    #[test]
    fn another_processs_drivers_are_observed_at_once() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let paths = RunxPaths::resolve(&Default::default(), root.path());
        let store = crate::KernelStore::for_project(&paths)?;
        assert!(drivers_elsewhere(&store)?.is_empty(), "no driver yet");
        let here = DriverLock::acquire(&paths, "run_a")?;
        assert!(drivers_elsewhere(&store)?.is_empty(), "a driver here");
        // Held as another process holds it, with nothing of this one's.
        let path = lock_path(&paths, "run_b");
        let elsewhere = File::create(&path)?;
        elsewhere.lock()?;
        File::create(lock_path(&paths, "run_c"))?;
        let held = drivers_elsewhere(&store)?;
        assert_eq!(held.len(), 1);
        assert!(
            held.iter()
                .all(|name| path.ends_with(format!("{name}.lock")))
        );
        drop(elsewhere);
        drop(here);
        assert!(drivers_elsewhere(&store)?.is_empty());
        Ok(())
    }

    /// A driver's end is waited on however it ends: one killed mid-run
    /// leaves its file, and the wait returns as the OS lets its lock go.
    #[test]
    fn a_drivers_end_is_waited_on_however_it_ends() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let paths = RunxPaths::resolve(&Default::default(), root.path());
        let store = crate::KernelStore::for_project(&paths)?;
        let path = lock_path(&paths, "run_a");
        fs::create_dir_all(path.parent().ok_or("a parent")?)?;
        // Held as a killed driver held it: nothing removes its file.
        let killed = File::create(&path)?;
        killed.lock()?;
        let name = drivers_elsewhere(&store)?
            .into_iter()
            .next()
            .ok_or("held by the driver")?;
        let waiting = std::thread::spawn({
            let store = std::sync::Arc::clone(&store);
            move || released(&store, &name)
        });
        drop(killed);
        waiting.join().map_err(|_| "the wait panicked")??;
        assert!(path.exists(), "a killed driver's file stays");
        assert!(drivers_elsewhere(&store)?.is_empty());
        Ok(())
    }

    #[test]
    fn a_lock_on_a_removed_file_is_taken_again() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let paths = RunxPaths::resolve(&Default::default(), root.path());
        let path = lock_path(&paths, "run_a");
        // A driver opened the file just before the one ending removed it,
        // and a third driver made the path anew.
        fs::create_dir_all(path.parent().ok_or("a parent")?)?;
        let stale = File::create(&path)?;
        fs::remove_file(&path)?;
        let lock = DriverLock::acquire(&paths, "run_a")?;
        assert!(names(&path, &lock.file)?);
        assert!(!names(&path, &stale)?, "the removed file is held by no one");
        assert!(matches!(
            DriverLock::acquire(&paths, "run_a"),
            Err(RunRecordError::Driven { .. })
        ));
        Ok(())
    }
}
