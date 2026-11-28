//! A loop's history as its views read it (the workspace model's one owner of
//! it): each run a wake or a person started, what woke it and how it ended,
//! what each run told the person, what couldn't run, the answers the record
//! holds, and each message the person said, with the wake that took it. Held
//! as a model of the loop's record and inbox
//! ([`runx_runtime::kernel::read_model`]) and folded on as they move: what
//! woke a wake is read once, as its wake is folded, since its batch is
//! committed before it.

use std::collections::BTreeMap;
use std::sync::Arc;

use runx_contracts::Actor;
use runx_contracts::loops::Proposal;
use runx_contracts::views::{Late, WakeKind, WokenBy};
use runx_runtime::KernelStore;
use runx_runtime::kernel::read_model::{Reducer, pull};

use crate::records::{Ending, GoalRun, InboxEvent, RecordEvent};
use crate::{LoopError, LoopName, Loops};

/// A loop's history, folded through a version of its record and of its
/// inbox.
#[derive(Clone, Debug, Default)]
pub(crate) struct History {
    record_at: u64,
    inbox_at: u64,
    /// Each run the loop started, in the order it started.
    pub(crate) runs: Vec<Woke>,
    /// What each run told the person, as it was told: its latest notice or
    /// reply that wasn't refused.
    pub(crate) told: BTreeMap<String, Told>,
    /// Each wake that couldn't run: when, and why.
    pub(crate) couldnt: Vec<(String, String)>,
    /// Each proposal a run made that wasn't refused, in the record's order.
    pub(crate) proposed: Vec<Proposed>,
    /// Each answer to a proposal, in the record's order.
    pub(crate) answered: Vec<Answered>,
    /// Each message the person said to it, by its inbox version, with when.
    pub(crate) messages: Vec<(u64, String, InboxEvent)>,
    retried: Retried,
}

/// A run a wake or a person started, as the record has it so far.
#[derive(Clone, Debug)]
pub(crate) struct Woke {
    pub(crate) run: String,
    pub(crate) started: String,
    /// The inbox events it took, `from` to `through`; none for a person's
    /// run of a method.
    pub(crate) batch: Option<(u64, u64)>,
    /// What woke it, and when a clock that woke it late was due.
    pub(crate) woken_by: WokenBy,
    pub(crate) late: Option<Late>,
    pub(crate) ended: Option<(String, Ending)>,
}

/// A proposal a run made.
#[derive(Clone, Debug)]
pub(crate) struct Proposed {
    pub(crate) at: String,
    pub(crate) run: String,
    pub(crate) id: String,
    /// The revision of the loop's file the run read.
    pub(crate) revision: String,
    pub(crate) proposal: Proposal,
}

/// A person's answer to a proposal.
#[derive(Clone, Debug)]
pub(crate) struct Answered {
    pub(crate) at: String,
    pub(crate) by: Actor,
    pub(crate) id: String,
    pub(crate) accepted: bool,
    pub(crate) words: Option<String>,
}

/// What a run told the person: its latest notice or reply, and its reply
/// to what the person said, each with when.
#[derive(Clone, Debug, Default)]
pub(crate) struct Told {
    pub(crate) latest: (String, String),
    pub(crate) reply: Option<(String, String)>,
}

impl History {
    /// The run `run`, when the loop started it.
    pub(crate) fn run(&self, run: &str) -> Option<&Woke> {
        self.runs.iter().rev().find(|woke| woke.run == run)
    }

    /// What run `run` told the person, in its first line.
    pub(crate) fn line(&self, run: &str) -> Option<String> {
        self.told
            .get(run)
            .and_then(|told| runx_runtime::run_record::first_line(&told.latest.1))
    }
}

/// Who asked for the loop's next wake by retrying its failed batch, as its
/// record says it in order: a retry is a `Resumed` alone, and the next
/// `Woke` is the run it asked for. A skip's `Resumed` follows its `Skipped`
/// and retries nothing.
#[derive(Clone, Debug, Default)]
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

impl Loops {
    /// Loop `name`'s history, as its record and inbox hold it now.
    ///
    /// # Errors
    ///
    /// Returns why its record or its inbox couldn't be read.
    pub(crate) fn history(&self, name: &LoopName) -> Result<Arc<History>, LoopError> {
        let (_, host) = self.streams.identity();
        pull(
            &Histories { loops: self },
            self.streams.store(),
            &(host, name.as_str().to_owned()),
            self.held_models(),
        )
    }
}

