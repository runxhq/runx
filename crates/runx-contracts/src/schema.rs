//! Type-driven JSON Schema for runx contracts (Phase 1 of
//! `rust-contract-pipeline-inversion`).
//!
//! A contract type that derives [`RunxSchema`] emits its own wire-conformant
//! JSON Schema document, so the Rust type is the single source of truth and the
//! parallel TypeScript schema sources stay deleted. The emitted schema holds
//! every type it reaches inline, each under its type's `title`, with closed
//! string enums as `type: string` with `enum`, `additionalProperties: false`,
//! and the `$id` / `x-runx-schema` identity. Published, each of those types is
//! defined once and referred to (`schema_definitions`).
// Module rationale: the schema emitter keeps shared JSON Schema
// construction helpers and primitive type impls together so generated contract
// shapes are reviewable as one boundary.

use std::collections::BTreeMap;

use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

pub use runx_contracts_derive::RunxSchema;

/// JSON Schema keywords whose values contain named schemas.
pub const SCHEMA_MAP_KEYWORDS: &[&str] = &[
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
];
/// JSON Schema keywords whose values contain lists of schemas.
pub const SCHEMA_LIST_KEYWORDS: &[&str] = &["allOf", "anyOf", "oneOf", "prefixItems"];
/// JSON Schema keywords whose value is a schema.
pub const SCHEMA_KEYWORDS: &[&str] = &[
    "items",
    "additionalProperties",
    "unevaluatedProperties",
    "unevaluatedItems",
    "not",
    "if",
    "then",
    "else",
    "contains",
    "propertyNames",
    "additionalItems",
];

/// Deserialize a list whose items never repeat, refusing one listed twice.
/// Wire as `#[serde(deserialize_with = "crate::schema::deserialize_unique_items")]`
/// beside `#[runx_schema(unique_items)]`, so the schema says `uniqueItems`.
pub fn deserialize_unique_items<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + PartialEq + Serialize,
{
    let items = Vec::<T>::deserialize(deserializer)?;
    refuse_repeats::<T, D::Error>(&items)?;
    Ok(items)
}

/// [`deserialize_unique_items`] for an optional list.
pub fn deserialize_some_unique_items<'de, D, T>(deserializer: D) -> Result<Option<Vec<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + PartialEq + Serialize,
{
    let items = Option::<Vec<T>>::deserialize(deserializer)?;
    if let Some(items) = &items {
        refuse_repeats::<T, D::Error>(items)?;
    }
    Ok(items)
}

/// [`deserialize_some_unique_items`] for an optional list with bounds.
pub fn deserialize_some_unique_bounded_items<
    'de,
    D,
    T,
    const MIN_ITEMS: usize,
    const MAX_ITEMS: usize,
>(
    deserializer: D,
) -> Result<Option<BoundedVec<T, MIN_ITEMS, MAX_ITEMS>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + PartialEq + Serialize,
{
    let items = Option::<BoundedVec<T, MIN_ITEMS, MAX_ITEMS>>::deserialize(deserializer)?;
    if let Some(items) = &items {
        refuse_repeats::<T, D::Error>(items)?;
    }
    Ok(items)
}

fn refuse_repeats<T: PartialEq + Serialize, E: de::Error>(items: &[T]) -> Result<(), E> {
    for (index, item) in items.iter().enumerate() {
        if items[..index].contains(item) {
            let named = serde_json::to_string(item).unwrap_or_default();
            return Err(E::custom(format!(
                "{named} is listed twice; each item is listed once"
            )));
        }
    }
    Ok(())
}

/// `schema` saying its items never repeat, for a field marked
/// `#[runx_schema(unique_items)]`.
pub fn unique_items(mut schema: Value) -> Value {
    if let Value::Object(object) = &mut schema {
        object.insert("uniqueItems".to_owned(), Value::Bool(true));
    }
    schema
}

/// A type that can emit its own JSON Schema document.
pub trait RunxSchema {
    /// The inlined JSON Schema for this type: the one wire form Rust writes,
    /// so a record's digest is stable.
    fn json_schema() -> Value;

    /// The schema of what decoding this type accepts: its wire schema without
    /// the constraint that keeps a field's default off the wire, since a field
    /// omitted at its default decodes it written out as well, and without a
    /// document's identity, being a shape. An input is decoded, never digested
    /// in its wire form, so it offers this one.
    fn accepted_schema() -> Value {
        Self::json_schema()
    }

    /// Record this type's own schema under its name, then those of the named
    /// types it holds. A type without a name records only what it holds.
    fn named_schemas(_named: &mut NamedSchemas) {}
}

/// Every named contract type a schema reaches, by name, each with its own
/// schema: its description as its type states it, never as a field that holds
/// it restates it. Generated bindings declare one type for each.
pub type NamedSchemas = BTreeMap<&'static str, Value>;

