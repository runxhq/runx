use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use runx_cli::export::{ExportError, ExportPlan, Target, run_export_command};

use crate::support::temp_root;

#[test]
fn exports_public_skills_to_claude_global_with_absolute_delegation()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-claude-global")?;
    fixture.write_skill("visible", None)?;
    fixture.write_skill("hidden", Some("internal"))?;

    let report = run_export_command(
        &ExportPlan {
            target: Target::Claude,
            refs: Vec::new(),
            project: false,
            json: false,
        },
        &fixture.project,
        &fixture.env,
    )?;

    assert_eq!(report.exported.len(), 1);
    assert_eq!(report.exported[0].skill, "visible");
    let shim = fixture.read_home_file(".claude/skills/visible/SKILL.md")?;
    assert!(shim.contains(
        "allowed-tools: Bash(/opt/runx/bin/runx skill *) Bash(/opt/runx/bin/runx resume *)"
    ));
    assert!(!shim.contains("allowed-tools: Bash(/opt/runx/bin/runx *)"));
    assert!(shim.contains("/opt/runx/bin/runx skill"));
    assert!(
        shim.contains(
            fixture
                .project
                .join("skills/visible")
                .to_str()
                .unwrap_or_default()
        )
    );
    assert!(shim.contains("runx-export:claude"));
    assert!(!fixture.home.join(".claude/skills/hidden/SKILL.md").exists());
    Ok(())
}

#[test]
fn a_skill_whose_agent_makes_calls_runs_on_the_registered_server()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;

    let mut fixture = ExportFixture::new("runx-export-server")?;
    fixture.write_skill("plain", None)?;
    fixture.write_calling_skill("caller")?;
    let bin = fixture.root.join("bin");
    let log = fixture.root.join("claude.log");
    fs::create_dir_all(&bin)?;
    fs::write(
        bin.join("claude"),
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n",
            path_string(&log)?
        ),
    )?;
    fs::set_permissions(bin.join("claude"), fs::Permissions::from_mode(0o755))?;
    fixture.env.insert("PATH".to_owned(), path_string(&bin)?);

    let report = fixture.export(Target::Claude, &[])?;

    let server = report.mcp_server.ok_or("the server is registered")?;
    assert_eq!(server.name, "runx-local");
    assert!(server.registered);
    let caller_dir = path_string(&fixture.project.join("skills/caller").canonicalize()?)?;
    assert_eq!(server.refs, vec![caller_dir.clone()]);
    assert_eq!(
        fs::read_to_string(&log)?,
        format!(
            "mcp remove runx-local --scope user\nmcp add --scope user runx-local -- /opt/runx/bin/runx mcp {caller_dir}\n"
        )
    );
    let caller = fixture.read_home_file(".claude/skills/caller/SKILL.md")?;
    assert!(caller.contains("Call the `caller` tool"));
    assert!(caller.contains("mcp__runx-local__caller mcp__runx-local__turn_list"));
    assert!(!caller.contains("--package-digest"));
    let plain = fixture.read_home_file(".claude/skills/plain/SKILL.md")?;
    assert!(plain.contains("--package-digest"));
    assert!(!plain.contains("mcp__runx-local"));
    Ok(())
}

#[test]
fn without_the_host_cli_the_report_gives_the_registration_command()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-server-unregistered")?;
    fixture.write_calling_skill("caller")?;

    let report = fixture.export(Target::Claude, &[])?;

    let server = report.mcp_server.ok_or("the server is reported")?;
    assert!(!server.registered);
    assert!(
        server
            .command
            .starts_with("claude mcp add --scope user runx-local -- /opt/runx/bin/runx mcp "),
        "{}",
        server.command
    );
    Ok(())
}

#[test]
fn codex_config_tracks_exported_callers_and_keeps_everything_else()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-server-codex")?;
    fixture.write_skill("plain", None)?;
    fixture.write_calling_skill("caller")?;
    let existing =
        "# my settings\nmodel = \"chosen\"\n\n[mcp_servers.other]\ncommand = \"other\"\n";
    fs::create_dir_all(fixture.home.join(".codex"))?;
    fs::write(fixture.home.join(".codex/config.toml"), existing)?;

    fixture.export(Target::Codex, &[])?;

    let config = fixture.read_home_file(".codex/config.toml")?;
    assert!(config.starts_with(existing), "{config}");
    let parsed = config.parse::<toml_edit::DocumentMut>()?;
    let server = &parsed["mcp_servers"]["runx-local"];
    assert_eq!(server["command"].as_str(), Some("/opt/runx/bin/runx"));
    let args = server["args"].as_array().ok_or("args")?;
    assert_eq!(args.get(0).and_then(|arg| arg.as_str()), Some("mcp"));
    assert_eq!(args.len(), 2);
    assert!(server["startup_timeout_sec"].as_integer() > Some(10));

    // A later export updates what runx owns and keeps what the person set.
    let tuned = fixture.read_home_file(".codex/config.toml")?.replace(
        "tool_timeout_sec = 600",
        "tool_timeout_sec = 30\nenabled = false\nenv = { RUNX_HOME = \"/chosen\" }",
    );
    fs::write(fixture.home.join(".codex/config.toml"), tuned)?;
    fixture.export(Target::Codex, &[])?;
    let parsed = fixture
        .read_home_file(".codex/config.toml")?
        .parse::<toml_edit::DocumentMut>()?;
    let server = &parsed["mcp_servers"]["runx-local"];
    assert_eq!(server["command"].as_str(), Some("/opt/runx/bin/runx"));
    assert_eq!(server["tool_timeout_sec"].as_integer(), Some(30));
    assert_eq!(server["enabled"].as_bool(), Some(false));
    assert_eq!(server["env"]["RUNX_HOME"].as_str(), Some("/chosen"));

    // A partial export of another skill keeps what an earlier one registered.
    fixture.export(Target::Codex, &["plain"])?;
    let parsed = fixture
        .read_home_file(".codex/config.toml")?
        .parse::<toml_edit::DocumentMut>()?;
    assert_eq!(
        parsed["mcp_servers"]["runx-local"]["args"]
            .as_array()
            .map(toml_edit::Array::len),
        Some(2)
    );

    // Once no exported skill needs it, the entry is gone and the rest remains.
    fs::remove_dir_all(fixture.project.join("skills/caller"))?;
    let report = fixture.export(Target::Codex, &[])?;
    assert!(report.mcp_server.is_none());
    let config = fixture.read_home_file(".codex/config.toml")?;
    assert!(!config.contains("runx-local"), "{config}");
    assert!(config.contains("[mcp_servers.other]"), "{config}");
    Ok(())
}

