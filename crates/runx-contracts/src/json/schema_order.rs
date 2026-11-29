//! A value put in the order its schema names it.

use super::{JsonObject, JsonValue};

impl JsonValue {
    /// This value with each object's fields in the order `schema` names them,
    /// at every depth. An object's fields are named by each schema that stands
    /// where it does: the one there, then each it holds in `allOf`, `anyOf`,
    /// `oneOf`, `then` and `else` and the one a local `$ref` points to,
    /// whichever branch the value takes. A field goes where the first to name
    /// it puts it, and one none names follows those named, as it came. A
    /// field's value is put in order by what each of them says of it, and an
    /// array's items by each one's `items`.
    ///
    /// A host may send a call or an answer with its fields in any order; what
    /// runx admits, records and gives every step after it is in the order its
    /// skill wrote it.
    #[must_use]
    pub fn in_schema_order(self, schema: &JsonObject) -> Self {
        put_in_order(self, &[schema], schema)
    }
}

impl JsonObject {
    /// These fields in the order `schema` names them, at every depth, as
    /// [`JsonValue::in_schema_order`] puts a value.
    #[must_use]
    pub fn in_schema_order(self, schema: &JsonObject) -> Self {
        let mut standing = Vec::new();
        stand_with(schema, schema, &mut standing);
        fields_in_order(self, &standing, schema)
    }
}

/// `value` put in order by `schemas`, which stand where it does in `root`.
fn put_in_order<'a>(
    value: JsonValue,
    schemas: &[&'a JsonObject],
    root: &'a JsonObject,
) -> JsonValue {
    let mut standing = Vec::new();
    for schema in schemas {
        stand_with(schema, root, &mut standing);
    }
    if standing.is_empty() {
        return value;
    }
    match value {
        JsonValue::Object(fields) => JsonValue::Object(fields_in_order(fields, &standing, root)),
        JsonValue::Array(items) => {
            let item = standing
                .iter()
                .filter_map(|schema| schema.get("items").and_then(JsonValue::as_object))
                .collect::<Vec<_>>();
            JsonValue::Array(
                items
                    .into_iter()
                    .map(|value| put_in_order(value, &item, root))
                    .collect(),
            )
        }
        value => value,
    }
}

/// Add to `standing` each schema that stands where `schema` does: it, then
/// each it holds in `allOf`, `anyOf`, `oneOf`, `then` and `else` and the one a
/// local `$ref` points to in `root`, in the order they come. Each is added
/// once, so a reference that recurses ends.
fn stand_with<'a>(
    schema: &'a JsonObject,
    root: &'a JsonObject,
    standing: &mut Vec<&'a JsonObject>,
) {
    if standing.iter().any(|stood| std::ptr::eq(*stood, schema)) {
        return;
    }
    standing.push(schema);
    for (keyword, held) in schema {
        match keyword.as_str() {
            "allOf" | "anyOf" | "oneOf" => {
                for branch in held.as_array().into_iter().flatten() {
                    if let Some(branch) = branch.as_object() {
                        stand_with(branch, root, standing);
                    }
                }
            }
            "then" | "else" => {
                if let Some(branch) = held.as_object() {
                    stand_with(branch, root, standing);
                }
            }
            "$ref" => match held
                .as_str()
                .and_then(|reference| reference.strip_prefix('#'))
            {
                Some("") => stand_with(root, root, standing),
                Some(pointer) => {
                    if let Some(target) = root.pointer(pointer).and_then(JsonValue::as_object) {
                        stand_with(target, root, standing);
                    }
                }
                None => {}
            },
            _ => {}
        }
    }
}

/// `fields` in the order `standing` names them, each one's value put in order
/// by what they say of it.
fn fields_in_order<'a>(
    mut fields: JsonObject,
    standing: &[&'a JsonObject],
    root: &'a JsonObject,
) -> JsonObject {
    let mut ordered = JsonObject::with_capacity(fields.len());
    let named = standing
        .iter()
        .filter_map(|schema| schema.get("properties").and_then(JsonValue::as_object))
        .flat_map(|properties| properties.keys());
    for name in named {
        if let Some(field) = fields.shift_remove(name) {
            ordered.insert(
                name.clone(),
                put_in_order(field, &said_of(name, standing), root),
            );
        }
    }
    for (name, field) in fields {
        let field = put_in_order(field, &said_of(&name, standing), root);
        ordered.insert(name, field);
    }
    ordered
}

