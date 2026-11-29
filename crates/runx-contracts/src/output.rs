//! A step's output declarations: each field is its JSON Schema, required
//! unless it says `optional: true`, and kept as an artifact of the packet it
//! names.
//!
//! The standalone `output.schema.json` document is a top-level open map carrying
//! a bare `$id`; it is modeled here as the transparent map newtype [`Output`].
//! The same [`DeclaredOutputs`] map is embedded by the agent-context
//! envelope's `output` field.
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::PacketId;
use crate::json::{JsonObject, JsonValue};
use crate::schema::{NamedSchemas, RunxSchema, record_named};

/// One output field: its JSON Schema as written, whether a producer may leave
/// it out, and the packet it is kept as, if it is an artifact.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OutputField {
    /// The field's JSON Schema. No `type` takes any value.
    pub schema: JsonObject,
    pub optional: bool,
    pub packet: Option<PacketId>,
}

impl OutputField {
    /// Whether a successful producer must return this field.
    #[must_use]
    pub const fn is_required(&self) -> bool {
        !self.optional
    }
}

impl Serialize for OutputField {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut field = self.schema.clone();
        if self.optional {
            field.insert("optional".to_owned(), JsonValue::Bool(true));
        }
        if let Some(packet) = &self.packet {
            field.insert("packet".to_owned(), JsonValue::String(packet.to_string()));
        }
        field.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for OutputField {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let mut schema = JsonObject::deserialize(deserializer)?;
        let optional = match schema.shift_remove("optional") {
            None => false,
            Some(JsonValue::Bool(optional)) => optional,
            Some(_) => return Err(D::Error::custom("optional is true or false")),
        };
        let packet = match schema.shift_remove("packet") {
            None => None,
            Some(JsonValue::String(packet)) => {
                Some(PacketId::new(packet.clone()).ok_or_else(|| {
                    D::Error::custom(format!("packet {packet:?} is not a packet id"))
                })?)
            }
            Some(_) => return Err(D::Error::custom("packet is a packet id")),
        };
        Ok(Self {
            schema,
            optional,
            packet,
        })
    }
}

impl RunxSchema for OutputField {
    fn json_schema() -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "optional": { "type": "boolean" },
                "packet": { "type": "string" },
            },
            "additionalProperties": true,
            "title": "OutputField",
            "description": "One output field: its JSON Schema, `optional: true` when a producer may leave it out, and the `packet` it is kept as.",
        })
    }

    fn named_schemas(named: &mut NamedSchemas) {
        record_named(named, "OutputField", Self::json_schema);
    }
}

/// A step's outputs as it declares them, in the order they were written.
/// That order is the order the answer's schema lists its properties and its
/// `required` names in, which is the order a model writes its answer in.
pub type DeclaredOutputs = crate::Fields<OutputField>;

/// A step's declared outputs: each output field by name.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(transparent)]
#[runx_schema(id = "runx.output.v1")]
pub struct Output(pub crate::Fields<OutputField>);

/// A malformed output declaration. Syntax and nested schema validity share one
/// error because callers must reject either defect at the same contract-load
/// boundary.
#[derive(Debug, thiserror::Error)]
pub enum OutputContractParseError {
    #[error("output declaration is invalid: {0}")]
    Declaration(#[from] serde_json::Error),
    #[error("output declaration contains an invalid JSON Schema: {0}")]
    Schema(String),
}

/// Parse the canonical output map once for parser, runtime, inspection, and
/// agent invocation consumers.
pub fn parse_output_contract(
    raw: &JsonObject,
) -> Result<DeclaredOutputs, OutputContractParseError> {
    let value = serde_json::to_value(JsonValue::Object(raw.clone()))?;
    let output = serde_json::from_value::<Output>(value)?.0;
    let schema = serde_json::to_value(output_value_schema(Some(&output)))?;
    jsonschema::draft202012::meta::validate(&schema)
        .map_err(|error| OutputContractParseError::Schema(error.to_string()))?;
    crate::schema_options()
        .build(&schema)
        .map_err(|error| OutputContractParseError::Schema(error.to_string()))?;
    Ok(output)
}

/// A deterministic output-contract violation at the native trust boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputValidationError {
    path: String,
    message: String,
    rule: Option<String>,
    /// Every other required field the value lacks, each as `path: message`.
    lacking: Vec<String>,
}

