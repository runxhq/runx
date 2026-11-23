//! Shared model-facing tool definitions and reversible wire-name admission.

use std::collections::BTreeMap;

use runx_contracts::{JsonObject, JsonValue};

#[derive(Clone, Debug)]
pub struct AgentToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: JsonValue,
}

/// A call's input schema as a driven turn's model is sent it: what a model
/// can write. The call's own schema still admits its input, and a host that
/// reads a turn's tools reads that one.
///
/// - An artifact descriptor is what a call returned. A model passes one
///   back and never writes one, so its schema is one line.
/// - `act` is why the call is made, its `purpose`. The rest of a call's act
///   is its turn's, and a model that writes it is refused for its shape.
/// - `title` and `pattern` say nothing a description doesn't, and a schema's
///   own address and an `x-runx-` annotation are runx's.
#[must_use]
pub fn written_schema(schema: &JsonObject) -> JsonObject {
    let stated_act = schema
        .get("properties")
        .and_then(JsonValue::as_object)
        .and_then(|properties| properties.get("act"))
        .and_then(JsonValue::as_object)
        .is_some_and(|act| act.get("title").and_then(JsonValue::as_str) == Some("CallAct"));
    let mut written = written_node(schema);
    if stated_act && let Some(JsonValue::Object(properties)) = written.get_mut("properties") {
        properties.insert("act".to_owned(), JsonValue::Object(act_purpose()));
    }
    written
}

/// A call's act as a model writes it: why the call is made.
fn act_purpose() -> JsonObject {
    let text = |value: &str| JsonValue::String(value.to_owned());
    JsonObject::from([
        ("type".to_owned(), text("object")),
        ("description".to_owned(), text("Why the call is made.")),
        (
            "properties".to_owned(),
            JsonValue::Object(JsonObject::from([(
                "purpose".to_owned(),
                JsonValue::Object(JsonObject::from([("type".to_owned(), text("string"))])),
            )])),
        ),
        (
            "required".to_owned(),
            JsonValue::Array(vec![text("purpose")]),
        ),
    ])
}

/// What a model is told of an artifact descriptor.
const ARTIFACT_RETURNED: &str =
    "An artifact a call of this turn returned, passed back exactly as it was returned.";

/// Whether `schema` is the artifact descriptor's: as a packet input names
/// it, or as the contract publishes it.
fn is_artifact(schema: &JsonObject) -> bool {
    let named = |keyword: &str| schema.get(keyword).and_then(JsonValue::as_str);
    named("x-runx-packet-id") == Some(runx_contracts::ARTIFACT_SCHEMA)
        || named("$id").is_some_and(|id| {
            <runx_contracts::Artifact as runx_contracts::schema::RunxSchema>::json_schema()
                .get("$id")
                .and_then(serde_json::Value::as_str)
                == Some(id)
        })
}

/// One schema, without what a model can't write, and each schema it holds.
fn written_node(schema: &JsonObject) -> JsonObject {
    let text = |value: &str| JsonValue::String(value.to_owned());
    if is_artifact(schema) {
        return JsonObject::from([
            ("type".to_owned(), text("object")),
            ("description".to_owned(), text(ARTIFACT_RETURNED)),
        ]);
    }
    let node = |value: &JsonValue| match value {
        JsonValue::Object(schema) => JsonValue::Object(written_node(schema)),
        other => other.clone(),
    };
    schema
        .iter()
        .filter(|(keyword, _)| {
            !matches!(keyword.as_str(), "title" | "pattern" | "$id" | "$schema")
                && !keyword.starts_with("x-runx-")
        })
        .map(|(keyword, value)| {
            let written = match (keyword.as_str(), value) {
                // Schemas by name: a name is never a keyword.
                (
                    "properties" | "$defs" | "definitions" | "patternProperties",
                    JsonValue::Object(named),
                ) => JsonValue::Object(
                    named
                        .iter()
                        .map(|(name, schema)| (name.clone(), node(schema)))
                        .collect(),
                ),
                ("anyOf" | "oneOf" | "allOf" | "prefixItems", JsonValue::Array(schemas)) => {
                    JsonValue::Array(schemas.iter().map(node).collect())
                }
                (
                    "items" | "additionalProperties" | "not" | "contains" | "propertyNames",
                    schema,
                ) => node(schema),
                (_, value) => value.clone(),
            };
            (keyword.clone(), written)
        })
        .collect()
}

/// The tools a turn offers its model, and every spelling one is called by:
/// its name on the wire, its name here, and the name runx itself calls it
/// by, which its manual and a script use. One tool means the same under
/// each, so a model that writes the manual's name calls the tool it meant.
#[derive(Clone, Debug, Default)]
pub struct AgentToolNameMap {
    definitions: Vec<AgentToolDefinition>,
    real_by_spelling: BTreeMap<String, String>,
}

