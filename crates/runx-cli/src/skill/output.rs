use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

use runx_contracts::{ArtifactLabels, JsonObject, JsonValue, RunOutcome};

#[cfg(test)]
use runx_runtime::read_json_artifact;

const MAX_COMPACT_OUTPUT_BYTES: usize = 16 * 1024;
const MAX_COMPACT_SUMMARY_CHARS: usize = 512;

pub(super) fn write_skill_output(
    value: &JsonValue,
    json: bool,
    exit_code: ExitCode,
    resume: ResumeHint<'_>,
    artifacts: &Path,
    diagnostics: bool,
) -> ExitCode {
    if !json {
        return write_text_with_exit(value, exit_code, resume);
    }
    write_json_with_exit(value, exit_code, artifacts, diagnostics)
}

#[derive(Clone, Copy)]
pub(super) struct ResumeHint<'a> {
    pub(super) receipt_dir: Option<&'a Path>,
    pub(super) answers_path: Option<&'a Path>,
}

pub(super) fn run_result_exit_code(
    result: &runx_runtime::execution::orchestrator::RunResult,
) -> ExitCode {
    if let Some(outcome) = result.outcome {
        run_outcome_exit_code(outcome)
    } else if result.status == runx_runtime::execution::orchestrator::RunStatus::Accepted {
        ExitCode::SUCCESS
    } else if result.needs_resolution() {
        ExitCode::from(2)
    } else {
        ExitCode::from(1)
    }
}

fn run_outcome_exit_code(outcome: RunOutcome) -> ExitCode {
    match outcome {
        RunOutcome::Completed => ExitCode::SUCCESS,
        RunOutcome::Deferred => ExitCode::from(2),
        RunOutcome::Superseded
        | RunOutcome::Declined
        | RunOutcome::Blocked
        | RunOutcome::Failed
        | RunOutcome::Killed
        | RunOutcome::TimedOut => ExitCode::from(1),
    }
}

fn write_json_with_exit(
    value: &JsonValue,
    exit_code: ExitCode,
    artifacts: &Path,
    diagnostics: bool,
) -> ExitCode {
    match serialize_json_output(value, artifacts, diagnostics) {
        Ok(json) => {
            let mut stdout = io::stdout().lock();
            let result = stdout
                .write_all(json.as_bytes())
                .and_then(|_| stdout.write_all(b"\n"));
            match result {
                Ok(()) => exit_code,
                Err(_) => ExitCode::from(1),
            }
        }
        Err(error) => {
            let _ignored = writeln!(
                io::stderr(),
                "runx: failed to serialize skill result: {error}"
            );
            ExitCode::from(1)
        }
    }
}

fn serialize_json_output(
    value: &JsonValue,
    artifacts: &Path,
    diagnostics: bool,
) -> Result<String, String> {
    let projected;
    let output = if diagnostics {
        value
    } else {
        projected = compact_json_output(value, artifacts)?;
        &projected
    };
    let wire = serde_json::to_string(output).map_err(|error| error.to_string())?;
    if output.as_object().is_some() {
        serde_json::from_str::<runx_contracts::SkillOutput>(&wire)
            .map_err(|error| format!("invalid native skill output envelope: {error}"))?;
    }
    Ok(wire)
}

