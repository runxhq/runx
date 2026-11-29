//! The commands a person, an agent or a run gives runx (control §7): one
//! set, given by the CLI's words, an MCP tool, the app's buttons or a run's
//! call to runx's own connector alike. Who gives one is the channel's to
//! say, never the command's, and who gives it decides what it does: a
//! person's loop edit writes the file, a run's waits for the person unless
//! its loop's file lets it write that loop. Each act records who gave it,
//! and returns where the workspace's store stands after it, so the next read
//! shows it.

use chrono::{DateTime, Utc};
use runx_contracts::control::{
    AcceptArgs, AnswerArgs, CloseArgs, Command, DeclineArgs, EditArgs, InstallArgs, Kind, LoopArgs,
    LoopRemoveArgs, LoopStartArgs, MessageArgs, NewArgs, RunArgs, SeenArgs, SetupAction,
    SetupSubject, SkillArgs, SkillRunArgs, StopArgs,
};
use runx_contracts::loops::LoopNameText;
use runx_contracts::schema::NonEmptyString;
use runx_contracts::views::Position;
use runx_contracts::{Actor, Answerers, ResumeDocument};
use runx_loops::{LoopName, Loops};
use runx_runtime::WorkspaceEnv;
use runx_runtime::control::ControlRefusal;
use runx_runtime::orchestrator::{DrivePolicy, ResumeRequest, SkillRunRequest};
use serde_json::{Map, Value};

/// What a command did, where the store stands after it, and the run its
/// host drives on apart: an answered run, which its host takes forward and
/// whose failure to go on it shows as a trouble of its own.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Executed {
    pub said: String,
    pub at: Position,
    /// The run the command answered, which its host drives on.
    pub drive: Option<String>,
    /// The run the command started: a skill submission's, or a loop's
    /// method's.
    pub run: Option<String>,
    pub setup: Vec<runx_contracts::SetupRequirement>,
    pub setup_revision: Option<String>,
    pub connection: Option<Value>,
    /// For a command that asks for a wake, while runx isn't on for its
    /// workspace, the host's line saying so: nothing wakes until it is.
    pub not_on: Option<String>,
    /// The wake "run now" put, for a run's call to wait on (control.md §7).
    pub wake: Option<(LoopName, runx_loops::Wake)>,
}

impl Executed {
    /// What a caller of the command hears: what it said, and the host's
    /// line when nothing it asked for will wake yet.
    pub(crate) fn answer(&self) -> String {
        match &self.not_on {
            Some(line) => format!("{}\n{line}", self.said),
            None => self.said.clone(),
        }
    }
}

/// Who gives a command: the person the channel vouches for, a run giving it
/// as itself, or an agent on a channel that carries no person, which gives
/// only an answer to a turn.
enum Giver {
    Person(Actor),
    Run(String),
    Agent(Actor),
}

impl Giver {
    /// Who gives `command` on a channel that vouches for `by`, refused when
    /// it isn't theirs to give: a person's command from a run, or anything
    /// but an answer from a channel that carries no person. Every command
    /// decides once, here, by its kind.
    fn of(command: &Command, by: &Answerers) -> Result<Self, ControlRefusal> {
        let kind = command.kind();
        if let Some(run) = by.giving_run() {
            return match kind.run_gives() {
                Some(_) => Ok(Self::Run(run.to_owned())),
                None => Err(format!(
                    "{} is a person's to give: a run never gives it",
                    kind.tool()
                )
                .into()),
            };
        }
        match (&by.person, kind) {
            (Some(person), _) => Ok(Self::Person(person.clone())),
            // An answer's lanes take each kind as runx checks them.
            (None, Kind::Answer | Kind::SetupInspect) => Ok(Self::Agent(by.agent.clone())),
            (None, _) => Err(format!(
                "{} is a person's to give, and this channel carries no person",
                kind.tool()
            )
            .into()),
        }
    }

    /// The actor its acts are recorded as.
    fn actor(&self) -> Actor {
        match self {
            Self::Person(actor) | Self::Agent(actor) => actor.clone(),
            Self::Run(run) => Actor::run(run),
        }
    }
}

/// The loop run `run` is a run of here, and the revision it runs under: a
/// command it gives acts from that loop.
fn ran_from(loops: &Loops, run: &str) -> Result<(LoopName, String), ControlRefusal> {
    loops
        .loop_of(run)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| {
            format!("run {run} is no loop's run here: only a loop's run gives a loop command, as its loop")
                .into()
        })
}

/// A run's reason, which its proposal waits for the person with.
fn why_of(why: Option<&NonEmptyString>) -> Result<&str, ControlRefusal> {
    why.map(NonEmptyString::as_str)
        .ok_or_else(|| ControlRefusal {
            why: runx_loops::GIVE_WHY.to_owned(),
            field: Some("/why".to_owned()),
        })
}

/// Whether loop `name` is stopped, refused when a run would wake it or run
/// its method: a stopped loop runs only on the person's word, as it starts
/// only on theirs, so the refusal names the call that proposes its start
/// and what `once` they do themselves.
fn stopped_for(
    loops: &Loops,
    giver: &Giver,
    name: &LoopName,
    once: &str,
) -> Result<bool, ControlRefusal> {
    let stopped = matches!(
        loops
            .state_now(name)
            .map_err(|error| error.to_string())?
            .status,
        runx_loops::Status::Stopped { .. }
    );
    if stopped && matches!(giver, Giver::Run(_)) {
        return Err(ControlRefusal {
            why: format!(
                "{name} is stopped, and only the person runs a stopped loop: runx/loop.start proposes starting it again, for them to accept, or they {once} themselves"
            ),
            field: Some("/loop".to_owned()),
        });
    }
    Ok(stopped)
}

/// Run `run`'s start or removal of loop `name`, which waits for the person
/// as a proposal of the run's loop, with its reason.
fn propose_start_or_removal(
    loops: &Loops,
    run: &str,
    name: &LoopName,
    expected: Option<&str>,
    (removes, why): (bool, Option<&NonEmptyString>),
    now: DateTime<Utc>,
) -> Result<(), ControlRefusal> {
    let why = why_of(why)?;
    let (from, _) = ran_from(loops, run)?;
    loops
        .propose_start_or_removal((&from, run), name, expected, (removes, why), now)
        .map(|_| ())
        .map_err(|error| ControlRefusal {
            field: error.field().map(str::to_owned),
            why: error.to_string(),
        })
}

/// The loop `command` acts on as one of the person's loops, and what it
/// does: what the conversation, Talk to runx, never takes. It's told
/// things, and runx starts it each time, so no one starts, stops, runs or
/// removes it, a new loop never takes its name, and no run changes it.
fn as_a_loop<'a>(command: &'a Command, giver: &Giver) -> Option<(&'a str, &'static str)> {
    let (name, act) = match command {
        Command::LoopStart(LoopStartArgs { name, .. }) => (name, "start"),
        Command::LoopStop(StopArgs { name, .. }) => (name, "stop"),
        Command::LoopRunNow(LoopArgs { name }) | Command::LoopRun(RunArgs { name, .. }) => {
            (name, "run")
        }
        Command::LoopRemove(LoopRemoveArgs { name, .. }) => (name, "remove"),
        Command::LoopNew(NewArgs { name, .. }) => (name, "make"),
        Command::LoopEdit(EditArgs { name, .. }) if matches!(giver, Giver::Run(_)) => {
            (name, "change")
        }
        _ => return None,
    };
    Some((name.0.as_str(), act))
}

