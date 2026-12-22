//! Filesystem admission for parser-owned skill package truth.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use runx_parser::{
    SkillMethodManifest, SkillPackageSource, ValidatedSkillPackage, validate_skill_package,
};

use crate::RuntimeError;
use crate::filesystem::{DirectoryEntry, read_dir_sorted};

mod held;
mod inspection;
pub(crate) mod kept;
mod resolve;
mod shipped_loop;
mod weighed;

pub use weighed::{
    WeighedSkill, bundled_skills, method_opens_turns, package_named, packages_named,
    skill_connectors, skill_page, workspace_skills,
};

pub(crate) use inspection::{
    CaseClosureTarget, LocalClosure, RegistryReferenceScope, case_closure_connectors,
    closure_registry_refs, inspect_loaded_local_closure, unheld_loaded_registry_refs,
    unheld_registry_refs_in_scope,
};
pub use inspection::{
    Fixtures, SkillInspectionError, inspect_skill_package, inspect_skill_readiness,
    unheld_registry_refs_at,
};
pub use inspection::{LaunchSetup, inspect_connector_readiness, launch_setup};
pub(crate) use inspection::{inspect_loaded_closure_binding, project_launch_setup};
pub use resolve::resolve_local_skill_reference;
pub use shipped_loop::{OWN_PACKAGE, ShippedLoop, method_commands, shipped_loop};

#[derive(Clone, Debug)]
pub(crate) enum Signature {
    Source(Option<Arc<str>>),
    Retained {
        document: Option<Arc<str>>,
        covered: bool,
    },
}

#[derive(Clone, Debug)]
pub struct LoadedSkillPackage {
    /// Canonical absolute directory selected by the caller. For an internal
    /// profile this is the profile directory; for a public package it is the
    /// package root.
    pub directory: PathBuf,
    pub package_root: PathBuf,
    pub profile_path: Option<String>,
    /// The package as validated, shared by every holder of this load: a
    /// loaded package never changes, so a copy of it is never made.
    pub package: Arc<ValidatedSkillPackage>,
    /// Exact packet schema documents admitted for packet inputs and outputs. Inspection
    /// and publication reuse these bytes instead of rereading mutable files.
    pub(crate) resolved_packet_schemas:
        Arc<BTreeMap<runx_contracts::PacketId, crate::packet_schemas::PacketSchemaEntry>>,
    /// For a package a kept closure gives, the signature kept with its bytes,
    /// when it carried one: its identity is verified against these bytes,
    /// never against what's on disk now (E5).
    pub(crate) signature: Signature,
    /// This directory contributes to a turn even when no package file
    /// records its presence. Its existence must survive a move.
    pub(crate) empty_tool_root: bool,
    /// Did this source admit its sibling workspace tools directory?
    /// Earlier records without this evidence keep their original discovery.
    pub(crate) workspace_tools: Option<bool>,
    /// Named process tools are selected once, under this method's search roots.
    pub(crate) tool_selections: crate::tools::inspect::ToolSelections,
}

impl LoadedSkillPackage {
    pub(crate) fn workspace_tools_dir(directory: &Path) -> Option<PathBuf> {
        directory
            .parent()
            .filter(|dir| dir.file_name().is_some_and(|name| name == "skills"))
            .and_then(Path::parent)
            .map(|root| root.join("tools"))
    }

    pub(crate) fn workspace_manifest(path: &Path) -> Result<Option<String>, RuntimeError> {
        match fs::read(path) {
            Ok(bytes) => Ok(Some(runx_contracts::sha256_prefixed(&bytes))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(RuntimeError::io(
                format!("reading tool manifest {}", path.display()),
                error,
            )),
        }
    }

    pub(crate) fn has_tool_root(&self) -> bool {
        self.empty_tool_root || contains_tools(&self.package_root, &self.directory, &self.package)
    }

    pub(crate) fn signature_document(&self) -> Option<&str> {
        match &self.signature {
            Signature::Retained { document, .. } | Signature::Source(document) => {
                document.as_deref()
            }
        }
    }

    /// Only the original admission determines what its recorded closure
    /// digest covered. The package signature is verified in either case.
    pub(crate) fn signature_in_digest(&self) -> Option<&str> {
        if matches!(self.signature, Signature::Retained { covered: false, .. }) {
            return None;
        }
        self.signature_document()
    }

    pub(crate) fn file_at(&self, path: &Path) -> Option<&[u8]> {
        let key = relative_path(path.strip_prefix(&self.package_root).ok()?).ok()?;
        self.package.source.files.get(&key).map(Vec::as_slice)
    }

    /// Process steps and named process tools both execute files on disk.
    pub(crate) fn confirm_on_disk(&self, step_id: &str) -> Result<(), RuntimeError> {
        let directory = &self.directory;
        let current = crate::load_validated_skill_package(directory)
            .map(|current| current.package.package_digest.clone());
        if current.as_deref().ok() == Some(self.package.package_digest.as_str()) {
            return Ok(());
        }
        Err(RuntimeError::failed(
            step_id.to_owned(),
            format!(
                "skill package {} changed since the run admitted it, and a process step runs the package's files as they are",
                directory.display()
            ),
        ))
    }

    /// A local manual is below its declaring workflow. Revalidate the
    /// corresponding subtree of the admitted source, never a replacement.
    pub(crate) fn guidance(&self, directory: &Path) -> Result<Self, RuntimeError> {
        let below = directory.strip_prefix(&self.package_root).map_err(|_| {
            runx_parser::SkillPackageError::invalid(
                directory.to_string_lossy(),
                "context is outside its package",
            )
        })?;
        if below.as_os_str().is_empty() {
            return Ok(self.clone());
        }
        let relative = relative_path(below)?;
        let directory = self.package_root.join(&relative);
        let prefix = format!("{relative}/");
        let mut source = SkillPackageSource::default();
        for (path, bytes) in &self.package.source.files {
            if let Some(name) = path.strip_prefix(&prefix) {
                source.files.insert(name.to_owned(), bytes.clone());
            }
        }
        for path in &self.package.source.symlinks {
            if let Some(name) = path.strip_prefix(&prefix) {
                source.symlinks.insert(name.to_owned());
            }
        }
        let package = validated_package(source)?;
        let profile_path = package
            .manifest_at(runx_parser::PROFILE_FILE)
            .map(|_| runx_parser::PROFILE_FILE.to_owned());
        Ok(Self {
            empty_tool_root: false,
            workspace_tools: None,
            tool_selections: BTreeMap::new(),
            directory: directory.to_owned(),
            package_root: directory.to_owned(),
            profile_path,
            package: Arc::new(package),
            resolved_packet_schemas: Arc::default(),
            signature: Signature::Retained {
                document: None,
                covered: true,
            },
        })
    }

    #[must_use]
    pub fn manifest(&self) -> Option<&runx_parser::SkillMethodManifest> {
        self.profile_path
            .as_deref()
            .and_then(|path| self.package.manifest_at(path))
    }
}

/// Each method `manifest` declares, as a model chooses it from an index:
/// what it's for and what it takes.
pub fn hit_methods(manifest: &SkillMethodManifest) -> Vec<runx_contracts::SkillHitMethod> {
    manifest
        .methods
        .values()
        .map(|method| runx_contracts::SkillHitMethod {
            name: method.name.clone(),
            purpose: method.description.clone(),
            inputs: method_inputs(method),
            // A manifest alone doesn't say what a method's steps reach.
            pauses: None,
            spends: None,
        })
        .collect()
}

/// Each input `method` takes, as an index lists it.
pub(crate) fn method_inputs(
    method: &runx_parser::SkillMethodDefinition,
) -> Vec<runx_contracts::views::MethodInput> {
    method
        .inputs
        .iter()
        .map(|(name, input)| runx_contracts::views::MethodInput {
            name: name.as_str().into(),
            input_type: input.input_type.as_str().into(),
            required: input.required,
            description: input.description.clone(),
        })
        .collect()
}

/// A reference and whether its resolved installation must verify as the
/// named registry package. A workspace override has project identity.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum ChildKind {
    Local,
    Installed,
    Guidance,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Child {
    pub(crate) reference: String,
    pub(crate) directory: PathBuf,
    pub(crate) kind: ChildKind,
}

/// The packages a run admitted, by canonical directory: its skill and every
/// child skill its closure binds, as they were when the run was
/// bound, each with who it is (D30). A run reads every package it executes
/// from here and never from disk again: its modules, its child skills'
/// methods, its agents' instructions. So what a run executes is what it
/// admitted, however the files change while it runs; a run continued in
/// another process binds again, under the digests it started with, and so
/// verifies each signature again.
#[derive(Clone, Debug)]
pub(crate) struct AdmittedPackages {
    /// A loaded method has its own callable closure but inherits its
    /// caller's tool roots. These packages can supply only tool documents.
    inherited_tools: Option<InheritedTools>,
    packages: Arc<BTreeMap<PathBuf, Arc<LoadedSkillPackage>>>,
    /// Dependency names resolve at admission, including references
    /// found through configured skill roots outside the calling package.
    children: Arc<BTreeMap<PathBuf, Vec<Child>>>,
    /// Who each package is, by its package root, as the binding set it.
    identities: Arc<BTreeMap<PathBuf, crate::identity::PackageIdentity>>,
    /// The root of each `project:<name>` the binding binds as itself, which
    /// is that package for the whole run.
    projects: Arc<BTreeMap<String, PathBuf>>,
    /// Whether any bound method declares a launch requirement.
    pub(crate) may_need_launch_setup: bool,
}

/// A loaded target can inherit tool documents only via the roots
/// supplied by its caller. These packages are never callable children.
#[derive(Clone, Debug)]
pub(crate) struct InheritedTools {
    caller: Arc<AdmittedPackages>,
    roots: Vec<PathBuf>,
}

/// Use the innermost package in both inspection and execution. At the
/// same installation the executing revision takes precedence.
pub(crate) fn tool_owner<'a>(
    packages: &'a BTreeMap<PathBuf, Arc<LoadedSkillPackage>>,
    inherited: Option<&'a InheritedTools>,
    path: &Path,
) -> Option<&'a LoadedSkillPackage> {
    let parent = inherited
        .filter(|tools| tools.roots.iter().any(|root| path.starts_with(root)))
        .and_then(|tools| tools.caller.owner_of(path));
    parent
        .into_iter()
        .chain(
            packages
                .values()
                .map(Arc::as_ref)
                .filter(|p| path.starts_with(&p.package_root)),
        )
        .max_by_key(|p| p.package_root.components().count())
}