/// Record `name`'s own schema once. Whether it was new: a type records what it
/// holds only the first time, so a type that holds itself ends.
pub fn record_named(
    named: &mut NamedSchemas,
    name: &'static str,
    schema: impl FnOnce() -> Value,
) -> bool {
    if named.contains_key(name) {
        return false;
    }
    named.insert(name, schema());
    true
}

/// One object property: its wire name, schema, and whether it is required.
pub struct Property {
    pub name: &'static str,
    pub schema: Value,
    pub required: bool,
}

impl Property {
    pub fn new(name: &'static str, schema: Value, required: bool) -> Self {
        Self {
            name,
            schema,
            required,
        }
    }
}

/// The top-level identity envelope a contract document carries.
///
/// A runx contract is `Runx { logical }`: a `schemas.runx.ai` `$id` derived
/// from the logical name and the `x-runx-schema` marker. A schema runx
/// publishes for another protocol, such as x402, is `External`: its own `$id`
/// and no runx marker.
pub enum Identity<'a> {
    /// Logical-name identity: `schemas.runx.ai` `$id`, `x-runx-schema` marker,
    /// and an injected optional `schema` const. The `$id` is `url` when given
    /// (for the few logical names whose canonical `$id` does not match the
    /// mechanical [`schema_id_url`] transform), otherwise derived.
    Runx {
        logical: &'a str,
        url: Option<&'a str>,
    },
    /// Another protocol's schema as runx publishes it: a bare `$id` with no
    /// `x-runx-schema` marker.
    External { url: &'a str },
}

/// Start a document with its top-level identity envelope, if any: `$schema`,
/// `$id`, and for [`Identity::Runx`] also `x-runx-schema`. Returns the logical
/// name of a [`Identity::Runx`] identity so object documents can inject their
/// optional `schema` discriminant; nested schemas pass `None` and start empty.
fn identity_envelope(identity: Option<Identity<'_>>) -> (Map<String, Value>, Option<&str>) {
    let mut schema = Map::new();
    let Some(identity) = identity else {
        return (schema, None);
    };
    schema.insert(
        "$schema".to_owned(),
        json!("https://json-schema.org/draft/2020-12/schema"),
    );
    match identity {
        Identity::Runx { logical, url } => {
            let id = url
                .map(str::to_owned)
                .unwrap_or_else(|| schema_id_url(logical));
            schema.insert("$id".to_owned(), json!(id));
            schema.insert("x-runx-schema".to_owned(), json!(logical));
            (schema, Some(logical))
        }
        Identity::External { url } => {
            schema.insert("$id".to_owned(), json!(url));
            (schema, None)
        }
    }
}

/// Assemble an object schema in the committed shape. When `identity` is set the
/// document carries the top-level envelope; nested objects pass `None`.
pub fn object_schema(
    properties: Vec<Property>,
    deny_unknown: bool,
    identity: Option<Identity<'_>>,
) -> Value {
    let mut required: Vec<Value> = Vec::new();
    let mut props = Map::new();
    for property in properties {
        if property.required {
            required.push(Value::String(property.name.to_owned()));
        }
        props.insert(property.name.to_owned(), property.schema);
    }

    // The schema names exactly the fields the type reads: a contract with a
    // `schema` discriminant declares it as a field, so none is injected.
    let (mut schema, _) = identity_envelope(identity);
    schema.insert("additionalProperties".to_owned(), json!(!deny_unknown));
    schema.insert("type".to_owned(), json!("object"));
    if !required.is_empty() {
        schema.insert("required".to_owned(), Value::Array(required));
    }
    schema.insert("properties".to_owned(), Value::Object(props));
    Value::Object(schema)
}

