// Module rationale: public API login keeps parse, HTTP exchange,
// encrypted-token storage, and focused tests together while the public auth API
// is still small.
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::path::Path;
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use runx_runtime::{
    HostedApiCredentialPurpose, HostedApiOperationError, HostedDevicePoll, HostedDeviceSignIn,
    HostedProviderTokenLoginResponse, RuntimeHttpError, RuntimeHttpTransport as Transport,
    WorkspaceEnv,
};

use crate::cli_args::{flag_value, os_arg, split_flag};

/// How much longer each poll waits once runx.ai says runx polled too soon (RFC 8628 §3.5).
const SLOW_DOWN: Duration = Duration::from_secs(5);

#[derive(Debug, Eq, PartialEq)]
pub struct LoginPlan {
    pub api_base_url: Option<String>,
    /// The provider that issued a `--token-stdin` token. Signing in on runx.ai,
    /// the person chooses there.
    pub provider: Option<String>,
    pub purpose: Option<HostedApiCredentialPurpose>,
    /// Sign in with a token from the provider, piped on stdin, instead of
    /// the browser.
    pub token_stdin: bool,
    pub allow_local_api: bool,
    pub json: bool,
}

#[derive(Debug)]
pub enum LoginCliError {
    UnknownFlag(String),
    TransportInit(RuntimeHttpError),
    Http(HostedApiOperationError),
    SignInDenied,
    SignInExpired,
    MissingToken,
    MissingPrincipal,
    TokenStdinNeedsProvider,
    Stdin(String),
    Environment(String),
    Serialize(serde_json::Error),
}

impl fmt::Display for LoginCliError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownFlag(flag) => write!(formatter, "unknown login flag {flag}"),
            Self::TransportInit(error) => {
                write!(formatter, "failed to initialize HTTP transport: {error}")
            }
            Self::Http(error) => write!(formatter, "{error}"),
            Self::SignInDenied => write!(formatter, "the sign-in was denied on runx.ai"),
            Self::SignInExpired => write!(
                formatter,
                "the sign-in ended before it was allowed on runx.ai; run runx login again"
            ),
            Self::MissingToken => {
                write!(formatter, "public API login completed without an API token")
            }
            Self::MissingPrincipal => {
                write!(
                    formatter,
                    "public API login completed without a principal identity"
                )
            }
            Self::TokenStdinNeedsProvider => write!(
                formatter,
                "--token-stdin needs --provider, the provider that issued the token"
            ),
            Self::Stdin(error) | Self::Environment(error) => write!(formatter, "{error}"),
            Self::Serialize(error) => {
                write!(formatter, "failed to serialize login result: {error}")
            }
        }
    }
}

impl std::error::Error for LoginCliError {}

impl From<runx_runtime::HostedApiError> for LoginCliError {
    fn from(error: runx_runtime::HostedApiError) -> Self {
        Self::Environment(error.to_string())
    }
}

impl From<HostedApiOperationError> for LoginCliError {
    fn from(error: HostedApiOperationError) -> Self {
        Self::Http(error)
    }
}

impl From<serde_json::Error> for LoginCliError {
    fn from(error: serde_json::Error) -> Self {
        Self::Serialize(error)
    }
}

#[derive(Clone, Debug, serde::Serialize, PartialEq, Eq)]
struct LoginResult {
    status: &'static str,
    principal_id: String,
    credential_id: String,
}