impl AdmittedPackages {
    /// Check the actual root the caller selected before claiming work.
    pub(crate) fn verify_purchase(
        &self,
        root: &crate::LoadedSkillPackage,
        reference: &str,
    ) -> Result<(), String> {
        let Some(crate::identity::PackageIdentity::Signed(signed)) =
            self.identity(&root.package_root)
        else {
            return Err("a registry purchase requires the admitted signed package".into());
        };
        signed.check_selector(reference)
    }

    /// The synthetic purchase step calls its own verified root. Keep that
    /// edge local to its runtime so it never shadows declared dependencies
    /// while inspecting the original method or its guidance.
    pub(crate) fn purchase_scope(&self, directory: &Path, reference: &str) -> Self {
        let mut scope = self.clone();
        Arc::make_mut(&mut scope.children)
            .entry(directory.to_owned())
            .or_default()
            .insert(
                0,
                Child {
                    reference: reference.to_owned(),
                    directory: directory.to_owned(),
                    kind: ChildKind::Installed,
                },
            );
        scope
    }

    pub(crate) fn owner_of(&self, path: &Path) -> Option<&LoadedSkillPackage> {
        tool_owner(&self.packages, self.inherited_tools.as_ref(), path)
    }

    pub(crate) fn at(&self, directory: &Path) -> Option<&LoadedSkillPackage> {
        self.packages.get(directory).map(Arc::as_ref)
    }

    /// Who the admitted package rooted at `package_root` is.
    pub(crate) fn identity(
        &self,
        package_root: &Path,
    ) -> Option<&crate::identity::PackageIdentity> {
        self.identities.get(package_root)
    }

    /// The root of each `project:<name>` the binding binds as itself.
    pub(crate) fn projects(&self) -> &BTreeMap<String, PathBuf> {
        &self.projects
    }

    /// Whether the package at `directory`, exactly as the run names it, is
    /// one it admitted.
    pub(crate) fn holds(&self, directory: &Path) -> bool {
        self.packages.contains_key(directory)
    }

    pub(crate) fn child(&self, parent: &Path, reference: &str, guidance: bool) -> Option<&Child> {
        self.children
            .get(parent)?
            .iter()
            .find(|c| c.reference == reference && (c.kind == ChildKind::Guidance) == guidance)
    }

    /// Older records can still resolve direct relative edges inside the
    /// admitted package set without consulting the source tree.
    pub(crate) fn local_child(&self, parent: &Path, reference: &str) -> Option<PathBuf> {
        let mut directory = parent.to_path_buf();
        for part in Path::new(reference).components() {
            match part {
                std::path::Component::CurDir => {}
                std::path::Component::Normal(name) => directory.push(name),
                std::path::Component::ParentDir if directory.pop() => {}
                _ => return None,
            }
        }
        self.holds(&directory).then_some(directory)
    }

    /// The admitted package at `directory`, as the run names it or as the
    /// loader resolves it. A package the run did not admit is refused.
    pub(crate) fn get(&self, directory: &Path) -> Result<Arc<LoadedSkillPackage>, RuntimeError> {
        if let Some(package) = self.packages.get(directory) {
            return Ok(Arc::clone(package));
        }
        let resolved = resolve_skill_package_directory(directory)?;
        let canonical = fs::canonicalize(&resolved).map_err(|source| {
            RuntimeError::io(
                format!("resolving skill package directory {}", resolved.display()),
                source,
            )
        })?;
        self.packages.get(&canonical).cloned().ok_or_else(|| {
            runx_parser::SkillPackageError::invalid(
                canonical.to_string_lossy(),
                "is not a skill package this run admitted",
            )
            .into()
        })
    }
}

