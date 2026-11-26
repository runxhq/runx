use std::collections::{BTreeMap, BTreeSet};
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
    let headings = outside_code(markdown)
        .into_iter()
        .filter(|(_, line)| is_section_heading(line))
        .map(|(offset, line)| (offset, line.strip_prefix(AGENT_TASK_HEADING).map(str::trim)))
        .collect::<Vec<_>>();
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

/// The `Uses:` line of a task that needs no other section of its manual.
pub const USES_NOTHING: &str = "Uses: nothing else of this manual.";

/// A code fence's mark, its length and what follows it, where `line` is
/// one: up to three spaces, then three or more backticks or tildes.
fn fence_of(line: &str) -> Option<(u8, usize, &str)> {
    let fenced = line.trim_start_matches(' ');
    if line.len() - fenced.len() > 3 {
        return None;
    }
    let mark = *fenced.as_bytes().first()?;
    if mark != b'`' && mark != b'~' {
        return None;
    }
    let length = fenced.bytes().take_while(|byte| *byte == mark).count();
    (length >= 3).then(|| (mark, length, &fenced[length..]))
}

/// Each line of `markdown` outside its front matter and its code, with the
/// byte it starts at: the lines a manual's headings and `Uses:` lines are
/// read from. A block of code ends at a fence of its own mark at least as
/// long as the one that opened it, with nothing after it.
fn outside_code(markdown: &str) -> Vec<(usize, &str)> {
    let mut lines = Vec::new();
    let mut fence: Option<(u8, usize)> = None;
    let mut front = markdown.starts_with("---\n") || markdown.starts_with("---\r\n");
    let mut offset = 0;
    for (number, raw) in markdown.split_inclusive('\n').enumerate() {
        let at = offset;
        offset += raw.len();
        let line = raw.trim_end_matches(['\n', '\r']);
        if front {
            front = number == 0 || line != "---";
            continue;
        }
        match (fence_of(line), fence) {
            (Some((mark, length, _)), None) => fence = Some((mark, length)),
            (Some((mark, length, rest)), Some((opened, least)))
                if mark == opened && length >= least && rest.trim().is_empty() =>
            {
                fence = None;
            }
            (_, None) => lines.push((at, line)),
            _ => {}
        }
    }
    lines
}

/// A section's first line of prose: what it says first, past its heading,
/// a comment for its maintainers, a heading of its own and any code. None
/// when it says nothing in prose.
#[must_use]
pub fn first_prose(section: &str) -> Option<&str> {
    let mut comment = false;
    outside_code(section)
        .into_iter()
        .skip(1)
        .map(|(_, line)| line.trim())
        .find(|line| {
            if comment {
                comment = !line.contains("-->");
                return false;
            }
            if line.starts_with("<!--") {
                comment = !line.contains("-->");
                return false;
            }
            !line.is_empty() && !line.starts_with('#') && fence_of(line).is_none()
        })
}

/// One section of a manual: a heading of level one or two outside code, and
/// everything up to the next, its own `###` headings among it. What comes
/// before the first heading, front matter included, is no section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManualSection {
    /// The heading's words, without its marks.
    pub heading: String,
    /// The anchor a link names it by: its words as a slug, the second
    /// section of the same words `-1`, the third `-2`, each the first not
    /// already another section's.
    pub anchor: String,
    /// The bytes it spans.
    pub span: Range<usize>,
    /// The task it is the section of, if it's a task's.
    pub task: Option<String>,
}

