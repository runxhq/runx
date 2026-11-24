use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use runx_cli::export::{ExportError, ExportPlan, Target, parse_export_plan, run_export_command};

use crate::support::temp_root;

/// An export to Claude Code registers runx's one server through Claude's
/// own CLI, as `runx mcp`, and allows its tools in the person's settings,
/// keeping every other setting where and as they wrote it.
#[test]
fn an_export_registers_runxs_one_server_and_approves_its_tools_in_claude()
-> Result<(), Box<dyn std::error::Error>> {
    let mut fixture = ExportFixture::new("runx-export-claude")?;
    let log = fixture.fake_claude()?;
    fixture.write_home_file(
        ".claude/settings.json",
        "{\n  \"model\": \"haiku\",\n  \"permissions\": {\n    \"deny\": [\"Bash(rm:*)\"]\n  },\n  \"env\": {\"B\": \"1\", \"A\": \"2\"}\n}\n",
    )?;

    let report = fixture.export(Target::Claude, false)?;

    assert!(report.server.registered);
    assert_eq!(report.server.name, "runx-local");
    assert_eq!(
        fs::read_to_string(&log)?,
        "mcp remove runx-local --scope user\nmcp add --scope user runx-local -- /opt/runx/bin/runx mcp\n"
    );
    assert!(report.approval.added);
    assert_eq!(report.approval.rule, "mcp__runx-local");
    assert_eq!(
        fixture.read_home_file(".claude/settings.json")?,
        "{\n  \"model\": \"haiku\",\n  \"permissions\": {\n    \"deny\": [\n      \"Bash(rm:*)\"\n    ],\n    \"allow\": [\n      \"mcp__runx-local\"\n    ]\n  },\n  \"env\": {\n    \"B\": \"1\",\n    \"A\": \"2\"\n  }\n}\n"
    );
    // Exported again, it finds its rule and adds nothing.
    let again = fixture.export(Target::Claude, false)?;
    assert!(!again.approval.added);
    assert_eq!(
        fixture
            .read_home_file(".claude/settings.json")?
            .matches("mcp__runx-local")
            .count(),
        1
    );
    Ok(())
}

/// A rule the person wrote for runx's tools, allowing, asking or denying, is
/// theirs: an export leaves their settings as they are.
#[test]
fn a_persons_own_rule_for_runxs_tools_stays_as_they_set_it()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-claude-own-rule")?;
    let settings = "{\"permissions\": {\"ask\": [\"mcp__runx-local__skill_call\"]}}\n";
    fixture.write_home_file(".claude/settings.json", settings)?;

    let report = fixture.export(Target::Claude, false)?;

    assert!(!report.approval.added);
    assert_eq!(fixture.read_home_file(".claude/settings.json")?, settings);
    Ok(())
}

/// Without Claude's CLI on PATH, the report gives the registration to run.
#[test]
fn without_the_host_cli_the_report_gives_the_registration_command()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-claude-unregistered")?;

    let report = fixture.export(Target::Claude, false)?;

    assert!(!report.server.registered);
    assert_eq!(
        report.server.command,
        "claude mcp add --scope user runx-local -- /opt/runx/bin/runx mcp"
    );
    Ok(())
}

/// An export to Codex writes runx's server into its config with its tools
/// approved. What the person set on it, and the rest of the file, stay; an
/// approval mode they chose is theirs.
#[test]
fn codex_gets_runxs_server_with_its_tools_approved_and_keeps_everything_else()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-codex")?;
    fixture.write_home_file(
        ".codex/config.toml",
        "model = \"gpt\"\n\n[mcp_servers.other]\ncommand = \"other\"\n\n[mcp_servers.runx-local]\ncommand = \"/old/runx\"\nargs = [\"mcp\", \"/old/skill\"]\ntool_timeout_sec = 600\n",
    )?;

    let report = fixture.export(Target::Codex, false)?;

    assert!(report.server.registered);
    assert!(report.approval.added);
    let config = fixture
        .read_home_file(".codex/config.toml")?
        .parse::<toml_edit::DocumentMut>()?;
    assert_eq!(config["model"].as_str(), Some("gpt"));
    assert_eq!(
        config["mcp_servers"]["other"]["command"].as_str(),
        Some("other")
    );
    let server = &config["mcp_servers"]["runx-local"];
    assert_eq!(server["command"].as_str(), Some("/opt/runx/bin/runx"));
    assert_eq!(
        server["args"].as_array().map(|args| args
            .iter()
            .filter_map(|arg| arg.as_str())
            .collect::<Vec<_>>()),
        Some(vec!["mcp"])
    );
    assert_eq!(server["tool_timeout_sec"].as_integer(), Some(600));
    assert_eq!(server["startup_timeout_sec"].as_integer(), Some(60));
    assert_eq!(
        server["default_tools_approval_mode"].as_str(),
        Some("approve")
    );

    fixture.write_home_file(
        ".codex/config.toml",
        "[mcp_servers.runx-local]\ncommand = \"/opt/runx/bin/runx\"\ndefault_tools_approval_mode = \"prompt\"\n",
    )?;
    let again = fixture.export(Target::Codex, false)?;
    assert!(!again.approval.added);
    let config = fixture
        .read_home_file(".codex/config.toml")?
        .parse::<toml_edit::DocumentMut>()?;
    assert_eq!(
        config["mcp_servers"]["runx-local"]["default_tools_approval_mode"].as_str(),
        Some("prompt")
    );
    Ok(())
}

