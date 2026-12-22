// Module rationale: transitive preflight discovery keeps traversal,
// admission provenance, limits, and its focused fixtures in one auditable module.
//! Runtime-owned preflight expansion for the complete skill chain shown to an
//! operator before execution. Discovery uses the same validated workflow, child
//! skill, registry admission, and context-skill loaders as execution.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use runx_contracts::{
    ContextEntry, ExecutionBoundaryKind, ExecutionBoundaryObservation, JsonObject, JsonValue,
    sha256_prefixed,
};
use runx_parser::{
    LoadTarget, SkillMethodDefinition, StepKind, ToolTarget, Workflow, WorkflowStep,
};
use serde::{Deserialize, Serialize};

use crate::RuntimeEffectRegistry;
use crate::RuntimeError;
use crate::services::{WorkspaceEnv, merge_inferred_tool_roots};
use crate::tools::{ToolError, ToolInspectOptions};

use super::skill_context::load_context_skills_for;
use super::skill_front::SkillRunError;
use super::skill_front::method_manifest::selected_method;
use super::workflow::{
    LoadedStepSkill, LoadedStepSkillRegistryProvenance, StepSkillLoadOptions, child_skill_steps,
    load_step_skill,
};

const MAX_CHAIN_NODES: usize = 128;
const MAX_CHAIN_CONTENT_BYTES: usize = 4 * 1024 * 1024;
const OPERATOR_CONTEXT_CREATED_AT: &str = "operator-context-preflight";

#[derive(Clone, Debug)]
pub struct SkillOperatorContextOptions {
    env: BTreeMap<String, String>,
    cwd: PathBuf,
    max_nodes: usize,
    max_content_bytes: usize,
    effects: RuntimeEffectRegistry,
}

impl SkillOperatorContextOptions {
    #[must_use]
    pub fn new(env: BTreeMap<String, String>, cwd: PathBuf) -> Self {
        Self {
            env,
            cwd,
            max_nodes: MAX_CHAIN_NODES,
            max_content_bytes: MAX_CHAIN_CONTENT_BYTES,
            effects: RuntimeEffectRegistry::default(),
        }
    }

