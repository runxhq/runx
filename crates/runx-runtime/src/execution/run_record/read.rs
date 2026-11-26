//! One run as a host reads it (`runx.run_read.v1`): its summary, what it waits
//! on, and its record as events after a cursor.
//!
//! A run and each of its child runs is a stream of its own, and the store
//! orders every commit, so a run's events come in the order its tree
//! committed them. The cursor holds the last commit returned, which is what
//! makes a read after it skip and repeat nothing, including in child runs
//! that began after the earlier read, and what makes a read cost what the
//! tree committed since, never what it holds. The summary and what the run
//! waits on are read after the events, so they are never older than the last
//! event returned.

use std::collections::BTreeMap;
use std::io;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use runx_contracts::schema::NonEmptyString;
use runx_contracts::{
    ArtifactLabels, CallRead, CallReadEntry, CallReadSchema, CallTarget, JsonObject, JsonValue,
    LoadedPackage, ResolutionRequest, RunCallOutcome, RunDriver, RunEventFact, RunEventRecord,
    RunHold, RunRead, RunReadSchema, RunReadSummary, WaitedRequest,
};
use serde::{Deserialize, Serialize};

use super::{
    AnswerEvent, CallOutcomeEvent, HoldEvent, RunEvent, RunRecordError, SuspendedEvent,
    call_input_digest, driven, standing, standing_event, validate_run_id, waiting_requests,
};
use crate::execution::engine::StepOutcome;
use crate::kernel::store::Blob;
use crate::kernel::store::{KernelStore, Recorded};
use crate::paths::RunxPaths;

/// The most events one read returns.
const PAGE: usize = 500;

/// Read the original invocation for a candidate regression. This reads
/// exactly one sealed root in this project and does not inherit its
/// authority, context, environment or effects.
pub(crate) fn reproduction(
    paths: &RunxPaths,
    run_id: &str,
    receipt_id: &str,
    target: &str,
    call: Option<&str>,
) -> Result<
    (
        runx_contracts::SkillReproduction,
        runx_contracts::test_fixture::TestHost,
    ),
    RunRecordError,
> {
    let run_id = validate_run_id(run_id)?;
    let store = KernelStore::for_project(paths)?;
    let Some(RunEvent::Started(started)) =
        store.first::<RunEvent>(run_id)?.map(|first| first.event)
    else {
        return Err(invalid(
            run_id,
            "a reproduction needs a recorded root invocation".to_owned(),
        ));
    };
    if paths.named(std::path::Path::new(&started.skill_path)) != target {
        return Err(invalid(
            run_id,
            "the recorded invocation ran a different package".to_owned(),
        ));
    }
    if let Some(address) = call {
        return call_reproduction(paths, &store, run_id, address, receipt_id);
    }
    let latest = standing_event(&store, run_id)?
        .ok_or_else(|| invalid(run_id, "the invocation has no standing event".to_owned()))?;
    if !matches!(latest.event, RunEvent::Sealed(sealed) if sealed.receipt_id == receipt_id) {
        return Err(invalid(
            run_id,
            "the reproduction must name the run's sealed receipt".to_owned(),
        ));
    }
    let inputs = reproduction_inputs(paths, &store, run_id, &started.inputs)?;
    Ok((
        runx_contracts::SkillReproduction {
            method: started.method.into(),
            inputs,
        },
        Default::default(),
    ))
}

fn reproduction_inputs(
    paths: &RunxPaths,
    store: &KernelStore,
    run_id: &str,
    digest: &str,
) -> Result<JsonObject, RunRecordError> {
    let value = store.blob_json::<JsonValue>(digest)?;
    let labels =
        crate::services::LocalArtifactService::for_run(paths.project(), run_id).labels_of(&value);
    if labels.is_local_only() {
        return Err(invalid(
            run_id,
            "local_only inputs cannot become a package test".to_owned(),
        ));
    }
    let JsonValue::Object(inputs) = value else {
        return Err(invalid(
            run_id,
            "the recorded invocation inputs are not an object".to_owned(),
        ));
    };
    Ok(inputs)
}

/// Replay a completed call to a method of the root package. Agent answers
/// come from the recorded child; authority, effects and human decisions do not.
fn call_reproduction(
    paths: &RunxPaths,
    store: &KernelStore,
    run_id: &str,
    address: &str,
    receipt_id: &str,
) -> Result<
    (
        runx_contracts::SkillReproduction,
        runx_contracts::test_fixture::TestHost,
    ),
    RunRecordError,