impl OutputValidationError {
    fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
            rule: None,
            lacking: Vec::new(),
        }
    }

    /// Every other required field the value lacks, beside the one this error
    /// names, each as `path: message`, so one correction can name them all.
    #[must_use]
    pub fn lacking(&self) -> &[String] {
        &self.lacking
    }

    /// The rule of the declared schema the value broke: the failed keyword's
    /// place in the schema, ending with the field's name when a required one
    /// is missing. It's the contract's own words, never the value's, so it
    /// can be recorded where the value can't. `None` when the contract
    /// itself couldn't be applied.
    #[must_use]
    pub fn rule(&self) -> Option<&str> {
        self.rule.as_deref()
    }
}

impl fmt::Display for OutputValidationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.path, self.message)
    }
}

impl std::error::Error for OutputValidationError {}

/// Build the exact JSON schema presented to an agent for its final result.
/// Runtime validation below is derived from the same declarations, keeping the
/// model hint and the enforced boundary on one semantic source.
#[must_use]
pub fn output_value_schema(output: Option<&DeclaredOutputs>) -> JsonValue {
    let Some(output) = output.filter(|fields| !fields.is_empty()) else {
        return object_schema();
    };

    let mut properties = JsonObject::new();
    let mut required = Vec::new();
    for (name, field) in output {
        properties.insert(name.clone(), output_field_schema(field));
        if field.is_required() {
            required.push(JsonValue::String(name.clone()));
        }
    }

    let mut schema = JsonObject::new();
    schema.insert("type".to_owned(), JsonValue::String("object".to_owned()));
    schema.insert("properties".to_owned(), JsonValue::Object(properties));
    schema.insert("additionalProperties".to_owned(), JsonValue::Bool(false));
    if !required.is_empty() {
        schema.insert("required".to_owned(), JsonValue::Array(required));
    }
    JsonValue::Object(schema)
}

/// Hash the enforced output contract using the deterministic boundary JSON
/// representation. This digest is suitable for signed receipt evidence.
pub fn output_contract_digest(
    output: Option<&DeclaredOutputs>,
) -> Result<String, serde_json::Error> {
    crate::canonical_digest(&output_value_schema(output)).map_err(Into::into)
}

/// Validate an agent's final result against its declared output contract.
/// Undeclared fields are rejected whenever a declaration is present; an absent
/// declaration still requires a JSON object but intentionally leaves it open.
pub fn validate_output_value(
    output: Option<&DeclaredOutputs>,
    value: &JsonValue,
) -> Result<(), OutputValidationError> {
    validate_output_schema_value(&output_value_schema(output), value)
}

/// Validate against the exact resolved output schema, retaining the same
/// diagnostics as a field-map contract. The schema remains authoritative.
pub fn validate_output_schema_value(
    schema: &JsonValue,
    value: &impl Serialize,
) -> Result<(), OutputValidationError> {
    use jsonschema::error::ValidationErrorKind;

    let schema = serde_json::to_value(schema).map_err(|error| {
        OutputValidationError::new(
            "$",
            format!("declared output schema could not be serialized: {error}"),
        )
    })?;
    let validator = crate::schema_options().build(&schema).map_err(|error| {
        OutputValidationError::new("$", format!("declared output schema is invalid: {error}"))
    })?;
    let instance = serde_json::to_value(value).map_err(|error| {
        OutputValidationError::new(
            "$",
            format!("output value could not be serialized: {error}"),
        )
    })?;
    let mut errors = validator.iter_errors(&instance);
    let Some(first) = errors.next() else {
        return Ok(());
    };
    // An unwrapped result violates both required and additionalProperties.
    // Name the missing root field before listing its misplaced inner fields.
    let error = if first.instance_path().is_empty()
        && matches!(
            first.kind(),
            ValidationErrorKind::AdditionalProperties { .. }
        ) {
        errors
            .find(|error| {
                error.instance_path().is_empty()
                    && matches!(error.kind(), ValidationErrorKind::Required { .. })
            })
            .unwrap_or(first)
    } else {
        first
    };
    let rule = match error.kind() {
        ValidationErrorKind::Required { property } => property.as_str().map_or_else(
            || error.schema_path().to_string(),
            |property| format!("{}/{property}", error.schema_path()),
        ),
        _ => error.schema_path().to_string(),
    };
    let message = match error.kind() {
        ValidationErrorKind::Required { .. } => {
            let mut message = error.masked().to_string();
            if let Some(condition) = matched_condition(&schema, &error) {
                message.push_str(&format!("; required when {condition}"));
            }
            message
        }
        _ => error.masked().to_string(),
    };
    let path = validation_error_path(&error);
    let named = error.masked().to_string();
    let lacking = validator
        .iter_errors(&instance)
        .filter(|other| matches!(other.kind(), ValidationErrorKind::Required { .. }))
        .map(|other| (validation_error_path(&other), other.masked().to_string()))
        .filter(|(other_path, other)| (other_path, other) != (&path, &named))
        .map(|(other_path, other)| format!("{other_path}: {other}"))
        .collect();
    Err(OutputValidationError {
        path,
        message: match described(&schema, error.schema_path().as_str()) {
            Some(description) => format!("{message}: {description}"),
            None => message,
        },
        rule: Some(rule),
        lacking,
    })
}

