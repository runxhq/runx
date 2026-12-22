use std::fmt;

use runx_contracts::JsonNumber;
use runx_contracts::{JsonObject, JsonValue};
use runx_parser::SkillInput;

/// Apply manifest defaults without overwriting a value the caller supplied.
pub(crate) fn apply_defaults(declared: &runx_contracts::DeclaredInputs, inputs: &mut JsonObject) {
    for (name, input) in declared {
        if !inputs.contains_key(name)
            && let Some(default) = &input.default
        {
            inputs.insert(name.clone(), default.clone());
        }
    }
}

/// Return required manifest inputs that aren't given ([`given`]).
pub(crate) fn missing_required(
    declared: &runx_contracts::DeclaredInputs,
    inputs: &JsonObject,
) -> Vec<String> {
    declared
        .iter()
        .filter(|(name, input)| {
            input.required && input.default.is_none() && given(input, inputs.get(*name)).is_none()
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// What `input` is given by `supplied`. A null the input accepts, by its
/// type and schema, is its value. One it doesn't accept gives it nothing: it
/// is how a step with nothing to forward says so, as an absent field is, and
/// a required input given it is missing.
fn given<'a>(input: &SkillInput, supplied: Option<&'a JsonValue>) -> Option<&'a JsonValue> {
    supplied.filter(|value| !matches!(value, JsonValue::Null) || accepts_null(input))
}

/// Whether `input`'s type and schema accept a null.
fn accepts_null(input: &SkillInput) -> bool {
    input.accepts_value(&JsonValue::Null)
        && (input.schema.is_none()
            || validate_schema_value("input", "value", input, &JsonValue::Null).is_ok())
}

/// Build the one invocation map a declared local tool receives.
///
/// Runtime-resolved values have precedence over static values. Undeclared
/// values are not ambient tool input. Defaults, required fields, artifact
/// projection, and declared JSON types are enforced before any process starts.
pub(crate) fn materialize_tool_inputs(
    declared: &runx_contracts::DeclaredInputs,
    static_inputs: &JsonObject,
    resolved_inputs: &JsonObject,
) -> Result<JsonObject, InputContractError> {
    materialize_declared_inputs(
        declared,
        |name| {
            resolved_inputs
                .get(name)
                .or_else(|| static_inputs.get(name))
        },
        "tool",
        MissingRequired::Reject,
    )
}

/// Materialize the declared boundary of a nested method from the parent
/// workflow's ambient parameter map. Parent-only parameters are not child input;
/// explicitly mapped values still receive the child's complete validation.
pub(crate) fn materialize_nested_method_inputs(
    declared: &runx_contracts::DeclaredInputs,
    constraints: &JsonObject,
    supplied: &JsonObject,
) -> Result<JsonObject, InputContractError> {
    let inputs = materialize_declared_inputs(
        declared,
        |name| supplied.get(name),
        "method",
        MissingRequired::Reject,
    )?;
    admit_constraints(declared, constraints, &inputs)?;
    Ok(inputs)
}

/// Validate and normalize all values already supplied by a caller while
/// preserving absent required inputs for the existing resolution flow.
pub(crate) fn materialize_present_method_inputs(
    declared: &runx_contracts::DeclaredInputs,
    supplied: &JsonObject,
) -> Result<JsonObject, InputContractError> {
    reject_unknown_inputs(declared, supplied, "method")?;
    materialize_declared_inputs(
        declared,
        |name| supplied.get(name),
        "method",
        MissingRequired::Preserve,
    )
}

/// Admit a complete top-level method invocation.
///
/// Unlike the preparation front, which preserves absent required values long
/// enough to return a blocked context and refusal receipt, execution and
/// test replay must receive every required value and must reject ambient,
/// undeclared inputs.
pub(crate) fn materialize_complete_method_inputs(
    declared: &runx_contracts::DeclaredInputs,
    constraints: &JsonObject,
    supplied: &JsonObject,
) -> Result<JsonObject, InputContractError> {
    reject_unknown_inputs(declared, supplied, "method")?;
    let inputs = materialize_declared_inputs(
        declared,
        |name| supplied.get(name),
        "method",
        MissingRequired::Reject,
    )?;
    admit_constraints(declared, constraints, &inputs)?;
    Ok(inputs)
}

/// Check a method's whole input object against its constraints across
/// fields (`input_constraints`), once each field has passed its own check,
/// so a call that breaks them is refused before anything runs.
fn admit_constraints(
    declared: &runx_contracts::DeclaredInputs,
    constraints: &JsonObject,
    inputs: &JsonObject,
) -> Result<(), InputContractError> {
    if constraints.is_empty() {
        return Ok(());
    }
    let accepted = JsonValue::Object(runx_parser::constrained_input_schema(declared, constraints));
    let refusal = |path: String, message: String| {
        InputContractError::new(
            "method",
            "input_constraints",
            path,
            message,
            accepted.clone(),
        )
    };
    let schema = serde_json::to_value(JsonValue::Object(constraints.clone())).map_err(|error| {
        refusal(
            "/".to_owned(),
            format!("the input constraints could not be serialized: {error}"),
        )
    })?;
    let validator = runx_contracts::schema_options()
        .should_validate_formats(true)
        .build(&schema)
        .map_err(|error| {
            refusal(
                "/".to_owned(),
                format!("the input constraints are invalid: {error}"),
            )
        })?;
    let instance = serde_json::to_value(inputs).map_err(|error| {
        refusal(
            "/".to_owned(),
            format!("the inputs could not be serialized: {error}"),
        )
    })?;
    let Some(error) = validator.iter_errors(&instance).next() else {
        return Ok(());
    };
    let path = input_error_path(&error);
    Err(refusal(
        if path.is_empty() {
            "/".to_owned()
        } else {
            path
        },
        format!("{}", error.masked()),
    ))
}

fn input_error_path(error: &jsonschema::ValidationError<'_>) -> String {
    let mut path = error.instance_path().to_string();
    if let jsonschema::error::ValidationErrorKind::Required { property } = error.kind()
        && let Some(property) = property.as_str()
    {
        path.push('/');
        path.push_str(&property.replace('~', "~0").replace('/', "~1"));
    }
    path
}

/// Check one value an `declared_by` input takes, as admitting the whole invocation
/// would check it.
pub(crate) fn admit_input_value(
    declared_by: &'static str,
    name: &str,
    input: &SkillInput,
    value: &JsonValue,
) -> Result<(), InputContractError> {
    admitted_value(
        declared_by,
        name,
        input,
        Some(value),
        MissingRequired::Reject,
    )
    .map(|_| ())
}

fn materialize_declared_inputs<'a>(
    declared: &runx_contracts::DeclaredInputs,
    supplied: impl Fn(&str) -> Option<&'a JsonValue>,
    declared_by: &'static str,
    missing_required: MissingRequired,
) -> Result<JsonObject, InputContractError> {
    declared
        .iter()
        .filter_map(|(name, input)| {
            admitted_value(declared_by, name, input, supplied(name), missing_required)
                .map(|value| value.map(|value| (name.clone(), value.clone())))
                .transpose()
        })
        .collect()
}