/// What a run binds to: its closure's digest, when the closure is
/// fully bound, and every package the closure binds.
#[derive(Clone)]
pub(crate) struct ExecutionBinding {
    admission: Arc<inspection::Admission>,
    pub(crate) closure_digest: Option<String>,
    pub(crate) packages: AdmittedPackages,
}

pub(crate) fn verify_loaded_execution_binding(
    loaded: impl Into<Arc<LoadedSkillPackage>>,
    method: &str,
    env: &std::collections::BTreeMap<String, String>,
    expected_package_digest: Option<&str>,
    expected_closure_digest: Option<&str>,
) -> Result<ExecutionBinding, SkillInspectionError> {
    verify_binding(
        loaded.into(),
        method,
        env,
        kept::Pins {
            package_digest: expected_package_digest,
            closure_digest: expected_closure_digest,
            continuation: false,
            bundled: None,
            caller_tools: None,
        },
        None,
    )
}

/// Bind `loaded`'s `method` against `pins`, its child skills read from
/// `kept` when a kept closure gives them, else from disk.
fn verify_binding(
    loaded: Arc<LoadedSkillPackage>,
    method: &str,
    env: &std::collections::BTreeMap<String, String>,
    pins: kept::Pins<'_>,
    kept: Option<&AdmittedPackages>,
) -> Result<ExecutionBinding, SkillInspectionError> {
    let expected_package_digest = pins.package_digest;
    let expected_closure_digest = pins.closure_digest;
    if let Some(expected) = expected_package_digest
        && expected != loaded.package.package_digest
    {
        return Err(SkillInspectionError::PackageDigestMismatch {
            expected: expected.to_owned(),
            received: loaded.package.package_digest.clone(),
        });
    }
    // A run that goes on binds its root as the bundled skill it started as,
    // its bytes checked just now against the digest it started on.
    let started = pins
        .bundled
        .filter(|_| pins.continuation && expected_package_digest.is_some());
    let inherited_tools = pins.caller_tools.map(|caller| {
        let paths = crate::RunxPaths::resolve(env, &loaded.directory);
        InheritedTools {
            caller: Arc::new(caller.clone()),
            roots: crate::tools::dispatch::configured_tool_roots(env)
                .iter()
                .map(|root| paths.installed(&paths.named(root)))
                .collect(),
        }
    });
    let closure = inspect_loaded_closure_binding(
        Arc::clone(&loaded),
        method,
        env,
        kept,
        started,
        inherited_tools.as_ref(),
    )?;
    if let Some(name) = started
        && !matches!(closure.identities.get(&loaded.package_root),Some(crate::identity::PackageIdentity::Bundled{name:actual}) if actual==name)
    {
        let paths = crate::RunxPaths::resolve(env, &loaded.package_root);
        let why = if paths.home_fell_back() {
            "its home is the workspace's own, where no copy is runx's"
        } else if crate::registry::bundled_name(&loaded.package_root, &paths).as_deref()
            != Some(name)
        {
            "the copy it binds isn't the home's own copy of it"
        } else {
            "this runx no longer bundles it"
        };
        return Err(SkillInspectionError::Identity(format!(
            "the run started on {name}, and {why}, so it can't go on with the skill it started with"
        )));
    }
    if let Some(expected) = expected_closure_digest {
        if !closure.fully_bound {
            return Err(SkillInspectionError::ClosureNotFullyBound {
                method: method.to_owned(),
            });
        }
        if closure.digest != expected {
            return Err(SkillInspectionError::ClosureDigestMismatch {
                expected: expected.to_owned(),
                received: closure.digest,
            });
        }
    }
    Ok(ExecutionBinding {
        admission: Arc::new(closure.admission),
        closure_digest: closure.fully_bound.then_some(closure.digest),
        packages: AdmittedPackages {
            inherited_tools,
            packages: Arc::new(closure.packages),
            children: Arc::new(closure.children),
            identities: Arc::new(closure.identities),
            projects: Arc::new(closure.projects),
            may_need_launch_setup: closure.may_need_launch_setup,
        },
    })
}

/// Let go of the weighings and bindings no read asked for since the sweep
/// before.
pub(crate) fn sweep_held() {
    weighed::sweep();
    held::sweep();
}

fn package_directory(path: &Path) -> Result<PathBuf, RuntimeError> {
    let unresolved_directory = resolve_skill_package_directory(path)?;
    // Runtime-owned package identity is absolute. Keeping caller-relative paths
    // here makes nested adapters accidentally reinterpret a valid package
    // against a test, resume, or daemon workspace later in execution.
    let directory = fs::canonicalize(&unresolved_directory).map_err(|source| {
        RuntimeError::io(
            format!(
                "resolving skill package directory {}",
                unresolved_directory.display()
            ),
            source,
        )
    })?;
    Ok(directory)
}

/// Read the package identity before binding any external packet or tool.
fn source_package(root: &Path) -> Result<runx_parser::ValidatedSkillPackage, RuntimeError> {
    let mut source = SkillPackageSource::default();
    collect_package_source(root, root, &mut source)?;
    crate::work_counts::count(crate::work_counts::Work::PackageRead);
    Ok(validated_package(source)?)
}

/// A submission can restate the original code. Its live copy supplies
/// identity only, never dependencies or authority for the continued run.
pub(crate) fn check_submitted_source(path: &Path, expected: &str) -> Result<(), RuntimeError> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(RuntimeError::io("checking submitted skill", error)),
        Ok(_) => {}
    }
    let directory = package_directory(path)?;
    let actual = match own_package(&directory) {
        Some(own) => own.package.package_digest.clone(),
        None => source_package(&resolve_owning_package_root(&directory)?)?.package_digest,
    };
    if actual != expected {
        return Err(RuntimeError::failed(
            "checking submitted skill",
            "submitted skill does not match the run it would continue",
        ));
    }
    Ok(())
}

