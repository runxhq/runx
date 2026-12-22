//! Each loop's wakes over a range (`runx.schedule.v1`, control §6): as they
//! ran, from the loop's record, its inbox and each run's glance, and as its
//! clock and its runs' proposals will bring them. Today's chart and a loop's
//! days are drawn from it.

use chrono::{DateTime, Utc};
use runx_contracts::views::{
    AnswerMark, ComingWake, CouldntRun, LoopMessage, Position, RunWake, ScheduleLane,
    ScheduledWake, Span, WakeEnd, WakeKind, WakeUsage,
};

use crate::pass::stamp;
use crate::records::InboxEvent;
use crate::view::{position, runs, state_name, waits_on_of};
use crate::{LoopError, LoopName, Loops, Status, Trigger, clock};
use runx_runtime::Read;

/// The most of one clock trigger's wakes to come a lane shows: a range of
/// four weeks of a trigger every five minutes.
const COMING_BOUND: usize = 8_064;

/// The range a schedule covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub from: DateTime<Utc>,
    pub until: DateTime<Utc>,
}

impl Range {
    pub(crate) fn holds(&self, at: DateTime<Utc>) -> bool {
        self.from <= at && at < self.until
    }
}

/// Which of a loop's wakes to come a lane shows: each is worked out from
/// its clock's rule and its runs' proposals, so a lane asks only for what
/// it shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coming {
    /// None: the lane shows what ran.
    Nothing,
    /// Each in the lane's range.
    InRange,
    /// The first at or after `after` and before `until`, wherever the
    /// lane's range ends.
    First {
        after: DateTime<Utc>,
        until: DateTime<Utc>,
    },
}

/// Every loop of the workspace `loops` keeps as a lane over `range`, with
/// the wakes to come `coming` asks for, at the moment `read` reads, under
/// the name the workspace is shown by.
///
/// # Errors
///
/// Returns why a loop's record, its inbox or one of its runs couldn't be
/// read.
pub fn schedule_lanes(
    loops: &Loops,
    read: &Read<'_>,
    workspace: &str,
    range: Range,
    coming: Coming,
) -> Result<(Position, Vec<ScheduleLane>), LoopError> {
    let at = position(loops, read)?;
    let mut lanes = Vec::new();
    for name in loops.names(read)? {
        lanes.push(lane(loops, read, workspace, &name, range, coming)?);
    }
    Ok((at, lanes))
}

