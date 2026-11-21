//! The workspace's conversation (control §10): the loop named `runx`, which
//! "Tell runx" messages. Its method answers the person's messages, and so
//! does any loop's whose method declares `answers: messages`. A message to a
//! loop whose method answers none goes to the conversation instead, about
//! that loop, so nothing the person says is dropped. The conversation is made
//! from `runx/agent`'s loop template the first time anything goes to it.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use runx_contracts::views::{HostStatus, MessageAnswer};
use runx_contracts::{Actor, ContextEntry};
use serde_json::{Value, json};

use crate::file::{Calls, LoopFile, LoopName};
use crate::pass::{fresh, stamp};
use crate::records::{Ending, InboxEvent, Proposal, RecordEvent};
use crate::{LoopError, Loops, context};

/// The workspace's conversation's name: "Tell runx" is a message to it.
pub const CONVERSATION: &str = "runx";

/// The skill whose loop template makes the conversation.
const CONVERSATION_SKILL: &str = "runx/agent";

/// The most exchanges a wake that answers the person is given.
const EXCHANGES: usize = 40;

/// The most bytes of them, the newest kept: with the workspace's loops and
/// what the person said now, what a turn is given whole.
const EXCHANGE_BYTES: usize = 1_200;

/// The most of one exchange's text kept; its run's record holds it whole.
const EXCHANGE_TEXT: usize = 480;

/// The most bytes of the workspace's loops a turn is given whole.
const WORKSPACE_BYTES: usize = 1_600;

/// Where a message went: the loop whose run answers it, and the loop it's
/// about when that's another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Told {
    pub to: LoopName,
    pub about: Option<LoopName>,
}

impl Loops {
    /// A message from the person to loop `name`. A loop whose method answers
    /// messages takes it, and it wakes the loop as theirs. Any other loop's
    /// goes to the workspace's conversation, about `name`, which answers it.
    /// The conversation is made and started the first time a message goes to
    /// it, so "Tell runx" always has someone to tell.
    ///
    /// # Errors
    ///
    /// Returns why there's no loop `name`, or the message couldn't be kept.
    pub fn message(&self, name: &LoopName, by: &Actor, text: &str) -> Result<Told, LoopError> {
        if text.trim().is_empty() {
            return Err(LoopError::at(
                "/text",
                "say something: the message is empty",
            ));
        }
        if name.as_str() != CONVERSATION {
            self.require(name)?;
        }
        let to = self.messages_to(name)?;
        let told = Told {
            about: (to != *name).then(|| name.clone()),
            to,
        };
        if told.to.as_str() == CONVERSATION {
            self.conversation(by)?;
        }
        self.put(
            &told.to,
            &InboxEvent::Message {
                identity: fresh("message")?,
                by: by.clone(),
                text: text.to_owned(),
                about: told.about.as_ref().map(|about| about.as_str().to_owned()),
            },
        )?;
        Ok(told)
    }

    /// The loop whose run answers what the person says to loop `name`: the
    /// conversation itself, a loop whose method answers messages, or else
    /// the conversation, about `name`.
    ///
    /// # Errors
    ///
    /// Returns why the loop's file couldn't be read.
    pub fn messages_to(&self, name: &LoopName) -> Result<LoopName, LoopError> {
        if name.as_str() == CONVERSATION || self.answers(name)? {
            return Ok(name.clone());
        }
        LoopName::new(CONVERSATION)
    }

    /// Whether loop `name`'s method answers the person's messages, as its file
    /// is written now. A loop whose file doesn't validate or bind answers
    /// none: the conversation can say why.
    fn answers(&self, name: &LoopName) -> Result<bool, LoopError> {
        let Some(written) = self.written(name)? else {
            return Ok(false);
        };
        let Ok(file) = written.file else {
            return Ok(false);
        };
        Ok(self
            .skill_path(&file.calls)
            .is_ok_and(|skill| method_answers(&skill, &file.calls.method).unwrap_or(false)))
    }

    /// The conversation, made from its template and started by `by` when
    /// the workspace has none. One the person stopped stays stopped: a
    /// message waits in its inbox until they start it.
    fn conversation(&self, by: &Actor) -> Result<(), LoopError> {
        let name = LoopName::new(CONVERSATION)?;
        if name.path(&self.cwd).exists() {
            return Ok(());
        }
        self.from_template(CONVERSATION_SKILL, &name)?;
        self.start(&name, by, clock_now())?;
        Ok(())
    }

