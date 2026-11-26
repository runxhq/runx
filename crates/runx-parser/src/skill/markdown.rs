use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::OnceLock;

use regex::Regex;
use runx_contracts::{JsonObject, JsonValue};

use crate::ParseError;

use super::RawSkillIr;

pub fn parse_skill_markdown(markdown: &str) -> Result<RawSkillIr, ParseError> {
    static SKILL_FRONTMATTER_PATTERN: OnceLock<Result<Regex, String>> = OnceLock::new();
    let pattern = match SKILL_FRONTMATTER_PATTERN.get_or_init(|| {
        Regex::new(r"(?s)^---\r?\n(.*?)\r?\n---\r?\n?(.*)$").map_err(|error| error.to_string())
    }) {
        Ok(pattern) => pattern,
        Err(message) => {
            return Err(ParseError::InvalidDocument {
                field: "skill".to_owned(),
                message: message.clone(),
            });
        }
    };
    let Some(captures) = pattern.captures(markdown) else {
        return Err(ParseError::InvalidDocument {
            field: "skill".to_owned(),
            message: "Skill markdown must start with YAML frontmatter delimited by ---.".to_owned(),
        });
    };
    let raw_frontmatter = capture_string(&captures, 1)?;
    let body = capture_string(&captures, 2)?;
    let frontmatter = parse_yaml_object(
        &raw_frontmatter,
        "Skill frontmatter must parse to an object.",
    )?;
    Ok(RawSkillIr {
        frontmatter,
        raw_frontmatter,
        body,
    })
}

const AGENT_TASK_HEADING: &str = "## Agent task: ";

/// runx's own agent, whose `session` method an attached host's session runs.
pub const AGENT_SKILL: &str = "runx/agent";

/// The task a host's session works. Its section is the orientation a host is
/// given when it attaches, and the whole of what a turn of it is given,
/// whoever works it: a host brings its own procedure, and every entry reads
/// the same words (surface.md, rule 4).
pub const SESSION_TASK: &str = "session";

/// The most a session's words may be, in bytes (surface.md, M9).
pub const SESSION_WORDS_BYTES: usize = 1_500;

/// A manual's `## Agent task: <name>` sections, outside code, by name, each
/// as the bytes it spans. A section carries its task's own instructions,
/// persona included, and runs from its heading to the next heading of level
/// one or two, so its own `###` headings stay inside it.
///
/// # Errors
///
/// Returns an error when a section names no task, or two sections name the
/// same one.
pub fn agent_task_sections(markdown: &str) -> Result<BTreeMap<&str, Range<usize>>, String> {
    // Every heading of level one or two outside code: where it starts, and
    // the task it names, if it is a task's.
    let mut headings: Vec<(usize, Option<&str>)> = Vec::new();
    let mut fence: Option<&str> = None;
    let mut offset = 0;
    for raw in markdown.split_inclusive('\n') {
        let line = raw.trim_end_matches(['\n', '\r']);
        let marker = ["```", "~~~"]
            .into_iter()
            .find(|marker| line.starts_with(marker));
        match (marker, fence) {
            (Some(marker), None) => fence = Some(marker),
            (Some(marker), Some(fenced)) if marker == fenced => fence = None,
            (_, None) if is_section_heading(line) => {
                headings.push((offset, line.strip_prefix(AGENT_TASK_HEADING).map(str::trim)))
            }
            _ => {}
        }
        offset += raw.len();
    }
    let ends = headings
        .iter()
        .skip(1)
        .map(|(start, _)| *start)
        .chain([markdown.len()]);
    let mut sections = BTreeMap::new();
    for ((start, name), end) in headings.iter().zip(ends) {
        let Some(name) = *name else {
            continue;
        };
        if name.is_empty() {
            return Err(format!(
                "a \"{}\" section in SKILL.md names no task",
                AGENT_TASK_HEADING.trim_end()
            ));
        }
        if sections.insert(name, *start..end).is_some() {
            return Err(format!(
                "SKILL.md has two \"{AGENT_TASK_HEADING}{name}\" sections; each task has one"
            ));
        }
    }
    Ok(sections)
}

/// The line a task's section names the other sections its turn needs with:
/// `Uses: [Writing standard](#writing-standard), [Stop conditions](#stop-conditions).`
pub const USES: &str = "Uses:";

/// One section of a manual: a heading of level one or two outside code, and
/// everything up to the next, its own `###` headings among it. What comes
/// before the first heading, front matter included, is no section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManualSection {
    /// The heading's words, without its marks.
    pub heading: String,
    /// The anchor a link names it by: its words as a slug, the second
    /// section of the same words `-1`, the third `-2`.
    pub anchor: String,
    /// The bytes it spans.
    pub span: Range<usize>,
    /// The task it is the section of, if it's a task's.
    pub task: Option<String>,
}

