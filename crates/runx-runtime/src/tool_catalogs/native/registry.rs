//! The catalog as tools (agent-sessions §4.2): `registry.search` finds
//! skills and connectors in the registry and the project, and
//! `registry.inspect` reports one without adding it to the project (N6).
//! `runx registry search` and `runx skill inspect` read the same functions.

use std::collections::BTreeMap;
use std::path::Path;

use runx_contracts::schema::RunxSchema;
use runx_contracts::{
    CatalogHit, CatalogMethod, CatalogPackageKind, CatalogSource, ConnectorInspection,
    InspectedOperation, JsonObject, JsonValue, RegistryInspection, RegistrySearchPacket,
};
use serde::{Deserialize, Serialize};

use super::NativeInvocation;
use super::capability::{NativeCapability, TypedNativeCapability};
use crate::RuntimeError;
use crate::kernel::connectors::{ConnectorOrigin, ConnectorScope};
use crate::paths::RunxPaths;
use crate::registry::resolve::{
    AbsentPins, Holder, SkillResolverOptions, registry_client, resolve_registry_target,
    resolve_skill_ref_details,
};
use crate::{
    CapabilityApproval, CapabilityArtifacts, CapabilityDefinition, CapabilityEffect,
    CapabilityField, CapabilityInput, CapabilityOutput,
};

const SEARCH: &str = "registry.search";
const INSPECT: &str = "registry.inspect";

/// The most hits of each kind a search returns.
const MAX_HITS: u64 = 50;

#[derive(Clone, Debug, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SearchInput {
    pub(super) query: String,
    pub(super) limit: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) kind: Option<CatalogPackageKind>,
}

impl CapabilityInput for SearchInput {
    fn defaults() -> JsonObject {
        JsonObject::from([(
            "limit".to_owned(),
            JsonValue::Number(runx_contracts::JsonNumber::U64(10)),
        )])
    }
}

impl CapabilityOutput for RegistrySearchPacket {
    fn line(&self) -> Option<String> {
        let found = match self.hits.as_slice() {
            [] => "nothing".to_owned(),
            [hit] => hit.package.clone(),
            hits => format!("{} packages", hits.len()),
        };
        Some(format!("found {found} for {:?}", self.query))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct InspectInput {
    /// A skill or connector package, as `registry.search` returns it.
    pub(super) package: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) method: Option<String>,
}

impl CapabilityInput for InspectInput {}

impl CapabilityOutput for RegistryInspection {}

fn search(
    invocation: &NativeInvocation<'_, SearchInput>,
) -> Result<RegistrySearchPacket, RuntimeError> {
    let inputs = invocation.inputs;
    if !(1..=MAX_HITS).contains(&inputs.limit) {
        return Err(super::invalid_input(
            SEARCH,
            format!("limit is 1-{MAX_HITS}"),
        ));
    }
    let limit = usize::try_from(inputs.limit).unwrap_or(usize::MAX);
    let paths = RunxPaths::resolve(invocation.env, invocation.skill_directory);
    let wants = |kind: CatalogPackageKind| inputs.kind.is_none_or(|wanted| wanted == kind);
    let query = Query::new(&inputs.query);
    // What's here is found whether or not a registry answers: the project's
    // own, what it added, and what runx carries.
    let mut skills = if wants(CatalogPackageKind::Skill) {
        held_skills(invocation.env, invocation.skill_directory, &query)?
    } else {
        Vec::new()
    };
    let mut connectors = if wants(CatalogPackageKind::Connector) {
        project_connectors(&paths, &query)?
    } else {
        Vec::new()
    };
    let registry_unsearched =
        match resolve_registry_target(None, invocation.env).and_then(|target| {
            crate::registry::resolve::search(&inputs.query, Some(limit), &target, invocation.env)
        }) {
            Ok(found) => {
                if wants(CatalogPackageKind::Skill) {
                    for result in found.results {
                        // A skill the project added is listed once, as it holds it.
                        if skills
                            .iter()
                            .any(|(_, hit)| registry_name(&hit.package) == result.skill_id)
                        {
                            continue;
                        }
                        skills.push((0, registry_hit(result)));
                    }
                }
                if wants(CatalogPackageKind::Connector) {
                    connectors.extend(found.connectors.into_iter().map(|connector| {
                        (
                            0,
                            CatalogHit {
                                package: connector.connector.as_str().to_owned(),
                                kind: CatalogPackageKind::Connector,
                                source: CatalogSource::Registry,
                                publisher: None,
                                trust_tier: Some(connector.trust_tier),
                                summary: Some(connector.description),
                                methods: Vec::new(),
                                ships_loop: None,
                            },
                        )
                    }));
                }
                None
            }
            Err(error) => Some(error.into_message()),
        };
    let mut hits = ranked(skills, limit);
    hits.extend(ranked(connectors, limit));
    Ok(RegistrySearchPacket {
        query: inputs.query.clone(),
        hits,
        registry_unsearched,
    })
}

/// A query's words: what a package's name, summary and methods are matched
/// on, each word on its own, so a question finds what holds its words in any
/// order. Words that say nothing of what a package does are passed over.
struct Query {
    words: Vec<String>,
}

const UNSAID: &[&str] = &[
    "a", "an", "and", "are", "can", "do", "does", "for", "from", "how", "i", "in", "is", "it",
    "its", "me", "my", "of", "on", "or", "our", "runx", "skill", "skills", "that", "the", "this",
    "to", "use", "what", "which", "with", "you", "your",
];

impl Query {
    fn new(text: &str) -> Self {
        let mut words = Vec::new();
        for word in words_of(text) {
            if !UNSAID.contains(&word.as_str()) && !words.contains(&word) {
                words.push(word);
            }
        }
        Self { words }
    }

