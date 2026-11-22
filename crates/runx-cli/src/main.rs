// Module rationale: native CLI command dispatch remains one audited
// boundary so release shims and exit-code handling are visible in one place.
use std::env;
use std::ffi::OsString;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use runx_cli::router::{RouterAction, TestPlan, command_help_text, help_text};

const TEST_STALE_RECEIPT_STORE_HINT: &str = "runx: hint: the receipt store contains entries that do not verify with the current issuer; retry with --receipt-dir .runx/test-receipts for an isolated project-local test run.";

fn main() -> ExitCode {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    // A detached process's supervisor is this binary run again; it is never
    // a command.
    if let Some(code) = runx_runtime::supervise_from_args(&args) {
        return ExitCode::from(u8::try_from(code).unwrap_or(1));
    }
    // The browser executor follows committed root heads even when no runx
    // driver is running. This read does not load a workspace or its env.
    if let [flag] = args.as_slice()
        && flag == "--browser-sealed-roots"
    {
        return match browser_sealed_roots() {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::from(1),
        };
    }
    let workspace = match load_workspace(&args) {
        Ok(workspace) => workspace,
        Err(exit_code) => return exit_code,
    };
    // In sim mode, this runx's clock stands where the always-on runx's does.
    if let Some(workspace) = workspace.as_ref() {
        if let Err(error) = install_interrupt_handler() {
            let _ignored = write_stderr_line(&format!(
                "runx: failed to install terminal interrupt handler: {error}"
            ));
            return ExitCode::from(70);
        }
        runx_cli::always_on::follow_sim(workspace);
    }
    let action = match workspace.as_ref() {
        Some(workspace) => runx_cli::router::route_args_with_workspace(args, workspace),
        None => runx_cli::router::route_args(args),
    };
    let exit_code = dispatch(action, workspace.as_ref());
    // A probe names where this process's work counts go (performance.md).
    if let Err(error) = runx_runtime::work_counts::record_from_process_env() {
        let _ignored = write_stderr_line(&format!("runx: couldn't record work counts: {error}"));
    }
    if runx_runtime::interrupt::was_interrupted() {
        ExitCode::from(130)
    } else if runx_runtime::interrupt::was_stopped() {
        // A graceful stop on SIGTERM: the run stays where it stopped.
        ExitCode::from(143)
    } else {
        exit_code
    }
}

fn browser_sealed_roots() -> io::Result<()> {
    let mut output = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let line = line?;
        let sealed = (line.len() <= 32_768)
            .then(|| serde_json::from_str::<(PathBuf, Vec<String>)>(&line).ok())
            .flatten()
            .and_then(|(path, roots)| {
                runx_runtime::run_record::browser_sealed_roots(&path, &roots).ok()
            });
        serde_json::to_writer(&mut output, &sealed)?;
        output.write_all(b"\n")?;
        output.flush()?;
    }
    Ok(())
}

fn install_interrupt_handler() -> Result<(), ctrlc::Error> {
    ctrlc::set_handler(runx_runtime::interrupt::interrupt)
}

fn dispatch(action: RouterAction, workspace: Option<&runx_runtime::WorkspaceEnv>) -> ExitCode {
    match action {
        RouterAction::Error(message) => {
            let _ignored = write_stderr_line(&format!("runx: {message}"));
            ExitCode::from(64)
        }
        RouterAction::JsonError(plan) => {
            write_json_failure(&plan.message, &plan.code, plan.exit_code)
        }
        RouterAction::PrintHelp => write_stdout(&help_text()),
        RouterAction::PrintHelpJson => write_command_catalog(),
        RouterAction::PrintCommandHelp(command) => {
            write_stdout(&command_help_text(command).unwrap_or_else(help_text))
        }
        RouterAction::PrintCommandUsageError(command) => {
            let help = command_help_text(command).unwrap_or_else(help_text);
            let _ignored = write_stderr_line(&help);
            ExitCode::from(64)
        }
        RouterAction::PrintVersion => {
            write_stdout_line(&format!("runx-cli {}", env!("CARGO_PKG_VERSION")))
        }
        command => {
            let Some(workspace) = workspace else {
                return write_json_failure(
                    "command execution requires a resolved runx workspace",
                    "workspace_required",
                    1,
                );
            };
            dispatch_command(command, workspace)
        }
    }
}

