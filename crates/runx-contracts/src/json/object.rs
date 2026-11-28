//! The JSON object: named fields in the order they were written.

use std::fmt;
use std::ops::{Deref, DerefMut};

use indexmap::IndexMap;
use indexmap::map::{IntoIter, IntoKeys, IntoValues, Iter, IterMut};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::JsonValue;
use crate::schema::{NamedSchemas, RunxSchema};

type Fields = IndexMap<String, JsonValue>;

/// A JSON object. Its fields stay in the order they were written in: the
/// order a skill's YAML, a tool's result, a model's answer or the code that
/// built it gave them, at every depth, through every parse, store and
/// serialization. That order is what a model reads, so nothing may sort it.
///
/// Two objects are equal when they hold the same fields, in any order, and
/// [`crate::canonical_json`] writes keys sorted whatever order they are held
/// in, so a digest, a receipt and a signature never depend on it. Take a
/// field out with `shift_remove`, which keeps the others in place; the
/// removals and sorts that would lose the order are refused by `clippy.toml`.
///
/// The fields sit behind one pointer, so a [`JsonValue`] is no larger for
/// holding an object.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JsonObject(Box<Fields>);

impl JsonObject {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_capacity(fields: usize) -> Self {
        Self(Box::new(Fields::with_capacity(fields)))
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Set a field. One already there keeps its place; a new one goes last.
    pub fn insert(&mut self, name: String, value: JsonValue) -> Option<JsonValue> {
        self.0.insert(name, value)
    }

    pub fn into_keys(self) -> IntoKeys<String, JsonValue> {
        (*self.0).into_keys()
    }

    pub fn into_values(self) -> IntoValues<String, JsonValue> {
        (*self.0).into_values()
    }
}

impl Deref for JsonObject {
    type Target = Fields;

    fn deref(&self) -> &Fields {
        &self.0
    }
}

impl DerefMut for JsonObject {
    fn deref_mut(&mut self) -> &mut Fields {
        &mut self.0
    }
}

impl fmt::Debug for JsonObject {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl<const N: usize> From<[(String, JsonValue); N]> for JsonObject {
    fn from(fields: [(String, JsonValue); N]) -> Self {
        Self(Box::new(Fields::from(fields)))
    }
}

impl FromIterator<(String, JsonValue)> for JsonObject {
    fn from_iter<I: IntoIterator<Item = (String, JsonValue)>>(fields: I) -> Self {
        Self(Box::new(Fields::from_iter(fields)))
    }
}

impl IntoIterator for JsonObject {
    type Item = (String, JsonValue);
    type IntoIter = IntoIter<String, JsonValue>;

    fn into_iter(self) -> Self::IntoIter {
        (*self.0).into_iter()
    }
}

impl<'a> IntoIterator for &'a JsonObject {
    type Item = (&'a String, &'a JsonValue);
    type IntoIter = Iter<'a, String, JsonValue>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<'a> IntoIterator for &'a mut JsonObject {
    type Item = (&'a String, &'a mut JsonValue);
    type IntoIter = IterMut<'a, String, JsonValue>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter_mut()
    }
}

impl RunxSchema for JsonObject {
    fn json_schema() -> Value {
        Fields::json_schema()
    }

    fn accepted_schema() -> Value {
        Fields::accepted_schema()
    }

    fn named_schemas(named: &mut NamedSchemas) {
        Fields::named_schemas(named);
    }
}
