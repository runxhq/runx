//! How a run stands (the workspace model's one owner of it): what every
//! reader shows of a run, from its record, held as a model of its history
//! ([`crate::kernel::read_model`]) and worked out again when its record
//! moves. Whether a driver holds it now is read as it's shown, never held.

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use runx_contracts::{
    ResolutionRequest, RunOutcome, RunReadSummary, RunState, WaitedRequest, WaitedTurn,
};

use super::read::{Leaving, RunChanges, claims, invalid, others_turns, reason, stop};
use super::{
    RunEvent, RunRecordError, Started, Stranded, driven, held, standing, standing_event,
    stopped_why, truthful, validate_run_id, waiting_requests,
};
use crate::kernel::read_model::{Reducer, pull};
use crate::kernel::store::KernelStore;
use crate::paths::RunxPaths;

/// How a run stands: its summary, with whether a driver holds it now, and
/// what it waits on, each request once.
#[derive(Clone, Debug, PartialEq)]
pub struct RunStanding {
    pub run: RunReadSummary,
    /// Each request it waits on, its own and its tree's.
    pub waiting: Vec<WaitedRequest>,
    /// The turns it waits on that a driver other than its own works.
    pub turns: Vec<WaitedTurn>,
    /// The request its step is held on, while it's paused.
    pub pending_request_id: Option<String>,
    /// What stopped it short, as its record holds it.
    pub stopped: Option<crate::Failure>,
}

/// What a host judges a run by beside how it stands, read only where its
/// state needs it: while it's stopped or paused, whether this runx can go on
/// with it; while it's paused, whether a person's answer waits for a driver;
/// once it's sealed, what its tree changed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunJudged {
    pub stranded: Option<Stranded>,
    pub answered: bool,
    pub changes: RunChanges,
}

/// What a run waits on, as its record and its driver's lock say now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunWaits {
    /// A driver is working it.
    Driving,
    /// A person's answer: an approval, a question, a purchase, setup, or
    /// the acknowledgement a claimed call that never settled waits on.
    Person,
    /// A time runx keeps: a script's wait or a bounded retry.
    Until(DateTime<Utc>),
    /// runx finding out how an effect of its sealed run ended.
    Reconciling,
    /// A model's turn.
    Turn,
    /// The person answered, and their answer waits for a driver.
    Answered,
    /// An earlier runx started it with an act under way: it goes on only
    /// under that runx, and only the person's close ends it.
    Stranded,
    /// No driver, and it never paused: its process died mid-run.
    Orphaned,
    /// It's sealed, and nothing it changed is unknown.
    Ended,
}

/// Whether `request` is the person's to answer: an input, an approval, a
/// purchase or setup, and a claimed call that never settled once nothing
/// drives its run, since it goes again only on the person's acknowledgement
/// (`host_protocol.rs`). While a driver holds the run, its claimed call is
/// being worked: a driver reconciles a claim by its evidence before it asks.
/// A bounded retry and a script's wait are runx's own, and a model's turn is
/// its host's to drive.
#[must_use]
pub const fn persons(request: &ResolutionRequest, driven: bool) -> bool {
    match request {
        ResolutionRequest::Input { .. }
        | ResolutionRequest::Approval { .. }
        | ResolutionRequest::Purchase { .. }
        | ResolutionRequest::Setup { .. } => true,
        ResolutionRequest::Retry {
            retry_after_seconds: 0,
            ..
        } => !driven,
        ResolutionRequest::Retry { .. }
        | ResolutionRequest::Turn { .. }
        | ResolutionRequest::Wait { .. } => false,
    }
}

impl RunStanding {
    /// What it waits on now, as `judged`, which [`run_judged`] read of it,
    /// says. A person's request outranks a model's turn, which outranks a
    /// time; a run whose waits name none waits on the person, who alone can
    /// tell it more.
    #[must_use]
    pub fn waits(&self, judged: &RunJudged) -> RunWaits {
        let driven = self.run.driven;
        match self.run.state {
            RunState::Running => RunWaits::Driving,
            RunState::Stopped if judged.stranded.is_some() => RunWaits::Stranded,
            RunState::Stopped => RunWaits::Orphaned,
            RunState::Paused if driven => RunWaits::Driving,
            RunState::Paused if judged.stranded.is_some() => RunWaits::Stranded,
            RunState::Paused if judged.answered => RunWaits::Answered,
            RunState::Paused => {
                let mut waits = None;
                for waited in &self.waiting {
                    let this = if persons(&waited.request, driven) {
                        RunWaits::Person
                    } else {
                        match &waited.request {
                            ResolutionRequest::Wait { until, .. } => {
                                DateTime::from_timestamp_millis(*until)
                                    .map_or(RunWaits::Person, RunWaits::Until)
                            }
                            ResolutionRequest::Retry {
                                retry_after_seconds,
                                ..
                            } => DateTime::parse_from_rfc3339(self.run.updated_at.as_str())
                                .ok()
                                .and_then(|at| {
                                    at.with_timezone(&Utc).checked_add_signed(Duration::seconds(
                                        i64::try_from(*retry_after_seconds).unwrap_or(i64::MAX),
                                    ))
                                })
                                .map_or(RunWaits::Person, RunWaits::Until),
                            ResolutionRequest::Turn { .. } => RunWaits::Turn,
                            _ => RunWaits::Person,
                        }
                    };
                    waits = Some(outranks(waits, this));
                }
                // A turn another driver works is a model's turn all the same.
                if !self.turns.is_empty() {
                    waits = Some(outranks(waits, RunWaits::Turn));
                }
                waits.unwrap_or(RunWaits::Person)
            }
            RunState::Sealed if judged.changes.unknown > 0 => RunWaits::Reconciling,
            RunState::Sealed => RunWaits::Ended,
        }
    }
}

