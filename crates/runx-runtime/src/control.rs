//! A host's control surface (control.md §6 and §7): its views read and its
//! commands given, as whom a channel vouches for. Its control server serves
//! them to every client; a run gives them as itself, through the `runx`
//! connector's `control` implementation. One surface, whichever channel
//! carries it.

use runx_contracts::Answerers;
use serde_json::{Map, Value};

/// How long a call is waited on before its caller is answered with how to
/// read it: inside Codex's documented default tool deadline of 60 seconds.
/// A session answers its host within it, and a run's wake answers once the
/// run it woke settles within it.
pub const CALL_ANSWER_WITHIN: std::time::Duration = std::time::Duration::from_secs(45);

/// What a host serves through its control server: each view read and each
/// command given, as whom a session's channel vouches for. Both block; the
/// server runs them apart from its own runtime.
pub trait ControlHost: Send + Sync + 'static {
    /// The view at `uri`, one JSON document for each workspace it spans,
    /// read for `reading`, which keeps what it read.
    ///
    /// # Errors
    ///
    /// Returns why the view can't be read, said to the client.
    fn read(
        &self,
        by: &Answerers,
        uri: &str,
        reading: &crate::kernel::read_model::Reading,
    ) -> Result<Vec<Value>, String>;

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
