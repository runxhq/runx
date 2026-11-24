//! Single integration-test binary for runx-cli.
//!
//! Each module below is one integration test file, compiled and linked once
//! as a single binary instead of one binary per file. `support` is the shared
//! helper module (tests/support/), referenced by test modules as
//! `crate::support`. `autotests = false` in Cargo.toml keeps Cargo from also
//! building each file as its own binary.
//! Cross-command behavior belongs in `operator_journeys`; focused modules keep
//! only distinct parser, security, protocol, and failure-boundary invariants.
//! See .scafld/specs/active/test-surface-build-consolidation.md.

mod connector;
mod control;
mod conversation;
mod corpus;
mod crash_points;
mod credential;
mod doctor;
mod drivers;
mod export;
mod link;
mod list;
mod local_credential;
mod locality;
mod login;
mod loops;
mod mcp_dogfood;
mod memory;
mod memory_loop;
mod native_no_ts;
mod operator_journeys;
mod process;
mod proof;
mod registry;
#[path = "../../runx-runtime/tests/registry_fixture.rs"]
mod registry_fixture;
mod revisions;
mod router;
mod script_reliability;
mod skill;
mod skill_lab_authoring;
mod store;
mod support;
mod test;
mod tool;
mod typed_paths;
mod verify;
mod work_counts;
mod workspace;
mod workspace_lock;
mod writes;