pub(crate) fn lane(
    loops: &Loops,
    read: &Read<'_>,
    workspace: &str,
    name: &LoopName,
    range: Range,
    coming: Coming,
) -> Result<ScheduleLane, LoopError> {
    let state = loops.state(read, name)?;
    let (file, invalid) = runs(loops, name, &state)?;
    let (state_name, _) = state_name(&state, invalid.as_deref());
    let since = stamp(range.from);
    let history = loops.history_since(read, name, &since)?;
    let in_range = |at: &str| instant(at).is_some_and(|at| range.holds(at));
    let couldnt = history
        .couldnt
        .iter()
        .filter(|(at, _)| in_range(at))
        .map(|(at, why)| CouldntRun {
            at: at.clone().into(),
            why: why.clone().into(),
        })
        .collect();
    let mut answers = history
        .answered
        .iter()
        .filter(|answer| in_range(&answer.at))
        .map(|answer| AnswerMark {
            at: answer.at.clone().into(),
            by: answer.by.clone(),
            run: None,
            said: if answer.accepted {
                "accepted"
            } else if answer.changes {
                "changes asked"
            } else {
                "declined"
            }
            .into(),
        })
        .collect::<Vec<_>>();
    let mut wakes = Vec::new();
    for woke in &history.runs {
        let started = instant(&woke.started);
        let ended = woke.ended.as_ref().and_then(|(at, _)| instant(at));
        if started.is_none_or(|started| started >= range.until)
            || ended.is_some_and(|ended| ended < range.from)
        {
            continue;
        }
        let glance = runx_runtime::run_record::glance(read, &woke.run)
            .map_err(|error| LoopError::Runtime(error.to_string()))?;
        for answer in &glance.answers {
            if in_range(&answer.at) {
                answers.push(AnswerMark {
                    at: answer.at.clone().into(),
                    by: answer.by.clone(),
                    run: Some(woke.run.clone().into()),
                    said: answer.said.label().into(),
                });
            }
        }
        // An open wake's run says what it waits on, and since when on the
        // person; an ended one waits on nothing.
        let (open, waiting_since) = match &woke.ended {
            Some(_) => (None, None),
            None => {
                let Some(standing) = loops.recorded_standing(read, &woke.run)? else {
                    continue;
                };
                let (waits, judged) = loops.waits(read, &standing)?;
                let since = glance
                    .waiting_since(
                        standing
                            .waiting
                            .iter()
                            .filter(|waited| {
                                loops.unanswered_for_person(waited, &standing, &judged)
                            })
                            .map(|waited| waited.address.as_str()),
                    )
                    .cloned();
                (Some(waits_on_of(waits).0), since)
            }
        };
        wakes.push(ScheduledWake {
            run: woke.run.clone().into(),
            line: history.line_or_else(&woke.run, || Ok::<_, LoopError>(glance.line()))?,
            woken_by: woke.woken_by.clone(),
            started: woke.started.clone().into(),
            late: woke.late.clone(),
            open,
            waiting_since,
            ended: woke.ended.clone().map(|(at, ending)| WakeEnd {
                at: at.into(),
                ending,
            }),
            waited: glance
                .waited
                .iter()
                .map(|(from, until)| Span {
                    from: from.clone().into(),
                    until: until.clone().into(),
                })
                .collect(),
            usage: (glance.model_calls > 0).then_some(WakeUsage {
                calls: glance.model_calls,
                tokens: glance.usage,
            }),
            calls: glance.calls,
            changed: glance.changed,
        });
    }
    answers.sort_by(|left, right| left.at.cmp(&right.at));
    let running = state.status == Status::Running && state.active_token().is_some();
    let (after, until, first) = match coming {
        Coming::Nothing => (range.until, range.until, false),
        Coming::InRange => (range.from, range.until, false),
        Coming::First { after, until } => (after, until, true),
    };
    // Nothing comes past the loop's end, which stops it (§20).
    let until = file
        .as_ref()
        .map(crate::LoopFile::end)
        .transpose()?
        .flatten()
        .map_or(until, |end| end.min(until));
    let mut coming = Vec::new();
    if running && after < until {
        let clocks = file
            .iter()
            .flat_map(|file| file.on.iter().filter(|trigger| trigger.is_clock()));
        for trigger in clocks {
            if let Some(frontier) = state.frontiers.get(&trigger.id()) {
                // A wake at `after` itself comes: the clock's rule names
                // the first strictly after the moment before it.
                let from = frontier
                    .covered_until
                    .max(after - chrono::Duration::milliseconds(1));
                coming.extend(clock_wakes(
                    trigger,
                    frontier.anchor,
                    from,
                    until,
                    if first { 1 } else { COMING_BOUND },
                ));
            }
        }
        for wake in state
            .wakes
            .values()
            .filter(|wake| after <= wake.at && wake.at < until)
        {
            coming.push(ComingWake {
                at: stamp(wake.at).into(),
                kind: WakeKind::Proposed,
                what: wake.why.clone().into(),
            });
        }
    }
    coming.sort_by(|left, right| left.at.cmp(&right.at));
    if first {
        coming.truncate(1);
    }
    // Its messages with how each is answered: those it took, and those said
    // about it that the conversation took.
    let mut messages = Vec::new();
    let mut inboxes = vec![(name.clone(), false)];
    if let Some(conversation) = loops
        .conversation()
        .filter(|conversation| *conversation != name)
    {
        inboxes.push((conversation.clone(), true));
    }
    for (inbox, about_only) in inboxes {
        let history = loops.history_since(read, &inbox, &since)?;
        let mut answers = crate::conversation::answers_in(&inbox, &history);
        for message in &history.messages {
            if let InboxEvent::Message {
                identity,
                by,
                text,
                about,
                run,
                ..
            } = &message.event
                && (!about_only || about.as_deref() == Some(name.as_str()))
                && in_range(&message.at)
            {
                messages.push(LoopMessage {
                    id: identity.clone().into(),
                    at: message.at.clone().into(),
                    by: by.clone(),
                    text: text.clone(),
                    about: about.clone().map(Into::into),
                    run: run.clone().map(Into::into),
                    answer: answers.remove(&message.version),
                });
            }
        }
    }
    messages.sort_by(|left, right| left.at.cmp(&right.at));
    Ok(ScheduleLane {
        workspace: workspace.into(),
        name: name.as_str().into(),
        calls: file.as_ref().map(|file| file.calls.to_string()),
        state: state_name,
        listens: running
            && file.as_ref().is_some_and(|file| {
                file.on.iter().any(|trigger| {
                    matches!(trigger, Trigger::Feed { .. } | Trigger::Webhook { .. })
                })
            }),
        wakes,
        couldnt,
        coming,
        answers,
        messages,
    })
}

/// Run `run`, started at `started`, among the loops of the workspace `loops`
/// keeps, at the moment `read` reads, from one read of each loop's history:
/// the wake it ran, shown as `workspace`, none for a run outside every loop;
/// and its line by the one rule of it: what the loop's run told the person,
/// when it told them anything, else `otherwise`, the line its own record
/// gives. Once the run's loop has recorded it settled, what's read here
/// can't move: a loop records nothing of a run after it settles, so what
/// its loops record later, of other runs, tells no one watching this one.
///
/// # Errors
///
/// Returns why a loop's record or its inbox couldn't be read.
pub fn run_wake(
    loops: &Loops,
    read: &Read<'_>,
    workspace: &str,
    run: &str,
    started: &str,
    otherwise: Option<String>,
) -> Result<(Option<RunWake>, Option<String>), LoopError> {
    let (found, noted) = runx_runtime::noting(move || {
        for name in loops.names(read)? {
            let history = loops.history_since(read, &name, started)?;
            if let Some(woke) = history.run(run) {
                let wake = RunWake {
                    workspace: workspace.into(),
                    loop_name: name.as_str().into(),
                    woken_by: woke.woken_by.clone(),
                    late: woke.late.clone(),
                };
                let line = history.line_or_else(run, || Ok::<_, LoopError>(otherwise))?;
                return Ok((Some(wake), line, woke.ended.is_some()));
            }
        }
        Ok((None, otherwise, false))
    });
    if !matches!(found, Ok((_, _, true))) {
        noted.keep();
    }
    found.map(|(wake, line, _)| (wake, line))
}

/// The first `most` occurrences of clock `trigger` after `after` and before
/// `until`.
fn clock_wakes(
    trigger: &Trigger,
    anchor: DateTime<Utc>,
    after: DateTime<Utc>,
    until: DateTime<Utc>,
    most: usize,
) -> Vec<ComingWake> {
    let mut coming = Vec::new();
    let mut at = after;
    while coming.len() < most {
        match clock::next_after(trigger, anchor, at) {
            Some(next) if next < until => {
                coming.push(ComingWake {
                    at: stamp(next).into(),
                    kind: WakeKind::Clock,
                    what: trigger.to_string().into(),
                });
                at = next;
            }
            _ => break,
        }
    }
    coming
}

fn instant(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}
