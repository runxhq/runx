//! The link from a run's claim to the exact attempt its effect made
//! (run-across-upgrades.md §3, "The link").
//!
//! A claim is one event in a run's record: a step's `Claimed` hold on its
//! run's stream, or a call's `Claimed` outcome on its step's calls stream.
//! It's named by that stream and the version it was committed at, never by
//! the run's address, which names a slot several claims can take in turn.
//!
//! Each effect under a claim has a role, and each role a link: a stream of
//! entries, each naming one attempt in custody by its custody key, the
//! version its `Attempted` was committed at and the sequence it's in. An
//! entry is appended in the same batch as its `Attempted`, so it exists
//! exactly when the attempt does. Recovery opens custody by the recorded
//! key and reads that exact attempt, never one a build derives again.
//!
//! A person's retry writes a new claim, and its links are written in the
//! same batch, carrying every entry its predecessor's held, so a crash
//! before the retry's own attempt can't lose what the earlier one left
//! uncertain.

use crate::kernel::store::Source as _;
use serde::{Deserialize, Serialize};

use runx_contracts::sha256_prefixed;

use super::store::{Append, Expected, KernelStore, KernelStoreError, StreamEvent};

/// One claim in a run's record: the stream it's on and the version it was
/// committed at.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ClaimId {
    pub stream: String,
    pub version: u64,
    /// Whether the runx that made the claim links each attempt its act makes
    /// to it, as it says in the claim. A claim that links and has no link
    /// made no attempt; one made without linking shows nothing by its links.
    pub links: bool,
}

/// What an effect under a claim is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Role {
    /// The act the claim was made for.
    Act,
    /// The append to its package's own store a write makes before its act,
    /// recording the decision it carries out (`operation/claim.rs`).
    Append,
    /// A paid method's purchase, which the claim's call buys in place of
    /// running it (`kernel/purchase.rs`).
    Purchase,
}

impl Role {
    const ALL: [Self; 3] = [Self::Act, Self::Append, Self::Purchase];

    fn name(self) -> &'static str {
        match self {
            Self::Act => "act",
            Self::Append => "append",
            Self::Purchase => "purchase",
        }
    }
}

/// One attempt a claim's effect made, as custody holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    /// The custody stream the attempt is on.
    pub custody: String,
    /// The version its `Attempted` was committed at.
    pub attempted: u64,
    /// The custody version its sequence opened from.
    pub sequence: u64,
}

/// One attempt as a claim's link holds it.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Linked {
    custody: String,
    attempted: u64,
    sequence: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
enum LinkEvent {
    /// The claim's effect made the attempt named. The claim and role are
    /// repeated, since the stream's key is their digest, and a read checks
    /// them.
    Attempt {
        claim_stream: String,
        claim_version: u64,
        role: Role,
        custody: String,
        attempted: u64,
        sequence: u64,
    },
    /// A retry's claim carries every attempt the claim it retries named, in
    /// order, as one event: it commits in the new claim's batch, which holds
    /// one append to each stream.
    Carried {
        claim_stream: String,
        claim_version: u64,
        role: Role,
        attempts: Vec<Linked>,
    },
}

impl StreamEvent for LinkEvent {
    const KIND: &'static str = "claim_link";

    fn event_type(&self) -> &'static str {
        match self {
            Self::Attempt { .. } => "attempt",
            Self::Carried { .. } => "carried",
        }
    }
}

/// The key of `claim`'s link for `role`: a digest, so a long calls stream's
/// key stays inside the store's limit.
fn key(claim: &ClaimId, role: Role) -> String {
    sha256_prefixed(
        format!(
            "claim_link\0{}\0{}\0{}",
            claim.stream,
            claim.version,
            role.name()
        )
        .as_bytes(),
    )
}

/// The append that links `claim`'s `role` to `entry`, at `position`, the
/// link's version before it. It commits in the batch of the attempt it
/// names.
fn append(
    claim: &ClaimId,
    role: Role,
    entry: &Entry,
    position: u64,
) -> Result<Append, KernelStoreError> {
    Append::kernel(
        key(claim, role),
        match position {
            0 => Expected::Absent,
            version => Expected::Version(version),
        },
        &LinkEvent::Attempt {
            claim_stream: claim.stream.clone(),
            claim_version: claim.version,
            role,
            custody: entry.custody.clone(),
            attempted: entry.attempted,
            sequence: entry.sequence,
        },
    )
}

/// The append that links `claim`'s `role` to the attempt `entry` names,
/// after every entry the link holds now.
pub(crate) fn attempted(
    store: &KernelStore,
    claim: &ClaimId,
    role: Role,
    entry: &Entry,
) -> Result<Append, KernelStoreError> {
    let position = store.version::<LinkEvent>(&key(claim, role))?;
    append(claim, role, entry, position)
}

/// Every attempt `claim`'s `role` made, oldest first, those it carried from
/// the claim it retries among them. An event that names another claim or
/// role than its key's is refused: the link is not read.
pub(crate) fn entries(
    store: &KernelStore,
    claim: &ClaimId,
    role: Role,
) -> Result<Vec<Entry>, LinkError> {
    let mut entries = Vec::new();
    for recorded in store.read_stream::<LinkEvent>(&key(claim, role))? {
        let (stream, version, recorded_role, attempts) = match recorded.event {
            LinkEvent::Attempt {
                claim_stream,
                claim_version,
                role,
                custody,
                attempted,
                sequence,
            } => (
                claim_stream,
                claim_version,
                role,
                vec![Linked {
                    custody,
                    attempted,
                    sequence,
                }],
            ),
            LinkEvent::Carried {
                claim_stream,
                claim_version,
                role,
                attempts,
            } => (claim_stream, claim_version, role, attempts),
        };
        if stream != claim.stream || version != claim.version || recorded_role != role {
            return Err(LinkError::Foreign);
        }
        entries.extend(attempts.into_iter().map(|linked| Entry {
            custody: linked.custody,
            attempted: linked.attempted,
            sequence: linked.sequence,
        }));
    }
    Ok(entries)
}

/// The appends that give `claim` every entry `predecessor`'s links hold, in
/// each role, one event to a role: a retry's claim carries what the claim it
/// retries left uncertain, committed with the new claim.
pub(crate) fn inherited(
    store: &KernelStore,
    predecessor: &ClaimId,
    claim: &ClaimId,
) -> Result<Vec<Append>, LinkError> {
    let mut appends = Vec::new();
    for role in Role::ALL {
        let attempts = entries(store, predecessor, role)?;
        if attempts.is_empty() {
            continue;
        }
        appends.push(Append::kernel(
            key(claim, role),
            Expected::Absent,
            &LinkEvent::Carried {
                claim_stream: claim.stream.clone(),
                claim_version: claim.version,
                role,
                attempts: attempts
                    .into_iter()
                    .map(|entry| Linked {
                        custody: entry.custody,
                        attempted: entry.attempted,
                        sequence: entry.sequence,
                    })
                    .collect(),
            },
        )?);
    }
    Ok(appends)
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum LinkError {
    #[error("a claim's link names another claim than its own")]
    Foreign,
    #[error(transparent)]
    Store(#[from] KernelStoreError),
}

#[cfg(test)]
mod tests;
