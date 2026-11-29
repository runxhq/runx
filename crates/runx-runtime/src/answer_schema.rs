//! The answer a turn's model is offered (rule 1). A turn's answer is checked
//! against its whole contract: its outputs, each packet's schema with its
//! references and runx's own keywords. A model is offered the same answer as
//! one self-contained schema it can read cold: every reference resolved in
//! place (one that recurses kept once under `$defs`), runx's keywords and
//! resource ids left out, a packet wrapped around its output merged into it,
//! and no field required that can hold only one value. runx states such a
//! field itself (`fill`), as it states a packet's id, before it checks the
//! answer; a model that states it at its one value is answered as one that
//! leaves it out, and one that states another is refused. A model runx
//! drives isn't shown such a field at all (`shown`): it decides nothing by
//! it, and a provider's tool calling can't always send its one value.

use std::collections::{BTreeMap, BTreeSet};

use runx_contracts::schema::{SCHEMA_KEYWORDS, SCHEMA_LIST_KEYWORDS, SCHEMA_MAP_KEYWORDS};
use serde_json::Value as JsonValue;

type JsonObject = serde_json::Map<String, JsonValue>;

/// The keywords that say what a schema means without constraining it: one
/// beside a reference replaces the target's own.
const ANNOTATIONS: &[&str] = &[
    "description",
    "title",
    "examples",
    "default",
    "$comment",
    "deprecated",
    "readOnly",
    "writeOnly",
];

/// The answer as its model is offered it, from `full`, its whole contract.
#[must_use]
pub(crate) fn offered(full: &runx_contracts::JsonValue) -> runx_contracts::JsonValue {
    let Ok(full) = serde_json::to_value(full) else {
        return full.clone();
    };
    serde_json::from_value(shaped(&full).0).unwrap_or(runx_contracts::JsonValue::Null)
}

/// The answer as a model runx drives is shown it, from `offered`: less each
/// field runx states, at the answer's root and in each output, where `fill`
/// states them, with each array's `maxItems` in words, as a call's input is
/// shown it, and each digest by the start the model is shown of one. Its
/// answer is still checked against `offered`, its digests taken back whole,
/// so one that states such a field at its one value passes, one that states
/// another is refused, and so is one past an array's bound.
#[cfg(any(feature = "agent", test))]
#[must_use]
pub(crate) fn shown(offered: &runx_contracts::JsonValue) -> runx_contracts::JsonValue {
    let Ok(JsonValue::Object(mut root)) = serde_json::to_value(offered) else {
        return offered.clone();
    };
    leave_out_single_valued(&mut root);
    if let Some(JsonValue::Object(properties)) = root.get_mut("properties") {
        for property in properties.values_mut() {
            if let JsonValue::Object(property) = property {
                leave_out_single_valued(property);
            }
        }
    }
    let mut shown =
        serde_json::from_value(JsonValue::Object(root)).unwrap_or_else(|_| offered.clone());
    if let runx_contracts::JsonValue::Object(schema) = &mut shown {
        crate::execution::engine::turn::projection::caps_in_words(schema);
        // Its model is shown each digest by its start, and names one so.
        crate::execution::engine::turn::projection::digests::shorten_schema(schema);
    }
    shown
}

/// Leave out of `schema` each field that can hold only one value and isn't
/// required, which is one runx states.
#[cfg(any(feature = "agent", test))]
fn leave_out_single_valued(schema: &mut JsonObject) {
    let required = match schema.get("required") {
        Some(JsonValue::Array(required)) => required
            .iter()
            .filter_map(JsonValue::as_str)
            .map(str::to_owned)
            .collect::<BTreeSet<_>>(),
        _ => BTreeSet::new(),
    };
    if let Some(JsonValue::Object(properties)) = schema.get_mut("properties") {
        properties
            .retain(|name, property| required.contains(name) || only_value(property).is_none());
    }
}

