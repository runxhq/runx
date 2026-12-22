//! A run's closure, kept by its digest (the loop contract's E5). A run bound
//! fresh keeps every package its closure admits, so whatever continues it
//! later, a person's answer, a time that came or a process that died, binds
//! the code it was admitted with, however the files change meanwhile. An
//! improved skill never strands a run that waits, and every new run binds the
//! improvement.
//!
//! A bundled skill is runx's own, never a package a closure carries (D30):
//! it isn't kept, it's bound from the runtime as it is now, and a run whose
//! root is one keeps nothing, so a change of runx itself refuses it, as the
//! loop contract says.
//!
//! Files are kept once by their own digest under the project's `kept/files`,
//! and a closure by its digest under `kept/closures`, naming each package it
//! binds, where it was admitted and which files it holds. So a closure's bytes
//! are kept once, however many runs bind it, and an unchanged file is kept
//! once across every version of its package. A closure is written after its
//! files, so a kept closure never names a file that isn't there.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use runx_parser::SkillPackageSource;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{AdmittedPackages, ExecutionBinding, LoadedSkillPackage, SkillInspectionError};
use crate::RuntimeError;

const KEPT_DIR: &str = "kept";
const SCHEMA: &str = "runx.kept_closure.v1";

/// The digests a binding is pinned to, and whether they're its run's own.
/// A run continuing, or calling a method it loaded, binds its kept closure.
/// A caller's pins on a fresh run bind what's on disk now, refused if it
/// changed, so no pin outlives an upgrade.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Pins<'a> {
    pub(crate) package_digest: Option<&'a str>,
    pub(crate) closure_digest: Option<&'a str>,
    pub(crate) continuation: bool,
    /// The `runx/<name>` a continued run's package bound as when it started,
    /// which it goes on as from the home's own copy of those bytes.
    pub(crate) bundled: Option<&'a str>,
    /// A dynamic load inherits the caller's process tools, never its
    /// callable methods or any other package authority.
    pub(crate) caller_tools: Option<&'a AdmittedPackages>,
}

/// Why a package couldn't be bound: it couldn't be read, its binding didn't
/// verify, or its kept closure couldn't be read or written.
#[derive(Debug)]
pub(crate) enum BindError {
    Load(RuntimeError),
    Binding(SkillInspectionError),
    Kept(RuntimeError),
}

impl std::fmt::Display for BindError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Load(error) | Self::Kept(error) => error.fmt(f),
            Self::Binding(error) => error.fmt(f),
        }
    }
}

/// The package a binding starts from, in the project whose runx directory
/// is `project`. Pinned to a closure that's kept, it's the kept root, with
/// the kept packages its children are read from, and nothing of what's on
/// disk now is read. A fresh run or a pinned bundled copy loads its source.
/// A lost project record cannot establish the identity of a replacement.
pub(crate) fn package(
    directory: &Path,
    project: &Path,
    pins: Pins<'_>,
) -> Result<Bound, BindError> {
    match kept(project, pins, Some(directory))? {
        Some(bound) => Ok(bound),
        None if pins.continuation && pins.closure_digest.is_some() && pins.bundled.is_none() => {
            Err(BindError::Kept(RuntimeError::failed(
                "continuing a skill",
                "missing retained closure: restore the original project record and package files",
            )))
        }
        None => Ok(Bound {
            loaded: Arc::new(
                super::load_validated_skill_package(directory).map_err(BindError::Load)?,
            ),
            kept: None,
        }),
    }
}

/// The kept root `pins` name, when its closure is kept: nothing is resolved
/// or read from where the package lies now, since the kept bytes are checked
/// against their digests as they're read.
pub(crate) fn kept(
    project: &Path,
    pins: Pins<'_>,
    directory: Option<&Path>,
) -> Result<Option<Bound>, BindError> {
    let Some(closure_digest) = pins
        .closure_digest
        .filter(|_| pins.continuation && pins.bundled.is_none())
    else {
        return Ok(None);
    };
    Ok(
        read(project, closure_digest, Selection::Execution(directory))
            .map_err(BindError::Kept)?
            .map(|kept| Bound {
                loaded: kept.root,
                kept: Some(kept.packages),
            }),
    )
}