#[test]
fn exports_claude_project_scope_with_project_relative_skill_ref()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-claude-project")?;
    fixture.write_skill("visible", None)?;

    run_export_command(
        &ExportPlan {
            target: Target::Claude,
            refs: Vec::new(),
            project: true,
            json: false,
        },
        &fixture.project,
        &fixture.env,
    )?;

    let shim = fixture.read_project_file(".claude/skills/visible/SKILL.md")?;
    assert!(shim.contains("/opt/runx/bin/runx skill 'skills/visible#default'"));
    assert!(shim.contains("--inputs -"));
    assert!(!shim.contains("objective=fixture"));
    assert!(!shim.contains(&format!(
        "runx skill {}",
        fixture.project.to_str().unwrap_or_default()
    )));
    // The export is committed, so it names its source the same way on every
    // machine.
    assert!(shim.contains("<!-- runx-export:claude source=skills/visible package-digest="));
    assert!(!shim.contains(fixture.project.to_str().unwrap_or_default()));
    Ok(())
}

#[test]
fn a_project_export_runs_runx_from_path() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-claude-project-path")?;
    fixture.write_skill("visible", None)?;
    let mut env = fixture.env.clone();
    env.remove("RUNX_EXPORT_BIN");

    let plan = |project| ExportPlan {
        target: Target::Claude,
        refs: Vec::new(),
        project,
        json: false,
    };
    run_export_command(&plan(true), &fixture.project, &env)?;
    let shim = fixture.read_project_file(".claude/skills/visible/SKILL.md")?;
    assert!(shim.contains("allowed-tools: Bash(runx skill *) Bash(runx resume *)"));

    // A user export stays pinned to this machine's binary.
    run_export_command(&plan(false), &fixture.project, &env)?;
    let shim = fixture.read_home_file(".claude/skills/visible/SKILL.md")?;
    assert!(!shim.contains("allowed-tools: Bash(runx skill *)"));
    Ok(())
}

#[test]
fn explicit_ref_rejects_internal_skill() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-explicit-internal")?;
    fixture.write_skill("hidden", Some("internal"))?;

    let error = match run_export_command(
        &ExportPlan {
            target: Target::Claude,
            refs: vec!["hidden".to_owned()],
            project: false,
            json: false,
        },
        &fixture.project,
        &fixture.env,
    ) {
        Ok(_) => return Err("internal skills were exported into agent discovery".into()),
        Err(error) => error,
    };

    assert!(
        error.to_string().contains(
            "cannot export hidden as an agent skill because it is a part other skills call"
        ),
        "{error}"
    );
    assert!(!fixture.home.join(".claude/skills/hidden/SKILL.md").exists());

    // Memory is runx's own part: a host keeps its own memory.
    let error = run_export_command(
        &ExportPlan {
            target: Target::Claude,
            refs: vec!["runx/memory".to_owned()],
            project: false,
            json: false,
        },
        &fixture.project,
        &fixture.env,
    )
    .err()
    .ok_or("runx/memory was exported to a host")?;
    assert!(
        error
            .to_string()
            .contains("cannot export memory as an agent skill because it is a part"),
        "{error}"
    );
    assert!(!fixture.home.join(".claude/skills/memory/SKILL.md").exists());
    Ok(())
}

#[test]
fn codex_global_writes_shim_and_idempotent_permission_block()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-codex")?;
    fixture.write_skill("visible", None)?;
    fs::create_dir_all(fixture.home.join(".codex/rules"))?;
    fs::write(
        fixture.home.join(".codex/rules/default.rules"),
        "# existing approval\nallow_rule(pattern = [\"git\", \"status\"])\n",
    )?;

    run_export_command(
        &ExportPlan {
            target: Target::Codex,
            refs: Vec::new(),
            project: false,
            json: false,
        },
        &fixture.project,
        &fixture.env,
    )?;
    run_export_command(
        &ExportPlan {
            target: Target::Codex,
            refs: Vec::new(),
            project: false,
            json: false,
        },
        &fixture.project,
        &fixture.env,
    )?;

    let shim = fixture.read_home_file(".agents/skills/visible/SKILL.md")?;
    assert!(shim.contains("name: visible"));
    assert!(!shim.contains("allowed-tools"));
    assert!(shim.contains("--inputs -"));
    assert!(!shim.contains("objective=fixture"));
    assert!(shim.contains("this home's own local key"));
    assert!(shim.contains("complete signer tuple"));
    assert!(shim.contains("If runx returns `needs_agent` or `needs_approval`"));
    assert!(shim.contains("digest-bound request artifact"));
    assert!(shim.contains("full pending request id and its request_digest"));
    assert!(!shim.contains("turn_call"));
    assert!(shim.contains("resume \"<run_id>\" - --package-digest sha256:"));
    assert!(shim.contains("--closure-digest sha256:"));
    assert!(shim.contains("runx-export:codex"));
    let rules = fixture.read_home_file(".codex/rules/default.rules")?;
    assert!(rules.contains("# existing approval"));
    assert_eq!(rules.matches("runx-export start").count(), 1);
    assert_eq!(
        rules
            .matches("prefix_rule(pattern = [\"runx\", \"skill\"]")
            .count(),
        1
    );
    assert_eq!(
        rules
            .matches("prefix_rule(pattern = [\"runx\", \"resume\"]")
            .count(),
        1
    );
    assert_eq!(
        rules
            .matches("prefix_rule(pattern = [\"/opt/runx/bin/runx\", \"skill\"]")
            .count(),
        1
    );
    assert_eq!(
        rules
            .matches("prefix_rule(pattern = [\"/opt/runx/bin/runx\", \"resume\"]")
            .count(),
        1
    );
    Ok(())
}