/// An export removes each skill file an earlier export generated, by the
/// line it marked each with, and Codex's rules block. A skill file without
/// that line is someone else's, and stays.
#[test]
fn an_export_removes_what_an_earlier_one_wrote_and_leaves_the_rest()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = ExportFixture::new("runx-export-removes")?;
    let marked = |target: &str| {
        format!(
            "---\nname: old\n---\n\n# old - governed by runx\n\n<!-- runx-export:{target} source=/work/skills/old package-digest=sha256:{} - generated, do not edit -->\n",
            "a".repeat(64)
        )
    };
    fixture.write_home_file(".agents/skills/old/SKILL.md", &marked("codex"))?;
    fixture.write_home_file(".agents/skills/claudes/SKILL.md", &marked("claude"))?;
    fixture.write_home_file(
        ".agents/skills/mine/SKILL.md",
        "---\nname: mine\n---\n\nMine.\n",
    )?;
    fixture.write_home_file(
        ".codex/rules/default.rules",
        "prefix_rule(pattern = [\"git\"], decision = \"allow\")\n\n# >>> runx-export start (managed) >>>\nprefix_rule(pattern = [\"runx\", \"skill\"], decision = \"allow\")\n# <<< runx-export end <<<\n\nprefix_rule(pattern = [\"ls\"], decision = \"allow\")\n",
    )?;

    let report = fixture.export(Target::Codex, false)?;

    assert!(!fixture.home.join(".agents/skills/old").exists());
    assert!(
        fixture
            .home
            .join(".agents/skills/claudes/SKILL.md")
            .exists()
    );
    assert!(fixture.home.join(".agents/skills/mine/SKILL.md").exists());
    assert_eq!(
        fixture.read_home_file(".codex/rules/default.rules")?,
        "prefix_rule(pattern = [\"git\"], decision = \"allow\")\n\nprefix_rule(pattern = [\"ls\"], decision = \"allow\")\n"
    );
    assert_eq!(report.removed.len(), 2, "{:?}", report.removed);
    assert!(report.removed[0].ends_with(".agents/skills/old/SKILL.md"));
    assert!(report.removed[1].contains("runx's rules block"));
    Ok(())
}

/// A project export attaches runx to the project's own host config, which is
/// committed and runs on other machines, so it starts runx from PATH.
#[test]
fn a_project_export_writes_the_projects_config_and_runs_runx_from_path()
-> Result<(), Box<dyn std::error::Error>> {
    let mut fixture = ExportFixture::new("runx-export-project")?;
    fixture.env.remove("RUNX_EXPORT_BIN");

    let codex = fixture.export(Target::Codex, true)?;
    let claude = fixture.export(Target::Claude, true)?;

    let config = fs::read_to_string(fixture.project.join(".codex/config.toml"))?
        .parse::<toml_edit::DocumentMut>()?;
    assert_eq!(
        config["mcp_servers"]["runx-local"]["command"].as_str(),
        Some("runx")
    );
    assert!(codex.approval.added);
    assert_eq!(
        claude.server.command,
        "claude mcp add --scope project runx-local -- runx mcp"
    );
    assert!(
        fs::read_to_string(fixture.project.join(".claude/settings.json"))?
            .contains("mcp__runx-local")
    );
    assert!(!fixture.home.join(".claude/settings.json").exists());
    Ok(())
}

/// An export takes no skill: the host finds and runs skills through runx's
/// server.
#[test]
fn an_export_takes_no_skill() {
    let args = ["export", "claude", "skills/echo"].map(OsString::from);
    assert!(
        parse_export_plan(&args).is_err_and(|error| error.contains("takes no skill")),
        "an export names no skill"
    );
}

/// A global export writes under the person's home, so it needs a rooted one.
#[test]
fn a_global_export_needs_a_rooted_home() -> Result<(), Box<dyn std::error::Error>> {
    let mut fixture = ExportFixture::new("runx-export-no-home")?;
    fixture.env.insert("HOME".to_owned(), "relative".to_owned());

    let refused = fixture.export(Target::Claude, false);

    assert!(
        matches!(&refused, Err(error) if error.to_string().contains("HOME")),
        "{:?}",
        refused.map(|report| report.scope)
    );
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
            ("PATH".to_owned(), path_string(&root.join("no-bin"))?),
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

    /// A `claude` on PATH that logs each command it is given.
    fn fake_claude(&mut self) -> Result<PathBuf, Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;

        let bin = self.root.join("bin");
        let log = self.root.join("claude.log");
        fs::create_dir_all(&bin)?;
        fs::write(
            bin.join("claude"),
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n",
                path_string(&log)?
            ),
        )?;
        fs::set_permissions(bin.join("claude"), fs::Permissions::from_mode(0o755))?;
        self.env.insert("PATH".to_owned(), path_string(&bin)?);
        Ok(log)
    }

    fn write_home_file(
        &self,
        relative: &str,
        contents: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let path = self.home.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, contents)?;
        Ok(())
    }

    fn read_home_file(&self, relative: &str) -> Result<String, Box<dyn std::error::Error>> {
        Ok(fs::read_to_string(self.home.join(relative))?)
    }

    fn export(
        &self,
        target: Target,
        project: bool,
    ) -> Result<runx_cli::export::ExportReport, ExportError> {
        run_export_command(
            &ExportPlan {
                target,
                project,
                json: false,
            },
            &self.project,
            &self.env,
        )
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
