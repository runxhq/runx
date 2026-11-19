//! What executes, drawn by kind (`plans/0.12/contracts/control.md` §4): a
//! closed set every surface renders the same way, made from the very payload
//! a gate's digest binds, never from words a model wrote about it.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::schema::{NonEmptyString, RunxSchema};
use crate::{JsonObject, JsonValue};

/// What a payload is, as a person reads it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[runx_schema(id = "runx.content.v1")]
pub enum Content {
    /// A message sent to people.
    Message {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        to: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        cc: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        bcc: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subject: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        format: Option<ContentFormat>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<String>,
    },
    /// Files changed, each with its diff.
    Change {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<ChangedFile>,
    },
    /// A command run: its argv, where, and the names of what its environment
    /// carries.
    Command {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        argv: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        env: Vec<String>,
    },
    /// Money moved: how much, in what, to whom.
    Payment {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        amount_minor: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        currency: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        payee: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        method: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        memo: Option<String>,
    },
    /// A document published or written.
    Document {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        format: Option<ContentFormat>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
    },
    /// Rows, grouped by `stage` when a column names it.
    Table {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        columns: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        rows: Vec<JsonObject>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stage: Option<String>,
    },
}

/// One file a change makes: its path and diff, and the digests of what it
/// held and holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ChangedFile {
    pub path: NonEmptyString,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_digest: Option<NonEmptyString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_digest: Option<NonEmptyString>,
}

/// How a body's text is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContentFormat {
    Text,
    Markdown,
    Html,
}

/// The fields that take a list of strings.
const LISTS: &[&str] = &["to", "cc", "bcc", "attachments", "argv", "env", "columns"];

/// The kinds of [`Content`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContentKind {
    Message,
    Change,
    Command,
    Payment,
    Document,
    Table,
}

impl ContentKind {
    /// The fields content of this kind has.
    #[must_use]
    pub const fn fields(self) -> &'static [&'static str] {
        match self {
            Self::Message => &[
                "from",
                "to",
                "cc",
                "bcc",
                "subject",
                "body",
                "format",
                "attachments",
            ],
            Self::Change => &["files"],
            Self::Command => &["argv", "cwd", "env"],
            Self::Payment => &["amount_minor", "currency", "payee", "method", "memo"],
            Self::Document => &["title", "format", "body"],
            Self::Table => &["columns", "rows", "stage"],
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::Change => "change",
            Self::Command => "command",
            Self::Payment => "payment",
            Self::Document => "document",
            Self::Table => "table",
        }
    }
}

/// How a payload maps onto a kind of content: each of its fields by a JSON
/// pointer into the payload, such as `{to: /to, body: /text}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct Presents {
    pub kind: ContentKind,
    pub fields: BTreeMap<String, NonEmptyString>,
}

/// A payload as a person reads it: its content, and every value of the
/// payload no field of it reaches, by its pointer, so nothing that executes
/// is hidden.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct Presented {
    pub content: Content,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub unmapped: BTreeMap<String, JsonValue>,
}

impl Presents {
    /// Whether every field is its kind's and every pointer is a JSON
    /// pointer, saying what isn't.
    ///
    /// # Errors
    ///
    /// Returns the first field or pointer that isn't.
    pub fn check(&self) -> Result<(), String> {
        let fields = self.kind.fields();
        for (field, pointer) in &self.fields {
            if !fields.contains(&field.as_str()) {
                return Err(format!(
                    "a {} has no field {field}; it has {}",
                    self.kind.name(),
                    fields.join(", ")
                ));
            }
            if !pointer.as_str().starts_with('/') {
                return Err(format!(
                    "{field}: {pointer} isn't a JSON pointer into the input, such as /{field}"
                ));
            }
        }
        Ok(())
    }

