//! Shared model-facing tool definitions and reversible wire-name admission.

use std::collections::BTreeMap;

use runx_contracts::JsonValue;

#[derive(Clone, Debug)]
pub struct AgentToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: JsonValue,
}

/// The tools a turn offers its model, and every spelling one is called by:
/// its name on the wire, its name here, and the name runx itself calls it
/// by, which its manual and a script use. One tool means the same under
/// each, so a model that writes the manual's name calls the tool it meant.
#[derive(Clone, Debug, Default)]
pub struct AgentToolNameMap {
    definitions: Vec<AgentToolDefinition>,
    real_by_spelling: BTreeMap<String, String>,
}

impl AgentToolNameMap {
    pub fn new(definitions: Vec<AgentToolDefinition>) -> Result<Self, &'static str> {
        let mut real_by_spelling = BTreeMap::new();
        for definition in &definitions {
            let wire = wire_tool_name(&definition.name);
            if wire.is_empty()
                || wire.len() > 128
                || !wire
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
            {
                return Err("a driven turn's tool name is not valid on the model wire");
            }
            if real_by_spelling
                .insert(wire, definition.name.clone())
                .is_some()
            {
                return Err("a driven turn's tool names collide on the model wire");
            }
        }
        // A name with a dot is no wire name, so it's nobody else's spelling.
        for definition in &definitions {
            real_by_spelling
                .entry(definition.name.clone())
                .or_insert_with(|| definition.name.clone());
        }
        Ok(Self {
            definitions,
            real_by_spelling,
        })
    }

    /// These tools, each also called by the name runx calls it by: `called`
    /// pairs a tool's name here with that name. A tool's own names win: a
    /// name another tool already goes by keeps naming that tool.
    #[must_use]
    pub fn called(mut self, called: impl IntoIterator<Item = (String, String)>) -> Self {
        for (name, also) in called {
            if self.definitions.iter().any(|tool| tool.name == name) {
                self.real_by_spelling.entry(also).or_insert(name);
            }
        }
        self
    }

    pub fn definitions(&self) -> &[AgentToolDefinition] {
        &self.definitions
    }

    pub(super) fn filtered(&self, keep: impl Fn(&str) -> bool) -> Self {
        Self {
            definitions: self
                .definitions
                .iter()
                .filter(|definition| keep(&definition.name))
                .cloned()
                .collect(),
            real_by_spelling: self
                .real_by_spelling
                .iter()
                .filter(|(_, real)| keep(real))
                .map(|(spelling, real)| (spelling.clone(), real.clone()))
                .collect(),
        }
    }

    /// The tool a model's `sent` name calls, by any of its spellings; a name
    /// written with dots is its wire name too.
    pub fn real_name(&self, sent: &str) -> Option<&str> {
        self.real_by_spelling
            .get(sent)
            .or_else(|| self.real_by_spelling.get(&wire_tool_name(sent)))
            .map(String::as_str)
    }
}

pub fn wire_tool_name(name: &str) -> String {
    name.replace('.', "_")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn definition(name: &str) -> AgentToolDefinition {
        AgentToolDefinition {
            name: name.to_owned(),
            description: String::new(),
            input_schema: JsonValue::Object(Default::default()),
        }
    }

    #[test]
    fn mapping_rejects_ambiguous_or_invalid_names() -> Result<(), String> {
        assert!(
            AgentToolNameMap::new(vec![definition("acme.post"), definition("acme_post")]).is_err()
        );
        assert!(AgentToolNameMap::new(vec![definition("bad/name")]).is_err());
        let map = AgentToolNameMap::new(vec![definition("acme.post")])?;
        assert_eq!(map.real_name("acme_post"), Some("acme.post"));
        assert_eq!(map.real_name("unoffered"), None);
        Ok(())
    }

    /// A tool is called by its wire name, its name here, and the name runx
    /// calls it by, as a manual writes it; a tool's own name is never taken
    /// from it by another's.
    #[test]
    fn a_tool_is_called_by_each_of_its_names() -> Result<(), String> {
        let map = AgentToolNameMap::new(vec![
            definition("run.list"),
            definition("runx__view.read"),
            definition("notes"),
            definition("skill__notes"),
        ])?
        .called([
            ("runx__view.read".to_owned(), "runx/view.read".to_owned()),
            ("skill__notes".to_owned(), "notes".to_owned()),
            ("unoffered".to_owned(), "elsewhere".to_owned()),
        ]);
        for (sent, real) in [
            ("run_list", "run.list"),
            ("run.list", "run.list"),
            ("runx__view_read", "runx__view.read"),
            ("runx__view.read", "runx__view.read"),
            ("runx/view.read", "runx__view.read"),
            ("notes", "notes"),
            ("skill__notes", "skill__notes"),
        ] {
            assert_eq!(map.real_name(sent), Some(real), "{sent}");
        }
        assert_eq!(map.real_name("elsewhere"), None);
        assert_eq!(map.real_name("run.lists"), None);
        let kept = map.filtered(|name| name != "runx__view.read");
        assert_eq!(kept.real_name("runx/view.read"), None);
        assert_eq!(kept.real_name("run.list"), Some("run.list"));
        Ok(())
    }
}