/// Why the conversation is refused `act`, said to whoever gave it.
fn not_a_loop(name: &str, act: &str, giver: &Giver) -> String {
    match giver {
        // A run's model was asked about a loop and named this
        // conversation: what fixes it is the loop the person means.
        Giver::Run(_) => format!(
            "{name} is this conversation, Talk to runx, not one of the person's loops: name the loop they mean, as loop.list gives it, or ask them which"
        ),
        Giver::Person(_) | Giver::Agent(_) => not_one_of_yours(name, act),
    }
}

/// Why the person is refused `act` of the conversation `name`.
pub(crate) fn not_one_of_yours(name: &str, act: &str) -> String {
    if act == "make" {
        return format!(
            "{name} is Talk to runx's name, so a loop can't take it: give the loop another name"
        );
    }
    format!(
        "{name} is Talk to runx, not one of your loops: it answers what you tell it, `runx loop message {name} <words>`, and runx starts it each time, so there's nothing to {act}"
    )
}

/// Give `command` in `workspace`, from whom its channel vouches for, at
/// `now`.
///
/// # Errors
///
/// Returns why runx refused it: a loop act or a mark of what was seen from
/// a channel that carries no person, a person's command from a run, an
/// answer a run doesn't wait on, or a loop that can't take the act.
#[allow(clippy::too_many_lines)]
pub(crate) fn execute(
    command: &Command,
    workspace: &WorkspaceEnv,
    by: &Answerers,
    now: DateTime<Utc>,
) -> Result<Executed, ControlRefusal> {
    let giver = Giver::of(command, by)?;
    let loops = crate::loops::open(workspace)?;
    let loop_name = |name: &LoopNameText| {
        LoopName::new(&name.0).map_err(|error| ControlRefusal {
            why: error.to_string(),
            field: Some("/loop".to_owned()),
        })
    };
    // A loop's own fields are the arguments of the commands that write them,
    // so only those name the field they refuse.
    let writes_file = matches!(command, Command::LoopNew(_) | Command::LoopEdit(_));
    let fail = |error: runx_loops::LoopError| ControlRefusal {
        field: error.field().filter(|_| writes_file).map(str::to_owned),
        why: error.to_string(),
    };
    let mut drive = None;
    let mut started = None;
    let mut wake = None;
    let mut setup = Vec::new();
    let mut setup_revision = None;
    let mut connection = None;
    if let Some((name, act)) = as_a_loop(command, &giver)
        && loops
            .conversation()
            .is_some_and(|conversation| conversation.as_str() == name)
    {
        return Err(ControlRefusal {
            why: not_a_loop(name, act, &giver),
            field: Some("/loop".to_owned()),
        });
    }
    let said = match command {
        Command::LoopNew(NewArgs {
            name,
            from,
            calls,
            brief,
            inputs,
            on,
            memory,
            why,
        }) => {
            // A run's new loop waits for the person, so it says why.
            let why = match &giver {
                Giver::Run(_) => why_of(why.as_ref())?.to_owned(),
                Giver::Person(_) | Giver::Agent(_) => why
                    .as_ref()
                    .map(|why| why.as_str().to_owned())
                    .unwrap_or_default(),
            };
            // Whoever asks, a new loop is made the one way, from what it
            // says or from a skill's own loop.
            let new = loops
                .asked_loop(runx_loops::AskedLoop {
                    name: name.0.clone(),
                    from: from.as_ref().map(|skill| skill.0.clone()),
                    calls: calls.as_ref().map(|calls| calls.0.clone()),
                    brief: brief.as_ref().map(|brief| brief.as_str().to_owned()),
                    inputs: inputs.clone(),
                    on: on
                        .as_ref()
                        .map(|on| on.iter().map(|wake| wake.0.clone()).collect()),
                    memory: memory.clone(),
                    why,
                })
                .map_err(fail)?;
            match &giver {
                Giver::Person(_) | Giver::Agent(_) => {
                    let name = loop_name(name)?;
                    setup_revision = Some(loops.create(&name, new).map_err(fail)?);
                    format!("made {name}, not started")
                }
                // A run's new loop is the person's to make, choosing its
                // authority: it waits for them.
                Giver::Run(run) => {
                    let (from, revision) = ran_from(&loops, run)?;
                    loops
                        .propose_new_loop((&from, run, &revision), new, now)
                        .map_err(fail)?;
                    format!(
                        "proposed the new loop {}: it waits for the person to accept it",
                        name.0
                    )
                }
            }
        }
        Command::LoopEdit(EditArgs {
            name,
            revision,
            brief,
            inputs,
            on,
            authority,
            per_day_usd,
            goal,
            ends,
            why,
        }) => {
            let name = loop_name(name)?;
            let written = loops.written_file(&name).map_err(fail)?;
            // What a loop is for, and what it may act and spend under, are
            // the person's: a run proposes them, its change waiting for them
            // whatever its own loop lets it write, so no run grades its own
            // work, and no agent changes them. One given as the file already
            // writes it, as an edit that gives back the file it read does,
            // changes nothing.
            let changes = |key: &str, value: Option<Value>| {
                let now = written
                    .as_ref()
                    .and_then(|file| file.document.pointer(key))
                    .filter(|now| !now.is_null());
                match (now, value.as_ref()) {
                    (Some(now), Some(value)) => match (now.as_f64(), value.as_f64()) {
                        (Some(now), Some(value)) => now != value,
                        _ => now != value,
                    },
                    (None, None) => false,
                    _ => true,
                }
            };
            let given = [
                authority.as_deref().is_some_and(|authority| {
                    let authority = authority.trim();
                    changes(
                        "/authority",
                        (!authority.is_empty()).then(|| Value::String(authority.to_owned())),
                    )
                }),
                per_day_usd.is_some_and(|amount| {
                    changes(
                        "/policy/spend/per_day_usd",
                        serde_json::Number::from_f64(amount).map(Value::Number),
                    )
                }),
                goal.as_ref()
                    .is_some_and(|goal| changes("/goal", goal_written(goal).map(Value::Object))),
                ends.as_deref().is_some_and(|ends| {
                    let ends = ends.trim();
                    changes(
                        "/ends",
                        (!ends.is_empty()).then(|| Value::String(ends.to_owned())),
                    )
                }),
            ];
            let control_field = runx_contracts::control::PERSON_SETS
                .iter()
                .zip(given)
                .find_map(|(field, given)| given.then_some(*field));
            if let Some(field) = control_field
                && matches!(&giver, Giver::Agent(_))
            {
                return Err(ControlRefusal {
                    why: runx_contracts::control::person_sets_why(field, name.as_str()),
                    field: Some(format!("/{field}")),
                });
            }
            // An authority it changes to is one saved; one as written is the
            // file's own, whatever was saved since.
            if let Some(authority) = authority.as_deref().filter(|name| !name.is_empty())
                && given[0]
            {
                runx_runtime::saved_authorities::named(
                    workspace.paths(),
                    authority,
                    &now.to_rfc3339(),
                )
                .map_err(|error| ControlRefusal {
                    why: error.to_string(),
                    field: Some("/authority".to_owned()),
                })?;
            }
            // A person's edit writes the file, and so does a run's whose loop's
            // file lets it write this loop, of what it may; any other run's
            // waits for the person.
            let proposing = match &giver {
                Giver::Run(run) => {
                    let (from, revision) = ran_from(&loops, run)?;
                    (control_field.is_some()
                        || !loops.writes(&from, &revision, &name).map_err(fail)?)
                    .then_some((from, run))
                }
                Giver::Person(_) | Giver::Agent(_) => None,
            };
            let edit = runx_loops::Edit {
                brief: brief.as_ref().map(NonEmptyString::as_str),
                inputs: inputs.clone(),
                on: on
                    .as_ref()
                    .map(|on| on.iter().map(|wake| wake.0.clone()).collect()),
                authority: authority.as_deref(),
                per_day_usd: *per_day_usd,
                goal: goal.as_ref().map(goal_written),
                ends: ends
                    .as_deref()
                    .map(|ends| Some(ends.trim()).filter(|ends| !ends.is_empty())),
            };
            if let Some((from, run)) = proposing {
                loops
                    .propose_change(
                        (&from, run),
                        &name,
                        revision.as_str(),
                        &edit,
                        why_of(why.as_ref())?,
                        now,
                    )
                    .map_err(fail)?;
                format!("proposed a change to {name}: it waits for the person to accept it")
            } else {
                loops.edit(&name, revision.as_str(), edit).map_err(fail)?;
                // The conversation has no start of its own: runx starts it
                // each time the person tells it something. So the person's
                // own edit of it takes effect as their message would, and
                // what waits in its inbox is taken; what it still needs set
                // up is said as a message's is.
                if let Giver::Person(person) = &giver
                    && let Some(plan) =
                        crate::loops::converse(&loops, workspace, &name, person, now)?
                {
                    setup_revision = Some(plan.revision);
                    setup = plan.requirements;
                }
                format!("edited {name}")
            }
        }
        Command::LoopRemove(LoopRemoveArgs {
            name,
            expected_revision,
            draft_only,
            why,
        }) => {
            let name = loop_name(name)?;
            let expected = expected_revision.as_ref().map(|revision| revision.as_str());
            if let Giver::Run(run) = &giver {
                // A run's removal is the person's to make: it waits for them.
                if *draft_only {
                    return Err(ControlRefusal {
                        why: "draft_only is the app's discard of a draft the person made: leave it out".to_owned(),
                        field: Some("/draft_only".to_owned()),
                    });
                }
                propose_start_or_removal(&loops, run, &name, expected, (true, why.as_ref()), now)?;
                format!("proposed removing {name}: it waits for the person to accept it")
            } else {
                loops
                    .remove_revision(&name, &giver.actor(), now, expected, *draft_only)
                    .map_err(fail)?;
                format!("removed {name}; its record stays")
            }
        }
        Command::LoopStart(LoopStartArgs {
            name,
            expected_revision,
            why,
        }) => {
            let name = loop_name(name)?;
            let expected = expected_revision.as_ref().map(|revision| revision.as_str());
            match &giver {
                // A run's start is the person's to make: it waits for them.
                Giver::Run(run) => {
                    propose_start_or_removal(
                        &loops,
                        run,
                        &name,
                        expected,
                        (false, why.as_ref()),
                        now,
                    )?;
                    format!("proposed starting {name} again: it waits for the person to accept it")
                }
                Giver::Person(_) | Giver::Agent(_) => {
                    match loops.start_revision(&name, &giver.actor(), now, expected) {
                        Ok(_) => {
                            crate::always_on::serve_workspace(workspace)?;
                            format!("started {name}")
                        }
                        Err(runx_loops::LoopError::NeedsSetup(plan))
                            if matches!(&giver, Giver::Person(_)) =>
                        {
                            setup_revision = Some(plan.revision);
                            setup = plan.requirements;
                            format!("complete setup before starting {name}")
                        }
                        Err(error) => return Err(fail(error)),
                    }
                }
            }
        }
        Command::LoopStop(StopArgs { name, why }) => {
            let name = loop_name(name)?;
            // Who stopped it is the record's `by`, and what they're told
            // names it: the why is their reason.
            let stopped = match &giver {
                Giver::Person(_) => "the person stopped it".to_owned(),
                Giver::Run(_) | Giver::Agent(_) => "it gave no reason".to_owned(),
            };
            loops
                .stop(
                    &name,
                    &giver.actor(),
                    why.as_deref().unwrap_or(&stopped),
                    now,
                )
                .map_err(fail)?;
            format!("stopped {name}")
        }
        Command::LoopRunNow(LoopArgs { name }) => {
            let name = loop_name(name)?;
            let stopped = stopped_for(
                &loops,
                &giver,
                &name,
                &format!("run it once with `runx run {name}`"),
            )?;
            let woke = loops.run_now(&name, &giver.actor()).map_err(fail)?;
            // The person's wake of a stopped loop runs it once: it says so,
            // and how the loop starts again.
            let said = if stopped {
                format!(
                    "{name} wakes now, once: it stays stopped, and `runx start {name}` starts it again"
                )
            } else {
                format!("{name} wakes now")
            };
            wake = Some((name, woke));
            said
        }
        Command::LoopRun(RunArgs {
            name,
            method,
            inputs,
        }) => {
            let name = loop_name(name)?;
            // A run never runs its own loop: what it would run there, it
            // does.
            if let Giver::Run(run) = &giver
                && loops
                    .loop_of(run)
                    .map_err(fail)?
                    .is_some_and(|(from, _)| from == name)
            {
                return Err(ControlRefusal {
                    why: format!("{name} is the run's own loop: a run doesn't run itself"),
                    field: Some("/loop".to_owned()),
                });
            }
            stopped_for(
                &loops,
                &giver,
                &name,
                &format!("run its {method} with `runx run {name} {method}`"),
            )?;
            let given = match serde_json::to_value(inputs).map_err(|error| error.to_string())? {
                Value::Object(given) => given,
                _ => Map::new(),
            };
            // Started for its loop's host to drive, so whoever gave it never
            // waits on it: the ring below wakes that host's pass.
            let run = loops
                .person_start(&name, method.as_str(), given, &giver.actor(), now)
                .map_err(|error| ControlRefusal {
                    field: matches!(error, runx_loops::LoopError::Unknown(_))
                        .then(|| "/loop".to_owned()),
                    why: error.to_string(),
                })?;
            let (run, verb) = match run {
                runx_loops::PersonRunStart::Started(run) => (run, "started"),
                runx_loops::PersonRunStart::Opened(run) => (run, "opened"),
            };
            started = Some(run);
            format!("{verb} {name}'s {method}")
        }
        Command::LoopMessage(MessageArgs { name, text }) => {
            let name = loop_name(name)?;
            let to = loops.messages_to(&name).map_err(fail)?;
            match &giver {
                // What the person says to a loop that answers none goes to
                // the workspace's conversation, which runx makes the first
                // time: "Talk to runx" always has someone to tell.
                Giver::Person(person) | Giver::Agent(person) => {
                    if let Some(plan) = crate::loops::converse(&loops, workspace, &to, person, now)?
                    {
                        setup_revision = Some(plan.revision);
                        setup = plan.requirements;
                    }
                }
                // A run tells only a loop that answers messages, and never
                // its own: what it would say to itself, it does.
                Giver::Run(run) => {
                    if to != name {
                        return Err(ControlRefusal {
                            why: format!("{name} answers no messages: wake it with loop.run_now"),
                            field: Some("/loop".to_owned()),
                        });
                    }
                    if loops
                        .loop_of(run)
                        .map_err(fail)?
                        .is_some_and(|(from, _)| from == name)
                    {
                        return Err(ControlRefusal {
                            why: format!(
                                "{name} is the run's own loop: a run doesn't message itself"
                            ),
                            field: Some("/loop".to_owned()),
                        });
                    }
                }
            }
            loops
                .message(&name, &giver.actor(), text.as_str())
                .map_err(fail)?;
            format!("told {name}")
        }
        Command::LoopRetry(LoopArgs { name }) => {
            let name = loop_name(name)?;
            loops.retry(&name, &giver.actor(), now).map_err(fail)?;
            format!("{name} tries its batch again")
        }
        Command::LoopSkip(LoopArgs { name }) => {
            let name = loop_name(name)?;
            loops.skip(&name, &giver.actor(), now).map_err(fail)?;
            format!("{name} moved past its failed batch")
        }
        Command::LoopCheck(LoopArgs { name }) => {
            let name = loop_name(name)?;
            match loops.check_now(&name, &giver.actor(), now).map_err(fail)? {
                Some(last) => checked(&name, &last),
                None => format!("{name}'s goal is being checked"),
            }
        }
        Command::ProposalAccept(AcceptArgs {
            name,
            proposal,
            authority,
        }) => {
            let name = loop_name(name)?;
            let proposed = proposed(&loops, &name, proposal.as_str());
            let accepted = loops.accept(
                &name,
                proposal.as_str(),
                &giver.actor(),
                authority.as_deref(),
                now,
            );
            // A start that needs setup first is accepted: the setup comes
            // next, as the person's own start's does.
            if let Err(runx_loops::LoopError::NeedsSetup(plan)) = accepted {
                setup_revision = Some(plan.revision);
                setup = plan.requirements;
                let started = match &proposed {
                    Some(runx_loops::Proposal::Start { target, .. }) => target.as_str(),
                    _ => name.as_str(),
                };
                format!("accepted: complete setup before starting {started}")
            } else {
                accepted.map_err(fail)?;
                match proposed {
                    Some(runx_loops::Proposal::NewLoop { name: made, .. }) => {
                        format!("made {made}, not started")
                    }
                    Some(runx_loops::Proposal::Start { target, .. }) => {
                        crate::always_on::serve_workspace(workspace)?;
                        format!("started {target} as {name}'s run proposed")
                    }
                    Some(runx_loops::Proposal::Remove { target, .. }) => {
                        format!("removed {target} as {name}'s run proposed; its record stays")
                    }
                    Some(runx_loops::Proposal::Done { .. }) => {
                        format!("stopped {name}: its run said its job is done")
                    }
                    // A change names the loop it changes where that's another
                    // than the one whose run proposed it.
                    Some(runx_loops::Proposal::Change {
                        target: Some(changed),
                        ..
                    }) => format!("changed {changed} as {name}'s run proposed"),
                    _ => format!("changed {name} as it proposed"),
                }
            }
        }
        // A no that asks for changes: the proposal is answered so, and what
        // made it is told where the proposing loop's messages go, Talk to
        // runx made the first time as a message makes it (control.md 5b).
        Command::ProposalDecline(DeclineArgs {
            name,
            proposal,
            why,
            changes: Some(changes),
        }) => {
            if why.is_some() {
                return Err(ControlRefusal {
                    why: "a proposal is asked for changes in their words alone: give changes or why, not both".to_owned(),
                    field: Some("/why".to_owned()),
                });
            }
            if changes.trim().is_empty() {
                return Err(ControlRefusal {
                    why: "changes come in words: say what should change".to_owned(),
                    field: Some("/changes".to_owned()),
                });
            }
            let name = loop_name(name)?;
            let proposed = proposed(&loops, &name, proposal.as_str());
            // Refused before the conversation is made or started for it.
            match &proposed {
                Some(
                    runx_loops::Proposal::Change { .. } | runx_loops::Proposal::NewLoop { .. },
                ) => {}
                Some(_) => {
                    return Err(ControlRefusal {
                        why: "only a proposed change or a new loop can be asked to change: accept or decline this one".to_owned(),
                        field: Some("/changes".to_owned()),
                    });
                }
                None => {
                    return Err(ControlRefusal {
                        why: format!("loop {name} has no open proposal {proposal}"),
                        field: Some("/proposal".to_owned()),
                    });
                }
            }
            let to = loops.messages_to(&name).map_err(fail)?;
            if let Giver::Person(person) | Giver::Agent(person) = &giver
                && let Some(plan) = crate::loops::converse(&loops, workspace, &to, person, now)?
            {
                setup_revision = Some(plan.revision);
                setup = plan.requirements;
            }
            loops
                .ask_changes(
                    &name,
                    proposal.as_str(),
                    &giver.actor(),
                    changes.as_str(),
                    now,
                )
                .map_err(fail)?;
            match proposed {
                Some(runx_loops::Proposal::NewLoop { name: made, .. }) => {
                    format!("asked {to} to propose the new loop {made} again, changed as you said")
                }
                _ => format!("asked {to} to propose {name}'s change again, changed as you said"),
            }
        }
        Command::ProposalDecline(DeclineArgs {
            name,
            proposal,
            why,
            changes: None,
        }) => {
            let name = loop_name(name)?;
            let proposed = proposed(&loops, &name, proposal.as_str());
            loops
                .decline(
                    &name,
                    proposal.as_str(),
                    &giver.actor(),
                    why.as_deref(),
                    now,
                )
                .map_err(fail)?;
            match proposed {
                Some(runx_loops::Proposal::NewLoop { name: made, .. }) => {
                    format!("declined the new loop {made}")
                }
                Some(runx_loops::Proposal::Done { .. }) => {
                    format!("{name} goes on: its job isn't done")
                }
                Some(runx_loops::Proposal::Start { target, .. }) => {
                    format!("declined starting {target}: it stays as it is")
                }
                Some(runx_loops::Proposal::Remove { target, .. }) => {
                    format!("declined removing {target}: it stays")
                }
                _ => format!("declined {name}'s change"),
            }
        }
        Command::Answer(AnswerArgs { run, answers }) => {
            let method = method_of(workspace, run)?;
            answer(workspace, run, answers, by)?;
            drive = Some(run.clone());
            if answers.close.is_some() {
                format!("closed a run of {method} where it stood")
            } else {
                format!("answered a run of {method}")
            }
        }
        Command::BrowserInput(args) => {
            crate::browser::input(workspace, args.run.as_str(), &args.event)?;
            format!("worked the browser of run {}", args.run.as_str())
        }
        Command::RunClose(CloseArgs { run }) => {
            let method = method_of(workspace, run.as_str())?;
            close(workspace, run.as_str(), by)?;
            format!("closed a run of {method} where it stood")
        }
        Command::Seen(SeenArgs { through }) => {
            crate::seen::mark(workspace, &giver.actor(), through)?;
            format!("seen through {through}")
        }
        Command::SkillRun(args) => {
            let (id, result) = submit_skill(workspace, args, &giver, now)?;
            if result.status == runx_runtime::RunStatus::NeedsSetup {
                setup = skill_setup_requirements(result)?;
                started = Some(id);
                format!(
                    "complete setup before running {}#{}",
                    args.skill, args.method
                )
            } else {
                drive = Some(id.clone());
                started = Some(id);
                format!("started {}#{}", args.skill, args.method)
            }
        }
        Command::SetupInspect(args) => {
            let plan = loops
                .inspect_setup(&loop_name(&args.name)?, now)
                .map_err(fail)?;
            setup = plan.requirements;
            setup_revision = Some(plan.revision);
            "checked loop setup".to_owned()
        }
        Command::SetupRetry(args) => {
            setup_requirements(workspace, &args.run, &args.request_digest)?;
            drive = Some(args.run.to_string());
            format!(
                "rechecking setup for {}",
                method_of(workspace, args.run.as_str())?
            )
        }
        Command::SetupApply(args) => {
            let requirements = match &args.subject {
                SetupSubject::Run {
                    run,
                    request_digest,
                } => setup_requirements(workspace, run, request_digest)?,
                SetupSubject::Loop { name, revision } => loops
                    .setup_at(&loop_name(name)?, revision.as_str(), now)
                    .map_err(fail)?,
            };
            let requested = {
                requirements
                    .iter()
                    .flat_map(runx_contracts::SetupRequirement::connector_setups)
                    .find(|needed| {
                        needed.binding == args.binding
                            && needed.uses == args.uses
                            && needed.skill_scope.as_deref()
                                == args.skill_scope.as_ref().map(NonEmptyString::as_str)
                            && needed.scopes == args.scopes
                            && needed.target == args.target
                            && (matches!(&args.action, SetupAction::SelectInstance { instance_id }
                                if needed.instances.iter().any(|candidate| &candidate.instance_id == instance_id))
                            || needed.choices.iter().any(|choice| {
                                use runx_contracts::admission::ConnectorSetupChoice;
                                match (choice, &args.action) {
                                    (
                                        ConnectorSetupChoice::RestoreHostedGrant { grant_id },
                                        SetupAction::SelectHostedGrant { grant_id: chosen },
                                    ) => grant_id == chosen,
                                    (
                                        ConnectorSetupChoice::BeginConnect { credential },
                                        SetupAction::BeginConnect { secret },
                                    ) => credential.is_some() == secret.is_some(),
                                    (
                                        ConnectorSetupChoice::BeginConnect { .. },
                                        SetupAction::FinishConnect { .. } | SetupAction::SelectHostedGrant { .. },
                                    ) => true,
                                    (
                                        ConnectorSetupChoice::ConfirmLocalSession,
                                        SetupAction::ConfirmLocalSession,
                                    ) => true,
                                    (
                                        ConnectorSetupChoice::BindCredential { credential, .. },
                                        SetupAction::BindSecret {
                                            credential: chosen, ..
                                        },
                                    ) => credential == chosen,
                                    (
                                        ConnectorSetupChoice::BindCredential { credential, .. }
                                        | ConnectorSetupChoice::BeginConnect { credential: Some(credential) },
                                        SetupAction::OpenSecureEntry { credential: chosen, .. },
                                    ) => credential == chosen,
                                    _ => false,
                                }
                            }))
                    })
                    .ok_or_else(|| "the connector action is no longer part of this setup request".to_owned())?
            };
            let mut coverage = vec![requested];
            if let SetupAction::BindSecret {
                credential, checks, ..
            } = &args.action
            {
                for check in checks {
                    let needed = requirements.iter().flat_map(runx_contracts::SetupRequirement::connector_setups)
                        .find(|needed| {
                            !requested.uses.is_empty()
                                && needed.binding == requested.binding
                                && needed.uses == requested.uses
                                && needed.skill_scope == requested.skill_scope
                                && needed.pinned == requested.pinned
                                && needed.parameters == requested.parameters
                                && needed.reason == requested.reason
                                && needed.scopes == check.scopes
                                && needed.target == check.target
                                && needed.choices.iter().any(|choice| matches!(choice,
                                    runx_contracts::admission::ConnectorSetupChoice::BindCredential { credential: offered, .. }
                                        if offered == credential))
                        })
                        .ok_or_else(|| "the reviewed connection requirements changed; read setup again".to_owned())?;
                    if !coverage.contains(&needed) {
                        coverage.push(needed);
                    }
                }
            }
            let (result, selection) = crate::connector::apply_setup(workspace, args, &coverage)?;
            if let Some(selection) = selection {
                match &args.subject {
                    SetupSubject::Run {
                        run,
                        request_digest,
                    } => {
                        let store = runx_runtime::KernelStore::for_project(workspace.paths())
                            .map_err(|error| error.to_string())?;
                        runx_runtime::RunLog::open(store, run.to_string())
                            .and_then(|log| {
                                log.bind_setup(request_digest.as_str(), &args.uses, &selection)
                            })
                            .map_err(|error| error.to_string())?;
                        // The daily limit the person gave as they connected
                        // it, on the loop the run is a wake of.
                        if let Some(amount) = args.per_day_usd {
                            let (name, revision) = loops
                                .loop_of(run.as_str())
                                .map_err(fail)?
                                .ok_or_else(|| {
                                    format!("run {run} is no loop's run here, so it has no daily limit to set")
                                })?;
                            loops
                                .edit(
                                    &name,
                                    &revision,
                                    runx_loops::Edit {
                                        per_day_usd: Some(amount),
                                        ..runx_loops::Edit::default()
                                    },
                                )
                                .map_err(fail)?;
                        }
                    }
                    SetupSubject::Loop { name, revision } => loops
                        .bind_setup(
                            &loop_name(name)?,
                            revision.as_str(),
                            &args.uses,
                            &selection,
                            now,
                        )
                        .map_err(fail)?,
                }
            }
            let said = match result["status"].as_str() {
                Some("pending") => "finish authorizing the connection",
                Some("ended") => "the Connect session ended without confirming the connection",
                Some("entry_opened") => {
                    "enter the credential in the secure prompt on the runx host"
                }
                _ => "confirmed the connection",
            };
            connection = Some(result);
            said.to_owned()
        }
        Command::SkillInstall(InstallArgs { skill, version }) => install(
            workspace,
            skill.as_str(),
            version.as_ref().map(NonEmptyString::as_str),
        )?,
        Command::SkillRemove(SkillArgs { skill }) => remove(workspace, &loops, skill.as_str())?,
        // A run's call reaches here once its connector is connected: its
        // admission waited on the person connecting it in runx's own form.
        // Asked by a person, it says whether it is, and how to connect it.
        Command::ConnectorConnect(runx_contracts::control::ConnectArgs { connector, .. }) => {
            let instances = runx_runtime::Instances::new(
                runx_runtime::KernelStore::for_project(workspace.paths())
                    .map_err(|error| error.to_string())?,
            );
            match instances
                .selected(connector.as_str())
                .map_err(|error| error.to_string())?
            {
                Some(_) => format!("{connector} is connected"),
                None => {
                    return Err(format!(
                        "{connector} isn't connected yet: connect it in runx's setup, or with runx connector use {connector}"
                    )
                    .into());
                }
            }
        }
    };
    if drive.is_none() && !matches!(command, Command::SetupInspect(_)) {
        crate::always_on::ring(workspace);
    }
    // A command that asks for a wake carries, while runx isn't on for this
    // workspace, the host's line saying so, since a tool's caller hears only
    // its answer.
    let asks_a_wake = matches!(
        command,
        Command::LoopRunNow(_)
            | Command::LoopRun(_)
            | Command::LoopRetry(_)
            | Command::LoopSkip(_)
            | Command::LoopMessage(_)
            | Command::ProposalDecline(DeclineArgs {
                changes: Some(_),
                ..
            })
    );
    Ok(Executed {
        said,
        at: position(&loops)?,
        drive,
        run: started,
        setup,
        setup_revision,
        connection,
        not_on: asks_a_wake
            .then(|| crate::always_on::not_on_here(workspace))
            .flatten(),
        wake,
    })
}