#[test]
fn codex_exports_runtime_self_skill_as_native_instructions()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-native-runtime-guide")?;
    fs::write(
        fixture.project.join("SKILL.md"),
        r#"---
name: runx
description: Use the Runx runtime.
---
# Runx operator guide

Choose the smallest governed skill and invoke it with `runx skill`.
"#,
    )?;

    run_export_command(
        &ExportPlan {
            target: Target::Codex,
            refs: Vec::new(),
            project: false,
            json: false,
        },
        &fixture.project,
        &fixture.env,
    )?;

    let shim = fixture.read_home_file(".agents/skills/runx/SKILL.md")?;
    assert!(shim.contains("# Runx operator guide"));
    assert!(shim.contains("Choose the smallest governed skill"));
    assert!(shim.contains("runx-export:codex"));
    assert!(!shim.contains("/opt/runx/bin/runx skill"));
    assert!(!shim.contains("--prompt \"<prompt>\""));
    Ok(())
}

#[test]
fn codex_global_initializes_missing_codex_home() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-codex-first-run")?;
    fixture.write_skill("visible", None)?;

    let report = run_export_command(
        &ExportPlan {
            target: Target::Codex,
            refs: Vec::new(),
            project: false,
            json: false,
        },
        &fixture.project,
        &fixture.env,
    )?;

    assert_eq!(report.exported.len(), 1);
    assert_eq!(report.exported[0].skill, "visible");
    assert!(
        fixture
            .home
            .join(".agents/skills/visible/SKILL.md")
            .exists()
    );
    assert!(fixture.home.join(".codex/rules/default.rules").exists());
    let rules = fixture.read_home_file(".codex/rules/default.rules")?;
    assert!(rules.contains("prefix_rule(pattern = [\"runx\", \"skill\"]"));
    assert!(rules.contains("prefix_rule(pattern = [\"runx\", \"resume\"]"));
    assert!(rules.contains("prefix_rule(pattern = [\"/opt/runx/bin/runx\", \"skill\"]"));
    assert!(rules.contains("prefix_rule(pattern = [\"/opt/runx/bin/runx\", \"resume\"]"));
    Ok(())
}

/// A global export writes under the user's home. An empty or relative HOME is
/// none, so the export is refused before it writes anything, rather than
/// writing wherever runx runs; an empty CODEX_HOME is no Codex home either,
/// so Codex's config stays under the user's.
#[test]
fn a_global_export_needs_a_rooted_home() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-rooted-home")?;
    fixture.write_calling_skill("caller")?;
    let global = |target, env: &BTreeMap<String, String>| {
        run_export_command(
            &ExportPlan {
                target,
                refs: Vec::new(),
                project: false,
                json: false,
            },
            &fixture.project,
            env,
        )
    };
    for home in ["", "home"] {
        let mut env = fixture.env.clone();
        env.insert("HOME".to_owned(), home.to_owned());
        for target in [Target::Claude, Target::Codex] {
            let Err(refused) = global(target, &env) else {
                return Err(format!("{target:?} with HOME={home:?} is refused").into());
            };
            assert!(
                refused
                    .to_string()
                    .contains("a global export writes under the user's home"),
                "{refused}"
            );
        }
    }
    for written in [".claude", ".agents", ".codex", "home"] {
        assert!(!fixture.project.join(written).exists(), "{written}");
    }

    let mut env = fixture.env.clone();
    env.insert("CODEX_HOME".to_owned(), String::new());
    global(Target::Codex, &env)?;
    let config = fixture.read_home_file(".codex/config.toml")?;
    assert!(config.contains("[mcp_servers.runx-local]"), "{config}");
    Ok(())
}

#[test]
fn exports_default_method_inputs_when_skill_frontmatter_has_none()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-method-inputs")?;
    fixture.write_skill_with_method_inputs("code-plan")?;

    run_export_command(
        &ExportPlan {
            target: Target::Codex,
            refs: Vec::new(),
            project: false,
            json: false,
        },
        &fixture.project,
        &fixture.env,
    )?;

    let shim = fixture.read_home_file(".agents/skills/code-plan/SKILL.md")?;
    assert!(shim.contains("--inputs -"));
    assert!(!shim.contains("objective=fixture"));
    assert!(shim.contains("RUNX_INPUTS_JSON"));
    assert!(!shim.contains("\"input_schema\""));
    assert!(!shim.contains("\"required\": ["));
    assert!(shim.contains("skill inspect"));
    assert!(
        shim.contains(
            "Report an external mutation only when the result contains provider evidence"
        )
    );
    assert!(shim.contains("--package-digest sha256:"));
    assert!(shim.contains("--closure-digest sha256:"));
    assert!(!shim.contains("Do not perform the work yourself"));
    Ok(())
}

