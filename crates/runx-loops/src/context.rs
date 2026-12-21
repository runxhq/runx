//! What a wake's run is told (§6), as context entries (E2), never as inputs:
//! first what the person said to it, in their words; then the loop itself,
//! as the person wrote it; then what else woke it, as evidence from outside.

use runx_contracts::ContextEntry;
use serde_json::{Value, json};

use crate::LoopError;
use crate::file::digest;

/// The producer every loop entry names.
const PRODUCER: &str = "runx/loops";

/// One entry: `data` under `kind`, labelled as `purpose` and `trust`.
fn entry(
    kind: &str,
    summary: &str,
    data: Value,
    (purpose, trust): (&str, &str),
    source: &str,
    created_at: &str,
) -> Result<ContextEntry, LoopError> {
    let bytes = runx_contracts::to_canonical_bytes(&data)
        .map_err(|error| LoopError::json("a loop's context", &error.into()))?;
    let content = digest(&bytes);
    serde_json::from_value(json!({
        "schema": "runx.context_entry.v1",
        "type": kind,
        "summary": summary,
        "data": data,
        "labels": { "purpose": purpose, "trust": trust, "sharing": "configured_model" },
        "sources": [source],
        "origin": {
            "artifact_id": digest(format!("{kind}\0{source}\0{content}").as_bytes()),
            "step_id": null,
            "producer": { "skill": PRODUCER, "method": "wake" },
            "created_at": created_at,
            "digest": content,
            "size_bytes": bytes.len(),
        },
    }))
    .map_err(|error| LoopError::json("a loop's context", &error))
}

/// The loop, as the person wrote it: its name and brief, the time now with
/// its offset, when it last settled with an answer, whether this wake is
/// late, how the person answered its latest proposals, in their words, and,
/// with a goal, its words and window (§19); how its last check came out is
/// an entry of its own, a run's finding. A mandate the person confirmed.
pub(crate) fn wake(
    name: &str,
    brief: &str,
    revision: &str,
    now: &str,
    (last_settled_at, late): (Option<&str>, Option<Value>),
    (answers, decided, goal, ends): (
        &[crate::state::Answer],
        &[crate::state::DecidedIn],
        Option<Value>,
        Option<Value>,
    ),
    (date, start, end): (&str, &str, &str),
) -> Result<ContextEntry, LoopError> {
    let mut data = json!({
        "loop": name,
        "brief": brief,
        "revision": revision,
        "now": now,
        // The loop's day in its own zone, so a method counts what it did
        // today with no zone of its own.
        "day": {"date": date, "start": start, "end": end},
        "last_settled_at": last_settled_at,
        "late": late,
        "answers": answers,
    });
    if !decided.is_empty() {
        data["decided"] = json!(decided);
    }
    if let Some(goal) = goal {
        data["goal"] = goal;
    }
    // When its job is over (§20), so a campaign plans for its end.
    if let Some(ends) = ends {
        data["ends"] = ends;
    }
    let mut summary =
        format!("Loop {name}: its brief, the time now, its day and when it last settled");
    match (answers.is_empty(), decided.is_empty()) {
        (false, false) => summary.push_str(
            ", how the person answered its latest proposals, and what they decided in its latest runs, in their words",
        ),
        (false, true) => {
            summary.push_str(", and how the person answered its latest proposals, in their words");
        }
        (true, false) => {
            summary.push_str(", and what the person decided in its latest runs, in their words");
        }
        (true, true) => {}
    }
    entry(
        "runx.loop.wake",
        &summary,
        data,
        ("mandate", "person_confirmed"),
        &format!("runx:loop:{name}@{revision}"),
        now,
    )
}

/// What a check of the loop's goal is told (§19.2): the loop's name, brief
/// and goal words, the window it judges and the subject its verdict answers
/// for. Its evaluator takes the window and subject as inputs too, which a
/// tool step or a turn that doesn't inherit context reads.
pub(crate) fn check(
    name: &str,
    brief: &str,
    goal: &crate::file::Goal,
    (window, subject): (&crate::records::Window, &runx_contracts::Pinned),
    now: &str,
) -> Result<ContextEntry, LoopError> {
    entry(
        "runx.loop.check",
        &format!(
            "A check of loop {name}'s goal over its last {}",
            goal.window
        ),
        json!({
            "loop": name,
            "brief": brief,
            "goal": goal.says,
            "window": window,
            "subject": subject,
        }),
        ("mandate", "person_confirmed"),
        &format!("runx:loop:{name}/goal@{}", window.until),
        now,
    )
}

