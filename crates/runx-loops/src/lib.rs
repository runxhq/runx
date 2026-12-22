//! Loops (the loop contract, `plans/0.12/contracts/loop.md`): named,
//! continuing jobs a workspace keeps. A loop calls one entry method of a
//! skill each time events wake it, and keeps everything it knows in two host
//! streams, its inbox and its record.
//!
//! This crate is the loop model alone, built on the runtime's public API so
//! the engine learns no loop (rules 1 to 3): the loop file, the streams and
//! their fold, the clock's occurrences, the claim that starts a wake's run in
//! the same commit, how a run's end settles the loop, and what a run may
//! propose. The always-on runx that drives loops is a host in the CLI.

mod clock;
mod context;
mod conversation;
mod edits;
mod feeds;
mod file;
mod goal;
mod history;
pub mod home;
mod pass;
mod proposals;
mod records;
mod recovery;
mod schedule;
mod state;
mod store;
mod today;
mod view;
mod webhooks;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use clock::{Due, next_after, now};
pub use conversation::Told;
pub use edits::{Edit, WrittenFile};
pub use feeds::{Feed, Polled, Sources};
pub use file::{
    Calls, DayZone, Goal, LOOPS_DIR, Late, LoopFile, LoopName, Memory, MemoryKind, MemoryLevel,
    Met, OnFailure, Policy, Span, Spend, Trigger, digest,
};
pub use pass::{Passed, PersonRunStart, stamp};
pub use proposals::{AskedLoop, GIVE_WHY, NewLoop};
pub use records::{Action, Away, Ending, GoalRun, HOST, InboxEvent, Proposal, RecordEvent, Window};
pub use recovery::ready_standalone_runs;
pub use schedule::{Coming, Range, run_wake, schedule_lanes};
pub use state::{
    Answer, Checking, Frontier, GoalFailure, GoalState, Last, LastCheck, Live, LoopState, Notice,
    OwedRevise, Pending, PersonRun, ProposedWake, Reservation, Status,
};
pub use today::today_part;
pub use view::{Host, Trouble, loop_view, loops_view};

use runx_runtime::orchestrator::LocalOrchestrator;
use runx_runtime::{At, HostName, HostStreamError, HostStreams, Read};