> {
    let fail = |why: &str| invalid(run_id, format!("reproduction of {address}: {why}"));
    let (step, index) = address
        .rsplit_once('/')
        .and_then(|(step, index)| Some((step, index.parse::<u32>().ok()?)))
        .filter(|(step, _)| !step.is_empty() && !step.contains('/'))
        .ok_or_else(|| fail("expected a call made by a root step"))?;
    let calls = calls_on(store, &format!("{run_id}/{step}@"))?;
    let call = pinned_call(store, &calls, index, receipt_id)?
        .ok_or_else(|| missing_pin(run_id, step, index, receipt_id))?;
    let CallTarget::Skill { skill, .. } = &call.target else {
        return Err(fail("the recorded call is not a skill method"));
    };
    let method = skill
        .as_str()
        .strip_prefix(".#")
        .ok_or_else(|| fail("the recorded call must target its own package"))?;
    if call.context.is_some()
        || call_labels(store, &call.outcome)?.is_local_only()
        || call.given.is_some_and(|labels| labels.is_local_only())
        || seen_before(
            store,
            run_id,
            step,
            (call.attempt, index),
            &calls,
            call_turn(store, call)?.as_ref(),
        )?
        .into_iter()
        .any(ArtifactLabels::is_local_only)
    {
        return Err(fail(
            "the call used context that cannot become a package test",
        ));
    }
    let child = format!("{run_id}/{address}");
    let Some(RunEvent::ChildStarted(started)) =
        store.first::<RunEvent>(&child)?.map(|first| first.event)
    else {
        return Err(fail("the call has no recorded child"));
    };
    if started.parent != run_id
        || started.method != method
        || started.inputs != call.input
        || started.act.is_some()
    {
        return Err(fail(
            "the child does not match the recorded method and inputs",
        ));
    }
    let CallOutcomeEvent::Completed { nested, .. } = &call.outcome else {
        return Err(fail("the recorded call did not complete"));
    };
    let Some(RunEvent::Sealed(sealed)) = standing_event(store, &child)?.map(|event| event.event)
    else {
        return Err(fail("the child was not sealed"));
    };
    if sealed.outcome != runx_contracts::RunOutcome::Completed || !nested.contains(&sealed.receipt)
    {
        return Err(fail("the child was not sealed by this call"));
    }
    let mut host = runx_contracts::test_fixture::TestHost::default();
    let prefix = format!("{child}/");
    let heads = store.heads_from::<RunEvent>(&prefix)?;
    let keys = std::iter::once(child.as_str())
        .chain(heads.iter().map(|head| head.key.as_str()))
        .collect::<Vec<_>>();
    // The turns runx's own drive answered from its model, each by the run that
    // asked it: a model call is kept under `<run>/<step>@<attempt>`. Their
    // answers are recorded as runx's, since runx drove them, and are as much
    // a model's output as an agent host's. An answer names the turn that
    // asked it, `<path>#<step>` under `run_id`, so one a composing step
    // carries up from the skill it ran is judged where it was asked.
    let mut driven = std::collections::BTreeSet::new();
    for key in &keys {
        for recorded in store.read::<RunEvent>(key)? {
            if let RunEvent::ModelCall(called) = recorded.event
                && let Some((run, _)) = key.rsplit_once('/')
            {
                driven.insert((run.to_owned(), called.step_id));
            }
        }
    }
    let modelled = |request_id: &str| {
        request_id.rsplit_once('#').is_some_and(|(path, turn)| {
            driven.contains(&(format!("{run_id}/{path}"), turn.to_owned()))
        })
    };
    for key in keys {
        for recorded in store.read::<RunEvent>(key)? {
            let step = match recorded.event {
                RunEvent::Step(step) => step,
                RunEvent::Call(_) | RunEvent::Clock(_) | RunEvent::Answered(_) => {
                    return Err(fail(
                        "the child used calls, clock reads or human answers that cannot be replayed as model outputs",
                    ));
                }
                _ => continue,
            };
            let value = store.blob_json::<super::RecordedStep>(&step.record)?;
            if value.labels.is_local_only() {
                return Err(fail("local_only step outputs cannot become a package test"));
            }
            for answer in step.answers {
                let model = match &answer.by {
                    runx_contracts::Actor::Agent { .. } => true,
                    runx_contracts::Actor::Runx => modelled(&answer.request_id),
                    _ => false,
                };
                if !model || answer.input_digest.is_none() || answer.gate.is_some() {
                    return Err(fail("the child used an answer other than a model's output"));
                }
                let relative = answer
                    .request_id
                    .strip_prefix(address)
                    .and_then(|tail| tail.strip_prefix('#').or_else(|| tail.strip_prefix('/')))
                    .ok_or_else(|| fail("the recorded answer is outside the child"))?;
                let value = store.blob_json::<JsonValue>(&answer.value)?;
                let key = relative.to_owned();
                if host
                    .answers
                    .get(&key)
                    .is_some_and(|earlier| earlier != &value)
                {
                    return Err(fail("more than one answer was recorded for the same turn"));
                }
                host.answers.insert(key, value);
            }
        }
    }
    let inputs = reproduction_inputs(paths, store, run_id, &started.inputs)?;
    Ok((
        runx_contracts::SkillReproduction {
            method: method.into(),
            inputs,
        },
        host,
    ))
}

/// Read run `run_id` of the workspace at `cwd`, from the events after
/// `after`, a cursor an earlier read returned.
pub fn read_run(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
    after: Option<&str>,
) -> Result<RunRead, RunRecordError> {
    read_run_page(env, cwd, run_id, after, PAGE)
}

/// How run `run_id` stands or ended, why, and what it waits on, with none of
/// its events: its cursor reads them from its start.
pub fn read_run_summary(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
) -> Result<RunRead, RunRecordError> {
    read_run_page(env, cwd, run_id, None, 0)
}

fn read_run_page(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
    after: Option<&str>,
    page_size: usize,
) -> Result<RunRead, RunRecordError> {
    let paths = RunxPaths::resolve(env, cwd);
    let store = KernelStore::for_project(&paths)?;
    let run_id = validate_run_id(run_id)?;
    let started = readable_start(&store, run_id)?;
    let after = match after {
        Some(cursor) => Cursor::decode(cursor, run_id)?.after,
        None => 0,
    };
    // A cursor names a commit this tree has reached.
    if after > store.tree_sequence::<RunEvent>(run_id)? {
        return Err(RunRecordError::InvalidCursor);
    }
    let mut page = store.tree_after::<RunEvent>(run_id, after, page_size + 1)?;
    let more = page.len() > page_size;
    page.truncate(page_size);
    let reached = page.last().map_or(after, |event| event.sequence);
    let events = page
        .into_iter()
        .filter_map(|event| project(&store, &paths, &event.key, event.recorded).transpose())
        .collect::<Result<Vec<_>, _>>()?;
    let (run, waiting) = project_standing(&store, &paths, run_id, *started)?;
    let (waiting, turns) = others_turns(&store, run_id, run.driver, waiting)?;
    Ok(RunRead {
        schema: RunReadSchema::V1,
        run,
        waiting,
        turns,
        events,
        cursor: Cursor {
            run: run_id.to_owned(),
            after: reached,
        }
        .encode(run_id)?
        .into(),
        more,
    })
}

/// Read the summary and live requests without projecting the run's history.
pub fn read_run_standing(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
) -> Result<(RunReadSummary, Vec<WaitedRequest>), RunRecordError> {
    let paths = RunxPaths::resolve(env, cwd);
    let store = KernelStore::for_project(&paths)?;
    let run_id = validate_run_id(run_id)?;
    let started = readable_start(&store, run_id)?;
    project_standing(&store, &paths, run_id, *started)
}

/// Explicit setup choices made for this root run, including its child
/// uses. The initial ambient and host-provided bindings are excluded.
pub fn setup_choices(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
) -> Result<runx_contracts::admission::ConnectionSelections, RunRecordError> {
    let run_id = validate_run_id(run_id)?;
    let store = KernelStore::for_project(&RunxPaths::resolve(env, cwd))?;
    let mut choices = runx_contracts::admission::ConnectionSelections::new();
    if store
        .tree_keys_with::<RunEvent>(run_id, "setup_bound")?
        .iter()
        .any(|key| key == run_id)
    {
        for event in store.read::<RunEvent>(run_id)? {
            if let RunEvent::SetupBound(bound) = event.event {
                choices.extend(bound);
            }
        }
    }
    Ok(choices)
}