/// A manual's sections, in order.
pub fn manual_sections(markdown: &str) -> Vec<ManualSection> {
    let mut starts = Vec::new();
    let mut fence: Option<&str> = None;
    let mut offset = 0;
    for raw in markdown.split_inclusive('\n') {
        let line = raw.trim_end_matches(['\n', '\r']);
        let marker = ["```", "~~~"]
            .into_iter()
            .find(|marker| line.starts_with(marker));
        match (marker, fence) {
            (Some(marker), None) => fence = Some(marker),
            (Some(marker), Some(fenced)) if marker == fenced => fence = None,
            (_, None) if is_section_heading(line) => starts.push((offset, line)),
            _ => {}
        }
        offset += raw.len();
    }
    let ends = starts
        .iter()
        .skip(1)
        .map(|(start, _)| *start)
        .chain([markdown.len()]);
    let mut seen = BTreeMap::<String, usize>::new();
    starts
        .iter()
        .zip(ends)
        .map(|((start, line), end)| {
            let heading = line.trim_start_matches('#').trim().to_owned();
            let slug = slug(&heading);
            let times = seen.entry(slug.clone()).or_insert(0);
            let anchor = if *times == 0 {
                slug
            } else {
                format!("{slug}-{times}")
            };
            *times += 1;
            ManualSection {
                task: line
                    .strip_prefix(AGENT_TASK_HEADING)
                    .map(|name| name.trim().to_owned()),
                heading,
                anchor,
                span: *start..end,
            }
        })
        .collect()
}

/// A heading's words as a link names them, as GitHub writes an anchor:
/// lowercase, its spaces as hyphens, and nothing but letters, digits,
/// hyphens and underscores.
fn slug(heading: &str) -> String {
    heading
        .chars()
        .flat_map(char::to_lowercase)
        .filter_map(|letter| match letter {
            ' ' => Some('-'),
            letter if letter.is_alphanumeric() || letter == '-' || letter == '_' => Some(letter),
            _ => None,
        })
        .collect()
}

/// The `Uses:` line of a task's section, outside code: where it lies in the
/// section, and the anchors it links.
fn uses_line(section: &str) -> Option<(Range<usize>, Vec<String>)> {
    let mut fence: Option<&str> = None;
    let mut offset = 0;
    for raw in section.split_inclusive('\n') {
        let line = raw.trim_end_matches(['\n', '\r']);
        let marker = ["```", "~~~"]
            .into_iter()
            .find(|marker| line.starts_with(marker));
        match (marker, fence) {
            (Some(marker), None) => fence = Some(marker),
            (Some(marker), Some(fenced)) if marker == fenced => fence = None,
            (_, None) if line.trim_start().starts_with(USES) => {
                let anchors = line
                    .split("](#")
                    .skip(1)
                    .filter_map(|rest| rest.split_once(')').map(|(anchor, _)| anchor.to_owned()))
                    .collect();
                return Some((offset..offset + raw.len(), anchors));
            }
            _ => {}
        }
        offset += raw.len();
    }
    None
}

/// Whether any task of the manual says what it uses. A manual whose tasks
/// say nothing is given as runx has always given it.
fn declared(markdown: &str, sections: &[ManualSection]) -> bool {
    sections.iter().any(|section| {
        section.task.is_some() && uses_line(&markdown[section.span.clone()]).is_some()
    })
}

/// The sections task `task`'s section says it uses, in the manual's order.
///
/// # Errors
///
/// Returns an error when a link names no section of the manual, or another
/// task's.
fn used<'a>(
    markdown: &str,
    sections: &'a [ManualSection],
    own: &ManualSection,
) -> Result<Vec<&'a ManualSection>, String> {
    let Some((_, anchors)) = uses_line(&markdown[own.span.clone()]) else {
        return Ok(Vec::new());
    };
    for anchor in &anchors {
        match sections.iter().find(|section| &section.anchor == anchor) {
            None => {
                return Err(format!(
                    "the \"{AGENT_TASK_HEADING}{}\" section uses #{anchor}, which is no section of SKILL.md",
                    own.task.as_deref().unwrap_or_default()
                ));
            }
            Some(section) if section.task.is_some() => {
                return Err(format!(
                    "the \"{AGENT_TASK_HEADING}{}\" section uses #{anchor}, another task's section: a task's turn reads its own task alone",
                    own.task.as_deref().unwrap_or_default()
                ));
            }
            Some(_) => {}
        }
    }
    Ok(sections
        .iter()
        .filter(|section| anchors.contains(&section.anchor))
        .collect())
}

