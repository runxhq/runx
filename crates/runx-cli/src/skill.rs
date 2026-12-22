// Module rationale: skill command keeps parse, inspect, entry provenance, and execution wiring together until the native skill UX settles.
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use runx_contracts::{CheckOutcome, JsonObject, JsonValue, Readiness};
use runx_runtime::skill_front::{PreparedEntryProvenance, PreparedSkillRunStatus};
use runx_runtime::{DrivePolicy, OrchestratorError, SkillRunRequest, WorkspaceEnv};

mod environment_readiness;
mod inputs;
mod method_ref;
mod operator_context;
pub(crate) mod output;
mod parser;
pub(crate) use parser::set_run_limit;

use environment_readiness::append_text as append_environment_readiness_text;
pub use inputs::CliInputs;
use inputs::read_input_document;
pub use method_ref::MethodRef;
use operator_context::write_operator_context;
use output::{ResumeHint, run_result_exit_code, write_skill_output};
pub use parser::{CallerContext, parse_skill_plan, parse_skill_plan_with_workspace};
use runx_runtime::registry::resolve::{
    AbsentPins, Holder, RegistryTrustState, ResolvedSkillRef, SkillRefKind, SkillResolverOptions,
    resolve_skill_method_details, resolve_skill_submission,
};

#[derive(Debug, PartialEq)]
pub struct SkillPlan {
    pub action: SkillAction,
    /// The reference, without its `#method`.
    pub skill_path: PathBuf,
    /// The method its `#method` names; with none, the package's
    /// `default_method` or its only method runs.
    pub method: Option<String>,
    pub receipt_dir: Option<PathBuf>,
    pub run_id: Option<String>,
    pub registry: Option<String>,
    pub expected_digest: Option<String>,
    pub expected_package_digest: Option<String>,
    pub expected_closure_digest: Option<String>,
    pub json: bool,
    /// Show everything: the full prepared context before the run, and the
    /// run's context and trace inline in its output.
    pub diagnostics: bool,
    pub inputs: CliInputs,
    pub input_document: Option<crate::document_input::DocumentInputSource>,
    /// The act the invoker states for the run (`--act`).
    pub act: Option<runx_contracts::CallAct>,
    /// The authority the run starts with: the one its host states for this
    /// invocation (`--run-authority`), the saved preset it names once read,
    /// or, given neither, one that only bounds its spend (`--max-spend`).
    pub run_authority: Option<Box<runx_runtime::RunAuthority>>,
    /// The saved authority the run names (`--authority`), which applies
    /// once it's read for the workspace the run is in.
    pub authority: Option<SavedAuthority>,
    /// The caller's context for the run (`--context`).
    pub context: Option<Box<CallerContext>>,
    pub drive: DrivePolicy,
}

/// The saved authority a run starts with, and the money limit `--max-spend`
/// sets on it: the one it names with `--authority`, or, naming none and
/// stating none, its workspace's standing one, if the person saved one.
#[derive(Debug, PartialEq, Eq)]
pub struct SavedAuthority {
    pub name: Option<String>,
    pub max_spend_micro_usd: Option<u64>,
}

#[derive(Debug, PartialEq)]
pub enum SkillAction {
    Inspect,
    Run,
}

