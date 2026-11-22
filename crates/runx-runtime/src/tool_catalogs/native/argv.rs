//! Exact argv admission for the tools that run a process: the project root,
//! the executable, its arguments, the working directory inside the root, and
//! the explicit environment, each bounded. No shell expands any of it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::{NativeInvocation, invalid_input, resolve_root_for};
use crate::RuntimeError;

const MAX_COMMAND_ARGS: usize = 128;
const MAX_COMMAND_ARG_BYTES: usize = 8 * 1024;
const MAX_ENV: usize = runx_contracts::COMMAND_MAX_ENV;
const MAX_ENV_VALUE_BYTES: usize = 8 * 1024;

/// What a call asks to run.
pub(super) struct ArgvRequest<'a> {
    pub(super) workspace: &'a str,
    pub(super) command: &'a str,
    pub(super) args: &'a [String],
    pub(super) cwd: &'a str,
    pub(super) env: &'a BTreeMap<String, String>,
}

/// An argv a tool admitted.
pub(super) struct Argv {
    pub(super) workspace: PathBuf,
    pub(super) command: String,
    pub(super) args: Vec<String>,
    pub(super) cwd: PathBuf,
    /// `cwd` relative to `workspace`, `.` for the root itself.
    pub(super) cwd_relative: String,
    pub(super) explicit_env: BTreeMap<String, String>,
}

impl Argv {
    /// The executable and its arguments.
    pub(super) fn argv(&self) -> Vec<String> {
        std::iter::once(self.command.clone())
            .chain(self.args.iter().cloned())
            .collect()
    }
}

/// Admit `request` for `tool`, within the roots `invocation` may reach.
pub(super) fn admit<I: ?Sized>(
    tool: &str,
    invocation: &NativeInvocation<'_, I>,
    request: ArgvRequest<'_>,
) -> Result<Argv, RuntimeError> {
    let workspace = resolve_root_for(tool, request.workspace, invocation)?;
    if request.command.is_empty() {
        return Err(invalid_input(tool, "command must not be empty"));
    }
    let command = bounded_string(tool, request.command, "command", MAX_COMMAND_ARG_BYTES)?;
    let args = arguments(tool, request.args)?;
    let cwd = working_directory(tool, request.cwd, &workspace)?;
    let cwd_relative = relative_path(tool, &workspace, &cwd)?;
    let explicit_env = explicit_env(tool, request.env)?;
    Ok(Argv {
        workspace,
        command,
        args,
        cwd,
        cwd_relative,
        explicit_env,
    })
}

fn arguments(tool: &str, values: &[String]) -> Result<Vec<String>, RuntimeError> {
    if values.len() > MAX_COMMAND_ARGS {
        return Err(invalid_input(
            tool,
            format!("args must contain no more than {MAX_COMMAND_ARGS} entries"),
        ));
    }
    values
        .iter()
        .enumerate()
        .map(|(index, value)| {
            bounded_string(
                tool,
                value,
                &format!("args[{index}]"),
                MAX_COMMAND_ARG_BYTES,
            )
        })
        .collect()
}

fn explicit_env(
    tool: &str,
    values: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, RuntimeError> {
    if values.len() > MAX_ENV {
        return Err(invalid_input(
            tool,
            format!("env must contain no more than {MAX_ENV} entries"),
        ));
    }
    values
        .iter()
        .map(|(name, value)| {
            if !valid_env_name(name) {
                return Err(invalid_input(tool, format!("invalid env name {name:?}")));
            }
            Ok((
                name.clone(),
                bounded_string(tool, value, &format!("env.{name}"), MAX_ENV_VALUE_BYTES)?,
            ))
        })
        .collect()
}

pub(super) fn working_directory(
    tool: &str,
    requested: &str,
    root: &Path,
) -> Result<PathBuf, RuntimeError> {
    let requested_path = Path::new(requested);
    if requested_path.is_absolute() {
        return Err(invalid_input(
            tool,
            "cwd is a path from the workspace root, never absolute",
        ));
    }
    crate::services::admit_non_secret(requested_path)
        .map_err(|error| invalid_input(tool, error.to_string()))?;
    let candidate = std::fs::canonicalize(root.join(requested_path))
        .map_err(|source| RuntimeError::io("resolving command cwd", source))?;
    if candidate != root && !candidate.starts_with(root) {
        return Err(invalid_input(tool, "cwd leaves the workspace"));
    }
    crate::services::admit_non_secret(candidate.strip_prefix(root).unwrap_or(&candidate))
        .map_err(|error| invalid_input(tool, error.to_string()))?;
    if !candidate.is_dir() {
        return Err(invalid_input(tool, "cwd must resolve to a directory"));
    }
    Ok(candidate)
}

fn bounded_string(
    tool: &str,
    value: &str,
    field: &str,
    max_bytes: usize,
) -> Result<String, RuntimeError> {
    if value.len() > max_bytes {
        return Err(invalid_input(
            tool,
            format!("{field} exceeds {max_bytes} bytes"),
        ));
    }
    if value.contains('\0') {
        return Err(invalid_input(tool, format!("{field} contains NUL")));
    }
    Ok(value.to_owned())
}

pub(super) fn relative_path(tool: &str, root: &Path, path: &Path) -> Result<String, RuntimeError> {
    path.strip_prefix(root)
        .map(|value| {
            let value = value
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/");
            if value.is_empty() {
                ".".to_owned()
            } else {
                value
            }
        })
        .map_err(|_| invalid_input(tool, "cwd leaves the workspace"))
}

fn valid_env_name(value: &str) -> bool {
    runx_contracts::ProcessEnvName::new(value).is_some()
}

#[cfg(test)]
mod tests {
    use super::{ArgvRequest, admit};
    use std::collections::BTreeMap;

    #[test]
    fn admits_empty_values_without_relaxing_executable_or_argument_bounds()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = tempfile::tempdir()?;
        let env = BTreeMap::from([(
            crate::paths::RUNX_CWD_ENV.to_owned(),
            workspace.path().to_string_lossy().into_owned(),
        )]);
        let delivery = crate::credentials::CredentialDelivery::none();
        let effects = crate::RuntimeEffectRegistry::default();
        let invocation = super::NativeInvocation {
            inputs: &(),
            observed_at: "2026-01-01T00:00:00Z",
            env: &env,
            skill_directory: workspace.path(),
            credential_delivery: &delivery,
            local_artifacts: crate::tool_catalogs::native::fixture_local_artifacts(),
            effects: &effects,
            reach: runx_contracts::Reach::Inputs,
            input_paths: &crate::services::InputPaths::default(),
            call: None,
        };
        let args = vec![String::new(), "  exact  ".to_owned()];
        let explicit_env = BTreeMap::from([("CLEAR_VALUE".to_owned(), String::new())]);
        let request = || ArgvRequest {
            workspace: ".",
            command: "program",
            args: &args,
            cwd: ".",
            env: &explicit_env,
        };
        let admitted = admit("test", &invocation, request())?;
        assert_eq!(admitted.args, args);
        assert_eq!(admitted.explicit_env, explicit_env);
        assert!(
            admit(
                "test",
                &invocation,
                ArgvRequest {
                    command: "",
                    ..request()
                }
            )
            .is_err()
        );
        for invalid in ["contains\0nul".to_owned(), "x".repeat(8193)] {
            assert!(
                admit(
                    "test",
                    &invocation,
                    ArgvRequest {
                        args: &[invalid],
                        ..request()
                    }
                )
                .is_err()
            );
        }
        Ok(())
    }
}
