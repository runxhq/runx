//! The published schema set, with each named contract type defined once.
//!
//! A contract type's own schema holds the types it reaches inline, each
//! carrying its type's name as its `title` (`schema::titled`). Published, every
//! one of those becomes a `$ref` to its single definition: the document of its
//! own when the type has one, and otherwise its entry in the definitions
//! document, which defines every named type that has no document of its own.
//! A reference keeps the description its field gives the type, when the field
//! says something of its own.
//!
//! The in-process schema stays inline: validators, hosts and model providers
//! read [`SchemaArtifact::schema`], which is the published document with every
//! reference expanded.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use crate::schema::NamedSchemas;
use crate::schema_artifacts::SchemaArtifact;

/// The file the definitions document is published as.
pub const DEFINITIONS_FILE: &str = "definitions.schema.json";

/// The `$id` of the definitions document. A named type without a document of
/// its own is `<this>#/$defs/<its name>`.
pub const DEFINITIONS_ID: &str = "https://schemas.runx.ai/runx/definitions/v1.json";

/// The keywords whose value is one schema.
const SCHEMA_KEYWORDS: &[&str] = &[
    "additionalItems",
    "additionalProperties",
    "contains",
    "else",
    "if",
    "items",
    "not",
    "propertyNames",
    "then",
    "unevaluatedItems",
    "unevaluatedProperties",
];

/// The keywords whose value is a list of schemas.
const SCHEMA_LIST_KEYWORDS: &[&str] = &["allOf", "anyOf", "oneOf", "prefixItems"];

/// The keywords whose value maps names to schemas.
const SCHEMA_MAP_KEYWORDS: &[&str] = &[
    "$defs",
    "dependentSchemas",
    "patternProperties",
    "properties",
];

/// The identity a document carries, which a schema inside another never does.
const IDENTITY_KEYWORDS: &[&str] = &["$id", "$schema"];

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SchemaDefinitionError {
    #[error("two contract types are named {0}; rename one")]
    DuplicateName(String),
    #[error("{0} is published twice")]
    DuplicateDocument(String),
    #[error("{file_name} has no $id")]
    MissingId { file_name: &'static str },
    #[error("a schema in {at} is titled {title}, which records no schema")]
    UnknownTitle { at: String, title: String },
    #[error(
        "a schema in {at} is titled {title} but is not its shape; a narrowed schema drops the title"
    )]
    NotItsShape { at: String, title: String },
}

/// The published schema set: each artifact's document, and the definitions
/// document, by file name.
#[derive(Clone, Debug, PartialEq)]
pub struct PublishedSchemas {
    documents: BTreeMap<&'static str, Value>,
    /// Each document's file name, by its `$id`.
    ids: BTreeMap<String, &'static str>,
}

impl PublishedSchemas {
    /// The document published as `file_name`.
    #[must_use]
    pub fn document(&self, file_name: &str) -> Option<&Value> {
        self.documents.get(file_name)
    }

    /// The exact bytes published as `schemas/<file_name>`. A core packet's
    /// digest is the digest of these bytes, so a sealed packet check names a
    /// schema anyone can fetch and hash.
    pub fn text(&self, file_name: &str) -> Option<Result<String, serde_json::Error>> {
        self.document(file_name).map(document_text)
    }

    /// The document published with `id` as its `$id`.
    #[must_use]
    pub fn by_id(&self, id: &str) -> Option<&Value> {
        self.ids
            .get(id)
            .and_then(|file_name| self.documents.get(file_name))
    }

    /// Every published document, by file name.
    pub fn documents(&self) -> impl Iterator<Item = (&'static str, &Value)> {
        self.documents
            .iter()
            .map(|(name, document)| (*name, document))
    }
}

/// The bytes a published document is written as: its keys sorted at every
/// depth, as stored bytes are, whatever order its type declares its fields in.
/// A core packet's digest is over these bytes, so they never follow an order.
pub fn document_text(document: &Value) -> Result<String, serde_json::Error> {
    let mut sorted = document.clone();
    #[expect(
        clippy::disallowed_methods,
        reason = "a published document is stored bytes, and stored bytes are sorted"
    )]
    sorted.sort_all_objects();
    serde_json::to_string_pretty(&sorted).map(|text| format!("{text}\n"))
}