pub fn load_validated_skill_package(path: &Path) -> Result<LoadedSkillPackage, RuntimeError> {
    let directory = package_directory(path)?;
    // runx's own skill is the binary's bytes, whatever its home copy holds.
    if let Some(own) = own_package(&directory) {
        return Ok((*own).clone());
    }
    let package_root = resolve_owning_package_root(&directory)?;
    // Reuse the validated package only while its source and signature stand.
    let workspace_tools =
        LoadedSkillPackage::workspace_tools_dir(&directory).map(|dir| dir.is_dir());
    let stamp = package_stamp(&package_root)?;
    if let Some(loaded) = stamp
        .as_ref()
        .and_then(|stamp| loads().kept(&directory, stamp))
        .filter(|loaded| loaded.workspace_tools == workspace_tools)
    {
        return Ok(loaded);
    }
    let mut package = source_package(&package_root)?;
    let profile_path = selected_profile_path(&package_root, &directory)?
        .filter(|path| package.manifest_at(path).is_some());
    let resolved_packet_schemas =
        crate::packet_schemas::hydrate_packet_contracts(&mut package, &package_root, None)?;
    // The signature belongs to this exact load. Both the closure key and
    // the retained identity must observe the same envelope (or absence).
    let signature = crate::registry::signature::read_signature(&package_root)
        .map_err(|reason| RuntimeError::failed("reading the package signature", reason))?;
    let loaded = LoadedSkillPackage {
        workspace_tools,
        tool_selections: BTreeMap::new(),
        empty_tool_root: directory.join("tools").is_dir()
            && !contains_tools(&package_root, &directory, &package),
        directory,
        package_root,
        profile_path,
        package: Arc::new(package),
        resolved_packet_schemas: Arc::new(resolved_packet_schemas),
        signature: Signature::Source(signature.map(Arc::from)),
    };
    // Kept only when nothing moved while it was read: a file written between
    // the stamp and its read would otherwise stand for bytes it isn't.
    if let Some(stamp) = stamp
        // A package stamp alone cannot vouch for an enclosing owner's bytes.
        && crate::packet_schemas::package_packet_ids(&loaded.package).iter().all(|id|
            loaded.resolved_packet_schemas.contains_key(id) && (id.owner().is_none()||loaded.package.packets.contains_key(id)))
        && package_stamp(&loaded.package_root)?.as_ref() == Some(&stamp)
    {
        loads().keep(&loaded.directory, stamp, &loaded);
    }
    Ok(loaded)
}

/// The skills runx carries, by the directory of the home's copy of each
/// version this binary carries: a load of that directory is the binary's own
/// package, so a new run binds exactly the CLI's bytes (D30), and no copy is
/// read back to find out. A run going on from an older version's copy reads
/// that copy, which is no directory here, and checks it against its record.
fn own() -> &'static std::sync::Mutex<std::collections::HashMap<PathBuf, Arc<LoadedSkillPackage>>> {
    static OWN: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<PathBuf, Arc<LoadedSkillPackage>>>,
    > = std::sync::OnceLock::new();
    OWN.get_or_init(std::sync::Mutex::default)
}

/// runx's own package at `directory`, the home's copy of a version this
/// binary carries, when it's one.
pub(crate) fn own_package(directory: &Path) -> Option<Arc<LoadedSkillPackage>> {
    own()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(directory)
        .cloned()
}

/// Hold `loaded`, built from the binary's bytes, as what a load of its
/// directory gives.
pub(crate) fn hold_own(loaded: LoadedSkillPackage) {
    own()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(loaded.directory.clone(), Arc::new(loaded));
}

fn contains_tools(root: &Path, directory: &Path, package: &ValidatedSkillPackage) -> bool {
    let Ok(relative) = directory.strip_prefix(root) else {
        return false;
    };
    let tools = relative.join("tools");
    package
        .source
        .files
        .keys()
        .any(|key| Path::new(key).starts_with(&tools) && Path::new(key) != tools)
}

/// The package runx carries at its home copy `directory`, from `package`,
/// the binary's bytes validated: rooted there and resolving its packets from
/// there, as a load of the copy does.
pub(crate) fn own_loaded(
    directory: PathBuf,
    mut package: ValidatedSkillPackage,
) -> Result<LoadedSkillPackage, runx_parser::SkillPackageError> {
    let profile_path = package
        .manifest_at(runx_parser::PROFILE_FILE)
        .is_some()
        .then(|| runx_parser::PROFILE_FILE.to_owned());
    let resolved_packet_schemas =
        crate::packet_schemas::hydrate_packet_contracts(&mut package, &directory, None)?;
    Ok(LoadedSkillPackage {
        empty_tool_root: false,
        workspace_tools: None,
        tool_selections: BTreeMap::new(),
        package_root: directory.clone(),
        directory,
        profile_path,
        package: Arc::new(package),
        resolved_packet_schemas: Arc::new(resolved_packet_schemas),
        signature: Signature::Retained {
            document: None,
            covered: true,
        },
    })
}

/// Directory listings track membership and metadata. Stamps for source
/// files include their content too: two writes can fall in the same
/// filesystem clock tick even when the kernel controls the change time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PackageStamp(Vec<(String, EntryStamp)>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EntryStamp {
    link: bool,
    len: u64,
    device: u64,
    inode: u64,
    written: (i64, i64),
    changed: (i64, i64),
    content: Option<[u8; 32]>,
}

/// The stamp of the package rooted at `root`: the entries
/// [`collect_package_source`] reads, walked the same way.
pub(crate) fn package_stamp(root: &Path) -> Result<Option<PackageStamp>, RuntimeError> {
    let mut entries = Vec::new();
    if stamp_entries(root, root, &mut entries)? {
        Ok(Some(PackageStamp(entries)))
    } else {
        Ok(None)
    }
}

/// The stamp of what `dir` lists to `depth` levels: each entry, a directory
/// as much as a file, with its size, inode and times, and nothing of what's
/// below the last level. A directory's times move as an entry comes into it
/// or leaves, so this says what's there, not what each file holds.
pub(crate) fn listing_stamp(
    dir: &Path,
    depth: usize,
) -> Result<Option<PackageStamp>, RuntimeError> {
    // A directory that isn't there lists nothing, until it is.
    match fs::symlink_metadata(dir) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Some(PackageStamp(Vec::new())));
        }
        Err(source) => {
            return Err(RuntimeError::io(
                format!("reading {}", dir.display()),
                source,
            ));
        }
        Ok(_) => {}
    }
    let mut entries = Vec::new();
    if list_entries(dir, dir, depth, &mut entries)? {
        Ok(Some(PackageStamp(entries)))
    } else {
        Ok(None)
    }
}

/// The stamp of the one file at `path`: none of it when it isn't there.
pub(crate) fn file_stamp(path: &Path) -> Result<Option<PackageStamp>, RuntimeError> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(Some(PackageStamp(Vec::new())))
        }
        Err(source) => Err(RuntimeError::io(
            format!("reading {}", path.display()),
            source,
        )),
        Ok(metadata) => {
            Ok(source_stamp(path, &metadata)?
                .map(|stamp| PackageStamp(vec![(String::new(), stamp)])))
        }
    }
}