// Function rationale: login flag parsing stays in one linear pass
// so every accepted spelling and value rule is visible together.
pub fn parse_login_plan(args: &[OsString]) -> Result<LoginPlan, String> {
    let mut api_base_url = None;
    let mut provider = None;
    let mut purpose = None;
    let mut token_stdin = false;
    let mut allow_local_api = false;
    let mut json = false;
    let mut index = 1;
    while index < args.len() {
        let arg = os_arg(args, index, "login")?;
        if !arg.starts_with('-') {
            return Err(format!("unexpected login argument {arg}"));
        }
        let (flag, inline_value) = split_flag(arg);
        match flag {
            "--json" | "-j" => {
                if inline_value.is_some() {
                    return Err("--json does not take a value".to_owned());
                }
                json = true;
                index += 1;
            }
            "--api-base-url" => {
                let (value, next_index) = flag_value(args, index, flag, inline_value, "login")?;
                api_base_url = Some(value);
                index = next_index;
            }
            "--provider" => {
                let (value, next_index) = flag_value(args, index, flag, inline_value, "login")?;
                provider = Some(value);
                index = next_index;
            }
            "--for" => {
                let (value, next_index) = flag_value(args, index, flag, inline_value, "login")?;
                purpose = Some(match value.as_str() {
                    "default" => HostedApiCredentialPurpose::Default,
                    "publish" => HostedApiCredentialPurpose::Publish,
                    _ => return Err("--for must be default or publish".to_owned()),
                });
                index = next_index;
            }
            "--allow-local-api" => {
                if inline_value.is_some() {
                    return Err("--allow-local-api does not take a value".to_owned());
                }
                allow_local_api = true;
                index += 1;
            }
            "--token-stdin" => {
                if inline_value.is_some() {
                    return Err("--token-stdin does not take a value".to_owned());
                }
                token_stdin = true;
                index += 1;
            }
            _ => return Err(LoginCliError::UnknownFlag(flag.to_owned()).to_string()),
        }
    }
    if provider.is_some() && !token_stdin {
        return Err(
            "--provider names the provider of a --token-stdin token; runx.ai asks how to sign in on its page"
                .to_owned(),
        );
    }
    Ok(LoginPlan {
        api_base_url,
        provider,
        purpose,
        token_stdin,
        allow_local_api,
        json,
    })
}

pub fn run_native_login(plan: LoginPlan, workspace: &WorkspaceEnv) -> ExitCode {
    match run_login_command(&plan, workspace.env(), workspace.cwd()) {
        Ok(output) => crate::cli_io::write_stdout_code(&output, 0),
        Err(error) => {
            if plan.json {
                return crate::cli_io::write_stdout_code(
                    &crate::cli_error::json_failure_output(&error.to_string(), "login_failed"),
                    1,
                );
            }
            let _ignored = crate::cli_io::write_stderr(&format!("runx login: {error}\n"));
            ExitCode::from(1)
        }
    }
}

