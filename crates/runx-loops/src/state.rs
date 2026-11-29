//! A loop's state, a fold of its record (§5.1). Nothing about a loop is
//! kept anywhere else: not in a model's context, not in the UI.

use std::collections::{BTreeMap, VecDeque};

use chrono::{DateTime, Utc};
use runx_contracts::Actor;

use runx_contracts::VerdictAnswer;

use crate::records::{Action, Ending, GoalRun, Proposal, RecordEvent, Window};

/// Whether a loop runs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Status {
    /// Made, never started.
    #[default]
    New,
    Running,
    Paused {
        why: String,
        /// The proposal whose answer ends the pause: a run's `done` (§20).
        asks: Option<String>,
    },
    Stopped {
        why: String,
        by: Actor,
    },
}

/// The wake whose run works the loop's inbox: its events `from` to
/// `through`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Live {
    pub run: String,
    pub from: u64,
    pub through: u64,
    pub revision: String,
    pub at: String,
}

/// A feed the loop can't read now: why, and since when.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct FeedFailing {
    pub why: String,
    pub since: String,
}

/// A person's run on the loop (§10).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersonRun {
    pub run: String,
    pub method: String,
    pub by: Actor,
    pub revision: String,
}

/// How a run last settled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Last {
    pub run: String,
    pub ending: Ending,
    pub at: String,
}

/// A clock trigger's frontier: its occurrences are covered up to
/// `covered_until`, counted from `anchor`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frontier {
    pub revision: String,
    pub anchor: DateTime<Utc>,
    pub covered_until: DateTime<Utc>,
}

/// A wake a run proposed whose time hasn't come.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProposedWake {
    pub identity: String,
    pub at: DateTime<Utc>,
    pub why: String,
    pub run: String,
}

/// Something a run, or runx, told the person.
#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub id: String,
    /// The run that told it; none for an ending runx tells (§20).
    pub run: Option<String>,
    pub text: String,
    pub action: Option<crate::records::Action>,
    pub at: String,
}

/// A change or a new loop waiting on a person's answer.
#[derive(Clone, Debug, PartialEq)]
pub struct Pending {
    pub id: String,
    pub run: String,
    /// The revision its run ran under.
    pub revision: String,
    pub proposal: Proposal,
    pub at: String,
}

/// What the person decided in one of the loop's runs: the run, and the
/// decision as its record keeps it (control.md 5c).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct DecidedIn {
    pub run: String,
    #[serde(flatten)]
    pub decision: runx_runtime::run_record::Decision,
    pub at: String,
}

/// A person's answer to a change or a new loop a run proposed.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Answer {
    pub id: String,
    /// The run that proposed it, and when.
    pub run: String,
    pub proposed_at: String,
    /// The revision of the file it was made against, as its pending
    /// proposal kept it.
    pub revision: String,
    pub proposal: Proposal,
    pub accepted: bool,
    pub by: Actor,
    pub words: Option<String>,
    /// Whether the words asked what made it to propose it again, changed.
    pub changes: bool,
    pub at: String,
}

/// A run's share of a day's budget, outstanding until it settles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reservation {
    pub day: String,
    pub micro_usd: u64,
}

/// A check of the loop's goal under way (§19.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checking {
    pub run: String,
    /// The revision of the loop's file it checks under.
    pub revision: String,
    pub window: Window,
    pub subject: runx_contracts::Pinned,
    pub at: String,
}

/// One criterion a check found not met, or couldn't answer: what was
/// expected, and what happened.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct GoalFailure {
    pub criterion: String,
    pub expected: Option<String>,
    pub actual: Option<String>,
}

/// How the goal's last check came out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LastCheck {
    pub run: String,
    pub window: Window,
    /// What the one rule decided; none when it couldn't check.
    pub decided: Option<VerdictAnswer>,
    pub couldnt: Option<String>,
    /// Each required criterion it found not met or couldn't answer.
    pub failures: Vec<GoalFailure>,
    pub at: String,
}

impl LastCheck {
    /// Its answer in a word: met, not_met, inconclusive or couldnt_check.
    #[must_use]
    pub const fn answer(&self) -> &'static str {
        match self.decided {
            Some(VerdictAnswer::Met) => "met",
            Some(VerdictAnswer::NotMet) => "not_met",
            Some(VerdictAnswer::Inconclusive) => "inconclusive",
            None => "couldnt_check",
        }
    }
}

