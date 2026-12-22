// Module rationale: skill resolution centralizes explicit, bundled, installed, and verified registry packages.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use runx_contracts::PaidSkillListing;
use runx_contracts::sha256_prefixed;

use super::{RegistryTarget, ResolveError, resolve_registry_target};
use crate::registry::{
    InstallCandidate, InstallError, InstallLocalSkillOptions, UnreadVersion, parse_registry_ref,
    split_skill_id,
};
use crate::skill_package::{Fixtures, RegistryReferenceScope, unheld_registry_refs_in_scope};

#[derive(Clone, Copy)]
pub struct SkillResolverOptions<'a> {
    pub env: &'a BTreeMap<String, String>,
    /// The registry `--registry` names, if one does.
    pub registry: Option<&'a str>,
    pub expected_digest: Option<&'a str>,
    pub absent_pins: AbsentPins,
    pub holder: Holder,
}

/// Where a registry package the resolver fetches is kept.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Holder {
    /// Added to the project, as a skill arrives when it is first run.
    Project,
    /// Read into a cache in the runx home and added to nothing: inspecting is
    /// not using (N6). A registry skill it names stays unfetched, for the
    /// inspection to report.
    Cache,
}

/// What a nested registry pin the registry does not hold means. A run cannot
/// proceed without it. An inspection reports it unresolved, so a caller that
/// supplies registry records, as the hosted registry closure does, can supply
/// it and inspect again.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AbsentPins {
    Fail,
    Report,
}

/// Why a registry skill did not resolve: the registry holds no such version,
/// or finding or installing the one it holds failed.
enum RegistryResolveError {
    NotHeld(String),
    Failed(String),
}

impl From<String> for RegistryResolveError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<ResolveError> for RegistryResolveError {
    fn from(error: ResolveError) -> Self {
        Self::Failed(error.into_message())
    }
}

