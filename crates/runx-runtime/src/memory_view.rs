//! What runx keeps for the person as a view (`runx.memory.v1`, control §6):
//! the entries the memory runx bundles keeps in the private store a
//! workspace's runs write to, each as its newest version stands, with its
//! earlier versions. runx reads them as its own, through no call, from the
//! store a call there would reach.

use std::collections::BTreeMap;
use std::path::PathBuf;

use runx_contracts::JsonObject;
use runx_contracts::views::{
    MemoryAnswer, MemoryDisabled, MemoryEntry, MemoryKind, MemoryLevel, MemoryVersion,
};

use crate::drivers::store::{OwnedEvent, Watched, private_events};
use crate::kernel::connectors::ConnectorScope;
use crate::{Instances, KernelStore, RunxPaths};

/// The package whose streams hold memory: the one runx bundles.
const MEMORY: &str = "runx/memory";
const DISABLED: &str = "memory.disabled";

/// The memory the runs of the workspace `read` reads keep: the store they keep
/// it in, by its key (the digest of its path, as a view names a store), its
/// position, and its entries, newest kept first.
///
/// # Errors
///
/// Returns why the store couldn't be found or read.
pub fn workspace_memory(
    read: &crate::kernel::store::Read<'_>,
    env: &BTreeMap<String, String>,
) -> Result<(String, u64, Vec<MemoryEntry>), String> {
    let (path, position, events) = private_events(env, &memory_parameters(read, env)?, MEMORY)
        .map_err(|error| error.to_string())?;
    let mut entries = Vec::new();
    let mut events = events.into_iter().peekable();
    while let Some(first) = events.next() {
        let mut history = vec![first];
        while let Some(next) =
            events.next_if(|next| next.stream == history[0].stream && next.key == history[0].key)
        {
            history.push(next);
        }
        entries.extend(entry(&history));
    }
    entries.sort_by(|left, right| right.kept.cmp(&left.kept));
    Ok((KernelStore::key_of(&path), position, entries))
}

/// The file the runs of the workspace `read` reads keep memory in, at the
/// moment it reads: what the always-on hears written for whoever watches
/// memory.
///
/// # Errors
///
/// Returns why its instance couldn't be resolved, or that it isn't a file.
pub fn memory_store(
    read: &crate::kernel::store::Read<'_>,
    env: &BTreeMap<String, String>,
) -> Result<PathBuf, String> {
    crate::drivers::store::private_file(env, &memory_parameters(read, env)?)
        .map_err(|error| error.to_string())
}

/// The file memory is kept in, held to hear it move: anything committed to
/// it by any connection, here or in another process, or another file put at
/// its path. While it's held the file's log stays, so a view opening and
/// closing the file to read it moves none of its files.
pub struct MemoryFile {
    path: PathBuf,
    /// The file held, none while there's none at its path.
    held: Option<Watched>,
}

impl MemoryFile {
    /// The file memory is kept in at `path`, held from its first look.
    #[must_use]
    pub fn at(path: PathBuf) -> Self {
        Self { path, held: None }
    }

    /// Whether it moved since it last looked; on its first look, whether
    /// there's a file.
    ///
    /// # Errors
    ///
    /// Returns why the file at its path couldn't be held or read.
    pub fn moved(&mut self) -> Result<bool, String> {
        match &mut self.held {
            Some(held) if held.holds(&self.path) => {
                held.committed().map_err(|error| error.to_string())
            }
            // Another file is at its path now, or none.
            Some(_) => {
                self.held = None;
                self.hold().map(|_| true)
            }
            None => self.hold(),
        }
    }

    /// Hold the file at its path, if there's one now: whether there is.
    fn hold(&mut self) -> Result<bool, String> {
        if !self.path.exists() {
            return Ok(false);
        }
        self.held =
            Some(crate::drivers::store::observe(&self.path).map_err(|error| error.to_string())?);
        Ok(true)
    }
}

/// The parameters of the `private` instance the runs of the workspace `read`
/// reads keep memory in, at its moment: where a call there would read it,
/// so a view of it names that store beside the private one.
fn memory_parameters(
    read: &crate::kernel::store::Read<'_>,
    env: &BTreeMap<String, String>,
) -> Result<JsonObject, String> {
    private_connector()
        .and_then(|private| {
            Instances::resolve_at(read, &private, env).map_err(|error| error.to_string())
        })
        .map(|instance| instance.parameters)
}