/// A loop's goal, as its checks fold (§19): the latest, since when its
/// answer holds, and what counts toward a miss.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GoalState {
    pub checking: Option<Checking>,
    /// The digest of the goal the checks below judged: a goal edited since
    /// starts them over.
    pub of: Option<String>,
    pub last: Option<LastCheck>,
    /// Since when its last check's answer has held.
    pub since: Option<String>,
    /// When its last check started.
    pub last_started: Option<String>,
    /// The criteria set each revision of the loop's file answers, by its
    /// ref and revision: fixed by the first check under it that returned a
    /// verdict (invariant 12).
    pub criteria: BTreeMap<String, runx_contracts::Pinned>,
    /// Checks in a row that couldn't check, which space the next.
    pub couldnts: u32,
    /// The first check counted toward a miss: since the goal was set, its
    /// last miss, the last window nobody could judge it over, or a gap
    /// between checks longer than its window. A check counts at the end of
    /// the window it judged, whenever it finished.
    pub counting_from: Option<String>,
    pub last_met: Option<String>,
    pub last_not_met: Option<String>,
    /// When a check last said met or not met.
    pub last_judged: Option<String>,
    /// The latest window it was missed over.
    pub missed: Option<Window>,
    /// Its misses in a row (`on_miss`): a met check, the person's start or
    /// resume, and an edit of the goal start them again.
    pub missed_in_a_row: u32,
    /// The revision a miss owes, until it starts or can't.
    pub revise_owed: Option<OwedRevise>,
}

/// The goal's `revise` a miss owes: the check that found the miss, the
/// window, and the digest of the goal it was missed under, so an edit of the
/// goal since owes nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwedRevise {
    pub run: String,
    pub window: Window,
    pub goal: String,
}

/// The most notices a loop's state keeps: the record keeps them all.
const NOTICES: usize = 20;

/// The most settled runs a loop's state keeps, to say how its latest ended:
/// the record keeps them all.
pub const SETTLED: usize = 10;

/// A loop, as its record folds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LoopState {
    /// The record's version this fold reached.
    pub version: u64,
    pub status: Status,
    /// Whether the person removed it since it last ran.
    pub removed: bool,
    /// Version of the last removal, which invalidates outstanding file actions.
    last_removal: u64,
    /// Every revision of the loop's file, by digest: its bytes, and whether
    /// it widened the revision before it.
    pub revisions: BTreeMap<String, (String, bool)>,
    /// The revision the loop runs.
    pub active: Option<String>,
    /// A revision that widens what the loop may do, waiting for a start.
    pub pending: Option<String>,
    pub setup: BTreeMap<String, Vec<runx_contracts::SetupRequirement>>,
    pub connections: BTreeMap<String, runx_contracts::admission::ConnectionSelections>,
    /// The inbox version the loop has answered for.
    pub position: u64,
    pub live: Option<Live>,
    pub people: BTreeMap<String, PersonRun>,
    /// Failures in a row, and when the wake is tried again.
    pub failures: u32,
    /// How the last of those failed wakes ended: why the loop is failing,
    /// whatever a person's run on it did since.
    pub failed: Option<Ending>,
    pub retry_at: Option<DateTime<Utc>>,
    /// Why the loop last couldn't run, and how many times in a row, until a
    /// run starts.
    pub couldnt: Option<String>,
    pub couldnts: u32,
    /// Since when its wakes have failed, its model been out or it couldn't
    /// run, in a row: the first of them.
    pub troubled_since: Option<String>,
    /// Whether the loop's file, as written now, doesn't validate.
    pub invalid_file: bool,
    /// The files accepted proposals write that aren't on disk yet.
    pub unwritten: Vec<crate::records::Writes>,
    /// Wakes in a row whose model was unavailable, which space the next try;
    /// a wake that answers or is closed clears them.
    pub outages: u32,
    /// The end of the batch the next try takes up: a wake that didn't move
    /// the loop leaves it, and a person's skip moves past it.
    pub retry_through: Option<u64>,
    /// How its latest runs settled, oldest first: the latest `SETTLED`.
    pub settled: VecDeque<Last>,
    /// When a run last settled with an answer of its own.
    pub last_answered_at: Option<String>,
    pub frontiers: BTreeMap<String, Frontier>,
    pub wakes: BTreeMap<String, ProposedWake>,
    pub notices: Vec<Notice>,
    pub proposals: BTreeMap<String, Pending>,
    /// How a person answered the loop's latest proposals, newest last.
    pub answers: Vec<Answer>,
    /// What the person decided in the loop's latest runs, newest last: what
    /// its next wake is told they decided, so it doesn't ask or do again
    /// what they already answered (control.md 5c).
    pub decided: Vec<DecidedIn>,
    pub reservations: BTreeMap<String, Reservation>,
    /// What settled runs spent, by day.
    pub spent: BTreeMap<String, u64>,
    pub cursors: BTreeMap<String, String>,
    /// Each feed that can't be read now: why, and since when.
    pub feeds_failing: BTreeMap<String, FeedFailing>,
    /// Each webhook's token digest, by its name.
    pub tokens: BTreeMap<String, String>,
    /// Its goal's checks, when its file has a goal.
    pub goal: GoalState,
    /// When it last started.
    pub started_at: Option<String>,
}

