//! The skills a workspace can call, as a person weighs them before a loop
//! runs one (`runx.skills.v1`): those runx bundles, its own, and those a
//! registry added to it, each with who it is, how far the registry vouches
//! for it, and what a run of each method can do over its whole closure.
//!
//! Reading them fetches nothing and writes nowhere a person keeps. runx
//! weighs the skills it bundles once a process, in a scratch home of its own,
//! since their bytes are the binary's; a workspace's skills name a bundled
//! child by `runx/<name>`, and take what it can do from that weighing.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use runx_contracts::TrustTier;
use runx_contracts::schema::NonEmptyString;
use runx_contracts::views::{BrokenSkill, LoopTemplate, Skill, SkillMethod};

use super::LoadedSkillPackage;
use super::held::Read;
use super::inspection::ClosureInspector;
use crate::holds::Holds;
use crate::identity::PackageIdentity;
use crate::kernel::connectors::PluginIndexes;
use crate::paths::{RUNX_CWD_ENV, RUNX_HOME_ENV, RunxPaths};
use crate::registry::SignedPackage;

/// A skill a workspace can call, and whether it's offered to a person:
/// it's public, or it ships a loop to start. One that isn't is
/// shown only when a loop calls it.
#[derive(Clone, Debug)]
pub struct WeighedSkill {
    pub skill: Skill,
    pub offered: bool,
    /// It's public: not one of runx's or a package's own parts,
    /// which only other skills call.
    pub listed: bool,
}

/// The skills runx bundles, by name.
///
/// # Errors
///
/// Returns why the bundle runx carries couldn't be weighed.
pub fn bundled_skills() -> Result<Vec<WeighedSkill>, String> {
    Ok(bundled()?
        .iter()
        .map(|weighed| WeighedSkill {
            skill: weighed.skill.clone(),
            offered: offered(weighed.public, &weighed.skill),
            listed: weighed.public,
        })
        .collect())
}

/// The skills the workspace at `cwd`, named `workspace`, holds itself: its
/// own and those a registry added to it, by package directory, and each
/// package of its own that doesn't load.
///
/// # Errors
///
/// Returns why its directories couldn't be read, or the bundle runx carries
/// couldn't be weighed.
pub fn workspace_skills(
    env: &BTreeMap<String, String>,
    cwd: &Path,
    workspace: &NonEmptyString,
) -> Result<WorkspaceSkills, String> {
    let paths = RunxPaths::resolve(env, cwd);
    let key = (
        crate::execution::engine::workspace_env_digest(env),
        cwd.to_path_buf(),
        workspace.as_str().to_owned(),
    );
    let weighing = match WEIGHED
        .get(&key)
        .filter(|held| held.read.iter().all(Read::stands))
    {
        Some(held) => held,
        None => {
            let (weighing, stands) = weigh_workspace(env, &paths, workspace)?;
            let weighing = Arc::new(weighing);
            if stands {
                WEIGHED.hold(key, Arc::clone(&weighing));
            }
            weighing
        }
    };
    // A registry's statement of a tier holds until it ends, so each read
    // states it as it stands now.
    let (mut skills, broken) = weighing.skills.clone();
    for (index, signed) in &weighing.signed {
        if let Some(weighed) = skills.get_mut(*index) {
            weighed.skill.tier = Some(crate::registry::tiers::kept_tier(signed, env, &paths));
        }
    }
    Ok((skills, broken))
}

/// A workspace's skills as runx weighs them: those it can call, and each of
/// its own packages that doesn't load.
type WorkspaceSkills = (Vec<WeighedSkill>, Vec<BrokenSkill>);

/// A workspace's skills as weighed, with who signed each one a registry
/// signed, by its place among them, and everything the weighing read.
struct Weighing {
    skills: WorkspaceSkills,
    signed: Vec<(usize, SignedPackage)>,
    read: Vec<Read>,
}

/// Each workspace's weighing this process holds, by the digest of the
/// workspace's environment, its directory and name, while everything it read
/// stands: so a
/// view that shows a workspace's skills reads their stamps, not their bytes.
static WEIGHED: Holds<([u8; 32], PathBuf, String), Arc<Weighing>> = Holds::new();

