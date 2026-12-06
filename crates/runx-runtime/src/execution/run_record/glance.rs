//! A run at a glance, as a person's schedule shows it: what its model used,
//! when it waited on the person, and what each of their answers said. A fold
//! of the run's whole tree, read in commit order.

use std::collections::BTreeMap;

use runx_contracts::{Actor, JsonObject, JsonValue, ModelCallUsage, ResolutionRequest};
use serde::{Deserialize, Serialize};

use super::{
    CallOutcomeEvent, HoldEvent, RunEvent, RunRecordError, WaitingCallEvent, validate_run_id,
};
use crate::kernel::store::{Read, Source, tree_of};

/// The most events one page of the tree takes.
const PAGE: usize = 500;

/// What a run's tree did that a person sees on a schedule.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunGlance {
    /// How many calls it made to its model.
    pub model_calls: u32,
    /// What they used, summed.
    pub usage: ModelCallUsage,
    /// Each request it asks now, whoever's it is to answer, by address, with
    /// when it began asking it.
    pub asked: BTreeMap<String, String>,
    /// Each span it waited on a request a person answered, from when it
    /// asked to the answer, oldest first.
    pub waited: Vec<(String, String)>,
    /// The person's answers, oldest first.
    pub answers: Vec<GivenAnswer>,
    /// What its model last wrote, in its first line.
    pub last_words: Option<String>,
    /// What it returned as it sealed, in its first line.
    pub returned: Option<String>,
    /// Why it stopped short of completing, as the deciding layer said it.
    pub stopped: Option<String>,
    /// When its host closed it where it stood, and who did.
    pub closed: Option<(String, Actor)>,
    /// How many calls a model's turn made in its tree: none for a run whose
    /// model only replied.
    pub calls: u32,
    /// How many calls in its tree changed something, a turn's or a
    /// script's: claimed before they ran, for work that leaves something
    /// behind, and never cancelled since.
    pub changed: u32,
}

/// The most characters a run's line holds.
const LINE_MOST: usize = 120;

/// The most bytes of a sealed result a run's line is said from: one larger
/// says nothing in a line, and its run's view holds it.
const RETURNED_MOST: usize = 16 * 1024;

/// An answer the run admitted: when, who gave it, to what, and what it said.
#[derive(Clone, Debug, PartialEq)]
pub struct GivenAnswer {
    pub at: String,
    pub by: Actor,
    pub address: String,
    pub said: Said,
    /// The digest of the request it answered.
    pub request_digest: String,
    /// The request it answered, as the run asked it.
    pub request: Option<ResolutionRequest>,
    /// The answer as given: a decision with its reason, the method a
    /// purchase pays with and what the person revised, or a question's
    /// answers.
    pub value: JsonValue,
}

/// A person's decision in a run, as a later turn of its conversation is
/// told it: what they were asked, what they said, and their own words, so
/// what they decided stays decided past the turn that asked (control.md
/// 5c).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    /// What kind of request it answered: an `approval`, `questions` or a
    /// `payment`.
    pub request: String,
    /// What they were asked, as the run asked them.
    pub asked: String,
    /// What their answer said ([`Said::label`]).
    pub said: String,
    /// Their words: why not, the changes they asked for, what they revised
    /// or what they answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<String>,
}

/// The most characters of what a person was asked that a decision keeps:
/// enough to say which request it was, never the request's whole payload.
const ASKED_MOST: usize = 240;

