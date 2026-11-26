//! What a person sees of runx (`plans/0.12/contracts/control.md` §6): each
//! view a fold of runx's records at a position, computed by runx, the same
//! for every client: the CLI's JSON, an MCP resource, the UI's data.

use std::collections::BTreeMap;

mod browser;
mod connectors;
mod loops;
mod memory;
mod registry;
mod run;
mod schedule;
mod settings;
mod skills;
mod today;

pub use browser::*;
pub use connectors::*;
pub use loops::*;
pub use memory::*;
pub use registry::*;
pub use run::*;
pub use schedule::*;
pub use settings::*;
pub use skills::*;
pub use today::*;

/// Where a view was read: for each store it read, by the store's key (the
/// digest of its path, which names it without saying where it lies), the
/// sequence of the latest commit it holds. A view holds every commit up to
/// its position, and may hold some after it.
pub type Position = BTreeMap<String, u64>;
