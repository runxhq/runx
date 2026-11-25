use std::collections::{BTreeMap, BTreeSet};

use runx_contracts::views::SkillLaunch;
use runx_contracts::{JsonObject, JsonValue};

use crate::ValidationError;
use crate::workflow::validate_workflow_document;

use super::{FIELDS, SkillMethodDefinition, validate_input_fields};

const METHOD_FIELDS: &[&str] = &[
    "description",
    "part",
    "launches",
    "inputs",
    "input_constraints",
    "prerequisites",
    "outputs",
    "examples",
    "steps",
    "result_from",
    "effects",
    "reach",
    "offer",
    "answers",
];

/// The JSON Schema keys a method's `input_constraints` may use: those that
/// relate fields to each other. `properties` and `required` stay on the
/// fields themselves.
const INPUT_CONSTRAINT_KEYS: &[&str] = &[
    "allOf",
    "anyOf",
    "oneOf",
    "not",
    "if",
    "then",
    "else",
    "dependentRequired",
    "dependentSchemas",
];

/// The workflow keys a method carries for its steps.
const WORKFLOW_FIELDS: &[&str] = &["result_from", "outputs", "effects", "reach", "steps"];

fn launches(name: &str, method: &JsonObject) -> Result<Option<Vec<SkillLaunch>>, ValidationError> {
    let invalid = |reason: &str| FIELDS.validation_error(format!("methods.{name}: {reason}"));
    let part = match method.get("part") {
        None => false,
        Some(JsonValue::Bool(value)) => *value,
        Some(_) => return Err(invalid("part must be a boolean")),
    };
    match (part, method.get("launches")) {
        (true, None) => Ok(Some(Vec::new())),
        (true, Some(_)) => Err(invalid("a part cannot declare launches")),
        (false, None) => Ok(None),
        (false, Some(raw)) => {
            let value = serde_json::to_value(raw)
                .map_err(|_| invalid("launches must be a list of entry points"))?;
            let values: Vec<SkillLaunch> = serde_json::from_value(value)
                .map_err(|_| invalid("launches must list run, loop or loop_action"))?;
            if values.is_empty()
                || values
                    .iter()
                    .enumerate()
                    .any(|(i, value)| values[..i].contains(value))
            {
                return Err(invalid("launches must list distinct entry points"));
            }
            Ok(Some(values))
        }
    }
}

/// Validate one method. `inputs` are its inputs as written, each shared input
/// it names already taken from `shared_inputs`.
pub(crate) fn validate_method_definition(
    skill: &str,
    name: &str,
    method: JsonObject,
    inputs: &JsonObject,
) -> Result<SkillMethodDefinition, ValidationError> {
    FIELDS.reject_unknown_fields(&method, &format!("methods.{name}"), METHOD_FIELDS)?;
    let inputs = validate_input_fields(inputs, &format!("methods.{name}.inputs"))?;
    let input_constraints =
        validate_input_constraints(name, method.get("input_constraints"), &inputs)?;
    let examples = parse_method_examples(name, method.get("examples"))?;
    validate_input_examples(
        &format!("methods.{name}.examples"),
        &examples,
        &inputs,
        &input_constraints,
    )?;
    let workflow = bound_schemas_required(name, method_workflow(skill, name, &method)?, &inputs)?;
    let prerequisites = method
        .get("prerequisites")
        .map(|raw| {
            raw.clone()
                .deserialize_into::<Vec<runx_contracts::MethodPrerequisite>>()
                .map_err(|error| {
                    FIELDS.validation_error(format!("methods.{name}.prerequisites: {error}"))
                })
        })
        .transpose()?
        .unwrap_or_default();
    let mut prerequisite_inputs = BTreeSet::new();
    for prerequisite in &prerequisites {
        let input = match prerequisite {
            runx_contracts::MethodPrerequisite::WorkspaceFile { input, .. }
            | runx_contracts::MethodPrerequisite::SkillRecord { input, .. } => input,
            runx_contracts::MethodPrerequisite::LoopAction { .. } => continue,
        };
        if !prerequisite_inputs.insert(input.as_str())
            || inputs.get(input.as_str()).is_none_or(|input| {
                input.input_type != "string" || (!input.required && input.default.is_none())
            })
        {
            return Err(FIELDS.validation_error(format!("methods.{name}.prerequisites need distinct required or defaulted string inputs, got {input}")));
        }
    }
    Ok(SkillMethodDefinition {
        prerequisites,
        name: name.to_owned(),
        launches: launches(name, &method)?,
        description: FIELDS
            .optional_non_empty_string(
                method.get("description"),
                &format!("methods.{name}.description"),
            )?
            .map(|description| description.trim().to_owned()),
        offer: method
            .get("offer")
            .map(|offer| validate_offer(name, offer, &inputs))
            .transpose()?,
        answers: method
            .get("answers")
            .map(|answers| validate_answers(name, answers))
            .transpose()?,
        inputs,
        input_constraints,
        examples,
        workflow,
        raw: method,
    })
}

