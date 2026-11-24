//! What earlier exports left that runx still reads, until the skill server
//! and shim resolution go (`plans/0.12/contracts/surface.md`, build step 5):
//! a generated shim's source binding, and a skill server's tool name.

/// A generated shim's source binding. Its digest identifies the complete
/// package, independently of the source path's spelling.
#[derive(Clone, Debug, PartialEq)]
pub struct RunxExportBinding<'a> {
    pub target: &'a str,
    pub source: &'a str,
    pub package_digest: &'a str,
}

#[must_use]
pub fn parse_export_binding(contents: &str) -> Option<RunxExportBinding<'_>> {
    contents.lines().find_map(|line| {
        let value = line.strip_prefix("<!-- runx-export:")?;
        let (target, value) = value.split_once(" source=")?;
        if !matches!(target, "claude" | "codex") {
            return None;
        }
        let value = value.strip_suffix(" - generated, do not edit -->")?;
        let (source, package_digest) = value.rsplit_once(" package-digest=")?;
        if source.is_empty() || runx_contracts::Digest::new(package_digest).is_none() {
            return None;
        }
        Some(RunxExportBinding {
            target,
            source,
            package_digest,
        })
    })
}

/// The MCP tool a skill server offers for a method: the skill's name for its
/// default method, and `<skill>__<method>` for another.
#[must_use]
pub fn skill_tool_name(skill: &str, method: Option<&str>) -> String {
    match method {
        Some(method) => format!("{skill}__{method}"),
        None => skill.to_owned(),
    }
}
