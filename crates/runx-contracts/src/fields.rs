//! Named entries in the order they were written.
#![expect(
    clippy::disallowed_types,
    reason = "Fields is the one map that holds its entries in order; every other is built on it"
)]

use std::fmt;
use std::ops::Deref;

use indexmap::IndexMap;
use indexmap::map::{IntoIter, IntoKeys, IntoValues, Iter, IterMut, ValuesMut};
use serde::{Deserialize, Serialize};

/// Named entries, each kept in the order it was written: the order a skill's
/// YAML, a tool's result, a model's answer or the code that built them gave
/// them, through every parse, store and serialization. That order is what a
/// model reads, so nothing may change it.
///
/// It has no call that moves an entry. One set again keeps its place, a new
/// one goes last, and one taken out leaves the others where they were. Its
/// entries are read through the map they are kept in, and changed only by its
/// own calls. Two are equal when they hold the same entries, in any order.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Fields<V>(IndexMap<String, V>);

impl<V> Fields<V> {
    #[must_use]
    pub fn new() -> Self {
        Self(IndexMap::new())
    }

    #[must_use]
    pub fn with_capacity(entries: usize) -> Self {
        Self(IndexMap::with_capacity(entries))
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Set an entry. One already there keeps its place; a new one goes last.
    pub fn insert(&mut self, name: String, value: V) -> Option<V> {
        self.0.insert(name, value)
    }

    /// The entry `name`, set first to what `value` gives where it isn't
    /// there, which puts it last.
    pub fn get_or_insert_with(&mut self, name: String, value: impl FnOnce() -> V) -> &mut V {
        self.0.entry(name).or_insert_with(value)
    }

    /// Take an entry out. The others keep their places.
    pub fn shift_remove(&mut self, name: &str) -> Option<V> {
        self.0.shift_remove(name)
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// Keep the entries `keep` holds to, in their places.
    pub fn retain(&mut self, keep: impl FnMut(&String, &mut V) -> bool) {
        self.0.retain(keep);
    }

    pub fn get_mut(&mut self, name: &str) -> Option<&mut V> {
        self.0.get_mut(name)
    }

    pub fn iter_mut(&mut self) -> IterMut<'_, String, V> {
        self.0.iter_mut()
    }

    pub fn values_mut(&mut self) -> ValuesMut<'_, String, V> {
        self.0.values_mut()
    }

    pub fn into_keys(self) -> IntoKeys<String, V> {
        self.0.into_keys()
    }

    pub fn into_values(self) -> IntoValues<String, V> {
        self.0.into_values()
    }
}

impl<V> Default for Fields<V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<V> Deref for Fields<V> {
    type Target = IndexMap<String, V>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<V: fmt::Debug> fmt::Debug for Fields<V> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl<V, const N: usize> From<[(String, V); N]> for Fields<V> {
    fn from(entries: [(String, V); N]) -> Self {
        Self(IndexMap::from(entries))
    }
}

impl<V> FromIterator<(String, V)> for Fields<V> {
    fn from_iter<I: IntoIterator<Item = (String, V)>>(entries: I) -> Self {
        Self(IndexMap::from_iter(entries))
    }
}

/// Each entry set as [`Fields::insert`] sets it.
impl<V> Extend<(String, V)> for Fields<V> {
    fn extend<I: IntoIterator<Item = (String, V)>>(&mut self, entries: I) {
        self.0.extend(entries);
    }
}

impl<V> IntoIterator for Fields<V> {
    type Item = (String, V);
    type IntoIter = IntoIter<String, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl<'a, V> IntoIterator for &'a Fields<V> {
    type Item = (&'a String, &'a V);
    type IntoIter = Iter<'a, String, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<'a, V> IntoIterator for &'a mut Fields<V> {
    type Item = (&'a String, &'a mut V);
    type IntoIter = IterMut<'a, String, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter_mut()
    }
}