/// The method's steps as the workflow the engine runs, named for its skill so
/// receipts carry the skill's identity. A method is always its steps, and
/// `result_from` defaults to the last step.
fn method_workflow(
    skill: &str,
    name: &str,
    method: &JsonObject,
) -> Result<crate::Workflow, ValidationError> {
    if !method.contains_key("steps") {
        return Err(FIELDS.validation_error(format!(
            "methods.{name} has no steps; a method is always its steps, and one agent turn is one agent step."
        )));
    }
    let mut document = method
        .iter()
        .filter(|(key, _)| WORKFLOW_FIELDS.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect::<JsonObject>();
    document.insert("name".to_owned(), JsonValue::String(skill.to_owned()));
    if !document.contains_key("result_from")
        && let Some(last) = document
            .get("steps")
            .and_then(JsonValue::as_array)
            .and_then(|steps| steps.last())
            .and_then(JsonValue::as_object)
            .and_then(|step| step.get("id"))
            .cloned()
    {
        document.insert("result_from".to_owned(), JsonValue::Array(vec![last]));
    }
    validate_workflow_document(&document)
        .map_err(|error| FIELDS.validation_error(format!("methods.{name}: {error}")))
}

/// A method whose step takes an output schema from one of its inputs
/// requires that input or gives it a default, so a run can't start without
/// the schema its step checks an answer against
/// (contracts/authoring-additions.md §2).
fn bound_schemas_required(
    method: &str,
    workflow: crate::Workflow,
    inputs: &BTreeMap<String, super::SkillInput>,
) -> Result<crate::Workflow, ValidationError> {
    for step in &workflow.steps {
        for binding in &step.output_bindings {
            let crate::workflow::Source::Input { path } = &binding.source else {
                continue;
            };
            let Some(input) = path.first() else {
                continue;
            };
            let required = inputs
                .get(input)
                .is_some_and(|declared| declared.required || declared.default.is_some());
            if !required {
                return Err(FIELDS.validation_error(format!(
                    "methods.{method}.steps.{}.outputs takes its schema from $input.{input}, so the method must require {input} or give it a default.",
                    step.id
                )));
            }
        }
    }
    Ok(workflow)
}

/// A method's cross-field constraints: a JSON Schema object of only
/// [`INPUT_CONSTRAINT_KEYS`], naming only inputs the method declares.
fn validate_input_constraints(
    method: &str,
    value: Option<&JsonValue>,
    inputs: &BTreeMap<String, super::SkillInput>,
) -> Result<JsonObject, ValidationError> {
    let Some(value) = value else {
        return Ok(JsonObject::new());
    };
    let field = format!("methods.{method}.input_constraints");
    let constraints = FIELDS.required_object(Some(value), &field)?.clone();
    if constraints.is_empty() {
        return Err(FIELDS.validation_error(format!("{field} lists nothing.")));
    }
    if let Some(key) = constraints
        .keys()
        .find(|key| !INPUT_CONSTRAINT_KEYS.contains(&key.as_str()))
    {
        return Err(FIELDS.validation_error(match key.as_str() {
            "properties" | "required" => format!(
                "{field}.{key} belongs on the inputs themselves; constraints relate fields to each other."
            ),
            _ => format!(
                "{field}.{key} is not a constraint across inputs; use {}.",
                INPUT_CONSTRAINT_KEYS.join(", ")
            ),
        }));
    }
    let mut named = BTreeSet::new();
    named_inputs(&JsonValue::Object(constraints.clone()), &mut named);
    if let Some(name) = named
        .iter()
        .find(|name| !inputs.contains_key(name.as_str()))
    {
        return Err(FIELDS.validation_error(format!(
            "{field} names input {name}, which method {method} does not declare."
        )));
    }
    let schema = serde_json::to_value(super::constrained_input_schema(inputs, &constraints))
        .map_err(|error| FIELDS.validation_error(format!("{field} is invalid: {error}")))?;
    jsonschema::draft202012::meta::validate(&schema).map_err(|error| {
        FIELDS.validation_error(format!("{field} is not valid JSON Schema: {error}"))
    })?;
    Ok(constraints)
}

/// Every input a constraint schema names: in `required`, `properties`,
/// `dependentRequired` and `dependentSchemas` at the input object's own
/// level, through its combinators. A field's own value schema is not
/// entered, since names there are its own.
fn named_inputs(schema: &JsonValue, named: &mut BTreeSet<String>) {
    let JsonValue::Object(schema) = schema else {
        return;
    };
    let strings = |value: &JsonValue| -> Vec<String> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(JsonValue::as_str)
            .map(str::to_owned)
            .collect()
    };
    if let Some(required) = schema.get("required") {
        named.extend(strings(required));
    }
    if let Some(JsonValue::Object(properties)) = schema.get("properties") {
        named.extend(properties.keys().cloned());
    }
    if let Some(JsonValue::Object(dependent)) = schema.get("dependentRequired") {
        for (name, requires) in dependent {
            named.insert(name.clone());
            named.extend(strings(requires));
        }
    }
    if let Some(JsonValue::Object(dependent)) = schema.get("dependentSchemas") {
        for (name, nested) in dependent {
            named.insert(name.clone());
            named_inputs(nested, named);
        }
    }
    for key in ["allOf", "anyOf", "oneOf"] {
        for nested in schema
            .get(key)
            .and_then(JsonValue::as_array)
            .into_iter()
            .flatten()
        {
            named_inputs(nested, named);
        }
    }
    for key in ["not", "if", "then", "else"] {
        if let Some(nested) = schema.get(key) {
            named_inputs(nested, named);
        }
    }
}