/// State in `answer` each field its contract `full` allows one value of and
/// the offered schema left out, where the answer doesn't state it.
pub(crate) fn fill(answer: &mut runx_contracts::JsonValue, full: &runx_contracts::JsonValue) {
    let Ok(full) = serde_json::to_value(full) else {
        return;
    };
    let (_, fills) = shaped(&full);
    let runx_contracts::JsonValue::Object(answer) = answer else {
        return;
    };
    let own = |value: JsonValue| {
        serde_json::from_value::<runx_contracts::JsonValue>(value)
            .unwrap_or(runx_contracts::JsonValue::Null)
    };
    for (field, value) in fills.root {
        answer.get_or_insert_with(field, || own(value));
    }
    for (output, fields) in fills.outputs {
        if let Some(runx_contracts::JsonValue::Object(output)) = answer.get_mut(&output) {
            for (field, value) in fields {
                output.get_or_insert_with(field, || own(value));
            }
        }
    }
}

/// The fields runx states for a model: the answer's own, and each output's.
#[derive(Default)]
struct Fills {
    root: Vec<(String, JsonValue)>,
    outputs: BTreeMap<String, Vec<(String, JsonValue)>>,
}

/// `schema`, a call's input, as its model is offered it: one that refers to
/// another schema is read cold, as an answer is, with each reference resolved
/// in place (one that recurses kept once under `$defs`), and runx's keywords
/// and resource ids left out. One that refers to nothing is offered as it was
/// written.
#[must_use]
pub(crate) fn self_contained(schema: runx_contracts::JsonObject) -> runx_contracts::JsonObject {
    if !schema.contains_key("$ref") && !schema.values().any(refers) {
        return schema;
    }
    serde_json::to_value(&schema)
        .ok()
        .and_then(|full| serde_json::from_value(resolved(&full)).ok())
        .unwrap_or(schema)
}

/// Whether `schema` names a `$ref` anywhere in it.
fn refers(schema: &runx_contracts::JsonValue) -> bool {
    match schema {
        runx_contracts::JsonValue::Object(object) => {
            object.contains_key("$ref") || object.values().any(refers)
        }
        runx_contracts::JsonValue::Array(items) => items.iter().any(refers),
        _ => false,
    }
}

/// `full` with each reference resolved in place, one that recurses kept once
/// under `$defs`, and runx's keywords and resource ids left out.
fn resolved(full: &JsonValue) -> JsonValue {
    let mut resolver = Resolver::new(full);
    let resolved = resolver.resolve(full, &Base::root());
    let mut schema = clean(&resolved);
    if !resolver.hoisted.is_empty()
        && let JsonValue::Object(root) = &mut schema
    {
        let defs = resolver
            .hoisted
            .iter()
            .map(|(name, def)| (name.clone(), clean(def)))
            .collect::<JsonObject>();
        root.insert("$defs".to_owned(), JsonValue::Object(defs));
    }
    schema
}

fn shaped(full: &JsonValue) -> (JsonValue, Fills) {
    let mut schema = resolved(full);
    let mut fills = Fills::default();
    if let JsonValue::Object(root) = &mut schema {
        merge_all_of(root);
        fills.root = unrequire_single_valued(root);
        if let Some(JsonValue::Object(properties)) = root.get_mut("properties") {
            for (name, property) in properties.iter_mut() {
                if let JsonValue::Object(property) = property {
                    merge_all_of(property);
                    let dropped = unrequire_single_valued(property);
                    if !dropped.is_empty() {
                        fills.outputs.insert(name.clone(), dropped);
                    }
                }
            }
        }
    }
    (schema, fills)
}

/// Where a reference resolves from: the document it's in, by its `$id`, and
/// that document's root.
#[derive(Clone)]
struct Base {
    id: Option<String>,
}

impl Base {
    fn root() -> Self {
        Self { id: None }
    }
}

/// What resolves the references of one answer: the answer's own document,
/// the packets embedded in it by their `$id`, and the schemas runx
/// publishes.
struct Resolver<'a> {
    root: &'a JsonValue,
    /// The documents embedded in the answer, by their `$id`.
    documents: BTreeMap<String, JsonValue>,
    /// The schemas runx publishes, for a reference to one by its `$id`.
    published: Option<&'static runx_contracts::PublishedSchemas>,
    /// The references being resolved, outermost first: one met again
    /// recurses.
    open: Vec<String>,
    /// The definitions a recursive reference names, by the name it's kept
    /// under in `$defs`.
    hoisted: BTreeMap<String, JsonValue>,
    names: BTreeMap<String, String>,
}

