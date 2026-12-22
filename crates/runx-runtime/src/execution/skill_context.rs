use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

use runx_contracts::{ContextEntry, JsonObject, JsonValue};

use crate::RuntimeError;

mod entry;

use entry::{SkillContextEntryInput, insert_string, skill_context_entry};

// Context is an explicit skill-chain dependency, not an inline convenience
// field. Keep one aggregate safety boundary large enough for substantive
// manuals and examples; never truncate an individual skill to make it fit.
const MAX_CONTEXT_SKILLS: usize = 128;
const MAX_CONTEXT_SKILLS_TOTAL_BYTES: usize = 4 * 1024 * 1024;

pub fn load_context_skills(
    step_id: &str,
    workflow_dir: &Path,
    refs: &[String],
    env: &BTreeMap<String, String>,
    created_at: &str,
) -> Result<Vec<ContextEntry>, RuntimeError> {
    load_context_skills_for(step_id, workflow_dir, refs, env, created_at, None, None)
}

pub(crate) fn load_context_skills_for(
    step_id: &str,
    workflow_dir: &Path,
    refs: &[String],
    env: &BTreeMap<String, String>,
    created_at: &str,
    owner: Option<&crate::LoadedSkillPackage>,
    packages: Option<&crate::skill_package::AdmittedPackages>,
) -> Result<Vec<ContextEntry>, RuntimeError> {
    if refs.len() > MAX_CONTEXT_SKILLS {
        return Err(RuntimeError::step_failed(
            step_id.to_owned(),
            format!(
                "context.skills declares {} skills; the maximum is {MAX_CONTEXT_SKILLS}",
                refs.len()
            ),
        ));
    }

    let mut seen = BTreeSet::new();
    let mut total_bytes = 0usize;
    refs.iter()
        .map(|reference| {
            if !seen.insert(reference.as_str()) {
                return Err(RuntimeError::step_failed(step_id.to_owned(), format!("context skill '{reference}' is declared more than once")));
            }
            let entry=load_context_skill(step_id,workflow_dir,reference,env,created_at,owner,packages)?;
            let entry_bytes =
                usize::try_from(entry.origin.size_bytes).map_err(|_| RuntimeError::step_failed(step_id.to_owned(), format!(
                        "context skill '{reference}' size exceeds this platform's address space"
                    )))?;
            total_bytes =
                total_bytes
                    .checked_add(entry_bytes)
                    .ok_or_else(|| RuntimeError::step_failed(step_id.to_owned(), "context.skills total size overflowed".to_owned()))?;
            if total_bytes > MAX_CONTEXT_SKILLS_TOTAL_BYTES {
                return Err(RuntimeError::step_failed(step_id.to_owned(), format!(
                        "context.skills resolved to more than {MAX_CONTEXT_SKILLS_TOTAL_BYTES} bytes"
                    )));
            }
            Ok(entry)
        })
        .collect()
}

fn load_context_skill(
    step_id: &str,
    workflow_dir: &Path,
    reference: &str,
    env: &BTreeMap<String, String>,
    created_at: &str,
    owner: Option<&crate::LoadedSkillPackage>,
    packages: Option<&crate::skill_package::AdmittedPackages>,
) -> Result<ContextEntry, RuntimeError> {
    if runx_parser::registry_ref(reference).is_some() {
        let loaded = registry_guidance(step_id, workflow_dir, reference, env, packages)?;
        return load_context_skill_directory(
            step_id,
            reference,
            &loaded.package_root,
            true,
            env,
            created_at,
            Some(&loaded),
        );
    }
    validate_local_context_ref(step_id, reference)?;
    load_context_skill_directory(
        step_id,
        reference,
        &workflow_dir.join(reference),
        false,
        env,
        created_at,
        owner,
    )
}

/// Registry guidance always comes from the signed installation. A
/// workspace override of an executable reference is a different edge.
pub(crate) fn registry_guidance(
    step_id: &str,
    workflow_dir: &Path,
    reference: &str,
    env: &BTreeMap<String, String>,
    packages: Option<&crate::skill_package::AdmittedPackages>,
) -> Result<std::sync::Arc<crate::LoadedSkillPackage>, RuntimeError> {
    if let Some(packages) = packages {
        let child = packages
            .child(workflow_dir, reference, true)
            .ok_or_else(|| {
                RuntimeError::step_failed(
                    step_id.to_owned(),
                    format!("context skill '{reference}' was not admitted"),
                )
            })?;
        return packages.get(&child.directory);
    }
    let paths = crate::paths::RunxPaths::resolve(env, workflow_dir);
    let directory=crate::execution::workflow::installed_registry_skill(reference,&paths)?.ok_or_else(||RuntimeError::step_failed(
        step_id.to_owned(),
        format!("context skill '{reference}' is not installed in this project; `runx skill` fetches it before the run")
    ))?;
    crate::load_validated_skill_package(&directory).map(std::sync::Arc::new)
}

