//! A run's driver lock: whether a process is driving a run now.
//!
//! Whatever drives a run, however it was started or named, holds an
//! exclusive lock on `.runx/drivers/<digest>.lock` while it does, which the
//! OS releases however the process ends: a run's binding takes it, and so
//! does a close. A second driver is refused before it runs a step, in this
//! process or another. A reader looking whether a driver holds it holds it
//! shared for as long as it looks, and a driver that finds only that tries
//! again, so a look never refuses a driver. A driver that ends normally
//! removes the file while it still holds the lock; one that is killed or
//! interrupted leaves it unlocked, and the run's next driver takes it. A
//! driver that locked a file another driver had just removed holds nothing,
//! so after locking it checks that the path still names the file it locked,
//! and takes the path again if not: two drivers can never hold one run
//! across a handoff. The lock is also the liveness signal a host waits on
//! after a restart.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

use super::RunRecordError;
use crate::paths::RunxPaths;

#[derive(Debug)]
pub struct DriverLock {
    file: File,
    path: PathBuf,
    run_id: String,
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
                    return Ok(Self {
                        file,
                        path,
                        run_id: run_id.to_owned(),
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

/// The runs a process drives now in the project `store` is kept in, each by
/// the name of its driver's lock file: what every run shows of whether it's
/// driven, observed at once. A driver that ends with no commit, killed or
/// interrupted, says so only here.
///
/// # Errors
///
/// Returns why the drivers' directory, or a lock in it, couldn't be read.
pub fn drivers_held(store: &crate::KernelStore) -> io::Result<std::collections::BTreeSet<String>> {
    let entries = match fs::read_dir(drivers(&store.project_dir())) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(error) => return Err(error),
    };
    let mut held = std::collections::BTreeSet::new();
    for entry in entries {
        let path = entry?.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "lock")
            && lock_held(&path)?
            && let Some(name) = path.file_stem().and_then(|name| name.to_str())
        {
            held.insert(name.to_owned());
        }
    }
    Ok(held)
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

    /// Every run a process drives now is observed at once, and a driver
    /// killed with no commit leaves its file unlocked: driven by none.
    #[test]
    fn the_drivers_held_are_observed_at_once() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let paths = RunxPaths::resolve(&Default::default(), root.path());
        let store = crate::KernelStore::for_project(&paths)?;
        assert!(drivers_held(&store)?.is_empty(), "no driver yet");
        let lock = DriverLock::acquire(&paths, "run_a")?;
        let killed = lock_path(&paths, "run_b");
        File::create(&killed)?;
        let held = drivers_held(&store)?;
        assert_eq!(held.len(), 1);
        assert!(
            held.iter()
                .all(|name| lock_path(&paths, "run_a").ends_with(format!("{name}.lock")))
        );
        drop(lock);
        assert!(drivers_held(&store)?.is_empty());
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