/// Whether run `run_id` is an attached host's session its process left
/// open, with work runx can do itself: children its record gives runx to
/// take further, or settled calls to close it over (surface.md section 4).
/// It waits only on turns: one that waits on the person goes on when their
/// answer reaches it.
///
/// # Errors
///
/// Returns why the run can't be read.
pub fn departed_session(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
) -> Result<bool, RunRecordError> {
    let paths = RunxPaths::resolve(env, cwd);
    let store = KernelStore::for_project(&paths)?;
    let run_id = validate_run_id(run_id)?;
    if !readable_start(&store, run_id)?.is_session() || driven(&paths, run_id)? {
        return Ok(false);
    }
    let waiting = waiting_requests(&store, run_id)?;
    Ok(!waiting.is_empty()
        && waiting.iter().all(|pending| {
            pending
                .value
                .as_object()
                .and_then(|value| value.get("kind"))
                .and_then(JsonValue::as_str)
                == Some("turn")
        }))
}

/// Whether run `run_id` is an attached host's session.
///
/// # Errors
///
/// Returns why the run can't be read.
pub fn is_session(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
) -> Result<bool, RunRecordError> {
    let store = KernelStore::for_project(&RunxPaths::resolve(env, cwd))?;
    Ok(readable_start(&store, validate_run_id(run_id)?)?.is_session())
}

/// The scope run `run_id`'s streams were opened under, as it was started:
/// for a loop's run, its owner package and the loop that started it.
///
/// # Errors
///
/// Returns why the run's record can't be read, or that there's no such run.
pub fn read_run_scope(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
) -> Result<Option<crate::identity::StreamScope>, RunRecordError> {
    let paths = RunxPaths::resolve(env, cwd);
    let store = KernelStore::for_project(&paths)?;
    let started = readable_start(&store, validate_run_id(run_id)?)?;
    Ok(started.stream_scope)
}

/// The model root run `run_id`'s turns are worked on, as it recorded when it
/// started: the default for a run started before runx kept it.
pub fn worked_on(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
) -> Result<crate::ModelName, RunRecordError> {
    let paths = RunxPaths::resolve(env, cwd);
    let store = KernelStore::for_project(&paths)?;
    Ok(readable_start(&store, validate_run_id(run_id)?)?.model)
}

/// Compare a retry with the original invocation without reading its history
/// or exposing the recorded inputs to the caller.
pub fn run_has_inputs(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
    inputs: &JsonObject,
) -> Result<bool, RunRecordError> {
    let paths = RunxPaths::resolve(env, cwd);
    let store = KernelStore::for_project(&paths)?;
    let started = readable_start(&store, validate_run_id(run_id)?)?;
    Ok(started.inputs == Blob::json(inputs)?.digest())
}

/// `waiting` apart from the open turns of the runs of root `root`'s tree
/// that another driver works than its root's, `driver`: those are the
/// skill and method each is a turn of, never its invocation, which only its
/// own driver reads (surface.md section 4).
fn others_turns(
    store: &KernelStore,
    root: &str,
    driver: RunDriver,
    waiting: Vec<WaitedRequest>,
) -> Result<(Vec<WaitedRequest>, Vec<runx_contracts::WaitedTurn>), RunRecordError> {
    let mut theirs = Vec::new();
    let mut turns = Vec::new();
    for waited in waiting {
        if matches!(waited.request, ResolutionRequest::Turn { .. })
            && let Some((owner, skill, method)) =
                super::worked_by(store, &super::run_of_address(root, waited.address.as_str()))?
            && owner != driver
        {
            turns.push(runx_contracts::WaitedTurn {
                id: waited.address,
                skill: skill.into(),
                method: method.into(),
            });
        } else {
            theirs.push(waited);
        }
    }
    Ok((theirs, turns))
}

fn readable_start(
    store: &KernelStore,
    run_id: &str,
) -> Result<Box<super::Started>, RunRecordError> {
    let unknown = || RunRecordError::UnknownRun {
        run_id: run_id.to_owned(),
    };
    match store.first::<RunEvent>(run_id)?.map(|first| first.event) {
        Some(RunEvent::Started(started)) => Ok(started),
        _ => Err(unknown()),
    }
}

fn project_standing(
    store: &KernelStore,
    paths: &RunxPaths,
    run_id: &str,
    started: super::Started,
) -> Result<(RunReadSummary, Vec<WaitedRequest>), RunRecordError> {
    let unknown = || RunRecordError::UnknownRun {
        run_id: run_id.to_owned(),
    };
    // An admitted answer updates the run but leaves it where it waits.
    let updated_at = store
        .latest::<RunEvent>(run_id)?
        .ok_or_else(unknown)?
        .committed_at;
    let latest = standing_event(store, run_id)?.ok_or_else(unknown)?;
    let (state, outcome, receipt_id) = standing(&latest.event);
    let driven = driven(paths, run_id)?;
    let state = super::truthful(state, driven);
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
    let run = RunReadSummary {
        run_id: run_id.into(),
        skill: started.skill.into(),
        skill_path: paths
            .named(std::path::Path::new(&started.skill_path))
            .into(),
        method: started.method.into(),
        state,
        outcome,
        package_digest: started.package_digest.into(),
        closure_digest: started.closure_digest.into(),
        driver: started.driver,
        receipt_id: receipt_id.map(Into::into),
        why: stop(store, run_id, &latest.event)?
            .map(|stop| stop.to_string())
            .or_else(|| {
                (state == runx_contracts::RunState::Stopped).then(|| super::stopped_why(run_id))
            })
            .map(reason),
        driven,
        created_at: started.created_at.into(),
        updated_at: updated_at.into(),
    };
    Ok((run, waiting))
}

/// What a run's tree did in the workspace or at a provider, as its own claims
/// record it: each step or call claimed before it reached the world as
/// leaving something behind, other than its package's own store state, and
/// how that claim settled. A host judges by this how a run that ended can be
/// followed: one that changed nothing can be tried again unseen; one that
/// changed something waits for the person; one whose change is unknown waits
/// for custody to settle it (the loop contract §7).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunChanges {
    /// Claims that settled done: changes and charges that happened.
    pub done: u32,
    /// Claims nothing settled, or left as custody holds them: each may have
    /// happened.
    pub unknown: u32,
}

/// What run `run_id` of the workspace at `cwd`, with every run below it,
/// changed outside its package's own store, by its claims.
pub fn changes(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
) -> Result<RunChanges, RunRecordError> {
    let paths = RunxPaths::resolve(env, cwd);
    let store = KernelStore::for_project(&paths)?;
    let run_id = validate_run_id(run_id)?;
    if store.first::<RunEvent>(run_id)?.is_none() {
        return Err(RunRecordError::UnknownRun {
            run_id: run_id.to_owned(),
        });
    }
    claims(&store, run_id, Leaving::World)
}