/// Let go of every weighing no read asked for since the sweep before.
pub(crate) fn sweep() {
    WEIGHED.sweep();
    WEIGHTS.sweep();
}

/// The skills the workspace at `paths` holds, weighed, and whether all the
/// weighing read could be stamped and stood until it was done.
fn weigh_workspace(
    env: &BTreeMap<String, String>,
    paths: &RunxPaths,
    workspace: &NonEmptyString,
) -> Result<(Weighing, bool), String> {
    let (mut directories, discovered) = super::discover_workspace_skill_packages(paths.workspace())
        .map_err(|error| error.to_string())?;
    // What's listed before anything is read, so a package that came or went
    // while the weighing read the rest isn't held as absent or present.
    let mut before = super::held::listed(env, paths);
    before.extend(discovered.into_iter().filter_map(|dir| {
        let stamp = super::listing_stamp(&dir, 1).ok().flatten()?;
        Some(Read::Listing {
            dir,
            depth: 1,
            stamp,
        })
    }));
    for file in ["SKILL.md", runx_parser::PROFILE_FILE] {
        let path = paths.workspace().join(file);
        if let Some(stamp) = super::file_stamp(&path).ok().flatten() {
            before.push(Read::File { path, stamp });
        }
    }
    directories.extend(
        crate::registry::installed_under(&paths.added_skills())?
            .into_iter()
            .map(|held| held.directory),
    );
    let mut skills = Vec::new();
    let mut broken = Vec::new();
    let mut signed = Vec::new();
    let mut packages = Vec::new();
    let mut unloaded = Vec::new();
    let mut plugin_indexes = PluginIndexes::default();
    for directory in directories {
        let weighed = super::load_validated_skill_package(&directory)
            .map_err(|error| error.to_string())
            .and_then(|loaded| {
                weighed_skill(Arc::new(loaded), env, paths, workspace, &mut plugin_indexes)
            });
        match weighed {
            Ok(weighed) => {
                packages.extend(weighed.read);
                if let Some(skill) = weighed.skill {
                    if let Some(by) = weighed.signed {
                        signed.push((skills.len(), by));
                    }
                    skills.push(skill);
                }
            }
            Err(why) => {
                broken.push(BrokenSkill {
                    workspace: workspace.clone(),
                    path: crate::path_util::project_path(paths.workspace(), &directory).into(),
                    why: why.into(),
                });
                unloaded.push(directory);
            }
        }
    }
    let read = (|| {
        let mut read = super::held::packages_read(packages.iter().map(AsRef::as_ref), env)?;
        // A package that doesn't load is read again once its files change.
        for root in unloaded {
            let files = super::package_stamp(&root).ok()??;
            let signature =
                super::file_stamp(&root.join(crate::registry::SIGNATURE_FILE)).ok()??;
            read.push(Read::Package {
                root,
                files,
                signature,
            });
        }
        for listing in before {
            if !listing.stands() {
                return None;
            }
            read.push(listing);
        }
        Some(read)
    })();
    let stands = read.is_some();
    Ok((
        Weighing {
            skills: (skills, broken),
            signed,
            read: read.unwrap_or_default(),
        },
        stands,
    ))
}

/// The packages of the skills named `name` that a run in the workspace at
/// `cwd`, named `workspace`, can call: those runx bundles and those the
/// workspace holds, its own and those a registry added to it.
///
/// # Errors
///
/// Returns why the skills here couldn't be read.
pub fn packages_named(
    env: &BTreeMap<String, String>,
    cwd: &Path,
    workspace: &NonEmptyString,
    name: &str,
) -> Result<Vec<String>, String> {
    let mut packages = bundled_skills()?
        .into_iter()
        .chain(workspace_skills(env, cwd, workspace)?.0)
        .filter(|weighed| weighed.skill.name.as_str() == name)
        .map(|weighed| weighed.skill.package.as_str().to_owned())
        .collect::<Vec<_>>();
    packages.sort();
    packages.dedup();
    Ok(packages)
}