fn instant(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

impl LoopState {
    /// A file action is bound to the file and the lifetime of the named loop.
    pub(crate) fn revision_token(&self, digest: &str) -> String {
        if self.last_removal == 0 {
            return digest.to_owned();
        }
        crate::file::digest(format!("{}:{digest}", self.last_removal).as_bytes())
    }

    /// Fold `event`, the record's `version`th.
    pub fn apply(&mut self, version: u64, event: &RecordEvent) {
        self.fold(version, event);
        if self.failures == 0 && self.couldnts == 0 && self.outages == 0 {
            self.troubled_since = None;
        }
    }

    /// Keep what run `run`, or runx, told the person, the latest `NOTICES`
    /// of them.
    fn notice(
        &mut self,
        id: &str,
        run: Option<&str>,
        text: &str,
        action: Option<Action>,
        at: &str,
    ) {
        self.notices.push(Notice {
            id: id.to_owned(),
            run: run.map(str::to_owned),
            text: text.to_owned(),
            action,
            at: at.to_owned(),
        });
        let excess = self.notices.len().saturating_sub(NOTICES);
        self.notices.drain(..excess);
    }

    /// Close each run's `done` still waiting on the person: the loop's start,
    /// stop or resume answers it (§20).
    fn close_dones(&mut self) {
        self.proposals
            .retain(|_, pending| !matches!(pending.proposal, Proposal::Done { .. }));
    }

    /// The run's `done` the loop is paused on, waiting on the person's
    /// answer (§20).
    #[must_use]
    pub fn asks(&self) -> Option<&Pending> {
        match &self.status {
            Status::Paused {
                asks: Some(asks), ..
            } => self.proposals.get(asks),
            _ => None,
        }
    }

    fn fold(&mut self, version: u64, event: &RecordEvent) {
        self.version = version;
        match event {
            RecordEvent::Revision { digest, bytes, .. } => {
                if self.removed {
                    self.status = Status::New;
                }
                self.removed = false;
                // A valid file clears the couldn't-run its invalid one left.
                if self.invalid_file {
                    self.invalid_file = false;
                    self.couldnt = None;
                }
                let widens = self.widens(bytes);
                self.revisions
                    .insert(digest.clone(), (bytes.clone(), widens));
                if self.active.is_none() || !widens {
                    if !self.connections.contains_key(digest)
                        && let Some(prior) = self
                            .active
                            .as_ref()
                            .and_then(|active| self.connections.get(active))
                            .cloned()
                    {
                        self.connections.insert(digest.clone(), prior);
                    }
                    // A revision that doesn't widen what the loop may do is
                    // the one it runs from here; one that does waits.
                    self.active = Some(digest.clone());
                    self.pending = None;
                } else {
                    self.pending = Some(digest.clone());
                }
            }
            RecordEvent::Setup {
                revision,
                requirements,
            } => {
                if requirements.is_empty() {
                    self.setup.remove(revision);
                } else {
                    self.setup.insert(revision.clone(), requirements.clone());
                }
            }
            RecordEvent::SetupBound {
                revision,
                connections,
            } => {
                self.connections
                    .entry(revision.clone())
                    .or_default()
                    .extend(connections.clone());
            }
            RecordEvent::Started { revision, at, .. } => {
                self.started_at = Some(at.clone());
                self.setup.remove(revision);
                self.status = Status::Running;
                self.active = Some(revision.clone());
                self.pending = None;
                self.failures = 0;
                self.outages = 0;
                self.retry_at = None;
                self.couldnt = None;
                self.couldnts = 0;
                self.goal.missed_in_a_row = 0;
                self.close_dones();
            }
            RecordEvent::Stopped { why, by, at, told } => {
                self.status = Status::Stopped {
                    why: why.clone(),
                    by: by.clone(),
                };
                self.close_dones();
                if let Some(told) = told {
                    let run = match by {
                        Actor::Run { id } => Some(id.as_str()),
                        _ => None,
                    };
                    self.notice(&format!("{at}/stopped"), run, told, None, at);
                }
            }
            RecordEvent::Removed { .. } => {
                self.removed = true;
                self.last_removal = version;
                self.setup.clear();
                self.connections.clear();
            }
            RecordEvent::Resumed { .. } => {
                self.status = Status::Running;
                self.failures = 0;
                self.outages = 0;
                self.retry_at = None;
                self.couldnt = None;
                self.couldnts = 0;
                self.goal.missed_in_a_row = 0;
                self.close_dones();
            }
            RecordEvent::Paused { why, asks, .. } => {
                self.status = Status::Paused {
                    why: why.clone(),
                    asks: asks.clone(),
                };
            }
            RecordEvent::Woke {
                run,
                from,
                through,
                revision,
                reserved_micro_usd,
                day,
                at,
            } => {
                self.live = Some(Live {
                    run: run.clone(),
                    from: *from,
                    through: *through,
                    revision: revision.clone(),
                    at: at.clone(),
                });
                self.couldnt = None;
                self.couldnts = 0;
                self.retry_at = None;
                self.reserve(run, day, *reserved_micro_usd);
            }
            RecordEvent::Ran {
                run,
                revision,
                reserved_micro_usd,
                day,
                at,
                goal: Some(GoalRun::Check { window, subject }),
                ..
            } => {
                // A check sits beside the wakes and the person's runs, and
                // takes nothing of theirs.
                self.goal.checking = Some(Checking {
                    run: run.clone(),
                    revision: revision.clone(),
                    window: window.clone(),
                    subject: subject.clone(),
                    at: at.clone(),
                });
                self.goal.last_started = Some(at.clone());
                self.reserve(run, day, *reserved_micro_usd);
            }
            RecordEvent::Ran {
                run,
                method,
                by,
                revision,
                reserved_micro_usd,
                day,
                goal,
                ..
            } => {
                if matches!(goal, Some(GoalRun::Revise { .. })) {
                    self.goal.revise_owed = None;
                }
                self.people.insert(
                    method.clone(),
                    PersonRun {
                        run: run.clone(),
                        method: method.clone(),
                        by: by.clone(),
                        revision: revision.clone(),
                    },
                );
                self.reserve(run, day, *reserved_micro_usd);
            }
            RecordEvent::Settled {
                run,
                ending,
                through,
                spent_micro_usd,
                retry_at,
                at,
                ..
            } => {
                if let Some(reservation) = self.reservations.remove(run) {
                    *self.spent.entry(reservation.day).or_default() += spent_micro_usd;
                }
                // A check's end is its `checked`, which follows: it's none of
                // the loop's own runs, which the loop's last run and counts
                // are of.
                if self
                    .goal
                    .checking
                    .as_ref()
                    .is_some_and(|checking| checking.run == *run)
                {
                    return;
                }
                self.people.retain(|_, person| person.run != *run);
                if let Some(live) = self.live.take_if(|live| live.run == *run) {
                    // The loop moves past what its settlement says it moved
                    // past: an ending that moves, or a failure the person's no
                    // came before, which its retry would only ask again.
                    if let Some(through) = through {
                        self.position = self.position.max(*through);
                    }
                    if ending.moves() {
                        self.failures = 0;
                        self.outages = 0;
                        self.retry_at = None;
                        self.retry_through = None;
                    } else {
                        self.retry_through = Some(live.through);
                        match ending {
                            Ending::Failed { .. } => {
                                self.failures += 1;
                                self.failed = Some(ending.clone());
                                self.troubled_since.get_or_insert_with(|| at.clone());
                                self.retry_at = retry_at.as_deref().and_then(instant);
                            }
                            Ending::Unavailable { why, .. } => {
                                self.outages += 1;
                                self.troubled_since.get_or_insert_with(|| at.clone());
                                self.couldnt =
                                    Some(why.clone().unwrap_or_else(|| {
                                        "its model couldn't be reached".to_owned()
                                    }));
                                self.retry_at = retry_at.as_deref().and_then(instant);
                            }
                            _ => {}
                        }
                    }
                }
                if matches!(ending, Ending::Answered { .. }) {
                    self.last_answered_at = Some(at.clone());
                }
                self.settled.push_back(Last {
                    run: run.clone(),
                    ending: ending.clone(),
                    at: at.clone(),
                });
                if self.settled.len() > SETTLED {
                    self.settled.pop_front();
                }
            }
            RecordEvent::Proposed {
                run,
                revision,
                id,
                proposal,
                refused,
                at,
            } => {
                if refused.is_some() {
                    return;
                }
                match proposal {
                    Proposal::Wake { at: due, why } => {
                        if let Some(due) = instant(due) {
                            let identity = wake_identity(run, &due);
                            self.wakes.insert(
                                identity.clone(),
                                ProposedWake {
                                    identity,
                                    at: due,
                                    why: why.clone(),
                                    run: run.clone(),
                                },
                            );
                        }
                    }
                    Proposal::Notice { text, action } => {
                        self.notice(id, Some(run), text, action.clone(), at);
                    }
                    // A reply is the conversation's answer, in its thread
                    // with what it answered: no notice, which would say it
                    // twice.
                    Proposal::Reply { .. } => {}
                    // A done asks the person whether the loop's job is over
                    // (§20): only of a loop that runs, or that waits on them
                    // already. One stopped or never started has nothing to
                    // end.
                    Proposal::Done { .. }
                        if !matches!(self.status, Status::Running | Status::Paused { .. }) => {}
                    Proposal::Done { .. }
                    | Proposal::Change { .. }
                    | Proposal::Start { .. }
                    | Proposal::Remove { .. }
                    | Proposal::NewLoop { .. } => {
                        self.proposals.insert(
                            id.clone(),
                            Pending {
                                id: id.clone(),
                                run: run.clone(),
                                revision: revision.clone(),
                                proposal: proposal.clone(),
                                at: at.clone(),
                            },
                        );
                    }
                }
            }
            RecordEvent::Answered {
                id,
                accepted,
                by,
                words,
                changes,
                writes,
                at,
            } => {
                if *accepted && let Some(writes) = writes {
                    self.unwritten.push(writes.clone());
                }
                if let Some(pending) = self.proposals.remove(id) {
                    self.answers.push(Answer {
                        id: id.clone(),
                        run: pending.run,
                        proposed_at: pending.at,
                        revision: pending.revision,
                        proposal: pending.proposal,
                        accepted: *accepted,
                        by: by.clone(),
                        words: words.clone(),
                        changes: *changes,
                        at: at.clone(),
                    });
                    let excess = self.answers.len().saturating_sub(NOTICES);
                    self.answers.drain(..excess);
                }
            }
            RecordEvent::Frontier {
                trigger,
                revision,
                anchor,
                covered_until,
                ..
            } => {
                if let (Some(anchor), Some(covered_until)) =
                    (instant(anchor), instant(covered_until))
                {
                    self.frontiers.insert(
                        trigger.clone(),
                        Frontier {
                            revision: revision.clone(),
                            anchor,
                            covered_until,
                        },
                    );
                }
            }
            RecordEvent::Skipped { through, .. } => {
                self.position = self.position.max(*through);
                self.retry_through = None;
                self.failures = 0;
                self.retry_at = None;
            }
            RecordEvent::Fired { identity } => {
                self.wakes.remove(identity);
            }
            RecordEvent::Cursor { feed, cursor, .. } => {
                self.cursors.insert(feed.clone(), cursor.clone());
                self.feeds_failing.remove(feed);
            }
            RecordEvent::FeedFailing { feed, why, at } => {
                let since = self
                    .feeds_failing
                    .get(feed)
                    .map_or_else(|| at.clone(), |failing| failing.since.clone());
                self.feeds_failing.insert(
                    feed.clone(),
                    FeedFailing {
                        why: why.clone(),
                        since,
                    },
                );
            }
            RecordEvent::FeedReads { feed, .. } => {
                self.feeds_failing.remove(feed);
            }
            RecordEvent::Couldnt {
                why,
                retry_at,
                file,
                at,
            } => {
                self.invalid_file = *file;
                self.couldnt = Some(why.clone());
                self.couldnts += 1;
                self.troubled_since.get_or_insert_with(|| at.clone());
                self.retry_at = instant(retry_at);
            }
            RecordEvent::Written { target, .. } => {
                self.unwritten.retain(|writes| writes.target != *target);
            }
            RecordEvent::Token { name, digest, .. } => {
                self.tokens.insert(name.clone(), digest.clone());
            }
            RecordEvent::Checked {
                run,
                revision,
                window,
                verdict,
                decided,
                couldnt,
                told,
                at,
            } => {
                self.goal.checking.take_if(|checking| checking.run == *run);
                // A goal edited since the last check is judged afresh.
                let file = self.file_of(revision);
                let goal = file.as_ref().and_then(|file| file.goal.as_ref());
                let of = goal.map(crate::file::Goal::digest);
                if self.goal.of != of {
                    self.goal = GoalState {
                        checking: self.goal.checking.take(),
                        criteria: std::mem::take(&mut self.goal.criteria),
                        last_started: self.goal.last_started.take(),
                        of,
                        ..GoalState::default()
                    };
                }
                let last = LastCheck {
                    run: run.clone(),
                    window: window.clone(),
                    decided: *decided,
                    couldnt: couldnt.clone(),
                    failures: verdict.as_ref().map(failures).unwrap_or_default(),
                    at: at.clone(),
                };
                if self
                    .goal
                    .last
                    .as_ref()
                    .is_none_or(|before| before.answer() != last.answer())
                {
                    self.goal.since = Some(at.clone());
                }
                if let Some(verdict) = verdict
                    && decided.is_some()
                {
                    self.goal
                        .criteria
                        .entry(revision.clone())
                        .or_insert_with(|| verdict.criteria_set.clone());
                }
                self.goal.couldnts = if decided.is_some() {
                    0
                } else {
                    self.goal.couldnts.saturating_add(1)
                };
                // It counts at the end of the window it judged. Each check
                // judges the window ending at it, so checks no further apart
                // than a window, and the loop's grace for lateness, judge
                // every moment between them. A longer gap, as when runx was
                // off, starts the count again: a miss is counted only over
                // checks that spanned the window.
                let counts_at = window.until.clone();
                let spanned = goal
                    .zip(file.as_ref())
                    .map(|(goal, file)| goal.window.0 + file.policy.grace.0);
                let gap = |before: &LastCheck| match (
                    instant(&before.window.until),
                    instant(&counts_at),
                    spanned,
                ) {
                    (Some(before), Some(now), Some(spanned)) => now - before > spanned,
                    _ => false,
                };
                if self.goal.last.as_ref().is_some_and(gap) {
                    self.goal.counting_from = None;
                }
                self.goal
                    .counting_from
                    .get_or_insert_with(|| counts_at.clone());
                match decided {
                    Some(VerdictAnswer::Met) => {
                        self.goal.missed_in_a_row = 0;
                        self.goal.last_met = Some(counts_at.clone());
                        self.goal.last_judged = Some(counts_at);
                    }
                    Some(VerdictAnswer::NotMet) => {
                        self.goal.last_not_met = Some(counts_at.clone());
                        self.goal.last_judged = Some(counts_at);
                    }
                    _ => {}
                }
                self.goal.last = Some(last);
                if let Some(told) = told {
                    self.notice(&format!("{run}/checked"), Some(run), told, None, at);
                }
            }
            RecordEvent::Missed {
                run,
                window,
                revises,
                told,
                at,
            } => {
                self.goal.counting_from = None;
                self.goal.missed = Some(window.clone());
                self.goal.missed_in_a_row = self.goal.missed_in_a_row.saturating_add(1);
                if *revises && let Some(goal) = self.goal.of.clone() {
                    self.goal.revise_owed = Some(OwedRevise {
                        run: run.clone(),
                        window: window.clone(),
                        goal,
                    });
                }
                self.notice(&format!("{run}/missed"), Some(run), told, None, at);
            }
            RecordEvent::Unjudged { run, told, at, .. } => {
                self.goal.counting_from = None;
                self.notice(&format!("{run}/unjudged"), Some(run), told, None, at);
            }
            RecordEvent::Unrevised { run, told, at, .. } => {
                self.goal.revise_owed = None;
                self.notice(&format!("{run}/unrevised"), Some(run), told, None, at);
            }
            RecordEvent::Decided { run, decisions, at } => {
                self.decided
                    .extend(decisions.iter().map(|decision| DecidedIn {
                        run: run.clone(),
                        decision: decision.clone(),
                        at: at.clone(),
                    }));
                let excess = self.decided.len().saturating_sub(NOTICES);
                self.decided.drain(..excess);
            }
        }
    }

    /// Revision `revision` of the loop's file, when the record holds it and
    /// it validates.
    fn file_of(&self, revision: &str) -> Option<crate::file::LoopFile> {
        let (bytes, _) = self.revisions.get(revision)?;
        crate::file::LoopFile::parse(bytes.as_bytes()).ok()
    }

    fn reserve(&mut self, run: &str, day: &str, micro_usd: u64) {
        self.reservations.insert(
            run.to_owned(),
            Reservation {
                day: day.to_owned(),
                micro_usd,
            },
        );
    }

    /// Whether a revision with `bytes` widens the one the loop runs: another
    /// method, authority or policy. A first revision widens nothing.
    fn widens(&self, bytes: &str) -> bool {
        let Some((active, _)) = self
            .active
            .as_ref()
            .and_then(|digest| self.revisions.get(digest))
        else {
            return false;
        };
        match (
            crate::file::LoopFile::parse(active.as_bytes()),
            crate::file::LoopFile::parse(bytes.as_bytes()),
        ) {
            (Ok(active), Ok(next)) => active.widened_by(&next),
            // A record holds only revisions that validated; one that no
            // longer does is held for a start rather than trusted.
            _ => true,
        }
    }

    /// Whether `pending` is a change proposed against a revision the loop no
    /// longer runs: accepting it would undo what was taken since, so it can
    /// only be declined.
    pub(crate) fn outdated(&self, pending: &Pending) -> bool {
        matches!(pending.proposal, Proposal::Change { .. })
            && self.active.as_deref() != Some(pending.revision.as_str())
    }

    /// How its run last settled.
    #[must_use]
    pub fn last(&self) -> Option<&Last> {
        self.settled.back()
    }

    /// The file of the revision the loop runs.
    pub fn active_file(&self) -> Option<Result<crate::file::LoopFile, crate::LoopError>> {
        let digest = self.active.as_ref()?;
        let (bytes, _) = self.revisions.get(digest)?;
        Some(crate::file::LoopFile::parse(bytes.as_bytes()).map_err(crate::LoopError::from))
    }

    /// What the day's budget has left: the budget less every reservation
    /// still outstanding on `day` and what settled runs spent on it.
    #[must_use]
    pub fn left_today(&self, budget_micro_usd: u64, day: &str) -> u64 {
        let reserved: u64 = self
            .reservations
            .values()
            .filter(|reservation| reservation.day == day)
            .map(|reservation| reservation.micro_usd)
            .sum();
        let spent = self.spent.get(day).copied().unwrap_or_default();
        budget_micro_usd.saturating_sub(reserved.saturating_add(spent))
    }
}

/// Each criterion `verdict` found not met or couldn't answer, with what was
/// expected and what happened when it says.
fn failures(verdict: &runx_contracts::Verdict) -> Vec<GoalFailure> {
    verdict
        .assessments
        .iter()
        .filter_map(|assessment| match assessment {
            runx_contracts::Assessment::Met { .. } => None,
            runx_contracts::Assessment::NotMet { id, failure, .. } => Some(GoalFailure {
                criterion: id.as_str().to_owned(),
                expected: Some(failure.expected.to_string()),
                actual: Some(failure.actual.to_string()),
            }),
            runx_contracts::Assessment::Inconclusive { id, failure, .. } => Some(GoalFailure {
                criterion: id.as_str().to_owned(),
                expected: failure.as_ref().map(|failure| failure.expected.to_string()),
                actual: failure.as_ref().map(|failure| failure.actual.to_string()),
            }),
        })
        .collect()
}

/// A proposed wake's identity in the inbox: its run and its instant.
#[must_use]
pub fn wake_identity(run: &str, at: &DateTime<Utc>) -> String {
    format!(
        "wake/{run}/{}",
        at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    )
}
