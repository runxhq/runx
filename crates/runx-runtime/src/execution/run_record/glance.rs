//! A run at a glance, as a person's schedule shows it: what its model used,
//! when it waited on the person, and what each of their answers said. A fold
//! of the run's whole tree, read in commit order.

use std::collections::BTreeMap;

use runx_contracts::{Actor, JsonValue, ModelCallUsage, ResolutionRequest};

use super::{HoldEvent, RunEvent, RunRecordError, WaitingCallEvent, validate_run_id};
use crate::kernel::store::KernelStore;
use crate::paths::RunxPaths;

/// The most events one page of the tree takes.
const PAGE: usize = 500;

/// What a run's tree did that a person sees on a schedule.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunGlance {
    /// How many calls it made to its model.
    pub model_calls: u32,
    /// What they used, summed.
    pub usage: ModelCallUsage,
    /// Each request it waits on the person at now, by address, with when it
    /// began waiting on it.
    pub waiting: BTreeMap<String, String>,
    /// Each span it waited on the person and was answered, oldest first.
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

/// What an answer said, as a person reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Said {
    Approved,
    Declined,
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

    /// When it began waiting on the person, while it does.
    #[must_use]
    pub fn waiting_since(&self) -> Option<&String> {
        self.waiting.values().min()
    }
}

impl Said {
    /// What the person did, as a call's caller is told it.
    #[must_use]
    pub const fn sentence(&self) -> &'static str {
        match self {
            Self::Approved => "The person approved it.",
            Self::Declined => "The person declined it.",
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
            Self::Retry(true) => "sent again",
            Self::Retry(false) => "not sent again",
            Self::Answered => "answered",
        }
    }
}

/// A step of a run in the tree: the run's key, the step and its attempt.
type StepAt = (String, String, u32);

/// Run `run_id` of the workspace at `cwd`, at a glance.
///
/// # Errors
///
/// Returns why its tree couldn't be read.
pub fn glance(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
) -> Result<RunGlance, RunRecordError> {
    let paths = RunxPaths::resolve(env, cwd);
    let store = KernelStore::for_project(&paths)?;
    fold(&store, validate_run_id(run_id)?)
}

/// The glance of the run at `run_id` in `store`: its tree folded in commit
/// order. What it waits on the person at is kept as the record keeps it: a
/// step's hold names all the step waits on, a call that asks waits until
/// its next event, and a step that ended, or a run that sealed, waits on
/// nothing.
pub(super) fn fold(store: &KernelStore, run_id: &str) -> Result<RunGlance, RunRecordError> {
    // A tree is only ever appended to, in commit order, and its glance a fold
    // of it in that order: what this process folded of it before is folded on
    // from the commit it stood at. A store behind that commit is another, and
    // its tree is folded whole.
    let key = (store.key(), run_id.to_owned());
    let position = store.position()?;
    let mut folding = folds()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
        .filter(|folding| folding.after <= position)
        .cloned()
        .unwrap_or_default();
    let from = folding.after;
    folding.advance(store, run_id)?;
    if folding.after != from {
        folds()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key, folding.clone());
    }
    let Folding {
        mut glance, open, ..
    } = folding;
    glance.waiting = open
        .into_iter()
        .map(|(address, (since, _))| (address, since))
        .collect();
    Ok(glance)
}

/// Each run tree this process glanced, by its store and its run.
type Folds = std::collections::HashMap<(String, String), Folding>;

fn folds() -> &'static std::sync::Mutex<Folds> {
    static FOLDS: std::sync::OnceLock<std::sync::Mutex<Folds>> = std::sync::OnceLock::new();
    FOLDS.get_or_init(std::sync::Mutex::default)
}

/// A run tree's glance as far as it's folded: the glance, what the fold
/// keeps of the tree to go on, and the commit it's folded to.
#[derive(Clone, Default)]
struct Folding {
    glance: RunGlance,
    /// The person's requests the tree waits on now, by address: when it
    /// began waiting on each, and the step that asked.
    open: BTreeMap<String, (String, StepAt)>,
    /// Each call that waits on a request, with the address it waits at.
    calls: BTreeMap<(StepAt, u32), String>,
    /// Each request the run asked, by its digest, as the blob that holds it.
    asked: BTreeMap<String, String>,
    after: u64,
}

impl Folding {
    /// Fold on the tree's events committed after the commit it stands at.
    fn advance(&mut self, store: &KernelStore, run_id: &str) -> Result<(), RunRecordError> {
        let Self {
            glance,
            open,
            calls,
            asked,
            after,
        } = self;
        advance(store, run_id, glance, open, calls, asked, after)
    }
}