    /// Write skill `skill`'s loop template as loop `name`'s file, one no loop
    /// here has.
    ///
    /// # Errors
    ///
    /// Returns why the skill doesn't resolve, ships no template that's a
    /// loop, or the file couldn't be written.
    pub fn from_template(&self, skill: &str, name: &LoopName) -> Result<PathBuf, LoopError> {
        let target = name.path(&self.cwd);
        if target.exists() {
            return Err(LoopError::at(
                "/loop",
                format!("{} exists", target.display()),
            ));
        }
        let skill_path = self
            .skill_path(&Calls {
                skill: skill.to_owned(),
                method: String::new(),
            })
            .map_err(|why| LoopError::at("/calls", why))?;
        let loaded = runx_runtime::load_validated_skill_package(&skill_path)
            .map_err(|error| LoopError::at("/calls", error))?;
        let package = &loaded.package;
        let bytes = package
            .loop_template
            .as_deref()
            .and_then(|path| package.file_bytes(path))
            .ok_or_else(|| LoopError::at("/calls", format!("{skill} ships no loop template")))?;
        LoopFile::parse(bytes).map_err(|error| {
            LoopError::at(
                "/calls",
                format!("{skill}'s loop template isn't a loop: {error}"),
            )
        })?;
        self.write_whole(name, bytes)?;
        Ok(target)
    }

    /// Whether the inbox events `from` to `through` of loop `name` hold a
    /// message from the person.
    pub(crate) fn took_message(
        &self,
        name: &LoopName,
        from: u64,
        through: u64,
    ) -> Result<bool, LoopError> {
        let count = u32::try_from(through.saturating_sub(from) + 1).unwrap_or(u32::MAX);
        Ok(self
            .inbox_after(name, from.saturating_sub(1), count, u64::MAX)?
            .iter()
            .any(|(_, event)| matches!(event, InboxEvent::Message { .. })))
    }

    /// What a wake of loop `name` that answers the person reads besides what
    /// they said now: the conversation before inbox event `from`, and the
    /// workspace's loops, each small enough that a turn is given it whole.
    pub(crate) fn answering_context(
        &self,
        name: &LoopName,
        from: u64,
        now: DateTime<Utc>,
    ) -> Result<Vec<ContextEntry>, LoopError> {
        let now_text = stamp(now);
        let (exchanges, earlier) = self.exchanges(name, from)?;
        let mut entries = vec![context::exchanges(
            name.as_str(),
            exchanges,
            earlier,
            from.saturating_sub(1),
            &now_text,
        )?];
        let host = crate::Host {
            status: HostStatus {
                on: true,
                status: "on".to_owned(),
            },
            troubles: Vec::new(),
        };
        let listing = crate::loops_view(self, ".", &host, now)?;
        let mut lines = Vec::new();
        for summary in &listing.loops {
            let value = serde_json::to_value(summary)
                .map_err(|error| LoopError::json("a loop's summary", &error))?;
            lines.push(loop_line(&value, now));
        }
        // What wants the person first, then the rest, as many as fit whole;
        // any past that by name, so the turn knows they're there.
        lines.sort_by_key(|(troubled, _, _)| !troubled);
        let (mut shown, mut also, mut size) = (Vec::new(), Vec::new(), 0);
        for (_, loop_name, line) in lines {
            if size + line.len() <= WORKSPACE_BYTES {
                size += line.len() + 8;
                shown.push(line);
            } else {
                also.push(loop_name);
            }
        }
        let at = listing.at.values().max().copied().unwrap_or_default();
        entries.push(context::workspace(shown, also, at, &now_text)?);
        Ok(entries)
    }