impl<'a> Resolver<'a> {
    fn new(root: &'a JsonValue) -> Self {
        let mut documents = BTreeMap::new();
        collect_documents(root, &mut documents);
        Self {
            root,
            documents,
            published: runx_contracts::published_schemas().ok(),
            open: Vec::new(),
            hoisted: BTreeMap::new(),
            names: BTreeMap::new(),
        }
    }

    fn resolve(&mut self, schema: &JsonValue, base: &Base) -> JsonValue {
        let JsonValue::Object(object) = schema else {
            return schema.clone();
        };
        let base = match object.get("$id").and_then(JsonValue::as_str) {
            Some(id) => Base {
                id: Some(id.split('#').next().unwrap_or(id).to_owned()),
            },
            None => base.clone(),
        };
        if let Some(JsonValue::String(reference)) = object.get("$ref") {
            let key = self.key(reference, &base);
            if self.open.contains(&key) {
                let name = self.name(&key);
                return JsonValue::Object(JsonObject::from_iter([(
                    "$ref".to_owned(),
                    JsonValue::String(format!("#/$defs/{name}")),
                )]));
            }
            if let Some((target, target_base)) = self.target(&key) {
                self.open.push(key.clone());
                let resolved = self.resolve(&target, &target_base);
                self.open.pop();
                if let Some(name) = self.names.get(&key).cloned() {
                    self.hoisted.insert(name, resolved.clone());
                }
                // A reference's own keywords beside it say more of what it
                // names: a description is merged in, and a constraint the
                // target also states is kept beside it, both to hold.
                let siblings = object
                    .iter()
                    .filter(|(keyword, _)| keyword.as_str() != "$ref")
                    .map(|(keyword, value)| {
                        (keyword.clone(), self.resolve_keyword(keyword, value, &base))
                    })
                    .collect::<JsonObject>();
                let JsonValue::Object(mut merged) = resolved else {
                    return resolved;
                };
                if siblings.keys().any(|keyword| {
                    merged.contains_key(keyword) && !ANNOTATIONS.contains(&keyword.as_str())
                }) {
                    return JsonValue::Object(JsonObject::from_iter([(
                        "allOf".to_owned(),
                        JsonValue::Array(vec![
                            JsonValue::Object(merged),
                            JsonValue::Object(siblings),
                        ]),
                    )]));
                }
                merged.extend(siblings);
                return JsonValue::Object(merged);
            }
        }
        JsonValue::Object(
            object
                .iter()
                .map(|(keyword, value)| {
                    (keyword.clone(), self.resolve_keyword(keyword, value, &base))
                })
                .collect(),
        )
    }

    fn resolve_keyword(&mut self, keyword: &str, value: &JsonValue, base: &Base) -> JsonValue {
        match value {
            JsonValue::Object(map) if SCHEMA_MAP_KEYWORDS.contains(&keyword) => JsonValue::Object(
                map.iter()
                    .map(|(name, schema)| (name.clone(), self.resolve(schema, base)))
                    .collect(),
            ),
            JsonValue::Array(list) if SCHEMA_LIST_KEYWORDS.contains(&keyword) => JsonValue::Array(
                list.iter()
                    .map(|schema| self.resolve(schema, base))
                    .collect(),
            ),
            JsonValue::Object(_) if SCHEMA_KEYWORDS.contains(&keyword) => self.resolve(value, base),
            other => other.clone(),
        }
    }

    /// A reference as the document and pointer it names.
    fn key(&self, reference: &str, base: &Base) -> String {
        let (document, pointer) = reference.split_once('#').unwrap_or((reference, ""));
        let document = if document.is_empty() {
            base.id.clone().unwrap_or_default()
        } else {
            document.to_owned()
        };
        format!("{document}#{pointer}")
    }