impl GivenAnswer {
    /// The person's decision this answer is, when it's one that a later turn
    /// has to hold: a no, changes asked, an answer to questions, or a yes
    /// that revised what ran. A plain yes, or a retry sent again, decided
    /// nothing later turns read: what ran says so.
    #[must_use]
    pub fn decision(&self) -> Option<Decision> {
        if !self.by.is_person() {
            return None;
        }
        let value = self.value.as_object();
        let field = |name: &str| {
            value
                .and_then(|value| value.get(name))
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        };
        let words = match self.said {
            Said::Declined => field("reason"),
            Said::ChangesAsked => Some(field("changes")?),
            Said::Answered => Some(answers_in(value?)?),
            Said::Approved => Some(revised(value?.get("revise")?.as_object()?)?),
            Said::Retry(_) => return None,
        };
        let (request, asked) = match self.request.as_ref() {
            Some(ResolutionRequest::Approval { gate, .. }) => {
                ("approval", gate.reason.as_str().to_owned())
            }
            Some(ResolutionRequest::Input { questions, .. }) => (
                "questions",
                questions
                    .iter()
                    .map(|question| question.prompt.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            Some(ResolutionRequest::Purchase { purchase, .. }) => (
                "payment",
                format!("{}#{}", purchase.skill.as_str(), purchase.method.as_str()),
            ),
            _ => return None,
        };
        Some(Decision {
            request: request.to_owned(),
            asked: within(asked.trim(), ASKED_MOST),
            said: self.said.label().to_owned(),
            words,
        })
    }
}

/// A question's answers in words: each by the id it was asked by.
fn answers_in(answers: &JsonObject) -> Option<String> {
    let lines = answers
        .iter()
        .filter_map(|(id, answer)| {
            let answer = answer.as_object()?;
            let said = [answer.get("option"), answer.get("text")]
                .into_iter()
                .flatten()
                .filter_map(JsonValue::as_str)
                .collect::<Vec<_>>()
                .join(": ");
            (!said.is_empty()).then(|| format!("{id}: {said}"))
        })
        .collect::<Vec<_>>();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// What a yes revised, field by field, as the person set it.
fn revised(revise: &JsonObject) -> Option<String> {
    let lines = revise
        .iter()
        .map(|(field, value)| match value {
            JsonValue::String(text) => format!("{field}: {text}"),
            value => format!(
                "{field}: {}",
                serde_json::to_string(value).unwrap_or_default()
            ),
        })
        .collect::<Vec<_>>();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// `text` within `most` characters, cut at a character with an ellipsis.
fn within(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.to_owned();
    }
    let cut = text.chars().take(most).collect::<String>();
    format!("{}…", cut.trim_end())
}

impl RunGlance {
    /// The person's decisions in the run's tree, oldest first.
    #[must_use]
    pub fn decisions(&self) -> Vec<Decision> {
        self.answers
            .iter()
            .filter_map(GivenAnswer::decision)
            .collect()
    }
}

/// What an answer said, as a person reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Said {
    Approved,
    Declined,
    /// A no that asks what made it to make it again, changed (control.md 5b).
    ChangesAsked,
    /// To send a claimed call again, or not.
    Retry(bool),
    /// An answer to a question or a turn.
    Answered,
}

impl RunGlance {
    /// The run in one line, from its own record: why it stopped short, else
    /// what its model last wrote, else what it returned. A loop's run that
    /// told the person something is said by that instead, which its loop
    /// keeps.
    #[must_use]
    pub fn line(&self) -> Option<String> {
        self.stopped
            .clone()
            .or_else(|| self.last_words.clone())
            .or_else(|| self.returned.clone())
    }

    /// When it began asking the first of `waiting`, the requests a reader
    /// shows it waits on.
    #[must_use]
    pub fn waiting_since<'a>(&self, waiting: impl IntoIterator<Item = &'a str>) -> Option<&String> {
        waiting
            .into_iter()
            .filter_map(|address| self.asked.get(address))
            .min()
    }
}

impl Said {
    /// What the person did, as a call's caller is told it.
    #[must_use]
    pub const fn sentence(&self) -> &'static str {
        match self {
            Self::Approved => "The person approved it.",
            Self::Declined => "The person declined it.",
            Self::ChangesAsked => "The person asked for changes to it.",
            Self::Retry(true) => "The person had it sent again.",
            Self::Retry(false) => "The person chose not to send it again.",
            Self::Answered => "The person answered what it asked.",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Declined => "declined",
            Self::ChangesAsked => "changes asked",
            Self::Retry(true) => "sent again",
            Self::Retry(false) => "not sent again",
            Self::Answered => "answered",
        }
    }
}

/// A step of a run in the tree: the run's key, the step and its attempt.
type StepAt = (String, String, u32);

/// Run `run_id` at a glance, at the moment `read` reads.
///
/// # Errors
///
/// Returns why its tree couldn't be read.
pub fn glance(read: &Read<'_>, run_id: &str) -> Result<RunGlance, RunRecordError> {
    fold(read, validate_run_id(run_id)?)
}

