use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use runx_contracts::ResumeDocument;
use runx_runtime::{DrivePolicy, ResumeRequest, WorkspaceEnv};

use crate::drive::{drive_policy, parse_boolean_flag, parse_drive_rounds};

pub(crate) const ANSWER_DOCUMENT_EXAMPLE: &str =
    r#"{"answers":{"<request-id>":{"request_digest":"<request-digest>","value":{}}}}"#;
pub(crate) const ANSWER_DOCUMENT_GUIDANCE: &str = "Use the full pending request id and its request_digest. Put the response directly in value, matching the request artifact's output_schema; do not add a result or output wrapper.";
pub(crate) const APPROVAL_DOCUMENT_GUIDANCE: &str = r#"Explicit human decisions use {"approvals":{"<request-id>":{"request_digest":"<request-digest>","approved":true,"reason":"..."}}}. This attests that a human approved the exact pending gate. Agents must never author it."#;

#[derive(Debug, PartialEq, Eq)]
pub struct ResumePlan {
    pub run_id: String,
    /// Attest the original workspace without continuing or answering.
    pub confirm_workspace: Option<PathBuf>,
    /// The answers document; none when the person answers at their terminal.
    pub answers_path: Option<PathBuf>,
    pub receipt_dir: Option<PathBuf>,
    pub expected_package_digest: Option<String>,
    pub expected_closure_digest: Option<String>,
    pub json: bool,
    pub diagnostics: bool,
    pub drive: DrivePolicy,
}

pub(crate) struct SkillResumeCommand<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) receipt_dir: Option<&'a Path>,
    pub(crate) answers_path: Option<&'a Path>,
}

// Function rationale: resume parsing keeps UTF-8 identifiers and native path arguments in one audited cursor.
pub fn parse_resume_plan(args: &[OsString]) -> Result<ResumePlan, String> {
    if args.first().and_then(|arg| arg.to_str()) != Some("resume") {
        return Err("internal error: resume dispatcher received non-resume command".to_owned());
    }
    let mut confirm_workspace = None;
    let mut receipt_dir = None;
    let mut expected_package_digest = None;
    let mut expected_closure_digest = None;
    let mut json = false;
    let mut diagnostics = false;
    let mut drive = false;
    let mut drive_rounds = None;
    let mut positionals = Vec::<OsString>::new();
    let mut index = 1;
    while index < args.len() {
        let Some(token) = args[index].to_str() else {
            positionals.push(args[index].clone());
            index += 1;
            continue;
        };
        match token {
            "--confirm-workspace" => {
                index += 1;
                let path = PathBuf::from(
                    args.get(index)
                        .ok_or("--confirm-workspace requires the canonical original directory")?,
                );
                if !path.is_absolute() || confirm_workspace.replace(path).is_some() {
                    return Err("supply the absolute --confirm-workspace directory once".into());
                }
                index += 1;
            }
            "--json" | "-j" => {
                json = true;
                index += 1;
            }
            "--diagnostics" => {
                diagnostics = true;
                index += 1;
            }
            "--drive" => {
                drive = true;
                index += 1;
            }
            value if value.starts_with("--drive=") => {
                drive =
                    parse_boolean_flag("resume", "--drive", value.trim_start_matches("--drive="))?;
                index += 1;
            }
            value if value.starts_with("--drive-rounds=") => {
                drive_rounds = Some(parse_drive_rounds(
                    "resume",
                    value.trim_start_matches("--drive-rounds="),
                )?);
                index += 1;
            }
            "--drive-rounds" => {
                index += 1;
                drive_rounds = Some(parse_drive_rounds(
                    "resume",
                    args.get(index)
                        .and_then(|value| value.to_str())
                        .ok_or_else(|| "--drive-rounds requires a value".to_owned())?,
                )?);
                index += 1;
            }
            value if value.starts_with("--receipt-dir=") => {
                receipt_dir = Some(PathBuf::from(value.trim_start_matches("--receipt-dir=")));
                index += 1;
            }
            "--receipt-dir" => {
                index += 1;
                receipt_dir = Some(PathBuf::from(
                    args.get(index)
                        .ok_or_else(|| format!("{token} requires a directory"))?
                        .clone(),
                ));
                index += 1;
            }
            value if value.starts_with("--package-digest=") => {
                expected_package_digest = Some(binding_flag_value(
                    "--package-digest",
                    value.trim_start_matches("--package-digest="),
                )?);
                index += 1;
            }
            "--package-digest" => {
                index += 1;
                expected_package_digest = Some(binding_flag_value(
                    "--package-digest",
                    args.get(index)
                        .and_then(|value| value.to_str())
                        .ok_or_else(|| "--package-digest requires a value".to_owned())?,
                )?);
                index += 1;
            }
            value if value.starts_with("--closure-digest=") => {
                expected_closure_digest = Some(binding_flag_value(
                    "--closure-digest",
                    value.trim_start_matches("--closure-digest="),
                )?);
                index += 1;
            }
            "--closure-digest" => {
                index += 1;
                expected_closure_digest = Some(binding_flag_value(
                    "--closure-digest",
                    args.get(index)
                        .and_then(|value| value.to_str())
                        .ok_or_else(|| "--closure-digest requires a value".to_owned())?,
                )?);
                index += 1;
            }
            "-" => {
                positionals.push(OsString::from("-"));
                index += 1;
            }
            value if value.starts_with('-') => {
                return Err(format!("unknown runx resume option {value}"));
            }
            value => {
                positionals.push(OsString::from(value));
                index += 1;
            }
        }
    }
    if !(1..=2).contains(&positionals.len()) {
        return Err("runx resume requires <run-id> [answers.json|-]".to_owned());
    }
    let answers_path = (positionals.len() == 2).then(|| PathBuf::from(positionals.remove(1)));
    if confirm_workspace.is_some()
        && (answers_path.is_some()
            || expected_closure_digest.is_none()
            || expected_package_digest.is_some()
            || receipt_dir.is_some()
            || drive
            || drive_rounds.is_some()
            || diagnostics)
    {
        return Err("workspace confirmation takes only the run id, --confirm-workspace, --closure-digest and optional --json".into());
    }
    Ok(ResumePlan {
        confirm_workspace,
        run_id: positionals
            .remove(0)
            .into_string()
            .map_err(|_| "runx resume run id must be UTF-8".to_owned())?,
        answers_path,
        receipt_dir,
        expected_package_digest,
        expected_closure_digest,
        json,
        diagnostics,
        drive: drive_policy("resume", drive, drive_rounds)?,
    })
}

