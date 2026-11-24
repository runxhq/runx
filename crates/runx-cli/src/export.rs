//! `runx export <host>`: attach runx to a host (`plans/0.12/contracts/
//! surface.md` §7). It registers runx's one server, `runx mcp`, in the host's
//! own config, approves that server's tools there, which permits calling runx
//! and nothing runx then gates, and removes the skill files an earlier export
//! wrote. A host finds and runs skills through that server, so no skill is
//! written into it.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use runx_runtime::WorkspaceEnv;
use serde::Serialize;

mod managed;
mod parser;
mod report;
mod server;

pub use parser::parse_export_plan;
pub use server::{ExportedApproval, ExportedServer};

/// The local server a host works runx through. The hosted public server,
/// which only discovers skills, is `runx`.
const MCP_SERVER_NAME: &str = "runx-local";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExportPlan {
    pub target: Target,
    pub project: bool,
    pub json: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Target {
    Claude,
    Codex,
}

impl Target {
    fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ExportReport {
    pub target: String,
    pub scope: String,
    pub server: ExportedServer,
    pub approval: ExportedApproval,
    /// What an earlier export wrote that this one removed.
    pub removed: Vec<String>,
}

#[derive(Debug)]
pub enum ExportError {
    InvalidArgs(String),
    Io {
        context: String,
        source: std::io::Error,
    },
}

impl std::fmt::Display for ExportError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidArgs(message) => formatter.write_str(message),
            Self::Io { context, source } => write!(formatter, "{context}: {source}"),
        }
    }
}

impl std::error::Error for ExportError {}

pub fn run_native_export(plan: ExportPlan, workspace: &WorkspaceEnv) -> ExitCode {
    match run_export_command(&plan, workspace.cwd(), workspace.env()) {
        Ok(report) => report::write_report(&report, plan.json),
        Err(ExportError::InvalidArgs(message)) => {
            let _ignored = writeln!(std::io::stderr(), "runx: {message}");
            ExitCode::from(64)
        }
        Err(error) => {
            let _ignored = writeln!(std::io::stderr(), "runx: {error}");
            ExitCode::from(1)
        }
    }
}

/// Attach runx to the host `plan` names, for the person (user scope) or for
/// the project at `cwd`.
///
/// # Errors
///
/// Returns why a host's file couldn't be read or written.
pub fn run_export_command(
    plan: &ExportPlan,
    cwd: &Path,
    env: &BTreeMap<String, String>,
) -> Result<ExportReport, ExportError> {
    let runx_bin = exported_runx_binary(env, plan.project)?;
    let export = server::ServerExport {
        target: plan.target,
        project: plan.project,
        cwd,
        env,
        runx_bin: &runx_bin,
    };
    let (server, approval) = server::attach(&export)?;
    let mut removed =
        managed::remove_exported_skills(plan.target, &target_skill_dir(plan, cwd, env)?)?;
    if plan.target == Target::Codex && !plan.project {
        removed.extend(managed::remove_codex_rules(&codex_rules_file(env)?)?);
    }
    Ok(ExportReport {
        target: plan.target.as_str().to_owned(),
        scope: if plan.project { "project" } else { "global" }.to_owned(),
        server,
        approval,
        removed,
    })
}

/// The runx a host starts: this machine's binary for a user export, and runx
/// on PATH for a project export, which is committed and runs on other
/// machines.
fn exported_runx_binary(
    env: &BTreeMap<String, String>,
    project: bool,
) -> Result<PathBuf, ExportError> {
    if let Some(value) = env
        .get("RUNX_EXPORT_BIN")
        .filter(|value| !value.trim().is_empty())
    {
        return Ok(PathBuf::from(value));
    }
    if project {
        return Ok(PathBuf::from("runx"));
    }
    std::env::current_exe().map_err(|source| ExportError::Io {
        context: "resolving the runx binary a host starts".to_owned(),
        source,
    })
}

/// Where an earlier export wrote its skill files.
fn target_skill_dir(
    plan: &ExportPlan,
    cwd: &Path,
    env: &BTreeMap<String, String>,
) -> Result<PathBuf, ExportError> {
    let base = if plan.project {
        cwd.to_path_buf()
    } else {
        home_dir(env)?
    };
    Ok(match plan.target {
        Target::Claude => base.join(".claude").join("skills"),
        Target::Codex => base.join(".agents").join("skills"),
    })
}

fn codex_rules_file(env: &BTreeMap<String, String>) -> Result<PathBuf, ExportError> {
    Ok(home_dir(env)?
        .join(".codex")
        .join("rules")
        .join("default.rules"))
}

/// The home a global export writes under. Without a rooted one there is no
/// global place to write: what it wrote would land wherever runx runs.
fn home_dir(env: &BTreeMap<String, String>) -> Result<PathBuf, ExportError> {
    runx_runtime::rooted_user_home(env).ok_or_else(|| {
        ExportError::InvalidArgs(
            "a global export writes under the user's home, and HOME (or USERPROFILE) is unset, empty or relative; set it, or export with --project".to_owned(),
        )
    })
}

fn display_path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn io(context: String) -> impl FnOnce(std::io::Error) -> ExportError {
    move |source| ExportError::Io { context, source }
}
