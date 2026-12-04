//! Registry publication preparation from parser-owned package truth.

mod bundle;
mod connectors;
mod files;
mod test;

pub(crate) use connectors::connector_package;
pub use connectors::{RegistryConnectorPackage, prepare_registry_connector_package};

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use runx_contracts::connector::ConnectorName;
use thiserror::Error;

use super::{
    RegistryPackageFile, RegistryPackageMetadata, RegistryPublishTestReport,
    package_metadata::project_registry_package_metadata,
};
use crate::{LoadedSkillPackage, LocalOrchestrator, RuntimeError};

#[derive(Debug, Error)]
pub enum RegistryPublishPackageError {
    #[error("{message}")]
    Invalid { message: String },
    #[error(transparent)]
    Runtime(#[from] RuntimeError),
}

impl RegistryPublishPackageError {
    pub(super) fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid {
            message: message.into(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct RegistryPublishPackageRequest<'a> {
    pub subject: &'a str,
    pub env: &'a BTreeMap<String, String>,
    pub cwd: &'a Path,
}

pub struct RegistryPublishPackage {
    /// The version its `run.yaml` states, which a publish records.
    version: Option<String>,
    markdown: String,
    profile_document: Option<String>,
    package_files: Vec<RegistryPackageFile>,
    metadata: RegistryPackageMetadata,
    test: Option<test::PublishTestPackage>,
}

impl RegistryPublishPackage {
    /// The version the package's `run.yaml` states, when it states one.
    #[must_use]
    pub fn version(&self) -> Option<&str> {
        self.version.as_deref()
    }

    #[must_use]
    pub fn markdown(&self) -> &str {
        &self.markdown
    }

    #[must_use]
    pub fn profile_document(&self) -> Option<&str> {
        self.profile_document.as_deref()
    }

    #[must_use]
    pub fn package_files(&self) -> &[RegistryPackageFile] {
        &self.package_files
    }

    pub fn run_test(
        &self,
        orchestrator: &LocalOrchestrator,
        env: &BTreeMap<String, String>,
    ) -> Result<RegistryPublishTestReport, RegistryPublishPackageError> {
        let test = self.test.as_ref().ok_or_else(|| {
            RegistryPublishPackageError::invalid(
                "publish requires a skill execution profile and at least one test case",
            )
        })?;
        test::run_publish_test(orchestrator, test.path(), env)
    }

    #[must_use]
    pub fn into_parts(self) -> RegistryPublishPackageParts {
        let Self {
            markdown,
            profile_document,
            package_files,
            metadata,
            test,
            ..
        } = self;
        drop(test);
        RegistryPublishPackageParts {
            markdown,
            profile_document,
            package_files,
            metadata,
        }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RegistryPublishPackageParts {
    pub markdown: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_document: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub package_files: Vec<RegistryPackageFile>,
    pub metadata: RegistryPackageMetadata,
}

impl RegistryPublishPackageParts {
    /// The parser's execution identity of these exact files as installed.
    pub fn package_digest(&self) -> Result<String, RegistryPublishPackageError> {
        super::package_files::validate_registry_skill_package(
            &self.markdown,
            self.profile_document.as_deref(),
            &self.package_files,
        )
        .map(|package| package.package_digest)
        .map_err(|error| RegistryPublishPackageError::invalid(error.to_string()))
    }
}

pub fn prepare_registry_publish_package(
    request: RegistryPublishPackageRequest<'_>,
) -> Result<RegistryPublishPackage, RegistryPublishPackageError> {
    let loaded = load_publish_package(&request)?;
    prepare_loaded_package(&loaded, request.env, request.cwd)
}

/// The registry refs the package to publish names that the request's
/// project does not hold: what a publish installs, from the registry it
/// targets, before the package can be bound.
pub fn unheld_publish_registry_refs(
    request: RegistryPublishPackageRequest<'_>,
) -> Result<Vec<String>, RegistryPublishPackageError> {
    let loaded = load_publish_package(&request)?;
    crate::skill_package::unheld_loaded_registry_refs(&loaded, request.env)
        .map_err(|error| RegistryPublishPackageError::invalid(error.to_string()))
}

/// The connectors a slot of the package to publish lists that its project
/// reaches nowhere: no runtime capability, none of its plugin's and no
/// version added to the project. A slot names its connectors bare, so a
/// publish installs each of these from the registry it targets, and the
/// package carries the revision that registry publishes.
pub fn unheld_publish_slot_connectors(
    request: RegistryPublishPackageRequest<'_>,
) -> Result<Vec<ConnectorName>, RegistryPublishPackageError> {
    use crate::kernel::connectors::{ConnectorRegistryError as Miss, ConnectorScope};
    let loaded = load_publish_package(&request)?;
    let closure = crate::skill_package::inspect_loaded_local_closure(&loaded, request.env)
        .map_err(|error| RegistryPublishPackageError::invalid(error.to_string()))?;
    let paths = crate::RunxPaths::resolve(request.env, request.cwd);
    let mut unheld = BTreeSet::new();
    for root in closure.packages.keys() {
        let package = crate::load_validated_skill_package(root)?;
        let scope = ConnectorScope::in_project(&package.package_root, &paths)
            .map_err(|error| RegistryPublishPackageError::invalid(error.to_string()))?;
        let listed = package
            .manifest()
            .into_iter()
            .flat_map(|manifest| manifest.connectors.values())
            .filter(|requirement| requirement.slot())
            .flat_map(|requirement| &requirement.from);
        for reference in listed {
            match scope.connector(reference) {
                Ok(_) => {}
                Err(Miss::NotInPlugin { .. } | Miss::NoPlugin { .. }) => {
                    unheld.insert(ConnectorName::new(reference).ok_or_else(|| {
                        RegistryPublishPackageError::invalid(format!(
                            "a slot lists {reference}, which names no connector"
                        ))
                    })?);
                }
                Err(error) => return Err(RegistryPublishPackageError::invalid(error.to_string())),
            }
        }
    }
    Ok(unheld.into_iter().collect())
}

fn load_publish_package(
    request: &RegistryPublishPackageRequest<'_>,
) -> Result<LoadedSkillPackage, RegistryPublishPackageError> {
    let subject_path =
        crate::RunxPaths::resolve(request.env, request.cwd).existing_input(request.subject);
    // A package is its directory: its own `run.yaml` is its profile.
    let package_dir = if subject_path.is_dir() {
        subject_path.as_path()
    } else {
        subject_path.parent().unwrap_or(&subject_path)
    };
    let profile = package_dir.join(runx_parser::PROFILE_FILE);
    let load_path = if profile.exists() {
        profile.as_path()
    } else {
        subject_path.as_path()
    };
    let loaded = crate::load_validated_skill_package(load_path)?;
    // A package publishes with the loop it ships checked, as it installs.
    crate::shipped_loop(&loaded.package, crate::OWN_PACKAGE)
        .map_err(|error| RegistryPublishPackageError::invalid(error.to_string()))?;
    Ok(loaded)
}

/// A `signature.json` is the registry's name for a version it signed, so a
/// package that holds one, at its root or any package's it carries, is never
/// published (D30): it is an installed copy, which the registry already has.
fn refuse_signatures(
    loaded: &LoadedSkillPackage,
    closure: &crate::skill_package::LocalClosure,
) -> Result<(), RegistryPublishPackageError> {
    let signed = std::iter::once(&loaded.package_root)
        .chain(closure.packages.keys())
        .find(|root| crate::registry::carries_signature(root));
    let held = loaded.package.source.files.keys().find(|path| {
        path.as_str() == crate::registry::SIGNATURE_FILE
            || path.ends_with(&format!("/{}", crate::registry::SIGNATURE_FILE))
    });
    match (signed, held) {
        (Some(root), _) => Err(RegistryPublishPackageError::invalid(format!(
            "{} holds a {}, the registry's signature over a version it published; publish the package's source instead",
            root.display(),
            crate::registry::SIGNATURE_FILE
        ))),
        (None, Some(path)) => Err(RegistryPublishPackageError::invalid(format!(
            "the package holds {path}, and {} is the registry's name for its signature",
            crate::registry::SIGNATURE_FILE
        ))),
        (None, None) => Ok(()),
    }
}

/// A published package binds an exact closure, so each registry ref it
/// names pins the version it binds: one that names none would run whatever
/// the registry publishes next (D30).
fn refuse_unpinned_registry_refs(
    closure: &crate::skill_package::LocalClosure,
) -> Result<(), RegistryPublishPackageError> {
    let unpinned = closure
        .registry_refs
        .iter()
        .filter(|reference| {
            crate::registry::parse_registry_ref(reference)
                .version
                .is_none()
        })
        .map(String::as_str)
        .collect::<Vec<_>>();
    if unpinned.is_empty() {
        return Ok(());
    }
    Err(RegistryPublishPackageError::invalid(format!(
        "a published package pins each registry ref to a version, and it names {} with none",
        unpinned.join(", ")
    )))
}

/// A host shows a package with several methods method by method, each by its
/// own description, and never the package's (`method_description`). Packaging
/// refuses one where a method has none, naming each, so no published package
/// shows a host two methods it can't tell apart.
fn refuse_undescribed_methods(
    loaded: &LoadedSkillPackage,
) -> Result<(), RegistryPublishPackageError> {
    let Some(manifest) = loaded
        .manifest()
        .filter(|manifest| manifest.methods.len() > 1)
    else {
        return Ok(());
    };
    let undescribed = manifest
        .methods
        .iter()
        .filter(|(_, method)| method.description.is_none())
        .map(|(name, _)| format!("methods.{name}"))
        .collect::<Vec<_>>();
    if undescribed.is_empty() {
        return Ok(());
    }
    let verb = if undescribed.len() == 1 {
        "has"
    } else {
        "have"
    };
    Err(RegistryPublishPackageError::invalid(format!(
        "{} {verb} no description: a package with several methods describes each, so a host can tell them apart",
        undescribed.join(", ")
    )))
}

/// The distribution digest of the package `loaded`: the package digest of
/// the package `runx registry package` makes of it, which every copy runx
/// distributes carries, published, bundled or served. A copy that already is
/// a distribution, carrying the descriptor packaging writes or the
/// registry's signature, has its own package digest as its distribution
/// digest, by definition, and is never packaged again. A source directory's
/// own package digest differs once packaging adds what the package carries.
/// None when it doesn't package, as a publish would refuse it.
///
/// # Errors
///
/// Returns why packaging failed other than by refusing the package.
pub fn distribution_digest(
    loaded: &LoadedSkillPackage,
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Result<Option<String>, RuntimeError> {
    if loaded
        .package
        .source
        .files
        .contains_key(super::package_bundle::PACKAGE_BUNDLE_FILE)
        || super::carries_signature(&loaded.package_root)
    {
        return Ok(Some(loaded.package.package_digest.clone()));
    }
    match package_loaded(loaded, env, cwd).and_then(|parts| parts.package_digest()) {
        Ok(digest) => Ok(Some(digest)),
        Err(RegistryPublishPackageError::Invalid { .. }) => Ok(None),
        Err(RegistryPublishPackageError::Runtime(error)) => Err(error),
    }
}

/// The package `loaded` as it distributes: its manual, its profile and every
/// file packaging carries beside them, refused as a publish refuses it.
fn package_loaded(
    loaded: &LoadedSkillPackage,
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Result<RegistryPublishPackageParts, RegistryPublishPackageError> {
    let local_closure = crate::skill_package::inspect_loaded_local_closure(loaded, env)
        .map_err(|error| RegistryPublishPackageError::invalid(error.to_string()))?;
    refuse_signatures(loaded, &local_closure)?;
    refuse_unpinned_registry_refs(&local_closure)?;
    refuse_undescribed_methods(loaded)?;
    let profile_document = loaded
        .profile_path
        .as_deref()
        .and_then(|path| loaded.package.file_text(path))
        .map(str::to_owned);
    let files::CollectedPackage {
        files: package_files,
        connectors,
    } = bundle::collect_bundle_files(loaded, &local_closure, env, cwd)?;
    let metadata = project_registry_package_metadata(
        &loaded.package.skill,
        loaded.manifest(),
        &loaded.package.test_fixtures,
        connectors,
    )
    .map_err(RegistryPublishPackageError::invalid)?;
    Ok(RegistryPublishPackageParts {
        markdown: loaded.package.manual_markdown.clone(),
        profile_document,
        package_files,
        metadata,
    })
}

fn prepare_loaded_package(
    loaded: &LoadedSkillPackage,
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Result<RegistryPublishPackage, RegistryPublishPackageError> {
    let RegistryPublishPackageParts {
        markdown,
        profile_document,
        package_files,
        metadata,
    } = package_loaded(loaded, env, cwd)?;
    let test = test::stage_publish_test(loaded, profile_document.as_deref(), &package_files)?;
    Ok(RegistryPublishPackage {
        version: loaded
            .manifest()
            .and_then(|manifest| manifest.version.clone()),
        markdown,
        profile_document,
        package_files,
        metadata,
        test,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;

    use super::{
        RegistryPublishPackageRequest, prepare_loaded_package, prepare_registry_publish_package,
    };

    /// An open object packet schema under `id`, at its canonical `$id`.
    fn test_packet(id: &str) -> String {
        let url = runx_contracts::PacketId::new(id)
            .map(|id| id.schema_url())
            .unwrap_or_default();
        format!(r#"{{"$id":"{url}","x-runx-packet-id":"{id}","type":"object"}}"#)
    }

    #[test]
    fn publish_package_accepts_a_manual_only_registry_listing()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        fs::write(
            temp.path().join("SKILL.md"),
            "---\nname: manual-only\ndescription: Manual-only registry fixture.\n---\n# Manual only\n",
        )?;

        let package = prepare_registry_publish_package(RegistryPublishPackageRequest {
            subject: temp.path().to_str().ok_or("temporary path is not UTF-8")?,
            env: &BTreeMap::new(),
            cwd: temp.path(),
        })?;

        assert!(package.profile_document().is_none());
        // Even a manual alone carries its descriptor, which marks the
        // installed package's root.
        let paths = package
            .package_files()
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>();
        assert_eq!(paths, ["runx.package.json"]);
        assert_eq!(package.metadata.name, "manual-only");
        Ok(())
    }

    /// A package with several methods is shown method by method, each by its
    /// own description (surfaces.md), so packaging, and with it publishing,
    /// refuses one where a method has none, naming it. A lone method borrows
    /// SKILL.md's description.
    #[test]
    fn a_package_with_several_methods_describes_each_or_is_not_packaged()
    -> Result<(), Box<dyn std::error::Error>> {
        let package = |run_yaml: &str| -> Result<Result<(), String>, Box<dyn std::error::Error>> {
            let temp = tempfile::tempdir()?;
            fs::write(
                temp.path().join("SKILL.md"),
                "---\nname: described\ndescription: The package.\n---\n# Described\n",
            )?;
            fs::write(temp.path().join("run.yaml"), run_yaml)?;
            fs::write(
                temp.path().join("run.mjs"),
                "export const run = () => ({});\n",
            )?;
            Ok(
                prepare_registry_publish_package(RegistryPublishPackageRequest {
                    subject: temp.path().to_str().ok_or("temporary path is not UTF-8")?,
                    env: &BTreeMap::new(),
                    cwd: temp.path(),
                })
                .map(|_| ())
                .map_err(|error| error.to_string()),
            )
        };
        let step = "    steps:\n      - id: run\n        tool: {module: run.mjs, export: run}\n";
        let refused = package(&format!(
            "minimum_runx: 0.12.0\ndefault_method: read\nmethods:\n  read:\n    description: Read one record.\n{step}  write:\n{step}"
        ))?
        .err()
        .ok_or("a package with an undescribed method was packaged")?;
        assert!(
            refused.contains("methods.write has no description"),
            "{refused}"
        );
        package(&format!(
            "minimum_runx: 0.12.0\ndefault_method: read\nmethods:\n  read:\n    description: Read one record.\n{step}  write:\n    description: Write one record.\n{step}"
        ))??;
        package(&format!("minimum_runx: 0.12.0\nmethods:\n  run:\n{step}"))??;
        Ok(())
    }

    /// An installed copy carries the registry's signature, and the name is
    /// the registry's: publishing one, or a package holding one, is refused.
    #[test]
    fn a_package_holding_a_signature_is_never_published() -> Result<(), Box<dyn std::error::Error>>
    {
        for path in ["signature.json", "references/signature.json"] {
            let temp = tempfile::tempdir()?;
            fs::write(
                temp.path().join("SKILL.md"),
                "---\nname: installed\ndescription: An installed copy.\n---\n# Installed\n",
            )?;
            fs::create_dir_all(temp.path().join("references"))?;
            fs::write(temp.path().join(path), "{}")?;
            let error = match prepare_registry_publish_package(RegistryPublishPackageRequest {
                subject: temp.path().to_str().ok_or("temporary path is not UTF-8")?,
                env: &BTreeMap::new(),
                cwd: temp.path(),
            }) {
                Ok(_) => return Err(format!("{path} published").into()),
                Err(error) => error.to_string(),
            };
            assert!(error.contains("signature"), "{path}: {error}");
        }
        Ok(())
    }

    /// A published package pins every registry ref it names: one with no
    /// version is refused, though the project holds a signed copy it would
    /// run today.
    #[test]
    fn a_package_naming_an_unpinned_registry_ref_is_never_published()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let child = temp.path().join(".runx/added-skills/acme/echo/1.0.0");
        fs::create_dir_all(&child)?;
        fs::write(
            child.join("SKILL.md"),
            "---\nname: echo\ndescription: Echoes.\n---\n# Echo\n",
        )?;
        fs::write(
            child.join("run.yaml"),
            "version: \"1.0.0\"\nminimum_runx: 0.12.0\nmethods:\n  say:\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs:\n          value: hi\n          encoding: utf8_text\n",
        )?;
        crate::registry::signature::testing::sign(
            &child,
            runx_contracts::RegistrySubjectKind::Skill,
            "acme/echo",
            "1.0.0",
        )?;
        let root = temp.path().join("skills/caller");
        fs::create_dir_all(&root)?;
        fs::write(
            root.join("SKILL.md"),
            "---\nname: caller\ndescription: Calls echo.\n---\n# Caller\n",
        )?;
        let profile = |reference: &str| {
            format!(
                "minimum_runx: 0.12.0\nmethods:\n  main:\n    steps:\n      - id: call\n        skill: {reference}#say\n"
            )
        };
        let mut env = crate::registry::signature::testing::trusting("acme")?;
        env.insert(
            crate::paths::RUNX_CWD_ENV.to_owned(),
            temp.path().display().to_string(),
        );
        env.insert(
            crate::paths::RUNX_HOME_ENV.to_owned(),
            temp.path().join("home").display().to_string(),
        );
        let publish = || {
            prepare_registry_publish_package(RegistryPublishPackageRequest {
                subject: "skills/caller",
                env: &env,
                cwd: temp.path(),
            })
        };
        fs::write(root.join("run.yaml"), profile("registry:acme/echo"))?;
        let error = publish().err().ok_or("an unpinned ref was published")?;
        assert!(
            error.to_string().contains("registry:acme/echo with none"),
            "{error}"
        );
        fs::write(root.join("run.yaml"), profile("registry:acme/echo@1.0.0"))?;
        publish()?;
        Ok(())
    }

    /// `runx/<name>` names the skill this runx bundles: a requirement of the
    /// runtime, which a published package never carries, and which a
    /// workspace copy of the same name does not shadow (D30).
    #[test]
    fn a_bundled_name_is_a_runtime_requirement_and_never_carried()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let shadow = temp.path().join("skills/receipt-query");
        fs::create_dir_all(&shadow)?;
        fs::write(
            shadow.join("SKILL.md"),
            "---\nname: receipt-query\ndescription: A workspace copy.\n---\n# Shadow\n",
        )?;
        let root = temp.path().join("skills/caller");
        fs::create_dir_all(&root)?;
        fs::write(
            root.join("SKILL.md"),
            "---\nname: caller\ndescription: Reads receipts.\n---\n# Caller\n",
        )?;
        fs::write(
            root.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  main:\n    steps:\n      - id: read\n        skill: runx/receipt-query#read\n",
        )?;
        let env = BTreeMap::from([
            (
                crate::paths::RUNX_CWD_ENV.to_owned(),
                temp.path().display().to_string(),
            ),
            (
                crate::paths::RUNX_HOME_ENV.to_owned(),
                temp.path().join("home").display().to_string(),
            ),
        ]);
        let package = prepare_registry_publish_package(RegistryPublishPackageRequest {
            subject: "skills/caller",
            env: &env,
            cwd: temp.path(),
        })?;
        let paths = package
            .package_files()
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>();
        assert_eq!(paths, ["runx.package.json"], "nothing bundled is carried");
        assert!(
            temp.path().join("home/bundled/receipt-query").is_dir(),
            "the bundled copy materialized into the home"
        );
        assert!(!temp.path().join(".runx/added-skills").exists());
        Ok(())
    }

    #[test]
    fn publish_package_projects_validated_source_without_a_second_walk()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fs::write(
            root.join("SKILL.md"),
            "---\nname: publish-shape\ndescription: Publish shape fixture.\n---\n# Publish shape\n",
        )?;
        fs::write(
            root.join("run.yaml"),
            r#"minimum_runx: 0.12.0
methods:
  main:
    steps:
      - id: main
        tool: {command: node, args: [run.mjs]}
        outputs:
          plan: {type: object}
          packet: {packet: acme/publish-shape.plan.v1}
        result_as: packet
"#,
        )?;
        fs::create_dir_all(root.join("tests"))?;
        fs::write(
            root.join("tests/smoke.yaml"),
            r#"name: smoke
method: main
inputs:
  helper: ./fixtures/helper.mjs
expect:
  status: sealed
"#,
        )?;
        fs::write(
            root.join("run.mjs"),
            "console.log(JSON.stringify({plan: {}}))\n",
        )?;
        fs::create_dir_all(root.join("tools/example/echo"))?;
        fs::write(
            root.join("tools/example/echo/manifest.json"),
            r#"{
  "schema": "runx.tool.manifest.v1",
  "name": "example.echo",
  "process": {
    "command": "node",
    "args": ["./src/run.mjs"]
  }
}
"#,
        )?;
        fs::create_dir_all(root.join("tools/example/echo/src"))?;
        fs::write(
            root.join("tools/example/echo/src/run.mjs"),
            "import { echo } from './echo.mjs';\nprocess.stdout.write(echo());\n",
        )?;
        fs::write(
            root.join("tools/example/echo/src/echo.mjs"),
            "export const echo = () => '{}';\n",
        )?;
        fs::write(root.join("notes.txt"), "not published\n")?;
        fs::write(root.join(".env"), "SECRET=not-published\n")?;
        fs::create_dir_all(root.join("references"))?;
        fs::write(root.join("references/operator.md"), "# Operator\n")?;
        fs::create_dir_all(root.join("fixtures"))?;
        fs::write(root.join("fixtures/helper.mjs"), "console.log('helper')\n")?;
        fs::create_dir_all(root.join("context/review"))?;
        fs::write(
            root.join("context/review/SKILL.md"),
            "---\nname: review-context\ndescription: Review context.\n---\n# Review\n\n## Agent task: context\n\nContext.\n",
        )?;
        fs::write(
            root.join("context/review/run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  context:\n    steps:\n      - id: context\n        agent: context\n",
        )?;
        fs::create_dir_all(root.join("packets"))?;
        fs::write(
            root.join("packets/plan.v1.schema.json"),
            test_packet("acme/publish-shape.plan.v1"),
        )?;

        let package = prepare_registry_publish_package(RegistryPublishPackageRequest {
            subject: root.to_str().ok_or("temporary path is not UTF-8")?,
            env: &BTreeMap::new(),
            cwd: root,
        })?;
        let paths = package
            .package_files()
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>();
        assert!(paths.contains(&"run.mjs"));
        assert!(paths.contains(&"references/operator.md"));
        assert!(paths.contains(&"context/review/SKILL.md"));
        assert!(paths.contains(&"context/review/run.yaml"));
        assert!(paths.contains(&"packets/plan.v1.schema.json"));
        assert!(!paths.contains(&"notes.txt"));
        assert!(!paths.contains(&".env"));
        assert!(paths.contains(&"fixtures/helper.mjs"));
        assert!(paths.contains(&"tools/example/echo/manifest.json"));
        assert!(paths.contains(&"tools/example/echo/src/run.mjs"));
        assert!(paths.contains(&"tools/example/echo/src/echo.mjs"));

        let test_path = package
            .test
            .as_ref()
            .ok_or("staged test missing")?
            .path()
            .to_path_buf();
        assert!(test_path.join("fixtures/helper.mjs").is_file());
        drop(package);
        assert!(!test_path.exists());
        Ok(())
    }

    #[test]
    fn publish_test_preserves_local_sibling_closure() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        fs::write(temp.path().join("pnpm-workspace.yaml"), "packages: []\n")?;
        let skills = temp.path().join("skills");
        let root = skills.join("root");
        let sibling = skills.join("sibling");
        fs::create_dir_all(&root)?;
        fs::create_dir_all(&sibling)?;
        fs::write(
            root.join("SKILL.md"),
            "---\nname: root\ndescription: Root fixture.\n---\n# Root\n",
        )?;
        fs::write(
            root.join("run.yaml"),
            r#"minimum_runx: 0.12.0
methods:
  main:
    result_from: [sibling]
    steps:
      - id: sibling
        skill: ../sibling
        outputs:
          sibling_packet: {packet: acme/root.sibling.v1}
        result_as: sibling_packet
"#,
        )?;
        fs::create_dir_all(root.join("tests"))?;
        fs::write(
            root.join("tests/sibling.yaml"),
            r#"name: sibling
method: main
inputs: {}
expect:
  status: sealed
"#,
        )?;
        fs::write(
            sibling.join("SKILL.md"),
            "---\nname: sibling\ndescription: Sibling fixture.\n---\n# Sibling\n\n## Agent task: verify\n\nVerify.\n",
        )?;
        fs::write(
            sibling.join("run.yaml"),
            r#"minimum_runx: 0.12.0
default_method: default
methods:
  default:
    result_from: [digest]
    steps:
      - id: digest
        tool: data.digest
        inputs:
          value: sibling
  verify:
    inputs:
      provider_operation:
        packet: acme/provider.operation.v1
    steps:
      - id: verify
        agent: verify
        inputs:
          provider_operation: $input.provider_operation
        outputs:
          verification: {type: object, packet: acme/sibling.verification.v1}
"#,
        )?;
        // The sibling reads a packet a third workspace package owns, and
        // owns its own; a workspace build output is never a packet source.
        let provider = skills.join("provider");
        fs::create_dir_all(provider.join("packets"))?;
        fs::write(
            provider.join("SKILL.md"),
            "---\nname: provider\ndescription: Provider fixture.\n---\n# Provider\n",
        )?;
        fs::write(
            provider.join("packets/operation.v1.schema.json"),
            test_packet("acme/provider.operation.v1"),
        )?;
        fs::create_dir_all(sibling.join("packets"))?;
        fs::write(
            sibling.join("packets/verification.v1.schema.json"),
            test_packet("acme/sibling.verification.v1"),
        )?;
        fs::create_dir_all(root.join("packets"))?;
        fs::write(
            root.join("packets/sibling.v1.schema.json"),
            test_packet("acme/root.sibling.v1"),
        )?;

        let package = prepare_registry_publish_package(RegistryPublishPackageRequest {
            subject: root.to_str().ok_or("temporary path is not UTF-8")?,
            env: &BTreeMap::new(),
            cwd: &root,
        })?;
        let package_paths = package
            .package_files()
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>();
        assert!(package_paths.contains(&"runx.package.json"));
        assert!(package_paths.contains(&"packets/sibling.v1.schema.json"));
        assert!(package_paths.contains(&"dependencies/1/SKILL.md"));
        assert!(package_paths.contains(&"dependencies/1/run.yaml"));
        assert!(package_paths.contains(&"dependencies/1/packets/verification.v1.schema.json"));
        assert!(
            package_paths
                .contains(&"dependencies/1/packets/acme/provider/operation.v1.schema.json")
        );
        assert!(
            !package_paths
                .iter()
                .any(|path| path.contains("provider/SKILL.md"))
        );
        let test_path = package.test.as_ref().ok_or("staged test missing")?.path();
        assert!(test_path.join("dependencies/1/SKILL.md").is_file());
        assert!(test_path.join("dependencies/1/run.yaml").is_file());
        assert!(test_path.join("packets/sibling.v1.schema.json").is_file());
        let report = package.run_test(&crate::LocalOrchestrator::default(), &BTreeMap::new())?;
        assert_eq!(report.status, "passed");
        assert_eq!(report.case_names, ["sibling"]);
        Ok(())
    }

    /// A test's fixture package publishes inside its package, and its case's
    /// session reaches the connector the package carries, as the case's calls
    /// do: the package binds the connector, and the fixture calls it through
    /// the package.
    #[test]
    fn a_published_fixture_packages_session_reaches_the_connector_its_package_carries()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        fs::write(temp.path().join("pnpm-workspace.yaml"), "packages: []\n")?;
        crate::kernel::connectors::plugin_with_fixture_connectors(temp.path(), &["fixture/forge"]);
        let root = temp.path().join("skills/root");
        fs::create_dir_all(root.join("tests"))?;
        fs::write(
            root.join("SKILL.md"),
            "---\nname: root\ndescription: Root fixture.\n---\n# Root\n",
        )?;
        fs::write(
            root.join("run.yaml"),
            r#"minimum_runx: 0.12.0
methods:
  read:
    steps:
      - id: read
        operation: fixture/forge/issue.read
        inputs: {repository: acme/app, number: 7}
"#,
        )?;
        let flow = root.join("fixtures/flow");
        fs::create_dir_all(&flow)?;
        fs::write(
            flow.join("SKILL.md"),
            "---\nname: flow\ndescription: Flow fixture.\n---\n# Flow\n",
        )?;
        fs::write(
            flow.join("run.yaml"),
            r#"minimum_runx: 0.12.0
visibility: internal
methods:
  run:
    steps:
      - id: read
        skill: ../..#read
"#,
        )?;
        // The signed-in forge CLI, as far as a session needs it: a token.
        let bin = root.join("fixtures/bin");
        fs::create_dir_all(&bin)?;
        fs::write(
            bin.join("forge"),
            "#!/bin/sh\nif [ \"$1 $2\" = \"auth token\" ]; then echo forge_fixture_token; exit 0; fi\nexit 1\n",
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(bin.join("forge"), fs::Permissions::from_mode(0o755))?;
        }
        fs::write(
            root.join("tests/flow.yaml"),
            r#"name: flow
package: fixtures/flow
setup:
  sessions: [fixture/forge]
env:
  PATH: ../bin:/usr/bin:/bin
providers:
  http:
    - request: {method: GET, url: "https://api.forge.fixture.invalid/user", body: none}
      response:
        status: 200
        headers: {content-type: application/json}
        body: '{"id": 7, "login": "operator"}'
    - request: {method: GET, url: "https://api.forge.fixture.invalid/repos/acme/app/issues/7", body: none}
      response:
        status: 200
        headers: {content-type: application/json}
        body: '{"number": 7, "title": "A fixture issue"}'
expect:
  status: sealed
"#,
        )?;

        let package = prepare_registry_publish_package(RegistryPublishPackageRequest {
            subject: root.to_str().ok_or("temporary path is not UTF-8")?,
            env: &BTreeMap::new(),
            cwd: &root,
        })?;
        let report = package.run_test(&crate::LocalOrchestrator::default(), &BTreeMap::new())?;
        assert_eq!(report.status, "passed");
        assert_eq!(report.case_names, ["flow"]);
        Ok(())
    }

    #[test]
    fn publication_is_independent_of_workspace_and_dependency_locations()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = tempfile::tempdir()?;
        // On macOS these roots have no common ancestor below the filesystem
        // root. Local dependencies must not require a shared checkout.
        let dependencies = tempfile::tempdir_in(std::env::current_dir()?)?;
        let prepare = |root: &std::path::Path, child: &std::path::Path| {
            fs::create_dir_all(root)?;
            fs::create_dir_all(child)?;
            fs::write(
                root.join("SKILL.md"),
                "---\nname: root\ndescription: Root fixture.\n---\n# Root\n",
            )?;
            fs::write(
                root.join("run.yaml"),
                "minimum_runx: 0.12.0\nmethods:\n  main:\n    steps:\n      - id: child\n        skill: child\n",
            )?;
            fs::write(
                child.join("SKILL.md"),
                "---\nname: child\ndescription: Child fixture.\n---\n# Child\n",
            )?;
            fs::write(
                child.join("run.yaml"),
                "minimum_runx: 0.12.0\nmethods:\n  main:\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs: {value: child}\n",
            )?;
            let roots = std::env::join_paths([child.parent().ok_or("child parent missing")?])?;
            let env = BTreeMap::from([(
                "RUNX_SKILL_ROOTS".to_owned(),
                roots
                    .into_string()
                    .map_err(|_| "skill roots are not UTF-8")?,
            )]);
            Ok::<_, Box<dyn std::error::Error>>(
                prepare_registry_publish_package(RegistryPublishPackageRequest {
                    subject: root.to_str().ok_or("root path is not UTF-8")?,
                    env: &env,
                    cwd: root,
                })?
                .into_parts(),
            )
        };
        let first = prepare(
            &workspace.path().join("private-layout/root"),
            &dependencies.path().join("a/child"),
        )?;
        let relocated = prepare(
            &dependencies.path().join("other-layout/root"),
            &workspace.path().join("z/child"),
        )?;
        assert_eq!(first, relocated);
        assert!(
            first
                .package_files
                .iter()
                .any(|file| file.path == "dependencies/1/SKILL.md")
        );
        assert!(
            first
                .package_files
                .iter()
                .all(|file| !file.path.contains("private-layout"))
        );
        Ok(())
    }

    #[test]
    fn materialized_registry_bundle_repackages_without_drift()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let skills = temp.path().join("skills");
        let root = skills.join("root");
        let sibling = skills.join("sibling");
        fs::create_dir_all(&root)?;
        fs::create_dir_all(&sibling)?;
        fs::write(
            root.join("SKILL.md"),
            "---\nname: root\ndescription: Root fixture.\n---\n# Root\n",
        )?;
        fs::write(
            root.join("run.yaml"),
            r#"minimum_runx: 0.12.0
methods:
  main:
    result_from: [sibling]
    steps:
      - id: sibling
        skill: ../sibling
"#,
        )?;
        fs::create_dir_all(root.join("tests"))?;
        fs::write(
            root.join("tests/sibling.yaml"),
            r#"name: sibling
method: main
inputs: {}
expect: {status: sealed}
"#,
        )?;
        fs::write(
            sibling.join("SKILL.md"),
            "---\nname: sibling\ndescription: Sibling fixture.\n---\n# Sibling\n",
        )?;
        fs::write(
            sibling.join("run.yaml"),
            r#"minimum_runx: 0.12.0
methods:
  default:
    result_from: [digest]
    steps:
      - id: digest
        tool: data.digest
        inputs: {value: sibling}
"#,
        )?;

        let first = prepare_registry_publish_package(RegistryPublishPackageRequest {
            subject: root.to_str().ok_or("temporary path is not UTF-8")?,
            env: &BTreeMap::new(),
            cwd: &root,
        })?
        .into_parts();
        let staged = temp.path().join("staged");
        fs::create_dir_all(&staged)?;
        fs::write(staged.join("SKILL.md"), &first.markdown)?;
        fs::write(
            staged.join("run.yaml"),
            first
                .profile_document
                .as_deref()
                .ok_or("profile document missing")?,
        )?;
        for file in &first.package_files {
            let path = staged.join(&file.path);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(path, &file.content)?;
        }

        let second = prepare_registry_publish_package(RegistryPublishPackageRequest {
            subject: staged.to_str().ok_or("temporary path is not UTF-8")?,
            env: &BTreeMap::new(),
            cwd: &staged,
        })?
        .into_parts();

        assert_eq!(second, first);
        Ok(())
    }

    #[test]
    fn packet_input_schema_is_materialized_into_registry_bundle()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        fs::write(temp.path().join("pnpm-workspace.yaml"), "packages: []\n")?;
        let root = temp.path().join("skills/packet-consumer");
        fs::create_dir_all(&root)?;
        fs::write(
            root.join("SKILL.md"),
            "---\nname: packet-consumer\ndescription: Packet consumer fixture.\n---\n# Consumer\n\n## Agent task: inspect\n\nInspect.\n",
        )?;
        fs::write(
            root.join("run.yaml"),
            r#"minimum_runx: 0.12.0
methods:
  inspect:
    inputs:
      plan:
        packet: acme/planner.input_plan.v1
    examples:
      - plan: {operation: inspect}
    steps:
      - id: inspect
        agent: inspect
        inputs:
          plan: $input.plan
"#,
        )?;
        let owner = temp.path().join("skills/planner/packets");
        fs::create_dir_all(&owner)?;
        let input_plan = |operation: &str| {
            format!(
                r#"{{"$id":"https://schemas.runx.ai/packages/acme/planner/input-plan/v1.json","x-runx-packet-id":"acme/planner.input_plan.v1","type":"object","required":["operation"],"properties":{{"operation":{{"const":"{operation}"}}}},"additionalProperties":false}}"#
            )
        };
        fs::write(
            owner.join("input_plan.v1.schema.json"),
            input_plan("inspect"),
        )?;

        let loaded = crate::load_validated_skill_package(&root)?;
        fs::write(
            owner.join("input_plan.v1.schema.json"),
            input_plan("mutate"),
        )?;
        let package = prepare_loaded_package(&loaded, &BTreeMap::new(), temp.path())?;

        // The bundle carries the bytes admitted at load, pinned under the
        // owner's name, and no core packet.
        assert!(package.package_files().iter().any(|file| {
            file.path == "packets/acme/planner/input_plan.v1.schema.json"
                && file.content.contains(r#""const":"inspect""#)
        }));
        assert_eq!(
            package
                .package_files()
                .iter()
                .filter(|file| file.path.starts_with("packets/"))
                .count(),
            1
        );
        Ok(())
    }

    #[test]
    fn declared_packet_without_schema_fails_before_publish()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fs::write(
            root.join("SKILL.md"),
            "---\nname: missing-packet\ndescription: Missing packet fixture.\n---\n# Missing\n",
        )?;
        fs::write(
            root.join("run.yaml"),
            r#"minimum_runx: 0.12.0
methods:
  main:
    steps:
      - id: main
        tool: {command: node, args: [run.mjs]}
        outputs:
          plan: {type: object}
          packet: {packet: acme/missing-packet.plan.v1}
        result_as: packet
"#,
        )?;
        fs::write(
            root.join("run.mjs"),
            "console.log(JSON.stringify({plan: {}}))\n",
        )?;

        let error = prepare_registry_publish_package(RegistryPublishPackageRequest {
            subject: root.to_str().ok_or("temporary path is not UTF-8")?,
            env: &BTreeMap::new(),
            cwd: root,
        })
        .err()
        .ok_or("missing packet schema must fail")?;
        assert!(error.to_string().contains("was not found"));
        Ok(())
    }

    const ACME_OPS: &str = r#"schema: runx.connector.v1
name: acme-ops
title: Acme Ops
description: Syncs Acme items.
category: dev-tools
auth: {none: {}}
placements: {local: {auth: [none]}}
operations:
  item.sync:
    description: Sync an item.
    verb: read
    scopes: [item.read]
    target: {template: "acme://items"}
    implementation:
      process:
        tool: acme.sync
"#;
    const ACME_SYNC_MANIFEST: &str = r#"{"schema": "runx.tool.manifest.v1", "name": "acme.sync", "version": "0.1.0", "description": "Syncs.", "process": {"command": "node", "args": ["./sync.mjs"]}}"#;
    const MARK: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M0 0h24v24H0z" fill="#123456"/></svg>"##;

    /// A plugin repository: `skills/sync` declares the plugin's `acme-ops`
    /// and the official `web`; the plugin also holds `acme-extra`, which the
    /// skill does not declare.
    fn plugin_repository(
        root: &std::path::Path,
    ) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
        let skill = root.join("skills/sync");
        fs::create_dir_all(&skill)?;
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: sync\ndescription: Syncs Acme items.\n---\n# Sync\n\n## Agent task: plan\n\nPlan.\n",
        )?;
        fs::write(
            skill.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  main:\n    steps:\n      - id: plan\n        agent: plan\n        calls:\n          operations: [web/page.read, acme-ops/item.sync]\n",
        )?;
        let connector = root.join("connectors/acme-ops");
        fs::create_dir_all(connector.join("tools/acme/sync"))?;
        fs::write(connector.join("connector.yaml"), ACME_OPS)?;
        fs::write(
            connector.join("tools/acme/sync/manifest.json"),
            ACME_SYNC_MANIFEST,
        )?;
        fs::write(
            connector.join("tools/acme/sync/sync.mjs"),
            "process.stdout.write('{}');\n",
        )?;
        fs::write(connector.join("README.md"), "# Acme Ops\n")?;
        fs::write(connector.join("mark.svg"), MARK)?;
        fs::write(connector.join("notes.txt"), "not shipped\n")?;
        let extra = root.join("connectors/acme-extra");
        fs::create_dir_all(extra.join("tools/acme/sync"))?;
        fs::write(
            extra.join("tools/acme/sync/manifest.json"),
            ACME_SYNC_MANIFEST,
        )?;
        fs::write(
            extra.join("tools/acme/sync/sync.mjs"),
            "process.stdout.write('[]');\n",
        )?;
        fs::write(
            extra.join("connector.yaml"),
            ACME_OPS
                .replace("name: acme-ops", "name: acme-extra")
                .replace("title: Acme Ops", "title: Acme Extra"),
        )?;
        Ok(skill)
    }