/// The exact manual selected for this turn, including its verified
/// registry identity when the caller selected an installed skill.
pub(crate) fn plain_skill_guidance(
    package: &crate::LoadedSkillPackage,
    registry: Option<&crate::registry::SignedPackage>,
    env: &BTreeMap<String, String>,
    created_at: &str,
) -> Result<ContextEntry, RuntimeError> {
    package_guidance(
        "skill",
        &package.directory.display().to_string(),
        package,
        registry,
        env,
        created_at,
    )
}

/// Whether the project holds the context skill a registry ref names.
pub(crate) fn registry_holds_context_skill(
    reference: &str,
    env: &BTreeMap<String, String>,
) -> Result<bool, RuntimeError> {
    let paths = crate::paths::RunxPaths::resolve(env, Path::new("."));
    Ok(crate::execution::workflow::installed_registry_skill(reference, &paths)?.is_some())
}

/// A context skill read from a package directory: a local path, or the
/// installed version of a registry ref, which reads only once its signature
/// verifies at the version the ref pins, and keeps the provenance it states.
fn load_context_skill_directory(
    step_id: &str,
    reference: &str,
    skill_dir: &Path,
    installed: bool,
    env: &BTreeMap<String, String>,
    created_at: &str,
    owner: Option<&crate::LoadedSkillPackage>,
) -> Result<ContextEntry, RuntimeError> {
    let package = match owner {
        Some(owner) => owner.guidance(skill_dir)?,
        None => crate::load_validated_skill_package(skill_dir)?,
    };
    let signed = installed
        .then(|| crate::identity::registry_copy_identity(reference, &package, env))
        .transpose()
        .map_err(|reason| RuntimeError::step_failed(step_id.to_owned(), reason))?;
    package_guidance(
        step_id,
        reference,
        &package,
        signed.as_ref(),
        env,
        created_at,
    )
}

fn package_guidance(
    step_id: &str,
    reference: &str,
    package: &crate::LoadedSkillPackage,
    signed: Option<&crate::registry::SignedPackage>,
    env: &BTreeMap<String, String>,
    created_at: &str,
) -> Result<ContextEntry, RuntimeError> {
    let canonical_skill_path = package.package_root.join("SKILL.md");
    let mut data = JsonObject::new();
    insert_string(&mut data, "skill", reference);
    match signed {
        Some(signed) => {
            insert_string(&mut data, "source", "runx-registry");
            insert_string(&mut data, "source_label", "runx registry");
            insert_string(&mut data, "skill_id", &signed.name);
            insert_string(&mut data, "version", &signed.version);
            insert_string(&mut data, "content_digest", &signed.content_digest);
            insert_string(&mut data, "registry_key_id", &signed.key_id);
            insert_string(&mut data, "digest", &package.package.manual_digest);
            if let Some(bundle_digest) = crate::execution::workflow::package_files_digest(package) {
                insert_string(&mut data, "bundle_digest", &bundle_digest);
            }
        }
        None => insert_string(&mut data, "source", "local-path"),
    }
    insert_string(&mut data, "security_boundary", "untrusted-agent-context");
    insert_string(&mut data, "name", &package.package.skill.name);
    if let Some(description) = &package.package.skill.description {
        insert_string(&mut data, "description", description);
    }
    let skill_path_display = canonical_skill_path.to_string_lossy();
    insert_string(&mut data, "path", skill_path_display.as_ref());
    if let Some(profile_relative) = package.profile_path.as_deref() {
        let profile = package
            .package
            .source
            .files
            .get(profile_relative)
            .ok_or_else(|| {
                runx_parser::SkillPackageError::invalid(
                    profile_relative,
                    "validated context profile source is missing",
                )
            })?;
        let profile_path = package.package_root.join(profile_relative);
        insert_string(
            &mut data,
            "profile_path",
            profile_path.to_string_lossy().as_ref(),
        );
        insert_string(
            &mut data,
            "profile_digest",
            &runx_contracts::sha256_prefixed(profile),
        );
    }
    insert_listing(&mut data, package.manifest());
    let entry = manual_context_entry(step_id, reference, env, created_at, &package.package, data)?;
    let manual = package
        .package
        .source
        .files
        .get("SKILL.md")
        .ok_or_else(|| {
            RuntimeError::step_failed(step_id.to_owned(), "missing context manual".to_owned())
        })?;
    super::prepared_skill::verify_prepared_artifact_at_use(
        env,
        &canonical_skill_path,
        Some(manual),
    )?;
    Ok(entry)
}