/// Which claims a count of what a run left takes in.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Leaving {
    /// What it left in the workspace or at a provider: a host's judgment of
    /// what the run did to the world.
    World,
    /// That and its package's own store state: whether any act of its is in
    /// flight, which a claim's own append can be too.
    Anything,
}

/// What the tree of run `run_id` changed, by its claims and how each
/// settled.
pub(super) fn claims(
    store: &KernelStore,
    run_id: &str,
    leaving: Leaving,
) -> Result<RunChanges, RunRecordError> {
    let mut known = ClaimProjection::default();
    known.refresh(store, run_id, leaving)?;
    let count = |done: bool| {
        u32::try_from(
            known
                .claims
                .values()
                .filter(|settled| **settled == done)
                .count(),
        )
        .unwrap_or(u32::MAX)
    };
    Ok(RunChanges {
        done: count(true),
        unknown: count(false),
    })
}

type ClaimLocation = (String, String, u32, Option<u32>);

/// The claims folded through one commit of the run tree. An unsettled act
/// remains in the projection even after its run ended.
#[derive(Clone, Default)]
pub(super) struct ClaimProjection {
    through: u64,
    /// Stream, step, attempt and optional call index. True means settled done.
    claims: BTreeMap<ClaimLocation, bool>,
}

impl ClaimProjection {
    /// Only uncertainty is needed to decide whether a different build can
    /// continue. Drop completed claims after each catch-up. A later claim at
    /// the same position still establishes new uncertainty.
    pub(super) fn in_flight(
        &mut self,
        store: &KernelStore,
        run_id: &str,
    ) -> Result<bool, RunRecordError> {
        self.refresh(store, run_id, Leaving::Anything)?;
        self.claims.retain(|_, done| !*done);
        Ok(!self.claims.is_empty())
    }

    fn refresh(
        &mut self,
        store: &KernelStore,
        run_id: &str,
        leaving: Leaving,
    ) -> Result<(), RunRecordError> {
        let counts = |own_state: bool| !own_state || leaving == Leaving::Anything;
        let settle = |claims: &mut BTreeMap<_, bool>, at, done: bool| {
            if claims.get(&at) == Some(&false) {
                if done {
                    claims.insert(at, true);
                } else {
                    claims.remove(&at);
                }
            }
        };
        let through = store.tree_sequence::<RunEvent>(run_id)?;
        while self.through < through {
            let page = store.tree_after::<RunEvent>(run_id, self.through, PAGE)?;
            if page.first().is_none_or(|event| event.sequence > through) {
                return Err(invalid(
                    run_id,
                    "its claim history ends before its head".to_owned(),
                ));
            }
            for event in page
                .into_iter()
                .take_while(|event| event.sequence <= through)
            {
                let key = event.key;
                match event.recorded.event {
                    RunEvent::Suspended(suspended) => {
                        let SuspendedEvent {
                            step_id,
                            attempt,
                            hold,
                            ..
                        } = *suspended;
                        let at = (key, step_id, attempt, None);
                        match hold {
                            HoldEvent::Claimed {
                                effect: true,
                                own_state,
                                ..
                            } if counts(own_state) => {
                                self.claims.insert(at, false);
                            }
                            // The step went to its approval gate: what it claimed
                            // before hadn't reached the world. Any other request,
                            // a retry of an act whose end is unknown among them,
                            // leaves the claim as it stands.
                            HoldEvent::Request { request, .. } => {
                                if matches!(
                                    store.blob_json::<ResolutionRequest>(&request)?,
                                    ResolutionRequest::Approval { .. }
                                ) {
                                    settle(&mut self.claims, at, false);
                                }
                            }
                            _ => {}
                        }
                    }
                    RunEvent::Step(step) => {
                        let at = (key, step.step_id.clone(), step.attempt, None);
                        if self.claims.get(&at) == Some(&false) {
                            let (outcome, _) = step_status(store, &step.record, &step.receipt)?;
                            settle(&mut self.claims, at, outcome.succeeded());
                        }
                    }
                    RunEvent::Call(call) => {
                        let at = (key, call.step_id.clone(), call.attempt, Some(call.index));
                        match &call.outcome {
                            CallOutcomeEvent::Claimed {
                                effect: true,
                                own_state,
                                ..
                            } if counts(*own_state) => {
                                self.claims.insert(at, false);
                            }
                            CallOutcomeEvent::Completed {
                                record, receipt, ..
                            } => {
                                if self.claims.get(&at) == Some(&false) {
                                    let (outcome, _) = step_status(store, record, receipt)?;
                                    settle(&mut self.claims, at, outcome.succeeded());
                                }
                            }
                            // A claim precedes admission. Reaching the approval
                            // gate proves the call never dispatched; approving it
                            // later makes a new claim before it reaches the world.
                            // A retry request proves no such thing.
                            CallOutcomeEvent::Pending { request, .. }
                                if matches!(
                                    store.blob_json::<ResolutionRequest>(request)?,
                                    ResolutionRequest::Approval { .. }
                                ) =>
                            {
                                settle(&mut self.claims, at, false);
                            }
                            // Admission or the person stopped it, it couldn't
                            // run, or its host cancelled it while it only read:
                            // nothing it did is in effect.
                            CallOutcomeEvent::Refused { .. }
                            | CallOutcomeEvent::Declined { .. }
                            | CallOutcomeEvent::Failed { .. }
                            | CallOutcomeEvent::Cancelled => settle(&mut self.claims, at, false),
                            // A retry the person declined leaves its act as
                            // custody holds it, as does anything still waiting.
                            _ => {}
                        }
                    }
                    _ => {}
                }
                self.through = event.sequence;
            }
        }
        Ok(())
    }
}

/// What one page of a script's calls holds at most, as `call.read` writes
/// them: a script's calls, however many, are read a page at a time, so no
/// read is past what `artifact.open` opens.
const CALL_READ_PAGE_BYTES: usize = 4 * 1024 * 1024;

/// Call `index` of step `step_id` in run `run_id` of the workspace at `cwd`,
/// read whole: as the step's latest attempt holding it last recorded it,
/// with the request of the turn that made it and, for a turn's script call,
/// each call its script made, at its position, and the labels of everything
/// it holds.
pub fn read_call(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
    step_id: &str,
    index: u32,
    from: u32,
) -> Result<(CallRead, ArtifactLabels), RunRecordError> {
    read_call_pinned(env, cwd, run_id, step_id, index, from, None)
}

