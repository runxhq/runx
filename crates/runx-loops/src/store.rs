//! Reading a loop's record into its state, and the one way anything writes
//! it: an act decides from the record as it stood, what it decided commits
//! at the version it read, every append or none, and an act another
//! writer's commit overtook decides again on the record as that left it.

use runx_runtime::{At, HostAppend, HostStreamError, Read};
use serde_json::Value;

use crate::file::LoopName;
use crate::records::{InboxEvent, Keys, RecordEvent, join, split};
use crate::state::LoopState;
use crate::{LoopError, Loops};

/// How many events one read of a stream takes.
const PAGE: usize = 500;

/// Where an inbox event sits: its version in the inbox, its place in the
/// store's commit order, and when it was committed.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Placed<'a> {
    pub(crate) version: u64,
    pub(crate) sequence: u64,
    pub(crate) at: &'a str,
}

/// What a commit did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Committed {
    /// Appended.
    Done,
    /// An event's identity was in the inbox already: nothing was appended.
    Duplicate,
}

/// What an act decided from a loop's record as it stood when read.
pub(crate) enum Decision<T> {
    /// Commit `record` on the loop's record, and `inbox` on the inbox of
    /// the loop it names, the loop's own or another's, then answer `answer`.
    /// Nothing at all, for an act that decided nothing changes.
    Commit {
        record: Vec<RecordEvent>,
        inbox: Option<Box<(LoopName, InboxEvent)>>,
        // A proposal to act on another loop is answered in the same
        // transaction that records that action.
        acceptance: Option<Box<(LoopName, RecordEvent)>>,
        answer: T,
    },
    /// A run's start that committed the act's facts with it landed them, and
    /// the record is `after` as read once it had.
    Claimed { after: Box<LoopState>, answer: T },
    /// A run's start found the record moved before its claim committed: no
    /// run started, and the act decides again.
    Overtaken,
}

impl<T> Decision<T> {
    pub(crate) fn action(
        record: Vec<RecordEvent>,
        answer: T,
        acceptance: Option<(&LoopName, &RecordEvent)>,
    ) -> Self {
        Self::Commit {
            record,
            inbox: None,
            answer,
            acceptance: acceptance.map(|(from, event)| Box::new((from.clone(), event.clone()))),
        }
    }

    /// Commit nothing, and answer `answer`.
    pub(crate) const fn answer(answer: T) -> Self {
        Self::Commit {
            record: Vec::new(),
            inbox: None,
            acceptance: None,
            answer,
        }
    }

    /// Commit `record`, and answer `answer`.
    pub(crate) const fn commit(record: Vec<RecordEvent>, answer: T) -> Self {
        Self::Commit {
            record,
            inbox: None,
            acceptance: None,
            answer,
        }
    }
}

/// How a run's start that committed its claim with it went, as the record
/// read after says.
pub(crate) enum Claim<R> {
    /// The claim landed, the run's start ending as it did.
    Landed(Result<R, String>),
    /// The record moved before the claim committed: no run started.
    Overtaken,
    /// No run started, the record as it was: why, in the start's words.
    Failed(String),
}

/// What committing one decision did.
enum Landed {
    /// Appended, with the version the record's facts were appended at, when
    /// it had any.
    Done(Option<u64>),
    /// The inbox event's identity was there already: the record's facts
    /// were appended without it, at the version given when it had any.
    Duplicate(Option<u64>),
    /// Another writer committed to the record first.
    Overtaken,
}

fn to_store(value: Value) -> Result<runx_contracts::JsonValue, LoopError> {
    serde_json::from_value(value).map_err(|error| LoopError::json("encoding a loop event", &error))
}

fn from_store(value: &runx_contracts::JsonValue) -> Result<Value, LoopError> {
    serde_json::to_value(value).map_err(|error| LoopError::json("reading a loop event", &error))
}

