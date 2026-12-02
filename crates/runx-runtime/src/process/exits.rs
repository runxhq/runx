//! A process's end, as the OS tells of it, for a process that ends with
//! another it serves: a pidfd on Linux, a kqueue on macOS and the BSDs. One
//! that waits wakes as the process ends, never in steps to look. Windows
//! needs none: a child there is in a job that closes with runx.

use std::io;
use std::path::Path;
use std::time::Duration;

/// A watch on one process's end, begun.
pub(crate) struct Exit(os::Watch);

impl Exit {
    /// Watch process `pid`'s end: none when it has already ended.
    ///
    /// # Errors
    ///
    /// Returns why the OS can't watch it, as a Linux before 5.3 can't.
    pub(crate) fn watch(pid: u32) -> io::Result<Option<Self>> {
        Ok(os::watch(pid)?.map(Self))
    }

    /// Block until the process has ended, or `within` passes: whether it
    /// ended.
    ///
    /// # Errors
    ///
    /// Returns why the watch failed.
    pub(crate) fn wait(self, within: Option<Duration>) -> io::Result<bool> {
        self.0.wait(within)
    }
}

/// Watch for the end of the process that started this one, say so through
/// `began` once the watch began, then block until that process has ended:
/// true once it has, now or before, and false at once for a process
/// started by init, which has none to outlive.
///
/// # Errors
///
/// Returns why the OS can't watch it, before `began` is called.
pub(crate) fn parent(began: impl FnOnce()) -> io::Result<bool> {
    let parent = std::os::unix::process::parent_id();
    if parent <= 1 {
        began();
        return Ok(false);
    }
    let watched = Exit::watch(parent)?;
    began();
    // Begun, then checked: a parent that ended before the watch began left
    // this process another's, and its pid may name another process now.
    if std::os::unix::process::parent_id() != parent {
        return Ok(true);
    }
    match watched {
        Some(exit) => exit.wait(None),
        None => Ok(true),
    }
}

/// Whether process `pid` ended within `within`, as the OS tells it: at once
/// when it already had.
///
/// # Errors
///
/// Returns why the OS can't watch it.
pub fn ended_within(pid: u32, within: Duration) -> io::Result<bool> {
    match Exit::watch(pid)? {
        Some(exit) => exit.wait(Some(within)),
        None => Ok(true),
    }
}

/// A child's end and a file's writes, waited on at once, with a time to
/// wake by: what a supervisor wakes for, never in steps to look.
pub(crate) struct EndOrWrite(os::EndOrWrite);

impl EndOrWrite {
    /// Watch process `pid`'s end and `file`'s writes.
    ///
    /// # Errors
    ///
    /// Returns why the OS can't watch either.
    pub(crate) fn watch(pid: u32, file: &Path) -> io::Result<Self> {
        os::EndOrWrite::watch(pid, file).map(Self)
    }

    /// Block until the process ends, the file is written, or `within`
    /// passes; at once once the process has ended. Whoever wakes looks at
    /// both.
    ///
    /// # Errors
    ///
    /// Returns why the watch failed.
    pub(crate) fn wait(&mut self, within: Option<Duration>) -> io::Result<()> {
        self.0.wait(within)
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod os {
    use std::io;
    use std::path::Path;
    use std::time::{Duration, Instant};

    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use rustix::fd::OwnedFd;
    use rustix::fs::inotify;
    use rustix::process::{Pid, PidfdFlags, pidfd_open};

    pub(super) struct Watch(OwnedFd);

    /// A pidfd, none once the process has ended, and an inotify on the file.
    pub(super) struct EndOrWrite {
        end: Option<OwnedFd>,
        writes: OwnedFd,
    }

    impl EndOrWrite {
        pub(super) fn watch(pid: u32, file: &Path) -> io::Result<Self> {
            let end = watch(pid)?.map(|Watch(fd)| fd);
            let writes =
                inotify::init(inotify::CreateFlags::CLOEXEC | inotify::CreateFlags::NONBLOCK)?;
            inotify::add_watch(&writes, file, inotify::WatchFlags::MODIFY)?;
            Ok(Self { end, writes })
        }

        pub(super) fn wait(&mut self, within: Option<Duration>) -> io::Result<()> {
            let Some(end) = &self.end else {
                return Ok(());
            };
            let timeout = within
                .map(Timespec::try_from)
                .transpose()
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "too long a wait"))?;
            let mut ready = [
                PollFd::new(end, PollFlags::IN),
                PollFd::new(&self.writes, PollFlags::IN),
            ];
            match poll(&mut ready, timeout.as_ref()) {
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(error) => return Err(error.into()),
            }
            // What it heard of the file is drained, so it wakes for the next.
            let mut heard = [0_u8; 4096];
            while let Ok(read) = rustix::io::read(&self.writes, &mut heard)
                && read > 0
            {}
            Ok(())
        }
    }

