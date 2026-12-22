//! What a person sees of the loops (`control.md` §6): each view a fold at a
//! position. The store's position is read first, so a view holds every
//! commit up to its `at`. Nothing here is stored, and what a view says a
//! person may do (`can`) sits beside the acts that allow it.

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::pass::stamp;
use crate::{LoopError, LoopFile, LoopName, LoopState, Loops, Notice, Status};
use chrono::{DateTime, Utc};
use runx_contracts::views::{
    ActsOn, EndedCount, Failing, FailingWhat, FeedRead, GoalStanding, GoalWindow, Holding,
    HostStatus, LastRun, LiveRun, LoopAction, LoopEnds, LoopFileView, LoopGoal, LoopGoalFailure,
    LoopNotice, LoopProposal, LoopStateName, LoopSummary, LoopView, LoopViewSchema, LoopsView,
    LoopsViewSchema, OpenRun, Position, RunCounts, Trigger, WaitsOn, Webhook, WrittenLoopFile,
};
use runx_contracts::{JsonObject, VerdictAnswer, loops::Ending};
use runx_runtime::run_record::RunWaits;
use runx_runtime::{At, Read};
use serde::{Deserialize, Serialize};

/// Something the always-on runx can't do, for a workspace, a loop of it or
/// a loop's feed, and why, until it does. The host keeps them, and every
/// view of what they touch shows them, so none is in its log alone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trouble {
    pub location: runx_runtime::WorkspaceLocation,
    #[serde(rename = "loop", default, skip_serializing_if = "Option::is_none")]
    pub loop_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed: Option<String>,
    /// The reader that encountered this failure, when reported by the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed_activation: Option<String>,
    /// A run the host can't take on, after a person answered it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    /// Last event that moved the run when this diagnostic was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_progress: Option<u64>,
    /// A path the host can't hear change, so what it holds is shown only as
    /// something else moves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unheard: Option<PathBuf>,
    pub why: String,
    pub since: String,
}

impl Trouble {
    /// Whether a feed failure is still owned by this loop revision and is
    /// missing from its durable record. The caller matches location and loop.
    #[must_use]
    pub fn current_feed(&self, state: &LoopState) -> bool {
        let (Some(feed), Some(activation)) = (&self.feed, &self.feed_activation) else {
            return false;
        };
        !state.feeds_failing.contains_key(feed)
            && state.sources().is_ok_and(|sources| {
                sources
                    .feeds
                    .iter()
                    .any(|reader| &reader.activation == activation && reader.to_string() == *feed)
            })
    }
}

/// The always-on runx as a view of a workspace reads it: whether it's on,
/// in its own words, and what it can't do for the workspace's loops.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Host {
    pub status: HostStatus,
    /// The workspace's troubles alone.
    pub troubles: Vec<Trouble>,
}

/// Every loop of the workspace `loops` keeps, `workspace` by its id, at
/// `now`.
///
/// # Errors
///
/// Returns why the loops' store or a loop's record couldn't be read.
pub fn loops_view(
    loops: &Loops,
    read: &Read<'_>,
    workspace: &str,
    host: &Host,
    now: DateTime<Utc>,
) -> Result<LoopsView, LoopError> {
    let named = loops.conversation().ok_or_else(|| {
        LoopError::Invalid("the loops' host names no conversation to show".to_owned())
    })?;
    let (at, mut summaries) = summaries(loops, read, host, now)?;
    // The conversation goes beside the person's loops, as it stands before
    // anything is said to it too.
    let conversation = match summaries
        .iter()
        .position(|summary| summary.name.as_str() == named.as_str())
    {
        Some(at) => summaries.remove(at),
        None => {
            let state = loops.state(read, named)?;
            let (file, invalid) = runs(loops, named, &state)?;
            summary(
                loops,
                read,
                named,
                &state,
                (file.as_ref(), invalid.as_deref()),
                host,
                now,
            )?
            .0
        }
    };
    Ok(LoopsView {
        schema: LoopsViewSchema::V1,
        workspace: workspace.into(),
        at,
        loops: summaries,
        host: host.status.clone(),
        conversation,
    })
}

