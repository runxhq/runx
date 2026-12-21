//! Sim mode (contracts/sim-mode.md): runx's clock moves only to what's next
//! due, and holds while the person has something to answer.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration as StdDuration;

use chrono::{DateTime, Utc};
use runx_loops::Feed;
use runx_runtime::WorkspaceEnv;
use serde::{Deserialize, Serialize};

use super::turn::Served;
use super::{Key, dir, read_serving, running, served, write_atomic};

/// Where sim mode says the instant runx's clock stands at, and what it
/// holds for, for `runx status`, each runx of this home and stand-ins.
const SIM: &str = "sim.json";

pub(super) fn take_sim_feeds(
    feeding: &BTreeSet<(Key, Feed)>,
    served: &mut BTreeMap<Key, Served>,
    at: DateTime<Utc>,
) -> Result<(), String> {
    for ((location, loop_name), feed) in feeding {
        let workspace = WorkspaceEnv::load_located(location).map_err(|error| error.to_string())?;
        let loops = crate::loops::open(&workspace)?;
        loop {
            let page = loops
                .poll(loop_name, feed, StdDuration::ZERO)
                .map_err(|error| error.to_string())?;
            if page.taken != 0
                && let Some(entry) = served.get_mut(&(location.clone(), loop_name.clone()))
            {
                entry.next = entry.next.min(at);
            }
            if !page.more {
                break;
            }
        }
    }
    Ok(())
}

/// Sim mode (contracts/sim-mode.md): runx's clock, which starts at the
/// wall clock's time and moves only to the next due time, and whether it
/// holds for the person. Said in its file whenever either changes.
pub(super) struct Sim {
    dir: PathBuf,
    pub(super) at: DateTime<Utc>,
    holding: bool,
    /// The earliest time anything served is next due; none when nothing is.
    pub(super) next: Option<DateTime<Utc>>,
}

/// What sim mode's file says.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct SimSaid {
    pub(super) at: String,
    millis: i64,
    pub(super) holding: bool,
    /// The next due time, so a stand-in knows when nothing is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next: Option<String>,
}

impl Sim {
    pub(super) fn start(dir: &Path) -> Result<Self, String> {
        let path = dir.join(SIM);
        let at = match std::fs::read(&path) {
            Ok(bytes) => {
                let checkpoint: SimSaid = serde_json::from_slice(&bytes)
                    .map_err(|error| format!("reading {}: {error}", path.display()))?;
                DateTime::from_timestamp_millis(checkpoint.millis)
                    .ok_or_else(|| format!("{} holds an invalid clock", path.display()))?
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Utc::now(),
            Err(error) => return Err(format!("reading {}: {error}", path.display())),
        };
        let sim = Self {
            dir: dir.to_path_buf(),
            at,
            holding: false,
            next: None,
        };
        sim.say()?;
        Ok(sim)
    }

    /// Take `due` as now, never moving back.
    pub(super) fn advance(&mut self, due: DateTime<Utc>) -> Result<(), String> {
        if due > self.at {
            self.at = due;
            self.say()?;
        }
        Ok(())
    }

    /// Whether the person has something to answer or act on, which holds
    /// the clock until they do: whatever waits on them (an open request, an
    /// unanswered proposal, or a loop that's failing, couldn't run or that
    /// runx paused), or a loop's latest notice with a required action, until
    /// that loop runs again, as the person's run of the action does. A loop
    /// that can't run so holds the clock where it couldn't, rather than
    /// running its retries forward without end. What can't be read holds it
    /// too, since what waits can't be known.
    pub(super) fn holds(
        &mut self,
        home: &WorkspaceEnv,
        now: DateTime<Utc>,
    ) -> Result<bool, String> {
        let waiting =
            crate::control::attention(home, now).map_or(true, |(waiting, _)| !waiting.is_empty());
        let holding = waiting || acting(home).unwrap_or(true);
        if holding != self.holding {
            self.holding = holding;
            self.say()?;
        }
        Ok(holding)
    }

    pub(super) fn holding(&self) -> bool {
        self.holding
    }

    /// What's next due, said when it changes.
    pub(super) fn expect(&mut self, next: Option<DateTime<Utc>>) -> Result<(), String> {
        if next != self.next {
            self.next = next;
            self.say()?;
        }
        Ok(())
    }

    fn say(&self) -> Result<(), String> {
        let millis = self.at.timestamp_millis();
        let said = SimSaid {
            at: self.at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            millis,
            holding: self.holding,
            next: self
                .next
                .map(|next| next.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
        };
        let bytes = serde_json::to_vec_pretty(&said).map_err(|error| error.to_string())?;
        write_atomic(&self.dir.join(SIM), &bytes)?;
        runx_runtime::stand_clock_at(Some(millis));
        Ok(())
    }
}

/// Whether a loop's latest run asks the person to act before time moves.
fn acting(home: &WorkspaceEnv) -> Result<bool, String> {
    for workspace in served(home)? {
        let loops = crate::loops::open(&workspace)?;
        for name in loops.names_now().map_err(|error| error.to_string())? {
            let state = loops.state_now(&name).map_err(|error| error.to_string())?;
            let Some(last) = state.last() else { continue };
            if state.live.is_none()
                && state.parked.is_empty()
                && state.people.is_empty()
                && state.notices.iter().any(|notice| {
                    notice.run.as_deref() == Some(last.run.as_str())
                        && notice
                            .action
                            .as_ref()
                            .is_some_and(|action| !action.advisory)
                })
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// What sim mode says while the always-on runx serving `workspace` is in it.
pub(super) fn sim_said(workspace: &WorkspaceEnv) -> Option<SimSaid> {
    let dir = dir(workspace);
    (running(&dir) && read_serving(&dir).is_some_and(|serving| serving.sim))
        .then(|| std::fs::read(dir.join(SIM)).ok())
        .flatten()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

/// A runx of a home whose always-on runx is in sim mode reads the instant it
/// stands at, so what the person does lands at that time too.
pub fn follow_sim(workspace: &WorkspaceEnv) {
    if let Some(said) = sim_said(workspace) {
        runx_runtime::stand_clock_at(Some(said.millis));
    }
}