    fn package_at(
        dir: &std::path::Path,
    ) -> Result<super::RegistryPublishPackageParts, Box<dyn std::error::Error>> {
        Ok(
            prepare_registry_publish_package(RegistryPublishPackageRequest {
                subject: dir.to_str().ok_or("temporary path is not UTF-8")?,
                env: &BTreeMap::new(),
                cwd: dir,
            })?
            .into_parts(),
        )
    }

    #[test]
    fn a_package_ships_external_connectors_and_uses_native_capabilities()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let skill = plugin_repository(temp.path())?;
        let package = package_at(&skill)?;

        let files = package
            .package_files
            .iter()
            .map(|file| (file.path.as_str(), file.content.as_str()))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(
            files.get("connectors/acme-ops/connector.yaml"),
            Some(&ACME_OPS)
        );
        assert_eq!(
            files.get("connectors/acme-ops/tools/acme/sync/manifest.json"),
            Some(&ACME_SYNC_MANIFEST)
        );
        assert!(files.contains_key("connectors/acme-ops/tools/acme/sync/sync.mjs"));
        assert_eq!(
            files.get("connectors/acme-ops/README.md"),
            Some(&"# Acme Ops\n")
        );
        assert_eq!(files.get("connectors/acme-ops/mark.svg"), Some(&MARK));
        // Only external connectors are shipped; native capabilities stay in
        // the binary and remain visible in the inspection metadata.
        assert!(!files.contains_key("connectors/acme-ops/notes.txt"));
        assert!(
            !files
                .keys()
                .any(|path| path.starts_with("connectors/acme/acme-extra/"))
        );
        assert!(!files.keys().any(|path| path.starts_with("connectors/web/")));

