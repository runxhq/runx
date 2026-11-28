//! `runx workspace`: the ids the runx home minted for the workspaces a person
//! runs runx in, keyed by canonical path (memory.md). A step reads its run's
//! as `$run.workspace_id`. runx can't tell a move from a copy, so a moved
//! workspace is minted a new id, and `rebind` gives it back the one it had.
//! `forget` removes a workspace whose folder is gone, with what was kept
//! under its id: the person runs it, so it asks nothing, and a run can't.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use runx_runtime::WorkspaceEnv;
use runx_runtime::workspace_ids::{self, Forgotten, Rebound, WorkspaceIdEntry};
use serde::Serialize;

use crate::cli_args::{os_arg, split_flag};

const USAGE: &str = "runx workspace list | rebind <old path> | forget <old path>";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspacePlan {
    pub action: WorkspaceAction,
    pub json: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkspaceAction {
    List,
    /// Give the workspace runx runs in the id the workspace at `old` had.
    Rebind {
        old: PathBuf,
    },
    /// Forget the workspace that was at `old`, whose folder is gone.
    Forget {
        old: PathBuf,
    },
}

pub fn parse_workspace_plan(args: &[OsString]) -> Result<WorkspacePlan, String> {
    let subcommand = args
        .get(1)
        .and_then(|value| value.to_str())
        .ok_or_else(|| format!("usage: {USAGE}"))?;
    let mut positionals = Vec::new();
    let mut json = false;
    for index in 2..args.len() {
        let token = os_arg(args, index, "workspace")?;
        let (flag, inline) = split_flag(token);
        match flag {
            "--json" | "-j" if inline.is_none() => json = true,
            _ if token.starts_with('-') => {
                return Err(format!("unknown workspace argument {token}"));
            }
            _ => positionals.push(token.to_owned()),
        }
    }
    let action = match (subcommand, positionals.as_slice()) {
        ("list", []) => WorkspaceAction::List,
        ("rebind", [old]) => WorkspaceAction::Rebind {
            old: PathBuf::from(old),
        },
        ("forget", [old]) => WorkspaceAction::Forget {
            old: PathBuf::from(old),
        },
        _ => return Err(format!("usage: {USAGE}")),
    };
    Ok(WorkspacePlan { action, json })
}

pub fn run_native_workspace(plan: WorkspacePlan, workspace: &WorkspaceEnv) -> ExitCode {
    match execute(&plan, workspace) {
        Ok(output) => crate::cli_io::write_stdout_code(&output, 0),
        Err(error) if plan.json => crate::cli_io::write_stdout_code(
            &crate::cli_error::json_failure_output(&error, "workspace_failed"),
            1,
        ),
        Err(error) => crate::cli_io::write_stderr_code(&format!("runx workspace: {error}\n"), 1),
    }
}

fn execute(plan: &WorkspacePlan, workspace: &WorkspaceEnv) -> Result<String, String> {
    let paths = workspace.paths();
    match &plan.action {
        WorkspaceAction::List => {
            let listed = workspace_ids::list(paths).map_err(|error| error.to_string())?;
            if plan.json {
                return render_json(&Output::List {
                    workspaces: &listed,
                });
            }
            if listed.is_empty() {
                return Ok(
                    "no workspace ids yet; runx mints one the first time a step reads $run.workspace_id\n"
                        .to_owned(),
                );
            }
            Ok(listed
                .iter()
                .map(|entry| format!("{}  {}\n", entry.id, entry.path))
                .collect())
        }
        WorkspaceAction::Rebind { old } => {
            let rebound = workspace_ids::rebind(paths, old).map_err(|error| error.to_string())?;
            if plan.json {
                return render_json(&Output::Rebind {
                    rebound: &RebindOutput::from(&rebound),
                });
            }
            Ok(match &rebound.replaced {
                Some(replaced) => format!(
                    "{} is {} again; the id minted for it here, {replaced}, is gone, and what was kept under it stays under it\n",
                    rebound.path, rebound.id
                ),
                None => format!("{} is {} again\n", rebound.path, rebound.id),
            })
        }
        WorkspaceAction::Forget { old } => {
            let forgotten = workspace_ids::forget(paths, workspace.env(), old)
                .map_err(|error| error.to_string())?;
            if plan.json {
                return render_json(&Output::Forget {
                    forgotten: &ForgetOutput::from(&forgotten),
                });
            }
            Ok(render_forgotten(&forgotten))
        }
    }
}

/// A forget as a person reads it: the workspace, and each thing of it that's
/// gone.
fn render_forgotten(forgotten: &Forgotten) -> String {
    let mut text = format!(
        "{} ({}) is forgotten: runx no longer offers it as a move\n",
        forgotten.path, forgotten.id
    );
    if forgotten.streams.is_empty() {
        text.push_str("  no memory was kept under it\n");
    }
    for stream in &forgotten.streams {
        text.push_str(&format!("  removed {stream}\n"));
    }
    for authority in &forgotten.authorities {
        text.push_str(&if authority.removed {
            format!(
                "  removed the saved authority {}, which was for it alone\n",
                authority.name
            )
        } else {
            format!(
                "  the saved authority {} is no longer for it\n",
                authority.name
            )
        });
    }
    text
}

#[derive(Serialize)]
#[serde(untagged)]
enum Output<'a> {
    List {
        workspaces: &'a [WorkspaceIdEntry],
    },
    Rebind {
        #[serde(flatten)]
        rebound: &'a RebindOutput,
    },
    Forget {
        #[serde(flatten)]
        forgotten: &'a ForgetOutput,
    },
}

