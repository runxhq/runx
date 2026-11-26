//! A digest as a model reads and writes it. runx names receipts, artifacts,
//! packages and files by `sha256:` and 64 hex characters, which no model
//! should have to copy. runx's own driver shows its model each digest that is
//! a whole value as `sha256:` and its first 12, and takes a whole value its
//! model sends that is a digest's start back as the one digest it had been
//! shown that starts so (`plans/0.12/contracts/brief.md`, rule 3).
//!
//! Text that only holds a digest is left as it is both ways, so a sentence,
//! a quotation or a script's source is never rewritten. A program, and a
//! host whose agent reads a turn, are given whole digests and never decoded:
//! they use what they read outside the turn.

use std::collections::BTreeMap;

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

/// The hex characters of `text` when it is `sha256:` and hex alone.
fn digits(text: &str) -> Option<&str> {
    text.strip_prefix(PREFIX)
        .filter(|digits| !digits.is_empty() && hex(digits))
}

/// Whether `text` is a whole digest.
fn is_digest(text: &str) -> bool {
    digits(text).is_some_and(|digits| digits.len() == DIGEST_HEX)
}

/// Whether `text` is a digest cut short: `sha256:` and fewer than 64 hex
/// characters, which names no digest anywhere in runx.
fn is_cut(text: &str) -> bool {
    digits(text).is_some_and(|digits| digits.len() < DIGEST_HEX)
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

/// An answer's schema as a model that is shown digests by their start is
/// shown it: a value it must give as a digest's form takes the start it was
/// shown, or the digest whole, and a digest the schema itself names is shown
/// by its start. The answer is still checked against the schema it was
/// offered once its digests are taken back.
pub(crate) fn shorten_schema(schema: &mut JsonObject) {
    for (keyword, value) in schema.iter_mut() {
        match (keyword.as_str(), value) {
            ("pattern", JsonValue::String(pattern)) => {
                for whole in ["sha256:[0-9a-f]{64}", "sha256:[a-f0-9]{64}"] {
                    if pattern.contains(whole) {
                        *pattern = pattern.replace(whole, "sha256:[0-9a-f]{12}(?:[0-9a-f]{52})?");
                    }
                }
            }
            (_, JsonValue::Object(inner)) => shorten_schema(inner),
            (_, JsonValue::Array(items)) => {
                for item in items {
                    match item {
                        JsonValue::Object(inner) => shorten_schema(inner),
                        other => shorten(other),
                    }
                }
            }
            (_, other) => shorten(other),
        }
    }
}

/// The digests runx's driver has shown its model, each with when: the
/// replies it gave so far, counted. A reply is taken back against what its
/// model had been shown when it was asked for it, never against a result
/// that came after, so a reply a pass replays decodes as it did when made.
#[derive(Clone, Debug, Default)]
pub(crate) struct Shown {
    /// Each digest, with the count of replies before it was shown.
    digests: BTreeMap<String, u32>,
    /// The replies its model has given so far.
    replies: u32,
}

impl Shown {
    /// Note every digest `value` holds as a whole value, as shown now.
    pub(crate) fn gather(&mut self, value: &JsonValue) {
        match value {
            JsonValue::String(text) if is_digest(text) => {
                self.digests.entry(text.clone()).or_insert(self.replies);
            }
            JsonValue::Array(items) => items.iter().for_each(|item| self.gather(item)),
            JsonValue::Object(object) => object.values().for_each(|item| self.gather(item)),
            _ => {}
        }
    }

    pub(crate) fn gather_object(&mut self, object: &JsonObject) {
        object.values().for_each(|item| self.gather(item));
    }

    /// Its model is asked for its next reply, or a pass takes the next one
    /// again: what it holds now is what that reply was written against.
    pub(crate) fn replying(&mut self) {
        self.replies = self.replies.saturating_add(1);
    }

    /// How many digests the reply being taken had been shown.
    pub(crate) fn seen(&self) -> usize {
        self.digests
            .values()
            .filter(|at| **at < self.replies)
            .count()
    }

    /// The digests the reply being taken had been shown that start `cut`.
    fn starting<'a>(&'a self, cut: &'a str) -> impl Iterator<Item = &'a String> {
        self.digests
            .range(cut.to_owned()..)
            .take_while(move |(digest, _)| digest.starts_with(cut))
            .filter(|(_, at)| **at < self.replies)
            .map(|(digest, _)| digest)
    }

    /// `value` as runx takes it from its model: each whole value that is a
    /// digest cut short, which starts exactly one digest the reply had been
    /// shown, is that digest.
    ///
    /// # Errors
    ///
    /// Says, for its model, each value cut short that starts none of them
    /// or more than one, which is no digest it can name, so what holds it
    /// is refused whole.
    pub(crate) fn take_back(&self, value: &mut JsonValue) -> Result<(), String> {
        let mut unnamed = Vec::new();
        self.resolve(value, &mut unnamed);
        if unnamed.is_empty() {
            Ok(())
        } else {
            Err(unnamed.join(" "))
        }
    }

    fn resolve(&self, value: &mut JsonValue, unnamed: &mut Vec<String>) {
        match value {
            JsonValue::String(text) if is_cut(text) => {
                let found = {
                    let mut found = self.starting(text);
                    (found.next().cloned(), found.next().cloned())
                };
                match found {
                    (Some(digest), None) => *text = digest,
                    (None, _) => unnamed.push(format!(
                        "{text} starts no digest this turn was shown: give a digest as it was shown, sha256: and its first {SHOWN_HEX} characters."
                    )),
                    (Some(first), Some(second)) => unnamed.push(format!(
                        "{text} starts more than one digest this turn was shown, among them {first} and {second}: give the one meant whole."
                    )),
                }
            }
            JsonValue::Array(items) => items
                .iter_mut()
                .for_each(|item| self.resolve(item, unnamed)),
            JsonValue::Object(object) => object
                .values_mut()
                .for_each(|item| self.resolve(item, unnamed)),
            _ => {}
        }
    }

    /// A digest that `text` holds within it by a start it was shown, which
    /// a script's source names in place of passing it as an input: the
    /// first, if any.
    pub(crate) fn named_within(&self, text: &str) -> Option<String> {
        text.match_indices(PREFIX).find_map(|(at, _)| {
            let digits = text[at + PREFIX.len()..]
                .bytes()
                .take_while(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
                .count();
            let named = &text[at..at + PREFIX.len() + digits];
            (digits == SHOWN_HEX && self.starting(named).next().is_some()).then(|| named.to_owned())
        })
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
        shown.replying();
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
        shown.take_back(&mut answer)?;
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
    fn a_digest_cut_short_that_names_none_or_two_is_refused_and_nothing_taken_back()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut shown = Shown::default();
        shown.gather(&value(serde_json::json!([A, B]))?);
        shown.replying();
        // Both start sha256:044b6db14dc5.
        let mut both =
            value(serde_json::json!({"a": "sha256:044b6db14dc5", "b": "sha256:044b6db14dc5fe90"}))?;
        let refused = shown.take_back(&mut both).err().unwrap_or_default();
        assert!(refused.contains("more than one"), "{refused}");
        let mut neither = value(serde_json::json!("sha256:ffffffffffff"))?;
        let refused = shown.take_back(&mut neither).err().unwrap_or_default();
        assert!(refused.contains("starts no digest"), "{refused}");
        // A longer start names the one it starts.
        let mut longer = value(serde_json::json!("sha256:044b6db14dc5fe90"))?;
        shown.take_back(&mut longer)?;
        assert_eq!(longer, value(serde_json::json!(A))?);
        // A whole digest passes as itself, shown or not, and so does text.
        let mut whole = value(serde_json::json!([
            B,
            "sha256:",
            "sha256:xyz",
            "a sha256:044b"
        ]))?;
        let before = whole.clone();
        shown.take_back(&mut whole)?;
        assert_eq!(whole, before);
        Ok(())
    }

    #[test]
    fn a_reply_is_taken_back_against_what_it_had_been_shown_never_a_later_result()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut shown = Shown::default();
        shown.replying();
        // A result shown after the reply was asked for.
        shown.gather(&value(serde_json::json!(A))?);
        let mut early = value(serde_json::json!("sha256:044b6db14dc5"))?;
        assert!(shown.take_back(&mut early).is_err());
        shown.replying();
        let mut later = value(serde_json::json!("sha256:044b6db14dc5"))?;
        shown.take_back(&mut later)?;
        assert_eq!(later, value(serde_json::json!(A))?);
        Ok(())
    }

    #[test]
    fn an_answer_schema_takes_a_digest_by_its_start() -> Result<(), Box<dyn std::error::Error>> {
        let JsonValue::Object(mut schema) = value(serde_json::json!({
            "type": "object",
            "properties": {
                "source": {"type": "string", "pattern": "^sha256:[0-9a-f]{64}$"},
                "package": {"const": A},
                "kind": {"enum": ["a", "b"]},
            },
        }))?
        else {
            return Err("an object".into());
        };
        shorten_schema(&mut schema);
        assert_eq!(
            JsonValue::Object(schema),
            value(serde_json::json!({
                "type": "object",
                "properties": {
                    "source": {"type": "string", "pattern": "^sha256:[0-9a-f]{12}(?:[0-9a-f]{52})?$"},
                    "package": {"const": "sha256:044b6db14dc5"},
                    "kind": {"enum": ["a", "b"]},
                },
            }))?
        );
        Ok(())
    }

    #[test]
    fn a_script_naming_a_digest_by_its_start_is_found() -> Result<(), Box<dyn std::error::Error>> {
        let mut shown = Shown::default();
        shown.gather(&value(serde_json::json!(A))?);
        shown.replying();
        assert_eq!(
            shown.named_within("await ctx.read({digest: \"sha256:044b6db14dc5\"})"),
            Some("sha256:044b6db14dc5".to_owned())
        );
        assert_eq!(shown.named_within(&format!("const whole = \"{A}\";")), None);
        assert_eq!(shown.named_within("\"sha256:ffffffffffff\""), None);
        Ok(())
    }
}
