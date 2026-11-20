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
    /// Why it stopped short of completing, as the deciding layer said it.
    pub stopped: Option<String>,
    /// When its host closed it where it stood, and who did.
    pub closed: Option<(String, Actor)>,
}

/// The most characters a run's line holds.
const LINE_MOST: usize = 120;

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
    /// what its model last wrote. A loop's run that told the person
    /// something is said by that instead, which its loop keeps.
    #[must_use]
    pub fn line(&self) -> Option<String> {
        self.stopped.clone().or_else(|| self.last_words.clone())
    }

    /// When it began waiting on the person, while it does.
    #[must_use]
    pub fn waiting_since(&self) -> Option<&String> {
        self.waiting.values().min()
    }
}

impl Said {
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
    let run_id = validate_run_id(run_id)?;
    let mut glance = RunGlance::default();
    // The person's requests the run waits on now, by address, with when it
    // began waiting on each.
    let mut open: BTreeMap<String, String> = BTreeMap::new();
    // Each request the run asked, by its digest, as the blob that holds it.
    let mut asked: BTreeMap<String, String> = BTreeMap::new();
    let mut after = 0;
    loop {
        let page = store.tree_after::<RunEvent>(run_id, after, PAGE)?;
        let Some(last) = page.last() else {
            break;
        };
        after = last.sequence;
        for event in page {
            let at = event.recorded.committed_at;
            match event.recorded.event {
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
                    asked.extend(asks(&suspended.hold));
                    if let Some(address) = persons(&store, &suspended.hold)? {
                        open.entry(address).or_insert(at);
                    }
                }
                RunEvent::Answered(answered) => {
                    let value: JsonValue = store.blob_json(&answered.value)?;
                    if let Some(since) = open.remove(&answered.request_id) {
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
                    open.clear();
                    glance.stopped = sealed
                        .stop
                        .as_ref()
                        .and_then(|stop| first_line(&stop.reason));
                    glance.closed = sealed.closed_by.map(|by| (at, by));
                }
                _ => {}
            }
        }
    }
    glance.waiting = open;
    Ok(glance)
}

/// Each request a hold asks, its own and its calls', by its digest, as the
/// blob that holds it.
fn asks(hold: &HoldEvent) -> Vec<(String, String)> {
    match hold {
        HoldEvent::Request {
            request,
            digest,
            waiting,
            ..
        } => std::iter::once((digest.clone(), request.clone()))
            .chain(waiting.iter().filter_map(|call| match call {
                WaitingCallEvent::Request {
                    request, digest, ..
                } => Some((digest.clone(), request.clone())),
                WaitingCallEvent::Child { .. } => None,
            }))
            .collect(),
        HoldEvent::Claimed {
            request, digest, ..
        }
        | HoldEvent::Retry {
            request, digest, ..
        } => vec![(digest.clone(), request.clone())],
        HoldEvent::Child { .. } => Vec::new(),
    }
}

/// The address a hold waits on the person at, when it's a person's: an
/// approval, a question, a purchase, or a claimed call's acknowledgement.
fn persons(store: &KernelStore, hold: &HoldEvent) -> Result<Option<String>, RunRecordError> {
    let (request_id, request) = match hold {
        HoldEvent::Request {
            request_id,
            request,
            ..
        }
        | HoldEvent::Claimed {
            request_id,
            request,
            ..
        } => (request_id, request),
        HoldEvent::Retry { .. } | HoldEvent::Child { .. } => return Ok(None),
    };
    let request: ResolutionRequest = store.blob_json(request)?;
    Ok(match request {
        ResolutionRequest::Input { .. }
        | ResolutionRequest::Approval { .. }
        | ResolutionRequest::Purchase { .. }
        | ResolutionRequest::Retry {
            retry_after_seconds: 0,
            ..
        } => Some(request_id.clone()),
        ResolutionRequest::Turn { .. }
        | ResolutionRequest::Retry { .. }
        | ResolutionRequest::Wait { .. } => None,
    })
}

fn said(value: &JsonValue) -> Said {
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
    use super::first_line;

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