impl Loops {
    /// A settled run's warning can outlive the recent history in the
    /// summary. Remember only its match and the version searched, advancing
    /// the projection on new facts within this lifetime.
    pub(crate) fn admitted_in_lifetime(
        &self,
        read: &Read<'_>,
        name: &LoopName,
        removal: u64,
        run: &str,
    ) -> Result<bool, LoopError> {
        let host = self.streams.kind();
        let found = read.model(
            "loops.admitted",
            (&[host.as_str()], name.as_str()),
            &format!("{host}/{name}/{removal}/{run}"),
            |read, position: &mut (u64, bool)| {
                if !position.1 {
                    self.each_fact_after(read,name,position.0.max(removal),|placed,event|{
                        position.0=placed.version;
                        if let RecordEvent::Woke{run:id,..}|RecordEvent::Ran{run:id,..}=event
                            && id==run {
                            position.1=true;
                        }
                        Ok(())
                    })?;
                }
                Ok::<_, LoopError>(())
            },
        )?;
        Ok(found.1)
    }

    /// Loop `name`'s state at the moment `read` reads, folded from its whole
    /// record: kept as a model of it where the store keeps models, and
    /// folded on from the version it stood at as the loop's streams move,
    /// since a record is only ever appended to.
    ///
    /// # Errors
    ///
    /// Returns why its record couldn't be read.
    pub fn state(
        &self,
        read: &Read<'_>,
        name: &LoopName,
    ) -> Result<std::sync::Arc<LoopState>, LoopError> {
        let host = self.streams.kind();
        let mut state = read.model(
            "loops.state",
            (&[host.as_str()], name.as_str()),
            &format!("{host}/{}", name.as_str()),
            |read, state: &mut LoopState| {
                let from = state.version;
                self.each_fact_after(read, name, from, |placed, mut event| {
                    if let RecordEvent::Couldnt {
                        file: false,
                        through,
                        check,
                        at,
                        ..
                    } = &mut event
                        && through.is_none()
                        && !*check
                    {
                        (*check, *through) =
                            self.refusal_origin(read, name, state, placed.sequence, at)?;
                    }
                    if matches!(event, RecordEvent::Removed { .. }) {
                        // Order by the store transaction, not the two streams'
                        // unrelated versions or wall clocks. An old request
                        // cannot be served by a new loop with this name.
                        self.each_inbox_after(read, name, state.position, |item, _| {
                            if item.sequence <= placed.sequence {
                                state.position = item.version;
                            }
                        })?;
                    }
                    state.apply(placed.version, &event);
                    Ok(())
                })?;
                // The inbox can move without a new record fact. Retain the
                // ownership record even when this lifetime needs attention.
                if state.last_removal != 0 {
                    self.each_inbox_after(read, name, state.checked_deliveries, |item, event| {
                        state.checked_deliveries = item.version;
                        if event.provider_delivery()
                            && event
                                .identity()
                                .split_once('/')
                                .is_none_or(|(kind, _)| kind != event.kind())
                        {
                            state
                                .delivery_hold
                                .get_or_insert_with(|| item.at.to_owned());
                        }
                    })?;
                }
                Ok::<_, LoopError>(())
            },
        )?;
        // A power cut can undo an unlink even after Written. Reconcile
        // outside the durable fold. An inaccessible entry holds only this
        // name, so the host retries it and reports any error on that loop.
        if state.removed
            && !state.removing()
            && let Some(token) = &state.removed_entry
            && crate::edits::removal_pending(&name.path(self.cwd()), token).unwrap_or(true)
        {
            let original = token.clone();
            std::sync::Arc::make_mut(&mut state).pending_unlink(original);
        }
        // This hold is a projection, never a cached fact. New evidence
        // must see the underlying status, just as a cold replay would.
        if state.unassigned() && state.status == crate::Status::Running {
            std::sync::Arc::make_mut(&mut state).status = crate::Status::Paused {
                why: "A previous refusal could belong to a wake or a goal check. Review both before retrying.".into(),
                asks: None,
            };
        }
        Ok(state)
    }

