//! Native bounded CLI documentation capture.

use std::path::Path;
use std::time::Duration;

use runx_contracts::schema::{BoundedVec, NonEmptyString};
use runx_contracts::{CLI_HELP_MAX_ARGS, CliHelp, CliHelpFlag, JsonObject, JsonValue};

use super::{NativeInvocation, invalid_input, resolve_root_for};
use crate::{CapabilityOutput, RuntimeError};

mod capability;

use crate::process::{ProcessOutcome, ProcessSpec, run_process};
use crate::process_invocation::process_base_environment;
pub(super) use capability::CAPABILITIES;
use capability::CaptureHelpInput;

const TOOL: &str = "cli.capture_help";
const OUTPUT_LIMIT_BYTES: usize = 256 * 1024;
const TIMEOUT: Duration = Duration::from_secs(15);
const MAX_CLI_RUN_ARG_BYTES: usize = 4 * 1024;

impl CapabilityOutput for CliHelp {}

struct HelpCommand {
    command: NonEmptyString,
    args: BoundedVec<NonEmptyString, 0, CLI_HELP_MAX_ARGS>,
    help_flag: CliHelpFlag,
    cwd: std::path::PathBuf,
    cwd_relative: String,
}

impl HelpCommand {
    fn argv(&self) -> impl Iterator<Item = String> + '_ {
        self.args
            .iter()
            .map(|arg| arg.as_str().to_owned())
            .chain([self.help_flag.as_str().to_owned()])
    }
}

fn prepare(
    invocation: &NativeInvocation<'_, CaptureHelpInput>,
) -> Result<HelpCommand, RuntimeError> {
    let root = resolve_root_for(TOOL, ".", invocation)?;
    let inputs = invocation.inputs;
    let cwd = super::argv::working_directory(TOOL, &inputs.cwd, &root)?;
    let cwd_relative = super::argv::relative_path(TOOL, &root, &cwd)?;
    Ok(HelpCommand {
        command: bounded_text(&inputs.command, "command")?,
        args: arguments(&inputs.args)?,
        help_flag: inputs.help_flag,
        cwd,
        cwd_relative,
    })
}

/// Help capture runs the given executable, so the normal command approval
/// floor must see the exact argv, including the help flag.
fn capture_effect(
    invocation: &NativeInvocation<'_, CaptureHelpInput>,
) -> Result<Option<crate::capability::LocalEffect>, RuntimeError> {
    let command = prepare(invocation)?;
    let argv = std::iter::once(command.command.as_str().to_owned())
        .chain(command.argv())
        .collect::<Vec<_>>();
    Ok(Some(crate::capability::LocalEffect {
        payload: JsonValue::Object(JsonObject::from([
            ("kind".to_owned(), JsonValue::String("command".to_owned())),
            (
                "argv".to_owned(),
                JsonValue::Array(argv.iter().cloned().map(JsonValue::String).collect()),
            ),
            ("cwd".to_owned(), JsonValue::String(command.cwd_relative)),
            (
                "timeout_ms".to_owned(),
                JsonValue::Number(runx_contracts::JsonNumber::U64(TIMEOUT.as_secs() * 1_000)),
            ),
        ])),
        paths: Vec::new(),
        argv: Some(argv),
    }))
}

fn capture_help(
    invocation: &NativeInvocation<'_, CaptureHelpInput>,
) -> Result<CliHelp, RuntimeError> {
    let command = prepare(invocation)?;
    invocation
        .credential_delivery
        .reject_process_env_boundary("native CLI help capture")
        .map_err(|error| invalid_input(TOOL, error.to_string()))?;
    let outcome = run_help(
        invocation,
        &command.cwd,
        &command.command,
        command.argv().collect(),
    )?;
    Ok(help_output(
        invocation,
        command.command,
        command.args,
        command.help_flag,
        command.cwd,
        outcome,
    ))
}

fn run_help(
    invocation: &NativeInvocation<'_, CaptureHelpInput>,
    cwd: &Path,
    command: &NonEmptyString,
    argv: Vec<String>,
) -> Result<ProcessOutcome, RuntimeError> {
    let outcome = run_process(
        ProcessSpec::new(
            "native CLI help capture",
            command.as_str().to_owned(),
            OUTPUT_LIMIT_BYTES,
        )
        .args(argv)
        .cwd(cwd)
        .env(process_base_environment(invocation.env)?)
        .timeout(Some(TIMEOUT)),
    )
    .map_err(|error| invalid_input(TOOL, error.to_string()))?;
    if outcome.timed_out || outcome.stdout.truncated || outcome.stderr.truncated {
        return Err(invalid_input(
            TOOL,
            "CLI help capture exceeded runtime bounds",
        ));
    }
    Ok(outcome)
}

