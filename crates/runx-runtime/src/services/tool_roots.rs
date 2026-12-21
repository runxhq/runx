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
        |owner| {
            owner
                .package
                .tools
                .keys()
                .any(|key| owner.package_root.join(key).starts_with(&bundled_tools))
        },
    ) {
        roots.push(bundled_tools);
    }
    if let Some(root) = skill_dir
        .parent()
        .filter(|parent| parent.file_name().and_then(|name| name.to_str()) == Some("skills"))
        .and_then(Path::parent)
    {
        let tools_root = root.join("tools");
        if tools_root.is_dir() {
            roots.push(tools_root);
        }
    }
    if roots.is_empty() {
        return None;
    }
    std::env::join_paths(roots)
        .ok()
        .map(|value| value.to_string_lossy().into_owned())
}
