//! A loop's history as its views read it (the workspace model's one owner of
//! it): each run a wake or a person started, what woke it and how it ended,
//! what each run told the person, what couldn't run, the answers the record
//! holds, and each message the person said, with the wake that took it. Kept
//! as a model of the loop's record and inbox where the store keeps models
//! ([`runx_runtime::KernelStore::keep_models`]) and folded on as they move,
//! a page at a time: what woke a wake is read once, as its wake is folded, since its
//! batch is committed before it. It keeps its latest entries of each kind,
//! as many as `max.history_kept`; a view that asks for older ones has them
//! read from the record at its moment ([`Loops::history_since`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use runx_contracts::Actor;
use runx_contracts::loops::Proposal;
use runx_contracts::views::{Late, WakeKind, WokenBy};
use runx_runtime::{At, Read};

use crate::records::{Ending, GoalRun, InboxEvent, RecordEvent};
use crate::{LoopError, LoopName, Loops};

/// A loop's history, folded through a version of its record and of its
/// inbox.
#[derive(Clone, Debug, Default)]
pub(crate) struct History {
    /// Store sequence of the last removal, shared with inbox messages.
    pub(crate) last_removal: u64,
    record_at: u64,
    inbox_at: u64,
    /// Each run the loop started, in the order it started.
    pub(crate) runs: Vec<Woke>,
    /// What each run it holds told the person, as it was told: its latest
    /// notice or reply that wasn't refused.
    pub(crate) told: BTreeMap<String, Told>,
    /// Each wake that couldn't run: when, and why.
    pub(crate) couldnt: Vec<(String, String)>,
    /// Each proposal a run made that wasn't refused, in the record's order.
    pub(crate) proposed: Vec<Proposed>,
    /// Each answer to a proposal, in the record's order.
    pub(crate) answered: Vec<Answered>,
    /// What the person decided in each run's turns, by the run, oldest
    /// first (control.md 5c).
    pub(crate) decided: BTreeMap<String, Vec<runx_runtime::run_record::Decision>>,
    /// Each message the person said to it, in the inbox's order.
    pub(crate) messages: Vec<Message>,
    /// What it let go to keep within its bound; none while it holds all.
    pub(crate) let_go: Option<LetGo>,
    retried: Retried,
}

/// What a history let go to keep within its bound: the latest time among
/// what it let go, so a view that asks for anything at or before it reads
/// the record, and how many exchanges of the person's it let go, so the
/// conversation says how many came before what it holds.
#[derive(Clone, Debug, Default)]
pub(crate) struct LetGo {
    pub(crate) until: String,
    pub(crate) exchanges: usize,
}

/// A message the person said: its inbox version, its place in the store's
/// commit order, and when it was committed.
#[derive(Clone, Debug)]
pub(crate) struct Message {
    pub(crate) version: u64,
    pub(crate) sequence: u64,
    pub(crate) at: String,
    pub(crate) event: InboxEvent,
}

/// A run a wake or a person started, as the record has it so far.
#[derive(Clone, Debug)]
pub(crate) struct Woke {
    pub(crate) sequence: u64,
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
    // The wake can leave the bounded run list before its reply.
    pub(crate) origin: u64,
    pub(crate) through: u64,
    pub(crate) at: String,
    pub(crate) run: String,
    pub(crate) id: String,
    /// The revision of the loop's file the run read.
    pub(crate) revision: String,
    pub(crate) proposal: Proposal,
}

impl Proposed {
    pub(crate) fn exchange_since(&self, removal: u64) -> bool {
        (removal == 0 || self.origin > removal)
            && !matches!(
                self.proposal,
                Proposal::Wake { .. } | Proposal::Notice { .. }
            )
    }
}

/// A person's answer to a proposal.
#[derive(Clone, Debug)]
pub(crate) struct Answered {
    pub(crate) at: String,
    /// Its place in the store's commit order, which places it among the
    /// person's messages whatever their times say.
    pub(crate) sequence: u64,
    pub(crate) by: Actor,
    pub(crate) id: String,
    pub(crate) accepted: bool,
    pub(crate) words: Option<String>,
    /// Whether the words asked for the proposal again, changed.
    pub(crate) changes: bool,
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