/// What a wake came to, as a run's call is answered with it.
pub(crate) struct Woken {
    pub said: String,
    pub run: Option<String>,
    /// What the run returned, once it sealed.
    pub result: Option<Value>,
}

/// What wake `wake` of loop `name` came to within `within`: the run that took
/// it, and once that run settles, how it ended and what it returned, or what
/// it waits on; past `within`, the run to read, or that none has taken the
/// wake yet. Only the loop's record since the wake and the run's own standing
/// are read, a little less often each time.
///
/// # Errors
///
/// Returns why the loop or the run couldn't be read.
pub(crate) fn woken(
    workspace: &WorkspaceEnv,
    by: &Answerers,
    name: &LoopName,
    wake: runx_loops::Wake,
    within: std::time::Duration,
) -> Result<Woken, String> {
    use runx_runtime::RunState;
    let until = std::time::Instant::now() + within;
    let mut pause = std::time::Duration::from_millis(50);
    let mut waited = || {
        let left = until.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return false;
        }
        std::thread::sleep(pause.min(left));
        pause = (pause * 2).min(std::time::Duration::from_secs(1));
        true
    };
    let loops = crate::loops::open(workspace)?;
    let run = loop {
        if let Some(run) = loops.woken(name, wake).map_err(|error| error.to_string())? {
            break run;
        }
        if !waited() {
            return Ok(Woken {
                said: format!(
                    "{name} wakes now, and no run has taken the wake yet: run_list lists the run once one has"
                ),
                run: None,
                result: None,
            });
        }
    };
    loop {
        // A wake's commit starts its run, whose record may not be there yet.
        let standing = runx_runtime::KernelStore::for_project(workspace.paths())
            .map_err(runx_runtime::RunRecordError::from)
            .and_then(|store| {
                store.read(|read| {
                    runx_runtime::run_record::run_standing(
                        read,
                        workspace.env(),
                        workspace.cwd(),
                        &run,
                    )
                })
            });
        match standing
            .as_ref()
            .map(|standing| (standing.run.state, standing.run.driven))
        {
            // A sealed run is read once its driver lets it go, as it does
            // moments after the seal: before, a read of it reaches only the
            // driver's inbox.
            Ok((RunState::Sealed, false)) => return sealed_wake(workspace, by, name, run),
            Ok((RunState::Paused, _)) => {
                return Ok(Woken {
                    said: format!("{name} woke as {run}, which waits on the person in runx"),
                    run: Some(run),
                    result: None,
                });
            }
            // A wake's run going on, about to be driven, or sealed with its
            // driver still finishing: looked at again.
            Ok((RunState::Sealed, true) | (RunState::Running | RunState::Stopped, _))
            | Err(runx_runtime::RunRecordError::UnknownRun { .. }) => {}
            Err(error) => return Err(error.to_string()),
        }
        if !waited() {
            return Ok(Woken {
                said: format!("{name} woke as {run}, which is still running: run_read reads it"),
                run: Some(run),
                result: None,
            });
        }
    }
}