fn compact_json_output(value: &JsonValue, artifacts: &Path) -> Result<JsonValue, String> {
    let JsonValue::Object(object) = value else {
        return Ok(value.clone());
    };

    let mut object = object.clone();

    let run_id = object_string(&object, "run_id")
        .unwrap_or("unbound-run")
        .to_owned();
    let mut diagnostic_payload = JsonObject::new();
    for key in ["context", "trace"] {
        if let Some(value) = object.shift_remove(key) {
            diagnostic_payload.insert(key.to_owned(), value);
        }
    }
    if !diagnostic_payload.is_empty() {
        let reference = persist(
            artifacts,
            &run_id,
            "diagnostics",
            "execution",
            &JsonValue::Object(diagnostic_payload),
        )?;
        object.insert("diagnostics_artifact".to_owned(), reference.clone());
        append_artifacts(&mut object, vec![reference]);
    }
    if let Some(requests) = object.get("requests").and_then(JsonValue::as_array) {
        let mut request_summaries = Vec::with_capacity(requests.len());
        let mut refs = Vec::with_capacity(requests.len());
        for request in requests {
            let reference = persist_request(
                artifacts,
                &run_id,
                request_id(request).unwrap_or("request"),
                request,
            )?;
            refs.push(reference.clone());
            request_summaries.push(compact_request(request, reference));
        }
        object.insert("requests".to_owned(), JsonValue::Array(request_summaries));
        append_artifacts(&mut object, refs);
    }
    insert_next_command(&mut object);

    if fits_compact_output(&object)? {
        return Ok(JsonValue::Object(object));
    }

    let result_reference = if let Some(result) = object.get("result") {
        let reference = persist(artifacts, &run_id, "results", "result", result)?;
        let schema = result_schema(result).to_owned();
        object.insert(
            "result".to_owned(),
            JsonValue::Object(JsonObject::from([
                ("schema".to_owned(), JsonValue::String(schema)),
                ("artifact".to_owned(), reference.clone()),
            ])),
        );
        append_artifacts(&mut object, vec![reference.clone()]);
        Some(reference)
    } else {
        None
    };

    if fits_compact_output(&object)? {
        return Ok(JsonValue::Object(object));
    }

    let request_set_reference = object
        .get("requests")
        .filter(|value| {
            value
                .as_array()
                .is_some_and(|requests| !requests.is_empty())
        })
        .map(|requests| persist(artifacts, &run_id, "requests", "request-set", requests))
        .transpose()?;
    if let Some(reference) = &request_set_reference {
        object.insert("requests".to_owned(), JsonValue::Array(Vec::new()));
        object.insert("request_set_artifact".to_owned(), reference.clone());
    }

    if fits_compact_output(&object)? {
        return Ok(JsonValue::Object(object));
    }

    let full_output_reference = persist(artifacts, &run_id, "diagnostics", "full-output", value)?;
    let mut minimal = compact_identity(&object);
    if let Some(result) = object.get("result") {
        minimal.insert("result".to_owned(), result.clone());
    } else if let Some(reference) = result_reference {
        minimal.insert(
            "result".to_owned(),
            JsonValue::Object(JsonObject::from([("artifact".to_owned(), reference)])),
        );
    }
    minimal.insert("requests".to_owned(), JsonValue::Array(Vec::new()));
    if let Some(reference) = request_set_reference {
        minimal.insert("request_set_artifact".to_owned(), reference);
    }
    if let Some(next) = object.get("next") {
        minimal.insert("next".to_owned(), next.clone());
    }
    minimal.insert(
        "artifacts".to_owned(),
        JsonValue::Array(vec![full_output_reference]),
    );
    let minimal = JsonValue::Object(minimal);
    if !fits_compact_output(&minimal)? {
        return Err("compact skill result exceeded the 16 KiB envelope bound".to_owned());
    }
    Ok(minimal)
}

/// Retain `value` as a project artifact of run `run_id`, and give its
/// descriptor. It is `local_only` when any artifact in it is.
fn persist(
    artifacts: &Path,
    run_id: &str,
    kind: &str,
    label: &str,
    value: &JsonValue,
) -> Result<JsonValue, String> {
    let artifact = runx_runtime::persist_json_artifact(
        artifacts,
        run_id,
        kind,
        label,
        value,
        ArtifactLabels::of_value(value),
    )?;
    JsonValue::from_serialize(&artifact).map_err(|error| error.to_string())
}

/// Retain one pending request as the bytes its digest is of, so a host that
/// reads the file can check what it read against `request_digest`. Those
/// bytes are canonical JSON: a request's digest never depends on the order a
/// copy of it holds its fields in.
fn persist_request(
    artifacts: &Path,
    run_id: &str,
    label: &str,
    request: &JsonValue,
) -> Result<JsonValue, String> {
    let artifact = runx_runtime::persist_canonical_json_artifact(
        artifacts,
        run_id,
        "requests",
        label,
        request,
        ArtifactLabels::of_value(request),
    )?;
    JsonValue::from_serialize(&artifact).map_err(|error| error.to_string())
}

/// The digest an answer to `request` binds to, as the run record keeps it.
fn request_digest(request: &JsonValue) -> Option<String> {
    runx_contracts::canonical_digest(request).ok()
}

fn compact_request(request: &JsonValue, artifact: JsonValue) -> JsonValue {
    let mut summary = JsonObject::new();
    if let Some(digest) = request_digest(request) {
        summary.insert("request_digest".to_owned(), JsonValue::String(digest));
    }
    if let Some(id) = request_id(request) {
        summary.insert("id".to_owned(), JsonValue::String(id.to_owned()));
    }
    if let Some(kind) = request
        .as_object()
        .and_then(|request| object_string(request, "kind"))
    {
        summary.insert("kind".to_owned(), JsonValue::String(kind.to_owned()));
    }
    let invocation = request
        .as_object()
        .and_then(|request| request.get("invocation"))
        .and_then(JsonValue::as_object);
    if let Some(allowance) = invocation.and_then(|invocation| invocation.get("allowance")) {
        summary.insert("allowance".to_owned(), allowance.clone());
    }
    if let Some(output) = invocation
        .and_then(|invocation| invocation.get("envelope"))
        .and_then(JsonValue::as_object)
        .and_then(|envelope| envelope.get("output"))
    {
        if let Ok(digest) = runx_contracts::canonical_digest(output) {
            summary.insert("output_digest".to_owned(), JsonValue::String(digest));
        }
        if let Some(schema) = output
            .as_object()
            .and_then(|output| object_string(output, "schema"))
        {
            summary.insert(
                "output_schema".to_owned(),
                JsonValue::String(schema.to_owned()),
            );
        }
    }
    summary.insert("artifact".to_owned(), artifact);
    JsonValue::Object(summary)
}