/// Publish `artifacts`, each named type defined once.
pub fn publish_schema_artifacts(
    artifacts: &[SchemaArtifact],
) -> Result<PublishedSchemas, SchemaDefinitionError> {
    let named = all_named_schemas(artifacts)?;
    let mut homes = BTreeMap::new();
    for artifact in artifacts {
        let id = artifact.schema.get("$id").and_then(Value::as_str).ok_or(
            SchemaDefinitionError::MissingId {
                file_name: artifact.file_name,
            },
        )?;
        if homes.insert(artifact.type_name, id.to_owned()).is_some() {
            return Err(SchemaDefinitionError::DuplicateDocument(
                artifact.type_name.to_owned(),
            ));
        }
    }

    let mut publisher = Publisher {
        named: &named,
        homes: &homes,
        defined: BTreeSet::new(),
    };
    let mut documents = BTreeMap::new();
    for artifact in artifacts {
        let document = publisher.root(&artifact.schema, artifact.file_name)?;
        if documents.insert(artifact.file_name, document).is_some() {
            return Err(SchemaDefinitionError::DuplicateDocument(
                artifact.file_name.to_owned(),
            ));
        }
    }

    // Each definition is a schema of its own and may reach further types
    // without a document, so define until nothing new is reached.
    let mut definitions = Map::new();
    loop {
        let pending = publisher
            .defined
            .iter()
            .filter(|name| !definitions.contains_key(**name))
            .copied()
            .collect::<Vec<_>>();
        if pending.is_empty() {
            break;
        }
        for name in pending {
            let at = format!("{DEFINITIONS_FILE}#/$defs/{name}");
            let mut definition = publisher.root(&named[name], &at)?;
            if let Value::Object(object) = &mut definition {
                for keyword in IDENTITY_KEYWORDS {
                    object.shift_remove(*keyword);
                }
            }
            definitions.insert(name.to_owned(), definition);
        }
    }
    documents.insert(DEFINITIONS_FILE, definitions_document(definitions));
    let ids = documents
        .iter()
        .filter_map(|(file_name, document)| {
            let id = document.get("$id")?.as_str()?;
            Some((id.to_owned(), *file_name))
        })
        .collect();
    Ok(PublishedSchemas { documents, ids })
}

/// The schemas runx publishes, published once from its own contracts.
pub fn published_schemas() -> Result<&'static PublishedSchemas, &'static SchemaDefinitionError> {
    static PUBLISHED: std::sync::OnceLock<Result<PublishedSchemas, SchemaDefinitionError>> =
        std::sync::OnceLock::new();
    PUBLISHED
        .get_or_init(|| publish_schema_artifacts(&crate::generated_schema_artifacts()))
        .as_ref()
}

/// How runx checks a value against a JSON Schema: draft 2020-12, with a
/// reference to a schema runx publishes resolved by its `$id` from runx
/// itself. Nothing is fetched, so a reference to any other is refused. Every
/// schema a skill, a connector or a contract states is checked this way, so
/// one may refer to `runx.artifact.v1` as any of runx's own contracts do.
#[must_use]
pub fn schema_options<'i>() -> jsonschema::ValidationOptions<'i> {
    jsonschema::draft202012::options().with_retriever(Published)
}

/// What resolves a reference for [`schema_options`].
struct Published;

impl jsonschema::Retrieve for Published {
    fn retrieve(
        &self,
        uri: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        let id = uri.as_str();
        let id = id.split('#').next().unwrap_or(id);
        let published = published_schemas()
            .map_err(|error| format!("runx's own schemas could not be published: {error}"))?;
        published.by_id(id).cloned().ok_or_else(|| {
            format!("{id} is no schema runx publishes, and nothing else is fetched").into()
        })
    }
}