/// A woken run that sealed: how it ended, and what it returned, as its own
/// record restores it.
fn sealed_wake(
    workspace: &WorkspaceEnv,
    by: &Answerers,
    name: &LoopName,
    run: String,
) -> Result<Woken, String> {
    let sealed = crate::runtime::local_orchestrator(workspace.env())
        .map_err(|error| error.to_string())?
        .resume(&ResumeRequest {
            run_id: run.clone(),
            answers: runx_runtime::Answers {
                document: ResumeDocument::default(),
                by: by.clone(),
            },
            receipt_dir: None,
            env: workspace.env().clone(),
            cwd: workspace.cwd().to_path_buf(),
            drive: DrivePolicy::HostDriven,
            package_digest: None,
            closure_digest: None,
        })
        .map_err(|error| error.to_string())?;
    let output = serde_json::to_value(&sealed.output).map_err(|error| error.to_string())?;
    let outcome = output["outcome"].as_str().unwrap_or("sealed");
    Ok(Woken {
        said: format!("{name} woke as {run}, which {outcome}"),
        result: output.get("result").cloned(),
        run: Some(run),
    })
}

/// Deliver `answers` to run `run`, checked as they're written, so an answer
/// the run doesn't wait on is refused here; and the resume that drives it
/// on, for its host.
fn answer(
    workspace: &WorkspaceEnv,
    run: &str,
    answers: &ResumeDocument,
    by: &Answerers,
) -> Result<(), String> {
    let orchestrator =
        crate::runtime::local_orchestrator(workspace.env()).map_err(|error| error.to_string())?;
    orchestrator
        .deliver(&ResumeRequest {
            run_id: run.to_owned(),
            answers: runx_runtime::Answers {
                document: answers.clone(),
                by: by.clone(),
            },
            receipt_dir: None,
            env: workspace.env().clone(),
            cwd: workspace.cwd().to_path_buf(),
            drive: DrivePolicy::HostDriven,
            package_digest: None,
            closure_digest: None,
        })
        .map(drop)
        .map_err(|error| error.to_string())
}