impl From<RegistryResolveError> for String {
    fn from(error: RegistryResolveError) -> Self {
        match error {
            RegistryResolveError::NotHeld(message) | RegistryResolveError::Failed(message) => {
                message
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SkillRefKind {
    ExplicitPath,
    WorkspaceLocal,
    Installed,
    Bundled,
    Registry,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RegistryTrustState {
    Trusted,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedSkillRef {
    pub kind: SkillRefKind,
    pub skill_id: Option<String>,
    pub version: Option<String>,
    pub digest: Option<String>,
    pub profile_digest: Option<String>,
    /// The execution package digest the invocation pins, when it pins one.
    pub package_digest: Option<String>,
    pub registry_source: Option<String>,
    pub registry_source_digest: Option<String>,
    pub trust_state: Option<RegistryTrustState>,
    pub trust_tier: Option<String>,
    pub registry_key_id: Option<String>,
    /// The exact registry selection a host must admit, if any.
    pub signed: Option<crate::registry::SignedPackage>,
    pub paid_listing: Option<PaidSkillListing>,
    pub hosted_registry_url: Option<String>,
    pub runnable_path: PathBuf,
    /// The newest published version, when this runx does not read it and
    /// resolved an older one in its place.
    pub newest_unread: Option<UnreadVersion>,
}

/// A workflow nests skills at most this deep; deeper is a cycle, not a workflow.
const MAX_NESTED_FETCH_DEPTH: usize = 16;

/// The package `skill_ref` names, with every registry skill it names
/// fetched into the project.
///
/// # Errors
///
/// Returns why the ref, or a registry skill its package names, did not
/// resolve.
pub fn resolve_skill_ref_details(
    skill_ref: &Path,
    cwd: &Path,
    options: SkillResolverOptions<'_>,
) -> Result<ResolvedSkillRef, String> {
    find_skill_ref(skill_ref, cwd, options)?.ok_or_else(|| unresolved(skill_ref, cwd, options.env))
}

/// Inspect only a method already present. A view never downloads,
/// materializes or installs the package or any of its dependencies.
///
/// # Errors
///
/// Returns why the reference or the selected declaration is unavailable.
pub fn available_skill_method(
    reference: &str,
    method: &str,
    cwd: &Path,
    env: &BTreeMap<String, String>,
) -> Result<runx_parser::SkillMethodDefinition, String> {
    let paths = crate::RunxPaths::resolve(env, cwd);
    let parsed = parse_registry_ref(reference);
    let absent = || format!("no local declaration for {reference}#{method}");
    let explicit_bundle = crate::registry::is_bundled_reference(reference);
    let local = if explicit_bundle {
        None
    } else {
        resolve_workspace_skill(
            Path::new(reference),
            &parsed.skill_id,
            cwd,
            &command_options(env),
        )?
    };
    let loaded = if let Some(local) = local {
        crate::load_validated_skill_package(&local.runnable_path).map_err(|e| e.to_string())?
    } else if runx_parser::registry_ref(reference).is_none()
        && let Some(skill) = crate::registry::bundled::available_bundle(reference)?
    {
        return skill
            .validated_package()
            .map_err(|e| e.to_string())?
            .manifest_at(runx_parser::PROFILE_FILE)
            .and_then(|m| m.methods.get(method))
            .cloned()
            .ok_or_else(absent);
    } else {
        let directory = installed_reference(reference, &paths)?.ok_or_else(absent)?;
        let loaded = crate::load_validated_skill_package(&directory).map_err(|e| e.to_string())?;
        verified_installation(reference, &loaded, &paths, env)?;
        loaded
    };
    loaded
        .manifest()
        .and_then(|m| m.methods.get(method))
        .cloned()
        .ok_or_else(absent)
}

/// Verify the declared selector against the bytes that supplied the
/// method. The selected version also determines its installation.
fn verified_installation(
    reference: &str,
    loaded: &crate::LoadedSkillPackage,
    paths: &crate::RunxPaths,
    env: &BTreeMap<String, String>,
) -> Result<ResolvedSkillRef, String> {
    let signed = crate::identity::registry_copy_identity(reference, loaded, env)?;
    // The project can itself be a link. Resolve only that root, never
    // a replaced publisher, skill or version beneath the installation.
    let physical = paths.project().canonicalize().map_err(|e| e.to_string())?;
    let added = physical.join(
        paths
            .added_skills()
            .strip_prefix(paths.project())
            .map_err(|e| e.to_string())?,
    );
    let directory = crate::registry::safe_skill_package_parts(
        &signed.name,
        &signed.name,
        Some(&signed.version),
    )
    .iter()
    .fold(added, |root, part| root.join(part));
    if directory != loaded.directory {
        return Err(format!("{reference} is not the verified installed package"));
    }
    let mut entry = local_resolved(SkillRefKind::Installed, directory);
    entry.package_digest = Some(loaded.package.package_digest.clone());
    entry.skill_id = Some(signed.name.clone());
    entry.version = Some(signed.version.clone());
    entry.registry_key_id = Some(signed.key_id.clone());
    entry.signed = Some(signed);
    Ok(entry)
}

/// Both publisher/name and registry:publisher/name can select the
/// installed copy, after respecting workspace and bundled precedence.
fn installed_reference(
    reference: &str,
    paths: &crate::RunxPaths,
) -> Result<Option<PathBuf>, String> {
    let qualified;
    let reference = if runx_parser::registry_ref(reference).is_some() {
        reference
    } else if !crate::registry::is_bundled_reference(reference)
        && is_explicit_registry_ref(reference, &parse_registry_ref(reference).skill_id)
    {
        qualified = format!("registry:{reference}");
        &qualified
    } else {
        return Ok(None);
    };
    crate::execution::workflow::installed_registry_skill(reference, paths)
        .map_err(|e| e.to_string())
}

/// Resolve the package and hydrate only the method that will run.
///
/// # Errors
/// A package or a dependency in the selected method's closure could not resolve.
pub fn resolve_skill_method_details(
    skill_ref: &Path,
    method: Option<&str>,
    cwd: &Path,
    options: SkillResolverOptions<'_>,
) -> Result<ResolvedSkillRef, String> {
    find_skill_ref_in_scope(skill_ref, cwd, options, RegistryReferenceScope::Run(method))?
        .ok_or_else(|| unresolved(skill_ref, cwd, options.env))
}

/// The selected entry and any existing run that supplied its input types.
/// Preparation continues through that same run log.
pub struct SkillSubmission {
    pub resolved: ResolvedSkillRef,
    pub recorded: Option<runx_parser::SkillMethodDefinition>,
    pub(crate) log: Option<crate::RunLog>,
}

/// Resolve a command that may repeat an explicit submission. A completed
/// local run uses the recorded declaration for its input types and never
/// hydrates dependencies. The execution path still validates the request
/// against the original inputs, pins, context, method and authority.
///
/// # Errors
///
/// Returns why the submission or the package it names could not be verified.
pub fn resolve_skill_submission(
    skill_ref: &Path,
    method: Option<&str>,
    run_id: Option<&str>,
    workspace: &crate::WorkspaceEnv,
    options: SkillResolverOptions<'_>,
) -> Result<SkillSubmission, String> {
    if let Some(id) = run_id
        && let Some(submission) =
            recorded_submission(skill_ref, method, id, workspace, options, false)?
    {
        return Ok(submission);
    }
    let resolved = resolve_skill_method_details(skill_ref, method, workspace.cwd(), options)?;
    Ok(SkillSubmission {
        resolved,
        recorded: None,
        log: None,
    })
}

/// Read a control submission's admitted declaration before resolving
/// dependencies for a fresh launch.
///
/// # Errors
/// Returns why the submission or method could not be verified.
pub fn resolve_project_submission(
    workspace: &crate::WorkspaceEnv,
    skill_ref: &Path,
    method: &str,
    run_id: &str,
) -> Result<(ResolvedSkillRef, runx_parser::SkillMethodDefinition), String> {
    if let Some(submission) = recorded_submission(
        skill_ref,
        Some(method),
        run_id,
        workspace,
        command_options(workspace.env()),
        true,
    )? {
        return Ok((
            submission.resolved,
            submission
                .recorded
                .ok_or("a manual has no control method")?,
        ));
    }
    let entry = resolve_project_method(skill_ref, method, workspace.cwd(), workspace.env())?;
    let definition = crate::input_contract::read_method(&entry.runnable_path, method)?;
    Ok((entry, definition))
}

fn recorded_submission(
    skill_ref: &Path,
    method: Option<&str>,
    id: &str,
    workspace: &crate::WorkspaceEnv,
    options: SkillResolverOptions<'_>,
    control: bool,
) -> Result<Option<SkillSubmission>, String> {
    let cwd = workspace.cwd();
    let paths = workspace.paths();
    // Look up both open and completed IDs before dependency acquisition.
    if !paths
        .project()
        .join(crate::kernel::store::KERNEL_STORE_FILE)
        .is_file()
    {
        return Ok(None);
    }
    let log = crate::skill_front::run_log(paths, id).map_err(|e| e.to_string())?;
    let (Some(started), sealed) = log.start_and_seal().map_err(|error| error.to_string())? else {
        return Ok(None);
    };
    if method.is_some_and(|asked| asked != started.method) {
        return Err("a repeated submission must retain its original method".into());
    }
    let raw = skill_ref.to_string_lossy();
    let parsed = parse_registry_ref(&raw);
    // An explicit directory (including one since removed) wins before
    // searching a same-named, possibly ambiguous workspace installation.
    let recorded = |path: &Path| {
        crate::skill_front::continuation_directory(paths, path, &started, sealed).ok()
    };
    let registry = runx_parser::registry_ref(&raw).is_some();
    let reserved = !registry && crate::registry::is_bundled_reference(&parsed.skill_id);
    let literal = if reserved {
        None
    } else {
        [
            workspace.typed_path(skill_ref),
            paths.in_workspace(skill_ref),
        ]
        .into_iter()
        .find_map(|path| recorded(&path))
    };
    let local = if literal.is_none() && !reserved {
        resolve_workspace_skill(skill_ref, &parsed.skill_id, cwd, &options)?
    } else {
        None
    };
    let canonical = || -> Result<String, String> {
        if raw.ends_with('@') {
            return Err("a registry version cannot be empty".into());
        }
        if is_explicit_registry_ref(&raw, &parsed.skill_id) {
            return Ok(raw.to_string());
        }
        if !is_bare_skill_ref(skill_ref) || reserved {
            return Err("submission does not name the admitted skill".into());
        }
        // Resolve a root alias read-only, without selecting a new version.
        let subject = super::resolve_root_name(
            &parsed.skill_id,
            parsed.version.as_deref(),
            options.registry,
            options.env,
        )
        .map_err(ResolveError::into_message)?
        .ok_or("no registry root for this name")?;
        Ok(match &parsed.version {
            Some(version) => format!("registry:{subject}@{version}"),
            None => format!("registry:{subject}"),
        })
    };
    let manual = local.is_none()
        && literal.is_none()
        && method.is_none()
        && started.bundled.as_deref() == Some(crate::skill_front::plain::AGENT)
        && started.method == crate::skill_front::plain::METHOD;
    let local = if manual
        && !registry
        && let Some(bundle) = crate::registry::bundled::available_bundle(&parsed.skill_id)?
        && bundle
            .validated_package()
            .map_err(|e| e.to_string())?
            .profiles
            .is_empty()
    {
        // Reuse the manual as guidance without installing its dependencies.
        let bundle =
            crate::registry::bundled::available_bundle(&raw)?.ok_or("missing bundled manual")?;
        let original = bundle.validated_package().map_err(|e| e.to_string())?;
        let dir = paths
            .bundled_skills()
            .join(&original.skill.name)
            .join(bundle.version());
        crate::skill_package::check_submitted_source(&dir, &original.package_digest)
            .map_err(|e| e.to_string())?;
        check_digest(options.expected_digest, &original)?;
        let mut entry = local_resolved(SkillRefKind::Bundled, dir);
        entry.skill_id = Some(bundle.skill_id.clone());
        entry.version = Some(bundle.version().to_owned());
        Some(entry)
    } else if manual
        && !reserved
        && (registry || crate::registry::bundled::available_bundle(&parsed.skill_id)?.is_none())
    {
        let requested = parse_registry_ref(&canonical()?);
        let record = log
            .load()
            .map_err(|e| e.to_string())?
            .ok_or("missing recorded turn")?;
        let data = &record
            .context
            .current
            .first()
            .ok_or("missing recorded guidance")?
            .data;
        let value = |field: &str| {
            data.get(field)
                .and_then(|v| v.as_str())
                .ok_or("no recorded registry identity for this manual")
        };
        let name = value("skill_id")?;
        let version = value("version")?;
        if value("source")? != "runx-registry"
            || requested.skill_id != name
            || requested.version.as_deref().is_some_and(|v| v != version)
        {
            return Err("the registry manual differs from the recorded turn".into());
        }
        let content = value("content_digest")?;
        if options
            .expected_digest
            .is_some_and(|pin| !crate::registry::install::digest_matches(pin, content))
        {
            return Err("the registry digest differs from the admitted manual".into());
        }
        // Select the version that provided guidance, even if other versions
        // are installed now. The command cannot redirect the stored path.
        let reference = format!("registry:{name}@{version}");
        let directory = installed_reference(&reference, paths)?.ok_or("missing registry manual")?;
        let loaded = crate::load_validated_skill_package(&directory).map_err(|e| e.to_string())?;
        let mut entry = verified_installation(&reference, &loaded, paths, options.env)?;
        if entry
            .signed
            .as_ref()
            .is_none_or(|signed| signed.content_digest != content)
        {
            return Err("the installed manual differs from the recorded package".into());
        }
        // A manual provides guidance. Its digest is not the agent's pin.
        entry.package_digest = None;
        Some(entry)
    } else {
        local
    };
    let mut resolved = if let Some(path) = literal {
        local_resolved(SkillRefKind::ExplicitPath, path)
    } else if let Some(mut entry) = local {
        if let Some(directory) = recorded(&entry.runnable_path) {
            entry.runnable_path = directory;
        } else if method.is_none()
            && (options.expected_digest.is_none()
                || entry.kind == SkillRefKind::Bundled
                || entry.signed.is_some())
            && started.bundled.as_deref() == Some(crate::skill_front::plain::AGENT)
            && started.method == crate::skill_front::plain::METHOD
        {
            // Read the manual as data. Its guidance and original caller
            // inputs are checked by the runtime against the agent's turn.
            let manual = crate::load_validated_skill_package(&entry.runnable_path)
                .map_err(|e| e.to_string())?;
            if manual.manifest().is_some() {
                return Err("the submitted skill is no longer a manual".into());
            }
            return Ok(Some(SkillSubmission {
                resolved: entry,
                recorded: None,
                log: Some(log),
            }));
        } else {
            return Err("submission names a different installation".into());
        }
        entry
    } else if let Some(bundle) = started.bundled.as_deref()
        && runx_parser::registry_ref(&raw).is_none()
        && (parsed.skill_id == bundle
            || bundle.strip_prefix("runx/") == Some(parsed.skill_id.as_str()))
    {
        let directory = recorded(&paths.installed(&started.skill_path))
            .ok_or("missing recorded bundled installation")?;
        if crate::registry::bundled_name(&directory, paths).as_deref() != Some(bundle)
            || parsed
                .version
                .as_deref()
                .is_some_and(|v| directory.file_name() != Some(std::ffi::OsStr::new(v)))
        {
            return Err("the requested bundle does not match the original installation".into());
        }
        let mut entry = local_resolved(SkillRefKind::Bundled, directory);
        entry.skill_id = Some(bundle.to_owned());
        entry.version = entry
            .runnable_path
            .file_name()
            .and_then(|s| s.to_str())
            .map(str::to_owned);
        entry
    } else if reserved {
        return Err("submission names a different bundled skill".into());
    } else if started.bundled.is_none() {
        let loaded =
            crate::skill_package::kept::declaration(paths, &started).map_err(|e| e.to_string())?;
        if !is_explicit_registry_ref(&raw, &parsed.skill_id)
            && !crate::identity::carries_skill_signature(&loaded)
        {
            return Err("submission does not name the admitted skill".into());
        }
        let mut entry = verified_installation(&canonical()?, &loaded, paths, options.env)?;
        entry.runnable_path =
            recorded(&entry.runnable_path).ok_or("submission names a different installation")?;
        entry
    } else {
        return Err("submission does not name the admitted skill".into());
    };
    crate::skill_package::check_submitted_source(&resolved.runnable_path, &started.package_digest)
        .map_err(|error| error.to_string())?;
    let loaded = if control {
        crate::skill_front::submitted_package(paths, &started, None)
            .map_err(|error| error.to_string())?
    } else {
        crate::skill_package::kept::declaration(paths, &started)
            .map_err(|error| error.to_string())?
    };
    if options.expected_digest.is_some() {
        if resolved.kind != SkillRefKind::Bundled && resolved.signed.is_none() {
            return Err("a local submission cannot establish a registry digest".into());
        }
        check_digest(options.expected_digest, &loaded.package)?;
    }
    let declaration = loaded
        .manifest()
        .and_then(|manifest| manifest.methods.get(&started.method))
        .ok_or("missing recorded method")?;
    resolved.package_digest = Some(started.package_digest);
    Ok(Some(SkillSubmission {
        resolved,
        recorded: Some(declaration.clone()),
        log: Some(log),
    }))
}

fn check_digest(
    expected: Option<&str>,
    package: &runx_parser::ValidatedSkillPackage,
) -> Result<(), String> {
    if let Some(expected) = expected
        && !crate::registry::install::digest_matches(
            expected,
            &crate::registry::signature::files_content_digest(&package.source.files)?,
        )
    {
        return Err("the registry digest differs from the admitted package".into());
    }
    Ok(())
}

/// The package `skill_ref` names, as [`resolve_skill_ref_details`] resolves
/// it, or None where it is a bare name nothing goes by: no skill the
/// workspace holds, none runx bundles, and no root name of the registry's.
/// A caller whose reader isn't at a terminal says so in its own words.
///
/// # Errors
///
/// Returns why the ref, or a registry skill its package names, did not
/// resolve, other than that.
pub fn find_skill_ref(
    skill_ref: &Path,
    cwd: &Path,
    options: SkillResolverOptions<'_>,
) -> Result<Option<ResolvedSkillRef>, String> {
    find_skill_ref_in_scope(
        skill_ref,
        cwd,
        options,
        RegistryReferenceScope::Package(Fixtures::Walked),
    )
}

pub(crate) fn find_load_skill_ref(
    skill_ref: &Path,
    method: Option<&str>,
    cwd: &Path,
    options: SkillResolverOptions<'_>,
) -> Result<Option<ResolvedSkillRef>, String> {
    find_skill_ref_in_scope(
        skill_ref,
        cwd,
        options,
        RegistryReferenceScope::Load(method),
    )
}

fn find_skill_ref_in_scope(
    skill_ref: &Path,
    cwd: &Path,
    options: SkillResolverOptions<'_>,
    scope: RegistryReferenceScope<'_>,
) -> Result<Option<ResolvedSkillRef>, String> {
    let Some(resolved) = resolve_skill_ref(skill_ref, cwd, options, false)? else {
        return Ok(None);
    };
    fetch_unheld_registry_refs(&resolved.runnable_path, cwd, options, scope)?;
    Ok(Some(resolved))
}

/// Resolve a workspace command's callable package. A versioned registry
/// reference already installed in the workspace uses those verified bytes.
/// Each registry skill its methods name that the project doesn't hold is
/// fetched before its run, as a top-level ref is; its tests' fixtures are
/// no run's. A package that is runx's own names, through its whole closure,
/// what the binary carries, which is worked out once a process.
pub fn resolve_skill_path(
    skill_ref: &Path,
    cwd: &Path,
    env: &BTreeMap<String, String>,
) -> Result<PathBuf, String> {
    resolve_project_skill_path(
        skill_ref,
        cwd,
        env,
        RegistryReferenceScope::Package(Fixtures::Passed),
    )
    .map(|entry| entry.runnable_path)
}

/// Resolve a workspace invocation using the installed pin and the method's
/// dependencies.
///
/// # Errors
/// A package or a dependency in the selected method's closure could not resolve.
pub fn resolve_project_method(
    skill_ref: &Path,
    method: &str,
    cwd: &Path,
    env: &BTreeMap<String, String>,
) -> Result<ResolvedSkillRef, String> {
    resolve_project_skill_path(
        skill_ref,
        cwd,
        env,
        RegistryReferenceScope::Run(Some(method)),
    )
}

fn resolve_project_skill_path(
    skill_ref: &Path,
    cwd: &Path,
    env: &BTreeMap<String, String>,
    scope: RegistryReferenceScope<'_>,
) -> Result<ResolvedSkillRef, String> {
    let options = command_options(env);
    let entry = resolve_skill_ref(skill_ref, cwd, options, true)?
        .ok_or_else(|| unresolved(skill_ref, cwd, options.env))?;
    let path = &entry.runnable_path;
    if !names_no_registry_skill(path, env)? {
        fetch_unheld_registry_refs(path, cwd, options, scope)?;
    }
    Ok(entry)
}

/// Whether the package at `path` is runx's own and its closure names no
/// registry skill: a bundled skill reaches only what the binary carries at
/// every depth (D30), so what it names is the binary's to say, once.
fn names_no_registry_skill(path: &Path, env: &BTreeMap<String, String>) -> Result<bool, String> {
    use std::sync::{LazyLock, Mutex, PoisonError};
    static NAMES_NONE: LazyLock<Mutex<std::collections::HashMap<PathBuf, bool>>> =
        LazyLock::new(Mutex::default);
    let Some(own) = std::fs::canonicalize(path)
        .ok()
        .and_then(|directory| crate::skill_package::own_package(&directory))
    else {
        return Ok(false);
    };
    if let Some(none) = NAMES_NONE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&own.directory)
    {
        return Ok(*none);
    }
    let none = crate::skill_package::closure_registry_refs(&own, env)
        .map_err(|error| error.to_string())?
        .is_empty();
    NAMES_NONE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(own.directory.clone(), none);
    Ok(none)
}

const fn command_options(env: &BTreeMap<String, String>) -> SkillResolverOptions<'_> {
    SkillResolverOptions {
        env,
        registry: None,
        expected_digest: None,
        absent_pins: AbsentPins::Fail,
        holder: Holder::Project,
    }
}

/// Hydrate the selected closure, repeating the walk when a newly installed
/// package names further dependencies. A missing pin is either refused or
/// left for the inspection to report, according to `absent_pins`.
fn fetch_unheld_registry_refs(
    skill_path: &Path,
    cwd: &Path,
    options: SkillResolverOptions<'_>,
    scope: RegistryReferenceScope<'_>,
) -> Result<(), String> {
    if options.holder == Holder::Cache {
        return Ok(());
    }
    let mut absent = BTreeSet::new();
    for _ in 0..=MAX_NESTED_FETCH_DEPTH {
        let unheld = unheld_registry_refs_in_scope(skill_path, options.env, scope)
            .map_err(|error| error.to_string())?
            .into_iter()
            .filter(|reference| !absent.contains(reference))
            .collect::<Vec<_>>();
        if unheld.is_empty() {
            return Ok(());
        }
        for reference in unheld {
            let parsed =
                parse_registry_ref(runx_parser::registry_ref(&reference).unwrap_or(&reference));
            // A package binds an exact closure, so it names the canonical id;
            // a root name may move and is never one.
            split_skill_id(&parsed.skill_id).map_err(|_| {
                format!(
                    "fetching {reference}: a package names a registry skill as '<publisher>/<name>'"
                )
            })?;
            match resolve_registry_skill(
                &parsed.skill_id,
                parsed.version.as_deref(),
                cwd,
                SkillResolverOptions {
                    expected_digest: None,
                    ..options
                },
            ) {
                Ok(_) => {}
                Err(RegistryResolveError::NotHeld(_))
                    if options.absent_pins == AbsentPins::Report =>
                {
                    absent.insert(reference);
                }
                Err(error) => {
                    return Err(format!("fetching {reference}: {}", String::from(error)));
                }
            }
        }
    }
    Err(format!(
        "{} names registry skills more than {MAX_NESTED_FETCH_DEPTH} levels deep",
        skill_path.display()
    ))
}

fn resolve_skill_ref(
    skill_ref: &Path,
    cwd: &Path,
    options: SkillResolverOptions<'_>,
    use_installed: bool,
) -> Result<Option<ResolvedSkillRef>, String> {
    let raw_ref = skill_ref.to_string_lossy();
    let parsed = parse_registry_ref(&raw_ref);
    // `runx/<name>` names the skill this runx bundles and nothing else: no
    // workspace copy shadows it, and a published one says `registry:` (D30).
    if runx_parser::registry_ref(&raw_ref).is_none()
        && crate::registry::is_bundled_reference(&parsed.skill_id)
    {
        return resolve_bundled_skill(&parsed.skill_id, parsed.version.as_deref(), cwd, &options)?
            .map(Some)
            .ok_or_else(|| {
                format!(
                    "{raw_ref} names a skill runx {} bundles, and it bundles none by that name; a published skill is run as registry:<publisher>/<name>@<version>",
                    crate::RUNX_VERSION
                )
            });
    }
    // The user's own copy takes precedence over what runx adds, whatever
    // version the ref names (core-shape §6.5).
    if let Some(resolved) = resolve_workspace_skill(skill_ref, &parsed.skill_id, cwd, &options)? {
        return Ok(Some(resolved));
    }
    let registry = runx_parser::registry_ref(&raw_ref).is_some();
    if raw_ref.ends_with('@') {
        return Err("a registry version cannot be empty".into());
    }
    if registry && split_skill_id(&parsed.skill_id).is_err() {
        return Err(format!(
            "Registry ref '{raw_ref}' names no publisher. A registry ref is '<publisher>/<name>'; run a root name as `runx skill {}`.",
            parsed.skill_id
        ));
    }
    if !registry && is_bare_skill_ref(skill_ref) {
        return resolve_bare_skill_ref(&raw_ref, cwd, options);
    }
    if is_explicit_registry_ref(&raw_ref, &parsed.skill_id) {
        if !registry
            && let Some(resolved) =
                resolve_bundled_skill(&parsed.skill_id, parsed.version.as_deref(), cwd, &options)?
        {
            return Ok(Some(resolved));
        }
        if use_installed
            && options.expected_digest.is_none()
            && parsed.version.is_some()
            && let Some(directory) =
                installed_reference(&raw_ref, &crate::RunxPaths::resolve(options.env, cwd))?
        {
            let loaded =
                crate::load_validated_skill_package(&directory).map_err(|e| e.to_string())?;
            return verified_installation(
                &raw_ref,
                &loaded,
                &crate::RunxPaths::resolve(options.env, cwd),
                options.env,
            )
            .map(Some);
        }
        return resolve_registry_skill(&parsed.skill_id, parsed.version.as_deref(), cwd, options)
            .map(Some)
            .map_err(String::from);
    }

    Ok(Some(local_resolved(
        SkillRefKind::ExplicitPath,
        skill_ref.to_path_buf(),
    )))
}

fn resolve_bare_skill_ref(
    raw_ref: &str,
    cwd: &Path,
    options: SkillResolverOptions<'_>,
) -> Result<Option<ResolvedSkillRef>, String> {
    let parsed = parse_registry_ref(raw_ref);
    if let Some(resolved) =
        resolve_bundled_skill(&parsed.skill_id, parsed.version.as_deref(), cwd, &options)?
    {
        return Ok(Some(resolved));
    }
    // Then the registry, which a bare name reaches only as a root name.
    let Some(skill_id) = super::resolve_root_name(
        &parsed.skill_id,
        parsed.version.as_deref(),
        options.registry,
        options.env,
    )
    .map_err(ResolveError::into_message)?
    else {
        return Ok(None);
    };
    resolve_registry_skill(&skill_id, parsed.version.as_deref(), cwd, options)
        .map(Some)
        .map_err(String::from)
}

/// A skill `reference` a model named that nothing goes by, as a turn's model
/// is told it: it can't run a command, and searches by what a skill does.
pub fn unfound(reference: &str) -> String {
    format!(
        "no skill is named {reference}: not this workspace's, runx's, or a root name of the registry's. skill_search finds a skill by what it does."
    )
}

/// A bare `skill_ref` nothing goes by, as a person at a terminal is told it:
/// where it was looked for, and the commands that find or run one.
fn unresolved(skill_ref: &Path, cwd: &Path, env: &BTreeMap<String, String>) -> String {
    let mut tried = vec![cwd.join("skills").join(skill_ref)];
    let held = crate::RunxPaths::resolve(env, cwd)
        .workspace()
        .join("skills")
        .join(skill_ref);
    if !tried.contains(&held) {
        tried.push(held);
    }
    let tried = tried
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "could not resolve skill ref '{shown}'; tried {tried} and the registry's root names. Search with `runx registry search {shown}` or run a registry ref directly with `runx skill <publisher>/<name>@<version>`.",
        shown = skill_ref.display(),
    )
}

fn resolve_bundled_skill(
    skill_id: &str,
    version: Option<&str>,
    cwd: &Path,
    options: &SkillResolverOptions<'_>,
) -> Result<Option<ResolvedSkillRef>, String> {
    let paths = crate::RunxPaths::resolve(options.env, cwd);
    let reference = version.map_or_else(
        || skill_id.to_owned(),
        |version| format!("{skill_id}@{version}"),
    );
    let Some(installed) =
        crate::registry::materialize_bundled_skill(&reference, &paths, options.expected_digest)?
    else {
        return Ok(None);
    };
    let runnable_path = installed
        .destination
        .parent()
        .ok_or_else(|| {
            format!(
                "bundled skill has invalid destination {}",
                installed.destination.display()
            )
        })?
        .to_path_buf();
    let mut resolved = local_resolved(SkillRefKind::Bundled, runnable_path);
    resolved.skill_id = installed.skill_id;
    resolved.version = installed.version;
    resolved.digest = Some(installed.digest);
    resolved.profile_digest = installed.profile_digest;
    Ok(Some(resolved))
}

/// The skill `name` names among those the user writes, `skills/<name>/` or
/// `skills/<publisher>/<name>/` in the skill roots.
fn resolve_workspace_skill(
    skill_ref: &Path,
    name: &str,
    cwd: &Path,
    options: &SkillResolverOptions<'_>,
) -> Result<Option<ResolvedSkillRef>, String> {
    let paths = crate::RunxPaths::resolve(options.env, cwd);
    let local_path = paths.existing_input(skill_ref);
    if local_path.exists() {
        return Ok(Some(local_resolved(SkillRefKind::ExplicitPath, local_path)));
    }
    let Some(candidate) = crate::resolve_local_skill_reference(
        &paths,
        Path::new(name),
        &paths.skill_roots(options.env),
    )
    .map_err(|error| error.to_string())?
    else {
        return Ok(None);
    };
    let kind = if candidate.starts_with(cwd.join("skills")) {
        SkillRefKind::WorkspaceLocal
    } else {
        SkillRefKind::Installed
    };
    Ok(Some(local_resolved(kind, candidate)))
}

// Function rationale: registry materialization is kept atomic around trust, cache, and digest checks.
fn resolve_registry_skill(
    skill_id: &str,
    version: Option<&str>,
    cwd: &Path,
    options: SkillResolverOptions<'_>,
) -> Result<ResolvedSkillRef, RegistryResolveError> {
    let env = options.env;
    let requested = version.map_or_else(
        || skill_id.to_owned(),
        |version| format!("{skill_id}@{version}"),
    );
    let target = resolve_registry_target(options.registry, env)?;
    let source_description = target.description();
    let hosted_registry_url = Some(target.registry_url.clone());
    let source_digest = registry_source_digest(&target);
    // A fetched skill is added to the project's added skills, once per
    // version, like any other; one read for inspection, to the home's cache.
    let paths = crate::RunxPaths::resolve(env, cwd);
    let (destination_root, connectors_root) = match options.holder {
        Holder::Project => (paths.added_skills(), paths.added_connectors()),
        Holder::Cache => {
            let cache = paths.inspection_cache();
            (cache.join("skills"), cache.join("connectors"))
        }
    };
    let install_options = InstallLocalSkillOptions {
        destination_root,
        connectors_root,
        expected_digest: options.expected_digest.map(ToOwned::to_owned),
        registry_keys: crate::registry::registry_keys(env, &paths).map_err(ResolveError::from)?,
        tier_statements: crate::registry::tiers::tier_cache(&paths),
    };
    let super::Installed {
        package: (candidate, acquisition),
        installed: (identity, install),
        newest_unread,
    } = super::install_skill_ref(skill_id, version, target, env, cwd, |candidate| {
        let mut candidate = candidate.clone();
        canonicalize_candidate_ref(&mut candidate);
        // A registry ref runs only what its registry signed, before anything
        // is written.
        let identity = registry_identity(&candidate)
            .map_err(|_| InstallError::UnsignedManifest(candidate.package.clone()))?;
        Ok((
            identity,
            crate::registry::install_local_skill(&candidate, &install_options)?,
        ))
    })?
    .ok_or_else(|| {
        RegistryResolveError::NotHeld(format!(
            "registry skill not found: {requested} in {source_description}"
        ))
    })?;
    let paid_listing = acquisition
        .as_ref()
        .and_then(|acquired| acquired.paid_listing.clone());
    let runnable_path = install
        .destination
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| {
            format!(
                "registry install returned invalid path {}",
                install.destination.display()
            )
        })?;
    Ok(ResolvedSkillRef {
        kind: SkillRefKind::Registry,
        skill_id: identity.skill_id,
        version: identity.version,
        digest: Some(install.digest),
        profile_digest: install.profile_digest,
        // The registry's bundle digest covers the published bundle's files;
        // the execution package digest covers the validated package a run
        // loads and is bound separately by `runx skill --package-digest`.
        package_digest: None,
        registry_source: Some(source_description),
        registry_source_digest: Some(source_digest),
        trust_state: Some(RegistryTrustState::Trusted),
        trust_tier: install.trust_tier.map(|tier| tier.as_str().to_owned()),
        signed: candidate
            .signed_manifest
            .as_ref()
            .map(|manifest| crate::registry::SignedPackage {
                name: manifest.subject.name.clone(),
                kind: runx_contracts::RegistrySubjectKind::Skill,
                version: manifest.version.clone(),
                content_digest: manifest.content_digest.clone(),
                key_id: manifest.signer.key_id.clone(),
            }),
        registry_key_id: candidate
            .signed_manifest
            .as_ref()
            .map(|manifest| manifest.signer.key_id.clone()),
        paid_listing,
        hosted_registry_url,
        runnable_path,
        newest_unread,
    })
}

fn registry_identity(candidate: &InstallCandidate) -> Result<RegistryIdentity, String> {
    let manifest = candidate.signed_manifest.as_ref().ok_or_else(|| {
        format!(
            "registry signed manifest is required for {}",
            candidate.package
        )
    })?;
    Ok(RegistryIdentity {
        skill_id: candidate
            .skill_id
            .clone()
            .or_else(|| Some(manifest.subject.name.clone())),
        version: candidate
            .version
            .clone()
            .or_else(|| Some(manifest.version.clone())),
    })
}

/// The skill and version a registry candidate's signed manifest names.
#[derive(Clone, Debug, Eq, PartialEq)]
struct RegistryIdentity {
    skill_id: Option<String>,
    version: Option<String>,
}

fn canonicalize_candidate_ref(candidate: &mut InstallCandidate) {
    if let (Some(skill_id), Some(version)) = (&candidate.skill_id, &candidate.version) {
        candidate.package = format!("{skill_id}@{version}");
    }
}

fn registry_source_digest(target: &RegistryTarget) -> String {
    let source = target.source_uri();
    sha256_prefixed(source.as_bytes())
        .trim_start_matches("sha256:")
        .chars()
        .take(16)
        .collect()
}

fn is_bare_skill_ref(skill_ref: &Path) -> bool {
    skill_ref.components().count() == 1
}

fn is_explicit_registry_ref(raw_ref: &str, skill_id: &str) -> bool {
    runx_parser::registry_ref(raw_ref).is_some() || split_skill_id(skill_id).is_ok()
}

fn local_resolved(kind: SkillRefKind, runnable_path: PathBuf) -> ResolvedSkillRef {
    ResolvedSkillRef {
        kind,
        skill_id: None,
        version: None,
        digest: None,
        profile_digest: None,
        package_digest: None,
        registry_source: None,
        registry_source_digest: None,
        trust_state: None,
        trust_tier: None,
        registry_key_id: None,
        signed: None,
        paid_listing: None,
        hosted_registry_url: None,
        runnable_path,
        newest_unread: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_view_can_read_bundled_and_local_methods_without_installing() -> Result<(), String> {
        let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
        let cwd = temp.path();
        let mut env = BTreeMap::new();
        crate::paths::isolate(&mut env, cwd);
        let paths = crate::RunxPaths::resolve(&env, cwd);
        let memory =
            crate::registry::bundled::available_bundle("runx/memory")?.ok_or("missing memory")?;
        let package = memory.validated_package().map_err(|e| e.to_string())?;
        let digest = crate::registry::signature::files_content_digest(&package.source.files)?;
        check_digest(Some(&digest), &package)?;
        assert!(check_digest(Some(&package.package_digest), &package).is_err());
        crate::registry::materialize_bundled_skill("runx/memory", &paths, Some(&digest))?
            .ok_or("no memory")?;
        available_skill_method("runx/agent", "converse", cwd, &env)?;
        let bare = available_skill_method("agent", "converse", cwd, &env)?;
        assert_eq!(bare.answers, Some(runx_parser::Answers::Messages));
        assert!(available_skill_method("agent@99.0.0", "converse", cwd, &env).is_err());
        assert!(
            available_skill_method("registry:missing/example@0.1.0", "run", cwd, &env).is_err()
        );
        assert!(!paths.added_skills().exists());
        let own = cwd.join("skills/acme/talk");
        std::fs::create_dir_all(&own).map_err(|e| e.to_string())?;
        std::fs::write(
            own.join("SKILL.md"),
            "---\nname: talk\ndescription: Local.\n---\nLocal.\n",
        )
        .map_err(|e| e.to_string())?;
        std::fs::write(own.join("run.yaml"),"minimum_runx: 0.12.0\nmethods:\n  run:\n    steps:\n      - id: value\n        tool: data.digest\n        inputs: {value: hello}\n").map_err(|e|e.to_string())?;
        available_skill_method("registry:acme/talk@0.1.0", "run", cwd, &env)?;
        assert!(!paths.added_skills().exists());
        let installed =
            crate::registry::safe_skill_package_parts("acme/talk@0.1.0", "acme/talk", None)
                .iter()
                .fold(paths.added_skills(), |dir, part| dir.join(part));
        std::fs::create_dir_all(installed.parent().ok_or("no parent")?)
            .map_err(|e| e.to_string())?;
        std::fs::rename(own, &installed).map_err(|e| e.to_string())?;
        use crate::registry::signature::testing::{sign, trusting};
        use runx_contracts::RegistrySubjectKind::Skill;
        env.extend(trusting("acme")?);
        for wrong in [
            None,
            Some(("acme/other", "0.1.0")),
            Some(("acme/talk", "0.2.0")),
        ] {
            if let Some((name, version)) = wrong {
                sign(&installed, Skill, name, version)?;
            }
            for reference in ["acme/talk@0.1.0", "registry:acme/talk@0.1.0"] {
                assert!(available_skill_method(reference, "run", cwd, &env).is_err());
                assert!(resolve_project_method(Path::new(reference), "run", cwd, &env).is_err());
            }
        }
        sign(&installed, Skill, "acme/talk", "0.1.0")?;
        available_skill_method("acme/talk@0.1.0", "run", cwd, &env)?;
        available_skill_method("registry:acme/talk@0.1.0", "run", cwd, &env)?;
        assert!(available_skill_method("acme/talk@0.1.1", "run", cwd, &env).is_err());
        for reference in ["acme/talk@0.1.0", "registry:acme/talk@0.1.0"] {
            let resolved = super::resolve_skill_ref(
                std::path::Path::new(reference),
                cwd,
                super::command_options(&env),
                true,
            )?
            .ok_or("missing installation")?;
            assert_eq!(
                resolved
                    .runnable_path
                    .canonicalize()
                    .map_err(|e| e.to_string())?,
                installed.canonicalize().map_err(|e| e.to_string())?
            );
        }
        let reserved =
            crate::registry::safe_skill_package_parts("runx/talk@0.1.0", "runx/talk", None)
                .iter()
                .fold(paths.added_skills(), |dir, part| dir.join(part));
        std::fs::create_dir_all(reserved.parent().ok_or("no parent")?)
            .map_err(|e| e.to_string())?;
        std::fs::rename(installed, &reserved).map_err(|e| e.to_string())?;
        assert!(available_skill_method("registry:runx/talk@0.1.0", "run", cwd, &env).is_err());
        // An operator key cannot speak for the reserved publisher.
        sign(&reserved, Skill, "runx/talk", "0.1.0")?;
        assert!(available_skill_method("registry:runx/talk@0.1.0", "run", cwd, &env).is_err());
        assert!(available_skill_method("runx/talk@0.1.0", "run", cwd, &env).is_err());
        Ok(())
    }

    #[test]
    fn a_versioned_bundle_name_wins_over_an_existing_workspace_path() -> Result<(), String> {
        let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
        let cwd = temp.path();
        let mut env = BTreeMap::new();
        crate::paths::isolate(&mut env, cwd);
        let paths = crate::RunxPaths::resolve(&env, cwd);
        let name = &crate::registry::bundled_skills()?[0].skill_id;
        let first = crate::registry::materialize_bundled_skill(name, &paths, None)?
            .ok_or("no bundled skill")?;
        let reference = format!("{name}@{}", first.version.ok_or("no version")?);
        std::fs::create_dir_all(cwd.join(&reference)).map_err(|e| e.to_string())?;
        let bound = resolve_skill_ref(Path::new(&reference), cwd, command_options(&env), false)?
            .ok_or("unresolved bundle")?;
        assert_eq!(bound.kind, SkillRefKind::Bundled);
        assert_eq!(
            bound.runnable_path,
            first.destination.parent().ok_or("no parent")?
        );
        Ok(())
    }

    #[test]
    fn explicit_registry_ref_requires_publisher_and_name() {
        assert!(is_explicit_registry_ref("acme/echo", "acme/echo"));
        assert!(is_explicit_registry_ref("registry:acme/echo", "acme/echo"));
        assert!(!is_explicit_registry_ref("./echo", "./echo"));
        assert!(!is_explicit_registry_ref("echo", "echo"));
    }

    /// The user's own copy answers a registry ref, whatever version it names,
    /// before any registry is asked (core-shape §6.5).
    #[test]
    fn the_users_own_copy_answers_a_registry_ref() -> Result<(), String> {
        let text = |error: std::io::Error| error.to_string();
        let workspace = tempfile::tempdir().map_err(text)?;
        let own = workspace.path().join("skills/acme/echo");
        std::fs::create_dir_all(&own).map_err(text)?;
        std::fs::write(own.join("SKILL.md"), "---\nname: echo\n---\n# Echo\n").map_err(text)?;
        let env = BTreeMap::from([(
            crate::paths::RUNX_CWD_ENV.to_owned(),
            workspace.path().display().to_string(),
        )]);
        for reference in ["acme/echo@1.0.0", "registry:acme/echo@1.0.0", "acme/echo"] {
            let resolved = resolve_skill_ref(
                Path::new(reference),
                workspace.path(),
                SkillResolverOptions {
                    env: &env,
                    registry: None,
                    expected_digest: None,
                    absent_pins: AbsentPins::Fail,
                    holder: Holder::Project,
                },
                false,
            )?
            .ok_or("the user's own copy resolves")?;
            assert!(
                resolved.runnable_path.ends_with("skills/acme/echo"),
                "{reference}: {}",
                resolved.runnable_path.display()
            );
        }
        Ok(())
    }

    #[test]
    fn unresolved_bare_skill_points_to_search_and_direct_registry_run() -> Result<(), String> {
        let env = BTreeMap::new();
        let error = match resolve_skill_ref_details(
            Path::new("missing-skill"),
            Path::new("/tmp/runx-cli-resolver-test"),
            SkillResolverOptions {
                env: &env,
                registry: None,
                expected_digest: None,
                absent_pins: AbsentPins::Fail,
                holder: Holder::Project,
            },
        ) {
            Ok(_) => return Err("missing bare skill should fail".to_owned()),
            Err(error) => error,
        };

        assert!(error.contains("runx registry search missing-skill"));
        assert!(error.contains("runx skill <publisher>/<name>@<version>"));
        // Each place it was looked for is named once.
        let tried = "/tmp/runx-cli-resolver-test/skills/missing-skill";
        assert_eq!(error.matches(tried).count(), 1, "{error}");
        // A reader that isn't at a terminal is told in its own words.
        let found = find_skill_ref(
            Path::new("missing-skill"),
            Path::new("/tmp/runx-cli-resolver-test"),
            SkillResolverOptions {
                env: &env,
                registry: None,
                expected_digest: None,
                absent_pins: AbsentPins::Fail,
                holder: Holder::Project,
            },
        )?;
        assert!(found.is_none());
        Ok(())
    }
}
