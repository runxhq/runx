//! One pass over a loop (§5 to §7): its file's revision taken in, its live
//! runs judged and settled, its due times put in its inbox, and, when it's
//! running with nothing live and events waiting, a wake claimed and run.
//! Every step commits at the record's version it read.

use runx_contracts::Actor;
use std::path::PathBuf;

use chrono::{DateTime, SecondsFormat, Utc};
use runx_contracts::{JsonValue, ResolutionRequest, RunOutcome};
use runx_runtime::Read;
use runx_runtime::orchestrator::{DrivePolicy, ResumeRequest, RunResult, SkillRunRequest};
use runx_runtime::registry::resolve::resolve_project_method;
use runx_runtime::run_record::{RunJudged, RunStanding, RunWaits};
use runx_runtime::{HostEvents, HostName, RunAuthority};
use serde_json::{Map, Value, json};

use crate::clock;
use crate::file::{Calls, Late, LoopFile, LoopName, digest};
use crate::records::{Ending, InboxEvent, RecordEvent};
use crate::state::{Live, LoopState, Status};
use crate::store::{Claim, Decision};
use crate::{LoopError, Loops, context};

/// What a pass's wake decided.
enum Waking {
    /// Nothing woke it.
    Not,
    /// It waits on the person's setup.
    Setup,
    /// It couldn't run, and why.
    Couldnt(String),
    /// Run `run` started.
    Woke { run: String },
}

/// What one pass did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Passed {
    /// The run a wake started.
    pub woke: Option<String>,
    /// Each run that settled, and how.
    pub settled: Vec<(String, Ending)>,
    /// Why the loop couldn't run, when it couldn't.
    pub couldnt: Option<String>,
    /// What the live wake waits on, while it's open.
    pub waiting: Option<RunWaits>,
    /// The earliest time something is next due: a clock time, a proposed
    /// wake, a retry, or the time a live run waits for.
    pub next: Option<DateTime<Utc>>,
    /// The times the person's runs and a check wait for, which the pass's
    /// next wake counts.
    pub(crate) people_until: Option<DateTime<Utc>>,
    /// The host schedules an unsuccessful live drive separately. Never
    /// fold its elapsed wait back into the next independent deadline.
    deferred_live: bool,
}

impl Passed {
    /// A driver in another process can release its lock without committing
    /// anything else. The owning loop must observe that release eventually.
    pub(crate) fn recheck_driver(&mut self, judged: &Judged, now: DateTime<Utc>) {
        if matches!(judged, Judged::Open(RunWaits::Driving)) {
            let at = now + chrono::Duration::seconds(60);
            self.people_until = Some(self.people_until.map_or(at, |other| other.min(at)));
        }
    }

    fn finish(
        mut self,
        trouble: Option<LoopError>,
        next: &mut Option<DateTime<Utc>>,
    ) -> Result<Self, LoopError> {
        if !self.deferred_live
            && let Some(RunWaits::Until(at)) = self.waiting
        {
            self.next = Some(self.next.map_or(at, |next| next.min(at)));
        }
        if let Some(at) = self.people_until {
            self.next = Some(self.next.map_or(at, |next| next.min(at)));
        }
        *next = self.next;
        trouble.map_or(Ok(self), Err)
    }
}

/// Whether a named action admitted new work or opened its matching live run.
#[derive(Debug, PartialEq, Eq)]
pub enum PersonRunStart {
    Started(String),
    Opened(String),
}

/// How a run's end was judged.
pub(crate) enum Judged {
    Open(RunWaits),
    Ended {
        ending: Ending,
        result: Value,
        spent: u64,
        /// It failed after the person declined something in it: its retry
        /// would only ask them again for what they refused.
        refused_by_person: bool,
        /// What the person decided in its turns, oldest first, which its
        /// settlement records for the turns after it (control.md 5c).
        decided: Vec<runx_runtime::run_record::Decision>,
    },
}

/// A loop's run as runx starts it: its skill, owner and method.
#[derive(Clone)]
pub(crate) struct Bound {
    pub(crate) skill_path: PathBuf,
    pub(crate) owner: String,
    pub(crate) registry: Option<runx_runtime::registry::SignedPackage>,
    pub(crate) method: String,
}

/// The person's decisions in `run`, recorded with its settlement at
/// `ended`, when it holds any.
fn decisions_of(
    run: &str,
    decisions: Vec<runx_runtime::run_record::Decision>,
    ended: DateTime<Utc>,
) -> Option<RecordEvent> {
    (!decisions.is_empty()).then(|| RecordEvent::Decided {
        run: run.to_owned(),
        decisions,
        at: stamp(ended),
    })
}

/// The model run `run`'s last model call was to, as it recorded it at the
/// moment `read` reads.
fn last_called(
    read: &Read<'_>,
    env: &std::collections::BTreeMap<String, String>,
    cwd: &std::path::Path,
    run: &str,
) -> Option<String> {
    runx_runtime::run_record::run_view(read, env, cwd, run)
        .ok()?
        .steps
        .iter()
        .flat_map(|step| &step.rounds)
        .flat_map(|round| &round.model_calls)
        .max_by(|left, right| left.ended_at.cmp(&right.ended_at))
        .map(|call| call.model.as_str().to_owned())
}