fn insert_next_command(object: &mut JsonObject) {
    let status = object_string(object, "status");
    if !matches!(
        status,
        Some("needs_agent" | "needs_approval" | "needs_setup")
    ) {
        return;
    }
    if let Some(run_id) = object_string(object, "run_id") {
        let next = format!(
            "runx resume {}{} --json",
            crate::resume::shell_token(run_id),
            if status == Some("needs_setup") {
                ""
            } else {
                " -"
            }
        );
        object.insert("next".to_owned(), JsonValue::String(next));
    }
}

fn request_id(request: &JsonValue) -> Option<&str> {
    request
        .as_object()
        .and_then(|request| object_string(request, "id"))
}

fn result_schema(result: &JsonValue) -> &str {
    result
        .as_object()
        .and_then(|result| {
            object_string(result, "packet").or_else(|| object_string(result, "schema"))
        })
        .unwrap_or("runx.untyped_result.v1")
}

fn append_artifacts(object: &mut JsonObject, refs: Vec<JsonValue>) {
    let entry = object.get_or_insert_with("artifacts".to_owned(), || JsonValue::Array(Vec::new()));
    if let JsonValue::Array(existing) = entry {
        existing.extend(refs);
    }
}

fn compact_identity(object: &JsonObject) -> JsonObject {
    let mut minimal = JsonObject::new();
    for key in [
        "schema",
        "status",
        "outcome",
        "seal_reason",
        "skill_name",
        "method",
        "run_id",
        "receipt_id",
    ] {
        if let Some(value) = object.get(key) {
            minimal.insert(key.to_owned(), compact_scalar(value));
        }
    }
    minimal
}

fn compact_scalar(value: &JsonValue) -> JsonValue {
    match value {
        JsonValue::String(value) => JsonValue::String(truncate_chars(value)),
        value => value.clone(),
    }
}

fn truncate_chars(value: &str) -> String {
    if value.chars().count() <= MAX_COMPACT_SUMMARY_CHARS {
        return value.to_owned();
    }
    let mut truncated = value
        .chars()
        .take(MAX_COMPACT_SUMMARY_CHARS.saturating_sub(1))
        .collect::<String>();
    truncated.push('…');
    truncated
}

/// Stop serializing as soon as the compact wire envelope is full.
fn fits_compact_output(value: &impl serde::Serialize) -> Result<bool, String> {
    let mut buffer = [0_u8; MAX_COMPACT_OUTPUT_BYTES];
    match serde_json::to_writer(&mut buffer[..], value) {
        Ok(()) => Ok(true),
        Err(error) if error.io_error_kind() == Some(io::ErrorKind::WriteZero) => Ok(false),
        Err(error) => Err(error.to_string()),
    }
}

fn write_text_with_exit(
    value: &JsonValue,
    exit_code: ExitCode,
    resume: ResumeHint<'_>,
) -> ExitCode {
    let mut stdout = io::stdout().lock();
    let result = write_skill_text(&mut stdout, value, resume);
    match result {
        Ok(()) => exit_code,
        Err(_) => ExitCode::from(1),
    }
}

fn write_skill_text(
    writer: &mut dyn Write,
    value: &JsonValue,
    resume: ResumeHint<'_>,
) -> io::Result<()> {
    let Some(object) = value.as_object() else {
        let text = serde_json::to_string(value).unwrap_or_else(|_| "null".to_owned());
        return writeln!(writer, "{text}");
    };
    writeln!(
        writer,
        "status: {}",
        object_string(object, "status").unwrap_or("unknown")
    )?;
    if let Some(outcome) = object_string(object, "outcome") {
        writeln!(writer, "execution outcome: {outcome}")?;
    }
    if let Some(skill_name) = object_string(object, "skill_name") {
        writeln!(writer, "skill: {skill_name}")?;
    }
    if let Some(run_id) = object_string(object, "run_id") {
        writeln!(writer, "run_id: {run_id}")?;
    }
    if let Some(receipt_id) = object_string(object, "receipt_id") {
        writeln!(writer, "receipt_id: {receipt_id}")?;
    }
    if let Some(provenance) = object
        .get("entry_provenance")
        .and_then(JsonValue::as_object)
    {
        writeln!(writer, "entry:")?;
        write_entry_provenance(writer, provenance)?;
    }
    if let Some(reason) = stop_reason(object) {
        writeln!(writer, "reason: {}", truncate_chars(reason))?;
    }
    if object_string(object, "seal_reason")
        == Some(runx_contracts::SealReason::DriveRoundBudgetExhausted.label())
    {
        writeln!(
            writer,
            "Check why its calls did not produce a valid answer before increasing --drive-rounds."
        )?;
    }
    if let Some(result) = object
        .get("result")
        .filter(|result| !matches!(result, JsonValue::Null))
    {
        let text = serde_json::to_string(result).unwrap_or_else(|_| "null".to_owned());
        if text.chars().count() > MAX_COMPACT_SUMMARY_CHARS
            && let Some(fields) = result.as_object()
        {
            // A long first packet must not hide the next decision. Keep
            // previews bounded even when a method returns many fields.
            let limit = MAX_COMPACT_OUTPUT_BYTES / MAX_COMPACT_SUMMARY_CHARS;
            for (field, value) in fields.iter().take(limit) {
                let key = serde_json::to_string(field).map_err(io::Error::other)?;
                let body = serde_json::to_string(value).map_err(io::Error::other)?;
                writeln!(
                    writer,
                    "result preview: {}",
                    truncate_chars(&format!("{key}: {body}"))
                )?;
            }
            if fields.len() > limit {
                writeln!(writer, "{} more result fields", fields.len() - limit)?;
            }
        } else {
            writeln!(writer, "result: {}", truncate_chars(&text))?;
        }
    }
    if let Some(requests) = object.get("requests").and_then(JsonValue::as_array) {
        write_pending_requests(writer, object, requests, resume)?;
    }
    Ok(())
}