/// Who the skill a loop's `calls` names is, from what is here, as a run
/// resolves it: a path's package by its identity, `runx/<name>` for one runx
/// bundles, else a registry ref's `<publisher>/<name>`. Nothing is fetched,
/// so a ref the project doesn't hold yet still names who it will be.
#[must_use]
pub fn package_named(env: &BTreeMap<String, String>, cwd: &Path, skill: &str) -> Option<String> {
    let local = RunxPaths::resolve(env, cwd).existing_input(skill);
    if local.exists() {
        let loaded = super::load_validated_skill_package(&local).ok()?;
        return crate::identity::skill_identity(&loaded, env)
            .ok()
            .map(|identity| identity.name());
    }
    if crate::registry::is_bundled_reference(skill) {
        return Some(skill.to_owned());
    }
    let reference = runx_parser::registry_ref(skill).unwrap_or(skill);
    Some(crate::registry::parse_registry_ref(reference).skill_id)
}

/// Each method as runx weighed it over its closure, by method.
type MethodWeights = BTreeMap<String, MethodWeight>;

/// A bundled skill as weighed: its view, whether it's offered, what its
/// default method is, for a child step that names none, and each method's
/// weight over its closure.
struct WeighedBundled {
    skill: Skill,
    public: bool,
    default_method: Option<String>,
    weights: MethodWeights,
}

/// The bundle as weighed, kept once it is: a weighing that failed is tried
/// again by the next read, so a passing trouble, such as a full temporary
/// directory, lasts no longer than itself.
fn bundled() -> Result<Arc<Vec<WeighedBundled>>, String> {
    static BUNDLED: Mutex<Option<Arc<Vec<WeighedBundled>>>> = Mutex::new(None);
    let mut kept = BUNDLED
        .lock()
        .map_err(|_| "a weighing of the bundle panicked".to_owned())?;
    if let Some(weighed) = kept.as_ref() {
        return Ok(Arc::clone(weighed));
    }
    let weighed = Arc::new(weigh_bundled()?);
    *kept = Some(Arc::clone(&weighed));
    Ok(weighed)
}

/// Each bundled skill materialized into a scratch home and weighed there, its
/// bundled children walked with it, then the scratch home removed.
fn weigh_bundled() -> Result<Vec<WeighedBundled>, String> {
    let scratch = Scratch::new()?;
    let workspace = scratch.0.join("workspace");
    std::fs::create_dir_all(&workspace)
        .map_err(|error| format!("making a scratch workspace: {error}"))?;
    let env = BTreeMap::from([
        (
            RUNX_HOME_ENV.to_owned(),
            scratch.0.join("home").display().to_string(),
        ),
        (RUNX_CWD_ENV.to_owned(), workspace.display().to_string()),
    ]);
    let paths = RunxPaths::resolve(&env, &workspace);
    let mut weighed = Vec::new();
    let mut plugin_indexes = PluginIndexes::default();
    for bundled in crate::registry::bundled_skills()? {
        let package = bundled
            .validated_package()
            .map_err(|error| format!("{}: {error}", bundled.skill_id))?;
        // The orientation manual has no profile, and so nothing to run.
        let Some(manifest) = package.root_manifest() else {
            continue;
        };
        let installed =
            crate::registry::materialize_bundled_skill(&bundled.skill_id, &paths, None)?
                .ok_or_else(|| format!("{} is not in the bundle", bundled.skill_id))?;
        let loaded = Arc::new(
            super::load_validated_skill_package(&installed.destination)
                .map_err(|error| format!("{}: {error}", bundled.skill_id))?,
        );
        let (methods, weights, _) = methods(&loaded, &env, false, &mut plugin_indexes)?;
        weighed.push(WeighedBundled {
            skill: Skill {
                name: manifest.skill.as_str().into(),
                package: bundled.skill_id.as_str().into(),
                calls: bundled.skill_id.as_str().into(),
                workspace: None,
                version: manifest.version.as_deref().map(Into::into),
                tier: Some(TrustTier::FirstParty),
                description: package.skill.description.clone(),
                mark: mark(&loaded),
                template: template(&loaded, bundled.skill_id.as_str()),
                view: page(&loaded),
                package_digest: loaded.package.package_digest.as_str().into(),
                default_method: manifest
                    .default_method()
                    .map(|method| method.name.as_str().into()),
                methods,
                loops: Vec::new(),
            },
            public: manifest.is_public(),
            default_method: manifest.default_method().map(|method| method.name.clone()),
            weights,
        });
    }
    weighed.sort_by(|left, right| left.skill.name.cmp(&right.skill.name));
    Ok(weighed)
}

