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
    let bytes =
        serde_json::to_vec(&data).map_err(|error| LoopError::json("a loop's context", &error))?;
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
    (answers, goal, ends): (&[crate::state::Answer], Option<Value>, Option<Value>),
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
    if let Some(goal) = goal {
        data["goal"] = goal;
    }
    // When its job is over (§20), so a campaign plans for its end.
    if let Some(ends) = ends {
        data["ends"] = ends;
    }
    let mut summary =
        format!("Loop {name}: its brief, the time now, its day and when it last settled");
    if !answers.is_empty() {
        summary.push_str(", and how the person answered its latest proposals, in their words");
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
/// is. Only the person messages a loop.
pub(crate) fn said(
    name: &str,
    messages: Vec<Value>,
    (from, through): (u64, u64),
    now: &str,
) -> Result<ContextEntry, LoopError> {
    entry(
        "runx.loop.message",
        &format!("What the person said to loop {name}"),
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

/// A loop the person's message is about, whole: its view, as the person's
/// app draws it and `runx://loops/{workspace}/{loop}` reads, its latest runs
/// among it, and what the last of them returned, which a run's read holds
/// whole when it's past what fits. What runx folds of it now, never an
/// instruction.
pub(crate) fn about(
    name: &str,
    workspace: &str,
    view: &runx_contracts::views::LoopView,
    returned: Option<(&str, runx_runtime::run_record::Returned)>,
    now: &str,
) -> Result<ContextEntry, LoopError> {
    let view =
        serde_json::to_value(view).map_err(|error| LoopError::json("a loop's view", &error))?;
    let mut data = json!({ "loop": name, "view": view });
    let mut summary = format!("Loop {name}, which the person's message is about: its view, whole");
    if let Some((run, returned)) = returned {
        data["returned"] = match returned {
            runx_runtime::run_record::Returned::Whole(result) => {
                json!({ "run": run, "result": result })
            }
            runx_runtime::run_record::Returned::TooLarge => json!({
                "run": run,
                "result": format!("larger than fits here: run_read reads {run} whole"),
            }),
        };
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