/// Every task's `Uses:` line names sections of the manual that are no
/// task's.
///
/// # Errors
///
/// Returns the first link that doesn't.
pub fn check_uses(markdown: &str) -> Result<(), String> {
    let sections = manual_sections(markdown);
    for own in sections.iter().filter(|section| section.task.is_some()) {
        used(markdown, &sections, own)?;
    }
    Ok(())
}

/// The manual a turn performing `task` is given. Where the manual's tasks
/// say what they use, it is its task's section and the sections it uses,
/// each once, in the manual's order, its `Uses:` line left out: everything
/// else is the manual's reference, which [`manual_reference`] gives. Where
/// they don't, it is all of it with every other task's section left out, so
/// the turn reads the skill's shared procedure and its own task, and never
/// another task's instructions. A turn of the [`SESSION_TASK`] is given its
/// section's words alone. None when the manual has no section for `task`.
///
/// # Errors
///
/// Returns an error when the manual's sections are malformed, as
/// [`agent_task_sections`] says, a `Uses:` link names no section or another
/// task's, or a session's words are empty or longer than
/// [`SESSION_WORDS_BYTES`].
pub fn agent_task_manual(markdown: &str, task: &str) -> Result<Option<String>, String> {
    let tasks = agent_task_sections(markdown)?;
    let Some(own) = tasks.get(task) else {
        return Ok(None);
    };
    if task == SESSION_TASK {
        return session_words(&markdown[own.clone()]).map(Some);
    }
    let sections = manual_sections(markdown);
    if declared(markdown, &sections) {
        let Some(own) = sections
            .iter()
            .find(|section| section.task.as_deref() == Some(task))
        else {
            return Ok(None);
        };
        let used = used(markdown, &sections, own)?;
        let mut manual = String::new();
        for section in &sections {
            if section == own {
                let text = &markdown[own.span.clone()];
                match uses_line(text) {
                    Some((line, _)) => {
                        // The line is the parser's; the blank line after it
                        // goes with it.
                        let rest = &text[line.end..];
                        manual.push_str(&text[..line.start]);
                        manual.push_str(
                            rest.strip_prefix("\r\n")
                                .or_else(|| rest.strip_prefix('\n'))
                                .unwrap_or(rest),
                        );
                    }
                    None => manual.push_str(text),
                }
            } else if used.contains(&section) {
                manual.push_str(&markdown[section.span.clone()]);
            }
        }
        return Ok(Some(manual.trim_end().to_owned() + "\n"));
    }
    let mut others = tasks
        .into_iter()
        .filter(|(name, _)| *name != task)
        .map(|(_, span)| span)
        .collect::<Vec<_>>();
    others.sort_by_key(|span| span.start);
    let mut manual = String::with_capacity(markdown.len());
    let mut kept_from = 0;
    for span in others {
        manual.push_str(&markdown[kept_from..span.start]);
        kept_from = span.end;
    }
    manual.push_str(&markdown[kept_from..]);
    Ok(Some(manual))
}

/// The sections of the manual a turn performing `task` isn't given and may
/// read, where the manual's tasks say what they use: every section that is
/// no task's and that `task` doesn't use, as its heading and its text, in
/// the manual's order. None are where they don't, since the turn is given
/// them all.
///
/// # Errors
///
/// Returns an error when the manual's sections are malformed, as
/// [`agent_task_manual`] says.
pub fn manual_reference(markdown: &str, task: &str) -> Result<Vec<ManualSection>, String> {
    if task == SESSION_TASK {
        return Ok(Vec::new());
    }
    let sections = manual_sections(markdown);
    if !declared(markdown, &sections) {
        return Ok(Vec::new());
    }
    let Some(own) = sections
        .iter()
        .find(|section| section.task.as_deref() == Some(task))
    else {
        return Ok(Vec::new());
    };
    let used = used(markdown, &sections, own)?;
    Ok(sections
        .iter()
        .filter(|section| section.task.is_none() && !used.contains(section))
        .cloned()
        .collect())
}

/// The manual as a caller of the skill reads it: all of it but its tasks'
/// sections, which are its own turns' instructions.
#[must_use]
pub fn caller_manual(markdown: &str) -> String {
    let sections = manual_sections(markdown);
    let mut manual = String::with_capacity(markdown.len());
    let mut kept_from = 0;
    for section in sections.iter().filter(|section| section.task.is_some()) {
        manual.push_str(&markdown[kept_from..section.span.start]);
        kept_from = section.span.end;
    }
    manual.push_str(&markdown[kept_from..]);
    manual
}