/// `answers` names what the method answers: only `messages`, the person's
/// messages to the loop that calls it.
fn validate_answers(method: &str, value: &JsonValue) -> Result<super::Answers, ValidationError> {
    match value.as_str() {
        Some("messages") => Ok(super::Answers::Messages),
        _ => Err(FIELDS.validation_error(format!(
            "methods.{method}.answers must be messages: the person's messages to the loop that calls it."
        ))),
    }
}

/// What a paid method charges. A price reads only inputs the method requires:
/// each `by_input` input an `enum`, with a case for every combination of
/// their values, and the input a `by_size` price's pointer starts at a value
/// holding the stored artifact's reference. Whose lease a buyer must hold is checked against
/// the package's connectors once they're known.
fn validate_offer(
    method: &str,
    value: &JsonValue,
    inputs: &BTreeMap<String, super::SkillInput>,
) -> Result<runx_contracts::PaidSkillOfferTerms, ValidationError> {
    let field = format!("methods.{method}.offer");
    let terms = serde_json::to_value(value)
        .and_then(serde_json::from_value::<runx_contracts::PaidSkillOfferTerms>)
        .map_err(|error| FIELDS.validation_error(format!("{field} is invalid: {error}")))?;
    for name in terms.price.priced_inputs() {
        if !inputs.get(name).is_some_and(|input| input.required) {
            return Err(FIELDS.validation_error(format!(
                "{field}.price reads input {name}, which method {method} does not require."
            )));
        }
    }
    match &terms.price {
        runx_contracts::PaidSkillPrice::Fixed { .. } => {}
        runx_contracts::PaidSkillPrice::BySize { .. } => {
            for input in terms.price.priced_inputs() {
                if !matches!(inputs[input].input_type.as_str(), "json" | "object") {
                    return Err(FIELDS.validation_error(format!(
                        "{field}.price prices input {input} by the bytes of the stored artifact it references, so method {method} declares it an object or leaves its type open."
                    )));
                }
            }
        }
        runx_contracts::PaidSkillPrice::ByInput { cases } => {
            let mut combinations = 1_usize;
            for name in terms.price.priced_inputs() {
                let choices = enum_choices(&inputs[name]).ok_or_else(|| {
                    FIELDS.validation_error(format!(
                        "{field}.price reads input {name}, so method {method} declares its enum."
                    ))
                })?;
                combinations = combinations.saturating_mul(choices.len());
                if let Some(case) = cases
                    .iter()
                    .find(|case| !choices.contains(&case.inputs[name].as_value()))
                {
                    return Err(FIELDS.validation_error(format!(
                        "{field}.price has a case for {name} = {}, which is not one of its enum values.",
                        runx_contracts::canonical_json::canonical_stable_json(
                            case.inputs[name].as_value()
                        )
                        .unwrap_or_default()
                    )));
                }
            }
            // Cases are unique and each value is a declared one, so a case per
            // combination is an exact cover.
            if cases.len() != combinations {
                return Err(FIELDS.validation_error(format!(
                    "{field}.price prices {} of the {combinations} combinations of its inputs' values; it prices each once.",
                    cases.len()
                )));
            }
        }
    }
    if let Some(lease) = &terms.requires_lease {
        for input in lease.target.argument_inputs() {
            if !inputs.get(input).is_some_and(|input| input.required) {
                return Err(FIELDS.validation_error(format!(
                    "{field}.requires_lease reads input {input}, which method {method} does not require."
                )));
            }
        }
    }
    Ok(terms)
}

