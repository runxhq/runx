//! Reading a loop's record into its state, and committing what an act
//! decided at the versions it read: every append or none.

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
    /// Appended: with the inbox event's version, where it put one.
    Done { inbox: Option<u64> },
    /// An event's identity was in the inbox already: nothing was appended.
    Duplicate,
}

fn to_store(value: Value) -> Result<runx_contracts::JsonValue, LoopError> {
    serde_json::from_value(value).map_err(|error| LoopError::json("encoding a loop event", &error))
}

fn from_store(value: &runx_contracts::JsonValue) -> Result<Value, LoopError> {
    serde_json::to_value(value).map_err(|error| LoopError::json("reading a loop event", &error))
}

impl Loops {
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
        read.model(
            "loops.state",
            (&[host.as_str()], name.as_str()),
            &format!("{host}/{}", name.as_str()),
            |read, state: &mut LoopState| {
                let from = state.version;
                self.each_fact_after(read, name, from, |placed, event| {
                    state.apply(placed.version, &event);
                    Ok(())
                })
            },
        )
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

    /// Commit `record` after the version `state` read, and `inbox` after the
    /// inbox's version, once for its identity. A record that moved refuses
    /// the whole commit; an inbox another writer added to first is read
    /// again, when nothing goes on the record.
    pub(crate) fn commit(
        &self,
        name: &LoopName,
        state: &LoopState,
        record: &[RecordEvent],
        inbox: Option<&InboxEvent>,
    ) -> Result<Committed, LoopError> {
        self.commit_to(name, state, record, inbox.map(|event| (name, event)))
    }

    /// Commit `record` on loop `name` as [`Loops::commit`] does, and `inbox`
    /// on the inbox of the loop it names, which may be another: both land,
    /// or neither does.
    pub(crate) fn commit_to(
        &self,
        name: &LoopName,
        state: &LoopState,
        record: &[RecordEvent],
        inbox: Option<(&LoopName, &InboxEvent)>,
    ) -> Result<Committed, LoopError> {
        let inbox_keys = inbox.map(|(to, _)| Keys::of(to));
        // A try that loses saw another writer add first: try until this lands.
        loop {
            let mut appends = Self::record_append(name, state, record)?
                .into_iter()
                .collect::<Vec<_>>();
            if let (Some((_, event)), Some(keys)) = (inbox, &inbox_keys) {
                let (event_type, data) = split(event)
                    .map_err(|error| LoopError::json("encoding an inbox event", &error))?;
                appends.push(HostAppend {
                    key: keys.inbox.clone(),
                    expected: Some(self.streams.version(self.streams.store(), &keys.inbox)?),
                    event_type,
                    data: to_store(data)?,
                });
                appends.push(HostAppend {
                    key: keys.seen(event.identity()),
                    expected: None,
                    event_type: "seen".to_owned(),
                    data: to_store(serde_json::json!({ "identity": event.identity() }))?,
                });
            }
            if appends.is_empty() {
                return Ok(Committed::Done { inbox: None });
            }
            // The inbox's append follows the record's, when there is one.
            let at = usize::from(!record.is_empty());
            match self.streams.append(appends) {
                Ok(versions) => {
                    return Ok(Committed::Done {
                        inbox: inbox.and_then(|_| versions.get(at).copied()),
                    });
                }
                Err(HostStreamError::Conflict { key, .. }) if key.contains("/seen/") => {
                    return Ok(Committed::Duplicate);
                }
                Err(HostStreamError::Conflict { key, .. })
                    if inbox_keys.as_ref().is_some_and(|keys| key == keys.inbox)
                        && record.is_empty() => {}
                Err(HostStreamError::Conflict { .. }) => {
                    return Err(LoopError::Moved(name.to_string()));
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
}
