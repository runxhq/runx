// Module rationale: tool inspection keeps local manifest
// resolution, provenance, and JSON projection in one read-only diagnostic
// surface.
use crate::LoadedSkillPackage;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

pub(crate) type ToolSelections = BTreeMap<String, Selection>;

/// Only paths searched before a successful match matter to this call.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Selection {
    misses: Vec<PathBuf>,
    selected: Option<Selected>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Selected {
    Package { digest: String, manifest: PathBuf },
    Workspace { digest: String, manifest: PathBuf },
}

impl Selection {
    /// The digest and manifest must agree. Different callers may have
    /// looked in different empty directories before reaching that file.
    pub(crate) fn combine(&mut self, other: &Self) -> bool {
        if self.selected != other.selected {
            return false;
        }
        for path in &other.misses {
            if !self.misses.contains(path) {
                self.misses.push(path.clone());
            }
        }
        true
    }

    pub(crate) fn files(&self) -> impl Iterator<Item = (&Path, Option<&str>)> {
        self.misses
            .iter()
            .map(|p| (p.as_path(), None))
            .chain(self.selected.iter().filter_map(|selected| match selected {
                Selected::Workspace { digest, manifest } => {
                    Some((manifest.as_path(), Some(digest.as_str())))
                }
                Selected::Package { .. } => None,
            }))
    }
}

pub(crate) fn admit_tools(
    workflow: &runx_parser::Workflow,
    loaded: &LoadedSkillPackage,
    paths: &crate::RunxPaths,
    roots: &[PathBuf],
    packages: &BTreeMap<PathBuf, std::sync::Arc<LoadedSkillPackage>>,
    kept: bool,
    caller: Option<&crate::skill_package::InheritedTools>,
) -> Result<ToolSelections, crate::RuntimeError> {
    let mut names = BTreeSet::new();
    for step in &workflow.steps {
        let allowance = match &step.kind {
            runx_parser::StepKind::Agent(agent) => Some(&agent.allowance),
            runx_parser::StepKind::Script(script) => Some(&script.allowance),
            _ => None,
        };
        if let Some(allowance) = allowance {
            names.extend(allowance.tools.iter().map(|name| name.as_str()));
        }
        names.extend(step.named_tool());
    }
    let mut selections = ToolSelections::new();
    for name in names {
        if super::native::is_core_tool(name) {
            continue;
        }
        let Ok(relative) = named_manifest(name) else {
            continue;
        };
        let mismatch = || crate::RuntimeError::ContinuationRejected {
            reason: format!(
                "no retained tool selection for {name} under these roots; reconcile the original tool roots and effects before starting a new run"
            ),
        };
        let previous = if kept {
            Some(loaded.tool_selections.get(name).ok_or_else(mismatch)?)
        } else {
            None
        };
        let options = ToolInspectOptions {
            root: paths.installed("."),
            search_from_directory: loaded.directory.clone(),
            tool_roots: roots.to_vec(),
            tool: name.to_owned(),
            source: None,
            allow_explicit_manifest_path: false,
        };
        let mut choice = Selection {
            misses: Vec::new(),
            selected: None,
        };
        for root in resolve_tool_roots(&options) {
            let path = root.join(&relative);
            let path = paths.installed(&paths.named(&path));
            if let Some(owner) = crate::skill_package::tool_owner(packages, caller, &path) {
                if let Some((manifest, _, _)) = package_tool(owner, &path) {
                    choice.selected = Some(Selected::Package {
                        digest: owner.package.package_digest.clone(),
                        manifest: manifest.into(),
                    });
                    break;
                }
                continue;
            }
            let key = PathBuf::from(paths.named(&path));
            if let Some(prior) = previous {
                if prior.misses.contains(&key) {
                    choice.misses.push(key);
                    continue;
                }
                if matches!(&prior.selected,Some(Selected::Workspace{manifest,..}) if manifest==&key)
                {
                    choice.selected = prior.selected.clone();
                    break;
                }
                return Err(mismatch());
            }
            if let Some(digest) = LoadedSkillPackage::workspace_manifest(&path)? {
                choice.selected = Some(Selected::Workspace {
                    digest,
                    manifest: key,
                });
                break;
            }
            choice.misses.push(key);
        }
        if previous.is_some_and(|prior| prior.selected != choice.selected) {
            return Err(mismatch());
        }
        selections.insert(name.to_owned(), choice);
    }
    Ok(selections)
}