/// Assemble an object schema, merging any `#[serde(flatten)]` fields. Each
/// entry in `flattened` is the emitted object schema of a flattened field's
/// type; its `properties` and `required` entries are lifted into the parent, as
/// serde does on the wire. A flattened object's own `additionalProperties` and
/// identity keys are dropped (only the parent's `deny_unknown` and `identity`
/// apply). `flattened` entries that are not plain objects (e.g. a flattened
/// map) relax the parent to accept additional properties, matching serde's
/// open-ended flatten capture.
// Function rationale: flatten merging mirrors serde's object
// projection rules and is easier to audit as one schema-construction path.
pub fn object_schema_with_flatten(
    properties: Vec<Property>,
    flattened: Vec<Value>,
    deny_unknown: bool,
    identity: Option<Identity<'_>>,
) -> Value {
    let mut required: Vec<Value> = Vec::new();
    let mut props = Map::new();
    for property in properties {
        if property.required {
            required.push(Value::String(property.name.to_owned()));
        }
        props.insert(property.name.to_owned(), property.schema);
    }

    // A flattened map (or any non-object schema) captures arbitrary extra keys,
    // so the parent can no longer be closed.
    let mut deny_unknown = deny_unknown;
    for flat in flattened {
        let is_object = flat.get("type").and_then(Value::as_str) == Some("object");
        match flat.get("properties").and_then(Value::as_object) {
            Some(inner_props) if is_object => {
                let inner_required: Vec<&str> = flat
                    .get("required")
                    .and_then(Value::as_array)
                    .map(|items| items.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                for (name, schema) in inner_props {
                    if inner_required.contains(&name.as_str()) {
                        required.push(Value::String(name.clone()));
                    }
                    props.insert(name.clone(), schema.clone());
                }
            }
            _ => {
                // Non-object flatten (e.g. a `BTreeMap` capture) opens the
                // object to additional properties.
                deny_unknown = false;
            }
        }
    }

    let (mut schema, _) = identity_envelope(identity);
    schema.insert("additionalProperties".to_owned(), json!(!deny_unknown));
    schema.insert("type".to_owned(), json!("object"));
    if !required.is_empty() {
        schema.insert("required".to_owned(), Value::Array(required));
    }
    schema.insert("properties".to_owned(), Value::Object(props));
    Value::Object(schema)
}

/// Assemble an open-map ("dictionary") document in the committed shape: an
/// object whose values all match `value_schema`, rendered with the committed
/// `patternProperties: { "^(.*)$": <value schema> }` form. When `identity` is
/// set the document carries the top-level envelope (the `output.schema.json`
/// document is a bare-`$id` map of this kind). No `additionalProperties` and no
/// injected `schema` discriminant are emitted; the pattern alone constrains the
/// values.
pub fn object_map_schema(value_schema: Value, identity: Option<Identity<'_>>) -> Value {
    let (mut schema, _) = identity_envelope(identity);
    schema.insert("type".to_owned(), json!("object"));
    schema.insert(
        "patternProperties".to_owned(),
        json!({ "^(.*)$": value_schema }),
    );
    Value::Object(schema)
}

/// A closed string enum: `{ "enum": [...], "type": "string" }`, optionally
/// carrying a top-level identity envelope (the `$schema`, `$id`, and for
/// [`Identity::Runx`] also `x-runx-schema` keys). One `enum` keyword names the
/// whole value set, so code generators read a typed enum instead of a union of
/// single-value subschemas.
pub fn string_enum(variants: &[&str], identity: Option<Identity<'_>>) -> Value {
    let (mut schema, _) = identity_envelope(identity);
    schema.insert("type".to_owned(), json!("string"));
    schema.insert("enum".to_owned(), json!(variants));
    Value::Object(schema)
}

/// An `anyOf` union of variant subschemas carrying a top-level identity
/// envelope. Used by data-carrying enums that are themselves a contract
/// document (e.g. the `runx.ai/spec` documents emitted as a bare-`$id`
/// `anyOf`). The identity keys (`$schema`, `$id`, and for [`Identity::Runx`]
/// also `x-runx-schema`) sit alongside the `anyOf`. Unlike [`object_schema`],
/// no injected `schema` discriminant property is added: the union variants own
/// their own shape.
pub fn any_of_with_identity(variants: Vec<Value>, identity: Option<Identity<'_>>) -> Value {
    let (mut schema, _) = identity_envelope(identity);
    schema.insert("anyOf".to_owned(), Value::Array(variants));
    Value::Object(schema)
}

/// A required-but-nullable property schema: the inner type's schema unioned with
/// `null`. Matches the committed shape for an `Option<T>` field that has no
/// `skip_serializing_if` (it must be present on the wire but may be `null`):
/// `{ "anyOf": [<T schema>, { "type": "null" }] }`.
pub fn nullable(inner: Value) -> Value {
    json!({ "anyOf": [inner, { "type": "null" }] })
}

/// `schema` with its `title` set to the name of the contract type it is
/// generated from, which generated bindings give the shape too.
pub fn titled(mut schema: Value, title: &str) -> Value {
    if let Value::Object(object) = &mut schema {
        object.insert("title".to_owned(), Value::String(title.to_owned()));
    }
    schema
}

/// `schema` with its `description` set to what the contract's doc comment
/// says of it.
pub fn described(mut schema: Value, description: &str) -> Value {
    if let Value::Object(object) = &mut schema {
        object.insert(
            "description".to_owned(),
            Value::String(description.to_owned()),
        );
    }
    schema
}

/// The omission predicate for a field left off the wire at its type's default.
/// Wire as `#[serde(default, skip_serializing_if = "crate::schema::is_default")]`;
/// the schema then excludes that default from the field's present form.
pub fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

/// The omission predicate for a `bool` field that defaults to `true` and is
/// left off the wire while true.
#[allow(clippy::trivially_copy_pass_by_ref)]
pub fn is_true(value: &bool) -> bool {
    *value
}

/// A field's schema when present, for a field omitted at its type's default.
/// The schema admits exactly the wire form Rust writes: the omitted value can
/// never appear explicitly.
pub fn present_unless_default<T: Default + Serialize>(schema: Value) -> Value {
    match serde_json::to_value(T::default()) {
        Ok(omitted) => present_unless(schema, &omitted),
        Err(_) => schema,
    }
}

/// A field's schema when present, for a `bool` omitted while `true`.
pub fn present_unless_true(schema: Value) -> Value {
    present_unless(schema, &Value::Bool(true))
}

fn present_unless(mut schema: Value, omitted: &Value) -> Value {
    let Some(object) = schema.as_object_mut() else {
        return schema;
    };
    // The present form admits less than the type does, so it is not the type.
    object.shift_remove("title");
    match omitted {
        Value::Array(items) if items.is_empty() => {
            object.insert("minItems".to_owned(), json!(1));
        }
        Value::Object(fields) if fields.is_empty() => {
            object.insert("minProperties".to_owned(), json!(1));
        }
        Value::Bool(omitted) => {
            object.insert("const".to_owned(), json!(!omitted));
        }
        Value::String(_) if object.get("enum").is_some_and(Value::is_array) => {
            if let Some(Value::Array(variants)) = object.get_mut("enum") {
                variants.retain(|variant| variant != omitted);
            }
        }
        _ => {
            object.insert("not".to_owned(), json!({ "const": omitted }));
        }
    }
    schema
}

/// An externally-tagged data variant: a single-key object `{ "<tag>": <inner> }`
/// where the key is the variant's wire name and the value is its payload schema.
/// Matches serde's default (externally-tagged) struct/tuple-variant encoding.
pub fn externally_tagged_variant(tag: &'static str, inner: Value) -> Value {
    object_schema(vec![Property::new(tag, inner, true)], true, None)
}

/// A single string literal leaf: `{ "const": <s>, "type": "string" }`.
pub fn const_string(value: &str) -> Value {
    json!({ "const": value, "type": "string" })
}

/// Map a logical schema name (`runx.reference.v1`) to its canonical `$id` URL
/// (`https://schemas.runx.ai/runx/reference/v1.json`). Each dot-delimited
/// segment is path-joined with `/`, and underscores within a segment become
/// hyphens (`runx.credential_delivery.profile.v1` ->
/// `.../runx/credential-delivery/profile/v1.json`).
pub fn schema_id_url(logical: &str) -> String {
    let path = logical
        .split('.')
        .map(|segment| segment.replace('_', "-"))
        .collect::<Vec<_>>()
        .join("/");
    format!("https://schemas.runx.ai/{path}.json")
}

impl RunxSchema for String {
    fn json_schema() -> Value {
        json!({ "type": "string" })
    }
}

impl RunxSchema for bool {
    fn json_schema() -> Value {
        json!({ "type": "boolean" })
    }
}

impl RunxSchema for f64 {
    fn json_schema() -> Value {
        json!({ "type": "number" })
    }
}

macro_rules! integer_schema {
    ($($ty:ty),+) => {
        $(impl RunxSchema for $ty {
            fn json_schema() -> Value {
                json!({ "type": "integer" })
            }
        })+
    };
}
integer_schema!(i8, i16, i32, i64, isize);

/// An unsigned integer: the reader refuses a negative one, so the schema does.
macro_rules! unsigned_schema {
    ($($ty:ty),+) => {
        $(impl RunxSchema for $ty {
            fn json_schema() -> Value {
                json!({ "type": "integer", "minimum": 0 })
            }
        })+
    };
}
unsigned_schema!(u8, u16, u32, u64, usize);

impl RunxSchema for std::num::NonZeroU64 {
    fn json_schema() -> Value {
        json!({ "type": "integer", "minimum": 1 })
    }
}

impl<T: RunxSchema> RunxSchema for Vec<T> {
    fn json_schema() -> Value {
        json!({ "type": "array", "items": T::json_schema() })
    }

    fn accepted_schema() -> Value {
        json!({ "type": "array", "items": T::accepted_schema() })
    }

    fn named_schemas(named: &mut NamedSchemas) {
        T::named_schemas(named);
    }
}

/// A non-empty array (`minItems: 1`) for contract fields where an empty list
/// would erase the proof-bearing edge the record exists to carry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct NonEmptyVec<T>(Vec<T>);

impl<T> NonEmptyVec<T> {
    pub fn new(value: Vec<T>) -> Option<Self> {
        if value.is_empty() {
            None
        } else {
            Some(Self(value))
        }
    }

    pub fn as_slice(&self) -> &[T] {
        &self.0
    }

    pub fn into_vec(self) -> Vec<T> {
        self.0
    }
}

impl<T> From<Vec<T>> for NonEmptyVec<T> {
    fn from(value: Vec<T>) -> Self {
        debug_assert!(
            !value.is_empty(),
            "NonEmptyVec::from received an empty outbound value"
        );
        Self(value)
    }
}

impl<T> std::ops::Deref for NonEmptyVec<T> {
    type Target = [T];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<'de, T> Deserialize<'de> for NonEmptyVec<T>
where
    T: Deserialize<'de>,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = Vec::<T>::deserialize(deserializer)?;
        Self::new(value)
            .ok_or_else(|| serde::de::Error::custom("array must contain at least one item"))
    }
}