/// A package a binding starts from, and the kept packages it binds from when
/// a kept closure gave it.
pub(crate) struct Bound {
    pub(crate) loaded: Arc<LoadedSkillPackage>,
    kept: Option<AdmittedPackages>,
}

impl Bound {
    /// Bind its `method` against `pins`. Bound fresh and fully, the closure
    /// is kept under the project `paths` names, so whatever continues the run
    /// binds this code. A fresh binding is made once a process and given
    /// again while all it read stands (`held`).
    pub(crate) fn bind(
        &self,
        method: &str,
        env: &BTreeMap<String, String>,
        paths: &crate::RunxPaths,
        pins: Pins<'_>,
    ) -> Result<ExecutionBinding, BindError> {
        let project = paths.project();
        // Admission and dispatch share the caller's resolved workspace,
        // even for a package outside it or before any markers exist.
        let mut resolved;
        let cwd = crate::paths::RUNX_CWD_ENV;
        let env = if env
            .get(cwd)
            .is_some_and(|path| Path::new(path) == paths.workspace())
        {
            env
        } else {
            resolved = env.clone();
            resolved.insert(
                cwd.to_owned(),
                paths.workspace().to_string_lossy().into_owned(),
            );
            &resolved
        };
        let fresh = self.kept.is_none();
        let cacheable = fresh && pins.caller_tools.is_none();
        let held = cacheable
            .then(|| super::held::binding(&self.loaded, method, env, project, pins))
            .flatten();
        let binding = match held {
            Some(binding) => binding,
            None => {
                let before = if cacheable {
                    super::held::listed(env, paths)
                } else {
                    Vec::new()
                };
                let binding = super::verify_binding(
                    Arc::clone(&self.loaded),
                    method,
                    env,
                    pins,
                    self.kept.as_ref(),
                )
                .map_err(BindError::Binding)?;
                if cacheable {
                    super::held::hold(&self.loaded, method, env, paths, pins, &binding, before);
                }
                binding
            }
        };
        if fresh
            && !pins.continuation
            && let Some(closure_digest) = &binding.closure_digest
        {
            keep(project, closure_digest, &self.loaded, &binding).map_err(BindError::Kept)?;
        }
        Ok(binding)
    }
}

/// A kept closure's record: its root's directory, and each package it binds.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    schema: String,
    /// Earlier records kept signatures separately from their closure key.
    /// The recorded key must remain the same throughout a continuation.
    #[serde(default)]
    covers_signatures: bool,
    root: PathBuf,
    /// The same verified closure can start in multiple locations. The
    /// recorded start selects the original paths for that admission.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    placements: BTreeMap<PathBuf, BTreeMap<PathBuf, PathBuf>>,
    packages: Vec<Package>,
    /// Ordered digest fields from the original binding. Old records
    /// retain their own representation, including on a placement edit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    admission: Option<super::inspection::Admission>,
}

/// One package as a closure admitted it: where, and the digest of each file.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Package {
    directory: PathBuf,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    children: Vec<super::Child>,
    // The exact external documents selected for this package. Older
    // closures can recover enclosing owners from their verified sources.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    packets: Option<BTreeMap<PathBuf, String>>,
    package_root: PathBuf,
    profile_path: Option<String>,
    package_digest: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    empty_tool_root: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_tools: Option<bool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    tool_selections: crate::tools::inspect::ToolSelections,
    files: BTreeMap<String, String>,
    symlinks: Vec<String>,
    /// The digest of the `signature.json` it carried, kept beside its files,
    /// so its identity is verified against what's kept.
    signature: Option<String>,
}

/// A kept closure, read back: its root and every package it binds.
struct Kept {
    root: Arc<LoadedSkillPackage>,
    packages: AdmittedPackages,
}