/// The package a skill ref names, resolved as `runx skill` resolves it: a
/// path, an installed or bundled skill, or a registry ref fetched with the
/// registry skills its selected method names.
pub(crate) fn resolve_skill_package(
    skill_ref: &Path,
    method: &str,
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Result<PathBuf, String> {
    resolve_skill_method_details(
        skill_ref,
        Some(method),
        cwd,
        SkillResolverOptions {
            env,
            registry: None,
            expected_digest: None,
            absent_pins: AbsentPins::Fail,
            holder: Holder::Project,
        },
    )
    .map(|resolved| resolved.runnable_path)
}

// Function rationale: the top-level command path owns resolve/inspect/run/failure presentation in one explicit dispatch.
pub fn run_native_skill_with_workspace(mut plan: SkillPlan, workspace: &WorkspaceEnv) -> ExitCode {
    // A saved authority applies where the run names it, in a workspace it
    // lists, and the standing one where it names none and states none
    // (authority.md).
    if let Some(saved) = plan.authority.take() {
        let authority = match &saved.name {
            Some(name) => crate::authority::named_authority(name, workspace).map(Some),
            None => crate::authority::standing_authority(workspace),
        };
        match authority.and_then(|authority| {
            parser::limit_run(authority.map(Box::new), saved.max_spend_micro_usd)
        }) {
            Ok(authority) => plan.run_authority = authority,
            Err(error) => return write_skill_failure(&error, plan.json, "skill_error", 1, None),
        }
    }
    // Each path the operator typed names what it names from where they
    // typed it: the package, its inputs and its receipts.
    if !runx_runtime::registry::is_bundled_reference(&plan.skill_path.to_string_lossy())
        && let Some(invoked) = workspace.invoked_path(&plan.skill_path)
    {
        plan.skill_path = invoked;
    }
    plan.input_document = plan
        .input_document
        .take()
        .map(|source| source.typed_in(workspace));
    plan.receipt_dir = plan
        .receipt_dir
        .take()
        .map(|dir| workspace.typed_path(&dir));
    let cwd = workspace.cwd().to_path_buf();
    let env = workspace.env().clone();
    let artifacts = workspace.paths().artifacts();
    let mut submission = match resolve_skill_submission(
        &plan.skill_path,
        plan.method.as_deref(),
        plan.run_id
            .as_deref()
            .filter(|_| plan.action == SkillAction::Run),
        workspace,
        SkillResolverOptions {
            env: &env,
            registry: plan.registry.as_deref(),
            expected_digest: plan.expected_digest.as_deref(),
            // An inspection reports a pin the registry lacks, and adds
            // nothing to the project; a run needs its pins, and adds the skill.
            absent_pins: if plan.action == SkillAction::Inspect {
                AbsentPins::Report
            } else {
                AbsentPins::Fail
            },
            holder: if plan.action == SkillAction::Inspect {
                Holder::Cache
            } else {
                Holder::Project
            },
        },
    ) {
        Ok(skill_path) => skill_path,
        Err(error) => {
            return write_skill_failure(&error.to_string(), plan.json, "skill_error", 1, None);
        }
    };
    let resolved = &mut submission.resolved;
    if let Some(expected_package_digest) = &plan.expected_package_digest {
        resolved.package_digest = Some(expected_package_digest.clone());
    }
    let resolved = &submission.resolved;
    let skill_path = resolved.runnable_path.clone();
    let inputs = match plan.input_document.as_ref() {
        Some(source) => match read_input_document(source, &env, &cwd) {
            Ok(inputs) => inputs,
            Err(error) => {
                return write_skill_failure(
                    &error,
                    plan.json,
                    "input_error",
                    1,
                    entry_provenance(resolved),
                );
            }
        },
        None => match submission.recorded.as_ref().map_or_else(
            || plan.inputs.typed(&skill_path, plan.method.as_deref()),
            |definition| {
                runx_runtime::skill_front::declared_inputs_from_text(definition, &plan.inputs.texts)
                    .map_err(|error| error.to_string())
            },
        ) {
            Ok(inputs) => inputs,
            Err(error) => {
                return write_skill_failure(
                    &error,
                    plan.json,
                    "input_error",
                    1,
                    entry_provenance(resolved),
                );
            }
        },
    };
    if plan.action == SkillAction::Inspect {
        return write_skill_inspection(
            &skill_path,
            &plan,
            (plan.input_document.is_some() || !plan.inputs.is_empty()).then_some(&inputs),
            entry_provenance(resolved),
            &env,
            &cwd,
        );
    }
    // A method the registry sells is bought, not run here (S10): the run is
    // one step that calls it through the reference it was resolved by.
    let purchase = match (
        &resolved.paid_listing,
        &resolved.skill_id,
        &resolved.version,
    ) {
        (Some(_), Some(skill_id), Some(version)) => Some(format!("registry:{skill_id}@{version}")),
        _ => None,
    };
    let ends = if plan.run_id.is_some() {
        crate::runtime::end_with_host()
    } else {
        Ok(())
    };
    if let Err(error) = ends.and_then(|()| crate::runtime::stop_on_terminate()) {
        return write_skill_failure(
            &error,
            plan.json,
            "skill_error",
            1,
            entry_provenance(resolved),
        );
    }
    let resume = ResumeHint {
        receipt_dir: plan.receipt_dir.as_deref(),
        answers_path: None,
    };
    let request = SkillRunRequest {
        current_context: plan
            .context
            .as_ref()
            .map(|context| context.current_context.clone())
            .unwrap_or_default(),
        historical_context: plan
            .context
            .as_ref()
            .map(|context| context.historical_context.clone())
            .unwrap_or_default(),
        run_authority: plan.run_authority.as_deref().cloned(),
        act: plan.act.clone(),
        skill_path,
        receipt_dir: plan.receipt_dir.clone(),
        run_id: plan.run_id.clone(),
        answers: None,
        inputs,
        env,
        cwd,
        drive: plan.drive.clone(),
    };
    let orchestrator = match crate::runtime::local_orchestrator(&request.env) {
        Ok(orchestrator) => orchestrator,
        Err(error) => {
            return write_skill_failure(
                &format!("failed to initialize runtime effects: {error}"),
                plan.json,
                "skill_error",
                1,
                entry_provenance(resolved),
            );
        }
    };
    let bound_execution =
        plan.expected_package_digest.is_some() && plan.expected_closure_digest.is_some();
    let result = if let Some(purchase) = &purchase {
        orchestrator.buy_skill(&request, purchase, plan.method.as_deref())
    } else if bound_execution {
        orchestrator.run_skill_with_binding(
            &request,
            plan.method.as_deref(),
            plan.expected_package_digest.as_deref(),
            plan.expected_closure_digest.as_deref(),
        )
    } else {
        let mut prepared = match orchestrator.prepare_submission(
            request,
            plan.method.as_deref(),
            prepared_entry_provenance(resolved, plan.expected_closure_digest.as_deref()),
            &submission,
        ) {
            Ok(prepared) => prepared,
            Err(error) => {
                return write_orchestrator_failure(
                    &error,
                    plan.json,
                    "skill_error",
                    1,
                    entry_provenance(resolved),
                );
            }
        };
        // Operator context is written to stderr, so it never pollutes a
        // --json stdout payload; every invocation gets the same preflight facts.
        if let Err(error) = write_operator_context(prepared.report(), plan.diagnostics) {
            return write_skill_failure(
                &error,
                plan.json,
                "skill_error",
                1,
                entry_provenance(resolved),
            );
        }
        if prepared.report().status == PreparedSkillRunStatus::Blocked {
            let report = prepared.report();
            let message = report
                .blocked_reason
                .as_deref()
                .unwrap_or("operator context preparation blocked");
            let detail = report.refusal_receipt_id.as_ref().map(|receipt_id| {
                JsonObject::from([
                    (
                        "receipt_id".to_owned(),
                        JsonValue::String(receipt_id.clone()),
                    ),
                    (
                        "prepared_context_digest".to_owned(),
                        JsonValue::String(report.digest.clone()),
                    ),
                ])
            });
            return write_skill_failure_with_detail(
                message,
                plan.json,
                "operator_context_blocked",
                1,
                entry_provenance(resolved),
                detail,
                None,
            );
        }
        if let Err(error) = prepared.bind_context() {
            return write_skill_failure(
                &error.to_string(),
                plan.json,
                "operator_context_admission_error",
                1,
                entry_provenance(resolved),
            );
        }
        orchestrator.run_prepared_skill(&prepared)
    };
    match result {
        Ok(mut result) => {
            attach_entry_provenance(&mut result.output, resolved);
            write_run_result(
                &result,
                RunOutput {
                    json: plan.json,
                    diagnostics: plan.diagnostics,
                    receipt_dir: resume.receipt_dir,
                    answers_path: resume.answers_path,
                    artifacts: &artifacts,
                },
            )
        }
        Err(error) => write_orchestrator_failure(
            &error,
            plan.json,
            "skill_error",
            1,
            entry_provenance(resolved),
        ),
    }
}

/// How a run's result is written.
pub(crate) struct RunOutput<'a> {
    pub(crate) json: bool,
    pub(crate) diagnostics: bool,
    pub(crate) receipt_dir: Option<&'a Path>,
    pub(crate) answers_path: Option<&'a Path>,
    pub(crate) artifacts: &'a Path,
}

