//! Search as tools (agent-sessions §4.2): `skill.search` finds skills where
//! they are, in the workspace, among runx's own and in the registry, and
//! `skill.inspect` reports one without adding it to the project (N6). A
//! model calls skills, never a provider's raw operations, so neither finds
//! a connector: a person finds one with `runx registry search`, and `runx
//! skill inspect` reads the same inspection.

use std::collections::BTreeMap;
use std::path::Path;

use runx_contracts::schema::RunxSchema;
use runx_contracts::{
    JsonObject, JsonValue, SkillHit, SkillHitMethod, SkillInspection, SkillSearchPacket,
    SkillSource,
};
use serde::{Deserialize, Serialize};

use super::NativeInvocation;
use super::capability::{NativeCapability, TypedNativeCapability};
use crate::RuntimeError;
use crate::paths::RunxPaths;
use crate::registry::resolve::{
    AbsentPins, Holder, SkillResolverOptions, find_skill_ref, resolve_registry_target, unfound,
};
use crate::{
    CapabilityApproval, CapabilityArtifacts, CapabilityDefinition, CapabilityEffect,
    CapabilityField, CapabilityInput, CapabilityOutput,
};

const SEARCH: &str = "skill.search";
const INSPECT: &str = "skill.inspect";

/// The most hits a search returns.
const MAX_HITS: u64 = 50;

#[derive(Clone, Debug, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SearchInput {
    pub(super) query: String,
    pub(super) limit: u64,
}

impl CapabilityInput for SearchInput {
    fn defaults() -> JsonObject {
        JsonObject::from([(
            "limit".to_owned(),
            JsonValue::Number(runx_contracts::JsonNumber::U64(10)),
        )])
    }
}