    /// Reconcile an unscoped refusal at the record boundary. Only the
    /// inbox and check eligibility *at that commit* count. Neither the
    /// reason text nor a later message is evidence of what failed.
    fn refusal_origin(
        &self,
        read: &Read<'_>,
        name: &LoopName,
        state: &LoopState,
        sequence: u64,
        at: &str,
    ) -> Result<(bool, Option<u64>), LoopError> {
        let file = state.active_file().transpose()?;
        let due = file.as_ref().and_then(|file| {
            // Untyped records were written when retry cadence started at
            // launch, even when the evaluator took longer than its delay.
            if file.goal.is_some() && state.goal.checking.is_none() && state.goal.couldnts > 0 {
                state
                    .goal
                    .last_started
                    .as_deref()
                    .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                    .map(|started| started.to_utc() + file.policy.retry_after(state.goal.couldnts))
            } else {
                Self::check_due(state, file)
            }
        });
        let checking = state.status == crate::Status::Running
            && (state.goal.admission.is_some()
                || due
                    .zip(chrono::DateTime::parse_from_rfc3339(at).ok())
                    .is_some_and(|(due, at)| due <= at));
        let pending = if state.live.is_none() {
            let inbox = Keys::of(name).inbox;
            let limit = file.as_ref().map_or(1, |file| file.policy.batch);
            self.streams
                .read_after(read, &inbox, state.position, limit as usize)?
                .iter()
                .rev()
                .find(|event| event.sequence < sequence)
                .map(|event| event.version)
        } else {
            None
        };
        Ok(match (checking, pending) {
            (true, None) => (true, None),
            (false, through) => (false, through),
            (true, Some(_)) => (false, None),
        })
    }

    /// Loop `name`'s state as the store holds it now: what a writer acts on,
    /// its own to change, and commits after at the version it read.
    ///
    /// # Errors
    ///
    /// Returns why its record couldn't be read.
    pub fn state_now(&self, name: &LoopName) -> Result<LoopState, LoopError> {
        self.moment(|read| self.state(read, name).map(std::sync::Arc::unwrap_or_clone))
    }

    /// Every loop here as the store holds it now, as a writer reads them.
    ///
    /// # Errors
    ///
    /// Returns why `loops/` or a record couldn't be read.
    pub fn names_now(&self) -> Result<Vec<crate::file::LoopName>, LoopError> {
        self.moment(|read| self.names(read))
    }

    /// The store the loops are kept in: its latest, as a writer reads what
    /// it appends after.
    #[must_use]
    pub fn store(&self) -> &std::sync::Arc<runx_runtime::KernelStore> {
        self.streams.store()
    }