#[allow(clippy::too_many_lines)]
fn advance(
    store: &KernelStore,
    run_id: &str,
    glance: &mut RunGlance,
    open: &mut BTreeMap<String, (String, StepAt)>,
    calls: &mut BTreeMap<(StepAt, u32), String>,
    asked: &mut BTreeMap<String, String>,
    after: &mut u64,
) -> Result<(), RunRecordError> {
    loop {
        let page = store.tree_after::<RunEvent>(run_id, *after, PAGE)?;
        let Some(last) = page.last() else {
            break;
        };
        *after = last.sequence;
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
                RunEvent::SetupCompleted(_) => {
                    if let Some((since, _)) = open.remove(super::SETUP_REQUEST_ID) {
                        glance.waited.push((since, at));
                    }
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
                        if ask.persons && persons(store, &ask.request)? {
                            let since = open
                                .get(&ask.address)
                                .map_or_else(|| at.clone(), |(since, _)| since.clone());
                            held.insert(ask.address.clone(), (since, step.clone()));
                        }
                        if let Some(index) = ask.call {
                            calls.insert((step.clone(), index), ask.address);
                        }
                        asked.insert(ask.digest, ask.request);
                    }
                    open.retain(|_, (_, of)| *of != step);
                    open.extend(held);
                }
                RunEvent::Call(call) => {
                    let step = (run, call.step_id, call.attempt);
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
                        if persons(store, &request)? {
                            open.entry(address).or_insert((at, step));
                        }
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
                    if let Some((since, _)) = open.remove(&answered.request_id) {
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

/// A request a hold asks: where, its digest, the blob that holds it,
/// whether it may be the person's to answer, and the call that asked it,
/// when a call did.
struct Ask {
    address: String,
    digest: String,
    request: String,
    persons: bool,
    call: Option<u32>,
}

/// Each request a hold asks, its own and its calls'. A bounded retry is the
/// driver's to run when it's due, never the person's.
fn asks(hold: HoldEvent) -> Vec<Ask> {
    let own = |address, digest, request, persons| Ask {
        address,
        digest,
        request,
        persons,
        call: None,
    };
    match hold {
        HoldEvent::Request {
            request_id,
            request,
            digest,
            waiting,
        } => std::iter::once(own(request_id, digest, request, true))
            .chain(waiting.into_iter().filter_map(|call| match call {
                WaitingCallEvent::Request {
                    index,
                    request_id,
                    request,
                    digest,
                } => Some(Ask {
                    address: request_id,
                    digest,
                    request,
                    persons: true,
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
        } => vec![own(request_id, digest, request, true)],
        HoldEvent::Retry {
            request_id,
            request,
            digest,
            ..
        } => vec![own(request_id, digest, request, false)],
        HoldEvent::Child { .. } => Vec::new(),
    }
}

/// Whether the request in blob `request` is the person's to answer: an
/// approval, a question, a purchase, or a claimed act's acknowledgement.
fn persons(store: &KernelStore, request: &str) -> Result<bool, RunRecordError> {
    Ok(match store.blob_json::<ResolutionRequest>(request)? {
        ResolutionRequest::Input { .. }
        | ResolutionRequest::Approval { .. }
        | ResolutionRequest::Purchase { .. }
        | ResolutionRequest::Retry {
            retry_after_seconds: 0,
            ..
        } => true,
        ResolutionRequest::Turn { .. }
        | ResolutionRequest::Retry { .. }
        | ResolutionRequest::Setup { .. }
        | ResolutionRequest::Wait { .. } => false,
    })
}

pub(super) fn said(value: &JsonValue) -> Said {
    let JsonValue::Object(fields) = value else {
        return Said::Answered;
    };
    match (fields.get("approved"), fields.get("retry")) {
        (Some(JsonValue::Bool(true)), _) => Said::Approved,
        (Some(JsonValue::Bool(false)), _) => Said::Declined,
        (_, Some(JsonValue::Bool(retry))) => Said::Retry(*retry),
        _ => Said::Answered,
    }
}

/// A result as a line reads it, never as JSON: a text as it is, a list by
/// how many it holds, and an object's fields as `name: value` in its order,
/// each a text, a number or a yes or no as it is and a list by its count,
/// an empty one or one that's an object left out, which its run's view
/// holds whole.
fn in_words(value: &JsonValue) -> String {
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
            "count: 2; findings: 2 items; note: Sam wrote: invoice 1042 is overdue."
        );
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
