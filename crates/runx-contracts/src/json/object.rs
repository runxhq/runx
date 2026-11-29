//! The JSON object: named fields in the order they were written.

use std::fmt;
use std::ops::{Deref, DerefMut};

use indexmap::map::{IntoIter, IntoKeys, IntoValues, Iter, IterMut};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::JsonValue;
use crate::Fields;
use crate::schema::{NamedSchemas, RunxSchema};

/// A JSON object: its fields as [`Fields`], each kept in the order it was
/// written at every depth, with no call that moves one. Two objects are equal
/// when they hold the same fields, in any order, and
/// [`crate::canonical_json`] writes keys sorted whatever order they are held
/// in, so a digest, a receipt and a signature never depend on it.
///
/// The fields sit behind one pointer, so a [`JsonValue`] is no larger for
/// holding an object.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JsonObject(Box<Fields<JsonValue>>);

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

    /// The value at the JSON pointer `pointer` in this object (RFC 6901):
    /// `/a/0` is the first item of its field `a`. The object is no value it
    /// holds, so `""` points at nothing.
    #[must_use]
    pub fn pointer(&self, pointer: &str) -> Option<&JsonValue> {
        let mut tokens = pointer.strip_prefix('/')?.split('/');
        let first = tokens.next()?.replace("~1", "/").replace("~0", "~");
        super::pointed(self.get(&first)?, tokens)
    }

    pub fn into_keys(self) -> IntoKeys<String, JsonValue> {
        (*self.0).into_keys()
    }

    pub fn into_values(self) -> IntoValues<String, JsonValue> {
        (*self.0).into_values()
    }
}

impl Deref for JsonObject {
    type Target = Fields<JsonValue>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Fields have no call that moves one, so changing them can't lose the order.
impl DerefMut for JsonObject {
    fn deref_mut(&mut self) -> &mut Self::Target {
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

/// Each field set as [`Fields::insert`] sets it.
impl Extend<(String, JsonValue)> for JsonObject {
    fn extend<I: IntoIterator<Item = (String, JsonValue)>>(&mut self, fields: I) {
        self.0.extend(fields);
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
        Fields::<JsonValue>::json_schema()
    }

    fn accepted_schema() -> Value {
        Fields::<JsonValue>::accepted_schema()
    }

    fn named_schemas(named: &mut NamedSchemas) {
        Fields::<JsonValue>::named_schemas(named);
    }
}
