use std::io::Write;
use std::process::ExitCode;

use super::ExportReport;

pub(super) fn write_report(report: &ExportReport, json: bool) -> ExitCode {
    let output = if json {
        match serde_json::to_string_pretty(report) {
            Ok(value) => value,
            Err(error) => {
                let _ignored = writeln!(
                    std::io::stderr(),
                    "runx: failed to serialize export report: {error}"
                );
                return ExitCode::from(1);
            }
        }
    } else {
        human_report(report)
    };
    let mut stdout = std::io::stdout().lock();
    if writeln!(stdout, "{output}").is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn human_report(report: &ExportReport) -> String {
    let server = &report.server;
    let approval = &report.approval;
    let mut lines = vec![format!("runx export {} {}", report.target, report.scope)];
    lines.push(if server.registered {
        format!(
            "registered runx's server {}; start a new session of the host to load it",
            server.name
        )
    } else {
        format!(
            "register runx's server {} with: {}",
            server.name, server.command
        )
    });
    lines.push(if approval.added {
        format!("approved its tools in {}: {}", approval.file, approval.rule)
    } else {
        format!(
            "its tools' approval in {} is yours, and stays as you set it",
            approval.file
        )
    });
    if !report.removed.is_empty() {
        lines.push(format!(
            "removed {} file(s) an earlier export wrote:",
            report.removed.len()
        ));
        for removed in &report.removed {
            lines.push(format!("- {removed}"));
        }
    }
    lines.join("\n")
}