fn dispatch_command(action: RouterAction, workspace: &runx_runtime::WorkspaceEnv) -> ExitCode {
    match action {
        RouterAction::RunHistory(plan) => run_native_history(plan.args, workspace),
        RouterAction::RunProcess(plan) => run_native_process(plan.args, workspace),
        RouterAction::RunVerify(plan) => run_native_verify(plan.args, workspace),
        RouterAction::RunList(plan) => run_native_list(plan, workspace),
        RouterAction::RunLogin(plan) => runx_cli::login::run_native_login(plan, workspace),
        RouterAction::RunMcp(plan) => runx_cli::mcp::run_native_mcp_with_workspace(plan, workspace),
        RouterAction::RunTest(plan) => run_native_test(plan, workspace),
        RouterAction::RunConfig(plan) => run_native_config(plan, workspace),
        RouterAction::RunConnector(plan) => {
            runx_cli::connector::run_native_connector(plan, workspace)
        }
        RouterAction::RunSecret(plan) => runx_cli::secret::run_native_secret(plan, workspace),
        RouterAction::RunWorkspace(plan) => {
            runx_cli::workspace::run_native_workspace(plan, workspace)
        }
        RouterAction::RunTrust(plan) => runx_cli::trust::run_native_trust(plan, workspace),
        RouterAction::RunAuthority(plan) => {
            runx_cli::authority::run_native_authority(plan, workspace)
        }
        RouterAction::RunNotarize(plan) => runx_cli::notarize::run_native_notarize(plan, workspace),
        RouterAction::RunRegistry(plan) => runx_cli::registry::run_native_registry(plan, workspace),
        RouterAction::RunResume(plan) => {
            runx_cli::resume::run_native_resume_with_workspace(plan, workspace)
        }
        RouterAction::RunSkill(plan) => {
            runx_cli::skill::run_native_skill_with_workspace(*plan, workspace)
        }
        RouterAction::RunDoctor(plan) => runx_cli::doctor::run_native_doctor(plan, workspace),
        RouterAction::RunExport(plan) => runx_cli::export::run_native_export(plan, workspace),
        RouterAction::RunTool(plan) => runx_cli::tool::run_native_tool(plan, workspace),
        RouterAction::RunLoops(plan) => runx_cli::loops::run_native_loops(plan, workspace),
        RouterAction::RunAlwaysOn(plan) => {
            runx_cli::always_on::run_native_always_on(plan, workspace)
        }
        RouterAction::RunLink(plan) => runx_cli::link::run_native_link(plan, workspace),
        RouterAction::Error(_)
        | RouterAction::JsonError(_)
        | RouterAction::PrintHelp
        | RouterAction::PrintHelpJson
        | RouterAction::PrintCommandHelp(_)
        | RouterAction::PrintCommandUsageError(_)
        | RouterAction::PrintVersion => {
            let _ignored =
                write_stderr_line("runx: internal command routing error after workspace admission");
            ExitCode::from(70)
        }
    }
}

fn load_workspace(args: &[OsString]) -> Result<Option<runx_runtime::WorkspaceEnv>, ExitCode> {
    if invocation_is_informational(args) {
        return Ok(None);
    }
    let cwd = env::current_dir()
        .map_err(|error| workspace_error(args, &format!("failed to resolve cwd: {error}")))?;
    runx_runtime::WorkspaceEnv::load_process(cwd)
        .map(Some)
        .map_err(|error| workspace_error(args, &error.to_string()))
}

