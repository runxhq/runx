//! Each loop's wakes over a range (`runx.schedule.v1`, control §6): as they
//! ran, from the loop's record, its inbox and each run's glance, and as its
//! clock and its runs' proposals will bring them. Today's chart and a loop's
//! days are drawn from it.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use runx_contracts::Actor;
use runx_contracts::loops::Proposal;
use runx_contracts::views::{
    AnswerMark, ComingWake, CouldntRun, Late, LoopMessage, Position, RunWake, ScheduleLane,
    ScheduledWake, Span, WakeEnd, WakeKind, WakeUsage, WokenBy,
};

use crate::pass::stamp;
use crate::records::{Ending, InboxEvent, RecordEvent};
use crate::view::{position, runs, state_name, waits_on};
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

/// A wake as the record has it so far.
struct Woke {
    run: String,
    started: String,
    /// The inbox events it took, `from` to `through`; none for a person's
    /// run of a method.
    batch: Option<(u64, u64)>,
    person: Option<(String, Actor)>,
    /// Whether it's a check of the loop's goal.
    check: bool,
    ended: Option<(String, Ending)>,
    /// Who retried the failed batch it runs again.
    retried_by: Option<Actor>,
}

/// Who asked for the loop's next wake by retrying its failed batch, as its
/// record says it in order: a retry is a `Resumed` alone, and the next
/// `Woke` is the run it asked for. A skip's `Resumed` follows its `Skipped`
/// and retries nothing.
#[derive(Default)]
struct Retried {
    by: Option<Actor>,
    skipped: bool,
}

