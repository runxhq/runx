//! Native exact-command execution for project-owned operator profiles.
//!
//! Skills retain their domain-specific profile and result semantics. runx owns
//! argv execution, workspace anchoring, environment admission, process-tree
//! supervision, output bounds, credential redaction, and evidence digests.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use runx_contracts::schema::{BoundedU64, BoundedVec};
use runx_contracts::{
    COMMAND_MIN_TIMEOUT_MS, CommandOutputMode, CommandPlan, CommandPlanSchema, Digest, JsonNumber,
    JsonObject, JsonValue, ProcessEnvName,
};

use super::{NativeInvocation, invalid_input, non_empty};
use crate::RuntimeError;
use crate::process::detached::{Followed, Processes, Start};
use crate::process::{ProcessSpec, run_process};
use crate::process_invocation::{
    NativeCommandInvocationRequest, prepare_native_command_invocation,
};

mod capability;
mod input;
mod result;

pub(super) use capability::CAPABILITIES;
use capability::CommandInput;
use capability::{CommandExecutionOutput, CommandPlanOutput};

use input::prepare;
use result::{observe_command, render_execution};

const TOOL: &str = "command.execute";
const MIN_TIMEOUT_MS: u64 = COMMAND_MIN_TIMEOUT_MS;

struct PreparedCommand {
    command: String,
    args: Vec<String>,
    workspace: PathBuf,
    cwd: PathBuf,
    cwd_relative: String,
    explicit_env: BTreeMap<String, String>,
    /// The wall-clock time it may run, only when it asked for a bound.
    timeout_ms: Option<u64>,
    output_mode: CommandOutputMode,
    command_digest: String,
}