/// A manual's sections, in order.
pub fn manual_sections(markdown: &str) -> Vec<ManualSection> {
    let starts = outside_code(markdown)
        .into_iter()
        .filter(|(_, line)| is_section_heading(line))
        .collect::<Vec<_>>();
    let ends = starts
        .iter()
        .skip(1)
        .map(|(start, _)| *start)
        .chain([markdown.len()]);
    // Each anchor names one section: a heading whose slug is taken is given
    // the first `-<n>` after it that isn't.
    let mut taken = BTreeSet::<String>::new();
    starts
        .iter()
        .zip(ends)
        .map(|((start, line), end)| {
            let heading = line.trim_start_matches('#').trim().to_owned();
            let slug = slug(&heading);
            let anchor = std::iter::once(slug.clone())
                .chain((1..).map(|times| format!("{slug}-{times}")))
                .find(|anchor| !taken.contains(anchor))
                .unwrap_or_default();
            taken.insert(anchor.clone());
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
/// section, and the anchors it links, none for [`USES_NOTHING`].
///
/// # Errors
///
/// Returns an error for a line that is neither: links to sections of the
/// manual, `[Heading](#anchor)`, each after a comma but the first, ending
/// with a full stop.
fn uses_line(section: &str) -> Result<Option<UsesLine>, String> {
    let Some((at, line)) = outside_code(section)
        .into_iter()
        .find(|(_, line)| line.trim_start().starts_with(USES))
    else {
        return Ok(None);
    };
    let end = section[at..]
        .find('\n')
        .map_or(section.len(), |newline| at + newline + 1);
    let said = line.trim();
    if said == USES_NOTHING {
        return Ok(Some(UsesLine {
            span: at..end,
            anchors: Vec::new(),
        }));
    }
    let malformed = || {
        format!(
            "\"{said}\" is no Uses: line: it is \"{USES_NOTHING}\", or links to the manual's sections, as \"{USES} [Writing standard](#writing-standard), [Stop conditions](#stop-conditions).\""
        )
    };
    let links = said
        .strip_prefix(USES)
        .and_then(|links| links.trim().strip_suffix('.'))
        .ok_or_else(malformed)?;
    // Each link is `[words](#anchor)`, its words holding no `](`, and the
    // next follows a comma and a space.
    let mut anchors = Vec::new();
    let mut rest = links;
    loop {
        let (words, after) = rest
            .strip_prefix('[')
            .and_then(|link| link.split_once("](#"))
            .ok_or_else(malformed)?;
        let (anchor, after) = after.split_once(')').ok_or_else(malformed)?;
        if words.trim().is_empty()
            || anchor.is_empty()
            || anchor.contains(|letter: char| letter.is_whitespace() || "()[]#".contains(letter))
        {
            return Err(malformed());
        }
        anchors.push(anchor.to_owned());
        if after.is_empty() {
            break;
        }
        rest = after.strip_prefix(", ").ok_or_else(malformed)?;
    }
    Ok(Some(UsesLine {
        span: at..end,
        anchors,
    }))
}

/// A task's `Uses:` line: the bytes it spans in its section, and the
/// anchors it links.
struct UsesLine {
    span: Range<usize>,
    anchors: Vec<String>,
}

/// Whether any task of the manual says what it uses. A manual whose tasks
/// say nothing is given as runx has always given it.
///
/// # Errors
///
/// Returns an error for a malformed `Uses:` line.
fn declared(markdown: &str, sections: &[ManualSection]) -> Result<bool, String> {
    for section in sections.iter().filter(|section| section.task.is_some()) {
        if uses_line(&markdown[section.span.clone()])?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The sections task `task`'s section says it uses, in the manual's order,
/// in a manual whose tasks say what they use.
///
/// # Errors
///
/// Returns an error when the task says nothing of what it uses, its line is
/// malformed, or a link names no section of the manual, or another task's.
fn used<'a>(
    markdown: &str,
    sections: &'a [ManualSection],
    own: &ManualSection,
) -> Result<Vec<&'a ManualSection>, String> {
    let task = own.task.as_deref().unwrap_or_default();
    let Some(UsesLine { anchors, .. }) = uses_line(&markdown[own.span.clone()])? else {
        if task == SESSION_TASK {
            return Ok(Vec::new());
        }
        return Err(format!(
            "the \"{AGENT_TASK_HEADING}{task}\" section says nothing of what it uses, and its manual's other tasks do: give it a Uses: line, or \"{USES_NOTHING}\""
        ));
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

/// Where any task of the manual says what it uses, every task does, each
/// `Uses:` line well formed and naming sections of the manual that are no
/// task's. A session's section is its words alone, and needs none.
///
/// # Errors
///
/// Returns the first task or line that doesn't.
pub fn check_uses(markdown: &str) -> Result<(), String> {
    let sections = manual_sections(markdown);
    if !declared(markdown, &sections)? {
        return Ok(());
    }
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
    if declared(markdown, &sections)? {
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
                match uses_line(text)? {
                    Some(UsesLine { span: line, .. }) => {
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
    if !declared(markdown, &sections)? {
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

    const DECLARED: &str = "---\nname: ghost\ndescription: Ghost.\n---\n# Ghost\n\nWhat the skill is.\n\n## Writing standard\n\nLead with the reader.\n\n### Tone\n\nPlain.\n\n## Inputs and result\n\nFor callers.\n\n## Agent task: draft\n\nUses: [Writing standard](#writing-standard).\n\nDraft it.\n\n## Agent task: read\n\nUses: nothing else of this manual.\n\nRead it.\n";

    /// A task that says what it uses is given those sections and its own,
    /// once and in the manual's order; a task that uses nothing else is
    /// given its own alone.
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
        let manual = DECLARED
            .replace("Uses: [Writing standard](#writing-standard).\n\n", "")
            .replace("Uses: nothing else of this manual.\n\n", "");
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

    /// Once one task says what it uses, each does, and a line that isn't
    /// links to sections or the words for none is refused, never read as
    /// using nothing.
    #[test]
    fn every_task_says_what_it_uses_in_a_line_runx_can_read() {
        let silent = DECLARED.replace("Uses: nothing else of this manual.\n\n", "");
        let refused = check_uses(&silent).err().unwrap_or_default();
        assert!(
            refused.contains("says nothing of what it uses"),
            "{refused}"
        );
        assert!(agent_task_manual(&silent, "read").is_err());
        // A heading's words may hold a comma.
        let comma = DECLARED
            .replace("## Writing standard", "## Writing, standard")
            .replace(
                "[Writing standard](#writing-standard)",
                "[Writing, standard](#writing-standard)",
            );
        assert_eq!(check_uses(&comma), Ok(()));
        for line in [
            "Uses: [Rules](rules.md).",
            "Uses: [Writing standard](#writing-standard)",
            "Uses: the writing standard.",
            "Uses: [Writing standard](#writing-standard) and [Inputs and result](#inputs-and-result).",
            "Uses: nothing.",
        ] {
            let manual = DECLARED.replace("Uses: [Writing standard](#writing-standard).", line);
            let refused = check_uses(&manual).err().unwrap_or_default();
            assert!(refused.contains("is no Uses: line"), "{line}: {refused}");
        }
    }

    /// Two headings of the same words are two sections, by place, each its
    /// own anchor; a heading in code or front matter is none, and code ends
    /// only at a fence as long as its own.
    #[test]
    fn sections_are_anchored_by_place_and_never_in_code() {
        let manual = "---\nname: skill\n# Example\n---\n# Skill\n\n## Example\n\nOne.\n\n````markdown\n```\n## Not a heading\n```\n````\n\n## Example\n\nTwo.\n\n## Example-1\n\nThree.\n";
        let anchors = manual_sections(manual)
            .into_iter()
            .map(|section| section.anchor)
            .collect::<Vec<_>>();
        assert_eq!(anchors, ["skill", "example", "example-1", "example-1-1"]);
    }

    /// A section's first line of prose is past its heading, comments, its
    /// own headings and code.
    #[test]
    fn a_sections_first_line_of_prose_is_prose() {
        let section = "## Stop conditions\n\n<!-- For maintainers:\nkeep this list short. -->\n\n### When\n\n```text\nnot prose\n```\n\nStop when the evidence is private.\n";
        assert_eq!(
            super::first_prose(section),
            Some("Stop when the evidence is private.")
        );
        assert_eq!(super::first_prose("## Empty\n\n```\ncode\n```\n"), None);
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
