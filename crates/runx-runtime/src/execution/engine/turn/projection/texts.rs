//! Text stays text. Where a model reads a JSON value, a text of several lines
//! goes whole, as it was written, in a block of its own before the JSON,
//! named by its JSON pointer, and its place in the JSON says where it is. A
//! model quoting or editing a text it read inside JSON copies JSON's escapes
//! into what it writes: replayed on Flash-Lite, an edit appending a row to a
//! file it had read wrote a literal `\n` every time, and an edit of a quoted
//! YAML line missed its file ten times in twelve
//! (`plans/0.12/contracts/turn-brief.md`, "Tool results shaped like inputs").
//!
//! The text comes first and its key stays. Given after the JSON, or with its
//! key gone, the read looked like one that held nothing and the model read
//! it again. A text in a list stays with its item, and a task's inputs give
//! only those that are texts themselves: moved away from the record it
//! belongs to, a passage or a person's message was read as apart from it.

use serde::Serialize;
use serde_json::Value;

use crate::RuntimeError;

/// How far into a value its texts are given whole.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Reach {
    /// A task's inputs: each input that is itself a text.
    Inputs,
    /// A call's result: each text reached through objects alone.
    Objects,
}

/// `value`'s texts that `reach` takes, each in a `<tag at="...">` block in
/// the order the value holds them, and the value with each one's place
/// saying where it is.
///
/// # Errors
///
/// Returns why `value` couldn't be read as JSON.
pub(crate) fn lifted(
    value: &impl Serialize,
    reach: Reach,
    tag: &str,
) -> Result<(Vec<String>, Ordered), RuntimeError> {
    let read = |source| RuntimeError::json("giving a model a value's texts", source);
    let mut value = serde_json::to_string(value)
        .and_then(|written| serde_json::from_str::<Ordered>(&written))
        .map_err(read)?;
    let mut texts = Vec::new();
    lift(&mut value, &mut String::new(), reach, tag, &mut texts);
    Ok((texts, value))
}

/// A JSON value with each object's fields in the order it was written: a
/// call's view as its own type orders it, its output before its artifacts,
/// as its model reads it.
#[derive(Debug)]
pub(crate) enum Ordered {
    Object(Vec<(String, Ordered)>),
    Array(Vec<Ordered>),
    Scalar(Value),
}

impl Serialize for Ordered {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{SerializeMap, SerializeSeq};
        match self {
            Self::Object(fields) => {
                let mut map = serializer.serialize_map(Some(fields.len()))?;
                for (key, value) in fields {
                    map.serialize_entry(key, value)?;
                }
                map.end()
            }
            Self::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(item)?;
                }
                seq.end()
            }
            Self::Scalar(value) => value.serialize(serializer),
        }
    }
}

impl<'de> serde::Deserialize<'de> for Ordered {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Read;
        impl<'de> serde::de::Visitor<'de> for Read {
            type Value = Ordered;
            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a JSON value")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Ordered, A::Error> {
                let mut fields = Vec::new();
                while let Some((key, value)) = map.next_entry::<String, Ordered>()? {
                    fields.push((key, value));
                }
                Ok(Ordered::Object(fields))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Ordered, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element::<Ordered>()? {
                    items.push(item);
                }
                Ok(Ordered::Array(items))
            }
            fn visit_bool<E>(self, value: bool) -> Result<Ordered, E> {
                Ok(Ordered::Scalar(Value::Bool(value)))
            }
            fn visit_i64<E>(self, value: i64) -> Result<Ordered, E> {
                Ok(Ordered::Scalar(Value::from(value)))
            }
            fn visit_u64<E>(self, value: u64) -> Result<Ordered, E> {
                Ok(Ordered::Scalar(Value::from(value)))
            }
            fn visit_f64<E>(self, value: f64) -> Result<Ordered, E> {
                Ok(Ordered::Scalar(Value::from(value)))
            }
            fn visit_str<E>(self, value: &str) -> Result<Ordered, E> {
                Ok(Ordered::Scalar(Value::String(value.to_owned())))
            }
            fn visit_string<E>(self, value: String) -> Result<Ordered, E> {
                Ok(Ordered::Scalar(Value::String(value)))
            }
            fn visit_unit<E>(self) -> Result<Ordered, E> {
                Ok(Ordered::Scalar(Value::Null))
            }
            fn visit_none<E>(self) -> Result<Ordered, E> {
                Ok(Ordered::Scalar(Value::Null))
            }
        }
        deserializer.deserialize_any(Read)
    }
}

/// `value` as one text a model reads: its texts' blocks, then its JSON.
///
/// # Errors
///
/// Returns why `value` couldn't be written as JSON.
pub(crate) fn shown(
    value: &impl Serialize,
    reach: Reach,
    tag: &str,
) -> Result<String, RuntimeError> {
    let (mut parts, value) = lifted(value, reach, tag)?;
    parts.push(
        serde_json::to_string(&value)
            .map_err(|source| RuntimeError::json("giving a model a value's texts", source))?,
    );
    Ok(parts.join("\n\n"))
}

/// What [`shown`] gave, read back by a program reading a model's request:
/// the JSON, each text put back in its place. None for a text that isn't one.
#[cfg(any(feature = "scripted-model", test))]
pub(crate) fn read_back(text: &str, tag: &str) -> Option<Value> {
    let open = format!("<{tag} at=\"");
    let mut rest = text;
    let mut texts = Vec::new();
    while rest.starts_with(open.as_str()) {
        let (at, block, after) = next_block(rest, tag)?;
        texts.push((at, block));
        rest = after.strip_prefix("\n\n").unwrap_or(after);
    }
    let mut value = serde_json::from_str::<Value>(rest).ok()?;
    for (at, block) in texts {
        *value.pointer_mut(&at)? = Value::String(block.to_owned());
    }
    Some(value)
}

