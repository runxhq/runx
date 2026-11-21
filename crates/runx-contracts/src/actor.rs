//! Who did something (`plans/0.12/contracts/control.md` §1): the principal
//! responsible, the client it came through, and what that proves. The channel
//! a command or an answer arrives on sets it, never the command's or the
//! answer's own data, as a package's identity is never what a workspace says.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::schema::{NonEmptyString, RunxSchema};

/// The client name of this machine's terminal.
pub const TERMINAL: &str = "terminal";
/// The client name of an MCP host on `runx mcp`.
pub const MCP: &str = "mcp";

/// Who did something.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Actor {
    /// A person, whose decisions runx asks for: their id in the runx home,
    /// the client they came through, and what proves it was them.
    Person {
        id: NonEmptyString,
        client: NonEmptyString,
        proof: ActorProof,
    },
    /// A host's agent, which answers turns and never decides for a person.
    /// runx knows it only by the client it came through.
    Agent {
        client: NonEmptyString,
        proof: ActorProof,
    },
    /// A run: what it proposed, or a command its authority grants.
    Run { id: NonEmptyString },
    /// runx itself: its own driver's answer to a turn, its clock, a retry it
    /// runs.
    Runx,
}

/// What proves an actor came through its client.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActorProof {
    /// Nothing beyond the connection.
    None,
    /// The operating system's user on this machine, at its terminal. An
    /// agent with a shell is that user too, so it proves the machine, not
    /// the person.
    LocalUser,
    /// A client linked to this runx signed it, with the key it registered
    /// when the person linked it: a relay that carried it can't make one.
    ClientKey,
}

impl Actor {
    /// The person `id` at this machine's terminal.
    #[must_use]
    pub fn person_at_terminal(id: NonEmptyString) -> Self {
        Self::Person {
            id,
            client: TERMINAL.into(),
            proof: ActorProof::LocalUser,
        }
    }

    /// Whatever agent runs `runx` in a shell on this machine.
    #[must_use]
    pub fn agent_at_terminal() -> Self {
        Self::Agent {
            client: TERMINAL.into(),
            proof: ActorProof::LocalUser,
        }
    }

    /// An agent on `runx mcp`, which proves nothing beyond its connection.
    #[must_use]
    pub fn mcp_agent() -> Self {
        Self::Agent {
            client: MCP.into(),
            proof: ActorProof::None,
        }
    }

    /// Run `id`.
    #[must_use]
    pub fn run(id: &str) -> Self {
        Self::Run { id: id.into() }
    }

    /// Whether a person did it, whose decision this is.
    #[must_use]
    pub const fn is_person(&self) -> bool {
        matches!(self, Self::Person { .. })
    }
}

impl fmt::Display for Actor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Person { id, client, .. } => write!(formatter, "{id} at {client}"),
            Self::Agent { client, .. } => write!(formatter, "an agent at {client}"),
            Self::Run { id } => write!(formatter, "run {id}"),
            Self::Runx => formatter.write_str("runx"),
        }
    }
}

/// Who a resume's answers come from, as the channel it arrived on knows
/// them: the person whose decisions its `approvals` and standing approvals
/// carry, when the channel can carry one, and whoever answers the turns its
/// `answers` carry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answerers {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person: Option<Actor>,
    pub agent: Actor,
}

impl Answerers {
    /// This machine's terminal: the runx home's person `id`, and whatever
    /// agent runs there.
    #[must_use]
    pub fn terminal(person: NonEmptyString) -> Self {
        Self {
            person: Some(Actor::person_at_terminal(person)),
            agent: Actor::agent_at_terminal(),
        }
    }

    /// `runx mcp`: an agent, and no person, since nothing on that channel
    /// proves one.
    #[must_use]
    pub fn mcp() -> Self {
        Self {
            person: None,
            agent: Actor::mcp_agent(),
        }
    }

    /// runx's own: its driver, and no person.
    #[must_use]
    pub const fn runx() -> Self {
        Self {
            person: None,
            agent: Actor::Runx,
        }
    }

    /// Run `id`, giving its host's commands as itself (control.md §7): no
    /// person answers for it.
    #[must_use]
    pub fn run(id: &str) -> Self {
        Self {
            person: None,
            agent: Actor::run(id),
        }
    }

    /// The run giving a command, when a run gives it.
    #[must_use]
    pub fn giving_run(&self) -> Option<&str> {
        match (&self.person, &self.agent) {
            (None, Actor::Run { id }) => Some(id.as_str()),
            _ => None,
        }
    }
}