    /// Run `run`'s line, by the one rule of it: what the run told the
    /// person, in its first line, when it told them anything, else what
    /// `otherwise` gives, the line its own record gives, read only then.
    pub(crate) fn line_or_else<E>(
        &self,
        run: &str,
        otherwise: impl FnOnce() -> Result<Option<String>, E>,
    ) -> Result<Option<String>, E> {
        match self
            .told
            .get(run)
            .and_then(|told| runx_runtime::run_record::first_line(&told.latest.1))
        {
            Some(line) => Ok(Some(line)),
            None => otherwise(),
        }
    }

    /// Whether it holds everything at and after `since`.
    fn holds_since(&self, since: &str) -> bool {
        self.let_go
            .as_ref()
            .is_none_or(|let_go| *let_go.until < *since)
    }

    /// Keep its latest `kept` entries of each kind, and what's told of the
    /// runs it keeps: what it lets go is said in `let_go`.
    fn keep(&mut self, kept: usize) {
        let mut let_go = self.let_go.take().unwrap_or_default();
        let until = |at: &str, let_go: &mut LetGo| {
            if *at > *let_go.until {
                let_go.until = at.to_owned();
            }
        };
        if self.runs.len() > kept {
            // Only completed runs count against the limit. An older open
            // run must not evict a newer decision before it settles.
            let mut over = self
                .runs
                .iter()
                .filter(|woke| woke.ended.is_some())
                .count()
                .saturating_sub(kept);
            self.runs.retain(|woke| match &woke.ended {
                Some((ended, _)) if over > 0 => {
                    over -= 1;
                    if woke.sequence > self.last_removal {
                        let_go.exchanges += self.decided.get(&woke.run).map_or(0, Vec::len);
                    }
                    until(ended, &mut let_go);
                    false
                }
                _ => true,
            });
            let held = self
                .runs
                .iter()
                .map(|woke| woke.run.as_str())
                .collect::<BTreeSet<_>>();
            self.told.retain(|run, _| held.contains(run.as_str()));
            // A run let go takes what the person decided in it along: what
            // the history holds of it is its whole.
            self.decided.retain(|run, _| held.contains(run.as_str()));
        }
        if self.couldnt.len() > kept {
            for (at, _) in self.couldnt.drain(..self.couldnt.len() - kept) {
                until(&at, &mut let_go);
            }
        }
        if self.proposed.len() > kept {
            // Historical views need recent facts, while a late retired
            // reply must not displace an exchange of the current loop.
            let recent = self.proposed.len() - kept;
            let since = self.last_removal;
            let earliest = self
                .proposed
                .iter()
                .enumerate()
                .rev()
                .filter(|(_, p)| p.exchange_since(since))
                .take(kept)
                .last()
                .map_or(recent, |(index, _)| index);
            let mut index = 0;
            self.proposed.retain(|p| {
                let exchange = p.exchange_since(since);
                let retain = index >= recent || (index >= earliest && exchange);
                index += 1;
                if !retain {
                    let_go.exchanges += usize::from(exchange);
                    until(&p.at, &mut let_go);
                }
                retain
            });
        }
        if self.answered.len() > kept {
            for answered in self.answered.drain(..self.answered.len() - kept) {
                let_go.exchanges +=
                    usize::from(self.last_removal == 0 || answered.sequence > self.last_removal);
                until(&answered.at, &mut let_go);
            }
        }
        if self.messages.len() > kept {
            for message in self.messages.drain(..self.messages.len() - kept) {
                let_go.exchanges +=
                    usize::from(self.last_removal == 0 || message.sequence > self.last_removal);
                until(&message.at, &mut let_go);
            }
        }
        self.let_go = (!let_go.until.is_empty()).then_some(let_go);
    }
}

/// Only an explicit retry of this range names the actor of its next wake.
/// A proposal answer, general resume and paired skip authorize no retry.
#[derive(Clone, Debug, Default)]
struct Retried {
    batches: BTreeMap<u64, Actor>,
    paired: Option<u64>,
    // Older serial records carried no batch on Resumed.
    serial: Option<(String, u64)>,
    failed: Option<u64>,
    paused: Option<u64>,
}

impl Retried {
    fn take(&mut self, from: u64) -> Option<Actor> {
        self.batches.remove(&from)
    }