/// The parameters of the `private` instance the runs of the workspace at
/// `paths` keep memory in: where a call there would read it.
pub(crate) fn private_parameters(
    env: &BTreeMap<String, String>,
    paths: &RunxPaths,
) -> Result<JsonObject, String> {
    let private = private_connector()?;
    Instances::new(KernelStore::for_project(paths).map_err(|error| error.to_string())?)
        .resolve(&private, env)
        .map(|instance| instance.parameters)
        .map_err(|error| error.to_string())
}

/// The `private` connector runx carries.
fn private_connector() -> Result<std::sync::Arc<crate::LoadedConnector>, String> {
    ConnectorScope::runtime_capabilities()
        .map_err(|error| error.to_string())?
        .into_iter()
        .find(|connector| connector.name.as_str() == crate::drivers::store::PRIVATE)
        .ok_or_else(|| "runx carries no private connector".to_owned())
}

/// One key's events, in version order, as the entry it is now: none when
/// its stream is none of memory's, or it holds no words.
fn entry(events: &[OwnedEvent]) -> Option<MemoryEntry> {
    let newest = events.last()?;
    let place = Place::of(&newest.stream)?;
    let mut kept = events
        .iter()
        .rev()
        .filter(|event| event.event_type != DISABLED);
    let current = kept.next()?;
    let text = |data: &JsonObject, field: &str| {
        data.get(field)
            .and_then(|value| value.as_str())
            .map(str::to_owned)
    };
    let data = &current.data;
    // Ended document pointers remain available by historical handle. The
    // current workspace view only lists files memory still describes.
    if current.valid_until.is_some()
        && data
            .get("subject")
            .and_then(|value| value.as_str())
            .is_some_and(|subject| subject.starts_with("docs/"))
    {
        return None;
    }
    Some(MemoryEntry {
        handle: format!("memory:{}#{}@{}", newest.stream, newest.key, newest.version).into(),
        kind: place.kind,
        level: place.level,
        workspace: place.workspace.map(Into::into),
        name: place.name.map(Into::into),
        purpose: match place.kind {
            MemoryKind::Said => {
                text(data, "purpose").unwrap_or_else(|| "confirmed_memory".to_owned())
            }
            MemoryKind::Observed => "observation".to_owned(),
        }
        .into(),
        line: text(data, "summary"),
        text: text(data, "text").unwrap_or_default(),
        version: current.version,
        date: text(data, "date"),
        sources: data
            .get("sources")
            .and_then(|sources| sources.as_array())
            .map(|sources| {
                sources
                    .iter()
                    .filter_map(|source| source.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        valid_until: current.valid_until.clone(),
        answers: data
            .get("answers")
            .and_then(|answers| answers.as_object())
            .and_then(|answers| {
                Some(MemoryAnswer {
                    asked_by: text(answers, "asked_by")?,
                    question: text(answers, "question")?,
                })
            }),
        kept: current.committed_at.as_str().into(),
        disabled: (newest.event_type == DISABLED).then(|| MemoryDisabled {
            at: newest.committed_at.as_str().into(),
            reason: text(&newest.data, "reason").unwrap_or_default(),
        }),
        history: kept
            .map(|earlier| MemoryVersion {
                version: earlier.version,
                kept: earlier.committed_at.as_str().into(),
                text: text(&earlier.data, "text").unwrap_or_default(),
                date: text(&earlier.data, "date"),
            })
            .collect(),
    })
}

/// Where a memory stream keeps its entries, as memory names its streams:
/// `<kind>:personal`, `<kind>:workspace:<id>`, and `<kind>:project:<id>:<name>`
/// or `<kind>:brand:<id>:<name>`.
struct Place<'a> {
    kind: MemoryKind,
    level: MemoryLevel,
    workspace: Option<&'a str>,
    name: Option<&'a str>,
}

impl<'a> Place<'a> {
    fn of(stream: &'a str) -> Option<Self> {
        let parts = stream.split(':').collect::<Vec<_>>();
        let kind = match *parts.first()? {
            "said" => MemoryKind::Said,
            "observed" => MemoryKind::Observed,
            _ => return None,
        };
        let (level, workspace, name) = match parts[1..] {
            ["personal"] => (MemoryLevel::Personal, None, None),
            ["workspace", workspace] => (MemoryLevel::Workspace, Some(workspace), None),
            ["project", workspace, name] => (MemoryLevel::Project, Some(workspace), Some(name)),
            ["brand", workspace, name] => (MemoryLevel::Brand, Some(workspace), Some(name)),
            _ => return None,
        };
        if workspace.is_some_and(str::is_empty) || name.is_some_and(str::is_empty) {
            return None;
        }
        Some(Self {
            kind,
            level,
            workspace,
            name,
        })
    }
}