/// A package of a workspace as weighed: the skill it is, none when it has
/// no profile to run; who signed it, when a registry did; and every package
/// its weighing read, its own among them.
struct WeighedPackage {
    skill: Option<WeighedSkill>,
    signed: Option<SignedPackage>,
    read: Vec<Arc<LoadedSkillPackage>>,
}

/// The skill `loaded` is, held in `workspace`.
fn weighed_skill(
    loaded: Arc<LoadedSkillPackage>,
    env: &BTreeMap<String, String>,
    paths: &RunxPaths,
    workspace: &NonEmptyString,
    plugin_indexes: &mut PluginIndexes,
) -> Result<WeighedPackage, String> {
    let Some(manifest) = loaded.manifest() else {
        return Ok(WeighedPackage {
            skill: None,
            signed: None,
            read: vec![loaded],
        });
    };
    let identity = crate::identity::skill_identity(&loaded, env)?;
    let (version, tier) = match &identity {
        PackageIdentity::Signed(signed) => (
            Some(signed.version.as_str().into()),
            Some(crate::registry::tiers::kept_tier(signed, env, paths)),
        ),
        PackageIdentity::Bundled { .. } => (
            manifest.version.as_deref().map(Into::into),
            Some(TrustTier::FirstParty),
        ),
        PackageIdentity::Project { .. } => (manifest.version.as_deref().map(Into::into), None),
    };
    let calls = match &identity {
        PackageIdentity::Project { .. } => format!(
            "./{}",
            crate::path_util::project_path(paths.workspace(), &loaded.package_root)
        ),
        PackageIdentity::Signed(signed) => {
            format!("registry:{}@{}", signed.name, signed.version)
        }
        PackageIdentity::Bundled { .. } => identity.name(),
    };
    let template = template(&loaded, &calls);
    let (methods, _, read) = methods(&loaded, env, true, plugin_indexes)?;
    let skill = Skill {
        name: manifest.skill.as_str().into(),
        calls: calls.into(),
        package: identity.name().into(),
        workspace: Some(workspace.clone()),
        version,
        tier,
        description: loaded.package.skill.description.clone(),
        mark: mark(&loaded),
        template,
        view: page(&loaded),
        package_digest: loaded.package.package_digest.as_str().into(),
        default_method: manifest
            .default_method()
            .map(|method| method.name.as_str().into()),
        methods,
        loops: Vec::new(),
    };
    Ok(WeighedPackage {
        skill: Some(WeighedSkill {
            offered: offered(manifest.is_public(), &skill),
            listed: manifest.is_public(),
            skill,
        }),
        signed: match identity {
            PackageIdentity::Signed(signed) => Some(signed),
            _ => None,
        },
        read,
    })
}

fn offered(public: bool, skill: &Skill) -> bool {
    skill.methods.iter().any(|method| {
        method.launches.as_ref().is_some_and(|launches| {
            launches.contains(&runx_contracts::views::SkillLaunch::Run)
                || launches.contains(&runx_contracts::views::SkillLaunch::Loop)
        }) || (method.launches.is_none() && (public || skill.template.is_some()))
    })
}