/// Continue a paused run with the host's answers. The run's skill, method
/// and digests come from its record; pinned digests must match them.
pub fn run_native_resume_with_workspace(
    mut plan: ResumePlan,
    workspace: &WorkspaceEnv,
) -> ExitCode {
    if let Some(original) = &plan.confirm_workspace {
        let Some(digest) = &plan.expected_closure_digest else {
            return write_resume_failure(
                "workspace confirmation requires --closure-digest",
                plan.json,
                1,
            );
        };
        if let Err(error) = runx_runtime::run_record::confirm_workspace(
            workspace.paths(),
            &plan.run_id,
            original,
            digest,
        ) {
            return write_resume_failure(&error.to_string(), plan.json, 1);
        }
        let message = if plan.json {
            r#"{"workspace_confirmed":true}"#
        } else {
            "Workspace confirmed. No request was answered."
        };
        return crate::cli_io::write_stdout_code(message, 0);
    }
    // The receipts go where the operator typed their directory; the answers
    // are read from there already.
    plan.receipt_dir = plan
        .receipt_dir
        .take()
        .map(|dir| workspace.typed_path(&dir));
    let answers = match plan.answers_path.as_deref() {
        Some(path) => read_answers(path, workspace),
        None => answer_at_terminal(&plan.run_id, workspace),
    };
    let answers = match answers {
        Ok(answers) => answers,
        Err(error) => return write_resume_failure(&error, plan.json, 1),
    };
    if let Err(error) =
        crate::runtime::end_with_host().and_then(|()| crate::runtime::stop_on_terminate())
    {
        return write_resume_failure(&error, plan.json, 1);
    }
    let orchestrator = match crate::runtime::local_orchestrator(workspace.env()) {
        Ok(orchestrator) => orchestrator,
        Err(error) => {
            return write_resume_failure(
                &format!("failed to initialize runtime effects: {error}"),
                plan.json,
                1,
            );
        }
    };
    let by = match crate::person::answerers(workspace) {
        Ok(by) => by,
        Err(error) => return write_resume_failure(&error, plan.json, 1),
    };
    let result = orchestrator.resume(&ResumeRequest {
        run_id: plan.run_id.clone(),
        answers: runx_runtime::Answers {
            document: answers,
            by,
        },
        receipt_dir: plan.receipt_dir.clone(),
        env: workspace.env().clone(),
        cwd: workspace.cwd().to_path_buf(),
        drive: plan.drive,
        package_digest: plan.expected_package_digest,
        closure_digest: plan.expected_closure_digest,
    });
    // A resumed run may be a loop's: the always-on runx, when it's on, takes
    // what it did into the loop's record now rather than at its next pass.
    crate::always_on::ring(workspace);
    match result {
        Ok(result) => crate::skill::write_run_result(
            &result,
            crate::skill::RunOutput {
                json: plan.json,
                diagnostics: plan.diagnostics,
                receipt_dir: plan.receipt_dir.as_deref(),
                answers_path: plan.answers_path.as_deref(),
                artifacts: &workspace.paths().artifacts(),
            },
        ),
        Err(error) => {
            crate::skill::write_orchestrator_failure(&error, plan.json, "resume_error", 1, None)
        }
    }
}