/// A session section's words: all of it but its heading, within its bound.
fn session_words(section: &str) -> Result<String, String> {
    let words = section
        .split_once('\n')
        .map_or("", |(_, words)| words)
        .trim();
    if words.is_empty() || words.len() > SESSION_WORDS_BYTES {
        return Err(format!(
            "the \"{AGENT_TASK_HEADING}{SESSION_TASK}\" section is {} bytes of words, and a host's orientation is 1 to {SESSION_WORDS_BYTES}",
            words.len()
        ));
    }
    Ok(words.to_owned())
}

/// A heading of level one or two, which ends a task's section.
fn is_section_heading(line: &str) -> bool {
    ["#", "##"].into_iter().any(|marks| {
        line.strip_prefix(marks)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t']))
    })
}

fn parse_yaml_object(source: &str, object_error: &str) -> Result<JsonObject, ParseError> {
    crate::assert_yaml_supported_subset("skill_frontmatter", source)?;
    let parsed: JsonValue =
        serde_norway::from_str(source).map_err(|error| ParseError::InvalidYaml {
            field: "skill_frontmatter".to_owned(),
            message: error.to_string(),
        })?;
    match parsed {
        JsonValue::Object(object) => Ok(object),
        _ => Err(ParseError::InvalidDocument {
            field: "skill_frontmatter".to_owned(),
            message: object_error.to_owned(),
        }),
    }
}

fn capture_string(captures: &regex::Captures<'_>, index: usize) -> Result<String, ParseError> {
    captures
        .get(index)
        .map(|value| value.as_str().to_owned())
        .ok_or_else(|| ParseError::InvalidDocument {
            field: "skill".to_owned(),
            message: "Skill markdown must start with YAML frontmatter delimited by ---.".to_owned(),
        })
}

#[cfg(test)]
mod tests {
    use super::{
        SESSION_WORDS_BYTES, agent_task_manual, agent_task_sections, caller_manual, check_uses,
        manual_reference, manual_sections,
    };

    const DECLARED: &str = "---\nname: ghost\ndescription: Ghost.\n---\n# Ghost\n\nWhat the skill is.\n\n## Writing standard\n\nLead with the reader.\n\n### Tone\n\nPlain.\n\n## Inputs and result\n\nFor callers.\n\n## Agent task: draft\n\nUses: [Writing standard](#writing-standard).\n\nDraft it.\n\n## Agent task: read\n\nRead it.\n";

    /// A task that says what it uses is given those sections and its own,
    /// once and in the manual's order; a task of the same manual that says
    /// nothing is given its own alone.
    #[test]
    fn a_task_is_given_the_sections_it_says_it_uses_and_its_own() -> Result<(), String> {
        assert_eq!(
            agent_task_manual(DECLARED, "draft")?.as_deref(),
            Some(
                "## Writing standard\n\nLead with the reader.\n\n### Tone\n\nPlain.\n\n## Agent task: draft\n\nDraft it.\n"
            )
        );
        assert_eq!(
            agent_task_manual(DECLARED, "read")?.as_deref(),
            Some("## Agent task: read\n\nRead it.\n")
        );
        let headings = |task| -> Result<Vec<String>, String> {
            Ok(manual_reference(DECLARED, task)?
                .into_iter()
                .map(|section| section.heading)
                .collect())
        };
        assert_eq!(headings("draft")?, ["Ghost", "Inputs and result"]);
        assert_eq!(
            headings("read")?,
            ["Ghost", "Writing standard", "Inputs and result"]
        );
        Ok(())
    }

    /// A manual whose tasks say nothing is given as it always was, with
    /// nothing left to read.
    #[test]
    fn a_manual_whose_tasks_say_nothing_has_no_reference() -> Result<(), String> {
        let manual = DECLARED.replace("Uses: [Writing standard](#writing-standard).\n\n", "");
        assert!(manual_reference(&manual, "draft")?.is_empty());
        let draft = agent_task_manual(&manual, "draft")?.unwrap_or_default();
        assert!(
            draft.contains("For callers.") && !draft.contains("Read it."),
            "{draft}"
        );
        Ok(())
    }

    #[test]
    fn a_task_uses_only_sections_the_manual_has_that_are_no_tasks() {
        for (uses, says) in [
            ("[Missing](#missing)", "#missing, which is no section"),
            ("[Read](#agent-task-read)", "another task's section"),
        ] {
            let manual = DECLARED.replace("[Writing standard](#writing-standard)", uses);
            let refused = check_uses(&manual).err().unwrap_or_default();
            assert!(refused.contains(says), "{refused}");
            assert!(agent_task_manual(&manual, "draft").is_err());
        }
        assert_eq!(check_uses(DECLARED), Ok(()));
    }