/// The glance of the run at `run_id` at the moment `read` reads, kept as a
/// model of its tree where the store keeps models, and folded on in commit
/// order as the tree moves. What it asks is kept as the record keeps it: a
/// step's hold names all the step asks, a call that asks asks until its next
/// event, and a step that ended, or a run that sealed, asks nothing.
pub(super) fn fold(read: &Read<'_>, run_id: &str) -> Result<RunGlance, RunRecordError> {
    let folding = read.model(
        "run.glance",
        (super::standing::RUN_TREE, tree_of(run_id)),
        run_id,
        |read, folding: &mut Folding| folding.advance(read, run_id),
    )?;
    let mut glance = folding.glance.clone();
    glance.asked = folding
        .open
        .iter()
        .map(|(address, (since, _))| (address.clone(), since.clone()))
        .collect();
    let count = |which: fn(&Made) -> bool| {
        u32::try_from(folding.made.values().filter(|made| which(made)).count()).unwrap_or(u32::MAX)
    };
    glance.calls = count(|made| made.by_turn);
    glance.changed = count(|made| made.changed);
    Ok(glance)
}

/// A call of the tree: whether a model's turn made it, and whether it
/// changed something.
#[derive(Clone, Copy, Default)]
pub(super) struct Made {
    by_turn: bool,
    changed: bool,
}

/// A run tree's glance as far as it's folded: the glance, what the fold
/// keeps of the tree to go on, and the commit it's folded to.
#[derive(Clone, Default)]
pub(super) struct Folding {
    glance: RunGlance,
    /// The requests the tree asks now, by address: when it began asking
    /// each, and the step that asked.
    open: BTreeMap<String, (String, StepAt)>,
    /// Each call that waits on a request, with the address it waits at.
    calls: BTreeMap<(StepAt, u32), String>,
    /// Each request the run asked, by its digest, as the blob that holds it.
    asked: BTreeMap<String, String>,
    /// Each call the tree made.
    made: BTreeMap<(StepAt, u32), Made>,
    after: u64,
}

