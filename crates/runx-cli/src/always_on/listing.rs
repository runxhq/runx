//! Each served workspace's loops, the feeds they take and their webhooks'
//! tokens, listed again only once its store or its loops' files moved.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use runx_loops::{Feed, LoopName};
use runx_runtime::{WorkspaceEnv, WorkspaceLocation};

use super::troubles::{troubled, unlisted};
use super::{Key, Ringer, log, workspaces};

/// A workspace's loops and the feeds each takes, as listed at its store's
/// position with its loops' files as they stood: both are all a listing
/// reads, so it's listed again only once either moved.
pub(super) struct Listing {
    store: Arc<runx_runtime::KernelStore>,
    position: u64,
    /// Its loops' files, and the directory as it stood.
    written: (PathBuf, Option<Written>),
    loops: Vec<(Key, Vec<Feed>)>,
    /// Each webhook token's digest, with the loop and the webhook it's
    /// taken on.
    pub(super) tokens: BTreeMap<String, (LoopName, String)>,
}

/// Each served workspace's loops as last listed, by where it lies.
pub(super) type Listings = Arc<Mutex<BTreeMap<WorkspaceLocation, Listing>>>;

/// A directory as it stood: what a file added to it, removed from it or
/// renamed in it moves.
type Written = (Option<std::time::SystemTime>, u64);

fn written(dir: &Path) -> Option<Written> {
    std::fs::metadata(dir)
        .ok()
        .map(|metadata| (metadata.modified().ok(), metadata.len()))
}

impl Listing {
    /// Whether what it was listed from still stands.
    fn stands(&self) -> bool {
        self.store
            .position()
            .is_ok_and(|position| position == self.position)
            && written(&self.written.0) == self.written.1
    }

    /// The loops of the workspace at `location` as listed now.
    fn of(location: &WorkspaceLocation) -> Result<Self, String> {
        let workspace = WorkspaceEnv::load_located(location).map_err(|error| error.to_string())?;
        let loops = crate::loops::open(&workspace)?;
        // Where it reads from, taken first: what moves while it lists is
        // listed again.
        let store = Arc::clone(loops.store());
        let position = store.position().map_err(|error| error.to_string())?;
        let files = loops.cwd().join(runx_loops::LOOPS_DIR);
        let stood = written(&files);
        let mut listing = Self {
            store,
            position,
            written: (files, stood),
            loops: Vec::new(),
            tokens: BTreeMap::new(),
        };
        for name in loops.host_names_now().map_err(|error| error.to_string())? {
            let sources = loops.sources(&name).map_err(|error| error.to_string())?;
            for (webhook, digest) in sources.webhooks {
                listing.tokens.insert(digest, (name.clone(), webhook));
            }
            listing
                .loops
                .push(((location.clone(), name), sources.feeds));
        }
        Ok(listing)
    }
}

/// The loops of the workspace at `location`: as `listings` holds them while
/// what they were listed from stands, else listed now and held; and whether
/// they were listed now.
pub(super) fn listing<'a>(
    listings: &'a mut BTreeMap<WorkspaceLocation, Listing>,
    location: &WorkspaceLocation,
) -> Result<(&'a Listing, bool), String> {
    let anew = !listings.get(location).is_some_and(Listing::stands);
    if anew {
        match Listing::of(location) {
            Ok(listed) => {
                listings.insert(location.clone(), listed);
            }
            Err(error) => {
                listings.remove(location);
                return Err(error);
            }
        }
    }
    listings
        .get(location)
        .map(|listed| (listed, anew))
        .ok_or_else(|| format!("{} wasn't listed", location.workspace.display()))
}

/// Every loop of every workspace served, by where it lies, with the feeds
/// it takes events from; none listed while the list of workspaces can't be
/// read, which is the home's trouble. Each workspace's loops are listed
/// again only once its store or its loops' files moved since `listings`
/// holds them.
pub(super) fn loops_listed(
    dir: &Path,
    bell: &Ringer,
    listings: &Mutex<BTreeMap<WorkspaceLocation, Listing>>,
) -> Option<BTreeMap<Key, Vec<Feed>>> {
    let list = dir.join("workspaces.json");
    let locations = match workspaces(dir) {
        Ok(locations) => {
            troubled(
                bell,
                &super::troubles::path_location(&list),
                None,
                None,
                None,
            );
            unlisted(bell, &list, &locations);
            locations
        }
        Err(error) => {
            log(&error);
            troubled(
                bell,
                &super::troubles::path_location(&list),
                None,
                None,
                Some(error),
            );
            return None;
        }
    };
    let mut listings = listings.lock().unwrap_or_else(PoisonError::into_inner);
    listings.retain(|location, _| locations.contains(location));
    let mut listed = BTreeMap::new();
    for location in locations {
        match listing(&mut listings, &location) {
            Ok((listing, anew)) => {
                if anew {
                    troubled(bell, &location, None, None, None);
                }
                listed.extend(listing.loops.iter().cloned());
            }
            Err(error) => {
                log(&format!("{}: {error}", location.workspace.display()));
                troubled(bell, &location, None, None, Some(error));
            }
        }
    }
    Some(listed)
}

#[cfg(test)]
mod tests {
    use crate::always_on::{dir, serve_workspace, workspaces};

    type Tested<T = ()> = Result<T, Box<dyn std::error::Error>>;

    /// A workspace's loops as listed stand until its store commits or a
    /// loop's file is added to its loops or taken from them, and no longer.
    #[test]
    fn a_listing_of_a_workspaces_loops_stands_until_its_store_or_its_files_move() -> Tested {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let workspace = root.join("work");
        std::fs::create_dir_all(workspace.join("skills"))?;
        let env = super::WorkspaceEnv::from_admitted(std::collections::BTreeMap::from([
            (
                "RUNX_HOME".to_owned(),
                root.join("home").display().to_string(),
            ),
            ("RUNX_CWD".to_owned(), workspace.display().to_string()),
        ]))?;
        serve_workspace(&env)?;
        let location = workspaces(&dir(&env))?
            .into_iter()
            .next()
            .ok_or("it serves the workspace")?;
        let listing = super::Listing::of(&location)?;
        assert!(listing.loops.is_empty());
        assert!(listing.stands(), "nothing moved");

        std::fs::create_dir_all(workspace.join(runx_loops::LOOPS_DIR))?;
        std::fs::write(
            workspace.join(runx_loops::LOOPS_DIR).join("ticks.yaml"),
            "calls: ./skills/ticker#tick\non: [{every: 1h}]\n",
        )?;
        assert!(!listing.stands(), "a loop's file was added");
        let listing = super::Listing::of(&location)?;
        assert_eq!(listing.loops.len(), 1);
        assert!(listing.stands());

        // Another process's commit to the store.
        rusqlite::Connection::open(listing.store.path())?.execute(
            "INSERT INTO kernel_events
               (stream, key, version, event_type, data, chain, committed_at, sequence, tree)
             VALUES ('elsewhere', 'k', 1, 'noted', x'', '', '', ?1, 'k')",
            [i64::try_from(listing.position)? + 1],
        )?;
        assert!(!listing.stands(), "the store moved");
        assert!(super::Listing::of(&location)?.stands());
        Ok(())
    }
}
