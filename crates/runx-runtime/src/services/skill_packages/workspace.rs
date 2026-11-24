use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use runx_contracts::{
    Digest, JsonObject, JsonValue, ReusableEntry, SkillAuthoringContext, SkillPackageFile,
    SkillPackageMetrics,
};

use super::MAX_PACKAGE_FILES;
use super::path::{
    canonical_directory, display_relative, display_repo_path, ignored_package_entry,
    invalid_skill_change, normalize_child_path,
};
use super::snapshot::{absent_package_digest, package_metrics, package_snapshot};
use crate::filesystem::read_dir_sorted;
use crate::{RuntimeError, RunxListItem, RunxListOptions, RunxListRequestedKind};

pub(crate) fn inspect_skill_workspace(
    workspace: &Path,
    target_dir: Option<&str>,
    env: &BTreeMap<String, String>,
    effects: &crate::RuntimeEffectRegistry,
) -> Result<SkillAuthoringContext, RuntimeError> {
    let workspace = canonical_directory(workspace, "skill workspace")?;
    let target_dir = target_dir.map(normalize_child_path).transpose()?;
    let target_root = target_dir.as_ref().map(|path| workspace.join(path));
    let target_exists = target_root.as_ref().is_some_and(|path| path.is_dir());
    let (target_files, target_metrics, base_digest) =
        inspect_target(&workspace, target_root.as_deref(), target_exists)?;
    let target_inspection =
        inspect_target_package(&workspace, target_root.as_deref(), target_exists);
    let skills_root = if workspace.join("skills").is_dir() {
        "skills"
    } else {
        "."
    };
    let skills = reusable_entries(&workspace, RunxListRequestedKind::Skills, env)?;
    let core_tools = core_tool_inventory(&workspace, env, effects)?;

    Ok(SkillAuthoringContext {
        target_dir: target_dir
            .as_deref()
            .map(|path| display_relative(path).into()),
        target_exists,
        base_digest,
        target_files,
        target_metrics,
        target_inspection,
        skills_root: skills_root.into(),
        skills,
        core_tools,
    })
}

fn inspect_target_package(
    workspace: &Path,
    target_root: Option<&Path>,
    target_exists: bool,
) -> Option<JsonObject> {
    if !target_exists {
        return None;
    }
    let Some(target_root) = target_root else {
        return Some(invalid_target_inspection(
            "existing skill target has no resolved workspace path",
        ));
    };
    let env = std::collections::BTreeMap::from([(
        crate::paths::RUNX_CWD_ENV.to_owned(),
        workspace.to_string_lossy().into_owned(),
    )]);
    Some(
        match crate::inspect_skill_package(target_root, None, Some(&env))
            .map_err(|error| error.to_string())
            .and_then(|inspection| {
                serde_json::to_value(&inspection)
                    .and_then(serde_json::from_value::<JsonObject>)
                    .map_err(|error| error.to_string())
            }) {
            Ok(inspection) => inspection,
            Err(error) => invalid_target_inspection(&error),
        },
    )
}

fn invalid_target_inspection(error: &str) -> JsonObject {
    JsonObject::from([
        ("status".to_owned(), JsonValue::String("invalid".to_owned())),
        ("error".to_owned(), JsonValue::String(error.to_owned())),
    ])
}

fn inspect_target(
    workspace: &Path,
    target_root: Option<&Path>,
    target_exists: bool,
) -> Result<(Vec<SkillPackageFile>, SkillPackageMetrics, Digest), RuntimeError> {
    let target_files = if target_exists {
        let target = target_root.ok_or_else(|| {
            invalid_skill_change("existing skill target has no resolved workspace path")
        })?;
        bounded_file_inventory(workspace, target)?
    } else {
        Vec::new()
    };
    let snapshot = target_root.map(package_snapshot).transpose()?;
    let target_metrics = snapshot
        .as_ref()
        .map_or_else(SkillPackageMetrics::default, package_metrics);
    let base_digest = snapshot.map_or_else(absent_package_digest, |snapshot| snapshot.digest);
    Ok((target_files, target_metrics, base_digest))
}

fn core_tool_inventory(
    workspace: &Path,
    env: &BTreeMap<String, String>,
    effects: &crate::RuntimeEffectRegistry,
) -> Result<Vec<ReusableEntry>, RuntimeError> {
    let mut core_tools = reusable_entries(workspace, RunxListRequestedKind::Tools, env)?;
    {
        let native_tools = crate::tools::native::inventory(effects);
        let native_names = native_tools
            .iter()
            .map(|tool| tool.name.clone())
            .collect::<BTreeSet<_>>();
        core_tools.retain(|tool| !native_names.contains(&tool.name));
        core_tools.extend(native_tools);
    }
    core_tools.sort_by(|left, right| {
        left.name
            .cmp(&right.name)
            .then_with(|| left.path.cmp(&right.path))
    });
    Ok(core_tools)
}

/// The package at `target`'s files, named from `workspace` as the read
/// tools and a change name them.
fn bounded_file_inventory(
    workspace: &Path,
    target: &Path,
) -> Result<Vec<SkillPackageFile>, RuntimeError> {
    let mut output = Vec::new();
    inventory_directory(workspace, target, &mut output)?;
    if output.len() > MAX_PACKAGE_FILES {
        return Err(invalid_skill_change(format!(
            "skill package inventory exceeds {MAX_PACKAGE_FILES} files"
        )));
    }
    Ok(output)
}

fn inventory_directory(
    root: &Path,
    current: &Path,
    output: &mut Vec<SkillPackageFile>,
) -> Result<(), RuntimeError> {
    for entry in read_dir_sorted(current)? {
        if ignored_package_entry(&entry.name) {
            continue;
        }
        if entry.is_dir {
            inventory_directory(root, &entry.path, output)?;
        } else if entry.is_file {
            let metadata = fs::metadata(&entry.path).map_err(|source| {
                RuntimeError::io(format!("reading {}", entry.path.display()), source)
            })?;
            output.push(SkillPackageFile {
                path: display_repo_path(root, &entry.path).into(),
                bytes: metadata.len(),
            });
            if output.len() > MAX_PACKAGE_FILES {
                break;
            }
        }
    }
    Ok(())
}

fn reusable_entries(
    workspace: &Path,
    requested_kind: RunxListRequestedKind,
    env: &BTreeMap<String, String>,
) -> Result<Vec<ReusableEntry>, RuntimeError> {
    let report = crate::list_authoring_primitives(&RunxListOptions {
        root: workspace.to_path_buf(),
        requested_kind,
        env: env.clone(),
    })?;
    Ok(report.items.into_iter().map(reusable_entry).collect())
}

fn reusable_entry(item: RunxListItem) -> ReusableEntry {
    ReusableEntry {
        name: item.name.into(),
        kind: item.kind,
        description: item
            .description
            .and_then(runx_contracts::schema::NonEmptyString::new),
        path: item.path.into(),
        status: item.status,
        fixtures: item.fixtures,
        test_cases: item.test_cases,
    }
}
