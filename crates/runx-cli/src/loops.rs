//! The loop commands (the loop contract §16): `runx loops`, `runx loop
//! new|show|accept|decline|retry|skip|check|message|token`, and `runx
//! start|stop|run`.
//! Each acts as the person at this terminal, then rings the always-on runx
//! so it acts on the change at once, and prints the loops afterwards.

use std::ffi::OsString;
use std::process::ExitCode;

use chrono::{DateTime, Local, Utc};
use runx_contracts::loops::{Ending, LoopNameText, Proposal};
use runx_contracts::schema::NonEmptyString;
use runx_contracts::views::{
    FailingWhat, GoalStanding, LiveRun, LoopGoal, LoopStateName, LoopSummary, OpenRun, Trigger,
    WaitsOn,
};
use runx_loops::{LoopName, Loops};
use runx_runtime::WorkspaceEnv;
use serde_json::{Map, Value};

use crate::cli_args::{os_arg, split_flag};

const USAGE: &str = "runx loops | runx loop new <skill> <name> | runx loop show|retry|skip|check <loop> | runx loop accept|decline <loop> <proposal> | runx loop message <loop> <text> | runx loop token <loop> [webhook] | runx start|stop <loop> | runx run <loop> [method]";

#[derive(Clone, Debug, PartialEq)]
pub struct LoopsPlan {
    pub action: LoopAction,
    pub json: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LoopAction {
    List,
    New {
        skill: String,
        name: String,
        inputs: Map<String, Value>,
    },
    Show {
        name: String,
    },
    Start {
        name: String,
    },
    Stop {
        name: String,
        why: Option<String>,
    },
    /// "Run now" with no method; a person's run of `method` with one.
    Run {
        name: String,
        method: Option<String>,
        inputs: Map<String, Value>,
    },
    Retry {
        name: String,
    },
    Skip {
        name: String,
    },
    /// Check the loop's goal now (§19).
    Check {
        name: String,
    },
    Message {
        name: String,
        text: String,
    },
    /// A new token for one of the loop's webhooks, in place of the one before.
    Token {
        name: String,
        webhook: Option<String>,
    },
    Accept {
        name: String,
        proposal: String,
        authority: Option<String>,
    },
    Decline {
        name: String,
        proposal: String,
        why: Option<String>,
        /// What the person asks its maker to change, in place of why
        /// (control.md 5b).
        changes: Option<String>,
    },
}

/// Parse `runx loops`, `runx loop …`, `runx start|stop|run …`.
pub fn parse_loops_plan(args: &[OsString]) -> Result<LoopsPlan, String> {
    let mut words = Vec::new();
    let mut json = false;
    let mut why = None;
    let mut changes = None;
    let mut authority = None;
    let mut inputs = Map::new();
    let mut index = 0;
    while index < args.len() {
        let token = os_arg(args, index, "loop")?;
        let (flag, inline) = split_flag(token);
        let mut value = |name: &str| -> Result<String, String> {
            if let Some(inline) = inline {
                return Ok(inline.to_owned());
            }
            index += 1;
            os_arg(args, index, "loop")
                .map(str::to_owned)
                .map_err(|_| format!("{name} takes a value"))
        };
        match flag {
            "--json" | "-j" if inline.is_none() => json = true,
            "--why" => why = Some(value("--why")?),
            "--changes" => changes = Some(value("--changes")?),
            "--authority" => authority = Some(value("--authority")?),
            "--inputs" => {
                let given: Value = serde_json::from_str(&value("--inputs")?)
                    .map_err(|error| format!("--inputs takes a JSON object: {error}"))?;
                let Value::Object(given) = given else {
                    return Err("--inputs takes a JSON object".to_owned());
                };
                inputs.extend(given);
            }
            _ if token.starts_with("--") => return Err(format!("unknown loop argument {token}")),
            _ => words.push(token.to_owned()),
        }
        index += 1;
    }
    let words = words.iter().map(String::as_str).collect::<Vec<_>>();
    let owned = |text: &str| text.to_owned();
    let action = match words.as_slice() {
        ["loops"] => LoopAction::List,
        ["loop", "new", skill, name] => LoopAction::New {
            skill: owned(skill),
            name: owned(name),
            inputs: inputs.clone(),
        },
        ["loop", "show", name] => LoopAction::Show { name: owned(name) },
        ["loop", "retry", name] => LoopAction::Retry { name: owned(name) },
        ["loop", "skip", name] => LoopAction::Skip { name: owned(name) },
        ["loop", "check", name] => LoopAction::Check { name: owned(name) },
        ["loop", "message", name, text @ ..] if !text.is_empty() => LoopAction::Message {
            name: owned(name),
            text: text.join(" "),
        },
        ["loop", "token", name] => LoopAction::Token {
            name: owned(name),
            webhook: None,
        },
        ["loop", "token", name, webhook] => LoopAction::Token {
            name: owned(name),
            webhook: Some(owned(webhook)),
        },
        ["loop", "accept", name, proposal] => LoopAction::Accept {
            name: owned(name),
            proposal: owned(proposal),
            authority,
        },
        ["loop", "decline", name, proposal] => LoopAction::Decline {
            name: owned(name),
            proposal: owned(proposal),
            why,
            changes: changes.clone(),
        },
        ["start", name] => LoopAction::Start { name: owned(name) },
        ["stop", name] => LoopAction::Stop {
            name: owned(name),
            why,
        },
        ["run", name] => LoopAction::Run {
            name: owned(name),
            method: None,
            inputs,
        },
        ["run", name, method] => LoopAction::Run {
            name: owned(name),
            method: Some(owned(method)),
            inputs,
        },
        _ => return Err(format!("usage: {USAGE}")),
    };
    // Changes are a no that asks: beside anything but a decline they'd be
    // dropped while the command did something else.
    if changes.is_some() && !matches!(action, LoopAction::Decline { .. }) {
        return Err(
            "--changes asks for changes to a proposal: it goes with runx loop decline".to_owned(),
        );
    }
    Ok(LoopsPlan { action, json })
}

/// The workspace's conversation (control §10): "Talk to runx" messages the loop
/// of this name, and what the person says to a loop that answers none goes
/// to it, about that loop.
pub(crate) const CONVERSATION: &str = "runx";

/// The skill whose loop template the conversation is made from.
pub(crate) const CONVERSATION_SKILL: &str = runx_parser::AGENT_SKILL;

pub(crate) fn open(workspace: &WorkspaceEnv) -> Result<Loops, String> {
    let orchestrator =
        crate::runtime::local_orchestrator(workspace.env()).map_err(|error| error.to_string())?;
    let conversation = LoopName::new(CONVERSATION).map_err(|error| error.to_string())?;
    // Its id, when the home has given it one, minting none: what its views
    // name it by.
    let id = runx_runtime::workspace_ids::known_id(workspace.paths())
        .map_err(|error| error.to_string())?;
    let loops = Loops::open(workspace.env().clone(), workspace.cwd(), orchestrator)
        .map_err(|error| error.to_string())?
        .conversing(conversation);
    Ok(match id {
        Some(id) => loops.identified(id),
        None => loops,
    })
}

/// Before the person's message goes to loop `to`: when it's the
/// conversation, make it from its skill's template if the workspace has
/// none, and start it, as `by`, unless it runs or waits on them. No one else
/// starts it: it's told things, and starts as it's told one. What a start
/// still needs set up, such as a model, is said, and the next message starts
/// it once that's done.
pub(crate) fn converse(
    loops: &Loops,
    workspace: &WorkspaceEnv,
    to: &LoopName,
    by: &runx_contracts::Actor,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<runx_contracts::views::LoopSetup>, String> {
    if loops.conversation() != Some(to) {
        return Ok(None);
    }
    if !to.path(workspace.cwd()).exists() {
        loops
            .from_template(CONVERSATION_SKILL, to, runx_contracts::JsonObject::new())
            .map_err(|error| error.to_string())?;
    }
    // Paused, it waits on the person's retry or skip of the turn that
    // paused it, which a start would pass over.
    let state = loops.state_now(to).map_err(|error| error.to_string())?;
    let started = match state.status {
        runx_loops::Status::Paused { .. } => true,
        runx_loops::Status::Running => state.pending.is_none(),
        _ => false,
    };
    if started {
        return Ok(None);
    }
    match loops.start(to, by, now) {
        Ok(_) => {
            crate::always_on::serve_workspace(workspace)?;
            Ok(None)
        }
        Err(runx_loops::LoopError::NeedsSetup(plan)) => Ok(Some(plan)),
        Err(error) => Err(error.to_string()),
    }
}

pub fn run_native_loops(plan: LoopsPlan, workspace: &WorkspaceEnv) -> ExitCode {
    match execute(&plan, workspace) {
        Ok(Done::Text(output)) => crate::cli_io::write_stdout_code(&output, 0),
        Ok(Done::Setup {
            said,
            name,
            revision,
            requirements,
            message_queued,
        }) => {
            let status = if message_queued { 0 } else { 2 };
            if plan.json {
                let output = serde_json::json!({
                    "status": "needs_setup", "message": said, "loop": name, "revision": revision,
                    "message_queued": message_queued, "requirements": requirements,
                });
                crate::cli_io::write_stdout_code(&format!("{output}\n"), status)
            } else {
                let scope = serde_json::json!({"subject": {"kind": "loop", "loop": name, "revision": revision}});
                let rows = crate::skill::setup_lines(&requirements, &scope, None).concat();
                let output = format!("{said}\n{rows}");
                if message_queued {
                    crate::cli_io::write_stdout_code(&output, status)
                } else {
                    crate::cli_io::write_stderr_code(&output, status)
                }
            }
        }
        Ok(Done::Run(result)) => crate::skill::write_run_result(
            &result,
            crate::skill::RunOutput {
                json: plan.json,
                diagnostics: false,
                receipt_dir: None,
                answers_path: None,
                artifacts: &workspace.paths().artifacts(),
            },
        ),
        Err(error) if plan.json => crate::cli_io::write_stdout_code(
            &crate::cli_error::json_failure_output(&error, "loop_failed"),
            1,
        ),
        Err(error) => crate::cli_io::write_stderr_code(&format!("runx: {error}\n"), 1),
    }
}

enum Done {
    Text(String),
    Setup {
        said: String,
        name: String,
        revision: Option<String>,
        requirements: Vec<runx_contracts::SetupRequirement>,
        message_queued: bool,
    },
    Run(Box<runx_runtime::RunResult>),
}

fn name(text: &str) -> Result<LoopName, String> {
    LoopName::new(text).map_err(|error| error.to_string())
}

/// Refuses `act` of loop `name` when it's the conversation, which isn't one
/// of the person's loops (`commands::as_a_loop`, for the acts given as
/// commands).
fn one_of_yours(loops: &Loops, name: &LoopName, act: &str) -> Result<(), String> {
    if loops.conversation() == Some(name) {
        return Err(crate::commands::not_one_of_yours(name.as_str(), act));
    }
    Ok(())
}

fn execute(plan: &LoopsPlan, workspace: &WorkspaceEnv) -> Result<Done, String> {
    use runx_contracts::control::{
        AcceptArgs, Command, DeclineArgs, LoopArgs, LoopStartArgs, MessageArgs, StopArgs,
    };
    let loops = open(workspace)?;
    let now = runx_loops::now();
    let command = match &plan.action {
        LoopAction::List => None,
        LoopAction::New {
            skill,
            name: loop_name,
            inputs,
        } => {
            let inputs = serde_json::from_value(Value::Object(inputs.clone()))
                .map_err(|error| format!("--inputs: {error}"))?;
            let made = name(loop_name)?;
            one_of_yours(&loops, &made, "make")?;
            let path = loops
                .from_template(skill, &made, inputs)
                .map_err(|error| error.to_string())?;
            // A first loop makes its directory a workspace: read it again as
            // one.
            let workspace = WorkspaceEnv::load_located(&workspace.location())
                .map_err(|error| error.to_string())?;
            let listing = listing(&open(&workspace)?, &workspace, plan.json)?;
            if plan.json {
                return Ok(Done::Text(listing));
            }
            return Ok(Done::Text(format!(
                "made {}, not started: `runx start {loop_name}` starts it\n\n{listing}",
                path.display()
            )));
        }
        LoopAction::Show { name: loop_name } => {
            return show(&loops, &name(loop_name)?, workspace, plan.json).map(Done::Text);
        }
        LoopAction::Token {
            name: loop_name,
            webhook,
        } => {
            let loop_name = name(loop_name)?;
            return token(&loops, workspace, &loop_name, webhook.as_deref(), plan.json)
                .map(Done::Text);
        }
        LoopAction::Run {
            name: loop_name,
            method: Some(method),
            inputs,
        } => {
            // A person's run of a method runs here, at their terminal.
            let loop_name = name(loop_name)?;
            one_of_yours(&loops, &loop_name, "run")?;
            let result = loops
                .person_run(
                    &loop_name,
                    method,
                    inputs.clone(),
                    &crate::person::actor(workspace)?,
                    now,
                )
                .map_err(|error| error.to_string())?;
            crate::always_on::ring(workspace);
            return Ok(Done::Run(Box::new(result)));
        }
        LoopAction::Start { name } => Some(Command::LoopStart(LoopStartArgs {
            name: LoopNameText(name.clone()),
            expected_revision: None,
            why: None,
        })),
        LoopAction::Stop { name, why } => Some(Command::LoopStop(StopArgs {
            name: LoopNameText(name.clone()),
            why: why.clone(),
        })),
        LoopAction::Run {
            name, method: None, ..
        } => Some(Command::LoopRunNow(LoopArgs {
            name: LoopNameText(name.clone()),
        })),
        LoopAction::Retry { name } => Some(Command::LoopRetry(LoopArgs {
            name: LoopNameText(name.clone()),
        })),
        LoopAction::Skip { name } => Some(Command::LoopSkip(LoopArgs {
            name: LoopNameText(name.clone()),
        })),
        LoopAction::Check { name } => Some(Command::LoopCheck(LoopArgs {
            name: LoopNameText(name.clone()),
        })),
        LoopAction::Message { name, text } => Some(Command::LoopMessage(MessageArgs {
            name: LoopNameText(name.clone()),
            text: NonEmptyString::new(text.clone()).ok_or("a message says something")?,
            run: None,
        })),
        LoopAction::Accept {
            name,
            proposal,
            authority,
        } => Some(Command::ProposalAccept(AcceptArgs {
            name: LoopNameText(name.clone()),
            proposal: NonEmptyString::new(proposal.clone())
                .ok_or("a proposal is named by its id")?,
            authority: authority.clone(),
        })),
        LoopAction::Decline {
            name,
            proposal,
            why,
            changes,
        } => Some(Command::ProposalDecline(DeclineArgs {
            name: LoopNameText(name.clone()),
            proposal: NonEmptyString::new(proposal.clone())
                .ok_or("a proposal is named by its id")?,
            why: why.clone(),
            changes: match changes {
                Some(words) => Some(
                    NonEmptyString::new(words.trim().to_owned())
                        .ok_or("--changes takes what to change, in your words")?,
                ),
                None => None,
            },
        })),
    };
    // Only an act needs its actor: a listing makes no person.
    let said = match command {
        Some(command) => {
            let by = crate::person::answerers(workspace)?;
            let executed = crate::commands::execute(&command, workspace, &by, now)
                .map_err(|refused| refused.why)?;
            if !executed.setup.is_empty() {
                let name = match &command {
                    Command::LoopStart(args) => args.name.0.clone(),
                    Command::LoopMessage(args) => args.name.0.clone(),
                    // Asking for changes told the conversation, whose setup
                    // this is.
                    Command::ProposalDecline(args) if args.changes.is_some() => loops
                        .messages_to(&self::name(&args.name.0)?)
                        .map_err(|error| error.to_string())?
                        .to_string(),
                    _ => return Err("the loop command returned setup without a loop".to_owned()),
                };
                return Ok(Done::Setup {
                    said: executed.said,
                    name,
                    revision: executed.setup_revision.map(|revision| revision.to_string()),
                    requirements: executed.setup,
                    message_queued: matches!(
                        command,
                        Command::LoopMessage(_)
                            | Command::ProposalDecline(DeclineArgs {
                                changes: Some(_),
                                ..
                            })
                    ),
                });
            }
            Some(executed.said)
        }
        None => None,
    };
    let listing = listing(&loops, workspace, plan.json)?;
    Ok(Done::Text(match said {
        Some(said) if !plan.json => format!("{said}\n\n{listing}"),
        _ => listing,
    }))
}

/// A new token for loop `name`'s webhook, kept by its digest alone, and the
/// address that carries it, shown this once.
fn token(
    loops: &Loops,
    workspace: &WorkspaceEnv,
    name: &LoopName,
    webhook: Option<&str>,
    json: bool,
) -> Result<String, String> {
    use ring::rand::SecureRandom as _;
    let mut bytes = [0_u8; 32];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "the system gave no randomness for a token".to_owned())?;
    let token = bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let webhook = loops
        .rotate_token(name, webhook, &runx_loops::digest(token.as_bytes()))
        .map_err(|error| error.to_string())?;
    let path = format!("/webhook/{token}");
    let address = crate::always_on::address(workspace).map(|base| format!("{base}{path}"));
    if json {
        return serde_json::to_string_pretty(&serde_json::json!({
            "loop": name.as_str(),
            "webhook": webhook,
            "path": path,
            "address": address,
        }))
        .map(|text| text + "\n")
        .map_err(|error| error.to_string());
    }
    let at = address.unwrap_or_else(|| {
        format!(
            "http://127.0.0.1:<port>{path}, at the port runx listens on once it's on (`runx on`)"
        )
    });
    Ok(format!(
        "{name}'s webhook {webhook} takes a POST of a JSON payload at\n  {at}\nThe token is shown this once: `runx loop token {name} {webhook}` makes a new one, and the address before stops working. A sender on another machine needs a public HTTPS address in front of this one.\n"
    ))
}

fn ago(at: &str, now: DateTime<Utc>) -> String {
    let Ok(at) = DateTime::parse_from_rfc3339(at) else {
        return at.to_owned();
    };
    let seconds = (now - at.with_timezone(&Utc)).num_seconds().max(0);
    match seconds {
        0..60 => format!("{seconds}s ago"),
        60..3600 => format!("{}m ago", seconds / 60),
        3600..86_400 => format!("{}h ago", seconds / 3600),
        _ => format!("{}d ago", seconds / 86_400),
    }
}

fn when(at: &str) -> String {
    DateTime::parse_from_rfc3339(at).map_or_else(
        |_| at.to_owned(),
        |at| at.with_timezone(&Local).format("%a %H:%M").to_string(),
    )
}

fn json<T: serde::Serialize>(view: &T) -> Result<String, String> {
    serde_json::to_string_pretty(view)
        .map(|text| text + "\n")
        .map_err(|error| error.to_string())
}

/// Every loop here, as `runx loops` prints it: the view itself with
/// `--json`, else a few lines each.
fn listing(loops: &Loops, workspace: &WorkspaceEnv, json_out: bool) -> Result<String, String> {
    let now = runx_loops::now();
    let id = crate::workspace::id(workspace)?;
    let view = loops
        .moment(|read| {
            runx_loops::loops_view(loops, read, &id, &crate::always_on::host(workspace), now)
        })
        .map_err(|error| error.to_string())?;
    if json_out {
        return json(&view);
    }
    let talk = conversation_lines(&view.conversation, now);
    let none = "no loops here: `runx loop new <skill> <name>` makes one\n";
    if view.loops.is_empty() && talk.is_empty() {
        return Ok(none.to_owned());
    }
    let mut out = String::new();
    if view.loops.is_empty() {
        out.push_str(none);
    }
    for summary in &view.loops {
        let calls = summary
            .calls
            .as_deref()
            .unwrap_or("(its file doesn't validate)");
        out.push_str(&format!(
            "{}  {calls}  {}\n",
            summary.name,
            state_line(summary)
        ));
        for line in summary_lines(summary, now) {
            out.push_str(&format!("  {line}\n"));
        }
    }
    // Talk to runx, after the person's loops, only when it holds something
    // for them: what waits on them is never left out of what they read.
    if !talk.is_empty() {
        out.push_str("\nTalk to runx\n");
        for line in talk {
            out.push_str(&format!("  {line}\n"));
        }
    }
    out.push_str(&format!("\n{}\n", view.host.status));
    Ok(out)
}

/// One loop in full, as `runx loop show` prints it.
fn show(
    loops: &Loops,
    name: &LoopName,
    workspace: &WorkspaceEnv,
    json_out: bool,
) -> Result<String, String> {
    let now = runx_loops::now();
    let host = crate::always_on::host(workspace);
    let id = crate::workspace::id(workspace)?;
    let view = loops
        .moment(|read| runx_loops::loop_view(loops, read, &id, name, &host, now))
        .map_err(|error| error.to_string())?;
    if json_out {
        return json(&view);
    }
    let summary = &view.summary;
    let mut out = format!("{name}: {}\n", state_line(summary));
    if let Some(file) = &view.file {
        out.push_str(&format!("calls {}\nbrief: {}\n", file.calls, file.brief));
        for trigger in &file.wakes_on {
            out.push_str(&format!(
                "wakes on {}{}\n",
                trigger.trigger,
                taken(name, trigger)
            ));
        }
    }
    out.push_str(&format!(
        "answered for its inbox up to {}\n",
        view.answered_through
    ));
    if let Some(pending) = &view.pending_revision {
        out.push_str(&format!(
            "a revision that widens it waits for a start: {pending}\n"
        ));
    }
    for line in summary_lines(summary, now)
        .into_iter()
        .filter(|line| !line.starts_with("told you"))
    {
        out.push_str(&format!("{line}\n"));
    }
    for notice in &view.notices {
        out.push_str(&format!(
            "notice {} {}: {}\n",
            notice.id,
            ago(&notice.at, now),
            notice.text
        ));
    }
    for pending in &summary.proposals {
        if let Ok(detail) = serde_json::to_string_pretty(&pending.proposal) {
            out.push_str(&format!("{detail}\n"));
        }
    }
    // Its times are what runx would do: while runx isn't on for this
    // workspace, nothing keeps them, and the host's own line says why.
    if !host.status.on {
        out.push_str(&format!("\n{}\n", host.status.status));
    }
    Ok(out)
}

/// How the loop runs, and why when it isn't simply running or new.
fn state_line(summary: &LoopSummary) -> String {
    let said = match summary.state {
        LoopStateName::New => "not started",
        LoopStateName::Running => "running",
        LoopStateName::Paused => "paused",
        LoopStateName::Stopped => "stopped",
        LoopStateName::Failing => "failing",
        LoopStateName::CouldntRun => "couldn't run",
        LoopStateName::NotReady => "not ready",
    };
    match &summary.why {
        Some(why) => format!("{said}: {why}"),
        None => said.to_owned(),
    }
}

/// A loop's summary, a line each: its live wake, its last run, its goal,
/// what it can't do, when it's next due, the person's open runs, what it
/// last told them and what it proposes.
fn summary_lines(summary: &LoopSummary, now: DateTime<Utc>) -> Vec<String> {
    let name = &summary.name;
    let mut lines = Vec::new();
    if let Some(live) = &summary.live {
        lines.push(live_line(live, now));
    }
    if let Some(last) = &summary.last {
        lines.push(format!(
            "last run {}: {} {}",
            last.run,
            ending(&last.ending),
            ago(&last.at, now)
        ));
    }
    // A loop with no goal is said to have none, so it's never taken for one
    // that's getting somewhere.
    match &summary.goal {
        Some(goal) => lines.extend(goal_lines(goal, now)),
        None if summary.calls.is_some() => {
            lines.push("no goal: it runs its method each time it wakes".to_owned());
        }
        None => {}
    }
    // When its job is over; with no end, it runs until the person stops it.
    if let Some(ends) = &summary.ends
        && summary.state != LoopStateName::Stopped
    {
        // An end may be months off: its whole date, in local time.
        let at = DateTime::parse_from_rfc3339(ends.at.as_str()).map_or_else(
            |_| ends.at.to_string(),
            |at| {
                at.with_timezone(&Local)
                    .format("%Y-%m-%d %H:%M")
                    .to_string()
            },
        );
        lines.push(format!("ends: {}, at {at}", ends.written));
    }
    lines.extend(failing_lines(summary));
    if let Some(retry) = &summary.retry_at {
        lines.push(format!("tries again: {}", when(retry)));
    }
    if let Some(next) = &summary.next_wake {
        lines.push(format!("next due: {}", when(next)));
    }
    lines.extend(summary.open.iter().map(open_line));
    if let Some(notice) = &summary.notice {
        let action = notice
            .action
            .as_ref()
            .map(|action| format!(" -> `runx run {name} {}`", action.method))
            .unwrap_or_default();
        // A listing gives it in one line; the loop's page gives it whole.
        let line = runx_runtime::run_record::first_line(&notice.text).unwrap_or_default();
        lines.push(format!("told you: {line}{action}"));
    }
    lines.extend(proposal_lines(summary));
    lines
}

/// What a loop can't do, a line each, with since when and why.
fn failing_lines(summary: &LoopSummary) -> Vec<String> {
    summary
        .failing
        .iter()
        .map(|failing| match (&failing.what, &failing.feed) {
            (FailingWhat::Feed, Some(feed)) => format!(
                "can't read feed {feed} since {}: {}",
                failing.since, failing.why
            ),
            _ => format!(
                "the always-on runx can't serve it since {}: {}",
                failing.since, failing.why
            ),
        })
        .collect()
}

/// What a loop's runs propose, a line each, with the command that answers it.
fn proposal_lines(summary: &LoopSummary) -> Vec<String> {
    let name = &summary.name;
    summary
        .proposals
        .iter()
        .map(|pending| {
            let answer = if pending.outdated {
                format!(
                    "it no longer stands against the loop as it is now: `runx loop decline {name} {}`",
                    pending.id
                )
            } else if matches!(pending.proposal, Proposal::Done { .. }) {
                format!(
                    "`runx loop accept {name} {}` stops it, `runx loop decline {name} {}` lets it go on",
                    pending.id, pending.id
                )
            } else {
                format!("`runx loop accept {name} {}`", pending.id)
            };
            format!(
                "proposes {}: {} ({answer})",
                pending.id,
                proposal_line(&pending.proposal)
            )
        })
        .collect()
}

fn open_line(open: &OpenRun) -> String {
    format!(
        "{} is open: {} (`runx resume {}`)",
        open.method, open.run, open.run
    )
}

/// What Talk to runx holds for the person, a line each: a run of it that
/// waits on them, how it stands when it can't simply answer, what it can't
/// do and what it proposes, each with the command that answers it. While
/// it only answers, nothing: it isn't one of their loops, and their next
/// message is what starts it.
fn conversation_lines(summary: &LoopSummary, now: DateTime<Utc>) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(live) = summary
        .live
        .as_ref()
        .filter(|live| matches!(live.waits_on, WaitsOn::Person))
    {
        lines.push(live_line(live, now));
    }
    lines.extend(
        summary
            .open
            .iter()
            .filter(|run| run.waits_on == WaitsOn::Person)
            .map(open_line),
    );
    if usize::try_from(summary.waiting).unwrap_or(usize::MAX) > lines.len() {
        lines
            .push("Earlier messages still need your answer. Open Today to review them.".to_owned());
    }
    if !matches!(summary.state, LoopStateName::Running | LoopStateName::New) {
        lines.push(state_line(summary));
    }
    lines.extend(failing_lines(summary));
    lines.extend(proposal_lines(summary));
    lines
}

