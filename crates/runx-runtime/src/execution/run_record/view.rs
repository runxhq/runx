//! One run as a person reads it (`runx.run.v1`, control §6): its trace, a
//! model of its whole run read folded on as it moves, at one moment. Each step attempt in
//! the order it began; an agent step's rounds, each a call at the model and
//! the calls its reply asked for; how long each call took, from its claim or
//! a read's start; and what's worth a look in how it spent its model.

use std::collections::BTreeMap;

use runx_contracts::views::{
    Finding, Position, RunAnswer, RunCall, RunRound, RunStep, RunView, RunViewSchema, Span,
    StepEnd, WakeUsage,
};

use runx_contracts::{ModelCallSent, RunCallOutcome, RunEventFact};

use super::{RunEvent, RunRecordError};
use crate::kernel::store::{Read, Source, tree_of};
use crate::paths::RunxPaths;

/// A part of what the model read is worth a look when it went again in at
/// least this many rounds of a step.
const REPEATED_ROUNDS: u32 = 2;
/// And when it was at least this share of every byte the step sent, in
/// hundredths of a percent.
const REPEATED_SHARE_BP: u32 = 2_500;

/// What a sealed run returned, as its record keeps it: whole, or past the
/// bytes its reader takes.
#[derive(Clone, Debug, PartialEq)]
pub enum Returned {
    Whole(runx_contracts::JsonValue),
    TooLarge,
    /// A step of the run read what's labelled `local_only`, so what it
    /// returned is shown to the person and given to no model.
    LocalOnly,
}

/// What run `run_id` returned, as a model is given it, at the moment `read`
/// reads, once it sealed a result: whole when it's at most `most` bytes, and
/// never when a step of the run read what's labelled `local_only`, since
/// what a run returns keeps the labels of every step it ran
/// (`workflow_run_labels`). None while it runs, or when it sealed none. A
/// person's view of the run reads it whole.
///
/// # Errors
///
/// Returns why its record couldn't be read.
pub fn returned(
    read: &Read<'_>,
    run_id: &str,
    most: usize,
) -> Result<Option<Returned>, RunRecordError> {
    let run_id = super::validate_run_id(run_id)?;
    let Some(returned) = sealed_result(read, run_id, most)? else {
        return Ok(None);
    };
    for recorded in read.read_stream::<RunEvent>(run_id)? {
        if let RunEvent::Step(step) = recorded.event
            && read
                .blob_json::<super::RecordedStep>(&step.record)?
                .labels
                .is_local_only()
        {
            return Ok(Some(Returned::LocalOnly));
        }
    }
    Ok(Some(returned))
}

/// The result run `run_id` sealed in `store`, read up to `most` bytes.
pub(super) fn sealed_result(
    store: &impl Source,
    run_id: &str,
    most: usize,
) -> Result<Option<Returned>, RunRecordError> {
    let Some(latest) = super::standing_event(store, run_id)? else {
        return Ok(None);
    };
    let RunEvent::Sealed(seal) = latest.event else {
        return Ok(None);
    };
    seal.terminal_result
        .as_deref()
        .map(|digest| result_at(store, run_id, digest, most))
        .transpose()
}

/// The result run `run_id` sealed as blob `digest`, read up to `most` bytes.
pub(super) fn result_at(
    store: &impl Source,
    run_id: &str,
    digest: &str,
    most: usize,
) -> Result<Returned, RunRecordError> {
    let most = i64::try_from(most).unwrap_or(i64::MAX);
    Ok(match store.blob_up_to(digest, most)? {
        Some(bytes) => Returned::Whole(serde_json::from_slice(&bytes).map_err(|error| {
            super::read::invalid(run_id, format!("the sealed result: {error}"))
        })?),
        None => Returned::TooLarge,
    })
}

