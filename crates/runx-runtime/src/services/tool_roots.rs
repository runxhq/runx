use std::path::Path;

pub(crate) const RUNX_TOOL_ROOTS_ENV: &str = "RUNX_TOOL_ROOTS";

pub(crate) fn inferred_tool_roots(
    skill_dir: &Path,
    packages: Option<&crate::skill_package::AdmittedPackages>,
) -> Option<String> {
    let roots = roots_for(skill_dir, packages.and_then(|set| set.at(skill_dir)));
    if roots.is_empty() {
        return None;
    }
    std::env::join_paths(roots)
        .ok()
        .map(|value| value.to_string_lossy().into_owned())
}

pub(crate) fn package_tool_roots(package: &crate::LoadedSkillPackage) -> Vec<std::path::PathBuf> {
    roots_for(&package.directory, Some(package))
}

fn roots_for(
    skill_dir: &Path,
    package: Option<&crate::LoadedSkillPackage>,
) -> Vec<std::path::PathBuf> {
    let mut roots = Vec::new();
    let bundled = skill_dir.join("tools");
    if package.map_or_else(
        || bundled.is_dir(),
        crate::LoadedSkillPackage::has_tool_root,
    ) {
        roots.push(bundled);
    }
    if let Some(root) = crate::LoadedSkillPackage::workspace_tools_dir(skill_dir)
        && package
            .and_then(|p| p.workspace_tools)
            .unwrap_or_else(|| root.is_dir())
    {
        roots.push(root);
    }
    roots
}