/// The requirements held by the run's exact pending setup request.
fn setup_requirements(
    workspace: &WorkspaceEnv,
    run: &NonEmptyString,
    request_digest: &runx_contracts::Digest,
) -> Result<Vec<runx_contracts::SetupRequirement>, String> {
    crate::workspace::read_now(workspace, |read| {
        runx_runtime::run_record::run_standing(read, workspace.env(), workspace.cwd(), run.as_str())
    })?
    .waiting
    .into_iter()
    .find_map(|waited| match waited.request {
        runx_contracts::ResolutionRequest::Setup { requirements, .. }
            if waited.request_digest.as_str() == request_digest.as_str() =>
        {
            Some(requirements)
        }
        _ => None,
    })
    .ok_or_else(|| "the run's setup request changed, or it no longer needs setup".to_owned())
}

/// Say which method a command acted on as `skill#method`.
fn method_of(workspace: &WorkspaceEnv, run: &str) -> Result<String, String> {
    let read = crate::workspace::read_now(workspace, |read| {
        runx_runtime::run_record::read_run(read, workspace.env(), workspace.cwd(), run, None)
    })?;
    Ok(format!("{}#{}", read.run.skill, read.run.method))
}

/// What loop `name`'s open proposal `id` proposes, read before it's
/// answered, so the command says what it did by what it was. None when
/// there's no such proposal, which its answer refuses.
/// A goal as the person set it, as its loop's file writes it: none for an
/// empty `says`, which takes the goal away.
fn goal_written(
    goal: &runx_contracts::control::GoalArgs,
) -> Option<serde_json::Map<String, Value>> {
    if goal.says.trim().is_empty() {
        return None;
    }
    let mut written = serde_json::Map::new();
    written.insert("says".to_owned(), Value::String(goal.says.clone()));
    if let Some(evaluator) = &goal.evaluator {
        written.insert("evaluator".to_owned(), Value::String(evaluator.0.clone()));
    }
    if let Some(inputs) = &goal.inputs {
        written.insert(
            "inputs".to_owned(),
            serde_json::to_value(inputs).unwrap_or(Value::Null),
        );
    }
    if let Some(window) = &goal.window {
        written.insert("window".to_owned(), Value::String(window.clone()));
    }
    if let Some(met) = goal.met {
        written.insert(
            "met".to_owned(),
            serde_json::to_value(met).unwrap_or(Value::Null),
        );
    }
    if let Some(revise) = &goal.revise {
        written.insert("revise".to_owned(), Value::String(revise.0.clone()));
    }
    Some(written)
}