/// Run `run_id` of the workspace at `cwd`, in full, at the moment `read`
/// reads: how it stands, its glance and its trace, each a model of its
/// history, with whether a driver holds it read now.
///
/// # Errors
///
/// Returns that there's no such run, or why its record couldn't be read.
pub fn run_view(
    read: &Read<'_>,
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
) -> Result<RunView, RunRecordError> {
    let paths = RunxPaths::resolve(env, cwd);
    let run_id = super::validate_run_id(run_id)?;
    {
        let standing = super::standing::standing_in(read, &paths, run_id)?.ok_or_else(|| {
            RunRecordError::UnknownRun {
                run_id: run_id.to_owned(),
            }
        })?;
        let glance = super::glance::fold(read, run_id)?;
        let traced = read.model(
            "run.trace",
            (super::standing::RUN_TREE, tree_of(run_id)),
            run_id,
            |read, traced: &mut Traced| traced.advance(read, &paths, run_id),
        )?;
        let steps = traced.fold.steps.values().cloned().collect::<Vec<_>>();
        let findings = findings(&steps);
        // Inline the result independently of the trace. Keep a large result
        // in its sealed record instead of exceeding the control transport
        // frame.
        let (result, result_too_large) = match &traced.result {
            Some(Returned::Whole(result)) => (Some(result.clone()), false),
            Some(Returned::TooLarge) => (None, true),
            Some(Returned::LocalOnly) | None => (None, false),
        };
        let driven = standing.run.driven;
        let waiting_since = glance
            .waiting_since(
                standing
                    .waiting
                    .iter()
                    .filter(|waited| super::persons(&waited.request, driven))
                    .map(|waited| waited.address.as_str()),
            )
            .cloned();
        Ok(RunView {
            schema: RunViewSchema::V1,
            at: Position::from([(read.store().key(), read.at())]),
            run: standing.run,
            line: glance.line(),
            result,
            result_too_large,
            waiting: standing.waiting,
            waiting_since,
            wake: None,
            usage: (glance.model_calls > 0).then_some(WakeUsage {
                calls: glance.model_calls,
                tokens: glance.usage,
            }),
            cost_micro_usd: traced.fold.cost,
            answers: glance
                .answers
                .into_iter()
                .map(|answer| RunAnswer {
                    address: answer.address.into(),
                    at: answer.at.into(),
                    by: answer.by,
                    said: answer.said.label().into(),
                    request: answer.request,
                    value: answer.value,
                })
                .collect(),
            waited: glance
                .waited
                .into_iter()
                .map(|(from, until)| Span {
                    from: from.into(),
                    until: until.into(),
                })
                .collect(),
            steps,
            findings,
        })
    }
}

/// A run's trace as far as it's folded: its tree's events, as a run read
/// projects them, folded on in commit order into its steps, with what each
/// call acted on, from the input its own event names, and the result it
/// sealed.
#[derive(Clone, Default)]
struct Traced {
    fold: Fold,
    /// What a call acted on, by the digest of the input it was made with.
    subjects: BTreeMap<String, Option<String>>,
    /// What it returned, once its own seal is folded.
    result: Option<Returned>,
    /// The tree's last commit folded.
    after: u64,
}

impl Traced {
    /// Fold on what run `run_id`'s tree committed since it was folded, as
    /// `fold` reads it, in the paths `paths` give it.
    fn advance(
        &mut self,
        fold: &Read<'_>,
        paths: &RunxPaths,
        run_id: &str,
    ) -> Result<(), RunRecordError> {
        let mut sealed = false;
        loop {
            let page = fold.tree_after::<RunEvent>(run_id, self.after, TRACE_PAGE)?;
            let Some(last) = page.last() else {
                break;
            };
            self.after = last.recorded.sequence;
            for event in page {
                sealed |=
                    event.key == run_id && matches!(event.recorded.event, RunEvent::Sealed(_));
                // Where a call's input is kept: its blob, as its event names
                // it. The fact's `input_digest` is the input's identity, its
                // canonical digest, which is no address of the bytes kept.
                let kept = match &event.recorded.event {
                    RunEvent::Call(call) => Some(call.input.clone()),
                    _ => None,
                };
                if let Some(record) = super::read::project(fold, paths, &event.key, event.recorded)?
                {
                    // What a call acted on is read from the input it was
                    // made with, once for each input.
                    let subject = match (&record.event, kept) {
                        (RunEventFact::Call { target, .. }, Some(kept)) => self
                            .subjects
                            .entry(kept.clone())
                            .or_insert_with(|| subject(fold, target, kept.as_str()))
                            .clone(),
                        _ => None,
                    };
                    self.fold.event(
                        record.stream.as_str(),
                        record.committed_at.as_str(),
                        record.event,
                        subject,
                    );
                }
            }
        }
        if sealed {
            self.result = sealed_result(fold, run_id, RESULT_MOST)?;
        }
        Ok(())
    }
}

/// The most events one page of a trace takes.
const TRACE_PAGE: usize = 500;

/// The most bytes of a sealed result a view, or a read of a run, holds
/// whole.
pub(super) const RESULT_MOST: usize = 256 * 1024;