fn write_pending_requests(
    writer: &mut dyn Write,
    object: &JsonObject,
    requests: &[JsonValue],
    resume: ResumeHint<'_>,
) -> io::Result<()> {
    writeln!(writer, "pending_requests: {}", requests.len())?;
    for request in requests {
        let digest = request_digest(request);
        if let Some(request) = request.as_object() {
            let id = object_string(request, "id").unwrap_or("<unknown>");
            let kind = object_string(request, "kind").unwrap_or("<unknown>");
            writeln!(writer, "- {kind}: {id}")?;
            if kind == "setup"
                && let Some(rows) = request.get("requirements")
                && let Ok(rows) = rows
                    .clone()
                    .deserialize_into::<Vec<runx_contracts::SetupRequirement>>()
            {
                let scope = serde_json::json!({"subject": {"kind": "run",
                    "run": object_string(object, "run_id"), "request_digest": digest,
                }});
                for line in super::setup_lines(&rows, &scope, resume.receipt_dir) {
                    write!(writer, "  {line}")?;
                }
            }
            if let Some(purchase) = request.get("purchase").and_then(JsonValue::as_object) {
                write_purchase(writer, purchase)?;
            }
        }
    }
    if let Some(template) = answers_template(requests) {
        writeln!(writer, "answers_template:")?;
        write_indented_json(writer, &template)?;
    }
    if let Some(run_id) = object_string(object, "run_id") {
        if object_string(object, "status") == Some("needs_setup") {
            let dir = resume.receipt_dir.map_or_else(String::new, |path| {
                format!(
                    " --receipt-dir {}",
                    crate::resume::shell_token(&path.to_string_lossy())
                )
            });
            writeln!(
                writer,
                "resume after setup: runx resume {}{dir} --json",
                crate::resume::shell_token(run_id),
            )?;
            return Ok(());
        }
        let command =
            crate::resume::render_skill_resume_command(crate::resume::SkillResumeCommand {
                run_id,
                receipt_dir: resume.receipt_dir,
                answers_path: resume.answers_path,
            });
        writeln!(writer, "next: resolve the request, then rerun: {command}")?;
    }
    Ok(())
}

/// What a purchase asks its buyer to decide (N10): what, from whom, for how
/// much until when, and each method that can pay it.
pub(crate) fn write_purchase(writer: &mut dyn Write, purchase: &JsonObject) -> io::Result<()> {
    let text = |key: &str| object_string(purchase, key).unwrap_or("<unknown>");
    let amount = match purchase.get("amount_minor") {
        Some(JsonValue::Number(amount)) => {
            serde_json::to_string(amount).unwrap_or_else(|_| "<unknown>".to_owned())
        }
        _ => "<unknown>".to_owned(),
    };
    let seller = purchase
        .get("seller_ref")
        .and_then(JsonValue::as_object)
        .and_then(|seller| object_string(seller, "uri"))
        .unwrap_or("<unknown>");
    let expires = purchase
        .get("quote")
        .and_then(JsonValue::as_object)
        .and_then(|quote| object_string(quote, "expires_at"))
        .unwrap_or("<unknown>");
    writeln!(
        writer,
        "  buys {}#{} from {seller} for {amount} {} minor units, quote expires {expires}",
        text("skill"),
        text("method"),
        text("currency"),
    )?;
    for method in purchase
        .get("methods")
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten()
        .filter_map(|method| {
            serde_json::to_value(method)
                .and_then(serde_json::from_value::<runx_contracts::PurchaseMethod>)
                .ok()
        })
    {
        match &method {
            runx_contracts::PurchaseMethod::Balance {
                available_micro, ..
            } => writeln!(
                writer,
                "  method {} (runx balance, {available_micro} micro-USD available)",
                method.choice(),
            )?,
            runx_contracts::PurchaseMethod::Grant {
                connector, option, ..
            } => {
                let terms = purchase
                    .get("quote")
                    .and_then(JsonValue::as_object)
                    .and_then(|quote| quote.get("payment_options"))
                    .and_then(JsonValue::as_array)
                    .into_iter()
                    .flatten()
                    .find_map(|value| {
                        serde_json::to_value(value)
                            .and_then(
                                serde_json::from_value::<runx_contracts::PurchasePaymentOption>,
                            )
                            .ok()
                            .filter(|quoted| &quoted.option == option)
                    });
                let detail = terms
                    .and_then(|quoted| quoted.payment_method)
                    .map(|terms| {
                        let mut value = terms.method.as_str().to_owned();
                        if let Some(network) = terms.network {
                            value.push_str(&format!(" on {network}"));
                        }
                        if let Some(pay_to) = terms.pay_to {
                            value.push_str(&format!(" to {pay_to}"));
                        }
                        value
                    })
                    .unwrap_or_else(|| option.settlement_family.as_str().to_owned());
                writeln!(
                    writer,
                    "  method {} ({connector}, {detail})",
                    method.choice()
                )?;
            }
        }
    }
    Ok(())
}