fn package_tool<'a>(
    owner: &'a LoadedSkillPackage,
    path: &Path,
) -> Option<(String, &'a runx_parser::ValidatedTool, &'a [u8])> {
    let relative = path.strip_prefix(&owner.package_root).ok()?;
    let key = relative
        .iter()
        .map(|part| part.to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    let tool = &owner.package.tools.get(&key)?.tool;
    let source = owner.package.source.files.get(&key)?;
    Some((key, tool, source))
}

use runx_contracts::tools::{
    ToolInspectOrigin, ToolInspectProvenance, ToolInspectReport, ToolInspectResult,
};

use super::error::ToolError;
use crate::path_util::display_path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolInspectOptions {
    pub root: PathBuf,
    pub tool: String,
    pub source: Option<String>,
    pub search_from_directory: PathBuf,
    pub tool_roots: Vec<PathBuf>,
    pub allow_explicit_manifest_path: bool,
}

#[derive(Clone, Debug)]
pub struct LocalToolResolution {
    pub manifest_path: PathBuf,
    pub manifest_source: String,
    pub tool: runx_parser::ValidatedTool,
}

pub fn inspect_tool_with_effects(
    options: &ToolInspectOptions,
    effects: &crate::RuntimeEffectRegistry,
) -> Result<ToolInspectReport, ToolError> {
    inspect_bound_tool(options, effects, None)
}

pub(crate) fn inspect_bound_tool(
    options: &ToolInspectOptions,
    effects: &crate::RuntimeEffectRegistry,
    owner: Option<&crate::skill_package::AdmittedPackages>,
) -> Result<ToolInspectReport, ToolError> {
    if native_source_allowed(options.source.as_deref(), &options.tool, effects)
        && let Some(report) = super::native::inspect(&options.tool, &options.root, effects)
    {
        return Ok(report);
    }
    let resolved = resolve_tool_document(options, owner)?;
    Ok(ToolInspectReport {
        tool: inspect_local_tool(&resolved.manifest_path, resolved.tool)?,
    })
}

fn native_source_allowed(
    source: Option<&str>,
    tool: &str,
    effects: &crate::RuntimeEffectRegistry,
) -> bool {
    let source = source.map(str::trim).map(str::to_ascii_lowercase);
    match source.as_deref() {
        None | Some("") | Some("all") | Some("native") => true,
        Some("runx-runtime") => super::native::is_core_tool(tool),
        Some(source) => effects
            .capability(tool)
            .is_some_and(|capability| capability.definition().source.eq_ignore_ascii_case(source)),
    }
}

pub fn resolve_local_tool(options: &ToolInspectOptions) -> Result<LocalToolResolution, ToolError> {
    resolve_tool_document(options, None)
}

/// Operator context consumes the package's already validated declarations.
/// Invoking an executable still requires normal resolution and verification.
pub(crate) fn resolve_tool_document(
    options: &ToolInspectOptions,
    owner: Option<&crate::skill_package::AdmittedPackages>,
) -> Result<LocalToolResolution, ToolError> {
    // Normalize a workspace alias before comparing roots. Resolving a
    // candidate file here could follow a replacement inside the workspace.
    let mut resolved;
    let options = if owner.is_some()
        && let Ok(root) = options.root.canonicalize()
        && root != options.root
    {
        let within = |path: &Path| {
            path.strip_prefix(&options.root)
                .map_or_else(|_| path.to_path_buf(), |tail| root.join(tail))
        };
        resolved = options.clone();
        resolved.search_from_directory = within(&options.search_from_directory);
        resolved.tool_roots = options.tool_roots.iter().map(|path| within(path)).collect();
        resolved.root = root;
        &resolved
    } else {
        options
    };
    let selection = owner
        .and_then(|p| p.at(&options.search_from_directory))
        .and_then(|package| package.tool_selections.get(&options.tool));
    let address = |path: &Path| {
        path.strip_prefix(&options.root)
            .unwrap_or(path)
            .to_path_buf()
    };
    let manifest_path = resolve_local_manifest(options, |path| {
        if let Some(package) = owner.and_then(|p| p.owner_of(path)) {
            return package_tool(package, path).is_some();
        }
        if let Some(selection) = selection {
            if selection.misses.contains(&address(path))
                || selection.misses.iter().any(|p| p == path)
            {
                return false;
            }
            if matches!(&selection.selected,Some(Selected::Workspace{manifest,..}) if *manifest==address(path) || manifest==path)
            {
                return true;
            }
        }
        path.is_file()
    })?;
    let drift = || ToolError::InvalidManifest {
        path: manifest_path.clone(),
        message: "tool manifest changed since admission".into(),
    };
    if let Some(package) = owner.and_then(|p| p.owner_of(&manifest_path))
        && let Some((manifest, tool, source)) = package_tool(package, &manifest_path)
    {
        if let Some(selection) = selection
            && !matches!(&selection.selected,Some(Selected::Package{digest,manifest:expected}) if *digest==package.package.package_digest && expected==Path::new(&manifest))
        {
            return Err(drift());
        }
        let manifest_source = std::str::from_utf8(source)
            .map_err(|error| ToolError::InvalidManifest {
                path: manifest_path.clone(),
                message: error.to_string(),
            })?
            .to_owned();
        return Ok(LocalToolResolution {
            manifest_path,
            manifest_source,
            tool: tool.clone(),
        });
    }
    let document = super::manifest::read_document(&manifest_path)?;
    if let Some(selection) = selection
        && !matches!(&selection.selected,Some(Selected::Workspace{digest,manifest}) if (*manifest==address(&manifest_path)|| *manifest==manifest_path) && *digest==runx_contracts::sha256_prefixed(document.source.as_bytes()))
    {
        return Err(drift());
    }
    Ok(LocalToolResolution {
        manifest_path,
        manifest_source: document.source,
        tool: document.tool,
    })
}

fn inspect_local_tool(
    manifest_path: &Path,
    tool: runx_parser::ValidatedTool,
) -> Result<ToolInspectResult, ToolError> {
    Ok(ToolInspectResult {
        name: tool.name,
        description: tool.description,
        execution: "process".to_owned(),
        inputs: tool.inputs,
        runtime: Some(super::projection::runtime_command(&tool.process)),
        reference_path: display_path(manifest_path),
        skill_directory: manifest_path
            .parent()
            .map(display_path)
            .unwrap_or_else(|| ".".to_owned()),
        provenance: local_provenance(),
    })
}

fn local_provenance() -> ToolInspectProvenance {
    ToolInspectProvenance {
        origin: ToolInspectOrigin::Local,
        source: None,
        source_label: None,
        namespace: None,
        external_name: None,
        qualified_id: None,
        tool_id: None,
        tags: None,
    }
}

fn resolve_local_manifest(
    options: &ToolInspectOptions,
    available: impl Fn(&Path) -> bool,
) -> Result<PathBuf, ToolError> {
    if options.allow_explicit_manifest_path
        && let Some(path) =
            explicit_manifest_path(&options.tool, &options.search_from_directory, &available)?
    {
        return Ok(path);
    }

    let relative = named_manifest(&options.tool)?;
    for root in resolve_tool_roots(options) {
        let manifest = root.join(&relative);
        if available(&manifest) {
            return Ok(manifest);
        }
    }

    Err(ToolError::NotFound(format!(
        "Tool '{}' was not found in configured tool roots.",
        options.tool
    )))
}

fn explicit_manifest_path(
    tool: &str,
    search_from_directory: &Path,
    available: &impl Fn(&Path) -> bool,
) -> Result<Option<PathBuf>, ToolError> {
    let candidate = Path::new(tool);
    if candidate.is_absolute()
        || candidate
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(ToolError::InvalidRequest(
            "Explicit tool manifest paths must be relative and must not contain '..'.".to_owned(),
        ));
    }
    let resolved = search_from_directory.join(candidate);
    if available(&resolved) {
        return Ok(Some(resolved));
    }
    let manifest = resolved.join("manifest.json");
    if available(&manifest) {
        return Ok(Some(manifest));
    }
    Ok(None)
}

