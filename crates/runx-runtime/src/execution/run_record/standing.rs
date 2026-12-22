//! How a run stands (the workspace model's one owner of it): what every
//! reader shows of a run, from its record, kept as a model of its history by
//! whoever shows it ([`crate::kernel::models`]) and worked out again when its
//! tree moves. Whether a driver holds it now is read as it's shown, never
//! kept.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use runx_contracts::{
    ResolutionRequest, RunOutcome, RunReadSummary, RunState, WaitedRequest, WaitedTurn,
};

use super::read::{
    ClaimProjection, Leaving, RunChanges, claims, invalid, others_turns, reason, stop,
};
use super::{
    RunEvent, RunRecordError, Started, Stranded, driven, held, standing, standing_event,
    stopped_why, stranded_by, truthful, validate_run_id, waiting_requests,
};
use crate::kernel::store::{Read, Source, StreamEvent as _, tree_of};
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
    /// The recorded model for each turn ready for model work, by full request address.
    /// Turns waiting for a call remain visible in the raw waits.
    pub turn_models: BTreeMap<String, crate::ModelName>,
    /// The request its step is held on, while it's paused.
    pub pending_request_id: Option<String>,
    /// When the bounded retry it's held on is due, as its hold records it,
    /// by the engine's rule ([`super::retry_due`]).
    pub retry_due: Option<DateTime<Utc>>,
    /// What stopped it short, as its record holds it.
    pub stopped: Option<crate::Failure>,
    /// The money limit its authority states, in millionths of a dollar,
    /// which meters its model calls (control.md §3).
    pub money_limit: Option<u64>,
    /// The model runx's driver works its turns on, fixed when it started.
    pub model: crate::ModelName,
}

/// What a host judges a run by beside how it stands, read only where its
/// state needs it: while it's stopped or paused, whether this runx can go on
/// with it; while it's paused, which of the requests it waits on a person's
/// answer waits for a driver on; once it's sealed, what its tree changed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunJudged {
    pub stranded: Option<Stranded>,
    /// The requests it waits on, by address, whose answers wait for a
    /// driver: no one is asked them again.
    pub answered: BTreeSet<String>,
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
    /// time. A paused parent whose child no longer holds a request
    /// needs a driver to collect the child's result.
    #[must_use]
    pub fn waits(&self, judged: &RunJudged) -> RunWaits {
        let driven = self.run.driven;
        match self.run.state {
            RunState::Running => RunWaits::Driving,
            RunState::Stopped if judged.stranded.is_some() => RunWaits::Stranded,
            RunState::Stopped => RunWaits::Orphaned,
            RunState::Paused if driven => RunWaits::Driving,
            RunState::Paused if judged.stranded.is_some() => RunWaits::Stranded,
            RunState::Paused if !judged.answered.is_empty() => RunWaits::Answered,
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
                            // When its hold says it's due; one whose hold says
                            // nothing is due already.
                            ResolutionRequest::Retry { .. } => RunWaits::Until(
                                self.retry_due.unwrap_or(DateTime::<Utc>::UNIX_EPOCH),
                            ),
                            ResolutionRequest::Turn { .. }
                                if !self.turn_models.contains_key(waited.address.as_str()) =>
                            {
                                continue;
                            }
                            ResolutionRequest::Turn { .. } => RunWaits::Turn,
                            _ => RunWaits::Person,
                        }
                    };
                    waits = Some(outranks(waits, this));
                }
                // A turn another driver works is a model's turn all the same.
                if self
                    .turns
                    .iter()
                    .any(|turn| self.turn_models.contains_key(turn.id.as_str()))
                {
                    waits = Some(outranks(waits, RunWaits::Turn));
                }
                waits.unwrap_or(
                    if self.pending_request_id.is_none()
                        || !self.waiting.is_empty()
                        || !self.turns.is_empty()
                    {
                        RunWaits::Orphaned
                    } else {
                        RunWaits::Person
                    },
                )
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

