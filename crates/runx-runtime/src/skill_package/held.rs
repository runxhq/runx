//! Bindings this process holds (the performance contract's journey 10). A
//! fresh binding of a package's method is made once and given again while
//! everything it read stands: each package it binds, runx's own from the
//! binary or else confirmed by its files' stamps and its signature's, and the
//! directories its resolution and its connectors read, confirmed by their
//! listings. So the wake, the run and a child that bind the same method
//! bind it once, and a message's binding is a lookup.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

use super::{ExecutionBinding, LoadedSkillPackage, PackageStamp, kept::Pins};

/// What a binding read that can change while the process runs, with how it
/// read then.
#[derive(Clone, PartialEq, Eq)]
pub(super) enum Read {
    /// A package's files, and the signature beside them.
    Package {
        root: PathBuf,
        files: PackageStamp,
        signature: PackageStamp,
    },
    /// What a directory lists, to a depth.
    Listing {
        dir: PathBuf,
        depth: usize,
        stamp: PackageStamp,
    },
}

impl Read {
    fn stands(&self) -> bool {
        match self {
            Self::Package {
                root,
                files,
                signature,
            } => {
                super::package_stamp(root).ok().flatten().as_ref() == Some(files)
                    && super::file_stamp(&root.join(crate::registry::SIGNATURE_FILE))
                        .ok()
                        .flatten()
                        .as_ref()
                        == Some(signature)
            }
            Self::Listing { dir, depth, stamp } => {
                super::listing_stamp(dir, *depth).ok().flatten().as_ref() == Some(stamp)
            }
        }
    }
}

/// The digests a binding was pinned to, as it's kept.
type Pinned = (Option<String>, Option<String>, Option<String>);

struct Held {
    env: BTreeMap<String, String>,
    project: PathBuf,
    root_digest: String,
    pinned: Pinned,
    binding: ExecutionBinding,
    read: Vec<Read>,
}

type Key = (PathBuf, String);

fn held() -> &'static Mutex<HashMap<Key, Vec<Held>>> {
    static HELD: OnceLock<Mutex<HashMap<Key, Vec<Held>>>> = OnceLock::new();
    HELD.get_or_init(Mutex::default)
}

fn pinned(pins: Pins<'_>) -> Pinned {
    (
        pins.package_digest.map(str::to_owned),
        pins.closure_digest.map(str::to_owned),
        pins.bundled.map(str::to_owned),
    )
}

/// The binding of `root`'s `method` this process holds for `env` and
/// `project` under `pins`, while all it read stands.
pub(super) fn binding(
    root: &LoadedSkillPackage,
    method: &str,
    env: &BTreeMap<String, String>,
    project: &Path,
    pins: Pins<'_>,
) -> Option<ExecutionBinding> {
    let pinned = pinned(pins);
    let held = held().lock().unwrap_or_else(PoisonError::into_inner);
    let found = held
        .get(&(root.directory.clone(), method.to_owned()))?
        .iter()
        .find(|held| {
            held.root_digest == root.package.package_digest
                && held.pinned == pinned
                && held.project == project
                && held.env == *env
        })?;
    found
        .read
        .iter()
        .all(Read::stands)
        .then(|| found.binding.clone())
}

/// The directories any binding in `env`'s project reads beside its packages:
/// the project's added connectors, its added skills and the skill roots a
/// reference resolves in. Listed before a binding and again after, so a
/// binding is held only when nothing moved while it was made.
pub(super) fn listed(env: &BTreeMap<String, String>, paths: &crate::RunxPaths) -> Vec<Read> {
    let mut dirs = vec![(paths.added_connectors(), 2), (paths.added_skills(), 3)];
    dirs.extend(paths.skill_roots(env).into_iter().map(|root| (root, 2)));
    dirs.into_iter()
        .filter_map(|(dir, depth)| {
            let stamp = super::listing_stamp(&dir, depth).ok().flatten()?;
            Some(Read::Listing { dir, depth, stamp })
        })
        .collect()
}

/// Hold `binding`, made for `root`'s `method` under `pins`, with `before`,
/// what [`listed`] gave as it began.
pub(super) fn hold(
    root: &LoadedSkillPackage,
    method: &str,
    env: &BTreeMap<String, String>,
    paths: &crate::RunxPaths,
    pins: Pins<'_>,
    binding: &ExecutionBinding,
    before: Vec<Read>,
) {
    let Some(read) = what_it_read(binding, paths, before) else {
        return;
    };
    let project = paths.project();
    let pinned = pinned(pins);
    let mut held = held().lock().unwrap_or_else(PoisonError::into_inner);
    let kept = held
        .entry((root.directory.clone(), method.to_owned()))
        .or_default();
    // One binding a method, env, project and pins: a newer replaces it.
    kept.retain(|held| !(held.pinned == pinned && held.project == project && held.env == *env));
    kept.push(Held {
        env: env.clone(),
        project: project.to_path_buf(),
        root_digest: root.package.package_digest.clone(),
        pinned,
        binding: binding.clone(),
        read,
    });
}

/// What `binding` read that can change: every package it binds that isn't
/// runx's own, as the stamp its bytes were read under; the plugin
/// connectors each package's scope reaches; and the listings in `before`,
/// none of which moved since. None when any of it can't be stamped, or
/// moved while the binding was made.
fn what_it_read(
    binding: &ExecutionBinding,
    paths: &crate::RunxPaths,
    before: Vec<Read>,
) -> Option<Vec<Read>> {
    let workspace = paths.workspace().canonicalize().ok();
    let project_dir = paths.project().canonicalize().ok();
    let mut read = Vec::new();
    for package in binding.packages.packages.values() {
        let own = super::own_package(&package.directory).is_some();
        if !own {
            // The stamp its bytes were read under, which still stands.
            let files = super::loaded_stamp(package)?;
            if super::package_stamp(&package.package_root).ok()?.as_ref() != Some(&files) {
                return None;
            }
            let signature =
                super::file_stamp(&package.package_root.join(crate::registry::SIGNATURE_FILE))
                    .ok()??;
            read.push(Read::Package {
                root: package.package_root.clone(),
                files,
                signature,
            });
        }
        // The plugin its connector scope reads, as the scope finds it: the
        // workspace's for a skill in the project directory, else the nearest
        // `connectors/` above the package.
        let from = match &project_dir {
            Some(project) if package.directory.starts_with(project) => workspace.clone()?,
            _ => package.directory.clone(),
        };
        if let Some(plugin) = crate::kernel::connectors::plugin_root(&from).ok()?
            && super::own_package(&plugin).is_none()
        {
            let dir = plugin.join("connectors");
            let stamp = super::listing_stamp(&dir, 3).ok()??;
            let listing = Read::Listing {
                dir,
                depth: 3,
                stamp,
            };
            if !read.contains(&listing) {
                read.push(listing);
            }
        }
    }
    // A closure of runx's own skills alone resolved nothing in the project's
    // skills: only its connectors bear on it.
    let all_own = read
        .iter()
        .all(|read| !matches!(read, Read::Package { .. }));
    let connectors = paths.added_connectors();
    for listing in before {
        let Read::Listing { dir, .. } = &listing else {
            continue;
        };
        if all_own && *dir != connectors {
            continue;
        }
        if !listing.stands() {
            return None;
        }
        read.push(listing);
    }
    Some(read)
}