/// A `runx.resume.v1` document to fill in: one entry per request, each
/// already bound to its request's digest. A retry has no entry: runx runs a
/// bounded one itself, and a claimed one runs again only on the person's
/// explicit `{"retry": true}`.
fn answers_template(requests: &[JsonValue]) -> Option<JsonValue> {
    let mut answers = JsonObject::new();
    let mut approvals = JsonObject::new();
    for request in requests {
        let (Some(object), Some(digest)) = (request.as_object(), request_digest(request)) else {
            continue;
        };
        let Some(id) = object_string(object, "id") else {
            continue;
        };
        let digest = ("request_digest".to_owned(), JsonValue::String(digest));
        if object_string(object, "kind") == Some("retry") {
            continue;
        }
        // Questions are the person's: their answer goes beside approvals.
        if object_string(object, "kind") == Some("input") {
            approvals.insert(
                id.to_owned(),
                JsonValue::Object(JsonObject::from([
                    digest,
                    ("value".to_owned(), JsonValue::Object(JsonObject::new())),
                ])),
            );
            continue;
        }
        if object_string(object, "kind") == Some("approval") {
            approvals.insert(
                id.to_owned(),
                JsonValue::Object(JsonObject::from([
                    digest,
                    ("approved".to_owned(), JsonValue::Bool(false)),
                ])),
            );
        } else if object_string(object, "kind") == Some("purchase") {
            // A purchase is the person's: declined until they approve it and
            // name the method they pay with.
            let first_method = object
                .get("purchase")
                .and_then(JsonValue::as_object)
                .and_then(|purchase| purchase.get("methods"))
                .and_then(JsonValue::as_array)
                .and_then(|methods| methods.first())
                .and_then(|method| {
                    serde_json::to_value(method)
                        .and_then(serde_json::from_value::<runx_contracts::PurchaseMethod>)
                        .ok()
                })
                .map(|method| method.choice().to_owned())
                .unwrap_or_default();
            approvals.insert(
                id.to_owned(),
                JsonValue::Object(JsonObject::from([
                    digest,
                    ("approved".to_owned(), JsonValue::Bool(false)),
                    ("choice".to_owned(), JsonValue::String(first_method)),
                ])),
            );
        } else {
            answers.insert(
                id.to_owned(),
                JsonValue::Object(JsonObject::from([
                    digest,
                    ("value".to_owned(), JsonValue::Object(JsonObject::new())),
                ])),
            );
        }
    }
    if answers.is_empty() && approvals.is_empty() {
        return None;
    }
    let mut template = JsonObject::new();
    if !answers.is_empty() {
        template.insert("answers".to_owned(), JsonValue::Object(answers));
    }
    if !approvals.is_empty() {
        template.insert("approvals".to_owned(), JsonValue::Object(approvals));
    }
    Some(JsonValue::Object(template))
}

fn write_indented_json(writer: &mut dyn Write, value: &JsonValue) -> io::Result<()> {
    let json = serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_owned());
    for line in json.lines() {
        writeln!(writer, "  {line}")?;
    }
    Ok(())
}

fn write_entry_provenance(writer: &mut dyn Write, object: &JsonObject) -> io::Result<()> {
    for key in [
        "kind",
        "source",
        "source_label",
        "skill_id",
        "version",
        "digest",
        "profile_digest",
        "registry_source",
        "registry_source_digest",
        "trust_tier",
        "registry_key_id",
        "trust_state",
    ] {
        if let Some(value) = object_string(object, key) {
            writeln!(writer, "  {key}: {value}")?;
        }
    }
    Ok(())
}