/// The resume document (`runx.resume.v1`) at `path`, or on stdin for `-`,
/// read under the same bound as a skill's inputs. Nothing is written: the run
/// records what it consumes.
/// The person's answers, typed at their terminal to each request the run
/// waits on. Anywhere else an answers document is given.
fn answer_at_terminal(run_id: &str, workspace: &WorkspaceEnv) -> Result<ResumeDocument, String> {
    use runx_runtime::run_record::{RunRecordError, RunWaits, run_judged, run_standing};
    use std::io::IsTerminal;
    let (standing, judged) = crate::workspace::read_now(workspace, |read| {
        let standing = run_standing(read, workspace.env(), workspace.cwd(), run_id)?;
        let judged = run_judged(read, &standing)?;
        Ok::<_, RunRecordError>((standing, judged))
    })?;
    if let Some(stranded) = &judged.stranded {
        return Err(stranded.why.to_string());
    }
    let waits = standing.waits(&judged);
    let waiting = standing
        .waiting
        .iter()
        .filter(|waited| {
            !judged.answered.contains(waited.address.as_str())
                && runx_runtime::run_record::persons(&waited.request, standing.run.driven)
        })
        .cloned()
        .collect::<Vec<_>>();
    if !waiting.is_empty()
        && waiting.iter().all(|waited| {
            matches!(
                waited.request,
                runx_contracts::ResolutionRequest::Setup { .. }
            )
        })
    {
        return Ok(ResumeDocument::default());
    }
    if waiting.is_empty()
        && !standing.run.driven
        && matches!(
            waits,
            RunWaits::Orphaned | RunWaits::Answered | RunWaits::Until(_) | RunWaits::Turn
        )
    {
        return Ok(ResumeDocument::default());
    }
    if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        return Err(
            "runx resume <run-id> answers at a terminal; elsewhere give it <answers.json|->"
                .to_owned(),
        );
    }
    if waiting.is_empty() {
        return Err(format!("run {run_id} waits on nothing"));
    }
    crate::answer::answer_at_this_terminal(&waiting)
}

fn read_answers(path: &Path, workspace: &WorkspaceEnv) -> Result<ResumeDocument, String> {
    let text = if path == Path::new("-") {
        crate::document_input::read_document_input(
            &crate::document_input::DocumentInputSource::Stdin,
            workspace.env(),
            workspace.cwd(),
        )
    } else {
        crate::document_input::read_operator_document(path)
    }
    .map_err(|error| format!("failed to read resume answers: {error}"))?;
    serde_json::from_str::<ResumeDocument>(&text).map_err(|error| {
        format!(
            "resume answers are not a runx.resume.v1 document: {error}; each entry under answers and approvals carries the request_digest the run reported"
        )
    })
}

