//! `runx loop new`: a loop from the loop its skill ships, made as `loop.new`
//! with `from` makes it, checked as a loop before it's written, and never
//! over a loop that's there.

use std::fs;

use crate::support::{repo_root, temp_root, unsigned_runx_command_at};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn runx(root: &std::path::Path, args: &[&str]) -> TestResult<std::process::Output> {
    let mut command = unsigned_runx_command_at(root);
    command.env("RUNX_CWD", root).args(args);
    crate::support::isolate_project(&mut command);
    Ok(command.output()?)
}

#[test]
fn a_loop_starts_from_the_template_its_skill_ships() -> TestResult {
    let root = temp_root("runx-loop-new");
    fs::create_dir_all(&root)?;

    let made = runx(&root, &["loop", "new", "runx/reflect", "daily"])?;
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    // It's the skill's own loop, its method named as the skill it's made
    // from: what it reads, keeps and wakes on as the package writes it.
    let file = runx_loops::LoopFile::parse(&fs::read(root.join("loops/daily.yaml"))?)?;
    let shipped = runx_loops::LoopFile::parse(&fs::read(
        repo_root()?.join("skills/reflect/loops/reflect.yaml"),
    )?)?;
    assert_eq!(file.calls.to_string(), "runx/reflect#reflect");
    assert_eq!(
        (&file.brief, &file.inputs, &file.on, &file.memory),
        (
            &shipped.brief,
            &shipped.inputs,
            &shipped.on,
            &shipped.memory
        )
    );

    let again = runx(&root, &["loop", "new", "runx/reflect", "daily"])?;
    assert!(!again.status.success());
    assert!(String::from_utf8_lossy(&again.stderr).contains("exists"));

    let none = runx(&root, &["loop", "new", "runx/memory", "remembering"])?;
    assert!(!none.status.success());
    assert_eq!(
        String::from_utf8_lossy(&none.stderr),
        "runx: runx/memory ships no loop\n"
    );
    assert!(!root.join("loops/remembering.yaml").exists());
    Ok(())
}

#[test]
fn a_template_that_isn_t_a_loop_is_never_copied() -> TestResult {
    let root = temp_root("runx-loop-template");
    let package = root.join("skills/watch");
    fs::create_dir_all(package.join("loops"))?;
    fs::write(
        package.join("SKILL.md"),
        "---\nname: watch\ndescription: Watch a page.\n---\n# watch\n\nWatch the page.\n",
    )?;
    fs::write(
        package.join("loops/daily.yaml"),
        "calls: watch\nbrief: Watch the page.\n",
    )?;

    let made = runx(&root, &["loop", "new", "./skills/watch", "daily"])?;
    assert!(!made.status.success());
    let said = String::from_utf8_lossy(&made.stderr);
    assert!(
        said.starts_with("runx: ./skills/watch: loops/daily.yaml: "),
        "{said}"
    );
    assert!(said.contains("names no method"), "{said}");
    assert!(!root.join("loops/daily.yaml").exists());
    Ok(())
}

#[test]
fn a_part_can_be_composed_but_cannot_start_a_run_or_loop() -> TestResult {
    let root = temp_root("runx-skill-launch");
    let package = crate::support::write_agent_task_skill(&root.join("skills"))?;
    fs::write(
        package.join("run.yaml"),
        r#"
minimum_runx: 0.12.0
default_method: intake
methods:
  intake:
    launches: [run]
    steps:
      - id: composed
        skill: .#parse
  parse:
    part: true
    steps:
      - id: parse
        agent: code-intake
        outputs:
          intake_report: { type: object, additionalProperties: true }
"#,
    )?;
    fs::create_dir_all(package.join("loops"))?;
    fs::write(
        package.join("loops/intake.yaml"),
        "calls: .#parse\nbrief: Read the next issue.\n",
    )?;
    for (args, message) in [
        (
            vec!["skill", "./skills/code-intake#parse"],
            "standalone run",
        ),
        (
            vec!["loop", "new", "./skills/code-intake", "intake"],
            "loop's wake",
        ),
    ] {
        let refused = runx(&root, &args)?;
        assert!(!refused.status.success());
        let said = String::from_utf8_lossy(&refused.stderr);
        assert!(said.contains(message), "{said}");
    }
    assert!(!root.join("loops/intake.yaml").exists());
    let started = runx(&root, &["skill", "./skills/code-intake", "--json"])?;
    let view: serde_json::Value = serde_json::from_slice(&started.stdout)?;
    assert_eq!(view["status"], "needs_agent", "{view}");
    assert_eq!(view["requests"][0]["id"], "composed#parse");
    Ok(())
}