/// Each `<tag at="...">` block's text in `text` put back in `value`, where
/// its pointer names: a brief's given texts, read back into its inputs.
#[cfg(any(feature = "scripted-model", test))]
pub(crate) fn put_back(value: &mut Value, text: &str, tag: &str) {
    let mut rest = text;
    while let Some((at, block, after)) = next_block(rest, tag) {
        if let Some(place) = value.pointer_mut(&at) {
            *place = Value::String(block.to_owned());
        }
        rest = after;
    }
}

/// `value` written into an attribute's quotes.
pub(crate) fn attribute(value: &str) -> std::borrow::Cow<'_, str> {
    if value.contains(['"', '<', '>', '&']) {
        std::borrow::Cow::Owned(
            value
                .replace('&', "&amp;")
                .replace('"', "&quot;")
                .replace('<', "&lt;")
                .replace('>', "&gt;"),
        )
    } else {
        std::borrow::Cow::Borrowed(value)
    }
}

fn lift(
    value: &mut Ordered,
    pointer: &mut String,
    reach: Reach,
    tag: &str,
    texts: &mut Vec<String>,
) {
    let Ordered::Object(object) = value else {
        return;
    };
    for (key, field) in object.iter_mut() {
        let length = pointer.len();
        pointer.push('/');
        pointer.push_str(&key.replace('~', "~0").replace('/', "~1"));
        match field {
            Ordered::Scalar(Value::String(text)) if text.contains('\n') => {
                let text = std::mem::replace(
                    text,
                    format!("the text in the <{tag}> block before this JSON"),
                );
                texts.push(format!(
                    "<{tag} at=\"{}\">\n{text}\n</{tag}>",
                    attribute(pointer)
                ));
            }
            // A task's inputs give only their own; a list's items keep theirs.
            Ordered::Object(_) if matches!(reach, Reach::Objects) => {
                lift(field, pointer, reach, tag, texts);
            }
            _ => {}
        }
        pointer.truncate(length);
    }
}

/// The first `<tag at="...">` block in `text`: its pointer, its text and
/// what follows it.
#[cfg(any(feature = "scripted-model", test))]
fn next_block<'a>(text: &'a str, tag: &str) -> Option<(String, &'a str, &'a str)> {
    let open = format!("<{tag} at=\"");
    let (_, after) = text.split_once(open.as_str())?;
    let (at, after) = after.split_once("\">\n")?;
    let (block, after) = after.split_once(format!("\n</{tag}>").as_str())?;
    let at = at
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    Some((at, block, after))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{Reach, lifted, put_back, read_back, shown};

    #[test]
    fn a_results_texts_come_first_and_their_places_say_where_they_are() -> Result<(), String> {
        let result = json!({
            "outcome": {"output": {"file_read": {"contents": "date,rate\n2026-11-24,0.651\n", "path": "feeds/base.csv"}}},
            "said": "read one file",
            "files": [{"contents": "a\nb", "path": "a.txt"}],
        });
        let text = shown(&result, Reach::Objects, "text").map_err(|error| error.to_string())?;
        assert_eq!(
            text,
            "<text at=\"/outcome/output/file_read/contents\">\ndate,rate\n2026-11-24,0.651\n\n</text>\n\n\
             {\"files\":[{\"contents\":\"a\\nb\",\"path\":\"a.txt\"}],\"outcome\":{\"output\":{\"file_read\":{\"contents\":\"the text in the <text> block before this JSON\",\"path\":\"feeds/base.csv\"}}},\"said\":\"read one file\"}",
            "a text in a list stays with its item"
        );
        assert_eq!(
            read_back(&text, "text"),
            Some(result),
            "a program reads it back whole"
        );
        Ok(())
    }

    /// A value is given in its own fields' order: a call's output before
    /// what runx keeps of it.
    #[test]
    fn a_value_keeps_the_order_of_its_fields() -> Result<(), String> {
        #[derive(serde::Serialize)]
        struct Outcome {
            status: &'static str,
            output: serde_json::Value,
            artifacts: serde_json::Value,
        }
        let outcome = Outcome {
            status: "completed",
            output: json!({"file_list": {"path": "feeds"}}),
            artifacts: json!({"file_list": {"ref": "runx:project-artifact:sha256:7f69"}}),
        };
        let text = shown(&outcome, Reach::Objects, "text").map_err(|error| error.to_string())?;
        assert_eq!(
            text,
            "{\"status\":\"completed\",\"output\":{\"file_list\":{\"path\":\"feeds\"}},\"artifacts\":{\"file_list\":{\"ref\":\"runx:project-artifact:sha256:7f69\"}}}"
        );
        Ok(())
    }

    #[test]
    fn a_tasks_inputs_give_only_their_own_texts() -> Result<(), String> {
        let inputs = json!({
            "content": "Hi Sam,\n\nThursday works.",
            "message": {"body": "line one\nline two"},
            "objective": "one line",
        });
        let (texts, value) =
            lifted(&inputs, Reach::Inputs, "given").map_err(|error| error.to_string())?;
        let value = serde_json::to_value(&value).map_err(|error| error.to_string())?;
        assert_eq!(
            texts,
            ["<given at=\"/content\">\nHi Sam,\n\nThursday works.\n</given>"]
        );
        assert_eq!(
            value["message"]["body"], "line one\nline two",
            "a record's text stays in it"
        );
        let mut read = value.clone();
        put_back(&mut read, &texts.join("\n\n"), "given");
        assert_eq!(read, inputs);
        Ok(())
    }
}