/// Why a loop act didn't happen.
#[derive(Debug, thiserror::Error)]
pub enum LoopError {
    #[error("loop time: {0}")]
    Time(#[from] jiff::Error),
    /// Something the person wrote doesn't validate, in its own words.
    #[error("{0}")]
    Invalid(String),
    #[error("there's no loop named {0} here: `runx loops` lists them")]
    Unknown(String),
    /// What the caller acted on, the loop's file or revision as it read
    /// them, isn't what's there now: read it again and decide afresh.
    #[error("loop {0} changed since it was read: read it again")]
    Moved(String),
    #[error("complete setup before starting this loop")]
    NeedsSetup(runx_contracts::views::LoopSetup),
    #[error("{0}")]
    Refused(String),
    /// What the person wrote is refused at one of its fields: a JSON pointer
    /// into a loop's file, `/calls` or `/on/2`, and `/loop` for its name, so
    /// a form shows why beside the field it's about.
    #[error("{why}")]
    At { field: String, why: String },
    #[error(transparent)]
    Streams(#[from] HostStreamError),
    #[error("{0}")]
    Runtime(String),
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
}

impl From<runx_runtime::KernelStoreError> for LoopError {
    fn from(error: runx_runtime::KernelStoreError) -> Self {
        Self::Streams(HostStreamError::Store(error))
    }
}

impl LoopError {
    /// The field of what the person wrote that this refuses, when it's one.
    #[must_use]
    pub fn field(&self) -> Option<&str> {
        match self {
            Self::At { field, .. } => Some(field),
            _ => None,
        }
    }

    pub(crate) fn at(field: impl Into<String>, why: impl std::fmt::Display) -> Self {
        Self::At {
            field: field.into(),
            why: why.to_string(),
        }
    }

    fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }

    fn json(context: &str, error: &serde_json::Error) -> Self {
        Self::Runtime(format!("{context}: {error}"))
    }
}

/// A loop's file as written: its bytes, and what they parse to.
struct Written {
    bytes: String,
    file: Result<LoopFile, LoopError>,
}

/// A host's word that it's giving way, going off or to a new binary: set
/// once, never taken back.
pub type GivingWay = Arc<std::sync::atomic::AtomicBool>;

/// The loops whose files the workspace at `cwd` holds in `loops/`, by
/// name, read without its store: what a workspace runx can't load still
/// shows it holds.
///
/// # Errors
///
/// Returns why `loops/` is there but can't be read.
pub fn written_names(cwd: &Path) -> Result<std::collections::BTreeSet<LoopName>, LoopError> {
    let mut names = std::collections::BTreeSet::new();
    let dir = cwd.join(LOOPS_DIR);
    match std::fs::read_dir(&dir) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry.map_err(|error| LoopError::io("reading loops/", error))?;
                let path = entry.path();
                if path.extension().and_then(|ext| ext.to_str()) == Some("yaml")
                    && let Some(name) = path
                        .file_stem()
                        .and_then(|stem| stem.to_str())
                        .and_then(|stem| LoopName::new(stem).ok())
                {
                    names.insert(name);
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(LoopError::io("reading loops/", error)),
    }
    Ok(names)
}

type DriveReport = Box<dyn FnOnce(Result<(), (String, Option<u64>)>)>;
type ObserveDrive = dyn Fn(&str) -> Option<DriveReport> + Send + Sync;

/// The loops of one workspace, and the acts on them.
pub struct Loops {
    env: BTreeMap<String, String>,
    cwd: PathBuf,
    streams: HostStreams,
    orchestrator: LocalOrchestrator,
    giving_way: Option<GivingWay>,
    observe_drive: Option<Box<ObserveDrive>>,
    /// The loop its host names the workspace's conversation, which answers
    /// what the person says to a loop that answers none.
    conversation: Option<LoopName>,
    /// The workspace's id, as its host's views name it.
    workspace_id: Option<String>,
    /// When its host last wasn't running, from and until.
    away: Option<(chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>)>,
}

impl Loops {
    /// The loops of the workspace at `cwd`, whose runs `orchestrator` runs.
    pub fn open(
        env: BTreeMap<String, String>,
        cwd: &Path,
        orchestrator: LocalOrchestrator,
    ) -> Result<Self, LoopError> {
        let host = HostName::new(records::HOST)?;
        let streams = HostStreams::open(&env, cwd, host)?;
        Ok(Self {
            env,
            cwd: cwd.to_path_buf(),
            streams,
            orchestrator,
            giving_way: None,
            observe_drive: None,
            conversation: None,
            workspace_id: None,
            away: None,
        })
    }

    /// These loops with `name` as the workspace's conversation, as their host
    /// names it: a message to a loop whose method answers none goes to it.
    #[must_use]
    pub fn conversing(mut self, name: LoopName) -> Self {
        self.conversation = Some(name);
        self
    }

    /// These loops with `id` as their workspace's, as their host's views name
    /// it: a run that answers the person reads a loop's view by it.
    #[must_use]
    pub fn identified(mut self, id: String) -> Self {
        self.workspace_id = Some(id);
        self
    }

    /// The loop its host names the workspace's conversation, if it names one.
    #[must_use]
    pub fn conversation(&self) -> Option<&LoopName> {
        self.conversation.as_ref()
    }

    /// These loops as a host serves them, `giving_way` set when it gives way,
    /// going off or to a new binary. A pass then settles what its runs
    /// finished with, claims no new wake and drives nothing on, and a run it
    /// drives admits no further step: each stays where it is, in its record,
    /// for the host that comes next to drive on.
    #[must_use]
    pub fn served(mut self, giving_way: GivingWay) -> Self {
        self.giving_way = Some(giving_way);
        self
    }

    /// Reserve each continuation where it is driven. Return None when
    /// another worker already owns that run. The returned callback
    /// receives confirmed progress or a failure immediately, even if a later
    /// sibling fails the pass. Failures include the observed execution
    /// sequence. A handoff without progress drops the callback.
    #[must_use]
    pub fn observing_drives(
        mut self,
        observe: impl Fn(&str) -> Option<DriveReport> + Send + Sync + 'static,
    ) -> Self {
        self.observe_drive = Some(Box::new(observe));
        self
    }