/// An explicit call has arguments, not an ambient parameter map. Reject an
/// unknown name before projection could discard a misspelled constraint.
pub(crate) fn reject_unknown_inputs(
    declared: &runx_contracts::DeclaredInputs,
    supplied: &JsonObject,
    declared_by: &'static str,
) -> Result<(), InputContractError> {
    if let Some(name) = supplied.keys().find(|name| !declared.contains_key(*name)) {
        let takes = match declared
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .as_slice()
        {
            [] => "it takes none".to_owned(),
            [one] => format!("its one input is {one}"),
            [rest @ .., last] => format!("its inputs are {} and {last}", rest.join(", ")),
        };
        return Err(InputContractError::new(
            declared_by,
            name,
            format!("/{name}"),
            format!("{declared_by} input '{name}' is not declared: {takes}"),
            JsonValue::Object(runx_contracts::input_contract_schema(declared)),
        ));
    }
    Ok(())
}

fn admitted_value<'a>(
    declared_by: &'static str,
    name: &str,
    input: &'a SkillInput,
    supplied: Option<&'a JsonValue>,
    missing_required: MissingRequired,
) -> Result<Option<&'a JsonValue>, InputContractError> {
    let value = given(input, supplied).or(input.default.as_ref());
    let Some(value) = value else {
        return if input.required && missing_required == MissingRequired::Reject {
            Err(input_error(
                declared_by,
                name,
                format!("{declared_by} input '{name}' is required"),
                input,
            ))
        } else {
            Ok(None)
        };
    };
    if !input.accepts_value(value) {
        return Err(input_error(
            declared_by,
            name,
            format!(
                "{declared_by} input '{name}' must be {}, received {}",
                input.input_type,
                json_type(value),
            ),
            input,
        ));
    }
    if input.schema.is_some() {
        validate_schema_value(declared_by, name, input, value)?;
    }
    Ok(Some(value))
}

