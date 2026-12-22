//! Core skills ship as ordinary, complete packages inside the runtime artifact.
//! Acquisition changes; package validation, execution and authority do not.
//! Each materializes into the runx home, at `<home>/bundled/<name>/<version>/`
//! and never into a project, and binds as `runx/<name>` only while its bytes
//! are the ones the CLI carries (D30).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};

use runx_contracts::sha256_prefixed;
use serde::Deserialize;

use super::install::{InstallCandidate, InstallLocalSkillOptions, install_bundled_skill};
use super::package_files::registry_bundle_digest;
use super::{InstallLocalSkillResult, InstallStatus, RegistryPublishPackageParts};
use crate::RunxPaths;
use crate::skill_package::{PackageStamp, listing_stamp};

static BUNDLE: LazyLock<Result<BundledSkills, String>> = LazyLock::new(|| {
    let mut bundle: BundledSkills = serde_json::from_str(include_str!("../../bundled-skills.json"))
        .map_err(|error| format!("invalid bundled core skills: {error}"))?;
    let manual =
        super::package_files::validate_registry_skill_package(&bundle.orientation, None, &[])
            .map_err(|error| error.to_string())?;
    bundle.skills.push(BundledSkill {
        skill_id: format!("runx/{}", manual.skill.name),
        package: RegistryPublishPackageParts {
            markdown: bundle.orientation.clone(),
            profile_document: None,
            package_files: Vec::new(),
            // The manual has no profile, so it declares no connectors.
            metadata: super::package_metadata::project_registry_package_metadata(
                &manual.skill,
                None,
                &manual.test_fixtures,
                Vec::new(),
            )?,
        },
        version: String::new(),
    });
    for skill in &mut bundle.skills {
        let bytes = runx_contracts::to_canonical_bytes(&skill.package)
            .map_err(|error| error.to_string())?;
        skill.version = format!("sha-{}", &sha256_prefixed(&bytes)[7..19]);
    }
    Ok(bundle)
});

#[derive(Deserialize)]
struct BundledSkills {
    orientation: String,
    skills: Vec<BundledSkill>,
}

#[derive(Deserialize)]
pub(crate) struct BundledSkill {
    pub(crate) skill_id: String,
    package: RegistryPublishPackageParts,
    #[serde(skip)]
    version: String,
}

/// Each bundled skill's execution package digest, by its `runx/<name>`: what a
/// materialized copy must load as to bind as the CLI's own.
static PACKAGE_DIGESTS: LazyLock<Result<BTreeMap<String, String>, String>> = LazyLock::new(|| {
    bundled_skills()?
        .iter()
        .map(|skill| {
            skill
                .validated_package()
                .map(|package| (skill.skill_id.clone(), package.package_digest))
                .map_err(|error| error.to_string())
        })
        .collect()
});

/// `runx/<name>` when the package at `package_root`, loaded with
/// `package_digest`, is a bundled skill as the CLI carries it: materialized
/// in the home's bundled skills and holding exactly its bytes. A copy
/// anywhere else, or with any other byte, is not the CLI's.
///
/// # Errors
///
/// Returns an error when the bundle the CLI carries does not read.
pub(crate) fn bundled_identity(
    package_root: &Path,
    package_digest: &str,
    paths: &RunxPaths,
) -> Result<Option<String>, String> {
    let Some(name) = bundled_name(package_root, paths) else {
        return Ok(None);
    };
    let digests = PACKAGE_DIGESTS.as_ref().map_err(Clone::clone)?;
    Ok((digests.get(&name).map(String::as_str) == Some(package_digest)).then_some(name))
}