/// A time as a loop's records write it.
#[must_use]
pub fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub(crate) fn instant(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

/// A fresh identity under `kind`, unique per call.
pub(crate) fn fresh(kind: &str) -> Result<String, LoopError> {
    let id = runx_runtime::run_record::mint_run_id(kind)
        .map_err(|error| LoopError::Runtime(error.to_string()))?;
    Ok(format!("{kind}/{id}"))
}

/// How long since `began`, on the real clock.
/// When loop `file`'s job is over, as a wake is told it (§20): its `ends`
/// as written and the instant that comes.
fn ends_words(file: &LoopFile) -> Result<Option<Value>, LoopError> {
    Ok(file
        .ends
        .as_ref()
        .zip(file.end()?)
        .map(|(written, at)| json!({"written": written.to_string(), "at": stamp(at)})))
}

/// The pause through which a run's `done` asks the person whether its loop's
/// job is over (§20): only a running loop pauses on it. One already paused
/// keeps its own pause, the done waiting beside it.
fn asks_done(state: &LoopState, events: &[RecordEvent], at: &str) -> Option<RecordEvent> {
    if state.status != Status::Running {
        return None;
    }
    events.iter().find_map(|event| match event {
        RecordEvent::Proposed {
            run,
            id,
            proposal: crate::records::Proposal::Done { why },
            refused: None,
            ..
        } => Some(RecordEvent::Paused {
            why: format!("its run says it's done: {why}"),
            at: at.to_owned(),
            run: Some(run.clone()),
            asks: Some(id.clone()),
        }),
        _ => None,
    })
}

pub(crate) fn since(began: std::time::Instant) -> chrono::Duration {
    chrono::Duration::from_std(began.elapsed()).unwrap_or(chrono::Duration::zero())
}

// Keep the claim valid only through this billing day and any applicable
// loop end. Anchor the supplied clock before preparation, including for
// simulations, and let the store enforce the limit under its writer lock.
pub(crate) fn claim_limit(
    began: std::time::Instant,
    at: DateTime<Utc>,
    day_end: DateTime<Utc>,
    end: Option<DateTime<Utc>>,
) -> std::time::Instant {
    let until = end.map_or(day_end, |time| day_end.min(time));
    began + (until - at).to_std().unwrap_or_default()
}

fn to_store(value: Value) -> Result<JsonValue, LoopError> {
    serde_json::from_value(value).map_err(|error| LoopError::json("a loop's inputs", &error))
}

pub(crate) fn stored_inputs(
    inputs: &Map<String, Value>,
) -> Result<runx_contracts::JsonObject, LoopError> {
    inputs
        .iter()
        .map(|(key, value)| Ok((key.clone(), to_store(value.clone())?)))
        .collect()
}

fn names_absolute_path(value: &Value) -> bool {
    match value {
        Value::String(value) => std::path::Path::new(value).is_absolute(),
        Value::Object(values) => values.values().any(names_absolute_path),
        Value::Array(values) => values.iter().any(names_absolute_path),
        _ => false,
    }
}

impl Loops {
    /// One pass over loop `name` at `now`.
    pub fn pass(&self, name: &LoopName, now: DateTime<Utc>) -> Result<Passed, LoopError> {
        self.pass_with_deadline(name, now, &mut None)
    }

    /// Like [Self::pass], preserving the next independent deadline even
    /// when a continuation error is reported after productive work.
    pub fn pass_with_deadline(
        &self,
        name: &LoopName,
        now: DateTime<Utc>,
        next: &mut Option<DateTime<Utc>>,
    ) -> Result<Passed, LoopError> {
        *next = None;
        let entered = std::time::Instant::now();
        let clock = || now + since(entered);
        let mut passed = Passed::default();
        // The record is read once: each act after decides on it as the one
        // before left it.
        let mut state = self.state_now(name)?;
        let mut errors = Vec::new();
        if state.retired_check()
            && let Err(error) = self.finish_removed_check(name, &mut state, clock())
        {
            errors.push(format!("could not close removed check: {error}"));
        }
        // A removed loop can still owe a file to another loop.
        if !state.unwritten.is_empty()
            && let Err(error) = self.write_accepted(name, &mut state, clock(), None)
        {
            errors.push(format!("could not publish accepted changes: {error}"));
        }
        // An unfinished removal owns its continuations, never a new admission.
        let valid = if state.retired_check() {
            false
        } else {
            self.take_revision(name, &mut state, clock())?
        };
        // One missing continuation must not strand another. Each attempt
        // sees the time spent driving those before it.
        for wake in state
            .parked
            .values()
            .chain(state.live.iter())
            .cloned()
            .collect::<Vec<_>>()
        {
            let run = wake.run.clone();
            if let Err(error) = self.settle_wake(
                name,
                &mut state,
                wake,
                (clock(), chrono::Duration::zero()),
                &mut passed,
            ) {
                errors.push(format!("could not continue {run}: {error}"));
            }
        }
        if let Err(error) = self.settle_people(name, &mut state, clock(), &mut passed, true) {
            errors.push(error.to_string());
        }
        if !state.retired_check()
            && let Some(check) = state.goal.checking.as_ref().map(|check| check.run.clone())
            && let Err(error) = self.settle_check(name, &mut state, clock(), &mut passed)
        {
            errors.push(format!("could not continue {check}: {error}"));
        }
        let trouble = |errors: Vec<String>| {
            (!errors.is_empty()).then(|| LoopError::Runtime(errors.join("; ")))
        };
        let now = clock();
        // A file that doesn't validate starts nothing until it does: no wake
        // runs on the revision before it as if nothing were wrong.
        if !valid || state.active_token().is_none() {
            passed.couldnt = state.couldnt.clone();
            return passed.finish(trouble(errors), next);
        }
        let revision = state.active_token();
        let stale = |state: &LoopState| state.active_token() != revision;
        if let Some(file) = state.active_file().transpose()? {
            // A loop whose end came stops before anything else runs, a late
            // clock time among it (§20).
            let end = file.end()?;
            let mut wake_failed = false;
            let work = (|| -> Result<(), LoopError> {
                if let Some(end) = end
                    && end <= now
                    && matches!(state.status, Status::Running | Status::Paused { .. })
                {
                    self.reach_end(name, &mut state, &file, end)?;
                    if stale(&state) {
                        return Ok(());
                    }
                }
                let running = state.status == Status::Running;
                if running {
                    self.fire(name, &mut state, &file, now)?;
                    if stale(&state) {
                        return Ok(());
                    }
                }
                // The person's "run now" or message wakes the loop whatever its
                // state: their explicit act. The loop stays as it was. A host
                // giving way claims no new wake, however long settling took.
                if (state.live.is_none()
                    || (self.conversation() == Some(name)
                        && passed.waiting == Some(RunWaits::Person)))
                    && !self.giving_way()
                {
                    if let Err(error) = self.wake(name, &mut state, &file, clock(), &mut passed) {
                        wake_failed = true;
                        errors.push(error.to_string());
                    }
                    if stale(&state) {
                        return Ok(());
                    }
                }
                // A wake or evaluator may have run inline across a deadline
                // or into a new billing day. Re-read time before every admission.
                let after = |state: &mut LoopState, at| -> Result<(), LoopError> {
                    if let Some(end) = end
                        && end <= at
                        && matches!(state.status, Status::Running | Status::Paused { .. })
                    {
                        self.reach_end(name, state, &file, end)?;
                    }
                    Ok(())
                };
                let mut now = clock();
                after(&mut state, now)?;
                if stale(&state) {
                    return Ok(());
                }
                if state.status == Status::Running && !self.giving_way() {
                    self.check_when_due(name, &mut state, &file, clock(), &mut passed)?;
                    if stale(&state) {
                        return Ok(());
                    }
                    if file.goal.is_some() {
                        now = clock();
                        after(&mut state, now)?;
                    }
                    if stale(&state) {
                        return Ok(());
                    }
                    if state.status == Status::Running && !self.giving_way() {
                        self.revise_when_owed(name, &mut state, &file, clock())?;
                        now = clock();
                        if !stale(&state) {
                            after(&mut state, now)?;
                        }
                        if stale(&state) {
                            return Ok(());
                        }
                    }
                }
                Ok(())
            })();
            if let Err(error) = work {
                errors.push(error.to_string());
            }
            // Keep independent deadlines even when a queued message cannot
            // be judged. A changed revision gets a fresh pass.
            let now = clock();
            if !stale(&state) {
                let mut consider =
                    |at| passed.next = Some(passed.next.map_or(at, |next| next.min(at)));
                if matches!(state.status, Status::Running | Status::Paused { .. })
                    && let Some(at) = end
                {
                    consider(at);
                }
                if state.status == Status::Running {
                    if let Some(at) = Self::clock_due(&state, &file) {
                        consider(at);
                    }
                    if let Some(at) = Self::check_due(&state, &file) {
                        consider(at.max(now));
                    }
                    match self.moment(|read| self.message_due(read, name, &state, &file, now)) {
                        // On an unrecorded failure the host owns this retry.
                        // Only independent work can shorten that interval.
                        Ok(Some(at)) if !wake_failed || at > now => consider(at),
                        Ok(_) => {}
                        Err(error) => errors.push(error.to_string()),
                    }
                }
            }
        }
        passed.finish(trouble(errors), next)
    }

    /// Stop loop `name`, whose job was over at `end`, by its file's `ends`,
    /// and tell the person once, with its goal's last check when it has one
    /// (§20). A wake under way goes on to its end, as on any stop.
    fn reach_end(
        &self,
        name: &LoopName,
        state: &mut LoopState,
        file: &LoopFile,
        end: DateTime<Utc>,
    ) -> Result<(), LoopError> {
        let revision = state.active_token();
        let ends = file
            .ends
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default();
        self.decide(name, state, |state| {
            // An extended or replaced revision owns its own end.
            if revision.is_none()
                || state.active_token() != revision
                || !matches!(state.status, Status::Running | Status::Paused { .. })
            {
                return Ok(Decision::answer(()));
            }
            let standing = file
                .goal
                .as_ref()
                .zip(state.goal.last.as_ref())
                .filter(|_| state.goal.of == file.goal.as_ref().map(crate::file::Goal::digest))
                .map(|(goal, last)| {
                    let answer = match last.answer() {
                        "met" => "met",
                        "not_met" => "not met",
                        "inconclusive" => "couldn't be told",
                        _ => "couldn't be checked",
                    };
                    format!(". Its goal, “{}”, was last {answer}", goal.says)
                })
                .unwrap_or_default();
            Ok(Decision::commit(
                vec![RecordEvent::Stopped {
                    by: Actor::Runx,
                    why: format!("it reached its end, {ends}"),
                    at: stamp(end),
                    told: Some(format!("{name} reached its end, {ends}{standing}.")),
                }],
                (),
            ))
        })
        .map(drop)
    }

    /// Why loop `name`, whose file is `file`, can't run again at `now`: its
    /// end came (§20).
    pub(crate) fn ended(
        name: &LoopName,
        file: &LoopFile,
        now: DateTime<Utc>,
    ) -> Result<(), LoopError> {
        match (file.end()?, &file.ends) {
            (Some(end), Some(ends)) if end <= now => Err(LoopError::Refused(format!(
                "loop {name} reached its end, {ends}: move or remove its `ends` to run it again"
            ))),
            _ => Ok(()),
        }
    }

    /// The loop's file as written, taken as its revision when it validates
    /// and isn't the one the loop runs or holds pending, an earlier one it
    /// went back to among them. One that doesn't validate is the loop's
    /// "couldn't run" until it does. Whether the file validates.
    pub(crate) fn take_revision(
        &self,
        name: &LoopName,
        state: &mut LoopState,
        now: DateTime<Utc>,
    ) -> Result<bool, LoopError> {
        // The record can move after a read. On conflict re-read the written
        // file too, so an old parse cannot displace a newer decision.
        self.decide(name, state, |state| {
            // An accepted revision precedes publication. Until publication
            // succeeds, the old file cannot be adopted as a newer revision.
            if state.publishing() {
                return Ok(Decision::answer(false));
            }
            let Some(crate::Written {
                bytes,
                file: parsed,
            }) = self.written(name)?
            else {
                return Ok(Decision::answer(true));
            };
            let file_digest = digest(bytes.as_bytes());
            let invalid = parsed
                .err()
                .map(|error| format!("its file doesn't validate: {error}"));
            let event = match &invalid {
                None if !state.invalid_file
                    && !state.removed
                    && [state.active.as_deref(), state.pending.as_deref()]
                        .contains(&Some(file_digest.as_str())) =>
                {
                    return Ok(Decision::answer(true));
                }
                None => RecordEvent::Revision {
                    digest: file_digest,
                    bytes,
                    at: stamp(now),
                },
                Some(why)
                    if state.invalid_file && state.couldnt.as_deref() == Some(why.as_str()) =>
                {
                    return Ok(Decision::answer(false));
                }
                Some(why) => RecordEvent::Couldnt {
                    through: None,
                    check: false,
                    why: why.clone(),
                    at: stamp(now),
                    retry_at: stamp(now),
                    file: true,
                },
            };
            Ok(Decision::commit(vec![event], invalid.is_none()))
        })
        .map(|(valid, _)| valid)
    }

    /// Put each clock time that came due in the inbox, moving its frontier
    /// past it in the same commit, and each proposed wake whose time came.
    fn fire(
        &self,
        name: &LoopName,
        state: &mut LoopState,
        file: &LoopFile,
        now: DateTime<Utc>,
    ) -> Result<(), LoopError> {
        let revision = state.active_token();
        let current = |state: &LoopState| {
            revision.is_some()
                && state.active_token() == revision
                && state.status == Status::Running
        };
        for trigger in file.on.iter().filter(|trigger| trigger.is_clock()) {
            let id = trigger.id();
            self.decide(name, state, |state| {
                // A changed file must be parsed again before any clock can fire.
                if !current(state) {
                    return Ok(Decision::answer(()));
                }
                let Some(frontier) = state.frontiers.get(&id) else {
                    // A trigger's times count from the revision that
                    // activated it: none before now.
                    return Ok(Decision::commit(
                        vec![RecordEvent::Frontier {
                            trigger: id.clone(),
                            revision: state.active.clone().unwrap_or_default(),
                            anchor: stamp(now),
                            covered_until: stamp(now),
                            skipped: 0,
                        }],
                        (),
                    ));
                };
                let Some(due) = clock::due(trigger, frontier.anchor, frontier.covered_until, now)
                else {
                    return Ok(Decision::answer(()));
                };
                let behind = now - due.latest;
                let late = due.count > 1 || behind > file.policy.grace.0;
                let skip = file.policy.late == Late::Skip && behind > file.policy.grace.0;
                Ok(Decision::Commit {
                    acceptance: None,
                    record: vec![RecordEvent::Frontier {
                        trigger: id.clone(),
                        revision: frontier.revision.clone(),
                        anchor: stamp(frontier.anchor),
                        covered_until: stamp(now),
                        skipped: if skip { due.count } else { due.count - 1 },
                    }],
                    inbox: (!skip).then(|| {
                        Box::new((
                            name.clone(),
                            InboxEvent::Clock {
                                identity: format!(
                                    "clock/{id}/{}",
                                    due.latest.to_rfc3339_opts(SecondsFormat::Secs, true)
                                ),
                                due: stamp(due.latest),
                                late: late.then_some(due.count),
                                why: Some(trigger.to_string()),
                                away: late.then(|| self.away_over(due.latest)).flatten(),
                            },
                        ))
                    }),
                    answer: (),
                })
            })?;
        }
        let due_wakes = state
            .wakes
            .values()
            .filter(|wake| wake.at <= now)
            .map(|wake| wake.identity.clone())
            .collect::<Vec<_>>();
        for identity in due_wakes {
            self.decide(name, state, |state| {
                // One another writer fired or took back meanwhile is gone,
                // and one stopped or paused meanwhile fires none.
                let Some(wake) = state
                    .wakes
                    .values()
                    .find(|wake| wake.identity == identity)
                    .filter(|_| current(state))
                else {
                    return Ok(Decision::answer(()));
                };
                Ok(Decision::Commit {
                    acceptance: None,
                    record: vec![RecordEvent::Fired {
                        identity: identity.clone(),
                    }],
                    inbox: Some(Box::new((
                        name.clone(),
                        InboxEvent::Clock {
                            identity: identity.clone(),
                            due: stamp(wake.at),
                            late: None,
                            why: Some(wake.why.clone()),
                            away: None,
                        },
                    ))),
                    answer: (),
                })
            })?;
        }
        Ok(())
    }

    /// The file loop `name`, at `state`, runs: its active revision's, else
    /// its file as written, refused in its own words when it doesn't
    /// validate; none when it has neither.
    pub fn file(&self, name: &LoopName, state: &LoopState) -> Result<Option<LoopFile>, LoopError> {
        if state.removing() {
            return Ok(None);
        }
        if !state.removed
            && let Some(file) = state.active_file()
        {
            return file.map(Some);
        }
        self.written(name)?.map(|written| written.file).transpose()
    }

    /// When loop `name`, at `state`, is next due, reading its inbox at the
    /// same moment as that state.
    pub(crate) fn next(
        &self,
        at: &Read<'_>,
        name: &LoopName,
        state: &LoopState,
        now: DateTime<Utc>,
    ) -> Result<Option<DateTime<Utc>>, LoopError> {
        if state.status != Status::Running || state.active_token().is_none() {
            return Ok(None);
        }
        match state.active_file().transpose()? {
            Some(file) => {
                let next = Self::clock_due(state, &file)
                    .into_iter()
                    .chain(self.message_due(at, name, state, &file, now)?)
                    .min();
                let end = file.end()?;
                Ok(next.filter(|at| end.is_none_or(|end| *at < end)))
            }
            None => Ok(None),
        }
    }

    /// Only a new personal request inside this exact bounded batch can
    /// wake a stopped loop. A previously refused request is not new.
    fn person_waiting(
        &self,
        name: &LoopName,
        state: &LoopState,
        events: &[(u64, InboxEvent)],
    ) -> bool {
        if state.unassigned()
            || state.decision().is_some()
            || (self.conversation() == Some(name) && state.next_batch().is_some())
        {
            return false;
        }
        let through = state.serial_retry_through().max(
            events
                .first()
                .and_then(|(from, _)| state.admission_for(*from))
                .and_then(|delay| delay.through),
        );
        events
            .iter()
            .any(|(version, event)| Some(*version) > through && is_persons(event))
    }

    // Only a person asking the workspace conversation a new question can
    // pass a decision. Never skip a different event at the head of the inbox.
    fn following_messages(
        &self,
        read: &Read<'_>,
        name: &LoopName,
        state: &LoopState,
        file: &LoopFile,
    ) -> Result<Vec<(u64, InboxEvent)>, LoopError> {
        if self.conversation() != Some(name)
            || state.status != Status::Running
            || state.decision().is_some()
            || state.serial_retry_through().is_some()
        {
            return Ok(Vec::new());
        }
        let after = state
            .live
            .as_ref()
            .map_or(state.position, |live| state.position.max(live.through));
        let events: Vec<_> = self
            .inbox_after(
                read,
                name,
                after,
                file.policy.batch,
                file.policy.batch_bytes,
            )?
            .into_iter()
            .take_while(|(_, event)| person_message(event))
            .collect();
        if events.is_empty() {
            return Ok(events);
        }
        if self.can_pass_wakes(read, name, state)? {
            Ok(events)
        } else {
            Ok(Vec::new())
        }
    }

    fn can_pass_wakes(
        &self,
        read: &Read<'_>,
        name: &LoopName,
        state: &LoopState,
    ) -> Result<bool, LoopError> {
        if self.conversation() != Some(name)
            || state.status != Status::Running
            || state.decision().is_some()
            || state.serial_retry_through().is_some()
        {
            return Ok(false);
        }
        for wake in state.open_wakes() {
            let count = u32::try_from(wake.through - wake.from + 1).unwrap_or(u32::MAX);
            let prior = self.inbox_after(read, name, wake.from - 1, count, u64::MAX)?;
            if prior.last().map(|(at, _)| *at) != Some(wake.through)
                || !prior.iter().all(|(_, event)| person_message(event))
            {
                return Ok(false);
            }
            let Some(standing) = self.recorded_standing(read, &wake.run)? else {
                return Ok(false);
            };
            let (waits, judged) = self.waits(read, &standing)?;
            let mut human = false;
            for request in &standing.waiting {
                match &request.request {
                    ResolutionRequest::Approval { .. } | ResolutionRequest::Input { .. } => {
                        human |= !judged.answered.contains(request.address.as_str());
                    }
                    ResolutionRequest::Turn { .. } => {}
                    _ => return Ok(false),
                }
            }
            if waits != RunWaits::Person || !human {
                return Ok(false);
            }
        }
        Ok(true)
    }

    // Existing reservations belong to their original runs and billing days.
    // Let a later chat message use only unreserved capacity.
    fn admission_delay(
        &self,
        name: &LoopName,
        state: &LoopState,
        file: &LoopFile,
        events: &[(u64, InboxEvent)],
        now: DateTime<Utc>,
    ) -> Result<Option<DateTime<Utc>>, LoopError> {
        // A person's new Run Now can release a held loop after a repair.
        // Neither polling the old request nor an unrelated message does.
        let mut delay = events
            .first()
            .map_or_else(|| state.admission(), |(from, _)| state.admission_for(*from))
            .and_then(|delay| {
                let asked_again = delay.through.is_some_and(|through| {
                    let through = through.max(state.serial_retry_through().unwrap_or_default());
                    events.iter().any(|(at, event)| {
                        *at > through
                            && matches!(
                                event,
                                InboxEvent::Manual {
                                    by: Actor::Person { .. },
                                    ..
                                }
                            )
                    })
                });
                (!asked_again).then_some(delay.retry_at)
            });
        if self.conversation() == Some(name)
            && (state.live.is_some() || !state.parked.is_empty())
            && let Some(limit) = file.policy.spend.per_day_micro_usd()
        {
            let (day, _, end) = file.day_zone().day_bounds(now)?;
            if state.left_today(limit, &day) == 0 {
                delay = Some(delay.map_or(end, |at| at.max(end)));
            }
        }
        Ok(delay)
    }

    fn pending_batch(
        &self,
        read: &Read<'_>,
        name: &LoopName,
        state: &LoopState,
        file: &LoopFile,
    ) -> Result<Vec<(u64, InboxEvent)>, LoopError> {
        if let Some(wake) = state.next_batch().map(|b| &b.wake).filter(|w| {
            w.overlapping || w.from <= state.position || self.conversation() == Some(name)
        }) {
            if state.live.is_some() {
                // A different retry cannot replace a foreground claim.
                // It need not prevent a new question passing a human wait.
                return self.following_messages(read, name, state, file);
            }
            if state.status != Status::Running
                || state.decision().is_some()
                || (!state.parked.is_empty() && !self.can_pass_wakes(read, name, state)?)
            {
                return Ok(Vec::new());
            }
            let count = u32::try_from(wake.through - wake.from + 1).unwrap_or(u32::MAX);
            let events = self.inbox_after(read, name, wake.from - 1, count, u64::MAX)?;
            if events.last().map(|(at, _)| *at) != Some(wake.through) {
                return Err(LoopError::Runtime(format!(
                    "loop {name} lost the batch for {}",
                    wake.run
                )));
            }
            return Ok(events);
        }
        if state.open_wakes().next().is_some() {
            return self.following_messages(read, name, state, file);
        }
        let mut events = self.inbox_after(
            read,
            name,
            state.position,
            file.policy.batch,
            file.policy.batch_bytes,
        )?;
        // A refused following message is independent even if the only
        // live wake subsequently failed before a second claim was made.
        if let Some(i) = events
            .iter()
            .enumerate()
            .skip(1)
            .find_map(|(i, (from, _))| {
                (state.admission_for(*from).is_some() || state.batches.contains_key(from))
                    .then_some(i)
            })
        {
            events.truncate(i);
        }
        Ok(events)
    }

    fn retry_deadline(
        &self,
        name: &LoopName,
        state: &LoopState,
        file: &LoopFile,
        events: &[(u64, InboxEvent)],
        now: DateTime<Utc>,
    ) -> Result<Option<DateTime<Utc>>, LoopError> {
        let asked = self.person_waiting(name, state, events);
        let delay = self.admission_delay(name, state, file, events, now)?;
        let retry = state
            .next_batch()
            .filter(|b| events.first().is_none_or(|(from, _)| *from == b.wake.from))
            .filter(|b| b.wake.overlapping || self.conversation() == Some(name) || !asked)
            .and_then(|b| b.retry_at);
        Ok(delay.max(retry))
    }

    pub(crate) fn retry_at(
        &self,
        read: &Read<'_>,
        name: &LoopName,
        state: &LoopState,
        now: DateTime<Utc>,
    ) -> Result<Option<DateTime<Utc>>, LoopError> {
        if state.active_token().is_none()
            || matches!(state.status, Status::Paused { .. })
            || state.decision().is_some()
            || (state.retry_at.is_none() && state.admission().is_none())
        {
            return Ok(None);
        }
        let Some(file) = state.active_file().transpose()? else {
            return Ok(None);
        };
        let events = self.pending_batch(read, name, state, &file)?;
        if events.is_empty()
            || (state.status != Status::Running && !self.person_waiting(name, state, &events))
        {
            return Ok(None);
        }
        let end = if state.status == Status::Running {
            file.end()?
        } else {
            None
        };
        Ok(self
            .retry_deadline(name, state, &file, &events, now)?
            .filter(|at| end.is_none_or(|end| (*at).max(now) < end)))
    }

    fn clock_due(state: &LoopState, file: &LoopFile) -> Option<DateTime<Utc>> {
        let mut next: Option<DateTime<Utc>> = None;
        let mut consider = |at: DateTime<Utc>| next = Some(next.map_or(at, |next| next.min(at)));
        for trigger in file.on.iter().filter(|trigger| trigger.is_clock()) {
            if let Some(frontier) = state.frontiers.get(&trigger.id())
                && let Some(at) =
                    clock::next_after(trigger, frontier.anchor, frontier.covered_until)
            {
                consider(at);
            }
        }
        for wake in state.wakes.values() {
            consider(wake.at);
        }
        next
    }

    /// When the next eligible message can run.
    fn message_due(
        &self,
        at: &Read<'_>,
        name: &LoopName,
        state: &LoopState,
        file: &LoopFile,
        now: DateTime<Utc>,
    ) -> Result<Option<DateTime<Utc>>, LoopError> {
        let after = state
            .live
            .as_ref()
            .map_or(state.position, |live| state.position.max(live.through));
        if !state.batches.is_empty() || self.inbox_version(at, name)? > after {
            let events = self.pending_batch(at, name, state, file)?;
            if !events.is_empty() {
                let setup = state
                    .active
                    .as_ref()
                    .and_then(|rev| state.setup.get(rev))
                    .is_some_and(|req| !req.is_empty());
                let retry = self
                    .retry_deadline(name, state, file, &events, now)?
                    .unwrap_or(now)
                    .max(now);
                return Ok(Some(if setup {
                    retry.max(now + chrono::Duration::seconds(30))
                } else {
                    retry
                }));
            }
        }
        Ok(None)
    }

    /// Claim the inbox's events past the loop's position and start the run
    /// that works them, in one commit, then settle it if it ended.
    fn wake(
        &self,
        name: &LoopName,
        state: &mut LoopState,
        file: &LoopFile,
        now: DateTime<Utc>,
        passed: &mut Passed,
    ) -> Result<(), LoopError> {
        let revision = state.active_token();
        let began = std::time::Instant::now();
        match self
            .decide(name, state, |state| {
                let now = now + since(began);
                if revision.is_none()
                    || state.active_token() != revision
                    || (state.status == Status::Running
                        && file.end()?.is_some_and(|end| end <= now))
                {
                    return Ok(Decision::answer(Waking::Not));
                }
                self.waking(name, state, file, now)
            })?
            .0
        {
            Waking::Woke { run } => {
                passed.woke = Some(run);
                passed.waiting = None;
                self.settle_live(name, state, (now, since(began)), passed)
            }
            Waking::Couldnt(why) => {
                passed.couldnt = Some(why);
                Ok(())
            }
            // It waits on the person's setup: its host comes back for it.
            Waking::Setup => {
                passed.next = Some(now + chrono::Duration::seconds(30));
                Ok(())
            }
            Waking::Not => Ok(()),
        }
    }

    /// The wake loop `name` decides at `state`: none, when nothing's due or
    /// it waits on the person's setup or a retry's time; that it couldn't
    /// run; or the run started on the inbox's events past its position, its
    /// claim on them committed with its start, and any setup it waited on
    /// cleared with it.
    fn waking(
        &self,
        name: &LoopName,
        state: &LoopState,
        file: &LoopFile,
        now: DateTime<Utc>,
    ) -> Result<Decision<Waking>, LoopError> {
        let preparing = std::time::Instant::now();
        // What decided a wake is decided again on the record as it stands:
        // a wake under way, or a loop that stopped and nothing the person
        // asked, starts none. A host giving way claims none, which its pass
        // says before it decides one.
        let running = state.status == Status::Running;
        let events = self.moment(|read| self.pending_batch(read, name, state, file))?;
        if !(running || self.person_waiting(name, state, &events)) {
            return Ok(Decision::answer(Waking::Not));
        }
        if self
            .retry_deadline(name, state, file, &events, now)?
            .unwrap_or(now)
            .max(now)
            > now
        {
            return Ok(Decision::answer(Waking::Not));
        }
        let (Some((from, _)), Some((through, _))) = (events.first(), events.last()) else {
            return Ok(Decision::answer(Waking::Not));
        };
        let (from, through) = (*from, *through);
        let couldnt = |why: String| {
            Decision::commit(
                vec![Self::couldnt_record(
                    state,
                    file,
                    now + since(preparing),
                    from,
                    through,
                    &why,
                )],
                Waking::Couldnt(why),
            )
        };
        let bound = match self.bind(&file.calls) {
            Ok(bound) => bound,
            Err(why) => return Ok(couldnt(why)),
        };
        let revision = state.active.clone().unwrap_or_default();
        let setup = match self.check_bound_setup(
            file,
            &bound,
            state.connections.get(&revision),
            now,
            false,
        ) {
            Ok(setup) => setup,
            Err(error) => return Ok(couldnt(error.to_string())),
        };
        let recorded = state.setup.get(&revision).map_or(&[][..], Vec::as_slice);
        // The setup it waited on is done: cleared with whatever it decides.
        let cleared = (!recorded.is_empty()).then(|| RecordEvent::Setup {
            revision: revision.clone(),
            requirements: Vec::new(),
        });
        let couldnt = |why: String| {
            let mut record = vec![Self::couldnt_record(
                state,
                file,
                now + since(preparing),
                from,
                through,
                &why,
            )];
            record.extend(cleared.clone());
            Decision::commit(record, Waking::Couldnt(why))
        };
        if !setup.requirements.is_empty() {
            return Ok(if recorded == setup.requirements.as_slice() {
                Decision::answer(Waking::Setup)
            } else {
                Decision::commit(
                    vec![RecordEvent::Setup {
                        revision,
                        requirements: setup.requirements,
                    }],
                    Waking::Setup,
                )
            });
        }
        let admission = now + since(preparing);
        if running && file.end()?.is_some_and(|end| end <= admission) {
            return Ok(Decision::answer(Waking::Not));
        }
        let (day, start, end) = file.day_zone().day_bounds(admission)?;
        let reserved = file
            .policy
            .spend
            .per_day_micro_usd()
            .map(|limit| state.left_today(limit, &day));
        let authority = match self.authority(file, Some(&bound.owner), reserved, admission) {
            Ok(authority) => authority,
            Err(why) => return Ok(couldnt(why)),
        };
        let authority = state
            .active
            .as_ref()
            .and_then(|revision| state.connections.get(revision))
            .map_or_else(
                || authority.clone(),
                |connections| RunAuthority::with_connections(authority.clone(), connections),
            );
        // The saved authority may allow less than the day's remaining budget.
        let reserved = authority
            .as_ref()
            .and_then(|authority| authority.max_spend_micro_usd)
            .unwrap_or_default();
        let run = runx_runtime::run_record::mint_run_id(&file.calls.skill)
            .map_err(|error| LoopError::Runtime(error.to_string()))?;
        let mut claimed = vec![RecordEvent::Woke {
            run: run.clone(),
            from,
            through,
            revision: revision.clone(),
            reserved_micro_usd: reserved,
            day: day.clone(),
            at: stamp(admission),
        }];
        claimed.extend(cleared.clone());
        let late = events.iter().find_map(|(_, event)| match event {
            InboxEvent::Clock {
                late: Some(count),
                due,
                away,
                ..
            } => {
                let mut late = json!({
                    "occurrences": count,
                    "seconds": instant(due).map(|due| (admission - due).num_seconds()),
                });
                // Why, when its host says it wasn't running then.
                if let (Some(away), Some(late)) = (away, late.as_object_mut()) {
                    late.insert("away".to_owned(), json!(away));
                }
                Some(late)
            }
            _ => None,
        });
        // What the person said to the loop is theirs, never evidence from
        // outside: it leads what the run reads, and the batch holds the rest.
        let (said, others): (Vec<_>, Vec<_>) =
            events.iter().partition(|(_, event)| person_message(event));
        let entries = |events: Vec<&(u64, InboxEvent)>| {
            events
                .into_iter()
                .map(|(version, event)| {
                    let mut value = serde_json::to_value(event)
                        .map_err(|error| LoopError::json("a loop's batch", &error))?;
                    let mut entry = value
                        .get_mut("data")
                        .map(Value::take)
                        .unwrap_or(Value::Null);
                    if let Some(object) = entry.as_object_mut() {
                        object.insert("kind".to_owned(), json!(event.kind()));
                        object.insert("version".to_owned(), json!(version));
                    }
                    Ok(entry)
                })
                .collect::<Result<Vec<_>, LoopError>>()
        };
        let (said, batch) = (entries(said)?, entries(others)?);
        // A method that answers the person reads each loop it's about, the
        // conversation so far and the workspace's loops, and closes on what
        // they said now: the last thing a model reads is what it answers.
        let answers_person =
            match crate::conversation::method_answers(&bound.skill_path, &bound.method) {
                Ok(answers) => answers,
                Err(why) => return Ok(couldnt(why)),
            };
        let answering = if answers_person {
            let runs = Self::runs_about(&said);
            match self
                .about(name, &said)
                .and_then(|about| self.answering_context(name, from, admission, (&about, &runs)))
            {
                Ok(context) => context,
                Err(error) => return Ok(couldnt(error.to_string())),
            }
        } else {
            Vec::new()
        };
        // A method that answers the person holds what they decided in its
        // runs as its conversation's turns; any other is told it with its
        // wake.
        let decided: &[crate::state::DecidedIn] = if answers_person { &[] } else { &state.decided };
        let now_text = stamp(admission);
        let mut current_context = Vec::with_capacity(5 + answering.len());
        current_context.extend(answering);
        current_context.push(context::wake(
            name.as_str(),
            &file.brief,
            &revision,
            &now_text,
            (state.last_answered_at.as_deref(), late),
            (
                &state.answers,
                decided,
                crate::goal::goal_words(file),
                ends_words(file)?,
            ),
            (&day, &stamp(start), &stamp(end)),
        )?);
        current_context.extend(crate::goal::last_checked(name, state, file, &now_text)?);
        current_context.push(context::batch(
            name.as_str(),
            batch,
            (from, through),
            &now_text,
        )?);
        if !said.is_empty() {
            current_context.push(context::said(
                name.as_str(),
                said,
                (from, through),
                &now_text,
            )?);
        }
        let request = self.request(
            &bound.skill_path,
            &run,
            &file.inputs,
            current_context,
            authority,
            DrivePolicy::Inline { max_rounds: None },
        )?;
        let limit = claim_limit(
            preparing,
            now,
            end,
            if running { file.end()? } else { None },
        );
        let claim = HostEvents {
            valid_before: Some(limit),
            host: HostName::new(crate::records::HOST)?,
            appends: Self::record_append(name, state, &claimed)?
                .into_iter()
                .collect(),
        };
        let started = self.driving(|| {
            self.orchestrator
                .run_claimed(
                    &request,
                    Some(&bound.method),
                    claim,
                    bound.registry.as_ref(),
                )
                .map(|_| ())
                .map_err(|error| error.to_string())
        });
        Ok(
            match self.claim(
                name,
                state.version,
                started,
                |fact| matches!(fact, RecordEvent::Woke { run: woke, .. } if *woke == run),
            )? {
                (Claim::Landed(_), after) => Decision::Claimed {
                    after,
                    answer: Waking::Woke { run },
                },
                (Claim::Overtaken, _) => Decision::Overtaken,
                // A wake the host's giving way stopped is decided afresh by
                // whoever runs next. No run started.
                (Claim::Failed(_), _) if self.giving_way() => Decision::answer(Waking::Not),
                (Claim::Failed(_), _) if std::time::Instant::now() >= limit => Decision::Overtaken,
                (Claim::Failed(why), _) => couldnt(why),
            },
        )
    }

    /// That the loop at `state` couldn't run at `now`, and when it's tried
    /// again: its backoff from how many times in a row it couldn't.
    fn couldnt_record(
        state: &LoopState,
        file: &LoopFile,
        now: DateTime<Utc>,
        from: u64,
        through: u64,
        why: &str,
    ) -> RecordEvent {
        let tries = state
            .admission_for(from)
            .map_or(1, |delay| delay.attempts.saturating_add(1));
        RecordEvent::Couldnt {
            through: Some(through),
            check: false,
            why: why.to_owned(),
            at: stamp(now),
            retry_at: stamp(now + file.policy.retry_after(tries)),
            file: false,
        }
    }

    /// Judge the live wake, drive it on when its time came, a model's turn
    /// waits or its process died, and settle it when it ended.
    /// `now` is the pass's; `ran` how long a wake this pass started ran. With
    /// the time driving it on took, that's when it ended: its settlement is
    /// recorded then, and its retry counted from then, so a run that took
    /// longer to fail than its backoff still waits the backoff out.
    fn settle_live(
        &self,
        name: &LoopName,
        state: &mut LoopState,
        time: (DateTime<Utc>, chrono::Duration),
        passed: &mut Passed,
    ) -> Result<(), LoopError> {
        let Some(live) = state.live.clone() else {
            return Ok(());
        };
        self.settle_wake(name, state, live, time, passed)
    }

    fn settle_wake(
        &self,
        name: &LoopName,
        state: &mut LoopState,
        live: Live,
        (now, mut ran): (DateTime<Utc>, chrono::Duration),
        passed: &mut Passed,
    ) -> Result<(), LoopError> {
        let Some(file) = state
            .revisions
            .get(&live.revision)
            .map(|(bytes, _)| LoopFile::parse(bytes.as_bytes()))
            .transpose()?
        else {
            return Err(LoopError::Runtime(format!(
                "loop {name}'s live wake names a revision its record doesn't hold"
            )));
        };
        let mut deferred = false;
        let mut judged = self.judge(&live.run)?;
        if let Judged::Open(waiting) = &judged
            && self.drives_on(waiting, now)
        {
            let began = std::time::Instant::now();
            deferred = !self.drive_on(&live.run)?;
            ran += since(began);
            judged = self.judge(&live.run)?;
        }
        let ended = now + ran;
        passed.recheck_driver(&judged, ended);
        match judged {
            Judged::Open(waiting) => {
                if state.parked.contains_key(&live.run) {
                    if let RunWaits::Until(at) = waiting
                        && (!deferred || at > now)
                    {
                        passed.people_until =
                            Some(passed.people_until.map_or(at, |next| next.min(at)));
                    }
                } else {
                    passed.deferred_live =
                        deferred && matches!(waiting,RunWaits::Until(at) if at<=now);
                    passed.waiting = Some(waiting);
                }
                Ok(())
            }
            Judged::Ended {
                ending,
                result,
                spent,
                refused_by_person,
                decided,
            } => {
                let told = self.took_message(name, live.from, live.through)?;
                let proposals = crate::proposals::checked(
                    self,
                    &crate::proposals::Ran {
                        run: &live.run,
                        told,
                    },
                    &live.revision,
                    &file,
                    &result,
                    ended,
                )?;
                // What the run chose for its setup, which the record keeps
                // where it's new for an account already chosen.
                let choices =
                    runx_runtime::run_record::setup_choices(&self.env, &self.cwd, &live.run)
                        .map_err(|error| LoopError::Runtime(error.to_string()))?;
                // Whether the run is past its batch: its ending moves on, or
                // the person's no in it ended it. One past it leaves nothing
                // to try again.
                let moved = ending.moves() || refused_by_person;
                let decisions = decisions_of(&live.run, decided, ended);
                let (settled, _) = self.decide(name, state, |state| {
                    // Settled once, by whoever reads it live first.
                    // Another host may have handed past it while we drove it.
                    let Some(live) = state.open_wakes().find(|wake| wake.run == live.run) else {
                        return Ok(Decision::answer(false));
                    };
                    let retired = state.last_removal != live.lifetime;
                    let moved = moved || retired;
                    let (failures, outages) = state.attempts(live);
                    let mut record = vec![RecordEvent::Settled {
                        run: live.run.clone(),
                        ending: ending.clone(),
                        through: moved.then_some(live.through),
                        changed: proposals.changed,
                        spent_micro_usd: spent,
                        retry_at: match ending {
                            _ if moved => None,
                            Ending::Failed { .. } => {
                                Some(stamp(ended + file.policy.retry_after(failures + 1)))
                            }
                            Ending::Unavailable { .. } => {
                                Some(stamp(ended + file.policy.retry_after(outages + 1)))
                            }
                            _ => None,
                        },
                        at: stamp(ended),
                    }];
                    record.extend(decisions.iter().cloned());
                    if retired {
                        record.extend(proposals.retired());
                        return Ok(Decision::commit(record, true));
                    }
                    if !moved
                        && let Some(why) = LoopState::pause_after(
                            &ending,
                            failures.saturating_add(1),
                            file.policy.on_failure.pause_after,
                        )
                    {
                        record.push(RecordEvent::Paused {
                            why,
                            at: stamp(ended),
                            run: Some(live.run.clone()),
                            asks: None,
                        });
                    } else {
                        record.extend(asks_done(state, &proposals.events, &stamp(ended)));
                    }
                    if state.active.as_deref() == Some(&live.revision) {
                        let mut choices = choices.clone();
                        let current = state.connections.get(&live.revision);
                        choices.retain(|address, choice| {
                            current.and_then(|choices| choices.get(address)).is_none_or(
                                |previous| previous != choice && previous.same_account(choice),
                            )
                        });
                        if !choices.is_empty() {
                            record.push(RecordEvent::SetupBound {
                                revision: live.revision.clone(),
                                connections: choices,
                            });
                        }
                    }
                    record.extend(proposals.events.iter().cloned());
                    Ok(Decision::commit(record, true))
                })?;
                if settled {
                    passed.settled.push((live.run, ending));
                }
                Ok(())
            }
        }
    }

    /// Settle each person's run on the loop that ended; and, where `drives`,
    /// take each open one further first, as the pass does. A start its host
    /// drives settles what ended and drives nothing, so whoever gave it
    /// never waits on a run.
    fn settle_people(
        &self,
        name: &LoopName,
        state: &mut LoopState,
        now: DateTime<Utc>,
        passed: &mut Passed,
        drives: bool,
    ) -> Result<(), LoopError> {
        let began = std::time::Instant::now();
        let mut errors = Vec::new();
        for person in state.people.values().cloned().collect::<Vec<_>>() {
            let run = person.run.clone();
            if let Err(error) =
                self.settle_person(name, state, now + since(began), passed, drives, person)
            {
                errors.push(format!("could not continue {run}: {error}"));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(LoopError::Runtime(errors.join("; ")))
        }
    }

    fn settle_person(
        &self,
        name: &LoopName,
        state: &mut LoopState,
        now: DateTime<Utc>,
        passed: &mut Passed,
        drives: bool,
        person: crate::state::PersonRun,
    ) -> Result<(), LoopError> {
        let Some(file) = state
            .revisions
            .get(&person.revision)
            .map(|(bytes, _)| LoopFile::parse(bytes.as_bytes()))
            .transpose()?
        else {
            return Ok(());
        };
        // A person's run is taken further as a wake is: when the time it
        // waits for came, a model's turn waits, or the process driving it
        // died.
        let mut deferred = false;
        let mut judged = self.judge(&person.run)?;
        let mut ended = now;
        if drives
            && let Judged::Open(waiting) = &judged
            && self.drives_on(waiting, now)
        {
            let began = std::time::Instant::now();
            deferred = !self.drive_on(&person.run)?;
            ended += since(began);
            judged = self.judge(&person.run)?;
        }
        passed.recheck_driver(&judged, ended);
        if let Judged::Open(RunWaits::Until(at)) = &judged
            && (!deferred || *at > now)
        {
            passed.people_until = Some(passed.people_until.map_or(*at, |next| next.min(*at)));
        }
        if let Judged::Ended {
            ending,
            result,
            spent,
            decided,
            ..
        } = judged
        {
            // A person's run of a method takes no message.
            let proposals = crate::proposals::checked(
                self,
                &crate::proposals::Ran {
                    run: &person.run,
                    told: false,
                },
                &person.revision,
                &file,
                &result,
                ended,
            )?;
            let decisions = decisions_of(&person.run, decided, ended);
            let (settled, _) = self.decide(name, state, |state| {
                // Settled once, by whoever reads it ended first.
                if state.people.values().all(|now| now.run != person.run) {
                    return Ok(Decision::answer(false));
                }
                let mut record = vec![RecordEvent::Settled {
                    run: person.run.clone(),
                    ending: ending.clone(),
                    through: None,
                    changed: proposals.changed,
                    spent_micro_usd: spent,
                    retry_at: None,
                    at: stamp(ended),
                }];
                record.extend(decisions.iter().cloned());
                if person.lifetime != state.last_removal {
                    record.extend(proposals.retired());
                    return Ok(Decision::commit(record, true));
                }
                record.extend(asks_done(state, &proposals.events, &stamp(ended)));
                record.extend(proposals.events.iter().cloned());
                Ok(Decision::commit(record, true))
            })?;
            if settled {
                passed.settled.push((person.run, ending));
            }
        }
        Ok(())
    }

    /// What run `run` waits on at the moment `read` reads while it's open,
    /// or that it ended, so a listing says a wake waiting on the person
    /// waits on them. How a sealed run settles is a pass's to work out.
    ///
    /// # Errors
    ///
    /// Returns why the run's record couldn't be read.
    pub fn waiting(&self, read: &Read<'_>, run: &str) -> Result<RunWaits, LoopError> {
        let standing = self.standing(read, run)?;
        Ok(self.waits(read, &standing)?.0)
    }

    /// How run `run` stands now: open and on what it waits, or how it
    /// ended, by its state, what it changed and who ended it (§7), its
    /// standing and its judging read at one moment.
    pub(crate) fn judge(&self, run: &str) -> Result<Judged, LoopError> {
        self.moment(|read| self.judge_at(read, run))
    }

    pub(crate) fn judge_at(&self, read: &Read<'_>, run: &str) -> Result<Judged, LoopError> {
        let standing = self.standing(read, run)?;
        match self.waits(read, &standing)? {
            (RunWaits::Ended, judged) => self.sealed(read, run, &standing, &judged),
            (waits, _) => Ok(Judged::Open(waits)),
        }
    }

    /// How run `run` stands at the moment `read` reads.
    pub(crate) fn standing(&self, read: &Read<'_>, run: &str) -> Result<RunStanding, LoopError> {
        self.recorded_standing(read, run)?
            .ok_or_else(|| LoopError::Runtime(format!("missing run {run}")))
    }

    pub(crate) fn recorded_standing(
        &self,
        read: &Read<'_>,
        run: &str,
    ) -> Result<Option<RunStanding>, LoopError> {
        match runx_runtime::run_record::run_standing(read, &self.env, &self.cwd, run) {
            Ok(standing) => Ok(Some(standing)),
            Err(runx_runtime::run_record::RunRecordError::UnknownRun { .. }) => Ok(None),
            Err(error) => Err(LoopError::Runtime(error.to_string())),
        }
    }

    // Keep unreadable runs owned, but never infer work or a human decision
    // from an absent record. Dispatch uses standing and reports the error.
    pub(crate) fn visible_wait(
        &self,
        read: &Read<'_>,
        run: &str,
    ) -> Result<Option<RunWaits>, LoopError> {
        self.recorded_standing(read, run)?
            .map(|standing| self.waits(read, &standing).map(|(wait, _)| wait))
            .transpose()
    }

    /// What `standing`'s run waits on, read at the moment `read` reads, as
    /// this host drives it, with what it was judged by: a model's turn is
    /// the person's where [`Self::turn_is_persons`] says.
    pub(crate) fn waits(
        &self,
        read: &Read<'_>,
        standing: &RunStanding,
    ) -> Result<(RunWaits, std::sync::Arc<RunJudged>), LoopError> {
        let judged = runx_runtime::run_record::run_judged(read, standing)
            .map_err(|error| LoopError::Runtime(error.to_string()))?;
        // Whose a model's turn is reads the model's config, which no commit
        // moves: whatever shows it is read again as runx turns.
        // A turn another driver works is that driver's: only the run's own
        // turns are ever the person's.
        let waits = match standing.waits(&judged) {
            RunWaits::Turn
                if standing
                    .waiting
                    .iter()
                    .any(|waited| self.turn_is_persons(waited, standing)) =>
            {
                RunWaits::Person
            }
            waits => waits,
        };
        Ok((waits, judged))
    }

    /// The queue, schedule and previous decisions show the same remaining
    /// requests, including while a driver is consuming another answer.
    pub(crate) fn unanswered_for_person(
        &self,
        waited: &runx_contracts::WaitedRequest,
        standing: &RunStanding,
        judged: &RunJudged,
    ) -> bool {
        !judged.answered.contains(waited.address.as_str())
            && (runx_runtime::run_record::persons(&waited.request, standing.run.driven)
                || self.turn_is_persons(waited, standing))
    }

    fn turn_is_persons(
        &self,
        waited: &runx_contracts::WaitedRequest,
        standing: &RunStanding,
    ) -> bool {
        if standing.run.driven || !matches!(waited.request, ResolutionRequest::Turn { .. }) {
            return false;
        }
        standing
            .turn_models
            .get(waited.address.as_str())
            .is_some_and(|model| {
                self.unworkable(model, standing.money_limit.is_some())
                    .is_some()
            })
    }

    /// How run `run`, whose `standing` says it's sealed with nothing it
    /// changed unknown, ended for its loop, read at the moment `read` reads.
    fn sealed(
        &self,
        read: &Read<'_>,
        run: &str,
        standing: &RunStanding,
        judged: &RunJudged,
    ) -> Result<Judged, LoopError> {
        let summary = &standing.run;
        let changes = judged.changes;
        {
            let outcome = summary.outcome.unwrap_or(RunOutcome::Failed);
            // Read from the record and the receipt alone, so a run whose
            // skill changed since still settles.
            let reason = summary
                .receipt_id
                .as_ref()
                .map(|id| runx_runtime::run_record::sealed_reason(read, id.as_str()))
                .transpose()
                .map_err(|e| LoopError::Runtime(e.to_string()))?
                .flatten();
            // Why it stopped, from its failure's own parts: what decided
            // it and where are its view's, never the person's line.
            let why = standing.stopped.as_ref().map(|stop| stop.reason_and_next());
            let label = outcome.label().to_owned();
            let ending = match (outcome, reason.as_deref()) {
                (_, Some("host_closed" | "approval_declined")) => Ending::Closed { outcome: label },
                (RunOutcome::Blocked, reason) => Ending::Refused {
                    outcome: label,
                    reason: why
                        .clone()
                        .unwrap_or_else(|| reason.unwrap_or("blocked").replace('_', " ")),
                },
                (
                    _,
                    Some(
                        reason @ ("authority_denied"
                        | "cost_limit_exceeded"
                        | "preflight_refused"
                        | "input_contract_invalid"),
                    ),
                ) => Ending::Refused {
                    outcome: label,
                    reason: why.clone().unwrap_or_else(|| reason.replace('_', " ")),
                },
                // Its model was unavailable and it changed nothing: the
                // loop couldn't run, no failure of its skill's. A cut
                // reply or a provider's refusal is the run's own failure.
                (RunOutcome::Failed, Some("drive_provider_unavailable")) if changes.done == 0 => {
                    Ending::Unavailable {
                        outcome: label,
                        why,
                        model: last_called(read, &self.env, &self.cwd, run),
                    }
                }
                (RunOutcome::Failed | RunOutcome::Killed | RunOutcome::TimedOut, _) => {
                    if changes.done > 0 {
                        Ending::FailedAfterChange {
                            outcome: label,
                            why,
                            changed: changes.done,
                        }
                    } else {
                        Ending::Failed {
                            outcome: label,
                            why,
                        }
                    }
                }
                _ => Ending::Answered { outcome: label },
            };
            // Only a run that completed proposes: what a step returned
            // before its run was closed, refused, blocked or failed is no
            // answer, and enacting it could end the loop or wake it on a
            // part. Read from the seal, never from how the ending is
            // classified.
            let result = if outcome == RunOutcome::Completed {
                self.loop_output(read, run)?
            } else {
                Value::Null
            };
            // A completed run whose loop output doesn't read failed as the
            // loop's run: nothing it says is enacted, and it's a failure
            // the person's day shows, after a change one they decide on.
            let (ending, result) = match (&ending, crate::proposals::unreadable(&result)) {
                (Ending::Answered { outcome }, Some(why)) => (
                    if changes.done > 0 {
                        Ending::FailedAfterChange {
                            outcome: outcome.clone(),
                            why: Some(why),
                            changed: changes.done,
                        }
                    } else {
                        Ending::Failed {
                            outcome: outcome.clone(),
                            why: Some(why),
                        }
                    },
                    Value::Null,
                ),
                _ => (ending, result),
            };
            let spent = runx_runtime::committed_spend(&self.env, &self.cwd, run)
                .map_err(LoopError::Runtime)?;
            let glance = runx_runtime::run_record::glance(read, run)
                .map_err(|error| LoopError::Runtime(error.to_string()))?;
            // A run the person said no in that then failed has had their
            // answer: it moves past its batch, as one their no ended does.
            let refused_by_person =
                matches!(ending, Ending::Failed { .. } | Ending::Unavailable { .. })
                    && glance.answers.iter().any(|answer| {
                        answer.by.is_person()
                            && answer.said == runx_runtime::run_record::Said::Declined
                    });
            Ok(Judged::Ended {
                ending,
                result,
                spent,
                refused_by_person,
                decided: glance.decisions(),
            })
        }
    }

    /// Whether an open run is driven on now: when the time it waits for
    /// came, a model's turn waits, an answer nothing took, or no process
    /// drives it, unless the host is giving way, whose next drives it on.
    pub(crate) fn drives_on(&self, waiting: &RunWaits, now: DateTime<Utc>) -> bool {
        !self.giving_way()
            && match waiting {
                RunWaits::Until(at) => *at <= now,
                RunWaits::Turn | RunWaits::Answered | RunWaits::Orphaned => true,
                _ => false,
            }
    }

    /// An empty resume recovers a lost driver as well as a waiting run.
    /// Its recorded method, installation and authority remain the runtime's.
    /// False when a host retry owns the next attempt.
    pub(crate) fn drive_on(&self, run: &str) -> Result<bool, LoopError> {
        let report = match &self.observe_drive {
            Some(observe) => match observe(run) {
                Some(report) => Some(report),
                None => return Ok(false),
            },
            None => None,
        };
        let mut progress = None;
        let result = self.driving(|| {
            self.orchestrator
                .resume_observing_progress(&self.continuation(run), &mut progress)
                .map(|run| run.status)
                .map_err(|error| error.to_string())
        });
        match result {
            Err(_) if self.giving_way() => Ok(false),
            Err(error) => {
                if let Some(report) = report {
                    // The host owns this failure and its retry. Leave
                    // other pass errors in the loop-wide result.
                    report(Err((error, progress)));
                    return Ok(false);
                }
                Err(LoopError::Runtime(error))
            }
            Ok(status) => {
                if matches!(
                    status,
                    runx_runtime::RunStatus::Accepted | runx_runtime::RunStatus::Failed
                ) {
                    // A contending driver may have taken the lock after
                    // reservation. Keep a retry without clearing a warning.
                    return Ok(false);
                }
                if let Some(report) = report {
                    report(Ok(()));
                }
                Ok(true)
            }
        }
    }

    /// The run's declared `loop` output: the last one a step of the run
    /// itself recorded, as `{"loop": …}`, or nothing when none did, at the
    /// moment `read` reads.
    fn loop_output(&self, read: &Read<'_>, run: &str) -> Result<Value, LoopError> {
        Ok(match self.last_output_at(read, run, "loop")? {
            Some((_, found)) => json!({ "loop": found }),
            None => Value::Null,
        })
    }

    /// The last output named `key` a step of run `run` itself recorded, as
    /// the step holds it, together with the producing step id.
    pub(crate) fn last_output(
        &self,
        run: &str,
        key: &str,
    ) -> Result<Option<(String, Value)>, LoopError> {
        // Every page of the run is read at one moment.
        self.moment(|read| self.last_output_at(read, run, key))
    }

    /// The run's last output `key` as [`Self::last_output`] reads it, at the
    /// moment `read` reads.
    fn last_output_at(
        &self,
        read: &Read<'_>,
        run: &str,
        key: &str,
    ) -> Result<Option<(String, Value)>, LoopError> {
        let mut cursor: Option<String> = None;
        let mut found = None;
        loop {
            let page = runx_runtime::run_record::read_run(
                read,
                &self.env,
                &self.cwd,
                run,
                cursor.as_deref(),
            )
            .map_err(|error| LoopError::Runtime(error.to_string()))?;
            for record in &page.events {
                if record.stream.as_str() != run {
                    continue;
                }
                if let runx_contracts::RunEventFact::Step {
                    step_id,
                    succeeded: true,
                    output,
                    ..
                } = &record.event
                    && let Some(value) = output.get(key)
                {
                    found = Some((
                        step_id.to_string(),
                        serde_json::to_value(value)
                            .map_err(|error| LoopError::json("a run's output", &error))?,
                    ));
                }
            }
            if !page.more {
                break;
            }
            cursor = Some(page.cursor.as_str().to_owned());
        }
        Ok(found.filter(|(_, value)| !value.is_null()))
    }

    /// Why runx can't work turns on `model` now, for a run that `metered`
    /// says a money limit meters ([`runx_runtime::turn_model`]): none when it
    /// can. A model's config moves with no commit, so it's read again each
    /// time, and the runtime reads it again at every turn.
    pub(crate) fn unworkable(
        &self,
        model: &runx_runtime::ModelName,
        metered: bool,
    ) -> Option<String> {
        runx_runtime::load_drive_config(&self.env, &self.cwd, model)
            .map_err(|error| error.to_string())
            .and_then(|config| runx_runtime::turn_model(model, config, metered))
            .err()
    }

    /// The skill a loop's `calls` names, resolved as a run resolves it, and
    /// the owner its streams are kept under.
    pub(crate) fn bind(&self, calls: &Calls) -> Result<Bound, String> {
        let entry = resolve_project_method(
            std::path::Path::new(&calls.skill),
            &calls.method,
            &self.cwd,
            &self.env,
        )?;
        let owner = match &entry.signed {
            Some(signed) => signed.name.clone(),
            None => runx_runtime::stream_owner(&self.env, &entry.runnable_path)?,
        };
        Ok(Bound {
            skill_path: entry.runnable_path,
            registry: entry.signed,
            owner,
            method: calls.method.clone(),
        })
    }

    /// The authority a loop's runs act under: the saved authority its file
    /// names, else the workspace's standing one, its spend held to what the
    /// run `reserved` of a day's limit that meters it.
    pub(crate) fn authority(
        &self,
        file: &LoopFile,
        owner: Option<&str>,
        reserved: Option<u64>,
        now: DateTime<Utc>,
    ) -> Result<Option<RunAuthority>, String> {
        let paths = runx_runtime::RunxPaths::resolve(&self.env, &self.cwd);
        let authority = match &file.authority {
            Some(name) => runx_runtime::saved_authorities::named(&paths, name, &stamp(now))
                .map_err(|error| format!("its authority {name}: {error}"))?,
            None => runx_runtime::saved_authorities::standing(&paths)
                .map_err(|error| error.to_string())?
                .unwrap_or_default(),
        };
        // A run of the loop's skill reads and keeps the memory its file
        // declares, in this workspace alone, and gives the commands it
        // declares; nothing else that acts under the loop's authority does.
        // Its place is what its file's memory reads, its runs' steps' and
        // their child runs' too, else what its authority states.
        let workspace = if file.memory.read.is_empty() {
            None
        } else {
            match runx_runtime::workspace_ids::workspace_id(&paths, &stamp(now)) {
                Ok(id) => id,
                // A home that fell back mints no id: the person's own memory
                // is read, and no workspace's.
                Err(runx_runtime::workspace_ids::WorkspaceIdError::HomeFellBack) => None,
                Err(error) => return Err(format!("its memory's workspace: {error}")),
            }
        };
        let mut authority = authority;
        if !file.memory.read.is_empty() {
            authority.memory = Some(file.memory.place());
        }
        let mut authority = match owner {
            Some(owner) => with_terms(
                with_terms(
                    authority,
                    "private",
                    file.memory.terms(owner, workspace.as_deref()),
                )
                .map_err(|error| format!("its memory's terms: {error}"))?,
                runx_parser::CONTROL_CONNECTOR,
                file.commands
                    .terms(owner)
                    .map_err(|error| format!("its commands' terms: {error}"))?,
            )
            .map_err(|error| format!("its commands' terms: {error}"))?,
            None => authority,
        };
        if let Some(reserved) = reserved {
            authority.max_spend_micro_usd = Some(
                authority
                    .max_spend_micro_usd
                    .map_or(reserved, |limit| limit.min(reserved)),
            );
        }
        Ok(Some(authority))
    }

    fn continuation(&self, run: &str) -> ResumeRequest {
        ResumeRequest {
            run_id: run.to_owned(),
            answers: runx_runtime::Answers {
                document: runx_contracts::ResumeDocument::default(),
                by: runx_contracts::Answerers::runx(),
            },
            receipt_dir: None,
            env: self.env.clone(),
            cwd: self.cwd.clone(),
            drive: DrivePolicy::Inline { max_rounds: None },
            package_digest: None,
            closure_digest: None,
        }
    }

    /// The request that starts run `run` of a loop's skill, driven as `drive` says.
    pub(crate) fn request(
        &self,
        path: &std::path::Path,
        run: &str,
        inputs: &Map<String, Value>,
        current_context: Vec<runx_contracts::ContextEntry>,
        run_authority: Option<RunAuthority>,
        drive: DrivePolicy,
    ) -> Result<SkillRunRequest, LoopError> {
        Ok(SkillRunRequest {
            current_context,
            historical_context: Vec::new(),
            run_authority,
            act: None,
            skill_path: path.to_path_buf(),
            receipt_dir: None,
            run_id: Some(run.to_owned()),
            answers: None,
            inputs: stored_inputs(inputs)?,
            env: self.env.clone(),
            cwd: self.cwd.clone(),
            drive,
        })
    }

    /// Start loop `name`: it takes the file's revision, a pending one
    /// included, and resumes when paused. The file must validate, and its
    /// inputs must be what its method takes.
    pub fn start(
        &self,
        name: &LoopName,
        by: &Actor,
        now: DateTime<Utc>,
    ) -> Result<LoopState, LoopError> {
        self.start_revision(name, by, now, None)
    }

    /// Start an exact written revision when the caller saw its setup request.
    pub fn start_revision(
        &self,
        name: &LoopName,
        by: &Actor,
        now: DateTime<Utc>,
        expected: Option<&str>,
    ) -> Result<LoopState, LoopError> {
        let _change = self.lock_file_change(name)?;
        self.start_locked(name, by, now, expected, None)
    }

    pub(crate) fn start_locked(
        &self,
        name: &LoopName,
        by: &Actor,
        now: DateTime<Utc>,
        expected: Option<&str>,
        acceptance: Option<(&LoopName, &RecordEvent)>,
    ) -> Result<LoopState, LoopError> {
        let Some(crate::Written {
            bytes,
            file: parsed,
        }) = self.written(name)?
        else {
            return Err(LoopError::Unknown(name.to_string()));
        };
        let file = parsed?;
        let revision = digest(bytes.as_bytes());
        // Decided on the record as it stands, a pass taking the file's
        // revision as written among what may move it. The file stands
        // meanwhile, its change held.
        let (state, started) = self.decide_now(name, |state| {
            if state.publishing() {
                return Err(LoopError::Refused(format!("loop {name} has an accepted edit awaiting publication")));
            }
            if expected.is_some_and(|expected| expected != state.revision_token(&revision)) {
                return Err(LoopError::Moved(name.to_string()));
            }
            // A start takes the file as written, which may widen what the
            // loop does: only the person approves that. A run starts a loop
            // again only on the revision it already runs.
            if matches!(by, Actor::Run { .. })
                && (state.active.as_deref() != Some(revision.as_str()) || state.pending.is_some())
            {
                return Err(LoopError::Refused(format!(
                    "loop {name}'s file isn't the revision it runs: the person starts it on what its file says now"
                )));
            }
            let setup = self.check_setup(name, &file, state.connections.get(&revision), now)?;
            // What it needs set up is kept with it, once, as it changes.
            let recorded = state.setup.get(&revision).map_or(&[][..], Vec::as_slice);
            let setup_now = |requirements: &[runx_contracts::SetupRequirement]| {
                (recorded != requirements)
                    .then(|| RecordEvent::Setup {
                        revision: revision.clone(),
                        requirements: requirements.to_vec(),
                    })
                    .into_iter()
                    .collect::<Vec<_>>()
            };
            if !setup.requirements.is_empty() {
                return Ok(Decision::action(
                    setup_now(&setup.requirements),
                    Err(LoopError::NeedsSetup(runx_contracts::views::LoopSetup {
                        revision: state.revision_token(&revision),
                        requirements: setup.requirements,
                    })),acceptance,
                ));
            }
            if state.status == Status::Running
                && state.active_token().is_some()
                && state.active.as_deref() == Some(revision.as_str())
                && state.pending.is_none()
            {
                return Ok(Decision::action(setup_now(&[]), Ok(()),acceptance));
            }
            let mut record = Vec::new();
            if state.removed || state.invalid_file || !state.revisions.contains_key(&revision) {
                record.push(RecordEvent::Revision {
                    digest: revision.clone(),
                    bytes: bytes.clone(),
                    at: stamp(now),
                });
            }
            if !setup.connections.is_empty() {
                record.push(RecordEvent::SetupBound {
                    revision: revision.clone(),
                    connections: setup.connections,
                });
            }
            record.push(RecordEvent::Started {
                by: by.clone(),
                revision: revision.clone(),
                at: stamp(now),
            });
            Ok(Decision::action(record, Ok(()),acceptance))
        })?;
        started.map(|()| state)
    }

    fn check_setup(
        &self,
        name: &LoopName,
        file: &LoopFile,
        connections: Option<&runx_contracts::admission::ConnectionSelections>,
        now: DateTime<Utc>,
    ) -> Result<runx_runtime::LaunchSetup, LoopError> {
        Self::ended(name, file, now)?;
        let bound = self.bind(&file.calls).map_err(LoopError::Refused)?;
        // A loop starts with all it may need, since it runs when nobody's
        // there to connect an account. The conversation runs only on the
        // person's message, so it starts with what its steps run, and a call
        // its turn makes that lacks a connection asks them for it there.
        let activating = self.conversation() != Some(name);
        self.check_bound_setup(file, &bound, connections, now, activating)
    }

    fn check_bound_setup(
        &self,
        file: &LoopFile,
        bound: &Bound,
        connections: Option<&runx_contracts::admission::ConnectionSelections>,
        now: DateTime<Utc>,
        activating: bool,
    ) -> Result<runx_runtime::LaunchSetup, LoopError> {
        let JsonValue::Object(inputs) = to_store(Value::Object(file.inputs.clone()))? else {
            return Err(LoopError::Invalid("inputs: a map".to_owned()));
        };
        if let Some(goal) = &file.goal {
            self.evaluator(file, goal)
                .map_err(|why| LoopError::Refused(format!("it can't start until {why}")))?;
        }
        self.check_feeds(file)?;
        let authority = self
            .authority(
                file,
                Some(&bound.owner),
                file.policy.spend.per_day_micro_usd(),
                now,
            )
            .map_err(LoopError::Refused)?;
        let authority = connections.map_or_else(
            || authority.clone(),
            |connections| RunAuthority::with_connections(authority.clone(), connections),
        );
        let mut setup = self.launch_requirements(bound, &inputs, authority.as_ref(), activating)?;
        let (feed_rows, feed_choices) = self.feed_setup(file, connections, now)?;
        setup.connections.extend(feed_choices);
        setup
            .requirements
            .extend(feed_rows.into_iter().map(|readiness| {
                runx_contracts::SetupRequirement::Connector {
                    readiness: Box::new(readiness),
                }
            }));
        runx_contracts::admission::group_setup_requirements(&mut setup.requirements);
        Ok(setup)
    }

    pub(crate) fn launch_requirements(
        &self,
        bound: &Bound,
        inputs: &runx_contracts::JsonObject,
        authority: Option<&RunAuthority>,
        activating: bool,
    ) -> Result<runx_runtime::LaunchSetup, LoopError> {
        let mut setup = runx_runtime::launch_setup(
            &bound.skill_path,
            &bound.method,
            inputs,
            authority,
            &self.env,
            &self.cwd,
            (activating, bound.registry.as_ref()),
        )
        .map_err(|error| LoopError::Refused(error.to_string()))?;
        let metered = authority.is_some_and(|authority| authority.max_spend_micro_usd.is_some());
        for (package, method) in &setup.model_methods {
            if let Some(guidance) =
                match runx_runtime::chosen_model(&self.env, &self.cwd, package, method)
                    .map_err(|error| error.to_string())
                {
                    Ok(model) => self.unworkable(&model, metered),
                    Err(why) => Some(why),
                }
            {
                setup
                    .requirements
                    .push(runx_contracts::SetupRequirement::Model {
                        guidance: guidance.into(),
                    });
            }
        }
        Ok(setup)
    }

    /// Inspect setup for the written revision without starting it.
    pub fn inspect_setup(
        &self,
        name: &LoopName,
        now: DateTime<Utc>,
    ) -> Result<runx_contracts::views::LoopSetup, LoopError> {
        let _change = self.lock_file_change(name)?;
        let state = self.file_state(name)?;
        let written = self
            .written(name)?
            .ok_or_else(|| LoopError::Unknown(name.to_string()))?;
        let revision = digest(written.bytes.as_bytes());
        drop(_change);
        let setup =
            self.check_setup(name, &written.file?, state.connections.get(&revision), now)?;
        Ok(runx_contracts::views::LoopSetup {
            revision: state.revision_token(&revision),
            requirements: setup.requirements,
        })
    }

    /// Revalidate a setup action against the exact revision the person saw.
    pub fn setup_at(
        &self,
        name: &LoopName,
        revision: &str,
        now: DateTime<Utc>,
    ) -> Result<Vec<runx_contracts::SetupRequirement>, LoopError> {
        let state = self.state_now(name)?;
        self.setup_at_revision(name, revision, now, &state)
            .map(|(_, requirements)| requirements)
    }

    fn setup_at_revision(
        &self,
        name: &LoopName,
        revision: &str,
        now: DateTime<Utc>,
        state: &LoopState,
    ) -> Result<(String, Vec<runx_contracts::SetupRequirement>), LoopError> {
        if state.removing() {
            return Err(LoopError::Unknown(name.to_string()));
        }
        if let Some(written) = self.written(name)? {
            let digest = digest(written.bytes.as_bytes());
            if state.revision_token(&digest) == revision {
                let setup =
                    self.check_setup(name, &written.file?, state.connections.get(&digest), now)?;
                return Ok((digest, setup.requirements));
            }
        }
        if let Some(digest) = state.active.as_deref()
            && state.revision_token(digest) == revision
            && state.status == Status::Running
            && let Some(file) = state.active_file().transpose()?
        {
            let setup = self.check_setup(name, &file, state.connections.get(digest), now)?;
            return Ok((digest.to_owned(), setup.requirements));
        }
        Err(LoopError::Refused(
            "this loop revision is no longer current".to_owned(),
        ))
    }

    /// Keep the person's choice on the exact revision it was offered for.
    pub fn bind_setup(
        &self,
        name: &LoopName,
        revision: &str,
        uses: &[runx_contracts::schema::NonEmptyString],
        selection: &runx_contracts::admission::ConnectionSelection,
        now: DateTime<Utc>,
    ) -> Result<(), LoopError> {
        self.decide_now(name, |state| {
            let (digest, needed) = self.setup_at_revision(name, revision, now, state)?;
            let prior = state.connections.get(&digest);
            if uses
                .iter()
                .all(|address| prior.and_then(|prior| prior.get(address)) == Some(selection))
            {
                return Ok(Decision::answer(()));
            }
            if uses.is_empty()
                || !needed.iter().any(|requirement| {
                    requirement
                        .connector()
                        .is_some_and(|setup| setup.uses == uses)
                })
            {
                return Err(LoopError::Refused(
                    "the loop revision no longer needs this connection".to_owned(),
                ));
            }
            if uses.iter().any(|address| {
                prior
                    .and_then(|prior| prior.get(address))
                    .is_some_and(|pinned| !pinned.same_account(selection))
            }) {
                return Err(LoopError::Refused(
                    "repair must keep the account already selected for this use".to_owned(),
                ));
            }
            Ok(Decision::commit(
                vec![RecordEvent::SetupBound {
                    revision: digest,
                    connections: uses
                        .iter()
                        .map(|address| (address.clone(), selection.clone()))
                        .collect(),
                }],
                (),
            ))
        })
        .map(drop)
    }

    /// Stop loop `name`. A live wake goes on to its end, which settles; no
    /// wake follows.
    pub fn stop(
        &self,
        name: &LoopName,
        by: &Actor,
        why: &str,
        now: DateTime<Utc>,
    ) -> Result<LoopState, LoopError> {
        // The person's stop holds whatever else the record notes meanwhile:
        // it stops the loop as the record then stands.
        self.decide_now(name, |state| {
            if state.version == 0 {
                return Err(LoopError::Unknown(name.to_string()));
            }
            if matches!(state.status, Status::Stopped { .. }) {
                return Ok(Decision::answer(()));
            }
            Ok(Decision::commit(
                vec![RecordEvent::Stopped {
                    by: by.clone(),
                    why: why.to_owned(),
                    at: stamp(now),
                    // An ending the person didn't make is told them (§20).
                    told: (!by.is_person()).then(|| format!("{name} was stopped by {by}: {why}")),
                }],
                (),
            ))
        })
        .map(|(state, ())| state)
    }

    /// The person's "run now": one wake, whether the loop runs or not.
    pub fn run_now(&self, name: &LoopName, by: &Actor) -> Result<(), LoopError> {
        // Removal and this submission linearize under the same file
        // lock, including the check for a replacement draft.
        let _change = self.lock_file_change(name)?;
        self.require(name)?;
        let identity = fresh("manual")?;
        self.put(
            name,
            &InboxEvent::Manual {
                identity,
                by: by.clone(),
            },
        )
        .map(drop)
    }

    /// After a failure that changed something, or a refusal: give the batch
    /// to a new attempt. The loop runs again.
    pub fn retry(
        &self,
        name: &LoopName,
        by: &Actor,
        now: DateTime<Utc>,
    ) -> Result<LoopState, LoopError> {
        self.resolve_pause(name, by, now, false)
    }

    /// After a failure, move past its batch: the person's skip. The loop
    /// runs again.
    pub fn skip(
        &self,
        name: &LoopName,
        by: &Actor,
        now: DateTime<Utc>,
    ) -> Result<LoopState, LoopError> {
        self.resolve_pause(name, by, now, true)
    }

    fn resolve_pause(
        &self,
        name: &LoopName,
        by: &Actor,
        now: DateTime<Utc>,
        skip: bool,
    ) -> Result<LoopState, LoopError> {
        let mut current = self.state_now(name)?;
        let selected = |state: &LoopState| {
            (
                state.active_token(),
                state
                    .decision()
                    .map(|batch| &batch.wake)
                    .map(|wake| wake.run.clone()),
                state.admission_for(0).cloned(),
            )
        };
        let target = selected(&current);
        self.decide(name, &mut current, |state| {
            let action = if skip { "skip" } else { "retry" };
            if selected(state) != target {
                return Err(LoopError::Refused(format!(
                    "loop {name}'s failed batch changed: read it again"
                )));
            }
            if skip && !state.can_skip() && state.live.is_some() {
                return Err(LoopError::Refused(format!(
                    "loop {name}'s wake is still open: answer or close its run with `runx resume`, then skip"
                )));
            }
            if !matches!(state.status, Status::Paused { .. }) {
                return Err(LoopError::Refused(format!(
                    "loop {name} isn't paused: nothing to {action}"
                )));
            }
            if !skip && !state.can_retry() {
                return Err(LoopError::Refused(format!("loop {name} is waiting for you to accept or decline its done proposal")));
            }
            if skip && !state.can_skip() {
                return Err(LoopError::Refused(format!(
                    "loop {name} has no identified batch to skip"
                )));
            }
            if (state.unassigned() || state.decision().is_some()) && !by.is_person() {
                return Err(LoopError::Refused(format!(
                    "loop {name}'s failed batch needs a person to {action} it"
                )));
            }
            if let Some(file) = state.active_file().transpose()? {
                Self::ended(name, &file, now)?;
            }
            let mut record = Vec::new();
            if skip {
                record.push(RecordEvent::Skipped {
                    through: state.decision().map_or_else(
                        || state.serial_retry_through().unwrap_or(state.position),
                        |batch| batch.wake.through,
                    ),
                    by: by.clone(),
                    at: stamp(now),
                });
            }
            let batch = state.decision().map(|batch| batch.wake.from)
                .or_else(||state.unassigned().then_some(0));
            record.push(RecordEvent::Resumed {
                by: by.clone(),
                at: stamp(now),
                batch,
            });
            Ok(Decision::commit(record, ()))
        })?;
        Ok(current)
    }

    pub(crate) fn require(&self, name: &LoopName) -> Result<(), LoopError> {
        let state = self.file_state(name)?;
        if (state.removed || state.version == 0) && self.written(name)?.is_none() {
            return Err(LoopError::Unknown(name.to_string()));
        }
        Ok(())
    }

    /// Start a person's run of `method` on loop `name` (§10), and drive it
    /// here, as a person at a terminal does: in the loop's scope, under its
    /// authority, with the loop's inputs the method declares and `given`
    /// over them. A terminal can also open the live run without giving inputs.
    pub fn person_run(
        &self,
        name: &LoopName,
        method: &str,
        given: Map<String, Value>,
        by: &Actor,
        now: DateTime<Utc>,
    ) -> Result<RunResult, LoopError> {
        self.start_person_run(name, method, &given, by, now, Driven::Here)?
            .1
            .ok_or_else(|| LoopError::Runtime(format!("{name}'s {method} wasn't driven here")))
    }

    /// Start a person's run of `method` on loop `name` for the loop's host to
    /// drive: the same start as [`Self::person_run`], admitted and none of
    /// it carried out, so whoever started it never waits on it. The
    /// always-on's next pass takes it further, as it does any open run
    /// nothing drives. A retry with the same inputs opens the matching run.
    pub fn person_start(
        &self,
        name: &LoopName,
        method: &str,
        given: Map<String, Value>,
        by: &Actor,
        now: DateTime<Utc>,
    ) -> Result<PersonRunStart, LoopError> {
        self.start_person_run(name, method, &given, by, now, Driven::ByItsHost)
            .map(|(run, _)| run)
    }

    /// The person's run of `method`, started or opened: its id, and where it
    /// stands when it was driven here.
    fn start_person_run(
        &self,
        name: &LoopName,
        method: &str,
        given: &Map<String, Value>,
        by: &Actor,
        now: DateTime<Utc>,
        driven: Driven,
    ) -> Result<(PersonRunStart, Option<RunResult>), LoopError> {
        // Only a revise its goal owes is held back: the person's own starts.
        self.start_person_run_for(name, method, given, by, now, driven, (Vec::new(), None))?
            .ok_or_else(|| LoopError::Runtime(format!("{name}'s {method} didn't start")))
    }

    /// The person's run of `method`, started or opened, told `told` beside
    /// the loop and marked `goal` when its goal started it (§19); none when
    /// it's a revise its goal no longer owes as the record stands, or its
    /// loop no longer runs.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_person_run_for(
        &self,
        name: &LoopName,
        method: &str,
        given: &Map<String, Value>,
        by: &Actor,
        now: DateTime<Utc>,
        driven: Driven,
        (told, revise): (
            Vec<runx_contracts::ContextEntry>,
            Option<(&str, &crate::state::OwedRevise)>,
        ),
    ) -> Result<Option<(PersonRunStart, Option<RunResult>)>, LoopError> {
        let began = std::time::Instant::now();
        let here = driven == Driven::Here;
        let mut state = self.state_now(name)?;
        // Only this method belongs to the command. The scheduler owns
        // continuation and trouble reporting for unrelated methods.
        if let Some(person) = state.people.get(method).cloned() {
            // Collect an already terminal run only. Driving an open run here
            // could finish it and turn a retry into a second admission.
            self.settle_person(
                name,
                &mut state,
                now + since(began),
                &mut Passed::default(),
                false,
                person,
            )?;
        }
        // A loop that isn't ready takes its file's revision first: the start
        // is decided on the record that holds it.
        if state.active.is_none() {
            self.take_revision(name, &mut state, now)?;
        }
        // Every check is made on the record the start commits at: one that
        // moved under the decision, another start among what moved it, is
        // decided again from what's there.
        let (started, _) = self.decide(name, &mut state, |state| {
            // A miss belongs to one check and its revision. A later goal
            // may share its window without inheriting its instruction.
            let goal = if let Some((revision, owed)) = revise {
                if state.status != Status::Running
                    || state.active_token().as_deref() != Some(revision)
                    || state.goal.revise_owed.as_ref() != Some(owed)
                {
                    return Ok(Decision::answer(PersonRun::Held));
                }
                Some(crate::records::GoalRun::Revise {
                    window: owed.window.clone(),
                })
            } else {
                None
            };
            let now = now + since(began);
            self.person_run_at(name, state, method, given, by, now, driven, (&told, &goal))
        })?;
        let (start, run, result) = match started {
            PersonRun::Held => return Ok(None),
            PersonRun::Open { run } if !here => {
                return Ok(Some((PersonRunStart::Opened(run), None)));
            }
            PersonRun::Open { run } => {
                let result = self
                    .orchestrator
                    .resume(&self.continuation(&run))
                    .map_err(|error| LoopError::Runtime(error.to_string()))?;
                (PersonRunStart::Opened(run.clone()), run, result)
            }
            PersonRun::Started { run, result } => {
                let result = result.map_err(LoopError::Runtime)?;
                if !here {
                    return Ok(Some((PersonRunStart::Started(run), None)));
                }
                (PersonRunStart::Started(run.clone()), run, result)
            }
        };
        if let Some(person) = state
            .people
            .get(method)
            .filter(|person| person.run == run)
            .cloned()
        {
            self.settle_person(
                name,
                &mut state,
                now + since(began),
                &mut Passed::default(),
                false,
                person,
            )?;
        }
        Ok(Some((start, Some(result))))
    }

    /// What the person's start of `method` on loop `name` decides at
    /// `state`: the live run of it to open, or a run started, its claim
    /// committed with its start.
    #[allow(clippy::too_many_arguments)]
    fn person_run_at(
        &self,
        name: &LoopName,
        state: &LoopState,
        method: &str,
        given: &Map<String, Value>,
        by: &Actor,
        now: DateTime<Utc>,
        driven: Driven,
        (told, goal): (
            &[runx_contracts::ContextEntry],
            &Option<crate::records::GoalRun>,
        ),
    ) -> Result<Decision<PersonRun>, LoopError> {
        let preparing = std::time::Instant::now();
        let here = driven == Driven::Here;
        let file = self
            .file(name, state)?
            .ok_or_else(|| LoopError::Unknown(name.to_string()))?;
        if matches!(by, Actor::Run { .. }) && given.values().any(names_absolute_path) {
            return Err(LoopError::Refused(
                "a run cannot grant filesystem access to another loop through its inputs"
                    .to_owned(),
            ));
        }
        let stopped_review =
            matches!(by, Actor::Run { .. }) && matches!(state.status, Status::Stopped { .. });
        let check_review = |read_only: bool| -> Result<(), LoopError> {
            if stopped_review && !read_only {
                return Err(LoopError::at(
                    "/loop",
                    format!(
                        "{name} is stopped. Its {method} method can change things, so run it yourself with `runx run {name} {method}` or start the loop again."
                    ),
                ));
            }
            Ok(())
        };
        let with_defaults = |declared: &std::collections::BTreeSet<String>| {
            let mut inputs = file
                .inputs
                .iter()
                .filter(|(key, _)| declared.contains(key.as_str()))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect::<Map<_, _>>();

            inputs.extend(given.clone());
            inputs
        };
        if let Some(live) = state.people.get(method) {
            if live.lifetime != state.last_removal {
                return Err(LoopError::Refused(format!(
                    "method {method} still has run {} from a removed loop. Resolve or close that run before starting another.",
                    live.run
                )));
            }
            let admitted =
                runx_runtime::skill_front::admitted_method(&self.env, &self.cwd, &live.run)
                    .map_err(|error| LoopError::Runtime(error.to_string()))?;
            check_review(admitted.workflow.effects == Some(runx_contracts::Effects::None))?;
            let inputs = with_defaults(&admitted.inputs.keys().cloned().collect());
            if !(here && given.is_empty()) {
                let supplied =
                    runx_runtime::materialize_method_inputs(&admitted, stored_inputs(&inputs)?)
                        .map_err(|error| {
                            LoopError::Refused(format!("{} cannot reopen: {error}", live.run))
                        })?;
                let same_inputs = runx_runtime::run_record::run_has_inputs(
                    &self.env, &self.cwd, &live.run, &supplied,
                )
                .map_err(|error| LoopError::Runtime(error.to_string()))?;
                if state.active.as_ref() != Some(&live.revision) || !same_inputs {
                    return Err(LoopError::Refused(format!(
                        "{name}'s {method} already has live run {} with different inputs or a different loop revision",
                        live.run
                    )));
                }
            }

            return Ok(Decision::answer(PersonRun::Open {
                run: live.run.clone(),
            }));
        }
        if state.active_token().is_none() {
            return Err(LoopError::Refused(format!(
                "loop {name} has no active revision for a new run"
            )));
        }
        let bound = self
            .bind(&Calls {
                skill: file.calls.skill.clone(),
                method: method.to_owned(),
            })
            .map_err(LoopError::Refused)?;

        if stopped_review {
            check_review(
                runx_runtime::method_is_read_only(&bound.skill_path, method)
                    .map_err(LoopError::Refused)?,
            )?;
        }
        runx_runtime::check_method_launch(
            &bound.skill_path,
            method,
            runx_contracts::views::SkillLaunch::LoopAction,
        )
        .map_err(LoopError::Refused)?;
        let inputs =
            with_defaults(&declared_inputs(&bound.skill_path, method).map_err(LoopError::Refused)?);
        let Some(revision) = state.active.clone() else {
            return Err(LoopError::Refused(format!(
                "loop {name} runs no revision of its file now"
            )));
        };
        let origin = now;
        let now = now + since(preparing);
        if goal.is_some() && file.end()?.is_some_and(|end| end <= now) {
            return Ok(Decision::answer(PersonRun::Held));
        }
        let (day, start, end) = file.day_zone().day_bounds(now)?;
        let reserved = file
            .policy
            .spend
            .per_day_micro_usd()
            .map(|limit| state.left_today(limit, &day));
        let authority = self
            .authority(&file, Some(&bound.owner), reserved, now)
            .map_err(LoopError::Refused)?;
        let mut authority = match state.connections.get(&revision) {
            Some(connections) => RunAuthority::with_connections(authority, connections),
            None => authority,
        };
        if stopped_review && let Some(authority) = &mut authority {
            authority.effects = runx_contracts::Effects::None;
        }
        let reserved = authority
            .as_ref()
            .and_then(|authority| authority.max_spend_micro_usd)
            .unwrap_or_default();
        let run = runx_runtime::run_record::mint_run_id(&file.calls.skill)
            .map_err(|error| LoopError::Runtime(error.to_string()))?;
        let ran = RecordEvent::Ran {
            run: run.clone(),
            method: method.to_owned(),
            by: by.clone(),
            revision,
            reserved_micro_usd: reserved,
            day: day.clone(),
            at: stamp(now),
            goal: goal.clone(),
        };
        let now_text = stamp(now);
        let mut current_context = vec![context::wake(
            name.as_str(),
            &file.brief,
            state.active.as_deref().unwrap_or_default(),
            &now_text,
            (state.last_answered_at.as_deref(), None),
            (
                &state.answers,
                &state.decided,
                crate::goal::goal_words(&file),
                ends_words(&file)?,
            ),
            (&day, &stamp(start), &stamp(end)),
        )?];
        if told.is_empty() {
            current_context.extend(crate::goal::last_checked(name, state, &file, &now_text)?);
        }
        current_context.extend_from_slice(told);
        let request = self.request(
            &bound.skill_path,
            &run,
            &inputs,
            current_context,
            authority,
            DrivePolicy::Inline { max_rounds: None },
        )?;
        let limit = claim_limit(
            preparing,
            origin,
            end,
            if goal.is_some() { file.end()? } else { None },
        );
        let claim = HostEvents {
            valid_before: Some(limit),
            host: HostName::new(crate::records::HOST)?,
            appends: Self::record_append(name, state, &[ran])?
                .into_iter()
                .collect(),
        };
        let started = if here {
            self.orchestrator
                .run_claimed(&request, Some(method), claim, bound.registry.as_ref())
        } else {
            self.orchestrator
                .submit_claimed(&request, method, claim, bound.registry.as_ref())
        }
        .map_err(|error| error.to_string());
        Ok(
            match self.claim(
                name,
                state.version,
                started,
                |fact| matches!(fact, RecordEvent::Ran { run: ran, .. } if *ran == run),
            )? {
                (Claim::Landed(result), after) => Decision::Claimed {
                    after,
                    answer: PersonRun::Started { run, result },
                },
                (Claim::Overtaken, _) => Decision::Overtaken,
                (Claim::Failed(_), _) if std::time::Instant::now() >= limit => Decision::Overtaken,
                (Claim::Failed(why), _) => return Err(LoopError::Runtime(why)),
            },
        )
    }

    /// The package a loop's `calls` names, as a run resolves it.
    pub(crate) fn skill_path(&self, calls: &Calls) -> Result<PathBuf, String> {
        self.bind(calls).map(|bound| bound.skill_path)
    }
}

/// What a person's start of a method decided.
enum PersonRun {
    /// Nothing: a revise its goal no longer owes, or whose loop no longer
    /// runs.
    Held,
    /// The method's live run, to open, by the binding that drives it.
    Open { run: String },
    /// Run `run` started, and how its start ended.
    Started {
        run: String,
        result: Result<RunResult, String>,
    },
}

/// Who drives a person's run of a method once it's started.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Driven {
    /// Whoever started it, where they started it: a person at a terminal.
    Here,
    /// The loop's host, on its next pass.
    ByItsHost,
}