    /// These loops as a host serves them that wasn't running from `from`
    /// until `until`: a clock's wake that came due in between is late for
    /// that, and its event says so.
    #[must_use]
    pub fn away(
        mut self,
        from: chrono::DateTime<chrono::Utc>,
        until: chrono::DateTime<chrono::Utc>,
    ) -> Self {
        self.away = Some((from, until));
        self
    }

    /// The time its host wasn't running that `due` fell in.
    fn away_over(&self, due: chrono::DateTime<chrono::Utc>) -> Option<Away> {
        self.away
            .filter(|(from, until)| *from <= due && due <= *until)
            .map(|(from, until)| Away {
                from: stamp(from),
                until: stamp(until),
            })
    }

    fn giving_way(&self) -> bool {
        self.giving_way
            .as_ref()
            .is_some_and(|giving_way| giving_way.load(std::sync::atomic::Ordering::Acquire))
    }

    /// Drive a run under the host's word that it's giving way, so the run
    /// stops before its next step once it's given.
    fn driving<T>(&self, drive: impl FnOnce() -> T) -> T {
        match &self.giving_way {
            Some(giving_way) => runx_runtime::interrupt::while_working(giving_way, drive),
            None => drive(),
        }
    }

    #[must_use]
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// Every loop here at the moment `read` reads: each file in `loops/`,
    /// and each loop with a record whose file has gone, unless the person
    /// removed it, by name.
    ///
    /// # Errors
    ///
    /// Returns why `loops/` or a record couldn't be read.
    pub fn names(&self, read: &Read<'_>) -> Result<Vec<LoopName>, LoopError> {
        self.listed_names(read, false)
    }

    /// Include interrupted removals in normal host retry until settled.
    ///
    /// # Errors
    ///
    /// Returns why the loop directory or a record could not be read.
    pub fn host_names_now(&self) -> Result<Vec<LoopName>, LoopError> {
        self.moment(|read| self.listed_names(read, true))
    }

    fn listed_names(&self, read: &Read<'_>, host: bool) -> Result<Vec<LoopName>, LoopError> {
        let mut names = written_names(&self.cwd)?;
        for name in self.recorded_names(read)? {
            let state = self.state(read, &name)?;
            if !host && state.removing() {
                names.remove(&name);
                continue;
            }
            if !state.removed
                || (host
                    && (state.open_wakes().next().is_some()
                        || !state.people.is_empty()
                        || !state.unwritten.is_empty()
                        || state.goal.checking.is_some()))
            {
                names.insert(name);
            }
        }
        Ok(names.into_iter().collect())
    }

    // An explicitly removed loop leaves the listing, but its admitted
    // runs still belong to its record and cannot become standalone work.
    fn recorded_names(&self, read: &Read<'_>) -> Result<Vec<LoopName>, LoopError> {
        let mut names = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let keys = self
                .streams
                .keys(read, Some("record"), after.as_deref(), 500)?;
            let Some(last) = keys.last() else {
                break;
            };
            after = Some(last.clone());
            for key in &keys {
                if let Some(name) = key
                    .strip_suffix("/record")
                    .and_then(|name| LoopName::new(name).ok())
                {
                    names.push(name);
                }
            }
        }
        Ok(names)
    }

    /// The store the loops are kept in, by its key, and its position where
    /// `at` reads: a read at it holds every commit up to it.
    ///
    /// # Errors
    ///
    /// Returns why the store couldn't be read.
    pub fn position(&self, at: &impl At) -> Result<(String, u64), LoopError> {
        Ok(self.streams.position(at)?)
    }

    /// The loop's file as written now, its bytes and what they parse to.
    fn written(&self, name: &LoopName) -> Result<Option<Written>, LoopError> {
        let path = name.path(&self.cwd);
        match std::fs::read_to_string(&path) {
            Ok(bytes) => {
                let file = LoopFile::parse(bytes.as_bytes()).map_err(LoopError::from);
                Ok(Some(Written { bytes, file }))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(LoopError::io(format!("reading {}", path.display()), error)),
        }
    }
}