/// `runx/<name>` for the root of a run that goes on, when the package at
/// `package_root` is the home's own copy of a skill this runx bundles: the
/// bytes it started on, which its binding checked against the digest its
/// run recorded as they were read, though this runx carries other bytes for
/// the skill. A copy in a workspace, or in a home that fell back to a
/// workspace's, which a repository can ship, never is; nor is anything a
/// new run binds, which takes only the CLI's own bytes.
///
/// # Errors
///
/// Returns an error when the bundle the CLI carries does not read.
pub(crate) fn started_bundled_identity(
    package_root: &Path,
    paths: &RunxPaths,
) -> Result<Option<String>, String> {
    if paths.home_fell_back() {
        return Ok(None);
    }
    let Some(name) = bundled_name(package_root, paths) else {
        return Ok(None);
    };
    let digests = PACKAGE_DIGESTS.as_ref().map_err(Clone::clone)?;
    Ok(digests.contains_key(&name).then_some(name))
}

/// `runx/<name>` when `path` lies in the home's bundled skills, under
/// `<name>`: where the CLI materializes its own, and nowhere else.
pub(crate) fn bundled_name(path: &Path, paths: &RunxPaths) -> Option<String> {
    let home = std::fs::canonicalize(paths.bundled_skills()).ok()?;
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    path.strip_prefix(&home)
        .ok()
        .and_then(|relative| relative.components().next())
        .map(|name| format!("runx/{}", name.as_os_str().to_string_lossy()))
}

/// Whether `reference` names a bundled skill the way only a bundled skill is
/// named: `runx/<name>`, with no `registry:`, which resolves to the CLI's own
/// copy at every depth and to nothing else (D30).
#[must_use]
pub fn is_bundled_reference(reference: &str) -> bool {
    runx_parser::registry_ref(reference).is_none()
        && reference.strip_prefix("runx/").is_some_and(|rest| {
            !rest.is_empty() && !rest.contains(['/', '\\']) && rest != "." && rest != ".."
        })
}

fn bundled_skill(name: &str) -> Result<Option<&'static BundledSkill>, String> {
    Ok(bundled_skills()?
        .iter()
        .find(|skill| skill.skill_id == name || skill.package.metadata.name == name))
}

/// Each connector the bundled skills carry, as its `connector.yaml` and its
/// `mark.svg` where it ships one, once each, by where it sits in its package.
pub(crate) fn carried_connector_files() -> Result<Vec<(String, Option<String>)>, String> {
    let mut carried = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for skill in bundled_skills()? {
        let files = &skill.package.package_files;
        for file in files {
            let Some(directory) = file
                .path
                .strip_prefix("connectors/")
                .and_then(|rest| rest.strip_suffix("/connector.yaml"))
            else {
                continue;
            };
            if !seen.insert(directory.to_owned()) {
                continue;
            }
            let mark_path = format!("connectors/{directory}/{}", runx_parser::mark::MARK_FILE);
            let mark = files
                .iter()
                .find(|file| file.path == mark_path)
                .map(|file| file.content.clone());
            carried.push((file.content.clone(), mark));
        }
    }
    Ok(carried)
}

pub(crate) fn bundled_skills() -> Result<&'static [BundledSkill], String> {
    Ok(&BUNDLE.as_ref().map_err(Clone::clone)?.skills)
}

/// Resolve only bytes carried by this runtime. Other references return `None`;
/// this function never acquires packages or accepts caller-authored bundle bytes.
pub fn materialize_bundled_skill(
    reference: &str,
    paths: &RunxPaths,
    expected_digest: Option<&str>,
) -> Result<Option<InstallLocalSkillResult>, String> {
    let Some(skill) = available_bundle(reference)? else {
        return Ok(None);
    };
    skill.materialize(paths, expected_digest).map(Some)
}

pub(crate) fn available_bundle(reference: &str) -> Result<Option<&'static BundledSkill>, String> {
    let parsed = super::parse_registry_ref(reference);
    let Some(skill) = bundled_skill(&parsed.skill_id)? else {
        return Ok(None);
    };
    if let Some(version) = parsed.version
        && version != skill.version()
    {
        return Err(format!(
            "bundled core skill '{}' has version '{}', not '{}'; use an explicit path to retained package bytes or `registry:{}@{}` to acquire another version",
            skill.skill_id,
            skill.version(),
            version,
            skill.skill_id,
            version
        ));
    }
    Ok(Some(skill))
}