/// How the loop's goal was last checked: what a run apart from the work
/// found, never the person's mandate, and its failures can quote what came
/// from outside.
pub(crate) fn checked(name: &str, last: &Value, now: &str) -> Result<ContextEntry, LoopError> {
    entry(
        "runx.loop.goal",
        &format!("How loop {name}'s goal was last checked"),
        json!({ "loop": name, "last_check": last }),
        ("observation", "untrusted_evidence"),
        &format!("runx:loop:{name}/goal"),
        now,
    )
}

/// What the goal's `revise` is told when a miss starts it (§19.3): the
/// goal, the window it was missed over, and the last check's failures, which
/// a run found.
pub(crate) fn missed(
    name: &str,
    goal: &crate::file::Goal,
    window: &crate::records::Window,
    failures: &[crate::state::GoalFailure],
    now: &str,
) -> Result<ContextEntry, LoopError> {
    entry(
        "runx.loop.missed",
        &format!(
            "Loop {name} missed its goal over the {} to {}",
            goal.window, window.until
        ),
        json!({
            "loop": name,
            "goal": goal.says,
            "window": window,
            "failures": failures,
        }),
        ("observation", "untrusted_evidence"),
        &format!("runx:loop:{name}/goal@{}", window.until),
        now,
    )
}

/// What the person said to the loop since it last woke, each message in their
/// words with who sent it: the run's first entry, its mandate, as the brief
/// is. Messages from runs belong in the untrusted batch.
pub(crate) fn said(
    name: &str,
    messages: Vec<Value>,
    (from, through): (u64, u64),
    now: &str,
) -> Result<ContextEntry, LoopError> {
    // A message asking for changes to a proposal says so in the entry's
    // heading, which a model reads before what it holds (control.md 5b).
    let asks = messages
        .iter()
        .any(|message| message.get("changes_to").is_some());
    let heading = if asks {
        format!("What the person said to loop {name}, asking for changes to a proposal")
    } else {
        format!("What the person said to loop {name}")
    };
    entry(
        "runx.loop.message",
        &heading,
        json!({ "loop": name, "messages": messages }),
        ("mandate", "person_confirmed"),
        &format!("runx:loop:{name}/inbox@{from}..{through}"),
        now,
    )
}

/// The conversation so far, for a method that answers the person: what they
/// said before this wake and what the loop's runs replied, oldest first, the
/// latest that fit, with how many earlier ones its record holds. A record of
/// what was said, not an instruction: the mandate is what they say now.
pub(crate) fn exchanges(
    name: &str,
    exchanges: Vec<Value>,
    earlier: usize,
    through: u64,
    now: &str,
) -> Result<ContextEntry, LoopError> {
    entry(
        "runx.loop.exchanges",
        &format!(
            "Loop {name}'s conversation before this wake: {} exchange(s), and {earlier} earlier",
            exchanges.len()
        ),
        json!({ "loop": name, "earlier": earlier, "exchanges": exchanges }),
        ("observation", "untrusted_evidence"),
        &format!("runx:loop:{name}/inbox@..{through}"),
        now,
    )
}

/// A loop the person's message is about, as a turn acts on it: its file as
/// written, which an edit names by its revision, how it stands and why, its
/// last run, what waits on the person, and where in their memory its runs
/// work. The rest of its view, its wakes and notices among them, is
/// `runx://loops/{workspace}/{loop}`'s, read whole. What runx folds of it
/// now, never an instruction.
pub(crate) fn about_loop(
    name: &str,
    view: &runx_contracts::views::LoopView,
) -> Result<Value, LoopError> {
    let summary = &view.summary;
    serde_json::to_value(AboutLoop {
        name,
        state: &summary.state,
        why: summary.why.as_deref(),
        live: summary.live.as_ref(),
        last: summary.last.as_ref(),
        in_a_row: summary.runs.as_ref().map(|runs| &runs.holding),
        next_wake: summary.next_wake.as_deref(),
        retry_at: summary.retry_at.as_deref(),
        waiting: summary.waiting,
        proposals: &summary.proposals,
        open: &summary.open,
        failing: &summary.failing,
        notice: summary.notice.as_ref(),
        goal: summary.goal.as_ref(),
        ends: summary.ends.as_ref(),
        written: view.written.as_ref(),
        pending_revision: view.pending_revision.as_deref(),
        setup: view.setup.as_ref(),
        reads_memory: view
            .file
            .as_ref()
            .map_or(&[], |file| file.reads_memory.as_slice()),
        memory_packages: view
            .file
            .as_ref()
            .map_or(&[], |file| file.memory_packages.as_slice()),
    })
    .map_err(|error| LoopError::json("a loop's view", &error))
}