fn list_entries(
    root: &Path,
    current: &Path,
    depth: usize,
    entries: &mut Vec<(String, EntryStamp)>,
) -> Result<bool, RuntimeError> {
    for entry in read_dir_sorted(current)? {
        let metadata = fs::symlink_metadata(&entry.path).map_err(|source| {
            RuntimeError::io(format!("reading {}", entry.path.display()), source)
        })?;
        let Some(stamp) = entry_stamp(&metadata) else {
            return Ok(false);
        };
        let relative = entry.path.strip_prefix(root).unwrap_or(&entry.path);
        entries.push((relative.to_string_lossy().into_owned(), stamp));
        if metadata.is_dir() && depth > 1 && !list_entries(root, &entry.path, depth - 1, entries)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn stamp_entries(
    root: &Path,
    current: &Path,
    entries: &mut Vec<(String, EntryStamp)>,
) -> Result<bool, RuntimeError> {
    for entry in read_dir_sorted(current)? {
        // Signature bytes are outside the package digest but part of the
        // identity a cached binding was allowed to use.
        if ignored_package_entry(&entry.name) {
            continue;
        }
        let metadata = fs::symlink_metadata(&entry.path).map_err(|source| {
            RuntimeError::io(format!("reading {}", entry.path.display()), source)
        })?;
        if metadata.is_dir() {
            if entry.name == "tools" {
                let relative = entry.path.strip_prefix(root).unwrap_or(&entry.path);
                let Some(stamp) = entry_stamp(&metadata) else {
                    return Ok(false);
                };
                entries.push((relative.to_string_lossy().into_owned(), stamp));
            }
            if !stamp_entries(root, &entry.path, entries)? {
                return Ok(false);
            }
            continue;
        }
        let Some(stamp) = source_stamp(&entry.path, &metadata)? else {
            return Ok(false);
        };
        let relative = entry.path.strip_prefix(root).unwrap_or(&entry.path);
        entries.push((relative.to_string_lossy().into_owned(), stamp));
    }
    Ok(true)
}

fn source_stamp(path: &Path, metadata: &fs::Metadata) -> Result<Option<EntryStamp>, RuntimeError> {
    use sha2::{Digest, Sha256};
    let Some(mut stamp) = entry_stamp(metadata).filter(|_| metadata.is_file()) else {
        return Ok(None);
    };
    let bytes = fs::read(path)
        .map_err(|source| RuntimeError::io(format!("reading {}", path.display()), source))?;
    stamp.content = Some(Sha256::digest(&bytes).into());
    Ok(Some(stamp))
}

#[cfg(unix)]
fn entry_stamp(metadata: &fs::Metadata) -> Option<EntryStamp> {
    use std::os::unix::fs::MetadataExt as _;
    Some(EntryStamp {
        link: metadata.file_type().is_symlink(),
        len: metadata.len(),
        device: metadata.dev(),
        inode: metadata.ino(),
        written: (metadata.mtime(), metadata.mtime_nsec()),
        changed: (metadata.ctime(), metadata.ctime_nsec()),
        content: None,
    })
}

#[cfg(not(unix))]
fn entry_stamp(_: &fs::Metadata) -> Option<EntryStamp> {
    None
}

/// The packages this process loaded, by the directory each was loaded from,
/// each with the stamp its bytes had: one load for each directory, replaced
/// when its bytes change.
struct Loads(
    std::sync::Mutex<std::collections::HashMap<PathBuf, (PackageStamp, LoadedSkillPackage)>>,
);

fn loads() -> &'static Loads {
    static LOADS: std::sync::OnceLock<Loads> = std::sync::OnceLock::new();
    LOADS.get_or_init(|| Loads(std::sync::Mutex::default()))
}

impl Loads {
    fn kept(&self, directory: &Path, stamp: &PackageStamp) -> Option<LoadedSkillPackage> {
        let kept = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        kept.get(directory)
            .filter(|(was, _)| was == stamp)
            .map(|(_, loaded)| loaded.clone())
    }

    /// Only the actual load can attest to the stamp it was read under.
    /// A newer load may have the same files but a different signature.
    fn stamp_of(&self, original: &LoadedSkillPackage) -> Option<PackageStamp> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&original.directory)
            .filter(|(_, loaded)| {
                Arc::ptr_eq(&loaded.package, &original.package)
                    && loaded.signature_document() == original.signature_document()
            })
            .map(|(stamp, _)| stamp.clone())
    }

    fn keep(&self, directory: &Path, stamp: PackageStamp, loaded: &LoadedSkillPackage) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(directory.to_path_buf(), (stamp, loaded.clone()));
    }
}

/// The stamp `loaded`'s bytes were read under, when this process read them
/// from its directory and still keeps them.
pub(crate) fn loaded_stamp(loaded: &LoadedSkillPackage) -> Option<PackageStamp> {
    loads().stamp_of(loaded)
}

/// Every file of the package at `directory`'s root, as a load reads it: its
/// signature and the directories a package never holds left out.
pub(crate) fn package_source(directory: &Path) -> Result<SkillPackageSource, RuntimeError> {
    let package_root = resolve_owning_package_root(directory)?;
    let mut source = SkillPackageSource::default();
    collect_package_source(&package_root, &package_root, &mut source)?;
    Ok(source)
}

/// A step that gives a core tool an input it doesn't take, by name: what
/// `doctor` reports before anything runs, and what the step's own call
/// refuses when it runs, in a test or a run alike.
pub(crate) fn refuse_inputs_no_tool_takes(
    package: &runx_parser::ValidatedSkillPackage,
) -> Result<(), RuntimeError> {
    for manifest in package.profiles.values() {
        for method in manifest.methods.values() {
            for step in &method.workflow.steps {
                let runx_parser::StepKind::Tool(runx_parser::ToolTarget::Named(tool)) = &step.kind
                else {
                    continue;
                };
                let Some(takes) = crate::tools::native::input_names(tool) else {
                    continue;
                };
                if let Some(input) = step
                    .inputs
                    .keys()
                    .find(|input| !takes.contains(&input.as_str()))
                {
                    return Err(RuntimeError::Failed(Box::new(
                        crate::Failure::new(tool.clone(), format!("it takes no input {input}"))
                            .next(format!("give it only its inputs: {}", takes.join(", ")))
                            .within(&format!("{}/{}", method.name, step.id)),
                    )));
                }
            }
        }
    }
    Ok(())
}

/// A package's validation, counted by its source's identity. A load keeps
/// what it validated while the package's bytes stand ([`Loads`]), so the
/// same package is validated again only once they change.
fn validated_package(
    source: SkillPackageSource,
) -> Result<runx_parser::ValidatedSkillPackage, runx_parser::SkillPackageError> {
    crate::work_counts::package_verified(source_identity(&source));
    validate_skill_package(source)
}