    pub(super) fn watch(pid: u32) -> io::Result<Option<Watch>> {
        let pid = i32::try_from(pid)
            .ok()
            .and_then(Pid::from_raw)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not a process id"))?;
        match pidfd_open(pid, PidfdFlags::empty()) {
            Ok(fd) => Ok(Some(Watch(fd))),
            Err(rustix::io::Errno::SRCH) => Ok(None),
            Err(rustix::io::Errno::NOSYS) => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "this Linux can't tell a process's end: runx needs Linux 5.3 or later",
            )),
            Err(error) => Err(error.into()),
        }
    }

    impl Watch {
        pub(super) fn wait(self, within: Option<Duration>) -> io::Result<bool> {
            // A pidfd reads ready once its process ends.
            let by = within.map(|within| Instant::now() + within);
            loop {
                let timeout = by
                    .map(|by| Timespec::try_from(by.saturating_duration_since(Instant::now())))
                    .transpose()
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "too long a wait"))?;
                let mut ready = [PollFd::new(&self.0, PollFlags::IN)];
                match poll(&mut ready, timeout.as_ref()) {
                    Ok(ready) => return Ok(ready > 0),
                    Err(rustix::io::Errno::INTR) => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
    }
}

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "dragonfly"
))]
mod os {
    use std::io;
    use std::path::Path;
    use std::time::{Duration, Instant};

    use kqueue::{EventData, EventFilter, FilterFlag, Proc, Watcher};

    pub(super) struct Watch(Watcher);

    /// One kqueue on the process's end and the file's writes, and whether
    /// the process has ended.
    pub(super) struct EndOrWrite {
        watcher: Watcher,
        /// The file, held open while it's watched.
        _file: std::fs::File,
        ended: bool,
    }

    impl EndOrWrite {
        pub(super) fn watch(pid: u32, file: &Path) -> io::Result<Self> {
            let opened = std::fs::File::open(file)?;
            let mut watcher = Watcher::new()?;
            watcher.add_file(
                &opened,
                EventFilter::EVFILT_VNODE,
                FilterFlag::NOTE_WRITE | FilterFlag::NOTE_EXTEND,
            )?;
            let pid = i32::try_from(pid)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "not a process id"))?;
            watcher.add_pid(pid, EventFilter::EVFILT_PROC, FilterFlag::NOTE_EXIT)?;
            let ended = match watcher.watch() {
                Ok(()) => false,
                Err(error)
                    if error.raw_os_error() == Some(rustix::io::Errno::SRCH.raw_os_error()) =>
                {
                    true
                }
                Err(error) => return Err(error),
            };
            Ok(Self {
                watcher,
                _file: opened,
                ended,
            })
        }

        pub(super) fn wait(&mut self, within: Option<Duration>) -> io::Result<()> {
            if self.ended {
                return Ok(());
            }
            if let Some(event) = self.watcher.poll_forever(within)
                && matches!(event.data, EventData::Proc(Proc::Exit(_)))
            {
                self.ended = true;
            }
            Ok(())
        }
    }

    pub(super) fn watch(pid: u32) -> io::Result<Option<Watch>> {
        let pid = i32::try_from(pid)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "not a process id"))?;
        let mut watcher = Watcher::new()?;
        watcher.add_pid(pid, EventFilter::EVFILT_PROC, FilterFlag::NOTE_EXIT)?;
        match watcher.watch() {
            Ok(()) => Ok(Some(Watch(watcher))),
            Err(error) if error.raw_os_error() == Some(rustix::io::Errno::SRCH.raw_os_error()) => {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    impl Watch {
        pub(super) fn wait(self, within: Option<Duration>) -> io::Result<bool> {
            let by = within.map(|within| Instant::now() + within);
            loop {
                let left = by.map(|by| by.saturating_duration_since(Instant::now()));
                match self.0.poll_forever(left) {
                    Some(event) if matches!(event.data, EventData::Proc(Proc::Exit(_))) => {
                        return Ok(true);
                    }
                    Some(_) => {}
                    None if left.is_some() => return Ok(false),
                    None => {}
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::Exit;

    /// A watch wakes as its process ends, and one begun on a process that
    /// has ended is none.
    #[test]
    fn a_watch_wakes_as_its_process_ends() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let exit = Exit::watch(child.id()).unwrap().unwrap();
        let (ended, waited) = std::sync::mpsc::channel();
        std::thread::spawn(move || ended.send(exit.wait(None).ok()));
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(waited.recv().ok(), Some(Some(true)));
        assert!(Exit::watch(child.id()).unwrap().is_none());
    }
}