/// Whether `event` is the person's own: their "run now" or a message.
pub(crate) fn person_message(event: &InboxEvent) -> bool {
    matches!(
        event,
        InboxEvent::Message {
            by: Actor::Person { .. },
            ..
        }
    )
}

fn is_persons(event: &InboxEvent) -> bool {
    matches!(
        event,
        InboxEvent::Manual { by,.. } | InboxEvent::Message { by,.. } if by.is_person()
    )
}

/// `authority` with `terms` on `connector`, the ones the loop's file
/// declares, beside any it holds on that connector already.
fn with_terms(
    authority: RunAuthority,
    connector: &str,
    terms: Vec<Value>,
) -> Result<RunAuthority, String> {
    if terms.is_empty() {
        return Ok(authority);
    }
    let mut value = serde_json::to_value(&authority).map_err(|error| error.to_string())?;
    let delegations = value
        .as_object_mut()
        .ok_or("a run's authority isn't a map")?
        .entry("delegations")
        .or_insert_with(|| json!([]));
    let list = delegations
        .as_array_mut()
        .ok_or("delegations aren't a list")?;
    match list
        .iter_mut()
        .find(|delegation| delegation["connector"] == connector)
    {
        Some(held) => {
            if let Some(held) = held["terms"].as_array_mut() {
                held.extend(terms);
            }
        }
        None => list.push(json!({"connector": connector, "terms": terms})),
    }
    serde_json::from_value(value).map_err(|error| error.to_string())
}