/// Why the run stopped short, as the runtime reported it: a guard's or an
/// authority's refusal, or a failure's message.
fn stop_reason(object: &JsonObject) -> Option<&str> {
    ["refusal", "error"].into_iter().find_map(|key| {
        object
            .get(key)
            .and_then(JsonValue::as_object)
            .and_then(|stop| object_string(stop, "message"))
    })
}

fn object_string<'a>(object: &'a JsonObject, key: &str) -> Option<&'a str> {
    object.get(key).and_then(JsonValue::as_str)
}

#[cfg(test)]
mod tests {
    #[cfg(test)]
    use std::fs;
    use std::path::Path;
    use std::process::ExitCode;

    use runx_contracts::{JsonObject, JsonValue};

    use super::{
        ResumeHint, answers_template, persist, read_json_artifact, run_outcome_exit_code,
        run_result_exit_code, serialize_json_output, write_purchase, write_skill_text,
    };

    fn descriptor(
        value: &JsonValue,
    ) -> Result<runx_contracts::Artifact, Box<dyn std::error::Error>> {
        Ok(value.clone().deserialize_into()?)
    }

    #[cfg(unix)]
    #[test]
    fn project_artifacts_are_private_and_existing_artifacts_are_restricted()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;

        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let workspace = std::env::temp_dir().join(format!(
            "runx-artifact-permission-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir(&workspace)?;
        let runx_dir = workspace.join(".runx");
        let reference = persist(
            &runx_dir.join("artifacts"),
            "run_private",
            "results",
            "result",
            &JsonValue::String("private message preview".to_owned()),
        )?;
        let path = reference
            .as_object()
            .and_then(|value| value.get("path"))
            .and_then(JsonValue::as_str)
            .ok_or("artifact has no path")?;
        let path = Path::new(path);
        for directory in [
            runx_dir.join("artifacts"),
            runx_dir.join("artifacts/skill-runs"),
            runx_dir.join("artifacts/skill-runs/run_private"),
            runx_dir.join("artifacts/skill-runs/run_private/results"),
        ] {
            assert_eq!(fs::metadata(directory)?.permissions().mode() & 0o777, 0o700);
        }
        assert_eq!(fs::metadata(path)?.permissions().mode() & 0o777, 0o600);

        fs::set_permissions(
            runx_dir.join("artifacts"),
            fs::Permissions::from_mode(0o755),
        )?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o644))?;
        persist(
            &runx_dir.join("artifacts"),
            "run_private",
            "results",
            "result",
            &JsonValue::String("private message preview".to_owned()),
        )?;
        assert_eq!(
            fs::metadata(runx_dir.join("artifacts"))?
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(fs::metadata(path)?.permissions().mode() & 0o777, 0o600);
        fs::remove_dir_all(workspace)?;
        Ok(())
    }