/// `about_loop`'s fields, each its view's own, so a field the view renames
/// is renamed here too, and one a turn isn't given is left out by name.
#[derive(serde::Serialize)]
struct AboutLoop<'a> {
    #[serde(rename = "loop")]
    name: &'a str,
    state: &'a runx_contracts::views::LoopStateName,
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    live: Option<&'a runx_contracts::views::LiveRun>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last: Option<&'a runx_contracts::views::LastRun>,
    /// How its latest runs have ended since the last that ended otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    in_a_row: Option<&'a runx_contracts::views::Holding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_wake: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_at: Option<&'a str>,
    waiting: u32,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    proposals: &'a [runx_contracts::views::LoopProposal],
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    open: &'a [runx_contracts::views::OpenRun],
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    failing: &'a [runx_contracts::views::Failing],
    #[serde(skip_serializing_if = "Option::is_none")]
    notice: Option<&'a runx_contracts::views::LoopNotice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    goal: Option<&'a runx_contracts::views::LoopGoal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ends: Option<&'a runx_contracts::views::LoopEnds>,
    #[serde(skip_serializing_if = "Option::is_none")]
    written: Option<&'a runx_contracts::views::WrittenLoopFile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pending_revision: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    setup: Option<&'a runx_contracts::views::LoopSetup>,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    reads_memory: &'a [runx_contracts::views::LoopMemoryLevel],
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    memory_packages: &'a [String],
}

/// What run `run` returned, as a turn is given it: the result whole where it
/// fits, else where `run_read` reads it, and one labelled `local_only` never.
fn returned_value(run: &str, returned: runx_runtime::run_record::Returned) -> Value {
    match returned {
        runx_runtime::run_record::Returned::Whole(result) => json!(result),
        runx_runtime::run_record::Returned::TooLarge => {
            json!(format!("larger than fits here: run_read reads {run} whole"))
        }
        runx_runtime::run_record::Returned::LocalOnly => {
            json!("labelled local_only: runx shows it to the person, and gives it to no model")
        }
    }
}

/// The run the person was looking at as they said a message: how it stands,
/// why it stopped when it did, what it told them or waits on, and what it
/// returned, from `view` and `returned`. A run its workspace's record doesn't
/// hold is said so.
pub(crate) fn about_run(
    run: &str,
    workspace: &str,
    held: Option<(
        runx_contracts::views::RunView,
        Option<runx_runtime::run_record::Returned>,
    )>,
    now: &str,
) -> Result<ContextEntry, LoopError> {
    let source = format!("runx://runs/{workspace}/{run}");
    let Some((view, returned)) = held else {
        return entry(
            "runx.run.about",
            &format!(
                "Run {run}, which the person was looking at as they said this: this workspace's record holds no such run"
            ),
            json!({ "run": run, "found": false }),
            ("observation", "untrusted_evidence"),
            &source,
            now,
        );
    };
    let mut data = json!({
        "run": view.run,
        "line": view.line,
        "waiting": view.waiting,
        "findings": view.findings,
    });
    if let Some(returned) = returned {
        data["result"] = returned_value(run, returned);
    }
    entry(
        "runx.run.about",
        &format!(
            "Run {run}, which the person was looking at as they said this: how it stands, what it said and what it returned"
        ),
        data,
        ("observation", "untrusted_evidence"),
        &source,
        now,
    )
}

