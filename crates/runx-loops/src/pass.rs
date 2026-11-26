//! One pass over a loop (§5 to §7): its file's revision taken in, its live
//! runs judged and settled, its due times put in its inbox, and, when it's
//! running with nothing live and events waiting, a wake claimed and run.
//! Every step commits at the record's version it read.

use runx_contracts::Actor;
use std::path::PathBuf;

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use runx_contracts::{JsonValue, ResolutionRequest, RunOutcome, RunState};
use runx_runtime::orchestrator::{DrivePolicy, ResumeRequest, RunResult, SkillRunRequest};
use runx_runtime::registry::resolve::resolve_skill_path;
use runx_runtime::{HostEvents, HostName, RunAuthority, StreamScope};
use serde_json::{Map, Value, json};

use crate::clock;
use crate::file::{Calls, Late, LoopFile, LoopName, digest};
use crate::records::{Ending, InboxEvent, RecordEvent};
use crate::state::{LoopState, Status};
use crate::store::Committed;
use crate::{LoopError, Loops, context};

/// What an open run that holds a loop's events waits on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Waiting {
    /// A person's answer: an approval, a question, a purchase.
    Person,
    /// A time runx keeps: a script's wait or a bounded retry.
    Until(DateTime<Utc>),
    /// A model's turn, the loop's own to drive on a zero-price model: one a
    /// person's answer handed back, since the resume a person makes doesn't
    /// drive the loop's model. On any other model it waits on the person.
    Turn,
    /// An effect whose end is unknown, until custody settles it.
    Reconciling,
    /// The person answered: their answer waits in the run's inbox for a
    /// driver, which the pass is when nobody else drives it.
    Answered,
    /// An earlier runx started it with an act under way, and it goes on only
    /// under that runx: nothing drives it, and only the person's close ends
    /// it.
    Stranded,
    /// Its driver is working it.
    Driving,
    /// No driver, and it never suspended: its process died mid-run.
    Orphaned,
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
    pub waiting: Option<Waiting>,
    /// The earliest time something is next due: a clock time, a proposed
    /// wake, a retry, or the time a live run waits for.
    pub next: Option<DateTime<Utc>>,
    /// The times the person's runs and a check wait for, which the pass's
    /// next wake counts.
    pub(crate) people_until: Option<DateTime<Utc>>,
}

/// Whether a named action admitted new work or opened its matching live run.
#[derive(Debug, PartialEq, Eq)]
pub enum PersonRunStart {
    Started(String),
    Opened(String),
}

/// How a run's end was judged.
pub(crate) enum Judged {
    Open(Waiting),
    Ended {
        ending: Ending,
        result: Value,
        spent: u64,
        /// It failed after the person declined something in it: its retry
        /// would only ask them again for what they refused.
        refused_by_person: bool,
    },
}

/// A loop's run as runx starts it: its skill, owner and method.
pub(crate) struct Bound {
    pub(crate) skill_path: PathBuf,
    pub(crate) owner: String,
    pub(crate) method: String,
}