/// A package source's identity: the digest of every path and its bytes, and
/// every link, so any changed byte is another source.
pub(crate) fn source_identity(source: &SkillPackageSource) -> [u8; 32] {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    for (path, bytes) in &source.files {
        hasher.update((path.len() as u64).to_le_bytes());
        hasher.update(path.as_bytes());
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    for link in &source.symlinks {
        hasher.update((link.len() as u64).to_le_bytes());
        hasher.update(link.as_bytes());
    }
    hasher.finalize().into()
}

/// A connector's tool package as it ships: every regular file below `dir`,
/// keyed by its package-relative POSIX path and read within a skill
/// package's bounds. A link is refused, so the tool that runs is exactly the
/// bytes its digest names.
pub(crate) fn read_tool_package(dir: &Path) -> Result<BTreeMap<String, Vec<u8>>, RuntimeError> {
    let metadata = fs::symlink_metadata(dir)
        .map_err(|source| RuntimeError::io(format!("reading {}", dir.display()), source))?;
    if !metadata.is_dir() {
        return Err(runx_parser::SkillPackageError::invalid(
            dir.to_string_lossy(),
            "a connector tool package is a directory, never a link",
        )
        .into());
    }
    let mut source = SkillPackageSource::default();
    collect_package_source(dir, dir, &mut source)?;
    if let Some(link) = source.symlinks.first() {
        return Err(runx_parser::SkillPackageError::invalid(
            link.clone(),
            "a connector tool package holds no links",
        )
        .into());
    }
    Ok(source.files)
}

/// Discover executable skill-package roots in a workspace.
///
/// A repository may carry a root `SKILL.md` as its native operator manual while
/// also owning a `skills/` directory of packages. That manual is exportable agent context, not
/// a package boundary around the entire repository. A standalone root remains a
/// package, as does an explicit root `run.yaml` package in a workspace of skills.
pub(crate) fn discover_workspace_skill_package_dirs(
    root: &Path,
) -> Result<Vec<PathBuf>, RuntimeError> {
    discover_workspace_skill_packages(root).map(|(packages, _)| packages)
}

/// The skill packages the workspace at `root` holds, and every directory
/// finding them listed: what says, without reading a package, that one came
/// or went.
pub(crate) fn discover_workspace_skill_packages(
    root: &Path,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>), RuntimeError> {
    let skills_root = root.join("skills");
    let mut directories = Vec::new();
    let mut listed = Vec::new();
    collect_skill_package_roots(&skills_root, &mut directories, &mut listed)?;
    if root.join("SKILL.md").is_file()
        && (!skills_root.is_dir() || root.join(runx_parser::PROFILE_FILE).is_file())
    {
        directories.push(root.to_path_buf());
    }
    directories.sort();
    directories.dedup();
    Ok((directories, listed))
}

fn collect_skill_package_roots(
    directory: &Path,
    packages: &mut Vec<PathBuf>,
    listed: &mut Vec<PathBuf>,
) -> Result<(), RuntimeError> {
    listed.push(directory.to_path_buf());
    let entries = read_dir_sorted(directory)?;
    if entries
        .iter()
        .any(|entry| entry.is_file && entry.name == "SKILL.md")
    {
        packages.push(directory.to_path_buf());
        if entries.iter().any(|entry| {
            entry.is_file && entry.name == crate::registry::package_bundle::PACKAGE_BUNDLE_FILE
        }) {
            // A published bundle explicitly owns its nested packages. Source
            // trees can instead contain separately authored workflow-stage manuals
            // that list/doctor must still discover with their own metadata.
            crate::registry::package_bundle::package_bundle_root(directory).map_err(|message| {
                RuntimeError::failed(directory.display().to_string(), message)
            })?;
            return Ok(());
        }
    }
    for entry in entries {
        if entry.is_dir
            && !matches!(
                entry.name.as_str(),
                ".git" | ".runx" | "node_modules" | "target" | "fixtures"
            )
        {
            collect_skill_package_roots(&entry.path, packages, listed)?;
        }
    }
    Ok(())
}

pub(crate) fn resolve_skill_package_directory(path: &Path) -> Result<PathBuf, RuntimeError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|source| RuntimeError::io(format!("reading {}", path.display()), source))?;
    // A package named through a link is the package the link names: its
    // bytes are that directory's own, read from where they are, as a link
    // anywhere above it is followed. A link inside a package is still
    // refused, since the package's bytes are what its digest names.
    if metadata.file_type().is_symlink() {
        let target = fs::canonicalize(path).map_err(|source| {
            RuntimeError::io(format!("following the link {}", path.display()), source)
        })?;
        return resolve_skill_package_directory(&target);
    }
    if metadata.is_dir() {
        return Ok(path.to_path_buf());
    }
    if metadata.is_file()
        && matches!(
            path.file_name().and_then(|name| name.to_str()),
            Some("SKILL.md" | runx_parser::PROFILE_FILE)
        )
    {
        return path.parent().map(Path::to_path_buf).ok_or_else(|| {
            runx_parser::SkillPackageError::invalid(
                path.to_string_lossy(),
                "skill package document has no package directory",
            )
            .into()
        });
    }
    Err(runx_parser::SkillPackageError::invalid(
        path.to_string_lossy(),
        "skill package reference must be a directory, SKILL.md, or run.yaml",
    )
    .into())
}

fn resolve_owning_package_root(directory: &Path) -> Result<PathBuf, RuntimeError> {
    if let Some(package_root) = find_owning_package_root(directory)
        && (package_root == directory || directory.join(runx_parser::PROFILE_FILE).is_file())
    {
        return Ok(package_root);
    }
    if !directory.join(runx_parser::PROFILE_FILE).is_file() {
        return Err(runx_parser::SkillPackageError::invalid(
            directory.to_string_lossy(),
            "skill package directory must contain SKILL.md or an owned run.yaml profile",
        )
        .into());
    }
    Err(runx_parser::SkillPackageError::invalid(
        directory.to_string_lossy(),
        "execution profile has no owning SKILL.md ancestor",
    )
    .into())
}

pub(crate) fn find_owning_package_root(directory: &Path) -> Option<PathBuf> {
    directory
        .ancestors()
        .find(|ancestor| ancestor.join("SKILL.md").is_file())
        .map(Path::to_path_buf)
}

fn selected_profile_path(
    package_root: &Path,
    directory: &Path,
) -> Result<Option<String>, RuntimeError> {
    if !directory.join(runx_parser::PROFILE_FILE).is_file() {
        return Ok(None);
    }
    let relative = directory.strip_prefix(package_root).map_err(|_| {
        runx_parser::SkillPackageError::invalid(
            directory.to_string_lossy(),
            "execution profile is outside its owning package",
        )
    })?;
    if relative.as_os_str().is_empty() {
        return Ok(Some(runx_parser::PROFILE_FILE.to_owned()));
    }
    Ok(Some(format!(
        "{}/{}",
        relative_path(relative)?,
        runx_parser::PROFILE_FILE
    )))
}

/// Every file below `current`, as many and as large as the package holds:
/// what's never a package's (`ignored_package_entry`) is passed over.
fn collect_package_source(
    root: &Path,
    current: &Path,
    source: &mut SkillPackageSource,
) -> Result<(), RuntimeError> {
    for entry in read_dir_sorted(current)? {
        // A package's signature is the registry's envelope over its files,
        // never one of them: bind verifies it apart (D30).
        if ignored_package_entry(&entry.name)
            || (current == root && entry.name == crate::registry::SIGNATURE_FILE)
        {
            continue;
        }
        collect_package_entry(root, entry, source)?;
    }
    Ok(())
}