/// The reducer of a loop's history, by its host's kind and its name.
struct Histories<'a> {
    loops: &'a Loops,
}

impl Reducer for Histories<'_> {
    const NAME: &'static str = "loops.history";
    type Key = (String, String);
    type Model = History;
    type Error = LoopError;

    fn advance(
        &self,
        _store: &Arc<KernelStore>,
        (_, name): &(String, String),
        history: &mut History,
        _from: u64,
        _to: u64,
    ) -> Result<(), LoopError> {
        let name = LoopName::new(name)?;
        let loops = self.loops;
        let History {
            inbox_at, messages, ..
        } = history;
        loops.each_inbox_after(&name, *inbox_at, |version, at, event| {
            *inbox_at = (*inbox_at).max(version);
            if matches!(event, InboxEvent::Message { .. }) {
                messages.push((version, at.to_owned(), event));
            }
        })?;
        let mut facts = Vec::new();
        loops.each_fact_after(&name, history.record_at, |version, event| {
            facts.push((version, event));
        })?;
        for (version, event) in facts {
            history.record_at = history.record_at.max(version);
            history.retried.see(&event);
            match event {
                RecordEvent::Proposed {
                    run,
                    revision,
                    id,
                    proposal,
                    refused: None,
                    at,
                } => {
                    match &proposal {
                        Proposal::Notice { text, .. } => {
                            history.told.entry(run.clone()).or_default().latest =
                                (at.clone(), text.clone());
                        }
                        Proposal::Reply { text } => {
                            let told = history.told.entry(run.clone()).or_default();
                            told.latest = (at.clone(), text.clone());
                            told.reply = Some((at.clone(), text.clone()));
                        }
                        _ => {}
                    }
                    history.proposed.push(Proposed {
                        at,
                        run,
                        id,
                        revision,
                        proposal,
                    });
                }
                RecordEvent::Woke {
                    run,
                    from,
                    through,
                    at,
                    ..
                } => {
                    let (woken_by, late) =
                        woken_by(loops, &name, from, through, history.retried.by.take())?;
                    history.runs.push(Woke {
                        run,
                        started: at,
                        batch: Some((from, through)),
                        woken_by,
                        late,
                        ended: None,
                    });
                }
                RecordEvent::Ran {
                    run,
                    method,
                    by,
                    at,
                    goal,
                    ..
                } => {
                    history.runs.push(Woke {
                        run,
                        started: at,
                        batch: None,
                        woken_by: WokenBy {
                            kind: if matches!(goal, Some(GoalRun::Check { .. })) {
                                WakeKind::Check
                            } else {
                                WakeKind::Person
                            },
                            name: Some(method),
                            by: Some(by),
                            events: 0,
                            retried_by: None,
                        },
                        late: None,
                        ended: None,
                    });
                }
                RecordEvent::Settled {
                    run, ending, at, ..
                } => {
                    if let Some(woke) = history.runs.iter_mut().rev().find(|woke| woke.run == run) {
                        woke.ended = Some((at, ending));
                    }
                }
                RecordEvent::Couldnt { why, at, .. } => history.couldnt.push((at, why)),
                RecordEvent::Answered {
                    id,
                    accepted,
                    by,
                    words,
                    at,
                    ..
                } => history.answered.push(Answered {
                    at,
                    by,
                    id,
                    accepted,
                    words,
                }),
                _ => {}
            }
        }
        Ok(())
    }
}

/// What woke the wake that took loop `name`'s inbox events `from` to
/// `through`: the first of them and how many it took, and, for a clock wake
/// that came late, when it was due and why; `retried_by` retried the failed
/// batch it runs again.
fn woken_by(
    loops: &Loops,
    name: &LoopName,
    from: u64,
    through: u64,
    retried_by: Option<Actor>,
) -> Result<(WokenBy, Option<Late>), LoopError> {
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
    let (kind, named, by) = match events.first().map(|(_, event)| event) {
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
            name: named,
            by,
            events: u32::try_from(events.len()).unwrap_or(u32::MAX),
            retried_by,
        },
        late,
    ))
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
