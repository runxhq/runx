//! One resolver for manifest-declared environment requirements.
//!
//! The runtime keeps values out of manifests, inspection, receipts, and agent
//! context. Executable adapters receive only values whose exact names were
//! declared by the selected act, and never a variable a connector in reach
//! holds a credential in.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use runx_contracts::{EnvironmentRequirementStatus, EnvironmentRequirements};

use crate::RuntimeError;

pub(crate) const RUNX_HOSTED_WORKSPACE_POLICY_JSON_ENV: &str = "RUNX_HOSTED_WORKSPACE_POLICY_JSON";

pub(crate) const PROCESS_BASELINE_ENV: [&str; 25] = [
    "PATH",
    "HOME",
    "TMPDIR",
    "TMP",
    "TEMP",
    "SystemRoot",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "CURL_CA_BUNDLE",
    "GIT_SSL_CAINFO",
    "LANG",
    "LANGUAGE",
    "LC_ALL",
    "LC_CTYPE",
    "LC_MESSAGES",
    "LOGNAME",
    "NODE_EXTRA_CA_CERTS",
    "REQUESTS_CA_BUNDLE",
    "SSL_CERT_DIR",
    "SSL_CERT_FILE",
    "TERM",
    "TZ",
    "USER",
    "COLORTERM",
];

pub(crate) fn process_baseline_environment(
    environment: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    process_baseline_with_name_case(environment, cfg!(windows))
}

fn process_baseline_with_name_case(
    environment: &BTreeMap<String, String>,
    case_insensitive: bool,
) -> BTreeMap<String, String> {
    PROCESS_BASELINE_ENV
        .iter()
        .filter_map(|name| {
            environment
                .get(*name)
                .or_else(|| {
                    if case_insensitive {
                        environment
                            .iter()
                            .find(|(key, _)| key.eq_ignore_ascii_case(name))
                            .map(|(_, value)| value)
                    } else {
                        None
                    }
                })
                .cloned()
                .map(|value| ((*name).to_owned(), value))
        })
        .collect()
}