/// Every loop's summary, and where the store stood as they were read: what
/// the loops view lists, and the day and a turn that answers read.
pub(crate) fn summaries(
    loops: &Loops,
    read: &Read<'_>,
    host: &Host,
    now: DateTime<Utc>,
) -> Result<(Position, Vec<LoopSummary>), LoopError> {
    let at = position(loops, read)?;
    let mut summaries = Vec::new();
    for name in loops.names(read)? {
        let state = loops.state(read, &name)?;
        let (file, invalid) = runs(loops, &name, &state)?;
        summaries.push(
            summary(
                loops,
                read,
                &name,
                &state,
                (file.as_ref(), invalid.as_deref()),
                host,
                now,
            )?
            .0,
        );
    }
    Ok((at, summaries))
}

/// A loop's latest runs, as its schedule's lane folds them, oldest first:
/// from when the first run its state still counts settled, so the runs its
/// counts count, and whatever is open or started since.
fn latest_wakes(
    loops: &Loops,
    read: &Read<'_>,
    workspace: &str,
    name: &LoopName,
    state: &LoopState,
    now: DateTime<Utc>,
) -> Result<Vec<runx_contracts::views::ScheduledWake>, LoopError> {
    let from = state
        .settled
        .front()
        .and_then(|first| DateTime::parse_from_rfc3339(&first.at).ok())
        .map_or(now, |first| first.with_timezone(&Utc));
    Ok(crate::schedule::lane(
        loops,
        read,
        workspace,
        name,
        crate::schedule::Range {
            from: from.min(now),
            until: now,
        },
        crate::schedule::Coming::Nothing,
    )?
    .wakes)
}

/// Loop `name` in full, at `now`.
///
/// # Errors
///
/// Returns that there's no such loop, or why its record couldn't be read.
pub fn loop_view(
    loops: &Loops,
    read: &Read<'_>,
    workspace: &str,
    name: &LoopName,
    host: &Host,
    now: DateTime<Utc>,
) -> Result<LoopView, LoopError> {
    let at = position(loops, read)?;
    let state = loops.state(read, name)?;
    if state.version == 0 && !name.path(loops.cwd()).exists() {
        return Err(LoopError::Unknown(name.to_string()));
    }
    let (file, invalid) = runs(loops, name, &state)?;
    let written = match if state.removing() {
        Ok(None)
    } else {
        loops.read_written_file(name)
    } {
        Ok(written) => written,
        Err(LoopError::Invalid(_) | LoopError::Io { .. }) => None,
        Err(error) => return Err(error),
    };
    let setup = written
        .as_ref()
        .map(|file| file.revision.as_str())
        .into_iter()
        .chain(state.active.as_deref())
        .find_map(|revision| {
            state
                .setup
                .get(revision)
                .map(|requirements| runx_contracts::views::LoopSetup {
                    revision: state.revision_token(revision),
                    requirements: requirements.clone(),
                })
        });
    let (summary, destination) = summary(
        loops,
        read,
        name,
        &state,
        (file.as_ref(), invalid.as_deref()),
        host,
        now,
    )?;
    Ok(LoopView {
        schema: LoopViewSchema::V1,
        workspace: workspace.into(),
        at,
        summary,
        file: file
            .as_ref()
            .map(|file| file_view(file, &state))
            .transpose()?,
        written: written.map(|mut file| {
            file.revision = state.revision_token(&file.revision);
            written_view(file)
        }),
        setup,
        answered_through: state.answered_through(),
        pending_revision: state.pending.clone(),
        notices: state.notices.iter().map(notice).collect(),
        messages_to: destination.as_str().into(),
        wakes: latest_wakes(loops, read, workspace, name, &state, now)?,
    })
}

pub(crate) fn position(loops: &Loops, at: &impl At) -> Result<Position, LoopError> {
    let (store, sequence) = loops.position(at)?;
    Ok(BTreeMap::from([(store, sequence)]))
}