/// Explain a simple matched discriminator without echoing unrelated output
/// data or guessing at a compound condition. The rule path remains exact.
fn matched_condition(
    schema: &serde_json::Value,
    error: &jsonschema::ValidationError<'_>,
) -> Option<String> {
    let (parent, _) = error.schema_path().as_str().rsplit_once("/then/")?;
    let condition = schema.pointer(parent)?.get("if")?.as_object()?;
    if condition
        .keys()
        .any(|key| !matches!(key.as_str(), "properties" | "required" | "description"))
    {
        return None;
    }
    let properties = condition.get("properties")?.as_object()?;
    let actual = error.instance().as_object()?;
    let mut matched = Vec::new();
    for (name, rule) in properties {
        let expected = rule.get("const").or_else(|| {
            rule.get("enum")?
                .as_array()
                .filter(|values| values.len() == 1)?
                .first()
        })?;
        if actual.get(name) != Some(expected) {
            return None;
        }
        matched.push(format!("{name} is {expected}"));
    }
    (!matched.is_empty()).then(|| matched.join(" and "))
}

/// The description the contract gives the rule a value broke, when it gives
/// one: the schema node that holds the failing keyword. It says why in the
/// contract's own words, beside the validator's.
fn described(schema: &serde_json::Value, keyword_path: &str) -> Option<String> {
    let node = keyword_path.rsplit_once('/').map_or("", |(node, _)| node);
    schema
        .pointer(node)?
        .get("description")?
        .as_str()
        .map(str::to_owned)
}

fn object_schema() -> JsonValue {
    let mut schema = JsonObject::new();
    schema.insert("type".to_owned(), JsonValue::String("object".to_owned()));
    JsonValue::Object(schema)
}

fn output_field_schema(field: &OutputField) -> JsonValue {
    JsonValue::Object(field.schema.clone())
}