/// The run's steps as its events fold, with those of the runs its calls
/// started, keyed by the order each attempt began.
#[derive(Clone, Default)]
struct Fold {
    steps: BTreeMap<usize, RunStep>,
    /// Each step attempt's key in `steps`, by its run and `<step>@<attempt>`:
    /// two runs' steps never share one, whatever their ids.
    order: BTreeMap<String, usize>,
    /// The latest event's time in each step attempt: the start of a call
    /// that records none of its own.
    latest: BTreeMap<String, String>,
    /// Each call's start, by its step attempt and index, from its claim or
    /// a read's start: a call made again in a later attempt starts again.
    begun: BTreeMap<String, (String, bool)>,
    /// Each run under the root, by its id, with the address of what started
    /// it, as its first event records: a call, or a step that calls a skill.
    started: BTreeMap<String, String>,
    cost: Option<u64>,
}

/// One step attempt of a run in the tree: the run, and the step in it.
struct At<'a> {
    /// The run the step is a step of: the root, or a run under it.
    run: &'a str,
    step: &'a str,
    attempt: u32,
}

impl<'a> At<'a> {
    /// The step attempt an event of `stream` is about. A step's calls are on
    /// its attempt's own stream; its start and end are on its run's.
    fn of(stream: &'a str, step: &'a str, attempt: u32) -> Self {
        let run = super::calls_run(stream, step, attempt).unwrap_or(stream);
        Self { run, step, attempt }
    }

    fn key(&self) -> String {
        format!("{}/{}@{}", self.run, self.step, self.attempt)
    }

    /// The step's address, as its run's requests are addressed: where its
    /// turn is worked.
    fn address(&self) -> String {
        super::request_address(self.run, self.step)
    }

    /// The address of this step's call `index`.
    fn call(&self, index: u32) -> String {
        super::request_address(self.run, &format!("{}/{index}", self.step))
    }
}

impl Fold {
    fn step(&mut self, of: &At<'_>, at: &str) -> &mut RunStep {
        let next = self.order.len();
        let index = *self.order.entry(of.key()).or_insert(next);
        // The calls a call made itself, as a turn's script does, are under
        // that call; any other step is under what started its run.
        let under = if super::is_call_step(of.step) {
            Some(of.address())
        } else {
            self.started.get(of.run).cloned()
        };
        self.steps.entry(index).or_insert_with(|| RunStep {
            step: of.step.into(),
            address: of.address().into(),
            attempt: of.attempt,
            under: under.map(Into::into),
            started: at.into(),
            ended: None,
            rounds: Vec::new(),
            calls: Vec::new(),
        })
    }

    fn event(&mut self, stream: &str, at: &str, event: RunEventFact, subject: Option<String>) {
        match event {
            // A run under the root says what started it before anything
            // else of it is recorded.
            RunEventFact::ChildStarted {
                parent, step_id, ..
            } => {
                self.started.insert(
                    stream.to_owned(),
                    super::request_address(parent.as_str(), step_id.as_str()),
                );
            }
            RunEventFact::ModelCall {
                step_id,
                attempt,
                call,
            } => {
                if let Some(cost) = call.cost_micro_usd {
                    self.cost = Some(self.cost.unwrap_or_default() + cost);
                }
                let of = At::of(stream, &step_id, attempt);
                self.latest.insert(of.key(), call.ended_at.to_string());
                let step = self.step(&of, call.started_at.as_str());
                match step.rounds.last_mut() {
                    Some(round) if round.round == call.round => round.model_calls.push(*call),
                    _ => step.rounds.push(RunRound {
                        round: call.round,
                        model_calls: vec![*call],
                        calls: Vec::new(),
                    }),
                }
            }
            RunEventFact::Call {
                step_id,
                attempt,
                index,
                target,
                outcome,
                ..
            } => {
                let of = At::of(stream, &step_id, attempt);
                let address = of.call(index);
                let begun = format!("{}#{index}", of.key());
                let before = self.latest.insert(of.key(), at.to_owned());
                let starting = matches!(
                    *outcome,
                    RunCallOutcome::Claimed { .. } | RunCallOutcome::Executing
                );
                if starting {
                    self.begun.entry(begun.clone()).or_insert((
                        at.to_owned(),
                        matches!(*outcome, RunCallOutcome::Claimed { .. }),
                    ));
                }
                let (started, claimed) = self
                    .begun
                    .get(&begun)
                    .cloned()
                    .unwrap_or_else(|| (before.unwrap_or_else(|| at.to_owned()), false));
                let settled = !matches!(
                    *outcome,
                    RunCallOutcome::Claimed { .. }
                        | RunCallOutcome::Executing
                        | RunCallOutcome::Pending { .. }
                        | RunCallOutcome::Child { .. }
                );
                let call = RunCall {
                    address: address.as_str().into(),
                    target,
                    started: started.into(),
                    ended: settled.then(|| at.into()),
                    result: result(&outcome),
                    outcome: *outcome,
                    claimed,
                    subject,
                };
                let step = self.step(&of, at);
                let calls = match step.rounds.last_mut() {
                    Some(round) => &mut round.calls,
                    None => &mut step.calls,
                };
                // A call's later event replaces its earlier one: it stands
                // as it settled.
                match calls
                    .iter_mut()
                    .find(|existing| existing.address.as_str() == address)
                {
                    Some(existing) => *existing = call,
                    None => calls.push(call),
                }
            }
            RunEventFact::Step {
                step_id,
                attempt,
                succeeded,
                reason,
                ..
            } => {
                let of = At::of(stream, &step_id, attempt);
                self.step(&of, at).ended = Some(StepEnd {
                    at: at.into(),
                    succeeded,
                    reason,
                });
            }
            RunEventFact::Suspended {
                step_id, attempt, ..
            } => {
                let of = At::of(stream, &step_id, attempt);
                self.step(&of, at);
            }
            _ => {}
        }
    }
}