/// Every named type any artifact reaches, each with its own schema.
fn all_named_schemas(artifacts: &[SchemaArtifact]) -> Result<NamedSchemas, SchemaDefinitionError> {
    let mut named = NamedSchemas::new();
    for artifact in artifacts {
        for (name, schema) in &artifact.named_schemas {
            match named.get(name) {
                Some(known) if known != schema => {
                    return Err(SchemaDefinitionError::DuplicateName((*name).to_owned()));
                }
                Some(_) => {}
                None => {
                    named.insert(name, schema.clone());
                }
            }
        }
    }
    Ok(named)
}

fn definitions_document(definitions: Map<String, Value>) -> Value {
    let mut document = Map::new();
    document.insert(
        "$schema".to_owned(),
        Value::String("https://json-schema.org/draft/2020-12/schema".to_owned()),
    );
    document.insert("$id".to_owned(), Value::String(DEFINITIONS_ID.to_owned()));
    document.insert(
        "description".to_owned(),
        Value::String(
            "Every runx contract type that has no document of its own, each defined once. The \
             documents beside this one refer to these definitions."
                .to_owned(),
        ),
    );
    document.insert("$defs".to_owned(), Value::Object(definitions));
    Value::Object(document)
}

struct Publisher<'a> {
    named: &'a NamedSchemas,
    /// The `$id` of the document each type that has one is published as.
    homes: &'a BTreeMap<&'static str, String>,
    /// Each type referenced into the definitions document.
    defined: BTreeSet<&'static str>,
}

impl Publisher<'_> {
    /// A schema whose top is the type it defines: everything below refers to
    /// the types it holds.
    fn root(&mut self, schema: &Value, at: &str) -> Result<Value, SchemaDefinitionError> {
        let Value::Object(object) = schema else {
            return Ok(schema.clone());
        };
        let mut published = Map::new();
        for (keyword, value) in object {
            published.insert(keyword.clone(), self.under(keyword, value, at)?);
        }
        Ok(Value::Object(published))
    }

    /// `value` under `keyword` of a schema: schemas are published, anything
    /// else is data and stays as it is.
    fn under(
        &mut self,
        keyword: &str,
        value: &Value,
        at: &str,
    ) -> Result<Value, SchemaDefinitionError> {
        if SCHEMA_KEYWORDS.contains(&keyword) {
            return self.nested(value, at);
        }
        if SCHEMA_LIST_KEYWORDS.contains(&keyword)
            && let Value::Array(items) = value
        {
            return items
                .iter()
                .map(|item| self.nested(item, at))
                .collect::<Result<Vec<_>, _>>()
                .map(Value::Array);
        }
        if SCHEMA_MAP_KEYWORDS.contains(&keyword)
            && let Value::Object(members) = value
        {
            let mut published = Map::new();
            for (name, member) in members {
                published.insert(name.clone(), self.nested(member, at)?);
            }
            return Ok(Value::Object(published));
        }
        Ok(value.clone())
    }

    /// A schema inside another: a reference when it is a named type, and
    /// otherwise the schema with the types it holds published, without the
    /// identity only a document carries.
    fn nested(&mut self, schema: &Value, at: &str) -> Result<Value, SchemaDefinitionError> {
        let Value::Object(object) = schema else {
            return Ok(schema.clone());
        };
        if let Some(title) = object.get("title").and_then(Value::as_str) {
            return self.reference(object, title, at);
        }
        let mut published = Map::new();
        for (keyword, value) in object {
            if IDENTITY_KEYWORDS.contains(&keyword.as_str()) {
                continue;
            }
            published.insert(keyword.clone(), self.under(keyword, value, at)?);
        }
        Ok(Value::Object(published))
    }

    fn reference(
        &mut self,
        schema: &Map<String, Value>,
        title: &str,
        at: &str,
    ) -> Result<Value, SchemaDefinitionError> {
        let Some((&name, definition)) = self.named.get_key_value(title) else {
            return Err(SchemaDefinitionError::UnknownTitle {
                at: at.to_owned(),
                title: title.to_owned(),
            });
        };
        let Value::Object(definition) = definition else {
            return Err(SchemaDefinitionError::NotItsShape {
                at: at.to_owned(),
                title: title.to_owned(),
            });
        };
        if without_description(schema) != without_description(definition) {
            return Err(SchemaDefinitionError::NotItsShape {
                at: at.to_owned(),
                title: title.to_owned(),
            });
        }
        // A type that holds itself refers to its definition like any other.
        let target = if let Some(home) = self.homes.get(name) {
            home.clone()
        } else {
            self.defined.insert(name);
            format!("{DEFINITIONS_ID}#/$defs/{name}")
        };
        let mut reference = Map::new();
        reference.insert("$ref".to_owned(), Value::String(target));
        if let Some(description) = schema.get("description")
            && definition.get("description") != Some(description)
        {
            reference.insert("description".to_owned(), description.clone());
        }
        Ok(Value::Object(reference))
    }
}