/// Write a run's result: sealed, or the requests it waits on and how to
/// resume it.
pub(crate) fn write_run_result(
    result: &runx_runtime::RunResult,
    output: RunOutput<'_>,
) -> ExitCode {
    write_skill_output(
        &result.output,
        output.json,
        run_result_exit_code(result),
        ResumeHint {
            receipt_dir: output.receipt_dir,
            answers_path: output.answers_path,
        },
        output.artifacts,
        output.diagnostics,
    )
}

fn prepared_entry_provenance(
    resolved: &ResolvedSkillRef,
    closure_digest: Option<&str>,
) -> PreparedEntryProvenance {
    PreparedEntryProvenance {
        kind: match resolved.kind {
            SkillRefKind::ExplicitPath => "explicit_path",
            SkillRefKind::WorkspaceLocal => "workspace_local",
            SkillRefKind::Installed => "installed",
            SkillRefKind::Bundled => "bundled",
            SkillRefKind::Registry => "registry",
        }
        .to_owned(),
        reference: resolved.skill_id.clone(),
        source: resolved.registry_source.clone().unwrap_or_else(|| {
            if resolved.kind == SkillRefKind::Bundled {
                "bundled:runx".to_owned()
            } else {
                "local-path".to_owned()
            }
        }),
        source_label: resolved.registry_source_digest.clone().unwrap_or_else(|| {
            if resolved.kind == SkillRefKind::Bundled {
                "Bundled runx core".to_owned()
            } else {
                resolved.runnable_path.to_string_lossy().into_owned()
            }
        }),
        skill_id: resolved.skill_id.clone(),
        version: resolved.version.clone(),
        digest: resolved.digest.clone(),
        package_digest: resolved.package_digest.clone(),
        closure_digest: closure_digest.map(str::to_owned),
        trust_tier: resolved.trust_tier.clone(),
    }
}