/// What's worth a look in each step's rounds, worst first: a part that went
/// again round after round and was a large share of what the step sent,
/// then a round spent on one call that only read.
fn findings(steps: &[RunStep]) -> Vec<Finding> {
    let mut repeated = Vec::new();
    let mut one_read = Vec::new();
    for step in steps {
        let sent = step
            .rounds
            .iter()
            .filter_map(|round| round.model_calls.last()?.sent)
            .collect::<Vec<_>>();
        let total: u64 = sent.iter().map(ModelCallSent::total).sum();
        if let Some(total) = std::num::NonZeroU64::new(total) {
            for (part, take) in PARTS {
                let sizes = sent.iter().map(take).filter(|bytes| *bytes > 0);
                let rounds = u32::try_from(sizes.clone().count()).unwrap_or(u32::MAX);
                let bytes: u64 = sizes.clone().sum();
                let share_bp = u32::try_from(bytes.saturating_mul(10_000) / total).unwrap_or(0);
                if rounds >= REPEATED_ROUNDS && share_bp >= REPEATED_SHARE_BP {
                    repeated.push(Finding::Repeated {
                        step: step.step.clone(),
                        part: (*part).into(),
                        bytes: sizes.max().unwrap_or_default(),
                        rounds,
                        of: u32::try_from(step.rounds.len()).unwrap_or(u32::MAX),
                        share_bp,
                    });
                }
            }
        }
        for round in &step.rounds {
            if let [call] = round.calls.as_slice()
                && !call.claimed
                && matches!(
                    call.outcome,
                    RunCallOutcome::Completed {
                        succeeded: true,
                        ..
                    }
                )
                && reads(&call.target)
            {
                one_read.push(Finding::OneRead {
                    step: step.step.clone(),
                    round: round.round,
                    address: call.address.clone(),
                    bytes: round
                        .model_calls
                        .last()
                        .and_then(|call| call.sent.as_ref())
                        .map_or(0, ModelCallSent::total),
                });
            }
        }
    }
    repeated.sort_by_key(|finding| match finding {
        Finding::Repeated { share_bp, .. } => std::cmp::Reverse(*share_bp),
        Finding::OneRead { .. } => std::cmp::Reverse(0),
    });
    repeated.extend(one_read);
    repeated
}

/// The parts of what a round sends that go again each round by design, as a
/// round's transcript doesn't.
type Part = fn(&ModelCallSent) -> u64;
const PARTS: &[(&str, Part)] = &[
    ("policy", |sent| sent.policy),
    ("instructions", |sent| sent.instructions),
    ("manuals", |sent| sent.manuals),
    ("context", |sent| sent.context),
    ("calls", |sent| sent.calls),
    ("tools", |sent| sent.tools),
];

/// Whether a call that wasn't claimed only read: a native tool or an
/// operation, as a skill's child run, an ask and a load aren't.
const fn reads(target: &runx_contracts::CallTarget) -> bool {
    matches!(
        target,
        runx_contracts::CallTarget::Tool { .. } | runx_contracts::CallTarget::Operation { .. }
    )
}