impl CapabilityOutput for SkillSearchPacket {
    fn line(&self) -> Option<String> {
        let found = match self.hits.as_slice() {
            [] => "nothing".to_owned(),
            [hit] => hit.package.clone(),
            hits => format!("{} skills", hits.len()),
        };
        Some(format!("found {found} for {:?}", self.query))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct InspectInput {
    /// A skill, as `skill.search` returns it.
    pub(super) package: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) method: Option<String>,
}

impl CapabilityInput for InspectInput {}

impl CapabilityOutput for SkillInspection {}

fn search(
    invocation: &NativeInvocation<'_, SearchInput>,
) -> Result<SkillSearchPacket, RuntimeError> {
    let inputs = invocation.inputs;
    if !(1..=MAX_HITS).contains(&inputs.limit) {
        return Err(super::invalid_input(
            SEARCH,
            format!("limit is 1-{MAX_HITS}"),
        ));
    }
    let limit = usize::try_from(inputs.limit).unwrap_or(usize::MAX);
    let query = Query::new(&inputs.query);
    // What's here is found whether or not a registry answers: the project's
    // own, what it added, and what runx carries.
    let mut skills = held_skills(invocation.env, invocation.skill_directory, &query)?;
    let registry_unsearched =
        match resolve_registry_target(None, invocation.env).and_then(|target| {
            crate::registry::resolve::search(&inputs.query, Some(limit), &target, invocation.env)
        }) {
            Ok(found) => {
                for result in found.results {
                    // A skill the project added is listed once, as it holds it.
                    if skills
                        .iter()
                        .any(|(_, hit)| registry_name(&hit.package) == result.skill_id)
                    {
                        continue;
                    }
                    // Ranked by the query's words it holds, as a held
                    // skill is, so the registry's best answer isn't put
                    // below a held skill that shares one word with it.
                    let mut texts = vec![result.skill_id.as_str(), result.name.as_str()];
                    texts.extend(result.summary.as_deref());
                    texts.extend(result.method_names.iter().map(String::as_str));
                    texts.extend(
                        result
                            .methods
                            .iter()
                            .filter_map(|method| method.purpose.as_deref()),
                    );
                    let score = query.score(&texts).unwrap_or(0);
                    skills.push((score, registry_hit(result)));
                }
                None
            }
            Err(error) => Some(error.into_message()),
        };
    Ok(SkillSearchPacket {
        query: inputs.query.clone(),
        hits: ranked(skills, limit),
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
fn ranked(mut hits: Vec<(usize, SkillHit)>, limit: usize) -> Vec<SkillHit> {
    let order = |source: SkillSource| match source {
        SkillSource::Project => 0,
        SkillSource::Bundled => 1,
        SkillSource::Registry => 2,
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
/// runx's own, each a person is offered and public. A part only
/// other skills call is never found, and a package that doesn't load is
/// passed over, as the view lists it apart.
fn held_skills(
    env: &BTreeMap<String, String>,
    cwd: &Path,
    query: &Query,
) -> Result<Vec<(usize, SkillHit)>, RuntimeError> {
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
        let (package, source) = package(skill.calls.as_str());
        hits.push((
            score,
            SkillHit {
                publisher: package
                    .strip_prefix("registry:")
                    .unwrap_or(&package)
                    .split_once('/')
                    .filter(|_| source != SkillSource::Project)
                    .map(|(publisher, _)| publisher.to_owned()),
                package,
                source,
                trust_tier: skill.tier,
                summary: skill.description.clone(),
                ships_loop: Some(skill.template.is_some()),
                methods: skill
                    .methods
                    .into_iter()
                    .map(|method| SkillHitMethod {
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

/// The package a skill that loops call as `calls` is loaded, inspected and
/// called by, and where it's from: a project's own by its path in the
/// workspace, a registry's as `registry:<name>@<version>`, runx's by its
/// name. A reference's form says which it is (D30): `runx/<name>` is only
/// ever the skill this runx bundles, so a skill runx publishes keeps its
/// `registry:`.
fn package(calls: &str) -> (String, SkillSource) {
    if calls.starts_with("registry:") {
        (calls.to_owned(), SkillSource::Registry)
    } else if let Some(path) = calls.strip_prefix("./") {
        (path.to_owned(), SkillSource::Project)
    } else {
        (calls.to_owned(), SkillSource::Bundled)
    }
}

/// The most a turn is told of what its workspace holds, beside
/// `skill_call`'s own words: about 150 tokens.
const HOLDS_CHARS: usize = 600;

/// How the workspace's skills are named to a model: as skills `skill_call`
/// runs, never tools of their own, which a model reading their names alone
/// calls by them.
const HELD: &str = "The workspace's own skills, each run by this call as its skill:";

/// What a model is told of the workspace's skills past the bound.
const MORE: &str = "which skill_search finds";

/// What the workspace holds, as `skill_call`'s words tell a model whose
/// host shows it no other words of runx's: each skill a person is offered,
/// by the package a call takes, as a search hit gives it, its methods and
/// its summary, so a model that looks for what it needs by the words of its
/// tools finds the skill that does it, and calls it as it's named here: a
/// skill's own name reaches no package kept deeper in the workspace than
/// `skills/<name>`. None when it holds none.
/// At most [`HOLDS_CHARS`]; the skills past it are counted, and search finds
/// them.
pub(crate) fn holds(env: &BTreeMap<String, String>, cwd: &Path) -> Option<String> {
    let (held, _) = crate::skill_package::workspace_skills(env, cwd, &"workspace".into()).ok()?;
    let named = held
        .iter()
        .filter(|weighed| weighed.offered && weighed.listed)
        .filter_map(|weighed| {
            // Its methods by name, which the call names, then what it does:
            // only those a call runs, never one its skill offers only to a
            // loop, which this call refuses.
            let methods = weighed
                .skill
                .methods
                .iter()
                .filter(|method| {
                    method.launches.as_ref().is_none_or(|launches| {
                        launches.contains(&runx_contracts::views::SkillLaunch::Run)
                    })
                })
                .map(|method| method.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            if methods.is_empty() {
                return None;
            }
            let (package, _) = package(weighed.skill.calls.as_str());
            Some(match weighed.skill.description.as_deref() {
                Some(summary) => format!(
                    "{package} ({methods}: {})",
                    summary.trim().trim_end_matches('.')
                ),
                None => format!("{package} ({methods})"),
            })
        })
        .collect::<Vec<_>>();
    // The skills fit beside the words around them, the count of any left
    // out among them.
    let room = HOLDS_CHARS.saturating_sub(HELD.len() + MORE.len() + 16);
    let mut said = String::new();
    let mut told = 0;
    for skill in &named {
        if said.len() + skill.len() + 2 > room {
            break;
        }
        if !said.is_empty() {
            said.push_str("; ");
        }
        said.push_str(skill);
        told += 1;
    }
    match (told, named.len() - told) {
        (0, 0) => None,
        (_, 0) => Some(format!("{HELD} {said}.")),
        (0, more) => Some(format!("{HELD} {more} of them, {MORE}.")),
        (_, more) => Some(format!("{HELD} {said}; and {more} more, {MORE}.")),
    }
}

/// A registry's hit, by the package a load takes: its `registry:` reference.
fn registry_hit(result: crate::registry::RegistrySearchResult) -> SkillHit {
    SkillHit {
        package: match &result.version {
            Some(version) => format!("registry:{}@{version}", result.skill_id),
            None => format!("registry:{}", result.skill_id),
        },
        source: SkillSource::Registry,
        publisher: result
            .skill_id
            .split_once('/')
            .map(|(publisher, _)| publisher.to_owned()),
        trust_tier: Some(result.trust_tier),
        summary: result.summary,
        // A registry's hit doesn't say whether its skill ships a loop.
        ships_loop: None,
        methods: if result.methods.is_empty() {
            // A version the registry took before it kept what each method
            // takes names its methods and says no more.
            result
                .method_names
                .into_iter()
                .map(|name| SkillHitMethod {
                    name,
                    purpose: None,
                    inputs: Vec::new(),
                    pauses: None,
                    spends: None,
                })
                .collect()
        } else {
            result.methods
        },
    }
}

/// A registry package's name without its version.
fn registry_name(package: &str) -> &str {
    package.split_once('@').map_or(package, |(name, _)| name)
}

fn inspect(
    invocation: &NativeInvocation<'_, InspectInput>,
) -> Result<SkillInspection, RuntimeError> {
    let inputs = invocation.inputs;
    let env = invocation.env;
    let paths = RunxPaths::resolve(env, invocation.skill_directory);
    let workspace = paths.workspace();
    let resolved = find_skill_ref(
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
    .and_then(|resolved| resolved.ok_or_else(|| unfound(&inputs.package)))
    .map_err(|message| super::invalid_input(INSPECT, message))?;
    crate::inspect_skill_readiness(
        &resolved.runnable_path,
        inputs.method.as_deref(),
        None,
        None,
        env,
        workspace,
    )
    .map_err(|error| super::invalid_input(INSPECT, error.to_string()))
}

const SEARCH_FIELDS: &[CapabilityField] = &[
    CapabilityField {
        name: "query",
        description: "Words a skill's name, summary or methods hold, in any order; empty lists what the workspace holds.",
    },
    CapabilityField {
        name: "limit",
        description: "The most hits, 1-50.",
    },
];

const INSPECT_FIELDS: &[CapabilityField] = &[
    CapabilityField {
        name: "package",
        description: "A skill skill.search returned: a registry package, runx's own, or a project package's path.",
    },
    CapabilityField {
        name: "method",
        description: "The skill method to inspect; its default when omitted.",
    },
];

static SEARCH_CAPABILITY: TypedNativeCapability<SearchInput, SkillSearchPacket> =
    TypedNativeCapability::new(
        CapabilityDefinition {
            id: SEARCH,
            source: "runx-runtime/skills",
            summary: "Find a skill for what the person asks runx to do or find out: the workspace's own, runx's and the registry's. Search before saying runx can't do something: skills send, read, check and run what no tool here names. Each hit lists its methods, what they take, and whether they wait on the person.",
            effect: CapabilityEffect::Read,
            approval: CapabilityApproval::None,
            artifacts: CapabilityArtifacts::Wrapped {
                output: "skill_search",
                packet: "runx.skill.search.v1",
            },
            fields: SEARCH_FIELDS,
        },
        search,
    );

static INSPECT_CAPABILITY: TypedNativeCapability<InspectInput, SkillInspection> =
    TypedNativeCapability::new(
        CapabilityDefinition {
            id: INSPECT,
            source: "runx-runtime/skills",
            summary: "Inspect a skill without adding it to the project: its methods with their inputs, effects, connectors and readiness.",
            effect: CapabilityEffect::Read,
            approval: CapabilityApproval::None,
            artifacts: CapabilityArtifacts::Wrapped {
                output: "skill_inspection",
                packet: "runx.skill.inspect.v1",
            },
            fields: INSPECT_FIELDS,
        },
        inspect,
    );

pub(super) const CAPABILITIES: &[&dyn NativeCapability] =
    &[&SEARCH_CAPABILITY, &INSPECT_CAPABILITY];