impl Folding {
    /// Fold on the tree's events committed after the commit it stands at.
    #[allow(clippy::too_many_lines)]
    fn advance(&mut self, store: &impl Source, run_id: &str) -> Result<(), RunRecordError> {
        let Self {
            glance,
            open,
            calls,
            asked,
            made,
            after,
        } = self;
        loop {
            let page = store.tree_after::<RunEvent>(run_id, *after, PAGE)?;
            let Some(last) = page.last() else {
                break;
            };
            *after = last.recorded.sequence;
            for event in page {
                let at = event.recorded.committed_at;
                let run = event.key;
                match event.recorded.event {
                    RunEvent::Started(started) if started.setup.is_some() => {
                        open.insert(
                            super::SETUP_REQUEST_ID.to_owned(),
                            (at, (run, String::new(), 0)),
                        );
                    }
                    // Setup completing names no one who answered it, so it ends
                    // its ask but no span the person waited.
                    RunEvent::SetupCompleted(_) => {
                        open.remove(super::SETUP_REQUEST_ID);
                    }
                    RunEvent::ModelCall(call) => {
                        glance.model_calls += 1;
                        if let Some(words) = call.call.text.as_deref().and_then(first_line) {
                            glance.last_words = Some(words);
                        }
                        if let Some(usage) = call.call.usage {
                            glance.usage.input_tokens += usage.input_tokens;
                            glance.usage.output_tokens += usage.output_tokens;
                            glance.usage.cached_input_tokens += usage.cached_input_tokens;
                        }
                    }
                    RunEvent::Suspended(suspended) => {
                        let step = (run, suspended.step_id, suspended.attempt);
                        let mut held = BTreeMap::new();
                        calls.retain(|(of, _), _| *of != step);
                        for ask in asks(suspended.hold) {
                            let since = open
                                .get(&ask.address)
                                .map_or_else(|| at.clone(), |(since, _)| since.clone());
                            held.insert(ask.address.clone(), (since, step.clone()));
                            if let Some(index) = ask.call {
                                calls.insert((step.clone(), index), ask.address);
                            }
                            asked.insert(ask.digest, ask.request);
                        }
                        open.retain(|_, (_, of)| *of != step);
                        open.extend(held);
                    }
                    RunEvent::Call(call) => {
                        // A call's events are on its step's calls stream: its
                        // step is its run's, as the step's hold and end name it.
                        let run = super::calls_run(&run, &call.step_id, call.attempt)
                            .map_or_else(|| run.clone(), str::to_owned);
                        let step = (run, call.step_id, call.attempt);
                        // A claim for work that leaves something behind changed
                        // it, unless its host cancelled the call before it acted.
                        let made = made.entry((step.clone(), call.index)).or_default();
                        made.by_turn |= call.turn.is_some();
                        match call.outcome {
                            CallOutcomeEvent::Claimed { effect: true, .. } => made.changed = true,
                            CallOutcomeEvent::Cancelled => made.changed = false,
                            _ => {}
                        }
                        let waits = match WaitingCallEvent::of(call.index, &call.outcome) {
                            Some(WaitingCallEvent::Request {
                                request_id,
                                request,
                                digest,
                                ..
                            }) => Some((request_id, request, digest)),
                            Some(WaitingCallEvent::Child { .. }) => continue,
                            None => None,
                        };
                        // What the call waited at before is over: it asks
                        // something else now, or it ended.
                        let was = match &waits {
                            Some((address, ..)) => {
                                calls.insert((step.clone(), call.index), address.clone())
                            }
                            None => calls.remove(&(step.clone(), call.index)),
                        };
                        if let Some(was) = was
                            && waits.as_ref().is_none_or(|(address, ..)| *address != was)
                        {
                            open.remove(&was);
                        }
                        if let Some((address, request, digest)) = waits {
                            open.entry(address).or_insert((at, step));
                            asked.insert(digest, request);
                        }
                    }
                    RunEvent::Step(ended) => {
                        let step = (run, ended.step_id, ended.attempt);
                        open.retain(|_, (_, of)| *of != step);
                        calls.retain(|(of, _), _| *of != step);
                    }
                    RunEvent::Answered(answered) => {
                        let value: JsonValue = store.blob_json(&answered.value)?;
                        if let Some((since, _)) = open.remove(&answered.request_id)
                            && answered.by.is_person()
                        {
                            glance.waited.push((since, at.clone()));
                        }
                        let request = asked
                            .get(&answered.request_digest)
                            .map(|blob| store.blob_json(blob))
                            .transpose()?;
                        glance.answers.push(GivenAnswer {
                            at,
                            by: answered.by,
                            address: answered.request_id,
                            said: said(&value),
                            request_digest: answered.request_digest,
                            request,
                            value,
                        });
                    }
                    RunEvent::Sealed(sealed) => {
                        open.retain(|_, (_, (of, ..))| *of != run);
                        calls.retain(|((of, ..), _), _| *of != run);
                        // How the run itself ended: a child's end is its own.
                        if run == run_id {
                            glance.stopped = sealed
                                .stop
                                .as_ref()
                                .and_then(|stop| first_line(&stop.reason));
                            glance.closed = sealed.closed_by.map(|by| (at, by));
                            if glance.stopped.is_none()
                                && let Some(digest) = &sealed.terminal_result
                                && let super::view::Returned::Whole(result) =
                                    super::view::result_at(store, run_id, digest, RETURNED_MOST)?
                            {
                                glance.returned = first_line(&in_words(&result));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }
}

/// A request a hold asks: where, its digest, the blob that holds it, and
/// the call that asked it, when a call did.
struct Ask {
    address: String,
    digest: String,
    request: String,
    call: Option<u32>,
}

/// Each request a hold asks, its own and its calls', whoever's each is to
/// answer: that's read as it's shown.
fn asks(hold: HoldEvent) -> Vec<Ask> {
    let own = |address, digest, request| Ask {
        address,
        digest,
        request,
        call: None,
    };
    match hold {
        HoldEvent::Request {
            request_id,
            request,
            digest,
            waiting,
            ..
        } => std::iter::once(own(request_id, digest, request))
            .chain(waiting.into_iter().filter_map(|call| match call {
                WaitingCallEvent::Request {
                    index,
                    request_id,
                    request,
                    digest,
                    ..
                } => Some(Ask {
                    address: request_id,
                    digest,
                    request,
                    call: Some(index),
                }),
                WaitingCallEvent::Child { .. } => None,
            }))
            .collect(),
        HoldEvent::Claimed {
            request_id,
            request,
            digest,
            ..
        }
        | HoldEvent::Retry {
            request_id,
            request,
            digest,
            ..
        } => vec![own(request_id, digest, request)],
        HoldEvent::Child { .. } => Vec::new(),
    }
}

pub(super) fn said(value: &JsonValue) -> Said {
    let JsonValue::Object(fields) = value else {
        return Said::Answered;
    };
    match (fields.get("approved"), fields.get("retry")) {
        (Some(JsonValue::Bool(true)), _) => Said::Approved,
        (Some(JsonValue::Bool(false)), _)
            if fields.get("changes").and_then(JsonValue::as_str).is_some() =>
        {
            Said::ChangesAsked
        }
        (Some(JsonValue::Bool(false)), _) => Said::Declined,
        (_, Some(JsonValue::Bool(retry))) => Said::Retry(*retry),
        _ => Said::Answered,
    }
}

/// A result as a line reads it, never as JSON: what it `said`, when it
/// says what it did in words, as an operation's `said` is its call's line;
/// else a text as it is, a list by how many it holds, and an object's
/// fields as `name: value` in its order, each a text, a number or a yes or
/// no as it is and a list by its count, an empty one or one that's an object
/// left out, which its run's view holds whole.
fn in_words(value: &JsonValue) -> String {
    if let JsonValue::Object(fields) = value
        && let Some(JsonValue::String(said)) = fields.get("said")
        && !said.trim().is_empty()
    {
        return said.clone();
    }
    let counted = |items: &[JsonValue]| match items.len() {
        1 => "1 item".to_owned(),
        count => format!("{count} items"),
    };
    let scalar = |value: &JsonValue| match value {
        JsonValue::String(text) => Some(text.clone()),
        JsonValue::Bool(yes) => Some(yes.to_string()),
        JsonValue::Number(_) => serde_json::to_string(value).ok(),
        JsonValue::Array(items) => Some(counted(items)),
        JsonValue::Null | JsonValue::Object(_) => None,
    };
    match value {
        JsonValue::Object(fields) => fields
            .iter()
            .filter_map(|(name, value)| scalar(value).map(|said| format!("{name}: {said}")))
            .collect::<Vec<_>>()
            .join("; "),
        value => scalar(value).unwrap_or_default(),
    }
}

/// The first line of `text` with words in it, at most [`LINE_MOST`]
/// characters, cut at a word with an ellipsis: a run's line.
pub fn first_line(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    if line.chars().count() <= LINE_MOST {
        return Some(line.to_owned());
    }
    let cut: String = line.chars().take(LINE_MOST - 1).collect();
    let cut = cut.rfind(' ').map_or(cut.as_str(), |space| &cut[..space]);
    Some(format!("{}…", cut.trim_end_matches([',', ';', ':', ' '])))
}

#[cfg(test)]
mod tests {
    use super::{first_line, in_words};

    /// A run whose model wrote nothing is said by what it returned, never
    /// as JSON: an object's fields by name, a list by its count, and its
    /// empty and nested ones left out.
    #[test]
    fn a_result_reads_as_its_words() -> Result<(), Box<dyn std::error::Error>> {
        let result = serde_json::from_value(serde_json::json!({
            "note": "Sam wrote: invoice 1042 is overdue.",
            "count": 2,
            "findings": [{"id": "GHSA-1"}, {"id": "GHSA-2"}],
            "gone": null,
            "meta": {"at": "now"},
        }))?;
        assert_eq!(
            in_words(&result),
            "note: Sam wrote: invoice 1042 is overdue.; count: 2; findings: 2 items"
        );
        // One that says what it did is said by that, whatever else it holds.
        let said = serde_json::from_value(serde_json::json!({
            "measured": ["2026-11-30"], "said": "Measured 30 Nov, every source read.",
        }))?;
        assert_eq!(in_words(&said), "Measured 30 Nov, every source read.");
        Ok(())
    }

    #[test]
    fn a_line_is_the_first_with_words_cut_at_a_word() {
        assert_eq!(
            first_line("\n  Wrote the brief.\nMore."),
            Some("Wrote the brief.".to_owned())
        );
        assert_eq!(first_line("  \n"), None);
        let long = "word ".repeat(40);
        let line = first_line(&long).unwrap_or_default();
        assert!(line.chars().count() <= 120, "{line}");
        assert!(line.ends_with("word…"), "{line}");
    }
}