impl AgentToolNameMap {
    pub fn new(definitions: Vec<AgentToolDefinition>) -> Result<Self, &'static str> {
        let mut real_by_spelling = BTreeMap::new();
        for definition in &definitions {
            let wire = wire_tool_name(&definition.name);
            if wire.is_empty()
                || wire.len() > 128
                || !wire
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
            {
                return Err("a driven turn's tool name is not valid on the model wire");
            }
            if real_by_spelling
                .insert(wire, definition.name.clone())
                .is_some()
            {
                return Err("a driven turn's tool names collide on the model wire");
            }
        }
        // A name with a dot is no wire name, so it's nobody else's spelling.
        for definition in &definitions {
            real_by_spelling
                .entry(definition.name.clone())
                .or_insert_with(|| definition.name.clone());
        }
        Ok(Self {
            definitions,
            real_by_spelling,
        })
    }

    /// These tools, each also called by the name runx calls it by: `called`
    /// pairs a tool's name here with that name. A tool's own names win: a
    /// name another tool already goes by keeps naming that tool.
    #[must_use]
    pub fn called(mut self, called: impl IntoIterator<Item = (String, String)>) -> Self {
        for (name, also) in called {
            if self.definitions.iter().any(|tool| tool.name == name) {
                self.real_by_spelling.entry(also).or_insert(name);
            }
        }
        self
    }

    pub fn definitions(&self) -> &[AgentToolDefinition] {
        &self.definitions
    }

    pub(super) fn filtered(&self, keep: impl Fn(&str) -> bool) -> Self {
        Self {
            definitions: self
                .definitions
                .iter()
                .filter(|definition| keep(&definition.name))
                .cloned()
                .collect(),
            real_by_spelling: self
                .real_by_spelling
                .iter()
                .filter(|(_, real)| keep(real))
                .map(|(spelling, real)| (spelling.clone(), real.clone()))
                .collect(),
        }
    }

    /// The tool a model's `sent` name calls, by any of its spellings; a name
    /// written with dots is its wire name too.
    pub fn real_name(&self, sent: &str) -> Option<&str> {
        self.real_by_spelling
            .get(sent)
            .or_else(|| self.real_by_spelling.get(&wire_tool_name(sent)))
            .map(String::as_str)
    }
}

pub fn wire_tool_name(name: &str) -> String {
    name.replace('.', "_")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn definition(name: &str) -> AgentToolDefinition {
        AgentToolDefinition {
            name: name.to_owned(),
            description: String::new(),
            input_schema: JsonValue::Object(Default::default()),
        }
    }

    #[test]
    fn a_models_schema_holds_what_it_can_write() -> Result<(), Box<dyn std::error::Error>> {
        let artifact = JsonValue::from_serialize(
            &<runx_contracts::Artifact as runx_contracts::schema::RunxSchema>::json_schema(),
        )?;
        let act = JsonValue::from_serialize(&runx_contracts::CallAct::stated_schema())?;
        let schema: JsonValue = serde_json::from_value(serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["pattern", "artifact"],
            "properties": {
                // A field named as a keyword is a field.
                "pattern": {"type": "string", "pattern": "^a+$", "title": "Pattern", "description": "Text to find."},
                "title": {"type": "string", "minLength": 1},
                "artifact": {"type": "object", "x-runx-packet-id": "runx.artifact.v1", "description": "Exact artifact descriptor.", "properties": {"ref": {"type": "string"}}},
                "report": {"anyOf": [{"type": "object", "properties": {"line": {"type": "string", "pattern": "^x$"}}}, artifact]},
                "act": act,
            },
        }))?;
        let written = JsonValue::Object(written_schema(schema.as_object().ok_or("an object")?));
        let expected: JsonValue = serde_json::from_value(serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["pattern", "artifact"],
            "properties": {
                "pattern": {"type": "string", "description": "Text to find."},
                "title": {"type": "string", "minLength": 1},
                "artifact": {"type": "object", "description": "An artifact a call of this turn returned, passed back exactly as it was returned."},
                "report": {"anyOf": [
                    {"type": "object", "properties": {"line": {"type": "string"}}},
                    {"type": "object", "description": "An artifact a call of this turn returned, passed back exactly as it was returned."},
                ]},
                "act": {"type": "object", "description": "Why the call is made.", "properties": {"purpose": {"type": "string"}}, "required": ["purpose"]},
            },
        }))?;
        assert_eq!(written, expected);
        Ok(())
    }

    #[test]
    fn mapping_rejects_ambiguous_or_invalid_names() -> Result<(), String> {
        assert!(
            AgentToolNameMap::new(vec![definition("acme.post"), definition("acme_post")]).is_err()
        );
        assert!(AgentToolNameMap::new(vec![definition("bad/name")]).is_err());
        let map = AgentToolNameMap::new(vec![definition("acme.post")])?;
        assert_eq!(map.real_name("acme_post"), Some("acme.post"));
        assert_eq!(map.real_name("unoffered"), None);
        Ok(())
    }

    /// A tool is called by its wire name, its name here, and the name runx
    /// calls it by, as a manual writes it; a tool's own name is never taken
    /// from it by another's.
    #[test]
    fn a_tool_is_called_by_each_of_its_names() -> Result<(), String> {
        let map = AgentToolNameMap::new(vec![
            definition("run.list"),
            definition("runx__view.read"),
            definition("notes"),
            definition("skill__notes"),
        ])?
        .called([
            ("runx__view.read".to_owned(), "runx/view.read".to_owned()),
            ("skill__notes".to_owned(), "notes".to_owned()),
            ("unoffered".to_owned(), "elsewhere".to_owned()),
        ]);
        for (sent, real) in [
            ("run_list", "run.list"),
            ("run.list", "run.list"),
            ("runx__view_read", "runx__view.read"),
            ("runx__view.read", "runx__view.read"),
            ("runx/view.read", "runx__view.read"),
            ("notes", "notes"),
            ("skill__notes", "skill__notes"),
        ] {
            assert_eq!(map.real_name(sent), Some(real), "{sent}");
        }
        assert_eq!(map.real_name("elsewhere"), None);
        assert_eq!(map.real_name("run.lists"), None);
        let kept = map.filtered(|name| name != "runx__view.read");
        assert_eq!(kept.real_name("runx/view.read"), None);
        assert_eq!(kept.real_name("run.list"), Some("run.list"));
        Ok(())
    }
}