/// A loop's goal as the person reads it: its words, how its last check came
/// out and since when, each failure, and when it's next checked.
fn goal_lines(goal: &LoopGoal, now: DateTime<Utc>) -> Vec<String> {
    let since = goal
        .since
        .as_deref()
        .map(|since| format!(" since {}", ago(since, now)))
        .unwrap_or_default();
    let standing = match goal.standing {
        GoalStanding::Unchecked => "not checked yet".to_owned(),
        GoalStanding::Met => format!("met{since}"),
        GoalStanding::NotMet => format!("not met{since}"),
        GoalStanding::Inconclusive => format!("its check can't tell{since}"),
        GoalStanding::CouldntCheck => format!(
            "couldn't check{since}: {}",
            goal.why.as_deref().unwrap_or("its check didn't answer")
        ),
    };
    let mut lines = vec![format!("goal: {} ({standing})", goal.says)];
    for failure in &goal.failures {
        lines.push(match (&failure.expected, &failure.actual) {
            (Some(expected), Some(actual)) => {
                format!("  {}: expected {expected}, got {actual}", failure.criterion)
            }
            _ => format!("  {}: couldn't tell", failure.criterion),
        });
    }
    if let Some(missed) = &goal.missed {
        lines.push(format!(
            "missed its goal over the window to {}",
            when(&missed.until)
        ));
    }
    if let Some(run) = &goal.checking {
        lines.push(format!("checking its goal: {run}"));
    } else if let Some(next) = &goal.next_check {
        lines.push(format!("next goal check: {}", when(next)));
    }
    lines
}

