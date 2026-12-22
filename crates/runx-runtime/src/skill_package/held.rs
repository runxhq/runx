//! Bindings this process holds (the performance contract's journey 10). A
//! fresh binding of a package's method is made once and given again while
//! everything it read stands: each package it binds, runx's own from the
//! binary or else confirmed by its files' stamps and its signature's; the
//! plugin each package's connector scope found, confirmed by searching again;
//! and the directories its resolution and its connectors read, confirmed by
//! their listings. So the wake, the run and a child that bind the same method
//! bind it once, and a message's binding is a lookup.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::{ExecutionBinding, LoadedSkillPackage, PackageStamp, kept::Pins};

/// What a binding read that can change while the process runs, with how it
/// read then.
#[derive(Clone, PartialEq, Eq)]
pub(super) enum Read {
    /// A package's files, and the signature beside them.
    Package { root: PathBuf, files: PackageStamp },
    /// Directory presence matters even for an empty tool root.
    ToolRoot { dir: PathBuf, present: bool },
    /// What a directory lists, to a depth.
    Listing {
        dir: PathBuf,
        depth: usize,
        stamp: PackageStamp,
    },
    /// The plugin a connector scope searching from `from` found, asked
    /// again: a `connectors/` made nearer, or one gone, moves it with no
    /// file it listed changing.
    Plugin {
        from: PathBuf,
        root: Option<PathBuf>,
    },
    /// One file, by its stamp: none of it while it isn't there.
    File { path: PathBuf, stamp: PackageStamp },
}

impl Read {
    pub(super) fn stands(&self) -> bool {
        match self {
            Self::Package { root, files } => {
                super::package_stamp(root).ok().flatten().as_ref() == Some(files)
            }
            Self::ToolRoot { dir, present } => dir.is_dir() == *present,
            Self::Listing { dir, depth, stamp } => {
                super::listing_stamp(dir, *depth).ok().flatten().as_ref() == Some(stamp)
            }
            Self::Plugin { from, root } => {
                crate::kernel::connectors::plugin_root(from).ok().as_ref() == Some(root)
            }
            Self::File { path, stamp } => {
                super::file_stamp(path).ok().flatten().as_ref() == Some(stamp)
            }
        }
    }
}

/// The digests a binding was pinned to, as it's kept.
type Pinned = (Option<String>, Option<String>, Option<String>);

/// Whose binding it is: its root's directory and method, the digest of the
/// workspace's environment
/// ([`crate::execution::engine::workspace_env_digest`]), its project and its
/// pins. One binding is held for each; a newer replaces it.
type Key = (PathBuf, String, [u8; 32], PathBuf, Pinned);

/// A binding as held: the digest of the root it was made from, the binding,
/// and what it read.
type Held = (String, ExecutionBinding, Vec<Read>);

static HELD: crate::holds::Holds<Key, Held> = crate::holds::Holds::new();

/// Let go of every binding no run asked for since the sweep before.
pub(crate) fn sweep() {
    HELD.sweep();
}

fn pinned(pins: Pins<'_>) -> Pinned {
    (
        pins.package_digest.map(str::to_owned),
        pins.closure_digest.map(str::to_owned),
        pins.bundled.map(str::to_owned),
    )
}

