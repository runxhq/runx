//! One workspace's part of the person's day (`runx.today.v1`, control §6
//! and §8): every run of it that waits on the person, the proposals that
//! wait on them, what its loops need that isn't there, which fail or are
//! overdue, what runs told the person since they last looked, and what wakes
//! next. The host merges each workspace's part into the day.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};
use runx_contracts::schema::NonEmptyString;
use runx_contracts::views::{
    Changed, DayTally, Decided, DecidedWhat, FailingLoop, LoopProposal, LoopStateName, NextWake,
    Overdue, RunAfter, RunCall, RunRound, RunStep, ScheduleLane, StrandedRun, Through, TodayView,
    TodayViewSchema, Unready, UnreadyWhat, WaitingProposal, WaitingRequest, WaitingRun,
};
use runx_contracts::{RunCallOutcome, RunOutcome, RunState, WaitedRequest};
use runx_runtime::run_record::{RunFilter, RunWaits, glance, list_runs, run_view};

use crate::pass::stamp;
use crate::records::Ending;
use crate::schedule::{Coming, Range, schedule_lanes};
use crate::view::position;
use crate::{Host, LoopError, LoopName, Loops, Status};
use runx_runtime::Read;

/// How long past its time a loop that hasn't woken is overdue.
const OVERDUE_AFTER: i64 = 120;
/// How far ahead the next wakes are looked for.
const NEXT_WITHIN_DAYS: i64 = 7;
/// Every paused run: the listing pages through the store, and none is left
/// out of what waits on the person, however many there are.
const PAUSED_RUNS: usize = usize::MAX;

