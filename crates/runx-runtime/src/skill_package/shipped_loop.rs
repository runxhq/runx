//! The loop a skill package ships, `loops/<name>.yaml`: checked as its
//! package is, and made into a loop's file the one way every door that
//! makes a loop from it does.

use runx_contracts::views::SkillLaunch;
use runx_parser::{SkillMethodDefinition, ValidatedSkillPackage};
use serde_json::{Map, Value};

use crate::loop_file::{Calls, Commands, LoopFile, LoopFileError};

/// How a skill's loop names its own package: `.#<method>`, as a step of its
/// `run.yaml` does.
pub const OWN_PACKAGE: &str = ".";

/// The loop a package ships, as a loop made from it is written.
#[derive(Clone, Debug, PartialEq)]
pub struct ShippedLoop {
    /// Its file: the package's own methods named as the skill a loop made
    /// from it calls, and, when it gives no commands, those its method
    /// declares.
    pub document: Map<String, Value>,
}

/// The loop `package` ships, checked as a loop file of its own: it calls one
/// of its own methods that runs as a loop, its goal's check and revise
/// method are its own, and it names no authority, which is the person's to
/// choose. Its own methods are named as skill `named`. None when it ships
/// none.
///
/// # Errors
///
/// Returns why its loop isn't one, at its field.
pub fn shipped_loop(
    package: &ValidatedSkillPackage,
    named: &str,
) -> Result<Option<ShippedLoop>, LoopFileError> {
    let Some(path) = package.loop_template.as_deref() else {
        return Ok(None);
    };
    let refused = |error: LoopFileError| match error {
        LoopFileError::At { field, why } => LoopFileError::At {
            field,
            why: format!("{path}: {why}"),
        },
        LoopFileError::Invalid(why) => LoopFileError::Invalid(format!("{path}: {why}")),
        other => other,
    };
    let text = package
        .file_text(path)
        .ok_or_else(|| LoopFileError::Invalid(format!("{path} isn't text in the package")))?;
    let file = LoopFile::parse(text.as_bytes()).map_err(refused)?;
    let manifest = package.root_manifest().ok_or_else(|| {
        refused(LoopFileError::Invalid(
            "the package declares no methods for its loop to call".to_owned(),
        ))
    })?;
    let own = |field: &str, calls: &Calls| -> Result<&SkillMethodDefinition, LoopFileError> {
        if calls.skill != OWN_PACKAGE {
            return Err(refused(LoopFileError::at(
                field,
                format!(
                    "a skill's loop names its own methods as .#<method>, so {calls} is .#{}",
                    calls.method
                ),
            )));
        }
        manifest.methods.get(&calls.method).ok_or_else(|| {
            refused(LoopFileError::at(
                field,
                format!("{} has no method {}", package.skill.name, calls.method),
            ))
        })
    };
    let method = own("/calls", &file.calls)?;
    method
        .require_launch(SkillLaunch::Loop)
        .map_err(|why| refused(LoopFileError::at("/calls", why)))?;
    if let Some(goal) = &file.goal {
        own("/goal/evaluator", &goal.evaluator)?;
        if let Some(revise) = &goal.revise
            && !manifest.methods.contains_key(revise)
        {
            return Err(refused(LoopFileError::at(
                "/goal/revise",
                format!("{} has no method {revise}", package.skill.name),
            )));
        }
    }
    if file.authority.is_some() {
        return Err(refused(LoopFileError::at(
            "/authority",
            "a skill's loop names no authority: the person chooses the one it runs under",
        )));
    }
    let Value::Object(mut document) = runx_parser::parse_yaml_document::<Value>(text)
        .map_err(|error| refused(LoopFileError::Invalid(error.to_string())))?
    else {
        return Err(refused(LoopFileError::Invalid(
            "a loop's file is a map".to_owned(),
        )));
    };
    let named_method = |method: &str| Value::String(format!("{named}#{method}"));
    document.insert("calls".to_owned(), named_method(&file.calls.method));
    if let (Some(goal), Some(Value::Object(written))) = (&file.goal, document.get_mut("goal")) {
        written.insert("evaluator".to_owned(), named_method(&goal.evaluator.method));
        if let Some(revise) = &goal.revise {
            written.insert("revise".to_owned(), named_method(revise));
        }
    }
    // A loop that lists no commands gives those its method declares, written
    // where the person reads what it may give: the package lists them once.
    if file.commands == Commands::default() {
        let give = method_commands(method);
        if !give.is_empty() {
            document.insert("commands".to_owned(), serde_json::json!({ "give": give }));
        }
    }
    let written = runx_parser::write_yaml_document(&Value::Object(document.clone()))
        .map_err(|error| refused(LoopFileError::Invalid(error.to_string())))?;
    LoopFile::parse(written.as_bytes()).map_err(refused)?;
    Ok(Some(ShippedLoop { document }))
}