    fn target(&self, key: &str) -> Option<(JsonValue, Base)> {
        let (document, pointer) = key.split_once('#')?;
        let root = if document.is_empty() {
            self.root
        } else {
            match self.documents.get(document) {
                Some(root) => root,
                None => self.published?.by_id(document)?,
            }
        };
        let target = if pointer.is_empty() {
            root
        } else {
            root.pointer(pointer)?
        };
        Some((
            target.clone(),
            Base {
                id: (!document.is_empty()).then(|| document.to_owned()),
            },
        ))
    }

    /// The name a recursive reference's definition is kept under.
    fn name(&mut self, key: &str) -> String {
        if let Some(name) = self.names.get(key) {
            return name.clone();
        }
        let tail = key
            .rsplit('/')
            .next()
            .filter(|tail| !tail.is_empty() && !tail.contains('#'))
            .unwrap_or("definition");
        let taken = self.names.values().cloned().collect::<BTreeSet<_>>();
        let mut name = tail.to_owned();
        let mut suffix = 1;
        while taken.contains(&name) {
            suffix += 1;
            name = format!("{tail}_{suffix}");
        }
        self.names.insert(key.to_owned(), name.clone());
        name
    }
}

/// Each embedded document of `schema`, by its `$id`.
fn collect_documents(schema: &JsonValue, documents: &mut BTreeMap<String, JsonValue>) {
    match schema {
        JsonValue::Object(object) => {
            if let Some(JsonValue::String(id)) = object.get("$id") {
                documents
                    .entry(id.split('#').next().unwrap_or(id).to_owned())
                    .or_insert_with(|| schema.clone());
            }
            for value in object.values() {
                collect_documents(value, documents);
            }
        }
        JsonValue::Array(list) => list
            .iter()
            .for_each(|value| collect_documents(value, documents)),
        _ => {}
    }
}

/// `schema` without what only runx reads: resource ids, the dialect, runx's
/// own keywords, and the definitions its references were resolved from.
fn clean(schema: &JsonValue) -> JsonValue {
    let JsonValue::Object(object) = schema else {
        return schema.clone();
    };
    let mut cleaned: JsonObject = object
        .iter()
        .filter(|(keyword, _)| {
            !matches!(
                keyword.as_str(),
                "$id" | "$schema" | "$comment" | "$defs" | "definitions" | "title"
            ) && !keyword.starts_with("x-runx")
        })
        .map(|(keyword, value)| {
            let value = match value {
                JsonValue::Object(map) if SCHEMA_MAP_KEYWORDS.contains(&keyword.as_str()) => {
                    JsonValue::Object(
                        map.iter()
                            .map(|(name, schema)| (name.clone(), clean(schema)))
                            .collect(),
                    )
                }
                JsonValue::Array(list) if SCHEMA_LIST_KEYWORDS.contains(&keyword.as_str()) => {
                    JsonValue::Array(list.iter().map(clean).collect())
                }
                JsonValue::Object(_) if SCHEMA_KEYWORDS.contains(&keyword.as_str()) => clean(value),
                other => other.clone(),
            };
            (keyword.clone(), value)
        })
        .collect();
    // A bound schema is an embedded JSON Schema document. Once its references
    // have been resolved, its sole allOf member is the whole constraint.
    if cleaned.len() == 1
        && let Some(JsonValue::Array(members)) = cleaned.get_mut("allOf")
        && members.len() == 1
        && let Some(member) = members.pop()
    {
        return member;
    }
    JsonValue::Object(cleaned)
}