pub(crate) fn read_call_pinned(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
    step_id: &str,
    index: u32,
    from: u32,
    receipt_id: Option<&str>,
) -> Result<(CallRead, ArtifactLabels), RunRecordError> {
    let paths = RunxPaths::resolve(env, cwd);
    let store = KernelStore::for_project(&paths)?;
    let run_id = validate_run_id(run_id)?;
    let address = format!("{step_id}/{index}");
    let unknown = || RunRecordError::UnknownCall {
        run_id: run_id.to_owned(),
        call: address.clone(),
    };
    if !matches!(
        store.first::<RunEvent>(run_id)?.map(|first| first.event),
        Some(RunEvent::Started(_))
    ) {
        return Err(RunRecordError::UnknownRun {
            run_id: run_id.to_owned(),
        });
    }
    // The step's calls are on its attempts' streams, and a script call's
    // under it; a call's latest event is how it stands. Only those streams
    // are read, whatever else the run holds.
    let mut calls = calls_on(&store, &format!("{run_id}/{step_id}@"))?;
    let call = if let Some(receipt_id) = receipt_id {
        pinned_call(&store, &calls, index, receipt_id)?
            .ok_or_else(|| missing_pin(run_id, step_id, index, receipt_id))?
    } else {
        calls
            .values()
            .rev()
            .find(|call| call.index == index)
            .ok_or_else(unknown)?
    };
    let attempt = call.attempt;
    let turn = call_turn(&store, call)?;
    // Its input is what its maker wrote from all it had seen.
    let mut labels = seen_before(
        &store,
        run_id,
        step_id,
        (attempt, index),
        &calls,
        turn.as_ref(),
    )?;
    let call = calls.remove(&(attempt, index)).ok_or_else(unknown)?;
    let mut entry =
        |address: String, event: super::CallEvent| -> Result<CallReadEntry, RunRecordError> {
            let (outcome, output_labels) = call_outcome(&store, event.outcome)?;
            labels.push(output_labels);
            labels.extend(event.given);
            Ok(CallReadEntry {
                address: address.into(),
                input: store.blob_json(&event.input)?,
                target: event.target,
                outcome,
            })
        };
    // A page of the calls under it, from `from`, within a bound however
    // many its script made; `next` is where the rest are read from.
    let mut page = Vec::new();
    let mut bytes = 0_usize;
    let mut next = None;
    let stream = super::calls_key(run_id, &address, attempt);
    let mut children = BTreeMap::new();
    visit_calls(
        &store,
        &stream,
        store.version::<RunEvent>(&stream)?,
        |call| {
            if call.attempt == attempt && call.index >= from {
                children.insert(call.index, call);
            }
        },
    )?;
    for (position, event) in children {
        let made = entry(format!("{address}/{position}"), event)?;
        let mut measured = EncodedSize::default();
        let size = serde_json::to_writer(&mut measured, &made).map_or(usize::MAX, |()| measured.0);
        if !page.is_empty() && bytes.saturating_add(size) > CALL_READ_PAGE_BYTES {
            next = Some(position);
            break;
        }
        bytes = bytes.saturating_add(size);
        page.push(made);
    }
    let call = entry(address.clone(), call)?;
    Ok((
        CallRead {
            schema: CallReadSchema::V1,
            run_id: run_id.into(),
            attempt,
            call,
            turn,
            calls: page,
            next,
        },
        ArtifactLabels::derived_from(labels.iter()),
    ))
}

/// Measure the JSON page without allocating a second copy of its payload.
#[derive(Default)]
struct EncodedSize(usize);

impl io::Write for EncodedSize {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(bytes.len());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Why `call`, a `<step>/<index>` address in the root run `run_id`, isn't
/// the decision an operation may record that it acts on: a skill call that
/// completed with receipt `receipt_id`. None when it is, so a decision an
/// operation names is one its workspace's record holds.
pub(crate) fn not_decided_by(
    store: &KernelStore,
    run_id: &str,
    call: &str,
    receipt_id: &str,
) -> Result<Option<String>, RunRecordError> {
    let run_id = validate_run_id(run_id)?;
    let Some((step, index)) = call
        .rsplit_once('/')
        .and_then(|(step, index)| Some((step, index.parse::<u32>().ok()?)))
        .filter(|(step, _)| !step.is_empty())
    else {
        return Ok(Some(format!("{call} is no <step>/<index>")));
    };
    let calls = calls_on(store, &format!("{run_id}/{step}@"))?;
    if let Some(made) = pinned_call(store, &calls, index, receipt_id)? {
        return Ok((!matches!(made.target, CallTarget::Skill { .. }))
            .then(|| format!("{call} of run {run_id} called no skill, so it made no decision")));
    }
    Ok(Some(format!(
        "run {run_id} holds no call {call} that completed with receipt {receipt_id}"
    )))
}

type Calls = BTreeMap<(u32, u32), super::CallEvent>;

fn pinned_call<'a>(
    store: &KernelStore,
    calls: &'a Calls,
    index: u32,
    receipt_id: &str,
) -> Result<Option<&'a super::CallEvent>, RunRecordError> {
    for call in calls.values() {
        if call.index == index
            && let CallOutcomeEvent::Completed { receipt, .. } = &call.outcome
            && store
                .blob_json::<runx_contracts::Receipt>(receipt)?
                .id
                .as_str()
                == receipt_id
        {
            return Ok(Some(call));
        }
    }
    Ok(None)
}

fn missing_pin(run_id: &str, step: &str, index: u32, receipt_id: &str) -> RunRecordError {
    invalid(
        run_id,
        format!("call {step}/{index} did not complete with receipt {receipt_id}"),
    )
}

/// The calls on the attempts' streams `prefix` names, `<run>/<step>@`, by
/// attempt and index: each as its latest event has it. Only those streams
/// are read, whatever else the run holds.
fn calls_on(store: &KernelStore, prefix: &str) -> Result<Calls, RunRecordError> {
    let mut calls = BTreeMap::new();
    for head in store.heads_from::<RunEvent>(prefix)? {
        if head
            .key
            .strip_prefix(prefix)
            .and_then(|attempt| attempt.parse::<u32>().ok())
            .is_none()
        {
            continue;
        }
        visit_calls(store, &head.key, head.version, |call| {
            calls.insert((call.attempt, call.index), call);
        })?;
    }
    Ok(calls)
}