fn collect_package_entry(
    root: &Path,
    entry: DirectoryEntry,
    source: &mut SkillPackageSource,
) -> Result<(), RuntimeError> {
    let relative = entry.path.strip_prefix(root).map_err(|_| {
        runx_parser::SkillPackageError::invalid(
            entry.path.to_string_lossy(),
            "package entry escaped its root",
        )
    })?;
    let relative = relative_path(relative)?;
    let metadata = fs::symlink_metadata(&entry.path)
        .map_err(|source| RuntimeError::io(format!("reading {}", entry.path.display()), source))?;
    if metadata.file_type().is_symlink() {
        source.symlinks.insert(relative);
        return Ok(());
    }
    if metadata.is_dir() {
        return collect_package_source(root, &entry.path, source);
    }
    if !metadata.is_file() {
        return Err(runx_parser::SkillPackageError::invalid(
            relative,
            "skill packages may contain only regular files and directories",
        )
        .into());
    }
    let contents = fs::read(&entry.path).map_err(|source| {
        RuntimeError::io(
            format!("reading package file {}", entry.path.display()),
            source,
        )
    })?;
    source.files.insert(relative, contents);
    Ok(())
}

fn relative_path(path: &Path) -> Result<String, RuntimeError> {
    let mut segments = Vec::new();
    for component in path.components() {
        let std::path::Component::Normal(segment) = component else {
            return Err(runx_parser::SkillPackageError::invalid(
                path.to_string_lossy(),
                "package entry has a non-normal relative path",
            )
            .into());
        };
        let segment = segment.to_str().ok_or_else(|| {
            runx_parser::SkillPackageError::invalid(
                path.to_string_lossy(),
                "package paths must be valid UTF-8",
            )
        })?;
        segments.push(segment);
    }
    Ok(segments.join("/"))
}

