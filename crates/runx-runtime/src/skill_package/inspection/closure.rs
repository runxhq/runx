// Module rationale: closure inspection keeps package traversal,
// registry-edge classification, cycle detection, and summary projection in one
// canonical walk.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use runx_contracts::connector::{ConnectorName, Digest};
use runx_contracts::{EnvironmentRequirements, JsonObject, JsonValue, sha256_prefixed};
use runx_parser::{StepKind, ToolTarget, WorkflowStep};
use serde::{Deserialize, Serialize};

use super::super::LoadedSkillPackage;
use super::SkillInspectionError;
use crate::identity::PackageIdentity;
use crate::kernel::connectors::LoadedConnector;
use crate::registry::SignedPackage;

#[derive(Default)]
struct ClosureAccumulator {
    children: BTreeMap<PathBuf, Vec<crate::skill_package::Child>>,
    components: BTreeSet<String>,
    skill_edges: BTreeSet<String>,
    direct_external_skill_edges: BTreeSet<DirectExternalSkillEdge>,
    unresolved_skill_edges: BTreeSet<String>,
    /// Registry context skills the project does not hold; reported, never
    /// part of the closure.
    unheld_context_registry_refs: BTreeSet<String>,
    /// Every registry ref a step or context skill of the closure names,
    /// held or not.
    registry_refs: BTreeSet<String>,
    /// The registry refs the closure's own packages name, which a publish
    /// carries: those its registry children name are their publishers'.
    local_registry_refs: BTreeSet<String>,
    package_bindings: BTreeSet<ExecutionPackageBinding>,
    /// Each connector the closure binds, as its package resolved it.
    connector_bindings: BTreeMap<ExecutionConnectorBinding, Arc<LoadedConnector>>,
    local_packages: BTreeMap<PathBuf, BTreeSet<runx_contracts::PacketId>>,
    local_skill_edges: BTreeSet<LocalSkillEdge>,
    /// Every package the closure binds, as it was loaded, by its canonical
    /// directory.
    packages: BTreeMap<PathBuf, Arc<LoadedSkillPackage>>,
    /// Every method the closure binds, by its package's directory: where a run
    /// may admit an operation.
    methods: BTreeSet<(PathBuf, String)>,
    profiles: BTreeSet<String>,
    environment_required: BTreeSet<String>,
    environment_optional: BTreeSet<String>,
    has_prerequisites: bool,
    turns: usize,
    declared_artifact: bool,
    /// Who each package the closure binds is, by its package root, when the
    /// walk binds a run (D30).
    identities: BTreeMap<PathBuf, BoundIdentity>,
    /// Each `project:<name>` the closure binds, and the directory that is it.
    project_roots: BTreeMap<String, PathBuf>,
    /// Each package a package incorporates, by its carrier's root and its own
    /// name, and the directory that is it: its streams live at
    /// `<carrier>/<name>/...`, so one name is one directory.
    incorporated_roots: BTreeMap<(PathBuf, String), PathBuf>,
    /// Whether a run can stop and wait on a person: a step asks, a turn or
    /// script may ask, or a method or step's writes wait on an approval.
    asks: bool,
    /// Each operation a step, turn or script may call, by the directory of
    /// the method that names it and the requirement it names.
    operations: BTreeSet<(PathBuf, String, String)>,
    /// The connectors each requirement binds, by the directory of the method
    /// whose package declares it.
    requirement_connectors: BTreeMap<(PathBuf, String), Vec<ConnectorName>>,
    /// The bundled skills the closure calls, by `runx/<name>` and the method
    /// named, when a walk weighs them apart rather than walking them.
    bundled_children: BTreeSet<(String, Option<String>)>,
}

/// Who a bound package is, and whether that is its own identity or the one
/// of the package that carries it.
struct BoundIdentity {
    identity: PackageIdentity,
    own: bool,
}

/// How the walk reached a package, which is what its identity follows from.
enum Reach {
    /// Bound by itself: a run's root, or a fixture package a test runs.
    Root,
    /// A `registry:` reference: its installed copy, verified, or the
    /// person's own copy, which answers their own references (§6.5).
    Registry(Option<SignedPackage>),
    /// `runx/<name>`, the skill this runx bundles.
    Bundled(String),
    /// A relative `skill:` path inside the package rooted here, which it
    /// incorporates.
    Incorporated(PathBuf),
}

