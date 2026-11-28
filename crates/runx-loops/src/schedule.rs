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

/// Every loop of the workspace `loops` keeps as a lane over `range`, under
/// the name the workspace is shown by.
///
/// # Errors
///
/// Returns why a loop's record, its inbox or one of its runs couldn't be
/// read.
pub fn schedule_lanes(
    loops: &Loops,
    workspace: &str,
    range: Range,
) -> Result<(Position, Vec<ScheduleLane>), LoopError> {
    let at = position(loops)?;
    let mut lanes = Vec::new();
    for name in loops.names()? {
        lanes.push(lane(loops, workspace, &name, range)?);
    }
    Ok((at, lanes))
}

pub(crate) fn lane(
    loops: &Loops,
    workspace: &str,
    name: &LoopName,
    range: Range,
) -> Result<ScheduleLane, LoopError> {
    let state = loops.state(name)?;
    let (file, invalid) = runs(loops, name, &state)?;
    let (state_name, _) = state_name(&state, invalid.as_deref());
    let history = loops.history(name)?;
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
        let glance = runx_runtime::run_record::glance(&loops.env, &loops.cwd, &woke.run)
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
                let standing =
                    runx_runtime::run_record::run_standing(&loops.env, &loops.cwd, &woke.run)
                        .map_err(|error| LoopError::Runtime(error.to_string()))?;
                let since = glance
                    .waiting_since(
                        standing
                            .waiting
                            .iter()
                            .filter(|waited| loops.persons(&waited.request, standing.run.driven))
                            .map(|waited| waited.address.as_str()),
                    )
                    .cloned();
                (Some(waits_on_of(loops.waits(&standing)?.0).0), since)
            }
        };
        wakes.push(ScheduledWake {
            run: woke.run.clone().into(),
            line: history.line(&woke.run).or_else(|| glance.line()),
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
        });
    }
    answers.sort_by(|left, right| left.at.cmp(&right.at));
    let running = state.status == Status::Running;
    // Nothing comes past the loop's end, which stops it (§20).
    let end = file
        .as_ref()
        .map(crate::LoopFile::end)
        .transpose()?
        .flatten()
        .unwrap_or(range.until);
    let mut coming = Vec::new();
    if running && let Some(file) = &file {
        for trigger in file.on.iter().filter(|trigger| trigger.is_clock()) {
            if let Some(frontier) = state.frontiers.get(&trigger.id()) {
                coming.extend(clock_wakes(
                    trigger,
                    frontier.anchor,
                    frontier.covered_until.max(range.from),
                    range.until.min(end),
                ));
            }
        }
    }
    if running {
        for wake in state
            .wakes
            .values()
            .filter(|wake| range.holds(wake.at) && wake.at < end)
        {
            coming.push(ComingWake {
                at: stamp(wake.at).into(),
                kind: WakeKind::Proposed,
                what: wake.why.clone().into(),
            });
        }
    }
    coming.sort_by(|left, right| left.at.cmp(&right.at));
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
        let history = loops.history(&inbox)?;
        let mut answers = crate::conversation::answers_in(&inbox, &history);
        for (version, at, event) in &history.messages {
            if let InboxEvent::Message {
                identity,
                by,
                text,
                about,
            } = event
                && (!about_only || about.as_deref() == Some(name.as_str()))
                && in_range(at)
            {
                messages.push(LoopMessage {
                    id: identity.clone().into(),
                    at: at.clone().into(),
                    by: by.clone(),
                    text: text.clone(),
                    about: about.clone().map(Into::into),
                    answer: answers.remove(version),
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

/// What run `run` of a loop told the person, its own line, when it told
/// them anything.
///
/// # Errors
///
/// Returns why a loop's record couldn't be read.
pub fn told(loops: &Loops, run: &str) -> Result<Option<String>, LoopError> {
    for name in loops.names()? {
        if let Some(line) = loops.history(&name)?.line(run) {
            return Ok(Some(line));
        }
    }
    Ok(None)
}

/// The loop wake run `run` of the workspace `loops` keeps is, shown as
/// `workspace`; none for a run outside every loop.
///
/// # Errors
///
/// Returns why a loop's record or its inbox couldn't be read.
pub fn wake_of(loops: &Loops, workspace: &str, run: &str) -> Result<Option<RunWake>, LoopError> {
    for name in loops.names()? {
        if let Some(woke) = loops.history(&name)?.run(run) {
            return Ok(Some(RunWake {
                workspace: workspace.into(),
                loop_name: name.as_str().into(),
                woken_by: woke.woken_by.clone(),
                late: woke.late.clone(),
            }));
        }
    }
    Ok(None)
}

/// The occurrences of clock `trigger` after `after` and before `until`.
fn clock_wakes(
    trigger: &Trigger,
    anchor: DateTime<Utc>,
    after: DateTime<Utc>,
    until: DateTime<Utc>,
) -> Vec<ComingWake> {
    let mut coming = Vec::new();
    let mut at = after;
    while coming.len() < COMING_BOUND {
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