/// An export lists each method by its own description, the default's
/// beside its heading and each other method's in the index.
#[test]
fn an_export_lists_each_method_with_its_own_description() -> Result<(), Box<dyn std::error::Error>>
{
    let fixture = ExportFixture::new("runx-export-method-descriptions")?;
    let repo = crate::support::repo_root()?;
    copy_tree(
        &repo.join("skills/github"),
        &fixture.project.join("skills/github"),
    )?;
    copy_tree(
        &repo.join("connectors/github"),
        &fixture.project.join("connectors/github"),
    )?;

    run_export_command(
        &ExportPlan {
            target: Target::Claude,
            refs: vec!["github".to_owned()],
            project: false,
            json: false,
        },
        &fixture.project,
        &fixture.env,
    )?;

    let shim = fixture.read_home_file(".claude/skills/github/SKILL.md")?;
    let descriptions = crate::support::method_descriptions("skills/github")?;
    let (_, read) = &crate::support::github_method_descriptions()?[0];
    let default_section = shim
        .split("## Default method: `github`")
        .nth(1)
        .ok_or("the export names its default method")?;
    assert!(
        default_section.trim_start().starts_with(read.as_str()),
        "{shim}"
    );
    let index = shim
        .split("## Other methods")
        .nth(1)
        .ok_or("the export indexes its other methods")?;
    let mut listed = 0;
    for line in index.lines().filter(|line| line.starts_with("- `")) {
        let name = line
            .trim_start_matches("- `")
            .split('`')
            .next()
            .ok_or("a listed method's name")?;
        let description = descriptions
            .get(name)
            .cloned()
            .flatten()
            .ok_or_else(|| format!("{name} has no description"))?;
        assert!(line.contains(&description), "{name}: {line}");
        listed += 1;
    }
    assert!(listed >= 2, "{index}");
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), Box<dyn std::error::Error>> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

#[test]
fn omits_multi_method_skill_without_default() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-multi-method-selection")?;
    fixture.write_multi_method_skill_without_default("acme-operator")?;

    let report = run_export_command(
        &ExportPlan {
            target: Target::Codex,
            refs: Vec::new(),
            project: false,
            json: false,
        },
        &fixture.project,
        &fixture.env,
    )?;

    assert!(report.exported.is_empty());
    assert!(
        !fixture
            .home
            .join(".agents/skills/acme-operator/SKILL.md")
            .exists()
    );
    Ok(())
}

#[test]
fn generated_shims_are_compact_digest_bound_and_detect_drift()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-digest-bound")?;
    fixture.write_skill("visible", None)?;

    run_export_command(
        &ExportPlan {
            target: Target::Codex,
            refs: Vec::new(),
            project: false,
            json: false,
        },
        &fixture.project,
        &fixture.env,
    )?;

    let shim = fixture.read_home_file(".agents/skills/visible/SKILL.md")?;
    assert!(
        shim.len() < 16 * 1024,
        "compact shim was {} bytes",
        shim.len()
    );
    assert_eq!(shim.matches("--package-digest sha256:").count(), 2);
    assert_eq!(shim.matches("--closure-digest sha256:").count(), 2);
    assert!(!shim.contains("Input contract:"));

    let package_digest = flag_value(&shim, "--package-digest")?;
    let closure_digest = flag_value(&shim, "--closure-digest")?;
    let manual = fixture.project.join("skills/visible/SKILL.md");
    fs::write(
        &manual,
        "---\nname: visible\ndescription: Export visible through runx after a source change.\n---\n# visible\n\n## Agent task: visible\n\nChanged instructions.\n",
    )?;

    let output = crate::support::unsigned_runx_command_at(&fixture.project)
        .args([
            "skill",
            &format!(
                "{}#default",
                fixture
                    .project
                    .join("skills/visible")
                    .to_str()
                    .ok_or("skill path")?
            ),
            "-i",
            "objective=prove stale export refusal",
            "--package-digest",
            package_digest,
            "--closure-digest",
            closure_digest,
            "--json",
        ])
        .output()?;
    assert!(!output.status.success());
    let error = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(error.contains("package digest mismatch"), "{error}");

    let report = run_export_command(
        &ExportPlan {
            target: Target::Codex,
            refs: Vec::new(),
            project: false,
            json: false,
        },
        &fixture.project,
        &fixture.env,
    )?;
    assert_eq!(report.warnings.len(), 1);
    assert!(report.warnings[0].contains("replaced stale managed export"));
    Ok(())
}

fn flag_value<'a>(contents: &'a str, flag: &str) -> Result<&'a str, Box<dyn std::error::Error>> {
    contents
        .split_once(&format!("{flag} "))
        .and_then(|(_, suffix)| suffix.split_whitespace().next())
        .ok_or_else(|| format!("missing {flag} in generated shim").into())
}

#[test]
fn a_skill_in_a_skill_root_exports_by_its_name() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-skill-root-ref")?;
    let skill_root = fixture.write_skill_root_skill_with_method_inputs("code-plan")?;
    let mut env = fixture.env.clone();
    env.insert("RUNX_SKILL_ROOTS".to_owned(), path_string(&skill_root)?);

    let report = run_export_command(
        &ExportPlan {
            target: Target::Codex,
            refs: vec!["code-plan".to_owned()],
            project: false,
            json: false,
        },
        &fixture.project,
        &env,
    )?;

    assert_eq!(report.exported.len(), 1);
    assert_eq!(report.exported[0].skill, "code-plan");
    let shim = fixture.read_home_file(".agents/skills/code-plan/SKILL.md")?;
    assert!(shim.contains("skill "));
    assert!(shim.contains("/skills/code-plan"));
    assert!(shim.contains("--inputs -"));
    assert!(!shim.contains("objective=fixture"));
    Ok(())
}