fn validate_schema_value(
    declared_by: &'static str,
    name: &str,
    input: &SkillInput,
    value: &JsonValue,
) -> Result<(), InputContractError> {
    let accepted_schema = JsonValue::Object(input.effective_schema());
    let schema = serde_json::to_value(&accepted_schema).map_err(|error| {
        input_error(
            declared_by,
            name,
            format!("declared input schema could not be serialized: {error}"),
            input,
        )
    })?;
    let validator = runx_contracts::schema_options()
        .should_validate_formats(true)
        .build(&schema)
        .map_err(|error| {
            input_error(
                declared_by,
                name,
                format!("declared input schema is invalid: {error}"),
                input,
            )
        })?;
    let instance = serde_json::to_value(value).map_err(|error| {
        input_error(
            declared_by,
            name,
            format!("input value could not be serialized: {error}"),
            input,
        )
    })?;
    let Some(error) = validator.iter_errors(&instance).next() else {
        return Ok(());
    };
    let nested = input_error_path(&error);
    let path = if nested.is_empty() {
        format!("/{name}")
    } else {
        format!("/{name}{nested}")
    };
    let schema_path = error.schema_path().as_str();
    let message = if schema_path.is_empty() {
        "value does not satisfy the declared schema".to_owned()
    } else {
        format!("value does not satisfy the declared schema at '{schema_path}'")
    };
    Err(InputContractError::new(
        declared_by,
        name,
        path,
        message,
        accepted_schema,
    ))
}

fn input_error(
    declared_by: &'static str,
    name: &str,
    message: impl Into<String>,
    input: &SkillInput,
) -> InputContractError {
    InputContractError::new(
        declared_by,
        name,
        format!("/{name}"),
        message,
        JsonValue::Object(input.effective_schema()),
    )
}

