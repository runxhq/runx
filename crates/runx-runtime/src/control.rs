//! A host's control surface (control.md §6 and §7): its views read and its
//! commands given, as whom a channel vouches for. Its control server serves
//! them to every client; a run gives them as itself, through the `runx`
//! connector's `control` implementation. One surface, whichever channel
//! carries it.

use std::collections::BTreeMap;

use runx_contracts::Answerers;
use serde_json::{Map, Value};

/// How long a call is waited on before its caller is answered with how to
/// read it: inside Codex's documented default tool deadline of 60 seconds.
/// A session answers its host within it.
pub const CALL_ANSWER_WITHIN: std::time::Duration = std::time::Duration::from_secs(45);

/// What a host serves through its control server: each view read and each
/// command given, as whom a session's channel vouches for. Both block; the
/// server runs them apart from its own runtime.
pub trait ControlHost: Send + Sync + 'static {
    /// The view at `uri` as it reads now, one JSON document for each
    /// workspace it spans, and what moves it.
    ///
    /// # Errors
    ///
    /// Returns why the view can't be read, said to the client.
    fn read(&self, by: &Answerers, uri: &str) -> Result<Viewed, String>;

    /// Give the command tool `tool` names, with `arguments`.
    ///
    /// # Errors
    ///
    /// Returns why it was refused, and the argument it's about when it's one:
    /// the tool's answer, said where the person looks, never a protocol
    /// failure.
    fn call(
        &self,
        by: &Answerers,
        tool: &str,
        arguments: Map<String, Value>,
    ) -> Result<Value, ControlRefusal>;
}

/// A view as it was read: one document for each workspace it spans, the
/// first instant to come at which it shows something else with nothing else
/// moving, what moves it, and what its reads read of each kernel store, by
/// the store's key, where that's known.
#[derive(Clone, Debug, PartialEq)]
pub struct Viewed {
    pub documents: Vec<Value>,
    pub until: Option<std::time::SystemTime>,
    pub moves: ViewMoves,
    pub reads: BTreeMap<String, crate::kernel::store::Reads>,
}

impl Viewed {
    /// `documents`, moved by the stores they name and what runx observes.
    #[must_use]
    pub const fn of(documents: Vec<Value>, until: Option<std::time::SystemTime>) -> Self {
        Self {
            documents,
            until,
            moves: ViewMoves::Stores,
            reads: BTreeMap::new(),
        }
    }
}

/// What moves a view, so whoever watches it is told when it shows something
/// else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMoves {
    /// A commit to what it read of a store, or to a store its documents
    /// name where what it read there isn't known; a driver of a run it read
    /// that began or ended; a file a person edits in that store's
    /// workspace; and the clock.
    Stores,
    /// Only a file a person edits: what connectors, the skills a registry
    /// added, or the home's config say. A registry's own listing has nothing
    /// to tell of it, and shows what the registry answered when it was read.
    Files,
    /// It moves as it's read and nothing tells of it: it's read again each
    /// time it's shown, and never held.
    Live,
}

/// Why a host refused a command, and the field of its arguments the refusal
/// is about when it's one, a JSON pointer such as `/loop` or `/on/1`, so a
/// form shows it beside that field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlRefusal {
    pub why: String,
    pub field: Option<String>,
}

impl From<String> for ControlRefusal {
    fn from(why: String) -> Self {
        Self { why, field: None }
    }
}