impl<T: RunxSchema> RunxSchema for NonEmptyVec<T> {
    fn json_schema() -> Value {
        non_empty(Vec::<T>::json_schema())
    }

    fn accepted_schema() -> Value {
        non_empty(Vec::<T>::accepted_schema())
    }

    fn named_schemas(named: &mut NamedSchemas) {
        T::named_schemas(named);
    }
}

/// An array schema that takes at least one item.
fn non_empty(mut schema: Value) -> Value {
    if let Some(object) = schema.as_object_mut() {
        object.insert("minItems".to_owned(), json!(1));
    }
    schema
}

impl<T: RunxSchema> RunxSchema for Option<T> {
    fn json_schema() -> Value {
        T::json_schema()
    }

    fn accepted_schema() -> Value {
        T::accepted_schema()
    }

    fn named_schemas(named: &mut NamedSchemas) {
        T::named_schemas(named);
    }
}

impl<T: RunxSchema> RunxSchema for Box<T> {
    fn json_schema() -> Value {
        T::json_schema()
    }

    fn accepted_schema() -> Value {
        T::accepted_schema()
    }

    fn named_schemas(named: &mut NamedSchemas) {
        T::named_schemas(named);
    }
}

/// A map key type. Validated key types constrain the emitted object's
/// property names with their grammar.
pub trait SchemaMapKey {
    const PATTERN: Option<&'static str>;
    /// A pattern no key matches, said as a `not` beside `PATTERN`.
    const RESERVED: Option<&'static str> = None;
}