/// The file loop `name` runs, or why its file doesn't validate, which is the
/// loop's not being ready.
pub(crate) fn runs(
    loops: &Loops,
    name: &LoopName,
    state: &LoopState,
) -> Result<(Option<LoopFile>, Option<String>), LoopError> {
    match loops.file(name, state) {
        Ok(file) => Ok((file, None)),
        Err(LoopError::Invalid(why)) => Ok((None, Some(why))),
        Err(error @ LoopError::Io { .. }) => Ok((None, Some(error.to_string()))),
        Err(error) => Err(error),
    }
}

/// A loop as its listing shows it, given the file it runs, or why its file
/// doesn't validate.
fn summary(
    loops: &Loops,
    read: &Read<'_>,
    name: &LoopName,
    state: &LoopState,
    (runs, invalid): (Option<&LoopFile>, Option<&str>),
    host: &Host,
    now: DateTime<Utc>,
) -> Result<(LoopSummary, LoopName), LoopError> {
    let (state_name, why) = state_name(state, invalid);
    let live = if let Some(live) = &state.live
        && let Some(wait) = loops.visible_wait(read, &live.run)?
    {
        let (waits_on, until) = waits_on_of(wait);
        Some(LiveRun {
            run: live.run.clone().into(),
            since: live.at.clone(),
            waits_on,
            until,
        })
    } else {
        None
    };
    let mut open = Vec::new();
    for person in state.people.values() {
        let Some(wait) = loops.visible_wait(read, &person.run)? else {
            continue;
        };
        let (waits_on, until) = waits_on_of(wait);
        open.push(OpenRun {
            run: person.run.clone().into(),
            method: person.method.clone().into(),
            waits_on,
            until,
        });
    }
    let mut waiting = live
        .iter()
        .map(|live| live.waits_on)
        .chain(open.iter().map(|open| open.waits_on))
        .filter(|waits_on| *waits_on == WaitsOn::Person)
        .count();
    for wake in state.parked.values() {
        if loops.visible_wait(read, &wake.run)? == Some(RunWaits::Person) {
            waiting += 1;
        }
    }
    let startable = runs.is_some() && !state.invalid_file && name.path(loops.cwd()).exists();
    let (calls, brief, wakes_on) = match runs.map(said) {
        Some(ActsOn {
            calls,
            brief,
            wakes_on,
        }) => (Some(calls), brief, wakes_on),
        None => (None, None, Vec::new()),
    };
    let mut failing = failing(loops, read, name, state, &host.troubles)?;
    let (destination, message) = match loops.messages_to(name).and_then(|to| {
        let allowed = if &to == name {
            state.delivery_hold.is_none()
        } else {
            loops.state(read, &to)?.delivery_hold.is_none()
        };
        Ok((to, allowed))
    }) {
        Ok(route) => route,
        Err(error) => {
            failing.push(Failing {
                what: FailingWhat::Host,
                feed: None,
                since: state.started_at.clone().unwrap_or_else(|| stamp(now)),
                why: format!("Cannot determine where to send messages for {name}: {error}"),
            });
            (name.clone(), false)
        }
    };
    let proposals = state
        .proposals
        .values()
        .map(|pending| {
            let (outdated, error) = loops.proposal_status(read, name, state, pending)?;
            if let Some(error) = error {
                failing.push(Failing {
                    what: FailingWhat::Host,
                    feed: None,
                    since: pending.at.clone(),
                    why: format!("Cannot check proposal {}: {error}", pending.id),
                });
            }
            Ok(LoopProposal {
                id: pending.id.clone().into(),
                run: pending.run.clone().into(),
                at: pending.at.clone(),
                wakes_on: proposed_wakes(&pending.proposal),
                acts_on: acts_on(loops, read, &pending.proposal, &pending.revision)?,
                proposal: pending.proposal.clone(),
                outdated,
            })
        })
        .collect::<Result<_, LoopError>>()?;
    Ok((
        LoopSummary {
            name: name.as_str().into(),
            calls,
            brief,
            wakes_on,
            state: state_name,
            why,
            live,
            last: state
                .last()
                .map(|last| {
                    Ok::<_, LoopError>(LastRun {
                        run: last.run.clone().into(),
                        line: run_line(loops, read, name, &last.run)?,
                        at: last.at.clone(),
                        ending: last.ending.clone(),
                    })
                })
                .transpose()?,
            runs: run_counts(state),
            next_wake: loops
                .next(read, name, state, now)?
                .inspect(|next| read.observe_deadline((*next).into()))
                .map(stamp),
            retry_at: loops.retry_at(read, name, state, now)?.map(stamp),
            failing,
            notice: state.notices.last().map(notice),
            proposals,
            open,
            waiting: u32::try_from(waiting).unwrap_or(u32::MAX),
            can: can(
                state,
                startable,
                loops.conversation() == Some(name),
                message,
            ),
            goal: runs.and_then(|file| goal(state, file, now)),
            ends: runs.map(ends).transpose()?.flatten(),
        },
        destination,
    ))
}