    /// Run `read` at one moment of the workspace's store, with the models
    /// the store keeps, if it keeps them. The loops' files are read as they
    /// stand.
    ///
    /// # Errors
    ///
    /// Returns why the store couldn't be read, or what `read` returned.
    pub fn moment<T>(
        &self,
        read: impl FnOnce(&Read<'_>) -> Result<T, LoopError>,
    ) -> Result<T, LoopError> {
        self.streams.store().read(read)
    }

    /// Each fact of loop `name`'s record committed after version `after`
    /// where `at` reads, in order, a page at a time, with where the entry
    /// that holds it sits.
    pub(crate) fn each_fact_after(
        &self,
        at: &impl At,
        name: &LoopName,
        mut after: u64,
        mut each: impl FnMut(Placed<'_>, RecordEvent) -> Result<(), LoopError>,
    ) -> Result<(), LoopError> {
        let keys = Keys::of(name);
        loop {
            let page = self.streams.read_after(at, &keys.record, after, PAGE)?;
            let Some(last) = page.last() else {
                return Ok(());
            };
            after = last.version;
            for record in &page {
                // An entry is one commit: its facts, in the order decided.
                let facts = from_store(&record.data)?
                    .get_mut("facts")
                    .map(Value::take)
                    .and_then(|facts| match facts {
                        Value::Array(facts) => Some(facts),
                        _ => None,
                    })
                    .ok_or_else(|| {
                        LoopError::Runtime(format!(
                            "loop {name}'s record holds an entry with no facts at version {}",
                            record.version
                        ))
                    })?;
                for fact in facts {
                    let event: RecordEvent = serde_json::from_value(fact)
                        .map_err(|error| LoopError::json("reading a loop's record", &error))?;
                    each(
                        Placed {
                            version: record.version,
                            sequence: record.sequence,
                            at: &record.committed_at,
                        },
                        event,
                    )?;
                }
            }
        }
    }

    /// The inbox's events after `after`: at most `limit` of them and
    /// `bytes` bytes, though always the first.
    pub(crate) fn inbox_after(
        &self,
        at: &impl At,
        name: &LoopName,
        after: u64,
        limit: u32,
        bytes: u64,
    ) -> Result<Vec<(u64, InboxEvent)>, LoopError> {
        let keys = Keys::of(name);
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let page = self.streams.read_after(at, &keys.inbox, after, limit)?;
        let mut events = Vec::with_capacity(page.len());
        let mut taken = 0_u64;
        for record in page {
            let data = from_store(&record.data)?;
            let size = u64::try_from(data.to_string().len()).unwrap_or(u64::MAX);
            if !events.is_empty() && taken.saturating_add(size) > bytes {
                break;
            }
            taken = taken.saturating_add(size);
            let event: InboxEvent = join(&record.event_type, data)
                .map_err(|error| LoopError::json("reading a loop's inbox", &error))?;
            events.push((record.version, event));
        }
        Ok(events)
    }

    /// Each event of loop `name`'s inbox after version `after`, in order,
    /// with its version, its place in the store's commit order and when it
    /// was committed.
    pub(crate) fn each_inbox_after(
        &self,
        at: &impl At,
        name: &LoopName,
        mut after: u64,
        mut each: impl FnMut(Placed<'_>, InboxEvent),
    ) -> Result<(), LoopError> {
        let keys = Keys::of(name);
        loop {
            let page = self.streams.read_after(at, &keys.inbox, after, PAGE)?;
            let Some(last) = page.last() else {
                return Ok(());
            };
            after = last.version;
            for record in page {
                let event: InboxEvent = join(&record.event_type, from_store(&record.data)?)
                    .map_err(|error| LoopError::json("reading a loop's inbox", &error))?;
                each(
                    Placed {
                        version: record.version,
                        sequence: record.sequence,
                        at: &record.committed_at,
                    },
                    event,
                );
            }
        }
    }

    /// The inbox's version where `at` reads: how many events it holds.
    pub(crate) fn inbox_version(&self, at: &impl At, name: &LoopName) -> Result<u64, LoopError> {
        Ok(self.streams.version(at, &Keys::of(name).inbox)?)
    }

    /// The append that puts `facts` on loop `name`'s record after the
    /// version `state` read: one entry, the commit's, typed by its first
    /// fact. None for no facts.
    pub(crate) fn record_append(
        name: &LoopName,
        state: &LoopState,
        facts: &[RecordEvent],
    ) -> Result<Option<HostAppend>, LoopError> {
        let Some(first) = facts.first() else {
            return Ok(None);
        };
        let (event_type, _) =
            split(first).map_err(|error| LoopError::json("encoding a loop event", &error))?;
        let facts = serde_json::to_value(facts)
            .map_err(|error| LoopError::json("encoding a loop event", &error))?;
        Ok(Some(HostAppend {
            key: Keys::of(name).record,
            expected: Some(state.version),
            event_type,
            data: to_store(serde_json::json!({ "facts": facts }))?,
        }))
    }

    /// Decide on loop `name` from `state`, its record as the writer holds
    /// it, and commit what `act` decided at the version it read. When another
    /// writer committed first, the record is read again and `act` decides
    /// again on it, until what it decides lands: no writer is ever refused
    /// because another committed first. `state` is left as the record stands
    /// after the commit, its facts folded at the version they were appended
    /// at, which is what reading it again would fold. What `act` answered,
    /// and whether an inbox event's identity was there already.
    ///
    /// # Errors
    ///
    /// Returns what `act` returned, or why the record couldn't be read or
    /// written.
    pub(crate) fn decide<T>(
        &self,
        name: &LoopName,
        state: &mut LoopState,
        mut act: impl FnMut(&LoopState) -> Result<Decision<T>, LoopError>,
    ) -> Result<(T, Committed), LoopError> {
        loop {
            match act(state)? {
                Decision::Commit {
                    record,
                    inbox,
                    acceptance,
                    answer,
                } => {
                    let landed = match self.land(
                        name,
                        state,
                        &record,
                        inbox.as_deref(),
                        acceptance.as_deref(),
                    )? {
                        Landed::Done(version) => Some((version, Committed::Done)),
                        Landed::Duplicate(version) => Some((version, Committed::Duplicate)),
                        Landed::Overtaken => None,
                    };
                    if let Some((version, committed)) = landed {
                        if record
                            .iter()
                            .any(|event| matches!(event, RecordEvent::Removed { .. }))
                        {
                            *state = self.state_now(name)?;
                        } else if let Some(version) = version {
                            for fact in &record {
                                state.apply(version, fact);
                            }
                        }
                        return Ok((answer, committed));
                    }
                }
                Decision::Claimed { after, answer } => {
                    *state = *after;
                    return Ok((answer, Committed::Done));
                }
                Decision::Overtaken => {}
            }
            *state = self.state_now(name)?;
        }
    }

    /// Decide on loop `name` as [`Loops::decide`] does, from its record as
    /// the store holds it now.
    ///
    /// # Errors
    ///
    /// As [`Loops::decide`].
    pub(crate) fn decide_now<T>(
        &self,
        name: &LoopName,
        act: impl FnMut(&LoopState) -> Result<Decision<T>, LoopError>,
    ) -> Result<(LoopState, T), LoopError> {
        let mut state = self.state_now(name)?;
        let (answer, _) = self.decide(name, &mut state, act)?;
        Ok((state, answer))
    }

    /// Record `facts` on loop `name`'s record as it stands when they're
    /// written: what's noted whatever else the record holds, decided on
    /// nothing it read. The record after.
    ///
    /// # Errors
    ///
    /// Returns why the record couldn't be read or written.
    #[cfg(test)]
    pub(crate) fn note(
        &self,
        name: &LoopName,
        facts: Vec<RecordEvent>,
    ) -> Result<LoopState, LoopError> {
        self.decide_now(name, |_| Ok(Decision::commit(facts.clone(), ())))
            .map(|(state, ())| state)
    }

    /// Put an event once, under the caller's file lock.
    pub(crate) fn put(&self, name: &LoopName, event: &InboxEvent) -> Result<Committed, LoopError> {
        self.put_if(name, event, |_| Ok(()))
    }

    /// Check a source again on any conflicting record commit. A feed's
    /// network read never holds a file lock or an open transaction.
    pub(crate) fn put_if(
        &self,
        name: &LoopName,
        event: &InboxEvent,
        check: impl Fn(&LoopState) -> Result<(), LoopError>,
    ) -> Result<Committed, LoopError> {
        let mut state = self.state_now(name)?;
        self.decide(name, &mut state, |state| {
            check(state)?;
            Ok(Decision::Commit {
                acceptance: None,
                record: Vec::new(),
                inbox: Some(Box::new((name.clone(), event.clone()))),
                answer: (),
            })
        })
        .map(|((), committed)| committed)
    }

    /// How a run's start that committed its claim with it went, `started`
    /// on the record `name` held at version `version`: landed when a fact
    /// the record holds after that version is the claim (`ours`), overtaken
    /// when the record moved before the claim could commit, and failed
    /// otherwise. A record is only appended to, so a claim that landed is
    /// there whatever settled its run since. The record read after beside
    /// it.
    ///
    /// # Errors
    ///
    /// Returns why the record couldn't be read.
    pub(crate) fn claim<R>(
        &self,
        name: &LoopName,
        version: u64,
        started: Result<R, String>,
        ours: impl Fn(&RecordEvent) -> bool,
    ) -> Result<(Claim<R>, Box<LoopState>), LoopError> {
        let (landed, after) = self.moment(|read| {
            let mut landed = false;
            self.each_fact_after(read, name, version, |_, fact| {
                landed |= ours(&fact);
                Ok(())
            })?;
            Ok((
                landed,
                Box::new(std::sync::Arc::unwrap_or_clone(self.state(read, name)?)),
            ))
        })?;
        let claim = match started {
            started if landed => Claim::Landed(started),
            Ok(started) => Claim::Landed(Ok(started)),
            Err(_) if after.version != version => Claim::Overtaken,
            Err(why) => Claim::Failed(why),
        };
        Ok((claim, after))
    }

    // Provider IDs are stable even across upgrades. Reuse the same
    // stream only if its last delivery predates this loop's removal.
    // Both the record and this exact seen version are guarded at commit.
    fn seen_before_removal(
        &self,
        keys: &Keys,
        seen: &str,
        removal: u64,
    ) -> Result<Option<u64>, LoopError> {
        self.moment(|read| {
            let version = self.streams.version(read, seen)?;
            if version == 0 {
                return Ok(None);
            }
            let latest = self.streams.read_after(read, seen, version - 1, 1)?;
            let boundary = self
                .streams
                .read_after(read, &keys.record, removal - 1, 1)?;
            Ok(latest
                .first()
                .zip(boundary.first())
                .filter(|(delivery, removed)| delivery.sequence < removed.sequence)
                .map(|_| version))
        })
    }

    /// Commit `record` after the version `state` read, and `inbox` after the
    /// version of the inbox of the loop it names, which may be another, once
    /// for its identity: both land, or neither does, but an event whose
    /// identity is there already leaves the record's facts to land alone.
    /// A competing append to the inbox or record requires a new decision.
    fn land(
        &self,
        name: &LoopName,
        state: &LoopState,
        record: &[RecordEvent],
        mut inbox: Option<&(LoopName, InboxEvent)>,
        acceptance: Option<&(LoopName, RecordEvent)>,
    ) -> Result<Landed, LoopError> {
        let inbox_keys = inbox.map(|(to, _)| Keys::of(to));
        // A routed answer appends to the source record and depends on the
        // destination record. The inbox version below guards the other
        // half of the destination's eligibility in the same transaction.
        let routed = match inbox {
            Some((to, _)) if to != name => Some(self.state_now(to)?),
            _ => None,
        };
        let destination = routed.as_ref().unwrap_or(state);
        if let Some((to, _)) = inbox
            && destination.delivery_hold.is_some()
        {
            return Err(LoopError::Refused(format!(
                "loop {to} has incompatible delivery identities. Reconcile its inbox against a stopped snapshot."
            )));
        }
        let mut duplicate = false;
        // A try that loses saw another writer add first: try until this lands.
        loop {
            let mut appends = Self::record_append(name, state, record)?
                .into_iter()
                .collect::<Vec<_>>();
            if let Some((from, event)) = acceptance {
                let source = self.state_now(from)?;
                if from == name
                    || !matches!(event,RecordEvent::Answered{id,accepted:true,..} if source.proposals.contains_key(id))
                {
                    return Err(LoopError::Moved(from.to_string()));
                }
                appends.extend(Self::record_append(
                    from,
                    &source,
                    std::slice::from_ref(event),
                )?);
            }
            if let (Some((_, event)), Some(keys)) = (inbox, &inbox_keys) {
                let (event_type, data) = split(event)
                    .map_err(|error| LoopError::json("encoding an inbox event", &error))?;
                let version = if destination.last_removal != 0 {
                    destination.checked_deliveries
                } else {
                    self.streams.version(self.streams.store(), &keys.inbox)?
                };
                appends.push(HostAppend {
                    key: keys.inbox.clone(),
                    expected: Some(version),
                    event_type,
                    data: to_store(data)?,
                });
                let key = keys.seen(event.identity());
                let expected = if event.provider_delivery() && destination.last_removal != 0 {
                    self.seen_before_removal(keys, &key, destination.last_removal)?
                } else {
                    None
                };
                appends.push(HostAppend {
                    key,
                    expected,
                    event_type: "seen".to_owned(),
                    data: to_store(serde_json::json!({ "identity": event.identity() }))?,
                });
            }
            let landed = |version| {
                if duplicate {
                    Landed::Duplicate(version)
                } else {
                    Landed::Done(version)
                }
            };
            if appends.is_empty() {
                return Ok(landed(None));
            }
            // An inbox-only delivery relies on a record it leaves
            // unchanged. Guard that read in the same store transaction.
            let keys = Keys::of(name);
            let guard = match (&routed, &inbox_keys) {
                (Some(dest), Some(to)) => Some((to.record.as_str(), dest.version)),
                _ => record
                    .is_empty()
                    .then_some((keys.record.as_str(), state.version)),
            };
            match self.streams.append_if(appends, guard) {
                // The record's facts are its first append, when it has any.
                Ok(versions) => {
                    return Ok(landed(
                        versions.first().copied().filter(|_| !record.is_empty()),
                    ));
                }
                // Its facts land without the event that's there already.
                Err(HostStreamError::Conflict { key, .. }) if key.contains("/seen/") => {
                    duplicate = true;
                    inbox = None;
                }
                Err(HostStreamError::Conflict { .. }) => return Ok(Landed::Overtaken),
                Err(error) => return Err(error.into()),
            }
        }
    }
}