impl SchemaMapKey for String {
    const PATTERN: Option<&'static str> = None;
}

impl<K: SchemaMapKey, T: RunxSchema> RunxSchema for BTreeMap<K, T> {
    fn json_schema() -> Value {
        map_schema::<K>(T::json_schema())
    }

    fn accepted_schema() -> Value {
        map_schema::<K>(T::accepted_schema())
    }

    fn named_schemas(named: &mut NamedSchemas) {
        T::named_schemas(named);
    }
}

/// A map that keeps the order its entries were written in says the same
/// schema as a sorted one: order is not part of what a JSON object accepts.
impl<K: SchemaMapKey, T: RunxSchema> RunxSchema for indexmap::IndexMap<K, T> {
    fn json_schema() -> Value {
        map_schema::<K>(T::json_schema())
    }

    fn accepted_schema() -> Value {
        map_schema::<K>(T::accepted_schema())
    }

    fn named_schemas(named: &mut NamedSchemas) {
        T::named_schemas(named);
    }
}

/// An object whose keys are `K`s and whose values each take `value`.
fn map_schema<K: SchemaMapKey>(value: Value) -> Value {
    let Some(pattern) = K::PATTERN else {
        return json!({ "type": "object", "additionalProperties": value });
    };
    let mut names = json!({ "pattern": pattern });
    if let Some(reserved) = K::RESERVED {
        names["not"] = json!({ "pattern": reserved });
    }
    json!({
        "type": "object",
        "propertyNames": names,
        "additionalProperties": value,
    })
}

/// A non-empty string (`minLength: 1`), the ubiquitous contract constraint. It
/// validates on deserialization so an empty value cannot cross the wire
/// boundary, and emits `{ minLength: 1, type: string }`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct NonEmptyString(String);