/// An input declared `artifact` arrives in the canonical artifact envelope
/// a step emits, `{schema?, data}`; its value is the envelope's data.
fn json_type(value: &JsonValue) -> &'static str {
    match value {
        JsonValue::Null => "null",
        JsonValue::Bool(_) => "boolean",
        JsonValue::Number(JsonNumber::I64(_) | JsonNumber::U64(_)) => "integer",
        JsonValue::Number(JsonNumber::F64(_)) => "number",
        JsonValue::String(_) => "string",
        JsonValue::Array(_) => "array",
        JsonValue::Object(_) => "object",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MissingRequired {
    Reject,
    Preserve,
}

/// Whether `method` of the skill package at `skill_path` takes `inputs`
/// whole: every required input given, none it doesn't declare, each of its
/// own type. When it doesn't, why, in the method's own words. A host checks a
/// run's inputs this way before it commits to starting one.
///
/// # Errors
///
/// Returns why the package didn't load, it has no such method, or the inputs
/// aren't what the method takes.
pub fn check_method_inputs(
    skill_path: &std::path::Path,
    method: &str,
    inputs: &JsonObject,
) -> Result<(), String> {
    let definition = read_method(skill_path, method)?;
    materialize_method_inputs(&definition, inputs.clone()).map(|_| ())
}

/// Apply the admitted method's defaults and validate its complete inputs.
///
/// # Errors
///
/// Returns the contract failure if these inputs cannot start this method.
pub fn materialize_method_inputs(
    definition: &runx_parser::SkillMethodDefinition,
    mut inputs: JsonObject,
) -> Result<JsonObject, String> {
    apply_defaults(&definition.inputs, &mut inputs);
    materialize_complete_method_inputs(&definition.inputs, &definition.input_constraints, &inputs)
        .map_err(|error| error.into_runtime_error().to_string())
}

/// Prepare the inputs of a new skill run or loop from the workspace profile.
/// Only omitted fields explicitly named by the method are filled. The saved
/// configuration carries the resulting values independently of later changes
/// to Settings.
pub fn setup_method_inputs(
    skill_path: &std::path::Path,
    method: &str,
    inputs: &JsonObject,
    workspace: Option<&crate::paths::RunxPaths>,
) -> Result<JsonObject, crate::RuntimeError> {
    let error = |why| crate::RuntimeError::failed("setup inputs".to_owned(), why);
    let definition = read_method(skill_path, method).map_err(error)?;
    setup_declared_inputs(&definition, inputs, workspace)
}

/// Apply workspace defaults and validate inputs using a verified declaration.
///
/// # Errors
/// Returns the invalid input or workspace settings that prevent setup.
pub fn setup_declared_inputs(
    definition: &runx_parser::SkillMethodDefinition,
    inputs: &JsonObject,
    workspace: Option<&crate::paths::RunxPaths>,
) -> Result<JsonObject, crate::RuntimeError> {
    let error = |why| crate::RuntimeError::failed("setup inputs".to_owned(), why);
    let mut inputs = inputs.clone();
    if let Some(paths) = workspace {
        let schema = definition.input_schema();
        if has_profile_inputs(&schema)
            && let Some(id) =
                crate::workspace_ids::known_id(paths).map_err(|why| error(why.to_string()))?
            && let Some(profile) = crate::load_runx_config_file(&paths.config_file())
                .map_err(|why| error(why.to_string()))?
                .workspace_profiles
                .get(&id)
        {
            let profile =
                JsonValue::from_serialize(profile).map_err(|why| error(why.to_string()))?;
            apply_profile_inputs(&schema, &profile, &mut inputs);
        }
    }
    materialize_complete_method_inputs(&definition.inputs, &definition.input_constraints, &inputs)
        .map_err(InputContractError::into_runtime_error)?;
    Ok(inputs)
}

fn properties_of(schema: &JsonObject) -> impl Iterator<Item = (&String, &JsonObject)> {
    schema
        .get("properties")
        .and_then(JsonValue::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(name, field)| field.as_object().map(|field| (name, field)))
}

fn has_profile_inputs(schema: &JsonObject) -> bool {
    properties_of(schema)
        .any(|(_, field)| field.contains_key("x-runx-profile") || has_profile_inputs(field))
}

fn apply_profile_inputs(schema: &JsonObject, profile: &JsonValue, inputs: &mut JsonObject) {
    for (name, field) in properties_of(schema) {
        match inputs.get_mut(name) {
            Some(JsonValue::Object(nested)) => apply_profile_inputs(field, profile, nested),
            Some(_) => {}
            None => {
                let suggested = field
                    .get("x-runx-profile")
                    .and_then(JsonValue::as_str)
                    .and_then(|path| {
                        path.split('.')
                            .try_fold(profile, |value, part| value.as_object()?.get(part))
                    });
                if let Some(value) = suggested
                    && let (Ok(schema), Ok(candidate)) =
                        (serde_json::to_value(field), serde_json::to_value(value))
                    && let Ok(validator) = runx_contracts::schema_options()
                        .should_validate_formats(true)
                        .build(&schema)
                    && validator.is_valid(&candidate)
                {
                    inputs.insert(name.clone(), value.clone());
                } else {
                    let mut nested = JsonObject::new();
                    apply_profile_inputs(field, profile, &mut nested);
                    if !nested.is_empty() {
                        inputs.insert(name.clone(), JsonValue::Object(nested));
                    }
                }
            }
        }
    }
}

/// Check a declared operator entry before admitting a new job.
pub fn check_method_launch(
    skill_path: &std::path::Path,
    method: &str,
    launch: runx_contracts::views::SkillLaunch,
) -> Result<(), String> {
    read_method(skill_path, method)?.require_launch(launch)
}

/// Whether the method declares that neither it nor its children may write.
pub fn method_is_read_only(skill_path: &std::path::Path, method: &str) -> Result<bool, String> {
    Ok(read_method(skill_path, method)?.workflow.effects == Some(runx_contracts::Effects::None))
}

pub(crate) fn read_method(
    skill_path: &std::path::Path,
    method: &str,
) -> Result<runx_parser::SkillMethodDefinition, String> {
    let loaded = crate::skill_package::load_validated_skill_package(skill_path)
        .map_err(|error| error.to_string())?;
    loaded
        .package
        .profiles
        .values()
        .find_map(|profile| profile.methods.get(method))
        .cloned()
        .ok_or_else(|| format!("{} has no method {method}", loaded.package.skill.name))
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct InputContractError {
    declared_by: &'static str,
    input: String,
    path: String,
    message: String,
    accepted_schema: JsonValue,
}

impl InputContractError {
    fn new(
        declared_by: &'static str,
        input: impl Into<String>,
        path: impl Into<String>,
        message: impl Into<String>,
        accepted_schema: JsonValue,
    ) -> Self {
        Self {
            declared_by,
            input: input.into(),
            path: path.into(),
            message: message.into(),
            accepted_schema,
        }
    }

    pub(crate) fn into_runtime_error(self) -> crate::RuntimeError {
        crate::RuntimeError::InputContract {
            step_id: None,
            declared_by: self.declared_by,
            input: self.input,
            path: self.path,
            message: self.message,
            accepted_schema: Box::new(self.accepted_schema),
        }
    }
}

impl fmt::Display for InputContractError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.clone().into_runtime_error().failure().fmt(formatter)
    }
}