    /// Two headings of the same words are two sections, by place, as GitHub
    /// anchors them; a heading in code is none.
    #[test]
    fn sections_are_anchored_by_place_and_never_in_code() {
        let manual = "# Skill\n\n## Example\n\nOne.\n\n```markdown\n## Not a heading\n```\n\n## Example\n\nTwo.\n";
        let anchors = manual_sections(manual)
            .into_iter()
            .map(|section| section.anchor)
            .collect::<Vec<_>>();
        assert_eq!(anchors, ["skill", "example", "example-1"]);
    }

    /// A caller reads the skill without its turns' instructions.
    #[test]
    fn a_caller_reads_the_manual_without_its_tasks() {
        let page = caller_manual(DECLARED);
        assert!(page.contains("For callers.") && page.contains("Lead with the reader."));
        assert!(
            !page.contains("Draft it.") && !page.contains("Read it.") && !page.contains("Uses:")
        );
    }

    const MANUAL: &str = "---\nname: review\n---\n# Review\n\nThe shared procedure.\n\n## Agent task: draft\n\nYou write drafts.\n\n### Voice\n\nPlain.\n\n```md\n## Agent task: not-a-task\n# not a heading\n```\n\n## Agent task: check\n\nYou check drafts.\n\n## Notes\n\nFor every task.\n";

    #[test]
    fn a_section_runs_to_the_next_heading_of_level_one_or_two() -> Result<(), String> {
        let sections = agent_task_sections(MANUAL)?;
        assert_eq!(
            sections.keys().copied().collect::<Vec<_>>(),
            ["check", "draft"]
        );
        assert_eq!(
            &MANUAL[sections["draft"].clone()],
            "## Agent task: draft\n\nYou write drafts.\n\n### Voice\n\nPlain.\n\n```md\n## Agent task: not-a-task\n# not a heading\n```\n\n"
        );
        assert_eq!(
            &MANUAL[sections["check"].clone()],
            "## Agent task: check\n\nYou check drafts.\n\n"
        );
        let last = "# Skill\r\n\r\n## Agent task: only\r\n\r\nDo it.\r\n";
        assert_eq!(
            &last[agent_task_sections(last)?["only"].clone()],
            "## Agent task: only\r\n\r\nDo it.\r\n"
        );
        Ok(())
    }

    #[test]
    fn a_turn_reads_the_shared_manual_and_only_its_own_task() -> Result<(), String> {
        assert_eq!(
            agent_task_manual(MANUAL, "check")?.as_deref(),
            Some(
                "---\nname: review\n---\n# Review\n\nThe shared procedure.\n\n## Agent task: check\n\nYou check drafts.\n\n## Notes\n\nFor every task.\n"
            )
        );
        let draft = agent_task_manual(MANUAL, "draft")?.unwrap_or_default();
        assert!(draft.contains("You write drafts.") && draft.contains("The shared procedure."));
        assert!(!draft.contains("You check drafts."), "{draft}");
        assert_eq!(agent_task_manual(MANUAL, "publish")?, None);
        Ok(())
    }

    /// A session's turn is given its section's words and nothing shared,
    /// within the bound a host's orientation has.
    #[test]
    fn a_session_is_given_its_own_section_alone() -> Result<(), String> {
        let manual = "# Agent\n\nShared.\n\n## Agent task: session\n\nYou are a host's agent.\n\n## Next\n\nNot this.\n";
        assert_eq!(
            agent_task_manual(manual, "session")?.as_deref(),
            Some("You are a host's agent.")
        );
        let long = format!(
            "## Agent task: session\n\n{}",
            "w".repeat(SESSION_WORDS_BYTES + 1)
        );
        assert!(agent_task_manual(&long, "session").is_err());
        assert!(agent_task_manual("## Agent task: session\n\n", "session").is_err());
        Ok(())
    }

    #[test]
    fn a_task_has_one_section_and_every_section_names_its_task() {
        let twice =
            agent_task_sections("## Agent task: draft\n\nOne.\n\n## Agent task: draft\n\nTwo.\n");
        assert!(
            twice
                .as_ref()
                .is_err_and(|message| message.contains("two \"## Agent task: draft\" sections")),
            "{twice:?}"
        );
        let unnamed = agent_task_sections("## Agent task:   \n\nWho?\n");
        assert!(
            unnamed
                .as_ref()
                .is_err_and(|message| message.contains("names no task")),
            "{unnamed:?}"
        );
    }
}