/// How loop `name`'s goal check came out, in a line.
fn checked(name: &LoopName, last: &runx_loops::LastCheck) -> String {
    let failures = last
        .failures
        .iter()
        .map(|failure| match (&failure.expected, &failure.actual) {
            (Some(expected), Some(actual)) => {
                format!(
                    "\n  {}: expected {expected}, got {actual}",
                    failure.criterion
                )
            }
            _ => format!("\n  {}: couldn't tell", failure.criterion),
        })
        .collect::<String>();
    match (&last.couldnt, last.answer()) {
        (Some(why), _) => format!("{name} couldn't check its goal: {why}"),
        (None, "met") => format!("{name}'s goal is met"),
        (None, "not_met") => format!("{name}'s goal isn't met{failures}"),
        (None, _) => format!("{name}'s check couldn't tell whether its goal is met{failures}"),
    }
}

fn proposed(loops: &Loops, name: &LoopName, id: &str) -> Option<runx_loops::Proposal> {
    let state = loops.state_now(name).ok()?;
    state
        .proposals
        .get(id)
        .map(|pending| pending.proposal.clone())
}

/// End run `run` where it stands, as the person `by` vouches for: sealed
/// from its record, with
/// nothing bound and nothing driven, so a run an earlier runx started closes
/// too. What it already changed stays changed.
fn close(workspace: &WorkspaceEnv, run: &str, by: &Answerers) -> Result<(), String> {
    crate::runtime::local_orchestrator(workspace.env())
        .map_err(|error| error.to_string())?
        .resume(&ResumeRequest {
            run_id: run.to_owned(),
            answers: runx_runtime::Answers {
                document: ResumeDocument {
                    close: Some(runx_contracts::RunClose {
                        outcome: runx_contracts::CloseOutcome::Declined,
                    }),
                    ..ResumeDocument::default()
                },
                by: by.clone(),
            },
            receipt_dir: None,
            env: workspace.env().clone(),
            cwd: workspace.cwd().to_path_buf(),
            drive: DrivePolicy::HostDriven,
            package_digest: None,
            closure_digest: None,
        })
        .map(|_| ())
        .map_err(|error| error.to_string())
}