/// Visit one recorded snapshot of an attempt, verifying its chain in batches.
fn visit_calls(
    store: &KernelStore,
    stream: &str,
    through: u64,
    mut visit: impl FnMut(super::CallEvent),
) -> Result<(), RunRecordError> {
    let mut after = 0;
    while after < through {
        let limit = (through - after).min(PAGE as u64) as usize;
        let events = store.read_after::<RunEvent>(stream, after, limit)?;
        if events.len() != limit {
            return Err(invalid(
                stream,
                "its call stream ends before its head".to_owned(),
            ));
        }
        for recorded in events {
            after = recorded.version;
            if let RunEvent::Call(call) = recorded.event {
                visit(*call);
            }
        }
    }
    Ok(())
}

fn call_turn(
    store: &KernelStore,
    call: &super::CallEvent,
) -> Result<Option<ResolutionRequest>, RunRecordError> {
    call.turn
        .as_ref()
        .map(|turn| store.blob_json(&turn.request).map_err(Into::into))
        .transpose()
}

/// The labels of all call `index` of step `step_id`'s maker had seen when it
/// made it: each result returned before it on its stream, what its turn was
/// given, and, for a call a script made, all the script's own maker had seen
/// when it made the script call, up to the turn.
fn seen_before(
    store: &KernelStore,
    run_id: &str,
    step_id: &str,
    (attempt, index): (u32, u32),
    calls: &Calls,
    turn: Option<&ResolutionRequest>,
) -> Result<Vec<ArtifactLabels>, RunRecordError> {
    let mut labels = Vec::new();
    for (_, earlier) in calls.range((attempt, 0)..(attempt, index)) {
        labels.push(call_labels(store, &earlier.outcome)?);
    }
    // What the turn was given is labelled as its context entries are.
    if let Some(ResolutionRequest::Turn { invocation, .. }) = turn {
        let envelope = &invocation.envelope;
        labels.extend(
            envelope
                .current_context
                .iter()
                .chain(&envelope.historical_context)
                .map(|entry| ArtifactLabels {
                    sharing: entry.labels.sharing,
                }),
        );
    }
    // A script's call: the script was given what its maker had seen.
    if let Some((script_step, script_index)) = step_id
        .rsplit_once('/')
        .and_then(|(step, index)| Some((step, index.parse::<u32>().ok()?)))
        .filter(|(step, _)| !step.is_empty())
    {
        let parent = calls_on(store, &format!("{run_id}/{script_step}@"))?;
        let turn = parent
            .get(&(attempt, script_index))
            .map(|call| call_turn(store, call))
            .transpose()?
            .flatten();
        labels.extend(seen_before(
            store,
            run_id,
            script_step,
            (attempt, script_index),
            &parent,
            turn.as_ref(),
        )?);
    }
    Ok(labels)
}

/// Where what a recorded call returned may be shared: its record's labels
/// and its outputs' artifacts'.
fn call_labels(
    store: &KernelStore,
    outcome: &CallOutcomeEvent,
) -> Result<ArtifactLabels, RunRecordError> {
    #[derive(Deserialize)]
    struct Labelled {
        labels: Option<ArtifactLabels>,
    }
    Ok(match outcome {
        CallOutcomeEvent::Completed {
            record, outputs, ..
        } => {
            let Labelled { labels } = store.blob_json(record)?;
            completed_labels(labels, outputs)
        }
        CallOutcomeEvent::Read { artifact } => artifact.labels,
        _ => ArtifactLabels::CONFIGURED_MODEL,
    })
}

fn completed_labels(
    labels: Option<ArtifactLabels>,
    outputs: &[runx_contracts::RunCallOutput],
) -> ArtifactLabels {
    ArtifactLabels::derived_from(
        labels
            .iter()
            .chain(outputs.iter().map(|part| &part.artifact.labels)),
    )
}

/// The read position: the run, and the last commit of its tree returned.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    run: String,
    after: u64,
}

impl Cursor {
    fn encode(&self, run_id: &str) -> Result<String, RunRecordError> {
        serde_json::to_vec(self)
            .map(|bytes| URL_SAFE_NO_PAD.encode(bytes))
            .map_err(|error| invalid(run_id, format!("encoding its cursor: {error}")))
    }

    fn decode(cursor: &str, run_id: &str) -> Result<Self, RunRecordError> {
        let decoded: Self = URL_SAFE_NO_PAD
            .decode(cursor.trim())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .ok_or(RunRecordError::InvalidCursor)?;
        if decoded.run != run_id {
            return Err(RunRecordError::CursorRunMismatch {
                run_id: run_id.to_owned(),
                cursor_run: decoded.run,
            });
        }
        Ok(decoded)
    }
}

/// The part of a step record a read reports.
#[derive(Deserialize)]
struct StepStatus {
    outcome: StepOutcome,
}

/// The part of a step's or a call's record a read reports beside its
/// outcome: its output, every field the record holds.
#[derive(Deserialize)]
struct CallOutput {
    outcome: StepOutcome,
    contract: JsonObject,
    labels: Option<ArtifactLabels>,
}

/// The part of a step's record a read reports beside its outcome: its
/// output, and what its turn used, whether it answered or failed.
#[derive(Deserialize)]
struct StepOutput {
    contract: JsonObject,
    #[serde(default)]
    usage: Option<runx_contracts::TurnUsage>,
}

/// The part of a receipt a read reports.
#[derive(Deserialize)]
struct ReceiptId {
    id: String,
}