/// The loop's live wake as the person reads it: one waiting on them says so,
/// and how to answer it.
fn live_line(live: &LiveRun, now: DateTime<Utc>) -> String {
    let run = &live.run;
    let since = ago(&live.since, now);
    match live.waits_on {
        WaitsOn::Person => format!("waits on you since {since}: {run} (`runx resume {run}`)"),
        WaitsOn::Time => format!(
            "waits until {}: {run}",
            live.until.as_deref().map_or_else(String::new, when)
        ),
        WaitsOn::Reconciliation => {
            format!("waits while runx finds out how an effect ended: {run}")
        }
        WaitsOn::Turn => format!("waits on its model's turn, which runx drives next: {run}"),
        WaitsOn::Orphaned => {
            format!("its process stopped mid-run, and runx takes it up again: {run}")
        }
        WaitsOn::OlderRunx => format!(
            "an earlier runx started it while an act of its was under way, so only that runx goes on with it: close it with `runx resume {run} -` and {{\"close\": {{\"outcome\": \"declined\"}}}}"
        ),
        WaitsOn::Nothing => format!("working: {run} since {since}"),
    }
}

fn ending(ending: &Ending) -> String {
    match ending {
        Ending::Answered { outcome } => outcome.clone(),
        Ending::Closed { outcome } => format!("closed by the person ({outcome})"),
        Ending::Refused { reason, .. } => format!("refused: {reason}"),
        Ending::Failed { why, .. } => {
            format!("failed: {}", why.as_deref().unwrap_or("no reason given"))
        }
        Ending::FailedAfterChange { why, changed, .. } => format!(
            "failed after {changed} change(s): {}",
            why.as_deref().unwrap_or("no reason given")
        ),
        Ending::Unavailable { why, .. } => format!(
            "couldn't run, its model unavailable: {}",
            why.as_deref().unwrap_or("no reason given")
        ),
    }
}