fn write_skill_inspection(
    skill_path: &Path,
    plan: &SkillPlan,
    inputs: Option<&JsonObject>,
    provenance: Option<JsonObject>,
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> ExitCode {
    match inspect_skill(
        skill_path,
        plan.method.as_deref(),
        inputs,
        provenance,
        plan.run_authority.as_deref(),
        env,
        cwd,
    ) {
        Ok((value, _)) if plan.json => crate::cli_io::write_stdout_code(
            &format!(
                "{}\n",
                serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_owned())
            ),
            0,
        ),
        Ok((value, readiness)) => write_inspection_text(&value, &readiness, &plan.skill_path),
        Err(message) => write_skill_failure(&message, plan.json, "skill_error", 1, None),
    }
}

/// The skill's inspection with its readiness here, and where it came from.
fn inspect_skill(
    skill_path: &Path,
    selected_method: Option<&str>,
    inputs: Option<&JsonObject>,
    provenance: Option<JsonObject>,
    authority: Option<&runx_runtime::RunAuthority>,
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Result<(JsonValue, Vec<Readiness>), String> {
    let mut inspection = runx_runtime::inspect_skill_readiness(
        skill_path,
        selected_method,
        inputs,
        authority,
        env,
        cwd,
    )
    .map_err(|error| error.to_string())?;
    inspection.entry_provenance = provenance;
    let readiness = inspection.connector_readiness.clone();
    let value = JsonValue::from_serialize(&inspection).map_err(|error| error.to_string())?;
    Ok((value, readiness))
}

// Function rationale: text rendering mirrors the inspect JSON shape and is kept adjacent to avoid presentation drift.
fn write_inspection_text(value: &JsonValue, readiness: &[Readiness], reference: &Path) -> ExitCode {
    let Some(object) = value.as_object() else {
        return crate::cli_io::write_stdout_code("{}\n", 0);
    };
    let reference = reference.display();
    let mut out = String::new();
    out.push_str(&format!(
        "skill: {}\n",
        object_string(object, "name").unwrap_or("<unnamed>")
    ));
    if let Some(description) = object_string(object, "description") {
        out.push_str(&format!("description: {description}\n"));
    }
    if let Some(version) = object_string(object, "version") {
        out.push_str(&format!("version: {version}\n"));
    }
    if let Some(method) = object.get("method").and_then(JsonValue::as_object) {
        let name = object_string(method, "name").unwrap_or("<unknown>");
        out.push_str(&format!("method: {name}\n"));
        if let Some(readiness) = object.get("readiness").and_then(JsonValue::as_object)
            && let Some(status) = object_string(readiness, "status")
        {
            out.push_str(&format!("readiness: {status}\n"));
        }
        out.extend(readiness.iter().map(readiness_line));
        append_environment_readiness_text(&mut out, object);
        if let Some(inputs) = method.get("inputs").and_then(JsonValue::as_array)
            && !inputs.is_empty()
        {
            out.push_str("inputs:\n");
            for input in inputs {
                if let Some(input) = input.as_object() {
                    let name = object_string(input, "name").unwrap_or("<unknown>");
                    let kind = object_string(input, "type").unwrap_or("json");
                    let required = input
                        .get("required")
                        .and_then(JsonValue::as_bool)
                        .unwrap_or(false);
                    let marker = if required { "required" } else { "optional" };
                    out.push_str(&format!("  - {name}: {kind} ({marker})\n"));
                }
            }
        }
        if let Some(outputs) = method.get("outputs").and_then(JsonValue::as_array)
            && !outputs.is_empty()
        {
            out.push_str("outputs:\n");
            for output in outputs {
                if let Some(output) = output.as_object() {
                    let name = object_string(output, "name").unwrap_or("<unknown>");
                    let kind = object_string(output, "type").unwrap_or("json");
                    out.push_str(&format!("  - {name}: {kind}\n"));
                }
            }
        }
        if let Some(examples) = object.get("examples").and_then(JsonValue::as_array)
            && !examples.is_empty()
        {
            out.push_str("examples:\n");
            for example in examples {
                if let Some(example) = example.as_str() {
                    out.push_str(&format!("  - {example}\n"));
                }
            }
        }
        if let Some(resume) = object.get("resume").and_then(JsonValue::as_object)
            && resume
                .get("may_pause")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false)
        {
            out.push_str(&format!(
                "resume: {}\n",
                object_string(resume, "command").unwrap_or("runx resume <run-id> -")
            ));
        }
        out.push_str(&format!("run: runx skill {reference}#{name}\n"));
    } else if let Some(methods) = object.get("methods").and_then(JsonValue::as_array) {
        out.push_str("methods:\n");
        for method in methods {
            if let Some(method) = method.as_str() {
                out.push_str(&format!("  - {method}\n"));
            }
        }
        out.push_str(&format!("next: runx skill {reference}#<method>\n"));
    }
    crate::cli_io::write_stdout_code(&out, 0)
}

