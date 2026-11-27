//! Reading a loop's record into its state, and committing what an act
//! decided at the versions it read: every append or none.

use runx_runtime::{HostAppend, HostStreamError};
use serde_json::Value;

use crate::file::LoopName;
use crate::records::{InboxEvent, Keys, RecordEvent, join, split};
use crate::state::LoopState;
use crate::{LoopError, Loops};

/// How many events one read of a stream takes.
const PAGE: usize = 500;

/// Each loop record this process folded, by its store, its host and its
/// key, with the version it was folded to.
type Folded = std::collections::HashMap<(String, String, String), (LoopState, u64)>;

fn folded() -> &'static std::sync::Mutex<Folded> {
    static FOLDED: std::sync::OnceLock<std::sync::Mutex<Folded>> = std::sync::OnceLock::new();
    FOLDED.get_or_init(std::sync::Mutex::default)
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
    /// Loop `name`'s state, folded from its whole record.
    pub(crate) fn read(&self, name: &LoopName) -> Result<LoopState, LoopError> {
        // A record is only ever appended to, and its state a fold of it in
        // order: what this process folded of it before is folded on from
        // where it stood, by the facts committed since. A record behind
        // where that stood is another, folded whole.
        let (store, host) = self.streams.identity();
        let key = (store, host, Keys::of(name).record);
        let head = self.streams.version(&key.2)?;
        let (mut state, mut at) = folded()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .filter(|(_, at)| *at <= head)
            .cloned()
            .unwrap_or_default();
        if at < head {
            self.each_fact_after(name, at, |version, event| {
                state.apply(version, &event);
                at = at.max(version);
            })?;
            folded()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(key, (state.clone(), at));
        }
        Ok(state)
    }

    /// Each fact of loop `name`'s record, in order, with the version of the
    /// entry that holds it.
    pub(crate) fn each_fact(
        &self,
        name: &LoopName,
        each: impl FnMut(u64, RecordEvent),
    ) -> Result<(), LoopError> {
        self.each_fact_after(name, 0, each)
    }

    /// Each fact of loop `name`'s record committed after version `after`, in
    /// order, with the version of the entry that holds it.
    pub(crate) fn each_fact_after(
        &self,
        name: &LoopName,
        mut after: u64,
        mut each: impl FnMut(u64, RecordEvent),
    ) -> Result<(), LoopError> {
        let keys = Keys::of(name);
        loop {
            let page = self.streams.read_after(&keys.record, after, PAGE)?;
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
                    each(record.version, event);
                }
            }
        }
    }

    /// The inbox's events after `after`: at most `limit` of them and
    /// `bytes` bytes, though always the first.
    pub(crate) fn inbox_after(
        &self,
        name: &LoopName,
        after: u64,
        limit: u32,
        bytes: u64,
    ) -> Result<Vec<(u64, InboxEvent)>, LoopError> {
        let keys = Keys::of(name);
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let page = self.streams.read_after(&keys.inbox, after, limit)?;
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
    /// with its version and when it was committed.
    pub(crate) fn each_inbox_after(
        &self,
        name: &LoopName,
        mut after: u64,
        mut each: impl FnMut(u64, &str, InboxEvent),
    ) -> Result<(), LoopError> {
        let keys = Keys::of(name);
        loop {
            let page = self.streams.read_after(&keys.inbox, after, PAGE)?;
            let Some(last) = page.last() else {
                return Ok(());
            };
            after = last.version;
            for record in page {
                let event: InboxEvent = join(&record.event_type, from_store(&record.data)?)
                    .map_err(|error| LoopError::json("reading a loop's inbox", &error))?;
                each(record.version, &record.committed_at, event);
            }
        }
    }

    /// The inbox's version: how many events it holds.
    pub(crate) fn inbox_version(&self, name: &LoopName) -> Result<u64, LoopError> {
        Ok(self.streams.version(&Keys::of(name).inbox)?)
    }

    /// The record's version: how many entries it holds.
    pub(crate) fn record_version(&self, name: &LoopName) -> Result<u64, LoopError> {
        Ok(self.streams.version(&Keys::of(name).record)?)
    }

    /// What names loop `name`'s streams across every store and host.
    pub(crate) fn streams_of(&self, name: &LoopName) -> (String, String, String) {
        let (store, host) = self.streams.identity();
        (store, host, name.as_str().to_owned())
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
        let keys = Keys::of(name);
        // A try that loses saw another writer add first: try until this lands.
        loop {
            let mut appends = Self::record_append(name, state, record)?
                .into_iter()
                .collect::<Vec<_>>();
            if let Some(event) = inbox {
                let (event_type, data) = split(event)
                    .map_err(|error| LoopError::json("encoding an inbox event", &error))?;
                appends.push(HostAppend {
                    key: keys.inbox.clone(),
                    expected: Some(self.streams.version(&keys.inbox)?),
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
                    if key == keys.inbox && record.is_empty() => {}
                Err(HostStreamError::Conflict { .. }) => {
                    return Err(LoopError::Moved(name.to_string()));
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
}