/// Merge into `schema` each member of its `allOf` that describes the same
/// object: its fields, what it requires, and whether it admits others. A
/// member that is no plain object schema stays in `allOf`.
fn merge_all_of(schema: &mut JsonObject) {
    let Some(JsonValue::Array(members)) = schema.shift_remove("allOf") else {
        return;
    };
    let mut kept = Vec::new();
    for member in members {
        let JsonValue::Object(mut member) = member else {
            kept.push(member);
            continue;
        };
        merge_all_of(&mut member);
        let plain = member.keys().all(|keyword| {
            matches!(
                keyword.as_str(),
                "type" | "properties" | "required" | "additionalProperties" | "description"
            )
        }) && member
            .get("type")
            .is_none_or(|kind| kind.as_str() == Some("object"))
            && schema
                .get("type")
                .is_none_or(|kind| kind.as_str() == Some("object"));
        if !plain {
            kept.push(JsonValue::Object(member));
            continue;
        }
        for (keyword, value) in member {
            match (keyword.as_str(), value) {
                ("properties", JsonValue::Object(properties)) => {
                    let JsonValue::Object(into) = schema
                        .entry("properties".to_owned())
                        .or_insert_with(|| JsonValue::Object(JsonObject::new()))
                    else {
                        continue;
                    };
                    for (name, property) in properties {
                        match into.get_mut(&name) {
                            // A field both state is the narrower of the two:
                            // a member's schema says more than a bare type of
                            // its own kind. Kinds that differ both hold.
                            Some(JsonValue::Object(existing))
                                if existing.keys().all(|keyword| {
                                    matches!(keyword.as_str(), "type" | "description")
                                }) && existing.get("type").is_none_or(|kind| {
                                    property.get("type").is_none_or(|other| other == kind)
                                }) =>
                            {
                                let description = existing.get("description").cloned();
                                let mut property = property;
                                if let (Some(description), JsonValue::Object(property)) =
                                    (description, &mut property)
                                {
                                    property
                                        .entry("description".to_owned())
                                        .or_insert(description);
                                }
                                into.insert(name, property);
                            }
                            Some(existing) => {
                                let both = JsonValue::Array(vec![existing.clone(), property]);
                                *existing = JsonValue::Object(JsonObject::from_iter([(
                                    "allOf".to_owned(),
                                    both,
                                )]));
                            }
                            None => {
                                into.insert(name, property);
                            }
                        }
                    }
                }
                ("required", JsonValue::Array(required)) => {
                    let JsonValue::Array(into) = schema
                        .entry("required".to_owned())
                        .or_insert_with(|| JsonValue::Array(Vec::new()))
                    else {
                        continue;
                    };
                    for field in required {
                        if !into.contains(&field) {
                            into.push(field);
                        }
                    }
                }
                ("additionalProperties", JsonValue::Bool(false)) => {
                    schema.insert("additionalProperties".to_owned(), JsonValue::Bool(false));
                }
                ("description", description) => {
                    schema
                        .entry("description".to_owned())
                        .or_insert(description);
                }
                ("type", kind) => {
                    schema.entry("type".to_owned()).or_insert(kind);
                }
                _ => {}
            }
        }
    }
    if !kept.is_empty() {
        schema.insert("allOf".to_owned(), JsonValue::Array(kept));
    }
}

/// Require of `schema` no field that can hold only one value, which runx
/// states: its name and its value. The field stays, at its one value, so an
/// answer that states it rightly is not refused for it.
fn unrequire_single_valued(schema: &mut JsonObject) -> Vec<(String, JsonValue)> {
    let Some(JsonValue::Object(properties)) = schema.get_mut("properties") else {
        return Vec::new();
    };
    let single = properties
        .iter()
        .filter_map(|(name, property)| Some((name.clone(), only_value(property)?)))
        .collect::<Vec<_>>();
    if let Some(JsonValue::Array(required)) = schema.get_mut("required") {
        required.retain(|field| {
            !field
                .as_str()
                .is_some_and(|field| single.iter().any(|(name, _)| name == field))
        });
    }
    single
}