fn proposal_line(proposal: &Proposal) -> String {
    match proposal {
        // What it writes, so the person accepts knowing it.
        Proposal::Change { why, .. } => format!("{}: {why}", proposal.words().0),
        Proposal::Start { target, why } => format!("start {target} again: {why}"),
        Proposal::Remove { target, why } => format!("remove {target}: {why}"),
        Proposal::NewLoop { name, why, .. } => format!("a new loop {name}: {why}"),
        Proposal::Wake { why, .. } => format!("a wake: {why}"),
        Proposal::Notice { text, .. } => text.clone(),
        Proposal::Reply { text } => format!("replied: {text}"),
        Proposal::Done { why } => format!("its job is done: {why}"),
    }
}

/// How far a trigger's events are taken: a feed's cursor, or whether a
/// webhook has an address yet.
fn taken(name: &LoopName, trigger: &Trigger) -> String {
    if let Some(feed) = &trigger.feed {
        return feed.read_up_to.as_ref().map_or_else(
            || ", read from its start".to_owned(),
            |cursor| format!(", read up to {cursor}"),
        );
    }
    match &trigger.webhook {
        Some(webhook) if !webhook.has_address => format!(
            ", which has no address yet: `runx loop token {name} {}` gives one",
            webhook.name
        ),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(words: &str) -> Result<LoopsPlan, String> {
        parse_loops_plan(&words.split(' ').map(OsString::from).collect::<Vec<_>>())
    }

    /// Changes go with a decline alone: beside an accept they'd be dropped
    /// while it applied what the person wanted changed.
    #[test]
    fn changes_are_refused_beside_anything_but_a_decline() {
        assert!(matches!(
            plan("loop decline acme p1 --changes shorter").map(|plan| plan.action),
            Ok(LoopAction::Decline { changes: Some(words), .. }) if words == "shorter"
        ));
        for words in [
            "loop accept acme p1 --changes shorter",
            "loop message acme hello --changes shorter",
        ] {
            let refused = plan(words).err().unwrap_or_default();
            assert!(
                refused.contains("goes with runx loop decline"),
                "{words}: {refused}"
            );
        }
    }
}