fn closure_path(project: &Path, closure_digest: &str) -> PathBuf {
    project
        .join(KEPT_DIR)
        .join("closures")
        .join(format!("{}.json", hex(closure_digest)))
}

fn file_path(project: &Path, digest: &str) -> PathBuf {
    project.join(KEPT_DIR).join("files").join(digest)
}

/// Where a closure keeps a package's directory: relative to the workspace
/// the project lies in when it's inside it, by that workspace's path or its
/// resolved one, so a workspace moved or restored elsewhere binds what its
/// runs kept; as it is when it lies outside.
fn recorded(project: &Path, directory: &Path) -> PathBuf {
    crate::paths::project_workspace(project)
        .and_then(|root| {
            directory.strip_prefix(&root).ok().or_else(|| {
                // An alias of the owning workspace can still name a removed
                // skill. An alias of the project alone cannot.
                let lexical = project.parent()?;
                let relative = directory.strip_prefix(lexical).ok()?;
                (lexical.canonicalize().ok()? == root).then_some(relative)
            })
        })
        .unwrap_or(directory)
        .to_path_buf()
}

fn placed(project: &Path, directory: PathBuf) -> PathBuf {
    match crate::paths::project_workspace(project) {
        Some(workspace) if directory.is_relative() => workspace.join(directory),
        _ => directory,
    }
}

/// The hex of a digest, without its `sha256:` prefix.
fn hex(digest: &str) -> &str {
    digest.strip_prefix("sha256:").unwrap_or(digest)
}

fn file_digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn io(what: String) -> impl FnOnce(std::io::Error) -> RuntimeError {
    move |source| RuntimeError::io(what, source)
}

/// Validate a linked project's exact retained installation before binding
/// a legacy run. Other runs, including ones still needing the old reader,
/// can share this record. Confirmation must not rewrite any of its bytes.
pub(crate) fn confirm_placement(
    paths: &crate::RunxPaths,
    workspace: &Path,
    started: &crate::execution::run_record::Started,
) -> Result<(), RuntimeError> {
    let project = paths.project();
    if started.bundled.is_some()
        || crate::paths::project_workspace(project).as_deref() == Some(workspace)
    {
        return Ok(());
    }
    let digest = &started.closure_digest;
    let invalid = || {
        RuntimeError::failed(
            "confirming the retained placement",
            "the original skill directory and closure must match",
        )
    };
    if hex(digest).len() != 64 || !hex(digest).bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid());
    }
    if Path::new(&started.skill_path)
        .components()
        .any(|part| part == std::path::Component::ParentDir)
    {
        return Err(invalid());
    }
    let directory = paths.installed(&started.skill_path);
    let retained =
        read(project, digest, Selection::Execution(Some(&directory)))?.ok_or_else(invalid)?;
    let pins = Pins {
        package_digest: Some(&started.package_digest),
        closure_digest: Some(digest),
        continuation: true,
        ..Default::default()
    };
    let env = BTreeMap::from([
        (
            crate::paths::RUNX_PROJECT_DIR_ENV.to_owned(),
            project.display().to_string(),
        ),
        (
            crate::paths::RUNX_HOME_ENV.to_owned(),
            paths.home().display().to_string(),
        ),
        (
            crate::paths::RUNX_CWD_ENV.to_owned(),
            workspace.display().to_string(),
        ),
    ]);
    super::verify_binding(
        retained.root,
        &started.method,
        &env,
        pins,
        Some(&retained.packages),
    )
    .map_err(|error| {
        RuntimeError::failed("confirming the retained placement", error.to_string())
    })?;
    Ok(())
}