fn help_output(
    invocation: &NativeInvocation<'_, CaptureHelpInput>,
    command: NonEmptyString,
    args: BoundedVec<NonEmptyString, 0, CLI_HELP_MAX_ARGS>,
    help_flag: CliHelpFlag,
    cwd: std::path::PathBuf,
    outcome: ProcessOutcome,
) -> CliHelp {
    let stdout = invocation
        .credential_delivery
        .redact_bytes_to_string(outcome.stdout.bytes, OUTPUT_LIMIT_BYTES);
    let stderr = invocation
        .credential_delivery
        .redact_bytes_to_string(outcome.stderr.bytes, OUTPUT_LIMIT_BYTES);
    CliHelp {
        command,
        args,
        help_flag,
        cwd: cwd.to_string_lossy().into_owned().into(),
        stdout,
        stderr,
        exit_code: outcome.status.code().map(i64::from),
    }
}

fn arguments(
    values: &[String],
) -> Result<BoundedVec<NonEmptyString, 0, CLI_HELP_MAX_ARGS>, RuntimeError> {
    let args = values
        .iter()
        .enumerate()
        .map(|(index, value)| {
            if value.starts_with('-') {
                return Err(invalid_input(
                    TOOL,
                    format!("args[{index}] must be a subcommand or positional name, not a flag"),
                ));
            }
            bounded_text(value, &format!("args[{index}]"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    BoundedVec::new(args).ok_or_else(|| {
        invalid_input(
            TOOL,
            format!("args must contain no more than {CLI_HELP_MAX_ARGS} entries"),
        )
    })
}

fn bounded_text(value: &str, field: &str) -> Result<NonEmptyString, RuntimeError> {
    if value.len() > MAX_CLI_RUN_ARG_BYTES || value.contains('\0') {
        return Err(bounded_text_error(field));
    }
    NonEmptyString::new(value).ok_or_else(|| bounded_text_error(field))
}

fn bounded_text_error(field: &str) -> RuntimeError {
    invalid_input(
        TOOL,
        format!("{field} must contain 1-{MAX_CLI_RUN_ARG_BYTES} non-NUL bytes"),
    )
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use std::collections::BTreeMap;

    use runx_contracts::{JsonObject, JsonValue};

    use super::{CaptureHelpInput, capture_help};
    use crate::RuntimeEffectRegistry;
    use crate::credentials::CredentialDelivery;
    use crate::paths::RUNX_CWD_ENV;
    use crate::tool_catalogs::native::{NativeInvocation, fixture_input};

    #[test]
    fn captures_help_without_a_package_wrapper() -> Result<(), Box<dyn std::error::Error>> {
        let workspace = tempfile::tempdir()?;
        let env = BTreeMap::from([(
            RUNX_CWD_ENV.to_owned(),
            workspace.path().to_string_lossy().into_owned(),
        )]);
        let inputs = fixture_input::<CaptureHelpInput>(JsonObject::from([(
            "command".to_owned(),
            JsonValue::String("git".to_owned()),
        )]))?;
        let delivery = CredentialDelivery::none();
        let effects = RuntimeEffectRegistry::default();
        let output = capture_help(&NativeInvocation {
            inputs: &inputs,
            observed_at: "2026-01-01T00:00:00Z",
            env: &env,
            skill_directory: workspace.path(),
            credential_delivery: &delivery,
            local_artifacts: crate::tool_catalogs::native::fixture_local_artifacts(),
            effects: &effects,
            reach: runx_contracts::Reach::Inputs,
            input_paths: &crate::services::InputPaths::default(),
            call: None,
        })?;
        assert_eq!(output.exit_code, Some(0));
        assert!(output.stdout.contains("usage:"));
        Ok(())
    }

    #[test]
    fn rejects_flags_before_the_help_flag() -> Result<(), Box<dyn std::error::Error>> {
        let workspace = tempfile::tempdir()?;
        let env = BTreeMap::from([(
            RUNX_CWD_ENV.to_owned(),
            workspace.path().to_string_lossy().into_owned(),
        )]);
        let inputs = fixture_input::<CaptureHelpInput>(JsonObject::from([
            ("command".to_owned(), JsonValue::String("git".to_owned())),
            (
                "args".to_owned(),
                JsonValue::Array(vec![JsonValue::String("--exec-path".to_owned())]),
            ),
        ]))?;
        let delivery = CredentialDelivery::none();
        let effects = RuntimeEffectRegistry::default();
        let error = capture_help(&NativeInvocation {
            inputs: &inputs,
            observed_at: "2026-01-01T00:00:00Z",
            env: &env,
            skill_directory: workspace.path(),
            credential_delivery: &delivery,
            local_artifacts: crate::tool_catalogs::native::fixture_local_artifacts(),
            effects: &effects,
            reach: runx_contracts::Reach::Inputs,
            input_paths: &crate::services::InputPaths::default(),
            call: None,
        })
        .expect_err("flags before the help flag must be rejected");
        assert!(error.to_string().contains("not a flag"));
        Ok(())
    }
}