fn object_string<'a>(object: &'a JsonObject, key: &str) -> Option<&'a str> {
    object.get(key).and_then(JsonValue::as_str)
}

fn attach_entry_provenance(output: &mut JsonValue, resolved: &ResolvedSkillRef) {
    let Some(provenance) = entry_provenance(resolved) else {
        return;
    };
    let JsonValue::Object(object) = output else {
        return;
    };
    object.insert("entry_provenance".to_owned(), JsonValue::Object(provenance));
}

fn entry_provenance(resolved: &ResolvedSkillRef) -> Option<JsonObject> {
    resolved.skill_id.as_ref()?;
    let JsonValue::Object(mut provenance) =
        JsonValue::from_serialize(&prepared_entry_provenance(resolved, None)).ok()?
    else {
        return None;
    };
    insert_optional(
        &mut provenance,
        "profile_digest",
        resolved.profile_digest.as_ref(),
    );
    insert_optional(
        &mut provenance,
        "registry_source",
        resolved.registry_source.as_ref(),
    );
    insert_optional(
        &mut provenance,
        "registry_source_digest",
        resolved.registry_source_digest.as_ref(),
    );
    insert_optional(
        &mut provenance,
        "registry_key_id",
        resolved.registry_key_id.as_ref(),
    );
    if let Some(unread) = resolved
        .newest_unread
        .as_ref()
        .and_then(|unread| JsonValue::from_serialize(unread).ok())
    {
        provenance.insert("newest_unread".to_owned(), unread);
    }
    if matches!(
        resolved.trust_state.as_ref(),
        Some(RegistryTrustState::Trusted)
    ) {
        provenance.insert(
            "trust_state".to_owned(),
            JsonValue::String("trusted".to_owned()),
        );
    }
    Some(provenance)
}

