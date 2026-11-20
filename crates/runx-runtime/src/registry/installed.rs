//! The registry skills installed in a project, each at
//! `added-skills/<publisher>/<name>/<version>/`, and a person's removal of
//! one. A skill a project doesn't hold is fetched again when something runs
//! it, so removal is only for a skill nothing here calls.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::RunxPaths;

/// One version of a registry skill installed in a project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledRegistrySkill {
    /// `<publisher>/<name>`.
    pub package: String,
    pub version: String,
    pub directory: PathBuf,
}

/// Every registry skill version installed in the project at `cwd`.
///
/// # Errors
///
/// Returns why its added skills couldn't be read.
pub fn installed_registry_skills(
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Result<Vec<InstalledRegistrySkill>, String> {
    installed_under(&RunxPaths::resolve(env, cwd).added_skills())
}

pub(crate) fn installed_under(added: &Path) -> Result<Vec<InstalledRegistrySkill>, String> {
    let mut held = Vec::new();
    for (publisher, publisher_dir) in children(added)? {
        for (name, name_dir) in children(&publisher_dir)? {
            for (version, directory) in children(&name_dir)? {
                if directory.join("SKILL.md").is_file() {
                    held.push(InstalledRegistrySkill {
                        package: format!("{publisher}/{name}"),
                        version,
                        directory,
                    });
                }
            }
        }
    }
    Ok(held)
}

/// Remove registry skill `package`, `<publisher>/<name>`, every version of
/// it the project at `cwd` holds; the versions it removed, none when it held
/// none.
///
/// # Errors
///
/// Returns why `package` isn't a registry skill's name, or its directory
/// couldn't be removed.
pub fn remove_registry_skill(
    env: &BTreeMap<String, String>,
    cwd: &Path,
    package: &str,
) -> Result<Vec<String>, String> {
    let (publisher, name) = super::refs::split_skill_id(package)
        .map_err(|_| format!("{package} isn't a registry skill: they're <publisher>/<name>"))?;
    let directory = RunxPaths::resolve(env, cwd)
        .added_skills()
        .join(publisher)
        .join(name);
    let versions = children(&directory)?
        .into_iter()
        .map(|(version, _)| version)
        .collect::<Vec<_>>();
    if versions.is_empty() {
        return Ok(versions);
    }
    std::fs::remove_dir_all(&directory)
        .map_err(|error| format!("removing {}: {error}", directory.display()))?;
    Ok(versions)
}

/// Each directory under `directory`, by its name; none when it isn't there.
fn children(directory: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    Ok(crate::filesystem::read_dir_sorted(directory)
        .map_err(|error| error.to_string())?
        .into_iter()
        .filter(|entry| entry.is_dir)
        .map(|entry| (entry.name, entry.path))
        .collect())
}