/// The one value `schema` allows, when it allows one.
fn only_value(schema: &JsonValue) -> Option<JsonValue> {
    let schema = schema.as_object()?;
    if let Some(value) = schema.get("const") {
        return Some(value.clone());
    }
    match schema.get("enum") {
        Some(JsonValue::Array(values)) if values.len() == 1 => values.first().cloned(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{fill, offered, self_contained, shown};
    use runx_contracts::JsonValue;

    fn json(value: serde_json::Value) -> JsonValue {
        serde_json::from_value(value).unwrap_or(JsonValue::Null)
    }

    fn at(value: &JsonValue, pointer: &str) -> Option<serde_json::Value> {
        serde_json::to_value(value).ok()?.pointer(pointer).cloned()
    }

    #[test]
    fn nested_admitted_schema_reaches_the_model_without_a_document_wrapper() {
        let full = json(
            serde_json::json!({"type":"object","properties":{"draft":{"type":"object","properties":{
                "profiles":{"allOf":[{"$id":"urn:admission","const":[]}]},
                "example":{"const":{"allOf":[{"secret":"literal data"}]}}
            }}}}),
        );
        let schema = serde_json::to_value(offered(&full)).unwrap_or_default();
        let properties = &schema["properties"]["draft"]["properties"];
        assert_eq!(properties["profiles"], serde_json::json!({"const":[]}));
        assert_eq!(
            properties["example"]["const"],
            serde_json::json!({"allOf":[{"secret":"literal data"}]})
        );
    }

    /// A packet's schema as a model is offered it: one plain object, its
    /// references in place, one that recurses kept once, nothing of runx's,
    /// and no field it can hold only one value of, which runx states.
    /// A model is offered the answer's fields in the order its step wrote
    /// them, at every depth.
    #[test]
    fn the_offered_answer_keeps_its_fields_in_the_order_written() {
        let written = r#"{"type":"object","properties":{"reason":{"type":"string"},"decision":{"enum":["ready","hold"]},"asks":{"type":"array","items":{"type":"object","properties":{"quote":{"type":"string"},"answered_by":{"type":"array"}},"required":["quote","answered_by"]}}},"additionalProperties":false,"required":["reason","decision"]}"#;
        let full = serde_json::from_str::<runx_contracts::JsonValue>(written)
            .unwrap_or(runx_contracts::JsonValue::Null);
        assert_eq!(
            serde_json::to_string(&offered(&full)).unwrap_or_default(),
            written
        );
    }

    /// A call's input that refers to a schema runx publishes is offered
    /// whole, the reference resolved in place with its fields in the order
    /// its contract declares them; one that refers to nothing is offered as
    /// it was written.
    #[test]
    fn a_call_that_refers_to_a_published_schema_is_offered_it_whole()
    -> Result<(), Box<dyn std::error::Error>> {
        let schema: runx_contracts::JsonObject = serde_json::from_str(
            r#"{"type":"object","properties":{"source":{"$ref":"https://schemas.runx.ai/runx/artifact/v1.json"}}}"#,
        )?;
        let offered = serde_json::to_value(self_contained(schema))?;
        let source = offered
            .pointer("/properties/source")
            .and_then(serde_json::Value::as_object)
            .ok_or("the source is offered")?;
        assert!(!source.contains_key("$ref"), "{source:?}");
        let fields = source
            .get("properties")
            .and_then(serde_json::Value::as_object)
            .ok_or("the artifact's fields")?;
        assert_eq!(
            fields.keys().take(5).collect::<Vec<_>>(),
            ["schema", "ref", "digest", "size_bytes", "media_type"]
        );
        let written = r#"{"title":"Plain","type":"object","properties":{"z":{"type":"string"},"a":{"type":"string"}}}"#;
        let plain: runx_contracts::JsonObject = serde_json::from_str(written)?;
        assert_eq!(serde_json::to_string(&self_contained(plain))?, written);
        Ok(())
    }

    #[test]
    fn a_packet_is_offered_as_one_plain_schema() {
        let full = json(serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["draft"],
            "properties": {
                "draft": {
                    "type": "object",
                    "description": "The draft.",
                    "allOf": [
                        {"type": "object", "description": "The draft."},
                        {
                            "$id": "https://example.test/draft.json",
                            "$schema": "https://json-schema.org/draft/2020-12/schema",
                            "x-runx-packet": true,
                            "title": "Draft",
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["schema", "tree"],
                            "properties": {
                                "schema": {"const": "acme.draft.v1"},
                                "tree": {"$ref": "#/$defs/Node"}
                            },
                            "$defs": {
                                "Node": {
                                    "type": "object",
                                    "properties": {
                                        "name": {"$ref": "#/$defs/Name"},
                                        "children": {"type": "array", "items": {"$ref": "#/$defs/Node"}}
                                    }
                                },
                                "Name": {"type": "string", "minLength": 1}
                            }
                        }
                    ]
                }
            }
        }));
        let schema = offered(&full);
        let text = serde_json::to_string(&schema).unwrap_or_default();
        for absent in ["$id", "$schema", "x-runx", "allOf", "title"] {
            assert!(!text.contains(absent), "{absent} in {text}");
        }
        assert_eq!(
            at(&schema, "/properties/draft/properties/schema"),
            Some(serde_json::json!({"const": "acme.draft.v1"}))
        );
        assert_eq!(
            at(&schema, "/properties/draft/required"),
            Some(serde_json::json!(["tree"]))
        );
        assert_eq!(
            at(&schema, "/properties/draft/properties/tree/properties/name"),
            Some(serde_json::json!({"type": "string", "minLength": 1}))
        );
        assert_eq!(
            at(
                &schema,
                "/properties/draft/properties/tree/properties/children/items"
            ),
            Some(serde_json::json!({"$ref": "#/$defs/Node"}))
        );
        assert!(
            at(&schema, "/$defs/Node/properties/name").is_some(),
            "{text}"
        );

        let mut answer = json(serde_json::json!({"draft": {"tree": {"name": "root"}}}));
        fill(&mut answer, &full);
        assert_eq!(
            at(&answer, "/draft/schema"),
            Some(serde_json::json!("acme.draft.v1"))
        );

        // A model runx drives is shown the answer less what runx states.
        let seen = shown(&schema);
        assert_eq!(at(&seen, "/properties/draft/properties/schema"), None);
        assert_eq!(
            at(&seen, "/properties/draft/required"),
            Some(serde_json::json!(["tree"]))
        );
        assert!(at(&seen, "/properties/draft/properties/tree/properties/name").is_some());
    }

    /// A model runx drives is told an array's bound in words, as
    /// taste-profile's answer nests one inside another, which Gemini refused
    /// as a constraint; the answer is still checked against the bound.
    #[test]
    fn a_driven_model_is_told_an_arrays_bound_in_words() {
        let full = json(serde_json::json!({
            "type": "object",
            "properties": {
                "preferences": {
                    "type": "array",
                    "maxItems": 600,
                    "items": {
                        "type": "object",
                        "properties": {
                            "source_ids": {"type": "array", "minItems": 1, "maxItems": 50, "items": {"type": "string"}},
                        },
                    },
                },
            },
        }));
        let schema = offered(&full);
        assert_eq!(
            at(&schema, "/properties/preferences/maxItems"),
            Some(serde_json::json!(600))
        );
        let seen = shown(&schema);
        assert_eq!(
            at(&seen, "/properties/preferences"),
            Some(serde_json::json!({
                "type": "array",
                "description": "At most 600 items.",
                "items": {
                    "type": "object",
                    "properties": {
                        "source_ids": {"type": "array", "minItems": 1, "description": "At most 50 items.", "items": {"type": "string"}},
                    },
                },
            }))
        );
    }

    /// A reference's own constraint beside it holds with the target's:
    /// neither replaces the other.
    #[test]
    fn a_constraint_beside_a_reference_holds_with_its_target() {
        let full = json(serde_json::json!({
            "type": "object",
            "properties": {
                "pair": {"$ref": "#/$defs/Pair", "required": ["b"], "description": "Both."}
            },
            "$defs": {
                "Pair": {"type": "object", "required": ["a"], "properties": {"a": {}, "b": {}}}
            }
        }));
        let schema = offered(&full);
        assert_eq!(
            at(&schema, "/properties/pair/required"),
            Some(serde_json::json!(["a", "b"]))
        );
        assert_eq!(
            at(&schema, "/properties/pair/description"),
            Some(serde_json::json!("Both."))
        );
    }
}