fn insert_optional(object: &mut JsonObject, key: &str, value: Option<&String>) {
    if let Some(value) = value {
        object.insert(key.to_owned(), JsonValue::String(value.clone()));
    }
}

fn write_skill_failure(
    message: &str,
    json: bool,
    code: &str,
    exit_code: u8,
    provenance: Option<JsonObject>,
) -> ExitCode {
    write_skill_failure_with_detail(message, json, code, exit_code, provenance, None, None)
}

pub(crate) fn write_orchestrator_failure(
    error: &OrchestratorError,
    json: bool,
    code: &str,
    exit_code: u8,
    provenance: Option<JsonObject>,
) -> ExitCode {
    write_skill_failure_with_detail(
        &error.to_string(),
        json,
        code,
        exit_code,
        provenance,
        input_contract_detail(error),
        error.run_id(),
    )
}

fn write_skill_failure_with_detail(
    message: &str,
    json: bool,
    code: &str,
    exit_code: u8,
    provenance: Option<JsonObject>,
    detail: Option<JsonObject>,
    run_id: Option<&str>,
) -> ExitCode {
    if json {
        let output = skill_json_failure_output(message, code, provenance, detail, run_id);
        return crate::cli_io::write_stdout_code(&output, exit_code);
    }
    let _ignored = writeln!(io::stderr(), "runx: {message}");
    ExitCode::from(exit_code)
}

fn input_contract_detail(error: &OrchestratorError) -> Option<JsonObject> {
    let (runtime, receipt_id) = match error {
        OrchestratorError::SkillRun(
            runx_runtime::execution::skill_front::SkillRunError::PreflightRefused {
                source,
                receipt_id,
            },
        ) => (source.as_ref(), Some(receipt_id)),
        OrchestratorError::SkillRun(error) => (error.runtime_error()?, None),
        OrchestratorError::Runtime(runtime) => (runtime, None),
        _ => return None,
    };
    let runx_runtime::RuntimeError::InputContract {
        declared_by,
        input,
        path,
        accepted_schema,
        ..
    } = runtime
    else {
        return None;
    };
    let mut detail = JsonObject::from([
        (
            "declared_by".to_owned(),
            JsonValue::String((*declared_by).to_owned()),
        ),
        ("input".to_owned(), JsonValue::String(input.clone())),
        ("path".to_owned(), JsonValue::String(path.clone())),
        (
            "accepted_schema".to_owned(),
            accepted_schema.as_ref().clone(),
        ),
    ]);
    if let Some(receipt_id) = receipt_id {
        detail.insert(
            "receipt_id".to_owned(),
            JsonValue::String(receipt_id.clone()),
        );
    }
    Some(detail)
}

fn skill_json_failure_output(
    message: &str,
    code: &str,
    provenance: Option<JsonObject>,
    detail: Option<JsonObject>,
    run_id: Option<&str>,
) -> String {
    let mut error = JsonObject::new();
    error.insert("message".to_owned(), JsonValue::String(message.to_owned()));
    error.insert("code".to_owned(), JsonValue::String(code.to_owned()));
    if let Some(detail) = detail {
        error.extend(detail);
    }
    let mut output = JsonObject::new();
    output.insert("status".to_owned(), JsonValue::String("failure".to_owned()));
    output.insert("error".to_owned(), JsonValue::Object(error));
    if let Some(run_id) = run_id {
        output.insert("run_id".to_owned(), JsonValue::String(run_id.to_owned()));
    }
    if let Some(provenance) = provenance {
        output.insert("entry_provenance".to_owned(), JsonValue::Object(provenance));
    }
    serde_json::to_string_pretty(&JsonValue::Object(output))
        .map(|json| format!("{json}\n"))
        .unwrap_or_else(|_| crate::router::json_failure_output(message, code))
}

/// Integer micro-USD as dollars: 5000 is `$0.005`.
fn usd(micro: u64) -> String {
    let cents = format!("{:06}", micro % 1_000_000);
    let cents = cents.trim_end_matches('0');
    if cents.is_empty() {
        format!("${}", micro / 1_000_000)
    } else {
        format!("${}.{cents:0<2}", micro / 1_000_000)
    }
}