fn workspace_error(args: &[OsString], message: &str) -> ExitCode {
    if runx_cli::router::json_requested(args) {
        return write_json_failure(message, "workspace_env_error", 1);
    }
    let _ignored = write_stderr_line(&format!("runx: {message}"));
    ExitCode::from(1)
}

fn invocation_is_informational(args: &[OsString]) -> bool {
    args.is_empty()
        || args
            .iter()
            .any(|arg| matches!(arg.to_str(), Some("--help" | "-h")))
        || matches!(
            args.first().and_then(|arg| arg.to_str()),
            Some("help" | "--version" | "-V")
        )
}

fn run_native_history(args: Vec<OsString>, workspace: &runx_runtime::WorkspaceEnv) -> ExitCode {
    let json = runx_cli::router::json_requested(&args);
    match runx_cli::history::run_history_command(&args, workspace.env(), workspace.cwd()) {
        Ok(output) => write_stdout(&output.output),
        Err(error) => {
            let exit_code = match error {
                runx_cli::history::HistoryCliError::InvalidArgs(_) => 64,
                _ => 1,
            };
            if json {
                return write_json_failure(&error.to_string(), error.code(), exit_code);
            }
            let _ignored = write_stderr_line(&format!("runx: {error}"));
            ExitCode::from(exit_code)
        }
    }
}

fn run_native_process(args: Vec<OsString>, workspace: &runx_runtime::WorkspaceEnv) -> ExitCode {
    let json = runx_cli::router::json_requested(&args);
    match runx_cli::process::run_process_command(&args, workspace.env(), workspace.cwd()) {
        Ok(output) => write_stdout(&output),
        Err(error) => {
            let exit_code = match error {
                runx_cli::process::ProcessCliError::InvalidArgs(_) => 64,
                _ => 1,
            };
            if json {
                return write_json_failure(&error.to_string(), error.code(), exit_code);
            }
            let _ignored = write_stderr_line(&format!("runx: {error}"));
            ExitCode::from(exit_code)
        }
    }
}

fn run_native_verify(args: Vec<OsString>, workspace: &runx_runtime::WorkspaceEnv) -> ExitCode {
    let json = runx_cli::router::json_requested(&args);
    // Verify reads the receipts, notary documents and keys it's named from
    // where the operator typed them.
    match runx_cli::verify::run_verify_command_with_stdin(
        &args,
        workspace.env(),
        workspace.invoked_dir(),
        io::stdin(),
    ) {
        Ok(result) => {
            let exit = write_stdout(&result.output);
            if result.failed {
                ExitCode::from(3)
            } else {
                exit
            }
        }
        Err(runx_cli::verify::VerifyCliError::InvalidArgs(message)) => {
            if json {
                return write_json_failure(&message, "invalid_args", 64);
            }
            let _ignored = write_stderr_line(&format!("runx: {message}"));
            ExitCode::from(64)
        }
        Err(error) => {
            if json {
                return write_json_failure(&error.to_string(), "runtime_error", 1);
            }
            let _ignored = write_stderr_line(&format!("runx: {error}"));
            ExitCode::from(1)
        }
    }
}

fn run_native_list(
    plan: runx_cli::router::ListPlan,
    workspace: &runx_runtime::WorkspaceEnv,
) -> ExitCode {
    match runx_cli::list::run_list_command(&plan, workspace.env(), workspace.cwd()) {
        Ok(output) => write_stdout(&output),
        Err(error) => {
            let _ignored = write_stderr_line(&format!("runx: {error}"));
            ExitCode::from(1)
        }
    }
}

fn run_native_config(
    plan: runx_cli::config::ConfigPlan,
    workspace: &runx_runtime::WorkspaceEnv,
) -> ExitCode {
    match runx_cli::config::run_config_command(&plan, workspace.env(), workspace.cwd()) {
        Ok(output) => write_stdout(&output),
        Err(runx_cli::config::ConfigCliError::InvalidArgs(message)) => {
            let _ignored = write_stderr_line(&format!("runx: {message}"));
            ExitCode::from(64)
        }
        Err(error) => {
            let _ignored = write_stderr_line(&format!("runx: {error}"));
            ExitCode::from(1)
        }
    }
}