#[test]
fn reexport_prunes_only_marked_generated_files() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-prune")?;
    fixture.write_skill("visible", None)?;
    let managed = fixture.home.join(".claude/skills/stale/SKILL.md");
    let foreign = fixture.home.join(".claude/skills/foreign/SKILL.md");
    let manual = fixture.home.join(".claude/skills/manual/SKILL.md");
    fs::create_dir_all(managed.parent().ok_or("managed parent")?)?;
    fs::create_dir_all(foreign.parent().ok_or("foreign parent")?)?;
    fs::create_dir_all(manual.parent().ok_or("manual parent")?)?;
    fs::write(
        &managed,
        format!(
            "---\nname: stale\ndescription: stale fixture.\n---\n<!-- runx-export:claude source={} package-digest=sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa - generated, do not edit -->\n",
            fs::canonicalize(&fixture.project)?
                .join("skills/stale")
                .display()
        ),
    )?;
    fs::write(
        &foreign,
        "---\nname: foreign\ndescription: foreign fixture.\n---\n<!-- runx-export:claude source=/another/workspace/skills/foreign package-digest=sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa - generated, do not edit -->\n",
    )?;
    fs::write(
        &manual,
        "---\nname: manual\ndescription: manual fixture.\n---\n# Hand-authored\n",
    )?;

    let report = run_export_command(
        &ExportPlan {
            target: Target::Claude,
            refs: Vec::new(),
            project: false,
            json: false,
        },
        &fixture.project,
        &fixture.env,
    )?;

    assert_eq!(report.pruned.len(), 1);
    assert!(!managed.exists());
    assert!(foreign.exists());
    assert!(manual.exists());
    Ok(())
}

#[test]
fn full_export_outside_a_skill_workspace_fails_before_pruning()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-invalid-root")?;
    let unrelated = fixture.project.join("unrelated");
    let managed = fixture.home.join(".agents/skills/existing/SKILL.md");
    fs::create_dir_all(&unrelated)?;
    fs::create_dir_all(managed.parent().ok_or("managed parent")?)?;
    fs::write(
        &managed,
        format!(
            "---\nname: existing\ndescription: existing fixture.\n---\n<!-- runx-export:codex source={} package-digest=sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa - generated, do not edit -->\n",
            fixture.project.join("skills/existing").display()
        ),
    )?;

    let Err(error) = run_export_command(
        &ExportPlan {
            target: Target::Codex,
            refs: Vec::new(),
            project: false,
            json: false,
        },
        &unrelated,
        &fixture.env,
    ) else {
        return Err("an unrelated directory must not become a destructive full export".into());
    };

    match error {
        ExportError::InvalidArgs(message) => {
            assert!(message.contains("is not a skill workspace"));
        }
        other => return Err(format!("unexpected error: {other}").into()),
    }
    assert!(managed.exists());
    Ok(())
}

#[test]
fn export_refuses_to_overwrite_an_unmanaged_skill() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-unmanaged-collision")?;
    fixture.write_skill("visible", None)?;
    let manual = fixture.home.join(".agents/skills/visible/SKILL.md");
    fs::create_dir_all(manual.parent().ok_or("manual parent")?)?;
    fs::write(
        &manual,
        "---\nname: visible\ndescription: visible fixture.\n---\n# Hand-authored\n",
    )?;

    let Err(error) = run_export_command(
        &ExportPlan {
            target: Target::Codex,
            refs: Vec::new(),
            project: false,
            json: false,
        },
        &fixture.project,
        &fixture.env,
    ) else {
        return Err("an unmanaged skill collision must fail closed".into());
    };

    match error {
        ExportError::InvalidArgs(message) => {
            assert!(message.contains("is not managed by this export"));
        }
        other => return Err(format!("unexpected error: {other}").into()),
    }
    assert_eq!(
        fs::read_to_string(manual)?,
        "---\nname: visible\ndescription: visible fixture.\n---\n# Hand-authored\n"
    );
    Ok(())
}

#[test]
fn explicit_ref_export_preserves_other_managed_skills() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-explicit-preserves")?;
    fixture.write_skill("first", None)?;
    fixture.write_skill("second", None)?;

    run_export_command(
        &ExportPlan {
            target: Target::Codex,
            refs: Vec::new(),
            project: false,
            json: false,
        },
        &fixture.project,
        &fixture.env,
    )?;

    let report = run_export_command(
        &ExportPlan {
            target: Target::Codex,
            refs: vec!["first".to_owned()],
            project: false,
            json: false,
        },
        &fixture.project,
        &fixture.env,
    )?;

    assert!(report.pruned.is_empty());
    assert!(fixture.home.join(".agents/skills/first/SKILL.md").exists());
    assert!(fixture.home.join(".agents/skills/second/SKILL.md").exists());
    Ok(())
}

#[test]
fn codex_project_scope_uses_agent_skills_without_approval_rules()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-codex-project")?;
    fixture.write_skill("visible", None)?;
    let report = run_export_command(
        &ExportPlan {
            target: Target::Codex,
            refs: Vec::new(),
            project: true,
            json: false,
        },
        &fixture.project,
        &fixture.env,
    )?;
    let shim = fixture.read_project_file(".agents/skills/visible/SKILL.md")?;
    assert!(shim.contains("skill 'skills/visible#default'"));
    assert!(!shim.contains(fixture.project.to_str().ok_or("project path")?));
    assert!(report.rules_file.is_none());
    assert!(!fixture.project.join(".codex/rules").exists());
    assert!(!fixture.home.join(".codex/rules").exists());
    Ok(())
}