/// How run `run_id` of the workspace at `cwd` stands, at the moment `read`
/// reads.
///
/// # Errors
///
/// Returns that there's no such run, or why its record couldn't be read.
pub fn run_standing(
    read: &Read<'_>,
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
) -> Result<RunStanding, RunRecordError> {
    let paths = RunxPaths::resolve(env, cwd);
    standing_in(read, &paths, validate_run_id(run_id)?)
        .and_then(|standing| standing.ok_or_else(|| unknown(run_id)))
}

/// The last committed execution sequence in a run tree and whether the
/// tree is at a durable wait. Each child and call has its own stream
/// version. Only the commit sequence orders them across the tree.
/// Inbox deliveries, standing approvals and confirmations are not progress.
///
/// # Errors
/// Returns an error for an unreadable or unknown run.
pub fn run_progress(read: &Read<'_>, run_id: &str) -> Result<(u64, bool), RunRecordError> {
    let id = validate_run_id(run_id)?;
    let root = standing_event(read, id)?.ok_or_else(|| unknown(id))?;
    let mut sequence = root.sequence;
    for head in read.tree_heads::<RunEvent>(id)? {
        if head.key != id
            && head.sequence > sequence
            && let Some(event) = standing_event(read, &head.key)?
        {
            sequence = sequence.max(event.sequence);
        }
    }
    let waiting = standing(&root.event).0 == RunState::Paused && held(read, id)?.is_some();
    Ok((sequence, waiting))
}

/// How run `run_id` stands at the moment `read` reads, in the paths `paths`
/// give it; none for a stream that isn't a run's. Whether a driver holds it
/// is read wherever it's shown: a sealed run's driver may hold it still.
pub(super) fn standing_in(
    read: &Read<'_>,
    paths: &RunxPaths,
    run_id: &str,
) -> Result<Option<RunStanding>, RunRecordError> {
    let stood = stood(read, run_id)?;
    let Some(stood) = stood.as_ref() else {
        return Ok(None);
    };
    Ok(Some(standing_of(
        stood,
        paths,
        run_id,
        driven(paths, run_id)?,
    )))
}

/// Run `run_id` as a listing shows it at the moment `read` reads, which
/// shows no driver: its lock is read only for a run its record holds
/// running, which has stopped when nothing drives it.
pub(super) fn listed_in(
    read: &Read<'_>,
    paths: &RunxPaths,
    run_id: &str,
) -> Result<Option<super::RunListEntry>, RunRecordError> {
    let stood = stood(read, run_id)?;
    let Some(stood) = stood.as_ref() else {
        return Ok(None);
    };
    let driven = stood.state == RunState::Running && driven(paths, run_id)?;
    Ok(Some(super::list_entry(standing_of(
        stood, paths, run_id, driven,
    ))))
}

/// How run `run_id` stands from `stood`, with whether a driver holds it.
fn standing_of(stood: &Stood, paths: &RunxPaths, run_id: &str, driven: bool) -> RunStanding {
    let started = &stood.started;
    let state = truthful(stood.state, driven);
    RunStanding {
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
        turn_models: stood.turn_models.clone(),
        pending_request_id: stood.pending_request_id.clone(),
        retry_due: stood.retry_due,
        stopped: stood.stop.clone(),
        money_limit: started
            .run_authority
            .as_ref()
            .and_then(|authority| authority.max_spend_micro_usd),
        model: started.model.clone(),
    }
}

fn unknown(run_id: &str) -> RunRecordError {
    RunRecordError::UnknownRun {
        run_id: run_id.to_owned(),
    }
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
    turn_models: BTreeMap<String, crate::ModelName>,
    pending_request_id: Option<String>,
    retry_due: Option<DateTime<Utc>>,
}

/// The streams a run's history is in, rooted at its tree's root: its own
/// and its children's, and the calls of each.
pub(super) const RUN_TREE: &[&str] = &[RunEvent::KIND];