/// The skill's visibility, category and tags, as its `run.yaml` states them.
fn insert_listing(data: &mut JsonObject, manifest: Option<&runx_parser::SkillMethodManifest>) {
    let Some(manifest) = manifest else {
        return;
    };
    if let Some(visibility) = manifest.visibility {
        insert_string(data, "visibility", visibility.as_str());
    }
    if let Some(category) = &manifest.category {
        insert_string(data, "category", category);
    }
    if !manifest.tags.is_empty() {
        data.insert(
            "tags".to_owned(),
            JsonValue::Array(
                manifest
                    .tags
                    .iter()
                    .cloned()
                    .map(JsonValue::String)
                    .collect(),
            ),
        );
    }
}

/// The context entry of a context skill: its manual, with what describes it,
/// summarised for an index as the skill's name and description.
fn manual_context_entry(
    step_id: &str,
    reference: &str,
    env: &BTreeMap<String, String>,
    created_at: &str,
    package: &runx_parser::ValidatedSkillPackage,
    mut data: JsonObject,
) -> Result<ContextEntry, RuntimeError> {
    insert_string(&mut data, "content_kind", "skill-manual");
    insert_string(&mut data, "manual_digest", &package.manual_digest);
    insert_string(&mut data, "content", &package.manual_markdown);
    let skill = &package.skill;
    let summary = match &skill.description {
        Some(description) => format!("Context skill {}: {description}", skill.name),
        None => format!("Context skill {}", skill.name),
    };
    let canonical = runx_contracts::canonical_stable_json(&JsonValue::Object(data.clone()))
        .map_err(|error| RuntimeError::ReceiptInvalid {
            message: format!("skill context artifact could not be canonicalized: {error}"),
        })?;
    let digest = runx_contracts::sha256_prefixed(canonical.as_bytes());
    skill_context_entry(SkillContextEntryInput {
        step_id,
        reference,
        env,
        created_at,
        digest: &digest,
        size_bytes: canonical.len() as u64,
        summary,
        data,
    })
}

fn validate_local_context_ref(step_id: &str, reference: &str) -> Result<(), RuntimeError> {
    if reference.trim().is_empty() {
        return Err(RuntimeError::step_failed(
            step_id.to_owned(),
            "context skill ref must not be empty".to_owned(),
        ));
    }
    let path = Path::new(reference);
    if path.is_absolute() {
        return Err(RuntimeError::step_failed(
            step_id.to_owned(),
            format!("context skill '{reference}' must be a relative path or registry ref"),
        ));
    }
    for component in path.components() {
        match component {
            Component::ParentDir => {
                return Err(RuntimeError::step_failed(
                    step_id.to_owned(),
                    format!("context skill '{reference}' must not contain '..'"),
                ));
            }
            Component::Normal(name) if name == "workflow" => {
                return Err(RuntimeError::step_failed(
                    step_id.to_owned(),
                    format!("context skill '{reference}' must not target workflow stages"),
                ));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(RuntimeError::step_failed(
                    step_id.to_owned(),
                    format!("context skill '{reference}' must be a relative path"),
                ));
            }
            Component::CurDir | Component::Normal(_) => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::validate_local_context_ref;

    /// A skill's stages live in its `workflow/` folder, so a local context ref
    /// into it is refused, and the folder's old name is a plain path now.
    #[test]
    fn a_local_context_ref_never_loads_a_workflow_stage() -> Result<(), String> {
        let refused = match validate_local_context_ref("apply", "workflow/plan") {
            Ok(()) => return Err("a context ref into workflow/ was accepted".to_owned()),
            Err(error) => error.to_string(),
        };
        assert!(
            refused.contains("context skill 'workflow/plan' must not target workflow stages"),
            "{refused}"
        );
        validate_local_context_ref("apply", "rubric/plan").map_err(|error| error.to_string())
    }
}