pub(crate) fn ignored_package_entry(name: &str) -> bool {
    matches!(
        name,
        ".git" | ".runx" | "node_modules" | "target" | "__pycache__"
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use std::fs;

    use super::discover_workspace_skill_package_dirs;

    const MANUAL: &str = "---\nname: demo\ndescription: Demo skill.\n---\n\n# Demo\n";

    /// A package is read once while its bytes stand, and again once they
    /// change: a file written in place reads as changed even with its size
    /// and modification time put back.
    #[test]
    fn a_package_written_in_place_loads_its_new_bytes_whatever_its_size_and_mtime_say() {
        let temp = tempfile::tempdir().expect("temporary workspace");
        let root = temp.path();
        let manual = root.join("SKILL.md");
        fs::write(&manual, MANUAL).expect("manual");
        let first = super::load_validated_skill_package(root).expect("the package loads");
        assert!(first.package.manual_markdown.contains("Demo skill."));
        let again = super::load_validated_skill_package(root).expect("the package loads again");
        assert_eq!(again.package.manual_markdown, first.package.manual_markdown);
        let written = fs::metadata(&manual)
            .and_then(|metadata| metadata.modified())
            .expect("its modification time");
        fs::write(&manual, MANUAL.replace("Demo skill.", "Demo skirt.")).expect("rewritten");
        fs::File::options()
            .write(true)
            .open(&manual)
            .and_then(|file| file.set_modified(written))
            .expect("its modification time put back");
        let changed = super::load_validated_skill_package(root).expect("the package loads");
        assert!(
            changed.package.manual_markdown.contains("Demo skirt."),
            "{}",
            changed.package.manual_markdown
        );
    }

    /// A step that gives a core tool an input it doesn't take is named, with
    /// the input and what the tool takes, before anything runs.
    #[test]
    fn a_step_giving_a_core_tool_an_input_it_takes_not_is_refused() {
        let temp = tempfile::tempdir().expect("temporary workspace");
        let root = temp.path();
        fs::write(root.join("SKILL.md"), MANUAL).expect("manual");
        fs::write(
            root.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  admit:\n    steps:\n      - id: admit\n        tool: artifact.admit\n        inputs: {path: notes.md, path_scope: skill, media_type: text/markdown}\n",
        )
        .expect("profile");
        let loaded = super::load_validated_skill_package(root).expect("the package loads");
        let refused = super::refuse_inputs_no_tool_takes(&loaded.package)
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(
            refused.starts_with("it takes no input path_scope (artifact.admit, at admit/admit). Next: give it only its inputs: "),
            "{refused}"
        );
    }

    #[test]
    fn skill_discovery_does_not_wrap_root_manual_around_repository() {
        let temp = tempfile::tempdir().expect("temporary workspace");
        let root = temp.path();
        let child = root.join("skills/demo");
        fs::create_dir_all(&child).expect("skill directory");
        fs::write(root.join("SKILL.md"), MANUAL).expect("root manual");
        fs::write(child.join("SKILL.md"), MANUAL).expect("child manual");

        let discovered = discover_workspace_skill_package_dirs(root).expect("skill discovery");

        assert_eq!(discovered, vec![child]);
    }

    #[test]
    fn standalone_root_manual_remains_a_skill_package() {
        let temp = tempfile::tempdir().expect("temporary workspace");
        let root = temp.path();
        fs::write(root.join("SKILL.md"), MANUAL).expect("root manual");

        let discovered = discover_workspace_skill_package_dirs(root).expect("skill discovery");

        assert_eq!(discovered, vec![root.to_path_buf()]);
    }

    #[test]
    fn skill_discovery_excludes_nested_test_fixture_packages() {
        let temp = tempfile::tempdir().expect("temporary workspace");
        let root = temp.path();
        let public = root.join("skills/prior-art");
        let fixture = public.join("fixtures/workspace/skills/moltbook");
        fs::create_dir_all(&fixture).expect("fixture skill directory");
        fs::write(public.join("SKILL.md"), MANUAL).expect("public manual");
        fs::write(fixture.join("SKILL.md"), MANUAL).expect("fixture manual");

        let discovered = discover_workspace_skill_package_dirs(root).expect("skill discovery");

        assert_eq!(discovered, vec![public]);
    }

    #[test]
    fn installed_package_dependencies_are_not_independent_workspace_skills() {
        let temp = tempfile::tempdir().expect("temporary workspace");
        let root = temp.path();
        let parent = root.join("skills/runx/receipt-audit/sha-parent");
        let nested = parent.join("dependencies/1");
        let independent = root.join("skills/runx/receipt-query/sha-child");
        fs::create_dir_all(&nested).expect("dependency directory");
        fs::create_dir_all(&independent).expect("independent package");
        for path in [&parent, &nested, &independent] {
            fs::write(path.join("SKILL.md"), MANUAL).expect("package manual");
        }
        let descriptor = crate::registry::package_bundle::encode_package_bundle(
            std::collections::BTreeSet::from([
                crate::registry::package_bundle::PackageBundleDependency {
                    from: ".".to_owned(),
                    reference: "../receipt-query".to_owned(),
                    path: "dependencies/1".to_owned(),
                },
            ]),
            std::collections::BTreeSet::new(),
        )
        .expect("valid published bundle descriptor");
        fs::write(
            parent.join(crate::registry::package_bundle::PACKAGE_BUNDLE_FILE),
            descriptor,
        )
        .expect("published bundle descriptor");
        assert_eq!(
            discover_workspace_skill_package_dirs(root).expect("discovery"),
            vec![parent, independent]
        );
    }

    fn write(path: &std::path::Path, contents: &str) {
        fs::create_dir_all(path.parent().expect("a directory")).expect("directory");
        fs::write(path, contents).expect("file");
    }

    const DIGEST_METHOD: &str = "    steps:\n      - id: digest\n        tool: data.digest\n        inputs:\n          value: hi\n          encoding: utf8_text\n";

    /// A workspace whose `skills/caller` runs a stage of its own by relative
    /// path, and `registry:acme/echo@1.0.0`, installed and signed.
    fn bound_workspace(
        caller_name: &str,
    ) -> (
        tempfile::TempDir,
        std::collections::BTreeMap<String, String>,
    ) {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let caller = root.join("skills/caller");
        write(
            &caller.join("SKILL.md"),
            &format!("---\nname: {caller_name}\ndescription: Calls.\n---\n# Caller\n"),
        );
        write(
            &caller.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  main:\n    steps:\n      - id: stage\n        skill: ./stage#run\n      - id: echo\n        skill: registry:acme/echo@1.0.0#say\n",
        );
        write(
            &caller.join("stage/SKILL.md"),
            "---\nname: stage\ndescription: A stage.\n---\n# Stage\n",
        );
        write(
            &caller.join("stage/run.yaml"),
            &format!("minimum_runx: 0.12.0\nmethods:\n  run:\n{DIGEST_METHOD}"),
        );
        let echo = root.join(".runx/added-skills/acme/echo/1.0.0");
        write(
            &echo.join("SKILL.md"),
            "---\nname: echo\ndescription: Echoes.\n---\n# Echo\n",
        );
        write(
            &echo.join("run.yaml"),
            &format!("version: \"1.0.0\"\nminimum_runx: 0.12.0\nmethods:\n  say:\n{DIGEST_METHOD}"),
        );
        crate::registry::signature::testing::sign(
            &echo,
            runx_contracts::RegistrySubjectKind::Skill,
            "acme/echo",
            "1.0.0",
        )
        .expect("signed");
        let mut env = crate::registry::signature::testing::trusting("acme").expect("keys");
        env.insert(
            crate::paths::RUNX_CWD_ENV.to_owned(),
            root.display().to_string(),
        );
        env.insert(
            crate::paths::RUNX_HOME_ENV.to_owned(),
            root.join("home").display().to_string(),
        );
        (temp, env)
    }

    /// Binding sets who each package is by how it was reached: the root by
    /// what it carries, code it carries by relative path as the root, and a
    /// registry child by its own verified signature (D30).
    #[test]
    fn binding_sets_each_packages_identity_by_how_it_was_reached() {
        let (temp, env) = bound_workspace("caller");
        let caller = temp.path().join("skills/caller");
        let loaded = super::load_validated_skill_package(&caller).expect("caller loads");
        let binding = super::verify_loaded_execution_binding(loaded, "main", &env, None, None)
            .expect("the closure binds");
        let identity = |path: &std::path::Path| {
            binding
                .packages
                .identity(&fs::canonicalize(path).expect("canonical"))
                .cloned()
        };
        let caller_identity = crate::identity::PackageIdentity::Project {
            name: "caller".to_owned(),
        };
        assert_eq!(identity(&caller), Some(caller_identity.clone()));
        assert_eq!(identity(&caller.join("stage")), Some(caller_identity));
        let echo = identity(&temp.path().join(".runx/added-skills/acme/echo/1.0.0"));
        assert!(
            matches!(&echo, Some(crate::identity::PackageIdentity::Signed(signed)) if signed.name == "acme/echo" && signed.version == "1.0.0"),
            "{echo:?}"
        );

        // A child copy altered after it was signed never binds.
        write(
            &temp
                .path()
                .join(".runx/added-skills/acme/echo/1.0.0/references/added.md"),
            "added\n",
        );
        let loaded = super::load_validated_skill_package(&caller).expect("caller loads");
        assert!(super::verify_loaded_execution_binding(loaded, "main", &env, None, None).is_err());
    }

    /// Two different directories never bind as one `project:<name>` in a run:
    /// here the root and the person's own copy of a registry ref.
    #[test]
    fn two_directories_never_bind_as_one_project_name() {
        let (temp, env) = bound_workspace("echo");
        let own = temp.path().join("skills/acme/echo");
        write(
            &own.join("SKILL.md"),
            "---\nname: echo\ndescription: The person's own copy.\n---\n# Echo\n",
        );
        write(
            &own.join("run.yaml"),
            &format!("minimum_runx: 0.12.0\nmethods:\n  say:\n{DIGEST_METHOD}"),
        );
        let loaded = super::load_validated_skill_package(&temp.path().join("skills/caller"))
            .expect("caller loads");
        let error = super::verify_loaded_execution_binding(loaded, "main", &env, None, None)
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(
            error.contains("two directories bind as project:echo"),
            "{error}"
        );
    }

    /// Code a package incorporates writes its streams under its carrier, at
    /// `<carrier>/<name>/...`, so two directories it carries under one name
    /// would share them: a binding refuses them, and one directory reached
    /// twice binds.
    #[test]
    fn a_package_never_carries_two_directories_under_one_name() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("skills/carrier");
        write(
            &root.join("SKILL.md"),
            "---\nname: carrier\ndescription: Carries two githubs.\n---\n# Carrier\n",
        );
        for stage in ["one/github", "two/github"] {
            write(
                &root.join(stage).join("SKILL.md"),
                "---\nname: github\ndescription: A stage named github.\n---\n# Github\n",
            );
            write(
                &root.join(stage).join("run.yaml"),
                &format!("minimum_runx: 0.12.0\nmethods:\n  say:\n{DIGEST_METHOD}"),
            );
        }
        let carrier = |second: &str| {
            format!(
                "minimum_runx: 0.12.0\nmethods:\n  main:\n    steps:\n      - id: first\n        skill: ./one/github#say\n      - id: second\n        skill: {second}#say\n"
            )
        };
        let env = std::collections::BTreeMap::from([(
            crate::paths::RUNX_HOME_ENV.to_owned(),
            temp.path().join("home").display().to_string(),
        )]);
        let bind = || {
            let loaded = super::load_validated_skill_package(&root).expect("carrier loads");
            super::verify_loaded_execution_binding(loaded, "main", &env, None, None)
                .err()
                .map(|error| error.to_string())
        };
        write(&root.join("run.yaml"), &carrier("./one/github"));
        assert_eq!(bind(), None, "one directory reached twice binds");
        write(&root.join("run.yaml"), &carrier("./two/github"));
        let error = bind().unwrap_or_default();
        assert!(
            error.contains("carries two directories named github"),
            "{error}"
        );
    }
}