impl Retried {
    fn see(&mut self, event: &RecordEvent) {
        match event {
            RecordEvent::Skipped { .. } => self.skipped = true,
            RecordEvent::Resumed { by, .. } => {
                self.by = (!self.skipped).then(|| by.clone());
                self.skipped = false;
            }
            _ => {}
        }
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
    let mut order = Vec::new();
    let mut woke: BTreeMap<String, Woke> = BTreeMap::new();
    let mut couldnt = Vec::new();
    let mut answers = Vec::new();
    // What each run told the person, its own line.
    let mut told: BTreeMap<String, String> = BTreeMap::new();
    let mut retried = Retried::default();
    loops.each_fact(name, |_, event| {
        retried.see(&event);
        match event {
            RecordEvent::Proposed {
                run,
                proposal: Proposal::Notice { text, .. } | Proposal::Reply { text },
                ..
            } => {
                told.insert(run, text);
            }
            RecordEvent::Woke {
                run,
                from,
                through,
                at,
                ..
            } => {
                order.push(run.clone());
                woke.insert(
                    run.clone(),
                    Woke {
                        run,
                        started: at,
                        batch: Some((from, through)),
                        person: None,
                        check: false,
                        ended: None,
                        retried_by: retried.by.take(),
                    },
                );
            }
            RecordEvent::Ran {
                run,
                method,
                by,
                at,
                goal,
                ..
            } => {
                order.push(run.clone());
                woke.insert(
                    run.clone(),
                    Woke {
                        run,
                        started: at,
                        batch: None,
                        person: Some((method, by)),
                        check: matches!(goal, Some(crate::records::GoalRun::Check { .. })),
                        ended: None,
                        retried_by: None,
                    },
                );
            }
            RecordEvent::Settled {
                run, ending, at, ..
            } => {
                if let Some(woke) = woke.get_mut(&run) {
                    woke.ended = Some((at, ending));
                }
            }
            RecordEvent::Couldnt { why, at, .. }
                if instant(&at).is_some_and(|at| range.holds(at)) =>
            {
                couldnt.push(CouldntRun {
                    at: at.into(),
                    why: why.into(),
                });
            }
            RecordEvent::Answered {
                accepted, by, at, ..
            } if instant(&at).is_some_and(|at| range.holds(at)) => {
                answers.push(AnswerMark {
                    at: at.into(),
                    by,
                    run: None,
                    said: if accepted { "accepted" } else { "declined" }.into(),
                });
            }
            _ => {}
        }
    })?;
    let mut wakes = Vec::new();
    for run in &order {
        let Some(woke) = woke.remove(run) else {
            continue;
        };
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
            if instant(&answer.at).is_some_and(|at| range.holds(at)) {
                answers.push(AnswerMark {
                    at: answer.at.clone().into(),
                    by: answer.by.clone(),
                    run: Some(woke.run.clone().into()),
                    said: answer.said.label().into(),
                });
            }
        }
        let (woken_by, late) = woken_by(loops, name, &woke)?;
        wakes.push(ScheduledWake {
            run: woke.run.clone().into(),
            line: told
                .remove(&woke.run)
                .and_then(|text| runx_runtime::run_record::first_line(&text))
                .or_else(|| glance.line()),
            woken_by,
            started: woke.started.clone().into(),
            late,
            open: match &woke.ended {
                Some(_) => None,
                None => Some(waits_on(loops, &woke.run)?.0),
            },
            waiting_since: glance.waiting_since().cloned(),
            ended: woke.ended.map(|(at, ending)| WakeEnd {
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
        let thread = crate::conversation::thread(loops, &inbox)?;
        let mut answers = crate::conversation::answers_in(&inbox, &thread);
        for (version, at, event) in thread.messages {
            if let InboxEvent::Message {
                identity,
                by,
                text,
                about,
            } = event
                && (!about_only || about.as_deref() == Some(name.as_str()))
                && instant(&at).is_some_and(|at| range.holds(at))
            {
                messages.push(LoopMessage {
                    id: identity.into(),
                    at: at.into(),
                    by,
                    text,
                    about: about.map(Into::into),
                    answer: answers.remove(&version),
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

/// The loop wake run `run` of the workspace `loops` keeps is, shown as
/// `workspace`; none for a run outside every loop.
///
/// What run `run` of a loop told the person, its own line, when it told
/// them anything.
///
/// # Errors
///
/// Returns why a loop's record couldn't be read.
pub fn told(loops: &Loops, run: &str) -> Result<Option<String>, LoopError> {
    for name in loops.names()? {
        let mut found = None;
        loops.each_fact(&name, |_, event| {
            if let RecordEvent::Proposed {
                run: by,
                proposal: Proposal::Notice { text, .. } | Proposal::Reply { text },
                ..
            } = event
                && by == run
            {
                found = runx_runtime::run_record::first_line(&text);
            }
        })?;
        if found.is_some() {
            return Ok(found);
        }
    }
    Ok(None)
}

/// # Errors
///
/// Returns why a loop's record or its inbox couldn't be read.
pub fn wake_of(loops: &Loops, workspace: &str, run: &str) -> Result<Option<RunWake>, LoopError> {
    for name in loops.names()? {
        let mut found = None;
        let mut retried = Retried::default();
        loops.each_fact(&name, |_, event| {
            retried.see(&event);
            match event {
                RecordEvent::Woke {
                    run: woke,
                    from,
                    through,
                    at,
                    ..
                } => {
                    let retried_by = retried.by.take();
                    if woke == run {
                        found = Some(Woke {
                            run: woke,
                            started: at,
                            batch: Some((from, through)),
                            person: None,
                            check: false,
                            ended: None,
                            retried_by,
                        });
                    }
                }
                RecordEvent::Ran {
                    run: ran,
                    method,
                    by,
                    at,
                    goal,
                    ..
                } if ran == run => {
                    found = Some(Woke {
                        run: ran,
                        started: at,
                        batch: None,
                        person: Some((method, by)),
                        check: matches!(goal, Some(crate::records::GoalRun::Check { .. })),
                        ended: None,
                        retried_by: None,
                    });
                }
                _ => {}
            }
        })?;
        if let Some(woke) = found {
            let (woken_by, late) = woken_by(loops, &name, &woke)?;
            return Ok(Some(RunWake {
                workspace: workspace.into(),
                loop_name: name.as_str().into(),
                woken_by,
                late,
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

/// What woke `woke`: the first event of its batch and how many it took,
/// and, for a clock wake that came late, when it was due and why.
fn woken_by(
    loops: &Loops,
    name: &LoopName,
    woke: &Woke,
) -> Result<(WokenBy, Option<Late>), LoopError> {
    if let Some((method, by)) = &woke.person {
        return Ok((
            WokenBy {
                kind: if woke.check {
                    WakeKind::Check
                } else {
                    WakeKind::Person
                },
                name: Some(method.clone()),
                by: Some(by.clone()),
                events: 0,
                retried_by: None,
            },
            None,
        ));
    }
    let Some((from, through)) = woke.batch else {
        return Err(LoopError::Runtime(format!(
            "loop {name}'s run {} has no batch",
            woke.run
        )));
    };
    let count = u32::try_from(through.saturating_sub(from) + 1).unwrap_or(u32::MAX);
    let events = loops.inbox_after(name, from.saturating_sub(1), count, u64::MAX)?;
    let late = events.iter().find_map(|(_, event)| match event {
        InboxEvent::Clock {
            late: Some(_),
            due,
            away,
            ..
        } => Some(Late {
            due: due.clone().into(),
            away: away.clone(),
        }),
        _ => None,
    });
    let (kind, name, by) = match events.first().map(|(_, event)| event) {
        Some(InboxEvent::Clock { why: Some(why), .. }) => {
            (WakeKind::Proposed, Some(why.clone()), None)
        }
        Some(InboxEvent::Clock { .. }) | None => (WakeKind::Clock, None, None),
        Some(InboxEvent::Manual { by, .. }) => (WakeKind::Manual, None, Some(by.clone())),
        Some(InboxEvent::Message { by, .. }) => (WakeKind::Message, None, Some(by.clone())),
        Some(InboxEvent::Feed {
            connector, feed, ..
        }) => (WakeKind::Feed, Some(format!("{connector}/{feed}")), None),
        Some(InboxEvent::Gap {
            connector, feed, ..
        }) => (WakeKind::Gap, Some(format!("{connector}/{feed}")), None),
        Some(InboxEvent::Webhook { name, .. }) => (WakeKind::Webhook, Some(name.clone()), None),
    };
    Ok((
        WokenBy {
            kind,
            name,
            by,
            events: u32::try_from(events.len()).unwrap_or(u32::MAX),
            retried_by: woke.retried_by.clone(),
        },
        late,
    ))
}

fn instant(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::Retried;
    use crate::records::RecordEvent;
    use runx_contracts::Actor;

    /// A retry names who gave it for the next wake alone; a skip's resume
    /// retries nothing.
    #[test]
    fn a_retry_names_its_giver_for_the_next_wake_and_a_skip_names_none() {
        let kam = Actor::run("run_runx-agent_turn");
        let at = "2026-11-22T10:00:00Z".to_owned();
        let resumed = RecordEvent::Resumed {
            by: kam.clone(),
            at: at.clone(),
        };
        let mut retried = Retried::default();
        retried.see(&resumed);
        assert_eq!(retried.by.take(), Some(kam.clone()));
        assert_eq!(retried.by.take(), None, "the wake after it isn't the retry");
        retried.see(&RecordEvent::Skipped {
            through: 3,
            by: kam,
            at,
        });
        retried.see(&resumed);
        assert_eq!(retried.by, None);
    }
}