impl ClosureAccumulator {
    fn extend_environment(&mut self, environment: &runx_contracts::EnvironmentRequirements) {
        self.environment_required
            .extend(environment.required.iter().cloned());
        self.environment_optional
            .extend(environment.optional.iter().cloned());
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct LocalSkillEdge {
    pub source_package_root: PathBuf,
    pub workflow_directory: PathBuf,
    pub reference: String,
    pub target_package_root: PathBuf,
}

#[derive(Default)]
pub(crate) struct LocalClosure {
    /// Each package the closure runs, with the packets its methods declare.
    pub packages: BTreeMap<PathBuf, BTreeSet<runx_contracts::PacketId>>,
    pub skill_edges: BTreeSet<LocalSkillEdge>,
    /// Every registry ref those packages name.
    pub registry_refs: BTreeSet<String>,
}

#[derive(Serialize)]
struct Closure<'a> {
    digest: String,
    runx_version: String,
    fully_bound: bool,
    summary: String,
    components: Vec<String>,
    skill_edges: Vec<String>,
    direct_external_skill_edges: Vec<DirectExternalSkillEdge>,
    unresolved_skill_edges: Vec<String>,
    package_bindings: Vec<PackageView<'a>>,
    connector_bindings: &'a [ExecutionConnectorBinding],
    turns: u64,
    declared_artifact: bool,
    profiles: Vec<String>,
    #[serde(skip_serializing_if = "EnvironmentRequirements::is_empty")]
    environment: EnvironmentRequirements,
}

/// The public inspection describes source locations. The durable
/// admission below carries only the fields in the closure digest.
#[derive(Serialize)]
struct PackageView<'a> {
    skill: &'a str,
    method: &'a str,
    package_digest: &'a str,
    source_kind: ExecutionPackageSourceKind,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    input_packet_schemas: &'a Vec<PacketSchemaBinding>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    external_output_schemas: &'a Vec<PacketSchemaBinding>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    guidance: &'a BTreeMap<String, String>,
    source_path: &'a str,
    source_files: &'a [String],
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecutionPackageBinding {
    skill: String,
    method: String,
    package_digest: String,
    signature: Option<String>,
    empty_tool_root: bool,
    workspace_tools: Option<bool>,
    tool_selection_digest: Option<String>,
    guidance_signatures: BTreeMap<String, String>,
    #[serde(skip)]
    source_kind: ExecutionPackageSourceKind,
    input_packet_schemas: Vec<PacketSchemaBinding>,
    external_output_schemas: Vec<PacketSchemaBinding>,
    guidance: BTreeMap<String, String>,
    #[serde(skip)]
    source_path: String,
    #[serde(skip)]
    source_files: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecutionConnectorBinding {
    connector: ConnectorName,
    manifest_digest: Digest,
    connector_digest: Digest,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum ExecutionPackageSourceKind {
    #[default]
    SourceRoot,
    Registry,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PacketSchemaBinding {
    packet: runx_contracts::PacketId,
    schema_digest: String,
}

/// Admission keeps the ordered inputs to the existing closure digest.
/// Verify against the start, never a digest asserted by the kept file.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Admission {
    packages: Vec<ExecutionPackageBinding>,
    connectors: Vec<ExecutionConnectorBinding>,
}

impl Admission {
    pub(crate) fn proves(&self, expected: &str, root: &LoadedSkillPackage, method: &str) -> bool {
        if closure_digest(&self.packages, &self.connectors, &[]) != expected {
            return false;
        }
        let Some(definition) = root.manifest().and_then(|m| m.methods.get(method)) else {
            return false;
        };
        let mut matched = false;
        for binding in &self.packages {
            if binding.skill != root.package.skill.name
                || binding.method != method
                || binding.package_digest != root.package.package_digest
            {
                continue;
            }
            matched = true;
            for id in crate::packet_schemas::declared_input_packet_ids(&definition.inputs) {
                let Some(entry) = root.resolved_packet_schemas.get(&id) else {
                    return false;
                };
                if !binding
                    .input_packet_schemas
                    .iter()
                    .any(|bound| bound.packet == id && bound.schema_digest == entry.schema.digest)
                {
                    return false;
                }
            }
        }
        matched
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct DirectExternalSkillEdge {
    skill: String,
    method: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EdgeDepth {
    Direct,
    Nested,
}

impl EdgeDepth {
    const fn records_direct_edges(self) -> bool {
        matches!(self, Self::Direct)
    }
}

/// What inspection does with a registry ref the project does not hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnheldRegistryRefs {
    /// Record it as an unresolved edge, so a host can supply it and inspect again.
    Report,
    /// Discover the dependencies of a buyer's run. The signed target
    /// belongs to the buyer's resolution, its implementation to the seller.
    Buyer,
    /// Fail: binding and packaging need every reference present.
    Reject,
}

pub(super) fn inspect_closures(
    loaded: Arc<LoadedSkillPackage>,
    env: Option<&BTreeMap<String, String>>,
    unheld_registry_refs: UnheldRegistryRefs,
) -> Result<JsonObject, SkillInspectionError> {
    let method_names = loaded
        .manifest()
        .map(|manifest| manifest.methods.keys().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    let mut inspector = ClosureInspector::new(loaded, env, unheld_registry_refs)?;
    method_names
        .into_iter()
        .map(|method_name| {
            let closure = inspector.inspect_root_method(&method_name)?;
            Ok((method_name, closure))
        })
        .collect()
}

/// What a run of a method admits: the closure of `loaded`'s method
/// `method_name`, every package it binds as it was loaded, by canonical
/// directory, who each is, by package root, with each signature verified
/// against its exact bytes, and the root of each `project:<name>` it binds
/// as itself (D30).
pub(super) type AdmittedClosure = (
    JsonValue,
    BTreeMap<PathBuf, Arc<LoadedSkillPackage>>,
    BTreeMap<PathBuf, Vec<crate::skill_package::Child>>,
    BTreeMap<PathBuf, PackageIdentity>,
    BTreeMap<String, PathBuf>,
    bool,
    Admission,
);

pub(super) fn inspect_method_closure(
    loaded: Arc<LoadedSkillPackage>,
    method_name: &str,
    env: &BTreeMap<String, String>,
    kept: Option<&crate::skill_package::AdmittedPackages>,
    started: Option<&str>,
    caller: Option<&crate::skill_package::InheritedTools>,
) -> Result<AdmittedClosure, SkillInspectionError> {
    let mut inspector = ClosureInspector::new(loaded, Some(env), UnheldRegistryRefs::Reject)?;
    inspector.identify = true;
    inspector.kept = kept;
    inspector.caller_tools = caller;
    inspector.started = started;
    let mut closure = inspector.inspect_root_method_accumulator(method_name)?;
    let mut packages = std::mem::take(&mut closure.packages);
    // Freeze signed and unsigned packages alike before this binding can
    // escape inspection. Verify the exact envelope the run will keep.
    for loaded in packages.values_mut() {
        if matches!(
            loaded.signature,
            crate::skill_package::Signature::Retained { .. }
        ) {
            continue;
        }
        let Some(bound) = closure.identities.get(&loaded.package_root) else {
            continue;
        };
        if matches!(bound.identity, PackageIdentity::Bundled { .. }) {
            continue;
        }
        let document = loaded.signature_document().map(Arc::from);
        let loaded = Arc::make_mut(loaded);
        loaded.signature = crate::skill_package::Signature::Retained {
            document,
            covered: true,
        };
        if bound.own {
            let signed = crate::identity::signed_skill(
                loaded,
                env,
                &crate::RunxPaths::resolve(env, &loaded.package_root),
            )
            .map_err(SkillInspectionError::Identity)?;
            let expected = match &bound.identity {
                PackageIdentity::Signed(value) => Some(value),
                _ => None,
            };
            if signed.as_ref() != expected {
                return Err(SkillInspectionError::Identity(
                    "the skill signature changed during admission".into(),
                ));
            }
        }
    }
    let mut children = std::mem::take(&mut closure.children);
    for ((parent, reference), (child, signed)) in inspector.reached {
        if packages.contains_key(&parent)
            && packages.contains_key(&child.directory)
            && !crate::registry::is_bundled_reference(&reference)
        {
            children
                .entry(parent)
                .or_default()
                .push(crate::skill_package::Child {
                    reference,
                    directory: child.directory.clone(),
                    kind: if signed.is_some() {
                        crate::skill_package::ChildKind::Installed
                    } else {
                        crate::skill_package::ChildKind::Local
                    },
                });
        }
    }
    let identities = std::mem::take(&mut closure.identities)
        .into_iter()
        .map(|(root, bound)| (root, bound.identity))
        .collect();
    let projects = std::mem::take(&mut closure.project_roots);
    let may_need_launch_setup = closure.has_prerequisites
        || !closure.environment_required.is_empty()
        || !closure.connector_bindings.is_empty();
    let (view, admission) = serialize_closure(closure)?;
    Ok((
        view,
        packages,
        children,
        identities,
        projects,
        may_need_launch_setup,
        admission,
    ))
}

/// Every method the closure of `loaded`'s method `method_name` binds, its
/// child skills' included, with the package each runs from. A registry child
/// the project does not hold is left out, as the closure reports it.
pub(super) fn inspect_method_closure_methods(
    loaded: Arc<LoadedSkillPackage>,
    method_name: &str,
    env: &BTreeMap<String, String>,
) -> Result<Vec<(Arc<LoadedSkillPackage>, String)>, SkillInspectionError> {
    let mut inspector = ClosureInspector::new(loaded, Some(env), UnheldRegistryRefs::Report)?;
    let closure = inspector.inspect_root_method_accumulator(method_name)?;
    Ok(closure
        .methods
        .iter()
        .filter_map(|(directory, method)| {
            closure
                .packages
                .get(directory)
                .map(|package| (Arc::clone(package), method.clone()))
        })
        .collect())
}

pub(super) fn inspect_local_closure(
    loaded: Arc<LoadedSkillPackage>,
    env: &BTreeMap<String, String>,
) -> Result<LocalClosure, SkillInspectionError> {
    let method_names = loaded
        .manifest()
        .map(|manifest| manifest.methods.keys().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    let mut inspector = ClosureInspector::new(loaded, Some(env), UnheldRegistryRefs::Reject)?;
    let mut closure = LocalClosure::default();
    for method_name in method_names {
        merge_local_closure(
            &mut closure,
            inspector
                .inspect_root_method_accumulator(&method_name)?
                .into_local_closure(),
        );
    }
    for package in fixture_packages(&inspector.root) {
        merge_local_closure(
            &mut closure,
            inspector
                .inspect_fixture_package_accumulator(&package)?
                .into_local_closure(),
        );
    }
    Ok(closure)
}

/// What a test runs: one of its package's methods.
pub(crate) enum CaseClosureTarget<'a> {
    Method(&'a str),
}

/// Every connector a test case's run binds, each as the package that
/// declares it resolves it: the whole closure of the case's method or workflow,
/// its registry children materialized into the case's project as the run
/// materializes them. A child no registry holds is the run's to refuse.
pub(super) fn case_closure_connectors(
    loaded: Arc<LoadedSkillPackage>,
    target: CaseClosureTarget<'_>,
    env: &BTreeMap<String, String>,
) -> Result<Vec<Arc<LoadedConnector>>, SkillInspectionError> {
    let mut inspector = ClosureInspector::new(loaded, Some(env), UnheldRegistryRefs::Report)?;
    let closure = match target {
        CaseClosureTarget::Method(method) => inspector.inspect_root_method_accumulator(method)?,
    };
    Ok(closure.connector_bindings.into_values().collect())
}

/// What a run of a method can do that a person weighs before letting it run.
pub(crate) struct Weighed {
    /// It can stop and wait on a person: it asks, its writes wait on an
    /// approval, or it calls an operation that needs one.
    pub(crate) asks: bool,
    /// It can call an operation that moves money.
    pub(crate) spends: bool,
    /// It can open a model's turn: a step of its closure is an agent's, or
    /// it calls a skill the project doesn't hold, whose steps can't be read.
    pub(crate) turns: bool,
    /// The bundled skills it calls, by `runx/<name>` and the method named,
    /// when they were weighed apart rather than walked.
    pub(crate) bundled_children: BTreeSet<(String, Option<String>)>,
    /// Every connector the closure binds, by name.
    pub(crate) connectors: BTreeSet<String>,
}

fn weigh(closure: ClosureAccumulator) -> Weighed {
    // Each operation the closure may call, as the connectors its requirement
    // binds declare it.
    let mut declared = Vec::new();
    for (directory, requirement, operation) in &closure.operations {
        let Some(connectors) = closure
            .requirement_connectors
            .get(&(directory.clone(), requirement.clone()))
        else {
            continue;
        };
        for (binding, loaded) in &closure.connector_bindings {
            if !connectors.contains(&binding.connector) {
                continue;
            }
            declared.extend(
                loaded
                    .manifest
                    .operations
                    .iter()
                    .filter(|(name, _)| name.as_str() == operation)
                    .map(|(_, declared)| declared),
            );
        }
    }
    let asks = closure.asks
        || declared.iter().any(|operation| {
            operation.approval == runx_contracts::connector::ApprovalFloor::Required
        });
    let spends = declared
        .iter()
        .any(|operation| operation.amount.requires_amount());
    Weighed {
        asks,
        spends,
        turns: closure.turns > 0 || !closure.unresolved_skill_edges.is_empty(),
        connectors: closure
            .connector_bindings
            .keys()
            .map(|binding| binding.connector.to_string())
            .collect(),
        bundled_children: closure.bundled_children,
    }
}

/// The fixture packages a package's tests run, each once.
fn fixture_packages(loaded: &LoadedSkillPackage) -> BTreeSet<String> {
    loaded
        .package
        .test_fixtures
        .values()
        .filter_map(|test| test.package.clone())
        .collect()
}

/// A load rule as a closure names it.
fn load_rule_label(rule: &runx_contracts::LoadRule) -> String {
    match rule.registry {
        Some(registry) => format!("registry:{}", registry.trust.as_str()),
        None => "project".to_owned(),
    }
}

/// The workflow selected for dependency resolution.
#[derive(Clone, Copy)]
pub(crate) enum RegistryReferenceScope<'a> {
    Package(Fixtures),
    Run(Option<&'a str>),
    Load(Option<&'a str>),
}

/// Registry references in the chosen closure that the project does not hold.
pub(super) fn unheld_registry_refs(
    loaded: Arc<LoadedSkillPackage>,
    env: &BTreeMap<String, String>,
    scope: RegistryReferenceScope<'_>,
) -> Result<BTreeSet<String>, SkillInspectionError> {
    let accumulators = match scope {
        RegistryReferenceScope::Package(fixtures) => closure_accumulators(loaded, env, fixtures)?,
        RegistryReferenceScope::Run(requested) | RegistryReferenceScope::Load(requested) => {
            let Some(manifest) = loaded.manifest() else {
                return Ok(BTreeSet::new());
            };
            // A manual load with several methods offers their names without
            // binding any method. A run without a name selects the default.
            if matches!(scope, RegistryReferenceScope::Load(None)) && manifest.methods.len() != 1 {
                return Ok(BTreeSet::new());
            }
            let Ok(method) = crate::execution::skill_front::method_manifest::selected_method(
                manifest, requested,
            ) else {
                // The run or load reports its method error before executing.
                return Ok(BTreeSet::new());
            };
            let method_name = method.name.clone();
            let policy = match scope {
                RegistryReferenceScope::Run(_) => UnheldRegistryRefs::Buyer,
                _ => UnheldRegistryRefs::Report,
            };
            let mut inspector = ClosureInspector::new(loaded, Some(env), policy)?;
            vec![inspector.inspect_root_method_accumulator(&method_name)?]
        }
    };
    // An unresolved edge reads `<ref>#<method>`.
    Ok(accumulators
        .into_iter()
        .flat_map(|accumulator| {
            let context = accumulator.unheld_context_registry_refs;
            accumulator
                .unresolved_skill_edges
                .into_iter()
                .filter_map(|edge| {
                    let reference = edge
                        .rsplit_once('#')
                        .map_or(edge.as_str(), |(reference, _)| reference);
                    runx_parser::registry_ref(reference).map(|_| reference.to_owned())
                })
                .chain(context)
                .collect::<Vec<_>>()
        })
        .collect())
}

/// Every registry ref a package's methods and test workflows name, through
/// the children `env`'s project holds: the registry skills a run of it in
/// that project reads.
pub(super) fn closure_registry_refs(
    loaded: Arc<LoadedSkillPackage>,
    env: &BTreeMap<String, String>,
) -> Result<BTreeSet<String>, SkillInspectionError> {
    Ok(closure_accumulators(loaded, env, Fixtures::Walked)?
        .into_iter()
        .flat_map(|accumulator| accumulator.registry_refs)
        .collect())
}

/// Whether a walk of a package reaches the fixture packages its tests run:
/// testing and publishing do, and a run never does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fixtures {
    Walked,
    Passed,
}

/// The closure of each of a package's methods, and of its test workflows
/// when `fixtures` says so, walked in `env`, with registry refs it does not
/// hold reported.
fn closure_accumulators(
    loaded: Arc<LoadedSkillPackage>,
    env: &BTreeMap<String, String>,
    fixtures: Fixtures,
) -> Result<Vec<ClosureAccumulator>, SkillInspectionError> {
    let method_names = loaded
        .manifest()
        .map(|manifest| manifest.methods.keys().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    let packages = match fixtures {
        Fixtures::Walked => fixture_packages(&loaded),
        Fixtures::Passed => BTreeSet::new(),
    };
    let mut inspector = ClosureInspector::new(loaded, Some(env), UnheldRegistryRefs::Report)?;
    let mut accumulators = Vec::new();
    for method_name in method_names {
        accumulators.push(inspector.inspect_root_method_accumulator(&method_name)?);
    }
    for package in packages {
        accumulators.push(inspector.inspect_fixture_package_accumulator(&package)?);
    }
    Ok(accumulators)
}

impl ClosureAccumulator {
    fn into_local_closure(self) -> LocalClosure {
        LocalClosure {
            packages: self.local_packages,
            skill_edges: self.local_skill_edges,
            registry_refs: self.local_registry_refs,
        }
    }
}

fn merge_local_closure(target: &mut LocalClosure, source: LocalClosure) {
    for (package_root, packet_ids) in source.packages {
        target
            .packages
            .entry(package_root)
            .or_default()
            .extend(packet_ids);
    }
    target.skill_edges.extend(source.skill_edges);
    target.registry_refs.extend(source.registry_refs);
}

pub(crate) struct ClosureInspector<'a> {
    root: Arc<LoadedSkillPackage>,
    root_directory: PathBuf,
    package_root: PathBuf,
    env: Option<&'a BTreeMap<String, String>>,
    unheld_registry_refs: UnheldRegistryRefs,
    /// Each package root's connectors, read once per walk: building a scope
    /// parses every connector manifest the project holds.
    connector_scopes: BTreeMap<PathBuf, Arc<crate::kernel::connectors::ConnectorScope>>,
    plugin_indexes: Option<&'a mut crate::kernel::connectors::PluginIndexes>,
    /// The resolved child edges for one read of the workspace's skills, shared by its methods.
    /// Admission still resolves and verifies its own package closure.
    resolved_skills: Option<BTreeMap<SkillEdge, ResolvedStepSkill>>,
    /// Whether the walk binds a run, and so sets who each package is.
    identify: bool,
    /// The packages a kept closure gives, which its child skills are read
    /// from instead of disk, so a continuation binds what its run admitted.
    kept: Option<&'a crate::skill_package::AdmittedPackages>,
    caller_tools: Option<&'a crate::skill_package::InheritedTools>,
    /// The `runx/<name>` a run that goes on started as, whose root's bytes
    /// its binding checked against the digest the run started on: its root
    /// goes on as it (`identity::started_skill_identity`).
    started: Option<&'a str>,
    /// Whether a bundled child skill is recorded rather than walked: what it
    /// can do is weighed apart, so a walk here never materializes one.
    bundled_apart: bool,
    /// The package each reference from a workflow directory reached, and
    /// what its signature says it is: read once a walk, however many of its
    /// methods the walk's steps name.
    reached: BTreeMap<(PathBuf, String), (Arc<LoadedSkillPackage>, Option<SignedPackage>)>,
}

impl<'a> ClosureInspector<'a> {
    pub(crate) fn for_weighing(
        loaded: Arc<LoadedSkillPackage>,
        env: &'a BTreeMap<String, String>,
        bundled_apart: bool,
        plugin_indexes: &'a mut crate::kernel::connectors::PluginIndexes,
    ) -> Result<Self, SkillInspectionError> {
        let mut inspector = Self::new(loaded, Some(env), UnheldRegistryRefs::Report)?;
        inspector.bundled_apart = bundled_apart;
        inspector.plugin_indexes = Some(plugin_indexes);
        inspector.resolved_skills = Some(BTreeMap::new());
        Ok(inspector)
    }

    pub(crate) fn weigh(&mut self, method: &str) -> Result<Weighed, SkillInspectionError> {
        self.inspect_root_method_accumulator(method).map(weigh)
    }

    /// Every package this walk read: its root, and each a reference reached.
    pub(crate) fn packages_read(&self) -> Vec<Arc<LoadedSkillPackage>> {
        std::iter::once(Arc::clone(&self.root))
            .chain(self.reached.values().map(|(loaded, _)| Arc::clone(loaded)))
            .collect()
    }

    fn connector_scope(
        &mut self,
        package_root: &Path,
    ) -> Result<Arc<crate::kernel::connectors::ConnectorScope>, SkillInspectionError> {
        if let Some(scope) = self.connector_scopes.get(package_root) {
            return Ok(Arc::clone(scope));
        }
        let scope = match self.env {
            Some(env) if self.kept.is_some() => {
                crate::kernel::connectors::ConnectorScope::for_workflow(
                    package_root,
                    &crate::paths::RunxPaths::resolve(env, package_root),
                    self.plugin_indexes.as_deref_mut(),
                )
            }
            Some(env) => crate::kernel::connectors::ConnectorScope::in_project_with_indexes(
                package_root,
                &crate::paths::RunxPaths::resolve(env, package_root),
                self.plugin_indexes.as_deref_mut(),
            ),
            None => crate::kernel::connectors::ConnectorScope::at(package_root),
        }
        .map(Arc::new)
        .map_err(|error| SkillInspectionError::ConnectorBinding(error.to_string()))?;
        self.connector_scopes
            .insert(package_root.to_path_buf(), Arc::clone(&scope));
        Ok(scope)
    }

    fn new(
        root: Arc<LoadedSkillPackage>,
        env: Option<&'a BTreeMap<String, String>>,
        unheld_registry_refs: UnheldRegistryRefs,
    ) -> Result<Self, SkillInspectionError> {
        let root_directory = loaded_directory(&root.directory, "inspected skill")?;
        let package_root = loaded_directory(&root.package_root, "inspected package")?;
        Ok(Self {
            root,
            root_directory,
            package_root,
            env,
            unheld_registry_refs,
            connector_scopes: BTreeMap::new(),
            plugin_indexes: None,
            resolved_skills: None,
            identify: false,
            kept: None,
            caller_tools: None,
            started: None,
            bundled_apart: false,
            reached: BTreeMap::new(),
        })
    }

    /// Sets who the package `loaded` is, reached by `reach`: a package's own
    /// identity stands over one it is carried under, and two directories are
    /// never one `project:<name>`.
    fn record_identity(
        &self,
        loaded: &LoadedSkillPackage,
        package_root: &Path,
        reach: Reach,
        walk: &mut ExecutionWalkState<'_>,
    ) -> Result<(), SkillInspectionError> {
        let Some(env) = self.env.filter(|_| self.identify) else {
            return Ok(());
        };
        // Each package is verified once per binding: an identity already set
        // stands, unless the package was carried and is now reached as itself.
        if let Some(existing) = walk.closure.identities.get(package_root)
            && (existing.own || matches!(reach, Reach::Incorporated(_)))
        {
            return Ok(());
        }
        let refused = SkillInspectionError::Identity;
        let (identity, own) = match reach {
            Reach::Root if let Some(started) = self.started => (
                crate::identity::started_skill_identity(loaded, env, started).map_err(refused)?,
                true,
            ),
            Reach::Root | Reach::Registry(None) => (
                crate::identity::skill_identity(loaded, env).map_err(refused)?,
                true,
            ),
            Reach::Registry(Some(signed)) => (PackageIdentity::Signed(signed), true),
            Reach::Bundled(reference) => (
                crate::identity::bundled_skill_identity(&reference, loaded, env)
                    .map_err(refused)?,
                true,
            ),
            Reach::Incorporated(carrier) => {
                if carrier == package_root {
                    return Ok(());
                }
                // Code a package carries binds as that package, and a
                // signature of its own is still checked: one that fails is
                // refused, whatever carries it.
                if crate::identity::carries_skill_signature(loaded) {
                    crate::identity::skill_identity(loaded, env).map_err(refused)?;
                }
                let carried = walk
                    .closure
                    .identities
                    .get(&carrier)
                    .map(|bound| bound.identity.clone())
                    .ok_or_else(|| {
                        refused(format!(
                            "{} is carried by {}, which the closure has not bound",
                            package_root.display(),
                            carrier.display()
                        ))
                    })?;
                let name = loaded.package.skill.name.clone();
                if let Some(other) = walk
                    .closure
                    .incorporated_roots
                    .get(&(carrier.clone(), name.clone()))
                    .filter(|other| other.as_path() != package_root)
                {
                    return Err(refused(format!(
                        "{} carries two directories named {name}, {} and {}, which would write one set of streams; give one another name",
                        carried.name(),
                        other.display(),
                        package_root.display()
                    )));
                }
                walk.closure
                    .incorporated_roots
                    .insert((carrier, name), package_root.to_path_buf());
                (carried, false)
            }
        };
        if let (true, PackageIdentity::Project { name }) = (own, &identity) {
            if let Some(other) = walk
                .closure
                .project_roots
                .get(name)
                .filter(|other| other.as_path() != package_root)
            {
                return Err(refused(format!(
                    "two directories bind as {} in one run, {} and {}; give one another name",
                    identity.name(),
                    other.display(),
                    package_root.display()
                )));
            }
            walk.closure
                .project_roots
                .insert(name.clone(), package_root.to_path_buf());
        }
        walk.closure
            .identities
            .insert(package_root.to_path_buf(), BoundIdentity { identity, own });
        Ok(())
    }

    fn inspect_root_method(
        &mut self,
        method_name: &str,
    ) -> Result<JsonValue, SkillInspectionError> {
        serialize_closure(self.inspect_root_method_accumulator(method_name)?).map(|(view, _)| view)
    }

    fn inspect_root_method_accumulator(
        &mut self,
        method_name: &str,
    ) -> Result<ClosureAccumulator, SkillInspectionError> {
        crate::work_counts::count(crate::work_counts::Work::ClosureWalk);
        let mut closure = ClosureAccumulator::default();
        let mut visited = BTreeSet::new();
        let mut walk = ExecutionWalkState {
            closure: &mut closure,
            visited: &mut visited,
            bindings: Vec::new(),
            tool_roots: self
                .env
                .map(crate::tools::dispatch::configured_tool_roots)
                .unwrap_or_default(),
        };
        let profile_path = self
            .root
            .profile_path
            .as_deref()
            .unwrap_or(runx_parser::PROFILE_FILE)
            .to_owned();
        self.walk_method(
            MethodWalkTarget {
                loaded: self.root.clone(),
                skill_directory: self.root_directory.clone(),
                profile_path,
                method_name: method_name.to_owned(),
                edge_depth: EdgeDepth::Direct,
                materialize_local: true,
                reach: Reach::Root,
            },
            &mut walk,
        )?;
        self.bind_tools(walk)?;
        // A method's result is a declared artifact when a step its
        // `result_from` names declares a packet or `result_as`, whatever kind
        // of step it is: the packets its inspection lists.
        closure.declared_artifact = self
            .root
            .manifest()
            .and_then(|manifest| manifest.methods.get(method_name))
            .is_some_and(|method| !method.result_artifacts().is_empty());
        Ok(closure)
    }

    /// The closure of a fixture package a test runs: every method of the
    /// package at `package`, relative to the root package.
    fn inspect_fixture_package_accumulator(
        &mut self,
        package: &str,
    ) -> Result<ClosureAccumulator, SkillInspectionError> {
        let directory = canonical_directory(&self.package_root.join(package), "fixture package")?;
        let loaded = Arc::new(crate::load_validated_skill_package(&directory)?);
        let mut closure = ClosureAccumulator::default();
        let mut visited = BTreeSet::new();
        let mut walk = ExecutionWalkState {
            closure: &mut closure,
            visited: &mut visited,
            bindings: Vec::new(),
            tool_roots: self
                .env
                .map(crate::tools::dispatch::configured_tool_roots)
                .unwrap_or_default(),
        };
        let methods = loaded
            .manifest()
            .map(|manifest| manifest.methods.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        for method_name in methods {
            self.walk_method(
                MethodWalkTarget {
                    loaded: loaded.clone(),
                    skill_directory: directory.clone(),
                    profile_path: runx_parser::PROFILE_FILE.to_owned(),
                    method_name,
                    edge_depth: EdgeDepth::Direct,
                    materialize_local: true,
                    reach: Reach::Root,
                },
                &mut walk,
            )?;
        }
        self.bind_tools(walk)?;
        // A fixture package's closure declares an artifact when any method's
        // result does.
        closure.declared_artifact = loaded.manifest().is_some_and(|manifest| {
            manifest
                .methods
                .values()
                .any(|method| !method.result_artifacts().is_empty())
        });
        Ok(closure)
    }

    /// Only the completed walk knows every package that may supply a
    /// tool. Resolve each method with its own ordered roots, including
    /// repeated visits to the same child through different parents.
    fn bind_tools(&self, walk: ExecutionWalkState<'_>) -> Result<(), SkillInspectionError> {
        let empty = BTreeMap::new();
        let paths = crate::RunxPaths::resolve(self.env.unwrap_or(&empty), &self.root_directory);
        let mut combined: BTreeMap<PathBuf, crate::tools::inspect::ToolSelections> =
            BTreeMap::new();
        for (directory, roots, mut binding) in walk.bindings {
            let loaded =
                walk.closure.packages.get(&directory).ok_or_else(|| {
                    SkillInspectionError::Identity("missing admitted package".into())
                })?;
            let method = loaded
                .manifest()
                .and_then(|manifest| manifest.methods.get(&binding.method))
                .ok_or_else(|| SkillInspectionError::SubSkillNamedMethodMissing {
                    path: directory.clone(),
                    method: binding.method.clone(),
                })?;
            let selections = crate::tools::inspect::admit_tools(
                &method.workflow,
                loaded,
                &paths,
                &roots,
                &walk.closure.packages,
                self.kept.is_some(),
                self.caller_tools,
            )?;
            if !selections.is_empty() {
                binding.tool_selection_digest = Some(
                    runx_contracts::canonical_json::canonical_digest(&selections).map_err(
                        |error| {
                            SkillInspectionError::Identity(format!("binding named tools: {error}"))
                        },
                    )?,
                );
            }
            let recorded = combined.entry(directory).or_default();
            for (name, selection) in selections {
                if let Some(prior) = recorded.get_mut(&name) {
                    if !prior.combine(&selection) {
                        return Err(SkillInspectionError::Identity(format!(
                            "different callers select different manifests for {name} in {}; choose a single tool root before starting",
                            binding.method
                        )));
                    }
                } else {
                    recorded.insert(name, selection);
                }
            }
            walk.closure.package_bindings.insert(binding);
        }
        for (directory, selections) in combined {
            if let Some(package) = walk.closure.packages.get_mut(&directory) {
                if self.kept.is_some() && package.tool_selections != selections {
                    return Err(SkillInspectionError::Identity(
                        "retained tool search evidence does not match this closure".into(),
                    ));
                }
                if package.tool_selections != selections {
                    Arc::make_mut(package).tool_selections = selections;
                }
            }
        }
        Ok(())
    }

    fn walk_method(
        &mut self,
        target: MethodWalkTarget,
        walk: &mut ExecutionWalkState<'_>,
    ) -> Result<(), SkillInspectionError> {
        let MethodWalkTarget {
            loaded,
            skill_directory,
            profile_path,
            method_name,
            edge_depth,
            materialize_local,
            reach,
        } = target;
        let package_root = loaded_directory(&loaded.package_root, "bound skill package")?;
        self.record_identity(&loaded, &package_root, reach, walk)?;
        if !walk.visited.insert((
            skill_directory.clone(),
            method_name.clone(),
            materialize_local,
            walk.tool_roots.clone(),
        )) {
            return Ok(());
        }
        walk.closure
            .packages
            .entry(skill_directory.clone())
            .or_insert_with(|| loaded.clone());
        walk.closure
            .methods
            .insert((skill_directory.clone(), method_name.clone()));
        for (key, requirement) in loaded
            .manifest()
            .into_iter()
            .flat_map(|manifest| &manifest.connectors)
        {
            let scope = self.connector_scope(&package_root)?;
            let references = requirement.references(key);
            let mut missed = None;
            let mut bound = 0;
            for reference in references {
                // A connector of a slot is bound where it's here. One that
                // isn't can't be reached here, so the slot's call passes it
                // over, or choosing it is refused; a slot none of whose
                // connectors is here is refused now.
                let connector = match scope.requirement(reference, requirement) {
                    Ok(connector) => connector,
                    Err(error) if requirement.slot() && not_here(&error) => {
                        missed.get_or_insert(error);
                        continue;
                    }
                    Err(error) => {
                        return Err(SkillInspectionError::ConnectorBinding(error.to_string()));
                    }
                };
                bound += 1;
                walk.closure
                    .requirement_connectors
                    .entry((skill_directory.clone(), key.clone()))
                    .or_default()
                    .push(connector.name.clone());
                let binding = ExecutionConnectorBinding {
                    connector: connector.name.clone(),
                    manifest_digest: connector.manifest_digest.clone(),
                    connector_digest: connector.connector_digest.clone(),
                };
                // A closure binds one revision of a name (S15): a grant binds
                // one revision, and nothing chooses between two.
                if let Some(other) = walk.closure.connector_bindings.keys().find(|existing| {
                    existing.connector == binding.connector && **existing != binding
                }) {
                    return Err(SkillInspectionError::ConnectorBinding(format!(
                        "the closure reaches two revisions of connector {} (manifest {} and {}); one closure binds one revision of a name",
                        binding.connector, other.manifest_digest, binding.manifest_digest
                    )));
                }
                walk.closure.connector_bindings.insert(binding, connector);
            }
            if bound == 0
                && let Some(error) = missed
            {
                return Err(SkillInspectionError::ConnectorBinding(error.to_string()));
            }
        }
        let method = loaded
            .manifest()
            .and_then(|manifest| manifest.methods.get(&method_name))
            .ok_or_else(|| SkillInspectionError::SubSkillNamedMethodMissing {
                path: loaded.directory.clone(),
                method: method_name.clone(),
            })?;
        walk.closure.has_prerequisites |= !method.prerequisites.is_empty();
        if method.workflow.effects == Some(runx_contracts::Effects::Ask) {
            walk.closure.asks = true;
        }
        let mut input_packet_ids = crate::packet_schemas::declared_input_packet_ids(&method.inputs);
        for package_tool in loaded.package.tools.values() {
            input_packet_ids.extend(crate::packet_schemas::declared_input_packet_ids(
                &package_tool.tool.inputs,
            ));
        }
        // A document outside the package and its enclosing root is
        // not covered by either source digest. Pin that output as well.
        let mut outputs = crate::packet_schemas::declared_method_packet_ids(method);
        for tool in loaded.package.tools.values() {
            outputs.extend(crate::packet_schemas::declared_tool_packet_ids(&tool.tool));
        }
        let external_output_schemas = outputs
            .difference(&input_packet_ids)
            .filter_map(|id| {
                id.owner()?;
                let entry = loaded.resolved_packet_schemas.get(id)?;
                if loaded.package.packets.contains_key(id)
                    || entry
                        .path
                        .strip_prefix(&self.root.package_root)
                        .ok()
                        .and_then(Path::to_str)
                        .and_then(|path| {
                            self.root
                                .package
                                .file_text(&path.replace(std::path::MAIN_SEPARATOR, "/"))
                        })
                        == Some(entry.source.as_str())
                {
                    return None;
                }
                Some(PacketSchemaBinding {
                    packet: id.clone(),
                    schema_digest: entry.schema.digest.clone(),
                })
            })
            .collect();
        let input_packet_schemas = input_packet_ids
            .into_iter()
            .map(|packet| {
                let schema = loaded.resolved_packet_schemas.get(&packet).ok_or_else(|| {
                    SkillInspectionError::ClosureInvalid {
                        method: method_name.clone(),
                        problem: "omitted an admitted input packet schema",
                    }
                })?;
                Ok(PacketSchemaBinding {
                    packet,
                    schema_digest: schema.schema.digest.clone(),
                })
            })
            .collect::<Result<Vec<_>, SkillInspectionError>>()?;
        let mut guidance = BTreeMap::new();
        let mut guidance_signatures = BTreeMap::new();
        if let Some(env) = self.env {
            for step in &method.workflow.steps {
                for reference in step
                    .context_skills
                    .iter()
                    .filter(|r| runx_parser::registry_ref(r).is_some())
                {
                    if guidance.contains_key(reference) {
                        continue;
                    }
                    if self.unheld_registry_refs != UnheldRegistryRefs::Reject
                        && !crate::execution::skill_context::registry_holds_context_skill(
                            reference, env,
                        )?
                    {
                        continue;
                    }
                    let nested = crate::execution::skill_context::registry_guidance(
                        &step.id,
                        &skill_directory,
                        reference,
                        env,
                        self.kept.filter(|kept| kept.holds(&skill_directory)),
                    )?;
                    let signed = crate::identity::registry_copy_identity(reference, &nested, env)
                        .map_err(SkillInspectionError::Identity)?;
                    self.record_identity(
                        &nested,
                        &nested.package_root,
                        Reach::Registry(Some(signed)),
                        walk,
                    )?;
                    let children = walk
                        .closure
                        .children
                        .entry(skill_directory.clone())
                        .or_default();
                    if !children.iter().any(|edge| {
                        edge.reference == *reference
                            && edge.kind == crate::skill_package::ChildKind::Guidance
                    }) {
                        children.push(crate::skill_package::Child {
                            reference: reference.clone(),
                            directory: nested.directory.clone(),
                            kind: crate::skill_package::ChildKind::Guidance,
                        });
                    }
                    if let Some(document) = nested.signature_in_digest() {
                        guidance_signatures
                            .insert(reference.clone(), sha256_prefixed(document.as_bytes()));
                    }
                    guidance.insert(reference.clone(), nested.package.package_digest.clone());
                    walk.closure
                        .packages
                        .entry(nested.directory.clone())
                        .or_insert(nested);
                }
            }
        }
        let root = loaded.directory == self.root_directory;
        let bundled = match walk.closure.identities.get(&loaded.package_root) {
            Some(bound) => matches!(bound.identity, PackageIdentity::Bundled { .. }),
            None if root && let Some(env) = self.env => {
                let paths = crate::RunxPaths::resolve(env, &loaded.package_root);
                crate::registry::bundled_identity(
                    &loaded.package_root,
                    &loaded.package.package_digest,
                    &paths,
                )
                .map_err(SkillInspectionError::Identity)?
                .is_some()
            }
            None => false,
        };
        let inherited = walk.tool_roots.len();
        for root in crate::services::package_tool_roots(&loaded) {
            if !walk.tool_roots.contains(&root) {
                walk.tool_roots.push(root);
            }
        }
        walk.bindings.push((
            skill_directory.clone(),
            walk.tool_roots.clone(),
            ExecutionPackageBinding {
                empty_tool_root: loaded.empty_tool_root,
                workspace_tools: loaded.workspace_tools,
                tool_selection_digest: None,
                // Legacy project records omitted all signing evidence. An
                // unsigned admission must never recreate a lost legacy key.
                // Bundled starts keep their distinct home-copy contract.
                signature: loaded
                    .signature_in_digest()
                    .map(|doc| sha256_prefixed(doc.as_bytes()))
                    .or_else(|| {
                        (root
                            && !bundled
                            && !matches!(
                                loaded.signature,
                                crate::skill_package::Signature::Retained { covered: false, .. }
                            ))
                        .then(|| "unsigned".to_owned())
                    }),
                guidance_signatures,
                guidance,
                skill: loaded.package.skill.name.clone(),
                method: method_name.clone(),
                package_digest: loaded.package.package_digest.clone(),
                source_kind: if materialize_local {
                    ExecutionPackageSourceKind::SourceRoot
                } else {
                    ExecutionPackageSourceKind::Registry
                },
                input_packet_schemas,
                external_output_schemas,
                source_path: package_root.to_string_lossy().into_owned(),
                source_files: loaded.package.source.files.keys().cloned().collect(),
            },
        ));
        if materialize_local {
            let packet_ids = walk.closure.local_packages.entry(package_root).or_default();
            packet_ids.extend(crate::packet_schemas::declared_method_packet_ids(method));
            for package_tool in loaded.package.tools.values() {
                packet_ids.extend(crate::packet_schemas::declared_tool_packet_ids(
                    &package_tool.tool,
                ));
            }
        }
        walk.closure
            .profiles
            .insert(format!("{profile_path}#{method_name}"));
        self.walk_workflow(
            loaded.clone(),
            WorkflowWalkContext {
                directory: &skill_directory,
                profile_path: &profile_path,
                edge_depth,
                materialize_local,
            },
            &method.workflow,
            walk,
        )?;
        walk.tool_roots.truncate(inherited);
        Ok(())
    }

    fn walk_workflow(
        &mut self,
        loaded: Arc<LoadedSkillPackage>,
        context: WorkflowWalkContext<'_>,
        workflow: &runx_parser::Workflow,
        walk: &mut ExecutionWalkState<'_>,
    ) -> Result<(), SkillInspectionError> {
        if context.materialize_local {
            let package_root = loaded_directory(&loaded.package_root, "bound workflow package")?;
            let packet_ids = walk.closure.local_packages.entry(package_root).or_default();
            for step in &workflow.steps {
                packet_ids.extend(crate::packet_schemas::declared_artifact_packet_ids(
                    step.artifacts.as_ref(),
                ));
            }
        }
        for step in &workflow.steps {
            let context_registry_refs = step
                .context_skills
                .iter()
                .filter(|reference| runx_parser::registry_ref(reference).is_some());
            if context.materialize_local {
                walk.closure
                    .local_registry_refs
                    .extend(context_registry_refs.clone().cloned());
            }
            walk.closure
                .registry_refs
                .extend(context_registry_refs.cloned());
            if self.unheld_registry_refs != UnheldRegistryRefs::Reject
                && let Some(env) = self.env
            {
                for reference in &step.context_skills {
                    if runx_parser::registry_ref(reference).is_some()
                        && !crate::execution::skill_context::registry_holds_context_skill(
                            reference, env,
                        )?
                    {
                        walk.closure
                            .unheld_context_registry_refs
                            .insert(reference.clone());
                    }
                }
            }
            if step.effects == Some(runx_contracts::Effects::Ask) {
                walk.closure.asks = true;
            }
            record_reach(context.directory, &step.kind, walk.closure);
            match &step.kind {
                StepKind::Tool(ToolTarget::Named(tool)) => {
                    walk.closure.components.insert(format!("tool:{tool}"));
                }
                StepKind::Tool(ToolTarget::Worker(worker)) => {
                    walk.closure.components.insert("worker".to_owned());
                    walk.closure.extend_environment(&worker.environment);
                }
                StepKind::Tool(ToolTarget::Process(process)) => {
                    walk.closure
                        .components
                        .insert(format!("process:{}", process.command));
                    walk.closure.extend_environment(&process.environment);
                }
                StepKind::Operation(target) => {
                    walk.closure.components.insert(match &target.operation {
                        Some(operation) => format!("operation:{}/{operation}", target.requirement),
                        None => format!("operation:{}", target.requirement),
                    });
                }
                StepKind::Agent(agent) => {
                    walk.closure.turns = walk.closure.turns.saturating_add(1);
                    // The turn may call whatever its allowance names, so the
                    // closure holds it; its child skills are walked below.
                    for tool in &agent.allowance.tools {
                        walk.closure.components.insert(format!("tool:{tool}"));
                    }
                    for allowed in &agent.allowance.operations {
                        walk.closure.components.insert(format!(
                            "operation:{}/{}",
                            allowed.requirement, allowed.operation
                        ));
                    }
                    // What it may load is the rule's to admit at the call,
                    // so the closure holds the rule.
                    for rule in agent.allowance.rules() {
                        walk.closure
                            .components
                            .insert(format!("load:{}", load_rule_label(rule)));
                    }
                }
                // A script reaches only what its calls name, and its child
                // skills are walked below.
                StepKind::Script(script) => {
                    walk.closure.components.insert("worker".to_owned());
                    for tool in &script.allowance.tools {
                        walk.closure.components.insert(format!("tool:{tool}"));
                    }
                    for allowed in &script.allowance.operations {
                        walk.closure.components.insert(format!(
                            "operation:{}/{}",
                            allowed.requirement, allowed.operation
                        ));
                    }
                }
                StepKind::Ask(_) | StepKind::Skill(_) | StepKind::Load(_) => {}
            }
            for child in crate::execution::workflow::child_skill_steps(step) {
                let step = child.as_ref();
                if self.bundled_apart
                    && let Some(target) = step.skill()
                    && crate::registry::is_bundled_reference(&target.skill)
                {
                    walk.closure
                        .bundled_children
                        .insert((target.skill.clone(), target.method.clone()));
                    continue;
                }
                let Some(resolved) =
                    self.resolve_step_skill(context.directory, context.profile_path, step)?
                else {
                    continue;
                };
                let ResolvedStepSkill {
                    edge,
                    static_external_name,
                    nested,
                } = resolved;
                let reference = step_reference(step);
                if runx_parser::registry_ref(reference).is_some() {
                    walk.closure.registry_refs.insert(reference.to_owned());
                    if context.materialize_local {
                        walk.closure
                            .local_registry_refs
                            .insert(reference.to_owned());
                    }
                }
                // A bundled name is a requirement of the runtime, never a
                // package the closure carries (D30).
                let carried = runx_parser::registry_ref(reference).is_none()
                    && !crate::registry::is_bundled_reference(reference);
                if context.materialize_local
                    && carried
                    && let Some(nested) = nested.as_ref()
                {
                    let source_package_root =
                        loaded_directory(&loaded.package_root, "bound workflow package")?;
                    let target_package_root =
                        loaded_directory(&nested.loaded.package_root, "referenced sub-skill")?;
                    if source_package_root != target_package_root {
                        walk.closure.local_skill_edges.insert(LocalSkillEdge {
                            source_package_root,
                            workflow_directory: loaded_directory(
                                context.directory,
                                "bound workflow directory",
                            )?,
                            reference: reference.to_owned(),
                            target_package_root,
                        });
                    }
                }
                walk.closure.skill_edges.insert(edge.clone());
                if nested.is_none() {
                    walk.closure.unresolved_skill_edges.insert(edge);
                }
                if context.edge_depth.records_direct_edges() {
                    record_direct_external_skill_edge(
                        static_external_name,
                        nested.as_ref(),
                        step,
                        &self.package_root,
                        &mut walk.closure.direct_external_skill_edges,
                    );
                }
                if let Some(nested) = nested {
                    if self.unheld_registry_refs == UnheldRegistryRefs::Buyer
                        && let Some(manifest) = nested.loaded.manifest()
                        && let Some(method) = manifest.methods.get(&nested.method_name)
                        && crate::kernel::purchase::PaidMethod::reached(
                            reference,
                            manifest.version.as_deref(),
                            &nested.method_name,
                            method.offer.as_ref(),
                        )
                        .is_some()
                    {
                        let root =
                            loaded_directory(&nested.loaded.package_root, "purchased skill")?;
                        self.record_identity(
                            &nested.loaded,
                            &root,
                            Reach::Registry(nested.signed),
                            walk,
                        )?;
                        continue;
                    }
                    let carrier = loaded_directory(&loaded.package_root, "bound workflow package")?;
                    let reach = if runx_parser::registry_ref(reference).is_some() {
                        Reach::Registry(nested.signed)
                    } else if crate::registry::is_bundled_reference(reference) {
                        Reach::Bundled(reference.to_owned())
                    } else if crate::identity::carries(
                        &carrier,
                        &loaded_directory(&nested.loaded.package_root, "bound workflow package")?,
                    ) {
                        Reach::Incorporated(carrier)
                    } else {
                        // A package outside the one that reaches it binds by
                        // itself, as a run's root does.
                        Reach::Root
                    };
                    self.walk_method(
                        MethodWalkTarget {
                            loaded: nested.loaded,
                            skill_directory: nested.canonical_directory,
                            profile_path: nested.profile_path,
                            method_name: nested.method_name,
                            edge_depth: EdgeDepth::Nested,
                            materialize_local: context.materialize_local && carried,
                            reach,
                        },
                        walk,
                    )?;
                }
            }
        }
        Ok(())
    }

    fn resolve_step_skill(
        &mut self,
        workflow_directory: &Path,
        profile_path: &str,
        step: &WorkflowStep,
    ) -> Result<Option<ResolvedStepSkill>, SkillInspectionError> {
        let Some(target) = step.skill() else {
            return Ok(None);
        };
        let reference = target.skill.as_str();
        let requested_method = target.method.as_deref().unwrap_or("default");
        if reference.starts_with('$')
            || (runx_parser::registry_ref(reference).is_some() && self.env.is_none())
        {
            return Ok(Some(ResolvedStepSkill {
                edge: format!("{reference}#{requested_method}"),
                static_external_name: registry_skill_name(reference),
                nested: None,
            }));
        }
        let edge = self.resolved_skills.as_ref().map(|_| SkillEdge {
            directory: workflow_directory.to_path_buf(),
            profile: profile_path.to_owned(),
            reference: target.skill.clone(),
            method: target.method.clone(),
        });
        if let Some(cached) = edge
            .as_ref()
            .and_then(|edge| self.resolved_skills.as_ref()?.get(edge))
        {
            return Ok(Some(cached.clone()));
        }
        let empty_env = BTreeMap::new();
        let env = self.env.unwrap_or(&empty_env);
        let reached = (workflow_directory.to_path_buf(), reference.to_owned());
        let (nested, signed) = if let Some(reached) = self.reached.get(&reached) {
            reached.clone()
        } else {
            if self.unheld_registry_refs != UnheldRegistryRefs::Reject
                && runx_parser::registry_ref(reference).is_some()
                && !crate::execution::workflow::registry_holds_step_skill(reference, env)?
            {
                return Ok(Some(ResolvedStepSkill {
                    edge: format!("{reference}#{requested_method}"),
                    static_external_name: registry_skill_name(reference),
                    nested: None,
                }));
            }
            let loaded_step = crate::execution::workflow::load_step_skill_package(
                workflow_directory,
                step,
                crate::execution::workflow::StepSkillLoadOptions {
                    env,
                    // A bundled skill is runx's own, bound from the runtime as
                    // it is now, never from a kept closure (D30), and so are
                    // the skills it calls: a kept closure gives the children
                    // of the packages it holds.
                    packages: self.kept.filter(|kept| {
                        !crate::registry::is_bundled_reference(reference)
                            && kept.holds(workflow_directory)
                    }),
                },
            )?;
            let found = (
                loaded_step.package,
                // A signed workspace copy keeps its existing Local edge.
                // Its own identity is checked by the local package binding.
                loaded_step
                    .registry
                    .filter(|registry| registry.installed)
                    .map(|registry| registry.signed),
            );
            self.reached.insert(reached, found.clone());
            found
        };
        let canonical_directory = loaded_directory(&nested.directory, "referenced sub-skill")?;
        let manifest =
            nested
                .manifest()
                .ok_or_else(|| SkillInspectionError::SubSkillManifestMissing {
                    path: nested.directory.clone(),
                })?;
        let nested_method =
            crate::execution::workflow::select_step_method(manifest, target.method.as_deref())?
                .name
                .clone();
        let nested_profile = if runx_parser::registry_ref(reference).is_some()
            || crate::registry::is_bundled_reference(reference)
        {
            nested
                .profile_path
                .clone()
                .unwrap_or_else(|| runx_parser::PROFILE_FILE.to_owned())
        } else {
            nested_profile_path(profile_path, reference)?
        };
        let resolved = ResolvedStepSkill {
            edge: format!("{}#{nested_method}", nested.package.skill.name),
            static_external_name: None,
            nested: Some(ResolvedNestedSkill {
                loaded: nested,
                canonical_directory,
                profile_path: nested_profile,
                method_name: nested_method,
                signed,
            }),
        };
        if let Some(edge) = edge
            && let Some(cache) = &mut self.resolved_skills
        {
            cache.insert(edge, resolved.clone());
        }
        Ok(Some(resolved))
    }
}

struct MethodWalkTarget {
    loaded: Arc<LoadedSkillPackage>,
    skill_directory: PathBuf,
    profile_path: String,
    method_name: String,
    edge_depth: EdgeDepth,
    materialize_local: bool,
    reach: Reach,
}

#[derive(Clone, Copy)]
struct WorkflowWalkContext<'a> {
    directory: &'a Path,
    profile_path: &'a str,
    edge_depth: EdgeDepth,
    materialize_local: bool,
}

type MethodVisit = (PathBuf, String, bool, Vec<PathBuf>);

struct ExecutionWalkState<'a> {
    closure: &'a mut ClosureAccumulator,
    visited: &'a mut BTreeSet<MethodVisit>,
    tool_roots: Vec<PathBuf>,
    bindings: Vec<(PathBuf, Vec<PathBuf>, ExecutionPackageBinding)>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct SkillEdge {
    directory: PathBuf,
    profile: String,
    reference: String,
    method: Option<String>,
}

#[derive(Clone)]
struct ResolvedStepSkill {
    edge: String,
    static_external_name: Option<String>,
    nested: Option<ResolvedNestedSkill>,
}

#[derive(Clone)]
struct ResolvedNestedSkill {
    loaded: Arc<LoadedSkillPackage>,
    canonical_directory: PathBuf,
    profile_path: String,
    method_name: String,
    /// What a registry child's verified signature says it is.
    signed: Option<SignedPackage>,
}

/// What a step can do that a person weighs: ask them, and the operations it
/// may call, by the directory of the method that names them.
fn record_reach(directory: &Path, kind: &StepKind, closure: &mut ClosureAccumulator) {
    let named: Vec<(&str, &str)> = match kind {
        StepKind::Ask(_) => {
            closure.asks = true;
            Vec::new()
        }
        StepKind::Agent(agent) => {
            closure.asks |= agent.allowance.asks;
            agent
                .allowance
                .operations
                .iter()
                .map(|allowed| (allowed.requirement.as_str(), allowed.operation.as_str()))
                .collect()
        }
        StepKind::Script(script) => {
            closure.asks |= script.allowance.asks;
            script
                .allowance
                .operations
                .iter()
                .map(|allowed| (allowed.requirement.as_str(), allowed.operation.as_str()))
                .collect()
        }
        StepKind::Operation(target) => target
            .operation
            .iter()
            .chain(&target.from)
            .map(|operation| (target.requirement.as_str(), operation.as_str()))
            .collect(),
        StepKind::Tool(_) | StepKind::Skill(_) | StepKind::Load(_) => Vec::new(),
    };
    for (requirement, operation) in named {
        closure.operations.insert((
            directory.to_path_buf(),
            requirement.to_owned(),
            operation.to_owned(),
        ));
    }
}

fn record_direct_external_skill_edge(
    static_external_name: Option<String>,
    nested: Option<&ResolvedNestedSkill>,
    step: &WorkflowStep,
    package_root: &Path,
    edges: &mut BTreeSet<DirectExternalSkillEdge>,
) {
    if let Some(nested) = nested {
        if !nested.canonical_directory.starts_with(package_root) {
            edges.insert(DirectExternalSkillEdge {
                skill: nested.loaded.package.skill.name.clone(),
                method: nested.method_name.clone(),
            });
        }
    } else if let Some(skill) = static_external_name {
        edges.insert(DirectExternalSkillEdge {
            skill,
            method: step
                .skill()
                .and_then(|target| target.method.as_deref())
                .unwrap_or("default")
                .to_owned(),
        });
    }
}

/// A skill step's reference; empty for any other step.
fn step_reference(step: &WorkflowStep) -> &str {
    step.skill().map_or("", |target| target.skill.as_str())
}

// The loader has already resolved the package directory. A continuation
// holds that directory and its bytes together. Looking through the live
// filesystem here would bind the walk to a move or a replacement symlink.
fn loaded_directory(path: &Path, label: &'static str) -> Result<PathBuf, SkillInspectionError> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(SkillInspectionError::Canonicalize {
            label,
            path: path.to_path_buf(),
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "expected a resolved package directory",
            ),
        });
    }
    Ok(path.to_path_buf())
}

fn canonical_directory(path: &Path, label: &'static str) -> Result<PathBuf, SkillInspectionError> {
    path.canonicalize()
        .map_err(|source| SkillInspectionError::Canonicalize {
            label,
            path: path.to_path_buf(),
            source,
        })
}

fn serialize_closure(
    closure: ClosureAccumulator,
) -> Result<(JsonValue, Admission), SkillInspectionError> {
    let environment = EnvironmentRequirements {
        required: closure.environment_required.iter().cloned().collect(),
        optional: closure
            .environment_optional
            .difference(&closure.environment_required)
            .cloned()
            .collect(),
    };
    let components = closure.components.into_iter().collect::<Vec<_>>();
    let package_bindings = closure.package_bindings.into_iter().collect::<Vec<_>>();
    let connector_bindings = closure.connector_bindings.into_keys().collect::<Vec<_>>();
    let unresolved_skill_edges = closure
        .unresolved_skill_edges
        .into_iter()
        .collect::<Vec<_>>();
    let output = Closure {
        digest: closure_digest(
            &package_bindings,
            &connector_bindings,
            &unresolved_skill_edges,
        ),
        runx_version: crate::RUNX_VERSION.to_owned(),
        fully_bound: unresolved_skill_edges.is_empty(),
        summary: execution_summary(&components, closure.turns, closure.declared_artifact),
        components,
        skill_edges: closure.skill_edges.into_iter().collect(),
        direct_external_skill_edges: closure.direct_external_skill_edges.into_iter().collect(),
        unresolved_skill_edges,
        package_bindings: package_bindings
            .iter()
            .map(|p| PackageView {
                skill: &p.skill,
                method: &p.method,
                package_digest: &p.package_digest,
                source_kind: p.source_kind,
                input_packet_schemas: &p.input_packet_schemas,
                external_output_schemas: &p.external_output_schemas,
                guidance: &p.guidance,
                source_path: &p.source_path,
                source_files: &p.source_files,
            })
            .collect(),
        connector_bindings: &connector_bindings,
        turns: u64::try_from(closure.turns).unwrap_or(u64::MAX),
        declared_artifact: closure.declared_artifact,
        profiles: closure.profiles.into_iter().collect(),
        environment,
    };
    let serialized = serde_json::to_vec(&output).map_err(|source| SkillInspectionError::Json {
        context: "serializing closure",
        source,
    })?;
    let view =
        serde_json::from_slice(&serialized).map_err(|source| SkillInspectionError::Json {
            context: "projecting closure",
            source,
        })?;
    Ok((
        view,
        Admission {
            packages: package_bindings,
            connectors: connector_bindings,
        },
    ))
}

/// The digest of what a closure binds: each package and method, each
/// connector's manifest and implementation, and each edge left unresolved.
/// runx's version is left out, so a person's trust in a closure and a closure
/// pinned elsewhere survive an upgrade.
fn closure_digest(
    package_bindings: &[ExecutionPackageBinding],
    connector_bindings: &[ExecutionConnectorBinding],
    unresolved_skill_edges: &[String],
) -> String {
    let mut canonical = Vec::new();
    canonical.extend_from_slice(b"runx.closure.v1\0");
    for binding in package_bindings {
        append_digest_field(&mut canonical, binding.skill.as_bytes());
        append_digest_field(&mut canonical, binding.method.as_bytes());
        append_digest_field(&mut canonical, binding.package_digest.as_bytes());
        // Project source and a registry installation may carry identical
        // code but distinct publishers, permissions and stream ownership.
        if let Some(present) = binding.workspace_tools {
            append_digest_field(
                &mut canonical,
                if present {
                    b"workspace tools"
                } else {
                    b"no workspace tools"
                },
            );
        }
        if let Some(digest) = &binding.tool_selection_digest {
            append_digest_field(&mut canonical, b"selected tools");
            append_digest_field(&mut canonical, digest.as_bytes());
        }
        if binding.empty_tool_root {
            append_digest_field(&mut canonical, b"empty tools directory");
        }
        if let Some(signature) = &binding.signature {
            append_digest_field(&mut canonical, b"signature");
            append_digest_field(&mut canonical, signature.as_bytes());
        }
        for (reference, digest) in &binding.guidance_signatures {
            append_digest_field(&mut canonical, b"signed guidance");
            append_digest_field(&mut canonical, reference.as_bytes());
            append_digest_field(&mut canonical, digest.as_bytes());
        }
        for (reference, digest) in &binding.guidance {
            append_digest_field(&mut canonical, b"guidance");
            append_digest_field(&mut canonical, reference.as_bytes());
            append_digest_field(&mut canonical, digest.as_bytes());
        }
        for packet in &binding.external_output_schemas {
            append_digest_field(&mut canonical, b"output");
            append_digest_field(&mut canonical, packet.packet.as_str().as_bytes());
            append_digest_field(&mut canonical, packet.schema_digest.as_bytes());
        }
        for packet in &binding.input_packet_schemas {
            append_digest_field(&mut canonical, packet.packet.as_str().as_bytes());
            append_digest_field(&mut canonical, packet.schema_digest.as_bytes());
        }
    }
    for binding in connector_bindings {
        append_digest_field(&mut canonical, b"connector");
        append_digest_field(&mut canonical, binding.connector.as_str().as_bytes());
        append_digest_field(&mut canonical, binding.manifest_digest.as_str().as_bytes());
        append_digest_field(&mut canonical, binding.connector_digest.as_str().as_bytes());
    }
    for edge in unresolved_skill_edges {
        append_digest_field(&mut canonical, b"unresolved");
        append_digest_field(&mut canonical, edge.as_bytes());
    }
    sha256_prefixed(&canonical)
}

fn append_digest_field(target: &mut Vec<u8>, value: &[u8]) {
    target.extend_from_slice(&(value.len() as u64).to_be_bytes());
    target.extend_from_slice(value);
}

fn registry_skill_name(reference: &str) -> Option<String> {
    crate::registry::parse_registry_ref(runx_parser::registry_ref(reference)?)
        .skill_id
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .map(ToOwned::to_owned)
}

fn nested_profile_path(
    current_profile: &str,
    reference: &str,
) -> Result<String, SkillInspectionError> {
    let current_dir = Path::new(current_profile)
        .parent()
        .unwrap_or_else(|| Path::new(""));
    normalize_relative_path(current_dir.join(reference).join(runx_parser::PROFILE_FILE)).ok_or_else(
        || SkillInspectionError::ProfileEscape {
            reference: reference.to_owned(),
        },
    )
}

fn normalize_relative_path(path: PathBuf) -> Option<String> {
    let mut normalized: Vec<String> = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(value) => normalized.push(value.to_string_lossy().into_owned()),
            Component::CurDir => {}
            Component::ParentDir => {
                if normalized.last().is_some_and(|segment| segment != "..") {
                    normalized.pop();
                } else {
                    normalized.push("..".to_owned());
                }
            }
            Component::Prefix(_) | Component::RootDir => return None,
        }
    }
    Some(normalized.join("/"))
}

fn execution_summary(components: &[String], turns: usize, declared_artifact: bool) -> String {
    let agent_summary = match (turns, declared_artifact) {
        (0, _) => None,
        (1, true) => Some("1 turn -> declared artifact".to_owned()),
        (count, true) => Some(format!("{count} turns -> declared artifact")),
        (1, false) => Some("1 turn".to_owned()),
        (count, false) => Some(format!("{count} turns")),
    };
    match (components.is_empty(), agent_summary) {
        (true, Some(agent)) => agent,
        (false, Some(agent)) => format!("{}; {agent}", components.join(", ")),
        (false, None) => components.join(", "),
        (true, None) => "none".to_owned(),
    }
}

/// Whether `error` says only that a connector isn't here: in no plugin of
/// this scope, and not installed.
fn not_here(error: &crate::kernel::connectors::ConnectorRegistryError) -> bool {
    use crate::kernel::connectors::ConnectorRegistryError as Miss;
    matches!(
        error,
        Miss::Unavailable { .. }
            | Miss::NotInPlugin { .. }
            | Miss::NoPlugin { .. }
            | Miss::NotInstalledConnector { .. }
            | Miss::NotInstalled { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The digest is exactly its length-prefixed fields, and no version of
    /// runx is one of them.
    #[test]
    fn a_closure_digest_leaves_runx_version_out() -> Result<(), &'static str> {
        let digest =
            |hex: &str| Digest::new(format!("sha256:{}", hex.repeat(64))).ok_or("a valid digest");
        let package = digest("a")?;
        let packages = [ExecutionPackageBinding {
            skill: "notes".to_owned(),
            method: "jot".to_owned(),
            package_digest: package.as_str().to_owned(),
            signature: None,
            empty_tool_root: false,
            workspace_tools: None,
            tool_selection_digest: None,
            guidance_signatures: BTreeMap::new(),
            source_kind: ExecutionPackageSourceKind::SourceRoot,
            input_packet_schemas: Vec::new(),
            external_output_schemas: Vec::new(),
            guidance: BTreeMap::new(),
            source_path: "skills/notes".to_owned(),
            source_files: vec!["SKILL.md".to_owned(), "run.yaml".to_owned()],
        }];
        let connectors = [ExecutionConnectorBinding {
            connector: ConnectorName::new("marker").ok_or("a valid name")?,
            manifest_digest: digest("b")?,
            connector_digest: digest("c")?,
        }];
        assert_eq!(
            closure_digest(&packages, &connectors, &[]),
            "sha256:2c85a954f22402647ebe6abe315beb2e0cd3098cadef5bd6f507578fcb039340"
        );
        Ok(())
    }

    /// The summary of the closure of `directory`'s default method.
    fn default_summary(directory: &Path) -> Result<String, Box<dyn std::error::Error>> {
        let loaded = Arc::new(crate::load_validated_skill_package(directory)?);
        let method = loaded
            .manifest()
            .and_then(|manifest| manifest.default_method())
            .map(|method| method.name.clone())
            .ok_or("a default method")?;
        let (closure, ..) =
            inspect_method_closure(loaded, &method, &BTreeMap::new(), None, None, None)?;
        Ok(closure
            .as_object()
            .and_then(|closure| closure.get("summary"))
            .and_then(JsonValue::as_str)
            .ok_or("a summary")?
            .to_owned())
    }

    /// A method's result is what declares its artifact, wherever it sits:
    /// brand-voice's agent drafts and its `finalize` tool step declares the
    /// voice packet, and a method whose last step declares nothing has none.
    #[test]
    fn a_methods_result_is_what_declares_its_artifact() -> Result<(), Box<dyn std::error::Error>> {
        let voice = default_summary(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/brand-voice"),
        )?;
        assert!(voice.ends_with("-> declared artifact"), "{voice}");

        let plain = tempfile::tempdir()?;
        std::fs::write(
            plain.path().join("SKILL.md"),
            "---\nname: plain\ndescription: Drafts, then digests the draft.\n---\n# Plain\n\n## Agent task: draft\n\nDraft it.\n",
        )?;
        std::fs::write(
            plain.path().join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  draft:\n    steps:\n      - id: draft\n        agent: draft\n        outputs:\n          draft: {type: object}\n      - id: digest\n        tool: data.digest\n        inputs: {value: $steps.draft.draft}\n",
        )?;
        let plain = default_summary(plain.path())?;
        assert!(!plain.contains("declared artifact"), "{plain}");
        Ok(())
    }
}