#[test]
fn generated_project_shims_resolve_after_the_project_moves()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-relocated-project")?;
    fixture.write_skill("visible", None)?;
    for target in [Target::Codex, Target::Claude] {
        run_export_command(
            &ExportPlan {
                target,
                refs: Vec::new(),
                project: true,
                json: false,
            },
            &fixture.project,
            &fixture.env,
        )?;
    }
    let moved = fixture.root.join("moved project with spaces");
    fs::rename(&fixture.project, &moved)?;
    for host in [".agents", ".claude"] {
        let shim = moved.join(host).join("skills/visible");
        for path in [shim.clone(), shim.join("SKILL.md")] {
            let output = crate::support::unsigned_runx_command_at(&moved)
                .args(["skill", "inspect"])
                .arg(path)
                .arg("--json")
                .output()?;
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            let report: serde_json::Value = serde_json::from_slice(&output.stdout)?;
            assert_eq!(
                report["package_digest"],
                runx_runtime::load_validated_skill_package(&moved.join("skills/visible"))?
                    .package
                    .package_digest
            );
        }
    }
    fs::write(
        moved.join("skills/visible/SKILL.md"),
        "---\nname: visible\ndescription: Changed source.\n---\n# Changed\n\n## Agent task: visible\n\nChanged instructions.\n",
    )?;
    let output = crate::support::unsigned_runx_command_at(&moved)
        .args(["skill", "inspect"])
        .arg(moved.join(".agents/skills/visible"))
        .arg("--json")
        .output()?;
    assert!(!output.status.success());
    let refused: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert!(
        refused["error"]["message"]
            .as_str()
            .ok_or("error")?
            .contains("is stale")
    );
    Ok(())
}

#[test]
fn rejects_skill_names_that_escape_export_directory() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-path-traversal")?;
    let dir = fixture.project.join("skills").join("bad");
    fs::create_dir_all(&dir)?;
    fs::write(
        dir.join("SKILL.md"),
        "---\nname: ../outside\ndescription: Escape attempt.\n---\n# bad\n",
    )?;

    let error = match run_export_command(
        &ExportPlan {
            target: Target::Claude,
            refs: Vec::new(),
            project: false,
            json: false,
        },
        &fixture.project,
        &fixture.env,
    ) {
        Ok(_) => return Err("unsafe skill name should fail".into()),
        Err(error) => error,
    };

    assert!(
        error.to_string().contains("name '../outside' must be"),
        "unexpected error: {error}"
    );
    assert!(!fixture.home.join(".claude/outside/SKILL.md").exists());
    Ok(())
}

#[test]
fn json_inputs_do_not_become_shell_flags() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-json-input-names")?;
    for (name, input_name) in [("punctuation", "bad$name"), ("flag", "json")] {
        fixture.write_skill_with_input(name, input_name)?;
    }
    let report = run_export_command(
        &ExportPlan {
            target: Target::Claude,
            refs: Vec::new(),
            project: false,
            json: false,
        },
        &fixture.project,
        &fixture.env,
    )?;
    assert_eq!(report.exported.len(), 2);
    for name in ["punctuation", "flag"] {
        let shim = fixture.read_home_file(&format!(".claude/skills/{name}/SKILL.md"))?;
        assert!(shim.contains("--inputs -"));
        assert!(!shim.contains("-i "));
    }
    Ok(())
}

/// A public package whose default method no sealed test proves is offered
/// to no host: a full export leaves it out, and naming it is refused.
#[test]
fn rejects_public_package_without_standalone_proof() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-composed-only")?;
    fixture.write_skill("stage", None)?;
    let test = fixture
        .project
        .join("skills/stage/tests/export-operator-journeys.yaml");
    fs::write(
        &test,
        fs::read_to_string(&test)?.replace("status: sealed", "status: needs_agent"),
    )?;
    let plan = |refs: Vec<String>| ExportPlan {
        target: Target::Claude,
        refs,
        project: false,
        json: false,
    };
    let report = run_export_command(&plan(Vec::new()), &fixture.project, &fixture.env)?;
    assert!(report.exported.is_empty(), "{:?}", report.exported);
    let error = run_export_command(
        &plan(vec!["stage".to_owned()]),
        &fixture.project,
        &fixture.env,
    )
    .err()
    .ok_or("package without standalone proof exported")?;
    assert!(
        error.to_string().contains(
            "cannot export stage as an agent skill because its default method has no sealed standalone invocation contract"
        ),
        "{error}"
    );
    assert!(!fixture.home.join(".claude/skills/stage/SKILL.md").exists());
    Ok(())
}