/// The distinct values an input's schema enumerates, if it enumerates any.
fn enum_choices(input: &super::SkillInput) -> Option<Vec<&JsonValue>> {
    let JsonValue::Array(values) = input.schema.as_ref()?.get("enum")? else {
        return None;
    };
    let mut choices = Vec::<&JsonValue>::new();
    for value in values {
        if !choices.contains(&value) {
            choices.push(value);
        }
    }
    (!choices.is_empty()).then_some(choices)
}

fn parse_method_examples(
    name: &str,
    value: Option<&JsonValue>,
) -> Result<Vec<JsonObject>, ValidationError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let field = format!("methods.{name}.examples");
    let values = FIELDS.required_plain_array(Some(value), &field)?;
    values
        .iter()
        .enumerate()
        .map(|(index, value)| {
            FIELDS
                .required_object(Some(value), &format!("{field}[{index}]"))
                .cloned()
        })
        .collect::<Result<Vec<_>, _>>()
}

/// Validate already-parsed, copy-valid examples against the canonical input
/// contract. Runtime packet hydration calls this same function after replacing
/// packet references with the schemas their packets own.
pub fn validate_input_examples(
    field: &str,
    examples: &[JsonObject],
    inputs: &BTreeMap<String, super::SkillInput>,
    constraints: &JsonObject,
) -> Result<(), ValidationError> {
    let schema = serde_json::to_value(super::constrained_input_schema(inputs, constraints))
        .map_err(|error| {
            FIELDS.validation_error(format!("{field} schema could not be serialized: {error}"))
        })?;
    let validator = jsonschema::draft202012::options()
        .build(&schema)
        .map_err(|error| FIELDS.validation_error(format!("{field} schema is invalid: {error}")))?;
    for (index, example) in examples.iter().enumerate() {
        let instance = serde_json::to_value(example).map_err(|error| {
            FIELDS.validation_error(format!("{field}[{index}] could not be serialized: {error}"))
        })?;
        if let Some(error) = validator.iter_errors(&instance).next() {
            return Err(FIELDS.validation_error(format!(
                "{field}[{index}]{} does not match the method's input contract: {error}",
                error.instance_path()
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use runx_contracts::{Effects, JsonObject, Reach};

    use super::validate_method_definition;

    fn method(value: serde_json::Value) -> Result<JsonObject, String> {
        serde_json::from_value(value).map_err(|error| error.to_string())
    }

    #[test]
    fn a_methods_effects_and_reach_are_its_runs_narrowing() -> Result<(), String> {
        let definition = validate_method_definition(
            "demo",
            "read",
            method(serde_json::json!({
                "effects": "none",
                "reach": "workspace",
                "steps": [{"id": "digest", "tool": "data.digest", "inputs": {"value": 1}}],
            }))?,
            &JsonObject::new(),
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(definition.workflow.effects, Some(Effects::None));
        assert_eq!(definition.workflow.reach, Some(Reach::Workspace));

        let refused = validate_method_definition(
            "demo",
            "read",
            method(serde_json::json!({
                "effects": "free",
                "steps": [{"id": "digest", "tool": "data.digest"}],
            }))?,
            &JsonObject::new(),
        )
        .err()
        .map(|error| error.to_string())
        .ok_or("effects: free is not a value")?;
        assert!(
            refused.contains("effects must be one of none, ask and allow."),
            "{refused}"
        );
        Ok(())
    }

    #[test]
    fn a_method_answers_only_the_persons_messages() -> Result<(), String> {
        let steps =
            serde_json::json!([{"id": "digest", "tool": "data.digest", "inputs": {"value": 1}}]);
        let answers = |value: serde_json::Value| {
            method(serde_json::json!({"answers": value, "steps": steps})).and_then(|method| {
                validate_method_definition("demo", "converse", method, &JsonObject::new())
                    .map_err(|error| error.to_string())
            })
        };
        assert_eq!(
            answers(serde_json::json!("messages"))?.answers,
            Some(super::super::Answers::Messages)
        );
        let refused = answers(serde_json::json!("feeds"))
            .err()
            .ok_or("answers: feeds is not a value")?;
        assert!(
            refused.contains("methods.converse.answers must be messages"),
            "{refused}"
        );
        Ok(())
    }
}