/// Which of two waits a run waits on: the person's outranks a model's turn,
/// which outranks a time, the sooner of two times first.
fn outranks(waits: Option<RunWaits>, this: RunWaits) -> RunWaits {
    match (waits, this) {
        (Some(RunWaits::Person), _) | (_, RunWaits::Person) => RunWaits::Person,
        (Some(RunWaits::Turn), _) | (_, RunWaits::Turn) => RunWaits::Turn,
        (Some(RunWaits::Until(left)), RunWaits::Until(right)) => {
            RunWaits::Until(if left.timestamp_millis() <= right.timestamp_millis() {
                left
            } else {
                right
            })
        }
        (_, this) => this,
    }
}

/// How run `run_id` of the workspace at `cwd` stands.
///
/// # Errors
///
/// Returns that there's no such run, or why its record couldn't be read.
pub fn run_standing(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
) -> Result<RunStanding, RunRecordError> {
    let paths = RunxPaths::resolve(env, cwd);
    let store = KernelStore::for_project(&paths)?;
    standing_in(&store, &paths, validate_run_id(run_id)?, bound(env))
        .and_then(|standing| standing.ok_or_else(|| unknown(run_id)))
}

/// How run `run_id` of `store` stands, read in the paths `paths` give it;
/// none for a stream that isn't a run's. `bound` bounds how many runs'
/// standings are kept.
pub(super) fn standing_in(
    store: &Arc<KernelStore>,
    paths: &RunxPaths,
    run_id: &str,
    bound: usize,
) -> Result<Option<RunStanding>, RunRecordError> {
    let stood = pull(&Standings, store, &run_id.to_owned(), bound)?;
    let Some(stood) = stood.as_ref() else {
        return Ok(None);
    };
    let started = &stood.started;
    // A run's lock is read only where it can change what's shown: a run
    // recorded running stops when nothing drives it, and a paused run's
    // driver works what it waits on.
    let driven =
        matches!(stood.state, RunState::Running | RunState::Paused) && driven(paths, run_id)?;
    let state = truthful(stood.state, driven);
    Ok(Some(RunStanding {
        run: RunReadSummary {
            run_id: run_id.into(),
            skill: started.skill.as_str().into(),
            skill_path: paths
                .named(std::path::Path::new(&started.skill_path))
                .into(),
            method: started.method.as_str().into(),
            state,
            outcome: stood.outcome,
            package_digest: started.package_digest.as_str().into(),
            closure_digest: started.closure_digest.as_str().into(),
            driver: started.driver,
            receipt_id: stood.receipt_id.as_deref().map(Into::into),
            why: stood
                .stop
                .as_ref()
                .map(ToString::to_string)
                .or_else(|| (state == RunState::Stopped).then(|| stopped_why(run_id)))
                .map(reason),
            driven,
            created_at: started.created_at.as_str().into(),
            updated_at: stood.updated_at.as_str().into(),
        },
        waiting: stood.waiting.clone(),
        turns: stood.turns.clone(),
        pending_request_id: stood.pending_request_id.clone(),
        stopped: stood.stop.clone(),
    }))
}

fn unknown(run_id: &str) -> RunRecordError {
    RunRecordError::UnknownRun {
        run_id: run_id.to_owned(),
    }
}

/// How many models of each kind this process keeps of a store's runs.
pub(super) fn bound(env: &BTreeMap<String, String>) -> usize {
    let held = crate::settings::Count::HeldModels
        .read(env)
        .unwrap_or_else(|_| crate::settings::Count::HeldModels.default_count());
    usize::try_from(held.get()).unwrap_or(usize::MAX)
}

