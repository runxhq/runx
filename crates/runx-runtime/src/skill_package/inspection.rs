mod closure;
mod method;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use runx_contracts::{
    EnvironmentReadiness, EnvironmentReadinessStatus, InspectionReadiness,
    InspectionReadinessStatus, InspectionResume, JsonObject, JsonValue, MethodInspectionEntry,
    SkillInspection, SkillInspectionSchema, SkillInspectionStatus,
};
use runx_parser::{Operand, Source, StepKind, ToolTarget, WorkflowStep};

use super::LoadedSkillPackage;
pub use closure::Fixtures;
pub(crate) use closure::RegistryReferenceScope;
use closure::inspect_local_closure;
use closure::unheld_registry_refs;
pub(super) use closure::{Admission, ClosureInspector};
pub(crate) use closure::{CaseClosureTarget, LocalClosure};
use closure::{UnheldRegistryRefs, inspect_closures, inspect_method_closure};
use method::{fixture_examples, inspect_method};
use thiserror::Error;

use crate::RuntimeError;

#[derive(Debug, Error)]
pub enum SkillInspectionError {
    #[error("connector execution binding is invalid: {0}")]
    ConnectorBinding(String),
    /// The loop the package ships isn't one.
    #[error("{0}")]
    ShippedLoop(#[from] crate::loop_file::LoopFileError),
    #[error(transparent)]
    Runtime(Box<RuntimeError>),
    #[error("skill has no method '{method}'")]
    MethodNotFound { method: String },
    #[error("method manifest is unavailable")]
    ManifestUnavailable,
    #[error("native closure omitted method {method}")]
    ClosureMissing { method: String },
    #[error("native closure {problem} for method {method}")]
    ClosureInvalid {
        method: String,
        problem: &'static str,
    },
    #[error("skill package digest mismatch: expected {expected}, received {received}")]
    PackageDigestMismatch { expected: String, received: String },
    #[error("native closure for method {method} is not fully bound")]
    ClosureNotFullyBound { method: String },
    #[error(
        "skill closure digest mismatch: restore the original skill and connector versions before continuing (expected {expected}, received {received})"
    )]
    ClosureDigestMismatch { expected: String, received: String },
    #[error("sub-skill {path} has no executable manifest")]
    SubSkillManifestMissing { path: PathBuf },
    #[error("sub-skill {path} has no selected method {method}")]
    SubSkillNamedMethodMissing { path: PathBuf, method: String },
    #[error("workflow source omitted its validated workflow")]
    WorkflowMissing,
    #[error("canonicalizing {label} {path}: {source}")]
    Canonicalize {
        label: &'static str,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("sub-skill reference {reference} escapes the inspected closure")]
    ProfileEscape { reference: String },
    /// Who a package is could not be settled: a signature that fails, a copy
    /// that is not what its reference names, or two packages as one.
    #[error("{0}")]
    Identity(String),
    #[error("{context}: {source}")]
    Json {
        context: &'static str,
        #[source]
        source: serde_json::Error,
    },
}

impl From<RuntimeError> for SkillInspectionError {
    fn from(error: RuntimeError) -> Self {
        Self::Runtime(Box::new(error))
    }
}

/// Project one already-validated package into the stable operator inspection
/// envelope. No source document is reparsed here. Registry dependencies are
/// resolved only when the caller supplies an admitted runtime environment.
pub fn inspect_skill_package(
    skill_path: &Path,
    selected_method: Option<&str>,
    env: Option<&BTreeMap<String, String>>,
) -> Result<SkillInspection, SkillInspectionError> {
    let loaded = super::load_validated_skill_package(skill_path)?;
    inspect_loaded_skill_package(loaded, selected_method, env)
}