/// How a host reads one event of a run's tree; none for the answers a call
/// used, which the run records beside the call that the read shows.
fn project(
    store: &KernelStore,
    paths: &RunxPaths,
    stream: &str,
    recorded: Recorded<RunEvent>,
) -> Result<Option<RunEventRecord>, RunRecordError> {
    let event = match recorded.event {
        RunEvent::SetupChanged(_) | RunEvent::SetupCompleted(_) | RunEvent::SetupBound(_) => {
            return Ok(None);
        }
        RunEvent::Started(started) => RunEventFact::Started {
            skill: started.skill.into(),
            method: started.method.into(),
            description: started.description.and_then(NonEmptyString::new),
            implementation: started.implementation,
            ran_on: started.ran_on,
        },
        RunEvent::ChildStarted(started) => RunEventFact::ChildStarted {
            parent: started.parent.into(),
            step_id: started.step_id.into(),
            skill: started.skill.into(),
            method: started.method.into(),
            implementation: started.implementation,
            driver: started.driver,
        },
        RunEvent::EvaluationStarted(_) => {
            return Err(invalid(stream, "an evaluation inside a run".to_owned()));
        }
        RunEvent::Step(event) => {
            let (outcome, receipt_id) = step_status(store, &event.record, &event.receipt)?;
            let StepOutput { contract, usage } = store.blob_json(&event.record)?;
            let TurnStatements { model, host } = turn_statements(store, stream, &event.answers)?;
            let reason = (!outcome.succeeded()).then(|| failed_at(&outcome, &event.step_id));
            RunEventFact::Step {
                model,
                usage,
                host,
                step_id: event.step_id.into(),
                attempt: event.attempt,
                succeeded: outcome.succeeded(),
                receipt_id,
                output: contract,
                reason,
            }
        }
        RunEvent::Skipped(skipped) => RunEventFact::Skipped {
            step_ids: skipped.step_ids.into_iter().map(Into::into).collect(),
        },
        RunEvent::Suspended(suspended) => RunEventFact::Suspended {
            step_id: suspended.step_id.into(),
            attempt: suspended.attempt,
            hold: match suspended.hold {
                HoldEvent::Request {
                    request_id, digest, ..
                } => RunHold::Request {
                    address: request_id.into(),
                    request_digest: digest.into(),
                },
                HoldEvent::Retry {
                    request_id, digest, ..
                } => RunHold::Retry {
                    address: request_id.into(),
                    request_digest: digest.into(),
                },
                HoldEvent::Claimed {
                    request_id, digest, ..
                } => RunHold::Claimed {
                    address: request_id.into(),
                    request_digest: digest.into(),
                },
                HoldEvent::Child { run_id } => RunHold::Child {
                    run_id: run_id.into(),
                },
            },
        },
        RunEvent::Call(call) => {
            let input: JsonObject = store.blob_json(&call.input)?;
            let context: Vec<runx_contracts::javascript_worker::ScriptContext> = call
                .context
                .as_deref()
                .map(|blob| store.blob_json(blob))
                .transpose()?
                .unwrap_or_default();
            let loaded = match call.target {
                CallTarget::Load => loaded(store, paths, stream, &call.outcome)?,
                _ => None,
            };
            let (outcome, _) = call_outcome(store, call.outcome)?;
            RunEventFact::Call {
                step_id: call.step_id.into(),
                attempt: call.attempt,
                turn: call.turn.map(|turn| turn.request_id.into()),
                index: call.index,
                target: call.target,
                input_digest: call_input_digest(&input, &context)?.into(),
                call_id: call.call_id.map(Into::into),
                standing: call.standing.map(Box::new),
                outcome: Box::new(outcome),
                cancelled: call.cancelled,
                reuse: call.reuse,
                loaded: loaded.map(Box::new),
            }
        }
        RunEvent::ModelCall(called) => RunEventFact::ModelCall {
            step_id: called.step_id.into(),
            attempt: called.attempt,
            call: Box::new(called.call),
        },
        RunEvent::Clock(read) => RunEventFact::Clock {
            step_id: read.step_id.into(),
            attempt: read.attempt,
            index: read.index,
            millis: read.millis,
        },
        RunEvent::Sealed(sealed) => RunEventFact::Sealed {
            outcome: sealed.outcome,
            receipt_id: sealed.receipt_id.into(),
            closed_by: sealed.closed_by,
        },
        RunEvent::Standing(standing) => RunEventFact::Standing {
            approvals: standing.approvals,
            by: standing.by,
        },
        RunEvent::Consumed(_) => return Ok(None),
        RunEvent::Answered(answered) => RunEventFact::Answered {
            address: answered.request_id.into(),
            request_digest: answered.request_digest.into(),
            answer_digest: answered.value.into(),
            by: answered.by,
        },
    };
    Ok(Some(RunEventRecord {
        stream: stream.into(),
        version: recorded.version,
        committed_at: recorded.committed_at.into(),
        event,
    }))
}

/// How a recorded call stands, as a host reads it.
fn call_outcome(
    store: &KernelStore,
    outcome: CallOutcomeEvent,
) -> Result<(RunCallOutcome, ArtifactLabels), RunRecordError> {
    let mut sharing = ArtifactLabels::CONFIGURED_MODEL;
    let view = match outcome {
        CallOutcomeEvent::Completed {
            record,
            receipt,
            outputs,
            line,
            ..
        } => {
            let CallOutput {
                outcome,
                mut contract,
                labels,
            } = store.blob_json(&record)?;
            sharing = completed_labels(labels, &outputs);
            let receipt_id = store.blob_json::<ReceiptId>(&receipt)?.id.into();
            // A field an artifact holds is the artifact's alone.
            for part in &outputs {
                contract.remove(part.output.as_str());
            }
            RunCallOutcome::Completed {
                succeeded: outcome.succeeded(),
                receipt_id,
                output: contract,
                outputs,
                reason: (!outcome.succeeded())
                    .then(|| reason(outcome.failure_message().unwrap_or_default())),
                line: line.and_then(NonEmptyString::new),
            }
        }
        CallOutcomeEvent::Refused { reason: why } => RunCallOutcome::Refused {
            reason: reason(why),
        },
        CallOutcomeEvent::Declined { reason: why } => RunCallOutcome::Declined {
            reason: reason(why),
        },
        CallOutcomeEvent::Failed { failure } => RunCallOutcome::Failed {
            reason: reason(failure.to_string()),
        },
        CallOutcomeEvent::RetryDeclined => RunCallOutcome::Failed {
            reason: crate::execution::run_record::RETRY_DECLINED.into(),
        },
        CallOutcomeEvent::Pending {
            request_id, digest, ..
        } => RunCallOutcome::Pending {
            address: request_id.into(),
            request_digest: digest.into(),
        },
        CallOutcomeEvent::Claimed {
            request_id, digest, ..
        } => RunCallOutcome::Claimed {
            address: request_id.into(),
            request_digest: digest.into(),
        },
        CallOutcomeEvent::Executing => RunCallOutcome::Executing,
        CallOutcomeEvent::Child { run_id } => RunCallOutcome::Child {
            run_id: run_id.into(),
        },
        CallOutcomeEvent::Cancelled => RunCallOutcome::Cancelled,
        CallOutcomeEvent::Waited { at } => RunCallOutcome::Waited { at },
        CallOutcomeEvent::Read { artifact } => {
            sharing = artifact.labels;
            RunCallOutcome::Read { artifact }
        }
        CallOutcomeEvent::TooLarge { size_bytes, bound } => {
            RunCallOutcome::TooLarge { size_bytes, bound }
        }
    };
    Ok((view, sharing))
}

/// How the step a record names ended, and its receipt's id.
fn step_status(
    store: &KernelStore,
    record: &str,
    receipt: &str,
) -> Result<(StepOutcome, NonEmptyString), RunRecordError> {
    let status: StepStatus = store.blob_json(record)?;
    let receipt: ReceiptId = store.blob_json(receipt)?;
    Ok((status.outcome, receipt.id.into()))
}