/// The loop `loaded` ships to start from, as a loop made from it as skill
/// `named` writes it, read the one way every door reads it: none when it
/// ships none, or ships one that isn't a loop, which inspecting it says.
fn template(loaded: &LoadedSkillPackage, named: &str) -> Option<LoopTemplate> {
    let document = super::shipped_loop(&loaded.package, named).ok()??.document;
    let at = |pointer: &str| document_at(&document, pointer);
    let text = |pointer: &str| {
        at(pointer)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    let goal = text("/goal/says").map(|says| runx_contracts::views::WrittenGoal {
        says,
        evaluator: text("/goal/evaluator").unwrap_or_default(),
        window: text("/goal/window").unwrap_or_default(),
        met: at("/goal/met")
            .and_then(|met| serde_json::from_value(met.clone()).ok())
            .unwrap_or_default(),
        revise: text("/goal/revise"),
    });
    Some(LoopTemplate {
        calls: text("/calls").map(runx_contracts::loops::CallsText),
        brief: text("/brief"),
        inputs: at("/inputs")
            .and_then(|inputs| serde_json::from_value(inputs.clone()).ok())
            .unwrap_or_default(),
        on: at("/on")
            .and_then(|on| serde_json::from_value(on.clone()).ok())
            .unwrap_or_default(),
        goal,
        ends: text("/ends"),
        gives: at("/commands/give")
            .and_then(|give| serde_json::from_value(give.clone()).ok())
            .unwrap_or_default(),
    })
}

/// The value at `pointer` in `document`.
fn document_at<'a>(
    document: &'a serde_json::Map<String, serde_json::Value>,
    pointer: &str,
) -> Option<&'a serde_json::Value> {
    let mut parts = pointer.trim_start_matches('/').split('/');
    let first = document.get(parts.next()?)?;
    parts.try_fold(first, |value, part| value.get(part))
}

/// A package's methods as weighed, each method's weight, and every package
/// the weighing read.
type MethodsWeighed = (
    Vec<SkillMethod>,
    MethodWeights,
    Vec<Arc<LoadedSkillPackage>>,
);

