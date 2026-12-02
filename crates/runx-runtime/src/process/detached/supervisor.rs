//! A detached process's supervisor: the runx binary run again as
//! `runx --runx-supervisor <project directory> <process id>`, in a session of
//! its own, holding the process's lock for its life. It runs the child its
//! record names with the environment it was itself given, writes the child's
//! output to its log as it arrives, applies what its mailbox brings, stops
//! the child at `max_seconds` when its start asked for a bound, and records
//! how it exited.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use runx_contracts::{ProcessExitReason, ProcessStream, TerminalSize};

use super::Processes;
use super::control::{Control, Mailbox};
use super::log::{LogWriter, Pending};
use super::record::Started;
use crate::process::ProcessSignal;

/// The first argument that runs the binary as a supervisor.
pub const SUPERVISOR_FLAG: &str = "--runx-supervisor";

/// How long a terminated process has to exit before it is killed.
pub(super) const STOP_GRACE: Duration = Duration::from_secs(5);

/// Supervise when `args`, the binary's arguments after its name, ask for it,
/// and return the exit code; none when they ask for anything else.
pub fn supervise_from_args(args: &[OsString]) -> Option<i32> {
    let (flag, rest) = args.split_first()?;
    #[cfg(unix)]
    if flag.as_os_str() == super::terminal::TERMINAL_FLAG {
        return Some(super::terminal::become_command(rest));
    }
    let ([project, id], true) = (rest, flag.as_os_str() == SUPERVISOR_FLAG) else {
        return None;
    };
    // A session of its own: no terminal's hangup or interrupt reaches it.
    #[cfg(unix)]
    let _ = rustix::process::setsid();
    let supervised = id
        .to_str()
        .ok_or_else(|| "the process id is not text".to_owned())
        .and_then(|id| supervise(Path::new(project), id));
    Some(i32::from(supervised.is_err()))
}

/// Supervise process `id` of the project at `project`, unless another
/// supervisor holds it or it already started.
pub(super) fn supervise(project: &Path, id: &str) -> Result<(), String> {
    let processes = Processes::at(project).map_err(|error| error.to_string())?;
    let directory = processes.directory(id).map_err(|error| error.to_string())?;
    let Some(_lock) = super::lock::hold(&directory).map_err(|error| error.to_string())? else {
        return Ok(());
    };
    let record = match processes.record(id).map_err(|error| error.to_string())? {
        Some(record) if record.confirmed.is_none() && record.exit.is_none() => record,
        _ => return Ok(()),
    };
    let log = Arc::new(Mutex::new(
        LogWriter::create(&directory.join("output")).map_err(|error| error.to_string())?,
    ));
    let mut mailbox = Mailbox::open(&directory).map_err(|error| error.to_string())?;
    let mut child = match Supervised::spawn(&record.started, &log) {
        Ok(child) => child,
        Err(error) => {
            let exit = super::record::failed(format!("it could not be started: {error}"));
            return processes
                .exited(&record, exit)
                .map_err(|error| error.to_string());
        }
    };
    let record = processes
        .confirmed(record, child.pid)
        .map_err(|error| error.to_string())?;
    // Its starter waits to hear it confirmed; nothing else is written here.
    let _ = writeln!(std::io::stdout()).and_then(|()| std::io::stdout().flush());
    let (status, reason) = child.run(
        &mut mailbox,
        &super::control::path(&directory),
        record.started.max_seconds,
    );
    child.finish();
    let exit = match status {
        Ok(status) => super::record::exit_of(&status, reason),
        Err(error) => super::record::failed(format!("its supervisor lost it: {error}")),
    };
    processes
        .exited(&record, exit)
        .map_err(|error| error.to_string())
}

/// A child under supervision: its pid, how input reaches it, and the threads
/// that copy its output to the log, each saying on `copied` as it ends.
struct Supervised {
    pid: u32,
    root: Root,
    input: mpsc::Sender<Vec<u8>>,
    readers: Vec<JoinHandle<()>>,
    copied: mpsc::Receiver<()>,
}

enum Root {
    Piped(crate::process::owned_process::OwnedProcess),
    #[cfg(unix)]
    Terminal(std::process::Child, super::terminal::Terminal),
}

impl Supervised {
    fn spawn(started: &Started, log: &Arc<Mutex<LogWriter>>) -> std::io::Result<Self> {
        match started.tty {
            Some(size) => Self::spawn_terminal(started, size, log),
            None => Self::spawn_piped(started, log),
        }
    }

