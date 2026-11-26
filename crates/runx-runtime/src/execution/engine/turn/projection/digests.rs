//! A digest as a model reads and writes it. runx names receipts, artifacts,
//! packages and files by `sha256:` and 64 hex characters, which no model
//! should have to copy. A model is shown each digest that is a whole value
//! as `sha256:` and its first 12, and a whole value it sends of that form,
//! which starts exactly one digest its turn was shown, is that digest
//! (`plans/0.12/contracts/brief.md`, rule 3).
//!
//! Text that only holds a digest is left as it is both ways, so a sentence,
//! a quotation or a script's source is never rewritten. A value of the short
//! form that starts no digest the turn was shown, or more than one, is left
//! as it is too, and whatever checks the value refuses it as it would any
//! other.

use std::collections::BTreeSet;

use runx_contracts::{JsonObject, JsonValue, TurnCallView, TurnCallViewOutcome};

const PREFIX: &str = "sha256:";
/// The hex characters a model is shown of a digest: 48 bits, so two of a
/// turn's digests share them about once in a billion at a thousand digests.
const SHOWN_HEX: usize = 12;
const DIGEST_HEX: usize = 64;

fn hex(text: &str) -> bool {
    text.bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn of_length(text: &str, digits: usize) -> bool {
    text.len() == PREFIX.len() + digits && text.starts_with(PREFIX) && hex(&text[PREFIX.len()..])
}

/// Whether `text` is a whole digest.
fn is_digest(text: &str) -> bool {
    of_length(text, DIGEST_HEX)
}

/// Whether `text` is a digest as a model is shown one.
fn is_short(text: &str) -> bool {
    of_length(text, SHOWN_HEX)
}

/// `value` as a model is shown it: each whole value that is a digest, by its
/// start.
pub(crate) fn shorten(value: &mut JsonValue) {
    match value {
        JsonValue::String(text) if is_digest(text) => text.truncate(PREFIX.len() + SHOWN_HEX),
        JsonValue::Array(items) => items.iter_mut().for_each(shorten),
        JsonValue::Object(object) => shorten_object(object),
        _ => {}
    }
}

pub(crate) fn shorten_object(object: &mut JsonObject) {
    object.values_mut().for_each(shorten);
}

/// A call as a model is shown it: its result's digests by their start.
pub(crate) fn shorten_view(view: &mut TurnCallView) {
    if let TurnCallViewOutcome::Completed { output, .. } = &mut view.outcome {
        shorten_object(output);
    }
}

/// The digests a turn has been shown.
#[derive(Clone, Debug, Default)]
pub(crate) struct Shown(BTreeSet<String>);

impl Shown {
    /// Note every digest `value` holds as a whole value.
    pub(crate) fn gather(&mut self, value: &JsonValue) {
        match value {
            JsonValue::String(text) if is_digest(text) => {
                self.0.insert(text.clone());
            }
            JsonValue::Array(items) => items.iter().for_each(|item| self.gather(item)),
            JsonValue::Object(object) => object.values().for_each(|item| self.gather(item)),
            _ => {}
        }
    }

    pub(crate) fn gather_object(&mut self, object: &JsonObject) {
        object.values().for_each(|item| self.gather(item));
    }

    /// The one digest `short` starts, if exactly one does.
    fn starting(&self, short: &str) -> Option<&String> {
        let mut found = self
            .0
            .range(short.to_owned()..)
            .take_while(|digest| digest.starts_with(short));
        match (found.next(), found.next()) {
            (Some(digest), None) => Some(digest),
            _ => None,
        }
    }

    /// `value` as runx takes it from a model: each whole value of the short
    /// form that starts exactly one digest the turn was shown, as that
    /// digest.
    pub(crate) fn take_back(&self, value: &mut JsonValue) {
        match value {
            JsonValue::String(text) if is_short(text) => {
                if let Some(digest) = self.starting(text) {
                    text.clone_from(digest);
                }
            }
            JsonValue::Array(items) => items.iter_mut().for_each(|item| self.take_back(item)),
            JsonValue::Object(object) => self.take_back_object(object),
            _ => {}
        }
    }

    pub(crate) fn take_back_object(&self, object: &mut JsonObject) {
        object.values_mut().for_each(|item| self.take_back(item));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "sha256:044b6db14dc5fe90cb5abbb75638f95b43b033e461b82e49582fa89896b0bde0";
    const B: &str = "sha256:044b6db14dc5aaaacb5abbb75638f95b43b033e461b82e49582fa89896b0bde0";

    fn value(json: serde_json::Value) -> Result<JsonValue, Box<dyn std::error::Error>> {
        Ok(JsonValue::from_serialize(&json)?)
    }

    #[test]
    fn a_digest_is_shown_by_its_start_and_taken_back_whole()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut given = value(serde_json::json!({
            "evidence": [{"claim": "Northwind ships twice a week.", "source_digest": A}],
            "note": format!("The packet {A} was admitted."),
        }))?;
        let mut shown = Shown::default();
        shown.gather(&given);
        shorten(&mut given);
        assert_eq!(
            given,
            value(serde_json::json!({
                "evidence": [{"claim": "Northwind ships twice a week.", "source_digest": "sha256:044b6db14dc5"}],
                // A sentence that holds a digest is left as it is.
                "note": format!("The packet {A} was admitted."),
            }))?
        );
        let mut answer = value(serde_json::json!({
            "claims": [{"claim": "Northwind ships twice a week.", "source_digests": ["sha256:044b6db14dc5", A]}],
            "body": "Quoting sha256:044b6db14dc5 in a sentence.",
        }))?;
        shown.take_back(&mut answer);
        assert_eq!(
            answer,
            value(serde_json::json!({
                "claims": [{"claim": "Northwind ships twice a week.", "source_digests": [A, A]}],
                "body": "Quoting sha256:044b6db14dc5 in a sentence.",
            }))?
        );
        Ok(())
    }

    #[test]
    fn a_short_form_that_starts_no_shown_digest_or_two_is_left_as_it_is()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut shown = Shown::default();
        shown.gather(&value(serde_json::json!([A, B]))?);
        // Both start sha256:044b6db14dc5.
        let mut both = value(serde_json::json!("sha256:044b6db14dc5"))?;
        shown.take_back(&mut both);
        assert_eq!(both, value(serde_json::json!("sha256:044b6db14dc5"))?);
        let mut neither = value(serde_json::json!("sha256:ffffffffffff"))?;
        shown.take_back(&mut neither);
        assert_eq!(neither, value(serde_json::json!("sha256:ffffffffffff"))?);
        // Longer starts aren't the short form, and pass as they are.
        let mut longer = value(serde_json::json!("sha256:044b6db14dc5fe90"))?;
        shown.take_back(&mut longer);
        assert_eq!(longer, value(serde_json::json!("sha256:044b6db14dc5fe90"))?);
        Ok(())
    }
}