/// Each method of `loaded`, weighed over its closure, each method's weight,
/// and every package the weighing read. With `bundled_apart`, a bundled
/// child adds what its own weighing found.
fn methods(
    loaded: &Arc<LoadedSkillPackage>,
    env: &BTreeMap<String, String>,
    bundled_apart: bool,
    plugin_indexes: &mut PluginIndexes,
) -> Result<MethodsWeighed, String> {
    let Some(manifest) = loaded.manifest() else {
        return Ok((Vec::new(), BTreeMap::new(), vec![Arc::clone(loaded)]));
    };
    let mut inspector =
        ClosureInspector::for_weighing(Arc::clone(loaded), env, bundled_apart, plugin_indexes)
            .map_err(|error| error.to_string())?;
    let mut weights = BTreeMap::new();
    let methods = manifest
        .methods
        .values()
        .map(|method| {
            let weighed = weigh(&mut inspector, &method.name)
                .map_err(|error| format!("{}#{}: {error}", manifest.skill, method.name))?;
            let (pauses, spends) = (weighed.pauses, weighed.spends);
            weights.insert(method.name.clone(), weighed);
            Ok(SkillMethod {
                name: method.name.as_str().into(),
                purpose: method.description.clone(),
                launches: method.launches.clone(),
                connector_choices: manifest
                    .connectors
                    .values()
                    .filter_map(|connector| {
                        let path = connector.choose.as_deref()?.strip_prefix("$input.")?;
                        let mut segments = path.split('.');
                        method.inputs.get(segments.next()?)?;
                        Some((
                            path.to_owned(),
                            connector
                                .from
                                .iter()
                                .map(|name| name.as_str().into())
                                .collect(),
                        ))
                    })
                    .collect(),
                inputs: crate::skill_package::method_inputs(method),
                input_schema: method.input_schema(),
                step_outputs: method
                    .workflow
                    .steps
                    .iter()
                    .filter_map(|step| step.outputs.as_ref())
                    .flat_map(|fields| fields.keys())
                    .map(|field| field.as_str().into())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
                pauses,
                spends,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok((methods, weights, inspector.packages_read()))
}

/// The connectors a run of `skill`'s method `method`, as a loop's `calls`
/// names it, may call over its whole closure: those it binds and those its
/// bundled children bind. Nothing is fetched or materialized, so a registry
/// skill the project doesn't hold yet reaches none.
///
/// # Errors
///
/// Returns why the skill here doesn't weigh.
pub fn skill_connectors(
    env: &BTreeMap<String, String>,
    cwd: &Path,
    skill: &str,
    method: &str,
) -> Result<BTreeSet<String>, String> {
    Ok(match method_weight(env, cwd, skill, method)? {
        Weight::Of(weight) => weight.connectors,
        Weight::Unheld | Weight::NoMethod => BTreeSet::new(),
    })
}

/// Whether a run of `skill`'s method `method`, as a loop's `calls` names
/// it, can open a model's turn anywhere in its closure. A registry skill
/// the project doesn't hold yet can, since its steps can't be read until
/// it's fetched; a method the skill doesn't have opens none, and its launch
/// is refused on its own.
///
/// # Errors
///
/// Returns why the skill here doesn't weigh.
pub fn method_opens_turns(
    env: &BTreeMap<String, String>,
    cwd: &Path,
    skill: &str,
    method: &str,
) -> Result<bool, String> {
    Ok(match method_weight(env, cwd, skill, method)? {
        Weight::Of(weight) => weight.turns,
        Weight::Unheld => true,
        Weight::NoMethod => false,
    })
}

/// A method as runx can weigh it here.
#[derive(Clone)]
enum Weight {
    Of(MethodWeight),
    /// A registry skill the project doesn't hold, which nothing here can
    /// weigh until it's fetched.
    Unheld,
    /// The skill has no such method.
    NoMethod,
}

/// `skill`'s method `method` as runx weighs it here, over its whole closure:
/// held while everything the weighing read stands, as a workspace's skills
/// are, since each view of a loop asks it of the skill the loop calls.
fn method_weight(
    env: &BTreeMap<String, String>,
    cwd: &Path,
    skill: &str,
    method: &str,
) -> Result<Weight, String> {
    let paths = RunxPaths::resolve(env, cwd);
    let local = paths.existing_input(skill);
    if !local.exists() && crate::registry::is_bundled_reference(skill) {
        return Ok(bundled()?
            .iter()
            .find(|weighed| weighed.skill.package.as_str() == skill)
            .and_then(|weighed| weighed.weights.get(method).cloned())
            .map_or(Weight::NoMethod, Weight::Of));
    }
    let key = (
        crate::execution::engine::workspace_env_digest(env),
        cwd.to_path_buf(),
        skill.to_owned(),
        method.to_owned(),
    );
    if let Some(held) = WEIGHTS.get(&key)
        && held.0.iter().all(Read::stands)
    {
        return Ok(held.1.clone());
    }
    let before = super::held::listed(env, &paths);
    let (weight, packages) = weigh_method(env, &paths, &local, skill, method)?;
    let read =
        super::held::packages_read(packages.iter().map(AsRef::as_ref), env).and_then(|mut read| {
            for listing in before {
                if !listing.stands() {
                    return None;
                }
                read.push(listing);
            }
            Some(read)
        });
    if let Some(read) = read {
        WEIGHTS.hold(key, Arc::new((read, weight.clone())));
    }
    Ok(weight)
}

/// Each method weighed for a loop's `calls`, by the workspace's environment
/// and directory, the skill as `calls` names it, and the method: what it
/// read, and its weight.
static WEIGHTS: Holds<WeightKey, Arc<(Vec<Read>, Weight)>> = Holds::new();

/// Whose weight it is: the digest of the workspace's environment, its
/// directory, the skill as a loop's `calls` names it, and the method.
type WeightKey = ([u8; 32], PathBuf, String, String);

/// `skill`'s method `method` weighed, from `local` when it's a path here,
/// and every package the weighing read.
fn weigh_method(
    env: &BTreeMap<String, String>,
    paths: &RunxPaths,
    local: &Path,
    skill: &str,
    method: &str,
) -> Result<(Weight, Vec<Arc<LoadedSkillPackage>>), String> {
    let directory = if local.exists() {
        local.to_path_buf()
    } else {
        let reference = runx_parser::registry_ref(skill).unwrap_or(skill);
        match crate::execution::workflow::installed_registry_skill(reference, paths)
            .map_err(|error| error.to_string())?
        {
            Some(directory) => directory,
            None => return Ok((Weight::Unheld, Vec::new())),
        }
    };
    let loaded = Arc::new(
        super::load_validated_skill_package(&directory).map_err(|error| error.to_string())?,
    );
    if !loaded
        .manifest()
        .is_some_and(|manifest| manifest.methods.contains_key(method))
    {
        return Ok((Weight::NoMethod, vec![loaded]));
    }
    let mut plugin_indexes = PluginIndexes::default();
    let mut inspector = ClosureInspector::for_weighing(loaded, env, true, &mut plugin_indexes)
        .map_err(|error| error.to_string())?;
    let weight = weigh(&mut inspector, method)?;
    Ok((Weight::Of(weight), inspector.packages_read()))
}

/// A method and its bundled children, as runx weighed them.
#[derive(Clone)]
struct MethodWeight {
    pauses: bool,
    spends: bool,
    /// It can open a model's turn.
    turns: bool,
    connectors: BTreeSet<String>,
}

fn weigh(inspector: &mut ClosureInspector<'_>, method: &str) -> Result<MethodWeight, String> {
    let weighed = inspector.weigh(method).map_err(|error| error.to_string())?;
    let mut result = MethodWeight {
        pauses: weighed.asks,
        spends: weighed.spends,
        turns: weighed.turns,
        connectors: weighed.connectors,
    };
    for child in bundled_children(&weighed.bundled_children)? {
        result.pauses |= child.pauses;
        result.spends |= child.spends;
        result.turns |= child.turns;
        result.connectors.extend(child.connectors);
    }
    Ok(result)
}

/// The bundled methods a closure calls, as runx weighed them: each named
/// method, or its skill's default.
fn bundled_children(
    children: &BTreeSet<(String, Option<String>)>,
) -> Result<Vec<MethodWeight>, String> {
    // Weighing the bundle itself walks its children, so it asks for none.
    if children.is_empty() {
        return Ok(Vec::new());
    }
    let bundled = bundled()?;
    children
        .iter()
        .map(|(skill, method)| {
            let weighed = bundled
                .iter()
                .find(|weighed| weighed.skill.package.as_str() == skill)
                .ok_or_else(|| format!("{skill} is not a skill runx bundles"))?;
            let method = method
                .as_deref()
                .or(weighed.default_method.as_deref())
                .ok_or_else(|| format!("{skill} has several methods and the call names none"))?;
            weighed
                .weights
                .get(method)
                .cloned()
                .ok_or_else(|| format!("{skill} has no method {method}"))
        })
        .collect()
}

fn mark(loaded: &LoadedSkillPackage) -> Option<String> {
    loaded
        .package
        .file_text(runx_parser::mark::MARK_FILE)
        .map(str::to_owned)
}

/// The digest of the page `loaded` ships, when it ships one.
fn page(loaded: &LoadedSkillPackage) -> Option<NonEmptyString> {
    loaded
        .package
        .source_digests
        .get(runx_parser::view::VIEW_FILE)
        .map(|digest| digest.as_str().into())
}

/// The page the workspace at `cwd`, named `workspace`, holds in its own
/// skill at `path`, such as `skills/brief`: none when no skill of its own is
/// there, or it ships no page. Only a package the workspace's skills are
/// found among is read, so a path never reaches outside them.
///
/// # Errors
///
/// Returns why the workspace's skills couldn't be listed, or that package
/// doesn't load.
pub fn skill_page(
    env: &BTreeMap<String, String>,
    cwd: &Path,
    workspace: &NonEmptyString,
    path: &str,
) -> Result<Option<runx_contracts::views::SkillPage>, String> {
    let paths = RunxPaths::resolve(env, cwd);
    let Some(directory) = super::discover_workspace_skill_package_dirs(paths.workspace())
        .map_err(|error| error.to_string())?
        .into_iter()
        .find(|directory| crate::path_util::project_path(paths.workspace(), directory) == path)
    else {
        return Ok(None);
    };
    let loaded =
        super::load_validated_skill_package(&directory).map_err(|error| error.to_string())?;
    let (Some(text), Some(digest)) = (
        loaded.package.file_text(runx_parser::view::VIEW_FILE),
        loaded
            .package
            .source_digests
            .get(runx_parser::view::VIEW_FILE),
    ) else {
        return Ok(None);
    };
    Ok(Some(runx_contracts::views::SkillPage {
        schema: runx_contracts::views::SkillPageSchema::V1,
        workspace: workspace.clone(),
        calls: format!("./{path}").into(),
        package_digest: loaded.package.package_digest.as_str().into(),
        page_digest: digest.as_str().into(),
        page: text.to_owned(),
    }))
}

/// A directory of runx's own for one weighing, removed when it's done.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Self, String> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let directory =
            std::env::temp_dir().join(format!("runx-weigh-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&directory)
            .map_err(|error| format!("making {}: {error}", directory.display()))?;
        Ok(Self(directory))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // A scratch directory left behind costs only its space in the
        // system's temporary directory, which the system clears.
        let _removed = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::collections::BTreeMap;
    use std::fs;
    use std::path::Path;

    fn skill(dir: &Path, description: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            format!(
                "---\nname: {}\ndescription: {description}\n---\n\nRead.\n",
                dir.file_name().unwrap().to_string_lossy()
            ),
        )
        .unwrap();
        fs::write(
            dir.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  read:\n    steps:\n      - id: read\n        operation: acme-weather/record.read\n        inputs: {}\n",
        )
        .unwrap();
    }

    fn connector(connectors: &Path, description: &str) {
        let dir = connectors.join("acme-weather");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("connector.yaml"),
            format!(
                "schema: runx.connector.v1\nname: acme-weather\ntitle: Acme\ndescription: {description}\nauth: {{none: {{}}}}\nplacements: {{local: {{auth: [none]}}}}\noperations:\n  record.read:\n    description: Read a record.\n    verb: read\n    scopes: [record.read]\n    target: {{template: \"acme://records\"}}\n"
            ),
        )
        .unwrap();
    }

    /// A view reads a workspace's skills as often as its client reads it:
    /// they're weighed again only once a file the weighing read changed, a
    /// package came, or a connector it reached moved, and never for a run's
    /// own environment.
    #[test]
    fn a_workspaces_skills_are_weighed_again_only_once_what_the_weighing_read_moves() {
        let test = concat!(
            module_path!(),
            "::a_workspaces_skills_are_weighed_again_only_once_what_the_weighing_read_moves"
        );
        let walked = crate::work_counts::alone(test, || {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let work = root.join("work");
            skill(&work.join("skills/forecast"), "Read the forecast.");
            skill(&work.join("skills/outlook"), "Read the outlook.");
            connector(&work.join("connectors"), "Far.");
            let env = BTreeMap::from([
                (
                    "RUNX_HOME".to_owned(),
                    root.join("home").display().to_string(),
                ),
                ("RUNX_CWD".to_owned(), work.display().to_string()),
                (
                    "RUNX_PROJECT_DIR".to_owned(),
                    root.join("project").display().to_string(),
                ),
            ]);
            let mut run = env.clone();
            run.insert(
                crate::execution::engine::RUNX_RUN_ID_ENV.to_owned(),
                "run_one".to_owned(),
            );
            let workspace = "work".into();
            // The walks a read of the workspace's skills made, and how many
            // skills it gave.
            let read = |env: &BTreeMap<String, String>| {
                let before = crate::work_counts::snapshot().closure_walks;
                let (skills, broken) = super::workspace_skills(env, &work, &workspace).unwrap();
                assert!(broken.is_empty(), "{broken:?}");
                (
                    crate::work_counts::snapshot().closure_walks - before,
                    skills.len(),
                )
            };
            let mut walked = vec![read(&env), read(&env), read(&run)];
            skill(&work.join("skills/forecast"), "Read the forecast, again.");
            walked.extend([read(&env), read(&env)]);
            skill(&work.join("skills/tides"), "Read the tides.");
            walked.extend([read(&env), read(&env)]);
            connector(&work.join("connectors"), "Farther.");
            walked.extend([read(&env), read(&env)]);
            walked
        });
        let weighed = |(walks, _): &(u64, usize)| *walks > 0;
        assert!(weighed(&walked[0]), "the first read weighs: {walked:?}");
        assert!(
            !weighed(&walked[1]) && !weighed(&walked[2]),
            "nothing moved, and a run's own id moves nothing: {walked:?}"
        );
        assert!(
            weighed(&walked[3]),
            "an edited skill is weighed again: {walked:?}"
        );
        assert!(!weighed(&walked[4]), "{walked:?}");
        assert!(
            weighed(&walked[5]),
            "a skill that came is weighed: {walked:?}"
        );
        assert_eq!(walked[5].1, 3, "{walked:?}");
        assert!(!weighed(&walked[6]), "{walked:?}");
        assert!(
            weighed(&walked[7]),
            "a connector it reached moved: {walked:?}"
        );
        assert!(!weighed(&walked[8]), "{walked:?}");
    }
}