/// A package's inspection as a caller reads it before running it: with how
/// ready its selected method is to run here, under `authority`, by each
/// connector operation it may call and the environment it reads.
pub fn inspect_skill_readiness(
    skill_path: &Path,
    selected_method: Option<&str>,
    inputs: Option<&JsonObject>,
    authority: Option<&crate::RunAuthority>,
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Result<SkillInspection, SkillInspectionError> {
    let mut inspection = inspect_skill_package(skill_path, selected_method, Some(env))?;
    let Some(environment) = inspection
        .method
        .as_ref()
        .map(|method| method.environment.clone())
    else {
        return Ok(inspection);
    };
    let (readiness, ready) =
        connector_readiness(skill_path, selected_method, inputs, authority, env, cwd)?;
    if !readiness.is_empty() {
        inspection.readiness = Some(InspectionReadiness {
            status: if ready {
                InspectionReadinessStatus::Ready
            } else {
                InspectionReadinessStatus::NeedsConnectorSetup
            },
        });
        inspection.connector_readiness = readiness;
    }
    if let Some(readiness) = environment_readiness(&environment, env) {
        if readiness.status != EnvironmentReadinessStatus::Ready {
            inspection.readiness = Some(InspectionReadiness {
                status: InspectionReadinessStatus::NeedsEnvironment,
            });
        }
        inspection.environment = Some(readiness);
    }
    Ok(inspection)
}

/// The environment a method reads, by name and availability, never by
/// value; none when it reads none.
fn environment_readiness(
    environment: &runx_contracts::EnvironmentRequirements,
    env: &BTreeMap<String, String>,
) -> Option<EnvironmentReadiness> {
    if environment.is_empty() {
        return None;
    }
    let variables = crate::environment_requirement_statuses(environment, env);
    let missing = variables
        .iter()
        .filter(|status| status.required && !status.available)
        .map(|status| status.name.clone())
        .collect::<Vec<_>>();
    Some(EnvironmentReadiness {
        status: if missing.is_empty() {
            EnvironmentReadinessStatus::Ready
        } else {
            EnvironmentReadinessStatus::NeedsEnvironment
        },
        variables,
        missing,
    })
}

/// The readiness of each connector operation a run of the selected method may
/// call, its child skills' included, projected by the kernel from the
/// instances and evidence present for `cwd`, under the authority a host would
/// start the run with.
pub fn inspect_connector_readiness(
    skill_path: &Path,
    selected_method: Option<&str>,
    inputs: Option<&JsonObject>,
    authority: Option<&crate::RunAuthority>,
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Result<Vec<runx_contracts::Readiness>, SkillInspectionError> {
    connector_readiness(skill_path, selected_method, inputs, authority, env, cwd)
        .map(|(operations, _)| operations)
}

/// Project each method under its own caller chain. A slot can serve an
/// operation when one of its choices can; readiness in another method
/// never covers a refusal here.
fn connector_readiness(
    skill_path: &Path,
    selected_method: Option<&str>,
    inputs: Option<&JsonObject>,
    authority: Option<&crate::RunAuthority>,
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Result<(Vec<runx_contracts::Readiness>, bool), SkillInspectionError> {
    let loaded = Arc::new(super::load_validated_skill_package(skill_path)?);
    let Some(method) =
        inspected_method(loaded.manifest(), selected_method)?.map(|method| method.name.clone())
    else {
        return Ok((Vec::new(), true));
    };
    let root_directory = loaded.directory.clone();
    let root_method = method.clone();
    // The packages a call is made from, as a run would chain them: the root,
    // then a child that is a package of its own, signed or bundled. Code a
    // package incorporates is that package's.
    let identity = |package: &crate::LoadedSkillPackage| {
        crate::identity::skill_identity(package, env).map_err(SkillInspectionError::Identity)
    };
    let link = |identity: &crate::identity::PackageIdentity,
                package: &crate::LoadedSkillPackage| {
        crate::identity::ChainLink::of(identity, package).map_err(SkillInspectionError::Identity)
    };
    let root = link(&identity(&loaded)?, &loaded)?;
    // The run's authority resolves once, where the root starts, as its
    // admission does; every package's calls are checked against that.
    let authority = authority
        .cloned()
        .map(|authority| {
            crate::kernel::admission::resolved_authority(authority, &root_directory, env, cwd)
        })
        .transpose()
        .map_err(|message| {
            SkillInspectionError::Runtime(Box::new(RuntimeError::failed(
                "connectors".to_owned(),
                message,
            )))
        })?;
    let authority = authority.as_ref();
    let mut readiness = Vec::new();
    let mut ready = true;
    for (package, method) in
        closure::inspect_method_closure_methods(Arc::clone(&loaded), &method, env)?
    {
        let mut chain = vec![root.clone()];
        if package.package_root != loaded.package_root {
            let own = identity(&package)?;
            if !own.is_project() {
                chain.push(link(&own, &package)?);
            }
        }
        let Some(manifest) = package.manifest() else {
            continue;
        };
        let Some(method) = manifest.methods.get(&method) else {
            continue;
        };
        let unknown = JsonObject::new();
        let known = if package.directory == root_directory && method.name == root_method {
            inputs
        } else {
            None
        };
        let workflow = crate::execution::workflow::bind_known_inputs(
            method.workflow.clone(),
            known.unwrap_or(&unknown),
        )?;
        let projected = crate::kernel::admission::skill_readiness(
            &package.directory,
            &method_requirements(&manifest.connectors, &workflow.steps),
            &workflow.steps,
            authority,
            &chain,
            env,
            cwd,
            "inspection",
        )
        .map_err(|message| {
            SkillInspectionError::Runtime(Box::new(RuntimeError::failed(
                "connectors".to_owned(),
                message,
            )))
        })?;
        let mut required = BTreeMap::new();
        for operation in &projected {
            let any = required
                .entry((&operation.requirement, &operation.operation))
                .or_insert(false);
            *any |= operation.ready;
        }
        ready &= required.values().all(|any| *any);
        for operation in projected {
            if !readiness.contains(&operation) {
                readiness.push(operation);
            }
        }
    }
    Ok((readiness, ready))
}

/// Setup known before the method starts, including whether a host that
/// drives it needs a model to work its known turns.
#[derive(Default)]
pub struct LaunchSetup {
    pub requirements: Vec<runx_contracts::SetupRequirement>,
    pub needs_model: bool,
    /// Local agent methods and the packages selecting their models.
    pub model_methods: BTreeSet<(String, String)>,
    pub connections: runx_contracts::admission::ConnectionSelections,
}

/// A scheduled method's known setup requirements. Calls behind a
/// condition that depends on earlier work are evaluated when reached.
pub fn launch_setup(
    skill_path: &Path,
    selected_method: &str,
    inputs: &JsonObject,
    authority: Option<&crate::RunAuthority>,
    env: &BTreeMap<String, String>,
    cwd: &Path,
    launch: (bool, Option<&crate::registry::SignedPackage>),
) -> Result<LaunchSetup, SkillInspectionError> {
    let (activating, registry) = launch;
    let loaded = super::load_validated_skill_package(skill_path)?;
    let manifest = loaded
        .manifest()
        .ok_or(SkillInspectionError::ManifestUnavailable)?;
    let method = inspected_method(Some(manifest), Some(selected_method))?
        .ok_or(SkillInspectionError::ManifestUnavailable)?;
    method
        .require_launch(runx_contracts::views::SkillLaunch::Loop)
        .map_err(|why| RuntimeError::failed("launch".to_owned(), why))?;
    // Person actions inherit only what the loop file supplied. Each
    // method materializes its own defaults and constraints independently.
    let explicit = inputs;
    let inputs = crate::input_contract::materialize_complete_method_inputs(
        &method.inputs,
        &method.input_constraints,
        inputs,
    )
    .map_err(|error| error.into_runtime_error())?;
    crate::identity::check_registry(&loaded, registry, env)
        .map_err(SkillInspectionError::Identity)?;
    let purchased = method.offer.is_some() && registry.is_some();
    let method_name = method.name.clone();
    let loaded = Arc::new(loaded);
    // Only the purchased method runs at its seller. A required free
    // action still runs in the buyer's workspace.
    let mut setup = if purchased {
        LaunchSetup::default()
    } else {
        project_launch_setup(
            &loaded,
            &method_name,
            &inputs,
            authority,
            env,
            cwd,
            (None, false, activating),
        )?
    };
    if activating {
        let manifest = loaded
            .manifest()
            .ok_or(SkillInspectionError::ManifestUnavailable)?;
        let method = &manifest.methods[&method_name];
        for prerequisite in &method.prerequisites {
            let runx_contracts::MethodPrerequisite::LoopAction { method } = prerequisite else {
                continue;
            };
            let action = &manifest.methods[method.as_str()];
            let inherited = explicit
                .iter()
                .filter(|(name, _)| action.inputs.contains_key(*name))
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect();
            let inherited = crate::input_contract::materialize_complete_method_inputs(
                &action.inputs,
                &action.input_constraints,
                &inherited,
            )
            .map_err(|error| error.into_runtime_error())?;
            if registry.is_some() && action.offer.is_some() {
                // A required purchase inherits the buyer's inputs, never
                // the connections or environment of the offered body.
                continue;
            }
            let missing = unheld_registry_refs(
                Arc::clone(&loaded),
                env,
                RegistryReferenceScope::Run(Some(method.as_str())),
            )?;
            if let Some(reference) = missing.first() {
                return Err(RuntimeError::failed(
                    method.to_string(),
                    format!("required loop action needs {reference} installed before starting"),
                )
                .into());
            }
            let action_setup = project_launch_setup(
                &loaded,
                method.as_str(),
                &inherited,
                authority,
                env,
                cwd,
                (None, true, true),
            )?;
            setup.model_methods.extend(action_setup.model_methods);
            setup.requirements.extend(action_setup.requirements);
            setup.connections.extend(action_setup.connections);
        }
        runx_contracts::admission::group_setup_requirements(&mut setup.requirements);
    }
    Ok(setup)
}

/// The setup a launch of `method` needs, through the skills its steps run.
/// `binding` holds the packages the run admitted, whether the method is an
/// action the launch requires, and whether setup also
/// follows the skills a turn or script declares in its `calls`: an
/// activation does, so a loop starts with all it may need, and a run's
/// start and a wake don't, since a call's missing connection waits at the
/// call.
pub(crate) fn project_launch_setup(
    loaded: &Arc<LoadedSkillPackage>,
    method: &str,
    inputs: &JsonObject,
    authority: Option<&crate::RunAuthority>,
    env: &BTreeMap<String, String>,
    cwd: &Path,
    binding: (Option<&super::AdmittedPackages>, bool, bool),
) -> Result<LaunchSetup, SkillInspectionError> {
    let mut setup = Vec::new();
    let mut connections = runx_contracts::admission::ConnectionSelections::new();
    let mut model_methods = BTreeSet::new();
    let (packages, required_action, declared_calls) = binding;
    let mut projected_calls = BTreeSet::new();
    // The run's delegations resolve once, where the root starts, as the
    // run's admission resolves them: a child package's scope holds only its
    // own connectors, so it never resolves the root's.
    let resolved = authority
        .filter(|authority| {
            authority
                .delegations
                .iter()
                .any(|delegation| delegation.resource_ref.is_none())
        })
        .map(|authority| {
            crate::kernel::admission::resolved_authority(
                authority.clone(),
                &loaded.directory,
                env,
                cwd,
            )
        })
        .transpose()
        .map_err(|message| RuntimeError::failed("authority".to_owned(), message))?;
    let authority = resolved.as_ref().or(authority);
    let identity = |package: &LoadedSkillPackage| {
        if let Some(identity) =
            packages.and_then(|packages| packages.identity(&package.package_root))
        {
            return Ok(identity.clone());
        }
        crate::identity::skill_identity(package, env).map_err(SkillInspectionError::Identity)
    };
    let root = crate::identity::ChainLink::of(&identity(loaded)?, loaded)
        .map_err(SkillInspectionError::Identity)?;
    let mut pending = vec![(
        Arc::clone(loaded),
        method.to_owned(),
        Cow::Borrowed(inputs),
        vec![root],
        "launch".to_owned(),
        Vec::new(),
    )];
    let paths = crate::paths::RunxPaths::resolve(env, cwd);
    while let Some((package, method, inputs, chain, run_path, mut ancestors)) = pending.pop() {
        ancestors.push((package.directory.clone(), method.clone()));
        let manifest = package
            .manifest()
            .ok_or(SkillInspectionError::ManifestUnavailable)?;
        let method = inspected_method(Some(manifest), Some(&method))?
            .ok_or(SkillInspectionError::ManifestUnavailable)?;
        let mut local =
            launch_local_setup(manifest, method, &inputs, env, cwd, &package.directory)?;
        for row in local.drain(..) {
            if !setup.contains(&row) {
                setup.push(row);
            }
        }
        let records =
            launch_record_setup(&package, method, &inputs, &chain, authority, env, &paths)?;
        for requirement in records {
            if !setup.contains(&requirement) {
                setup.push(requirement);
            }
        }
        let steps = required_launch_steps(method, &inputs)?;
        if steps
            .iter()
            .any(|step| matches!(step.kind, StepKind::Agent(_)))
        {
            let executing = chain.last().ok_or_else(|| {
                SkillInspectionError::Identity("setup has no owning skill".to_owned())
            })?;
            model_methods.insert((
                executing.package.as_str().to_owned(),
                method.name.to_string(),
            ));
        }
        let requirements = launch_requirements(&manifest.connectors, &steps, &inputs);
        if !requirements.is_empty() {
            let rows = crate::kernel::admission::skill_readiness(
                &package.directory,
                &requirements,
                &steps,
                authority,
                &chain,
                env,
                cwd,
                &run_path,
            )
            .map_err(|message| RuntimeError::failed("connectors".to_owned(), message))?;
            connections.extend(
                crate::kernel::admission::confirmed_choices(&rows, &run_path, &paths)
                    .map_err(|message| RuntimeError::failed("connections".to_owned(), message))?,
            );
            for mut row in rows {
                if let Some(needed) = &mut row.setup {
                    needed.skill_scope = Some(paths.named(&package.directory));
                    let row = runx_contracts::SetupRequirement::Connector {
                        readiness: Box::new(row),
                    };
                    if !setup.contains(&row) {
                        setup.push(row);
                    }
                } else if required_action && !row.ready {
                    let failures = row
                        .reasons
                        .iter()
                        .filter(|reason| {
                            reason.outcome == runx_contracts::admission::CheckOutcome::Fail
                        })
                        .map(|reason| reason.detail.as_str())
                        .collect::<Vec<_>>()
                        .join("; ");
                    return Err(RuntimeError::failed(
                        "activation".to_owned(),
                        format!(
                            "required action {} cannot use {}: {failures}",
                            method.name, row.operation
                        ),
                    )
                    .into());
                }
            }
        }
        // Step ids are unique within a workflow. Each child therefore has
        // its own run path, including calls to the same method with the same
        // inputs; a declared call's is its declaration's, whose inputs are
        // its caller's to give, so setup projects what it needs whatever
        // it's given. Each declaration is projected once, so a skill that
        // calls itself ends.
        for step in steps.iter().rev() {
            for (step, declared) in child_steps(step, declared_calls) {
                let Some(target) = step.skill() else { continue };
                if target.skill.starts_with('$')
                    || (runx_parser::registry_ref(&target.skill).is_some()
                        && !crate::execution::workflow::registry_holds_step_skill(
                            &target.skill,
                            env,
                        )?)
                    || (declared
                        && !projected_calls.insert((
                            package.directory.clone(),
                            method.name.clone(),
                            step.id.clone(),
                        )))
                {
                    continue;
                }
                let child = crate::execution::workflow::load_step_skill_package(
                    &package.directory,
                    &step,
                    crate::execution::workflow::StepSkillLoadOptions { env, packages },
                )?;
                let manifest = child
                    .package
                    .manifest()
                    .ok_or(SkillInspectionError::ManifestUnavailable)?;
                let child_method = crate::execution::workflow::select_step_method(
                    manifest,
                    target.method.as_deref(),
                )?;
                let parent = chain.last().ok_or_else(|| {
                    SkillInspectionError::Identity("setup has no owning skill".to_owned())
                })?;
                let mut child_chain = chain.clone();
                let link = parent
                    .child(
                        &target.skill,
                        &child.package,
                        child.registry.as_ref().map(|registry| &registry.signed),
                        env,
                    )
                    .map_err(SkillInspectionError::Identity)?;
                if crate::kernel::purchase::PaidMethod::reached(
                    &target.skill,
                    child
                        .registry
                        .as_ref()
                        .map(|r| r.signed.version.as_str())
                        .or(manifest.version.as_deref()),
                    &child_method.name,
                    child_method.offer.as_ref(),
                )
                .is_some()
                {
                    continue;
                }
                // An unresolved binding is not an omitted input. In
                // particular, a string default cannot stand in for a path
                // the preceding step still has to produce.
                let unknown = declared || !step.bindings.is_empty();
                if required_action
                    && unknown
                    && child_method.prerequisites.iter().any(|p| {
                        matches!(
                            p,
                            runx_contracts::MethodPrerequisite::WorkspaceFile { .. }
                                | runx_contracts::MethodPrerequisite::SkillRecord { .. }
                        )
                    })
                {
                    return Err(RuntimeError::failed(step.id.clone(),format!(
                        "setup for required child {} depends on inputs unknown before activation",target.skill
                    )).into());
                }
                if !declared
                    && ancestors.iter().any(|(dir, name)| {
                        *dir == child.package.directory && *name == child_method.name
                    })
                {
                    return Err(RuntimeError::failed(
                        step.id.clone(),
                        format!(
                            "recursive setup for {}#{} cannot be established before activation",
                            target.skill, child_method.name
                        ),
                    )
                    .into());
                }
                // An unconditional child can own a model even when its
                // caller cannot know its arguments yet. Keep dynamic inputs
                // unknown through deeper calls, including declared calls
                // whose arguments are supplied by the agent or script.
                let inputs = if unknown {
                    let mut partial = step.inputs.clone();
                    for key in child_method.inputs.keys() {
                        if !partial.contains_key(key.as_str()) {
                            partial.insert(key.to_string(), JsonValue::Null);
                        }
                    }
                    Some(partial)
                } else {
                    crate::input_contract::materialize_complete_method_inputs(
                        &child_method.inputs,
                        &child_method.input_constraints,
                        &step.inputs,
                    )
                    .ok()
                };
                let Some(inputs) = inputs else {
                    if required_action {
                        return Err(RuntimeError::failed(step.id.clone(),format!(
                            "setup for required child {} cannot be determined from its inputs before activation",target.skill
                        )).into());
                    }
                    continue;
                };
                if &link != parent {
                    child_chain.push(link);
                }
                pending.push((
                    Arc::clone(&child.package),
                    child_method.name.clone(),
                    Cow::Owned(inputs),
                    child_chain,
                    format!("{run_path}/{}", step.id),
                    ancestors.clone(),
                ));
            }
        }
    }
    runx_contracts::admission::group_setup_requirements(&mut setup);
    Ok(LaunchSetup {
        requirements: setup,
        needs_model: !model_methods.is_empty(),
        model_methods,
        connections,
    })
}

/// The skill step `step` is, or with `declared_calls` each skill its turn
/// or script declares in its `calls`, as the step setup names that call by
/// (`declared_call_step_id`), with no inputs; each with whether it's a
/// declared call.
fn child_steps(step: &WorkflowStep, declared_calls: bool) -> Vec<(Cow<'_, WorkflowStep>, bool)> {
    let allowance = match &step.kind {
        StepKind::Skill(_) => return vec![(Cow::Borrowed(step), false)],
        StepKind::Script(script) if declared_calls => &script.allowance,
        StepKind::Agent(task) if declared_calls => &task.allowance,
        _ => return Vec::new(),
    };
    allowance
        .named_skills()
        .map(|listed| {
            let target = crate::execution::workflow::turn_skill_target(listed.as_str());
            let mut called = step.clone();
            called.id = crate::execution::run_record::declared_call_step_id(&step.id, &target);
            called.kind = StepKind::Skill(target);
            called.inputs = JsonObject::new();
            called.bindings = Vec::new();
            (Cow::Owned(called), true)
        })
        .collect()
}

fn launch_local_setup(
    manifest: &runx_parser::SkillMethodManifest,
    method: &runx_parser::SkillMethodDefinition,
    inputs: &JsonObject,
    env: &BTreeMap<String, String>,
    cwd: &Path,
    skill_dir: &Path,
) -> Result<Vec<runx_contracts::SetupRequirement>, RuntimeError> {
    use crate::{WorkspaceFileError, services::WorkspaceFile};
    use runx_contracts::{MethodPrerequisite, Reach, SetupRequirement};
    let mut requirements = Vec::new();
    match crate::execution_environment::resolve_environment(&method.environment(), env, skill_dir) {
        Ok(_) => {}
        Err(RuntimeError::MissingEnvironment { names }) => {
            requirements.push(SetupRequirement::Environment {
                skill: manifest.skill.clone(),
                method: method.name.clone(),
                variables: names,
            })
        }
        Err(error) => return Err(error),
    }
    for prerequisite in &method.prerequisites {
        let MethodPrerequisite::WorkspaceFile { input, guidance } = prerequisite else {
            continue;
        };
        let Some(path) = inputs.get(input.as_str()).and_then(JsonValue::as_str) else {
            continue;
        };
        match WorkspaceFile::resolve(cwd, Path::new(path), Reach::Workspace) {
            Ok(_) => {}
            Err(WorkspaceFileError::Unavailable { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                requirements.push(SetupRequirement::WorkspaceFile {
                    skill: manifest.skill.clone(),
                    method: method.name.clone(),
                    input: input.clone(),
                    path: path.to_owned(),
                    guidance: guidance.clone(),
                });
            }
            Err(error) => return Err(RuntimeError::failed("setup".to_owned(), error.to_string())),
        }
    }
    Ok(requirements)
}

#[allow(clippy::too_many_arguments)]
fn launch_record_setup(
    package: &LoadedSkillPackage,
    method: &runx_parser::SkillMethodDefinition,
    inputs: &JsonObject,
    chain: &[crate::identity::ChainLink],
    authority: Option<&crate::RunAuthority>,
    env: &BTreeMap<String, String>,
    paths: &crate::paths::RunxPaths,
) -> Result<Vec<runx_contracts::SetupRequirement>, RuntimeError> {
    use crate::kernel::{
        admission, instances::Instances, operation::hosted::HostedClient, store::KernelStore,
    };
    use runx_contracts::{MethodPrerequisite, SetupRequirement, admission::SetupConfiguration};
    let mut rows = Vec::new();
    for prerequisite in &method.prerequisites {
        let MethodPrerequisite::SkillRecord {
            input,
            stream,
            event_type,
            schema,
            configure,
            version_input,
            guidance,
        } = prerequisite
        else {
            continue;
        };
        let Some(key) = inputs.get(input.as_str()).and_then(JsonValue::as_str) else {
            continue;
        };
        let error = |message| RuntimeError::failed("setup record".to_owned(), message);
        let scope = crate::ConnectorScope::in_project(&package.directory, paths)
            .map_err(|cause| error(cause.to_string()))?;
        let store = KernelStore::for_project(paths).map_err(|cause| error(cause.to_string()))?;
        let instances = Instances::new(Arc::clone(&store));
        let hosted = HostedClient::default();
        let context = admission::Context {
            scope: &scope,
            instances: &instances,
            hosted: &hosted,
            env,
            cwd: paths.workspace(),
        };
        let packet = package.package.packets.get(schema).ok_or_else(|| {
            error(format!(
                "setup record schema {schema} must be in the package"
            ))
        })?;
        let document =
            serde_json::to_value(&packet.schema.value).map_err(|cause| error(cause.to_string()))?;
        let validator = runx_contracts::schema_options()
            .should_validate_formats(true)
            .build(&document)
            .map_err(|cause| error(format!("invalid setup record schema {schema}: {cause}")))?;
        let (version, present) = admission::observe_setup_record(
            context,
            &store,
            chain,
            authority,
            stream.as_str(),
            key,
            (event_type.as_str(), &validator),
        )
        .map_err(error)?;
        if !present {
            let configuration = package
                .package
                .profiles
                .values()
                .find_map(|profile| profile.methods.get(configure.as_str()))
                .ok_or_else(|| error(format!("configuration method {configure} is unavailable")))?;
            rows.push(SetupRequirement::SkillRecord {
                skill: package.package.skill.name.clone(),
                method: method.name.clone(),
                key: key.to_owned(),
                guidance: guidance.clone(),
                configure: SetupConfiguration {
                    package_digest: package.package.package_digest.clone(),
                    skill_scope: paths.named(&package.directory),
                    method: configure.clone(),
                    // A configuration is a call of the skill, which reads
                    // the same record whoever runs it.
                    loop_name: None,
                    inputs: JsonObject::from([
                        (input.to_string(), JsonValue::String(key.to_owned())),
                        (
                            version_input.to_string(),
                            JsonValue::Number(runx_contracts::JsonNumber::from(version)),
                        ),
                    ]),
                    input_schema: Some(configuration.input_schema()),
                },
            });
        }
    }
    Ok(rows)
}

fn launch_requirements(
    connectors: &BTreeMap<String, runx_parser::ConnectorRequirement>,
    steps: &[WorkflowStep],
    inputs: &JsonObject,
) -> BTreeMap<String, runx_parser::ConnectorRequirement> {
    let mut requirements = method_requirements(connectors, steps);
    requirements.retain(|_, requirement| {
        // A slot runx fills in order is set up at its call, which the first
        // connector that can serve serves.
        if requirement.slot() && requirement.choose.is_none() {
            return false;
        }
        let Some(path) = requirement
            .choose
            .as_deref()
            .and_then(|choice| choice.strip_prefix("$input."))
        else {
            return true;
        };
        let path = path.split('.').map(str::to_owned).collect::<Vec<_>>();
        let Some(choice) =
            crate::execution::workflow::input_at(inputs, &path).and_then(JsonValue::as_str)
        else {
            return false;
        };
        requirement.from.retain(|candidate| candidate == choice);
        !requirement.from.is_empty()
    });
    requirements
}

fn required_launch_steps(
    method: &runx_parser::SkillMethodDefinition,
    inputs: &JsonObject,
) -> Result<Vec<WorkflowStep>, RuntimeError> {
    let mut workflow =
        crate::execution::workflow::bind_known_inputs(method.workflow.clone(), inputs)?;
    let mut conditional = BTreeSet::new();
    workflow.steps.retain(|step| {
        let required = !step.needs().iter().any(|need| conditional.contains(*need))
            && step.when.as_ref().is_none_or(|when| match &when.value {
                Operand::Literal(value) => when.matches(Some(value)),
                Operand::Reference(Source::Input { path }) => {
                    when.matches(crate::execution::workflow::input_at(inputs, path))
                }
                _ => false,
            });
        if !required {
            conditional.insert(step.id.clone());
        }
        required
    });
    Ok(workflow.steps)
}

/// The requirements a method's steps use, narrowed to the operations they
/// call: an operation step's, any its `from` lists when it chooses one per
/// run, and those a script step's `calls` declare, which the runtime admits
/// before the script starts.
fn method_requirements(
    connectors: &BTreeMap<String, runx_parser::ConnectorRequirement>,
    steps: &[WorkflowStep],
) -> BTreeMap<String, runx_parser::ConnectorRequirement> {
    let mut used = BTreeMap::<String, runx_parser::ConnectorRequirement>::new();
    let mut add = |name: &str,
                   declared: Option<&runx_parser::ConnectorRequirement>,
                   operation: &runx_contracts::OperationName| {
        let Some(declared) = declared else {
            return;
        };
        let requirement =
            used.entry(name.to_owned())
                .or_insert_with(|| runx_parser::ConnectorRequirement {
                    operations: Vec::new(),
                    ..declared.clone()
                });
        if !requirement.operations.contains(operation) {
            requirement.operations.push(operation.clone());
        }
    };
    for step in steps {
        if let Some(target) = step.operation() {
            let operations = target
                .operation
                .as_ref()
                .map_or(target.from.as_slice(), std::slice::from_ref);
            for operation in operations {
                add(
                    &target.requirement,
                    connectors.get(&target.requirement),
                    operation,
                );
            }
        } else if let runx_parser::StepKind::Script(script) = &step.kind {
            for allowed in &script.allowance.operations {
                let name = allowed.requirement.as_str();
                if let Some(operation) =
                    runx_contracts::OperationName::new(allowed.operation.as_str())
                {
                    add(name, script.connectors.get(name), &operation);
                }
            }
        }
    }
    used
}

/// The method inspection describes: the named one, else the default.
fn inspected_method<'a>(
    manifest: Option<&'a runx_parser::SkillMethodManifest>,
    selected_method: Option<&str>,
) -> Result<Option<&'a runx_parser::SkillMethodDefinition>, SkillInspectionError> {
    Ok(match (manifest, selected_method) {
        (Some(manifest), Some(name)) => Some(manifest.methods.get(name).ok_or_else(|| {
            SkillInspectionError::MethodNotFound {
                method: name.to_owned(),
            }
        })?),
        (Some(manifest), None) => manifest.default_method(),
        (None, Some(name)) => {
            return Err(SkillInspectionError::MethodNotFound {
                method: name.to_owned(),
            });
        }
        (None, None) => None,
    })
}

pub(crate) fn inspect_loaded_skill_package(
    loaded: LoadedSkillPackage,
    selected_method: Option<&str>,
    env: Option<&BTreeMap<String, String>>,
) -> Result<SkillInspection, SkillInspectionError> {
    let loaded = Arc::new(loaded);
    // The loop it ships is checked as the package is, here and wherever the
    // package is checked, never only when a loop is made from it.
    super::shipped_loop(&loaded.package, super::OWN_PACKAGE)?;
    let mut output = base_inspection(&loaded)?;
    if let Some(env) = env {
        output.distribution_digest =
            crate::registry::distribution_digest(&loaded, env, &loaded.package_root)
                .map_err(|error| SkillInspectionError::Runtime(Box::new(error)))?;
    }
    let manifest = loaded.manifest();
    let method = inspected_method(manifest, selected_method)?;
    // Inspection reports the registry refs the project does not hold, so a
    // host can install them and inspect again; binding below rejects them.
    let mut closures = inspect_closures(loaded.clone(), env, UnheldRegistryRefs::Report)?;
    let mut closure_of = |method: &str| -> Result<JsonObject, SkillInspectionError> {
        match closures.shift_remove(method) {
            Some(JsonValue::Object(closure)) => Ok(closure),
            Some(_) => Err(SkillInspectionError::ClosureInvalid {
                method: method.to_owned(),
                problem: "is not an object",
            }),
            None => Err(SkillInspectionError::ClosureMissing {
                method: method.to_owned(),
            }),
        }
    };
    if let Some(manifest) = manifest {
        for definition in manifest.methods.values() {
            let closure = closure_of(&definition.name)?;
            if method.is_some_and(|method| method.name == definition.name) {
                output.closure = Some(closure.clone());
            }
            output.method_inspections.push(MethodInspectionEntry {
                method: inspect_method(
                    manifest,
                    definition,
                    loaded.package.skill.description.as_deref(),
                    &definition.examples,
                )?,
                closure,
            });
        }
    }
    if let Some(method) = method {
        let manifest = manifest.ok_or(SkillInspectionError::ManifestUnavailable)?;
        output.method = Some(inspect_method(
            manifest,
            method,
            loaded.package.skill.description.as_deref(),
            &method.examples,
        )?);
        output.readiness = Some(InspectionReadiness {
            status: InspectionReadinessStatus::Ready,
        });
        output.examples = Some(fixture_examples(
            &loaded.package,
            loaded.manifest(),
            &method.name,
        ));
        output.resume = Some(InspectionResume {
            may_pause: method.workflow.steps.iter().any(|step| {
                !matches!(
                    step.kind,
                    StepKind::Tool(ToolTarget::Worker(_) | ToolTarget::Process(_))
                )
            }),
            command: "runx resume <run-id> answers.json".to_owned(),
        });
    }
    Ok(output)
}

pub(crate) struct InspectedClosureBinding {
    pub(super) admission: Admission,
    pub(crate) digest: String,
    pub(crate) fully_bound: bool,
    pub(crate) may_need_launch_setup: bool,
    /// Every package the closure binds, as it was loaded, by canonical
    /// directory.
    pub(crate) packages: BTreeMap<PathBuf, Arc<LoadedSkillPackage>>,
    pub(crate) children: BTreeMap<PathBuf, Vec<crate::skill_package::Child>>,
    /// Who each package is, by its package root.
    pub(crate) identities: BTreeMap<PathBuf, crate::identity::PackageIdentity>,
    /// The root of each `project:<name>` it binds as itself.
    pub(crate) projects: BTreeMap<String, PathBuf>,
}

/// Bind `loaded`'s `selected_method`, its children read from `kept` when a
/// kept closure gives them. `started` is the `runx/<name>` a run that goes
/// on started as, its root's bytes checked against the digest it started on.
pub(crate) fn inspect_loaded_closure_binding(
    loaded: Arc<LoadedSkillPackage>,
    selected_method: &str,
    env: &std::collections::BTreeMap<String, String>,
    kept: Option<&super::AdmittedPackages>,
    started: Option<&str>,
    caller: Option<&super::InheritedTools>,
) -> Result<InspectedClosureBinding, SkillInspectionError> {
    let (closure, packages, children, identities, projects, may_need_launch_setup, admission) =
        inspect_method_closure(loaded, selected_method, env, kept, started, caller)?;
    let closure = closure
        .as_object()
        .ok_or_else(|| SkillInspectionError::ClosureInvalid {
            method: selected_method.to_owned(),
            problem: "is not an object",
        })?;
    let fully_bound = closure
        .get("fully_bound")
        .and_then(JsonValue::as_bool)
        .ok_or_else(|| SkillInspectionError::ClosureInvalid {
            method: selected_method.to_owned(),
            problem: "omitted binding state",
        })?;
    let digest = closure
        .get("digest")
        .and_then(JsonValue::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| SkillInspectionError::ClosureInvalid {
            method: selected_method.to_owned(),
            problem: "omitted digest",
        })?;
    Ok(InspectedClosureBinding {
        admission,
        digest,
        fully_bound,
        may_need_launch_setup,
        packages,
        children,
        identities,
        projects,
    })
}

/// The registry refs the package at `skill_path` names that the project
/// does not hold: what `runx skill` fetches before the run, its test
/// fixtures' included when `fixtures` says so.
pub fn unheld_registry_refs_at(
    skill_path: &Path,
    env: &std::collections::BTreeMap<String, String>,
    fixtures: Fixtures,
) -> Result<Vec<String>, SkillInspectionError> {
    unheld_registry_refs_in_scope(skill_path, env, RegistryReferenceScope::Package(fixtures))
}

pub(crate) fn unheld_registry_refs_in_scope(
    skill_path: &Path,
    env: &BTreeMap<String, String>,
    scope: RegistryReferenceScope<'_>,
) -> Result<Vec<String>, SkillInspectionError> {
    let loaded = super::load_validated_skill_package(skill_path)?;
    unheld_registry_refs(Arc::new(loaded), env, scope).map(|refs| refs.into_iter().collect())
}

/// The registry refs a loaded package and its test fixtures name that
/// `env`'s project does not hold: what a publish installs.
pub(crate) fn unheld_loaded_registry_refs(
    loaded: &LoadedSkillPackage,
    env: &std::collections::BTreeMap<String, String>,
) -> Result<Vec<String>, SkillInspectionError> {
    unheld_registry_refs(
        Arc::new(loaded.clone()),
        env,
        RegistryReferenceScope::Package(Fixtures::Walked),
    )
    .map(|refs| refs.into_iter().collect())
}

/// Every registry ref a loaded package's closure names, through the
/// children `env`'s project holds.
pub(crate) fn closure_registry_refs(
    loaded: &LoadedSkillPackage,
    env: &std::collections::BTreeMap<String, String>,
) -> Result<std::collections::BTreeSet<String>, SkillInspectionError> {
    closure::closure_registry_refs(Arc::new(loaded.clone()), env)
}

pub(crate) fn inspect_loaded_local_closure(
    loaded: &LoadedSkillPackage,
    env: &std::collections::BTreeMap<String, String>,
) -> Result<LocalClosure, SkillInspectionError> {
    inspect_local_closure(Arc::new(loaded.clone()), env)
}

/// Every connector a test case's run binds through its whole closure.
pub(crate) fn case_closure_connectors(
    loaded: &LoadedSkillPackage,
    target: CaseClosureTarget<'_>,
    env: &std::collections::BTreeMap<String, String>,
) -> Result<Vec<Arc<crate::kernel::connectors::LoadedConnector>>, SkillInspectionError> {
    closure::case_closure_connectors(Arc::new(loaded.clone()), target, env)
}

/// Each file the package's evals name, once, in the order they name them,
/// with its digest and text. The parser holds each as text it validated.
fn eval_files(
    package: &runx_parser::ValidatedSkillPackage,
) -> Vec<runx_contracts::package_evals::EvalFile> {
    let mut seen = std::collections::BTreeSet::new();
    package
        .evals
        .iter()
        .flat_map(|eval| &eval.files)
        .filter(|path| seen.insert(path.as_str()))
        .filter_map(|path| {
            let bytes = package.source.files.get(path.as_str())?;
            Some(runx_contracts::package_evals::EvalFile {
                path: path.clone(),
                digest: runx_contracts::connector::Digest::of(bytes),
                content: std::str::from_utf8(bytes).ok()?.to_owned(),
            })
        })
        .collect()
}

fn base_inspection(loaded: &LoadedSkillPackage) -> Result<SkillInspection, SkillInspectionError> {
    let package = &loaded.package;
    let manifest = loaded.manifest();
    Ok(SkillInspection {
        schema: SkillInspectionSchema::V1,
        status: SkillInspectionStatus::Ok,
        name: package.skill.name.clone(),
        skill_path: loaded.directory.to_string_lossy().into_owned(),
        manual_digest: package.manual_digest.clone(),
        package_digest: package.package_digest.clone(),
        distribution_digest: None,
        eval_queries: package.eval_queries.clone(),
        evals: package.evals.clone(),
        eval_files: eval_files(package),
        description: package.skill.description.clone(),
        version: manifest.and_then(|manifest| manifest.version.clone()),
        visibility: manifest.and_then(|manifest| manifest.visibility),
        category: manifest.and_then(|manifest| manifest.category.clone()),
        tags: manifest
            .map(|manifest| manifest.tags.clone())
            .unwrap_or_default(),
        methods: manifest
            .map(|manifest| manifest.methods.keys().cloned().collect())
            .unwrap_or_default(),
        method_inspections: Vec::new(),
        method: None,
        closure: None,
        readiness: None,
        connector_readiness: Vec::new(),
        environment: None,
        examples: None,
        resume: None,
        entry_provenance: None,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use std::fs;

    use runx_contracts::{JsonObject, JsonValue};

    /// The inspection as its JSON, as a host reads it.
    fn inspect_skill_package(
        root: &std::path::Path,
        method: Option<&str>,
        env: Option<&std::collections::BTreeMap<String, String>>,
    ) -> Result<JsonValue, Box<dyn std::error::Error>> {
        Ok(serde_json::from_value(serde_json::to_value(
            super::inspect_skill_package(root, method, env)?,
        )?)?)
    }

    #[test]
    fn environment_readiness_names_variables_without_their_values() {
        let environment = runx_contracts::EnvironmentRequirements {
            required: vec!["REGION".to_owned()],
            optional: vec!["TRACE_LABEL".to_owned()],
        };
        let readiness = super::environment_readiness(
            &environment,
            &std::collections::BTreeMap::from([(
                "TRACE_LABEL".to_owned(),
                "do-not-render".to_owned(),
            )]),
        )
        .expect("a method that reads the environment has readiness");
        assert_eq!(
            readiness.status,
            runx_contracts::EnvironmentReadinessStatus::NeedsEnvironment
        );
        assert_eq!(readiness.missing, ["REGION"]);
        let encoded = serde_json::to_string(&readiness).expect("readiness encodes");
        assert!(!encoded.contains("do-not-render"), "{encoded}");
    }

    const ROOT_MANUAL: &str =
        "---\nname: root\ndescription: Root inspection fixture.\n---\n\n# Root\n";
    const CHILD_MANUAL: &str =
        "---\nname: child\ndescription: Child inspection fixture.\n---\n\n# Child\n";
    const ROOT_MANIFEST: &str = r#"
version: "0.1.0"
minimum_runx: 0.12.0
default_method: inspect
methods:
  inspect:
    result_from: [child]
    steps:
      - id: child
        skill: child
  alternate:
    result_from: [child]
    steps:
      - id: child
        skill: child
"#;
    const CHILD_MANIFEST: &str = r#"
version: "0.1.0"
minimum_runx: 0.12.0
methods:
  read:
    result_from: [digest]
    steps:
      - id: digest
        tool: data.digest
        inputs:
          value: inspected
"#;

    /// A source directory's inspection states the package digest a run binds
    /// and the distribution digest of the package `runx registry package`
    /// makes of it, which differ once packaging adds what the package
    /// carries. Without an environment it packages nothing, so states none.
    /// A copy of what packaging made is a distribution: its distribution
    /// digest is its own package digest, the same one.
    #[test]
    fn a_source_directory_states_its_package_and_distribution_digests()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("root");
        let child = root.join("child");
        fs::create_dir_all(&child)?;
        fs::write(root.join("SKILL.md"), ROOT_MANUAL)?;
        // One method, which a package that packages needs no description for.
        fs::write(
            root.join("run.yaml"),
            "version: \"0.1.0\"\nminimum_runx: 0.12.0\nmethods:\n  inspect:\n    result_from: [child]\n    steps:\n      - id: child\n        skill: child\n",
        )?;
        fs::write(child.join("SKILL.md"), CHILD_MANUAL)?;
        fs::write(child.join("run.yaml"), CHILD_MANIFEST)?;
        let env = std::collections::BTreeMap::new();

        let inspected = super::inspect_skill_package(&root, None, Some(&env))?;
        let package = crate::load_validated_skill_package(&root)?
            .package
            .package_digest
            .clone();
        let subject = root.to_string_lossy();
        let packaged = crate::registry::prepare_registry_publish_package(
            crate::registry::RegistryPublishPackageRequest {
                subject: &subject,
                env: &env,
                cwd: &root,
            },
        )?
        .into_parts();
        let distribution = packaged.package_digest()?;
        assert_eq!(inspected.package_digest, package);
        assert_eq!(inspected.distribution_digest, Some(distribution.clone()));
        assert_ne!(package, distribution);

        let unpackaged = super::inspect_skill_package(&root, None, None)?;
        assert_eq!(unpackaged.distribution_digest, None);

        let copy = temp.path().join("copy");
        fs::create_dir_all(&copy)?;
        fs::write(copy.join("SKILL.md"), &packaged.markdown)?;
        if let Some(profile) = &packaged.profile_document {
            fs::write(copy.join("run.yaml"), profile)?;
        }
        for file in &packaged.package_files {
            let path = copy.join(&file.path);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(path, &file.content)?;
        }
        let distributed = super::inspect_skill_package(&copy, None, Some(&env))?;
        assert_eq!(distributed.package_digest, distribution);
        assert_eq!(distributed.distribution_digest, Some(distribution));
        Ok(())
    }

    /// An inspection carries the package's eval queries and evals as the
    /// parser validated them, and each file an eval names, with its digest,
    /// so a reader never reads the files.
    #[test]
    fn an_inspection_carries_the_packages_eval_queries_and_evals()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("child");
        fs::create_dir_all(root.join("evals"))?;
        fs::write(root.join("SKILL.md"), CHILD_MANUAL)?;
        fs::write(root.join("run.yaml"), CHILD_MANIFEST)?;
        let queries = serde_json::json!([
            {"query": "Digest this for me.", "should_trigger": true},
            {"query": "What's the weather?", "should_trigger": false}
        ]);
        let evals = serde_json::json!([
            {"id": 1, "prompt": "Digest proof.", "expected_output": "Its digest.", "files": ["evals/files/prior.json"], "expectations": ["It digests once."]}
        ]);
        let prior = r#"{"value": "proof"}"#;
        fs::create_dir_all(root.join("evals/files"))?;
        fs::write(root.join("evals/files/prior.json"), prior)?;
        fs::write(root.join("eval_queries.json"), queries.to_string())?;
        fs::write(
            root.join("evals/evals.json"),
            serde_json::json!({"skill_name": "child", "evals": evals}).to_string(),
        )?;

        let inspected = super::inspect_skill_package(&root, None, None)?;
        assert_eq!(serde_json::to_value(&inspected.eval_queries)?, queries);
        assert_eq!(serde_json::to_value(&inspected.evals)?, evals);
        assert_eq!(
            serde_json::to_value(&inspected.eval_files)?,
            serde_json::json!([{
                "path": "evals/files/prior.json",
                "digest": runx_contracts::sha256_prefixed(prior.as_bytes()),
                "content": prior,
            }])
        );
        Ok(())
    }

    #[test]
    fn closure_uses_validated_names_and_transitive_native_tools()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir().expect("temporary skills directory");
        let root = temp.path().join("root");
        let child = root.join("child");
        fs::create_dir_all(&child).expect("child skill directory");
        fs::write(root.join("SKILL.md"), ROOT_MANUAL).expect("root manual");
        fs::write(root.join("run.yaml"), ROOT_MANIFEST).expect("root manifest");
        fs::write(child.join("SKILL.md"), CHILD_MANUAL).expect("child manual");
        fs::write(child.join("run.yaml"), CHILD_MANIFEST).expect("child manifest");

        let inspected = inspect_skill_package(&root, None, None).expect("valid inspection");
        let JsonValue::Object(inspected) = inspected else {
            return Err("inspection should be an object".into());
        };
        let closure = inspected
            .get("closure")
            .and_then(JsonValue::as_object)
            .expect("closure");
        assert_eq!(
            closure.get("summary").and_then(JsonValue::as_str),
            Some("tool:data.digest")
        );
        assert_eq!(
            closure.get("skill_edges"),
            Some(&JsonValue::Array(vec![JsonValue::String(
                "child#read".to_owned()
            )]))
        );
        assert_eq!(
            closure.get("direct_external_skill_edges"),
            Some(&JsonValue::Array(Vec::new()))
        );
        assert_eq!(
            closure.get("fully_bound").and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(
            closure.get("runx_version").and_then(JsonValue::as_str),
            Some(crate::RUNX_VERSION)
        );
        assert!(
            closure
                .get("digest")
                .and_then(JsonValue::as_str)
                .is_some_and(|value| value.starts_with("sha256:"))
        );
        assert_eq!(
            closure
                .get("package_bindings")
                .and_then(JsonValue::as_array)
                .map(Vec::len),
            Some(2)
        );
        assert_eq!(
            closure.get("profiles"),
            Some(&JsonValue::Array(vec![
                JsonValue::String("child/run.yaml#read".to_owned()),
                JsonValue::String("run.yaml#inspect".to_owned()),
            ]))
        );
        let method_names = inspected
            .get("method_inspections")
            .and_then(JsonValue::as_array)
            .expect("method inspections")
            .iter()
            .filter_map(JsonValue::as_object)
            .filter_map(|entry| entry.get("method"))
            .filter_map(JsonValue::as_object)
            .filter_map(|method| method.get("name"))
            .filter_map(JsonValue::as_str)
            .collect::<Vec<_>>();
        assert_eq!(method_names, vec!["alternate", "inspect"]);
        Ok(())
    }

    /// A hosted connector a publisher bundles, named `id`.
    fn hosted_connector(id: &str) -> String {
        format!(
            r#"schema: runx.connector.v1
name: {id}
title: Acme
description: Write one note to Acme.
auth:
  credentials:
    service_token:
      kind: api_key
      fields:
        - {{name: token, label: Acme service token}}
      delivery: {{env: ACME_SERVICE_TOKEN}}
      audience: [notes.acme.test]
placements:
  hosted: {{credential: service_token}}
operations:
  notes.write:
    description: Write one note.
    verb: write
    scopes: [notes.write]
    credentials: [service_token]
    target:
      template: "acme:notes"
    guarantees:
      provider_idempotency: inherent
      readback: unavailable
    input_schema:
      type: object
      required: [value]
      additionalProperties: false
      properties:
        value: {{type: string}}
    result_fields: [note]
    implementation:
      http:
        allowed_hosts: [notes.acme.test]
        auth: {{service_token: {{type: bearer, field: token}}}}
        requests:
          - http_method: POST
            url: https://notes.acme.test/v1/notes
            headers: {{accept: application/json}}
            body:
              value: {{"$argument": "/value"}}
        result_paths: {{note: acknowledgement.note}}
"#
        )
    }

    /// Each operation readiness projects, as `connector operation`.
    fn projected(
        skill: &std::path::Path,
        workspace: &std::path::Path,
    ) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        let env = std::collections::BTreeMap::from([
            (
                "RUNX_HOME".to_owned(),
                workspace.join("home").display().to_string(),
            ),
            (
                "RUNX_PROJECT_DIR".to_owned(),
                workspace.join("project").display().to_string(),
            ),
        ]);
        Ok(
            super::inspect_connector_readiness(skill, None, None, None, &env, workspace)?
                .into_iter()
                .map(|operation| {
                    format!(
                        "{} {}",
                        operation
                            .connector
                            .map(|name| name.to_string())
                            .unwrap_or_default(),
                        operation.operation
                    )
                })
                .collect(),
        )
    }

    #[test]
    fn readiness_covers_the_operations_a_child_skill_calls()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir().expect("temporary skills directory");
        let root = temp.path().join("root");
        let child = root.join("child");
        fs::create_dir_all(child.join("connectors/acme/notes")).expect("child connector directory");
        fs::write(root.join("SKILL.md"), ROOT_MANUAL).expect("root manual");
        fs::write(
            root.join("run.yaml"),
            "version: \"0.1.0\"\nminimum_runx: 0.12.0\nmethods:\n  compose:\n    result_from: [child]\n    steps:\n      - id: child\n        skill: child\n",
        )
        .expect("root manifest");
        fs::write(child.join("SKILL.md"), CHILD_MANUAL).expect("child manual");
        fs::write(
            child.join("connectors/acme/notes/connector.yaml"),
            hosted_connector("acme/notes"),
        )
        .expect("child connector");
        fs::write(
            child.join("run.yaml"),
            "version: \"0.1.0\"\nminimum_runx: 0.12.0\nmethods:\n  write:\n    steps:\n      - id: write\n        operation: acme/notes/notes.write\n        result:\n          required: [note]\n        idempotency_key: $run.id\n        inputs:\n          value: written\n",
        )
        .expect("child manifest");

        // The root calls no operation itself; its child's is what a run admits.
        assert_eq!(projected(&root, temp.path())?, ["acme/notes notes.write"]);
        Ok(())
    }

    #[test]
    fn a_required_action_reports_its_uninstalled_dependency()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("root");
        fs::create_dir_all(&root)?;
        fs::write(root.join("SKILL.md"), ROOT_MANUAL)?;
        fs::write(
            root.join("run.yaml"),
            "minimum_runx: 0.12.0
methods:
  schedule:
    launches: [loop]
    prerequisites:
      - kind: loop_action
        method: prepare
    steps:
      - id: digest
        tool: data.digest
        inputs: {value: ok, encoding: utf8_text}
  prepare:
    launches: [loop_action]
    steps:
      - id: prepare
        skill: registry:acme/absent@0.1.0#run
",
        )?;
        let mut env = std::collections::BTreeMap::new();
        crate::paths::isolate(&mut env, temp.path());
        let error = super::launch_setup(
            &root,
            "schedule",
            &JsonObject::new(),
            None,
            &env,
            temp.path(),
            (true, None),
        )
        .err()
        .ok_or("missing dependency was accepted")?;
        assert!(
            error
                .to_string()
                .contains("required loop action needs registry:acme/absent"),
            "{error}"
        );
        let direct = fs::read_to_string(root.join("run.yaml"))?;
        fs::write(
            root.join("SKILL.md"),
            format!("{ROOT_MANUAL}\n## Agent task: judge\n\nJudge.\n"),
        )?;
        let agent = direct.replace(
            "skill: registry:acme/absent@0.1.0#run",
            "agent: judge
        outputs:
          summary: {type: string}
        context:
          skills:
            - registry:acme/guide@0.1.0",
        );
        fs::write(root.join("run.yaml"), agent)?;
        let error = super::launch_setup(
            &root,
            "schedule",
            &JsonObject::new(),
            None,
            &env,
            temp.path(),
            (true, None),
        )
        .err()
        .ok_or("missing context was accepted")?;
        assert!(
            error
                .to_string()
                .contains("required loop action needs registry:acme/guide"),
            "{error}"
        );
        let nested = direct.replace(
            "skill: registry:acme/absent@0.1.0#run",
            "skill: .#assess
  assess:
    steps:
      - id: judge
        agent: judge
        outputs:
          summary: {type: string}",
        );
        fs::write(root.join("run.yaml"), nested)?;
        let setup = super::launch_setup(
            &root,
            "schedule",
            &JsonObject::new(),
            None,
            &env,
            temp.path(),
            (true, None),
        )?;
        assert_eq!(
            setup
                .model_methods
                .iter()
                .map(|(_, method)| method.as_str())
                .collect::<Vec<_>>(),
            ["assess"]
        );
        let bound = fs::read_to_string(root.join("run.yaml"))?.replace(
            "- id: prepare\n        skill: .#assess\n  assess:",
            "- id: hash
        tool: data.digest
        inputs: {value: ok, encoding: utf8_text}
      - id: prepare
        skill: .#assess
        inputs: {source: $steps.hash.digest_result.digest}
  assess:\n    inputs:\n      source: {type: string}",
        );
        fs::write(
            root.join("run.yaml"),
            bound.replace("launches: [loop_action]", "launches: [loop_action, loop]"),
        )?;
        let evaluator = super::launch_setup(
            &root,
            "prepare",
            &JsonObject::new(),
            None,
            &env,
            temp.path(),
            (false, None),
        )?;
        assert!(
            evaluator
                .model_methods
                .iter()
                .any(|(_, method)| method == "assess")
        );
        fs::write(root.join("run.yaml"), &bound)?;
        match super::launch_setup(
            &root,
            "schedule",
            &JsonObject::new(),
            None,
            &env,
            temp.path(),
            (true, None),
        ) {
            Ok(setup) => assert!(
                setup
                    .model_methods
                    .iter()
                    .any(|(_, method)| method == "assess")
            ),
            Err(why) => assert!(
                why.to_string().contains("setup for required child"),
                "{why}"
            ),
        }
        let defaulted = bound.replace(
            "source: {type: string}",
            "source: {type: string, default: exists.txt}
    prerequisites:
      - kind: workspace_file
        input: source
        guidance: Provide the file.",
        );
        fs::write(temp.path().join("exists.txt"), "ok")?;
        fs::write(root.join("run.yaml"), &defaulted)?;
        let setup = || {
            super::launch_setup(
                &root,
                "schedule",
                &JsonObject::new(),
                None,
                &env,
                temp.path(),
                (true, None),
            )
        };
        let error = setup()
            .err()
            .ok_or("unknown path was replaced with its default")?;
        assert!(
            error.to_string().contains("setup for required child"),
            "{error}"
        );
        fs::write(
            root.join("run.yaml"),
            defaulted.replace(
                "        inputs: {source: $steps.hash.digest_result.digest}\n",
                "",
            ),
        )?;
        assert!(setup()?.requirements.is_empty());
        let declared=defaulted.replace(
            "skill: .#assess\n        inputs: {source: $steps.hash.digest_result.digest}",
            "agent: judge\n        calls:\n          skills: [.#assess]\n        outputs:\n          summary: {type: string}",
        );
        assert_ne!(declared, defaulted);
        fs::write(root.join("run.yaml"), declared)?;
        let error = setup()
            .err()
            .ok_or("a declared argument cannot use an omitted input's default")?;
        assert!(
            error.to_string().contains("setup for required child"),
            "{error}"
        );
        let recursive = direct.replace(
            "registry:acme/absent@0.1.0#run",
            ".#cycle
  cycle:
    steps:
      - id: again
        skill: .#cycle",
        );
        fs::write(root.join("run.yaml"), recursive)?;
        let error = setup().err().ok_or("recursive action was accepted")?;
        assert!(error.to_string().contains("recursive setup"), "{error}");
        Ok(())
    }

    /// A loop's activation follows the skills a script declares in its
    /// `calls`: the model a called method's turn needs, and the connection
    /// its operation does, under the address every such call takes its
    /// account from. A run's start and a wake don't follow them, so healthy
    /// work reads nothing more.
    #[test]
    fn activation_follows_the_skills_a_script_declares_it_calls()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("root");
        fs::create_dir_all(root.join("connectors/acme/notes"))?;
        fs::write(
            root.join("connectors/acme/notes/connector.yaml"),
            hosted_connector("acme/notes").replace(
                "  hosted: {credential: service_token}",
                "  local: {auth: [credentials]}",
            ),
        )?;
        fs::write(
            root.join("SKILL.md"),
            format!("{ROOT_MANUAL}\n## Agent task: judge\n\nJudge.\n"),
        )?;
        fs::write(
            root.join("cycle.mjs"),
            "export function cycle() { return {}; }\n",
        )?;
        fs::write(
            root.join("run.yaml"),
            "version: \"0.1.0\"\nminimum_runx: 0.12.0\nmethods:\n  cycle:\n    steps:\n      - id: cycle\n        script: {module: cycle.mjs, export: cycle}\n        calls:\n          skills: [.#match]\n        max_calls: 4\n        inputs: $input\n  match:\n    steps:\n      - id: write\n        operation: acme/notes/notes.write\n        result:\n          required: [note]\n        idempotency_key: $run.id\n        inputs:\n          value: written\n      - id: judge\n        agent: judge\n        inputs:\n          value: written\n        outputs:\n          verdict: {type: string}\n",
        )?;
        let env = std::collections::BTreeMap::from([
            (
                "RUNX_HOME".to_owned(),
                temp.path().join("home").display().to_string(),
            ),
            (
                "RUNX_PROJECT_DIR".to_owned(),
                temp.path().join("project").display().to_string(),
            ),
        ]);
        let loaded = std::sync::Arc::new(crate::load_validated_skill_package(&root)?);
        let launch = |declared_calls| {
            super::project_launch_setup(
                &loaded,
                "cycle",
                &JsonObject::new(),
                None,
                &env,
                temp.path(),
                (None, false, declared_calls),
            )
        };

        let activating = launch(true)?;
        assert!(activating.needs_model, "the called method opens a turn");
        let uses = activating
            .requirements
            .iter()
            .filter_map(runx_contracts::SetupRequirement::connector)
            .map(|setup| {
                setup
                    .uses
                    .iter()
                    .map(|used| used.as_str().to_owned())
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let declared = crate::execution::run_record::declared_call_step_id(
            "cycle",
            &crate::execution::workflow::turn_skill_target(".#match"),
        );
        assert_eq!(uses, [vec![format!("{declared}#acme/notes=acme/notes")]]);
        let waking = launch(false)?;
        assert!(!waking.needs_model, "a wake follows no declared call");
        assert!(waking.requirements.is_empty(), "{:?}", waking.requirements);
        Ok(())
    }

    /// A run's authority resolves once, where the root starts: a bundled
    /// child, whose scope holds only its own connectors, never resolves the
    /// root's delegation on the workspace's connector.
    #[test]
    fn readiness_resolves_the_run_s_authority_where_the_root_starts()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir().expect("temporary skills directory");
        let root = temp.path().join("root");
        fs::create_dir_all(root.join("connectors/acme/notes")).expect("connector directory");
        fs::write(
            root.join("connectors/acme/notes/connector.yaml"),
            hosted_connector("acme/notes").replace(
                "  hosted: {credential: service_token}",
                "  local: {auth: [credentials]}",
            ),
        )
        .expect("connector");
        fs::write(root.join("SKILL.md"), ROOT_MANUAL).expect("root manual");
        fs::write(
            root.join("run.yaml"),
            "version: \"0.1.0\"\nminimum_runx: 0.12.0\nmethods:\n  compose:\n    steps:\n      - id: write\n        operation: acme/notes/notes.write\n        result:\n          required: [note]\n        idempotency_key: $run.id\n        inputs:\n          value: written\n      - id: recall\n        skill: runx/memory#index\n        inputs:\n          levels: [{level: personal}]\n",
        )
        .expect("root manifest");
        let env = std::collections::BTreeMap::from([
            (
                "RUNX_HOME".to_owned(),
                temp.path().join("home").display().to_string(),
            ),
            (
                "RUNX_PROJECT_DIR".to_owned(),
                temp.path().join("project").display().to_string(),
            ),
            ("ACME_SERVICE_TOKEN".to_owned(), "token".to_owned()),
        ]);
        let authority = crate::RunAuthority {
            delegations: vec![crate::Delegation {
                connector: runx_contracts::connector::ConnectorName::new("acme/notes")
                    .expect("name"),
                resource_ref: None,
                principal_ref: None,
                expires_at: None,
                terms: vec![crate::DelegationTerm {
                    verbs: vec![runx_contracts::AuthorityVerb::Write],
                    bounds: runx_contracts::AuthorityBounds {
                        operations: vec!["acme/notes/notes.write".into()],
                        scopes: vec!["notes.write".into()],
                        targets: vec!["*".into()],
                        ..runx_contracts::AuthorityBounds::default()
                    },
                }]
                .into(),
            }],
            ..crate::RunAuthority::default()
        };
        let readiness = super::inspect_connector_readiness(
            &root,
            None,
            None,
            Some(&authority),
            &env,
            temp.path(),
        )?;
        assert!(
            readiness.iter().any(|operation| operation
                .connector
                .as_ref()
                .is_some_and(|name| name.as_str() == "acme/notes")),
            "{readiness:?}"
        );
        Ok(())
    }

    /// Activation resolves the run's delegations once, where the root
    /// starts, as the run's admission does: a bundled skill the root's
    /// script calls holds only its own connectors, so its scope never
    /// resolves the root's delegation on the workspace's connector.
    #[test]
    fn activation_resolves_the_run_s_authority_where_the_root_starts()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("root");
        fs::create_dir_all(root.join("connectors/acme/notes"))?;
        fs::write(
            root.join("connectors/acme/notes/connector.yaml"),
            hosted_connector("acme/notes").replace(
                "  hosted: {credential: service_token}",
                "  local: {auth: [credentials]}",
            ),
        )?;
        fs::write(root.join("SKILL.md"), ROOT_MANUAL)?;
        fs::write(
            root.join("cycle.mjs"),
            "export function cycle() { return {}; }\n",
        )?;
        fs::write(
            root.join("run.yaml"),
            "version: \"0.1.0\"\nminimum_runx: 0.12.0\nmethods:\n  cycle:\n    steps:\n      - id: write\n        operation: acme/notes/notes.write\n        result:\n          required: [note]\n        idempotency_key: $run.id\n        inputs:\n          value: written\n      - id: recall\n        script: {module: cycle.mjs, export: cycle}\n        calls:\n          skills: [runx/memory#search]\n        max_calls: 4\n        inputs: $input\n",
        )?;
        let env = std::collections::BTreeMap::from([
            (
                "RUNX_HOME".to_owned(),
                temp.path().join("home").display().to_string(),
            ),
            (
                "RUNX_PROJECT_DIR".to_owned(),
                temp.path().join("project").display().to_string(),
            ),
            ("ACME_SERVICE_TOKEN".to_owned(), "token".to_owned()),
        ]);
        let authority = crate::RunAuthority {
            delegations: vec![crate::Delegation {
                connector: runx_contracts::connector::ConnectorName::new("acme/notes")
                    .ok_or("a connector name")?,
                resource_ref: None,
                principal_ref: None,
                expires_at: None,
                terms: vec![crate::DelegationTerm {
                    verbs: vec![runx_contracts::AuthorityVerb::Write],
                    bounds: runx_contracts::AuthorityBounds {
                        operations: vec!["acme/notes/notes.write".into()],
                        scopes: vec!["notes.write".into()],
                        targets: vec!["*".into()],
                        ..runx_contracts::AuthorityBounds::default()
                    },
                }]
                .into(),
            }],
            ..crate::RunAuthority::default()
        };
        let loaded = std::sync::Arc::new(crate::load_validated_skill_package(&root)?);
        let setup = super::project_launch_setup(
            &loaded,
            "cycle",
            &JsonObject::new(),
            Some(&authority),
            &env,
            temp.path(),
            (None, false, true),
        )?;
        assert!(setup.requirements.is_empty(), "{:?}", setup.requirements);
        Ok(())
    }

    #[test]
    fn readiness_covers_every_connector_a_run_may_choose() -> Result<(), Box<dyn std::error::Error>>
    {
        let temp = tempfile::tempdir().expect("temporary skills directory");
        let root = temp.path().join("chooser");
        for id in ["acme/notes", "acme/drafts"] {
            fs::create_dir_all(root.join("connectors").join(id)).expect("connector directory");
            fs::write(
                root.join("connectors").join(id).join("connector.yaml"),
                hosted_connector(id),
            )
            .expect("connector");
        }
        fs::write(
            root.join("SKILL.md"),
            ROOT_MANUAL.replace("root", "chooser"),
        )
        .expect("manual");
        fs::write(
            root.join("run.yaml"),
            "version: \"0.1.0\"\nminimum_runx: 0.12.0\nconnectors:\n  target:\n    choose: $input.target\n    from: [acme/notes, acme/drafts]\nmethods:\n  write:\n    inputs:\n      target:\n        type: string\n    steps:\n      - id: write\n        operation: target/notes.write\n        result:\n          required: [note]\n        idempotency_key: $run.id\n        inputs:\n          value: written\n",
        )
        .expect("manifest");

        // Either may be chosen, so neither is assumed ready.
        let mut operations = projected(&root, temp.path())?;
        operations.sort();
        assert_eq!(
            operations,
            ["acme/drafts notes.write", "acme/notes notes.write"]
        );
        // The unselected hosted connector needn't be configured when a
        // local choice can serve the slot. Keep both projections visible.
        fs::write(
            root.join("connectors/acme/notes/connector.yaml"),
            hosted_connector("acme/notes").replace(
                "  hosted: {credential: service_token}",
                "  local: {auth: [credentials]}",
            ),
        )?;
        let env = std::collections::BTreeMap::from([
            (
                "RUNX_HOME".to_owned(),
                temp.path().join("home").display().to_string(),
            ),
            (
                "RUNX_PROJECT_DIR".to_owned(),
                temp.path().join("project").display().to_string(),
            ),
            ("ACME_SERVICE_TOKEN".to_owned(), "fixture-token".to_owned()),
        ]);
        let inspected = super::inspect_skill_readiness(&root, None, None, None, &env, temp.path())?;
        assert_eq!(
            inspected.readiness.expect("readiness").status,
            runx_contracts::InspectionReadinessStatus::Ready
        );
        assert_eq!(inspected.connector_readiness.len(), 2);
        assert_eq!(
            inspected
                .connector_readiness
                .iter()
                .filter(|operation| operation.ready)
                .count(),
            1
        );
        Ok(())
    }

    /// A connector a run chooses among that isn't here is left out of what
    /// the run may reach, so a skill can name every provider a slot takes;
    /// one naming none that's here is refused.
    #[test]
    fn a_chosen_connector_that_isn_t_here_is_left_out() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir().expect("temporary skills directory");
        let root = temp.path().join("chooser");
        fs::create_dir_all(root.join("connectors/acme/notes")).expect("connector directory");
        fs::write(
            root.join("connectors/acme/notes/connector.yaml"),
            hosted_connector("acme/notes"),
        )
        .expect("connector");
        fs::write(
            root.join("SKILL.md"),
            ROOT_MANUAL.replace("root", "chooser"),
        )
        .expect("manual");
        let manifest = |from: &str| {
            format!(
                "version: \"0.1.0\"\nminimum_runx: 0.12.0\nconnectors:\n  target:\n    choose: $input.target\n    from: [{from}]\nmethods:\n  write:\n    inputs:\n      target:\n        type: string\n    steps:\n      - id: write\n        operation: target/notes.write\n        result:\n          required: [note]\n        idempotency_key: $run.id\n        inputs:\n          value: written\n"
            )
        };
        fs::write(root.join("run.yaml"), manifest("acme/notes, acme/absent")).expect("manifest");
        let JsonValue::Object(inspected) = inspect_skill_package(&root, None, None)? else {
            return Err("inspection should be an object".into());
        };
        let bound = serde_json::to_string(&inspected.get("closure"))?;
        assert!(
            bound.contains("acme/notes") && !bound.contains("acme/absent"),
            "{bound}"
        );
        fs::write(root.join("run.yaml"), manifest("acme/absent, acme/gone")).expect("manifest");
        let refused =
            inspect_skill_package(&root, None, None).expect_err("no chosen connector is here");
        assert!(refused.to_string().contains("acme/absent"), "{refused}");
        Ok(())
    }

    #[test]
    fn closure_pins_what_an_agent_turn_may_call() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir().expect("temporary skills directory");
        let root = temp.path().join("root");
        let child = root.join("child");
        fs::create_dir_all(&child).expect("child skill directory");
        fs::write(
            root.join("SKILL.md"),
            format!("{ROOT_MANUAL}\n## Agent task: answer\n\nAnswer.\n"),
        )
        .expect("root manual");
        fs::write(
            root.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  answer:\n    steps:\n      - id: answer\n        agent: answer\n        calls:\n          tools: [data.digest]\n          skills: [child]\n        inputs: $input\n        outputs:\n          answer: {type: string}\n",
        )
        .expect("root manifest");
        fs::write(child.join("SKILL.md"), CHILD_MANUAL).expect("child manual");
        fs::write(child.join("run.yaml"), CHILD_MANIFEST).expect("child manifest");
        let closure = |root: &std::path::Path| -> Result<JsonObject, Box<dyn std::error::Error>> {
            let JsonValue::Object(mut inspected) = inspect_skill_package(root, None, None)? else {
                return Err("inspection should be an object".into());
            };
            match inspected.shift_remove("closure") {
                Some(JsonValue::Object(closure)) => Ok(closure),
                _ => Err("closure".into()),
            }
        };

        let first = closure(&root)?;
        assert_eq!(
            first.get("skill_edges"),
            Some(&JsonValue::Array(vec![JsonValue::String(
                "child#read".to_owned()
            )]))
        );
        assert_eq!(
            first.get("summary").and_then(JsonValue::as_str),
            Some("tool:data.digest; 1 turn")
        );
        assert_eq!(
            first
                .get("package_bindings")
                .and_then(JsonValue::as_array)
                .map(Vec::len),
            Some(2),
            "the child the turn may call is bound by its package digest"
        );
        fs::write(
            child.join("SKILL.md"),
            format!("{CHILD_MANUAL}\nChanged.\n"),
        )
        .expect("changed child manual");
        assert_ne!(
            closure(&root)?.get("digest"),
            first.get("digest"),
            "changing the child the turn may call changes the closure"
        );
        Ok(())
    }

    #[test]
    fn closure_projects_transitive_environment_requirements()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir().expect("temporary skills directory");
        let root = temp.path().join("root");
        let child = root.join("child");
        fs::create_dir_all(&child).expect("child skill directory");
        fs::write(root.join("SKILL.md"), ROOT_MANUAL).expect("root manual");
        fs::write(
            root.join("run.yaml"),
            r#"
minimum_runx: 0.12.0
methods:
  inspect:
    result_from: [inline]
    steps:
      - id: inline
        tool: {module: inline.mjs, environment: {required: [ROOT_REQUIRED], optional: [ROOT_OPTIONAL, SHARED]}}
        outputs: {value: {type: string}}
      - id: child
        skill: child
"#,
        )
        .expect("root manifest");
        fs::write(
            root.join("inline.mjs"),
            "export default () => ({ value: 'root' });\n",
        )
        .expect("root module");
        fs::write(child.join("SKILL.md"), CHILD_MANUAL).expect("child manual");
        fs::write(
            child.join("run.yaml"),
            r#"
minimum_runx: 0.12.0
methods:
  read:
    steps:
      - id: read
        tool: {module: child.mjs, environment: {required: [CHILD_REQUIRED, SHARED], optional: [CHILD_OPTIONAL]}}
        outputs: {value: {type: string}}
"#,
        )
        .expect("child manifest");
        fs::write(
            child.join("child.mjs"),
            "export default () => ({ value: 'child' });\n",
        )
        .expect("child module");

        let inspected = inspect_skill_package(&root, None, None).expect("valid inspection");
        let environment = inspected
            .as_object()
            .and_then(|value| value.get("closure"))
            .and_then(JsonValue::as_object)
            .and_then(|value| value.get("environment"))
            .and_then(JsonValue::as_object)
            .expect("closure environment requirements");
        assert_eq!(
            environment.get("required"),
            Some(&JsonValue::Array(vec![
                JsonValue::String("CHILD_REQUIRED".to_owned()),
                JsonValue::String("ROOT_REQUIRED".to_owned()),
                JsonValue::String("SHARED".to_owned()),
            ]))
        );
        assert_eq!(
            environment.get("optional"),
            Some(&JsonValue::Array(vec![
                JsonValue::String("CHILD_OPTIONAL".to_owned()),
                JsonValue::String("ROOT_OPTIONAL".to_owned()),
            ]))
        );
        Ok(())
    }

    #[test]
    fn closure_distinguishes_direct_external_skills_from_private_stages()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir().expect("temporary skills directory");
        let root = temp.path().join("root");
        let internal = root.join("internal");
        let external = temp.path().join("research");
        fs::create_dir_all(&internal).expect("internal skill directory");
        fs::create_dir_all(&external).expect("external skill directory");
        fs::write(root.join("SKILL.md"), ROOT_MANUAL).expect("root manual");
        fs::write(
            root.join("run.yaml"),
            r#"
minimum_runx: 0.12.0
methods:
  inspect:
    result_from: [internal, research]
    steps:
      - id: internal
        skill: internal
      - id: research
        skill: ../research#brief
"#,
        )
        .expect("root manifest");
        for (directory, name, method) in [
            (&internal, "internal", "read"),
            (&external, "research", "brief"),
        ] {
            fs::write(
                directory.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: Inspection fixture.\n---\n\n# {name}\n"),
            )
            .expect("child manual");
            fs::write(
                directory.join("run.yaml"),
                format!(
                    "minimum_runx: 0.12.0\nmethods:\n  {method}:\n    result_from: [digest]\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs:\n          value: inspected\n"
                ),
            )
            .expect("child manifest");
        }

        let inspected = inspect_skill_package(&root, None, None).expect("valid inspection");
        let closure = inspected
            .as_object()
            .and_then(|value| value.get("closure"))
            .and_then(JsonValue::as_object)
            .expect("closure");
        assert_eq!(
            closure.get("direct_external_skill_edges"),
            Some(&JsonValue::Array(vec![JsonValue::Object(
                JsonObject::from([
                    ("method".to_owned(), JsonValue::String("brief".to_owned())),
                    ("skill".to_owned(), JsonValue::String("research".to_owned())),
                ])
            )]))
        );
        Ok(())
    }
}