/// Keep the closure `closure_digest` names, `root` and the packages it binds,
/// unless it's kept already.
fn keep(
    project: &Path,
    closure_digest: &str,
    root: &LoadedSkillPackage,
    binding: &ExecutionBinding,
) -> Result<(), RuntimeError> {
    let packages = &binding.packages;
    let record_path = closure_path(project, closure_digest);
    let bundled = |package_root: &Path| {
        matches!(
            packages.identity(package_root),
            Some(crate::identity::PackageIdentity::Bundled { .. })
        )
    };
    if bundled(&root.package_root) {
        return Ok(());
    }
    // Reconcile and publish under one lock. A competing process must
    // inspect the published record before upgrading its retained metadata.
    let locks = project.join(KEPT_DIR).join("locks");
    std::fs::create_dir_all(&locks).map_err(io(format!("making {}", locks.display())))?;
    let lock_path = locks.join(hex(closure_digest));
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(io(format!("opening {}", lock_path.display())))?;
    fs2::FileExt::lock_exclusive(&lock).map_err(io(format!("locking {}", lock_path.display())))?;
    let previous = match std::fs::read(&record_path) {
        Ok(bytes) => Some(
            serde_json::from_slice::<Record>(&bytes)
                .map_err(|error| RuntimeError::failed("keeping a closure", error.to_string()))?,
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(io(format!("reading {}", record_path.display()))(error)),
    };
    // The digest binds bytes, not installation paths. Reconcile each
    // directory to exactly one old package and retain the original paths
    // for outstanding runs. Ambiguous matches cannot authorize a start.
    let incompatible = || {
        RuntimeError::failed(
            "keeping a closure",
            "the retained package identities or bindings do not match",
        )
    };
    let mut paths = BTreeMap::new();
    let mut placement = BTreeMap::new();
    let mut placements = BTreeMap::new();
    let start = recorded(project, &root.directory);
    let mut remaining = previous
        .as_ref()
        .map(|record| record.packages.iter().collect::<Vec<_>>())
        .unwrap_or_default();
    if let Some(old) = &previous
        && old.schema != SCHEMA
    {
        return Err(incompatible());
    }
    for (directory, package) in packages
        .packages
        .iter()
        .filter(|(_, p)| !bundled(&p.package_root))
    {
        let mut path = recorded(project, directory);
        if let Some(record) = &previous {
            let fits = |item: &&Package| {
                item.package_digest == package.package.package_digest
                    && item.profile_path == package.profile_path
                    && (item.directory == record.root) == (directory == &root.directory)
            };
            let at = remaining
                .iter()
                .position(|item| fits(item) && item.directory == path)
                .or_else(|| {
                    let mut matches = remaining.iter().enumerate().filter(|(_, item)| fits(item));
                    let (index, _) = matches.next()?;
                    matches.next().is_none().then_some(index)
                })
                .ok_or_else(incompatible)?;
            let previous = remaining.remove(at);
            for (old, new) in [
                (&previous.directory, path),
                (
                    &previous.package_root,
                    recorded(project, &package.package_root),
                ),
            ] {
                if placement
                    .insert(old.clone(), new.clone())
                    .is_some_and(|was| was != new)
                {
                    return Err(incompatible());
                }
            }
            path = previous.directory.clone();
        }
        paths.insert(directory.clone(), path);
    }
    if !remaining.is_empty() {
        return Err(incompatible());
    }
    let children_of = |directory: &Path| {
        packages
            .children
            .get(directory)
            .into_iter()
            .flatten()
            .filter(|child| paths.contains_key(&child.directory))
            .map(|child| super::Child {
                directory: paths[&child.directory].clone(),
                ..child.clone()
            })
            .collect::<Vec<_>>()
    };
    if let Some(record) = &previous {
        let mut complete = true;
        for (directory, path) in &paths {
            let kept = record
                .packages
                .iter()
                .find(|item| item.directory == *path)
                .ok_or_else(incompatible)?;
            let package = &packages.packages[directory];
            if kept.workspace_tools != package.workspace_tools
                || kept.tool_selections != package.tool_selections
                || kept.empty_tool_root != package.empty_tool_root
                || kept.signature
                    != package
                        .signature_document()
                        .map(|document| file_digest(document.as_bytes()))
            {
                return Err(incompatible());
            }
            let children = children_of(directory);
            if kept.children.iter().any(|edge| !children.contains(edge)) {
                return Err(incompatible());
            }
            complete &= children.len() == kept.children.len() && kept.packets.is_some();
        }
        placements.clone_from(&record.placements);
        if start == record.root {
            if placement.iter().any(|(was, now)| was != now) {
                return Err(incompatible());
            }
        } else if let Some(existing) = placements.get(&start) {
            if existing != &placement {
                return Err(incompatible());
            }
        } else {
            placements.insert(start, placement);
            complete = false;
        }
        if complete {
            return Ok(());
        }
    }
    let files_dir = project.join(KEPT_DIR).join("files");
    std::fs::create_dir_all(&files_dir).map_err(io(format!("making {}", files_dir.display())))?;
    let mut kept = Vec::new();
    for (directory, package) in packages.packages.iter() {
        if bundled(&package.package_root) {
            continue;
        }
        let mut files = BTreeMap::new();
        let kept_file = |bytes: &[u8]| -> Result<String, RuntimeError> {
            let digest = file_digest(bytes);
            let at = file_path(project, &digest);
            if !at.is_file() {
                crate::durable::replace_file(&at, bytes)
                    .map_err(io(format!("keeping {}", at.display())))?;
            }
            Ok(digest)
        };
        for (path, bytes) in &package.package.source.files {
            files.insert(path.clone(), kept_file(bytes)?);
        }
        let signature = package
            .signature_document()
            .map(|document| kept_file(document.as_bytes()))
            .transpose()?;
        let packets = package
            .resolved_packet_schemas
            .iter()
            .filter(|(id, _)| id.owner().is_some() && !package.package.packets.contains_key(*id))
            .map(|(_, entry)| {
                Ok((
                    recorded(project, &entry.path),
                    kept_file(entry.source.as_bytes())?,
                ))
            })
            .collect::<Result<BTreeMap<_, _>, RuntimeError>>()?;
        kept.push(Package {
            empty_tool_root: package.empty_tool_root,
            workspace_tools: package.workspace_tools,
            tool_selections: package.tool_selections.clone(),
            packets: Some(packets),
            directory: paths[directory].clone(),
            children: children_of(directory),
            package_root: recorded(project, &package.package_root),
            profile_path: package.profile_path.clone(),
            package_digest: package.package.package_digest.clone(),
            files,
            symlinks: package.package.source.symlinks.iter().cloned().collect(),
            signature,
        });
    }
    let admission = if let Some(mut record) = previous {
        for old in &mut record.packages {
            let fresh = kept
                .iter()
                .find(|item| item.directory == old.directory)
                .ok_or_else(incompatible)?;
            if old.files != fresh.files
                || old.signature != fresh.signature
                || old.symlinks != fresh.symlinks
            {
                return Err(incompatible());
            }
            old.children.clone_from(&fresh.children);
            if old.packets.is_none() {
                old.packets.clone_from(&fresh.packets);
            }
        }
        kept = record.packages;
        record.admission
    } else {
        Some(binding.admission.as_ref().clone())
    };
    let record = Record {
        admission,
        schema: SCHEMA.to_owned(),
        covers_signatures: true,
        placements,
        root: paths
            .get(&root.directory)
            .cloned()
            .ok_or_else(incompatible)?,
        packages: kept,
    };
    let bytes = serde_json::to_vec_pretty(&record).map_err(|error| {
        RuntimeError::failed("keeping a closure", format!("encoding it: {error}"))
    })?;
    if let Some(parent) = record_path.parent() {
        std::fs::create_dir_all(parent).map_err(io(format!("making {}", parent.display())))?;
    }
    crate::durable::replace_file(&record_path, &bytes)
        .map_err(io(format!("keeping {}", record_path.display())))
}

enum Selection<'a> {
    Execution(Option<&'a Path>),
    Declaration(&'a Path),
    Inputs(&'a Path, &'a str),
}

/// Verify the selected input contracts using retained files only.
pub(crate) fn input_declaration(
    paths: &crate::RunxPaths,
    started: &crate::execution::run_record::Started,
    root: &LoadedSkillPackage,
) -> Result<Arc<LoadedSkillPackage>, RuntimeError> {
    let loaded = read(
        paths.project(),
        &started.closure_digest,
        Selection::Inputs(&root.directory, &started.method),
    )?
    .ok_or_else(|| RuntimeError::failed("checking inputs", "missing retained closure"))?
    .root;
    if loaded.package.package_digest != started.package_digest
        || loaded.profile_path != root.profile_path
    {
        return Err(RuntimeError::failed(
            "checking inputs",
            "the admitted package changed",
        ));
    }
    Ok(loaded)
}

/// A seal needs the verified declaration, never an executable placement.
/// Earlier writers shared the first copy between identical installations.
pub(crate) fn declaration(
    paths: &crate::RunxPaths,
    started: &crate::execution::run_record::Started,
) -> Result<Arc<LoadedSkillPackage>, RuntimeError> {
    let loaded = if started.bundled.is_some() {
        Arc::new(super::load_validated_skill_package(
            &paths.installed(&started.skill_path),
        )?)
    } else {
        read(
            paths.project(),
            &started.closure_digest,
            Selection::Declaration(&paths.installed(&started.skill_path)),
        )?
        .ok_or_else(|| RuntimeError::failed("reading a sealed run", "missing retained closure"))?
        .root
    };
    if loaded.package.package_digest != started.package_digest
        || loaded
            .manifest()
            .is_none_or(|m| m.skill != started.skill || !m.methods.contains_key(&started.method))
    {
        return Err(RuntimeError::failed(
            "reading a sealed run",
            "the retained declaration does not match the original package and method",
        ));
    }
    Ok(loaded)
}

/// The closure `closure_digest` names, when it's kept: each package rebuilt
/// from its kept files, each file checked against its digest and each package
/// against its own, so what's read back is what was admitted.
fn read(
    project: &Path,
    closure_digest: &str,
    selection: Selection<'_>,
) -> Result<Option<Kept>, RuntimeError> {
    let record_path = closure_path(project, closure_digest);
    let bytes = match std::fs::read(&record_path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io(format!("reading {}", record_path.display()))(error)),
    };
    let invalid = |why: String| {
        RuntimeError::failed(
            format!("the kept closure {closure_digest}"),
            format!(
                "{why}; restore the original {} and its retained files",
                record_path.display()
            ),
        )
    };
    let record: Record = serde_json::from_slice(&bytes)
        .map_err(|error| invalid(format!("it isn't {SCHEMA}: {error}")))?;
    if record.schema != SCHEMA {
        return Err(invalid(format!(
            "its schema is {}, not {SCHEMA}",
            record.schema
        )));
    }
    // Pre-placement records were written against the lexical project's
    // parent, even if the project itself was linked. Resolve the original
    // convention once for the entire closure, including dynamic loads.
    // Never canonicalize the supplied package or follow replacement links.
    let original_base = if !record.covers_signatures && record.placements.is_empty() {
        project
            .parent()
            .map(|parent| parent.canonicalize().unwrap_or_else(|_| parent.into()))
    } else {
        None
    };
    let resolve = |path: PathBuf| match &original_base {
        Some(base) => base.join(path),
        None => placed(project, path),
    };
    let declaration = !matches!(selection, Selection::Execution(_));
    let inputs = match selection {
        Selection::Inputs(_, method) => Some(method),
        _ => None,
    };
    let location = match selection {
        Selection::Declaration(directory)
        | Selection::Inputs(directory, _)
        | Selection::Execution(Some(directory)) => {
            let path = if let Some(base) = &original_base {
                let normalized = crate::path_util::lexical_normalize(directory);
                normalized
                    .strip_prefix(base)
                    .unwrap_or(&normalized)
                    .to_path_buf()
            } else {
                recorded(project, directory)
            };
            if path == record.root || record.placements.contains_key(&path) {
                path
            } else if matches!(
                path.file_name().and_then(|name| name.to_str()),
                Some("SKILL.md" | runx_parser::PROFILE_FILE)
            ) && let Some(parent) = path.parent()
                && (parent == record.root || record.placements.contains_key(parent))
            {
                parent.to_path_buf()
            } else if declaration {
                // Identical older installations can share only the first
                // root. It supplies the declaration, never a runnable path.
                record.root.clone()
            } else {
                path
            }
        }
        Selection::Execution(None) if record.placements.is_empty() => record.root.clone(),
        Selection::Execution(None) => {
            return Err(invalid(
                "the loaded method has more than one installation".into(),
            ));
        }
    };
    let placement = record.placements.get(&location);
    if placement.is_none() && location != record.root {
        return Err(invalid(
            "the recorded execution directory was not retained".into(),
        ));
    }
    let placed_here = |path: PathBuf| {
        let mapped = placement.and_then(|entries| {
            path.ancestors().find_map(|parent| {
                let mut resolved = entries.get(parent)?.clone();
                let tail = path.strip_prefix(parent).ok()?;
                if !tail.as_os_str().is_empty() {
                    resolved.push(tail);
                }
                Some(resolved)
            })
        });
        resolve(mapped.unwrap_or(path))
    };
    if placement.is_some() && placed_here(record.root.clone()) != placed(project, location) {
        return Err(invalid(
            "the root does not match its recorded location".into(),
        ));
    }
    let mut verified = Vec::new();
    let mut children: BTreeMap<PathBuf, Vec<super::Child>> = BTreeMap::new();
    let mut sources = BTreeMap::new();
    for mut kept in record.packages {
        if declaration && kept.directory != record.root {
            continue;
        }
        kept.directory = placed_here(kept.directory);
        kept.package_root = placed_here(kept.package_root);
        let mut source = SkillPackageSource::default();
        for (path, digest) in &kept.files {
            let at = file_path(project, digest);
            let bytes = std::fs::read(&at).map_err(io(format!("reading {}", at.display())))?;
            if file_digest(&bytes) != *digest {
                return Err(invalid(format!("its file {path} doesn't match its digest")));
            }
            source.files.insert(path.clone(), bytes);
        }
        source.symlinks = kept.symlinks.into_iter().collect();
        let kept_signature = match &kept.signature {
            Some(digest) => {
                let at = file_path(project, digest);
                let bytes = std::fs::read(&at).map_err(io(format!("reading {}", at.display())))?;
                if file_digest(&bytes) != *digest {
                    return Err(invalid("its signature doesn't match its digest".to_owned()));
                }
                Some(Arc::<str>::from(String::from_utf8(bytes).map_err(
                    |_| invalid("its signature isn't UTF-8 text".to_owned()),
                )?))
            }
            None => None,
        };
        let package = super::validated_package(source)?;
        if package.package_digest != kept.package_digest {
            return Err(invalid(format!(
                "its package at {} is {}, not the {} it kept",
                kept.directory.display(),
                package.package_digest,
                kept.package_digest
            )));
        }
        for (path, digest) in &kept.files {
            if let Some(previous) = sources.insert(kept.package_root.join(path), digest.clone())
                && previous != *digest
            {
                return Err(invalid(format!("conflicting evidence for {path}")));
            }
        }
        if !declaration && !kept.children.is_empty() {
            children.insert(
                kept.directory.clone(),
                kept.children
                    .into_iter()
                    .map(|mut child| {
                        child.directory = placed_here(child.directory);
                        child
                    })
                    .collect(),
            );
        }
        verified.push((
            kept.directory,
            kept.package_root,
            kept.profile_path,
            kept.packets,
            kept.empty_tool_root,
            kept.workspace_tools,
            kept.tool_selections,
            package,
            kept_signature,
        ));
    }
    let mut packages = BTreeMap::new();
    for (
        directory,
        package_root,
        profile_path,
        bindings,
        empty_tool_root,
        workspace_tools,
        tool_selections,
        mut package,
        kept_signature,
    ) in verified
    {
        // A sealed result already holds its materialized inputs, outputs
        // and receipts. Interpret the selected method's declaration without
        // hydrating the input contracts of other methods.
        let resolved_packet_schemas =
            if declaration && inputs.is_none() {
                Default::default()
            } else {
                let load = |path: &Path,
                    digest: &str|
         -> Result<crate::packet_schemas::PacketSchemaEntry, RuntimeError> {
            if sources.get(path).is_some_and(|source| source != digest) {
                return Err(invalid(format!(
                    "packet at {} disagrees with its owning package",
                    path.display()
                )));
            }
            let bytes = std::fs::read(file_path(project, digest))
                .map_err(io(format!("reading packet {}", path.display())))?;
            if file_digest(&bytes) != digest {
                return Err(invalid("packet doesn't match its digest".into()));
            }
            let source = String::from_utf8(bytes).map_err(|e| invalid(e.to_string()))?;
            let entry = crate::packet_schemas::packet_schema_entry(path.to_path_buf(), source)
                .map_err(|e| invalid(e.to_string()))?
                .ok_or_else(|| invalid("invalid retained packet".into()))?;
            Ok(entry)
        };
                let packets = match bindings {
                    Some(entries) => entries
                        .into_iter()
                        .map(|(path, digest)| {
                            let path = placed_here(path);
                            let entry = load(&path, &digest)?;
                            Ok((path, entry))
                        })
                        .collect::<Result<BTreeMap<_, _>, RuntimeError>>()?,
                    None => crate::packet_schemas::enclosing_bindings(
                        &package,
                        &package_root,
                        &sources,
                        load,
                    )?,
                };
                if let Some(method) = inputs {
                    crate::packet_schemas::hydrate_admitted_inputs(
                        &mut package,
                        &package_root,
                        &packets,
                        profile_path.as_deref().unwrap_or(runx_parser::PROFILE_FILE),
                        method,
                    )?
                } else {
                    crate::packet_schemas::hydrate_packet_contracts(
                        &mut package,
                        &package_root,
                        Some(&packets),
                    )?
                }
            };
        packages.insert(
            directory.clone(),
            Arc::new(LoadedSkillPackage {
                empty_tool_root,
                workspace_tools,
                tool_selections,
                directory,
                package_root,
                profile_path,
                package: Arc::new(package),
                resolved_packet_schemas: Arc::new(resolved_packet_schemas),
                signature: super::Signature::Retained {
                    document: kept_signature,
                    covered: record.covers_signatures,
                },
            }),
        );
    }
    for edges in children.values() {
        let mut seen = std::collections::BTreeSet::new();
        for child in edges {
            let name = &child.reference;
            if !packages.contains_key(&child.directory)
                || !seen.insert((name, child.kind == super::ChildKind::Guidance))
                || (child.kind != super::ChildKind::Local
                    && runx_parser::registry_ref(name).is_none())
            {
                return Err(invalid(format!("invalid dependency {name}")));
            }
        }
    }
    let root = packages
        .get(&placed_here(record.root))
        .cloned()
        .ok_or_else(|| invalid("it names no package at its root".to_owned()))?;
    if let Some(method) = inputs {
        // The package digest authenticates its own documents. External
        // schemas must match the original closure's digest inputs.
        let external = root
            .resolved_packet_schemas
            .keys()
            .any(|id| !root.package.packets.contains_key(id));
        if external
            && !record
                .admission
                .as_ref()
                .is_some_and(|a| a.proves(closure_digest, &root, method))
        {
            return Err(invalid("cannot verify the original external input schemas; use an empty resume to read the result".into()));
        }
    }
    Ok(Some(Kept {
        root,
        packages: AdmittedPackages {
            inherited_tools: None,
            packages: Arc::new(packages),
            children: Arc::new(children),
            identities: Arc::default(),
            projects: Arc::default(),
            // Reading the kept files has not yet bound a method's closure.
            may_need_launch_setup: true,
        },
    }))
}