    #[test]
    fn exact_intent_artifact_refuses_tampering_and_path_escape()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = std::env::temp_dir().join(format!(
            "runx-exact-intent-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        fs::create_dir(&workspace)?;
        let artifacts = workspace.join(".runx").join("artifacts");
        let exact = JsonValue::String("exact private update".to_owned());
        let reference = persist(&artifacts, "skill", "skill", "intent", &exact)?;
        assert_eq!(
            read_json_artifact(&artifacts, &descriptor(&reference)?)?,
            exact
        );
        let path = reference
            .as_object()
            .and_then(|item| item.get("path"))
            .and_then(JsonValue::as_str)
            .ok_or("artifact has no path")?;
        fs::write(path, b"\"changed\"")?;
        assert!(read_json_artifact(&artifacts, &descriptor(&reference)?).is_err());
        let mut escaped = reference.clone();
        let JsonValue::Object(ref mut fields) = escaped else {
            unreachable!()
        };
        fields.insert(
            "path".to_owned(),
            JsonValue::String(
                workspace
                    .join("outside.json")
                    .to_string_lossy()
                    .into_owned(),
            ),
        );
        fs::write(workspace.join("outside.json"), b"\"exact private update\"")?;
        assert!(read_json_artifact(&artifacts, &descriptor(&escaped)?).is_err());
        fs::remove_dir_all(workspace)?;
        Ok(())
    }

    #[test]
    fn json_output_is_compact_and_omits_diagnostic_context()
    -> Result<(), Box<dyn std::error::Error>> {
        let result = JsonValue::Object(JsonObject::from([
            ("message".to_owned(), JsonValue::String("ready".to_owned())),
            (
                "status".to_owned(),
                JsonValue::String("complete".to_owned()),
            ),
        ]));
        let value = JsonValue::Object(JsonObject::from([
            ("status".to_owned(), JsonValue::String("sealed".to_owned())),
            ("outcome".to_owned(), JsonValue::String("failed".to_owned())),
            ("result".to_owned(), result.clone()),
            (
                "context".to_owned(),
                JsonValue::Object(JsonObject::from([(
                    "step_outputs".to_owned(),
                    JsonValue::Object(JsonObject::from([
                        ("final".to_owned(), result),
                        (
                            "prior".to_owned(),
                            JsonValue::Object(JsonObject::from([(
                                "evidence".to_owned(),
                                JsonValue::String("kept".to_owned()),
                            )])),
                        ),
                        (
                            "matching_subset".to_owned(),
                            JsonValue::Object(JsonObject::from([(
                                "message".to_owned(),
                                JsonValue::String("ready".to_owned()),
                            )])),
                        ),
                    ])),
                )])),
            ),
        ]));

        let workspace = std::env::temp_dir().join(format!(
            "runx-compact-output-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        let artifacts = workspace.join(".runx").join("artifacts");
        let serialized = serialize_json_output(&value, &artifacts, false)?;
        let projected: serde_json::Value = serde_json::from_str(&serialized)?;

        assert!(projected.get("context").is_none());
        // The runtime states the outcome; the projection carries it as is.
        assert_eq!(projected["outcome"], "failed");
        assert_eq!(projected["result"]["message"], "ready");
        assert!(projected.get("next").is_none());

        let diagnostic = serialize_json_output(&value, &artifacts, true)?;
        let diagnostic: serde_json::Value = serde_json::from_str(&diagnostic)?;
        assert!(diagnostic.get("context").is_some());
        fs::remove_dir_all(workspace)?;
        Ok(())
    }

    #[test]
    fn terminal_outcomes_have_exhaustive_exit_semantics() {
        let docs = include_str!("../../../../docs/cli-exit-codes.md");
        for (outcome, label, expected, numeric) in [
            (
                runx_contracts::RunOutcome::Completed,
                "completed",
                ExitCode::SUCCESS,
                0,
            ),
            (
                runx_contracts::RunOutcome::Deferred,
                "deferred",
                ExitCode::from(2),
                2,
            ),
            (
                runx_contracts::RunOutcome::Superseded,
                "superseded",
                ExitCode::from(1),
                1,
            ),
            (
                runx_contracts::RunOutcome::Declined,
                "declined",
                ExitCode::from(1),
                1,
            ),
            (
                runx_contracts::RunOutcome::Blocked,
                "blocked",
                ExitCode::from(1),
                1,
            ),
            (
                runx_contracts::RunOutcome::Failed,
                "failed",
                ExitCode::from(1),
                1,
            ),
            (
                runx_contracts::RunOutcome::Killed,
                "killed",
                ExitCode::from(1),
                1,
            ),
            (
                runx_contracts::RunOutcome::TimedOut,
                "timed_out",
                ExitCode::from(1),
                1,
            ),
        ] {
            assert_eq!(
                run_outcome_exit_code(outcome),
                expected,
                "{label} typed exit code"
            );
            assert!(
                docs.contains(&format!("| `{label}` | {numeric} |")),
                "CLI exit-code documentation omitted {label}"
            );
        }

        let malformed = runx_runtime::execution::orchestrator::RunResult {
            status: runx_runtime::execution::orchestrator::RunStatus::Sealed,
            outcome: None,
            output: JsonValue::Object(JsonObject::new()),
            receipt_ids: Vec::new(),
            child_receipt_uris: Vec::new(),
            pending_requests: Vec::new(),
            diagnostics: Vec::new(),
        };
        assert_eq!(run_result_exit_code(&malformed), ExitCode::from(1));
    }

    #[test]
    fn a_completed_run_shows_each_result_even_after_a_long_packet()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut value = base_result();
        value.insert(
            "outcome".to_owned(),
            JsonValue::String("completed".to_owned()),
        );
        let result = serde_json::json!({
            "evidence": { "body": "a".repeat(700) },
            "review": { "decision": "needs_more_evidence" }
        });
        value.insert("result".to_owned(), JsonValue::from_serialize(&result)?);
        let output = render(value);
        assert!(output.contains("execution outcome: completed"));
        assert!(output.contains("needs_more_evidence"));
        assert!(output.contains("result preview:"));
        Ok(())
    }

    #[test]
    fn text_output_shows_the_result_and_why_a_run_stopped() {
        let mut value = base_result();
        value.insert(
            "result".to_owned(),
            JsonValue::Object(JsonObject::from([(
                "forecast".to_owned(),
                JsonValue::String("wet morning".to_owned()),
            )])),
        );
        value.insert(
            "refusal".to_owned(),
            JsonValue::Object(JsonObject::from([(
                "message".to_owned(),
                JsonValue::String("guard '$steps.decide.approved' is unresolved".to_owned()),
            )])),
        );

        let output = render(value);

        assert!(
            output.contains(r#"result: {"forecast":"wet morning"}"#),
            "{output}"
        );
        assert!(
            output.contains("reason: guard '$steps.decide.approved' is unresolved"),
            "{output}"
        );
    }

    #[test]
    fn text_output_includes_resume_metadata_for_pending_requests() {
        let mut value = base_result();
        value.insert(
            "status".to_owned(),
            JsonValue::String("needs_agent".to_owned()),
        );
        value.insert(
            "requests".to_owned(),
            JsonValue::Array(vec![JsonValue::Object(JsonObject::from([
                ("id".to_owned(), JsonValue::String("request_1".to_owned())),
                ("kind".to_owned(), JsonValue::String("turn".to_owned())),
            ]))]),
        );

        let output = render_with_resume(
            value,
            ResumeHint {
                receipt_dir: Some(Path::new("custom receipts")),
                answers_path: Some(Path::new("operator answers.json")),
            },
        );

        assert!(output.contains(
            "runx resume run_weather 'operator answers.json' --receipt-dir 'custom receipts'"
        ));
        assert!(output.contains("answers_template:"));
        assert!(output.contains(r#""request_1": {"#));
        assert!(output.contains(r#""request_digest": "sha256:"#));
        assert!(output.contains(r#""value": {}"#));
    }

    #[test]
    fn text_output_emits_fail_closed_approval_template() {
        let mut value = base_result();
        value.insert(
            "status".to_owned(),
            JsonValue::String("needs_approval".to_owned()),
        );
        value.insert(
            "requests".to_owned(),
            JsonValue::Array(vec![JsonValue::Object(JsonObject::from([
                (
                    "id".to_owned(),
                    JsonValue::String("sourcey.discovery.approval".to_owned()),
                ),
                ("kind".to_owned(), JsonValue::String("approval".to_owned())),
            ]))]),
        );

        let output = render(value);

        assert!(output.contains(r#""approvals""#));
        assert!(output.contains(r#""request_digest": "sha256:"#));
        assert!(output.contains(r#""approved": false"#));
    }

    fn base_result() -> JsonObject {
        JsonObject::from([
            ("status".to_owned(), JsonValue::String("sealed".to_owned())),
            (
                "skill_name".to_owned(),
                JsonValue::String("nws-weather".to_owned()),
            ),
            (
                "run_id".to_owned(),
                JsonValue::String("run_weather".to_owned()),
            ),
            (
                "receipt_id".to_owned(),
                JsonValue::String("sha256:abc".to_owned()),
            ),
        ])
    }

    fn render(value: JsonObject) -> String {
        render_with_resume(
            value,
            ResumeHint {
                receipt_dir: None,
                answers_path: None,
            },
        )
    }

    fn render_with_resume(value: JsonObject, resume: ResumeHint<'_>) -> String {
        let mut output = Vec::new();
        let write_result = write_skill_text(&mut output, &JsonValue::Object(value), resume);
        assert!(write_result.is_ok(), "text output renders");
        let rendered = String::from_utf8(output);
        assert!(rendered.is_ok(), "text output is utf8");
        rendered.unwrap_or_default()
    }

    fn balance_first_purchase() -> JsonValue {
        let request = serde_json::json!({
            "kind": "purchase",
            "id": "buy",
            "purchase": {
                "skill": "acme/inbox",
                "method": "create",
                "amount_minor": 5,
                "currency": "USD",
                "seller_ref": {"type": "principal", "uri": "runx:principal:acme"},
                "quote": {"expires_at": "2026-10-15T00:00:00Z"},
                "methods": [
                    {"kind": "balance", "available_micro": 80000, "total_minor": 5},
                    {"kind": "grant", "choice": "choice.wallet", "instance_id": "hosted.wallet", "connector": "wallet/evm", "total_minor": 5, "option": {"settlement_family": "x402", "payload_digest": format!("sha256:{}", "a".repeat(64))}}
                ]
            }
        });
        serde_json::from_value(request).unwrap_or(JsonValue::Null)
    }

    #[test]
    fn a_purchase_template_names_the_first_method_by_its_choice() {
        let template = answers_template(&[balance_first_purchase()])
            .and_then(|template| serde_json::to_value(template).ok())
            .unwrap_or_default();
        assert_eq!(
            template
                .pointer("/approvals/buy/choice")
                .and_then(serde_json::Value::as_str),
            Some(runx_contracts::PURCHASE_BALANCE_CHOICE)
        );
    }

    #[test]
    fn a_purchase_lists_the_balance_and_each_grant_by_their_choices() {
        let purchase = match balance_first_purchase() {
            JsonValue::Object(request) => match request.get("purchase") {
                Some(JsonValue::Object(purchase)) => purchase.clone(),
                _ => JsonObject::new(),
            },
            _ => JsonObject::new(),
        };
        assert!(!purchase.is_empty(), "the request carries its purchase");
        let mut output = Vec::new();
        assert!(write_purchase(&mut output, &purchase).is_ok());
        let rendered = String::from_utf8(output).unwrap_or_default();
        assert!(
            rendered.contains("method runx:balance (runx balance, 80000 micro-USD available)"),
            "{rendered}"
        );
        assert!(
            rendered.contains("method choice.wallet (wallet/evm, x402)"),
            "{rendered}"
        );
    }
}
