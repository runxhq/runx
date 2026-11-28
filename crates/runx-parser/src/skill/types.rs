// Module rationale: skill schema vocabulary is intentionally
// centralized so parser fixtures, contract mirrors, and runtime front validation
// share one typed source of truth.
use std::collections::BTreeMap;

use runx_contracts::{EnvironmentRequirements, JsonObject, PacketId};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawSkillIr {
    pub frontmatter: JsonObject,
    pub raw_frontmatter: String,
    pub body: String,
}

pub use runx_contracts::InputDefinition as SkillInput;

/// The outputs a step or a tool keeps as artifacts, read from what it
/// declares: `result_as`, the output the whole result becomes, and each
/// output that names a `packet`, with it. An artifact is held in its
/// `{ data }` envelope; any other output is a plain value.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputArtifacts {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_as: Option<String>,
    /// Each output's packet, by the output's name, `result_as`'s included.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub packets: BTreeMap<String, PacketId>,
}

impl OutputArtifacts {
    /// The packet of the output the whole result becomes.
    #[must_use]
    pub fn result_packet(&self) -> Option<&PacketId> {
        self.result_as
            .as_ref()
            .and_then(|output| self.packets.get(output))
    }

    /// The outputs kept as artifacts that are fields of the result: each one
    /// with a packet but the one `result_as` names.
    pub fn fields(&self) -> impl Iterator<Item = (&String, &PacketId)> {
        self.packets
            .iter()
            .filter(|(output, _)| Some(output.as_str()) != self.result_as.as_deref())
    }

