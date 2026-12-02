//! The lock a supervisor holds for its process's life. The OS releases it
//! however the supervisor ends, so a process whose lock is free has no
//! supervisor.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

const LOCK: &str = "lock";

/// A reader that checks the lock holds it for an instant; a supervisor
/// starting then waits this long for it.
const CONTENDED: Duration = Duration::from_secs(1);

/// Hold the lock of the process in `directory`; none while another
/// supervisor holds it. One a reader holds for an instant is waited for,
/// as the OS frees it, never in steps to look.
pub(super) fn hold(directory: &Path) -> io::Result<Option<File>> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join(LOCK))?;
    match file.try_lock() {
        Ok(()) => return Ok(Some(file)),
        Err(TryLockError::WouldBlock) => {}
        Err(TryLockError::Error(error)) => return Err(error),
    }
    let (taken, held) = mpsc::channel();
    // A lock taken once no one waits for it is let go as its sending fails.
    std::thread::spawn(move || {
        let _ = taken.send(file.lock().map(|()| file));
    });
    match held.recv_timeout(CONTENDED) {
        Ok(locked) => locked.map(Some),
        Err(_) => Ok(None),
    }
}

/// Whether the lock of the process in `directory` is free within `within`,
/// as whoever holds it lets go: its supervisor, once it recorded how the
/// process exited, or the driver following it.
pub(super) fn freed(directory: &Path, within: Duration) -> io::Result<bool> {
    let file = match OpenOptions::new().write(true).open(directory.join(LOCK)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
        file => file?,
    };
    let (free, freed) = mpsc::channel();
    std::thread::spawn(move || {
        if file.lock().is_ok() {
            drop(file);
            let _ = free.send(());
        }
    });
    Ok(freed.recv_timeout(within).is_ok())
}

/// Whether a supervisor holds the lock of the process in `directory`.
pub(super) fn held(directory: &Path) -> io::Result<bool> {
    let file = match OpenOptions::new().write(true).open(directory.join(LOCK)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        file => file?,
    };
    match file.try_lock() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(error)) => Err(error),
    }
}