fn plan(
    invocation: &NativeInvocation<'_, CommandInput>,
) -> Result<CommandPlanOutput, RuntimeError> {
    let command = prepare(invocation)?;
    let env_names = command
        .explicit_env
        .keys()
        .map(|name| {
            ProcessEnvName::new(name.as_str())
                .ok_or_else(|| invalid_input(TOOL, format!("invalid env name {name:?}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(CommandPlanOutput {
        command_plan: CommandPlan {
            schema: CommandPlanSchema::V1,
            command_digest: Digest::new(command.command_digest)
                .ok_or_else(|| invalid_input(TOOL, "the command digest is not sha256"))?,
            cwd: non_empty(TOOL, "cwd", command.cwd_relative)?,
            timeout_ms: command
                .timeout_ms
                .map(|timeout_ms| {
                    BoundedU64::new(timeout_ms)
                        .ok_or_else(|| invalid_input(TOOL, "timeout_ms is out of bounds"))
                })
                .transpose()?,
            output_mode: command.output_mode,
            env_names: BoundedVec::new(env_names)
                .ok_or_else(|| invalid_input(TOOL, "env exceeds its bound"))?,
        },
    })
}

/// What `command.execute` would run: its plan's identity, and the exact argv
/// the person approving it reads.
fn execute_effect(
    invocation: &NativeInvocation<'_, CommandInput>,
) -> Result<Option<crate::capability::LocalEffect>, RuntimeError> {
    let command = prepare(invocation)?;
    let argv = std::iter::once(command.command.clone())
        .chain(command.args.iter().cloned())
        .collect::<Vec<_>>();
    let payload = JsonObject::from([
        ("kind".to_owned(), JsonValue::String("command".to_owned())),
        (
            "argv".to_owned(),
            JsonValue::Array(argv.iter().cloned().map(JsonValue::String).collect()),
        ),
        ("cwd".to_owned(), JsonValue::String(command.cwd_relative)),
        (
            "command_digest".to_owned(),
            JsonValue::String(command.command_digest),
        ),
        (
            "timeout_ms".to_owned(),
            command.timeout_ms.map_or(JsonValue::Null, |timeout_ms| {
                JsonValue::Number(JsonNumber::U64(timeout_ms))
            }),
        ),
        (
            "env_names".to_owned(),
            JsonValue::Array(
                command
                    .explicit_env
                    .keys()
                    .cloned()
                    .map(JsonValue::String)
                    .collect(),
            ),
        ),
    ]);
    Ok(Some(crate::capability::LocalEffect {
        payload: JsonValue::Object(payload),
        paths: Vec::new(),
        argv: Some(argv),
    }))
}

fn execute(
    invocation: &NativeInvocation<'_, CommandInput>,
) -> Result<CommandExecutionOutput, RuntimeError> {
    let command = prepare(invocation)?;
    invocation
        .credential_delivery
        .reject_process_env_boundary("native command.execute")
        .map_err(|error| invalid_input(TOOL, error.to_string()))?;
    let process = prepare_native_command_invocation(NativeCommandInvocationRequest {
        command: command.command.clone(),
        args: command.args.clone(),
        cwd: &command.cwd,
        workspace_root: &command.workspace,
        explicit_env: &command.explicit_env,
        base_env: invocation.env,
    })?;
    let process = process.into_execution_plan();
    let keeps = crate::settings::Size::ProcessOutput
        .bytes(invocation.env)
        .map_err(|error| invalid_input(TOOL, error.to_string()))?;
    let followed = follow(invocation, &command, &process)?;
    let ran = run_process(
        ProcessSpec::new("native command", process.command, keeps)
            .args(process.args)
            .cwd(process.cwd)
            .env(process.env)
            .timeout(command.timeout_ms.map(Duration::from_millis))
            .cleanup_paths(process.cleanup_paths)
            .follower(
                followed
                    .clone()
                    .map(|followed| followed as Arc<dyn crate::process::Follower>),
            ),
    );
    if let Some(followed) = &followed {
        followed
            .settle(ran.as_ref().map_err(ToString::to_string))
            .map_err(|error| invalid_input(TOOL, error.to_string()))?;
    }
    let outcome = ran.map_err(|error| invalid_input(TOOL, error.to_string()))?;
    let observation = observe_command(
        command.output_mode,
        outcome,
        invocation.credential_delivery,
        keeps,
    );
    render_execution(command, observation)
}

/// A run's command is followed as a process of its call, so its output is
/// read by cursor while it runs and a stop sent to that process stops it.
fn follow(
    invocation: &NativeInvocation<'_, CommandInput>,
    command: &PreparedCommand,
    process: &crate::process_invocation::ProcessExecutionPlan,
) -> Result<Option<Arc<Followed>>, RuntimeError> {
    let Some(call) = invocation.call else {
        return Ok(None);
    };
    Processes::of(&crate::paths::RunxPaths::resolve(
        invocation.env,
        invocation.skill_directory,
    ))
    .and_then(|processes| {
        processes.follow(Start {
            call,
            command: process.command.clone(),
            args: process.args.clone(),
            cwd: process.cwd.clone(),
            env: BTreeMap::new(),
            tty: None,
            max_seconds: command
                .timeout_ms
                .map(|timeout_ms| timeout_ms.div_ceil(1_000)),
        })
    })
    .map(|followed| followed.map(Arc::new))
    .map_err(|error| invalid_input(TOOL, error.to_string()))
}

fn exit_code(value: Option<i32>) -> JsonValue {
    value.map_or(JsonValue::Null, |value| {
        JsonValue::Number(JsonNumber::I64(i64::from(value)))
    })
}

fn error(code: &str, message: &str) -> JsonValue {
    JsonValue::Object(JsonObject::from([
        ("code".to_owned(), JsonValue::String(code.to_owned())),
        ("message".to_owned(), JsonValue::String(message.to_owned())),
    ]))
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use std::collections::BTreeMap;

    #[cfg(unix)]
    use runx_contracts::JsonNumber;
    use runx_contracts::{JsonObject, JsonValue};

    use super::{CommandInput, execute, plan};
    use crate::RuntimeEffectRegistry;
    use crate::credentials::CredentialDelivery;
    use crate::paths::RUNX_CWD_ENV;
    use crate::tools::native::{NativeInvocation, fixture_input};

    #[cfg(unix)]
    #[test]
    fn executes_exact_argv_and_parses_one_json_object() -> Result<(), Box<dyn std::error::Error>> {
        let workspace = tempfile::tempdir()?;
        let env = BTreeMap::from([(
            RUNX_CWD_ENV.to_owned(),
            workspace.path().to_string_lossy().into_owned(),
        )]);
        let inputs = fixture_input::<CommandInput>(JsonObject::from([
            (
                "command".to_owned(),
                JsonValue::String("/usr/bin/printf".to_owned()),
            ),
            (
                "args".to_owned(),
                JsonValue::Array(vec![
                    JsonValue::String(
                        "{\"status\":\"ready\",\"empty\":\"%s\",\"spaced\":\"%s\"}".to_owned(),
                    ),
                    JsonValue::String(String::new()),
                    JsonValue::String("  exact  ".to_owned()),
                ]),
            ),
            (
                "output_mode".to_owned(),
                JsonValue::String("json".to_owned()),
            ),
        ]))?;
        let delivery = CredentialDelivery::none();
        let effects = RuntimeEffectRegistry::default();
        let output = json_output(execute(&NativeInvocation {
            inputs: &inputs,
            observed_at: "2026-01-01T00:00:00Z",
            env: &env,
            skill_directory: workspace.path(),
            credential_delivery: &delivery,
            local_artifacts: crate::tools::native::fixture_local_artifacts(),
            effects: &effects,
            reach: runx_contracts::Reach::Inputs,
            input_paths: &crate::services::InputPaths::default(),
            call: None,
        })?)?;
        let execution = output
            .as_object()
            .and_then(|value| value.get("command_execution"))
            .and_then(JsonValue::as_object)
            .ok_or("missing output")?;
        assert_eq!(
            execution.get("decision"),
            Some(&JsonValue::String("completed".to_owned()))
        );
        assert_eq!(
            execution
                .get("json")
                .and_then(JsonValue::as_object)
                .and_then(|value| value.get("status")),
            Some(&JsonValue::String("ready".to_owned()))
        );
        assert_eq!(
            execution.get("exit_code"),
            Some(&JsonValue::Number(JsonNumber::I64(0)))
        );
        let observed = execution
            .get("json")
            .and_then(JsonValue::as_object)
            .ok_or("missing JSON")?;
        assert_eq!(
            observed.get("empty"),
            Some(&JsonValue::String(String::new()))
        );
        assert_eq!(
            observed.get("spaced"),
            Some(&JsonValue::String("  exact  ".to_owned()))
        );
        Ok(())
    }

    #[test]
    fn preserves_syntactically_valid_environment_names_without_guessing_authority()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = tempfile::tempdir()?;
        let env = BTreeMap::from([(
            RUNX_CWD_ENV.to_owned(),
            workspace.path().to_string_lossy().into_owned(),
        )]);
        let inputs = fixture_input::<CommandInput>(JsonObject::from([
            ("command".to_owned(), JsonValue::String("true".to_owned())),
            (
                "env".to_owned(),
                JsonValue::Object(JsonObject::from([(
                    "AUTHOR_NAME".to_owned(),
                    JsonValue::String("Ada".to_owned()),
                )])),
            ),
        ]))?;
        let delivery = CredentialDelivery::none();
        let effects = RuntimeEffectRegistry::default();
        let output = json_output(plan(&NativeInvocation {
            inputs: &inputs,
            observed_at: "2026-01-01T00:00:00Z",
            env: &env,
            skill_directory: workspace.path(),
            credential_delivery: &delivery,
            local_artifacts: crate::tools::native::fixture_local_artifacts(),
            effects: &effects,
            reach: runx_contracts::Reach::Inputs,
            input_paths: &crate::services::InputPaths::default(),
            call: None,
        })?)?;
        let env_names = output
            .as_object()
            .and_then(|value| value.get("command_plan"))
            .and_then(JsonValue::as_object)
            .and_then(|value| value.get("env_names"))
            .and_then(JsonValue::as_array)
            .ok_or("missing env names")?;
        assert_eq!(env_names, &[JsonValue::String("AUTHOR_NAME".to_owned())]);
        Ok(())
    }

    #[test]
    fn a_command_runs_without_a_bound_unless_it_asks_for_one()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = tempfile::tempdir()?;
        let env = BTreeMap::from([(
            RUNX_CWD_ENV.to_owned(),
            workspace.path().to_string_lossy().into_owned(),
        )]);
        let delivery = CredentialDelivery::none();
        let effects = RuntimeEffectRegistry::default();
        let mut inputs = fixture_input::<CommandInput>(JsonObject::from([(
            "command".to_owned(),
            JsonValue::String("true".to_owned()),
        )]))?;
        let planned = |inputs: &CommandInput| {
            plan(&NativeInvocation {
                inputs,
                observed_at: "2026-01-01T00:00:00Z",
                env: &env,
                skill_directory: workspace.path(),
                credential_delivery: &delivery,
                local_artifacts: crate::tools::native::fixture_local_artifacts(),
                effects: &effects,
                reach: runx_contracts::Reach::Inputs,
                input_paths: &crate::services::InputPaths::default(),
                call: None,
            })
        };
        // Asked for nothing, it has no bound; asked for a day, it has a day.
        assert_eq!(inputs.timeout_ms, None);
        assert_eq!(planned(&inputs)?.command_plan.timeout_ms, None);
        inputs.timeout_ms = Some(86_400_000);
        assert_eq!(
            planned(&inputs)?
                .command_plan
                .timeout_ms
                .map(|bound| bound.get()),
            Some(86_400_000)
        );
        inputs.timeout_ms = Some(999);
        let error = planned(&inputs).expect_err("a bound under a second is refused");
        assert!(error.to_string().contains("at least 1000"), "{error}");
        Ok(())
    }

    #[test]
    fn native_command_boundary_rejects_runtime_delivered_credentials_before_spawning()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = tempfile::tempdir()?;
        let env = BTreeMap::from([(
            RUNX_CWD_ENV.to_owned(),
            workspace.path().to_string_lossy().into_owned(),
        )]);
        let inputs = fixture_input::<CommandInput>(JsonObject::from([(
            "command".to_owned(),
            JsonValue::String("/usr/bin/true".to_owned()),
        )]))?;
        let delivery = CredentialDelivery::process_env(
            "example",
            "api_key",
            "EXAMPLE_TOKEN",
            "local:example:test",
            "credential-sentinel",
        )?;
        let effects = RuntimeEffectRegistry::default();
        let error = execute(&NativeInvocation {
            inputs: &inputs,
            observed_at: "2026-01-01T00:00:00Z",
            env: &env,
            skill_directory: workspace.path(),
            credential_delivery: &delivery,
            local_artifacts: crate::tools::native::fixture_local_artifacts(),
            effects: &effects,
            reach: runx_contracts::Reach::Inputs,
            input_paths: &crate::services::InputPaths::default(),
            call: None,
        })
        .expect_err("generic command execution must reject delivered credentials");

        assert!(error.to_string().contains("not supported"));
        Ok(())
    }

    #[test]
    fn refuses_execution_when_the_approved_plan_digest_drifts()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = tempfile::tempdir()?;
        let env = BTreeMap::from([(
            RUNX_CWD_ENV.to_owned(),
            workspace.path().to_string_lossy().into_owned(),
        )]);
        let mut inputs = fixture_input::<CommandInput>(JsonObject::from([(
            "command".to_owned(),
            JsonValue::String("true".to_owned()),
        )]))?;
        let delivery = CredentialDelivery::none();
        let effects = RuntimeEffectRegistry::default();
        let planned = json_output(plan(&NativeInvocation {
            inputs: &inputs,
            observed_at: "2026-01-01T00:00:00Z",
            env: &env,
            skill_directory: workspace.path(),
            credential_delivery: &delivery,
            local_artifacts: crate::tools::native::fixture_local_artifacts(),
            effects: &effects,
            reach: runx_contracts::Reach::Inputs,
            input_paths: &crate::services::InputPaths::default(),
            call: None,
        })?)?;
        let digest = planned
            .as_object()
            .and_then(|value| value.get("command_plan"))
            .and_then(JsonValue::as_object)
            .and_then(|value| value.get("command_digest"))
            .and_then(JsonValue::as_str)
            .ok_or("missing digest")?
            .to_owned();
        inputs.args = vec!["--drift".to_owned()];
        inputs.expected_command_digest = Some(digest);
        let error = execute(&NativeInvocation {
            inputs: &inputs,
            observed_at: "2026-01-01T00:00:00Z",
            env: &env,
            skill_directory: workspace.path(),
            credential_delivery: &delivery,
            local_artifacts: crate::tools::native::fixture_local_artifacts(),
            effects: &effects,
            reach: runx_contracts::Reach::Inputs,
            input_paths: &crate::services::InputPaths::default(),
            call: None,
        })
        .expect_err("drifted execution must be rejected before spawning");
        assert!(error.to_string().contains("does not match"));
        Ok(())
    }

    fn json_output(output: impl serde::Serialize) -> Result<JsonValue, Box<dyn std::error::Error>> {
        Ok(serde_json::from_value(serde_json::to_value(output)?)?)
    }
}