#[test]
fn exported_contract_drives_typed_inputs_bound_resume_and_verified_receipt()
-> Result<(), Box<dyn std::error::Error>> {
    use serde_json::{Value, json};
    use std::io::Write;
    use std::process::Stdio;

    let fixture = ExportFixture::new("runx-export-cold-journey")?;
    fixture.write_skill_with_method_inputs("compose")?;
    let source = fixture.project.join("skills/compose");
    let profile = source.join("run.yaml");
    let yaml = fs::read_to_string(&profile)?.replace(
        "        outputs:",
        "        inputs:\n          objective: $input.objective\n          principal: $input.principal\n          provider_context: $input.provider_context\n        outputs:",
    );
    fs::write(profile, yaml)?;
    run_export_command(
        &ExportPlan {
            target: Target::Codex,
            refs: Vec::new(),
            project: false,
            json: false,
        },
        &fixture.project,
        &fixture.env,
    )?;
    let shim = fixture.read_home_file(".agents/skills/compose/SKILL.md")?;
    let exported_source = fixture.home.join(".agents/skills/compose");
    let package = flag_value(&shim, "--package-digest")?;
    let closure = flag_value(&shim, "--closure-digest")?;
    let exported_plan = {
        let mut reference = exported_source.clone().into_os_string();
        reference.push("#plan");
        reference
    };
    let inspected = crate::support::unsigned_runx_command_at(&fixture.project)
        .arg("skill")
        .arg("inspect")
        .arg(&exported_plan)
        .arg("--json")
        .output()?;
    let inspected: Value = serde_json::from_slice(&inspected.stdout)?;
    // Test setup is not a public invocation example.
    assert!(
        inspected["method"]["input_schema"]["examples"].is_null(),
        "{inspected}"
    );
    let inputs = json!({"objective": "review the user's actual task", "principal": "local operator",
        "provider_context": {"ready": false, "nested": [true, 3, "quotes \" and newline\n"]}});
    let mut child = crate::support::unsigned_runx_command_at(&fixture.project)
        .arg("skill")
        .arg(&exported_plan)
        .args([
            "--inputs",
            "-",
            "--package-digest",
            package,
            "--closure-digest",
            closure,
            "--json",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .ok_or("input stdin")?
        .write_all(serde_json::to_string(&inputs)?.as_bytes())?;
    let started = child.wait_with_output()?;
    assert_eq!(
        started.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&started.stderr)
    );
    let started: Value = serde_json::from_slice(&started.stdout)?;
    assert_eq!(started["status"], "needs_agent", "{started}");
    let request = &started["requests"][0];
    let run_id = started["run_id"].as_str().ok_or("run id")?;
    let id = request["id"].as_str().ok_or("request id")?;
    let digest = request["request_digest"].as_str().ok_or("request digest")?;
    let artifact = request["artifact"]["path"]
        .as_str()
        .ok_or("artifact path")?;
    let artifact: Value = serde_json::from_slice(&fs::read(fixture.project.join(artifact))?)?;
    assert_eq!(artifact["invocation"]["envelope"]["inputs"], inputs);

    let envelope = shim
        .split_once("```json\n")
        .ok_or("answer example")?
        .1
        .split_once("\n```")
        .ok_or("answer example end")?
        .0;
    let mut answer: Value = serde_json::from_str(envelope)?;
    let mut bound = answer["answers"]
        .as_object_mut()
        .ok_or("answers")?
        .remove("<request-id>")
        .ok_or("answer slot")?;
    bound["request_digest"] = json!(digest);
    bound["value"] =
        json!({"result": {"summary": "reviewed the supplied task; provider is not ready"}});
    answer["answers"][id] = bound;
    let mut child = crate::support::unsigned_runx_command_at(&fixture.project)
        .args([
            "resume",
            run_id,
            "-",
            "--package-digest",
            package,
            "--closure-digest",
            closure,
            "--json",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .ok_or("resume stdin")?
        .write_all(serde_json::to_string(&answer)?.as_bytes())?;
    let completed = child.wait_with_output()?;
    assert!(
        completed.status.success(),
        "{}",
        String::from_utf8_lossy(&completed.stderr)
    );
    let completed: Value = serde_json::from_slice(&completed.stdout)?;
    assert_eq!(completed["status"], "sealed", "{completed}");
    assert_eq!(completed["outcome"], "completed", "{completed}");
    let receipt = completed["receipt_id"].as_str().ok_or("receipt id")?;
    fs::write(
        fixture
            .project
            .join(".runx/receipts")
            .join(format!("sha256-{}.json", "a".repeat(64))),
        "{",
    )?;
    let verified = crate::support::unsigned_runx_command_at(&fixture.project)
        .args(["verify", receipt, "--json"])
        .output()?;
    assert!(
        verified.status.success(),
        "{}",
        String::from_utf8_lossy(&verified.stderr)
    );
    let verified: Value = serde_json::from_slice(&verified.stdout)?;
    assert_eq!(verified["valid"], true, "{verified}");
    Ok(())
}

struct ExportFixture {
    root: PathBuf,
    project: PathBuf,
    home: PathBuf,
    env: BTreeMap<String, String>,
}

impl ExportFixture {
    fn new(prefix: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let root = temp_root(prefix);
        let project = root.join("project");
        let home = root.join("home");
        fs::create_dir_all(&project)?;
        fs::create_dir_all(&home)?;
        let env = [
            ("HOME".to_owned(), path_string(&home)?),
            (
                "RUNX_EXPORT_BIN".to_owned(),
                "/opt/runx/bin/runx".to_owned(),
            ),
        ]
        .into_iter()
        .collect();
        Ok(Self {
            root,
            project,
            home,
            env,
        })
    }

    fn write_skill(
        &self,
        name: &str,
        visibility: Option<&str>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.write_skill_with_input_and_visibility(name, "objective", visibility)
    }

    fn write_skill_with_input(
        &self,
        name: &str,
        input_name: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.write_skill_with_input_and_visibility(name, input_name, None)
    }

    fn write_skill_with_input_and_visibility(
        &self,
        name: &str,
        input_name: &str,
        visibility: Option<&str>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = self.project.join("skills").join(name);
        fs::create_dir_all(&dir)?;
        fs::write(
            dir.join("SKILL.md"),
            format!(
                "---\nname: {name}\ndescription: Export {name} through runx.\n---\n# {name}\n\n## Agent task: {name}\n\nRun the governed skill.\n"
            ),
        )?;
        fs::write(
            dir.join("run.yaml"),
            format!(
                "minimum_runx: 0.12.0\ncatalog:\n  visibility: {}\nmethods:\n  default:\n    inputs:\n      {input_name}:\n        type: string\n        description: Work to perform.\n    steps:\n      - id: default\n        agent: {name}\n        outputs:\n          result: {{type: object}}\n",
                visibility.unwrap_or("public")
            ),
        )?;
        write_readiness_test(&dir, name, "default", &[input_name])
    }

    fn write_skill_with_method_inputs(&self, name: &str) -> Result<(), Box<dyn std::error::Error>> {
        let dir = self.project.join("skills").join(name);
        Self::write_method_input_skill_at(&dir, name)
    }

    fn write_multi_method_skill_without_default(
        &self,
        name: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = self.project.join("skills").join(name);
        fs::create_dir_all(&dir)?;
        fs::write(
            dir.join("SKILL.md"),
            format!(
                "---\nname: {name}\ndescription: Operate one bounded board action.\n---\n# {name}\n"
            ),
        )?;
        fs::write(
            dir.join("run.yaml"),
            "minimum_runx: 0.12.0\ncatalog:\n  visibility: public\nmethods:\n  payments:\n    result_from: [read]\n    steps:\n      - id: read\n        tool: data.compare\n  payout_preflight:\n    inputs:\n      claim:\n        type: string\n    result_from: [read]\n    steps:\n      - id: read\n        tool: data.compare\n",
        )?;
        Ok(())
    }

    fn write_skill_root_skill_with_method_inputs(
        &self,
        name: &str,
    ) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let root = self.root.join("skills");
        Self::write_method_input_skill_at(&root.join(name), name)?;
        Ok(root)
    }

    fn write_method_input_skill_at(
        dir: &Path,
        name: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        fs::create_dir_all(dir)?;
        fs::write(
            dir.join("SKILL.md"),
            format!(
                "---\nname: {name}\ndescription: Export {name} through runx.\n---\n# {name}\n\n## Agent task: {name}\n\nPlan the bounded send.\n"
            ),
        )?;
        fs::write(
            dir.join("run.yaml"),
            format!(
                "minimum_runx: 0.12.0\ncatalog:\n  visibility: public\nmethods:\n  plan:\n    inputs:\n      objective:\n        type: string\n        description: Bounded send objective.\n      principal:\n        type: string\n        description: Principal represented by the send.\n      provider_context:\n        description: Provider readiness.\n        optional: true\n    steps:\n      - id: plan\n        agent: {name}\n        outputs:\n          result: {{type: object}}\n"
            ),
        )?;
        write_readiness_test(dir, name, "plan", &["objective", "principal"])
    }

    fn read_home_file(&self, relative: &str) -> Result<String, Box<dyn std::error::Error>> {
        Ok(fs::read_to_string(self.home.join(relative))?)
    }

    fn read_project_file(&self, relative: &str) -> Result<String, Box<dyn std::error::Error>> {
        Ok(fs::read_to_string(self.project.join(relative))?)
    }
}

/// The sealed test that proves `method` of the package at `dir`, and its
/// direct-use eval.
fn write_readiness_test(
    dir: &Path,
    name: &str,
    method: &str,
    inputs: &[&str],
) -> Result<(), Box<dyn std::error::Error>> {
    let inputs = inputs
        .iter()
        .map(|input| format!("  \"{input}\": fixture\n"))
        .collect::<String>();
    fs::create_dir_all(dir.join("tests"))?;
    fs::write(
        dir.join("tests/export-operator-journeys.yaml"),
        format!(
            "name: export-operator-journeys\nmethod: {method}\ninputs:\n{inputs}expect:\n  status: sealed\n"
        ),
    )?;
    fs::create_dir_all(dir.join("evals"))?;
    fs::write(
        dir.join("evals/evals.json"),
        format!(
            "{{\n  \"skill_name\": \"{name}\",\n  \"evals\": [\n    {{\n      \"id\": 1,\n      \"prompt\": \"Run the advertised default operation from a cold selection.\",\n      \"expected_output\": \"Return the promised bounded result.\",\n      \"files\": []\n    }}\n  ]\n}}\n"
        ),
    )?;
    Ok(())
}

impl ExportFixture {
    /// A skill whose agent can make a governed call.
    fn write_calling_skill(&self, name: &str) -> Result<(), Box<dyn std::error::Error>> {
        self.write_skill(name, None)?;
        let manifest = self.project.join("skills").join(name).join("run.yaml");
        fs::write(
            &manifest,
            fs::read_to_string(&manifest)?.replacen(
                &format!("        agent: {name}\n"),
                &format!("        agent: {name}\n        calls:\n          tools: [data.digest]\n"),
                1,
            ),
        )?;
        Ok(())
    }

    fn export(
        &self,
        target: Target,
        refs: &[&str],
    ) -> Result<runx_cli::export::ExportReport, Box<dyn std::error::Error>> {
        Ok(run_export_command(
            &ExportPlan {
                target,
                refs: refs.iter().map(|name| (*name).to_owned()).collect(),
                project: false,
                json: false,
            },
            &self.project,
            &self.env,
        )?)
    }
}

impl Drop for ExportFixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).ok();
    }
}

fn path_string(path: &Path) -> Result<String, Box<dyn std::error::Error>> {
    path.to_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| "path is not UTF-8".into())
}