    /// The person's messages to loop `name` before inbox event `before` and
    /// its runs' replies, oldest first: the newest that fit, and how many
    /// earlier ones were left out. Each reply follows the last message its
    /// run took, by the inbox's order, not by any clock's.
    fn exchanges(&self, name: &LoopName, before: u64) -> Result<(Vec<Value>, usize), LoopError> {
        let mut all = Vec::new();
        self.each_inbox(name, |version, at, event| {
            if let InboxEvent::Message { text, about, .. } = event
                && version < before
            {
                all.push((
                    (version, 0),
                    json!({ "at": at, "from": "person", "text": text, "about": about }),
                ));
            }
        })?;
        let mut took = std::collections::BTreeMap::new();
        self.each_fact(name, |_, event| match event {
            RecordEvent::Woke { run, through, .. } => {
                took.insert(run, through);
            }
            RecordEvent::Proposed {
                run,
                proposal: Proposal::Reply { text },
                refused: None,
                at,
                ..
            } => {
                // A reply is given only by a wake that took a message.
                let place = took.get(&run).copied().unwrap_or(u64::MAX);
                all.push((
                    (place, 1),
                    json!({ "at": at, "from": name.as_str(), "run": run, "text": text }),
                ));
            }
            _ => {}
        })?;
        all.sort_by_key(|(place, _)| *place);
        let mut all: Vec<Value> = all.into_iter().map(|(_, exchange)| exchange).collect();
        for exchange in &mut all {
            if let Some(object) = exchange.as_object_mut() {
                object.retain(|_, value| !value.is_null());
            }
        }
        let mut kept = Vec::new();
        let mut bytes = 0;
        for exchange in all.iter().rev() {
            let mut exchange = exchange.clone();
            if let Some(text) = exchange["text"].as_str()
                && text.len() > EXCHANGE_TEXT
            {
                exchange["text"] = Value::String(format!(
                    "{}… (cut: its run's record holds it whole)",
                    cut(text, EXCHANGE_TEXT)
                ));
            }
            let size = exchange.to_string().len();
            if kept.len() == EXCHANGES || bytes + size > EXCHANGE_BYTES {
                break;
            }
            bytes += size;
            kept.push(exchange);
        }
        let earlier = all.len() - kept.len();
        kept.reverse();
        Ok((kept, earlier))
    }
}

/// How each message in loop `name`'s inbox is answered, by its version: the
/// run whose wake took it, and that run's reply once it settled.
pub(crate) fn message_answers(
    loops: &Loops,
    name: &LoopName,
) -> Result<std::collections::BTreeMap<u64, MessageAnswer>, LoopError> {
    use std::collections::BTreeMap;
    let mut took: Vec<(u64, u64, String)> = Vec::new();
    let mut replies: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut ended: BTreeMap<String, Ending> = BTreeMap::new();
    loops.each_fact(name, |_, event| match event {
        RecordEvent::Woke {
            run, from, through, ..
        } => took.push((from, through, run)),
        RecordEvent::Proposed {
            run,
            proposal: Proposal::Reply { text },
            refused: None,
            at,
            ..
        } => {
            replies.insert(run, (at, text));
        }
        RecordEvent::Settled { run, ending, .. } => {
            ended.insert(run, ending);
        }
        _ => {}
    })?;
    let mut answers = BTreeMap::new();
    let mut versions = Vec::new();
    loops.each_inbox(name, |version, _, event| {
        if matches!(event, InboxEvent::Message { .. }) {
            versions.push(version);
        }
    })?;
    for version in versions {
        // The latest wake that took it: a failed one's batch is taken again.
        let Some((_, _, run)) = took
            .iter()
            .rev()
            .find(|(from, through, _)| (*from..=*through).contains(&version))
        else {
            continue;
        };
        let (loop_name, run_text) = (name.as_str().into(), run.clone().into());
        let answer = match (replies.get(run), ended.get(run)) {
            (Some((at, text)), _) => MessageAnswer::Replied {
                loop_name,
                run: run_text,
                at: at.clone().into(),
                text: text.clone(),
            },
            (None, Some(ending)) => MessageAnswer::Unanswered {
                loop_name,
                run: run_text,
                why: unanswered(ending),
            },
            (None, None) => MessageAnswer::Answering {
                loop_name,
                run: run_text,
            },
        };
        answers.insert(version, answer);
    }
    Ok(answers)
}

/// Why a run that took the person's message ended without replying, in
/// their words: how it ended, never the receipt's label for it.
fn unanswered(ending: &Ending) -> String {
    let said = |why: &str| why.trim().trim_end_matches('.').to_owned();
    match ending {
        Ending::Closed { .. } => "You stopped it before it replied.".to_owned(),
        Ending::Refused { reason, .. } => format!("runx refused it: {}.", said(reason)),
        Ending::Failed { outcome, .. } | Ending::FailedAfterChange { outcome, .. }
            if outcome == "timed_out" =>
        {
            "It ran out of time before it replied.".to_owned()
        }
        Ending::Failed { why: Some(why), .. }
        | Ending::FailedAfterChange { why: Some(why), .. } => {
            format!("It failed before it replied: {}.", said(why))
        }
        Ending::Unavailable { why: Some(why), .. } => {
            format!(
                "Its model couldn't answer before it replied: {}.",
                said(why)
            )
        }
        _ => "It ended without a reply.".to_owned(),
    }
}