pub(crate) fn declared_inputs(
    skill_path: &std::path::Path,
    method: &str,
) -> Result<std::collections::BTreeSet<String>, String> {
    let loaded = runx_runtime::load_validated_skill_package(skill_path)
        .map_err(|error| error.to_string())?;
    loaded
        .package
        .profiles
        .values()
        .find_map(|profile| profile.methods.get(method))
        .map(|definition| definition.inputs.keys().cloned().collect())
        .ok_or_else(|| format!("{} has no method {method}", loaded.package.skill.name))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    /// The person these tests act as, at this machine's terminal.
    fn kam() -> runx_contracts::Actor {
        runx_contracts::Actor::person_at_terminal("kam".into())
    }

    /// A loop's day limit is its switch: above zero, it meters each of its
    /// runs, whose model then needs a price; zero, or none, meters nothing,
    /// and any model set up works their turns (control.md §3).
    #[test]
    fn a_loops_day_limit_meters_its_runs_and_zero_or_none_meters_nothing()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        std::fs::create_dir_all(root.join("skills/counter"))?;
        std::fs::create_dir_all(root.join("loops"))?;
        std::fs::write(
            root.join("skills/counter/SKILL.md"),
            "---\nname: counter\ndescription: Digest a value.\n---\n\nDigest.\n",
        )?;
        std::fs::write(
            root.join("skills/counter/run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  tick:\n    steps:\n      - id: value\n        tool: data.digest\n        inputs: {value: hello}\n",
        )?;
        std::fs::write(
            root.join("loops/plain.yaml"),
            "calls: ./skills/counter#tick\nbrief: Digest a value.\n",
        )?;
        std::fs::write(
            root.join("loops/budgeted.yaml"),
            "calls: ./skills/counter#tick\nbrief: Digest a value.\npolicy:\n  spend:\n    per_day_usd: 2\n",
        )?;
        std::fs::write(
            root.join("loops/zero.yaml"),
            "calls: ./skills/counter#tick\nbrief: Digest a value.\npolicy:\n  spend:\n    per_day_usd: 0\n",
        )?;
        let home = root.join("home");
        let env = [
            ("RUNX_HOME", home.display().to_string()),
            ("RUNX_CWD", root.display().to_string()),
            ("RUNX_AGENT_PROVIDER", "gemini".into()),
            ("RUNX_AGENT_MODEL", "gemini-test".into()),
            ("RUNX_AGENT_API_KEY", "key".into()),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect::<BTreeMap<_, _>>();
        let loops = Loops::open(
            env,
            root,
            runx_runtime::LocalOrchestrator::with_effects(
                runx_runtime::RuntimeEffectRegistry::local()?,
            ),
        )?;
        let file = |name: &str| -> Result<LoopFile, Box<dyn std::error::Error>> {
            let name = LoopName::new(name)?;
            loops.start(&name, &kam(), Utc::now())?;
            Ok(loops
                .state_now(&name)?
                .active_file()
                .ok_or("no active file")??)
        };
        let (plain, budgeted, zero) = (file("plain")?, file("budgeted")?, file("zero")?);
        let metered = |file: &LoopFile| -> Result<bool, String> {
            Ok(loops
                .authority(
                    file,
                    None,
                    file.policy.spend.per_day_micro_usd(),
                    Utc::now(),
                )?
                .is_some_and(|authority| authority.max_spend_micro_usd.is_some()))
        };
        assert!(!metered(&plain)? && !metered(&zero)?, "nothing meters them");
        assert!(metered(&budgeted)?);

        // Gemini with no price works a run nothing meters, and no metered one.
        let default = runx_runtime::ModelName::Default;
        assert_eq!(loops.unworkable(&default, false), None);
        let unpriced = loops.unworkable(&default, true).unwrap_or_default();
        assert!(unpriced.contains("has no price"), "{unpriced}");
        runx_runtime::write_runx_config_file(
            &home.join("config.json"),
            &runx_runtime::RunxConfigFile {
                agent: Some(runx_runtime::ModelConfig {
                    prices: Some(runx_runtime::ModelPrices {
                        model: "gemini-test".to_owned(),
                        input: Some(300_000),
                        output: Some(2_500_000),
                        cached_input: None,
                    }),
                    ..runx_runtime::ModelConfig::default()
                }),
                ..runx_runtime::RunxConfigFile::default()
            },
        )?;
        assert_eq!(loops.unworkable(&default, true), None, "priced, it meters");
        Ok(())
    }

    /// A workspace at `root` whose loop `acme` digests a value, with no
    /// model set up, since its method opens no turn, and its loops as a
    /// fresh host opens them.
    fn counter_loops(root: &std::path::Path) -> Result<Loops, Box<dyn std::error::Error>> {
        std::fs::create_dir_all(root.join("skills/counter"))?;
        std::fs::create_dir_all(root.join("loops"))?;
        std::fs::write(
            root.join("skills/counter/SKILL.md"),
            "---\nname: counter\ndescription: Digest a value.\n---\n\nDigest.\n",
        )?;
        std::fs::write(
            root.join("skills/counter/run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  tick:\n    steps:\n      - id: value\n        tool: data.digest\n        inputs: {value: hello}\n",
        )?;
        std::fs::write(
            root.join("loops/acme.yaml"),
            "calls: ./skills/counter#tick\nbrief: Digest a value.\n",
        )?;
        let env = [
            ("RUNX_HOME", root.join("home").display().to_string()),
            ("RUNX_CWD", root.display().to_string()),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect();
        Ok(Loops::open(
            env,
            root,
            runx_runtime::LocalOrchestrator::with_effects(
                runx_runtime::RuntimeEffectRegistry::local()?,
            ),
        )?)
    }

    /// A run may review a stopped loop through a method that changes
    /// nothing, and the loop stays stopped; one that can change things is
    /// the person's.
    #[test]
    fn a_run_can_review_a_stopped_loop_without_waking_it() -> Result<(), Box<dyn std::error::Error>>
    {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let loops = counter_loops(root)?;
        let profile = root.join("skills/counter/run.yaml");
        let written = std::fs::read_to_string(&profile)?;
        std::fs::write(
            &profile,
            format!(
                "{written}  review:\n    launches: [loop_action]\n    effects: none\n    steps:\n      - id: value\n        tool: data.digest\n        inputs: {{value: reviewed}}\n"
            ),
        )?;
        let loop_name = LoopName::new("acme")?;
        let now = Utc::now();
        loops.start(&loop_name, &kam(), now)?;
        loops.stop(&loop_name, &kam(), "hold the schedule", now)?;
        let actor = Actor::run("review-request");
        let refused = loops.person_start(&loop_name, "tick", Map::new(), &actor, now);
        assert!(matches!(refused, Err(error) if error.field() == Some("/loop")));
        assert!(matches!(
            loops.person_start(&loop_name, "review", Map::new(), &actor, now)?,
            PersonRunStart::Started(_)
        ));
        loops.pass(&loop_name, now)?;
        let state = loops.state_now(&loop_name)?;
        assert!(matches!(state.status, Status::Stopped { .. }));
        assert!(state.live.is_none());
        Ok(())
    }

    #[test]
    fn an_inline_retry_drives_only_the_id_that_was_submitted()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let loops = counter_loops(root)?;
        let name = LoopName::new("acme")?;
        let profile = root.join("skills/counter/run.yaml");
        let written = std::fs::read_to_string(&profile)?;
        std::fs::write(
            &profile,
            format!(
                "{written}  review:\n    launches: [loop_action]\n    effects: none\n    inputs: {{label: {{type: string, default: reviewed}}}}\n    steps:\n      - id: value\n        tool: data.digest\n        inputs: {{value: $input.label}}\n"
            ),
        )?;
        let now = crate::now();
        loops.start(&name, &kam(), now)?;
        let PersonRunStart::Started(id) =
            loops.person_start(&name, "review", Map::new(), &kam(), now)?
        else {
            return Err("missing new run".into());
        };
        let state = loops.state_now(&name)?;
        assert_eq!(
            loops.person_start(&name, "review", Map::new(), &kam(), now)?,
            PersonRunStart::Opened(id.clone())
        );
        let changed = Map::from_iter([("label".into(), Value::from("other"))]);
        assert!(
            loops
                .person_run(&name, "review", changed, &kam(), now)
                .is_err()
        );
        assert_eq!(state.version, loops.state_now(&name)?.version);
        let start = loops
            .start_person_run(&name, "review", &Map::new(), &kam(), now, Driven::Here)?
            .0;
        assert_eq!(start, PersonRunStart::Opened(id.clone()));
        let settled = loops.state_now(&name)?;
        assert!(settled.people.is_empty());
        assert_eq!(settled.settled.len(), 1);
        assert_eq!(settled.last().ok_or("no settlement")?.run, id);
        loops.remove(&name, &kam(), now)?;
        let version = loops.state_now(&name)?.version;
        assert!(
            loops
                .person_start(&name, "review", Map::new(), &kam(), now)
                .is_err()
        );
        assert_eq!(loops.state_now(&name)?.version, version);
        Ok(())
    }

    /// A wake needs a model only where its method can open a model's turn:
    /// a loop that digests runs with none set up, and one whose method is
    /// an agent's couldn't run, naming the settings that set one up.
    #[test]
    fn only_a_method_that_opens_a_turn_requires_model_setup()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let loops = counter_loops(root)?;
        std::fs::create_dir_all(root.join("skills/writer"))?;
        std::fs::write(
            root.join("skills/writer/SKILL.md"),
            "---\nname: writer\ndescription: Write a line.\n---\n\n## Agent task: line\n\nWrite one line.\n",
        )?;
        std::fs::write(
            root.join("skills/writer/run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  line:\n    steps:\n      - id: line\n        agent: line\n        outputs:\n          line: {type: string}\n",
        )?;
        std::fs::write(
            root.join("loops/lines.yaml"),
            "calls: ./skills/writer#line\nbrief: Write a line.\n",
        )?;
        let now = Utc::now();
        let digest = LoopName::new("acme")?;
        loops.start(&digest, &kam(), now)?;
        loops.run_now(&digest, &kam())?;
        let digested = loops.pass(&digest, now)?;
        assert!(
            matches!(digested.settled.as_slice(), [(_, Ending::Answered { .. })]),
            "{digested:?}"
        );

        let lines = LoopName::new("lines")?;
        let result = loops.start(&lines, &kam(), now);
        assert!(
            matches!(&result, Err(LoopError::NeedsSetup(plan))
                if matches!(plan.requirements.as_slice(),
                    [runx_contracts::SetupRequirement::Model { guidance }]
                        if guidance.as_str().contains("no model is set up"))),
            "{result:?}"
        );
        assert_eq!(loops.state_now(&lines)?.status, Status::New);
        Ok(())
    }

    /// A host that gives way as a wake begins stops its run before the
    /// run's next step and calls nothing a failure; while it gives way it
    /// drives nothing on, and the host that comes next takes the run from
    /// its record to its end.
    #[test]
    fn a_run_its_host_gives_way_on_is_taken_to_its_end_by_the_next()
    -> Result<(), Box<dyn std::error::Error>> {
        handover(None)
    }

    #[test]
    fn the_next_host_can_resume_after_the_source_moves() -> Result<(), Box<dyn std::error::Error>> {
        handover(Some("../child"))
    }

    #[test]
    fn handover_keeps_named_children() -> Result<(), Box<dyn std::error::Error>> {
        handover(Some("child"))
    }

    #[test]
    fn handover_keeps_enclosing_packets() -> Result<(), Box<dyn std::error::Error>> {
        handover(Some("./child"))
    }

    #[test]
    fn handover_keeps_registry_overrides() -> Result<(), Box<dyn std::error::Error>> {
        handover(Some("registry:acme/child@0.1.0"))
    }

    #[test]
    fn handover_keeps_uninvoked_packet_owners() -> Result<(), Box<dyn std::error::Error>> {
        handover(Some("./mid/child"))
    }

    fn handover(reference: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let giving_way = crate::GivingWay::default();
        let loops = counter_loops(root)?.served(std::sync::Arc::clone(&giving_way));
        if let Some(reference) = reference {
            let dir = root.join("skills/counter");
            let nested = reference.starts_with("./");
            let child = if nested {
                dir.join(reference)
            } else if reference.starts_with("registry:") {
                root.join("skills/acme/child")
            } else {
                root.join("skills/child")
            };
            std::fs::create_dir_all(&child)?;
            std::fs::write(
                child.join("SKILL.md"),
                "---\nname: child\ndescription: Digest a value.\n---\n\nDigest.\n",
            )?;
            if nested {
                let dir = child.parent().ok_or("no packet owner")?;
                if reference == "./mid/child" {
                    std::fs::write(
                        dir.join("SKILL.md"),
                        "---\nname: mid\ndescription: Own packets.\n---\n\nPackets.\n",
                    )?;
                }
                let packet = if reference == "./mid/child" {
                    "acme/mid.item.v1"
                } else {
                    "acme/counter.item.v1"
                };
                let id = runx_contracts::PacketId::new(packet).ok_or("bad id")?;
                std::fs::create_dir_all(dir.join("packets"))?;
                std::fs::write(
                    dir.join("packets/item.v1.schema.json"),
                    serde_json::to_vec(
                        &json!({"$id":id.schema_url(),"x-runx-packet-id":packet,"type":"object"}),
                    )?,
                )?;
                std::fs::write(
                    child.join("run.yaml"),
                    r#"minimum_runx: 0.12.0
methods:
  tick:
    inputs:
      item:
        packet: acme/counter.item.v1
    steps:
      - id: value
        tool: data.digest
        inputs:
          value: $input.item
        outputs:
          item_result: {packet: acme/counter.item.v1}
        result_as: item_result
"#
                    .replace("acme/counter.item.v1", packet),
                )?;
            } else {
                std::fs::copy(dir.join("run.yaml"), child.join("run.yaml"))?;
            }
            std::fs::write(
                dir.join("run.yaml"),
                r#"minimum_runx: 0.12.0
methods:
  tick:
    steps:
      - id: nested
        skill: CHILD_REFERENCE
        outputs:
          digest: {}
        result_as: digest
"#
                .replace(
                    "CHILD_REFERENCE",
                    &if nested {
                        format!("{reference}\n        inputs: {{item: {{number: 1}}}}")
                    } else {
                        reference.to_owned()
                    },
                ),
            )?;
        }
        let name = LoopName::new("acme")?;
        let now = Utc::now();
        loops.start(&name, &kam(), now)?;
        loops.run_now(&name, &kam())?;
        if reference == Some("child") {
            // A prior host already kept this closure, without named edges.
            let first = loops.pass(&name, now)?;
            assert!(matches!(&first.settled[..], [(_, Ending::Answered { .. })]));
            let dir = runx_runtime::RunxPaths::resolve(&loops.env, root)
                .project()
                .join("kept/closures");
            let mut changed = false;
            for entry in std::fs::read_dir(dir)? {
                let path = entry?.path();
                let mut doc: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
                for package in doc["packages"].as_array_mut().ok_or("no packages")? {
                    let fields = package.as_object_mut().ok_or("not a package")?;
                    changed |= fields.shift_remove("children").is_some();
                    fields.shift_remove("packets");
                }
                std::fs::write(path, serde_json::to_vec(&doc)?)?;
            }
            assert!(changed);
            loops.run_now(&name, &kam())?;
        }
        let mut state = loops.state_now(&name)?;
        let file = state.active_file().ok_or("no active file")??;
        let prior = state.position;
        giving_way.store(true, std::sync::atomic::Ordering::Release);
        let mut passed = Passed::default();
        loops.wake(&name, &mut state, &file, now, &mut passed)?;
        // The wake is claimed and its run stopped before its first step:
        // still the loop's, in its record, and nothing failed.
        let run = passed.woke.clone().ok_or("the wake was claimed")?;
        assert_eq!(state.live.as_ref().map(|live| &live.run), Some(&run));
        assert!(passed.settled.is_empty(), "{passed:?}");
        assert_eq!(
            (state.couldnt.as_deref(), state.failures, state.position),
            (None, 0, prior)
        );
        // Giving way, a pass drives nothing on.
        let given = loops.pass(&name, now)?;
        assert!(given.settled.is_empty(), "{given:?}");
        // The next host takes the same run to its end.
        let reopened = counter_loops(root)?;
        if reference.is_some() {
            std::fs::rename(root.join("skills"), root.join("unavailable"))?;
        }
        if reference == Some("./mid/child") {
            // Strip new resolution metadata to exercise a pre-upgrade
            // retained record after its package tree has gone away.
            let dir = runx_runtime::RunxPaths::resolve(&loops.env, root)
                .project()
                .join("kept/closures");
            for entry in std::fs::read_dir(dir)? {
                let path = entry?.path();
                let mut doc: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
                for package in doc["packages"].as_array_mut().ok_or("missing packages")? {
                    package
                        .as_object_mut()
                        .ok_or("not a package")?
                        .shift_remove("packets");
                }
                std::fs::write(path, serde_json::to_vec(&doc)?)?;
            }
        }
        let next = reopened.pass(&name, now)?;
        assert!(
            matches!(next.settled.as_slice(), [(settled, Ending::Answered { .. })] if *settled == run),
            "{next:?}"
        );
        assert_eq!(loops.state_now(&name)?.position, prior + 1);
        Ok(())
    }

    #[test]
    fn a_blocked_workflow_keeps_its_batch_until_a_decision()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let name = LoopName::new("acme")?;
        let loops = counter_loops(root)?.conversing(name.clone());
        let profile = root.join("skills/counter/run.yaml");
        let mut body = std::fs::read_to_string(&profile)?;
        body.push_str(
            r#"      - id: gated
        guard:
          - {value: $steps.value.digest, equals: impossible}
        tool: data.digest
        inputs: {value: gated}
"#,
        );
        std::fs::write(profile, body)?;
        let now = crate::now();
        loops.start(&name, &kam(), now)?;
        loops.message(&name, &kam(), "one")?;
        let pass = loops.pass(&name, now)?;
        assert!(
            matches!(&pass.settled[..],[(_,Ending::Refused{outcome,..})] if outcome=="blocked"),
            "{pass:?}"
        );
        loops.stop(&name, &kam(), "end elapsed", now)?;
        loops.start(&name, &kam(), now)?;
        loops.message(&name, &kam(), "two")?;
        assert!(loops.pass(&name, now)?.woke.is_none());
        let state = loops.state_now(&name)?;
        assert!(state.can_skip());
        assert_eq!(state.answered_through(), 0);
        assert_eq!(loops.skip(&name, &kam(), now)?.answered_through(), 1);
        Ok(())
    }

    #[test]
    fn a_superseded_deadline_cannot_end_a_loop() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let loops = counter_loops(root)?;
        let name = LoopName::new("acme")?;
        let start = crate::now();
        let script = root.join("loops/acme.yaml");
        let body = std::fs::read_to_string(&script)?;
        let before = start + chrono::Duration::hours(1);
        let after = start + chrono::Duration::hours(2);
        std::fs::write(&script, format!("{body}ends: {}\n", stamp(before)))?;
        loops.start(&name, &kam(), start)?;
        let mut slow = loops.state_now(&name)?;
        let old_file = slow.active_file().ok_or("missing first revision")??;
        let deadline = old_file.end()?.ok_or("missing end")?;
        let update = start + chrono::Duration::minutes(59);
        std::fs::write(&script, format!("{body}ends: {}\n", stamp(after)))?;
        loops.pass(&name, update)?;
        loops.start(&name, &kam(), update)?;
        let fresh = loops.state_now(&name)?;
        assert_ne!(fresh.active, slow.active);
        assert_eq!(fresh.status, Status::Running);
        assert!(
            fresh
                .active_file()
                .ok_or("missing updated revision")??
                .end()?
                .is_some_and(|end| end > deadline)
        );
        loops.reach_end(&name, &mut slow, &old_file, deadline)?;
        assert_eq!(
            loops.state_now(&name)?.status,
            Status::Running,
            "old end stopped a newer revision"
        );
        Ok(())
    }

    #[test]
    fn a_removed_loop_keeps_its_claim_until_the_run_settles()
    -> Result<(), Box<dyn std::error::Error>> {
        for missing_check in [false, true] {
            let temp = tempfile::tempdir()?;
            let root = temp.path();
            let giving_way = crate::GivingWay::default();
            let loops = counter_loops(root)?.served(std::sync::Arc::clone(&giving_way));
            let now = crate::now();
            let name = LoopName::new("acme")?;
            loops.start(&name, &kam(), now)?;
            loops.run_now(&name, &kam())?;
            let mut state = loops.state_now(&name)?;
            let file = state.active_file().ok_or("missing file")??;
            giving_way.store(true, std::sync::atomic::Ordering::Release);
            let mut passed = Passed::default();
            loops.wake(&name, &mut state, &file, now, &mut passed)?;
            let run = passed.woke.ok_or("missing interrupted run")?;
            if missing_check {
                loops.note(
                    &name,
                    vec![RecordEvent::Ran {
                        run: "missing-check".into(),
                        revision: state.active.ok_or("missing revision")?,
                        method: "measure".into(),
                        by: Actor::Runx,
                        day: "today".into(),
                        reserved_micro_usd: 0,
                        at: stamp(now),
                        goal: Some(crate::GoalRun::Check {
                            window: crate::Window {
                                from: stamp(now),
                                until: stamp(now),
                            },
                            subject: serde_json::from_value(
                                json!({"ref":"runx:loop:acme","revision":"old"}),
                            )?,
                        }),
                    }],
                )?;
            }
            assert_eq!(loops.remove(&name, &kam(), now).is_err(), missing_check);
            assert!(loops.loop_of(&run)?.is_some());
            assert!(!loops.names_now()?.contains(&name));
            assert!(loops.host_names_now()?.contains(&name));
            giving_way.store(false, std::sync::atomic::Ordering::Release);
            let pass = loops.pass(&name, now);
            if missing_check {
                assert!(pass.is_err());
                assert!(loops.state_now(&name)?.open_wakes().next().is_none());
            } else {
                assert_eq!(pass?.settled.len(), 1);
            }
            assert_eq!(loops.host_names_now()?.contains(&name), missing_check);
            assert!(!root.join("loops/acme.yaml").exists());
        }
        Ok(())
    }

    #[test]
    fn removal_preserves_an_accepted_write_to_another_loop()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let name = LoopName::new("acme")?;
        let now = crate::now();
        let loops = counter_loops(temp.path())?;
        loops.start(&name, &kam(), now)?;
        let source = temp.path().join("loops/acme.yaml");
        let bytes = std::fs::read_to_string(&source)?;
        loops.note(
            &name,
            vec![RecordEvent::Answered {
                id: "original".into(),
                accepted: true,
                by: kam(),
                words: None,
                changes: false,
                at: stamp(now),
                writes: Some(crate::records::Writes {
                    target: Some("other".into()),
                    base: None,
                    bytes: Some(bytes.clone()),
                }),
            }],
        )?;
        loops.remove(&name, &kam(), now)?;
        let env = loops.env.clone();
        drop(loops);
        let loops = Loops::open(
            env,
            temp.path(),
            runx_runtime::LocalOrchestrator::with_effects(
                runx_runtime::RuntimeEffectRegistry::local()?,
            ),
        )?;
        assert!(loops.host_names_now()?.contains(&name));
        loops.pass(&name, now)?;
        assert!(!source.exists());
        assert_eq!(
            std::fs::read_to_string(temp.path().join("loops/other.yaml"))?,
            bytes
        );
        assert!(!loops.host_names_now()?.contains(&name));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn removal_refuses_link_entries_before_committing() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let loops = counter_loops(temp.path())?;
        let name = LoopName::new("acme")?;
        let path = name.path(temp.path());
        let linked = path.with_extension("original");
        std::fs::rename(&path, &linked)?;
        std::os::unix::fs::symlink(&linked, &path)?;
        for dangling in [false, true] {
            if dangling {
                std::fs::remove_file(&linked)?;
            }
            assert!(matches!(
                loops.remove(&name, &kam(), crate::now()),
                Err(LoopError::Refused(_))
            ));
            assert!(path.is_symlink());
            assert!(!loops.state_now(&name)?.removed);
        }
        Ok(())
    }

    #[test]
    fn a_retired_unlink_is_recovered_if_power_loss_restores_the_entry()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let loops = counter_loops(temp.path())?;
        let name = LoopName::new("acme")?;
        let path = name.path(temp.path());
        let now = crate::now();
        let (token, _) = crate::edits::removal_file(&path)?.ok_or("missing loop")?;
        // The durable store is ahead of the directory entry after a power cut.
        loops.note(
            &name,
            vec![RecordEvent::Removed {
                by: kam(),
                at: stamp(now),
                unlink: Some(token),
            }],
        )?;
        loops.note(
            &name,
            vec![RecordEvent::Written {
                target: None,
                at: stamp(now),
            }],
        )?;
        let env = loops.env.clone();
        drop(loops);
        let loops = Loops::open(
            env,
            temp.path(),
            runx_runtime::LocalOrchestrator::with_effects(
                runx_runtime::RuntimeEffectRegistry::local()?,
            ),
        )?;
        assert!(loops.written_file(&name)?.is_none());
        assert!(loops.run_now(&name, &kam()).is_err());
        assert!(loops.host_names_now()?.contains(&name));
        loops.pass(&name, now)?;
        assert!(!path.exists());
        assert!(!loops.host_names_now()?.contains(&name));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_replacement_symlink_does_not_inherit_a_pending_unlink()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let loops = counter_loops(temp.path())?;
        let name = LoopName::new("acme")?;
        let path = name.path(temp.path());
        let now = crate::now();
        let (token, _) = crate::edits::removal_file(&path)?.ok_or("missing loop")?;
        loops.note(
            &name,
            vec![RecordEvent::Removed {
                by: kam(),
                at: stamp(now),
                unlink: Some(token),
            }],
        )?;
        let target = path.with_extension("original");
        std::fs::rename(&path, &target)?;
        std::os::unix::fs::symlink(&target, &path)?;
        loops.pass(&name, now)?;
        assert!(path.is_symlink() && target.is_file());
        assert!(!loops.state_now(&name)?.removing());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_retired_entry_holds_only_its_own_loop()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir()?;
        let loops = counter_loops(temp.path())?;
        let name = LoopName::new("acme")?;
        let good = LoopName::new("other")?;
        let path = name.path(temp.path());
        let now = crate::now();
        std::fs::copy(&path, good.path(temp.path()))?;
        loops.start(&good, &kam(), now)?;
        let (token, _) = crate::edits::removal_file(&path)?.ok_or("no file")?;
        loops.note(
            &name,
            vec![RecordEvent::Removed {
                by: kam(),
                at: stamp(now),
                unlink: Some(token),
            }],
        )?;
        loops.note(
            &name,
            vec![RecordEvent::Written {
                target: None,
                at: stamp(now),
            }],
        )?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000))?;
        if std::fs::File::open(&path).is_err() {
            assert!(loops.state_now(&name)?.removing());
            assert!(loops.pass(&name, now).is_err());
            let names = loops.host_names_now()?;
            assert!(names.contains(&good) && names.contains(&name));
            loops.run_now(&good, &kam())?;
            assert!(loops.pass(&good, now)?.woke.is_some());
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        assert!(!loops.state_now(&name)?.removing());
        Ok(())
    }

    #[test]
    fn a_verified_replacement_survives_reconciliation_of_an_old_unlink()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let name = LoopName::new("acme")?;
        let loops = counter_loops(temp.path())?;
        let now = crate::now();
        loops.start(&name, &kam(), now)?;
        loops.note(
            &name,
            vec![RecordEvent::Removed {
                by: kam(),
                at: stamp(now),
                unlink: Some(digest(b"old")),
            }],
        )?;
        let path = name.path(loops.cwd());
        assert!(loops.pass(&name, now).is_err());
        std::fs::rename(&path, temp.path().join("old"))?;
        loops.pass(&name, now)?;
        assert!(!loops.state_now(&name)?.removing());
        drop(loops);
        let replacement = counter_loops(temp.path())?;
        replacement.start(&name, &kam(), now)?;
        assert!(path.is_file() && replacement.state_now(&name)?.active_token().is_some());
        Ok(())
    }

    #[test]
    fn an_unreadable_loop_does_not_disable_other_conversations()
    -> Result<(), Box<dyn std::error::Error>> {
        use runx_contracts::views::LoopAction;
        let temp = tempfile::tempdir()?;
        let name = LoopName::new("acme")?;
        let talk = LoopName::new("talk")?;
        let loops = counter_loops(temp.path())?.conversing(talk.clone());
        let now = crate::now();
        loops.start(&name, &kam(), now)?;
        let host = crate::Host {
            status: runx_contracts::views::HostStatus {
                on: false,
                status: "off".into(),
            },
            troubles: Vec::new(),
        };
        let path = name.path(loops.cwd());
        let original = std::fs::read(&path)?;
        std::fs::write(&path, [0xff])?;
        let view = loops.moment(|read| crate::loops_view(&loops, read, "ws", &host, now))?;
        assert!(view.conversation.can.contains(&LoopAction::Message));
        let affected =
            loops.moment(|read| crate::loop_view(&loops, read, "ws", &name, &host, now))?;
        assert!(affected.summary.calls.is_some());
        assert!(!affected.summary.failing.is_empty());
        assert!(!affected.summary.can.contains(&LoopAction::Message));
        assert!(loops.message_route(&name).is_err());
        std::fs::write(&path, original)?;
        let healthy =
            loops.moment(|read| crate::loop_view(&loops, read, "ws", &name, &host, now))?;
        assert!(healthy.summary.can.contains(&LoopAction::Message));
        assert_eq!(healthy.messages_to.as_str(), talk.as_str());
        Ok(())
    }

    #[test]
    fn a_recreated_loop_cannot_switch_provider_id_namespaces()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let name = LoopName::new("acme")?;
        let loops = counter_loops(temp.path())?;
        let now = crate::now();
        loops.start(&name, &kam(), now)?;
        loops.note(
            &name,
            vec![RecordEvent::Removed {
                by: kam(),
                at: stamp(now),
                unlink: None,
            }],
        )?;
        loops.start(&name, &kam(), now)?;
        loops.streams.store().keep_models();
        let boundary = loops.state_now(&name)?.last_removal;
        loops.put(
            &name,
            &InboxEvent::Webhook {
                identity: format!("after/{boundary}/webhook/test/one"),
                name: "test".into(),
                payload: json!({}),
            },
        )?;
        assert!(loops.state_now(&name)?.delivery_hold.is_some());
        drop(loops);
        let reopened = counter_loops(temp.path())?;
        assert!(reopened.state_now(&name)?.delivery_hold.is_some());
        assert!(reopened.state_now(&name)?.active_token().is_none());
        assert!(
            reopened
                .put(
                    &name,
                    &InboxEvent::Webhook {
                        identity: "webhook/test/one".into(),
                        name: "test".into(),
                        payload: json!({})
                    }
                )
                .is_err()
        );
        assert!(reopened.run_now(&name, &kam()).is_err());
        let other = LoopName::new("unrelated")?;
        std::fs::copy(name.path(reopened.cwd()), other.path(reopened.cwd()))?;
        reopened.start(&other, &kam(), now)?;
        assert!(reopened.host_names_now()?.contains(&other));
        // RunNow acts on the displayed loop. Its messages go to the
        // conversation, which is held, so only that control is unavailable.
        let reopened = reopened.conversing(name.clone());
        let host = crate::Host {
            status: runx_contracts::views::HostStatus {
                on: false,
                status: "off".into(),
            },
            troubles: Vec::new(),
        };
        let view =
            reopened.moment(|read| crate::loop_view(&reopened, read, "ws", &other, &host, now))?;
        assert_eq!(view.messages_to.as_str(), name.as_str());
        assert!(
            !view
                .summary
                .can
                .contains(&runx_contracts::views::LoopAction::Message)
        );
        assert!(
            view.summary
                .can
                .contains(&runx_contracts::views::LoopAction::RunNow)
        );
        assert!(reopened.message(&other, &kam(), "held").is_err());
        let before = reopened.state_now(&other)?.version;
        let routed = reopened.decide_now(&other, |_| {
            Ok(Decision::Commit {
                acceptance: None,
                record: vec![RecordEvent::Removed {
                    by: kam(),
                    at: stamp(now),
                    unlink: None,
                }],
                inbox: Some(Box::new((
                    name.clone(),
                    InboxEvent::Manual {
                        identity: "manual/routed".into(),
                        by: kam(),
                    },
                ))),
                answer: (),
            })
        });
        assert!(routed.is_err());
        assert_eq!(reopened.state_now(&other)?.version, before);
        reopened.run_now(&other, &kam())?;
        assert!(reopened.pass(&other, now)?.woke.is_some());
        reopened.note(
            &name,
            vec![RecordEvent::Removed {
                by: kam(),
                at: stamp(now),
                unlink: None,
            }],
        )?;
        reopened.start(&name, &kam(), now)?;
        assert!(reopened.state_now(&name)?.delivery_hold.is_none());
        Ok(())
    }

    #[test]
    fn an_interrupted_goal_stays_retired_when_a_replacement_claims_the_name()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let loops = counter_loops(temp.path())?;
        let old = counter_loops(temp.path())?;
        let name = LoopName::new("acme")?;
        let skill = temp.path().join("skills/counter");
        let profile = skill.join("run.yaml");
        let body = std::fs::read_to_string(&profile)?;
        std::fs::write(
            &profile,
            body + r#"  measure:
    effects: none
    inputs:
      subject: {type: object}
      window: {type: object}
    steps:
      - id: evaluate
        script: {module: check.mjs}
        calls:
          tools: [data.digest]
        max_calls: 2
        outputs:
          criteria: {type: object}
          verdict: {packet: runx.verdict.v1}
"#,
        )?;
        std::fs::write(
            skill.join("check.mjs"),
            r#"export default async function(ctx) {
            await ctx.wait({until:ctx.now()});
            throw new Error("this evaluator must never continue");
        }"#,
        )?;
        let path = name.path(temp.path());
        let source = std::fs::read_to_string(&path)?
            + "on: [{webhook: hook}]\ngoal: {says: Check the count., evaluator: ./skills/counter#measure, window: 1d, met: stop}\n";
        std::fs::write(&path, source)?;
        let now = crate::now() - chrono::Duration::minutes(5);
        loops.start(&name, &kam(), now)?;
        assert!(loops.check_now(&name, &kam(), now)?.is_none());
        let mut stale = old.state_now(&name)?;
        let run = stale
            .goal
            .checking
            .as_ref()
            .ok_or("missing check")?
            .run
            .clone();
        assert!(matches!(old.judge(&run)?, Judged::Open(RunWaits::Until(_))));
        loops.note(
            &name,
            vec![RecordEvent::Removed {
                by: kam(),
                at: stamp(now),
                unlink: None,
            }],
        )?;
        loops.rotate_token(&name, None, &digest(b"new"))?;
        loops.start(&name, &kam(), now)?;
        let state = loops.state_now(&name)?;
        assert!(!state.removed && state.retired_check());
        assert!(state.current_check().is_none());
        assert!(state.reservations.contains_key(&run));
        let mut passed = Passed::default();
        old.settle_check(&name, &mut stale, crate::now(), &mut passed)?;
        assert!(matches!(
            old.judge(&run)?,
            Judged::Ended {
                ending: Ending::Closed { .. },
                ..
            }
        ));
        assert!(!stale.reservations.contains_key(&run));
        assert!(stale.goal.checking.is_none());
        let version = stale.version;
        old.settle_check(&name, &mut stale, crate::now(), &mut passed)?;
        assert_eq!(loops.state_now(&name)?.version, version);
        assert!(loops.check_now(&name, &kam(), now)?.is_none());
        assert_ne!(
            loops
                .state_now(&name)?
                .goal
                .checking
                .ok_or("missing new check")?
                .run,
            run
        );
        Ok(())
    }

    #[test]
    fn a_token_written_without_a_loop_has_no_owner() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let loops = counter_loops(temp.path())?;
        let name = LoopName::new("acme")?;
        let path = name.path(temp.path());
        let bytes = std::fs::read(&path)?;
        let now = crate::now();
        loops.remove(&name, &kam(), now)?;
        loops.note(
            &name,
            vec![RecordEvent::Token {
                name: "hook".into(),
                digest: "unbound".into(),
                at: stamp(now),
            }],
        )?;
        let source = String::from_utf8(bytes)? + "on: [{webhook: hook}]\n";
        std::fs::write(&path, source)?;
        loops.start(&name, &kam(), now)?;
        assert!(loops.state_now(&name)?.tokens.is_empty());
        let host = crate::Host {
            status: runx_contracts::views::HostStatus {
                on: false,
                status: "off".into(),
            },
            troubles: vec![],
        };
        let view =
            || loops.moment(|read| crate::loop_view(&loops, read, "work", &name, &host, now));
        assert!(
            view()?
                .summary
                .failing
                .iter()
                .any(|f| f.why.contains("runx loop token acme hook"))
        );
        loops.rotate_token(&name, None, &digest(b"fresh"))?;
        assert!(view()?.summary.failing.is_empty());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn an_absent_file_still_requires_a_durable_removal() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let loops = counter_loops(temp.path())?;
        let name = LoopName::new("acme")?;
        let path = name.path(temp.path());
        let now = crate::now();
        let (token, _) = crate::edits::removal_file(&path)?.ok_or("no file")?;
        loops.note(
            &name,
            vec![RecordEvent::Removed {
                by: kam(),
                at: stamp(now),
                unlink: Some(token),
            }],
        )?;
        std::fs::remove_file(&path)?;
        let directory = path.parent().ok_or("no directory")?;
        let moved = temp.path().join("moved");
        std::fs::rename(directory, &moved)?;
        let mut state = loops.state_now(&name)?;
        assert!(loops.write_accepted(&name, &mut state, now, None).is_err());
        assert!(loops.state_now(&name)?.removing());
        std::fs::rename(moved, directory)?;
        let env = loops.env.clone();
        drop(loops);
        let loops = Loops::open(
            env,
            temp.path(),
            runx_runtime::LocalOrchestrator::with_effects(
                runx_runtime::RuntimeEffectRegistry::local()?,
            ),
        )?;
        loops.pass(&name, now)?;
        assert!(!loops.state_now(&name)?.removing());
        assert!(!path.exists());
        assert!(!loops.host_names_now()?.contains(&name));
        Ok(())
    }

    #[test]
    fn a_committed_removal_finishes_only_its_original_unlink()
    -> Result<(), Box<dyn std::error::Error>> {
        for replace in [false, true] {
            let temp = tempfile::tempdir()?;
            let loops = counter_loops(temp.path())?;
            let name = LoopName::new("acme")?;
            let path = name.path(temp.path());
            let now = crate::now();
            let (token, bytes) = crate::edits::removal_file(&path)?.ok_or("no file")?;
            loops.note(
                &name,
                vec![RecordEvent::Removed {
                    unlink: Some(token),
                    by: kam(),
                    at: stamp(now),
                }],
            )?;
            assert!(!loops.moment(|read| loops.names(read))?.contains(&name));
            assert!(loops.host_names_now()?.contains(&name));
            assert!(loops.written_file(&name)?.is_none());
            assert!(loops.run_now(&name, &kam()).is_err());
            assert!(loops.message_route(&name).is_err());
            assert!(loops.inspect_setup(&name, now).is_err());
            assert!(loops.remove(&name, &kam(), now).is_err());
            if replace {
                let previous = path.with_extension("old");
                std::fs::rename(&path, &previous)?;
                std::fs::write(&path, &bytes)?;
            }
            let env = loops.env.clone();
            drop(loops);
            let loops = Loops::open(
                env,
                temp.path(),
                runx_runtime::LocalOrchestrator::with_effects(
                    runx_runtime::RuntimeEffectRegistry::local()?,
                ),
            )?;
            loops.pass(&name, now)?;
            assert_eq!(path.exists(), replace);
            assert!(!loops.state_now(&name)?.publishing());
            assert_eq!(loops.run_now(&name, &kam()).is_ok(), replace);
            assert_eq!(loops.written_file(&name)?.is_some(), replace);
        }
        Ok(())
    }

    #[test]
    fn recovery_never_recreates_a_target_removed_after_publication()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let name = LoopName::new("acme")?;
        let now = crate::now();
        let loops = counter_loops(temp.path())?;
        loops.start(&name, &kam(), now)?;
        let source = temp.path().join("loops/acme.yaml");
        let bytes = std::fs::read_to_string(&source)?;
        loops.note(
            &name,
            vec![RecordEvent::Answered {
                id: "original".into(),
                accepted: true,
                by: kam(),
                words: None,
                changes: false,
                at: stamp(now),
                writes: Some(crate::records::Writes {
                    target: Some("other".into()),
                    base: None,
                    bytes: Some(bytes.clone()),
                }),
            }],
        )?;
        let target = LoopName::new("other")?;
        let path = temp.path().join("loops/other.yaml");
        std::fs::write(&path, bytes)?;
        loops.remove(&target, &kam(), now)?;
        loops.remove(&name, &kam(), now)?;
        loops.pass(&name, now)?;
        assert!(!path.exists());
        assert!(loops.state_now(&name)?.unwritten.is_empty());
        Ok(())
    }

    #[test]
    fn setup_cannot_deliver_to_a_replacement_conversation() -> Result<(), Box<dyn std::error::Error>>
    {
        let temp = tempfile::tempdir()?;
        let name = LoopName::new("acme")?;
        let loops = counter_loops(temp.path())?.conversing(name.clone());
        let now = crate::now();
        loops.start(&name, &kam(), now)?;
        let bytes = std::fs::read(name.path(loops.cwd()))?;
        let route = loops.message_route(&name)?;
        loops.remove(&name, &kam(), now)?;
        std::fs::write(name.path(loops.cwd()), bytes)?;
        loops.start(&name, &kam(), now)?;
        assert!(matches!(
            loops.message_on(&route, &kam(), "old", None),
            Err(LoopError::Moved(_))
        ));
        assert!(loops.pass(&name, now)?.woke.is_none());
        loops.message(&name, &kam(), "new")?;
        assert!(loops.pass(&name, now)?.woke.is_some());
        Ok(())
    }

    #[test]
    fn an_unpublished_revision_cannot_readmit_the_previous_file()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let loops = counter_loops(temp.path())?;
        let name = LoopName::new("acme")?;
        let now = crate::now();
        let base = loops.start(&name, &kam(), now)?.active;
        loops.run_now(&name, &kam())?;
        let next = "calls: ./skills/counter#tick\nbrief: New instructions.\n";
        let revision = digest(next.as_bytes());
        loops.note(
            &name,
            vec![
                RecordEvent::Answered {
                    id: "accepted".into(),
                    accepted: true,
                    by: kam(),
                    words: None,
                    changes: false,
                    at: stamp(now),
                    writes: Some(crate::records::Writes {
                        target: None,
                        base,
                        bytes: Some(next.into()),
                    }),
                },
                RecordEvent::Revision {
                    digest: revision.clone(),
                    bytes: next.into(),
                    at: stamp(now),
                },
            ],
        )?;
        assert!(loops.ensure_unclaimed_file(&name).is_err());
        // Leave the old file readable, but prevent the publisher taking
        // its lock, exactly where a pass resumes after the acceptance.
        let paths = runx_runtime::paths::RunxPaths::resolve(&loops.env, loops.cwd());
        let lock = paths.project().join("loop-locks/acme.lock");
        std::fs::remove_file(&lock)?;
        std::fs::create_dir(&lock)?;
        assert!(loops.pass(&name, now).is_err());
        let state = loops.state_now(&name)?;
        assert_eq!(state.active.as_ref(), Some(&revision));
        assert!(state.publishing() && state.last().is_none() && state.live.is_none());
        std::fs::remove_dir(lock)?;
        assert!(loops.pass(&name, now)?.woke.is_some());
        assert_eq!(std::fs::read_to_string(name.path(loops.cwd()))?, next);
        Ok(())
    }

    #[test]
    fn a_method_on_an_identical_replacement_cannot_reopen_a_retired_run()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let loops = counter_loops(temp.path())?;
        let name = LoopName::new("acme")?;
        let now = crate::now();
        loops.start(&name, &kam(), now)?;
        let bytes = std::fs::read(name.path(loops.cwd()))?;
        let PersonRunStart::Started(run) =
            loops.person_start(&name, "tick", Map::new(), &kam(), now)?
        else {
            return Err("missing first run".into());
        };
        loops.remove(&name, &kam(), now)?;
        std::fs::write(name.path(loops.cwd()), bytes)?;
        loops.start(&name, &kam(), now)?;
        assert!(
            matches!(loops.person_start(&name,"tick",Map::new(),&kam(),now),
            Err(LoopError::Refused(why)) if why.contains(&run) && why.contains("removed"))
        );
        Ok(())
    }

    #[test]
    fn proposals_address_only_the_target_lifetime_the_run_read()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let loops = counter_loops(temp.path())?;
        let name = LoopName::new("acme")?;
        let target = LoopName::new("other")?;
        let now = crate::now();
        loops.start(&name, &kam(), now)?;
        loops.run_now(&name, &kam())?;
        let run = loops.pass(&name, now)?.woke.ok_or("no run")?;
        let bytes = std::fs::read(temp.path().join("loops/acme.yaml"))?;
        let path = temp.path().join("loops/other.yaml");
        std::fs::write(&path, &bytes)?;
        let (unlink, _) = crate::edits::removal_file(&path)?.ok_or("no target")?;
        loops.note(
            &target,
            vec![RecordEvent::Removed {
                by: kam(),
                at: stamp(now),
                unlink: Some(unlink),
            }],
        )?;
        for removes in [false, true] {
            assert!(matches!(
                loops.propose_start_or_removal(
                    (&name, &run),
                    &target,
                    None,
                    (removes, "interrupted"),
                    now
                ),
                Err(LoopError::Unknown(_))
            ));
        }
        assert!(loops.state_now(&name)?.proposals.is_empty());
        loops.pass(&target, now)?;
        assert!(!path.exists());
        std::fs::write(&path, &bytes)?;
        let token = loops.written_file(&target)?.ok_or("no file")?.revision;
        let remove = loops.propose_start_or_removal(
            (&name, &run),
            &target,
            Some(&token),
            (true, "finish"),
            now,
        )?;
        let change = loops.propose_change(
            (&name, &run),
            &target,
            &token,
            &crate::Edit {
                brief: Some("An updated counter."),
                ..Default::default()
            },
            "update",
            now,
        )?;
        let replaced = change;
        let change = loops.propose_change(
            (&name, &run),
            &target,
            &token,
            &crate::Edit {
                brief: Some("A different counter."),
                ..Default::default()
            },
            "replace",
            now,
        )?;
        // Freshness is unknown while the proposal target is unreadable.
        // Only its actions are disabled. The pending proposals survive.
        std::fs::remove_file(&path)?;
        std::fs::create_dir(&path)?;
        let host = crate::Host {
            status: runx_contracts::views::HostStatus {
                on: false,
                status: "off".into(),
            },
            troubles: Vec::new(),
        };
        let blocked =
            loops.moment(|read| crate::loop_view(&loops, read, "ws", &name, &host, now))?;
        assert_eq!(blocked.summary.proposals.len(), 2);
        assert!(blocked.summary.proposals.iter().all(|p| p.outdated));
        assert!(
            blocked
                .summary
                .failing
                .iter()
                .any(|failure| failure.why.contains("Cannot check proposal"))
        );
        assert!(loops.accept(&name, &change, &kam(), None, now).is_err());
        std::fs::remove_dir(&path)?;
        std::fs::write(&path, &bytes)?;
        let restored =
            loops.moment(|read| crate::loop_view(&loops, read, "ws", &name, &host, now))?;
        assert!(restored.summary.proposals.iter().all(|p| !p.outdated));
        assert_ne!(change, replaced);
        assert!(!loops.state_now(&name)?.proposals.contains_key(&replaced));
        assert!(loops.accept(&name, &replaced, &kam(), None, now).is_err());
        assert_eq!(std::fs::read(&path)?, bytes);
        loops.remove(&target, &kam(), now)?;
        std::fs::write(&path, &bytes)?;
        let state = loops.state_now(&name)?;
        for id in [&remove, &change] {
            let pending = state.proposals.get(id).ok_or("missing proposal")?;
            assert!(loops.outdated(&state, pending)?);
            assert!(loops.accept(&name, id, &kam(), None, now).is_err());
            assert_eq!(std::fs::read(&path)?, bytes);
        }
        let previous = state.proposals.get(&remove).ok_or("missing removal")?;
        assert!(
            loops
                .moment(|r| crate::view::acts_on(
                    &loops,
                    r,
                    &previous.proposal,
                    &previous.revision
                ))?
                .is_some()
        );
        let token = loops
            .written_file(&target)?
            .ok_or("no replacement")?
            .revision;
        let change = loops.propose_change(
            (&name, &run),
            &target,
            &token,
            &crate::Edit {
                brief: Some("Current counter."),
                ..Default::default()
            },
            "requested",
            now,
        )?;
        let old_change = state
            .proposals
            .values()
            .find(|p| matches!(p.proposal, crate::Proposal::Change { .. }))
            .ok_or("old proposal")?;
        assert_ne!(old_change.id, change);
        assert!(
            loops
                .accept(&name, &old_change.id, &kam(), None, now)
                .is_err()
        );
        loops.accept(&name, &change, &kam(), None, now)?;
        assert!(std::fs::read_to_string(&path)?.contains("Current counter."));
        let token = loops
            .written_file(&target)?
            .ok_or("no current file")?
            .revision;
        let start = loops.propose_start_or_removal(
            (&name, &run),
            &target,
            Some(&token),
            (false, "run"),
            now,
        )?;
        loops.accept(&name, &start, &kam(), None, now)?;
        assert!(!loops.state_now(&name)?.proposals.contains_key(&start));
        let removal = loops.propose_start_or_removal(
            (&name, &run),
            &target,
            Some(&token),
            (true, "finish"),
            now,
        )?;
        let (yes, no) = std::thread::scope(|scope| {
            let yes = scope.spawn(|| loops.accept(&name, &removal, &kam(), None, now));
            let no = loops.decline(&name, &removal, &kam(), None, now);
            (yes.join(), no)
        });
        let yes = yes.map_err(|_| "acceptance panicked")?;
        assert_ne!(yes.is_ok(), no.is_ok());
        assert_eq!(path.exists(), no.is_ok());
        assert_eq!(loops.state_now(&target)?.removed, yes.is_ok());
        assert!(!loops.state_now(&name)?.proposals.contains_key(&removal));
        Ok(())
    }

    #[test]
    fn the_replacement_never_uses_the_removed_loops_answer()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let name = LoopName::new("acme")?;
        let now = crate::now();
        let loops = counter_loops(temp.path())?;
        let revision = loops
            .start(&name, &kam(), now)?
            .active
            .ok_or("no revision")?;
        loops.run_now(&name, &kam())?;
        loops.note(
            &name,
            vec![RecordEvent::Woke {
                run: "previous".into(),
                from: 1,
                through: 1,
                revision,
                reserved_micro_usd: 5,
                day: "then".into(),
                at: stamp(now),
            }],
        )?;
        loops.remove(&name, &kam(), now)?;
        drop(loops);
        let loops = counter_loops(temp.path())?;
        loops.start(&name, &kam(), now)?;
        let state = loops.note(
            &name,
            vec![RecordEvent::Settled {
                run: "previous".into(),
                ending: Ending::Answered {
                    outcome: "answered".into(),
                },
                through: Some(1),
                changed: false,
                spent_micro_usd: 3,
                at: stamp(now),
                retry_at: None,
            }],
        )?;
        assert_eq!(state.status, Status::Running);
        assert_eq!(state.spent.get("then"), Some(&3));
        assert!(state.last_answered_at.is_none());
        assert!(!state.owns_proposal("previous"));
        assert!(state.answers.is_empty() && state.decided.is_empty());
        assert!(loops.state_now(&name)?.last_answered_at.is_none());
        Ok(())
    }

    #[test]
    fn a_removed_clock_cannot_queue_an_event() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let loops = counter_loops(root)?;
        let name = LoopName::new("acme")?;
        let start = crate::now();
        let script = root.join("loops/acme.yaml");
        let original = std::fs::read_to_string(&script)?;
        std::fs::write(&script, format!("{original}on: [{{every: 1h}}]\n"))?;
        loops.start(&name, &kam(), start)?;
        let mut slow = loops.state_now(&name)?;
        let mut earlier = slow.clone();
        let old_file = slow.active_file().ok_or("missing first revision")??;
        loops.fire(&name, &mut slow, &old_file, start)?;
        std::fs::write(&script, &original)?;
        loops.pass(&name, start + chrono::Duration::minutes(59))?;
        let fresh = loops.state_now(&name)?;
        assert_ne!(fresh.active, slow.active);
        assert!(
            fresh
                .active_file()
                .ok_or("missing updated revision")??
                .on
                .is_empty()
        );
        let initial = loops.inbox_version(loops.store(), &name)?;
        loops.fire(
            &name,
            &mut slow,
            &old_file,
            start + chrono::Duration::hours(1),
        )?;
        assert_eq!(
            loops.inbox_version(loops.store(), &name)?,
            initial,
            "removed clock added an event"
        );
        drop(loops);
        let loops = counter_loops(root)?;
        std::fs::write(&script, format!("{original}on: [{{every: 1h}}]\n"))?;
        let restored = start + chrono::Duration::hours(6);
        loops.start(&name, &kam(), restored)?;
        loops.fire(&name, &mut earlier, &old_file, start)?;
        assert!(loops.state_now(&name)?.frontiers.is_empty());
        let pass = loops.pass(&name, restored)?;
        assert!(pass.woke.is_none());
        assert_eq!(loops.inbox_version(loops.store(), &name)?, initial);
        let anchor = loops
            .state_now(&name)?
            .frontiers
            .values()
            .next()
            .ok_or("no timer")?
            .anchor;
        assert!(anchor >= restored - chrono::Duration::milliseconds(1));
        assert_eq!(
            pass.next.map(stamp),
            Some(stamp(anchor + chrono::Duration::hours(1)))
        );
        Ok(())
    }

    #[test]
    fn unscoped_refusals_are_reconciled_at_their_commit() -> Result<(), Box<dyn std::error::Error>>
    {
        for (due, queued) in [(false, true), (true, false), (true, true)] {
            let temp = tempfile::tempdir()?;
            let root = temp.path();
            let loops = counter_loops(root)?;
            let name = LoopName::new("acme")?;
            let now = crate::now();
            loops.start(&name, &kam(), now)?;
            let profile = root.join("skills/counter/run.yaml");
            let mut text = std::fs::read_to_string(&profile)?;
            text.push_str(
                r#"  measure:
    effects: none
    inputs:
      subject: {type: object}
      window: {type: object}
    steps:
      - id: count
        tool: data.digest
        inputs: {value: counter}
        outputs:
          criteria: {type: object}
          verdict: {packet: runx.verdict.v1}
"#,
            );
            std::fs::write(&profile, text)?;
            let file = root.join("loops/acme.yaml");
            let yaml = std::fs::read_to_string(&file)?;
            let with_goal = format!(
                "{yaml}goal:\n  says: Count.\n  evaluator: ./skills/counter#measure\n  window: 1d\n  met: go_on\n"
            );
            let revision = crate::file::digest(with_goal.as_bytes());
            std::fs::write(&file, &with_goal)?;
            loops.note(
                &name,
                vec![
                    RecordEvent::Revision {
                        digest: revision.clone(),
                        bytes: with_goal,
                        at: stamp(now),
                    },
                    RecordEvent::Started {
                        revision,
                        by: kam(),
                        at: stamp(now),
                    },
                ],
            )?;
            if queued {
                loops.run_now(&name, &kam())?;
            }
            if due && !queued {
                // Before scoped refusals, a long failed evaluation was due
                // again as soon as it ended, measured from its start.
                let window = crate::Window {
                    from: stamp(now - chrono::Duration::days(1)),
                    until: stamp(now),
                };
                let revision = loops.state_now(&name)?.active.ok_or("missing revision")?;
                let at = stamp(now + chrono::Duration::days(1));
                loops.note(
                    &name,
                    vec![
                        RecordEvent::Ran {
                            run: "finished".into(),
                            revision: revision.clone(),
                            method: "measure".into(),
                            by: Actor::Runx,
                            day: "today".into(),
                            reserved_micro_usd: 0,
                            at: stamp(now),
                            goal: Some(crate::GoalRun::Check {
                                window: window.clone(),
                                subject: serde_json::from_value(
                                    json!({"ref":"runx:loop:acme","revision":"earlier"}),
                                )?,
                            }),
                        },
                        RecordEvent::Settled {
                            run: "finished".into(),
                            ending: Ending::Failed {
                                why: None,
                                outcome: "failed".into(),
                            },
                            through: None,
                            changed: false,
                            spent_micro_usd: 0,
                            retry_at: None,
                            at: at.clone(),
                        },
                        RecordEvent::Checked {
                            run: "finished".into(),
                            revision,
                            window,
                            verdict: None,
                            decided: None,
                            couldnt: Some("failed".into()),
                            told: None,
                            at,
                        },
                    ],
                )?;
            }
            let at = if due {
                now + chrono::Duration::days(1)
            } else {
                now
            };
            let deadline = stamp(at + chrono::Duration::minutes(1));
            let record: RecordEvent = serde_json::from_value(
                json!({"type":"couldnt","data":{"why":"same refusal","at":stamp(at),"retry_at":deadline,"file":false}}),
            )?;
            loops.note(&name, vec![record])?;
            if !queued {
                loops.run_now(&name, &kam())?;
            }
            let state = loops.state_now(&name)?;
            if due && queued {
                assert!(state.unassigned() && matches!(state.status, Status::Paused { .. }));
                assert!(!state.can_skip());
                assert!(loops.skip(&name, &kam(), at).is_err());
                assert!(loops.state_now(&name)?.unassigned());
                assert!(
                    loops
                        .pass(&name, at + chrono::Duration::hours(1))?
                        .woke
                        .is_none()
                );
                assert!(loops.retry(&name, &Actor::run("other"), at).is_err());
                let mut projected = state.clone();
                let revision = state.active.clone().ok_or("missing active")?;
                let woke = RecordEvent::Woke {
                    run: "wake".into(),
                    from: 1,
                    through: 1,
                    revision: revision.clone(),
                    reserved_micro_usd: 0,
                    day: "today".into(),
                    at: stamp(at),
                };
                let checked = RecordEvent::Ran {
                    run: "check".into(),
                    revision,
                    method: "measure".into(),
                    by: Actor::Runx,
                    day: "today".into(),
                    reserved_micro_usd: 0,
                    at: stamp(at),
                    goal: Some(crate::GoalRun::Check {
                        window: crate::Window {
                            from: stamp(now),
                            until: stamp(at),
                        },
                        subject: serde_json::from_value(
                            json!({"ref":"runx:loop:acme","revision":"earlier"}),
                        )?,
                    }),
                };
                projected.apply(state.version + 1, &checked);
                assert!(projected.unassigned());
                projected.apply(state.version + 2, &woke);
                assert!(!projected.unassigned());
                assert!(!loops.retry(&name, &kam(), at)?.unassigned());
                assert_eq!(loops.state_now(&name)?.status, Status::Running);
                continue;
            }
            if due {
                assert_eq!(
                    state.goal.admission.as_ref().map(|d| stamp(d.retry_at)),
                    Some(deadline)
                );
                assert!(state.admission().is_none());
                assert!(loops.pass(&name, at)?.woke.is_some());
            } else {
                assert_eq!(state.admission().map(|d| stamp(d.retry_at)), Some(deadline));
                assert!(state.goal.admission.is_none());
                assert!(loops.pass(&name, at)?.woke.is_none());
                let retried = loops.pass(&name, at + chrono::Duration::minutes(1))?;
                assert!(
                    retried.woke.is_some(),
                    "{retried:?} {:?} {:?}",
                    state.admission(),
                    state.status
                );
                assert!(loops.state_now(&name)?.admission().is_none());
            }
        }
        Ok(())
    }

    #[test]
    fn a_stopped_loop_needs_a_new_personal_request_in_its_batch()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let loops = counter_loops(root)?;
        let name = LoopName::new("acme")?;
        let now = crate::now();
        loops.start(&name, &kam(), now)?;
        loops.run_now(&name, &kam())?;
        let original = root.join("skills/counter");
        let moved = root.join("aside");
        std::fs::rename(&original, &moved)?;
        assert!(loops.pass(&name, now)?.couldnt.is_some());
        let state = loops.stop(&name, &kam(), "done", now)?;
        let retry = state.admission().ok_or("missing delay")?.retry_at;
        std::fs::rename(&moved, &original)?;
        assert_eq!(
            loops.moment(|r| loops.retry_at(r, &name, &state, now))?,
            None
        );
        assert_eq!(loops.pass(&name, retry)?.woke, None);
        loops.run_now(&name, &Actor::run("another"))?;
        assert_eq!(loops.pass(&name, retry)?.woke, None);
        loops.run_now(&name, &kam())?;
        assert!(loops.pass(&name, retry)?.woke.is_some());
        Ok(())
    }

    #[test]
    fn an_unclaimed_manual_request_respects_backoff() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let loops = counter_loops(root)?;
        let name = LoopName::new("acme")?;
        let now = crate::now();
        loops.start(&name, &kam(), now)?;
        loops.run_now(&name, &kam())?;
        std::fs::rename(root.join("skills/counter"), root.join("unavailable"))?;
        let first = loops.pass(&name, now)?;
        assert!(first.couldnt.is_some(), "{first:?}");
        let state = loops.state_now(&name)?;
        let retry = state.admission().ok_or("no retry deadline")?.retry_at;
        assert!(retry > now);
        let loops = Loops::open(
            loops.env.clone(),
            root,
            runx_runtime::LocalOrchestrator::with_effects(
                runx_runtime::RuntimeEffectRegistry::local()?,
            ),
        )?;
        assert_eq!(
            loops.moment(|r| loops.next(r, &name, &state, now))?,
            Some(retry)
        );
        assert_eq!(
            loops.moment(|r| loops.retry_at(r, &name, &state, now))?,
            Some(retry)
        );
        let file = root.join("loops/acme.yaml");
        let original = std::fs::read(&file)?;
        std::fs::write(&file, "invalid: [")?;
        assert!(loops.pass(&name, now)?.couldnt.is_some());
        let invalid = loops.state_now(&name)?;
        assert!(invalid.invalid_file);
        assert!(
            loops
                .moment(|read| loops.retry_at(read, &name, &invalid, now))?
                .is_none()
        );
        assert!(
            loops
                .moment(|read| loops.next(read, &name, &invalid, now))?
                .is_none()
        );
        std::fs::write(&file, original)?;
        let second = loops.pass(&name, now)?;
        let again = loops.state_now(&name)?;
        assert_eq!(again.admission(), state.admission());
        assert_eq!(
            again.couldnts, state.couldnts,
            "The same request made two attempts at the same instant. Retry was due {retry}. {second:?}"
        );
        loops.run_now(&name, &kam())?;
        assert_eq!(
            loops.moment(|r| loops.retry_at(r, &name, &again, now))?,
            None
        );
        assert!(loops.pass(&name, now)?.couldnt.is_some());
        let next = loops.state_now(&name)?;
        assert_eq!(next.couldnts, state.couldnts + 1);
        let due = next.admission().ok_or("missing second deadline")?.retry_at;
        assert!(due >= retry);
        std::fs::rename(root.join("unavailable"), root.join("skills/counter"))?;
        assert!(loops.pass(&name, now)?.woke.is_none());
        assert!(loops.pass(&name, due)?.woke.is_some());
        Ok(())
    }

    #[test]
    fn a_record_that_moves_before_a_wake_claim_does_not_fail_the_loop()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let loops = counter_loops(root)?;
        let name = LoopName::new("acme")?;
        let now = Utc::now();
        loops.start(&name, &kam(), now)?;
        loops.run_now(&name, &kam())?;
        let mut state = loops.state_now(&name)?;
        let file = state.active_file().ok_or("no active file")??;
        // The person stops it after the wake read the record, before its
        // claim commits. The stale claim commits nothing and fails nothing:
        // the wake is decided again on the record the stop left, where the
        // person's run now still wakes it, as it wakes a stopped loop.
        let stopped = loops.stop(&name, &kam(), "wait", now)?;
        assert_eq!(
            stopped.status,
            Status::Stopped {
                why: "wait".to_owned(),
                by: kam(),
            },
            "the stop records who stopped it"
        );
        let mut passed = Passed::default();
        loops.wake(&name, &mut state, &file, now, &mut passed)?;
        assert!(passed.woke.is_some(), "{passed:?}");
        assert_eq!(passed.couldnt, None);
        assert_eq!(state.couldnt, None);
        assert_eq!(state.failures, 0);
        assert_eq!(state.position, 1);
        assert_eq!(state.status, stopped.status, "the loop stays as it was");
        assert_eq!(
            state,
            loops.state_now(&name)?,
            "what the wake folded is what a read folds"
        );
        Ok(())
    }

    /// A writer another writer's commit overtook decides again on the record
    /// that commit left, and lands: nothing is refused for it. What it folds
    /// is what a read of the record folds.
    #[test]
    fn a_decision_another_commit_overtakes_is_decided_again()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let loops = counter_loops(temp.path())?;
        let name = LoopName::new("acme")?;
        let now = Utc::now();
        loops.start(&name, &kam(), now)?;
        let token = |name: &str| RecordEvent::Token {
            name: name.to_owned(),
            digest: format!("sha256:{name}"),
            at: stamp(now),
        };
        let mut state = loops.state_now(&name)?;
        let read = state.version;
        let mut decided = Vec::new();
        let (answer, _) = loops.decide(&name, &mut state, |state| {
            decided.push(state.version);
            // Another writer commits between the first decision and its
            // commit.
            if decided.len() == 1 {
                loops.note(&name, vec![token("first")])?;
            }
            Ok(Decision::commit(vec![token("second")], state.version))
        })?;
        assert_eq!(decided, [read, read + 1], "decided again on what moved it");
        assert_eq!(answer, read + 1);
        assert_eq!(state.version, read + 2);
        assert_eq!(state, loops.state_now(&name)?);
        assert!(state.tokens.contains_key("first") && state.tokens.contains_key("second"));
        Ok(())
    }

    /// A loop the person stops after its pass read it puts no clock time in
    /// its inbox: the fire the stop overtook decides again on the stopped
    /// record.
    #[test]
    fn a_loop_stopped_after_its_pass_read_it_fires_no_clock_time()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let loops = counter_loops(root)?;
        std::fs::write(
            root.join("loops/acme.yaml"),
            "calls: ./skills/counter#tick\nbrief: Digest a value.\non: [{every: 1h}]\n",
        )?;
        let name = LoopName::new("acme")?;
        let began = Utc::now() - chrono::Duration::hours(3);
        loops.start(&name, &kam(), began)?;
        let mut state = loops.state_now(&name)?;
        let file = state.active_file().ok_or("no active file")??;
        // Its clock counts from its first fire.
        loops.fire(&name, &mut state, &file, began)?;
        let fired = loops.inbox_version(loops.store(), &name)?;
        loops.stop(&name, &kam(), "wait", Utc::now())?;
        loops.fire(&name, &mut state, &file, Utc::now())?;
        assert_eq!(loops.inbox_version(loops.store(), &name)?, fired);
        assert_eq!(state, loops.state_now(&name)?);
        Ok(())
    }

    /// A start whose claim landed is the one that started, however the
    /// record moved after: one whose run settled before its start read the
    /// record isn't taken as overtaken, and nothing starts again.
    #[test]
    fn a_claim_that_landed_stands_though_its_run_settled_since()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let loops = counter_loops(temp.path())?;
        let name = LoopName::new("acme")?;
        let now = Utc::now();
        loops.start(&name, &kam(), now)?;
        let state = loops.state_now(&name)?;
        let read = state.version;
        loops.note(
            &name,
            vec![RecordEvent::Ran {
                run: "run_a".to_owned(),
                method: "tick".to_owned(),
                by: kam(),
                revision: state.active.clone().ok_or("no revision")?,
                reserved_micro_usd: 0,
                day: "2026-11-29".to_owned(),
                at: stamp(now),
                goal: None,
            }],
        )?;
        let settled = loops.note(
            &name,
            vec![RecordEvent::Settled {
                run: "run_a".to_owned(),
                ending: Ending::Failed {
                    outcome: "failed".to_owned(),
                    why: None,
                },
                through: None,
                changed: false,
                spent_micro_usd: 0,
                retry_at: None,
                at: stamp(now),
            }],
        )?;
        assert!(settled.people.is_empty(), "its run is settled");
        let ran = |run: &'static str| move |fact: &RecordEvent| matches!(fact, RecordEvent::Ran { run: ran, .. } if ran == run);
        let failed = || Err::<(), _>("its drive failed".to_owned());
        let (landed, _) = loops.claim(&name, read, failed(), ran("run_a"))?;
        assert!(matches!(landed, Claim::Landed(Err(_))));
        let (other, _) = loops.claim(&name, read, failed(), ran("run_b"))?;
        assert!(matches!(other, Claim::Overtaken));
        Ok(())
    }

    /// An inbox event whose identity is there already leaves the facts
    /// committed with it to land alone, as a clock's frontier moves though
    /// its time is in the inbox.
    #[test]
    fn the_facts_beside_an_event_there_already_land_alone() -> Result<(), Box<dyn std::error::Error>>
    {
        let temp = tempfile::tempdir()?;
        let loops = counter_loops(temp.path())?;
        let name = LoopName::new("acme")?;
        let now = Utc::now();
        loops.start(&name, &kam(), now)?;
        let event = InboxEvent::Manual {
            identity: "manual/once".to_owned(),
            by: kam(),
        };
        loops.put(&name, &event)?;
        let mut state = loops.state_now(&name)?;
        let ((), committed) = loops.decide(&name, &mut state, |_| {
            Ok(Decision::Commit {
                acceptance: None,
                record: vec![RecordEvent::Token {
                    name: "beside".to_owned(),
                    digest: "sha256:beside".to_owned(),
                    at: stamp(now),
                }],
                inbox: Some(Box::new((name.clone(), event.clone()))),
                answer: (),
            })
        })?;
        assert_eq!(committed, crate::store::Committed::Duplicate);
        assert!(state.tokens.contains_key("beside"));
        assert_eq!(state, loops.state_now(&name)?);
        Ok(())
    }
    #[test]
    fn conversation_keeps_costs_and_retries_with_their_batches()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let name = LoopName::new("acme")?;
        let loops = counter_loops(temp.path())?.conversing(name.clone());
        let now = crate::now();
        let file = LoopFile::parse(
            b"calls: ./skills/counter#tick\nbrief: Digest a value.\npolicy: {spend: {per_day_usd: 1}}\n",
        )?;
        let (day, _, end) = file.day_zone().day_bounds(now)?;
        let mut state = LoopState::default();
        let claim = |run: &str, index: u64| RecordEvent::Woke {
            run: run.to_owned(),
            from: index,
            through: index,
            revision: "v".to_owned(),
            reserved_micro_usd: 500_000,
            day: day.clone(),
            at: stamp(now),
        };
        let finish = |run: &str, through: Option<u64>| RecordEvent::Settled {
            run: run.to_owned(),
            through,
            changed: false,
            spent_micro_usd: 100_000,
            at: stamp(now),
            ending: if through.is_some() {
                Ending::Answered {
                    outcome: "ok".into(),
                }
            } else {
                Ending::Failed {
                    outcome: "failed".into(),
                    why: None,
                }
            },
            retry_at: None,
        };
        state.apply(1, &claim("first", 1));
        let mut outage = state.clone();
        let mut unavailable = finish("first", None);
        if let RecordEvent::Settled { ending, .. } = &mut unavailable {
            *ending = Ending::Unavailable {
                outcome: "unavailable".into(),
                why: Some("model offline".into()),
                model: Some("test".into()),
            };
        }
        outage.apply(2, &unavailable);
        assert!(outage.outage.is_some());
        outage.apply(3, &claim("retry", 1));
        outage.apply(4, &finish("retry", None));
        assert!(outage.outage.is_none());
        assert_eq!(outage.outages, 0);
        assert_eq!(outage.failures, 1);
        outage.apply(5, &claim("again", 1));
        outage.apply(6, &finish("again", None));
        assert_eq!(outage.failures, 2);
        let later = stamp(now + chrono::Duration::seconds(2));
        if let RecordEvent::Settled { at, .. } = &mut unavailable {
            at.clone_from(&later);
        }
        outage.apply(7, &claim("first", 1));
        outage.apply(8, &unavailable);
        assert_eq!((outage.failures, outage.outages), (0, 1));
        assert_eq!(outage.troubled_since, Some(later));

        let mut failed = state.clone();
        let retry = now + chrono::Duration::seconds(30);
        let mut serial = state.clone();
        serial.status = Status::Running;
        let mut first_failure = finish("first", None);
        if let RecordEvent::Settled { retry_at, .. } = &mut first_failure {
            *retry_at = Some(stamp(retry));
        }
        serial.apply(2, &first_failure);
        loops.start(&name, &kam(), now)?;
        loops.message(&name, &kam(), "one")?;
        loops.message(&name, &kam(), "two")?;
        let pending = loops.moment(|read| loops.pending_batch(read, &name, &serial, &file))?;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].0, 1);
        assert_eq!(
            loops
                .retry_deadline(&name, &serial, &file, &pending, now)?
                .map(stamp),
            Some(stamp(retry))
        );
        assert_eq!(
            serial.next_batch().map(|b| b.wake.run.as_str()),
            Some("first")
        );
        serial.apply(
            3,
            &RecordEvent::Started {
                revision: "v".into(),
                at: stamp(now),
                by: kam(),
            },
        );
        assert_eq!(serial.retry_at.map(stamp), Some(stamp(retry)));
        let mut paused = serial.clone();
        paused.apply(
            4,
            &RecordEvent::Paused {
                run: Some("first".into()),
                asks: None,
                why: "decide".into(),
                at: stamp(now),
            },
        );
        assert_eq!(
            loops.moment(|read| loops.retry_at(read, &name, &paused, now))?,
            None
        );
        serial.apply(4, &claim("replacement", 1));
        assert!(serial.next_batch().is_none());
        for newer_first in [false, true] {
            let mut overlap = serial.clone();
            overlap.apply(5, &claim("newer", 2));
            let parked = overlap
                .parked
                .get("replacement")
                .ok_or("retry not parked")?;
            assert_eq!(overlap.attempts(parked), (1, 0));
            let a = finish("replacement", None);
            let b = finish("newer", Some(2));
            let (one, two) = if newer_first { (&b, &a) } else { (&a, &b) };
            overlap.apply(6, one);
            overlap.apply(7, two);
            let batch = overlap.next_batch().ok_or("lost range")?;
            assert_eq!(batch.failures, 2);
            assert_eq!(batch.since, stamp(now));
            assert_eq!(overlap.answered_through(), 0);
        }
        serial.apply(5, &finish("replacement", None));
        assert_eq!(
            serial.next_batch().map(|b| b.wake.run.as_str()),
            Some("replacement")
        );
        failed.apply(
            2,
            &RecordEvent::Couldnt {
                through: Some(2),
                check: false,
                why: "not ready".into(),
                retry_at: stamp(retry),
                file: false,
                at: stamp(now),
            },
        );
        let mut both = failed.clone();
        let mut old_failure = finish("first", None);
        let later = now + chrono::Duration::hours(1);
        if let RecordEvent::Settled { retry_at, .. } = &mut old_failure {
            *retry_at = Some(stamp(later));
        }
        both.apply(3, &old_failure);
        let event = InboxEvent::Manual {
            identity: "manual/second".into(),
            by: kam(),
        };
        assert_eq!(
            loops
                .retry_deadline(&name, &both, &file, &[(2, event.clone())], now)?
                .map(stamp),
            Some(stamp(retry))
        );
        assert_eq!(
            loops
                .retry_deadline(&name, &both, &file, &[(1, event)], now)?
                .map(stamp),
            Some(stamp(later))
        );
        let mut declined = failed.clone();
        let mut event = finish("first", None);
        if let RecordEvent::Settled { through, .. } = &mut event {
            *through = Some(1);
        }
        declined.apply(3, &event);
        assert_eq!(declined.position, 1);
        assert_eq!(declined.serial_retry_through(), None);
        assert_eq!(
            declined.admission().map(|delay| stamp(delay.retry_at)),
            Some(stamp(retry))
        );
        failed.apply(3, &finish("first", Some(1)));
        assert_eq!(
            loops
                .admission_delay(&name, &failed, &file, &[], now)?
                .map(stamp),
            Some(stamp(retry))
        );
        state.apply(2, &claim("second", 2));
        assert_eq!(
            loops.admission_delay(&name, &state, &file, &[], now)?,
            Some(end)
        );
        assert_eq!(loops.admission_delay(&name, &state, &file, &[], end)?, None);
        state.apply(3, &finish("second", Some(2)));
        assert_eq!(loops.admission_delay(&name, &state, &file, &[], now)?, None);
        assert_eq!(state.left_today(1_000_000, &day), 400_000);
        state.apply(4, &finish("first", None));
        assert_eq!(state.left_today(1_000_000, &day), 800_000);
        assert_eq!(state.position, 2);
        assert!(state.parked.is_empty());
        assert_eq!(state.failures, 1);
        assert_eq!(state.answered_through(), 0);
        assert_eq!(state.serial_retry_through(), None);
        Ok(())
    }

    #[test]
    fn a_broken_message_reference_is_delayed_after_reopening()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let name = LoopName::new("acme")?;
        let loops = counter_loops(temp.path())?
            .conversing(name.clone())
            .identified("ws_fixture".to_owned());
        let profile = temp.path().join("skills/counter/run.yaml");
        let original = std::fs::read_to_string(&profile)?;
        std::fs::write(
            &profile,
            original.replace("  tick:", "  tick:\n    answers: messages"),
        )?;
        let now = crate::now();
        loops.start(&name, &kam(), now)?;
        loops.message_about_run(&name, &kam(), "show its result", "bad#run")?;
        let mut next = None;
        let first = loops.pass_with_deadline(&name, now, &mut next)?;
        assert!(first.couldnt.is_some() && first.woke.is_none(), "{first:?}");
        let at = next.ok_or("missing retry")?;
        assert!(at > now);
        drop(loops);
        let loops = counter_loops(temp.path())?
            .conversing(name.clone())
            .identified("ws_fixture".to_owned());
        std::fs::write(
            &profile,
            original.replace("  tick:", "  tick:\n    answers: messages"),
        )?;
        let again = loops.pass_with_deadline(&name, now, &mut next)?;
        assert!(again.woke.is_none());
        assert_eq!(next, Some(at));
        Ok(())
    }

    #[test]
    fn an_unreadable_wake_holds_followups_without_hiding_the_end()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let name = LoopName::new("acme")?;
        let loops = counter_loops(temp.path())?.conversing(name.clone());
        let source = temp.path().join("loops/acme.yaml");
        let now = crate::now();
        let end = now + chrono::Duration::seconds(12);
        std::fs::write(
            &source,
            format!(
                "{}ends: {}\n",
                std::fs::read_to_string(&source)?,
                stamp(end)
            ),
        )?;
        let revision = loops
            .start(&name, &kam(), now)?
            .active
            .ok_or("no revision")?;
        loops.message(&name, &kam(), "first")?;
        loops.message(&name, &kam(), "second")?;
        loops.note(
            &name,
            vec![RecordEvent::Woke {
                run: "bad#run".to_owned(),
                from: 1,
                through: 1,
                revision,
                reserved_micro_usd: 0,
                day: "today".into(),
                at: stamp(now),
            }],
        )?;
        let mut next = None;
        assert!(loops.pass_with_deadline(&name, now, &mut next).is_err());
        assert_eq!(next.map(stamp), Some(stamp(end)));
        assert_eq!(loops.state_now(&name)?.live.ok_or("lost wake")?.through, 1);
        Ok(())
    }

    #[test]
    fn a_missing_person_run_does_not_strand_an_independent_wake()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let name = LoopName::new("acme")?;
        let loops = counter_loops(temp.path())?;
        let profile = temp.path().join("skills/counter/run.yaml");
        let written = std::fs::read_to_string(&profile)?;
        std::fs::write(
            &profile,
            format!(
                "{written}  review:\n    launches: [loop_action]\n    effects: none\n    steps:\n      - id: value\n        tool: data.digest\n        inputs: {{value: reviewed}}\n"
            ),
        )?;
        let now = crate::now();
        let end = now + chrono::Duration::seconds(45);
        let source = temp.path().join("loops/acme.yaml");
        std::fs::write(
            &source,
            format!(
                "{}ends: {}\n",
                std::fs::read_to_string(&source)?,
                stamp(end)
            ),
        )?;
        let revision = loops
            .start(&name, &kam(), now)?
            .active
            .ok_or("no revision")?;
        loops.note(
            &name,
            vec![RecordEvent::Ran {
                run: "missing-run".into(),
                method: "other".into(),
                by: kam(),
                revision,
                reserved_micro_usd: 2,
                day: "today".into(),
                at: stamp(now),
                goal: None,
            }],
        )?;
        loops.person_run(&name, "review", Map::new(), &kam(), now)?;
        assert!(!loops.state_now(&name)?.people.contains_key("review"));
        let loops = loops.conversing(name.clone());
        let written = std::fs::read_to_string(&profile)?;
        std::fs::write(
            &profile,
            written.replace("  tick:", "  tick:\n    answers: messages"),
        )?;
        loops.message(&name, &kam(), "count")?;
        for _ in 0..2 {
            let mut next = None;
            let error = loops
                .pass_with_deadline(&name, now, &mut next)
                .err()
                .ok_or("expected missing run")?;
            assert_eq!(next.map(stamp), Some(stamp(end)));
            assert!(error.to_string().contains("missing-run"), "{error}");
            let state = loops.state_now(&name)?;
            assert_eq!(state.answered_through(), 1);
            assert_eq!(state.reservations.len(), 1);
            assert!(state.reservations.contains_key("missing-run"));
            let host = crate::Host {
                status: runx_contracts::views::HostStatus {
                    on: true,
                    status: "on".into(),
                },
                troubles: Vec::new(),
            };
            let day = crate::Range {
                from: now - chrono::Duration::hours(1),
                until: now + chrono::Duration::hours(1),
            };
            let today = loops
                .moment(|read| crate::today_part(&loops, read, "test", &host, day, None, now))?;
            assert!(today.waiting.is_empty());
        }
        Ok(())
    }

    #[test]
    fn no_retry_is_promised_beyond_the_conversations_end() -> Result<(), Box<dyn std::error::Error>>
    {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let name = LoopName::new("acme")?;
        let loops = counter_loops(root)?.conversing(name.clone());
        let now = crate::now();
        let path = root.join("loops/acme.yaml");
        let body = std::fs::read_to_string(&path)?;
        let end = now + chrono::Duration::seconds(20);
        std::fs::write(&path, format!("{body}ends: {}\n", stamp(end)))?;
        let revision = loops.start(&name, &kam(), now)?.active.ok_or("revision")?;
        loops.message(&name, &kam(), "first")?;
        let retry = now + chrono::Duration::minutes(1);
        loops.note(
            &name,
            vec![
                RecordEvent::Woke {
                    run: "first".into(),
                    from: 1,
                    through: 1,
                    revision,
                    reserved_micro_usd: 0,
                    day: "today".into(),
                    at: stamp(now),
                },
                RecordEvent::Settled {
                    run: "first".into(),
                    through: None,
                    changed: false,
                    spent_micro_usd: 0,
                    at: stamp(now),
                    retry_at: Some(stamp(retry)),
                    ending: Ending::Failed {
                        outcome: "failed".into(),
                        why: None,
                    },
                },
            ],
        )?;
        loops.message(&name, &kam(), "later")?;
        for at in [now, end] {
            assert!(loops.pass(&name, at)?.woke.is_none());
            let state = loops.state_now(&name)?;
            assert_eq!(state.retry_at.map(stamp), Some(stamp(retry)));
            assert_eq!(
                loops.moment(|read| loops.retry_at(read, &name, &state, at))?,
                None
            );
        }
        Ok(())
    }

    #[test]
    fn narrowing_a_retry_does_not_make_its_remainder_a_new_request()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let name = LoopName::new("acme")?;
        let now = crate::now();
        let loops = counter_loops(temp.path())?;
        let revision = loops.start(&name, &kam(), now)?.active.ok_or("revision")?;
        loops.run_now(&name, &kam())?;
        loops.run_now(&name, &kam())?;
        let woke = |run: &str, through| RecordEvent::Woke {
            run: run.into(),
            from: 1,
            through,
            revision: revision.clone(),
            reserved_micro_usd: 0,
            day: "today".into(),
            at: stamp(now),
        };
        loops.note(
            &name,
            vec![
                woke("original", 2),
                RecordEvent::Settled {
                    run: "original".into(),
                    through: None,
                    changed: false,
                    spent_micro_usd: 0,
                    at: stamp(now),
                    retry_at: Some(stamp(now)),
                    ending: Ending::Failed {
                        outcome: "failed".into(),
                        why: None,
                    },
                },
                RecordEvent::Couldnt {
                    through: Some(1),
                    check: false,
                    file: false,
                    why: "narrowed retry refused before claim".into(),
                    at: stamp(now),
                    retry_at: stamp(now + chrono::Duration::seconds(60)),
                },
            ],
        )?;
        assert!(loops.pass(&name, now)?.woke.is_none());
        loops.note(
            &name,
            vec![
                woke("short", 1),
                RecordEvent::Settled {
                    run: "short".into(),
                    through: None,
                    changed: false,
                    spent_micro_usd: 0,
                    at: stamp(now),
                    retry_at: Some(stamp(now + chrono::Duration::seconds(60))),
                    ending: Ending::Failed {
                        outcome: "failed".into(),
                        why: None,
                    },
                },
            ],
        )?;
        // The policy can now cover both halves. Neither is new work.
        assert!(loops.pass(&name, now)?.woke.is_none());
        loops.note(
            &name,
            vec![
                woke("again", 1),
                RecordEvent::Settled {
                    run: "again".into(),
                    through: Some(1),
                    changed: false,
                    spent_micro_usd: 0,
                    at: stamp(now),
                    retry_at: None,
                    ending: Ending::Answered {
                        outcome: "answered".into(),
                    },
                },
            ],
        )?;
        loops.stop(&name, &kam(), "stop", now)?;
        drop(loops);
        let loops = counter_loops(temp.path())?;
        let state = loops.state_now(&name)?;
        let rest = state.next_batch().ok_or("lost failed second request")?;
        assert_eq!(
            (rest.wake.from, rest.wake.through, rest.failures),
            (2, 2, 1)
        );
        assert!(loops.pass(&name, now)?.woke.is_none());
        Ok(())
    }

    #[test]
    fn a_stopped_legacy_failure_requires_a_decision_on_start()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let name = LoopName::new("acme")?;
        let loops = counter_loops(temp.path())?;
        let now = crate::now();
        let revision = loops.start(&name, &kam(), now)?.active.ok_or("revision")?;
        loops.run_now(&name, &kam())?;
        loops.note(
            &name,
            vec![RecordEvent::Woke {
                run: "old".into(),
                from: 1,
                through: 1,
                revision,
                reserved_micro_usd: 0,
                day: "today".into(),
                at: stamp(now),
            }],
        )?;
        loops.stop(&name, &kam(), "stopping", now)?;
        loops.note(
            &name,
            vec![RecordEvent::Settled {
                run: "old".into(),
                through: None,
                changed: true,
                spent_micro_usd: 0,
                at: stamp(now),
                retry_at: None,
                ending: Ending::FailedAfterChange {
                    outcome: "failed".into(),
                    why: None,
                    changed: 1,
                },
            }],
        )?;
        drop(loops);
        let loops = counter_loops(temp.path())?;
        assert!(matches!(
            loops.state_now(&name)?.status,
            Status::Stopped { .. }
        ));
        assert!(matches!(
            loops.start(&name, &kam(), now)?.status,
            Status::Paused { .. }
        ));
        loops.note(
            &name,
            vec![
                RecordEvent::Skipped {
                    through: 1,
                    by: Actor::run("other"),
                    at: stamp(now),
                },
                RecordEvent::Resumed {
                    by: Actor::run("other"),
                    batch: None,
                    at: stamp(now),
                },
            ],
        )?;
        assert!(loops.state_now(&name)?.decision().is_some());
        assert!(loops.pass(&name, now)?.woke.is_none());
        // Before retries named a batch, declining Done appended
        // Answered and Resumed in the same commit.
        loops.note(
            &name,
            vec![
                RecordEvent::Answered {
                    id: "done".into(),
                    accepted: false,
                    by: kam(),
                    words: None,
                    changes: false,
                    writes: None,
                    at: stamp(now),
                },
                RecordEvent::Resumed {
                    by: kam(),
                    batch: None,
                    at: stamp(now),
                },
            ],
        )?;
        assert!(loops.state_now(&name)?.decision().is_some());
        assert!(loops.pass(&name, now)?.woke.is_none());
        let revision = loops.state_now(&name)?.active.ok_or("revision")?;
        loops.run_now(&name, &kam())?;
        loops.note(
            &name,
            vec![
                RecordEvent::Woke {
                    run: "later".into(),
                    from: 2,
                    through: 2,
                    revision,
                    reserved_micro_usd: 0,
                    day: "today".into(),
                    at: stamp(now),
                },
                RecordEvent::Settled {
                    run: "later".into(),
                    through: Some(2),
                    changed: false,
                    spent_micro_usd: 0,
                    at: stamp(now),
                    retry_at: None,
                    ending: Ending::Answered {
                        outcome: "answered".into(),
                    },
                },
            ],
        )?;
        assert_eq!(loops.state_now(&name)?.position, 2);
        loops.retry(&name, &kam(), now)?;
        assert!(loops.pass(&name, now)?.woke.is_some());
        Ok(())
    }

    #[test]
    fn retry_and_skip_only_address_the_selected_message_after_reopen()
    -> Result<(), Box<dyn std::error::Error>> {
        for (first_done, both_fail) in [(false, false), (false, true), (true, false)] {
            let temp = tempfile::tempdir()?;
            let name = LoopName::new("acme")?;
            let reopen = || counter_loops(temp.path()).map(|loops| loops.conversing(name.clone()));
            let loops = reopen()?;
            let now = crate::now();
            let revision = loops
                .start(&name, &kam(), now)?
                .active
                .ok_or("no revision")?;
            loops.message(&name, &kam(), "first")?;
            loops.message(&name, &kam(), "second")?;
            let claim = |id: &str, at| RecordEvent::Woke {
                run: id.to_owned(),
                from: at,
                through: at,
                revision: revision.clone(),
                reserved_micro_usd: 0,
                day: "today".into(),
                at: stamp(now),
            };
            let result = |id: &str, through: Option<u64>| RecordEvent::Settled {
                run: id.to_owned(),
                through,
                changed: through.is_none(),
                spent_micro_usd: 0,
                at: stamp(now),
                retry_at: None,
                ending: if through.is_some() {
                    Ending::Answered {
                        outcome: "ok".into(),
                    }
                } else {
                    Ending::FailedAfterChange {
                        outcome: "failed".into(),
                        why: None,
                        changed: 1,
                    }
                },
            };
            let pause = |id: &str| RecordEvent::Paused {
                run: Some(id.into()),
                why: format!("failed after a change in {id}"),
                asks: None,
                at: stamp(now),
            };
            let mut facts = vec![claim("a", 1), claim("b", 2)];
            if first_done {
                facts.push(result("a", Some(1)));
                loops.note(&name, facts)?;
                loops.stop(&name, &kam(), "hold", now)?;
                loops.note(&name, vec![result("b", None), pause("b")])?;
                assert!(matches!(
                    loops.state_now(&name)?.status,
                    Status::Stopped { .. }
                ));
                loops.start(&name, &kam(), now)?;
            } else {
                facts.push(result("b", (!both_fail).then_some(2)));
                if both_fail {
                    facts.push(pause("b"));
                }
                facts.extend([result("a", None), pause("a")]);
                loops.note(&name, facts)?;
            }
            drop(loops);

            let loops = reopen()?;
            loops.message(&name, &kam(), "third")?;
            let deadline = stamp(now + chrono::Duration::minutes(1));
            loops.note(
                &name,
                vec![RecordEvent::Couldnt {
                    through: Some(3),
                    check: false,
                    file: false,
                    why: "third attempt refused".into(),
                    at: stamp(now),
                    retry_at: deadline.clone(),
                }],
            )?;
            let blocked = loops.pass(&name, now)?;
            assert!(blocked.woke.is_none());
            let state = loops.state_now(&name)?;
            assert_eq!(state.answered_through(), u64::from(first_done));
            assert_eq!(state.failures, 1);
            assert_eq!(state.couldnts, 0);
            assert!(state.admission_for(3).is_some());
            assert_eq!(
                state.decision().ok_or("first pause")?.wake.run,
                if first_done { "b" } else { "a" }
            );
            assert!(loops.retry(&name, &Actor::run("other"), now).is_err());
            assert!(loops.skip(&name, &Actor::run("other"), now).is_err());
            if both_fail {
                let state = loops.skip(&name, &kam(), now)?;
                assert_eq!(state.answered_through(), 1);
                assert_eq!(state.decision().ok_or("second pause")?.wake.run, "b");
                assert!(loops.pass(&name, now)?.woke.is_none());
            }
            let mut dones = Vec::new();
            for id in ["first question", "other question"] {
                dones.push(RecordEvent::Proposed {
                    run: "a".into(),
                    revision: revision.clone(),
                    id: id.into(),
                    proposal: crate::Proposal::Done { why: id.into() },
                    refused: None,
                    at: stamp(now),
                });
            }
            loops.note(&name, dones)?;
            loops.retry(&name, &kam(), now)?;
            for id in ["first question", "other question"] {
                assert_eq!(
                    loops.state_now(&name)?.asks().map(|p| p.id.clone()),
                    Some(id.to_owned())
                );
                loops.decline(&name, id, &kam(), None, now)?;
                assert!(loops.state_now(&name)?.admission_for(3).is_some());
            }
            drop(loops);

            let loops = reopen()?;
            let state = loops.state_now(&name)?;
            let file = state.active_file().ok_or("no file")??;
            let batch = loops.moment(|read| loops.pending_batch(read, &name, &state, &file))?;
            assert_eq!(
                batch.iter().map(|(v, _)| *v).collect::<Vec<_>>(),
                vec![if first_done || both_fail { 2 } else { 1 }]
            );
            assert!(loops.pass(&name, now)?.woke.is_some());
            let after = loops.state_now(&name)?;
            assert_eq!(after.answered_through(), 2);
            assert!(after.batches.is_empty());
            assert_eq!(after.couldnts, 1);
            assert_eq!(
                after.admission().map(|delay| stamp(delay.retry_at)),
                Some(deadline)
            );
            assert!(loops.pass(&name, now)?.woke.is_none());
            assert!(
                loops
                    .pass(&name, now + chrono::Duration::minutes(1))?
                    .woke
                    .is_some()
            );
            assert_eq!(loops.state_now(&name)?.answered_through(), 3);
        }
        Ok(())
    }
}