fn without_description(schema: &Map<String, Value>) -> Map<String, Value> {
    let mut shape = schema.clone();
    shape.shift_remove("description");
    shape
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::{Map, Value, json};

    use super::{
        DEFINITIONS_FILE, IDENTITY_KEYWORDS, SCHEMA_KEYWORDS, SCHEMA_LIST_KEYWORDS,
        SCHEMA_MAP_KEYWORDS, publish_schema_artifacts,
    };
    use crate::generated_schema_artifacts;

    /// Every reference in `schema` replaced by what it refers to, expanded in
    /// turn, with the description the reference gives kept.
    fn expand(schema: &Value, documents: &BTreeMap<&str, &Value>) -> Result<Value, String> {
        let Value::Object(object) = schema else {
            return Ok(schema.clone());
        };
        if let Some(Value::String(target)) = object.get("$ref") {
            let (id, pointer) = target.split_once('#').unwrap_or((target, ""));
            let mut definition = documents
                .get(id)
                .ok_or_else(|| format!("{target} names no published document"))?
                .pointer(pointer)
                .ok_or_else(|| format!("{target} is not in its document"))?
                .clone();
            if let Value::Object(definition) = &mut definition {
                // A document's packet marker is its own, not its type's.
                definition.shift_remove("x-runx-packet");
            }
            let mut expanded = expand(&definition, documents)?;
            if let (Value::Object(expanded), Some(description)) =
                (&mut expanded, object.get("description"))
            {
                expanded.insert("description".to_owned(), description.clone());
            }
            return Ok(expanded);
        }
        let mut result = Map::new();
        for (keyword, value) in object {
            let value = match value {
                Value::Array(items) if SCHEMA_LIST_KEYWORDS.contains(&keyword.as_str()) => {
                    Value::Array(
                        items
                            .iter()
                            .map(|item| expand(item, documents))
                            .collect::<Result<_, _>>()?,
                    )
                }
                Value::Object(members) if SCHEMA_MAP_KEYWORDS.contains(&keyword.as_str()) => {
                    let mut expanded = Map::new();
                    for (name, member) in members {
                        expanded.insert(name.clone(), expand(member, documents)?);
                    }
                    Value::Object(expanded)
                }
                _ if SCHEMA_KEYWORDS.contains(&keyword.as_str()) => expand(value, documents)?,
                _ => value.clone(),
            };
            result.insert(keyword.clone(), value);
        }
        Ok(Value::Object(result))
    }

    /// `schema` without the identity a schema inside a document carries.
    fn without_nested_identity(schema: &Value, root: bool) -> Value {
        match schema {
            Value::Object(object) => Value::Object(
                object
                    .iter()
                    .filter(|(keyword, _)| root || !IDENTITY_KEYWORDS.contains(&keyword.as_str()))
                    .map(|(keyword, value)| {
                        let value = if keyword == "const" || keyword == "enum" {
                            value.clone()
                        } else {
                            without_nested_identity(value, false)
                        };
                        (keyword.clone(), value)
                    })
                    .collect(),
            ),
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|item| without_nested_identity(item, false))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    /// Sharing definitions changes no contract's meaning: each published
    /// document, with every reference expanded, is exactly the inline schema
    /// its type emits, but for the identity a schema inside a document
    /// carries, which only names it.
    #[test]
    fn every_published_document_expands_to_its_inline_schema() -> Result<(), String> {
        let artifacts = generated_schema_artifacts();
        let published = publish_schema_artifacts(&artifacts).map_err(|error| error.to_string())?;
        let documents = published
            .documents()
            .filter_map(|(_, document)| {
                document
                    .get("$id")
                    .and_then(Value::as_str)
                    .map(|id| (id, document))
            })
            .collect::<BTreeMap<_, _>>();
        for artifact in &artifacts {
            let document = published
                .document(artifact.file_name)
                .ok_or_else(|| format!("{} is not published", artifact.file_name))?;
            assert_eq!(
                without_nested_identity(&expand(document, &documents)?, true),
                without_nested_identity(&artifact.schema, true),
                "{}",
                artifact.file_name
            );
        }
        Ok(())
    }

    /// Each named type is defined once: a type with a document of its own is
    /// never in the definitions document, nothing is defined there that no
    /// document refers to, and no published schema below a document's top
    /// still carries a type's title.
    #[test]
    fn each_named_type_is_defined_once() -> Result<(), String> {
        let artifacts = generated_schema_artifacts();
        let published = publish_schema_artifacts(&artifacts).map_err(|error| error.to_string())?;
        let Some(Value::Object(definitions)) = published
            .document(DEFINITIONS_FILE)
            .and_then(|document| document.get("$defs"))
        else {
            return Err("the definitions document has no $defs".to_owned());
        };
        for artifact in &artifacts {
            assert!(
                !definitions.contains_key(artifact.type_name),
                "{} has a document and a definition",
                artifact.type_name
            );
        }
        let text = published
            .documents()
            .map(|(_, document)| document.to_string())
            .collect::<String>();
        for name in definitions.keys() {
            assert!(
                text.contains(&format!("#/$defs/{name}\"")),
                "{name} is defined but never referred to"
            );
        }
        fn titled_below_top(schema: &Value, top: bool, found: &mut Vec<String>) {
            if let Value::Object(object) = schema {
                if !top && let Some(Value::String(title)) = object.get("title") {
                    found.push(title.clone());
                }
                for (keyword, value) in object {
                    if keyword == "const" || keyword == "enum" {
                        continue;
                    }
                    match value {
                        Value::Object(members) if keyword == "$defs" => {
                            for member in members.values() {
                                titled_below_top(member, true, found);
                            }
                        }
                        _ => titled_below_top(value, false, found),
                    }
                }
            } else if let Value::Array(items) = schema {
                for item in items {
                    titled_below_top(item, false, found);
                }
            }
        }
        for (file_name, document) in published.documents() {
            let mut found = Vec::new();
            titled_below_top(document, true, &mut found);
            assert!(found.is_empty(), "{file_name} still inlines {found:?}");
        }
        Ok(())
    }

    #[test]
    fn a_titled_schema_that_is_not_its_type_is_refused() {
        let mut artifact = crate::schema_artifact::<crate::Reference>("reference.schema.json");
        artifact.schema["properties"]["type"] =
            json!({ "title": "ReferenceType", "type": "string" });
        assert!(publish_schema_artifacts(&[artifact]).is_err());
    }

    /// Why `pattern` is outside the portable subset every JSON Schema
    /// consumer's regex engine reads, ECMA-262 and RE2 alike: no lookaround,
    /// no backreference and no named group. None when it's inside.
    fn outside_the_portable_subset(pattern: &str) -> Option<&'static str> {
        let chars = pattern.chars().collect::<Vec<_>>();
        let mut in_class = false;
        let mut index = 0;
        while let Some(&char) = chars.get(index) {
            let next = |offset: usize| chars.get(index + offset).copied();
            match char {
                '\\' => {
                    match next(1) {
                        Some('1'..='9') => return Some("a backreference"),
                        Some('k') if next(2) == Some('<') => return Some("a named backreference"),
                        _ => {}
                    }
                    index += 2;
                    continue;
                }
                '[' if !in_class => in_class = true,
                ']' if in_class => in_class = false,
                '(' if !in_class && next(1) == Some('?') => match (next(2), next(3)) {
                    (Some('=' | '!'), _) => return Some("a lookahead"),
                    (Some('<'), Some('=' | '!')) => return Some("a lookbehind"),
                    (Some('<' | 'P'), _) => return Some("a named group"),
                    _ => {}
                },
                _ => {}
            }
            index += 1;
        }
        None
    }

    /// Each pattern in `schema`, at `pointer` in `file_name`, that is outside
    /// the portable subset: a `pattern`, and a `patternProperties` name. Only
    /// schema positions are read, so a literal value such as an example is
    /// never taken for a pattern.
    fn non_portable_patterns(
        schema: &Value,
        file_name: &str,
        pointer: &str,
        found: &mut Vec<String>,
    ) {
        let Value::Object(object) = schema else {
            return;
        };
        let at = |keyword: &str| {
            format!(
                "{pointer}/{}",
                keyword.replace('~', "~0").replace('/', "~1")
            )
        };
        let mut refuse = |pattern: &str, where_: String| {
            if let Some(why) = outside_the_portable_subset(pattern) {
                found.push(format!("{file_name}#{where_}: {why} in {pattern:?}"));
            }
        };
        if let Some(Value::String(pattern)) = object.get("pattern") {
            refuse(pattern, at("pattern"));
        }
        if let Some(Value::Object(properties)) = object.get("patternProperties") {
            for name in properties.keys() {
                refuse(
                    name,
                    format!(
                        "{}/{}",
                        at("patternProperties"),
                        name.replace('~', "~0").replace('/', "~1")
                    ),
                );
            }
        }
        for (keyword, value) in object {
            match value {
                Value::Array(items)
                    if SCHEMA_LIST_KEYWORDS.contains(&keyword.as_str()) || keyword == "items" =>
                {
                    for (position, item) in items.iter().enumerate() {
                        non_portable_patterns(
                            item,
                            file_name,
                            &format!("{}/{position}", at(keyword)),
                            found,
                        );
                    }
                }
                Value::Object(members) if SCHEMA_MAP_KEYWORDS.contains(&keyword.as_str()) => {
                    for (name, member) in members {
                        let member_at = format!(
                            "{}/{}",
                            at(keyword),
                            name.replace('~', "~0").replace('/', "~1")
                        );
                        non_portable_patterns(member, file_name, &member_at, found);
                    }
                }
                _ if SCHEMA_KEYWORDS.contains(&keyword.as_str()) => {
                    non_portable_patterns(value, file_name, &at(keyword), found);
                }
                _ => {}
            }
        }
    }

    /// A published schema is read by every consumer's own regex engine, and
    /// Go's RE2 and others parse no lookaround, backreference or named group,
    /// so no published pattern uses one.
    #[test]
    fn every_published_pattern_is_in_the_portable_subset() -> Result<(), String> {
        let published = publish_schema_artifacts(&generated_schema_artifacts())
            .map_err(|error| error.to_string())?;
        let mut found = Vec::new();
        for (file_name, document) in published.documents() {
            non_portable_patterns(document, file_name, "", &mut found);
        }
        assert!(
            found.is_empty(),
            "patterns outside the portable subset:\n{}",
            found.join("\n")
        );
        Ok(())
    }

    #[test]
    fn the_portable_subset_refuses_lookaround_backreferences_and_named_groups() {
        for (pattern, why) in [
            ("^(?!versions$)[a-z]+$", Some("a lookahead")),
            ("^(?=.{1,64}$)[a-z]+$", Some("a lookahead")),
            ("(?<!x)y", Some("a lookbehind")),
            ("(?<=x)y", Some("a lookbehind")),
            ("(a)\\1", Some("a backreference")),
            ("(?<word>a)\\k<word>", Some("a named group")),
            ("(?P<word>a)", Some("a named group")),
            ("^[a-z0-9](?:[a-z0-9-]{0,62}[a-z0-9])?$", None),
            ("^versions(/|$)|/versions$", None),
            ("^[(?!]+$", None),
            ("^\\(\\?!x\\)$", None),
        ] {
            assert_eq!(outside_the_portable_subset(pattern), why, "{pattern}");
        }
    }
}