/// Whether method `method` of the package at `skill` answers messages.
pub(crate) fn method_answers(skill: &Path, method: &str) -> Result<bool, String> {
    let loaded =
        runx_runtime::load_validated_skill_package(skill).map_err(|error| error.to_string())?;
    loaded
        .package
        .profiles
        .values()
        .find_map(|profile| profile.methods.get(method))
        .map(|definition| definition.answers == Some(runx_parser::Answers::Messages))
        .ok_or_else(|| format!("{} has no method {method}", loaded.package.skill.name))
}

fn clock_now() -> DateTime<Utc> {
    crate::clock::now()
}

/// `text` cut at `bytes` or the char boundary before it.
fn cut(text: &str, bytes: usize) -> &str {
    let mut end = bytes.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// How long ago, or how far ahead, `at` is from `now`, in the largest unit.
fn ago(at: &str, now: DateTime<Utc>) -> String {
    let Ok(at) = DateTime::parse_from_rfc3339(at) else {
        return at.to_owned();
    };
    let seconds = (now - at.with_timezone(&Utc)).num_seconds();
    let (count, ahead) = (seconds.unsigned_abs(), seconds < 0);
    let span = match count {
        0..60 => format!("{count}s"),
        60..3_600 => format!("{}m", count / 60),
        3_600..86_400 => format!("{}h", count / 3_600),
        _ => format!("{}d", count / 86_400),
    };
    if ahead {
        format!("in {span}")
    } else {
        format!("{span} ago")
    }
}

/// One loop as the conversation is told it, in one line: what it calls, how
/// it stands and why, its last run and how it ended, when it next wakes, and
/// what of it waits on the person; with whether any of that wants them.
fn loop_line(summary: &Value, now: DateTime<Utc>) -> (bool, String, String) {
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let name = text(&summary["name"]).unwrap_or_default();
    let state = text(&summary["state"]).unwrap_or_else(|| "unknown".to_owned());
    let mut line = name.clone();
    if let Some(calls) = text(&summary["calls"]) {
        line.push_str(&format!(" ({calls})"));
    }
    line.push_str(&format!(": {state}"));
    if let Some(why) = text(&summary["why"]) {
        line.push_str(&format!(", {}", cut(&why, 200)));
    }
    let last = &summary["last"];
    if let Some(run) = text(&last["run"]) {
        let ended = text(&last["ending"]["outcome"]).unwrap_or_else(|| "ended".to_owned());
        line.push_str(&format!(
            ". Last run {run} {ended} {}",
            text(&last["at"])
                .map(|at| ago(&at, now))
                .unwrap_or_default()
        ));
        if let Some(said) = text(&last["line"]) {
            line.push_str(&format!(": {}", cut(&said, 120)));
        }
    }
    if let Some(next) = text(&summary["next_wake"]) {
        line.push_str(&format!(". Next wakes {}", ago(&next, now)));
    }
    let waiting = summary["waiting"].as_u64().unwrap_or(0);
    if waiting > 0 {
        line.push_str(&format!(". {waiting} run(s) wait on the person"));
    }
    let proposals = summary["proposals"].as_array().map_or(0, Vec::len);
    if proposals > 0 {
        line.push_str(&format!(". {proposals} proposal(s) wait on the person"));
    }
    line.push('.');
    let troubled = state != "running"
        || waiting > 0
        || proposals > 0
        || summary["failing"]
            .as_array()
            .is_some_and(|failing| !failing.is_empty());
    (troubled, name, line)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A message its run ended without answering says how in the person's
    /// words, never the receipt's label for the ending.
    #[test]
    fn an_unanswered_message_says_how_its_run_ended_in_the_persons_words() {
        let failed = |outcome: &str, why: Option<&str>| Ending::Failed {
            outcome: outcome.to_owned(),
            why: why.map(str::to_owned),
        };
        let said = [
            (
                Ending::Closed {
                    outcome: "host_closed".to_owned(),
                },
                "You stopped it before it replied.",
            ),
            (
                failed("failed", Some("its model called no tool.")),
                "It failed before it replied: its model called no tool.",
            ),
            (
                failed("timed_out", Some("it ran 30 minutes")),
                "It ran out of time before it replied.",
            ),
            (
                Ending::Refused {
                    outcome: "refused".to_owned(),
                    reason: "its day budget is spent".to_owned(),
                },
                "runx refused it: its day budget is spent.",
            ),
            (
                Ending::Answered {
                    outcome: "completed".to_owned(),
                },
                "It ended without a reply.",
            ),
        ];
        for (ending, words) in said {
            assert_eq!(unanswered(&ending), words, "{ending:?}");
        }
    }
}