fn key(
    root: &LoadedSkillPackage,
    method: &str,
    env: &BTreeMap<String, String>,
    project: &Path,
    pins: Pins<'_>,
) -> Key {
    (
        root.directory.clone(),
        method.to_owned(),
        crate::execution::engine::workspace_env_digest(env),
        project.to_path_buf(),
        pinned(pins),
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
    let (root_digest, binding, read) = HELD.get(&key(root, method, env, project, pins))?;
    let held = binding.packages.at(&root.directory)?;
    (root_digest == root.package.package_digest
        && held.workspace_tools == root.workspace_tools
        && held.signature_document() == root.signature_document()
        && read.iter().all(Read::stands))
    .then_some(binding)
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
    let Some(read) = what_it_read(binding, env, paths, before) else {
        return;
    };
    HELD.hold(
        key(root, method, env, paths.project(), pins),
        (root.package.package_digest.clone(), binding.clone(), read),
    );
}

/// What `binding` read that can change: what its packages read
/// ([`packages_read`]), and the listings in `before`, none of which moved
/// since. None when any of it can't be stamped, or moved while the binding
/// was made.
fn what_it_read(
    binding: &ExecutionBinding,
    env: &BTreeMap<String, String>,
    paths: &crate::RunxPaths,
    before: Vec<Read>,
) -> Option<Vec<Read>> {
    let mut read = packages_read(binding.packages.packages.values().map(AsRef::as_ref), env)?;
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

/// What reading `packages` rests on that can change: each that isn't runx's
/// own, as the stamp its bytes were read under, which still stands; and the
/// plugin each unbundled one's connector scope found, with what its
/// `connectors/` lists. None when any of it can't be stamped, or moved since
/// it was read.
pub(super) fn packages_read<'a>(
    packages: impl IntoIterator<Item = &'a LoadedSkillPackage>,
    env: &BTreeMap<String, String>,
) -> Option<Vec<Read>> {
    let mut read = Vec::new();
    let mut once = |found: Read| {
        if !read.contains(&found) {
            read.push(found);
        }
    };
    for package in packages {
        let own = super::own_package(&package.directory).is_some();
        if !own {
            // The stamp its bytes were read under, which still stands.
            let files = super::loaded_stamp(package)?;
            if super::package_stamp(&package.package_root).ok()?.as_ref() != Some(&files) {
                return None;
            }
            if let Some(present) = package.workspace_tools {
                let dir = super::LoadedSkillPackage::workspace_tools_dir(&package.directory)?;
                if dir.is_dir() != present {
                    return None;
                }
                once(Read::ToolRoot { dir, present });
            }
            if !package.tool_selections.is_empty() {
                let paths = crate::RunxPaths::resolve(env, &package.directory);
                for selection in package.tool_selections.values() {
                    for (key, digest) in selection.files() {
                        let path = paths.installed(key.to_str()?);
                        let stamp = super::file_stamp(&path).ok()??;
                        if super::LoadedSkillPackage::workspace_manifest(&path)
                            .ok()?
                            .as_deref()
                            != digest
                        {
                            return None;
                        }
                        once(Read::File { path, stamp });
                    }
                }
            }
            once(Read::Package {
                root: package.package_root.clone(),
                files,
            });
        }
        // The plugin its connector scope reads, searched for as the closure
        // walk's scope for it searches: from its resolved root, in the paths
        // `env` gives there. A bundle binds only the connectors it carries,
        // read with its bytes.
        let dir = package.package_root.canonicalize().ok()?;
        if crate::registry::package_bundle::package_bundle_root(&dir)
            .ok()?
            .is_some()
        {
            continue;
        }
        let scope_paths = crate::RunxPaths::resolve(env, &dir);
        let from = crate::kernel::connectors::plugin_search(&dir, Some(&scope_paths)).ok()?;
        let root = crate::kernel::connectors::plugin_root(&from).ok()?;
        if let Some(root) = &root {
            let dir = root.join("connectors");
            let stamp = super::listing_stamp(&dir, 3).ok()??;
            once(Read::Listing {
                dir,
                depth: 3,
                stamp,
            });
        }
        once(Read::Plugin { from, root });
    }
    Some(read)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::collections::BTreeMap;
    use std::fs;
    use std::path::Path;

    use crate::skill_package::kept::{Pins, package};

    fn connector(connectors: &Path, description: &str) -> std::io::Result<()> {
        let dir = connectors.join("acme-weather");
        fs::create_dir_all(&dir)?;
        fs::write(
            dir.join("connector.yaml"),
            format!(
                "schema: runx.connector.v1\nname: acme-weather\ntitle: Acme\ndescription: {description}\nauth: {{none: {{}}}}\nplacements: {{local: {{auth: [none]}}}}\noperations:\n  record.read:\n    description: Read a record.\n    verb: read\n    scopes: [record.read]\n    target: {{template: \"acme://records\"}}\n"
            ),
        )
    }

    /// A binding made for one run is the next run's: what a run adds to its
    /// environment for itself alone never keys what's held, so a load step
    /// in each run binds once, and a process that runs for long holds one
    /// binding however many runs it drove.
    #[test]
    fn a_binding_is_held_across_runs_whatever_their_own_ids() {
        let test = concat!(
            module_path!(),
            "::a_binding_is_held_across_runs_whatever_their_own_ids"
        );
        let walks = crate::work_counts::alone(test, || {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            connector(&root.join("work/connectors"), "Near.").unwrap();
            let skill = root.join("work/skills/forecast");
            fs::create_dir_all(&skill).unwrap();
            fs::write(
                skill.join("SKILL.md"),
                "---\nname: forecast\ndescription: Read the forecast.\n---\n\nRead.\n",
            )
            .unwrap();
            fs::write(
                skill.join("run.yaml"),
                "minimum_runx: 0.12.0\nmethods:\n  read:\n    steps:\n      - id: read\n        operation: acme-weather/record.read\n        inputs: {}\n",
            )
            .unwrap();
            let paths_env = BTreeMap::from([
                (
                    "RUNX_HOME".to_owned(),
                    root.join("home").display().to_string(),
                ),
                (
                    "RUNX_CWD".to_owned(),
                    root.join("work").display().to_string(),
                ),
                (
                    "RUNX_PROJECT_DIR".to_owned(),
                    root.join("project").display().to_string(),
                ),
            ]);
            let paths = crate::RunxPaths::resolve(&paths_env, &root.join("work"));
            let bind = |run: &str| {
                let mut env = paths_env.clone();
                env.insert(crate::RUNX_RUN_ID_ENV.to_owned(), run.to_owned());
                let before = crate::work_counts::snapshot().closure_walks;
                package(&skill, paths.project(), Pins::default())
                    .unwrap()
                    .bind("read", &env, &paths, Pins::default())
                    .unwrap();
                crate::work_counts::snapshot().closure_walks - before
            };
            vec![bind("run_one"), bind("run_two"), bind("run_three")]
        });
        assert!(walks[0] > 0, "the first run binds: {walks:?}");
        assert_eq!(&walks[1..], [0, 0], "each later run is given it: {walks:?}");
    }

    /// A held binding stands only while its connector scope would find the
    /// plugin it found: a `connectors/` made nearer the skill binds again,
    /// though nothing the farther plugin lists changed.
    #[test]
    fn a_held_binding_binds_again_once_a_nearer_plugin_holds_its_connector()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        connector(&root.join("outer/connectors"), "Far.")?;
        let skill = root.join("outer/inner/skills/forecast");
        fs::create_dir_all(&skill)?;
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: forecast\ndescription: Read the forecast.\n---\n\nRead.\n",
        )?;
        fs::write(
            skill.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  read:\n    steps:\n      - id: read\n        operation: acme-weather/record.read\n        inputs: {}\n",
        )?;
        let env = BTreeMap::from([
            (
                "RUNX_HOME".to_owned(),
                root.join("home").display().to_string(),
            ),
            (
                "RUNX_CWD".to_owned(),
                root.join("work").display().to_string(),
            ),
            (
                "RUNX_PROJECT_DIR".to_owned(),
                root.join("project").display().to_string(),
            ),
        ]);
        let paths = crate::RunxPaths::resolve(&env, &root.join("work"));
        let bound = || -> Result<Option<String>, Box<dyn std::error::Error>> {
            let pins = Pins::default();
            let binding = package(&skill, paths.project(), pins)
                .map_err(|error| error.to_string())?
                .bind("read", &env, &paths, pins)
                .map_err(|error| error.to_string())?;
            Ok(binding.closure_digest)
        };
        let far = bound()?;
        assert!(far.is_some(), "the closure is bound whole");
        assert_eq!(bound()?, far, "held while what it read stands");
        connector(&root.join("outer/inner/connectors"), "Near.")?;
        let near = bound()?;
        assert!(
            near.is_some() && near != far,
            "the nearer plugin's connector is bound"
        );
        Ok(())
    }
}