    /// `payload` as a person reads it. A field whose value isn't what its
    /// kind takes is left unmapped, with every value no field reaches, so
    /// it's still shown.
    #[must_use]
    pub fn present(&self, payload: &JsonValue) -> Presented {
        let wire = serde_json::to_value(payload).unwrap_or(serde_json::Value::Null);
        let kind = serde_json::Value::String(self.kind.name().to_owned());
        let mut taken = serde_json::Map::from_iter([("kind".to_owned(), kind.clone())]);
        let mut reached = BTreeSet::new();
        for (field, pointer) in &self.fields {
            let Some(value) = wire.pointer(pointer.as_str()) else {
                continue;
            };
            // One string where its field takes a list is a list of one.
            let value = match value {
                serde_json::Value::String(_) if LISTS.contains(&field.as_str()) => {
                    serde_json::Value::Array(vec![value.clone()])
                }
                value => value.clone(),
            };
            let alone = serde_json::Value::Object(serde_json::Map::from_iter([
                ("kind".to_owned(), kind.clone()),
                (field.as_str().to_owned(), value.clone()),
            ]));
            if serde_json::from_value::<Content>(alone).is_ok() {
                taken.insert(field.as_str().to_owned(), value);
                reached.insert(pointer.as_str().to_owned());
            }
        }
        let content =
            serde_json::from_value(serde_json::Value::Object(taken)).unwrap_or_else(|_| {
                serde_json::from_value(serde_json::json!({ "kind": self.kind.name() })).unwrap_or(
                    Content::Document {
                        title: None,
                        format: None,
                        body: None,
                    },
                )
            });
        let mut unmapped = BTreeMap::new();
        leaves(&wire, String::new(), &reached, &mut unmapped);
        Presented { content, unmapped }
    }
}

/// Every value under `value` at `pointer` that no reached pointer covers.
fn leaves(
    value: &serde_json::Value,
    pointer: String,
    reached: &BTreeSet<String>,
    unmapped: &mut BTreeMap<String, JsonValue>,
) {
    if reached.contains(&pointer) {
        return;
    }
    let covers_below = reached
        .iter()
        .any(|reached| reached.starts_with(&format!("{pointer}/")));
    match value {
        serde_json::Value::Object(object) if covers_below => {
            for (key, value) in object {
                let escaped = key.replace('~', "~0").replace('/', "~1");
                leaves(value, format!("{pointer}/{escaped}"), reached, unmapped);
            }
        }
        serde_json::Value::Array(items) if covers_below => {
            for (index, value) in items.iter().enumerate() {
                leaves(value, format!("{pointer}/{index}"), reached, unmapped);
            }
        }
        serde_json::Value::Object(object) if pointer.is_empty() => {
            for (key, value) in object {
                let escaped = key.replace('~', "~0").replace('/', "~1");
                leaves(value, format!("/{escaped}"), reached, unmapped);
            }
        }
        value => {
            if let Ok(value) = serde_json::from_value(value.clone()) {
                unmapped.insert(pointer, value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn presents(kind: ContentKind, fields: &[(&str, &str)]) -> Presents {
        Presents {
            kind,
            fields: fields
                .iter()
                .map(|(field, pointer)| ((*field).to_owned(), (*pointer).into()))
                .collect(),
        }
    }

    /// A message is drawn from exactly what's sent, and every value no field
    /// reaches is listed, so nothing that executes is hidden.
    #[test]
    fn a_payload_is_drawn_whole_with_nothing_hidden() -> Result<(), serde_json::Error> {
        let payload: JsonValue = serde_json::from_value(serde_json::json!({
            "to": "ann@example.test",
            "subject": "Hello",
            "text": "Hi Ann.",
            "headers": {"x-campaign": "q4"},
            "track": true,
        }))?;
        let presented = presents(
            ContentKind::Message,
            &[("to", "/to"), ("subject", "/subject"), ("body", "/text")],
        )
        .present(&payload);
        assert_eq!(
            presented.content,
            Content::Message {
                from: None,
                to: vec!["ann@example.test".to_owned()],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: Some("Hello".to_owned()),
                body: Some("Hi Ann.".to_owned()),
                format: None,
                attachments: Vec::new(),
            }
        );
        assert_eq!(
            presented
                .unmapped
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["/headers", "/track"]
        );

        // A value that isn't what its field takes stays shown, unmapped.
        let odd: JsonValue = serde_json::from_value(serde_json::json!({"to": 7, "text": "Hi."}))?;
        let presented =
            presents(ContentKind::Message, &[("to", "/to"), ("body", "/text")]).present(&odd);
        assert!(presented.unmapped.contains_key("/to"), "{presented:?}");
        Ok(())
    }

    #[test]
    fn a_mapping_names_only_its_kinds_fields_by_pointer() {
        assert!(
            presents(ContentKind::Message, &[("to", "/to")])
                .check()
                .is_ok()
        );
        let unknown = presents(ContentKind::Message, &[("argv", "/argv")])
            .check()
            .err()
            .unwrap_or_default();
        assert!(unknown.contains("has no field argv"), "{unknown}");
        let bare = presents(ContentKind::Message, &[("to", "to")])
            .check()
            .err()
            .unwrap_or_default();
        assert!(bare.contains("isn't a JSON pointer"), "{bare}");
    }
}