    fn spawn_piped(started: &Started, log: &Arc<Mutex<LogWriter>>) -> std::io::Result<Self> {
        let mut command = Command::new(&started.command);
        command
            .args(&started.args)
            .current_dir(crate::process::child_process_cwd(Path::new(&started.cwd)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut process = crate::process::owned_process::OwnedProcess::spawn(command)?;
        let missing = || std::io::Error::other("a pipe was not captured");
        let stdin = process.take_stdin().ok_or_else(missing)?;
        let stdout = process.take_stdout().ok_or_else(missing)?;
        let stderr = process.take_stderr().ok_or_else(missing)?;
        let (done, copied) = mpsc::channel();
        Ok(Self {
            pid: process.id(),
            root: Root::Piped(process),
            input: feed(stdin),
            readers: vec![
                copy(stdout, ProcessStream::Stdout, log, done.clone()),
                copy(stderr, ProcessStream::Stderr, log, done),
            ],
            copied,
        })
    }

    #[cfg(unix)]
    fn spawn_terminal(
        started: &Started,
        size: TerminalSize,
        log: &Arc<Mutex<LogWriter>>,
    ) -> std::io::Result<Self> {
        let (terminal, child) = super::terminal::Terminal::spawn(started, size)?;
        let (done, copied) = mpsc::channel();
        Ok(Self {
            pid: child.id(),
            input: feed(terminal.writer()?),
            readers: vec![copy(terminal.reader()?, ProcessStream::Terminal, log, done)],
            root: Root::Terminal(child, terminal),
            copied,
        })
    }

    #[cfg(not(unix))]
    fn spawn_terminal(
        _started: &Started,
        _size: TerminalSize,
        _log: &Arc<Mutex<LogWriter>>,
    ) -> std::io::Result<Self> {
        Err(std::io::Error::other("a terminal needs a Unix host"))
    }

    /// Run until the child exits, applying what the mailbox at `mailed`
    /// brings, and stopping it at `max_seconds` when its start asked for a
    /// bound. It wakes as the child ends, as the mailbox is written, or at
    /// the next time it set, as the OS tells it, and looks at all three.
    fn run(
        &mut self,
        mailbox: &mut Mailbox,
        mailed: &Path,
        max_seconds: Option<u64>,
    ) -> (std::io::Result<ExitStatus>, ProcessExitReason) {
        let deadline = max_seconds
            .and_then(|seconds| Instant::now().checked_add(Duration::from_secs(seconds)));
        let mut wakes = match Wakes::watch(self.pid, mailed) {
            Ok(wakes) => wakes,
            Err(error) => return (Err(error), ProcessExitReason::Failed),
        };
        // When it was asked to stop, why, and when it's killed if it hasn't;
        // none once it was.
        let mut stopping: Option<(Option<Instant>, ProcessExitReason)> = None;
        let mut written = BTreeSet::new();
        loop {
            match self.try_wait() {
                Ok(Some(status)) => {
                    return (
                        Ok(status),
                        stopping.map_or(ProcessExitReason::Exited, |(_, reason)| reason),
                    );
                }
                Ok(None) => {}
                Err(error) => return (Err(error), ProcessExitReason::Failed),
            }
            for control in mailbox.take().unwrap_or_default() {
                match control {
                    // A write sent again under its call is applied once.
                    Control::Write { call, input } => {
                        if call.is_none_or(|call| written.insert(call)) {
                            let _ = self.input.send(input.into_bytes());
                        }
                    }
                    Control::Resize { rows, cols } => self.resize(TerminalSize { rows, cols }),
                    Control::Stop if stopping.is_none() => {
                        self.signal(ProcessSignal::Terminate);
                        stopping = Some((
                            Some(Instant::now() + STOP_GRACE),
                            ProcessExitReason::Stopped,
                        ));
                    }
                    Control::Stop => {}
                }
            }
            let now = Instant::now();
            if stopping.is_none() && deadline.is_some_and(|deadline| now >= deadline) {
                self.signal(ProcessSignal::Terminate);
                stopping = Some((Some(now + STOP_GRACE), ProcessExitReason::TimedOut));
            }
            if let Some((kill_at, _)) = &mut stopping
                && kill_at.is_some_and(|at| now >= at)
            {
                self.signal(ProcessSignal::Force);
                *kill_at = None;
            }
            let next = match stopping {
                Some((kill_at, _)) => kill_at,
                None => deadline,
            };
            if let Err(error) = wakes.wait(next.map(|at| at.saturating_duration_since(now))) {
                return (Err(error), ProcessExitReason::Failed);
            }
        }
    }

    /// Once the child has exited, its process group goes with it, and its
    /// output is copied to the end.
    fn finish(self) {
        let Self {
            pid,
            root,
            input,
            readers,
            copied,
        } = self;
        drop(input);
        crate::process::signal_process_group_id(pid, ProcessSignal::Terminate);
        // Each reader says as it ends: they're waited on, not looked at.
        let mut left = readers.len();
        let mut copied_within = |within: Duration| {
            let until = Instant::now() + within;
            while left > 0 {
                if copied
                    .recv_timeout(until.saturating_duration_since(Instant::now()))
                    .is_err()
                {
                    return false;
                }
                left -= 1;
            }
            true
        };
        if !copied_within(STOP_GRACE) {
            crate::process::signal_process_group_id(pid, ProcessSignal::Force);
            copied_within(Duration::from_secs(1));
        }
        drop(readers);
        drop(root);
    }

    fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        match &mut self.root {
            Root::Piped(process) => process.wait_timeout(Duration::ZERO),
            #[cfg(unix)]
            Root::Terminal(child, _) => child.try_wait(),
        }
    }

    fn signal(&mut self, signal: ProcessSignal) {
        match &mut self.root {
            Root::Piped(process) => {
                let _ = process.signal(signal);
            }
            #[cfg(unix)]
            Root::Terminal(child, _) => {
                if !crate::process::signal_process_group_id(child.id(), signal) {
                    let _ = child.kill();
                }
            }
        }
    }

    fn resize(&self, size: TerminalSize) {
        #[cfg(unix)]
        if let Root::Terminal(_, terminal) = &self.root {
            let _ = terminal.resize(size);
        }
        #[cfg(not(unix))]
        let _ = size;
    }
}

/// A thread that feeds what arrives to the child's input, so a child that
/// stops reading never blocks its supervisor.
fn feed(mut input: impl Write + Send + 'static) -> mpsc::Sender<Vec<u8>> {
    let (sender, receiver) = mpsc::channel::<Vec<u8>>();
    thread::spawn(move || {
        for bytes in receiver {
            if input
                .write_all(&bytes)
                .and_then(|()| input.flush())
                .is_err()
            {
                return;
            }
        }
    });
    sender
}

/// A thread that copies one stream of the child's output to the log as it
/// arrives, holding back a character split across reads until it is whole.
fn copy(
    mut output: impl Read + Send + 'static,
    stream: ProcessStream,
    log: &Arc<Mutex<LogWriter>>,
    done: mpsc::Sender<()>,
) -> JoinHandle<()> {
    let log = Arc::clone(log);
    thread::spawn(move || {
        let _said = Said(done);
        let mut buffer = [0_u8; 8192];
        let mut pending = Pending::default();
        loop {
            let count = match output.read(&mut buffer) {
                Ok(0) | Err(_) => 0,
                Ok(count) => count,
            };
            let bytes = match count {
                0 => pending.rest(),
                count => pending.whole(&buffer[..count]),
            };
            if !bytes.is_empty()
                && let Ok(mut log) = log.lock()
            {
                let _ = log.append(stream, &bytes);
            }
            if count == 0 {
                return;
            }
        }
    })
}

/// Says on its sender as it drops, however the thread holding it ends.
struct Said(mpsc::Sender<()>);

impl Drop for Said {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

/// What the supervisor wakes for: its child's end and its mailbox's writes,
/// as the OS tells of them, never in steps to look.
#[cfg(unix)]
struct Wakes(crate::process::exits::EndOrWrite);

#[cfg(unix)]
impl Wakes {
    fn watch(pid: u32, mailbox: &Path) -> std::io::Result<Self> {
        crate::process::exits::EndOrWrite::watch(pid, mailbox).map(Self)
    }