/// The fields of a call's input that name what it acts on, in the order
/// they're looked for.
const SUBJECTS: &[&str] = &[
    "path",
    "url",
    "uri",
    "to",
    "repository",
    "repo",
    "number",
    "id",
    "loop",
    "run",
    "call",
    "skill",
    "connector",
    "name",
    "query",
    "subject",
    "title",
    "key",
    "stream",
];
/// The longest a subject or a result line is shown.
const LINE: usize = 120;

/// What a call to `target` made with the input blob `input` acted on.
fn subject(
    store: &impl Source,
    target: &runx_contracts::CallTarget,
    input: &str,
) -> Option<String> {
    let input = store.blob_json::<runx_contracts::JsonValue>(input).ok()?;
    // An operation call's arguments are its `input`; any other call's are
    // its input itself.
    let input = match target {
        runx_contracts::CallTarget::Operation { .. } => {
            input.as_object()?.get("input")?.as_object()?.clone()
        }
        _ => input.as_object()?.clone(),
    };
    SUBJECTS.iter().find_map(|key| {
        let text = match input.get(*key)? {
            runx_contracts::JsonValue::String(text) => text.clone(),
            runx_contracts::JsonValue::Number(number) => number.to_string(),
            runx_contracts::JsonValue::Array(items) => items
                .iter()
                .filter_map(|item| match item {
                    runx_contracts::JsonValue::String(text) => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join(", "),
            _ => return None,
        };
        (!text.trim().is_empty()).then(|| line(&text))
    })
}

/// How a call came out: what it came to, in a line, or why it didn't, whole,
/// since the cause of a refusal is often its last part.
fn result(outcome: &RunCallOutcome) -> Option<String> {
    Some(match outcome {
        RunCallOutcome::Completed {
            line: Some(said), ..
        } => line(said.as_str()),
        RunCallOutcome::Completed {
            reason: Some(reason),
            ..
        }
        | RunCallOutcome::Refused { reason }
        | RunCallOutcome::Failed { reason } => reason.as_str().trim().to_owned(),
        RunCallOutcome::Declined { said } => said.as_ref().map_or_else(
            || "Declined".to_owned(),
            |said| format!("Declined: {}", said.as_str().trim()),
        ),
        RunCallOutcome::ChangesAsked { changes } => {
            format!("Asked for changes: {}", changes.as_str().trim())
        }
        RunCallOutcome::Completed {
            succeeded: true,
            outputs,
            ..
        } if !outputs.is_empty() => outputs
            .iter()
            .map(|output| output.output.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        RunCallOutcome::Completed {
            succeeded: true, ..
        } => "done".to_owned(),
        RunCallOutcome::Completed { .. } => "failed".to_owned(),
        RunCallOutcome::Cancelled => "cancelled".to_owned(),
        RunCallOutcome::Waited { .. } => "waited".to_owned(),
        _ => return None,
    })
}

fn line(text: &str) -> String {
    let first = text.lines().next().unwrap_or_default().trim();
    match first.char_indices().nth(LINE) {
        Some((cut, _)) => format!("{}…", &first[..cut]),
        None => first.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use runx_contracts::RunCallOutcome;
    use runx_contracts::schema::NonEmptyString;

    /// A refusal's cause is often its last part, so why a call didn't run is
    /// whole; what one came to is a line.
    #[test]
    fn why_a_call_didnt_run_is_whole_and_what_it_came_to_a_line()
    -> Result<(), Box<dyn std::error::Error>> {
        let why = format!(
            "no term covers this call: {}its packages [runx/agent] don't cover [project:agent]",
            "term 0 of the run's delegation on runx: its verbs [read] don't cover [write]; "
                .repeat(3)
        );
        let refused = RunCallOutcome::Refused {
            reason: NonEmptyString::new(why.clone()).ok_or("a reason")?,
        };
        assert_eq!(super::result(&refused), Some(why));
        let said = "x".repeat(200);
        let completed = RunCallOutcome::Completed {
            succeeded: true,
            receipt_id: NonEmptyString::new("sha256:receipt").ok_or("an id")?,
            output: runx_contracts::JsonObject::new(),
            outputs: Vec::new(),
            reason: None,
            line: NonEmptyString::new(said),
        };
        let line = super::result(&completed).ok_or("a line")?;
        assert_eq!(line.chars().count(), super::LINE + 1, "{line}");
        assert!(line.ends_with('…'), "{line}");
        Ok(())
    }
}