    /// Every output kept as an artifact: `result_as` and each field.
    pub fn outputs(&self) -> impl Iterator<Item = &String> {
        self.result_as
            .iter()
            .chain(self.fields().map(|(output, _)| output))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputMode {
    Args,
    Stdin,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactPageFraming {
    JsonArray,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactPageSource {
    pub source: ArtifactPageInput,
    pub framing: ArtifactPageFraming,
    pub page_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ArtifactPageInput {
    /// A file, named by the input `path`: from the workspace root, or, by
    /// `$package/<path>`, a file of the skill's own package.
    Path { path: String, media_type: String },
    /// A stored artifact, referenced by the input `artifact`.
    Artifact { artifact: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValidateSkillMode {
    Strict,
    Lenient,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValidateSkillOptions {
    pub mode: ValidateSkillMode,
}

impl Default for ValidateSkillOptions {
    fn default() -> Self {
        Self {
            mode: ValidateSkillMode::Strict,
        }
    }
}

/// A validated `SKILL.md`: the operator manual.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidatedSkill {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub body: String,
    pub raw: RawSkillIr,
}

/// One method: the steps it runs and its inputs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillMethodDefinition {
    pub name: String,
    /// What the method does and when to use it rather than the skill's other
    /// methods: the purpose a model chooses it by.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The new operator runs this method may enter. An empty list is a part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launches: Option<Vec<runx_contracts::views::SkillLaunch>>,
    pub inputs: runx_contracts::DeclaredInputs,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prerequisites: Vec<runx_contracts::MethodPrerequisite>,
    /// JSON Schema the whole input object must also satisfy, across its
    /// fields: only combinators and dependencies, never `properties` or
    /// `required`, which stay on the fields. Part of the method's input
    /// schema and its digest.
    #[serde(default, skip_serializing_if = "JsonObject::is_empty")]
    pub input_constraints: JsonObject,
    /// Complete, parser-validated calls for this method. These are contract
    /// examples, not tests: inspection and generated operator instructions
    /// expose them without reparsing package files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub examples: Vec<JsonObject>,
    /// What the method charges, when it's sold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer: Option<runx_contracts::PaidSkillOfferTerms>,
    /// Whom the method answers, when a loop calls it: `messages`, the
    /// person's messages to that loop, which then wake it as theirs, and
    /// its result replies to. A loop whose method answers none takes no
    /// message: what the person says about it goes to the workspace's
    /// conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<Answers>,
    /// The method's steps, as the workflow the engine runs. Its name is the
    /// skill's.
    pub workflow: crate::Workflow,
    pub raw: JsonObject,
}

/// What a method answers (`answers` on a method).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answers {
    /// The person's messages to the loop that calls it.
    Messages,
}

impl SkillMethodDefinition {
    /// Check an operator's entry point, keeping older manifests callable.
    #[must_use]
    pub fn allows_launch(&self, launch: runx_contracts::views::SkillLaunch) -> bool {
        self.launches
            .as_ref()
            .is_none_or(|allowed| allowed.contains(&launch))
    }

    pub fn require_launch(&self, launch: runx_contracts::views::SkillLaunch) -> Result<(), String> {
        use runx_contracts::views::SkillLaunch;
        if self.allows_launch(launch) {
            return Ok(());
        }
        let place = match launch {
            SkillLaunch::Run => "a standalone run",
            SkillLaunch::Loop => "a loop's wake",
            SkillLaunch::LoopAction => "an action on a loop",
        };
        Err(format!("method {} does not support {place}", self.name))
    }

    /// The method's input schema: every input field, with which are
    /// required, and the constraints across them.
    #[must_use]
    pub fn input_schema(&self) -> JsonObject {
        constrained_input_schema(&self.inputs, &self.input_constraints)
    }

    /// The method's output schema: its declared `outputs`, else its result
    /// step's outputs, or one of them, when the method returns the first of
    /// several that ran.
    #[must_use]
    pub fn output_schema(&self) -> JsonObject {
        if let Some(fields) = self
            .workflow
            .outputs
            .as_ref()
            .and_then(|outputs| runx_contracts::parse_output_contract(outputs).ok())
            && let runx_contracts::JsonValue::Object(schema) =
                runx_contracts::output_value_schema(Some(&fields))
        {
            return schema;
        }
        let mut results = self
            .workflow
            .steps
            .iter()
            .filter(|step| self.workflow.result_from.contains(&step.id))
            .map(|step| {
                let fields = step
                    .outputs
                    .as_ref()
                    .and_then(|outputs| runx_contracts::parse_output_contract(outputs).ok());
                match runx_contracts::output_value_schema(fields.as_ref()) {
                    runx_contracts::JsonValue::Object(schema) => schema,
                    _ => JsonObject::new(),
                }
            })
            .collect::<Vec<_>>();
        match results.len() {
            1 => results.remove(0),
            _ => JsonObject::from([(
                "anyOf".to_owned(),
                runx_contracts::JsonValue::Array(
                    results
                        .into_iter()
                        .map(runx_contracts::JsonValue::Object)
                        .collect(),
                ),
            )]),
        }
    }

    /// Both schemas and their canonical digests.
    pub fn schemas(
        &self,
    ) -> Result<runx_contracts::MethodSchemas, runx_contracts::connector::ConnectorDigestError>
    {
        let input_schema = self.input_schema();
        let output_schema = self.output_schema();
        Ok(runx_contracts::MethodSchemas {
            input_schema_digest: runx_contracts::connector::stable_digest(&input_schema)?,
            output_schema_digest: runx_contracts::connector::stable_digest(&output_schema)?,
            input_schema,
            output_schema,
        })
    }

    /// The artifact contracts of the steps whose outputs form the method's
    /// public result.
    #[must_use]
    pub fn result_artifacts(&self) -> Vec<&OutputArtifacts> {
        self.workflow
            .steps
            .iter()
            .filter(|step| self.workflow.result_from.contains(&step.id))
            .filter_map(|step| step.artifacts.as_ref())
            .collect()
    }

    /// The environment requirements of the method's worker and process steps.
    #[must_use]
    pub fn environment(&self) -> EnvironmentRequirements {
        let mut environment = EnvironmentRequirements::default();
        for step in &self.workflow.steps {
            match &step.kind {
                crate::StepKind::Tool(crate::ToolTarget::Process(process)) => {
                    environment.extend(&process.environment);
                }
                crate::StepKind::Tool(crate::ToolTarget::Worker(worker)) => {
                    environment.extend(&worker.environment);
                }
                _ => {}
            }
        }
        environment
    }
}

/// The input schema of `inputs` under `constraints`, the cross-field JSON
/// Schema a method states beside its fields. The constraints take only keys
/// the field schema never writes, so merging them overwrites nothing.
#[must_use]
pub fn constrained_input_schema(
    inputs: &runx_contracts::DeclaredInputs,
    constraints: &JsonObject,
) -> JsonObject {
    let mut schema = runx_contracts::input_contract_schema(inputs);
    schema.extend(constraints.clone());
    schema
}