/// Each requirement's lines, with a consent several operations share
/// offered once: under the first of them, and each after it set up with that
/// one.
pub(crate) fn setup_lines(
    requirements: &[runx_contracts::SetupRequirement],
    scope: &serde_json::Value,
    receipt_dir: Option<&std::path::Path>,
) -> Vec<String> {
    let mut offered = Vec::<(&runx_contracts::admission::ConnectorSetupRequirement, &str)>::new();
    requirements
        .iter()
        .map(|requirement| {
            if let runx_contracts::SetupRequirement::Connector { readiness } = requirement
                && let Some(setup) = &readiness.setup
            {
                if let Some((_, first)) = offered.iter().find(|(shown, _)| *shown == setup) {
                    return format!("{}  set up with {first} above\n", readiness_line(readiness));
                }
                offered.push((setup, readiness.operation.as_str()));
            }
            setup_line(requirement, scope, receipt_dir)
        })
        .collect()
}

pub(crate) fn setup_line(
    requirement: &runx_contracts::SetupRequirement,
    scope: &serde_json::Value,
    receipt_dir: Option<&std::path::Path>,
) -> String {
    match requirement {
        runx_contracts::SetupRequirement::Connector { readiness } => {
            use crate::resume::shell_token;
            use runx_contracts::admission::ConnectorSetupChoice;
            let mut line = readiness_line(readiness);
            let Some(needed) = &readiness.setup else {
                return line;
            };
            let mut args = scope.clone();
            args["binding"] = serde_json::json!(needed.binding);
            args["uses"] = serde_json::json!(needed.uses);
            args["skill_scope"] = serde_json::json!(needed.skill_scope);
            args["scopes"] = serde_json::json!(needed.scopes);
            args["target"] = serde_json::json!(needed.target);
            let prefix = receipt_dir.map_or_else(String::new, |path| {
                format!("RUNX_RECEIPT_DIR={} ", shell_token(&path.to_string_lossy()))
            });
            let mut append_action = |label: &str, action: serde_json::Value| {
                args["action"] = action;
                line.push_str(&format!(
                    "  {label}\n  printf '%s\\n' {} | {prefix}runx connector setup --json\n",
                    shell_token(&args.to_string()),
                ));
            };
            for instance in &needed.instances {
                append_action(
                    &format!(
                        "Use {}",
                        instance.account.as_ref().unwrap_or(&instance.principal)
                    ),
                    serde_json::json!({"kind":"select_instance","instance_id":instance.instance_id}),
                );
            }
            // A key the host already stores for the connector is offered by its name, ready to bind.
            if let Some(credential) = needed.choices.iter().find_map(|choice| match choice {
                ConnectorSetupChoice::BindCredential { credential, .. } => Some(credential),
                _ => None,
            }) {
                for secret in &needed.stored {
                    append_action(
                        &format!("Use the key stored as {secret}"),
                        serde_json::json!({"kind":"bind_secret","credential":credential,"secret":secret}),
                    );
                }
            }
            for choice in &needed.choices {
                let (label, action) = match choice {
                    ConnectorSetupChoice::RestoreHostedGrant { grant_id } => (
                        "Restore the credential on the original grant, then recheck it.",
                        serde_json::json!({"kind":"select_hosted_grant","grant_id":grant_id}),
                    ),
                    ConnectorSetupChoice::ConfirmLocalSession => (
                        "Confirm the local provider session.",
                        serde_json::json!({"kind":"confirm_local_session"}),
                    ),
                    ConnectorSetupChoice::BindCredential { credential, .. } => (
                        "Enter the credential with runx secret set, then replace SECRET_NAME with its stored name.",
                        serde_json::json!({"kind":"bind_secret","credential":credential,"secret":"SECRET_NAME"}),
                    ),
                    ConnectorSetupChoice::Connect => (
                        "Open the authorization URL returned by this command and consent there; this runx keeps the connection. Apply finish_connect with the returned session_id after consenting.",
                        serde_json::json!({"kind":"connect"}),
                    ),
                    ConnectorSetupChoice::BeginConnect { credential } => (
                        "Open the authorization URL returned by this command. Apply finish_connect with the returned session_id after authorizing.",
                        if credential.is_some() {
                            serde_json::json!({"kind":"begin_connect","secret":"SECRET_NAME"})
                        } else {
                            serde_json::json!({"kind":"begin_connect"})
                        },
                    ),
                };
                append_action(label, action);
            }
            if let Some(fields) = needed
                .parameters
                .as_ref()
                .and_then(|schema| schema.get("required"))
            {
                let fields = serde_json::to_string(fields).unwrap_or_default();
                line.push_str(&format!(
                    "  Add the required fields to the action's parameters object: {fields}\n"
                ));
            }
            line
        }
        runx_contracts::SetupRequirement::WorkspaceFile { path, guidance, .. } => {
            format!("Required workspace file `{path}`. {guidance}\n")
        }
        runx_contracts::SetupRequirement::SkillRecord {
            key,
            guidance,
            configure,
            ..
        } => {
            use crate::resume::shell_token;
            let inputs = serde_json::to_string(&configure.inputs).unwrap_or_default();
            let command = if let Some(name) = &configure.loop_name {
                format!(
                    "runx run {} {} --inputs {}",
                    shell_token(name),
                    shell_token(configure.method.as_str()),
                    shell_token(&inputs),
                )
            } else {
                format!(
                    "runx skill {} --inputs {}",
                    shell_token(&format!("{}#{}", configure.skill_scope, configure.method)),
                    shell_token(&inputs),
                )
            };
            format!(
                "Set up `{key}`. {guidance}\n  Fill in the configuration inputs in this command.\n  {command}\n"
            )
        }
        runx_contracts::SetupRequirement::Model { guidance } => {
            format!("Model setup needed. {guidance}\n")
        }
        runx_contracts::SetupRequirement::Environment { variables, .. } => format!(
            "Set the required variables in the runx host environment: {}\n",
            variables.join(", ")
        ),
        // Any one of a slot's connectors answers it: each is offered as its
        // own connection would be.
        runx_contracts::SetupRequirement::Slot {
            slot,
            operation,
            choices,
            ..
        } => {
            let mut lines = format!("Connect any one of these for {slot} ({operation}):\n");
            for choice in choices {
                lines.push_str(&setup_line(
                    &runx_contracts::SetupRequirement::Connector {
                        readiness: Box::new(choice.clone()),
                    },
                    scope,
                    receipt_dir,
                ));
            }
            lines
        }
    }
}