/// How far back from its head a run's stream is first read for its last
/// step, a span that grows until one is found.
const WHY_TAIL: u64 = 16;

/// Why run `run_id` stopped, when its last step on its own stream failed:
/// that step's failure. Its children's steps are theirs. A run's last step
/// sits just before its seal, so the stream is read from its tail, a few
/// events at first, and never whole unless its last step is that far back.
/// How run `run_id` of the workspace at `cwd` stopped, when it stopped
/// short: the failure that stopped it, as its record holds it, its parts
/// apart. A run's view says it whole; a host that tells the person only why
/// and what to do next takes those parts, never a cut of that sentence.
///
/// # Errors
///
/// Returns why the run's record can't be read, or that there's no such run.
pub fn stopped(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
) -> Result<Option<crate::Failure>, RunRecordError> {
    let paths = RunxPaths::resolve(env, cwd);
    let store = KernelStore::for_project(&paths)?;
    let run_id = validate_run_id(run_id)?;
    let Some(latest) = standing_event(&store, run_id)? else {
        return Err(RunRecordError::UnknownRun {
            run_id: run_id.to_owned(),
        });
    };
    stop(&store, run_id, &latest.event)
}

/// What stopped a run whose standing event is `latest`: the failure it
/// sealed with, else, when it failed, its last step's.
pub(super) fn stop(
    store: &KernelStore,
    run_id: &str,
    latest: &RunEvent,
) -> Result<Option<crate::Failure>, RunRecordError> {
    match latest {
        RunEvent::Sealed(sealed) => match &sealed.stop {
            Some(stop) => Ok(Some(stop.clone())),
            None if sealed.outcome == runx_contracts::RunOutcome::Failed => {
                failed_step(store, run_id)
            }
            None => Ok(None),
        },
        _ => Ok(None),
    }
}

/// The failure of a failed run's last step, placed at it.
fn failed_step(
    store: &KernelStore,
    run_id: &str,
) -> Result<Option<crate::Failure>, RunRecordError> {
    let head = store.version::<RunEvent>(run_id)?;
    let mut span = WHY_TAIL;
    let last = loop {
        let after = head.saturating_sub(span);
        let limit = usize::try_from(head - after).unwrap_or(usize::MAX);
        let step = store
            .read_after::<RunEvent>(run_id, after, limit)?
            .into_iter()
            .rev()
            .find_map(|recorded| match recorded.event {
                RunEvent::Step(step) => Some(step),
                _ => None,
            });
        match step {
            Some(step) => break step,
            None if after == 0 => return Ok(None),
            None => span = span.saturating_mul(4),
        }
    };
    let (outcome, _) = step_status(store, &last.record, &last.receipt)?;
    Ok(outcome
        .failure("its process")
        .map(|failure| failure.at_step(&last.step_id)))
}

/// A failed step's failure as a reader of its record is told it: placed at
/// its step, as the run's own error names it, so the record says where.
fn failed_at(outcome: &StepOutcome, step_id: &str) -> NonEmptyString {
    reason(
        outcome
            .failure("its process")
            .map(|failure| failure.at_step(step_id).to_string())
            .unwrap_or_default(),
    )
}

/// A recorded reason, which is never empty on the wire.
pub(super) fn reason(text: String) -> NonEmptyString {
    NonEmptyString::new(text).unwrap_or_else(|| "the call gave no reason".into())
}

pub(super) fn invalid(run_id: &str, reason: String) -> RunRecordError {
    RunRecordError::Invalid {
        run_id: run_id.to_owned(),
        reason,
    }
}

/// What an agent step's turn stated in the answer it consumed: the model
/// that answered, and the host that gave the answer. What it used is its
/// step's record's, which holds it whether the turn answered or failed.
#[derive(Default)]
struct TurnStatements {
    model: Option<NonEmptyString>,
    host: Option<runx_contracts::TurnHost>,
}

/// What a turn stated, from the answer it consumed: the turn's answer is the
/// one that carries the turn's input digest.
fn turn_statements(
    store: &KernelStore,
    stream: &str,
    answers: &[AnswerEvent],
) -> Result<TurnStatements, RunRecordError> {
    let Some(answer) = answers.iter().find(|answer| answer.input_digest.is_some()) else {
        return Ok(TurnStatements::default());
    };
    let value: JsonValue = store.blob_json(&answer.value)?;
    let refused = |reason: String| invalid(stream, format!("a turn's answer: {reason}"));
    Ok(TurnStatements {
        model: crate::execution::outcome::stated_model(&value)
            .map_err(refused)?
            .map(Into::into),
        host: crate::execution::outcome::stated_host(&value).map_err(refused)?,
    })
}

/// The package a load bound, from what its record holds: a completed load's
/// result, or, while it waits on the person's trust, what its request asks
/// them to trust. A load refused before it bound one names none.
fn loaded(
    store: &KernelStore,
    paths: &RunxPaths,
    stream: &str,
    outcome: &CallOutcomeEvent,
) -> Result<Option<LoadedPackage>, RunRecordError> {
    #[derive(Deserialize)]
    struct Bound {
        package: LoadedPackage,
    }
    /// A load's record: how it ended, and what it reported when it bound.
    #[derive(Deserialize)]
    struct LoadRecord {
        outcome: StepOutcome,
        contract: JsonObject,
    }
    match outcome {
        CallOutcomeEvent::Completed { record, .. } => {
            let record: LoadRecord = store.blob_json(record)?;
            if !record.outcome.succeeded() {
                return Ok(None);
            }
            let bound: Bound = serde_json::to_value(&record.contract)
                .and_then(serde_json::from_value)
                .map_err(|error| invalid(stream, format!("a load's result: {error}")))?;
            Ok(Some(bound.package))
        }
        CallOutcomeEvent::Pending { request, .. } => {
            let ResolutionRequest::Approval { gate, .. } = store.blob_json(request)? else {
                return Ok(None);
            };
            let payload = match (&gate.payload, &gate.payload_artifact) {
                (Some(payload), _) => payload.clone(),
                (None, Some(artifact)) => {
                    crate::services::read_json_artifact(&paths.artifacts(), artifact)
                        .map_err(|reason| invalid(stream, format!("a load's request: {reason}")))?
                }
                (None, None) => return Ok(None),
            };
            let bound: Bound = serde_json::to_value(&payload)
                .and_then(serde_json::from_value)
                .map_err(|error| invalid(stream, format!("a load's request: {error}")))?;
            Ok(Some(bound.package))
        }
        _ => Ok(None),
    }
}