const SKILL_SUBMISSION_PREFIX: &str = "run_ui_";

pub(crate) fn is_skill_submission(run: &str) -> bool {
    run.strip_prefix(SKILL_SUBMISSION_PREFIX)
        .is_some_and(is_submission_uuid)
}

fn is_submission_uuid(submission: &str) -> bool {
    submission.len() == 36
        && submission.bytes().enumerate().all(|(i, byte)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()
            }
        })
}

fn submit_skill(
    workspace: &WorkspaceEnv,
    args: &SkillRunArgs,
    giver: &Giver,
    now: DateTime<Utc>,
) -> Result<(String, runx_runtime::RunResult), ControlRefusal> {
    let submission = args.submission.as_str();
    if !is_submission_uuid(submission) {
        return Err("skill submission must be a UUID".to_owned().into());
    }
    let id = format!("{SKILL_SUBMISSION_PREFIX}{submission}");
    let current_context = args
        .brief
        .as_ref()
        .map(|brief| skill_brief(brief, submission, giver, now))
        .transpose()?;
    let path = runx_runtime::registry::resolve::resolve_skill_path(
        std::path::Path::new(args.skill.as_str()),
        workspace.cwd(),
        workspace.env(),
    )
    .map_err(|why| ControlRefusal {
        why,
        field: Some("/skill".to_owned()),
    })?;
    runx_runtime::check_method_launch(
        &path,
        args.method.as_str(),
        runx_contracts::views::SkillLaunch::Run,
    )
    .map_err(|why| ControlRefusal {
        why,
        field: Some("/method".to_owned()),
    })?;
    let inputs = runx_runtime::setup_method_inputs(
        &path,
        args.method.as_str(),
        &args.inputs,
        Some(workspace.paths()),
    )
    .map_err(|error| match error {
        runx_runtime::RuntimeError::InputContract { path, message, .. } if path != "/" => {
            ControlRefusal {
                why: message,
                field: Some(format!("/inputs{path}")),
            }
        }
        _ => ControlRefusal {
            why: error.to_string(),
            field: Some("/inputs".to_owned()),
        },
    })?;
    let mut authority = runx_runtime::saved_authorities::standing(workspace.paths())
        .map_err(|error| error.to_string())?;
    if let Some(limit) = args.max_spend_micro_usd {
        crate::skill::set_run_limit(authority.get_or_insert_with(Default::default), limit)?;
    }
    let orchestrator =
        crate::runtime::local_orchestrator(workspace.env()).map_err(|error| error.to_string())?;
    let result = orchestrator
        .submit_skill(
            &SkillRunRequest {
                skill_path: path,
                run_id: Some(id.clone()),
                inputs: inputs.into_iter().collect(),
                run_authority: authority,
                act: None,
                current_context: current_context.into_iter().collect(),
                historical_context: Vec::new(),
                receipt_dir: None,
                answers: None,
                env: workspace.env().clone(),
                cwd: workspace.cwd().to_path_buf(),
                drive: DrivePolicy::unattended(),
            },
            args.method.as_str(),
            args.package_digest.as_ref(),
        )
        .map_err(|error| error.to_string())?;
    Ok((id, result))
}

