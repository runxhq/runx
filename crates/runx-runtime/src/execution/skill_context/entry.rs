use std::collections::BTreeMap;

use runx_contracts::schema::NonEmptyString;
use runx_contracts::{
    ContextEntry, ContextEntrySchema, ContextLabels, ContextOrigin, ContextProducer,
    ContextPurpose, ContextSharing, ContextTrust, JsonObject, JsonValue, sha256_prefixed,
};

use crate::RuntimeError;

const CONTEXT_ENTRY_TYPE: &str = "runx.skill.context";
const CONTEXT_PRODUCER_SKILL: &str = "runx-runtime";
const CONTEXT_PRODUCER_METHOD: &str = "skill-context";
const PENDING_RUN_ID: &str = "rx_pending";

pub(super) struct SkillContextEntryInput<'a> {
    pub(super) step_id: &'a str,
    pub(super) reference: &'a str,
    pub(super) env: &'a BTreeMap<String, String>,
    pub(super) created_at: &'a str,
    pub(super) digest: &'a str,
    pub(super) size_bytes: u64,
    /// What the entry is, in a line, for an index.
    pub(super) summary: String,
    pub(super) data: JsonObject,
}

pub(super) fn skill_context_entry(
    input: SkillContextEntryInput<'_>,
) -> Result<ContextEntry, RuntimeError> {
    let artifact_id = sha256_prefixed(
        format!(
            "{CONTEXT_ENTRY_TYPE}\0{}\0{}",
            input.reference, input.digest
        )
        .as_bytes(),
    );
    Ok(ContextEntry {
        schema: ContextEntrySchema::V1,
        r#type: non_empty(CONTEXT_ENTRY_TYPE)?,
        summary: Some(non_empty(input.summary)?),
        data: input.data,
        labels: ContextLabels {
            purpose: ContextPurpose::Procedure,
            trust: ContextTrust::SkillInstructions,
            sharing: ContextSharing::ConfiguredModel,
        },
        // A skill's instructions come from the skill its reference names.
        sources: vec![non_empty(input.reference)?],
        origin: ContextOrigin {
            artifact_id: non_empty(artifact_id)?,
            run_id: Some(non_empty(
                input
                    .env
                    .get(crate::execution::engine::RUNX_RUN_ID_ENV)
                    .map(String::as_str)
                    .unwrap_or(PENDING_RUN_ID),
            )?),
            step_id: Some(non_empty(input.step_id)?),
            producer: ContextProducer {
                skill: non_empty(CONTEXT_PRODUCER_SKILL)?,
                method: non_empty(CONTEXT_PRODUCER_METHOD)?,
            },
            created_at: non_empty(input.created_at)?,
            digest: non_empty(input.digest)?,
            size_bytes: input.size_bytes,
        },
    })
}

pub(super) fn insert_string(object: &mut JsonObject, key: &str, value: &str) {
    object.insert(key.to_owned(), JsonValue::String(value.to_owned()));
}

fn non_empty(value: impl Into<String>) -> Result<NonEmptyString, RuntimeError> {
    NonEmptyString::new(value.into()).ok_or_else(|| RuntimeError::ReceiptInvalid {
        message: "skill context artifact included an empty required field".to_owned(),
    })
}

/// The type of a section of a turn's own manual it isn't given and may read.
pub(crate) const MANUAL_SECTION_TYPE: &str = "runx.skill.section";

/// The sections of `package`'s manual a turn of `task` isn't given and may
/// read, one entry each, in the manual's order: what the section is, by its
/// heading and the start of its first line, for the turn's index, and its
/// words as its data, which a read gives whole (`plans/0.12/contracts/brief.md`).
///
/// # Errors
///
/// Returns why the manual's sections can't be read.
pub(crate) fn manual_section_entries(
    package: &runx_parser::ValidatedSkillPackage,
    task: &str,
    step_id: &str,
    env: &BTreeMap<String, String>,
    created_at: &str,
) -> Result<Vec<ContextEntry>, RuntimeError> {
    let markdown = &package.manual_markdown;
    let sections = runx_parser::manual_reference(markdown, task)
        .map_err(|message| RuntimeError::step_failed(step_id.to_owned(), message))?;
    let skill = package.skill.name.as_str();
    sections
        .into_iter()
        .map(|section| {
            let text = &markdown[section.span.clone()];
            // Its first line of prose: what it says first, past a comment
            // for its maintainers and the start of a block of code.
            let opening = text
                .lines()
                .skip(1)
                .map(str::trim)
                .find(|line| {
                    !line.is_empty()
                        && !line.starts_with("<!--")
                        && !line.starts_with("```")
                        && !line.starts_with("~~~")
                })
                .unwrap_or_default();
            let opening = match opening.char_indices().nth(160) {
                Some((at, _)) => format!("{}…", &opening[..at]),
                None => opening.to_owned(),
            };
            let summary = if opening.is_empty() {
                section.heading.clone()
            } else {
                format!("{}: {opening}", section.heading)
            };
            let mut data = JsonObject::new();
            insert_string(&mut data, "section", &section.heading);
            insert_string(&mut data, "text", text);
            let digest = sha256_prefixed(text.as_bytes());
            Ok(ContextEntry {
                schema: ContextEntrySchema::V1,
                r#type: non_empty(MANUAL_SECTION_TYPE)?,
                summary: Some(non_empty(summary)?),
                data,
                labels: ContextLabels {
                    purpose: ContextPurpose::Procedure,
                    trust: ContextTrust::SkillInstructions,
                    sharing: ContextSharing::ConfiguredModel,
                },
                sources: vec![non_empty(format!("{skill}/SKILL.md#{}", section.anchor))?],
                origin: ContextOrigin {
                    artifact_id: non_empty(format!("{skill}/SKILL.md#{}", section.anchor))?,
                    run_id: Some(non_empty(
                        env.get(crate::execution::engine::RUNX_RUN_ID_ENV)
                            .map(String::as_str)
                            .unwrap_or(PENDING_RUN_ID),
                    )?),
                    step_id: Some(non_empty(step_id)?),
                    producer: ContextProducer {
                        skill: non_empty(CONTEXT_PRODUCER_SKILL)?,
                        method: non_empty("manual-section")?,
                    },
                    created_at: non_empty(created_at)?,
                    digest: non_empty(digest)?,
                    size_bytes: text.len() as u64,
                },
            })
        })
        .collect()
}
