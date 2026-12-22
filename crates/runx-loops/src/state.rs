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
    pub(crate) lifetime: u64,
    /// A wake stays part of a handover even if all its siblings finish first.
    pub(crate) overlapping: bool,
    pub run: String,
    pub from: u64,
    pub through: u64,
    pub revision: String,
    pub at: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Admitted {
    Wake,
    Check,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WakeDelay {
    // Only an ambiguous legacy delay needs evidence of both admissions.
    seen: Option<Admitted>,
    pub why: String,
    pub attempts: u32,
    pub since: DateTime<Utc>,
    pub through: Option<u64>,
    pub retry_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CheckDelay {
    pub since: String,
    pub why: String,
    pub retry_at: DateTime<Utc>,
    pub attempts: u32,
}

/// A failed batch that needs another attempt. Its range, failure
/// count and permission to try again belong to this batch alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FailedBatch {
    pub since: String,
    pub wake: Live,
    pub last: Last,
    pub pause: Option<String>,
    pub retry_at: Option<DateTime<Utc>>,
    pub failures: u32,
    pub outages: u32,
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
    pub(crate) lifetime: u64,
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
    lifetime: u64,
    pub run: String,
    pub(crate) origin: Option<String>,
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
    /// A check refused before a run started. Only that check backs off.
    pub(crate) admission: Option<CheckDelay>,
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
    pub(crate) last_removal: u64,
    // Only the inbox since the most recent removal shares a namespace.
    pub(crate) checked_deliveries: u64,
    pub(crate) delivery_hold: Option<String>,
    pub(crate) removed_entry: Option<String>,
    activation: u64,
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
    /// Earlier conversation batches still owned by their original runs.
    pub parked: BTreeMap<String, Live>,
    /// All unresolved failures, ordered by their first inbox event.
    pub(crate) batches: BTreeMap<u64, FailedBatch>,
    pub people: BTreeMap<String, PersonRun>,
    /// Failures in a row, and when the wake is tried again.
    pub failures: u32,
    /// How the last of those failed wakes ended: why the loop is failing,
    /// whatever a person's run on it did since.
    pub failed: Option<Ending>,
    pub retry_at: Option<DateTime<Utc>>,
    /// A claim can fail before the earlier wake settles. Its deadline
    /// belongs to admission, independent of that wake's retry ladder.
    admissions: BTreeMap<u64, WakeDelay>,
    pub(crate) outage: Option<Last>,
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
    /// A pre-start token without a recorded file needs fresh issuance.
    pub(crate) unbound_tokens: BTreeMap<String, String>,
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
    // Both a new settlement and an older record that stopped without
    // writing Paused owe the same decision under the admitted policy.
    pub(crate) fn pause_after(
        ending: &Ending,
        failures: u32,
        pause_after: Option<u32>,
    ) -> Option<String> {
        match ending {
            Ending::Refused { reason, .. } => Some(format!("admission refused its run: {reason}")),
            Ending::FailedAfterChange { why, changed, .. } => Some(format!(
                "its run changed {changed} thing(s) and then failed{}: retry or skip it",
                why.as_deref()
                    .map(|why| format!(": {why}"))
                    .unwrap_or_default()
            )),
            Ending::Failed { why, .. } => {
                pause_after.filter(|after| failures >= *after).map(|after| {
                    if after == 1 {
                        return why.as_ref().map_or_else(
                            || "its run failed".to_owned(),
                            |why| format!("its run failed. {why}"),
                        );
                    }
                    format!(
                        "{after} failures in a row{}",
                        why.as_deref()
                            .map(|why| format!(", the last: {why}"))
                            .unwrap_or_default()
                    )
                })
            }
            _ => None,
        }
    }
}

impl LoopState {
    // A committed removal can outlive its file operation. Until the
    // host settles it, no visible file belongs to the next lifetime.
    pub(crate) fn removing(&self) -> bool {
        self.removed
            && self
                .unwritten
                .iter()
                .any(|w| w.target.is_none() && w.bytes.is_none())
    }

    pub(crate) fn pending_unlink(&mut self, token: String) {
        self.unwritten.push(crate::records::Writes {
            target: None,
            bytes: None,
            base: Some(token),
        });
    }

    pub(crate) fn publishing(&self) -> bool {
        self.unwritten.iter().any(|write| write.target.is_none())
    }

    pub(crate) fn active_token(&self) -> Option<String> {
        self.origin_token()
            .filter(|_| !self.invalid_file && !self.publishing() && self.delivery_hold.is_none())
    }

    // A temporary admission barrier cannot supersede an admitted goal.
    fn origin_token(&self) -> Option<String> {
        self.active
            .as_deref()
            .filter(|_| !self.removed)
            .map(|digest| format!("{}:{}", self.activation, self.revision_token(digest)))
    }

    pub(crate) fn serial_retry_through(&self) -> Option<u64> {
        self.next_batch()
            .filter(|batch| !batch.wake.overlapping)
            .map(|batch| batch.wake.through)
    }

    fn admitted(&mut self, owner: Admitted) {
        if let Some(delay) = self.admissions.get_mut(&0) {
            if delay.seen.as_ref().is_some_and(|seen| *seen != owner) {
                self.admissions.remove(&0);
            } else {
                delay.seen = Some(owner);
            }
        }
    }

    pub(crate) fn unassigned(&self) -> bool {
        self.admissions.contains_key(&0)
    }

    /// While a claim is outstanding, only that exact gap owns its delay.
    /// Before overlapping claims the cursor still precedes the live wake.
    fn first_unclaimed(&self) -> u64 {
        self.live
            .as_ref()
            .map_or(self.position, |wake| self.position.max(wake.through))
            .saturating_add(1)
    }

    pub(crate) fn admission_for(&self, from: u64) -> Option<&WakeDelay> {
        self.admissions.get(&from)
    }

    pub(crate) fn admission(&self) -> Option<&WakeDelay> {
        // A retry cannot displace a foreground wake. While it waits, the
        // only admissible range starts after the last assignment.
        let from = self
            .decision()
            .or_else(|| self.next_batch().filter(|_| self.live.is_none()))
            .map_or_else(|| self.first_unclaimed(), |batch| batch.wake.from);
        self.admission_for(0).or_else(|| self.admission_for(from))
    }

    pub(crate) fn retired_check(&self) -> bool {
        self.goal
            .checking
            .as_ref()
            .is_some_and(|check| check.lifetime != self.last_removal)
    }

    pub(crate) fn current_check(&self) -> Option<&Checking> {
        let token = self.origin_token()?;
        self.goal.checking.as_ref().filter(|check| {
            check.origin.as_ref() == Some(&token) && self.active.as_ref() == Some(&check.revision)
        })
    }

    /// Only a contiguous prefix is answered. The assignment cursor may
    /// already have passed a batch whose run is still waiting for a reply.
    pub(crate) fn answered_through(&self) -> u64 {
        self.open_wakes()
            .chain(self.batches.values().map(|batch| &batch.wake))
            .fold(self.position, |through, wake| {
                through.min(wake.from.saturating_sub(1))
            })
    }

    /// A failed range carries its ladder across retries and handovers.
    pub(crate) fn attempts(&self, wake: &Live) -> (u32, u32) {
        self.batches
            .get(&wake.from)
            .map_or((0, 0), |batch| (batch.failures, batch.outages))
    }

    pub(crate) fn can_retry(&self) -> bool {
        matches!(self.status, Status::Paused { .. })
            && (self.asks().is_none() || self.decision().is_some() || self.unassigned())
    }

    pub(crate) fn can_skip(&self) -> bool {
        matches!(self.status, Status::Paused { .. })
            && !self.unassigned()
            && self.decision().is_some()
    }

    fn show_batch(&mut self) {
        let selected = self.decision().or_else(|| self.next_batch());
        let since = selected.map(|batch| batch.since.clone());
        let (failures, outages, retry, last) = selected.map_or((0, 0, None, None), |batch| {
            (
                batch.failures,
                batch.outages,
                batch.retry_at,
                Some(batch.last.clone()),
            )
        });
        self.troubled_since = since;
        self.failures = failures;
        self.outages = outages;
        self.retry_at = retry;
        self.failed = last
            .as_ref()
            .filter(|_| failures > 0)
            .map(|last| last.ending.clone());
        self.outage = last.filter(|_| outages > 0);
    }

    fn show_refusal(&mut self) {
        if self.invalid_file {
            return;
        }
        self.couldnts = self.admission().map_or(0, |delay| delay.attempts);
        self.couldnt = self.admission().map(|delay| delay.why.clone()).or_else(|| {
            self.outage.as_ref().and_then(|last| match &last.ending {
                Ending::Unavailable { why, .. } => Some(
                    why.clone()
                        .unwrap_or_else(|| "its model couldn't be reached".to_owned()),
                ),
                _ => None,
            })
        });
    }

    pub(crate) fn decision(&self) -> Option<&FailedBatch> {
        self.batches.values().find(|batch| batch.pause.is_some())
    }

    pub(crate) fn next_batch(&self) -> Option<&FailedBatch> {
        // An admitted replacement already owns this exact range. Keep
        // its ladder until it settles without offering another claim.
        self.batches
            .values()
            .find(|batch| !self.open_wakes().any(|wake| wake.from == batch.wake.from))
    }

    pub(crate) fn owns_proposal(&self, run: &str) -> bool {
        !self.removed
            && (self
                .open_wakes()
                .any(|w| w.run == run && w.lifetime == self.last_removal)
                || self
                    .people
                    .values()
                    .any(|p| p.run == run && p.lifetime == self.last_removal)
                || self.current_check().is_some_and(|c| c.run == run)
                || self.settled.iter().any(|last| last.run == run))
    }

    /// Runs whose recovery belongs to this loop, including work left
    /// open when the file changed or was removed.
    pub(crate) fn open_runs(&self) -> impl Iterator<Item = &str> {
        self.open_wakes()
            .map(|wake| wake.run.as_str())
            .chain(self.people.values().map(|person| person.run.as_str()))
            .chain(self.goal.checking.iter().map(|check| check.run.as_str()))
    }

    pub(crate) fn open_wakes(&self) -> impl Iterator<Item = &Live> {
        self.live.iter().chain(self.parked.values())
    }

    /// A file action is bound to the file and the lifetime of the named loop.
    pub(crate) fn revision_token(&self, digest: &str) -> String {
        Self::token_at(self.last_removal, digest)
    }

    pub(crate) fn token_at(removal: u64, digest: &str) -> String {
        if removal == 0 {
            return digest.to_owned();
        }
        crate::file::digest(format!("{removal}:{digest}").as_bytes())
    }

    /// Fold `event`, the record's `version`th.
    pub fn apply(&mut self, version: u64, event: &RecordEvent) {
        if matches!(event, RecordEvent::Resumed {by, batch:Some(_), ..} if by.is_person()) {
            self.admissions.remove(&0);
        }
        self.fold(version, event);
        if !self.batches.is_empty()
            && matches!(
                event,
                RecordEvent::Woke { .. }
                    | RecordEvent::Resumed { .. }
                    | RecordEvent::Paused { .. }
                    | RecordEvent::Started { .. }
            )
        {
            self.show_batch();
        }
        // One decision never clears another. A start cannot authorize a
        // replay of a batch that changed something before failing.
        if matches!(
            event,
            RecordEvent::Started { .. } | RecordEvent::Paused { .. } | RecordEvent::Resumed { .. }
        ) && !matches!(self.status, Status::Stopped { .. })
            && let Some(why) = self.decision().and_then(|batch| batch.pause.clone())
        {
            self.status = Status::Paused { why, asks: None };
        }
        self.show_refusal();
        if self.failures == 0 && self.outages == 0 {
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

    fn resume_after_decision(&mut self) {
        self.status = self
            .proposals
            .values()
            .find_map(|pending| {
                if let Proposal::Done { why } = &pending.proposal {
                    Some(Status::Paused {
                        why: format!("its run says it's done: {why}"),
                        asks: Some(pending.id.clone()),
                    })
                } else {
                    None
                }
            })
            .unwrap_or(Status::Running);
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

    /// Only continuously active timers retain their coverage. An edit that
    /// needs approval changes nothing here until the person starts it.
    fn activate(&mut self, revision: &str) {
        if self.active.as_deref() != Some(revision) {
            self.activation = self.version;
            self.goal.revise_owed = None;
            if let Some(file) = self.file_of(revision) {
                if self
                    .active
                    .as_deref()
                    .and_then(|active| self.file_of(active))
                    .and_then(|old| old.goal)
                    != file.goal
                {
                    self.goal.admission = None;
                }
                self.feeds_failing.retain(|key,_|file.on.iter().any(|source|{
                    matches!(source,crate::file::Trigger::Feed{connector,feed} if key==&format!("{connector}/{feed}"))
                }));
                self.frontiers.retain(|id, _| {
                    file.on
                        .iter()
                        .any(|trigger| trigger.is_clock() && trigger.id() == *id)
                });
            }
        }
        self.active = Some(revision.to_owned());
        self.pending = None;
    }

    fn fold(&mut self, version: u64, event: &RecordEvent) {
        let paired = version == self.version;
        self.version = version;
        match event {
            RecordEvent::Revision { digest, bytes, .. } => {
                if self.removed {
                    // History remains available to open runs. A reused name
                    // has no previous revision to inherit or widen.
                    self.active = None;
                    self.pending = None;
                    self.status = Status::New;
                }
                self.removed = false;
                self.removed_entry = None;
                // A valid file clears the couldn't-run its invalid one left.
                self.invalid_file = false;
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
                    self.activate(digest);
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
                self.activate(revision);
                self.failures = 0;
                self.outages = 0;
                self.outage = None;
                self.retry_at = None;
                self.failed = None;
                // A new start grants no permission to shorten a pending delay.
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
            RecordEvent::Removed { unlink, .. } => {
                self.removed = true;
                self.last_removal = version;
                self.checked_deliveries = self.position;
                self.delivery_hold = None;
                self.removed_entry = unlink.clone();
                self.wakes.clear();
                self.proposals.clear();
                // The original run history and reservations stay in the
                // record. No decisions or schedules govern the next file.
                self.unwritten.retain(|write| write.target.is_some());
                if let Some(token) = unlink {
                    self.pending_unlink(token.clone());
                }
                self.answers.clear();
                self.decided.clear();
                self.settled.clear();
                self.last_answered_at = None;
                self.started_at = None;
                self.cursors.clear();
                self.tokens.clear();
                self.unbound_tokens.clear();
                self.feeds_failing.clear();
                self.batches.clear();
                self.admissions.clear();
                self.show_batch();
                self.goal = GoalState {
                    checking: self.goal.checking.take(),
                    ..GoalState::default()
                };
                self.frontiers.clear();
                self.setup.clear();
                self.connections.clear();
            }
            RecordEvent::Resumed { by, batch, .. } => {
                // A legacy explicit retry carried no position. It could
                // only address the solitary serial pause still in force.
                if self.decision().is_some() && !by.is_person() {
                    return;
                }
                let target = batch.or_else(|| {
                    self.decision()
                        .filter(|b| {
                            // A legacy decline or skip wrote Resumed beside
                            // the original decision in the same commit.
                            !paired
                                && !b.wake.overlapping
                                && matches!(self.status, Status::Paused { asks: None, .. })
                        })
                        .map(|b| b.wake.from)
                });
                if let Some(from) = target {
                    if let Some(batch) = self.batches.get_mut(&from) {
                        batch.pause = None;
                        batch.failures = 0;
                        batch.outages = 0;
                        batch.retry_at = None;
                    }
                    self.admissions.remove(&from);
                } else {
                    self.goal.missed_in_a_row = 0;
                }
                self.show_batch();
                self.resume_after_decision();
            }
            RecordEvent::Paused { why, asks, run, .. } => {
                if asks.is_none()
                    && let Some(batch) = self.batches.values_mut().find(|batch| {
                        run.as_ref()
                            .map_or(!batch.wake.overlapping, |r| batch.wake.run == *r)
                    })
                {
                    batch.pause = Some(why.clone());
                    if matches!(self.status, Status::Stopped { .. }) {
                        return;
                    }
                }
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
                self.admitted(Admitted::Wake);
                // Only a successfully admitted conversation message can
                // claim the next batch while the previous one is open.
                if let Some(mut previous) = self.live.take() {
                    previous.overlapping = true;
                    self.position = self.position.max(previous.through);
                    self.parked.insert(previous.run.clone(), previous);
                }
                // A smaller batch policy retries a prefix. The rest has
                // already been attempted too and keeps its own deadline.
                if let Some(prior) = self.batches.get(from)
                    && prior.wake.through > *through
                {
                    let mut suffix = prior.clone();
                    suffix.wake.from = through.saturating_add(1);
                    self.batches.insert(suffix.wake.from, suffix);
                }
                self.live = Some(Live {
                    lifetime: self.last_removal,
                    overlapping: !self.parked.is_empty()
                        || self.batches.get(from).is_some_and(|b| b.wake.overlapping),
                    run: run.clone(),
                    from: *from,
                    through: *through,
                    revision: revision.clone(),
                    at: at.clone(),
                });
                // A narrower batch limit can split an unclaimed range.
                if let Some(delay) = self.admissions.remove(from)
                    && delay.through.is_some_and(|end| end > *through)
                {
                    self.admissions.insert(through.saturating_add(1), delay);
                }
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
                self.admitted(Admitted::Check);
                // A check sits beside the wakes and the person's runs, and
                // takes nothing of theirs.
                self.goal.admission = None;
                self.goal.checking = Some(Checking {
                    lifetime: self.last_removal,
                    origin: self.origin_token(),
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
                        lifetime: self.last_removal,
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
                // Superseded checks settle without a verdict. Neither kind
                // of check counts towards the loop's own wakes.
                if self
                    .goal
                    .checking
                    .take_if(|checking| checking.run == *run)
                    .is_some()
                {
                    return;
                }
                let retired = self
                    .people
                    .values()
                    .any(|p| p.run == *run && p.lifetime != self.last_removal);
                self.people.retain(|_, person| person.run != *run);
                let wake = self
                    .parked
                    .remove(run)
                    .or_else(|| self.live.take_if(|live| live.run == *run));
                if retired
                    || wake
                        .as_ref()
                        .is_some_and(|w| w.lifetime != self.last_removal)
                {
                    return;
                }
                if let Some(wake) = wake {
                    // Only concurrent claims advance assignment ahead of
                    // settlement. A serial failure owns the same ladder
                    // without moving the ordinary inbox cursor.
                    if wake.overlapping || through.is_some() {
                        self.position = self.position.max(through.unwrap_or(wake.through));
                    }
                    let prior = self.batches.remove(&wake.from);
                    if through.is_none() && !ending.moves() {
                        let failures = if !matches!(ending, Ending::Unavailable { .. }) {
                            prior
                                .as_ref()
                                .map_or(1, |batch| batch.failures.saturating_add(1))
                        } else {
                            0
                        };
                        let outages = if matches!(ending, Ending::Unavailable { .. }) {
                            prior
                                .as_ref()
                                .map_or(1, |batch| batch.outages.saturating_add(1))
                        } else {
                            0
                        };
                        self.batches.insert(
                            wake.from,
                            FailedBatch {
                                since: prior
                                    .as_ref()
                                    .filter(|old| {
                                        (old.failures > 0 && failures > 0)
                                            || (old.outages > 0 && outages > 0)
                                    })
                                    .map_or_else(|| at.clone(), |old| old.since.clone()),
                                wake: wake.clone(),
                                pause: Self::pause_after(
                                    ending,
                                    failures,
                                    self.file_of(&wake.revision)
                                        .and_then(|file| file.policy.on_failure.pause_after),
                                ),
                                failures,
                                outages,
                                last: Last {
                                    run: run.clone(),
                                    ending: ending.clone(),
                                    at: at.clone(),
                                },
                                retry_at: retry_at.as_deref().and_then(instant),
                            },
                        );
                    }
                    self.show_batch();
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
                if refused.is_some() || (self.last_removal != 0 && !self.owns_proposal(run)) {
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
                        // Replacing the proposal retires its old decision
                        // handle. A page still showing it cannot approve
                        // different instructions from the same run.
                        self.proposals.retain(|_, prior| {
                            if prior.run != *run {
                                return true;
                            }
                            match (&prior.proposal, proposal) {
                                (
                                    Proposal::Change { target: a, .. },
                                    Proposal::Change { target: b, .. },
                                ) => a != b,
                                (
                                    Proposal::NewLoop { name: a, .. },
                                    Proposal::NewLoop { name: b, .. },
                                )
                                | (
                                    Proposal::Start { target: a, .. },
                                    Proposal::Start { target: b, .. },
                                )
                                | (
                                    Proposal::Remove { target: a, .. },
                                    Proposal::Remove { target: b, .. },
                                ) => a != b,
                                _ => true,
                            }
                        });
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
                let releases = !accepted && self.asks().is_some_and(|asked| asked.id == *id);
                if let Some(pending) = self.proposals.remove(id) {
                    if releases {
                        self.resume_after_decision();
                    }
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
            RecordEvent::Skipped { through, by, .. } => {
                if !by.is_person() && self.decision().is_some() {
                    return;
                }
                if let Some(from) = self
                    .decision()
                    .filter(|batch| batch.wake.through == *through)
                    .map(|batch| batch.wake.from)
                {
                    self.batches.remove(&from);
                    self.admissions.remove(&from);
                    self.show_batch();
                    // The paired Resumed restores any independent decision.
                    self.position = self.position.max(*through);
                    return;
                }
                self.admissions.remove(&self.position.saturating_add(1));
                self.position = self.position.max(*through);
                self.batches.retain(|_, b| b.wake.through != *through);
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
                check: true,
                at,
                ..
            } => {
                let attempts = self
                    .goal
                    .admission
                    .as_ref()
                    .map_or(1, |failed| failed.attempts.saturating_add(1));
                let since = self
                    .goal
                    .admission
                    .as_ref()
                    .map_or_else(|| at.clone(), |delay| delay.since.clone());
                self.goal.admission = instant(retry_at).map(|retry_at| CheckDelay {
                    since,
                    why: why.clone(),
                    retry_at,
                    attempts,
                });
            }
            RecordEvent::Couldnt {
                why,
                retry_at,
                check: false,
                through,
                file,
                at,
            } => {
                if *file {
                    self.invalid_file = true;
                    self.couldnt = Some(why.clone());
                    return;
                }
                let Some(retry_at) = instant(retry_at) else {
                    return;
                };
                // Every retry of an overlapping gap ends at its recorded
                // through. An unassigned historic refusal owns no range.
                let from = through.map_or(0, |end| {
                    self.batches
                        .values()
                        .find(|batch| batch.wake.through == end)
                        .map_or_else(|| self.first_unclaimed(), |batch| batch.wake.from)
                });
                if let Some(end) = through
                    && let Some(prior) = self.admission_for(from)
                    && prior.through.is_some_and(|old| old > *end)
                {
                    self.admissions.insert(end.saturating_add(1), prior.clone());
                }
                let prior = self.admission_for(from);
                self.admissions.insert(
                    from,
                    WakeDelay {
                        seen: None,
                        attempts: prior.map_or(1, |delay| delay.attempts.saturating_add(1)),
                        since: prior
                            .map(|delay| delay.since)
                            .or_else(|| instant(at))
                            .unwrap_or(retry_at),
                        why: why.clone(),
                        through: *through,
                        retry_at,
                    },
                );
            }
            RecordEvent::Written { target, .. } => {
                // An old token cannot distinguish a replacement from the
                // removed file. Written ends the stopped reconciliation.
                // Keep current identities to detect a lost directory sync.
                if self.removed
                    && target.is_none()
                    && self
                        .removed_entry
                        .as_deref()
                        .is_some_and(|token| !crate::edits::supported_token(token))
                {
                    self.removed_entry = None;
                }
                self.unwritten.retain(|writes| writes.target != *target);
            }
            RecordEvent::Token { name, digest, at } => {
                // A token issued while no revision owned this name belongs
                // to no loop. A new draft is recorded with its first token.
                if self.removed {
                    self.unbound_tokens.insert(name.clone(), at.clone());
                } else {
                    self.unbound_tokens.remove(name);
                    self.tokens.insert(name.clone(), digest.clone());
                }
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
                // Decided accompanies Settled. The history keeps retired
                // decisions, but only a current settlement informs a wake.
                if self.settled.back().is_none_or(|last| last.run != *run) {
                    return;
                }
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
    pub(crate) fn file_of(&self, revision: &str) -> Option<crate::file::LoopFile> {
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