fn run_native_test(mut plan: TestPlan, workspace: &runx_runtime::WorkspaceEnv) -> ExitCode {
    // What to test, and where its receipts go, are named from where the
    // operator typed them.
    for typed in &mut plan.fixture_paths {
        if let Some(invoked) = workspace.invoked_path(Path::new(typed.as_os_str())) {
            *typed = invoked.into_os_string();
        }
    }
    plan.receipt_dir = plan
        .receipt_dir
        .take()
        .map(|dir| workspace.typed_path(Path::new(&dir)).into_os_string());
    if contains_skill_package(&plan.fixture_paths) {
        let [target] = plan.fixture_paths.as_slice() else {
            let _ignored = write_stderr_line(
                "runx test accepts one package, or one or more test files, not a mix",
            );
            return ExitCode::from(64);
        };
        return run_package_test(Path::new(target), plan.receipt_dir.as_ref(), workspace);
    }
    run_standalone_test(plan.fixture_paths, plan.receipt_dir, workspace)
}

fn run_standalone_test(
    fixture_paths: Vec<OsString>,
    receipt_dir: Option<OsString>,
    workspace: &runx_runtime::WorkspaceEnv,
) -> ExitCode {
    let mut outputs = Vec::new();
    let orchestrator = match runx_cli::runtime::local_orchestrator(workspace.env()) {
        Ok(orchestrator) => orchestrator,
        Err(error) => {
            let _ignored = write_stderr_line(&format!(
                "runx: failed to initialize runtime effects: {error}"
            ));
            return ExitCode::from(1);
        }
    };
    for fixture_path in fixture_paths {
        let request = runx_runtime::TestRunRequest {
            fixture_path: PathBuf::from(fixture_path),
            receipt_dir: receipt_dir.as_ref().map(PathBuf::from),
        };
        match orchestrator.run_test_fixture(&request) {
            Ok(output) => {
                outputs.push(
                    match serde_json::to_value(&output.receipt)
                        .and_then(serde_json::from_value::<runx_contracts::JsonValue>)
                    {
                        Ok(value) => value,
                        Err(error) => {
                            let _ignored = write_stderr_line(&format!(
                                "runx: failed to serialize receipt: {error}"
                            ));
                            return ExitCode::from(1);
                        }
                    },
                );
            }
            Err(error) => {
                let error_message = error.to_string();
                let _ignored = write_stderr_line(&format!(
                    "runx: test replay failed for {}: {error_message}",
                    request.fixture_path.display()
                ));
                return ExitCode::from(1);
            }
        }
    }
    write_test_receipts(outputs)
}

fn write_test_receipts(mut outputs: Vec<runx_contracts::JsonValue>) -> ExitCode {
    let output = if outputs.len() == 1 {
        outputs.pop().unwrap_or(runx_contracts::JsonValue::Null)
    } else {
        runx_contracts::JsonValue::Array(outputs)
    };
    match serde_json::to_string_pretty(&output) {
        Ok(json) => write_stdout_line(&json),
        Err(error) => {
            let _ignored =
                write_stderr_line(&format!("runx: failed to serialize receipt: {error}"));
            ExitCode::from(1)
        }
    }
}

// A package (directory or SKILL.md) runs each of its `tests/*.yaml`; test file
// paths replay as receipts.
fn contains_skill_package(paths: &[OsString]) -> bool {
    paths.iter().any(|path| is_skill_package(Path::new(path)))
}

// A test target is a package when it
// is a SKILL.md file, or a directory that actually holds a skill package
// (a SKILL.md or run.yaml). A plain directory of test `.yaml` files is NOT a
// package and falls through to test file replay.
fn is_skill_package(path: &Path) -> bool {
    if path.is_dir() {
        return path.join("SKILL.md").exists() || path.join(runx_parser::PROFILE_FILE).exists();
    }
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("SKILL.md"))
}