/// A run's standing as its record holds it, before whether anything drives
/// it is read.
#[derive(Clone, Debug)]
pub(super) struct Stood {
    /// How it started.
    started: Box<Started>,
    /// When its latest event, an answer among them, was committed.
    updated_at: String,
    state: RunState,
    outcome: Option<RunOutcome>,
    receipt_id: Option<String>,
    /// What stopped it short.
    stop: Option<crate::Failure>,
    waiting: Vec<WaitedRequest>,
    turns: Vec<WaitedTurn>,
    pending_request_id: Option<String>,
}

/// The reducer of a run's standing: worked out again from its record, in
/// one snapshot, each time something it read moves.
struct Standings;

impl Reducer for Standings {
    const NAME: &'static str = "run.standing";
    type Key = String;
    /// None for a stream that isn't a run's.
    type Model = Option<Stood>;
    type Error = RunRecordError;

    fn advance(
        &self,
        store: &Arc<KernelStore>,
        run_id: &String,
        stood: &mut Option<Stood>,
        _from: u64,
        _to: u64,
    ) -> Result<(), RunRecordError> {
        *stood = stood_in(store, run_id)?;
        Ok(())
    }
}

fn stood_in(store: &Arc<KernelStore>, run_id: &str) -> Result<Option<Stood>, RunRecordError> {
    let Some(first) = store.first::<RunEvent>(run_id)? else {
        return Ok(None);
    };
    let RunEvent::Started(started) = first.event else {
        return Ok(None);
    };
    // An admitted answer updates the run but leaves it where it waits.
    let updated_at = store
        .latest::<RunEvent>(run_id)?
        .ok_or_else(|| unknown(run_id))?
        .committed_at;
    let latest = standing_event(store, run_id)?.ok_or_else(|| unknown(run_id))?;
    let (state, outcome, receipt_id) = standing(&latest.event);
    let waiting = waiting_requests(store, run_id)?
        .into_iter()
        .map(|pending| {
            let request: ResolutionRequest = serde_json::to_value(&pending.value)
                .and_then(serde_json::from_value)
                .map_err(|error| invalid(run_id, format!("a waited request: {error}")))?;
            Ok(WaitedRequest {
                address: pending.id.into(),
                request_digest: pending.digest.into(),
                request,
            })
        })
        .collect::<Result<Vec<_>, RunRecordError>>()?;
    let (waiting, turns) = others_turns(store, run_id, started.driver, waiting)?;
    let pending_request_id = match latest.event {
        RunEvent::Suspended(_) | RunEvent::SetupChanged(_) | RunEvent::Started(_)
            if state == RunState::Paused =>
        {
            held(store, run_id)?.map(|held| held.request.id)
        }
        _ => None,
    };
    Ok(Some(Stood {
        stop: stop(store, run_id, &latest.event)?,
        started,
        updated_at,
        state,
        outcome,
        receipt_id,
        waiting,
        turns,
        pending_request_id,
    }))
}

/// What a host judges run `run_id` of the workspace at `cwd` by, given how
/// it stands: what its state needs, held as a model of its record and worked
/// out again as that moves.
///
/// # Errors
///
/// Returns why the run's record couldn't be read.
pub fn run_judged(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    standing: &RunStanding,
) -> Result<RunJudged, RunRecordError> {
    // Whether a driver holds it is read, never held: a paused run a driver
    // holds is being worked, and a running one needs nothing judged.
    match standing.run.state {
        RunState::Running => return Ok(RunJudged::default()),
        RunState::Paused if standing.run.driven => return Ok(RunJudged::default()),
        _ => {}
    }
    let paths = RunxPaths::resolve(env, cwd);
    let store = KernelStore::for_project(&paths)?;
    let run_id = standing.run.run_id.as_str();
    Ok((*pull(&Judgings, &store, &run_id.to_owned(), bound(env))?).clone())
}

/// The reducer of what a host judges a run by: worked out again from its
/// record, in one snapshot, each time something it read moves, for the
/// state the record holds it in.
struct Judgings;

impl Reducer for Judgings {
    const NAME: &'static str = "run.judged";
    type Key = String;
    type Model = RunJudged;
    type Error = RunRecordError;

    fn advance(
        &self,
        store: &Arc<KernelStore>,
        run_id: &String,
        judged: &mut RunJudged,
        _from: u64,
        _to: u64,
    ) -> Result<(), RunRecordError> {
        let latest = standing_event(store, run_id)?.ok_or_else(|| unknown(run_id))?;
        let (state, ..) = standing(&latest.event);
        *judged = RunJudged {
            stranded: if matches!(state, RunState::Running | RunState::Paused) {
                super::RunLog::open(Arc::clone(store), run_id)?.stranded()?
            } else {
                None
            },
            answered: state == RunState::Paused
                && crate::execution::skill_front::answer_waits(Arc::clone(store), run_id)
                    .map_err(|error| invalid(run_id, error.to_string()))?,
            changes: if state == RunState::Sealed {
                claims(store, run_id, Leaving::World)?
            } else {
                RunChanges::default()
            },
        };
        Ok(())
    }
}