/// The commands of runx's own connector `method`'s turns and scripts call,
/// each once: what a loop of it gives.
#[must_use]
pub fn method_commands(method: &SkillMethodDefinition) -> Vec<String> {
    let mut commands = Vec::new();
    for step in &method.workflow.steps {
        let allowance = match &step.kind {
            runx_parser::StepKind::Agent(task) => &task.allowance,
            runx_parser::StepKind::Script(script) => &script.allowance,
            _ => continue,
        };
        for allowed in &allowance.operations {
            let operation = allowed.operation.as_str();
            if allowed.requirement.as_str() == runx_parser::CONTROL_CONNECTOR
                && !commands.iter().any(|listed| listed == operation)
            {
                commands.push(operation.to_owned());
            }
        }
    }
    commands
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use serde_json::Value;

    use super::{OWN_PACKAGE, shipped_loop};

    const STEP: &str =
        "    steps:\n      - id: tick\n        tool: data.digest\n        inputs: {value: hello}\n";

    /// A package `acme` at `root` with methods cycle, measure, strategise
    /// and once, which runs only as a run, shipping `template` as its loop.
    fn package(
        root: &Path,
        template: &str,
    ) -> Result<crate::LoadedSkillPackage, Box<dyn std::error::Error>> {
        fs::create_dir_all(root.join("loops"))?;
        fs::write(
            root.join("SKILL.md"),
            "---\nname: acme\ndescription: Shipped loop fixture.\n---\n\n# Acme\n",
        )?;
        fs::write(
            root.join("run.yaml"),
            format!(
                "version: \"0.1.0\"\nminimum_runx: 0.12.0\nmethods:\n  cycle:\n{STEP}  measure:\n{STEP}  strategise:\n{STEP}  once:\n    launches: [run]\n{STEP}"
            ),
        )?;
        fs::write(root.join("loops/acme.yaml"), template)?;
        Ok(crate::load_validated_skill_package(root)?)
    }

    /// The string at `pointer` in `document`.
    fn text(document: &serde_json::Map<String, Value>, pointer: &str) -> Option<String> {
        Value::Object(document.clone())
            .pointer(pointer)
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    /// A shipped loop names its own methods `.#<method>`, and a loop made
    /// from it calls them as the skill it's made from.
    #[test]
    fn a_shipped_loops_own_methods_are_named_as_the_skill_it_is_made_from()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let loaded = package(
            temp.path(),
            "calls: .#cycle\nbrief: Win.\ngoal:\n  says: Five replies a fortnight.\n  evaluator: .#measure\n  window: 14d\n  revise: .#strategise\n",
        )?;
        let shipped = shipped_loop(&loaded.package, "./skills/acme")?.ok_or("it ships a loop")?;
        assert_eq!(
            text(&shipped.document, "/calls"),
            Some("./skills/acme#cycle".to_owned())
        );
        assert_eq!(
            text(&shipped.document, "/goal/evaluator"),
            Some("./skills/acme#measure".to_owned())
        );
        assert_eq!(
            text(&shipped.document, "/goal/revise"),
            Some("./skills/acme#strategise".to_owned())
        );
        Ok(())
    }

    /// One that isn't its package's own loop is refused at its field: a
    /// method of another skill, one that doesn't run as a loop, one the
    /// package doesn't have, and an authority, which is the person's.
    #[test]
    fn a_shipped_loop_that_isnt_its_packages_own_is_refused_at_its_field()
    -> Result<(), Box<dyn std::error::Error>> {
        for (template, field, says) in [
            (
                "calls: acme/other#cycle\nbrief: Win.\n",
                "/calls",
                "names its own methods as .#<method>",
            ),
            (
                "calls: .#once\nbrief: Win.\n",
                "/calls",
                "does not support a loop's wake",
            ),
            (
                "calls: .#missing\nbrief: Win.\n",
                "/calls",
                "has no method missing",
            ),
            (
                "calls: .#cycle\nbrief: Win.\ngoal: {says: Win., evaluator: .#gone, window: 14d}\n",
                "/goal/evaluator",
                "has no method gone",
            ),
            (
                "calls: .#cycle\nbrief: Win.\nauthority: team\n",
                "/authority",
                "the person chooses",
            ),
        ] {
            let temp = tempfile::tempdir()?;
            let loaded = package(temp.path(), template)?;
            let refused = shipped_loop(&loaded.package, OWN_PACKAGE)
                .err()
                .ok_or_else(|| format!("{template} is refused"))?;
            assert_eq!(refused.field(), Some(field), "{template}: {refused}");
            assert!(refused.to_string().contains(says), "{template}: {refused}");
            assert!(refused.to_string().contains("loops/acme.yaml"), "{refused}");
        }
        Ok(())
    }

    /// The conversation's loop lists no commands, so it gives those its
    /// method declares, written into the loop made from it.
    #[test]
    fn a_shipped_loop_that_lists_no_commands_gives_its_methods()
    -> Result<(), Box<dyn std::error::Error>> {
        let agent = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/agent");
        let loaded = crate::load_validated_skill_package(&agent)?;
        let shipped =
            shipped_loop(&loaded.package, "runx/agent")?.ok_or("the agent ships a loop")?;
        assert_eq!(
            text(&shipped.document, "/calls"),
            Some("runx/agent#converse".to_owned())
        );
        let gives = shipped
            .document
            .get("commands")
            .and_then(|commands| commands.get("give"))
            .and_then(Value::as_array)
            .ok_or("it gives commands")?;
        assert!(
            gives.iter().any(|given| given == "loop.message"),
            "{gives:?}"
        );
        Ok(())
    }
}