    fn see(&mut self, version: u64, event: &RecordEvent) {
        let paired = self.paired == Some(version);
        match event {
            RecordEvent::Woke { from, run, .. } => {
                self.serial = Some((run.clone(), *from));
                self.failed = None;
                self.paused = None;
            }
            RecordEvent::Settled {
                run,
                ending,
                through,
                ..
            } => {
                if let Some((_, from)) = self.serial.take_if(|(id, _)| id == run) {
                    self.failed = (through.is_none() && !ending.moves()).then_some(from);
                }
            }
            RecordEvent::Paused { asks, .. } => {
                self.paused = self.failed.take().filter(|_| asks.is_none());
            }
            RecordEvent::Skipped { by, .. } if !by.is_person() && self.paused.is_some() => {}
            RecordEvent::Skipped { .. } => {
                self.failed = None;
                self.paused = None;
                self.paired = Some(version);
            }
            RecordEvent::Answered { .. } => self.paired = Some(version),
            RecordEvent::Started { .. } | RecordEvent::Stopped { .. } => {
                self.paused = None;
                self.failed = None;
            }
            RecordEvent::Resumed { by, .. } if !by.is_person() && self.paused.is_some() => {}
            RecordEvent::Resumed { by, batch, .. } => {
                let from = batch.or(self.paused.take());
                self.failed = None;
                if let Some(from) = from {
                    if paired {
                        self.batches.remove(&from);
                    } else if from > 0 {
                        self.batches.insert(from, by.clone());
                    }
                }
            }
            _ => {}
        }
    }
}

impl Loops {
    /// Loop `name`'s history at the moment `read` reads: its latest entries
    /// of each kind.
    ///
    /// # Errors
    ///
    /// Returns why its record or its inbox couldn't be read.
    pub(crate) fn history(
        &self,
        read: &Read<'_>,
        name: &LoopName,
    ) -> Result<Arc<History>, LoopError> {
        let host = self.streams.kind();
        read.model(
            "loops.history",
            (&[host.as_str()], name.as_str()),
            &format!("{host}/{}", name.as_str()),
            |read, history: &mut History| {
                fold(self, read, name, history, |_| true)?;
                history.keep(self.history_kept());
                Ok(())
            },
        )
    }

    /// Loop `name`'s history at the moment `read` reads, holding everything
    /// at and after `since`: what's kept, when it holds that, and else what
    /// the record holds since then, read from it now and kept for none.
    ///
    /// # Errors
    ///
    /// Returns why its record or its inbox couldn't be read.
    pub(crate) fn history_since(
        &self,
        read: &Read<'_>,
        name: &LoopName,
        since: &str,
    ) -> Result<Arc<History>, LoopError> {
        let kept = self.history(read, name)?;
        if kept.holds_since(since) {
            return Ok(kept);
        }
        let mut older = History::default();
        fold(self, read, name, &mut older, |at| *at >= *since)?;
        Ok(Arc::new(older))
    }

    /// How many entries of each kind a loop's history keeps.
    fn history_kept(&self) -> usize {
        let kept = runx_runtime::settings::Count::HistoryKept
            .read(&self.env)
            .unwrap_or_else(|_| runx_runtime::settings::Count::HistoryKept.default_count());
        usize::try_from(kept.get()).unwrap_or(usize::MAX)
    }
}