impl std::error::Error for InputContractError {}

#[cfg(test)]
mod tests {

    use runx_contracts::{InputDefinition, JsonNumber, JsonObject, JsonValue};

    use super::{
        apply_profile_inputs, materialize_complete_method_inputs, materialize_nested_method_inputs,
        materialize_present_method_inputs, materialize_tool_inputs, missing_required,
    };

    #[test]
    fn setup_profile_fills_only_declared_valid_missing_fields()
    -> Result<(), Box<dyn std::error::Error>> {
        let schema: JsonObject = serde_json::from_value(serde_json::json!({"properties": {
            "company": { "properties": {
                "name": {"type": "string", "x-runx-profile": "company.name"},
                "site": {"type": "string", "format": "uri", "x-runx-profile": "company.site"}
            } },
            "sender": {"type": "string", "format": "email", "x-runx-profile": "company.email"}
        }}))?;
        let profile = JsonValue::from_serialize(&serde_json::json!({"company": {
            "name": "Profile company", "site": "https://example.invalid", "email": "invalid-email", "phone": "123"
        }}))?;
        let mut inputs: JsonObject =
            serde_json::from_value(serde_json::json!({"company": {"name": "Chosen company"}}))?;
        apply_profile_inputs(&schema, &profile, &mut inputs);
        assert_eq!(
            serde_json::to_value(inputs)?,
            serde_json::json!({"company": {"name": "Chosen company", "site": "https://example.invalid"}})
        );
        Ok(())
    }

    /// An input a method doesn't declare is refused by the inputs it does.
    #[test]
    fn an_undeclared_input_is_refused_by_what_the_method_takes() {
        let declared =
            runx_contracts::DeclaredInputs::from([("feed".to_owned(), string_input(true))]);
        let supplied: JsonObject =
            serde_json::from_value(serde_json::json!({"daily_spending_limit": 5}))
                .unwrap_or_default();
        let refused = super::reject_unknown_inputs(&declared, &supplied, "method")
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(
            refused.contains(
                "method input 'daily_spending_limit' is not declared: its one input is feed"
            ),
            "{refused}"
        );
    }

    fn string_input(required: bool) -> InputDefinition {
        InputDefinition {
            input_type: "string".to_owned(),
            required,
            description: None,
            default: None,
            packet: None,
            schema: None,
        }
    }