impl BundledSkill {
    pub(crate) fn version(&self) -> &str {
        &self.version
    }

    /// Its package, validated once a process: its bytes are the runtime's
    /// own and never change while it runs.
    pub(crate) fn validated_package(
        &self,
    ) -> Result<runx_parser::ValidatedSkillPackage, runx_parser::SkillPackageError> {
        static VALIDATED: LazyLock<Mutex<HashMap<String, runx_parser::ValidatedSkillPackage>>> =
            LazyLock::new(Mutex::default);
        if let Some(validated) = VALIDATED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&self.skill_id)
        {
            return Ok(validated.clone());
        }
        let validated = super::package_files::validate_registry_skill_package(
            &self.package.markdown,
            self.package.profile_document.as_deref(),
            &self.package.package_files,
        )?;
        VALIDATED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(self.skill_id.clone(), validated.clone());
        Ok(validated)
    }

    /// Its copy in the home, materialized once a process: what it gave is
    /// given again while the copy is there and the project's added connectors
    /// list the same names and versions (a carried connector is written only
    /// where its version isn't), and made again once either changes. A load
    /// of the copy is the binary's own package (`own_package`), so nothing
    /// reads the copy back: it's kept for a run that goes on across an
    /// upgrade, which checks it against its record.
    fn materialize(
        &self,
        paths: &RunxPaths,
        expected_digest: Option<&str>,
    ) -> Result<InstallLocalSkillResult, String> {
        type Key = (PathBuf, PathBuf, String, Option<String>);
        type Made = (PackageStamp, InstallLocalSkillResult);
        static MADE: LazyLock<Mutex<HashMap<Key, Made>>> = LazyLock::new(Mutex::default);
        let key = (
            paths.bundled_skills(),
            paths.added_connectors(),
            self.skill_id.clone(),
            expected_digest.map(str::to_owned),
        );
        let carried = || listing_stamp(&key.1, 2).ok().flatten();
        let made = MADE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .cloned();
        if let Some((was, made)) = made
            && made.destination.is_file()
            && carried().as_ref() == Some(&was)
        {
            return Ok(InstallLocalSkillResult {
                status: InstallStatus::Unchanged,
                ..made
            });
        }
        let made = self.install(paths, expected_digest)?;
        let copy = made
            .destination
            .parent()
            .ok_or_else(|| format!("{} has no package directory", made.destination.display()))
            .and_then(|copy| {
                std::fs::canonicalize(copy)
                    .map_err(|error| format!("resolving {}: {error}", copy.display()))
            })?;
        if crate::skill_package::own_package(&copy).is_none() {
            let package = self
                .validated_package()
                .map_err(|error| error.to_string())?;
            crate::skill_package::hold_own(
                crate::skill_package::own_loaded(copy, package)
                    .map_err(|error| error.to_string())?,
            );
        }
        if let Some(was) = carried() {
            MADE.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(key, (was, made.clone()));
        }
        Ok(made)
    }

    fn install(
        &self,
        paths: &RunxPaths,
        expected_digest: Option<&str>,
    ) -> Result<InstallLocalSkillResult, String> {
        let version = self.version();
        let profile_digest = self
            .package
            .profile_document
            .as_ref()
            .map(|profile| sha256_prefixed(profile.as_bytes()));
        let bundle_digest = registry_bundle_digest(&self.package.package_files);
        let candidate = InstallCandidate {
            markdown: self.package.markdown.clone(),
            profile_document: self.package.profile_document.clone(),
            package_files: self.package.package_files.clone(),
            bundle_digest,
            source: "bundled:runx".to_owned(),
            source_label: "Bundled runx core".to_owned(),
            // Named by its name and version alone: the home's bundled skills
            // are runx's, so no publisher directory is needed.
            package: format!("{}@{version}", self.package.metadata.name),
            skill_id: Some(self.skill_id.clone()),
            version: Some(version.to_owned()),
            signed_manifest: None,
            profile_digest,
            method_names: self
                .package
                .metadata
                .methods
                .iter()
                .map(|method| method.name.clone())
                .collect(),
            tier_statement: None,
            manifest_source_authority: None,
        };
        install_bundled_skill(
            &candidate,
            &InstallLocalSkillOptions {
                destination_root: paths.bundled_skills(),
                // The connectors it carries are added to the project, so the
                // project can bind their instances; the skill never is.
                connectors_root: paths.added_connectors(),
                expected_digest: expected_digest.map(str::to_owned),
                // Bundled bytes are the runtime's own, signed by nothing.
                registry_keys: Vec::new(),
                tier_statements: None,
            },
        )
        .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use std::collections::BTreeMap;

    use crate::RunxPaths;

    /// A bundled skill is materialized into the home once a process, and
    /// made again when its copy goes.
    #[test]
    fn a_bundled_skills_copy_removed_while_runx_runs_is_put_back_on_its_next_use() {
        let temp = tempfile::tempdir().expect("temporary home and workspace");
        let env = BTreeMap::from([(
            crate::paths::RUNX_HOME_ENV.to_owned(),
            temp.path().join("home").display().to_string(),
        )]);
        let paths = RunxPaths::resolve(&env, temp.path());
        let skill = &super::bundled_skills().expect("the bundle")[0].skill_id;
        let made = super::materialize_bundled_skill(skill, &paths, None)
            .expect("it materializes")
            .expect("it's bundled");
        let again = super::materialize_bundled_skill(skill, &paths, None)
            .expect("it materializes again")
            .expect("it's bundled");
        assert_eq!(again.status, super::InstallStatus::Unchanged);
        assert_eq!(again.destination, made.destination);
        let copy = made.destination.parent().expect("its copy's directory");
        std::fs::remove_dir_all(copy).expect("its copy removed");
        let back = super::materialize_bundled_skill(skill, &paths, None)
            .expect("it materializes once more")
            .expect("it's bundled");
        assert!(back.destination.is_file(), "{}", back.destination.display());
    }

    /// `runx/<name>` names only what this runx bundles; the skill runx
    /// publishes under that name says `registry:`, and is never taken for it
    /// (D30).
    #[test]
    fn only_a_reference_without_registry_names_a_bundled_skill() {
        assert!(super::is_bundled_reference("runx/weather"));
        assert!(super::is_bundled_reference("runx/weather@0.2.0"));
        assert!(!super::is_bundled_reference("registry:runx/weather@0.2.0"));
        assert!(!super::is_bundled_reference("acme/weather@0.2.0"));
    }

    /// A load of a bundled skill's home copy is the binary's own package,
    /// whatever the copy holds: a new run binds the CLI's bytes (D30), and
    /// nothing reads the copy back to find that out.
    #[test]
    fn a_bundled_skills_copy_loads_as_the_binarys_own_bytes() {
        let temp = tempfile::tempdir().expect("temporary home and workspace");
        let env = BTreeMap::from([(
            crate::paths::RUNX_HOME_ENV.to_owned(),
            temp.path().join("home").display().to_string(),
        )]);
        let paths = RunxPaths::resolve(&env, temp.path());
        let skill = &super::bundled_skills().expect("the bundle")[0];
        let made = super::materialize_bundled_skill(&skill.skill_id, &paths, None)
            .expect("it materializes")
            .expect("it's bundled");
        let copy = made.destination.parent().expect("its copy's directory");
        std::fs::write(&made.destination, "---\nname: changed\n---\n# Changed\n")
            .expect("its copy's manual written over");
        let loaded = crate::load_validated_skill_package(copy).expect("its copy loads");
        assert_eq!(
            loaded.package.package_digest,
            skill
                .validated_package()
                .expect("its package")
                .package_digest
        );
    }
}