    /// How many of the query's words `texts` hold, a word matching another
    /// that starts as it does (`price` and `pricing`); `None` when it holds
    /// none of them. A query of no words matches everything, equally.
    fn score(&self, texts: &[&str]) -> Option<usize> {
        if self.words.is_empty() {
            return Some(0);
        }
        let held = texts
            .iter()
            .flat_map(|text| words_of(text))
            .collect::<Vec<_>>();
        let score = self
            .words
            .iter()
            .filter(|word| held.iter().any(|other| same_word(word, other)))
            .count();
        (score > 0).then_some(score)
    }
}

fn words_of(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
}

fn same_word(left: &str, right: &str) -> bool {
    const STEM: usize = 4;
    left == right
        || (left.chars().count() >= STEM
            && right.chars().count() >= STEM
            && left.chars().take(STEM).eq(right.chars().take(STEM)))
}

/// Hits by how many of the query's words each holds, most first, the
/// project's before runx's own before the registry's, then by name: the
/// `limit` best.
fn ranked(mut hits: Vec<(usize, CatalogHit)>, limit: usize) -> Vec<CatalogHit> {
    let order = |source: CatalogSource| match source {
        CatalogSource::Project => 0,
        CatalogSource::Bundled => 1,
        CatalogSource::Registry => 2,
    };
    hits.sort_by(|(left_score, left), (right_score, right)| {
        right_score
            .cmp(left_score)
            .then_with(|| order(left.source).cmp(&order(right.source)))
            .then_with(|| left.package.cmp(&right.package))
    });
    hits.into_iter().take(limit).map(|(_, hit)| hit).collect()
}

/// The skills this workspace can run without fetching anything, as its
/// skills view weighs them: the project's own and those it added, then
/// runx's own, each a person is offered and its catalog lists. A part only
/// other skills call is never found, and a package that doesn't load is
/// passed over, as the view lists it apart.
fn held_skills(
    env: &BTreeMap<String, String>,
    cwd: &Path,
    query: &Query,
) -> Result<Vec<(usize, CatalogHit)>, RuntimeError> {
    let unweighed = |message: String| super::invalid_input(SEARCH, message);
    let (mut held, _broken) =
        crate::skill_package::workspace_skills(env, cwd, &"workspace".into()).map_err(unweighed)?;
    held.extend(crate::skill_package::bundled_skills().map_err(unweighed)?);
    let mut hits = Vec::new();
    for weighed in held
        .into_iter()
        .filter(|weighed| weighed.offered && weighed.listed)
    {
        let skill = weighed.skill;
        let mut texts = vec![
            skill.name.as_str(),
            skill.description.as_deref().unwrap_or(""),
        ];
        for method in &skill.methods {
            texts.push(method.name.as_str());
            texts.push(method.purpose.as_deref().unwrap_or(""));
        }
        let Some(score) = query.score(&texts) else {
            continue;
        };
        let calls = skill.calls.as_str();
        let (package, source) = if let Some(registry) = calls.strip_prefix("registry:") {
            (registry.to_owned(), CatalogSource::Registry)
        } else if let Some(path) = calls.strip_prefix("./") {
            // The project package's path in the workspace, as a load and
            // an inspect take it.
            (path.to_owned(), CatalogSource::Project)
        } else {
            (calls.to_owned(), CatalogSource::Bundled)
        };
        hits.push((
            score,
            CatalogHit {
                publisher: package
                    .split_once('/')
                    .filter(|_| source != CatalogSource::Project)
                    .map(|(publisher, _)| publisher.to_owned()),
                package,
                kind: CatalogPackageKind::Skill,
                source,
                trust_tier: skill.tier,
                summary: skill.description.clone(),
                ships_loop: Some(skill.template.is_some()),
                methods: skill
                    .methods
                    .into_iter()
                    .map(|method| CatalogMethod {
                        name: method.name.into_string(),
                        purpose: method.purpose,
                        inputs: method.inputs,
                        pauses: Some(method.pauses),
                        spends: Some(method.spends),
                    })
                    .collect(),
            },
        ));
    }
    Ok(hits)
}

/// A registry's hit, by the package a load takes.
fn registry_hit(result: crate::registry::RegistrySearchResult) -> CatalogHit {
    CatalogHit {
        package: match &result.version {
            Some(version) => format!("{}@{version}", result.skill_id),
            None => result.skill_id.clone(),
        },
        kind: CatalogPackageKind::Skill,
        source: CatalogSource::Registry,
        publisher: result
            .skill_id
            .split_once('/')
            .map(|(publisher, _)| publisher.to_owned()),
        trust_tier: Some(result.trust_tier),
        summary: result.summary,
        // A registry's hit doesn't say whether its skill ships a loop.
        ships_loop: None,
        methods: result
            .method_names
            .into_iter()
            .map(|name| CatalogMethod {
                name,
                purpose: None,
                inputs: Vec::new(),
                // A registry's hit names its methods and says no more.
                pauses: None,
                spends: None,
            })
            .collect(),
    }
}

/// A registry package's name without its version.
fn registry_name(package: &str) -> &str {
    package.split_once('@').map_or(package, |(name, _)| name)
}

/// The project's own connectors whose name or description holds the query's
/// words. A package carrying a registry's signature is the registry's, found
/// there.
fn project_connectors(
    paths: &RunxPaths,
    query: &Query,
) -> Result<Vec<(usize, CatalogHit)>, RuntimeError> {
    let workspace = paths.workspace();
    let scope = ConnectorScope::in_project(workspace, paths)
        .map_err(|error| super::invalid_input(SEARCH, error.to_string()))?;
    let mut hits = Vec::new();
    for connector in scope
        .connectors()
        .map_err(|error| super::invalid_input(SEARCH, error.to_string()))?
    {
        if !matches!(connector.origin, ConnectorOrigin::Plugin { .. }) {
            continue;
        }
        let Some(score) = query.score(&[
            connector.name.as_str(),
            connector.manifest.description.as_str(),
        ]) else {
            continue;
        };
        hits.push((
            score,
            CatalogHit {
                package: connector.name.as_str().to_owned(),
                kind: CatalogPackageKind::Connector,
                source: CatalogSource::Project,
                publisher: None,
                trust_tier: None,
                summary: Some(connector.manifest.description.as_str().to_owned()),
                methods: Vec::new(),
                ships_loop: None,
            },
        ));
    }
    Ok(hits)
}

fn inspect(
    invocation: &NativeInvocation<'_, InspectInput>,
) -> Result<RegistryInspection, RuntimeError> {
    let inputs = invocation.inputs;
    let env = invocation.env;
    let paths = RunxPaths::resolve(env, invocation.skill_directory);
    let workspace = paths.workspace();
    // A connector the project holds, or one a hosted registry publishes; a
    // ref no connector answers is a skill's.
    if let Some(connector) = inspect_connector(&inputs.package, &paths, env)? {
        return Ok(RegistryInspection::Connector(connector));
    }
    let resolved = resolve_skill_ref_details(
        Path::new(&inputs.package),
        workspace,
        SkillResolverOptions {
            env,
            registry: None,
            expected_digest: None,
            absent_pins: AbsentPins::Report,
            holder: Holder::Cache,
        },
    )
    .map_err(|message| super::invalid_input(INSPECT, message))?;
    let inspection = crate::inspect_skill_readiness(
        &resolved.runnable_path,
        inputs.method.as_deref(),
        None,
        None,
        env,
        workspace,
    )
    .map_err(|error| super::invalid_input(INSPECT, error.to_string()))?;
    Ok(RegistryInspection::Skill(Box::new(inspection)))
}

/// The connector `reference` names: the project's copy, with its readiness,
/// or the hosted registry's description of it, adding nothing.
fn inspect_connector(
    reference: &str,
    paths: &RunxPaths,
    env: &BTreeMap<String, String>,
) -> Result<Option<ConnectorInspection>, RuntimeError> {
    let workspace = paths.workspace();
    let scope = ConnectorScope::in_project(workspace, paths)
        .map_err(|error| super::invalid_input(INSPECT, error.to_string()))?;
    if let Ok(connector) = scope.named(reference) {
        let readiness = crate::kernel::admission::connector_readiness(&connector, env, workspace)
            .map_err(|message| super::invalid_input(INSPECT, message))?;
        // Its identity, from its signature; its tier is a statement apart,
        // read only when a decision needs more than community, so only the
        // runtime's own reads as first party here (D30).
        let identity = crate::identity::connector_identity(&connector, env, paths)
            .map_err(|message| super::invalid_input(INSPECT, message))?;
        let trust_tier = matches!(identity, crate::identity::PackageIdentity::Bundled { .. })
            .then_some(runx_contracts::TrustTier::FirstParty);
        return Ok(Some(ConnectorInspection {
            connector: connector.name.as_str().to_owned(),
            // An added version is named by its directory.
            version: match &connector.origin {
                ConnectorOrigin::Installed { directory } => directory
                    .file_name()
                    .map(|version| version.to_string_lossy().into_owned()),
                ConnectorOrigin::Plugin { .. } | ConnectorOrigin::RuntimeCapability => None,
            },
            description: connector.manifest.description.as_str().to_owned(),
            source: match connector.origin {
                ConnectorOrigin::Plugin { .. } => CatalogSource::Project,
                _ => CatalogSource::Registry,
            },
            trust_tier,
            operations: connector
                .manifest
                .operations
                .iter()
                .map(|(operation, declared)| InspectedOperation {
                    operation: operation.as_str().to_owned(),
                    description: declared.description.as_str().to_owned(),
                    access: Some(declared.access().as_str().to_owned()),
                    approval_required: Some(
                        declared.approval == runx_contracts::connector::ApprovalFloor::Required,
                    ),
                })
                .collect(),
            readiness,
        }));
    }
    let (name, version) = reference
        .split_once('@')
        .map_or((reference, None), |(name, version)| (name, Some(version)));
    let Some(name) = runx_contracts::connector::ConnectorName::new(name) else {
        return Ok(None);
    };
    let Some(detail) = resolve_registry_target(None, env)
        .and_then(|target| registry_client(&target.registry_url, env))
        .and_then(|client| client.read_connector(&name, version).map_err(Into::into))
        .map_err(|error| super::invalid_input(INSPECT, error.into_message()))?
    else {
        return Ok(None);
    };
    Ok(Some(ConnectorInspection {
        connector: detail.connector.as_str().to_owned(),
        version: Some(detail.version),
        description: detail.description,
        source: CatalogSource::Registry,
        trust_tier: Some(detail.trust_tier),
        operations: detail
            .operations
            .into_iter()
            .map(|operation| InspectedOperation {
                operation: operation.name.as_str().to_owned(),
                description: operation.description,
                access: None,
                approval_required: None,
            })
            .collect(),
        readiness: Vec::new(),
    }))
}

const SEARCH_FIELDS: &[CapabilityField] = &[
    CapabilityField {
        name: "query",
        description: "Words a skill's or connector's name, summary or methods hold, in any order; empty lists what the workspace holds.",
    },
    CapabilityField {
        name: "limit",
        description: "The most hits of each kind, 1-50.",
    },
    CapabilityField {
        name: "kind",
        description: "skill or connector, to search one kind.",
    },
];

const INSPECT_FIELDS: &[CapabilityField] = &[
    CapabilityField {
        name: "package",
        description: "A package registry.search returned: a registry package, runx's own, or a project package's path.",
    },
    CapabilityField {
        name: "method",
        description: "The skill method to inspect; its default when omitted.",
    },
];

static SEARCH_CAPABILITY: TypedNativeCapability<SearchInput, RegistrySearchPacket> =
    TypedNativeCapability::new(
        CapabilityDefinition {
            id: SEARCH,
            source: "runx-runtime/registry",
            summary: "Search the project, runx's own skills and the registry for skills and connectors: each hit's ref, kind, publisher, trust tier, summary, and methods with their purposes and inputs, whether a run waits on the person or spends, whether a skill ships a loop, and whether the project, runx or the registry holds it. What the workspace holds is found when the registry can't be reached.",
            effect: CapabilityEffect::Read,
            approval: CapabilityApproval::None,
            artifacts: CapabilityArtifacts::Wrapped {
                output: "registry_search",
                packet: "runx.registry.search.v1",
            },
            fields: SEARCH_FIELDS,
        },
        search,
    );

static INSPECT_CAPABILITY: TypedNativeCapability<InspectInput, RegistryInspection> =
    TypedNativeCapability::new(
        CapabilityDefinition {
            id: INSPECT,
            source: "runx-runtime/registry",
            summary: "Inspect a skill or connector without adding it to the project: a skill's methods with their inputs, effects, connectors and readiness; a connector's operations, approvals and readiness.",
            effect: CapabilityEffect::Read,
            approval: CapabilityApproval::None,
            artifacts: CapabilityArtifacts::Wrapped {
                output: "registry_inspection",
                packet: "runx.registry.inspection.v1",
            },
            fields: INSPECT_FIELDS,
        },
        inspect,
    );

pub(super) const CAPABILITIES: &[&dyn NativeCapability] =
    &[&SEARCH_CAPABILITY, &INSPECT_CAPABILITY];