/// The workspace `loops` keeps, shown as `workspace`, as its part of the
/// person's `day`, at `now`, with what they've seen up to.
///
/// # Errors
///
/// Returns why a loop's record, its inbox or a run couldn't be read.
pub fn today_part(
    loops: &Loops,
    read: &Read<'_>,
    workspace: &str,
    host: &Host,
    day: Range,
    seen_through: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Result<TodayView, LoopError> {
    let at = position(loops, read)?;
    let (_, listed) = crate::view::summaries(loops, read, host, now)?;
    // Whose a model's turn is reads the model's config, which no commit
    // moves: the day is read again as runx turns.
    // Which loop each open run is a run of.
    let mut runs_of: BTreeMap<String, String> = BTreeMap::new();
    let mut proposals = Vec::new();
    let mut failing = Vec::new();
    let mut overdue = Vec::new();
    let mut changed = Vec::new();
    let mut outages: Vec<Outage> = Vec::new();
    let mut running = 0_u32;
    for summary in &listed {
        let name = LoopName::new(summary.name.as_str())?;
        let state = loops.state(read, &name)?;
        let loop_name = summary.name.clone();
        for wake in state.open_wakes() {
            runs_of.insert(wake.run.clone(), loop_name.to_string());
            if loops.visible_wait(read, &wake.run)? == Some(RunWaits::Driving) {
                running += 1;
            }
        }
        for open in &summary.open {
            runs_of.insert(open.run.to_string(), loop_name.to_string());
        }
        proposals.extend(summary.proposals.iter().map(|proposal| WaitingProposal {
            notice: notice(
                "proposal",
                &[workspace, loop_name.as_str(), proposal.id.as_str()],
            ),
            workspace: workspace.into(),
            loop_name: loop_name.clone(),
            proposal: proposal.clone(),
        }));
        // A loop runx paused waits on the person as much as a failing one.
        // One paused on its run's done waits among the proposals: it isn't
        // failing (§20).
        if matches!(
            summary.state,
            LoopStateName::Failing | LoopStateName::CouldntRun | LoopStateName::Paused
        ) && state.asks().is_none()
        {
            use crate::view::Failure;
            let selected = state.decision().or_else(|| state.next_batch());
            let wake_since = selected
                .map(|batch| batch.since.clone())
                .or_else(|| state.troubled_since.clone())
                .or_else(|| state.last().map(|last| last.at.clone()))
                .unwrap_or_else(|| stamp(now));
            let wake_count = state.failures.max(state.outages);
            let (since, in_a_row, retry_at) = if summary.state == LoopStateName::Paused
                && let Some(delay) = state.admission_for(0)
            {
                (stamp(delay.since), delay.attempts, None)
            } else if summary.state == LoopStateName::Paused {
                (
                    wake_since,
                    if state.decision().is_some() || wake_count > 0 {
                        wake_count
                    } else {
                        state.goal.missed_in_a_row
                    },
                    None,
                )
            } else {
                match crate::view::failure(&state) {
                    Some(Failure::Check(delay)) => (
                        delay.since.clone(),
                        delay.attempts,
                        summary
                            .goal
                            .as_ref()
                            .and_then(|goal| goal.next_check.clone()),
                    ),
                    Some(Failure::Admission(delay)) => {
                        (stamp(delay.since), delay.attempts, summary.retry_at.clone())
                    }
                    Some(Failure::Setup) if let Some(delay) = state.admission() => {
                        (stamp(delay.since), delay.attempts, summary.retry_at.clone())
                    }
                    _ => (wake_since, wake_count, summary.retry_at.clone()),
                }
            };
            failing.push(FailingLoop {
                notice: notice("failing", &[workspace, loop_name.as_str(), &since]),
                workspace: workspace.into(),
                loop_name: loop_name.clone(),
                why: summary
                    .why
                    .clone()
                    .unwrap_or_else(|| "it failed".to_owned())
                    .into(),
                since: since.into(),
                in_a_row,
                retry_at,
                paused: summary.state == LoopStateName::Paused,
            });
        }
        for batch in state.batches.values().filter(|batch| batch.outages > 0) {
            let last = &batch.last;
            let Ending::Unavailable { why, model, .. } = &last.ending else {
                continue;
            };
            outages.push(Outage {
                loop_name: format!("{workspace}/{loop_name}"),
                why: why
                    .clone()
                    .unwrap_or_else(|| "its model didn't answer".to_owned()),
                at: last.at.clone(),
                model: model.clone(),
            });
        }
        // A loop due and not yet overdue is overdue once its mark comes.
        if state.status == Status::Running
            && state.live.is_none()
            && let Some(due) = summary.next_wake.as_deref().and_then(instant)
            && due + Duration::seconds(OVERDUE_AFTER) >= now
        {
            read.observe_deadline((due + Duration::seconds(OVERDUE_AFTER)).into());
        }
        if state.status == Status::Running
            && state.live.is_none()
            && let Some(due) = summary.next_wake.as_deref().and_then(instant)
            && due + Duration::seconds(OVERDUE_AFTER) < now
        {
            overdue.push(Overdue {
                workspace: workspace.into(),
                loop_name: loop_name.clone(),
                due: stamp(due).into(),
                why: if host.status.on {
                    "runx hasn't woken it yet"
                } else {
                    "runx is off"
                }
                .into(),
                queued: loops
                    .inbox_version(read, &name)?
                    .saturating_sub(state.position),
            });
        }
        let unseen =
            |at: &str| seen_through.is_none_or(|seen| instant(at).is_some_and(|at| at > seen));
        for notice in &state.notices {
            if unseen(&notice.at) {
                changed.push(Changed {
                    workspace: workspace.into(),
                    loop_name: loop_name.clone(),
                    run: notice.run.clone().map(Into::into),
                    at: notice.at.clone().into(),
                    text: notice.text.clone(),
                });
            }
        }
        // A reply is read in the conversation's thread: Today says in a line
        // what it answered, in the person's own words, never the reply again.
        if loops.conversation() == Some(&name) {
            // A reply can arrive days after the original message has left
            // history. Find the reply by settlement, then read its own batch.
            let history =
                loops.history_since(read, &name, &stamp(seen_through.unwrap_or(day.from)))?;
            for wake in &history.runs {
                let Some((at, _)) = history
                    .told
                    .get(&wake.run)
                    .and_then(|told| told.reply.as_ref())
                else {
                    continue;
                };
                let Some((from, through)) = wake.batch.filter(|_| unseen(at)) else {
                    continue;
                };
                let text = history.messages.iter().find_map(|msg| match &msg.event {
                    crate::records::InboxEvent::Message { text, by, .. }
                        if msg.version == from && by.is_person() =>
                    {
                        Some(text.clone())
                    }
                    _ => None,
                });
                let text = match text {
                    Some(text) => Some(text),
                    None => loops
                        .inbox_after(
                            read,
                            &name,
                            from - 1,
                            u32::try_from(through - from + 1).unwrap_or(u32::MAX),
                            u64::MAX,
                        )?
                        .into_iter()
                        .find_map(|(_, event)| match event {
                            crate::records::InboxEvent::Message { text, by, .. }
                                if by.is_person() =>
                            {
                                Some(text)
                            }
                            _ => None,
                        }),
                };
                if let Some(text) = text {
                    changed.push(Changed {
                        workspace: workspace.into(),
                        loop_name: loop_name.clone(),
                        run: Some(wake.run.clone().into()),
                        at: at.clone().into(),
                        text: format!(
                            "Replied to “{}”",
                            runx_runtime::run_record::first_line(&text).unwrap_or_default()
                        ),
                    });
                }
            }
        }
    }
    changed.sort_by(|left, right| right.at.cmp(&left.at));
    let unready = unready_models(outages);
    let (waiting, stranded) = waiting(loops, read, workspace, &runs_of)?;
    // The day's wakes, and each loop's next within the week ahead, asked
    // of its clock and its proposals.
    let coming = Coming::First {
        after: now,
        until: now + Duration::days(NEXT_WITHIN_DAYS),
    };
    let (_, lanes) = schedule_lanes(loops, read, workspace, day, coming)?;
    let decided = decided(loops, read, workspace, &lanes, day)?;
    let mut next = lanes
        .iter()
        .filter_map(|lane| {
            let coming = lane.coming.first()?;
            Some(NextWake {
                workspace: workspace.into(),
                loop_name: lane.name.clone(),
                at: coming.at.clone(),
                kind: coming.kind,
                what: coming.what.clone(),
            })
        })
        .collect::<Vec<_>>();
    next.sort_by(|left, right| left.at.cmp(&right.at));
    // The next wake shown is another once its time comes.
    if let Some(first) = next.first().and_then(|wake| instant(wake.at.as_str())) {
        read.observe_deadline(first.into());
    }
    // What the loops did: a check of a goal is none of their work.
    let ran = lanes
        .iter()
        .flat_map(|lane| &lane.wakes)
        .filter(|wake| wake.woken_by.kind != runx_contracts::views::WakeKind::Check)
        .filter(|wake| {
            wake.ended
                .as_ref()
                .and_then(|ended| instant(ended.at.as_str()))
                .is_some_and(|ended| day.from <= ended && ended < day.until)
        })
        .count();
    let tally = DayTally {
        waiting: count(
            waiting.iter().map(|run| run.requests.len()).sum::<usize>() + proposals.len(),
        ),
        running,
        unready: count(unready.len()),
        failing: count(failing.len()),
        overdue: count(overdue.len()),
        ran: count(ran),
    };
    Ok(TodayView {
        schema: TodayViewSchema::V1,
        at,
        now: stamp(now).into(),
        seen_through: seen_through.map(stamp),
        waiting,
        stranded,
        proposals,
        unready,
        failing,
        overdue,
        decided,
        changed,
        next,
        tally,
    })
}

/// What the person decided in `day`, newest first: each answer a run of the
/// workspace took from them, with how that run stands since, each run they
/// closed where it stood, and each answer to a change or a new loop a run
/// proposed. `lanes` are the loops' wakes over the day, whose runs they
/// name.
fn decided(
    loops: &Loops,
    read: &Read<'_>,
    workspace: &str,
    lanes: &[ScheduleLane],
    day: Range,
) -> Result<Vec<Decided>, LoopError> {
    let runtime =
        |error: runx_runtime::run_record::RunRecordError| LoopError::Runtime(error.to_string());
    let in_day = |at: &str| instant(at).is_some_and(|at| day.holds(at));
    // Each run a loop's wake started, with its loop and its line there.
    let mut of_loops = BTreeMap::new();
    // The runs the person may have decided in the day: those they answered
    // or closed in it.
    let mut answered = BTreeSet::new();
    for lane in lanes {
        for wake in &lane.wakes {
            of_loops.insert(wake.run.to_string(), (&lane.name, wake.line.as_ref()));
        }
        answered.extend(
            lane.answers
                .iter()
                .filter(|answer| in_day(answer.at.as_str()))
                .filter_map(|answer| answer.run.as_ref().map(ToString::to_string)),
        );
    }
    // A run that moved in the day may have been decided in it: one outside
    // any loop answered, and any run closed, which seals it as declined or
    // superseded. One started after the day ended can't have been, so a day
    // further back reads the runs of its own day, never every run since.
    let moved = list_runs(
        read,
        &loops.env,
        &loops.cwd,
        &RunFilter {
            moved_since: Some(stamp(day.from)),
            until: Some(stamp(day.until)),
            limit: Some(usize::MAX),
            ..RunFilter::default()
        },
    )
    .map_err(runtime)?;
    answered.extend(
        moved
            .runs
            .iter()
            .filter(|run| {
                !of_loops.contains_key(run.run_id.as_str())
                    || matches!(
                        run.outcome,
                        Some(RunOutcome::Declined | RunOutcome::Superseded)
                    )
            })
            .map(|run| run.run_id.to_string()),
    );
    let mut decided = Vec::new();
    for run_id in &answered {
        let glance = glance(read, run_id).map_err(runtime)?;
        let given = glance
            .answers
            .iter()
            .filter(|answer| answer.by.is_person() && in_day(&answer.at))
            .collect::<Vec<_>>();
        let closed = glance
            .closed
            .as_ref()
            .filter(|(at, by)| by.is_person() && in_day(at));
        if given.is_empty() && closed.is_none() {
            continue;
        }
        let Some(standing) = loops.recorded_standing(read, run_id)? else {
            continue;
        };
        let (loop_name, told) = of_loops.get(run_id).map_or((None, None), |(name, line)| {
            (Some((*name).clone()), line.cloned())
        });
        if let (Some((at, by)), Some(outcome)) = (closed, standing.run.outcome) {
            decided.push(Decided {
                workspace: workspace.into(),
                loop_name: loop_name.clone(),
                at: at.clone().into(),
                by: by.clone(),
                what: DecidedWhat::Close {
                    run: standing.run.run_id.clone(),
                    skill: standing.run.skill.clone(),
                    method: standing.run.method.clone(),
                    outcome,
                },
            });
        }
        let judged = runx_runtime::run_record::run_judged(read, &standing).map_err(runtime)?;
        let after = match (standing.run.state, standing.run.outcome) {
            (RunState::Sealed, Some(outcome)) => RunAfter::Ended {
                at: standing.run.updated_at.clone(),
                outcome,
                line: told.or_else(|| glance.line()),
                why: standing.run.why.as_ref().map(ToString::to_string),
            },
            _ if standing
                .waiting
                .iter()
                .any(|waited| loops.unanswered_for_person(waited, &standing, &judged)) =>
            {
                RunAfter::Waiting {}
            }
            _ => RunAfter::Running {},
        };
        for answer in given {
            let Some(request) = answer.request.clone() else {
                continue;
            };
            decided.push(Decided {
                workspace: workspace.into(),
                loop_name: loop_name.clone(),
                at: answer.at.clone().into(),
                by: answer.by.clone(),
                what: DecidedWhat::Answer {
                    run: standing.run.run_id.clone(),
                    skill: standing.run.skill.clone(),
                    method: standing.run.method.clone(),
                    waited: WaitedRequest {
                        address: answer.address.clone().into(),
                        request_digest: answer.request_digest.clone().into(),
                        request,
                        changes: false,
                    },
                    said: answer.said.label().into(),
                    value: answer.value.clone(),
                    after: after.clone(),
                },
            });
        }
    }
    for name in loops.names(read)? {
        let history = loops.history_since(read, &name, &stamp(day.from))?;
        for answer in history.answered.iter().filter(|answer| in_day(&answer.at)) {
            // An answer answers a proposal its record holds.
            let Some(proposed) = history
                .proposed
                .iter()
                .rev()
                .find(|proposed| proposed.id == answer.id)
            else {
                continue;
            };
            decided.push(Decided {
                workspace: workspace.into(),
                loop_name: Some(name.to_string().into()),
                at: answer.at.clone().into(),
                by: answer.by.clone(),
                what: DecidedWhat::Proposal {
                    proposal: LoopProposal {
                        id: answer.id.clone().into(),
                        run: proposed.run.clone().into(),
                        at: proposed.at.clone(),
                        wakes_on: crate::view::proposed_wakes(&proposed.proposal),
                        acts_on: crate::view::acts_on(
                            loops,
                            read,
                            &proposed.proposal,
                            &proposed.revision,
                        )?,
                        proposal: proposed.proposal.clone(),
                        outdated: false,
                    },
                    accepted: answer.accepted,
                    words: answer.words.clone(),
                    changes: answer.changes,
                },
            });
        }
    }
    decided.sort_by(|left, right| right.at.cmp(&left.at));
    Ok(decided)
}

/// A loop its model stopped: the loop, why, when, and the model its run
/// last called.
struct Outage {
    loop_name: String,
    why: String,
    at: String,
    model: Option<String>,
}

/// Each model unready, as its runs recorded it, since the loops it stops
/// first found it so: one line a model, naming the loops it stops.
fn unready_models(outages: Vec<Outage>) -> Vec<Unready> {
    let mut by_model: BTreeMap<String, Vec<Outage>> = BTreeMap::new();
    for outage in outages {
        let model = outage
            .model
            .clone()
            .unwrap_or_else(|| "the model".to_owned());
        by_model.entry(model).or_default().push(outage);
    }
    by_model
        .into_iter()
        .map(|(model, outages)| Unready {
            what: UnreadyWhat::Model,
            name: model.into(),
            why: outages[0].why.clone().into(),
            since: outages
                .iter()
                .map(|outage| outage.at.clone())
                .min()
                .unwrap_or_default()
                .into(),
            loops: outages
                .into_iter()
                .map(|outage| outage.loop_name)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .map(Into::into)
                .collect(),
        })
        .collect()
}

/// Every run of the workspace paused on the person, each with its requests
/// in full, when it began waiting on each, what the model said asking, and
/// the calls before it; and apart, each paused run an earlier runx started
/// with an act under way, which waits on the person only to close it.
fn waiting(
    loops: &Loops,
    read: &Read<'_>,
    workspace: &str,
    runs_of: &BTreeMap<String, String>,
) -> Result<(Vec<WaitingRun>, Vec<StrandedRun>), LoopError> {
    let runtime =
        |error: runx_runtime::run_record::RunRecordError| LoopError::Runtime(error.to_string());
    let listing = list_runs(
        read,
        &loops.env,
        &loops.cwd,
        &RunFilter {
            state: Some("paused".to_owned()),
            limit: Some(PAUSED_RUNS),
            ..RunFilter::default()
        },
    )
    .map_err(runtime)?;
    let mut waiting = Vec::new();
    let mut stranded = Vec::new();
    for entry in listing.runs {
        let run_id = entry.run_id.to_string();
        let Some(standing) = loops.recorded_standing(read, &run_id)? else {
            continue;
        };
        let judged = runx_runtime::run_record::run_judged(read, &standing).map_err(runtime)?;
        if let Some(older) = &judged.stranded {
            stranded.push(StrandedRun {
                workspace: workspace.into(),
                loop_name: runs_of.get(&run_id).map(|name| name.clone().into()),
                run: standing.run.run_id.clone(),
                skill: standing.run.skill.clone(),
                method: standing.run.method.clone(),
                started_by: older.started_by.clone().into(),
                why: older.why.clone().into(),
                since: standing.run.updated_at.clone(),
            });
            continue;
        }
        // The person is asked what's theirs that no answer of theirs waits
        // for a driver on: one they answered isn't asked again.
        let asked = standing
            .waiting
            .iter()
            .filter(|waited| loops.unanswered_for_person(waited, &standing, &judged))
            .cloned()
            .collect::<Vec<_>>();
        if asked.is_empty() {
            continue;
        }
        let glance = glance(read, &run_id).map_err(runtime)?;
        let view = run_view(read, &loops.env, &loops.cwd, &run_id).map_err(runtime)?;
        let mut requests = asked
            .into_iter()
            .map(|waited| {
                request(
                    workspace,
                    &run_id,
                    waited,
                    &glance.asked,
                    &view.steps,
                    &standing.run.updated_at,
                )
            })
            .collect::<Vec<_>>();
        requests.sort_by(|left, right| left.since.cmp(&right.since));
        waiting.push(WaitingRun {
            workspace: workspace.into(),
            loop_name: runs_of.get(&run_id).map(|name| name.clone().into()),
            run: standing.run.run_id.clone(),
            skill: standing.run.skill.clone(),
            method: standing.run.method.clone(),
            requests,
        });
    }
    waiting.sort_by(|left, right| left.requests[0].since.cmp(&right.requests[0].since));
    stranded.sort_by(|left, right| left.since.cmp(&right.since));
    Ok((waiting, stranded))
}

/// An item's notice: the digest of its kind and what makes it that item,
/// the same on every read while it stands. A request's run is part of it,
/// since a root run's request address is its id alone and two runs can ask
/// the same thing.
fn notice(kind: &str, identity: &[&str]) -> NonEmptyString {
    runx_contracts::sha256_prefixed(serde_json::json!([kind, identity]).to_string().as_bytes())
        .into()
}

/// `waited` of run `run_id` in `workspace`, with when the run began waiting
/// on it, and the round or step that asked.
fn request(
    workspace: &str,
    run_id: &str,
    waited: WaitedRequest,
    since: &BTreeMap<String, String>,
    steps: &[RunStep],
    updated_at: &str,
) -> WaitingRequest {
    let address = waited.address.to_string();
    let (said, trail, asking) = asked_by(steps, &address);
    WaitingRequest {
        notice: notice(
            "waits",
            &[workspace, run_id, &address, waited.request_digest.as_str()],
        ),
        since: since
            .get(&address)
            .cloned()
            .unwrap_or_else(|| updated_at.to_owned())
            .into(),
        waited,
        said,
        trail,
        through: asking.and_then(|call| match call.target {
            runx_contracts::CallTarget::Operation {
                requirement,
                operation,
            } => Some(Through {
                connector: requirement,
                operation,
            }),
            _ => None,
        }),
    }
}

/// What the model wrote in the round whose call waits at `address`, the
/// calls before that call in its round, or in its step when no round asked,
/// and the call itself.
fn asked_by(steps: &[RunStep], address: &str) -> (Option<String>, Vec<RunCall>, Option<RunCall>) {
    let waits_here = |call: &RunCall| {
        matches!(&call.outcome,
            RunCallOutcome::Pending { address: at, .. } | RunCallOutcome::Claimed { address: at, .. }
            if at.as_str() == address)
    };
    for step in steps.iter().rev() {
        for round in step.rounds.iter().rev() {
            if let Some(index) = round.calls.iter().position(waits_here) {
                return (
                    said(round),
                    round.calls[..index].to_vec(),
                    Some(round.calls[index].clone()),
                );
            }
        }
        if let Some(index) = step.calls.iter().position(waits_here) {
            return (
                None,
                step.calls[..index].to_vec(),
                Some(step.calls[index].clone()),
            );
        }
    }
    (None, Vec::new(), None)
}

fn said(round: &RunRound) -> Option<String> {
    round
        .model_calls
        .iter()
        .rev()
        .find_map(|call| call.text.clone())
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn instant(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}
