//! What an earlier export wrote into a host, found by the marks it left and
//! removed: each skill file it generated, and Codex's rules block. A file
//! without its mark is someone else's, and stays where it is.

use std::fs;
use std::path::Path;

use super::{ExportError, Target, display_path, io};

const CODEX_RULE_START: &str = "# >>> runx-export start (managed) >>>";
const CODEX_RULE_END: &str = "# <<< runx-export end <<<";

/// Remove each skill file under `skill_dir` an earlier export to `target`
/// generated, and its directory when nothing else is in it.
pub(super) fn remove_exported_skills(
    target: Target,
    skill_dir: &Path,
) -> Result<Vec<String>, ExportError> {
    let entries = match fs::read_dir(skill_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => return Err(io(format!("reading {}", display_path(skill_dir)))(source)),
    };
    let mut removed = Vec::new();
    for entry in entries {
        let entry = entry.map_err(io(format!("reading {}", display_path(skill_dir))))?;
        let skill = entry.path().join("SKILL.md");
        let Ok(contents) = fs::read_to_string(&skill) else {
            continue;
        };
        if !generated(&contents, target) {
            continue;
        }
        fs::remove_file(&skill).map_err(io(format!("removing {}", display_path(&skill))))?;
        let _kept_when_not_empty = fs::remove_dir(entry.path());
        removed.push(display_path(&skill));
    }
    removed.sort();
    Ok(removed)
}

/// Whether a skill file is one an export to `target` generated: it carries
/// the line every one carried, which says not to edit it.
fn generated(contents: &str, target: Target) -> bool {
    let mark = format!("<!-- runx-export:{} source=", target.as_str());
    contents
        .lines()
        .any(|line| line.starts_with(&mark) && line.ends_with(" - generated, do not edit -->"))
}

/// Remove the rules block an earlier export wrote into Codex's rules, and
/// say where, when there was one.
pub(super) fn remove_codex_rules(path: &Path) -> Result<Option<String>, ExportError> {
    let existing = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(io(format!("reading {}", display_path(path)))(source)),
    };
    let Some(start) = existing.find(CODEX_RULE_START) else {
        return Ok(None);
    };
    let Some(length) = existing[start..].find(CODEX_RULE_END) else {
        return Ok(None);
    };
    let end = start + length + CODEX_RULE_END.len();
    let before = existing[..start].trim_end_matches(['\r', '\n']);
    let after = existing[end..].trim_start_matches(['\r', '\n']);
    let contents = match (before.is_empty(), after.is_empty()) {
        (true, true) => String::new(),
        (true, false) => after.to_owned(),
        (false, true) => format!("{before}\n"),
        (false, false) => format!("{before}\n\n{after}"),
    };
    fs::write(path, contents).map_err(io(format!("writing {}", display_path(path))))?;
    Ok(Some(format!("{} (runx's rules block)", display_path(path))))
}