pub(crate) fn named_manifest(tool: &str) -> Result<PathBuf, ToolError> {
    let segments = tool
        .split('.')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();
    if segments.len() < 2 {
        return Err(ToolError::Unqualified(format!(
            "Tool '{tool}' must include a namespace, for example fs.read."
        )));
    }
    if segments.iter().any(|s| s.contains(['/', '\\'])) {
        return Err(ToolError::InvalidRequest(
            "a named tool must not contain a path separator".into(),
        ));
    }
    Ok(segments.iter().collect::<PathBuf>().join("manifest.json"))
}

fn resolve_tool_roots(options: &ToolInspectOptions) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    // A configured relative root is relative to this workspace, even
    // when the driver or a later host has a different process directory.
    push_roots(
        &mut roots,
        options
            .tool_roots
            .iter()
            .map(|path| crate::path_util::lexical_normalize(&options.root.join(path))),
    );
    push_roots(&mut roots, [options.root.join("tools")]);
    let root = options.root.as_path();
    let mut current = options.search_from_directory.clone();
    if !current.starts_with(root) {
        return roots;
    }
    loop {
        push_roots(&mut roots, [crate::paths::tools_in(&current)]);
        if current == root {
            break;
        }
        let Some(parent) = current.parent().map(Path::to_path_buf) else {
            break;
        };
        if parent == current {
            break;
        }
        current = parent;
    }
    roots
}

fn push_roots(roots: &mut Vec<PathBuf>, candidates: impl IntoIterator<Item = PathBuf>) {
    for candidate in candidates {
        if !roots.contains(&candidate) {
            roots.push(candidate);
        }
    }
}
