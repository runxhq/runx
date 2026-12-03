//! The kernel: what decides, records and protects.
//!
//! - `store`: the protected state store. Append-only streams with expected
//!   versions, atomic multi-stream batches and a hash chain per stream. No
//!   `store` connector binding, tool or grant can reach it.
//! - `read_model`: the store's history held for readers, worked out again
//!   only where it moved.
//! - `connectors`: the registry of runx-maintained and plugin-local connectors.
//! - `instances`: what a connector requirement resolves to, with no fallback.
//! - `session`: tokens read from a tool the person is signed into.
//! - `setup`: confirming an instance from its authority source.
//! - `capability`: what an instance's principal can do at the provider.
//! - `admission`: the one evaluator that admits an operation call or projects
//!   a requirement's readiness.
//! - `custody`: effect custody for each act, across runs.
//! - `link`: each run claim's link to the exact attempts its effects made.
//! - `operation`: operation steps, from admission to the sealed packet.

pub mod admission;
pub mod authority;
pub(crate) mod capability;
pub(crate) mod claim_link;
pub mod connector_setup;
pub mod connectors;
pub(crate) mod custody;
pub mod host_streams;
pub mod instances;
pub(crate) mod models;
pub mod operation;
pub(crate) mod purchase;
pub(crate) mod session;
pub mod setup;
pub(crate) mod spend;
pub mod store;
pub(crate) mod usage;