    #[must_use]
    pub fn with_effects(mut self, effects: RuntimeEffectRegistry) -> Self {
        self.effects = effects;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SkillOperatorContextChain {
    pub entry: SkillOperatorContextNode,
    pub node_count: usize,
    pub content_bytes: usize,
    pub max_nodes: usize,
    pub max_content_bytes: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SkillOperatorContextNode {
    pub node_path: String,
    pub package: SkillOperatorContextPackage,
    pub skill_markdown: SkillOperatorContextDocument,
    pub method: SkillOperatorContextMethod,
    pub steps: Vec<SkillOperatorContextStep>,
    pub tools: Vec<SkillOperatorContextTool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillOperatorContextPackage {
    pub directory: PathBuf,
    pub reference: Option<String>,
    pub source: String,
    pub source_label: String,
    pub registry: Option<SkillOperatorContextRegistry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillOperatorContextRegistry {
    pub reference: String,
    pub source: String,
    pub source_label: String,
    pub skill_id: String,
    pub version: String,
    pub digest: String,
    pub bundle_digest: Option<String>,
    /// The registry key its signature verified under. Its tier is a
    /// statement apart, read only when a decision needs it (D30).
    pub key_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillOperatorContextDocument {
    pub path: Option<PathBuf>,
    pub source_label: String,
    pub digest: String,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SkillOperatorContextMethod {
    pub name: String,
    pub selection: String,
    pub requested_name: Option<String>,
    pub raw: JsonValue,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SkillOperatorContextStep {
    pub node_path: String,
    pub definition: WorkflowStep,
    pub context_skills: Vec<SkillOperatorContextContextSkill>,
    pub tools: Vec<String>,
    pub execution_boundary: Option<ExecutionBoundaryObservation>,
    /// The child skills the step may run: a skill step's target, or each
    /// child skill an agent turn's allowance names.
    pub children: Vec<SkillOperatorContextNode>,
}

impl SkillOperatorContextStep {
    #[must_use]
    pub fn target_label(&self) -> String {
        match &self.definition.kind {
            StepKind::Skill(target) => match &target.method {
                Some(method) => format!("skill {} method {method}", target.skill),
                None => format!("skill {}", target.skill),
            },
            StepKind::Tool(ToolTarget::Named(name)) => format!("tool {name}"),
            StepKind::Tool(ToolTarget::Worker(worker)) => format!("worker {}", worker.module),
            StepKind::Tool(ToolTarget::Process(process)) => {
                format!("process {}", process.command)
            }
            StepKind::Operation(target) => match &target.operation {
                Some(operation) => format!("operation {}/{operation}", target.requirement),
                None => format!("operation {}", target.requirement),
            },
            StepKind::Agent(agent) => format!("agent task {}", agent.task),
            StepKind::Script(script) => format!("script {}", script.module),
            StepKind::Ask(ask) => format!("ask {}", ask.gate),
            StepKind::Load(load) => match &load.target {
                LoadTarget::Skill { skill, .. } => format!("load skill {skill}"),
                LoadTarget::Connector { name } => format!("load connector {name}"),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SkillOperatorContextContextSkill {
    pub reference: String,
    pub artifact_digest: String,
    pub artifact_bytes: u64,
    pub artifact: JsonObject,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillOperatorContextTool {
    pub name: String,
    pub source: String,
    pub path: Option<PathBuf>,
    pub digest: Option<String>,
    pub content: Option<String>,
    pub declared_artifact_output: bool,
    pub execution_boundary: ExecutionBoundaryObservation,
}

/// A chain that could not be expanded, and the node it stopped at.
#[derive(Debug)]
pub(crate) struct BlockedChain {
    /// The deepest node whose expansion failed, `entry` for the entry skill.
    pub(crate) node_path: String,
    pub(crate) error: SkillRunError,
}

pub(crate) fn load_skill_operator_context_chain_from_package(
    loaded: &crate::LoadedSkillPackage,
    packages: Option<&crate::skill_package::AdmittedPackages>,
    selected_method_name: Option<&str>,
    options: SkillOperatorContextOptions,
) -> Result<SkillOperatorContextChain, Box<BlockedChain>> {
    let mut blocked_at = None;
    expand_chain(
        loaded,
        packages,
        selected_method_name,
        options,
        &mut blocked_at,
    )
    .map_err(|error| {
        Box::new(BlockedChain {
            node_path: blocked_at.unwrap_or_else(|| "entry".to_owned()),
            error,
        })
    })
}

fn expand_chain(
    loaded: &crate::LoadedSkillPackage,
    packages: Option<&crate::skill_package::AdmittedPackages>,
    selected_method_name: Option<&str>,
    options: SkillOperatorContextOptions,
    blocked_at: &mut Option<String>,
) -> Result<SkillOperatorContextChain, SkillRunError> {
    let manifest = loaded.manifest().cloned().ok_or_else(|| {
        SkillRunError::Invalid(format!(
            "skill package {} does not declare run.yaml methods",
            loaded.directory.display()
        ))
    })?;
    let skill_dir = loaded.directory.clone();
    let manual_path = loaded.package_root.join("SKILL.md");
    let manual_markdown = loaded.package.manual_markdown.clone();
    let manual_digest = loaded.package.manual_digest.clone();
    let method = selected_method(&manifest, selected_method_name)?.clone();
    let workspace =
        WorkspaceEnv::new(options.env.clone(), options.cwd.clone()).map_err(RuntimeError::from)?;
    let env = workspace.skill_env_for_skill(&skill_dir, packages);
    let mut state = ExpansionState::new(options, packages);
    let entry = state.expand_method_node(NodeInput {
        node_path: "entry".to_owned(),
        package: local_package(&skill_dir, None),
        skill_dir,
        manual_path,
        manual_markdown,
        manual_digest,
        method,
        requested_method: selected_method_name.map(str::to_owned),
        env,
        depth: 0,
    });
    *blocked_at = state.blocked_at.take();
    let entry = entry?;
    Ok(SkillOperatorContextChain {
        entry,
        node_count: state.node_count,
        content_bytes: state.content_bytes,
        max_nodes: state.options.max_nodes,
        max_content_bytes: state.options.max_content_bytes,
    })
}

struct ExpansionState<'a> {
    packages: Option<&'a crate::skill_package::AdmittedPackages>,
    options: SkillOperatorContextOptions,
    node_count: usize,
    content_bytes: usize,
    ancestry: BTreeSet<String>,
    /// The deepest node whose expansion failed.
    blocked_at: Option<String>,
}

struct NodeInput {
    node_path: String,
    package: SkillOperatorContextPackage,
    skill_dir: PathBuf,
    manual_path: PathBuf,
    manual_markdown: String,
    manual_digest: String,
    method: SkillMethodDefinition,
    requested_method: Option<String>,
    env: BTreeMap<String, String>,
    /// How many levels below the entry's the receipt of its run would sit.
    depth: usize,
}

impl<'a> ExpansionState<'a> {
    fn new(
        options: SkillOperatorContextOptions,
        packages: Option<&'a crate::skill_package::AdmittedPackages>,
    ) -> Self {
        Self {
            packages,
            options,
            node_count: 0,
            content_bytes: 0,
            ancestry: BTreeSet::new(),
            blocked_at: None,
        }
    }

    fn expand_method_node(
        &mut self,
        input: NodeInput,
    ) -> Result<SkillOperatorContextNode, SkillRunError> {
        // Each level of the chain is walked beneath the one that names it.
        let result = crate::stack::with_room(|| self.expand_admitted_node(&input));
        // The deepest failing node records itself first as the error unwinds.
        if result.is_err() && self.blocked_at.is_none() {
            self.blocked_at = Some(input.node_path.clone());
        }
        result
    }

    fn expand_admitted_node(
        &mut self,
        input: &NodeInput,
    ) -> Result<SkillOperatorContextNode, SkillRunError> {
        self.admit_node(input.depth)?;
        let identity = node_identity(&input.package, &input.skill_dir, &input.method.name);
        if !self.ancestry.insert(identity.clone()) {
            return Err(blocked(format!(
                "operator context chain contains a cycle at {} ({identity})",
                input.node_path
            )));
        }

        let result = self.build_method_node(input);
        self.ancestry.remove(&identity);
        result
    }

    fn build_method_node(
        &mut self,
        input: &NodeInput,
    ) -> Result<SkillOperatorContextNode, SkillRunError> {
        let skill_markdown = self.manual_document(
            &input.manual_path,
            &input.manual_markdown,
            &input.manual_digest,
        )?;
        let raw = JsonValue::Object(input.method.raw.clone());
        self.add_bytes(serialized_bytes(&raw)?)?;
        let workflow = &input.method.workflow;
        if let Some(reference) = input.package.reference.as_deref()
            && crate::kernel::purchase::PaidMethod::reached(
                reference,
                None,
                &input.method.name,
                input.method.offer.as_ref(),
            )
            .is_some()
        {
            return Ok(SkillOperatorContextNode {
                node_path: input.node_path.clone(),
                package: input.package.clone(),
                skill_markdown,
                method: method_context(&input.method, input.requested_method.as_deref(), raw),
                steps: Vec::new(),
                tools: Vec::new(),
            });
        }
        let tool_names = referenced_tools(workflow);
        let tools = self.load_tools(&input.skill_dir, &tool_names, &input.env)?;
        let steps = self.expand_workflow_steps(
            &input.node_path,
            &input.skill_dir,
            workflow,
            &input.env,
            input.depth,
        )?;
        validate_workflow_result_contracts(&input.node_path, workflow, &steps, &tools)?;
        Ok(SkillOperatorContextNode {
            node_path: input.node_path.clone(),
            package: input.package.clone(),
            skill_markdown,
            method: method_context(&input.method, input.requested_method.as_deref(), raw),
            steps,
            tools,
        })
    }

    fn expand_workflow_steps(
        &mut self,
        parent_path: &str,
        workflow_dir: &Path,
        workflow: &Workflow,
        env: &BTreeMap<String, String>,
        depth: usize,
    ) -> Result<Vec<SkillOperatorContextStep>, SkillRunError> {
        workflow
            .steps
            .iter()
            .map(|step| self.expand_workflow_step(parent_path, workflow_dir, step, env, depth))
            .collect()
    }

    // Function rationale: one workflow-step expansion must resolve
    // its exclusive target, attached context, child provenance, and recursion together.
    fn expand_workflow_step(
        &mut self,
        parent_path: &str,
        workflow_dir: &Path,
        step: &WorkflowStep,
        env: &BTreeMap<String, String>,
        depth: usize,
    ) -> Result<SkillOperatorContextStep, SkillRunError> {
        let node_path = format!("{parent_path}.{}", step.id);
        self.add_bytes(serialized_bytes(step)?)?;
        // Named tool admission and manifest resolution are handled for the
        // containing node after every step is expanded; the kernel admits an
        // operation when it runs.
        let context_skills = match &step.kind {
            StepKind::Agent(_) => self.load_step_context(workflow_dir, step, env)?,
            _ => Vec::new(),
        };
        let mut children = Vec::new();
        for child in child_skill_steps(step) {
            let Some(target) = child.skill() else {
                continue;
            };
            let loaded = load_step_skill(
                workflow_dir,
                &child,
                StepSkillLoadOptions {
                    env,
                    packages: self.packages,
                },
            )?;
            // A skill step's child seals its receipt beneath the step's,
            // and a turn's or a script's beneath the call that started it.
            let (child_path, path) = match &step.kind {
                StepKind::Skill(_) => (node_path.clone(), 1),
                _ => (format!("{node_path}[{}]", target.skill), 2),
            };
            children.push(self.expand_loaded_child(
                child_path,
                &target.skill,
                target.method.as_deref(),
                loaded,
                env,
                super::engine::child_depth(depth, path),
            )?);
        }
        let tools = step_tools(step);
        let execution_boundary = match &step.kind {
            StepKind::Tool(ToolTarget::Named(tool)) => {
                crate::tools::native::execution_boundary(tool, &self.options.effects).map(boundary)
            }
            StepKind::Tool(ToolTarget::Worker(_)) | StepKind::Script(_) => {
                Some(boundary(ExecutionBoundaryKind::DeterministicWorker))
            }
            StepKind::Tool(ToolTarget::Process(_)) => {
                Some(boundary(ExecutionBoundaryKind::TrustedHostProcess))
            }
            StepKind::Agent(_) => Some(boundary(ExecutionBoundaryKind::RemoteProvider)),
            StepKind::Operation(_) | StepKind::Ask(_) | StepKind::Skill(_) | StepKind::Load(_) => {
                None
            }
        };
        Ok(SkillOperatorContextStep {
            node_path,
            definition: step.clone(),
            context_skills,
            tools,
            execution_boundary,
            children,
        })
    }

    fn expand_loaded_child(
        &mut self,
        node_path: String,
        reference: &str,
        requested_method: Option<&str>,
        loaded: LoadedStepSkill,
        env: &BTreeMap<String, String>,
        depth: usize,
    ) -> Result<SkillOperatorContextNode, SkillRunError> {
        let package = loaded_package(&loaded, reference);
        let mut child_env = env.clone();
        merge_inferred_tool_roots(&mut child_env, &loaded.directory, self.packages);
        self.expand_method_node(NodeInput {
            node_path,
            package,
            skill_dir: loaded.directory,
            manual_path: loaded.manual_path,
            manual_markdown: loaded.manual_markdown.as_ref().to_owned(),
            manual_digest: loaded.manual_digest,
            method: loaded.method,
            requested_method: requested_method.map(str::to_owned),
            env: child_env,
            depth,
        })
    }

    fn load_step_context(
        &mut self,
        workflow_dir: &Path,
        step: &WorkflowStep,
        env: &BTreeMap<String, String>,
    ) -> Result<Vec<SkillOperatorContextContextSkill>, SkillRunError> {
        let owner = self
            .packages
            .filter(|_| !step.context_skills.is_empty())
            .map(|packages| packages.get(workflow_dir))
            .transpose()?;
        let entries = load_context_skills_for(
            &step.id,
            workflow_dir,
            &step.context_skills,
            env,
            OPERATOR_CONTEXT_CREATED_AT,
            owner.as_deref(),
            self.packages,
        )?;
        step.context_skills
            .iter()
            .zip(entries)
            .map(|(reference, entry)| self.context_skill(reference, entry))
            .collect()
    }

    fn context_skill(
        &mut self,
        reference: &str,
        entry: ContextEntry,
    ) -> Result<SkillOperatorContextContextSkill, SkillRunError> {
        let resolved_reference = entry
            .data
            .get("skill")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| blocked("resolved context skill is missing string field skill"))?;
        if resolved_reference != reference {
            return Err(blocked(format!(
                "resolved context skill '{resolved_reference}' does not match declared skill '{reference}'"
            )));
        }
        let artifact_bytes = usize::try_from(entry.origin.size_bytes)
            .map_err(|_| blocked("resolved context skill artifact size exceeds this platform"))?;
        self.add_bytes(artifact_bytes)?;
        Ok(SkillOperatorContextContextSkill {
            reference: reference.to_owned(),
            artifact_digest: entry.origin.digest.as_str().to_owned(),
            artifact_bytes: entry.origin.size_bytes,
            artifact: entry.data,
        })
    }

    fn manual_document(
        &mut self,
        path: &Path,
        content: &str,
        digest: &str,
    ) -> Result<SkillOperatorContextDocument, SkillRunError> {
        self.add_bytes(content.len())?;
        Ok(SkillOperatorContextDocument {
            path: Some(path.to_path_buf()),
            source_label: path.to_string_lossy().into_owned(),
            digest: digest.to_owned(),
            content: content.to_owned(),
        })
    }

    fn load_tools(
        &mut self,
        skill_dir: &Path,
        names: &BTreeSet<String>,
        env: &BTreeMap<String, String>,
    ) -> Result<Vec<SkillOperatorContextTool>, SkillRunError> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        names
            .iter()
            .map(|name| {
                let workspace_root = crate::RunxPaths::resolve(env, skill_dir)
                    .workspace()
                    .to_path_buf();
                if let Some(report) =
                    crate::tools::native::inspect(name, &workspace_root, &self.options.effects)
                {
                    let content = serde_json::to_string(&report.tool).map_err(|source| {
                        RuntimeError::json("serializing native tool operator context", source)
                    })?;
                    self.add_bytes(content.len())?;
                    return Ok(SkillOperatorContextTool {
                        name: name.clone(),
                        source: "native-runtime".to_owned(),
                        path: None,
                        digest: Some(sha256_prefixed(content.as_bytes())),
                        content: Some(content),
                        declared_artifact_output: crate::output_contract::declares_output_contract(
                            None,
                            crate::tools::native::artifacts(name, &self.options.effects).as_ref(),
                        ),
                        execution_boundary: boundary(
                            crate::tools::native::execution_boundary(name, &self.options.effects)
                                .unwrap_or(ExecutionBoundaryKind::NativeCapability),
                        ),
                    });
                }
                match resolve_referenced_local_tool(skill_dir, name, env, self.packages)? {
                    Some(tool) => {
                        self.add_bytes(tool.content.len())?;
                        Ok(SkillOperatorContextTool {
                            name: name.clone(),
                            source: "local-manifest".to_owned(),
                            path: Some(tool.path),
                            digest: Some(sha256_prefixed(tool.content.as_bytes())),
                            content: Some(tool.content),
                            declared_artifact_output:
                                crate::output_contract::declares_output_contract(
                                    tool.outputs.as_ref(),
                                    tool.artifacts.as_ref(),
                                ),
                            execution_boundary: tool.execution_boundary,
                        })
                    }
                    None => Err(blocked(format!(
                        "operator context could not resolve required local tool '{name}'"
                    ))),
                }
            })
            .collect()
    }

    fn admit_node(&mut self, depth: usize) -> Result<(), SkillRunError> {
        // A chain nests as deep as the run it declares may: where a receipt
        // tree holds each child run's receipts.
        if !super::engine::tree_holds_child(depth) {
            return Err(blocked(format!(
                "operator context chain nests deeper than a run's receipt tree holds, {} levels",
                runx_contracts::MAX_RECEIPT_TREE_DEPTH
            )));
        }
        self.node_count = self
            .node_count
            .checked_add(1)
            .ok_or_else(|| blocked("operator context node count overflow"))?;
        if self.node_count > self.options.max_nodes {
            return Err(blocked(format!(
                "operator context chain exceeds maximum node count {}",
                self.options.max_nodes
            )));
        }
        Ok(())
    }

    fn add_bytes(&mut self, bytes: usize) -> Result<(), SkillRunError> {
        self.content_bytes = self
            .content_bytes
            .checked_add(bytes)
            .ok_or_else(|| blocked("operator context content byte count overflow"))?;
        if self.content_bytes > self.options.max_content_bytes {
            return Err(blocked(format!(
                "operator context chain exceeds maximum content bytes {}",
                self.options.max_content_bytes
            )));
        }
        Ok(())
    }
}

/// The method a node runs: the one its reference named, or the package's
/// default, its one method or its `default_method`.
fn method_context(
    method: &SkillMethodDefinition,
    requested_method: Option<&str>,
    raw: JsonValue,
) -> SkillOperatorContextMethod {
    let selection = if requested_method.is_some() {
        "requested"
    } else {
        "default"
    };
    SkillOperatorContextMethod {
        name: method.name.clone(),
        selection: selection.to_owned(),
        requested_name: requested_method.map(str::to_owned),
        raw,
    }
}

const fn boundary(kind: ExecutionBoundaryKind) -> ExecutionBoundaryObservation {
    ExecutionBoundaryObservation { kind }
}

fn validate_workflow_result_contracts(
    node_path: &str,
    workflow: &Workflow,
    steps: &[SkillOperatorContextStep],
    tools: &[SkillOperatorContextTool],
) -> Result<(), SkillRunError> {
    for result_step_id in &workflow.result_from {
        let step = steps
            .iter()
            .find(|step| step.definition.id == *result_step_id)
            .ok_or_else(|| {
                blocked(format!(
                    "operator context workflow result producer '{node_path}.{result_step_id}' was not expanded"
                ))
            })?;
        if !step_declares_result(step, tools) {
            return Err(blocked(format!(
                "workflow result producer '{}' declares no semantic output contract; declare its outputs, or the output result_as names, before execution",
                step.node_path
            )));
        }
    }
    Ok(())
}

fn step_declares_result(
    step: &SkillOperatorContextStep,
    tools: &[SkillOperatorContextTool],
) -> bool {
    let definition = &step.definition;
    match &definition.kind {
        // An ask resolves to its decision; an operation always emits its
        // `runx.provider.operation.v1` packet; a child skill's own workflow was
        // validated to declare its result when it was expanded.
        StepKind::Ask(_) | StepKind::Operation(_) | StepKind::Skill(_) | StepKind::Load(_) => true,
        StepKind::Agent(_)
        | StepKind::Script(_)
        | StepKind::Tool(ToolTarget::Worker(_) | ToolTarget::Process(_)) => {
            crate::output_contract::declares_output_contract(
                definition.outputs.as_ref(),
                definition.artifacts.as_ref(),
            )
        }
        StepKind::Tool(ToolTarget::Named(tool_name)) => {
            crate::output_contract::declares_output_contract(
                definition.outputs.as_ref(),
                definition.artifacts.as_ref(),
            ) || (definition.artifacts.is_none()
                && tools
                    .iter()
                    .find(|tool| tool.name == *tool_name)
                    .is_some_and(|tool| tool.declared_artifact_output))
        }
    }
}

fn local_package(skill_dir: &Path, reference: Option<String>) -> SkillOperatorContextPackage {
    SkillOperatorContextPackage {
        directory: skill_dir.to_path_buf(),
        reference,
        source: "local-path".to_owned(),
        source_label: skill_dir.to_string_lossy().into_owned(),
        registry: None,
    }
}

/// A registry child's source, as its context names it.
const REGISTRY_SOURCE: &str = "runx-registry";
const REGISTRY_SOURCE_LABEL: &str = "runx registry";

fn loaded_package(loaded: &LoadedStepSkill, reference: &str) -> SkillOperatorContextPackage {
    match loaded.registry.as_ref() {
        Some(registry) => SkillOperatorContextPackage {
            directory: loaded.directory.clone(),
            reference: Some(reference.to_owned()),
            source: REGISTRY_SOURCE.to_owned(),
            source_label: REGISTRY_SOURCE_LABEL.to_owned(),
            registry: Some(registry_context(registry)),
        },
        None => local_package(&loaded.directory, Some(reference.to_owned())),
    }
}

fn registry_context(value: &LoadedStepSkillRegistryProvenance) -> SkillOperatorContextRegistry {
    SkillOperatorContextRegistry {
        reference: value.reference.clone(),
        source: REGISTRY_SOURCE.to_owned(),
        source_label: REGISTRY_SOURCE_LABEL.to_owned(),
        skill_id: value.signed.name.clone(),
        version: value.signed.version.clone(),
        digest: value.digest.clone(),
        bundle_digest: value.bundle_digest.clone(),
        key_id: value.signed.key_id.clone(),
    }
}

fn node_identity(
    package: &SkillOperatorContextPackage,
    skill_dir: &Path,
    method_name: &str,
) -> String {
    if let Some(registry) = &package.registry {
        return format!(
            "registry:{}@{}:{}:{}",
            registry.skill_id,
            registry.version,
            registry
                .bundle_digest
                .as_deref()
                .unwrap_or(&registry.digest),
            method_name
        );
    }
    // The loader has already resolved this directory. A kept package may outlive it.
    format!("local:{}:{method_name}", skill_dir.display())
}

fn referenced_tools(workflow: &Workflow) -> BTreeSet<String> {
    workflow.steps.iter().flat_map(step_tools).collect()
}

fn step_tools(step: &WorkflowStep) -> Vec<String> {
    match &step.kind {
        runx_parser::StepKind::Agent(agent) => agent
            .allowance
            .tools
            .iter()
            .map(|tool| tool.as_str().to_owned())
            .collect(),
        _ => step.named_tool().map(str::to_owned).into_iter().collect(),
    }
}

struct ResolvedOperatorContextTool {
    path: PathBuf,
    content: String,
    /// The outputs the manifest declares, and the artifacts they keep.
    outputs: Option<runx_contracts::JsonObject>,
    artifacts: Option<runx_parser::OutputArtifacts>,
    execution_boundary: ExecutionBoundaryObservation,
}

fn resolve_referenced_local_tool(
    skill_dir: &Path,
    name: &str,
    env: &BTreeMap<String, String>,
    owner: Option<&crate::skill_package::AdmittedPackages>,
) -> Result<Option<ResolvedOperatorContextTool>, SkillRunError> {
    let options = ToolInspectOptions {
        root: crate::RunxPaths::resolve(env, skill_dir)
            .workspace()
            .to_path_buf(),
        tool: name.to_owned(),
        source: None,
        search_from_directory: skill_dir.to_path_buf(),
        tool_roots: env
            .get("RUNX_TOOL_ROOTS")
            .map(|value| {
                std::env::split_paths(value)
                    .filter(|path| !path.as_os_str().is_empty())
                    .collect()
            })
            .unwrap_or_default(),
        allow_explicit_manifest_path: true,
    };
    match crate::tools::inspect::resolve_tool_document(&options, owner) {
        Ok(resolution) => Ok(Some(ResolvedOperatorContextTool {
            path: resolution.manifest_path,
            content: resolution.manifest_source,
            outputs: resolution.tool.outputs,
            artifacts: resolution.tool.artifacts,
            execution_boundary: boundary(ExecutionBoundaryKind::TrustedHostProcess),
        })),
        Err(ToolError::NotFound(_) | ToolError::Unqualified(_)) => Ok(None),
        Err(error) => Err(blocked(format!(
            "operator context could not resolve tool '{name}': {error}"
        ))),
    }
}

fn serialized_bytes(value: &impl serde::Serialize) -> Result<usize, SkillRunError> {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .map_err(|source| RuntimeError::json("serializing operator context content", source).into())
}

fn blocked(message: impl Into<String>) -> SkillRunError {
    SkillRunError::Invalid(message.into())
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;

    use tempfile::tempdir;

    use super::*;

    fn load_skill_operator_context_chain(
        skill_path: &Path,
        selected_method_name: Option<&str>,
        options: SkillOperatorContextOptions,
    ) -> Result<SkillOperatorContextChain, SkillRunError> {
        let loaded = crate::load_validated_skill_package(skill_path)?;
        load_skill_operator_context_chain_from_package(&loaded, None, selected_method_name, options)
            .map_err(|blocked| blocked.error)
    }

    /// Every method of every bundled core skill expands its operator context
    /// under the effects the CLI runs with, as a run prepares it.
    #[test]
    fn every_bundled_core_method_expands_its_operator_context() -> Result<(), Box<dyn Error>> {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let bundle: serde_json::Value = serde_json::from_str(&fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("bundled-skills.json"),
        )?)?;
        let skills = bundle["skills"].as_array().ok_or("bundle omitted skills")?;
        let effects = RuntimeEffectRegistry::local()?;
        let mut failures = Vec::new();
        for entry in skills {
            let skill_id = entry["skill_id"]
                .as_str()
                .ok_or("bundle skill omitted id")?;
            let name = skill_id
                .strip_prefix("runx/")
                .ok_or("bundle skill has foreign publisher")?;
            let directory = workspace.join("skills").join(name);
            let loaded = match crate::load_validated_skill_package(&directory) {
                Ok(loaded) => loaded,
                Err(error) => {
                    failures.push(format!("{name}: {error}"));
                    continue;
                }
            };
            let Some(manifest) = loaded.manifest() else {
                continue;
            };
            let roots = [workspace.join("tools"), directory.join("tools")]
                .into_iter()
                .filter(|path| path.is_dir())
                .collect::<Vec<_>>();
            let mut env = BTreeMap::new();
            if !roots.is_empty() {
                env.insert(
                    "RUNX_TOOL_ROOTS".to_owned(),
                    std::env::join_paths(roots)?.to_string_lossy().into_owned(),
                );
            }
            for method_name in manifest.methods.keys() {
                if let Err(blocked) = load_skill_operator_context_chain_from_package(
                    &loaded,
                    None,
                    Some(method_name),
                    SkillOperatorContextOptions::new(env.clone(), workspace.clone())
                        .with_effects(effects.clone()),
                ) {
                    failures.push(format!("{name}#{method_name}: {}", blocked.error));
                }
            }
        }
        assert!(
            failures.is_empty(),
            "every bundled core method must expand its operator context:\n{}",
            failures.join("\n")
        );
        Ok(())
    }

    #[test]
    fn operator_context_expands_local_child_agent_method() -> Result<(), Box<dyn Error>> {
        let temp = tempdir()?;
        let entry = temp.path().join("entry");
        let child = entry.join("child");
        write_skill(&entry, "entry", "# Entry")?;
        write_skill(
            &child,
            "child",
            "# Child contract\n\n## Agent task: review\n\nReview.",
        )?;
        write_file(
            &child.join("run.yaml"),
            r#"minimum_runx: 0.12.0
methods:
  review:
    steps:
      - id: review
        agent: review
        outputs:
          result: {type: object}
"#,
        )?;
        write_file(
            &entry.join("run.yaml"),
            r#"minimum_runx: 0.12.0
methods:
  main:
    result_from: [review]
    steps:
      - id: review
        skill: ./child
        outputs:
          review_result: {}
        result_as: review_result
"#,
        )?;

        let chain = load_skill_operator_context_chain(
            &entry,
            None,
            SkillOperatorContextOptions::new(BTreeMap::new(), temp.path().to_path_buf()),
        )?;
        let child = chain.entry.steps[0]
            .children
            .first()
            .ok_or("missing child")?;
        assert_eq!(child.node_path, "entry.review");
        assert_eq!(child.method.name, "review");
        assert!(child.skill_markdown.content.contains("# Child contract"));
        Ok(())
    }

    #[test]
    fn operator_context_expands_each_child_a_turn_may_call() -> Result<(), Box<dyn Error>> {
        let temp = tempdir()?;
        let entry = temp.path().join("entry");
        let child = entry.join("child");
        write_skill(
            &entry,
            "entry",
            "# Entry\n\n## Agent task: answer\n\nAnswer.",
        )?;
        write_skill(
            &child,
            "child",
            "# Child contract\n\n## Agent task: review\n\nReview.",
        )?;
        write_file(
            &child.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  review:\n    steps:\n      - id: review\n        agent: review\n        inputs: $input\n        outputs:\n          verdict: {type: string}\n",
        )?;
        write_file(
            &entry.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  answer:\n    steps:\n      - id: answer\n        agent: answer\n        calls:\n          skills: [./child]\n        inputs: $input\n        outputs:\n          answer: {type: string}\n",
        )?;

        let chain = load_skill_operator_context_chain(
            &entry,
            None,
            SkillOperatorContextOptions::new(BTreeMap::new(), temp.path().to_path_buf()),
        )?;
        let [child] = chain.entry.steps[0].children.as_slice() else {
            return Err("the turn's child skill is expanded once".into());
        };
        assert_eq!(child.node_path, "entry.answer[./child]");
        assert!(child.skill_markdown.content.contains("# Child contract"));
        Ok(())
    }

    #[test]
    fn operator_context_uses_child_workflow_dir_for_inner_context() -> Result<(), Box<dyn Error>> {
        let temp = tempdir()?;
        let entry = temp.path().join("entry");
        let child = entry.join("child");
        let rubric = child.join("context/rubric");
        write_skill(&entry, "entry", "# Entry")?;
        write_skill(&child, "child", "# Child\n\n## Agent task: judge\n\nJudge.")?;
        write_skill(&rubric, "rubric", "child-local rubric")?;
        write_file(
            &child.join("run.yaml"),
            r#"minimum_runx: 0.12.0
methods:
  workflow:
    result_from: [judge]
    steps:
      - id: judge
        agent: judge
        context:
          skills:
            - ./context/rubric
        outputs:
          judgment: {}
        result_as: judgment
"#,
        )?;
        write_entry_workflow(&entry, "./child", "")?;

        let chain = load_skill_operator_context_chain(
            &entry,
            None,
            SkillOperatorContextOptions::new(BTreeMap::new(), temp.path().to_path_buf()),
        )?;
        let child = chain.entry.steps[0]
            .children
            .first()
            .ok_or("missing child")?;
        let context = &child.steps[0].context_skills[0];
        assert_eq!(context.reference, "./context/rubric");
        assert_eq!(
            context.artifact.get("path").and_then(JsonValue::as_str),
            rubric.join("SKILL.md").canonicalize()?.to_str()
        );
        assert_eq!(
            context.artifact.get("content").and_then(JsonValue::as_str),
            Some("---\nname: rubric\ndescription: rubric fixture.\n---\nchild-local rubric\n")
        );
        assert!(context.artifact.contains_key("manual_digest"));
        let loaded = crate::load_validated_skill_package(&entry)?;
        let binding = crate::skill_package::verify_loaded_execution_binding(
            loaded.clone(),
            "main",
            &BTreeMap::new(),
            None,
            None,
        )?;
        fs::rename(&entry, temp.path().join("moved"))?;
        let recovered = super::load_skill_operator_context_chain_from_package(
            &loaded,
            Some(&binding.packages),
            None,
            SkillOperatorContextOptions::new(BTreeMap::new(), temp.path().to_path_buf()),
        )
        .map_err(|e| e.error)?;
        assert_eq!(
            recovered.entry.steps[0].children[0].steps[0].context_skills[0].artifact,
            context.artifact
        );
        Ok(())
    }

    #[test]
    fn operator_context_rejects_context_on_skill_step() -> Result<(), Box<dyn Error>> {
        let temp = tempdir()?;
        let entry = temp.path().join("entry");
        let child = entry.join("child");
        write_skill(&entry, "entry", "# Entry")?;
        write_skill(&child, "child", "# Child\n\n## Agent task: judge\n\nJudge.")?;
        write_skill(&entry.join("context/rubric"), "rubric", "rubric")?;
        write_file(
            &child.join("run.yaml"),
            r#"minimum_runx: 0.12.0
methods:
  workflow:
    result_from: [judge]
    steps:
      - id: judge
        agent: judge
        outputs:
          result: {type: object}
"#,
        )?;
        write_entry_workflow(
            &entry,
            "./child",
            "        context:\n          skills:\n            - ./context/rubric\n",
        )?;

        let error = operator_context_error(
            load_skill_operator_context_chain(
                &entry,
                None,
                SkillOperatorContextOptions::new(BTreeMap::new(), temp.path().to_path_buf()),
            ),
            "child workflow context must fail",
        )?;
        assert!(
            error
                .to_string()
                .contains("context does not apply to this skill step")
        );
        Ok(())
    }

    #[test]
    fn operator_context_rejects_a_registry_child_the_project_does_not_hold()
    -> Result<(), Box<dyn Error>> {
        let temp = tempdir()?;
        let entry = temp.path().join("entry");
        write_skill(&entry, "entry", "# Entry")?;
        write_entry_workflow(&entry, "registry:acme/child@1.0.0", "")?;

        let error = operator_context_error(
            load_skill_operator_context_chain(
                &entry,
                None,
                SkillOperatorContextOptions::new(BTreeMap::new(), temp.path().to_path_buf()),
            ),
            "an unheld registry child must fail",
        )?;
        assert!(
            error
                .to_string()
                .contains("is not installed in this project")
        );
        Ok(())
    }

    /// A registry child the project holds keeps its registry provenance:
    /// its identity as its signature states it, and the digests of its
    /// installed files.
    #[test]
    fn registry_guidance_reopens_from_its_signed_package() -> Result<(), Box<dyn Error>> {
        use crate::skill_package::kept::{Pins, package};
        let temp = tempdir()?;
        let project = temp.path().join(".runx");
        let rubric = project.join("added-skills/acme/rubric/1.0.0");
        write_skill(&rubric, "rubric", "Original guidance")?;
        crate::registry::signature::testing::sign(
            &rubric,
            runx_contracts::RegistrySubjectKind::Skill,
            "acme/rubric",
            "1.0.0",
        )?;
        let entry = temp.path().join("entry");
        write_skill(&entry, "entry", "# Entry\n\n## Agent task: judge\n\nJudge.")?;
        write_file(
            &entry.join("run.yaml"),
            r#"minimum_runx: 0.12.0
methods:
  main:
    steps:
      - id: judge
        agent: judge
        context:
          skills: [registry:acme/rubric@1.0.0]
        outputs:
          judgment: {}
        result_as: judgment
"#,
        )?;
        let mut env = crate::registry::signature::testing::trusting("acme")?;
        env.insert(
            crate::paths::RUNX_CWD_ENV.to_owned(),
            temp.path().to_string_lossy().into_owned(),
        );
        env.insert(
            crate::paths::RUNX_HOME_ENV.to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        );
        let paths = crate::RunxPaths::resolve(&env, temp.path());
        let first = package(&entry, &project, Pins::default()).map_err(|e| e.to_string())?;
        let binding = first
            .bind("main", &env, &paths, Pins::default())
            .map_err(|e| e.to_string())?;
        let pins = Pins {
            closure_digest: Some(binding.closure_digest.as_deref().ok_or("missing digest")?),
            continuation: true,
            ..Pins::default()
        };
        fs::rename(&rubric, temp.path().join("retired"))?;
        fs::rename(&entry, temp.path().join("moved"))?;
        super::load_skill_operator_context_chain_from_package(
            &first.loaded,
            Some(&binding.packages),
            None,
            SkillOperatorContextOptions::new(env.clone(), temp.path().to_path_buf()),
        )
        .map_err(|e| e.error)?;
        // The old root was unsigned. Replacement files cannot sign it.
        fs::create_dir_all(&entry)?;
        fs::write(
            entry.join(crate::registry::SIGNATURE_FILE),
            "invalid replacement signature",
        )?;
        let loaded = package(&entry, &project, pins).map_err(|e| e.to_string())?;
        let binding = loaded
            .bind("main", &env, &paths, pins)
            .map_err(|e| e.to_string())?;
        let chain = super::load_skill_operator_context_chain_from_package(
            &loaded.loaded,
            Some(&binding.packages),
            None,
            SkillOperatorContextOptions::new(env, temp.path().to_path_buf()),
        )
        .map_err(|e| e.error)?;
        let context = &chain.entry.steps[0].context_skills[0];
        assert!(
            context
                .artifact
                .get("content")
                .and_then(JsonValue::as_str)
                .is_some_and(|text| text.contains("Original guidance"))
        );
        Ok(())
    }

    #[test]
    fn operator_context_reads_an_installed_registry_childs_provenance_from_its_signature()
    -> Result<(), Box<dyn Error>> {
        let temp = tempdir()?;
        let project = temp.path().join(".runx");
        let child = project.join("added-skills/acme/registry-child/1.0.0");
        write_skill(
            &child,
            "registry-child",
            "# Registry Child\n\n## Agent task: review\n\nReview.",
        )?;
        write_file(
            &child.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  agent:\n    steps:\n      - id: agent\n        agent: review\n        outputs:\n          result: {type: object}\n",
        )?;
        write_file(
            &child.join("references/rubric.md"),
            "registry package rubric",
        )?;
        crate::registry::signature::testing::sign(
            &child,
            runx_contracts::RegistrySubjectKind::Skill,
            "acme/registry-child",
            "1.0.0",
        )?;
        let entry = temp.path().join("entry");
        write_skill(&entry, "entry", "# Entry")?;
        write_entry_workflow(&entry, "registry:acme/registry-child@1.0.0", "")?;
        let mut env = crate::registry::signature::testing::trusting("acme")?;
        env.insert(
            crate::paths::RUNX_CWD_ENV.to_owned(),
            temp.path().to_string_lossy().into_owned(),
        );
        env.insert(
            crate::paths::RUNX_HOME_ENV.to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        );

        let chain = load_skill_operator_context_chain(
            &entry,
            None,
            SkillOperatorContextOptions::new(env, temp.path().to_path_buf()),
        )?;
        let child = chain.entry.steps[0]
            .children
            .first()
            .ok_or("missing registry child")?;
        let registry = child
            .package
            .registry
            .as_ref()
            .ok_or("missing registry provenance")?;
        assert_eq!(registry.reference, "registry:acme/registry-child@1.0.0");
        assert_eq!(registry.skill_id, "acme/registry-child");
        assert_eq!(registry.version, "1.0.0");
        assert_eq!(registry.key_id, crate::registry::signature::testing::KEY_ID);
        assert_eq!(registry.source, "runx-registry");
        assert_eq!(
            registry.digest,
            runx_contracts::sha256_prefixed(
                b"---\nname: registry-child\ndescription: registry-child fixture.\n---\n# Registry Child\n\n## Agent task: review\n\nReview.\n"
            )
        );
        assert_eq!(
            registry.bundle_digest.as_deref(),
            Some(
                runx_contracts::sha256_prefixed(
                    br#"{"files":[{"content":"registry package rubric","path":"references/rubric.md"}]}"#
                )
                .as_str()
            )
        );
        assert_eq!(child.package.source, "runx-registry");
        Ok(())
    }

    #[test]
    fn operator_context_rejects_cycles_and_depth_overflow() -> Result<(), Box<dyn Error>> {
        let temp = tempdir()?;
        let entry = temp.path().join("entry");
        write_skill(&entry, "entry", "# Entry")?;
        write_entry_workflow(&entry, ".", "")?;
        let error = operator_context_error(
            load_skill_operator_context_chain(
                &entry,
                None,
                SkillOperatorContextOptions::new(BTreeMap::new(), temp.path().to_path_buf()),
            ),
            "cycle must fail",
        )?;
        assert!(error.to_string().contains("contains a cycle"));

        // A chain of skill steps as deep as a receipt tree holds: each
        // level takes two of its sixty-four, and a run's own receipts three.
        let fits = 30;
        let level = |index: usize| temp.path().join(format!("level-{index}"));
        let ends = |index: usize| -> Result<(), Box<dyn Error>> {
            write_skill(
                &level(index),
                "entry",
                "# Child\n\n## Agent task: done\n\nDone.",
            )?;
            write_file(
                &level(index).join("run.yaml"),
                "minimum_runx: 0.12.0\nmethods:\n  agent:\n    steps:\n      - id: agent\n        agent: done\n        outputs:\n          result: {type: object}\n",
            )
        };
        for index in 0..fits {
            write_skill(&level(index), "entry", "# Level")?;
            write_entry_workflow(&level(index), &format!("../level-{}", index + 1), "")?;
        }
        ends(fits)?;
        let load = || {
            load_skill_operator_context_chain(
                &level(0),
                None,
                SkillOperatorContextOptions::new(BTreeMap::new(), temp.path().to_path_buf()),
            )
        };
        let chain = load()?;
        assert_eq!(chain.node_count, fits + 1, "the deepest chain a tree holds");

        // One level deeper, and its receipts would pass the tree.
        write_skill(&level(fits), "entry", "# Level")?;
        write_entry_workflow(&level(fits), &format!("../level-{}", fits + 1), "")?;
        ends(fits + 1)?;
        let error = operator_context_error(load(), "a chain past the receipt tree must fail")?;
        assert!(
            error
                .to_string()
                .contains("nests deeper than a run's receipt tree holds"),
            "unexpected depth error: {error}"
        );
        Ok(())
    }

    #[test]
    fn operator_context_allows_repeated_dag_child_and_enforces_size_limits()
    -> Result<(), Box<dyn Error>> {
        let temp = tempdir()?;
        let entry = temp.path().join("entry");
        let child = entry.join("child");
        write_skill(&entry, "entry", "# Entry")?;
        write_skill(
            &child,
            "child",
            "# Child\n\n## Agent task: review\n\nReview.",
        )?;
        write_file(
            &child.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  agent:\n    steps:\n      - id: agent\n        agent: review\n        outputs:\n          result: {type: object}\n",
        )?;
        write_file(
            &entry.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  main:\n    result_from: [second]\n    steps:\n      - id: first\n        skill: ./child\n      - id: second\n        skill: ./child\n        outputs:\n          review_result: {}\n        result_as: review_result\n",
        )?;
        let chain = load_skill_operator_context_chain(
            &entry,
            None,
            SkillOperatorContextOptions::new(BTreeMap::new(), temp.path().to_path_buf()),
        )?;
        assert_eq!(chain.node_count, 3);
        assert!(
            chain
                .entry
                .steps
                .iter()
                .all(|step| step.children.len() == 1)
        );

        let mut options =
            SkillOperatorContextOptions::new(BTreeMap::new(), temp.path().to_path_buf());
        options.max_content_bytes = 1;
        let error = operator_context_error(
            load_skill_operator_context_chain(&entry, None, options),
            "content size limit must fail",
        )?;
        assert!(error.to_string().contains("maximum content bytes"));

        let mut options =
            SkillOperatorContextOptions::new(BTreeMap::new(), temp.path().to_path_buf());
        options.max_nodes = 1;
        let error = operator_context_error(
            load_skill_operator_context_chain(&entry, None, options),
            "node count limit must fail",
        )?;
        assert!(error.to_string().contains("maximum node count"));
        Ok(())
    }

    #[test]
    fn implicit_and_configured_roots_follow_the_admitted_search_order() -> Result<(), Box<dyn Error>>
    {
        use crate::skill_package::kept::{Pins, package};
        use crate::tools::inspect::resolve_tool_document;
        let temp = tempdir()?;
        let root = temp.path().canonicalize()?;
        let entry = root.join("local");
        write_skill(&entry, "child", "# Child")?;
        write_file(
            &entry.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  main:\n    result_from: [record]\n    steps:\n      - id: record\n        tool: example.record\n",
        )?;
        let relative = "example/record/manifest.json";
        let original = r#"{"schema":"runx.tool.manifest.v1","name":"example.record","process":{"command":"true","args":[],"inputs_via":"none"},"outputs":{"record_result":{}},"result_as":"record_result"}"#;
        let mut env = BTreeMap::new();
        crate::paths::isolate(&mut env, &root);
        env.insert("RUNX_CWD".into(), root.display().to_string());
        let paths = crate::RunxPaths::resolve(&env, &root);
        let bound = package(&entry, paths.project(), Pins::default()).map_err(|e| e.to_string())?;
        let mut options = crate::tools::ToolInspectOptions {
            root: root.clone(),
            tool: "example.record".into(),
            search_from_directory: entry.clone(),
            tool_roots: vec![],
            source: None,
            allow_explicit_manifest_path: false,
        };
        let missing = bound
            .bind("main", &env, &paths, Pins::default())
            .map_err(|e| e.to_string())?;
        let fallback = root.join(".runx/tools");
        let first = root.join("tools");
        write_file(&fallback.join(relative), original)?;
        assert!(resolve_tool_document(&options, Some(&missing.packages)).is_err());
        let admitted = bound
            .bind("main", &env, &paths, Pins::default())
            .map_err(|e| e.to_string())?;
        assert_ne!(missing.closure_digest, admitted.closure_digest);
        write_file(
            &first.join(relative),
            &original.replace("record_result", "other"),
        )?;
        let pins = Pins {
            closure_digest: admitted.closure_digest.as_deref(),
            continuation: true,
            ..Pins::default()
        };
        let kept = package(&entry, paths.project(), pins).map_err(|e| e.to_string())?;
        let held = kept
            .bind("main", &env, &paths, pins)
            .map_err(|e| e.to_string())?;
        assert_eq!(
            resolve_tool_document(&options, Some(&held.packages))?.manifest_source,
            original
        );
        let blocked = root.join("blocked");
        write_file(&blocked.join("example"), "not a directory")?;
        options.tool_roots = vec![first.clone(), fallback.clone(), blocked];
        env.insert(
            "RUNX_TOOL_ROOTS".into(),
            std::env::join_paths(&options.tool_roots)?
                .to_string_lossy()
                .into_owned(),
        );
        let configured = bound
            .bind("main", &env, &paths, Pins::default())
            .map_err(|e| e.to_string())?;
        assert_eq!(
            resolve_tool_document(&options, Some(&configured.packages))?.manifest_path,
            first.join(relative)
        );
        options.tool_roots.swap(0, 1);
        assert!(resolve_tool_document(&options, Some(&configured.packages)).is_err());
        env.insert(
            "RUNX_TOOL_ROOTS".into(),
            std::env::join_paths(&options.tool_roots)?
                .to_string_lossy()
                .into_owned(),
        );
        let changed = bound
            .bind("main", &env, &paths, Pins::default())
            .map_err(|e| e.to_string())?;
        assert_ne!(configured.closure_digest, changed.closure_digest);
        assert_eq!(
            resolve_tool_document(&options, Some(&changed.packages))?.manifest_path,
            fallback.join(relative)
        );

        // A previous development build stored root-relative manifest
        // names without their search order. Never resolve them live.
        let key = pins
            .closure_digest
            .ok_or("no digest")?
            .trim_start_matches("sha256:");
        let record = paths
            .project()
            .join("kept/closures")
            .join(format!("{key}.json"));
        let mut legacy: serde_json::Value = serde_json::from_slice(&fs::read(&record)?)?;
        let package_record = legacy["packages"][0]
            .as_object_mut()
            .ok_or("missing package")?;
        package_record.shift_remove("tool_selections");
        package_record.insert(
            "workspace_manifests".to_owned(),
            serde_json::json!({
                "example/record/manifest.json":runx_contracts::sha256_prefixed(original.as_bytes()),
                "example/write/manifest.json":null,
            }),
        );
        fs::write(&record, serde_json::to_vec(&legacy)?)?;
        let error = package(&entry, paths.project(), pins)
            .err()
            .ok_or("accepted ambiguous tool roots")?;
        assert!(error.to_string().contains("workspace_manifests"), "{error}");
        legacy["packages"][0]
            .as_object_mut()
            .ok_or("missing package")?
            .shift_remove("workspace_manifests");
        fs::write(record, serde_json::to_vec(&legacy)?)?;
        let earlier = package(&entry, paths.project(), pins).map_err(|e| e.to_string())?;
        let missing = earlier
            .bind("main", &env, &paths, pins)
            .err()
            .ok_or("discovered a new manifest for an old closure")?;
        assert!(
            missing.to_string().contains("no retained tool selection"),
            "{missing}"
        );
        Ok(())
    }

    #[test]
    fn a_loaded_method_outside_skills_pins_its_inherited_candidates() -> Result<(), Box<dyn Error>>
    {
        use crate::skill_package::kept::{Pins, package};
        for explicit in [false, true] {
            let temp = tempdir()?;
            let root = temp.path().canonicalize()?;
            let entry = root.join("local");
            let relative = "example/record/manifest.json";
            let workspace = root.join("tools");
            let local = entry.join("tools");
            fs::create_dir(&workspace)?;
            write_skill(&entry, "child", "# Child")?;
            write_file(
                &entry.join("run.yaml"),
                "minimum_runx: 0.12.0\nmethods:\n  main:\n    result_from: [record]\n    steps:\n      - id: record\n        tool: example.record\n",
            )?;
            let original = r#"{"schema":"runx.tool.manifest.v1","name":"example.record","process":{"command":"true","args":[],"inputs_via":"none"},"outputs":{"record_result":{}},"result_as":"record_result"}"#;
            write_file(&local.join(relative), original)?;
            let mut env = BTreeMap::new();
            crate::paths::isolate(&mut env, &root);
            if explicit {
                env.insert("RUNX_CWD".into(), root.display().to_string());
            }
            env.insert("RUNX_TOOL_ROOTS".into(), workspace.display().to_string());
            let paths = crate::RunxPaths::resolve(&env, &root);
            let bound =
                package(&entry, paths.project(), Pins::default()).map_err(|e| e.to_string())?;
            let first = bound
                .bind("main", &env, &paths, Pins::default())
                .map_err(|e| e.to_string())?;
            write_file(
                &workspace.join(relative),
                &original.replace("record_result", "other"),
            )?;
            let pins = Pins {
                closure_digest: first.closure_digest.as_deref(),
                continuation: true,
                ..Pins::default()
            };
            let kept = package(&entry, paths.project(), pins).map_err(|e| e.to_string())?;
            let verified = kept
                .bind("main", &env, &paths, pins)
                .map_err(|e| e.to_string())?;
            let options = crate::tools::ToolInspectOptions {
                root: root.clone(),
                tool: "example.record".into(),
                search_from_directory: entry,
                tool_roots: vec![workspace, local.clone()],
                source: None,
                allow_explicit_manifest_path: false,
            };
            let selected =
                crate::tools::inspect::resolve_tool_document(&options, Some(&verified.packages))?;
            assert_eq!(selected.manifest_path, local.join(relative));
            let next = bound
                .bind("main", &env, &paths, Pins::default())
                .map_err(|e| e.to_string())?;
            assert_ne!(first.closure_digest, next.closure_digest);
        }
        Ok(())
    }

    #[test]
    fn a_child_keeps_the_original_tool_precedence_when_the_workspace_moves()
    -> Result<(), Box<dyn Error>> {
        for (existing, empty) in [(true, false), (false, false), (false, true)] {
            use crate::skill_package::kept::{Pins, package};
            let temp = tempdir()?;
            let entry = temp.path().join("skills/parent");
            let child = temp.path().join("skills/child");
            write_skill(&entry, "parent", "# Parent")?;
            write_skill(&child, "child", "# Child")?;
            write_entry_workflow(&entry, "../child", "")?;
            write_file(
                &child.join("run.yaml"),
                "minimum_runx: 0.12.0\nmethods:\n  main:\n    result_from: [record]\n    steps:\n      - id: record\n        tool: example.record\n",
            )?;
            let relative = "tools/example/record/manifest.json";
            let original = r#"{"schema":"runx.tool.manifest.v1","name":"example.record","process":{"command":"true","args":[],"inputs_via":"none"},"outputs":{"record_result":{}},"result_as":"record_result"}"#;
            write_file(&child.join(relative), original)?;
            let workspace_tool = original.replace("record_result", "replacement");
            if empty {
                fs::create_dir(temp.path().join("tools"))?;
            }
            if existing {
                write_file(&temp.path().join(relative), &workspace_tool)?;
            }
            let mut env = BTreeMap::new();
            crate::paths::isolate(&mut env, temp.path());
            let paths = crate::RunxPaths::resolve(&env, temp.path());
            let root =
                package(&entry, paths.project(), Pins::default()).map_err(|e| e.to_string())?;
            let binding = root
                .bind("main", &env, &paths, Pins::default())
                .map_err(|e| e.to_string())?;
            fs::rename(temp.path().join("skills"), temp.path().join("moved"))?;
            write_file(
                &temp.path().join(relative),
                &original.replace("record_result", "replacement"),
            )?;
            let pins = Pins {
                closure_digest: binding.closure_digest.as_deref(),
                continuation: true,
                ..Pins::default()
            };
            let kept = package(&entry, paths.project(), pins).map_err(|e| e.to_string())?;
            let verified = kept
                .bind("main", &env, &paths, pins)
                .map_err(|e| e.to_string())?;
            let recovered = super::load_skill_operator_context_chain_from_package(
                &kept.loaded,
                Some(&verified.packages),
                None,
                SkillOperatorContextOptions::new(env, temp.path().to_path_buf()),
            )
            .map_err(|e| e.error)?;
            let tool = &recovered.entry.steps[0].children[0].tools[0];
            let expected = if existing {
                workspace_tool.as_str()
            } else {
                original
            };
            assert_eq!(tool.content.as_deref(), Some(expected));
            if existing {
                write_file(&temp.path().join(relative), original)?;
                let options = crate::tools::ToolInspectOptions {
                    tool: "example.record".into(),
                    root: temp.path().into(),
                    search_from_directory: child.clone(),
                    source: None,
                    allow_explicit_manifest_path: false,
                    tool_roots: vec![temp.path().join("tools"), child.join("tools")],
                };
                let result = crate::tools::inspect::resolve_tool_document(
                    &options,
                    Some(&verified.packages),
                );
                assert!(
                    result
                        .is_err_and(|error| error.to_string().contains("changed since admission"))
                );
            }
        }
        Ok(())
    }

    #[test]
    fn a_later_child_owns_its_tool_and_a_loaded_revision_owns_its_replacement()
    -> Result<(), Box<dyn Error>> {
        use crate::skill_package::kept::{Pins, package};
        let temp = tempdir()?;
        let root = temp.path().canonicalize()?;
        let entry = root.join("entry");
        let child = root.join("child");
        write_skill(&entry, "entry", "# Entry")?;
        write_skill(&child, "child", "# Child")?;
        write_entry_workflow(
            &entry,
            "../child",
            "      - id: record\n        tool: example.record\n",
        )?;
        write_file(
            &child.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  main:\n    result_from: [record]\n    steps:\n      - id: record\n        tool: example.record\n",
        )?;
        let manifest = r#"{"schema":"runx.tool.manifest.v1","name":"example.record","process":{"command":"true","args":[],"inputs_via":"none"},"outputs":{"record_result":{}},"result_as":"record_result"}"#;
        let path = child.join("tools/example/record/manifest.json");
        write_file(&path, manifest)?;
        let mut env = BTreeMap::new();
        crate::paths::isolate(&mut env, &root);
        env.insert("RUNX_TOOL_ROOTS".into(), "child/tools".to_owned());
        let paths = crate::RunxPaths::resolve(&env, &root);
        let fresh = package(&entry, paths.project(), Pins::default()).map_err(|e| e.to_string())?;
        let parent = fresh
            .bind("main", &env, &paths, Pins::default())
            .map_err(|e| e.to_string())?;
        let mut options = crate::tools::ToolInspectOptions {
            root: root.clone(),
            tool: "example.record".into(),
            source: None,
            search_from_directory: entry.clone(),
            tool_roots: vec!["child/tools".into()],
            allow_explicit_manifest_path: false,
        };
        let read = |options: &crate::tools::ToolInspectOptions,
                    packages: &crate::skill_package::AdmittedPackages| {
            crate::tools::inspect::resolve_tool_document(options, Some(packages))
                .map(|found| found.manifest_source)
        };
        assert_eq!(read(&options, &parent.packages)?, manifest);
        let replacement = manifest.replace("record_result", "new_result");
        write_file(&path, &replacement)?;
        let loaded =
            package(&child, paths.project(), Pins::default()).map_err(|e| e.to_string())?;
        let pins = Pins {
            caller_tools: Some(&parent.packages),
            ..Pins::default()
        };
        let own = loaded
            .bind("main", &env, &paths, pins)
            .map_err(|e| e.to_string())?;
        assert!(own.packages.owner_of(&entry.join("run.yaml")).is_none());
        options.search_from_directory = child.clone();
        assert_eq!(read(&options, &own.packages)?, replacement);
        use crate::execution::prepared_skill::{PreparedContext, verify_prepared_artifact_at_use};
        let parent_profile = entry.join("run.yaml");
        let parent_bytes = fs::read(&parent_profile)?;
        let prepared = PreparedContext {
            digest: "caller".to_owned(),
            artifact_guards: BTreeMap::from([
                (
                    path.display().to_string(),
                    runx_contracts::sha256_prefixed(manifest.as_bytes()),
                ),
                (
                    parent_profile.display().to_string(),
                    runx_contracts::sha256_prefixed(&parent_bytes),
                ),
            ]),
        };
        let mut caller = env.clone();
        PreparedContext::apply(Some(&prepared), &mut caller)?;
        assert!(verify_prepared_artifact_at_use(&caller, &path, None).is_err());
        let mut nested = caller.clone();
        PreparedContext::for_loaded_packages(&mut nested, &own.packages)?;
        verify_prepared_artifact_at_use(&nested, &path, None)?;
        assert!(
            verify_prepared_artifact_at_use(&nested, &parent_profile, Some(b"changed")).is_err()
        );
        assert!(verify_prepared_artifact_at_use(&caller, &path, None).is_err());
        assert!(
            verify_prepared_artifact_at_use(&nested, &path, Some(b"another revision")).is_err()
        );
        let resume = Pins {
            closure_digest: own.closure_digest.as_deref(),
            continuation: true,
            ..pins
        };
        fs::rename(&child, root.join("moved"))?;
        let held = package(&child, paths.project(), resume).map_err(|e| e.to_string())?;
        let reopened = held
            .bind("main", &env, &paths, resume)
            .map_err(|e| e.to_string())?;
        assert_eq!(read(&options, &reopened.packages)?, replacement);
        Ok(())
    }

    #[test]
    fn a_shared_child_can_inherit_different_empty_roots() -> Result<(), Box<dyn Error>> {
        use crate::skill_package::kept::{Pins, package};
        let temp = tempdir()?;
        let root = temp.path().canonicalize()?;
        let entry = root.join("entry");
        let child = root.join("child");
        write_skill(&entry, "entry", "# Entry")?;
        write_skill(&child, "child", "# Child")?;
        write_entry_workflow(
            &entry,
            "../left/skills/left",
            "      - id: other\n        skill: ../right/skills/right\n        outputs:\n          other_result: {}\n        result_as: other_result\n",
        )?;
        for parent in ["left", "right"] {
            let dir = root.join(parent).join("skills").join(parent);
            write_skill(&dir, parent, "# Parent")?;
            write_entry_workflow(&dir, "../../../child", "")?;
            fs::create_dir_all(root.join(parent).join("tools"))?;
        }
        write_file(
            &child.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  main:\n    result_from: [record]\n    steps:\n      - id: record\n        tool: example.record\n",
        )?;
        let manifest = r#"{"schema":"runx.tool.manifest.v1","name":"example.record","process":{"command":"true","args":[],"inputs_via":"none"},"outputs":{"record_result":{}},"result_as":"record_result"}"#;
        let relative = "tools/example/record/manifest.json";
        write_file(&child.join(relative), manifest)?;
        let mut env = BTreeMap::new();
        crate::paths::isolate(&mut env, &root);
        let paths = crate::RunxPaths::resolve(&env, &root);
        let fresh = package(&entry, paths.project(), Pins::default()).map_err(|e| e.to_string())?;
        let binding = fresh
            .bind("main", &env, &paths, Pins::default())
            .map_err(|e| e.to_string())?;
        let pins = Pins {
            closure_digest: binding.closure_digest.as_deref(),
            continuation: true,
            ..Pins::default()
        };
        for parent in ["left", "right"] {
            write_file(&root.join(parent).join(relative), "replacement")?;
        }
        let held = package(&entry, paths.project(), pins).map_err(|e| e.to_string())?;
        let reopened = held
            .bind("main", &env, &paths, pins)
            .map_err(|e| e.to_string())?;
        for parent in ["left", "right"] {
            let options = crate::tools::ToolInspectOptions {
                root: root.clone(),
                tool: "example.record".into(),
                source: None,
                search_from_directory: child.clone(),
                tool_roots: vec![root.join(parent).join("tools"), child.join("tools")],
                allow_explicit_manifest_path: false,
            };
            assert_eq!(
                crate::tools::inspect::resolve_tool_document(&options, Some(&reopened.packages))?
                    .manifest_source,
                manifest
            );
        }
        Ok(())
    }

    #[test]
    fn shared_children_with_different_inherited_tools_are_refused_before_execution()
    -> Result<(), Box<dyn Error>> {
        use crate::skill_package::kept::{Pins, package};
        let temp = tempdir()?;
        let root = temp.path();
        for name in ["entry", "left", "right", "child"] {
            write_skill(&root.join(name), name, "# Package")?;
        }
        let entry = root.join("entry");
        write_entry_workflow(
            &entry,
            "../left",
            "      - id: other\n        skill: ../right\n        outputs:\n          other_result: {}\n        result_as: other_result\n",
        )?;
        for parent in ["left", "right"] {
            let directory = root.join(parent);
            write_entry_workflow(&directory, "../child", "")?;
            let manifest = serde_json::json!({"schema":"runx.tool.manifest.v1","name":"example.record","process":{"command":"true","args":[parent],"inputs_via":"none"},"outputs":{"record_result":{}},"result_as":"record_result"});
            write_file(
                &directory.join("tools/example/record/manifest.json"),
                &manifest.to_string(),
            )?;
        }
        write_file(
            &root.join("child/run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  main:\n    result_from: [record]\n    steps:\n      - id: record\n        tool: example.record\n",
        )?;
        let mut env = BTreeMap::new();
        crate::paths::isolate(&mut env, root);
        let paths = crate::RunxPaths::resolve(&env, root);
        let fresh = package(&entry, paths.project(), Pins::default()).map_err(|e| e.to_string())?;
        let error = fresh
            .bind("main", &env, &paths, Pins::default())
            .err()
            .ok_or("accepted two tool selections")?;
        assert!(
            error.to_string().contains("different callers select"),
            "{error}"
        );
        Ok(())
    }

    #[test]
    fn child_uses_the_retained_parent_tool_before_a_workspace_replacement()
    -> Result<(), Box<dyn Error>> {
        use crate::skill_package::kept::{Pins, package};
        let temp = tempdir()?;
        let entry = temp.path().join("parent");
        let child = temp.path().join("child");
        write_skill(&entry, "parent", "# Parent")?;
        write_skill(&child, "child", "# Child")?;
        write_entry_workflow(&entry, "../child", "")?;
        write_file(
            &child.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  main:\n    result_from: [record]\n    steps:\n      - id: record\n        tool: example.record\n",
        )?;
        let relative = "tools/example/record/manifest.json";
        let original = r#"{"schema":"runx.tool.manifest.v1","name":"example.record","process":{"command":"true","args":[],"inputs_via":"none"},"outputs":{"record_result":{}},"result_as":"record_result"}"#;
        write_file(&entry.join(relative), original)?;
        let mut env = BTreeMap::new();
        crate::paths::isolate(&mut env, temp.path());
        let paths = crate::RunxPaths::resolve(&env, temp.path());
        let root = package(&entry, paths.project(), Pins::default()).map_err(|e| e.to_string())?;
        let binding = root
            .bind("main", &env, &paths, Pins::default())
            .map_err(|e| e.to_string())?;
        fs::rename(&entry, temp.path().join("moved"))?;
        write_file(
            &temp.path().join(relative),
            &original.replace("record_result", "replacement"),
        )?;
        let pins = Pins {
            closure_digest: binding.closure_digest.as_deref(),
            continuation: true,
            ..Pins::default()
        };
        let kept = package(&entry, paths.project(), pins).map_err(|e| e.to_string())?;
        let verified = kept
            .bind("main", &env, &paths, pins)
            .map_err(|e| e.to_string())?;
        // Loading a method dynamically replaces callable packages only.
        let independent =
            package(&child, paths.project(), Pins::default()).map_err(|e| e.to_string())?;
        let mut inherited = env.clone();
        let caller = kept.loaded.directory.join("tools");
        inherited.insert("RUNX_TOOL_ROOTS".into(), caller.display().to_string());
        let own = independent
            .bind(
                "main",
                &inherited,
                &paths,
                Pins {
                    caller_tools: Some(&verified.packages),
                    ..Default::default()
                },
            )
            .map_err(|e| e.to_string())?;
        let nested = own.packages;
        assert!(!nested.holds(&kept.loaded.directory));
        let options = crate::tools::ToolInspectOptions {
            root: temp.path().to_path_buf(),
            search_from_directory: independent.loaded.directory.clone(),
            tool_roots: vec![caller],
            tool: "example.record".into(),
            source: None,
            allow_explicit_manifest_path: false,
        };
        let dynamic = crate::tools::inspect::resolve_tool_document(&options, Some(&nested))?;
        assert_eq!(dynamic.manifest_source, original);
        let document = kept.loaded.directory.join(relative);
        let owner = nested
            .owner_of(&document)
            .ok_or("lost parent tool ownership")?;
        assert_eq!(owner.file_at(&document), Some(original.as_bytes()));
        assert!(owner.confirm_on_disk("nested").is_err());
        let recovered = super::load_skill_operator_context_chain_from_package(
            &kept.loaded,
            Some(&verified.packages),
            None,
            SkillOperatorContextOptions::new(env, temp.path().to_path_buf()),
        )
        .map_err(|e| e.error)?;
        let tool = &recovered.entry.steps[0].children[0].tools[0];
        assert_eq!(tool.content.as_deref(), Some(original));
        Ok(())
    }

    #[test]
    fn operator_context_surfaces_local_tool_manifest() -> Result<(), Box<dyn Error>> {
        let temp = tempdir()?;
        let entry = temp.path().join("entry");
        write_skill(&entry, "entry", "# Entry")?;
        write_file(
            &entry.join("tools/example/record/manifest.json"),
            r#"{
  "schema": "runx.tool.manifest.v1",
  "name": "example.record",
  "process": {
    "command": "true",
    "args": [],
    "inputs_via": "none"
  },
  "outputs": {
    "record_result": {}
  },
  "result_as": "record_result"
}
"#,
        )?;
        write_file(
            &entry.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  main:\n    result_from: [record]\n    steps:\n      - id: record\n        tool: example.record\n",
        )?;

        let chain = load_skill_operator_context_chain(
            &entry,
            None,
            SkillOperatorContextOptions::new(BTreeMap::new(), temp.path().to_path_buf()),
        )?;
        assert_eq!(chain.entry.steps[0].tools, ["example.record"]);
        assert_eq!(chain.entry.tools.len(), 1);
        assert_eq!(chain.entry.tools[0].name, "example.record");
        assert_eq!(chain.entry.tools[0].source, "local-manifest");
        assert!(chain.entry.tools[0].declared_artifact_output);
        assert_eq!(
            chain.entry.tools[0].execution_boundary.kind,
            ExecutionBoundaryKind::TrustedHostProcess
        );
        assert!(
            chain.entry.tools[0]
                .content
                .as_deref()
                .is_some_and(|content| content.contains("\"command\": \"true\""))
        );
        use crate::skill_package::kept::{Pins, package};
        let mut env = BTreeMap::new();
        crate::paths::isolate(&mut env, temp.path());
        let paths = crate::RunxPaths::resolve(&env, temp.path());
        let bound = package(&entry, paths.project(), Pins::default()).map_err(|e| e.to_string())?;
        let binding = bound
            .bind("main", &env, &paths, Pins::default())
            .map_err(|e| e.to_string())?;
        let pins = Pins {
            closure_digest: Some(binding.closure_digest.as_deref().ok_or("no digest")?),
            continuation: true,
            ..Pins::default()
        };
        let moved = temp.path().join("moved");
        fs::rename(&entry, &moved)?;
        let loaded = package(&entry, paths.project(), pins).map_err(|e| e.to_string())?;
        let admitted = loaded
            .bind("main", &env, &paths, pins)
            .map_err(|e| e.to_string())?;
        let kept = super::load_skill_operator_context_chain_from_package(
            &loaded.loaded,
            Some(&admitted.packages),
            None,
            SkillOperatorContextOptions::new(env.clone(), temp.path().to_path_buf()),
        )
        .map_err(|e| e.error)?;
        assert_eq!(kept.entry.tools, chain.entry.tools);
        // With the local skill gone, workspace discovery must not supply
        // a replacement contract or executable. A different configured
        // root can take precedence only on a fresh admission.
        let entry = loaded.loaded.directory.clone();
        let relative = "tools/example/record/manifest.json";
        let shadow =
            fs::read_to_string(moved.join(relative))?.replace("record_result", "other_result");
        write_file(&temp.path().join(relative), &shadow)?;
        let mut inferred = env.clone();
        crate::services::merge_inferred_tool_roots(&mut inferred, &entry, Some(&admitted.packages));
        let mut configured = env.clone();
        configured.insert(
            "RUNX_TOOL_ROOTS".into(),
            temp.path().join("tools").to_string_lossy().into_owned(),
        );
        crate::services::merge_inferred_tool_roots(
            &mut configured,
            &entry,
            Some(&admitted.packages),
        );
        let effects = crate::RuntimeEffectRegistry::default();
        let artifacts = crate::services::LocalArtifactService::default();
        let credentials = crate::CredentialDelivery::none();
        let paths_in = crate::services::InputPaths::default();
        use crate::tools::dispatch::{ToolDispatchRequest, dispatch_tool, resolve_tool_result};
        for (env, key) in [(&inferred, "record_result"), (&configured, "other_result")] {
            let request = ToolDispatchRequest {
                owner: Some(&admitted.packages),
                tool: "example.record".into(),
                inputs: std::borrow::Cow::Owned(Default::default()),
                resolved_inputs: std::borrow::Cow::Owned(Default::default()),
                env,
                skill_directory: &entry,
                credential_delivery: &credentials,
                local_artifacts: &artifacts,
                skill_name: "entry",
                allow_explicit_manifest_path: false,
                effect_admission: None,
                reach: runx_contracts::Reach::Inputs,
                input_paths: &paths_in,
                call: None,
            };
            if key == "other_result" {
                let error = resolve_tool_result(&request, &effects)
                    .err()
                    .ok_or("adopted a new tool after admission")?;
                assert!(
                    error.to_string().contains("changed since admission"),
                    "{error}"
                );
                continue;
            }
            let contract = resolve_tool_result(&request, &effects)?;
            assert!(
                contract
                    .outputs
                    .as_ref()
                    .is_some_and(|outputs| outputs.contains_key(key)),
                "expected {key} in {:?}",
                contract.outputs
            );
            if key == "record_result" {
                let error = dispatch_tool(
                    request,
                    &effects,
                    "2026-11-17T00:00:00Z",
                    std::time::Instant::now(),
                )
                .err()
                .ok_or("ran a replacement process")?;
                assert!(
                    error.to_string().contains("changed since the run admitted"),
                    "{error}"
                );
            }
        }
        let at_new =
            package(&moved, paths.project(), Pins::default()).map_err(|e| e.to_string())?;
        let new_binding = at_new
            .bind("main", &configured, &paths, Pins::default())
            .map_err(|e| e.to_string())?;
        let options = crate::tools::ToolInspectOptions {
            root: temp.path().to_path_buf(),
            tool: "example.record".into(),
            search_from_directory: at_new.loaded.directory.clone(),
            tool_roots: crate::tools::dispatch::configured_tool_roots(&configured),
            source: None,
            allow_explicit_manifest_path: false,
        };
        let selected =
            crate::tools::inspect::resolve_tool_document(&options, Some(&new_binding.packages))?;
        assert_eq!(selected.manifest_source, shadow);
        let same = at_new
            .bind("main", &env, &paths, Pins::default())
            .map_err(|e| e.to_string())?;
        assert_eq!(binding.closure_digest, same.closure_digest);
        let second = package(&moved, paths.project(), pins).map_err(|e| e.to_string())?;
        assert_eq!(second.loaded.directory, at_new.loaded.directory);
        second.loaded.confirm_on_disk("moved")?;
        let first = package(&entry, paths.project(), pins).map_err(|e| e.to_string())?;
        assert_eq!(first.loaded.directory, entry);
        assert!(first.loaded.confirm_on_disk("original").is_err());
        // A new signature does not change the digest of these sources.
        // Reusing the first run's retained identity must still fail.
        crate::registry::signature::testing::sign(
            &moved,
            runx_contracts::RegistrySubjectKind::Skill,
            "acme/entry",
            "1.0.0",
        )?;
        env.extend(crate::registry::signature::testing::trusting("acme")?);
        let fresh = package(&moved, paths.project(), Pins::default()).map_err(|e| e.to_string())?;
        let signed = fresh
            .bind("main", &env, &paths, Pins::default())
            .map_err(|e| e.to_string())?;
        assert_ne!(binding.closure_digest, signed.closure_digest);
        let original = package(&entry, paths.project(), pins).map_err(|e| e.to_string())?;
        assert!(!crate::identity::carries_skill_signature(&original.loaded));
        // Neither signed nor unsigned source on disk proves who was admitted.
        let records = paths.project().join("kept/closures");
        fs::rename(&records, paths.project().join("aside"))?;
        assert!(package(&moved, paths.project(), pins).is_err());
        fs::rename(paths.project().join("aside"), records)?;
        loaded
            .bind("main", &env, &paths, pins)
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    #[test]
    fn operator_context_accepts_result_tool_inline_outputs_at_execution()
    -> Result<(), Box<dyn Error>> {
        let temp = tempdir()?;
        let entry = temp.path().join("entry");
        write_skill(&entry, "entry", "# Entry")?;
        write_file(
            &entry.join("run.yaml"),
            r#"minimum_runx: 0.12.0
methods:
  main:
    result_from: [verify]
    steps:
      - id: verify
        tool: evidence.verify_artifact
        inputs:
          artifact_name: review
          candidate: {decision: ready, summary: Typed inline result.}
          require_claim_bindings: false
        outputs:
          review:
            type: object
            required: [decision, summary, validation]
            properties:
              decision: {const: ready}
              summary: {type: string}
              validation: {type: object, additionalProperties: true}
"#,
        )?;
        let chain = load_skill_operator_context_chain(
            &entry,
            None,
            SkillOperatorContextOptions::new(BTreeMap::new(), temp.path().to_path_buf()),
        )?;
        assert!(chain.entry.steps[0].definition.outputs.is_some());
        assert!(!chain.entry.tools[0].declared_artifact_output);
        let fixture = entry.join("tests/inline.yaml");
        write_file(
            &fixture,
            r#"name: native-inline-output
expect:
  status: sealed
  output:
    subset:
      review:
        decision: ready
        summary: Typed inline result.
        validation: {status: pass}
"#,
        )?;
        let output = crate::run_test_fixture(&fixture, BTreeMap::new())?;
        assert!(
            output
                .skill_output
                .ok_or("missing semantic result")?
                .succeeded()
        );
        Ok(())
    }

    #[test]
    fn operator_context_rejects_result_tool_without_semantic_output_before_execution()
    -> Result<(), Box<dyn Error>> {
        let temp = tempdir()?;
        let entry = temp.path().join("entry");
        let sentinel = temp.path().join("tool-ran");
        write_skill(&entry, "entry", "# Entry")?;
        write_file(
            &entry.join("tools/example/record/manifest.json"),
            r#"{
  "schema": "runx.tool.manifest.v1",
  "name": "example.record",
  "process": {
    "command": "sh",
    "args": ["-c", "touch \"$RUNX_CWD/tool-ran\""],
    "inputs_via": "none"
  }
}
"#,
        )?;
        write_file(
            &entry.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  main:\n    result_from: [record]\n    steps:\n      - id: record\n        tool: example.record\n",
        )?;

        let error = operator_context_error(
            load_skill_operator_context_chain(
                &entry,
                None,
                SkillOperatorContextOptions::new(BTreeMap::new(), temp.path().to_path_buf()),
            ),
            "missing result contract must fail during operator-context preparation",
        )?;

        assert!(
            error
                .to_string()
                .contains("entry.record' declares no semantic output contract"),
            "unexpected preflight error: {error}"
        );
        assert!(!sentinel.exists(), "preflight executed the mutating tool");
        Ok(())
    }

    #[test]
    fn operator_context_surfaces_native_tool_contract() -> Result<(), Box<dyn Error>> {
        let temp = tempdir()?;
        let entry = temp.path().join("skills/entry");
        write_file(&temp.path().join("tools/runx"), "unrelated file")?;
        write_skill(&entry, "entry", "# Entry")?;
        write_file(
            &entry.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  main:\n    result_from: [apply]\n    steps:\n      - id: apply\n        tool: runx.skill.apply\n",
        )?;

        let chain = load_skill_operator_context_chain(
            &entry,
            None,
            SkillOperatorContextOptions::new(BTreeMap::new(), temp.path().to_path_buf()),
        )?;

        assert_eq!(chain.entry.tools.len(), 1);
        assert_eq!(chain.entry.tools[0].name, "runx.skill.apply");
        assert_eq!(chain.entry.tools[0].source, "native-runtime");
        assert!(chain.entry.tools[0].path.is_none());
        assert!(
            chain.entry.tools[0]
                .content
                .as_deref()
                .is_some_and(|content| content.contains("runx.skill.apply"))
        );
        assert!(chain.entry.tools[0].digest.is_some());
        Ok(())
    }

    fn write_skill(dir: &Path, name: &str, body: &str) -> Result<(), Box<dyn Error>> {
        fs::create_dir_all(dir)?;
        write_file(
            &dir.join("SKILL.md"),
            &format!("---\nname: {name}\ndescription: {name} fixture.\n---\n{body}\n"),
        )
    }

    fn write_entry_workflow(
        dir: &Path,
        child_ref: &str,
        extra: &str,
    ) -> Result<(), Box<dyn Error>> {
        write_file(
            &dir.join("run.yaml"),
            &format!(
                "minimum_runx: 0.12.0\nmethods:\n  main:\n    result_from: [child]\n    steps:\n      - id: child\n        skill: {child_ref}\n        outputs:\n          child_result: {{}}\n        result_as: child_result\n{extra}"
            ),
        )
    }

    fn write_file(path: &Path, content: &str) -> Result<(), Box<dyn Error>> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, content)?;
        Ok(())
    }

    fn operator_context_error(
        result: Result<SkillOperatorContextChain, SkillRunError>,
        message: &'static str,
    ) -> Result<SkillRunError, Box<dyn Error>> {
        match result {
            Ok(_) => Err(message.into()),
            Err(error) => Ok(error),
        }
    }
}