/// What `standing` says of the field `name`: each one's property for it, or
/// else its `additionalProperties`, where it has no `patternProperties` that
/// might name the field instead.
fn said_of<'a>(name: &str, standing: &[&'a JsonObject]) -> Vec<&'a JsonObject> {
    standing
        .iter()
        .filter_map(|schema| {
            let own = schema
                .get("properties")
                .and_then(JsonValue::as_object)
                .and_then(|properties| properties.get(name));
            match own {
                Some(own) => own.as_object(),
                None if schema.contains_key("patternProperties") => None,
                None => schema
                    .get("additionalProperties")
                    .and_then(JsonValue::as_object),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use crate::JsonValue;

    /// A host sends a call or an answer with its fields in any order. What
    /// runx admits is in the order its schema names it, at every depth and
    /// through every schema that stands at a value.
    #[test]
    fn a_value_is_put_in_the_order_its_schema_names_it() -> Result<(), Box<dyn std::error::Error>> {
        let JsonValue::Object(schema) = serde_json::from_value(serde_json::json!({
            "type": "object",
            "properties": {
                "asks": {"type": "array", "items": {"type": "object", "properties": {
                    "quote": {"type": "string"},
                    "answered_by": {"type": "array", "items": {"type": "integer"}},
                    "calls_for": {"type": ["string", "null"]},
                }}},
                "by_name": {"type": "object", "additionalProperties": {"type": "object", "properties": {
                    "first": {"type": "string"},
                    "second": {"type": "string"},
                }}},
                "impact": {"oneOf": [
                    {"type": "object", "properties": {"status": {"const": "unknown"}}},
                    {"type": "object", "properties": {
                        "status": {"const": "known"},
                        "statement": {"type": "string"},
                        "scope": {"type": "string"},
                    }},
                ]},
                "current": {"anyOf": [
                    {"type": "object", "properties": {"schema": {"type": "string"}, "ref": {"type": "string"}}},
                    {"type": "null"},
                ]},
                "pair": {"allOf": [
                    {"properties": {"left": {"type": "string"}}},
                    {"properties": {"right": {"type": "string"}}},
                ]},
                "tree": {"$ref": "#/$defs/Node"},
                "again": {"$ref": "#/$defs/Again"},
                "open": {"type": "object"},
            },
            "$defs": {
                "Node": {"type": "object", "properties": {
                    "name": {"type": "string"},
                    "children": {"type": "array", "items": {"$ref": "#/$defs/Node"}},
                }},
                "Again": {"allOf": [{"$ref": "#/$defs/Again"}]},
            },
        }))?
        else {
            return Err("a schema".into());
        };
        let came: JsonValue = serde_json::from_str(
            r#"{"extra":1,"open":{"z":1,"a":2},"again":{"b":1,"a":2},"tree":{"children":[{"children":[],"name":"leaf"}],"name":"root"},"pair":{"right":"r","left":"l"},"current":{"ref":"r","schema":"s"},"impact":{"scope":"s","statement":"t","status":"known"},"by_name":{"k":{"second":"b","first":"a"}},"asks":[{"calls_for":null,"answered_by":[2,1],"quote":"q","more":true}]}"#,
        )?;
        assert_eq!(
            serde_json::to_string(&came.in_schema_order(&schema))?,
            r#"{"asks":[{"quote":"q","answered_by":[2,1],"calls_for":null,"more":true}],"by_name":{"k":{"first":"a","second":"b"}},"impact":{"status":"known","statement":"t","scope":"s"},"current":{"schema":"s","ref":"r"},"pair":{"left":"l","right":"r"},"tree":{"name":"root","children":[{"name":"leaf","children":[]}]},"again":{"b":1,"a":2},"open":{"z":1,"a":2},"extra":1}"#
        );
        Ok(())
    }
}
