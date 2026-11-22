//! runx's own connector (control.md §7): the commands a run may give and its
//! host's views read, as the operations of `connectors/runx/connector.yaml`,
//! which the runtime embeds as a capability. It's rendered from the
//! commands' kinds: each a run gives is an operation taking its tool's
//! arguments, from the same type, and naming its tool, which the `control`
//! implementation gives to this host's one execute as the run. A test holds
//! the file to what this renders.

use serde_json::{Value, json};

use crate::commands::Kind;

/// The manifest, as `connectors/runx/connector.yaml` holds it.
pub(crate) fn manifest() -> String {
    let mut lines = vec![
        "# Rendered from runx-cli's commands (src/runx_connector.rs); a test holds".to_owned(),
        "# this file to them. Regenerate with RUNX_WRITE_RUNX_CONNECTOR=1 cargo test".to_owned(),
        "# -p runx-cli runx_connector.".to_owned(),
        "schema: runx.connector.v1".to_owned(),
        "name: runx".to_owned(),
        "title: runx".to_owned(),
        "description: The workspace's own runx, as the run that calls it. Read the views its person's app draws, and give the commands its authority grants, each as the run, through the one execute the person's channels use. A loop edit or a new loop from a run waits for the person, unless its loop's file lets it write that loop.".to_owned(),
        "category: agent-tools".to_owned(),
        "auth:".to_owned(),
        "  none: {}".to_owned(),
        "placements:".to_owned(),
        "  local:".to_owned(),
        "    auth: [none]".to_owned(),
        "operations:".to_owned(),
    ];
    let mut operation = |name: &str, description: &str, schema: &Value, does: Does<'_>| {
        let write = matches!(does, Does::Command { .. });
        lines.push(format!("  {name}:"));
        lines.push(format!("    description: {}", yaml_text(description)));
        lines.push(format!(
            "    verb: {}",
            if write { "write" } else { "read" }
        ));
        lines.push(format!("    scopes: [runx.{name}]"));
        lines.push("    # Runs in runx itself, so nothing charges for it.".to_owned());
        lines.push("    cost: {usd_micro: 0, per: request, source: observed}".to_owned());
        lines.push(format!(
            "    target:\n      template: {{\"$argument\": \"{}\"}}",
            target_of(schema)
        ));
        if write {
            // Its host's answer confirms it: it commits and says where.
            lines.push("    guarantees: {readback: unavailable}".to_owned());
        }
        if let Does::Command { asks: true, .. } = does {
            lines.push("    approval: required".to_owned());
        }
        lines.push(format!("    input_schema: {schema}"));
        lines.push(match does {
            Does::View => "    implementation:\n      control: {view: {}}".to_owned(),
            Does::Command { tool, .. } => {
                format!("    implementation:\n      control: {{command: {tool}}}")
            }
        });
    };
    operation(
        "view.read",
        "Read one of runx's views, as the person's app draws it: the loops, one loop, the day, a run, the skills.",
        &json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["uri"],
            "properties": {"uri": {
                "type": "string",
                "minLength": 1,
                "pattern": "^runx://",
                "description": "The view, such as runx://loops, runx://loops/{workspace}/{loop}, runx://today or runx://runs/{workspace}/{run}.",
            }},
        }),
        Does::View,
    );
    for kind in Kind::ALL {
        let Some(by_run) = kind.run_gives() else {
            continue;
        };
        let description = match by_run.note {
            "" => kind.description().to_owned(),
            note => format!("{} {note}", kind.description()),
        };
        operation(
            by_run.operation,
            &description,
            &kind.arguments(),
            Does::Command {
                tool: kind.tool(),
                asks: by_run.asks,
            },
        );
    }
    let mut manifest = lines.join("\n");
    manifest.push('\n');
    manifest
}

/// What an operation does: reads a view, or gives a command by its tool.
#[derive(Clone, Copy)]
enum Does<'a> {
    View,
    Command { tool: &'a str, asks: bool },
}

/// The argument an operation's target is, as its schema names it: the view's
/// uri, the skill, or the loop it acts on.
fn target_of(schema: &Value) -> &'static str {
    let names = |field: &str| schema["properties"].get(field).is_some();
    if names("uri") {
        "/uri"
    } else if names("skill") {
        "/skill"
    } else {
        "/loop"
    }
}

/// Text as a YAML scalar: JSON's quoting is YAML's.
fn yaml_text(text: &str) -> String {
    Value::String(text.to_owned()).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The manifest the runtime embeds is the one the commands render: each
    /// command a run may give is an operation taking its tool's arguments.
    #[test]
    fn runx_connector_is_the_commands_a_run_may_give() -> Result<(), Box<dyn std::error::Error>> {
        let crate_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let rendered = manifest();
        for path in [
            crate_dir.join("../../connectors/runx/connector.yaml"),
            crate_dir.join("../runx-runtime/src/kernel/connectors/runx.yaml"),
        ] {
            if std::env::var_os("RUNX_WRITE_RUNX_CONNECTOR").is_some() {
                std::fs::write(&path, &rendered)?;
            }
            assert!(
                std::fs::read_to_string(&path)? == rendered,
                "{} is stale: RUNX_WRITE_RUNX_CONNECTOR=1 cargo test -p runx-cli runx_connector",
                path.display()
            );
        }
        Ok(())
    }
}