    #[test]
    fn declared_json_null_is_preserved_across_input_boundaries()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut definition = string_input(true);
        definition.input_type = "json".to_owned();
        let supplied = JsonObject::from([("value".to_owned(), JsonValue::Null)]);
        for default in [None, Some(JsonValue::Null), Some(JsonValue::Bool(false))] {
            definition.default = default;
            let declared =
                runx_contracts::DeclaredInputs::from([("value".to_owned(), definition.clone())]);
            assert!(missing_required(&declared, &supplied).is_empty());
            for actual in [
                materialize_present_method_inputs(&declared, &supplied)?,
                materialize_complete_method_inputs(&declared, &JsonObject::new(), &supplied)?,
                materialize_nested_method_inputs(&declared, &JsonObject::new(), &supplied)?,
                materialize_tool_inputs(&declared, &supplied, &JsonObject::new())?,
            ] {
                assert_eq!(actual, supplied);
            }
        }
        Ok(())
    }

    /// A null an input accepts is its value; one it doesn't accept gives it
    /// nothing, so an optional input is left out, as an absent field leaves
    /// it, and a required one is missing.
    #[test]
    fn a_null_is_a_value_only_where_the_input_accepts_one() -> Result<(), Box<dyn std::error::Error>>
    {
        let supplied = JsonObject::from([("value".to_owned(), JsonValue::Null)]);
        let optional =
            runx_contracts::DeclaredInputs::from([("value".to_owned(), string_input(false))]);
        assert_eq!(
            materialize_complete_method_inputs(&optional, &JsonObject::new(), &supplied)?,
            JsonObject::new()
        );
        let required =
            runx_contracts::DeclaredInputs::from([("value".to_owned(), string_input(true))]);
        assert_eq!(missing_required(&required, &supplied), ["value"]);
        let refused = materialize_complete_method_inputs(&required, &JsonObject::new(), &supplied)
            .err()
            .ok_or("a required input given a null it doesn't accept is missing")?;
        assert!(refused.to_string().contains("is required"), "{refused}");
        let mut definition = string_input(true);
        definition.input_type = "json".to_owned();
        for (schema, accepted) in [
            (
                serde_json::json!({"anyOf": [{"type": "string"}, {"type": "null"}]}),
                true,
            ),
            (serde_json::json!({"type": "object"}), false),
        ] {
            definition.schema = Some(serde_json::from_value(schema)?);
            let declared =
                runx_contracts::DeclaredInputs::from([("value".to_owned(), definition.clone())]);
            assert_eq!(missing_required(&declared, &supplied).is_empty(), accepted);
            assert_eq!(
                materialize_complete_method_inputs(&declared, &JsonObject::new(), &supplied).ok(),
                accepted.then(|| supplied.clone())
            );
        }
        Ok(())
    }

    #[test]
    fn an_absent_input_uses_a_declared_null_default_but_is_otherwise_absent()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut definition = string_input(false);
        definition.input_type = "json".to_owned();
        let absent = JsonObject::new();
        let declared =
            runx_contracts::DeclaredInputs::from([("value".to_owned(), definition.clone())]);
        assert_eq!(
            materialize_present_method_inputs(&declared, &absent)?,
            absent
        );
        definition.required = true;
        let declared =
            runx_contracts::DeclaredInputs::from([("value".to_owned(), definition.clone())]);
        assert_eq!(missing_required(&declared, &absent), ["value"]);
        assert!(materialize_complete_method_inputs(&declared, &absent, &absent).is_err());
        definition.default = Some(JsonValue::Null);
        let declared = runx_contracts::DeclaredInputs::from([("value".to_owned(), definition)]);
        assert!(missing_required(&declared, &absent).is_empty());
        assert_eq!(
            materialize_complete_method_inputs(&declared, &absent, &absent)?,
            JsonObject::from([("value".to_owned(), JsonValue::Null)])
        );
        Ok(())
    }

    #[test]
    fn nested_method_projects_its_contract_from_parent_workflow_parameters()
    -> Result<(), Box<dyn std::error::Error>> {
        let declared =
            runx_contracts::DeclaredInputs::from([("objective".to_owned(), string_input(true))]);
        let supplied = JsonObject::from([
            (
                "objective".to_owned(),
                JsonValue::String("Bounded question".to_owned()),
            ),
            (
                "parent_only".to_owned(),
                JsonValue::String("must not cross the child boundary".to_owned()),
            ),
        ]);

        let nested = materialize_nested_method_inputs(&declared, &JsonObject::new(), &supplied)?;
        assert_eq!(nested.len(), 1);
        assert_eq!(
            nested.get("objective").and_then(JsonValue::as_str),
            Some("Bounded question")
        );
        assert!(materialize_present_method_inputs(&declared, &supplied).is_err());
        Ok(())
    }

    #[test]
    fn workflow_tool_inputs_still_project_ambient_parameters()
    -> Result<(), Box<dyn std::error::Error>> {
        let declared =
            runx_contracts::DeclaredInputs::from([("objective".to_owned(), string_input(true))]);
        let supplied = JsonObject::from([
            (
                "objective".to_owned(),
                JsonValue::String("selected".to_owned()),
            ),
            ("parent_only".to_owned(), JsonValue::Bool(true)),
        ]);
        assert_eq!(
            materialize_tool_inputs(&declared, &supplied, &JsonObject::new())?,
            JsonObject::from([(
                "objective".to_owned(),
                JsonValue::String("selected".to_owned())
            )]),
        );
        Ok(())
    }

    #[test]
    fn nested_contract_error_names_the_failing_path_and_accepted_shape()
    -> Result<(), Box<dyn std::error::Error>> {
        let resources = InputDefinition {
            input_type: "object".to_owned(),
            required: true,
            description: Some("Bounded issue selector.".to_owned()),
            default: None,
            packet: None,
            schema: Some(JsonObject::from([
                (
                    "required".to_owned(),
                    JsonValue::Array(vec![JsonValue::String("filters".to_owned())]),
                ),
                (
                    "properties".to_owned(),
                    JsonValue::Object(JsonObject::from([(
                        "filters".to_owned(),
                        JsonValue::Object(JsonObject::from([
                            ("type".to_owned(), JsonValue::String("object".to_owned())),
                            (
                                "properties".to_owned(),
                                JsonValue::Object(JsonObject::from([(
                                    "limit".to_owned(),
                                    JsonValue::Object(JsonObject::from([
                                        (
                                            "type".to_owned(),
                                            JsonValue::String("integer".to_owned()),
                                        ),
                                        (
                                            "maximum".to_owned(),
                                            JsonValue::Number(JsonNumber::U64(25)),
                                        ),
                                    ])),
                                )])),
                            ),
                        ])),
                    )])),
                ),
            ])),
        };
        let declared = runx_contracts::DeclaredInputs::from([("resources".to_owned(), resources)]);
        let supplied = JsonObject::from([(
            "resources".to_owned(),
            JsonValue::Object(JsonObject::from([(
                "filters".to_owned(),
                JsonValue::Object(JsonObject::from([(
                    "limit".to_owned(),
                    JsonValue::Number(JsonNumber::U64(26)),
                )])),
            )])),
        )]);

        let Err(error) = materialize_present_method_inputs(&declared, &supplied) else {
            return Err("out-of-range nested input must fail".into());
        };
        let error = error.into_runtime_error();
        let crate::RuntimeError::InputContract {
            path,
            accepted_schema,
            ..
        } = error
        else {
            return Err("expected input-contract error".into());
        };
        assert_eq!(path, "/resources/filters/limit");
        let accepted_schema = serde_json::to_value(accepted_schema)?;
        assert_eq!(
            accepted_schema["properties"]["filters"]["properties"]["limit"]["maximum"],
            25
        );
        Ok(())
    }

    #[test]
    fn complete_method_rejects_missing_required_and_conditional_nested_values()
    -> Result<(), Box<dyn std::error::Error>> {
        let resources = InputDefinition {
            input_type: "object".to_owned(),
            required: true,
            description: Some("Bounded GitHub resources.".to_owned()),
            default: None,
            packet: None,
            schema: Some(JsonObject::from([
                ("type".to_owned(), JsonValue::String("object".to_owned())),
                (
                    "required".to_owned(),
                    JsonValue::Array(vec![JsonValue::String("kind".to_owned())]),
                ),
                (
                    "properties".to_owned(),
                    JsonValue::Object(JsonObject::from([(
                        "kind".to_owned(),
                        JsonValue::Object(JsonObject::from([(
                            "type".to_owned(),
                            JsonValue::String("string".to_owned()),
                        )])),
                    )])),
                ),
                (
                    "allOf".to_owned(),
                    JsonValue::Array(vec![JsonValue::Object(JsonObject::from([
                        (
                            "if".to_owned(),
                            JsonValue::Object(JsonObject::from([(
                                "properties".to_owned(),
                                JsonValue::Object(JsonObject::from([(
                                    "kind".to_owned(),
                                    JsonValue::Object(JsonObject::from([(
                                        "const".to_owned(),
                                        JsonValue::String("prs".to_owned()),
                                    )])),
                                )])),
                            )])),
                        ),
                        (
                            "then".to_owned(),
                            JsonValue::Object(JsonObject::from([(
                                "properties".to_owned(),
                                JsonValue::Object(JsonObject::from([(
                                    "base".to_owned(),
                                    JsonValue::Object(JsonObject::from([(
                                        "type".to_owned(),
                                        JsonValue::String("string".to_owned()),
                                    )])),
                                )])),
                            )])),
                        ),
                    ]))]),
                ),
            ])),
        };
        let direction = string_input(true);
        let declared = runx_contracts::DeclaredInputs::from([
            ("direction".to_owned(), direction),
            ("resources".to_owned(), resources),
        ]);
        let missing_direction = JsonObject::from([(
            "resources".to_owned(),
            JsonValue::Object(JsonObject::from([(
                "kind".to_owned(),
                JsonValue::String("issues".to_owned()),
            )])),
        )]);
        assert!(
            materialize_complete_method_inputs(&declared, &JsonObject::new(), &missing_direction)
                .is_err(),
            "execution admission must not preserve missing required inputs"
        );

        let invalid_conditional = JsonObject::from([
            ("direction".to_owned(), JsonValue::String("push".to_owned())),
            (
                "resources".to_owned(),
                JsonValue::Object(JsonObject::from([
                    ("kind".to_owned(), JsonValue::String("prs".to_owned())),
                    ("base".to_owned(), JsonValue::Bool(true)),
                ])),
            ),
        ]);
        let Err(error) =
            materialize_complete_method_inputs(&declared, &JsonObject::new(), &invalid_conditional)
        else {
            return Err("conditional nested schemas must be enforced".into());
        };
        let error = error.into_runtime_error();
        assert!(matches!(
            error,
            crate::RuntimeError::InputContract { ref path, .. } if path == "/resources/base"
        ));
        Ok(())
    }

    #[test]
    fn a_method_admits_only_inputs_that_meet_its_constraints_across_fields()
    -> Result<(), Box<dyn std::error::Error>> {
        let declared = runx_contracts::DeclaredInputs::from([
            ("url".to_owned(), string_input(false)),
            ("owner".to_owned(), string_input(false)),
            ("name".to_owned(), string_input(false)),
        ]);
        let required = |names: &[&str]| {
            JsonValue::Object(JsonObject::from([(
                "required".to_owned(),
                JsonValue::Array(
                    names
                        .iter()
                        .map(|name| JsonValue::String((*name).to_owned()))
                        .collect(),
                ),
            )]))
        };
        let constraints = JsonObject::from([(
            "oneOf".to_owned(),
            JsonValue::Array(vec![required(&["url"]), required(&["owner", "name"])]),
        )]);
        let call = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(key, value)| ((*key).to_owned(), JsonValue::String((*value).to_owned())))
                .collect::<JsonObject>()
        };

        for admitted in [
            call(&[("url", "https://github.com/acme/app")]),
            call(&[("owner", "acme"), ("name", "app")]),
        ] {
            materialize_complete_method_inputs(&declared, &constraints, &admitted)?;
            materialize_nested_method_inputs(&declared, &constraints, &admitted)?;
        }
        for refused in [
            call(&[("owner", "acme")]),
            call(&[
                ("url", "https://github.com/acme/app"),
                ("owner", "acme"),
                ("name", "app"),
            ]),
            JsonObject::new(),
        ] {
            for outcome in [
                materialize_complete_method_inputs(&declared, &constraints, &refused),
                materialize_nested_method_inputs(&declared, &constraints, &refused),
            ] {
                let Err(error) = outcome else {
                    return Err(format!("{refused:?} met constraints it breaks").into());
                };
                assert!(
                    matches!(
                        error.clone().into_runtime_error(),
                        crate::RuntimeError::InputContract { ref input, ref path, .. }
                            if input == "input_constraints" && path == "/"
                    ),
                    "{error}"
                );
            }
        }
        Ok(())
    }
}