/// A forget as JSON: the workspace and its id, the streams removed, and each
/// saved authority it was taken out of, `removed` when it was for it alone.
#[derive(Serialize)]
struct ForgetOutput {
    path: String,
    id: String,
    streams: Vec<String>,
    authorities: Vec<ForgottenAuthority>,
}

#[derive(Serialize)]
struct ForgottenAuthority {
    name: String,
    removed: bool,
}

impl From<&Forgotten> for ForgetOutput {
    fn from(forgotten: &Forgotten) -> Self {
        Self {
            path: forgotten.path.clone(),
            id: forgotten.id.clone(),
            streams: forgotten.streams.clone(),
            authorities: forgotten
                .authorities
                .iter()
                .map(|authority| ForgottenAuthority {
                    name: authority.name.clone(),
                    removed: authority.removed,
                })
                .collect(),
        }
    }
}

/// A rebind as JSON: the workspace, the id it has again, and the id it
/// replaced, if one was minted for it where it is now.
#[derive(Serialize)]
struct RebindOutput {
    path: String,
    id: String,
    replaced: Option<String>,
}

impl From<&Rebound> for RebindOutput {
    fn from(rebound: &Rebound) -> Self {
        Self {
            path: rebound.path.clone(),
            id: rebound.id.clone(),
            replaced: rebound.replaced.clone(),
        }
    }
}

fn render_json(output: &Output<'_>) -> Result<String, String> {
    #[derive(Serialize)]
    struct Envelope<'a> {
        status: &'static str,
        #[serde(flatten)]
        output: &'a Output<'a>,
    }
    serde_json::to_string_pretty(&Envelope {
        status: "success",
        output,
    })
    .map(|value| format!("{value}\n"))
    .map_err(|error| error.to_string())
}

/// The id runx knows `workspace` by, minted the first time it's needed: a
/// view names each workspace by it.
///
/// # Errors
///
/// Returns why the home's ids can't be read or written, or that there's no
/// workspace to name.
/// Run `read` at one moment of `workspace`'s store, as a command reads it:
/// no one asks what it depended on.
///
/// # Errors
///
/// Returns why the store couldn't be opened or read, or what `read` returned.
pub(crate) fn read_now<T, E>(
    workspace: &WorkspaceEnv,
    read: impl FnOnce(&runx_runtime::Read<'_>) -> Result<T, E>,
) -> Result<T, String>
where
    E: From<runx_runtime::KernelStoreError> + std::fmt::Display,
{
    let store = runx_runtime::KernelStore::for_project(workspace.paths())
        .map_err(|error| error.to_string())?;
    store.read(read).map_err(|error| error.to_string())
}

pub(crate) fn id(workspace: &WorkspaceEnv) -> Result<String, String> {
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    workspace_ids::workspace_id(workspace.paths(), &now)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("{} is no runx workspace", workspace.cwd().display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(args: &[&str]) -> Result<WorkspacePlan, String> {
        parse_workspace_plan(&args.iter().map(OsString::from).collect::<Vec<_>>())
    }

    #[test]
    fn each_command_parses_and_anything_else_is_refused() -> Result<(), String> {
        assert_eq!(plan(&["workspace", "list"])?.action, WorkspaceAction::List);
        assert!(plan(&["workspace", "list", "--json"])?.json);
        assert_eq!(
            plan(&["workspace", "rebind", "../old"])?.action,
            WorkspaceAction::Rebind {
                old: PathBuf::from("../old")
            }
        );
        assert_eq!(
            plan(&["workspace", "forget", "../old"])?.action,
            WorkspaceAction::Forget {
                old: PathBuf::from("../old")
            }
        );
        for refused in [
            &["workspace"][..],
            &["workspace", "rebind"],
            &["workspace", "list", "extra"],
            &["workspace", "rebind", "a", "b"],
            &["workspace", "forget"],
            &["workspace", "forget", "a", "--yes"],
            &["workspace", "list", "--force"],
        ] {
            assert!(plan(refused).is_err(), "{refused:?}");
        }
        Ok(())
    }
}