        let scope = crate::ConnectorScope::at(&skill)?;
        let acme = scope.connector("acme-ops")?;
        let web = scope.connector("web")?;
        let expected = |connector: &crate::kernel::connectors::LoadedConnector| {
            runx_contracts::connector::connector_digest(
                &connector.manifest_digest,
                connector
                    .tools
                    .iter()
                    .map(|(name, tool)| (name.as_str(), &tool.digest)),
                connector.service.as_ref().map(|service| &service.digest),
            )
        };
        assert_eq!(
            package.metadata.connectors,
            vec![
                super::super::RegistryConnectorMetadata {
                    connector: acme.name.clone(),
                    version: super::prepare_registry_connector_package(
                        &temp.path().join("connectors/acme-ops")
                    )?
                    .version,
                    manifest_digest: acme.manifest_digest.clone(),
                    connector_digest: expected(&acme)?,
                    runtime_capability: false,
                    operations: vec!["item.sync".to_owned()],
                },
                super::super::RegistryConnectorMetadata {
                    connector: web.name.clone(),
                    version: package
                        .metadata
                        .connectors
                        .iter()
                        .find(|binding| binding.connector == "web")
                        .ok_or("web binding missing")?
                        .version
                        .clone(),
                    manifest_digest: web.manifest_digest.clone(),
                    connector_digest: expected(&web)?,
                    runtime_capability: true,
                    operations: vec!["page.read".to_owned()],
                },
            ]
        );
        // A tool is part of the connector's identity, beyond its manifest.
        let extra = scope.connector("acme-extra")?;
        assert_ne!(expected(&acme)?, expected(&extra)?);
        Ok(())
    }

    #[test]
    fn a_pinned_runtime_name_revision_survives_portable_export()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::kernel::connectors::{ConnectorOrigin, embedded_manifest, load_installed};

        let temp = tempfile::tempdir()?;
        let work = temp.path().join("work");
        let project = temp.path().join("project");
        fs::create_dir_all(&work)?;
        let env = BTreeMap::from([(
            crate::paths::RUNX_PROJECT_DIR_ENV.to_owned(),
            project.to_string_lossy().into_owned(),
        )]);
        let native = crate::ConnectorScope::runtime_capabilities()?
            .into_iter()
            .find(|connector| connector.name.as_str() == "web")
            .ok_or("the web runtime capability is missing")?;
        let installed = crate::RunxPaths::resolve(&env, &work)
            .added_connectors()
            .join("web/revision");
        fs::create_dir_all(&installed)?;
        let mut manifest: serde_json::Value = runx_parser::parse_yaml_document(
            embedded_manifest(&native).ok_or("native manifest missing")?,
        )?;
        manifest["description"] =
            serde_json::Value::String("An explicitly pinned revision.".into());
        fs::write(
            installed.join("connector.yaml"),
            serde_json::to_string(&manifest)?,
        )?;
        let snapshot = load_installed(&installed)?;
        assert!(!snapshot.is_runtime_capability()?);
        fs::write(
            work.join("SKILL.md"),
            "---\nname: pinned\ndescription: Read a page.\n---\n# Pinned\n\n## Agent task: plan\n\nPlan.\n",
        )?;
        fs::write(
            work.join("run.yaml"),
            format!(
                "minimum_runx: 0.12.0\nconnectors:\n  web:\n    manifest_digest: {}\nmethods:\n  main:\n    steps:\n      - id: plan\n        agent: plan\n        calls:\n          operations: [web/page.read]\n",
                snapshot.manifest_digest,
            ),
        )?;
        let first = prepare_registry_publish_package(RegistryPublishPackageRequest {
            subject: work.to_str().ok_or("path is not UTF-8")?,
            env: &env,
            cwd: &work,
        })?
        .into_parts();
        assert!(!first.metadata.connectors[0].runtime_capability);
        assert!(
            first
                .package_files
                .iter()
                .any(|file| file.path == "connectors/web/connector.yaml")
        );

        let portable = temp.path().join("portable");
        fs::create_dir_all(&portable)?;
        fs::write(portable.join("SKILL.md"), &first.markdown)?;
        fs::write(
            portable.join("run.yaml"),
            first.profile_document.as_ref().ok_or("profile missing")?,
        )?;
        for file in &first.package_files {
            let path = portable.join(&file.path);
            fs::create_dir_all(path.parent().ok_or("file has no parent")?)?;
            fs::write(path, &file.content)?;
        }
        fs::remove_dir_all(project)?;
        fs::remove_dir_all(work)?;
        let scope = crate::ConnectorScope::at(&portable)?;
        assert_eq!(
            scope.connector("web")?.origin,
            ConnectorOrigin::RuntimeCapability
        );
        let requirement = runx_parser::ConnectorRequirement {
            operations: vec![
                runx_contracts::OperationName::new("page.read").ok_or("invalid operation")?,
            ],
            manifest_digest: Some(snapshot.manifest_digest.clone()),
            choose: None,
            from: Vec::new(),
        };
        assert_eq!(
            scope.requirement("web", &requirement)?.connector_digest,
            snapshot.connector_digest
        );
        assert_eq!(
            scope
                .reachable()?
                .iter()
                .filter(|item| item.name == "web")
                .count(),
            2
        );
        assert_eq!(package_at(&portable)?, first);
        Ok(())
    }

    #[test]
    fn a_packaged_connector_repackages_without_drift_and_without_its_old_plugin()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let skill = plugin_repository(temp.path())?;
        let first = package_at(&skill)?;

        // Staged inside the source plugin, the installed package still reads
        // only its own connectors: its descriptor marks where it ends.
        let staged = temp.path().join("skills/staged");
        fs::create_dir_all(&staged)?;
        fs::write(staged.join("SKILL.md"), &first.markdown)?;
        fs::write(
            staged.join("run.yaml"),
            first.profile_document.as_deref().ok_or("profile missing")?,
        )?;
        for file in &first.package_files {
            let path = staged.join(&file.path);
            fs::create_dir_all(path.parent().ok_or("file has no parent")?)?;
            fs::write(path, &file.content)?;
        }
        fs::remove_dir_all(temp.path().join("connectors/acme-ops"))?;

        let second = package_at(&staged)?;
        assert_eq!(second, first);
        assert!(
            crate::ConnectorScope::at(&staged)?
                .connector("acme-extra")
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn a_plugin_connector_with_a_bad_mark_fails_the_package()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let skill = plugin_repository(temp.path())?;
        fs::write(
            temp.path().join("connectors/acme-ops/mark.svg"),
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><script>alert(1)</script></svg>"#,
        )?;
        let error = package_at(&skill)
            .err()
            .ok_or("a scripted mark must fail the package")?;
        assert!(
            error.to_string().contains("connector acme-ops: mark.svg"),
            "{error}"
        );
        Ok(())
    }

    #[test]
    fn a_declared_operation_the_connector_lacks_fails_the_package()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let skill = plugin_repository(temp.path())?;
        fs::write(
            skill.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  main:\n    steps:\n      - id: plan\n        agent: plan\n        calls:\n          operations: [acme-ops/item.delete]\n",
        )?;
        let error = package_at(&skill)
            .err()
            .ok_or("an undeclared operation must fail the package")?;
        assert!(error.to_string().contains("item.delete"), "{error}");
        Ok(())
    }

    #[test]
    fn a_connector_packages_on_its_own_with_the_digests_a_skill_binds()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let skill = plugin_repository(temp.path())?;
        let connector =
            super::prepare_registry_connector_package(&temp.path().join("connectors/acme-ops"))?;

        let paths = connector
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            paths,
            [
                "README.md",
                "connector.yaml",
                "mark.svg",
                "tools/acme/sync/manifest.json",
                "tools/acme/sync/sync.mjs"
            ]
        );
        assert_eq!(connector.manifest.name.as_str(), "acme-ops");
        let binding = package_at(&skill)?
            .metadata
            .connectors
            .into_iter()
            .find(|binding| binding.connector.as_str() == "acme-ops")
            .ok_or("binding missing")?;
        assert_eq!(connector.manifest_digest, binding.manifest_digest);
        assert_eq!(connector.connector_digest, binding.connector_digest);
        Ok(())
    }

    #[test]
    fn a_connector_source_tree_packages_as_the_connector_it_resolves_to()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/plugins/kernel/connectors/fixture/forge");
        let connector = super::prepare_registry_connector_package(&directory)?;
        let resolved = crate::kernel::connectors::fixture_scope().connector("fixture/forge")?;
        assert_eq!(connector.manifest_digest, resolved.manifest_digest);
        assert_eq!(connector.connector_digest, resolved.connector_digest);
        // The tools shipped are the bytes in the source tree.
        for file in connector
            .files
            .iter()
            .filter(|file| file.path.starts_with("tools/"))
        {
            assert_eq!(
                fs::read_to_string(directory.join(&file.path))?,
                file.content,
                "{}",
                file.path
            );
        }
        assert!(
            connector
                .files
                .iter()
                .any(|file| file.path == "tools/git/push/manifest.json")
        );
        Ok(())
    }
}