/// The model run `run`'s last model call was to, as it recorded it.
fn last_called(
    env: &std::collections::BTreeMap<String, String>,
    cwd: &std::path::Path,
    run: &str,
) -> Option<String> {
    runx_runtime::run_record::run_view(env, cwd, run)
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

fn since(began: std::time::Instant) -> chrono::Duration {
    chrono::Duration::from_std(began.elapsed()).unwrap_or(chrono::Duration::zero())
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

/// A wake the person asked for, as it waits in a loop's inbox: its place
/// there, and the record's version when it was put, after which the wake
/// that takes it is recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wake {
    position: u64,
    after: u64,
}

impl Loops {
    /// One pass over loop `name` at `now`.
    pub fn pass(&self, name: &LoopName, now: DateTime<Utc>) -> Result<Passed, LoopError> {
        let mut passed = Passed::default();
        // What an accepted proposal writes is on disk before the file is read.
        self.write_accepted(name, now)?;
        let valid = self.take_revision(name, now)?;
        let mut state = self.read(name)?;
        // A stopped or paused loop still settles what its runs finish with.
        self.settle_live(
            name,
            &mut state,
            (now, chrono::Duration::zero()),
            &mut passed,
        )?;
        self.settle_people(name, &mut state, now, &mut passed, true)?;
        self.settle_check(name, &mut state, now, &mut passed)?;
        // A file that doesn't validate starts nothing until it does: no wake
        // runs on the revision before it as if nothing were wrong.
        if !valid {
            passed.couldnt = state.couldnt.clone();
            return Ok(passed);
        }
        if let Some(file) = state.active_file().transpose()? {
            // A loop whose end came stops before anything else runs, a late
            // clock time among it (§20).
            let end = file.end()?;
            if let Some(end) = end
                && end <= now
                && matches!(state.status, Status::Running | Status::Paused { .. })
            {
                self.reach_end(name, &mut state, &file, end)?;
            }
            let running = state.status == Status::Running;
            let should_wake = running || self.person_waiting(name, &state)?;
            if running {
                self.fire(name, &mut state, &file, now)?;
            }
            // The person's "run now" or message wakes the loop whatever its
            // state: their explicit act. The loop stays as it was. A host
            // giving way claims no new wake, however long settling took.
            if state.live.is_none() && !self.giving_way() && should_wake {
                self.wake(name, &mut state, &file, now, &mut passed)?;
            }
            // Its goal is checked beside its wakes, and a miss's revision
            // started, while it runs.
            if running && !self.giving_way() {
                self.check_when_due(name, &mut state, &file, now, &mut passed)?;
                self.revise_when_owed(name, &mut state, &file, now)?;
            }
            if running {
                // Its host comes back for its goal's next check too, which
                // is no wake of the loop's.
                passed.next = match (
                    match passed.next {
                        Some(next) => Some(next),
                        None => self.next_due(name, &state, &file, now)?,
                    },
                    Self::check_due(&state, &file).map(|due| due.max(now)),
                ) {
                    (Some(wake), Some(check)) => Some(wake.min(check)),
                    (wake, check) => wake.or(check),
                };
            }
            // And for its end, paused or running.
            if let Some(end) = end
                && matches!(state.status, Status::Running | Status::Paused { .. })
            {
                passed.next = Some(passed.next.map_or(end, |next| next.min(end)));
            }
        }
        if let Some(Waiting::Until(at)) = passed.waiting {
            passed.next = Some(passed.next.map_or(at, |next| next.min(at)));
        }
        if let Some(at) = passed.people_until {
            passed.next = Some(passed.next.map_or(at, |next| next.min(at)));
        }
        Ok(passed)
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
        let ends = file
            .ends
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default();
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
        self.commit(
            name,
            state,
            &[RecordEvent::Stopped {
                by: Actor::Runx,
                why: format!("it reached its end, {ends}"),
                at: stamp(end),
                told: Some(format!("{name} reached its end, {ends}{standing}.")),
            }],
            None,
        )?;
        *state = self.read(name)?;
        Ok(())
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
        now: DateTime<Utc>,
    ) -> Result<bool, LoopError> {
        let Some(crate::Written {
            bytes,
            file: parsed,
        }) = self.written(name)?
        else {
            return Ok(true);
        };
        let state = self.read(name)?;
        let file_digest = digest(bytes.as_bytes());
        let valid = parsed.is_ok();
        if valid
            && !state.invalid_file
            && !state.removed
            && [state.active.as_deref(), state.pending.as_deref()]
                .contains(&Some(file_digest.as_str()))
        {
            return Ok(true);
        }
        let event = match parsed {
            Ok(_) => RecordEvent::Revision {
                digest: file_digest,
                bytes,
                at: stamp(now),
            },
            Err(error) => {
                let why = format!("its file doesn't validate: {error}");
                if state.couldnt.as_deref() == Some(why.as_str()) {
                    return Ok(false);
                }
                RecordEvent::Couldnt {
                    why,
                    at: stamp(now),
                    retry_at: stamp(now),
                    file: true,
                }
            }
        };
        self.commit(name, &state, &[event], None)?;
        Ok(valid)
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
        let revision = state.active.clone().unwrap_or_default();
        for trigger in file.on.iter().filter(|trigger| trigger.is_clock()) {
            let id = trigger.id();
            let Some(frontier) = state.frontiers.get(&id).cloned() else {
                // A trigger's times count from the revision that activated
                // it: none before now.
                self.commit(
                    name,
                    state,
                    &[RecordEvent::Frontier {
                        trigger: id,
                        revision: revision.clone(),
                        anchor: stamp(now),
                        covered_until: stamp(now),
                        skipped: 0,
                    }],
                    None,
                )?;
                *state = self.read(name)?;
                continue;
            };
            let Some(due) = clock::due(trigger, frontier.anchor, frontier.covered_until, now)
            else {
                continue;
            };
            let behind = now - due.latest;
            let late = due.count > 1 || behind > file.policy.grace.0;
            let skip = file.policy.late == Late::Skip && behind > file.policy.grace.0;
            let record = [RecordEvent::Frontier {
                trigger: id.clone(),
                revision: frontier.revision.clone(),
                anchor: stamp(frontier.anchor),
                covered_until: stamp(now),
                skipped: if skip { due.count } else { due.count - 1 },
            }];
            let inbox = if skip {
                None
            } else {
                Some(InboxEvent::Clock {
                    identity: format!(
                        "clock/{id}/{}",
                        due.latest.to_rfc3339_opts(SecondsFormat::Secs, true)
                    ),
                    due: stamp(due.latest),
                    late: late.then_some(due.count),
                    why: Some(trigger.to_string()),
                    away: late.then(|| self.away_over(due.latest)).flatten(),
                })
            };
            self.commit(name, state, &record, inbox.as_ref())?;
            *state = self.read(name)?;
        }
        let due_wakes = state
            .wakes
            .values()
            .filter(|wake| wake.at <= now)
            .cloned()
            .collect::<Vec<_>>();
        for wake in due_wakes {
            self.commit(
                name,
                state,
                &[RecordEvent::Fired {
                    identity: wake.identity.clone(),
                }],
                Some(&InboxEvent::Clock {
                    identity: wake.identity.clone(),
                    due: stamp(wake.at),
                    late: None,
                    why: Some(wake.why.clone()),
                    away: None,
                }),
            )?;
            *state = self.read(name)?;
        }
        Ok(())
    }

    /// The file loop `name`, at `state`, runs: its active revision's, else
    /// its file as written, refused in its own words when it doesn't
    /// validate; none when it has neither.
    pub fn file(&self, name: &LoopName, state: &LoopState) -> Result<Option<LoopFile>, LoopError> {
        if let Some(file) = state.active_file() {
            return file.map(Some);
        }
        self.written(name)?.map(|written| written.file).transpose()
    }

    /// When loop `name`, at `state`, is next due, when it runs: its next
    /// clock time, a proposed wake, or a retry of events waiting.
    pub fn next(
        &self,
        name: &LoopName,
        state: &LoopState,
        now: DateTime<Utc>,
    ) -> Result<Option<DateTime<Utc>>, LoopError> {
        if state.status != Status::Running {
            return Ok(None);
        }
        match state.active_file().transpose()? {
            Some(file) => self.next_due(name, state, &file, now),
            None => Ok(None),
        }
    }

    /// Whether the person asked for a wake the loop hasn't answered, since
    /// any batch that failed.
    fn person_waiting(&self, name: &LoopName, state: &LoopState) -> Result<bool, LoopError> {
        let file = state.active_file().transpose()?;
        let limit = file.as_ref().map_or(100, |file| file.policy.batch);
        Ok(self
            .inbox_after(name, state.position, limit, u64::MAX)?
            .iter()
            .any(|(version, event)| is_persons(event) && Some(*version) > state.retry_through))
    }

    /// When something of the loop is next due.
    fn next_due(
        &self,
        name: &LoopName,
        state: &LoopState,
        file: &LoopFile,
        now: DateTime<Utc>,
    ) -> Result<Option<DateTime<Utc>>, LoopError> {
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
        if state.live.is_none() && self.inbox_version(name)? > state.position {
            consider(state.retry_at.unwrap_or(now).max(now));
        }
        // Nothing wakes a loop past its end, which stops it (§20).
        let end = file.end()?;
        Ok(next.filter(|next| end.is_none_or(|end| *next < end)))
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
        let events = self.inbox_after(
            name,
            state.position,
            file.policy.batch,
            file.policy.batch_bytes,
        )?;
        // A retry waits for its time, unless the person asked for a wake
        // since the batch that failed.
        let asked = events
            .iter()
            .any(|(version, event)| is_persons(event) && Some(*version) > state.retry_through);
        if !asked && state.retry_at.is_some_and(|retry| retry > now) {
            return Ok(());
        }
        let (Some((from, _)), Some((through, _))) = (events.first(), events.last()) else {
            return Ok(());
        };
        let (from, through) = (*from, *through);
        let bound = match self.bind(&file.calls) {
            Ok(bound) => bound,
            Err(why) => return self.couldnt(name, state, file, now, why, passed),
        };
        let revision = state.active.clone().unwrap_or_default();
        let setup = match self.check_bound_setup(
            name,
            file,
            &bound,
            state.connections.get(&revision),
            now,
            false,
        ) {
            Ok(setup) => setup,
            Err(error) => {
                return self.couldnt(name, state, file, now, error.to_string(), passed);
            }
        };
        self.record_setup(name, state, &revision, &setup.requirements)?;
        if !setup.requirements.is_empty() {
            passed.next = Some(now + chrono::Duration::seconds(30));
            return Ok(());
        }
        if state.setup.contains_key(&revision) {
            *state = self.read(name)?;
        }
        let (day, start, end) = file.day_zone().day_bounds(now)?;
        let reserved = state.left_today(file.policy.spend.per_day_micro_usd(), &day);
        let authority = match self.authority(file, Some(&bound.owner), reserved, now) {
            Ok(authority) => authority,
            Err(why) => return self.couldnt(name, state, file, now, why, passed),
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
        let woke = RecordEvent::Woke {
            run: run.clone(),
            from,
            through,
            revision: revision.clone(),
            reserved_micro_usd: reserved,
            day: day.clone(),
            at: stamp(now),
        };
        let late = events.iter().find_map(|(_, event)| match event {
            InboxEvent::Clock {
                late: Some(count),
                due,
                away,
                ..
            } => {
                let mut late = json!({
                    "occurrences": count,
                    "seconds": instant(due).map(|due| (now - due).num_seconds()),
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
        let (said, others): (Vec<_>, Vec<_>) = events
            .iter()
            .partition(|(_, event)| matches!(event, InboxEvent::Message { .. }));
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
        let answering = if crate::conversation::method_answers(&bound.skill_path, &bound.method)
            .map_err(LoopError::Runtime)?
        {
            let about = self.about(name, &said)?;
            self.answering_context(name, from, now, &about)?
        } else {
            Vec::new()
        };
        let now_text = stamp(now);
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
        // A wake runs with nobody watching: each turn only on a model that
        // costs nothing, read at that turn.
        let request = self.request(
            &bound,
            &run,
            &file.inputs,
            current_context,
            authority,
            DrivePolicy::unattended(),
        )?;
        let claim = HostEvents {
            host: HostName::new(crate::records::HOST)?,
            appends: Self::record_append(name, state, &[woke])?
                .into_iter()
                .collect(),
        };
        let scope = StreamScope::new(&bound.owner, name.as_str()).map_err(LoopError::Invalid)?;
        let version = state.version;
        let began = std::time::Instant::now();
        let started = self.driving(|| {
            self.orchestrator
                .run_claimed(&request, Some(&bound.method), (claim, Some(scope)))
                .map(|_| ())
                .map_err(|error| error.to_string())
        });
        // How long it ran, on the real clock, so a wake that ends in this
        // pass ends when it did, not when the pass began.
        let ran = since(began);
        *state = self.read(name)?;
        let ours = state.live.as_ref().is_some_and(|live| live.run == run);
        match started {
            Err(error) if !ours => {
                // A changed record, including a feed's cursor or a person's
                // stop, is decided afresh next pass, as is a wake the host's
                // giving way stopped. No run started.
                if state.version == version && state.live.is_none() && !self.giving_way() {
                    return self.couldnt(name, state, file, now, error, passed);
                }
                return Ok(());
            }
            _ => {}
        }
        passed.woke = Some(run);
        self.settle_live(name, state, (now, ran), passed)
    }

    /// Record that the loop couldn't run, and when it's tried again.
    pub(crate) fn couldnt(
        &self,
        name: &LoopName,
        state: &mut LoopState,
        file: &LoopFile,
        now: DateTime<Utc>,
        why: String,
        passed: &mut Passed,
    ) -> Result<(), LoopError> {
        let tries = state.couldnts.saturating_add(1);
        let retry_at = now + file.policy.retry_after(tries);
        self.commit(
            name,
            state,
            &[RecordEvent::Couldnt {
                why: why.clone(),
                at: stamp(now),
                retry_at: stamp(retry_at),
                file: false,
            }],
            None,
        )?;
        *state = self.read(name)?;
        passed.couldnt = Some(why);
        Ok(())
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
        (now, mut ran): (DateTime<Utc>, chrono::Duration),
        passed: &mut Passed,
    ) -> Result<(), LoopError> {
        let Some(live) = state.live.clone() else {
            return Ok(());
        };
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
        let mut judged = self.judge(&live.run)?;
        if let Judged::Open(waiting) = &judged
            && self.drives_on(waiting, now)
        {
            let bound = self.bind(&file.calls).map_err(LoopError::Runtime)?;
            let began = std::time::Instant::now();
            self.drive_on(&live.run, &bound, waiting)?;
            ran += since(began);
            judged = self.judge(&live.run)?;
        }
        let ended = now + ran;
        match judged {
            Judged::Open(waiting) => {
                passed.waiting = Some(waiting);
                Ok(())
            }
            Judged::Ended {
                ending,
                result,
                spent,
                refused_by_person,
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
                // Whether the run is past its batch: its ending moves on, or
                // the person's no in it ended it. One past it leaves nothing
                // to try again.
                let moved = ending.moves() || refused_by_person;
                let mut record = vec![RecordEvent::Settled {
                    run: live.run.clone(),
                    ending: ending.clone(),
                    through: moved.then_some(live.through),
                    changed: proposals.changed,
                    spent_micro_usd: spent,
                    retry_at: match ending {
                        _ if moved => None,
                        Ending::Failed { .. } => {
                            Some(stamp(ended + file.policy.retry_after(state.failures + 1)))
                        }
                        Ending::Unavailable { .. } => {
                            Some(stamp(ended + file.policy.retry_after(state.outages + 1)))
                        }
                        _ => None,
                    },
                    at: stamp(ended),
                }];
                let pause = match &ending {
                    Ending::Refused { reason, .. } => {
                        Some(format!("admission refused its run: {reason}"))
                    }
                    Ending::FailedAfterChange { why, changed, .. } => Some(format!(
                        "its run changed {changed} thing(s) and then failed{}: retry or skip it",
                        why.as_deref()
                            .map(|why| format!(": {why}"))
                            .unwrap_or_default()
                    )),
                    Ending::Failed { why, .. } => file
                        .policy
                        .on_failure
                        .pause_after
                        .filter(|after| state.failures + 1 >= *after)
                        .map(|after| {
                            format!(
                                "{after} failures in a row{}",
                                why.as_deref()
                                    .map(|why| format!(", the last: {why}"))
                                    .unwrap_or_default()
                            )
                        }),
                    _ => None,
                };
                // A loop the person stopped stays stopped: a pause is for
                // one that runs, and the stop outranks it.
                if let Some(why) = pause.filter(|_| !matches!(state.status, Status::Stopped { .. }))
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
                    let mut choices =
                        runx_runtime::run_record::setup_choices(&self.env, &self.cwd, &live.run)
                            .map_err(|error| LoopError::Runtime(error.to_string()))?;
                    let current = state.connections.get(&live.revision);
                    choices.retain(|address, choice| {
                        current
                            .and_then(|choices| choices.get(address))
                            .is_none_or(|previous| {
                                previous != choice && previous.same_account(choice)
                            })
                    });
                    if !choices.is_empty() {
                        record.push(RecordEvent::SetupBound {
                            revision: live.revision.clone(),
                            connections: choices,
                        });
                    }
                }
                record.extend(proposals.events);
                self.commit(name, state, &record, None)?;
                *state = self.read(name)?;
                passed.settled.push((live.run, ending));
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
        for person in state.people.values().cloned().collect::<Vec<_>>() {
            let Some(file) = state
                .revisions
                .get(&person.revision)
                .map(|(bytes, _)| LoopFile::parse(bytes.as_bytes()))
                .transpose()?
            else {
                continue;
            };
            // A person's run is taken further as a wake is: when the time it
            // waits for came, a model's turn waits, or the process driving it
            // died.
            let mut judged = self.judge(&person.run)?;
            let mut ended = now;
            if drives
                && let Judged::Open(waiting) = &judged
                && self.drives_on(waiting, now)
            {
                let bound = self
                    .bind(&Calls {
                        skill: file.calls.skill.clone(),
                        method: person.method.clone(),
                    })
                    .map_err(LoopError::Runtime)?;
                let began = std::time::Instant::now();
                self.drive_on(&person.run, &bound, waiting)?;
                ended += since(began);
                judged = self.judge(&person.run)?;
            }
            if let Judged::Open(Waiting::Until(at)) = &judged {
                passed.people_until = Some(passed.people_until.map_or(*at, |next| next.min(*at)));
            }
            if let Judged::Ended {
                ending,
                result,
                spent,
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
                let mut record = vec![RecordEvent::Settled {
                    run: person.run.clone(),
                    ending: ending.clone(),
                    through: None,
                    changed: proposals.changed,
                    spent_micro_usd: spent,
                    retry_at: None,
                    at: stamp(ended),
                }];
                record.extend(asks_done(state, &proposals.events, &stamp(ended)));
                record.extend(proposals.events);
                self.commit(name, state, &record, None)?;
                *state = self.read(name)?;
                passed.settled.push((person.run, ending));
            }
        }
        Ok(())
    }

    /// What run `run` waits on while it's open, or `None` once it has ended,
    /// so a listing says a wake waiting on the person waits on them.
    pub fn waiting(&self, run: &str) -> Result<Option<Waiting>, LoopError> {
        Ok(match self.judge(run)? {
            Judged::Open(waiting) => Some(waiting),
            Judged::Ended { .. } => None,
        })
    }

    /// How run `run` stands: open and on what it waits, or how it ended, by
    /// its state, what it changed and who ended it (§7).
    pub(crate) fn judge(&self, run: &str) -> Result<Judged, LoopError> {
        let (summary, requests) =
            runx_runtime::run_record::read_run_standing(&self.env, &self.cwd, run)
                .map_err(|error| LoopError::Runtime(error.to_string()))?;
        let stranded = || -> Result<bool, LoopError> {
            Ok(
                runx_runtime::run_record::stranded(&self.env, &self.cwd, run)
                    .map_err(|error| LoopError::Runtime(error.to_string()))?
                    .is_some(),
            )
        };
        match summary.state {
            RunState::Running => Ok(Judged::Open(Waiting::Driving)),
            RunState::Stopped => Ok(Judged::Open(if stranded()? {
                Waiting::Stranded
            } else {
                Waiting::Orphaned
            })),
            // A driver holds it: whatever it waits on, it's being worked.
            RunState::Paused if summary.driven => Ok(Judged::Open(Waiting::Driving)),
            RunState::Paused if stranded()? => Ok(Judged::Open(Waiting::Stranded)),
            // The person answered and nothing took it: a host that restarted
            // or replaced itself before its driver did leaves it so.
            RunState::Paused
                if runx_runtime::run_record::answered(&self.env, &self.cwd, run)
                    .map_err(|error| LoopError::Runtime(error.to_string()))? =>
            {
                Ok(Judged::Open(Waiting::Answered))
            }
            RunState::Paused => {
                let mut waiting = None;
                for waited in &requests {
                    let this = match &waited.request {
                        ResolutionRequest::Wait { until, .. } => {
                            DateTime::from_timestamp_millis(*until)
                                .map_or(Waiting::Person, Waiting::Until)
                        }
                        ResolutionRequest::Retry {
                            retry_after_seconds: 0,
                            ..
                        } => Waiting::Reconciling,
                        ResolutionRequest::Retry {
                            retry_after_seconds,
                            ..
                        } => instant(summary.updated_at.as_str())
                            .and_then(|at| {
                                at.checked_add_signed(Duration::seconds(
                                    i64::try_from(*retry_after_seconds).unwrap_or(i64::MAX),
                                ))
                            })
                            .map_or(Waiting::Person, Waiting::Until),
                        ResolutionRequest::Turn { .. } => Waiting::Turn,
                        _ => Waiting::Person,
                    };
                    // A person's question outranks a reconciliation, which
                    // outranks a model's turn, which outranks a time.
                    waiting = Some(match (waiting, this) {
                        (Some(Waiting::Person), _) | (_, Waiting::Person) => Waiting::Person,
                        (Some(Waiting::Reconciling), _) | (_, Waiting::Reconciling) => {
                            Waiting::Reconciling
                        }
                        (Some(Waiting::Turn), _) | (_, Waiting::Turn) => Waiting::Turn,
                        (Some(Waiting::Until(left)), Waiting::Until(right)) => {
                            Waiting::Until(left.min(right))
                        }
                        (_, this) => this,
                    });
                }
                // A model's turn is the loop's only on a model whose spend
                // runx can bound, as a wake's is; on any other it's the
                // person's to drive.
                Ok(Judged::Open(match waiting.unwrap_or(Waiting::Person) {
                    Waiting::Turn
                        if runx_runtime::run_record::worked_on(&self.env, &self.cwd, run)
                            .map_err(|error| error.to_string())
                            .and_then(|model| self.bounded_model(&model))
                            .is_err() =>
                    {
                        Waiting::Person
                    }
                    waiting => waiting,
                }))
            }
            RunState::Sealed => {
                let changes = runx_runtime::run_record::changes(&self.env, &self.cwd, run)
                    .map_err(|error| LoopError::Runtime(error.to_string()))?;
                if changes.unknown > 0 {
                    return Ok(Judged::Open(Waiting::Reconciling));
                }
                let outcome = summary.outcome.unwrap_or(RunOutcome::Failed);
                // Read from the record and the receipt alone, so a run whose
                // skill changed since still settles.
                let reason = self.seal_reason(summary.receipt_id.as_ref().map(|id| id.as_str()))?;
                // Why it stopped, from its failure's own parts: what decided
                // it and where are its view's, never the person's line.
                let why = runx_runtime::run_record::stopped(&self.env, &self.cwd, run)
                    .map_err(|error| LoopError::Runtime(error.to_string()))?
                    .map(|stop| stop.reason_and_next());
                let label = outcome.label().to_owned();
                let ending = match (outcome, reason.as_deref()) {
                    (_, Some("host_closed" | "approval_declined")) => {
                        Ending::Closed { outcome: label }
                    }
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
                    (RunOutcome::Failed, Some("drive_provider_unavailable"))
                        if changes.done == 0 =>
                    {
                        Ending::Unavailable {
                            outcome: label,
                            why,
                            model: last_called(&self.env, &self.cwd, run),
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
                    self.loop_output(run)?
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
                // A run the person said no in that then failed has had their
                // answer: it moves past its batch, as one their no ended does.
                let refused_by_person =
                    matches!(ending, Ending::Failed { .. } | Ending::Unavailable { .. })
                        && runx_runtime::run_record::glance(&self.env, &self.cwd, run)
                            .map_err(|error| LoopError::Runtime(error.to_string()))?
                            .answers
                            .iter()
                            .any(|answer| {
                                answer.by.is_person()
                                    && answer.said == runx_runtime::run_record::Said::Declined
                            });
                Ok(Judged::Ended {
                    ending,
                    result,
                    spent,
                    refused_by_person,
                })
            }
        }
    }

    /// Drive a waiting run on: at its time, or at a model's turn, resumed
    /// with nothing new; after its process died, started again by its id,
    /// which continues it from its record. Either way its turns are driven
    /// as nobody's watching: each only on a model that costs nothing, read at
    /// that turn.
    /// Whether an open run is driven on now: when the time it waits for
    /// came, a model's turn waits, an answer nothing took, or no process
    /// drives it, unless the host is giving way, whose next drives it on.
    pub(crate) fn drives_on(&self, waiting: &Waiting, now: DateTime<Utc>) -> bool {
        !self.giving_way()
            && match waiting {
                Waiting::Until(at) => *at <= now,
                Waiting::Turn | Waiting::Answered | Waiting::Orphaned => true,
                _ => false,
            }
    }

    /// Drive an open run on. One the host's giving way stopped stays where it
    /// is, for the host that comes next: that's no trouble of the pass's.
    pub(crate) fn drive_on(
        &self,
        run: &str,
        bound: &Bound,
        waiting: &Waiting,
    ) -> Result<(), LoopError> {
        let continuation = match waiting {
            Waiting::Until(_) | Waiting::Turn | Waiting::Answered => None,
            _ => Some(self.continuation(bound, run)?),
        };
        let result = self.driving(|| {
            match &continuation {
                None => self.orchestrator.resume(&ResumeRequest {
                    run_id: run.to_owned(),
                    answers: runx_runtime::Answers {
                        document: runx_contracts::ResumeDocument::default(),
                        by: runx_contracts::Answerers::runx(),
                    },
                    receipt_dir: None,
                    env: self.env.clone(),
                    cwd: self.cwd.clone(),
                    drive: DrivePolicy::unattended(),
                    package_digest: None,
                    closure_digest: None,
                }),
                Some(continuation) => self.orchestrator.run_skill_with_binding(
                    continuation,
                    Some(&bound.method),
                    None,
                    None,
                ),
            }
            .map(|_| ())
            .map_err(|error| error.to_string())
        });
        match result {
            Err(_) if self.giving_way() => Ok(()),
            result => result.map_err(LoopError::Runtime),
        }
    }

    /// Why a sealed run's receipt says it sealed, when it says.
    fn seal_reason(&self, receipt: Option<&str>) -> Result<Option<String>, LoopError> {
        let Some(receipt) = receipt else {
            return Ok(None);
        };
        let paths = runx_runtime::RunxPaths::resolve(&self.env, &self.cwd);
        let store = runx_runtime::LocalReceiptStore::of_project(paths.receipts(), &paths);
        let receipt = store
            .read_exact_without_proof(receipt)
            .map_err(|error| LoopError::Runtime(error.to_string()))?;
        Ok(receipt.seal.reason.map(|reason| reason.label().to_owned()))
    }

    /// The run's declared `loop` output: the last one a step of the run
    /// itself recorded, as `{"loop": …}`, or nothing when none did.
    fn loop_output(&self, run: &str) -> Result<Value, LoopError> {
        Ok(match self.last_output(run, "loop")? {
            Some(found) => json!({ "loop": found }),
            None => Value::Null,
        })
    }

    /// The last output named `key` a step of run `run` itself recorded, as
    /// the step holds it: a packet in its envelope.
    pub(crate) fn last_output(&self, run: &str, key: &str) -> Result<Option<Value>, LoopError> {
        let mut cursor: Option<String> = None;
        let mut found = None;
        loop {
            let page =
                runx_runtime::run_record::read_run(&self.env, &self.cwd, run, cursor.as_deref())
                    .map_err(|error| LoopError::Runtime(error.to_string()))?;
            for record in &page.events {
                if record.stream.as_str() != run {
                    continue;
                }
                if let runx_contracts::RunEventFact::Step {
                    succeeded: true,
                    output,
                    ..
                } = &record.event
                    && let Some(value) = output.get(key)
                {
                    found = Some(
                        serde_json::to_value(value)
                            .map_err(|error| LoopError::json("a run's output", &error))?,
                    );
                }
            }
            if !page.more {
                break;
            }
            cursor = Some(page.cursor.as_str().to_owned());
        }
        Ok(found.filter(|found| !found.is_null()))
    }

    /// What `model` costs an unattended wake, when runx can bound it: priced
    /// by the operator, or served on this machine (control.md §3). The
    /// runtime checks it again at every turn, on the model that turn is
    /// worked on.
    pub(crate) fn bounded_model(
        &self,
        model: &runx_runtime::ModelName,
    ) -> Result<runx_runtime::Pricing, String> {
        use runx_runtime::ModelField;
        let config = runx_runtime::load_drive_config(&self.env, &self.cwd, model)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| {
                format!(
                    "no model is set up for unattended wakes on {model}: set {} and {} with `runx config set`",
                    model.key(ModelField::Provider),
                    model.key(ModelField::Model)
                )
            })?;
        config.pricing.ok_or_else(|| {
            format!(
                "unattended wakes run only on a model whose spend runx can bound, and {} on {} has no price: set {} and {}, in US dollars per million tokens, or point it at a model served on this machine",
                config.model,
                config.provider.as_str(),
                model.key(ModelField::InputPrice),
                model.key(ModelField::OutputPrice)
            )
        })
    }

    /// Whether a wake of `file` can run with nobody watching: on a model
    /// whose spend runx can bound, and, when that model charges, within the
    /// loop's day budget, which every wake's money limit is a share of.
    fn unattended(&self, file: &LoopFile, bound: &Bound) -> Result<(), String> {
        let model = runx_runtime::chosen_model(&self.env, &self.cwd, &bound.owner, &bound.method)
            .map_err(|error| error.to_string())?;
        let pricing = self.bounded_model(&model)?;
        if pricing != runx_runtime::Pricing::default() && file.policy.spend.per_day_micro_usd() == 0
        {
            return Err(
                "its model charges, and the loop has no day budget to bound it: set policy.spend.per_day_usd in its file"
                    .to_owned(),
            );
        }
        Ok(())
    }

    /// The skill a loop's `calls` names, resolved as a run resolves it, and
    /// the owner its streams are kept under.
    pub(crate) fn bind(&self, calls: &Calls) -> Result<Bound, String> {
        let skill_path =
            resolve_skill_path(std::path::Path::new(&calls.skill), &self.cwd, &self.env)?;
        let owner = runx_runtime::stream_owner(&self.env, &skill_path)?;
        Ok(Bound {
            skill_path,
            owner,
            method: calls.method.clone(),
        })
    }

    /// The authority a loop's runs act under: the saved authority its file
    /// names, else the workspace's standing one, its spend bounded by what
    /// the run reserved.
    pub(crate) fn authority(
        &self,
        file: &LoopFile,
        owner: Option<&str>,
        reserved: u64,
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
        authority.max_spend_micro_usd = Some(
            authority
                .max_spend_micro_usd
                .map_or(reserved, |limit| limit.min(reserved)),
        );
        Ok(Some(authority))
    }

    /// The request that continues run `run`, which takes its inputs and its
    /// context from its record, its turns driven as nobody's watching.
    fn continuation(&self, bound: &Bound, run: &str) -> Result<SkillRunRequest, LoopError> {
        self.request(
            bound,
            run,
            &Map::new(),
            Vec::new(),
            None,
            DrivePolicy::unattended(),
        )
    }

    /// The request that starts run `run` of a loop's skill, driven as `drive` says.
    pub(crate) fn request(
        &self,
        bound: &Bound,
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
            skill_path: bound.skill_path.clone(),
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
        let Some(crate::Written {
            bytes,
            file: parsed,
        }) = self.written(name)?
        else {
            return Err(LoopError::Unknown(name.to_string()));
        };
        let file = parsed?;
        let state = self.read(name)?;
        let revision = digest(bytes.as_bytes());
        if expected.is_some_and(|expected| expected != state.revision_token(&revision)) {
            return Err(LoopError::Moved(name.to_string()));
        }
        // A start takes the file as written, which may widen what the loop
        // does: only the person approves that. A run starts a loop again only
        // on the revision it already runs.
        if matches!(by, Actor::Run { .. })
            && (state.active.as_deref() != Some(revision.as_str()) || state.pending.is_some())
        {
            return Err(LoopError::Refused(format!(
                "loop {name}'s file isn't the revision it runs: the person starts it on what its file says now"
            )));
        }
        let setup = self.check_setup(name, &file, state.connections.get(&revision), now)?;
        if !setup.requirements.is_empty() {
            self.record_setup(name, &state, &revision, &setup.requirements)?;
            return Err(LoopError::NeedsSetup(runx_contracts::views::LoopSetup {
                revision: state.revision_token(&revision),
                requirements: setup.requirements,
            }));
        }
        if state.status == Status::Running
            && state.active.as_deref() == Some(revision.as_str())
            && state.pending.is_none()
        {
            self.record_setup(name, &state, &revision, &[])?;
            return self.read(name);
        }
        let mut record = Vec::new();
        if state.removed || !state.revisions.contains_key(&revision) {
            record.push(RecordEvent::Revision {
                digest: revision.clone(),
                bytes,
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
            revision,
            at: stamp(now),
        });
        self.commit(name, &state, &record, None)?;
        self.read(name)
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
        self.check_bound_setup(name, file, &bound, connections, now, activating)
    }

    fn check_bound_setup(
        &self,
        name: &LoopName,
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
        let mut setup = runx_runtime::launch_setup(
            &bound.skill_path,
            &bound.method,
            &inputs,
            authority.as_ref(),
            &self.env,
            &self.cwd,
            (
                &StreamScope::new(&bound.owner, name.as_str()).map_err(LoopError::Invalid)?,
                activating,
            ),
        )
        .map_err(|error| LoopError::Refused(error.to_string()))?;
        if setup.needs_model
            && let Err(guidance) = self.unattended(file, bound)
        {
            setup
                .requirements
                .push(runx_contracts::SetupRequirement::Model {
                    guidance: guidance.into(),
                });
        }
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

    fn record_setup(
        &self,
        name: &LoopName,
        state: &LoopState,
        revision: &str,
        setup: &[runx_contracts::SetupRequirement],
    ) -> Result<(), LoopError> {
        if state.setup.get(revision).map_or(&[][..], Vec::as_slice) != setup {
            self.commit(
                name,
                state,
                &[RecordEvent::Setup {
                    revision: revision.to_owned(),
                    requirements: setup.to_vec(),
                }],
                None,
            )?;
        }
        Ok(())
    }

    /// Inspect setup for the written revision without starting it.
    pub fn inspect_setup(
        &self,
        name: &LoopName,
        now: DateTime<Utc>,
    ) -> Result<runx_contracts::views::LoopSetup, LoopError> {
        let written = self
            .written(name)?
            .ok_or_else(|| LoopError::Unknown(name.to_string()))?;
        let revision = digest(written.bytes.as_bytes());
        let state = self.read(name)?;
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
        let state = self.read(name)?;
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
        let state = self.read(name)?;
        let (digest, needed) = self.setup_at_revision(name, revision, now, &state)?;
        let prior = state.connections.get(&digest);
        if uses
            .iter()
            .all(|address| prior.and_then(|prior| prior.get(address)) == Some(selection))
        {
            return Ok(());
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
        self.commit(
            name,
            &state,
            &[RecordEvent::SetupBound {
                revision: digest,
                connections: uses
                    .iter()
                    .map(|address| (address.clone(), selection.clone()))
                    .collect(),
            }],
            None,
        )?;
        Ok(())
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
        // each try reads it again and stops the loop as it then stands.
        // A try that loses saw the record move: read it again and try until
        // this lands.
        loop {
            let state = self.read(name)?;
            if state.version == 0 {
                return Err(LoopError::Unknown(name.to_string()));
            }
            if matches!(state.status, Status::Stopped { .. }) {
                return Ok(state);
            }
            match self.commit(
                name,
                &state,
                &[RecordEvent::Stopped {
                    by: by.clone(),
                    why: why.to_owned(),
                    at: stamp(now),
                    // An ending the person didn't make is told them (§20).
                    told: (!by.is_person()).then(|| format!("{name} was stopped by {by}: {why}")),
                }],
                None,
            ) {
                Err(LoopError::Moved(_)) => {}
                committed => {
                    committed?;
                    return self.read(name);
                }
            }
        }
    }

    /// The person's "run now": one wake, whether the loop runs or not, and
    /// where it waits to be taken, which [`Loops::woken`] follows.
    pub fn run_now(&self, name: &LoopName, by: &Actor) -> Result<Wake, LoopError> {
        self.require(name)?;
        let identity = fresh("manual")?;
        let state = self.read(name)?;
        let event = InboxEvent::Manual {
            identity,
            by: by.clone(),
        };
        match self.commit(name, &state, &[], Some(&event))? {
            Committed::Done {
                inbox: Some(position),
            } => Ok(Wake {
                position,
                after: state.version,
            }),
            // A fresh identity is never in the inbox already.
            _ => Err(LoopError::Runtime(format!(
                "loop {name}'s wake went into no place in its inbox"
            ))),
        }
    }

    /// The run that took `wake` of loop `name` up, once one did: the wake
    /// whose batch holds it. Only what was recorded since it was put is read.
    ///
    /// # Errors
    ///
    /// Returns why the loop's record couldn't be read.
    pub fn woken(&self, name: &LoopName, wake: Wake) -> Result<Option<String>, LoopError> {
        let mut took = None;
        self.each_fact_after(name, wake.after, |_, event| {
            if let RecordEvent::Woke {
                run, from, through, ..
            } = event
                && took.is_none()
                && (from..=through).contains(&wake.position)
            {
                took = Some(run);
            }
        })?;
        Ok(took)
    }

    /// Put `event` in loop `name`'s inbox, once for its identity.
    pub(crate) fn put(&self, name: &LoopName, event: &InboxEvent) -> Result<Committed, LoopError> {
        let state = self.read(name)?;
        self.commit(name, &state, &[], Some(event))
    }

    /// After a failure that changed something, or a refusal: give the batch
    /// to a new attempt. The loop runs again.
    pub fn retry(
        &self,
        name: &LoopName,
        by: &Actor,
        now: DateTime<Utc>,
    ) -> Result<LoopState, LoopError> {
        let state = self.read(name)?;
        let Status::Paused { .. } = state.status else {
            return Err(LoopError::Refused(format!(
                "loop {name} isn't paused: nothing to retry"
            )));
        };
        if let Some(file) = state.active_file().transpose()? {
            Self::ended(name, &file, now)?;
        }
        self.commit(
            name,
            &state,
            &[RecordEvent::Resumed {
                by: by.clone(),
                at: stamp(now),
            }],
            None,
        )?;
        self.read(name)
    }

    /// After a failure, move past its batch: the person's skip. The loop
    /// runs again.
    pub fn skip(
        &self,
        name: &LoopName,
        by: &Actor,
        now: DateTime<Utc>,
    ) -> Result<LoopState, LoopError> {
        let state = self.read(name)?;
        if state.live.is_some() {
            return Err(LoopError::Refused(format!(
                "loop {name}'s wake is still open: answer or close its run with `runx resume`, then skip"
            )));
        }
        let Status::Paused { .. } = state.status else {
            return Err(LoopError::Refused(format!(
                "loop {name} isn't paused: nothing to skip"
            )));
        };
        if let Some(file) = state.active_file().transpose()? {
            Self::ended(name, &file, now)?;
        }
        let through = state.retry_through.unwrap_or(state.position);
        self.commit(
            name,
            &state,
            &[
                RecordEvent::Skipped {
                    through,
                    by: by.clone(),
                    at: stamp(now),
                },
                RecordEvent::Resumed {
                    by: by.clone(),
                    at: stamp(now),
                },
            ],
            None,
        )?;
        self.read(name)
    }

    pub(crate) fn require(&self, name: &LoopName) -> Result<(), LoopError> {
        if self.written(name)?.is_none() && self.read(name)?.version == 0 {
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
        self.start_person_run_for(name, method, given, by, now, driven, (Vec::new(), None))
    }

    /// The person's run of `method`, started or opened, told `told` beside
    /// the loop and marked `goal` when its goal started it (§19).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_person_run_for(
        &self,
        name: &LoopName,
        method: &str,
        given: &Map<String, Value>,
        by: &Actor,
        now: DateTime<Utc>,
        driven: Driven,
        (told, goal): (
            Vec<runx_contracts::ContextEntry>,
            Option<crate::records::GoalRun>,
        ),
    ) -> Result<(PersonRunStart, Option<RunResult>), LoopError> {
        // Every check is made on the record the start commits at: one that
        // moved under the decision, another start among what moved it, is
        // decided again from what's there.
        // A try that loses saw the record move under it: decide again on it
        // as it now stands, until one commits.
        loop {
            if let Some(started) =
                self.try_person_run(name, method, given, by, now, driven, (&told, &goal))?
            {
                return Ok(started);
            }
        }
    }

    /// One decision to start, or open, the person's run of `method`, made on
    /// one reading of the record and committed at its version. None when the
    /// record moved under it.
    #[allow(clippy::too_many_arguments)]
    fn try_person_run(
        &self,
        name: &LoopName,
        method: &str,
        given: &Map<String, Value>,
        by: &Actor,
        now: DateTime<Utc>,
        driven: Driven,
        (told, goal): (
            &[runx_contracts::ContextEntry],
            &Option<crate::records::GoalRun>,
        ),
    ) -> Result<Option<(PersonRunStart, Option<RunResult>)>, LoopError> {
        let here = driven == Driven::Here;
        // One that ended since is settled first, so it isn't taken as open.
        // Only a start driven here takes the loop's other open runs further.
        let mut state = self.read(name)?;
        self.settle_people(name, &mut state, now, &mut Passed::default(), here)?;
        let file = match state.active_file() {
            Some(file) => file?,
            None => {
                self.written(name)?
                    .ok_or_else(|| LoopError::Unknown(name.to_string()))?
                    .file?
            }
        };
        let bound = self
            .bind(&Calls {
                skill: file.calls.skill.clone(),
                method: method.to_owned(),
            })
            .map_err(LoopError::Refused)?;
        if !state.people.contains_key(method) {
            runx_runtime::check_method_launch(
                &bound.skill_path,
                method,
                runx_contracts::views::SkillLaunch::LoopAction,
            )
            .map_err(LoopError::Refused)?;
        }
        let declared = declared_inputs(&bound.skill_path, method).map_err(LoopError::Refused)?;
        let mut inputs = file
            .inputs
            .iter()
            .filter(|(key, _)| declared.contains(key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect::<Map<_, _>>();
        if matches!(by, Actor::Run { .. }) && given.values().any(names_absolute_path) {
            return Err(LoopError::Refused(
                "a run cannot grant filesystem access to another loop through its inputs"
                    .to_owned(),
            ));
        }
        inputs.extend(given.clone());
        if let Some(live) = state.people.get(method) {
            if !(here && given.is_empty()) {
                let supplied = stored_inputs(&inputs)?;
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
            let opened = PersonRunStart::Opened(live.run.clone());
            if !here {
                return Ok(Some((opened, None)));
            }
            return self
                .orchestrator
                .run_skill_with_binding(
                    &self.continuation(&bound, &live.run)?,
                    Some(method),
                    None,
                    None,
                )
                .map(|result| Some((opened, Some(result))))
                .map_err(|error| LoopError::Runtime(error.to_string()));
        }
        let Some(revision) = state.active.clone() else {
            // A loop that isn't ready keeps its file's revision first, and
            // the start is decided again on the record that holds it.
            let bytes = self
                .written(name)?
                .ok_or_else(|| LoopError::Unknown(name.to_string()))?
                .bytes;
            self.commit(
                name,
                &state,
                &[RecordEvent::Revision {
                    digest: digest(bytes.as_bytes()),
                    bytes,
                    at: stamp(now),
                }],
                None,
            )?;
            return Ok(None);
        };
        let (day, start, end) = file.day_zone().day_bounds(now)?;
        let reserved = state.left_today(file.policy.spend.per_day_micro_usd(), &day);
        let authority = self
            .authority(&file, Some(&bound.owner), reserved, now)
            .map_err(LoopError::Refused)?;
        let authority = match state.connections.get(&revision) {
            Some(connections) => RunAuthority::with_connections(authority, connections),
            None => authority,
        };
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
                crate::goal::goal_words(&file),
                ends_words(&file)?,
            ),
            (&day, &stamp(start), &stamp(end)),
        )?];
        if told.is_empty() {
            current_context.extend(crate::goal::last_checked(name, &state, &file, &now_text)?);
        }
        current_context.extend_from_slice(told);
        // A run a person drives at their terminal is theirs, driven on the
        // model they have; one its host drives, nobody watches.
        let request = self.request(
            &bound,
            &run,
            &inputs,
            current_context,
            authority,
            if here {
                DrivePolicy::Inline {
                    max_rounds: None,
                    bounded_only: false,
                }
            } else {
                DrivePolicy::unattended()
            },
        )?;
        let claim = HostEvents {
            host: HostName::new(crate::records::HOST)?,
            appends: Self::record_append(name, &state, &[ran])?
                .into_iter()
                .collect(),
        };
        let scope = StreamScope::new(&bound.owner, name.as_str()).map_err(LoopError::Invalid)?;
        let claimed = (claim, Some(scope));
        let started = if here {
            self.orchestrator
                .run_claimed(&request, Some(method), claimed)
        } else {
            self.orchestrator.submit_claimed(&request, method, claimed)
        };
        let mut after = self.read(name)?;
        let ours = after.people.get(method).is_some_and(|live| live.run == run);
        let result = match started {
            // The record moved before the claim committed: no run started.
            Err(_) if !ours && after.version != state.version => return Ok(None),
            started => started.map_err(|error| LoopError::Runtime(error.to_string()))?,
        };
        if !here {
            // Its host's pass takes it from here.
            return Ok(Some((PersonRunStart::Started(run), None)));
        }
        let mut passed = Passed::default();
        self.settle_people(name, &mut after, now, &mut passed, true)?;
        Ok(Some((PersonRunStart::Started(run), Some(result))))
    }

    /// The package a loop's `calls` names, as a run resolves it.
    pub(crate) fn skill_path(&self, calls: &Calls) -> Result<PathBuf, String> {
        self.bind(calls).map(|bound| bound.skill_path)
    }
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
fn is_persons(event: &InboxEvent) -> bool {
    matches!(
        event,
        InboxEvent::Manual { .. } | InboxEvent::Message { .. }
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

    /// An unattended wake runs only on a model whose spend runx can bound,
    /// and, when that model charges, within its loop's day budget, which
    /// every wake's money limit is a share of (control.md §3).
    #[test]
    fn an_unattended_wake_needs_a_bounded_model_and_a_budget_when_it_charges()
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
            Ok(loops.read(&name)?.active_file().ok_or("no active file")??)
        };
        let (plain, budgeted) = (file("plain")?, file("budgeted")?);

        let bound = loops.bind(&plain.calls)?;
        let unpriced = loops.unattended(&plain, &bound).err().unwrap_or_default();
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
        let unbudgeted = loops.unattended(&plain, &bound).err().unwrap_or_default();
        assert!(unbudgeted.contains("no day budget"), "{unbudgeted}");
        assert_eq!(
            loops.unattended(&budgeted, &loops.bind(&budgeted.calls)?),
            Ok(())
        );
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
        assert_eq!(loops.state(&lines)?.status, Status::New);
        Ok(())
    }

    /// A host that gives way as a wake begins stops its run before the
    /// run's next step and calls nothing a failure; while it gives way it
    /// drives nothing on, and the host that comes next takes the run from
    /// its record to its end.
    #[test]
    fn a_run_its_host_gives_way_on_is_taken_to_its_end_by_the_next()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let giving_way = crate::GivingWay::default();
        let loops = counter_loops(root)?.served(std::sync::Arc::clone(&giving_way));
        let name = LoopName::new("acme")?;
        let now = Utc::now();
        loops.start(&name, &kam(), now)?;
        loops.run_now(&name, &kam())?;
        let mut state = loops.read(&name)?;
        let file = state.active_file().ok_or("no active file")??;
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
            (None, 0, 0)
        );
        // Giving way, a pass drives nothing on.
        let given = loops.pass(&name, now)?;
        assert!(given.settled.is_empty(), "{given:?}");
        // The next host takes the same run to its end.
        let next = counter_loops(root)?.pass(&name, now)?;
        assert!(
            matches!(next.settled.as_slice(), [(settled, Ending::Answered { .. })] if *settled == run),
            "{next:?}"
        );
        assert_eq!(loops.state(&name)?.position, 1);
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
        let mut state = loops.read(&name)?;
        let file = state.active_file().ok_or("no active file")??;
        // The person stops it after the wake read the record, before its
        // claim commits. The stale claim starts nothing and changes nothing.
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
        assert_eq!(passed.woke, None);
        assert_eq!(state.version, stopped.version);
        assert_eq!(state.couldnt, None);
        assert_eq!(state.retry_at, None);
        assert_eq!(state.position, 0);
        // Its pending inbox still runs once it starts again.
        loops.start(&name, &kam(), now)?;
        let next = loops.pass(&name, now)?;
        assert!(next.woke.is_some(), "{next:?}");
        assert_eq!(loops.state(&name)?.position, 1);
        Ok(())
    }
}