fn validation_error_path(error: &jsonschema::ValidationError<'_>) -> String {
    use jsonschema::error::ValidationErrorKind;

    let nested = error.instance_path().as_str();
    let base = if nested.is_empty() {
        "$".to_owned()
    } else {
        format!("$.{}", nested.trim_start_matches('/'))
    };
    match error.kind() {
        ValidationErrorKind::Required { property } => property
            .as_str()
            .map_or(base.clone(), |property| format!("{base}.{property}")),
        ValidationErrorKind::AdditionalProperties { unexpected } => unexpected
            .first()
            .map_or(base.clone(), |property| format!("{base}.{property}")),
        _ => base,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DeclaredOutputs, OutputField, output_contract_digest, output_value_schema,
        parse_output_contract, validate_output_value,
    };
    use crate::JsonObject;
    use crate::{JsonNumber, JsonValue};

    fn declared_output() -> DeclaredOutputs {
        [
            (
                "notify_plan".to_owned(),
                OutputField {
                    schema: crate::JsonObject::from([(
                        "type".to_owned(),
                        JsonValue::String("object".to_owned()),
                    )]),
                    optional: false,
                    packet: None,
                },
            ),
            (
                "status".to_owned(),
                OutputField {
                    schema: serde_json::from_value(serde_json::json!({
                        "type": "string",
                        "enum": ["ready", "blocked"]
                    }))
                    .unwrap_or_default(),
                    optional: true,
                    packet: None,
                },
            ),
        ]
        .into_iter()
        .collect()
    }

    #[test]
    fn a_missing_conditional_field_names_the_discriminator()
    -> Result<(), Box<dyn std::error::Error>> {
        let outputs = serde_json::from_value(serde_json::json!({"result": {
            "type":"object", "properties":{"decision":{"enum":["ready","held"]},"detail":{"type":"object"}},
            "required":["decision"],
            "allOf":[{"if":{"properties":{"decision":{"const":"ready"}},"required":["decision"]},"then":{"required":["detail"]}}]
        }}))?;
        let contract = parse_output_contract(&outputs)?;
        let bad = serde_json::from_value(serde_json::json!({"result":{"decision":"ready"}}))?;
        let Err(error) = validate_output_value(Some(&contract), &bad) else {
            return Err("ready needs detail".into());
        };
        assert_eq!(error.path, "$.result.detail");
        assert!(error.message.contains("\"detail\""), "{error}");
        assert!(error.message.contains("decision is \"ready\""), "{error}");
        let held = serde_json::from_value(serde_json::json!({"result":{"decision":"held"}}))?;
        assert!(validate_output_value(Some(&contract), &held).is_ok());
        Ok(())
    }

    #[test]
    fn output_schema_and_validator_share_strict_declared_fields()
    -> Result<(), Box<dyn std::error::Error>> {
        let output = declared_output();
        let valid = JsonValue::Object(
            [(
                "notify_plan".to_owned(),
                JsonValue::Object(JsonObject::new()),
            )]
            .into_iter()
            .collect(),
        );
        let extra = JsonValue::Object(
            [
                (
                    "notify_plan".to_owned(),
                    JsonValue::Object(JsonObject::new()),
                ),
                ("message".to_owned(), JsonValue::String("secret".to_owned())),
            ]
            .into_iter()
            .collect(),
        );

        assert!(validate_output_value(Some(&output), &valid).is_ok());
        let Err(error) = validate_output_value(Some(&output), &extra) else {
            return Err("extra field must fail".into());
        };
        assert!(error.to_string().starts_with("$.message: "));
        let unwrapped = JsonValue::Object(JsonObject::from([(
            "body".to_owned(),
            JsonValue::String("nested draft body".to_owned()),
        )]));
        let error = validate_output_value(Some(&output), &unwrapped)
            .err()
            .ok_or("an unwrapped result must fail")?
            .to_string();
        assert!(
            error.starts_with("$.notify_plan: ") && error.contains("required property"),
            "{error}"
        );
        assert!(
            serde_json::to_string(&output_value_schema(Some(&output)))?
                .contains("\"additionalProperties\":false")
        );
        Ok(())
    }

    #[test]
    fn output_validator_enforces_required_type_and_enum() -> Result<(), Box<dyn std::error::Error>>
    {
        let output = declared_output();
        let missing = JsonValue::Object(JsonObject::new());
        let wrong_enum = JsonValue::Object(
            [
                (
                    "notify_plan".to_owned(),
                    JsonValue::Object(JsonObject::new()),
                ),
                ("status".to_owned(), JsonValue::String("sent".to_owned())),
            ]
            .into_iter()
            .collect(),
        );
        let wrong_type = JsonValue::Object(
            [(
                "notify_plan".to_owned(),
                JsonValue::Number(JsonNumber::I64(1)),
            )]
            .into_iter()
            .collect(),
        );

        let Err(error) = validate_output_value(Some(&output), &missing) else {
            return Err("missing required field must fail".into());
        };
        assert!(error.to_string().starts_with("$.notify_plan: "));
        assert!(validate_output_value(Some(&output), &wrong_enum).is_err());
        assert!(validate_output_value(Some(&output), &wrong_type).is_err());
        let long_value = JsonValue::Object(JsonObject::from([(
            "notify_plan".to_owned(),
            JsonValue::String("rejected-payload".repeat(10_000)),
        )]));
        let error = validate_output_value(Some(&output), &long_value)
            .err()
            .ok_or("a string cannot become an object")?
            .to_string();
        assert!(error.contains("notify_plan") && error.contains("object"));
        assert!(!error.contains("rejected-payload") && error.len() < 500);
        Ok(())
    }

    /// An answer missing several fields is told every one it lacks, the
    /// first by its rule and the rest beside it, nested ones too.
    #[test]
    fn an_answer_missing_several_fields_is_told_each() -> Result<(), Box<dyn std::error::Error>> {
        let schema: JsonValue = serde_json::from_value(serde_json::json!({
            "type": "object",
            "required": ["content_draft"],
            "properties": {"content_draft": {
                "type": "object",
                "required": ["decision", "draft", "review_checklist"],
                "properties": {
                    "decision": {"type": "string"},
                    "draft": {"type": "object"},
                    "review_checklist": {"type": "array"},
                },
            }},
        }))?;
        let answer: JsonValue =
            serde_json::from_value(serde_json::json!({"content_draft": {"draft": {}}}))?;
        let error = crate::validate_output_schema_value(&schema, &answer)
            .err()
            .ok_or("an answer missing two fields must fail")?;
        assert!(error.to_string().starts_with("$.content_draft.decision: "));
        assert_eq!(
            error.lacking(),
            ["$.content_draft.review_checklist: \"review_checklist\" is a required property"]
        );
        Ok(())
    }

    #[test]
    fn output_contract_digest_is_stable() -> Result<(), serde_json::Error> {
        let output = declared_output();
        assert_eq!(
            output_contract_digest(Some(&output))?,
            output_contract_digest(Some(&output))?
        );
        Ok(())
    }

    /// The answer's schema lists its properties and its required names in
    /// the order the step wrote its outputs, which is the order a model
    /// writes its answer in.
    #[test]
    fn an_output_may_refer_to_a_schema_runx_publishes() -> Result<(), Box<dyn std::error::Error>> {
        // A nested value that is a published schema names it by its `$id`,
        // and runx checks it against that schema, from runx itself.
        let raw: JsonObject = serde_json::from_str(
            r#"{"current":{"type":"object","additionalProperties":false,"properties":{"artifact":{"$ref":"https://schemas.runx.ai/runx/artifact/v1.json"}}}}"#,
        )?;
        let output = parse_output_contract(&raw)?;
        let artifact = serde_json::json!({
            "schema": "runx.artifact.v1",
            "ref": "artifact:report",
            "digest": format!("sha256:{}", "0".repeat(64)),
            "size_bytes": 3,
            "media_type": "text/plain",
            "labels": {"sharing": "local_only"},
        });
        let held =
            JsonValue::from_serialize(&serde_json::json!({"current": {"artifact": artifact}}))?;
        assert!(validate_output_value(Some(&output), &held).is_ok());
        let unlabelled = JsonValue::from_serialize(&serde_json::json!({
            "current": {"artifact": {"schema": "runx.artifact.v1", "ref": "artifact:report"}},
        }))?;
        assert!(validate_output_value(Some(&output), &unlabelled).is_err());
        Ok(())
    }

    #[test]
    fn the_answers_schema_keeps_the_order_its_outputs_were_written_in()
    -> Result<(), Box<dyn std::error::Error>> {
        let raw: JsonObject = serde_json::from_str(
            r#"{"reason":{"type":"string"},"decision":{"type":"string","enum":["ready","hold"]},"asks":{"type":"array","optional":true}}"#,
        )?;
        let output = parse_output_contract(&raw)?;
        assert_eq!(
            serde_json::to_string(&output_value_schema(Some(&output)))?,
            r#"{"type":"object","properties":{"reason":{"type":"string"},"decision":{"type":"string","enum":["ready","hold"]},"asks":{"type":"array"}},"additionalProperties":false,"required":["reason","decision"]}"#
        );
        Ok(())
    }

    #[test]
    fn output_schema_and_validator_preserve_nested_contracts()
    -> Result<(), Box<dyn std::error::Error>> {
        let output = DeclaredOutputs::from([(
            "result".to_owned(),
            OutputField {
                schema: serde_json::from_value(serde_json::json!({
                    "type": "object",
                    "required": ["decision"],
                    "properties": {
                        "decision": { "type": "string", "enum": ["ready", "blocked"] }
                    },
                    "additionalProperties": false
                }))?,
                optional: false,
                packet: None,
            },
        )]);
        let valid = serde_json::from_value(serde_json::json!({
            "result": { "decision": "ready" }
        }))?;
        let invalid = serde_json::from_value(serde_json::json!({
            "result": { "decision": "unknown" }
        }))?;

        assert!(validate_output_value(Some(&output), &valid).is_ok());
        let Err(error) = validate_output_value(Some(&output), &invalid) else {
            return Err("nested enum must be enforced".into());
        };
        assert!(error.to_string().starts_with("$.result/decision: "));
        let schema = serde_json::to_value(output_value_schema(Some(&output)))?;
        assert_eq!(
            schema["properties"]["result"]["required"][0],
            serde_json::Value::String("decision".to_owned())
        );
        Ok(())
    }

    #[test]
    fn output_contract_parser_rejects_invalid_nested_schema()
    -> Result<(), Box<dyn std::error::Error>> {
        let raw = serde_json::from_value(serde_json::json!({
            "result": {
                "type": "object",
                "required": "decision"
            }
        }))?;

        let Err(error) = parse_output_contract(&raw) else {
            return Err("invalid schema must fail at load".into());
        };
        assert!(error.to_string().contains("invalid JSON Schema"));
        Ok(())
    }
}