/// A run's standing as its record holds it at the moment `read` reads, none
/// for a stream that isn't a run's: kept where the store keeps models, and
/// worked out again from its record's tails when its tree moves.
fn stood(read: &Read<'_>, run_id: &str) -> Result<std::sync::Arc<Option<Stood>>, RunRecordError> {
    read.model(
        "run.standing",
        (RUN_TREE, tree_of(run_id)),
        run_id,
        |read, stood: &mut Option<Stood>| {
            *stood = stood_in(read, run_id)?;
            Ok(())
        },
    )
}

fn stood_in(store: &impl Source, run_id: &str) -> Result<Option<Stood>, RunRecordError> {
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
                changes: pending.changes,
            })
        })
        .collect::<Result<Vec<_>, RunRecordError>>()?;
    let mut turn_models = BTreeMap::new();
    let (waiting, turns) = others_turns(store, run_id, started.driver, waiting, &mut turn_models)?;
    let held = match latest.event {
        RunEvent::Suspended(_) | RunEvent::SetupChanged(_) | RunEvent::Started(_)
            if state == RunState::Paused =>
        {
            held(store, run_id)?
        }
        _ => None,
    };
    let retry_due = held.as_ref().and_then(|held| held.retry_due);
    let pending_request_id = held.map(|held| held.request.id);
    Ok(Some(Stood {
        stop: stop(store, run_id, &latest.event)?,
        started,
        updated_at,
        state,
        outcome,
        receipt_id,
        waiting,
        turns,
        turn_models,
        pending_request_id,
        retry_due,
    }))
}

/// What a host judges the run `standing` is of by, at the moment `read`
/// reads, which `standing` was read at: what its state needs, kept as a
/// model of its record and worked out again as its tree moves.
///
/// # Errors
///
/// Returns why the run's record couldn't be read.
pub fn run_judged(
    read: &Read<'_>,
    standing: &RunStanding,
) -> Result<std::sync::Arc<RunJudged>, RunRecordError> {
    // A driver can be applying one decision while a sibling still waits.
    // Keep the answered set available to every reader during that interval.
    if standing.run.state == RunState::Running {
        return Ok(std::sync::Arc::default());
    }
    let run_id = standing.run.run_id.as_str();
    read.model(
        "run.judged",
        (JUDGED_TREE, tree_of(run_id)),
        run_id,
        |read, judged: &mut RunJudged| judge(read, run_id, judged),
    )
}

/// The streams what's judged of a run reads, rooted at its tree's root: its
/// tree, and its inbox, where a person's answers wait for a driver.
const JUDGED_TREE: &[&str] = &[RunEvent::KIND, super::inbox::InboxEvent::KIND];

/// What a host judges run `run_id` by, at the moment `fold` reads, for the
/// state its record holds it in, by the engine's own rules.
fn judge(fold: &Read<'_>, run_id: &str, judged: &mut RunJudged) -> Result<(), RunRecordError> {
    let latest = standing_event(fold, run_id)?.ok_or_else(|| unknown(run_id))?;
    let (state, ..) = standing(&latest.event);
    let stranded = match fold.first::<RunEvent>(run_id)?.map(|first| first.event) {
        Some(RunEvent::Started(started))
            if matches!(state, RunState::Running | RunState::Paused) =>
        {
            stranded_by(&started, || {
                ClaimProjection::default().in_flight(fold, crate::kernel::store::tree_of(run_id))
            })?
        }
        _ => None,
    };
    *judged = RunJudged {
        stranded,
        answered: if state == RunState::Paused {
            crate::execution::skill_front::answers_waiting(fold, run_id)
                .map_err(|error| invalid(run_id, error.to_string()))?
        } else {
            BTreeSet::new()
        },
        changes: if state == RunState::Sealed {
            claims(fold, run_id, Leaving::World)?
        } else {
            RunChanges::default()
        },
    };
    Ok(())
}