fn skill_setup_requirements(
    result: runx_runtime::RunResult,
) -> Result<Vec<runx_contracts::SetupRequirement>, ControlRefusal> {
    let request = result
        .pending_requests
        .into_iter()
        .next()
        .ok_or_else(|| "setup returned no request".to_owned())?;
    match request
        .deserialize_into::<runx_contracts::ResolutionRequest>()
        .map_err(|error| error.to_string())?
    {
        runx_contracts::ResolutionRequest::Setup { requirements, .. } => Ok(requirements),
        _ => Err("setup returned a different request kind".to_owned().into()),
    }
}

fn skill_brief(
    brief: &NonEmptyString,
    submission: &str,
    giver: &Giver,
    now: DateTime<Utc>,
) -> Result<runx_contracts::ContextEntry, ControlRefusal> {
    if brief.as_str().len() > 8_192 {
        return Err(ControlRefusal {
            why: "The brief takes at most 8,192 bytes.".to_owned(),
            field: Some("/brief".to_owned()),
        });
    }
    let (purpose, trust) = if matches!(giver, Giver::Person(_)) {
        ("mandate", "person_confirmed")
    } else {
        ("observation", "untrusted_evidence")
    };
    let data = serde_json::json!({ "brief": brief });
    let bytes = runx_contracts::to_canonical_bytes(&data).map_err(|error| error.to_string())?;
    let digest = runx_contracts::sha256_prefixed(&bytes);
    serde_json::from_value(serde_json::json!({
        "schema": "runx.context_entry.v1",
        "type": "runx.skill.brief",
        "summary": "The operator's brief for this run",
        "data": data,
        "labels": { "purpose": purpose, "trust": trust, "sharing": "configured_model" },
        "sources": [format!("runx:skill-submission:{submission}")],
        "origin": {
            "artifact_id": digest,
            "step_id": null,
            "producer": { "skill": "runx/control", "method": "skill_run" },
            "created_at": now.to_rfc3339(),
            "digest": digest,
            "size_bytes": bytes.len(),
        },
    }))
    .map_err(|error| error.to_string().into())
}

/// Install registry skill `skill` in `workspace`, and what runx says of it.
fn install(workspace: &WorkspaceEnv, skill: &str, version: Option<&str>) -> Result<String, String> {
    let target = runx_runtime::registry::resolve::resolve_registry_target(None, workspace.env())
        .map_err(|error| error.to_string())?;
    let Some((_, _, installed)) = crate::registry::install_skill(
        skill,
        version,
        None,
        target,
        workspace.env(),
        workspace.cwd(),
    )
    .map_err(|error| error.to_string())?
    else {
        return Err(format!("the registry publishes no skill {skill}"));
    };
    let named = match &installed.version {
        Some(version) => format!("{skill} {version}"),
        None => skill.to_owned(),
    };
    let vouched = installed
        .trust_tier
        .map(|tier| format!(", which the registry vouches for as {}", tier.as_str()))
        .unwrap_or_default();
    Ok(match installed.status {
        runx_runtime::registry::InstallStatus::Installed => format!("installed {named}{vouched}"),
        runx_runtime::registry::InstallStatus::Unchanged => {
            format!("{named} was installed already{vouched}")
        }
    })
}

/// Remove registry skill `skill` from `workspace`, unless a loop calls it.
fn remove(workspace: &WorkspaceEnv, loops: &Loops, skill: &str) -> Result<String, String> {
    let mut calling = Vec::new();
    for name in loops.names_now().map_err(|error| error.to_string())? {
        let state = loops.state_now(&name).map_err(|error| error.to_string())?;
        if let Ok(Some(file)) = loops.file(&name, &state)
            && runx_runtime::package_named(workspace.env(), workspace.cwd(), &file.calls.skill)
                .is_some_and(|package| package == skill)
        {
            calling.push(name.to_string());
        }
    }
    if !calling.is_empty() {
        return Err(format!(
            "{skill} is called by {}: remove those loops, or change what they call, first",
            calling.join(", ")
        ));
    }
    let removed =
        runx_runtime::registry::remove_registry_skill(workspace.env(), workspace.cwd(), skill)?;
    if removed.is_empty() {
        return Err(format!("this workspace holds no {skill} from a registry"));
    }
    Ok(format!("removed {skill} {}", removed.join(", ")))
}

fn position(loops: &Loops) -> Result<Position, String> {
    // Where the store is now that the command has committed.
    let (store, sequence) = loops
        .position(loops.store())
        .map_err(|error| error.to_string())?;
    Ok(Position::from([(store, sequence)]))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A run gives only what a run may: a person's command, an answer, an
    /// accept or decline, a run closed or what was seen, is refused from a run
    /// on any channel, saying so. A run's removal of a loop waits for the
    /// person instead (tests/conversation.rs).
    #[test]
    fn a_run_never_gives_a_persons_command() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let workspace = WorkspaceEnv::from_admitted(std::collections::BTreeMap::from([
            ("RUNX_CWD".to_owned(), temp.path().display().to_string()),
            (
                "RUNX_HOME".to_owned(),
                temp.path().join("home").display().to_string(),
            ),
        ]))?;
        let run = Answerers::run("run_skills-boss_01");
        for (tool, arguments) in [
            (
                "proposal_accept",
                serde_json::json!({"loop": "acme", "proposal": "run_x/change/acme"}),
            ),
            (
                "proposal_decline",
                serde_json::json!({"loop": "acme", "proposal": "run_x/change/acme"}),
            ),
            ("answer", serde_json::json!({"run": "run_x", "answers": {}})),
            ("run_close", serde_json::json!({"run": "run_x"})),
            (
                "seen",
                serde_json::json!({"through": "2026-11-21T00:00:00Z"}),
            ),
        ] {
            let Value::Object(arguments) = arguments else {
                return Err(format!("{tool}'s arguments aren't a map").into());
            };
            let command = runx_contracts::control::from_tool(tool, arguments)?;
            let refused = execute(&command, &workspace, &run, Utc::now())
                .err()
                .ok_or_else(|| format!("{tool} was given by a run"))?;
            assert!(
                refused.why.contains("a run never gives it"),
                "{tool}: {}",
                refused.why
            );
        }
        Ok(())
    }
}