/// When the loop's job is over, as its file writes it and the instant that
/// comes (§20).
fn ends(file: &LoopFile) -> Result<Option<LoopEnds>, LoopError> {
    Ok(file
        .ends
        .as_ref()
        .zip(file.end()?)
        .map(|(written, at)| LoopEnds {
            written: written.to_string().into(),
            at: stamp(at).into(),
        }))
}

/// The loop's goal, when its file has one: its words, and how its last
/// check came out, since when. A check of a goal edited since says nothing
/// of this one, which is then unchecked.
fn goal(state: &LoopState, file: &LoopFile, now: DateTime<Utc>) -> Option<LoopGoal> {
    let goal = file.goal.as_ref()?;
    let current = state.goal.of.as_deref() == Some(goal.digest().as_str());
    let last = state.goal.last.as_ref().filter(|_| current);
    Some(LoopGoal {
        says: goal.says.clone(),
        evaluator: goal.evaluator.to_string(),
        window: goal.window.to_string(),
        met: goal.met,
        revise: goal
            .revise
            .as_ref()
            .map(|method| format!("{}#{method}", file.calls.skill)),
        standing: match last.map(|last| last.decided) {
            _ if state.goal.admission.is_some() => GoalStanding::CouldntCheck,
            None => GoalStanding::Unchecked,
            Some(Some(VerdictAnswer::Met)) => GoalStanding::Met,
            Some(Some(VerdictAnswer::NotMet)) => GoalStanding::NotMet,
            Some(Some(VerdictAnswer::Inconclusive)) => GoalStanding::Inconclusive,
            Some(None) => GoalStanding::CouldntCheck,
        },
        since: last.and(state.goal.since.clone()),
        checked_at: last.map(|last| last.at.clone()),
        failures: last
            .map(|last| {
                last.failures
                    .iter()
                    .map(|failure| LoopGoalFailure {
                        criterion: failure.criterion.clone(),
                        expected: failure.expected.clone(),
                        actual: failure.actual.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        why: state
            .goal
            .admission
            .as_ref()
            .map(|delay| delay.why.clone())
            .or_else(|| last.and_then(|last| last.couldnt.clone())),
        checking: state
            .current_check()
            .map(|checking| checking.run.clone().into()),
        missed: state
            .goal
            .missed
            .as_ref()
            .filter(|_| current)
            .map(|missed| GoalWindow {
                from: missed.from.clone(),
                until: missed.until.clone(),
            }),
        next_check: (state.status == Status::Running && state.active_token().is_some())
            .then(|| Loops::check_due(state, file))
            .flatten()
            .filter(|due| {
                file.end()
                    .is_ok_and(|end| end.is_none_or(|end| (*due).max(now) < end))
            })
            .map(stamp),
    })
}

/// The same order drives the summary reason and Today's failure details.
/// The wake's retry and the evaluator's next check are independent clocks.
pub(crate) enum Failure<'a> {
    Setup,
    Admission(&'a crate::state::WakeDelay),
    Wake,
    Check(&'a crate::state::CheckDelay),
}

pub(crate) fn failure(state: &LoopState) -> Option<Failure<'_>> {
    if state
        .active
        .as_ref()
        .is_some_and(|r| state.setup.contains_key(r))
    {
        Some(Failure::Setup)
    } else if let Some(delay) = state.admission() {
        Some(Failure::Admission(delay))
    } else if state.couldnt.is_some() || state.failures > 0 {
        Some(Failure::Wake)
    } else {
        state.goal.admission.as_ref().map(Failure::Check)
    }
}

/// How the loop runs, and why when it isn't simply running or new. A
/// person's pause or stop outranks a file that doesn't validate, which
/// outranks a wake that couldn't run or failed.
pub(crate) fn state_name(
    state: &LoopState,
    invalid: Option<&str>,
) -> (LoopStateName, Option<String>) {
    match &state.status {
        Status::Stopped { why, .. } => (LoopStateName::Stopped, Some(why.clone())),
        Status::Paused { why, .. } => (LoopStateName::Paused, Some(why.clone())),
        _ if invalid.is_some() => (LoopStateName::NotReady, invalid.map(str::to_owned)),
        _ if state.invalid_file => (LoopStateName::NotReady, state.couldnt.clone()),
        Status::New => (LoopStateName::New, None),
        Status::Running => match failure(state) {
            Some(Failure::Setup) => (LoopStateName::CouldntRun, Some("Setup required".to_owned())),
            Some(Failure::Admission(_)) => (LoopStateName::CouldntRun, state.couldnt.clone()),
            Some(Failure::Wake) if state.couldnt.is_some() => {
                (LoopStateName::CouldntRun, state.couldnt.clone())
            }
            Some(Failure::Wake) => (LoopStateName::Failing, state.failed.as_ref().map(failed)),
            Some(Failure::Check(delay)) => (LoopStateName::CouldntRun, Some(delay.why.clone())),
            None => (LoopStateName::Running, None),
        },
    }
}

/// How the loop's latest runs ended, counted, from what its state keeps of
/// them; none before its first settles.
pub(crate) fn run_counts(state: &LoopState) -> Option<RunCounts> {
    let mut ended = BTreeMap::new();
    // Oldest first, so each outcome's last is its newest.
    for settled in &state.settled {
        let count = ended
            .entry(settled.ending.outcome().to_owned())
            .or_insert_with(|| EndedCount {
                count: 0,
                last: settled.at.clone(),
            });
        count.count += 1;
        count.last.clone_from(&settled.at);
    }
    let latest = state.settled.back()?;
    let held = state
        .settled
        .iter()
        .rev()
        .take_while(|settled| settled.ending.outcome() == latest.ending.outcome())
        .collect::<Vec<_>>();
    Some(RunCounts {
        of: u32::try_from(state.settled.len()).unwrap_or(u32::MAX),
        since: state.settled.front()?.at.clone(),
        ended,
        holding: Holding {
            outcome: latest.ending.outcome().to_owned(),
            count: u32::try_from(held.len()).unwrap_or(u32::MAX),
            since: held
                .last()
                .map_or_else(|| latest.at.clone(), |first| first.at.clone()),
        },
    })
}

/// Why a run failed, in its own words, else its outcome.
fn failed(ending: &Ending) -> String {
    match ending {
        Ending::Failed { why: Some(why), .. }
        | Ending::FailedAfterChange { why: Some(why), .. }
        | Ending::Unavailable { why: Some(why), .. }
        | Ending::Refused { reason: why, .. } => why.clone(),
        other => other.outcome().to_owned(),
    }
}

/// What a run that waits on `waits` waits on, as a view says it, and until
/// when when it's a time.
pub(crate) fn waits_on_of(waits: RunWaits) -> (WaitsOn, Option<String>) {
    match waits {
        RunWaits::Person => (WaitsOn::Person, None),
        RunWaits::Until(at) => (WaitsOn::Time, Some(stamp(at))),
        RunWaits::Reconciling => (WaitsOn::Reconciliation, None),
        RunWaits::Turn => (WaitsOn::Turn, None),
        RunWaits::Orphaned => (WaitsOn::Orphaned, None),
        RunWaits::Stranded => (WaitsOn::OlderRunx, None),
        // Driving it, answered and about to be driven, or its run ended
        // and no pass has settled it yet.
        RunWaits::Driving | RunWaits::Answered | RunWaits::Ended => (WaitsOn::Nothing, None),
    }
}

/// Each feed the loop can't read, and what the always-on runx can't do for
/// it: a feed the loop's record holds failing is shown once.
fn failing(
    loops: &Loops,
    read: &Read<'_>,
    name: &LoopName,
    state: &LoopState,
    troubles: &[Trouble],
) -> Result<Vec<Failing>, LoopError> {
    let mut failing = state
        .feeds_failing
        .iter()
        .map(|(feed, failing)| Failing {
            what: FailingWhat::Feed,
            feed: Some(feed.clone()),
            since: failing.since.clone(),
            why: failing.why.clone(),
        })
        .collect::<Vec<_>>();
    if let Some(since) = &state.delivery_hold {
        failing.push(Failing{what:FailingWhat::Host,feed:None,since:since.clone(),
            why:format!("Loop {name} has incompatible delivery identities. Reconcile its inbox against a stopped snapshot.")});
    }
    if !state.unbound_tokens.is_empty()
        && !state.removed
        && let Some(Ok(file)) = state.active_file()
    {
        for trigger in &file.on {
            if let crate::file::Trigger::Webhook { name: hook, .. } = trigger
                && let Some(since) = state.unbound_tokens.get(hook)
            {
                failing.push(Failing{what:FailingWhat::Host,feed:None,since:since.clone(),
                    why:format!("Webhook {hook} has no verified token for this file. Issue a new one with runx loop token {name} {hook}.")});
            }
        }
    }
    // A receipt warning can outlive settlement and the bounded list of
    // recent runs. Find its original admission in this loop lifetime.
    let mut owned = std::collections::BTreeSet::new();
    let location = runx_runtime::WorkspaceLocation::served(&loops.env, loops.cwd()).ok();
    let pending = troubles
        .iter()
        .filter(|issue| Some(&issue.location) == location.as_ref())
        .filter_map(|issue| issue.run.as_deref())
        .collect::<std::collections::BTreeSet<_>>();
    if !pending.is_empty() {
        loops.each_fact_after(read, name, state.last_removal, |_, fact| {
            if let crate::RecordEvent::Woke { run, .. } | crate::RecordEvent::Ran { run, .. } = fact
                && pending.contains(run.as_str())
            {
                owned.insert(run);
            }
            Ok(())
        })?;
    }
    for trouble in troubles.iter().filter(|trouble| {
        trouble.loop_name.as_deref() == Some(name.as_str())
            || trouble.run.as_ref().is_some_and(|run| owned.contains(run))
    }) {
        if location.as_ref() != Some(&trouble.location) {
            continue;
        }
        let what = if trouble.feed.is_some() {
            if !trouble.current_feed(state) {
                continue;
            }
            FailingWhat::Feed
        } else {
            FailingWhat::Host
        };
        failing.push(Failing {
            what,
            feed: trouble.feed.clone(),
            since: trouble.since.clone(),
            why: trouble.why.clone(),
        });
    }
    Ok(failing)
}

/// What a person may do with the loop at `state`, as its acts allow:
/// `startable` when its file, as written, validates. The conversation is
/// told things and nothing else: runx starts it each time.
fn can(state: &LoopState, startable: bool, conversation: bool, message: bool) -> Vec<LoopAction> {
    let mut can = Vec::new();
    if !conversation {
        if startable && (state.status != Status::Running || state.pending.is_some()) {
            can.push(LoopAction::Start);
        }
        if matches!(state.status, Status::Running | Status::Paused { .. }) {
            can.push(LoopAction::Stop);
        }
        if state.delivery_hold.is_none() {
            can.push(LoopAction::RunNow);
        }
    }
    if message {
        can.push(LoopAction::Message);
    }
    if state.can_retry() {
        can.push(LoopAction::Retry);
    }
    if state.can_skip() {
        can.push(LoopAction::Skip);
    }
    can
}

fn notice(notice: &Notice) -> LoopNotice {
    LoopNotice {
        id: notice.id.clone().into(),
        run: notice.run.clone().map(Into::into),
        text: notice.text.clone(),
        at: notice.at.clone(),
        action: notice.action.clone(),
    }
}

/// A level of memory a loop's file reads, as memory takes it.
fn memory_level(level: &crate::MemoryLevel) -> runx_contracts::views::LoopMemoryLevel {
    use runx_contracts::schema::NonEmptyString;
    use runx_contracts::views::MemoryLevel as Level;
    let named = |name: &str| NonEmptyString::new(name.to_owned());
    match level {
        crate::MemoryLevel::Personal => runx_contracts::views::LoopMemoryLevel {
            level: Level::Personal,
            brand: None,
            project: None,
        },
        crate::MemoryLevel::Workspace => runx_contracts::views::LoopMemoryLevel {
            level: Level::Workspace,
            brand: None,
            project: None,
        },
        crate::MemoryLevel::Brand(name) => runx_contracts::views::LoopMemoryLevel {
            level: Level::Brand,
            brand: named(name),
            project: None,
        },
        crate::MemoryLevel::Project(name) => runx_contracts::views::LoopMemoryLevel {
            level: Level::Project,
            brand: None,
            project: named(name),
        },
    }
}

/// The loop's file as it runs: each trigger with how far its events are
/// taken.
fn file_view(file: &LoopFile, state: &LoopState) -> Result<LoopFileView, LoopError> {
    let inputs: JsonObject = serde_json::from_value(serde_json::Value::Object(file.inputs.clone()))
        .map_err(|error| LoopError::Runtime(format!("the loop's inputs: {error}")))?;
    Ok(LoopFileView {
        calls: file.calls.to_string(),
        brief: file.brief.clone(),
        wakes_on: file
            .on
            .iter()
            .map(|trigger| Trigger {
                trigger: trigger.to_string(),
                feed: match trigger {
                    crate::Trigger::Feed { connector, feed } => {
                        let feed = format!("{connector}/{feed}");
                        Some(FeedRead {
                            read_up_to: state.cursors.get(&feed).cloned(),
                            feed,
                        })
                    }
                    _ => None,
                },
                webhook: match trigger {
                    crate::Trigger::Webhook { name, .. } => Some(Webhook {
                        name: name.clone(),
                        has_address: state.tokens.contains_key(name),
                    }),
                    _ => None,
                },
            })
            .collect(),
        inputs,
        authority: file.authority.clone(),
        // A day's limit shows only while it meters the loop's runs.
        per_day_usd: file
            .policy
            .spend
            .per_day_micro_usd()
            .and(file.policy.spend.per_day_usd),
        reads_memory: file.memory.read.iter().map(memory_level).collect(),
        keeps_memory: file
            .memory
            .keep
            .iter()
            .map(|kind| kind.as_str().to_owned())
            .collect(),
        memory_packages: file
            .memory
            .packages
            .iter()
            .map(|pattern| pattern.as_str().to_owned())
            .collect(),
        gives_commands: file.commands.give.clone(),
        writes_loops: file
            .commands
            .write
            .iter()
            .map(|name| name.as_str().to_owned())
            .collect(),
    })
}

/// Run `run` of a loop in one line: what it told the person, else what its
/// own record says of it.
pub(crate) fn run_line(
    loops: &Loops,
    read: &Read<'_>,
    name: &LoopName,
    run: &str,
) -> Result<Option<String>, LoopError> {
    loops.history(read, name)?.line_or_else(run, || {
        Ok(runx_runtime::run_record::glance(read, run)
            .map_err(|error| LoopError::Runtime(error.to_string()))?
            .line())
    })
}

/// What would wake a proposed new loop, or the loop a change proposes new
/// wakes for, each as a loop's wakes are said; one that doesn't parse, whose
/// proposal was refused as it was recorded, as its JSON.
pub(crate) fn proposed_wakes(proposal: &runx_contracts::loops::Proposal) -> Vec<String> {
    use runx_contracts::loops::Proposal;
    let on = match proposal {
        Proposal::NewLoop { on, .. } => on.clone(),
        Proposal::Change { on: Some(on), .. } => on.iter().map(|wake| wake.0.clone()).collect(),
        _ => return Vec::new(),
    };
    on.iter()
        .map(|wake| {
            let value = serde_json::to_value(wake).unwrap_or_default();
            crate::Trigger::parse(&value)
                .map_or_else(|_| value.to_string(), |trigger| trigger.to_string())
        })
        .collect()
}

/// The loop a start or a removal acts on, as the file the run read writes
/// it: from the loop's record, which keeps each revision it ran, else from
/// its file while that's still the one the run read.
pub(crate) fn acts_on(
    loops: &Loops,
    read: &Read<'_>,
    proposal: &runx_contracts::loops::Proposal,
    revision: &str,
) -> Result<Option<ActsOn>, LoopError> {
    use runx_contracts::loops::Proposal;
    let (Proposal::Start { target, .. } | Proposal::Remove { target, .. }) = proposal else {
        return Ok(None);
    };
    let Ok(name) = LoopName::new(target) else {
        return Ok(None);
    };
    let state = loops.state(read, &name)?;
    // A proposal keeps the target token. The archive keeps the actual
    // bytes by digest, including after another removal of the same name.
    let archived = |epoch| {
        state.revisions.iter().find_map(|(digest, (bytes, _))| {
            (crate::LoopState::token_at(epoch, digest) == revision).then_some(bytes)
        })
    };
    let mut saved = state.revisions.get(revision).map(|(bytes, _)| bytes);
    if saved.is_none() && state.last_removal != 0 {
        saved = archived(state.last_removal);
        if saved.is_none() {
            loops.each_fact_after(read, &name, 0, |placed, event| {
                if saved.is_none() && matches!(event, crate::records::RecordEvent::Removed { .. }) {
                    saved = archived(placed.version);
                }
                Ok(())
            })?;
        }
    }
    let bytes = match saved {
        Some(bytes) => bytes.as_bytes().to_vec(),
        None => match std::fs::read(name.path(loops.cwd())) {
            Ok(bytes) if state.revision_token(&crate::file::digest(&bytes)) == revision => bytes,
            _ => return Ok(None),
        },
    };
    Ok(LoopFile::parse(&bytes).ok().as_ref().map(said))
}

/// A loop's file in a loop summary's words: what it calls, its brief's first
/// line and what wakes it.
fn said(file: &LoopFile) -> ActsOn {
    ActsOn {
        calls: file.calls.to_string(),
        brief: file.brief.lines().next().map(str::to_owned),
        wakes_on: file.on.iter().map(ToString::to_string).collect(),
    }
}

/// A loop's file as written now, in its own words.
fn written_view(written: crate::WrittenFile) -> WrittenLoopFile {
    let field = |key: &str| written.document.get(key);
    let text = |key: &str| {
        field(key)
            .and_then(|value| value.as_str())
            .map(str::to_owned)
    };
    WrittenLoopFile {
        revision: written.revision.as_str().into(),
        calls: text("calls").map(runx_contracts::loops::CallsText),
        brief: text("brief"),
        authority: text("authority"),
        per_day_usd: written
            .document
            .pointer("/policy/spend/per_day_usd")
            .and_then(serde_json::Value::as_f64),
        inputs: field("inputs")
            .and_then(|inputs| serde_json::from_value(inputs.clone()).ok())
            .unwrap_or_default(),
        on: field("on")
            .and_then(|on| serde_json::from_value(on.clone()).ok())
            .unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use runx_contracts::loops::Proposal;

    type Tested = Result<(), Box<dyn std::error::Error>>;

    /// A proposed new loop's wakes are said as a loop's own are; one that
    /// doesn't parse stays its JSON.
    #[test]
    fn a_proposed_loops_wakes_are_said_in_runxs_words() -> Tested {
        let proposal: Proposal = serde_json::from_value(serde_json::json!({
            "kind": "new_loop", "calls": "./skills/tidy#count", "name": "notes-daily",
            "brief": "Count the notes once a day.", "why": "Enough.",
            "on": [{"every": "1d"}, {"at": "08:00", "days": ["mon"], "tz": "Australia/Hobart"}, {"every": "soon"}],
        }))?;
        assert_eq!(
            super::proposed_wakes(&proposal),
            [
                "every 1d",
                "at 08:00 on mon in Australia/Hobart",
                r#"{"every":"soon"}"#
            ]
        );
        Ok(())
    }
}