fn binding_flag_value(flag: &str, value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err(format!("{flag} requires a non-empty value"));
    }
    Ok(value.to_owned())
}

pub(crate) fn render_skill_resume_command(command: SkillResumeCommand<'_>) -> String {
    let mut parts = vec![
        "runx".to_owned(),
        "resume".to_owned(),
        shell_token(command.run_id),
    ];
    parts.push(shell_token(
        &command
            .answers_path
            .map_or_else(|| "-".into(), Path::to_string_lossy),
    ));
    if let Some(receipt_dir) = command.receipt_dir {
        parts.push("--receipt-dir".to_owned());
        parts.push(shell_token(&receipt_dir.to_string_lossy()));
    }
    parts.join(" ")
}

pub(crate) fn shell_token(value: &str) -> String {
    if value.is_empty() {
        return "''".to_owned();
    }
    if value.chars().all(|character| {
        character.is_ascii_alphanumeric() || matches!(character, '/' | '.' | '_' | '-' | ':' | '@')
    }) {
        return value.to_owned();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn write_resume_failure(message: &str, json: bool, exit_code: u8) -> ExitCode {
    if json {
        return crate::cli_io::write_stdout_code(
            &crate::router::json_failure_output(message, "resume_error"),
            exit_code,
        );
    }
    let _ignored = writeln!(io::stderr(), "runx: {message}");
    ExitCode::from(exit_code)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::Path;

    use super::{SkillResumeCommand, render_skill_resume_command};

    #[test]
    fn confirmation_never_combines_with_answers_or_drive() -> std::io::Result<()> {
        let directory = std::env::current_dir()?;
        let mut args = vec![
            OsString::from("resume"),
            "run_one".into(),
            "--confirm-workspace".into(),
            directory.into_os_string(),
        ];
        assert!(super::parse_resume_plan(&args).is_err());
        args.extend([
            OsString::from("--closure-digest"),
            format!("sha256:{}", "a".repeat(64)).into(),
        ]);
        assert!(super::parse_resume_plan(&args).is_ok());
        for flag in ["--drive", "answers.json"] {
            let mut combined = args.clone();
            combined.push(flag.into());
            assert!(super::parse_resume_plan(&combined).is_err());
        }
        Ok(())
    }

    #[test]
    fn resume_drive_requires_fresh_explicit_consent() -> Result<(), String> {
        let plan = super::parse_resume_plan(
            &[
                "resume",
                "run_123",
                "answers.json",
                "--drive",
                "--drive-rounds=2",
            ]
            .into_iter()
            .map(OsString::from)
            .collect::<Vec<_>>(),
        )?;
        assert_eq!(
            plan.drive,
            runx_runtime::DrivePolicy::Inline {
                max_rounds: Some(2),
            }
        );
        Ok(())
    }

    #[test]
    fn resume_accepts_execution_bindings_without_treating_them_as_answers() -> Result<(), String> {
        let plan = super::parse_resume_plan(
            &[
                "resume",
                "run_123",
                "answers.json",
                "--package-digest=sha256:package",
                "--closure-digest",
                "sha256:closure",
            ]
            .into_iter()
            .map(OsString::from)
            .collect::<Vec<_>>(),
        )?;
        assert_eq!(
            plan.expected_package_digest.as_deref(),
            Some("sha256:package")
        );
        assert_eq!(
            plan.expected_closure_digest.as_deref(),
            Some("sha256:closure")
        );
        Ok(())
    }

    #[test]
    fn resume_command_quotes_operator_supplied_tokens() {
        let command = render_skill_resume_command(SkillResumeCommand {
            run_id: "run abc",
            receipt_dir: Some(Path::new("custom receipts")),
            answers_path: Some(Path::new("my answers.json")),
        });

        assert_eq!(
            command,
            "runx resume 'run abc' 'my answers.json' --receipt-dir 'custom receipts'"
        );
    }

    #[test]
    fn resume_command_uses_safe_defaults_when_metadata_is_missing() {
        let command = render_skill_resume_command(SkillResumeCommand {
            run_id: "rx_123",
            receipt_dir: None,
            answers_path: None,
        });

        assert_eq!(command, "runx resume rx_123 -");
    }
}