/// Fold loop `name`'s inbox and record after where `history` stands, as
/// `at` reads them, into it a page at a time, each entry whose time `keeps`
/// keeps, and what's told only of the runs it keeps.
fn fold(
    loops: &Loops,
    at: &impl At,
    name: &LoopName,
    history: &mut History,
    keeps: impl Fn(&str) -> bool,
) -> Result<(), LoopError> {
    let History {
        inbox_at, messages, ..
    } = history;
    loops.each_inbox_after(at, name, *inbox_at, |placed, event| {
        *inbox_at = (*inbox_at).max(placed.version);
        if matches!(event, InboxEvent::Message { .. }) && keeps(placed.at) {
            messages.push(Message {
                version: placed.version,
                sequence: placed.sequence,
                at: placed.at.to_owned(),
                event,
            });
        }
    })?;
    loops.each_fact_after(at, name, history.record_at, |placed, event| {
        history.record_at = history.record_at.max(placed.version);
        history.retried.see(placed.version, &event);
        match event {
            RecordEvent::Removed { .. } => {
                history.last_removal = placed.sequence;
                if let Some(omitted) = &mut history.let_go {
                    omitted.exchanges = 0;
                }
                history.retried = Retried::default();
            }
            RecordEvent::Proposed {
                run,
                revision,
                id,
                proposal,
                refused: None,
                at: when,
            } if keeps(&when) => {
                match &proposal {
                    Proposal::Notice { text, .. } => {
                        history.told.entry(run.clone()).or_default().latest =
                            (when.clone(), text.clone());
                    }
                    Proposal::Reply { text } => {
                        let told = history.told.entry(run.clone()).or_default();
                        told.latest = (when.clone(), text.clone());
                        told.reply = Some((when.clone(), text.clone()));
                    }
                    _ => {}
                }
                let wake = history.run(&run);
                let origin = wake.map_or(0, |wake| wake.sequence);
                let through = wake
                    .and_then(|wake| wake.batch)
                    .map_or(u64::MAX, |(_, through)| through);
                history.proposed.push(Proposed {
                    origin,
                    through,
                    at: when,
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
                at: when,
                ..
            } => {
                let retried_by = history.retried.take(from);
                // A run started before what's kept may still be open there:
                // it's held until its end says otherwise.
                {
                    let (woken_by, late) = woken_by(loops, at, name, from, through, retried_by)?;
                    history.runs.push(Woke {
                        sequence: placed.sequence,
                        run,
                        started: when,
                        batch: Some((from, through)),
                        woken_by,
                        late,
                        ended: None,
                    });
                }
            }
            RecordEvent::Ran {
                run,
                method,
                by,
                at: when,
                goal,
                ..
            } => {
                history.runs.push(Woke {
                    sequence: placed.sequence,
                    run,
                    started: when,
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
                run,
                ending,
                at: when,
                ..
            } => {
                if !keeps(&when) {
                    // It ended before what's kept: none of it is.
                    history.runs.retain(|woke| woke.run != run);
                } else if let Some(woke) =
                    history.runs.iter_mut().rev().find(|woke| woke.run == run)
                {
                    woke.ended = Some((when, ending));
                }
            }
            RecordEvent::Couldnt { why, at: when, .. } if keeps(&when) => {
                history.couldnt.push((when, why));
            }
            RecordEvent::Answered {
                id,
                accepted,
                by,
                words,
                changes,
                at: when,
                ..
            } if keeps(&when) => history.answered.push(Answered {
                at: when,
                sequence: placed.sequence,
                by,
                id,
                accepted,
                words,
                changes,
            }),
            RecordEvent::Decided {
                run,
                decisions,
                at: when,
            } if keeps(&when) => {
                history.decided.entry(run).or_default().extend(decisions);
            }
            _ => {}
        }
        Ok(())
    })
}

/// What woke the wake that took loop `name`'s inbox events `from` to
/// `through`: the first of them and how many it took, and, for a clock wake
/// that came late, when it was due and why; `retried_by` retried the failed
/// batch it runs again.
fn woken_by(
    loops: &Loops,
    at: &impl At,
    name: &LoopName,
    from: u64,
    through: u64,
    retried_by: Option<Actor>,
) -> Result<(WokenBy, Option<Late>), LoopError> {
    let count = u32::try_from(through.saturating_sub(from) + 1).unwrap_or(u32::MAX);
    let events = loops.inbox_after(at, name, from.saturating_sub(1), count, u64::MAX)?;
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
        Some(InboxEvent::Clock {
            identity,
            why: Some(why),
            ..
        }) if identity.starts_with("clock/") => (WakeKind::Clock, Some(why.clone()), None),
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
    use super::{Answered, History, Retried, Woke};
    use crate::records::{Ending, RecordEvent};
    use runx_contracts::Actor;
    use runx_contracts::views::{WakeKind, WokenBy};

    fn woke(run: &str, started: &str, ended: Option<&str>) -> Woke {
        Woke {
            sequence: 1,
            run: run.to_owned(),
            started: started.to_owned(),
            batch: None,
            woken_by: WokenBy {
                kind: WakeKind::Clock,
                name: None,
                by: None,
                events: 0,
                retried_by: None,
            },
            late: None,
            ended: ended.map(|at| {
                (
                    at.to_owned(),
                    Ending::Answered {
                        outcome: "completed".to_owned(),
                    },
                )
            }),
        }
    }

    /// A history keeps its latest entries of each kind within its bound,
    /// never an open run, and says what it let go: the latest time among
    /// it, so a view of anything at or before then reads the record, and
    /// how many of the person's exchanges it was.
    #[test]
    fn a_history_keeps_its_latest_never_an_open_run_and_says_what_it_let_go() {
        let at = |hour: u32| format!("2026-11-28T{hour:02}:00:00Z");
        let mut history = History {
            runs: vec![
                woke("run_open", &at(1), None),
                woke("run_a", &at(2), Some(&at(3))),
                woke("run_b", &at(4), Some(&at(5))),
                woke("run_c", &at(6), Some(&at(7))),
            ],
            answered: (0..3)
                .map(|n| Answered {
                    at: at(8 + n),
                    sequence: u64::from(n),
                    by: Actor::run("run_a"),
                    id: format!("proposal_{n}"),
                    accepted: true,
                    words: None,
                    changes: false,
                })
                .collect(),
            ..History::default()
        };
        assert!(history.holds_since(&at(0)), "it holds everything");
        history.keep(2);
        let runs = history
            .runs
            .iter()
            .map(|woke| woke.run.as_str())
            .collect::<Vec<_>>();
        assert_eq!(runs, ["run_open", "run_b", "run_c"], "the open run stays");
        assert_eq!(history.answered.len(), 2);
        let let_go = history
            .let_go
            .as_ref()
            .map(|let_go| (let_go.until.clone(), let_go.exchanges));
        assert_eq!(
            let_go,
            Some((at(8), 1)),
            "a run let go is let go by when it ended"
        );
        assert!(!history.holds_since(&at(8)));
        assert!(history.holds_since(&at(9)));
    }

    #[test]
    fn reverse_settlement_retains_the_same_completed_history_on_reopen() {
        let mut history = History {
            runs: vec![woke("older", "01", None), woke("later", "02", Some("03"))],
            ..History::default()
        };
        history.keep(1);
        assert_eq!(history.runs.len(), 2);
        history.runs[0] = woke("older", "01", Some("04"));
        history.keep(1);
        assert_eq!(history.runs.len(), 1);
        assert_eq!(history.runs[0].run, "later");
    }

    /// A retry names who gave it for the next wake alone; a skip's resume
    /// retries nothing.
    #[test]
    fn a_retry_names_its_giver_for_the_next_wake_and_a_skip_names_none() {
        let kam = Actor::person_at_terminal("kam".into());
        let at = "2026-11-22T10:00:00Z".to_owned();
        let resumed = RecordEvent::Resumed {
            batch: None,
            by: kam.clone(),
            at: at.clone(),
        };
        let mut retried = Retried::default();
        retried.see(1, &resumed);
        assert_eq!(retried.take(1), None);
        assert_eq!(retried.take(1), None, "the wake after it isn't the retry");
        let failure = [
            RecordEvent::Woke {
                run: "old".into(),
                from: 4,
                through: 6,
                revision: String::new(),
                reserved_micro_usd: 0,
                day: String::new(),
                at: at.clone(),
            },
            RecordEvent::Settled {
                run: "old".into(),
                ending: Ending::Failed {
                    outcome: "failed".into(),
                    why: None,
                },
                through: None,
                changed: false,
                spent_micro_usd: 0,
                retry_at: None,
                at: at.clone(),
            },
            RecordEvent::Paused {
                run: None,
                asks: None,
                why: "failed".into(),
                at: at.clone(),
            },
        ];
        for event in &failure {
            retried.see(1, event);
        }
        retried.see(1, &resumed);
        assert_eq!(retried.take(3), None);
        assert_eq!(retried.take(4), Some(kam.clone()));
        assert_eq!(retried.take(4), None);
        for event in &failure {
            retried.see(1, event);
        }
        retried.see(
            1,
            &RecordEvent::Skipped {
                through: 3,
                by: kam,
                at,
            },
        );
        retried.see(1, &resumed);
        assert_eq!(retried.take(1), None);
        assert_eq!(retried.take(4), None);
        let a = Actor::person_at_terminal("a".into());
        let b = Actor::person_at_terminal("b".into());
        let retry = |from, by| RecordEvent::Resumed {
            by,
            batch: Some(from),
            at: String::new(),
        };
        retried.see(
            1,
            &RecordEvent::Answered {
                id: "unrelated".into(),
                accepted: false,
                by: a.clone(),
                words: None,
                changes: false,
                writes: None,
                at: String::new(),
            },
        );
        retried.see(2, &retry(1, a.clone()));
        retried.see(2, &retry(2, b.clone()));
        assert_eq!(retried.take(3), None);
        assert_eq!(retried.take(2), Some(b));
        assert_eq!(retried.take(1), Some(a));
        assert_eq!(retried.take(1), None);
    }
}