/// The entry of `about_loop`'s `data`, with what the loop's last run
/// returned, which a run's read holds whole when it's past what fits.
pub(crate) fn about(
    name: &str,
    workspace: &str,
    mut data: Value,
    returned: Option<(&str, runx_runtime::run_record::Returned)>,
    now: &str,
) -> Result<ContextEntry, LoopError> {
    let mut summary = format!(
        "Loop {name}, which the person's message is about: its file as written, how it stands and its last run"
    );
    if let Some((run, returned)) = returned {
        data["returned"] = json!({ "run": run, "result": returned_value(run, returned) });
        summary.push_str(", and what its last run returned");
    }
    entry(
        "runx.loop.about",
        &summary,
        data,
        ("observation", "untrusted_evidence"),
        &format!("runx://loops/{workspace}/{name}"),
        now,
    )
}

/// The workspace's loops as runx folds them now, for a method that answers
/// the person: each in one line, those that want the person first, with what
/// it calls, how it stands and why, its last run, when it next wakes and
/// what waits on the person; and, by name, any past what fits. The one
/// answering isn't among them, and its summary names them all, so a turn
/// given only the summary still knows which loops there are.
pub(crate) fn workspace(
    id: Option<&str>,
    (loops, also): (Vec<String>, Vec<String>),
    named: &[String],
    at: u64,
    now: &str,
) -> Result<ContextEntry, LoopError> {
    let summary = if named.is_empty() {
        "This workspace has no loop besides this conversation".to_owned()
    } else {
        format!(
            "This workspace's {} loop(s) besides this conversation, as runx folds them now: {}",
            named.len(),
            named.join(", ")
        )
    };
    let mut data = json!({ "loops": loops });
    if !also.is_empty() {
        data["also"] = json!(also);
    }
    // Its id, by which a loop's view reads whole: runx://loops/{id}/{loop}.
    if let Some(id) = id {
        data["workspace"] = json!(id);
    }
    entry(
        "runx.loop.workspace",
        &summary,
        data,
        ("observation", "untrusted_evidence"),
        &format!("runx:loops@{at}"),
        now,
    )
}

/// What else woke the loop: each event with its kind, identity and content.
/// What arrived from outside, a feed's event or a webhook's payload, is
/// evidence, never anyone's instruction.
pub(crate) fn batch(
    name: &str,
    events: Vec<Value>,
    (from, through): (u64, u64),
    now: &str,
) -> Result<ContextEntry, LoopError> {
    entry(
        "runx.loop.batch",
        &format!("What woke loop {name}: {} event(s)", events.len()),
        json!({ "loop": name, "from": from, "through": through, "events": events }),
        ("observation", "untrusted_evidence"),
        &format!("runx:loop:{name}/inbox@{from}..{through}"),
        now,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A loop's wake is told what the person decided in its latest runs, in
    /// their words, so its next run doesn't ask or do again what they
    /// already answered (control.md 5c).
    #[test]
    fn a_loops_wake_is_told_what_the_person_decided_in_its_latest_runs()
    -> Result<(), Box<dyn std::error::Error>> {
        let decided = [crate::state::DecidedIn {
            run: "run_1".to_owned(),
            decision: runx_runtime::run_record::Decision {
                request: "approval".to_owned(),
                asked: "Change notes/plan.md".to_owned(),
                said: "declined".to_owned(),
                words: Some("Leave the plan as it is.".to_owned()),
            },
            at: "2026-11-29T10:00:00Z".to_owned(),
        }];
        let woke = wake(
            "harbor",
            "Keep the plan current.",
            "sha256:file",
            "2026-11-30T10:00:00Z",
            (None, None),
            (&[], &decided, None, None),
            ("2026-11-30", "2026-11-29T13:00:00Z", "2026-11-30T13:00:00Z"),
        )?;
        assert_eq!(
            woke.summary.as_ref().map(|summary| summary.as_str()),
            Some(
                "Loop harbor: its brief, the time now, its day and when it last settled, and what the person decided in its latest runs, in their words"
            )
        );
        assert_eq!(
            serde_json::to_value(woke.data.get("decided"))?,
            serde_json::json!([{"run": "run_1", "request": "approval", "asked": "Change notes/plan.md",
                                "said": "declined", "words": "Leave the plan as it is.", "at": "2026-11-29T10:00:00Z"}])
        );
        Ok(())
    }
}