/// One required operation: where it would run, what it costs and what it
/// still needs.
pub(crate) fn readiness_line(readiness: &Readiness) -> String {
    let blocker = readiness
        .reasons
        .iter()
        .find(|reason| reason.outcome == CheckOutcome::Fail)
        .map(|reason| reason.detail.as_str());
    let price = readiness
        .cost
        .as_ref()
        .map_or_else(String::new, |cost| match cost.usd_micro {
            Some(quote) => format!(", {} per {}", usd(quote), cost.per.as_str()),
            None => format!(", metered per {}; USD quote unknown", cost.per.as_str()),
        });
    let approval = readiness.reasons.iter().find(|reason| {
        reason.check == runx_contracts::AdmissionCheck::Approval
            && reason.outcome == CheckOutcome::Required
    });
    format!(
        "connector: {}/{} ({}{price}{})\n",
        readiness
            .connector
            .as_ref()
            .map_or(readiness.requirement.as_str(), |connector| connector
                .as_str()),
        readiness.operation,
        readiness
            .instance_id
            .as_ref()
            .map_or("no instance", |instance| instance.as_str()),
        match (readiness.ready, blocker) {
            (true, _) => approval.map_or_else(
                || ", ready".to_owned(),
                |reason| format!(", ready; {}", reason.detail)
            ),
            (false, Some(detail)) => format!(", {detail}"),
            (false, None) => ", not ready".to_owned(),
        }
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_price_reads_as_dollars() {
        for (micro, dollars) in [
            (5_000, "$0.005"),
            (26_000, "$0.026"),
            (10, "$0.00001"),
            (0, "$0"),
            (1_000_000, "$1"),
            (1_500_000, "$1.50"),
            (2_010_000, "$2.01"),
        ] {
            assert_eq!(super::usd(micro), dollars, "{micro}");
        }
    }
}