/// The values of the variables the skill in `skill_dir` declares. A declared
/// variable that a connector in its reach holds a credential in is refused.
pub(crate) fn resolve_environment(
    requirements: &EnvironmentRequirements,
    environment: &BTreeMap<String, String>,
    skill_dir: &Path,
) -> Result<BTreeMap<String, String>, RuntimeError> {
    if requirements.names().next().is_some() {
        let held = credential_variables(skill_dir, environment)?;
        let names = requirements
            .names()
            .filter(|name| held.contains(*name))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if !names.is_empty() {
            return Err(RuntimeError::CredentialEnvironment { names });
        }
    }
    let missing = requirements
        .required
        .iter()
        .filter(|name| !environment.contains_key(name.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        return Err(RuntimeError::MissingEnvironment { names: missing });
    }
    Ok(requirements
        .names()
        .filter_map(|name| {
            environment
                .get(name)
                .cloned()
                .map(|value| (name.to_owned(), value))
        })
        .collect())
}

/// The variable every connector the skill in `skill_dir` can reach holds a
/// credential in, the versions runx added to its project included.
pub(crate) fn credential_variables(
    skill_dir: &Path,
    env: &BTreeMap<String, String>,
) -> Result<BTreeSet<String>, RuntimeError> {
    crate::ConnectorScope::in_project(skill_dir, &crate::paths::RunxPaths::resolve(env, skill_dir))
        .and_then(|scope| scope.credential_variables())
        .map_err(|error| {
            RuntimeError::effect_state("reading connector credentials", error.to_string())
        })
}

/// Where a run with `environment` runs: a hosted runner sets the hosted
/// workspace policy every run it starts runs under, and a person's machine
/// sets none.
pub(crate) fn ran_on(environment: &BTreeMap<String, String>) -> runx_contracts::RanOn {
    if environment.contains_key(RUNX_HOSTED_WORKSPACE_POLICY_JSON_ENV) {
        runx_contracts::RanOn::Hosted
    } else {
        runx_contracts::RanOn::Local
    }
}

/// The host's workspace policy, when it sets one.
fn workspace_policy(
    environment: &BTreeMap<String, String>,
) -> Result<Option<runx_core::policy::LocalExecutionPolicy>, RuntimeError> {
    environment
        .get(RUNX_HOSTED_WORKSPACE_POLICY_JSON_ENV)
        .map(|raw| {
            serde_json::from_str::<runx_core::policy::LocalExecutionPolicy>(raw).map_err(|source| {
                RuntimeError::InvalidProcessInvocation {
                    message: format!("hosted workspace policy is invalid: {source}"),
                }
            })
        })
        .transpose()
}

/// Whether the host lets this run start `what`, a trusted host process: the
/// check a stdio MCP server makes before it starts one.
#[cfg(feature = "mcp")]
pub(crate) fn admit_host_process(
    environment: &BTreeMap<String, String>,
    what: &str,
) -> Result<(), RuntimeError> {
    refuse_host_process(workspace_policy(environment)?.as_ref(), what)
}

fn refuse_host_process(
    policy: Option<&runx_core::policy::LocalExecutionPolicy>,
    what: &str,
) -> Result<(), RuntimeError> {
    if policy.is_some_and(|policy| policy.refuse_host_processes) {
        return Err(RuntimeError::InvalidProcessInvocation {
            message: format!("this host starts no trusted host process; {what} is refused"),
        });
    }
    Ok(())
}

pub(crate) fn enforce_process_execution_policy(
    command: &str,
    args: &[String],
    environment: &BTreeMap<String, String>,
) -> Result<(), RuntimeError> {
    let policy = workspace_policy(environment)?;
    refuse_host_process(policy.as_ref(), &format!("process {command}"))?;
    if let Some(message) = runx_core::policy::strict_process_tool_inline_code_denial(
        Some(command),
        args,
        policy.as_ref(),
    ) {
        return Err(RuntimeError::InvalidProcessInvocation { message });
    }
    Ok(())
}

/// Project environment-name availability without exposing values.
#[must_use]
pub fn environment_requirement_statuses(
    requirements: &EnvironmentRequirements,
    environment: &BTreeMap<String, String>,
) -> Vec<EnvironmentRequirementStatus> {
    requirements
        .required
        .iter()
        .map(|name| EnvironmentRequirementStatus {
            name: name.clone(),
            required: true,
            available: environment.contains_key(name),
        })
        .chain(
            requirements
                .optional
                .iter()
                .map(|name| EnvironmentRequirementStatus {
                    name: name.clone(),
                    required: false,
                    available: environment.contains_key(name),
                }),
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreadable_operations_still_protect_connector_credentials()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let skill = root.path().join("skills/report");
        let connector = root.path().join("connectors/later");
        std::fs::create_dir_all(&skill)?;
        std::fs::create_dir_all(&connector)?;
        std::fs::write(
            connector.join("connector.yaml"),
            r#"schema: runx.connector.v1
name: later
title: Later
description: Another connector in the source workspace.
auth:
  credentials:
    api_key:
      kind: api_key
      fields: [{name: token, prefixes: [later_test_]}]
      delivery: {env: LATER_API_KEY}
placements: {local: {auth: [credentials]}}
operations:
  record.read:
    description: Read one record.
    verb: read
    scopes: [record.read]
    target: {template: "later://records"}
    future_operation_field: true
"#,
        )?;
        let environment = BTreeMap::from([
            (
                crate::paths::RUNX_CWD_ENV.to_owned(),
                root.path().to_string_lossy().into_owned(),
            ),
            (
                crate::paths::RUNX_PROJECT_DIR_ENV.to_owned(),
                root.path().join("project").to_string_lossy().into_owned(),
            ),
            ("REPORT_ENDPOINT".to_owned(), "example.invalid".to_owned()),
            ("LATER_API_KEY".to_owned(), "test-key".to_owned()),
        ]);
        let requires = |name: &str| EnvironmentRequirements {
            required: vec![name.to_owned()],
            optional: Vec::new(),
        };

        assert_eq!(
            resolve_environment(&requires("REPORT_ENDPOINT"), &environment, &skill)?,
            BTreeMap::from([("REPORT_ENDPOINT".to_owned(), "example.invalid".to_owned())])
        );
        assert!(matches!(
            resolve_environment(&requires("LATER_API_KEY"), &environment, &skill),
            Err(RuntimeError::CredentialEnvironment { names }) if names == ["LATER_API_KEY"]
        ));
        let scope = crate::ConnectorScope::at(&skill)?;
        assert!(scope.credential_prefixes()?.contains("later_test_"));
        let operation_error = scope
            .connector("later")
            .err()
            .ok_or("unsupported operation was accepted")?;
        assert!(
            matches!(
                &operation_error,
                crate::kernel::connectors::ConnectorRegistryError::InvalidManifest { message, .. }
                    if message.contains("future_operation_field")
            ),
            "{operation_error}"
        );
        Ok(())
    }

    #[test]
    fn a_run_under_the_hosted_workspace_policy_ran_hosted() {
        assert_eq!(ran_on(&BTreeMap::new()), runx_contracts::RanOn::Local);
        let hosted = BTreeMap::from([(
            RUNX_HOSTED_WORKSPACE_POLICY_JSON_ENV.to_owned(),
            "{}".to_owned(),
        )]);
        assert_eq!(ran_on(&hosted), runx_contracts::RanOn::Hosted);
    }

    #[test]
    fn baseline_matches_windows_names_without_admitting_other_variables() {
        let environment = BTreeMap::from([
            ("SYSTEMROOT".to_owned(), r"C:\Windows".to_owned()),
            ("Path".to_owned(), r"C:\node".to_owned()),
            ("ComSpec".to_owned(), r"C:\Windows\cmd.exe".to_owned()),
            ("provider_token".to_owned(), "must-not-cross".to_owned()),
            ("https_proxy".to_owned(), "must-not-cross".to_owned()),
        ]);
        assert_eq!(
            process_baseline_with_name_case(&environment, true),
            BTreeMap::from([
                ("SystemRoot".to_owned(), r"C:\Windows".to_owned()),
                ("PATH".to_owned(), r"C:\node".to_owned()),
                ("COMSPEC".to_owned(), r"C:\Windows\cmd.exe".to_owned()),
            ])
        );
        assert!(process_baseline_with_name_case(&environment, false).is_empty());
    }

    #[cfg(windows)]
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "the baseline is taken from the host's own environment, as Windows hands it over"
    )]
    fn windows_process_baseline_starts_node_from_an_uppercase_host_snapshot()
    -> Result<(), Box<dyn std::error::Error>> {
        let environment = std::env::vars()
            .map(|(name, value)| (name.to_ascii_uppercase(), value))
            .collect();
        let outcome = crate::process::run_process(
            crate::process::ProcessSpec::new("windows-baseline-node", "node", 4096)
                .args(vec![
                    "-e".to_owned(),
                    "process.stdout.write(require('node:crypto').randomBytes(16).toString('hex'))"
                        .to_owned(),
                ])
                .env(process_baseline_environment(&environment)),
        )?;
        assert!(!outcome.timed_out);
        assert!(outcome.status.success(), "{:?}", outcome.stderr.bytes);
        assert_eq!(outcome.stdout.bytes.len(), 32);
        Ok(())
    }

    #[test]
    fn hosted_workspace_policy_rejects_inline_cli_code() -> Result<(), Box<dyn std::error::Error>> {
        let environment = BTreeMap::from([(
            RUNX_HOSTED_WORKSPACE_POLICY_JSON_ENV.to_owned(),
            r#"{"strictProcessToolInlineCode":true}"#.to_owned(),
        )]);
        let error = enforce_process_execution_policy(
            "node",
            &["--eval".to_owned(), "process.stdout.write('no')".to_owned()],
            &environment,
        )
        .err()
        .ok_or("strict hosted policy did not reject inline code")?;
        assert!(
            error
                .to_string()
                .contains("rejected by strict workspace policy")
        );
        Ok(())
    }

    #[test]
    fn a_host_that_refuses_host_processes_starts_none() -> Result<(), Box<dyn std::error::Error>> {
        let environment = BTreeMap::from([(
            RUNX_HOSTED_WORKSPACE_POLICY_JSON_ENV.to_owned(),
            r#"{"refuseHostProcesses":true}"#.to_owned(),
        )]);
        let error = enforce_process_execution_policy("sh", &["./run.sh".to_owned()], &environment)
            .err()
            .ok_or("a refusing host started a process")?;
        assert!(error.to_string().contains("starts no trusted host process"));
        assert!(enforce_process_execution_policy("node", &[], &BTreeMap::new()).is_ok());
        Ok(())
    }

    #[test]
    fn hosted_workspace_policy_is_typed_and_fail_closed() -> Result<(), Box<dyn std::error::Error>>
    {
        let environment = BTreeMap::from([(
            RUNX_HOSTED_WORKSPACE_POLICY_JSON_ENV.to_owned(),
            r#"{"strictProcessToolInlineCode":true,"unknown":true}"#.to_owned(),
        )]);
        let error = enforce_process_execution_policy("node", &[], &environment)
            .err()
            .ok_or("unknown hosted policy fields did not fail closed")?;
        assert!(
            error
                .to_string()
                .contains("hosted workspace policy is invalid")
        );
        Ok(())
    }
}