impl NonEmptyString {
    /// Construct from any string-like, returning `None` for an empty value.
    pub fn new(value: impl Into<String>) -> Option<Self> {
        let value = value.into();
        if value.is_empty() {
            None
        } else {
            Some(Self(value))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

// Infallible wraps for ergonomics: the wire-in guarantee (non-empty) is
// enforced on deserialization, where untrusted input crosses the boundary.
impl From<String> for NonEmptyString {
    fn from(value: String) -> Self {
        debug_assert!(
            !value.is_empty(),
            "NonEmptyString::from received an empty outbound value"
        );
        Self(value)
    }
}

impl From<&str> for NonEmptyString {
    fn from(value: &str) -> Self {
        debug_assert!(
            !value.is_empty(),
            "NonEmptyString::from received an empty outbound value"
        );
        Self(value.to_owned())
    }
}

impl PartialEq<String> for NonEmptyString {
    fn eq(&self, other: &String) -> bool {
        &self.0 == other
    }
}

impl PartialEq<&str> for NonEmptyString {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl PartialEq<NonEmptyString> for String {
    fn eq(&self, other: &NonEmptyString) -> bool {
        self == &other.0
    }
}

impl PartialEq<NonEmptyString> for str {
    fn eq(&self, other: &NonEmptyString) -> bool {
        self == other.0.as_str()
    }
}

impl std::ops::Deref for NonEmptyString {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for NonEmptyString {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for NonEmptyString {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl PartialEq<str> for NonEmptyString {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl<'de> Deserialize<'de> for NonEmptyString {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(value).ok_or_else(|| serde::de::Error::custom("string must be non-empty"))
    }
}

impl RunxSchema for NonEmptyString {
    fn json_schema() -> Value {
        json!({ "minLength": 1, "type": "string" })
    }
}

/// A non-empty string with a contract-visible maximum length.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct BoundedString<const MAX_LENGTH: usize>(String);

impl<const MAX_LENGTH: usize> BoundedString<MAX_LENGTH> {
    pub fn new(value: impl Into<String>) -> Option<Self> {
        let value = value.into();
        (!value.is_empty() && value.chars().count() <= MAX_LENGTH).then_some(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de, const MAX_LENGTH: usize> Deserialize<'de> for BoundedString<MAX_LENGTH> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(value).ok_or_else(|| {
            de::Error::custom(format!(
                "string length must be between 1 and {MAX_LENGTH} characters"
            ))
        })
    }
}

impl<const MAX_LENGTH: usize> RunxSchema for BoundedString<MAX_LENGTH> {
    fn json_schema() -> Value {
        json!({ "minLength": 1, "maxLength": MAX_LENGTH, "type": "string" })
    }
}

/// An array whose inclusive item bounds are enforced on the wire and emitted
/// into the same JSON Schema inspected by operators and agents.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct BoundedVec<T, const MIN_ITEMS: usize, const MAX_ITEMS: usize>(Vec<T>);

impl<T, const MIN_ITEMS: usize, const MAX_ITEMS: usize> BoundedVec<T, MIN_ITEMS, MAX_ITEMS> {
    pub fn new(value: Vec<T>) -> Option<Self> {
        (MIN_ITEMS..=MAX_ITEMS)
            .contains(&value.len())
            .then_some(Self(value))
    }
}

impl<T, const MIN_ITEMS: usize, const MAX_ITEMS: usize> std::ops::Deref
    for BoundedVec<T, MIN_ITEMS, MAX_ITEMS>
{
    type Target = [T];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<'de, T, const MIN_ITEMS: usize, const MAX_ITEMS: usize> Deserialize<'de>
    for BoundedVec<T, MIN_ITEMS, MAX_ITEMS>
where
    T: Deserialize<'de>,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = Vec::<T>::deserialize(deserializer)?;
        Self::new(value).ok_or_else(|| {
            de::Error::custom(format!(
                "array length must be between {MIN_ITEMS} and {MAX_ITEMS} items"
            ))
        })
    }
}

impl<T: RunxSchema, const MIN_ITEMS: usize, const MAX_ITEMS: usize> RunxSchema
    for BoundedVec<T, MIN_ITEMS, MAX_ITEMS>
{
    fn json_schema() -> Value {
        bounded_array::<MIN_ITEMS, MAX_ITEMS>(T::json_schema())
    }

    fn accepted_schema() -> Value {
        bounded_array::<MIN_ITEMS, MAX_ITEMS>(T::accepted_schema())
    }

    fn named_schemas(named: &mut NamedSchemas) {
        T::named_schemas(named);
    }
}

/// An unsigned integer whose inclusive bounds are enforced on the wire and
/// emitted into the same JSON Schema inspected by operators and agents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct BoundedU64<const MIN: u64, const MAX: u64>(u64);

impl<const MIN: u64, const MAX: u64> BoundedU64<MIN, MAX> {
    pub fn new(value: u64) -> Option<Self> {
        (MIN..=MAX).contains(&value).then_some(Self(value))
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl<'de, const MIN: u64, const MAX: u64> Deserialize<'de> for BoundedU64<MIN, MAX> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = u64::deserialize(deserializer)?;
        Self::new(value)
            .ok_or_else(|| de::Error::custom(format!("integer must be between {MIN} and {MAX}")))
    }
}

impl<const MIN: u64, const MAX: u64> RunxSchema for BoundedU64<MIN, MAX> {
    fn json_schema() -> Value {
        json!({ "type": "integer", "minimum": MIN, "maximum": MAX })
    }
}

/// A boolean that is always `false`: a packet's statement that something did
/// not happen, which the reader refuses to see claimed otherwise.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct False;

impl Serialize for False {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_bool(false)
    }
}

impl<'de> Deserialize<'de> for False {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        if bool::deserialize(deserializer)? {
            return Err(de::Error::custom("value must be false"));
        }
        Ok(Self)
    }
}

impl RunxSchema for False {
    fn json_schema() -> Value {
        json!({ "const": false })
    }
}

/// An array of `MIN_ITEMS` to `MAX_ITEMS` items, each taking `items`.
fn bounded_array<const MIN_ITEMS: usize, const MAX_ITEMS: usize>(items: Value) -> Value {
    json!({
        "type": "array",
        "minItems": MIN_ITEMS,
        "maxItems": MAX_ITEMS,
        "items": items,
    })
}

/// The ISO-8601 datetime pattern the contracts commit to (`...Z`, optional
/// fractional seconds).
pub const ISO_DATETIME_PATTERN: &str = r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z$";

/// A non-empty ISO-8601 datetime string. Emits `{ minLength: 1, pattern, type }`.
/// Validation of the pattern itself stays at the schema layer (the wire
/// contract); this newtype only guarantees non-emptiness in Rust.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct IsoDateTime(String);

impl IsoDateTime {
    /// `value`, when it is an instant in the one form a contract writes:
    /// `YYYY-MM-DDTHH:MM:SS`, optional fractional seconds, then `Z`.
    pub fn new(value: impl Into<String>) -> Option<Self> {
        let value = value.into();
        is_iso_datetime(&value).then_some(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for IsoDateTime {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for IsoDateTime {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl std::ops::Deref for IsoDateTime {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for IsoDateTime {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl PartialEq<String> for IsoDateTime {
    fn eq(&self, other: &String) -> bool {
        &self.0 == other
    }
}

impl PartialEq<&str> for IsoDateTime {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl PartialEq<str> for IsoDateTime {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<IsoDateTime> for String {
    fn eq(&self, other: &IsoDateTime) -> bool {
        self == &other.0
    }
}

impl PartialEq<IsoDateTime> for str {
    fn eq(&self, other: &IsoDateTime) -> bool {
        self == other.0.as_str()
    }
}

impl std::fmt::Display for IsoDateTime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for IsoDateTime {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(value).ok_or_else(|| {
            serde::de::Error::custom("datetime must be YYYY-MM-DDTHH:MM:SS[.fraction]Z")
        })
    }
}

/// Whether `value` matches [`ISO_DATETIME_PATTERN`], read without a regex.
fn is_iso_datetime(value: &str) -> bool {
    let bytes = value.as_bytes();
    let digits = |from: usize, to: usize| {
        bytes
            .get(from..to)
            .is_some_and(|run| run.iter().all(u8::is_ascii_digit))
    };
    let at = |index: usize, byte: u8| bytes.get(index) == Some(&byte);
    let stamp = digits(0, 4)
        && at(4, b'-')
        && digits(5, 7)
        && at(7, b'-')
        && digits(8, 10)
        && at(10, b'T')
        && digits(11, 13)
        && at(13, b':')
        && digits(14, 16)
        && at(16, b':')
        && digits(17, 19);
    stamp
        && match bytes.get(19..) {
            Some([b'Z']) => true,
            Some([b'.', fraction @ .., b'Z']) => {
                !fraction.is_empty() && fraction.iter().all(u8::is_ascii_digit)
            }
            _ => false,
        }
}

impl RunxSchema for IsoDateTime {
    fn json_schema() -> Value {
        json!({ "minLength": 1, "pattern": ISO_DATETIME_PATTERN, "type": "string" })
    }
}

/// The calendar date pattern the contracts commit to, `YYYY-MM-DD`.
pub const ISO_DATE_PATTERN: &str = r"^\d{4}-\d{2}-\d{2}$";

/// A calendar date, `YYYY-MM-DD`, that exists: `2026-02-30` is no date.
/// Emits `{ format: date, pattern, type }`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct IsoDate(String);

impl IsoDate {
    /// `value`, when it is a calendar date in the one form a contract
    /// writes, `YYYY-MM-DD`.
    pub fn new(value: impl Into<String>) -> Option<Self> {
        let value = value.into();
        is_iso_date(&value).then_some(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::ops::Deref for IsoDate {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for IsoDate {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for IsoDate {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(value)
            .ok_or_else(|| serde::de::Error::custom("a date must be a calendar date, YYYY-MM-DD"))
    }
}

impl RunxSchema for IsoDate {
    fn json_schema() -> Value {
        json!({ "format": "date", "pattern": ISO_DATE_PATTERN, "type": "string" })
    }
}

/// Whether `value` is `YYYY-MM-DD` and names a day its month has.
fn is_iso_date(value: &str) -> bool {
    let bytes = value.as_bytes();
    let number = |from: usize, to: usize| {
        bytes
            .get(from..to)
            .filter(|run| run.iter().all(u8::is_ascii_digit))
            .map(|run| {
                run.iter()
                    .fold(0_u32, |total, digit| total * 10 + u32::from(digit - b'0'))
            })
    };
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let (Some(year), Some(month), Some(day)) = (number(0, 4), number(5, 7), number(8, 10)) else {
        return false;
    };
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&day)
}

#[cfg(test)]
mod tests {
    use super::{IsoDate, IsoDateTime, RunxSchema};

    /// A list whose items never repeat: decoding refuses a duplicate, and its
    /// schema says `uniqueItems`, in both the wire and the accepted form.
    #[derive(Debug, serde::Deserialize, super::RunxSchema)]
    #[serde(deny_unknown_fields)]
    struct Listed {
        #[serde(default, deserialize_with = "super::deserialize_unique_items")]
        #[runx_schema(unique_items)]
        names: Vec<String>,
        #[serde(default, deserialize_with = "super::deserialize_some_unique_items")]
        #[runx_schema(unique_items)]
        maybe: Option<Vec<String>>,
        plain: Option<Vec<String>>,
    }

    #[test]
    fn a_unique_list_refuses_a_duplicate_and_its_schema_says_so() {
        for schema in [Listed::json_schema(), Listed::accepted_schema()] {
            assert_eq!(
                schema["properties"]["names"]["uniqueItems"],
                serde_json::json!(true),
                "{schema}"
            );
            assert_eq!(
                schema["properties"]["maybe"]["uniqueItems"],
                serde_json::json!(true),
                "{schema}"
            );
            assert!(
                schema["properties"]["plain"].get("uniqueItems").is_none(),
                "{schema}"
            );
        }
        let read = |value: serde_json::Value| serde_json::from_value::<Listed>(value);
        let listed = read(serde_json::json!({"names": ["a", "b"], "maybe": ["a"], "plain": null}))
            .map_err(|error| error.to_string());
        assert_eq!(
            listed.map(|listed| (listed.names, listed.maybe, listed.plain)),
            Ok((
                vec!["a".to_owned(), "b".to_owned()],
                Some(vec!["a".to_owned()]),
                None
            ))
        );
        assert!(read(serde_json::json!({"names": ["a", "a"], "plain": null})).is_err());
        assert!(read(serde_json::json!({"maybe": ["b", "b"], "plain": null})).is_err());
        assert!(read(serde_json::json!({"plain": ["c", "c"]})).is_ok());
    }

    #[test]
    fn a_datetime_is_read_only_in_its_one_form() {
        for valid in ["2026-10-12T01:02:03Z", "2026-10-12T01:02:03.456Z"] {
            assert!(IsoDateTime::new(valid).is_some(), "{valid}");
            assert!(
                serde_json::from_value::<IsoDateTime>(valid.into()).is_ok(),
                "{valid}"
            );
        }
        for invalid in [
            "",
            "tomorrow",
            "2026-10-12",
            "2026-10-12T01:02:03",
            "2026-10-12T01:02:03+00:00",
            "2026-10-12T01:02:03.Z",
            "2026-10-12 01:02:03Z",
        ] {
            assert!(IsoDateTime::new(invalid).is_none(), "{invalid}");
            assert!(
                serde_json::from_value::<IsoDateTime>(invalid.into()).is_err(),
                "{invalid}"
            );
        }
    }

    /// A date is `YYYY-MM-DD`, and a day its month has.
    #[test]
    fn a_date_is_a_calendar_day_in_its_one_form() {
        for valid in ["2026-11-10", "2028-02-29", "2000-02-29", "2026-12-31"] {
            assert!(IsoDate::new(valid).is_some(), "{valid}");
            assert!(
                serde_json::from_value::<IsoDate>(valid.into()).is_ok(),
                "{valid}"
            );
        }
        for invalid in [
            "",
            "next week",
            "2026-02-30",
            "2026-02-29",
            "1900-02-29",
            "2026-13-01",
            "2026-00-10",
            "2026-11-00",
            "2026-11-10T00:00:00Z",
            "2026-1-10",
            "+026-11-10",
        ] {
            assert!(IsoDate::new(invalid).is_none(), "{invalid}");
            assert!(
                serde_json::from_value::<IsoDate>(invalid.into()).is_err(),
                "{invalid}"
            );
        }
    }
}
