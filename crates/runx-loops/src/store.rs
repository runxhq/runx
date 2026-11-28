//! Reading a loop's record into its state, and committing what an act
//! decided at the versions it read: every append or none.

use std::sync::Arc;

use runx_runtime::kernel::read_model::{Reducer, pull};
use runx_runtime::{HostAppend, HostStreamError, KernelStore};
use serde_json::Value;

use crate::file::LoopName;
use crate::records::{InboxEvent, Keys, RecordEvent, join, split};
use crate::state::LoopState;
use crate::{LoopError, Loops};

/// How many events one read of a stream takes.
const PAGE: usize = 500;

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
    /// Loop `name`'s state, folded from its whole record, held as a model
    /// of it and folded on as it moves.
    pub(crate) fn read(&self, name: &LoopName) -> Result<LoopState, LoopError> {
        let (_, host) = self.streams.identity();
        Ok((*pull(
            &States { loops: self },
            self.streams.store(),
            &(host, name.as_str().to_owned()),
            self.held_models(),
        )?)
        .clone())
    }

    /// How many models of each kind of a loop's history this process keeps
    /// for the workspace's store.
    pub(crate) fn held_models(&self) -> usize {
        let held = runx_runtime::settings::Count::HeldModels
            .read(&self.env)
            .unwrap_or_else(|_| runx_runtime::settings::Count::HeldModels.default_count());
        usize::try_from(held.get()).unwrap_or(usize::MAX)
    }

    /// Run `read` with every read it makes of the workspace's store at one
    /// moment, as a view of the loops reads it. The loops' files are read as
    /// they stand: `loops/`, and each file in it, are recorded for whoever
    /// shows the view ([`runx_runtime::kernel::read_model`]).
    ///
    /// # Errors
    ///
    /// Returns why the store couldn't be read, or what `read` returned.
    pub fn at_once<T>(&self, read: impl FnOnce() -> Result<T, LoopError>) -> Result<T, LoopError> {
        let dir = self.cwd.join(crate::LOOPS_DIR);
        runx_runtime::kernel::read_model::observe_file(&dir);
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            runx_runtime::kernel::read_model::observe_file(&entry.path());
        }
        self.streams.store().snapshot(|_| read())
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

/// The reducer of a loop's state, by its host's kind and its name: its
/// record, folded on from the version it stood at, since a record is only
/// ever appended to.
struct States<'a> {
    loops: &'a Loops,
}

impl Reducer for States<'_> {
    const NAME: &'static str = "loops.state";
    type Key = (String, String);
    type Model = LoopState;
    type Error = LoopError;

    fn advance(
        &self,
        _store: &Arc<KernelStore>,
        (_, name): &(String, String),
        state: &mut LoopState,
        _from: u64,
        _to: u64,
    ) -> Result<(), LoopError> {
        let name = LoopName::new(name)?;
        let from = state.version;
        self.loops
            .each_fact_after(&name, from, |version, event| state.apply(version, &event))
    }
}