pub fn run_login_command(
    plan: &LoginPlan,
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Result<String, LoginCliError> {
    let transport = runx_runtime::hosted_api_transport(allow_local_api(plan, env))
        .map_err(LoginCliError::TransportInit)?;
    if plan.token_stdin {
        let provider = plan
            .provider
            .as_deref()
            .ok_or(LoginCliError::TokenStdinNeedsProvider)?;
        let token =
            crate::cli_io::read_stdin_secret("provider token").map_err(LoginCliError::Stdin)?;
        return run_provider_token_login_with_transport(
            plan, env, cwd, &transport, provider, &token,
        );
    }
    run_login_command_with_transport(plan, env, cwd, &transport, thread::sleep)
}

fn run_provider_token_login_with_transport<T: Transport>(
    plan: &LoginPlan,
    env: &BTreeMap<String, String>,
    cwd: &Path,
    transport: &T,
    provider: &str,
    provider_token: &str,
) -> Result<String, LoginCliError> {
    let environment = runx_runtime::HostedApiEnvironment::resolve_unauthenticated(
        plan.api_base_url.as_deref(),
        env,
        cwd,
    )?;
    let base_url = environment.base_url();
    let completed = runx_runtime::exchange_hosted_provider_token(
        transport,
        base_url,
        provider,
        plan.purpose.map(HostedApiCredentialPurpose::as_str),
        provider_token,
    )?;
    if completed.status != "success" || completed.token.trim().is_empty() {
        return Err(LoginCliError::MissingToken);
    }
    let principal_id = completed.principal_id.as_str();
    if principal_id.is_empty() {
        return Err(LoginCliError::MissingPrincipal);
    }
    runx_runtime::store_authenticated_hosted_environment(
        env,
        cwd,
        plan.purpose.unwrap_or_default(),
        base_url,
        principal_id,
        &completed.token,
    )?;
    render_login_result(
        plan.json,
        &LoginResult {
            status: "success",
            principal_id: principal_id.to_owned(),
            credential_id: completed.credential_id,
        },
    )
}

fn run_login_command_with_transport<T: Transport>(
    plan: &LoginPlan,
    env: &BTreeMap<String, String>,
    cwd: &Path,
    transport: &T,
    sleep: impl Fn(Duration),
) -> Result<String, LoginCliError> {
    let environment = runx_runtime::HostedApiEnvironment::resolve_unauthenticated(
        plan.api_base_url.as_deref(),
        env,
        cwd,
    )?;
    let base_url = environment.base_url();
    let started = runx_runtime::start_hosted_device_sign_in(
        transport,
        base_url,
        plan.purpose.map(HostedApiCredentialPurpose::as_str),
    )?;
    // The code to confirm is shown even when the result is JSON. It goes to
    // stderr so stdout stays a single machine-readable result.
    let _ignored = crate::cli_io::write_stderr(&format!(
        "To sign in, open this page and check it shows {code}:\n{complete}\n\nOr open {page} and enter {code}.\n\nWaiting for you to allow it on runx.ai...\n",
        code = started.user_code,
        complete = started.verification_uri_complete,
        page = started.verification_uri,
    ));
    let now = Instant::now;
    let deadline = now() + Duration::from_secs(started.expires_in);
    let signed = wait_for_device_sign_in(transport, base_url, &started, &sleep, &now, deadline)?;
    let principal_id = signed.principal_id.as_str();
    if signed.status != "success" || signed.token.trim().is_empty() {
        return Err(LoginCliError::MissingToken);
    }
    if principal_id.is_empty() {
        return Err(LoginCliError::MissingPrincipal);
    }
    runx_runtime::store_authenticated_hosted_environment(
        env,
        cwd,
        plan.purpose.unwrap_or_default(),
        base_url,
        principal_id,
        &signed.token,
    )?;
    render_login_result(
        plan.json,
        &LoginResult {
            status: "success",
            principal_id: principal_id.to_owned(),
            credential_id: signed.credential_id,
        },
    )
}

// Each poll waits the interval runx.ai named first, as the person needs time to
// confirm, and none starts at or past the sign-in's end. An in-flight request
// still owns its own timeout; this never cancels or detaches HTTP work.
fn wait_for_device_sign_in<T: Transport>(
    transport: &T,
    base_url: &str,
    started: &HostedDeviceSignIn,
    sleep: &impl Fn(Duration),
    now: &impl Fn() -> Instant,
    deadline: Instant,
) -> Result<HostedProviderTokenLoginResponse, LoginCliError> {
    let mut interval = Duration::from_secs(started.interval.max(1));
    loop {
        let remaining = deadline.saturating_duration_since(now());
        if remaining.is_zero() {
            return Err(LoginCliError::SignInExpired);
        }
        sleep(interval.min(remaining));
        if now() >= deadline {
            return Err(LoginCliError::SignInExpired);
        }
        match runx_runtime::poll_hosted_device_sign_in(transport, base_url, &started.device_code)? {
            HostedDevicePoll::SignedIn(signed) => return Ok(signed),
            HostedDevicePoll::Pending => {}
            HostedDevicePoll::SlowDown => interval += SLOW_DOWN,
            HostedDevicePoll::Denied => return Err(LoginCliError::SignInDenied),
            HostedDevicePoll::Expired => return Err(LoginCliError::SignInExpired),
        }
    }
}

fn allow_local_api(plan: &LoginPlan, env: &BTreeMap<String, String>) -> bool {
    runx_runtime::hosted_private_network_allowed(plan.allow_local_api, env)
}

fn render_login_result(json: bool, result: &LoginResult) -> Result<String, LoginCliError> {
    if json {
        return serde_json::to_string_pretty(result)
            .map(|value| format!("{value}\n"))
            .map_err(LoginCliError::Serialize);
    }
    Ok(format!(
        "\n  ✓  login  success\n  principal     {}\n  credential    {}\n\n",
        result.principal_id, result.credential_id
    ))
}

#[cfg(test)]
#[path = "login_tests.rs"]
mod login_tests;

#[cfg(test)]
#[path = "login_poll_tests.rs"]
mod login_poll_tests;
