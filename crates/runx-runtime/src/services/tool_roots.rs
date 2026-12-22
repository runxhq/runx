use std::path::Path;

pub(crate) const RUNX_TOOL_ROOTS_ENV: &str = "RUNX_TOOL_ROOTS";

pub(crate) fn inferred_tool_roots(
    skill_dir: &Path,
    packages: Option<&crate::skill_package::AdmittedPackages>,
) -> Option<String> {
    let mut roots = Vec::new();
    let bundled_tools = skill_dir.join("tools");
    if packages.and_then(|set| set.at(skill_dir)).map_or_else(
        || bundled_tools.is_dir(),
        crate::LoadedSkillPackage::has_tool_root,
    ) {
        roots.push(bundled_tools);
    }
    // Keep the original operator workspace even when a test runs in an
    // isolated working directory. A continued parent must supply exactly
    // the roots that its child inherited at admission.
    if let Some(root) = crate::LoadedSkillPackage::workspace_tools_dir(skill_dir)
        && packages
            .and_then(|set| set.at(skill_dir))
            .and_then(|package| package.workspace_tools)
            .unwrap_or_else(|| root.is_dir())
    {
        roots.push(root);
    }
    if roots.is_empty() {
        return None;
    }
    std::env::join_paths(roots)
        .ok()
        .map(|value| value.to_string_lossy().into_owned())
}