    fn wait(&mut self, within: Option<Duration>) -> std::io::Result<()> {
        self.0.wait(within)
    }
}

/// Windows tells a process's end through its handle, which a thread of its
/// own waits on, and a file's writes through the OS's watch of its folder.
/// Each is heard as a word on one channel; a handle that can't be waited on
/// is said there as why.
#[cfg(windows)]
struct Wakes {
    heard: mpsc::Receiver<Option<std::io::Error>>,
    ended: Arc<std::sync::atomic::AtomicBool>,
    /// The watch of the mailbox, held while it's watched.
    _mailbox: notify::RecommendedWatcher,
}

#[cfg(windows)]
impl Wakes {
    fn watch(pid: u32, mailbox: &Path) -> std::io::Result<Self> {
        use notify::Watcher as _;
        use std::sync::atomic::{AtomicBool, Ordering};
        // The supervisor holds its child's own handle, so its id names no
        // other process while this one is opened.
        let process = winsafe::HPROCESS::OpenProcess(winsafe::co::PROCESS::SYNCHRONIZE, false, pid)
            .map_err(std::io::Error::other)?;
        let (tell, heard) = mpsc::channel();
        let ended = Arc::new(AtomicBool::new(false));
        let (told, ending) = (tell.clone(), Arc::clone(&ended));
        thread::spawn(move || {
            let said = match process.WaitForSingleObject(None) {
                Ok(_) => {
                    ending.store(true, Ordering::Release);
                    None
                }
                Err(error) => Some(std::io::Error::other(error)),
            };
            let _ = told.send(said);
        });
        let mut watcher = notify::recommended_watcher(move |_| {
            let _ = tell.send(None);
        })
        .map_err(std::io::Error::other)?;
        watcher
            .watch(mailbox, notify::RecursiveMode::NonRecursive)
            .map_err(std::io::Error::other)?;
        Ok(Self {
            heard,
            ended,
            _mailbox: watcher,
        })
    }

    /// Block until the child ends, the mailbox is written, or `within`
    /// passes; at once once the child has ended. What came with it is taken
    /// too, so the next wait waits for what's new.
    fn wait(&mut self, within: Option<Duration>) -> std::io::Result<()> {
        let first = if self.ended.load(std::sync::atomic::Ordering::Acquire) {
            None
        } else {
            match within {
                Some(within) => self.heard.recv_timeout(within).ok(),
                None => self.heard.recv().ok(),
            }
        };
        match first
            .into_iter()
            .chain(self.heard.try_iter())
            .flatten()
            .next()
        {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}