fn run_package_test(
    skill_path: &Path,
    receipt_dir: Option<&OsString>,
    workspace: &runx_runtime::WorkspaceEnv,
) -> ExitCode {
    let request = runx_runtime::PackageTestRequest {
        skill_path: skill_path.to_path_buf(),
        receipt_dir: receipt_dir.map(PathBuf::from),
        processes: runx_runtime::TestProcesses::Run,
    };
    let orchestrator = match runx_cli::runtime::local_orchestrator(workspace.env()) {
        Ok(orchestrator) => orchestrator,
        Err(error) => {
            let _ignored = write_stderr_line(&format!(
                "runx: failed to initialize runtime effects: {error}"
            ));
            return ExitCode::from(1);
        }
    };
    let report = match orchestrator.run_package_test(&request) {
        Ok(report) => report,
        Err(error) => {
            let error_message = error.to_string();
            let _ignored = write_stderr_line(&format!(
                "runx: package test failed for {}: {error_message}",
                skill_path.display()
            ));
            return ExitCode::from(1);
        }
    };
    if report.status == "failed"
        && let Some(hint) = package_test_report_hint(&report)
    {
        let _ignored = write_stderr_line(hint);
    }
    let json = match serde_json::to_string_pretty(&report) {
        Ok(json) => json,
        Err(error) => {
            let _ignored = write_stderr_line(&format!(
                "runx: failed to serialize the test summary: {error}"
            ));
            return ExitCode::from(1);
        }
    };
    // The summary (including a `failed` one) is the artifact a caller parses, so
    // always emit it; a `failed` suite still exits non-zero for shell use.
    let _ignored = write_stdout_line(&json);
    if report.status == "failed" {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

fn package_test_report_hint(report: &runx_runtime::PackageTestReport) -> Option<&'static str> {
    if report
        .failures()
        .iter()
        .any(|error| error.contains("receipt store index is stale"))
    {
        return Some(TEST_STALE_RECEIPT_STORE_HINT);
    }
    None
}

fn write_stdout(message: &str) -> ExitCode {
    let mut stdout = io::stdout().lock();
    if stdout.write_all(message.as_bytes()).is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn write_command_catalog() -> ExitCode {
    match runx_cli::command_spec::catalog_json() {
        Ok(catalog) => write_stdout(&catalog),
        Err(error) => {
            let _ignored = write_stderr_line(&format!(
                "runx: failed to serialize the command catalog: {error}"
            ));
            ExitCode::from(1)
        }
    }
}

fn write_json_failure(message: &str, code: &str, exit_code: u8) -> ExitCode {
    let output = runx_cli::router::json_failure_output(message, code);
    let mut stdout = io::stdout().lock();
    if stdout.write_all(output.as_bytes()).is_ok() {
        ExitCode::from(exit_code)
    } else {
        ExitCode::from(1)
    }
}

fn write_stdout_line(message: &str) -> ExitCode {
    let mut stdout = io::stdout().lock();
    if writeln!(stdout, "{message}").is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn write_stderr_line(message: &str) -> ExitCode {
    let mut stderr = io::stderr().lock();
    if writeln!(stderr, "{message}").is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_test_report_hint_recognizes_stale_receipt_store() {
        let report = failed_package_test_report(
            "smoke: receipt store index is stale: receipt proof is invalid for sha256:abc",
        );

        assert_eq!(
            package_test_report_hint(&report),
            Some(TEST_STALE_RECEIPT_STORE_HINT)
        );
    }

    fn failed_package_test_report(error: &str) -> runx_runtime::PackageTestReport {
        runx_runtime::PackageTestReport {
            status: "failed",
            case_count: 1,
            assertion_error_count: 1,
            cases: vec![runx_runtime::PackageTestCase {
                name: "smoke".to_owned(),
                status: "failed",
                failures: vec![error.to_owned()],
            }],
            receipt_ids: Vec::new(),
            workflow_case_count: 0,
        }
    }
}
