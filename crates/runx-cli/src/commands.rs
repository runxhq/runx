//! The commands a person or an agent gives runx (control §7): one set,
//! given by the CLI's words, an MCP tool or the app's buttons alike. Who
//! gives one is the channel's to say, never the command's; each act records
//! them, and returns where the workspace's store stands after it, so the
//! next read shows it.

use chrono::{DateTime, Utc};
use runx_contracts::schema::RunxSchema;
use runx_contracts::views::Position;
use runx_contracts::{Actor, Answerers, JsonObject, JsonValue, ResumeDocument};
use runx_loops::{LoopName, Loops};
use runx_runtime::WorkspaceEnv;
use runx_runtime::orchestrator::{DrivePolicy, ResumeRequest};
use serde::Deserialize;
use serde_json::{Map, Value};

/// One command, as its tool takes it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Command {
    LoopNew(NewArgs),
    LoopEdit(EditArgs),
    LoopRemove(LoopArgs),
    LoopStart(LoopArgs),
    LoopStop(StopArgs),
    LoopRunNow(LoopArgs),
    LoopMessage(MessageArgs),
    LoopRetry(LoopArgs),
    LoopSkip(LoopArgs),
    ProposalAccept(AcceptArgs),
    ProposalDecline(DeclineArgs),
    Answer(AnswerArgs),
    Seen(SeenArgs),
    SkillInstall(InstallArgs),
    SkillRemove(SkillArgs),
}

/// A loop, by its name in its workspace.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct LoopArgs {
    #[serde(rename = "loop")]
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct StopArgs {
    #[serde(rename = "loop")]
    pub name: String,
    /// Why, in the person's words.
    #[serde(default)]
    pub why: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct MessageArgs {
    #[serde(rename = "loop")]
    pub name: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AcceptArgs {
    #[serde(rename = "loop")]
    pub name: String,
    pub proposal: String,
    /// The saved authority a new loop runs under.
    #[serde(default)]
    pub authority: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeclineArgs {
    #[serde(rename = "loop")]
    pub name: String,
    pub proposal: String,
    #[serde(default)]
    pub why: Option<String>,
}

/// A new loop: its name, the method it calls, `<skill>#<method>`, its brief,
/// its inputs, and what wakes it, each as a loop file writes it, such as
/// `{every: 1d}`.
#[derive(Clone, Debug, PartialEq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewArgs {
    #[serde(rename = "loop")]
    pub name: String,
    pub calls: String,
    pub brief: String,
    #[serde(default)]
    pub inputs: JsonObject,
    pub on: Vec<JsonValue>,
}

/// An edit of a loop's file as the person read it: its brief, inputs or
/// wakes, each when given. `revision` is the file's as the loop view's
/// `written` showed it.
#[derive(Clone, Debug, PartialEq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct EditArgs {
    #[serde(rename = "loop")]
    pub name: String,
    pub revision: String,
    #[serde(default)]
    pub brief: Option<String>,
    #[serde(default)]
    pub inputs: Option<JsonObject>,
    #[serde(default)]
    pub on: Option<Vec<JsonValue>>,
}

/// Answers to what a paused run waits on, as a resume document holds them:
/// each bound to the digest of the request it answers.
#[derive(Clone, Debug, PartialEq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AnswerArgs {
    pub run: String,
    pub answers: ResumeDocument,
}

/// The person has seen everything up to `through`, an RFC 3339 time.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SeenArgs {
    pub through: String,
}

/// A registry skill, `<publisher>/<name>`, and the version to install when
/// it isn't the newest this runx reads.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct InstallArgs {
    pub skill: String,
    #[serde(default)]
    pub version: Option<String>,
}

/// A registry skill a workspace holds, `<publisher>/<name>`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SkillArgs {
    pub skill: String,
}

/// Each tool: its name, what it does, and the schema of its arguments.
pub(crate) fn tools() -> Vec<(&'static str, &'static str, Value)> {
    vec![
        (
            "loop_new",
            "Make a loop: its file written, not started.",
            NewArgs::accepted_schema(),
        ),
        (
            "loop_edit",
            "Edit a loop's brief, inputs or wakes, as its file was read.",
            EditArgs::accepted_schema(),
        ),
        (
            "loop_remove",
            "Remove a loop: stopped, and its file deleted. Its record stays.",
            LoopArgs::accepted_schema(),
        ),
        (
            "loop_start",
            "Start a loop, on its file as written now.",
            LoopArgs::accepted_schema(),
        ),
        ("loop_stop", "Stop a loop.", StopArgs::accepted_schema()),
        (
            "loop_run_now",
            "Wake a loop now.",
            LoopArgs::accepted_schema(),
        ),
        (
            "loop_message",
            "Send a loop a message; it wakes on it.",
            MessageArgs::accepted_schema(),
        ),
        (
            "loop_retry",
            "Try a paused loop's failed batch again.",
            LoopArgs::accepted_schema(),
        ),
        (
            "loop_skip",
            "Move a paused loop past its failed batch.",
            LoopArgs::accepted_schema(),
        ),
        (
            "proposal_accept",
            "Accept a change or a new loop a run proposed.",
            AcceptArgs::accepted_schema(),
        ),
        (
            "proposal_decline",
            "Decline a change or a new loop a run proposed.",
            DeclineArgs::accepted_schema(),
        ),
        (
            "answer",
            "Answer what a paused run waits on: approvals and questions are a person's, turns an agent's.",
            AnswerArgs::accepted_schema(),
        ),
        (
            "seen",
            "Mark everything up to a time as seen.",
            SeenArgs::accepted_schema(),
        ),
        (
            "skill_install",
            "Install a registry skill in a workspace, verified as it's written.",
            InstallArgs::accepted_schema(),
        ),
        (
            "skill_remove",
            "Remove a registry skill from a workspace; refused while a loop calls it.",
            SkillArgs::accepted_schema(),
        ),
    ]
}

/// What a command did, where the store stands after it, and the run its
/// host drives on apart: an answered run, which its host takes forward and
/// whose failure to go on it shows as a trouble of its own.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Executed {
    pub said: String,
    pub at: Position,
    pub drive: Option<ResumeRequest>,
}

impl Command {
    /// The tool that gives it.
    pub(crate) const fn tool(&self) -> &'static str {
        match self {
            Self::LoopNew(_) => "loop_new",
            Self::LoopEdit(_) => "loop_edit",
            Self::LoopRemove(_) => "loop_remove",
            Self::LoopStart(_) => "loop_start",
            Self::LoopStop(_) => "loop_stop",
            Self::LoopRunNow(_) => "loop_run_now",
            Self::LoopMessage(_) => "loop_message",
            Self::LoopRetry(_) => "loop_retry",
            Self::LoopSkip(_) => "loop_skip",
            Self::ProposalAccept(_) => "proposal_accept",
            Self::ProposalDecline(_) => "proposal_decline",
            Self::Answer(_) => "answer",
            Self::Seen(_) => "seen",
            Self::SkillInstall(_) => "skill_install",
            Self::SkillRemove(_) => "skill_remove",
        }
    }
}

/// Give `command` in `workspace`, from whom its channel vouches for, at
/// `now`.
///
/// # Errors
///
/// Returns why runx refused it: a loop act or a mark of what was seen from
/// a channel that carries no person, an answer a run doesn't wait on, or a
/// loop that can't take the act.
pub(crate) fn execute(
    command: &Command,
    workspace: &WorkspaceEnv,
    by: &Answerers,
    now: DateTime<Utc>,
) -> Result<Executed, String> {
    let loops = crate::loops::open(workspace)?;
    let person = || person(command, by);
    let loop_name = |name: &str| LoopName::new(name).map_err(|error| error.to_string());
    let fail = |error: runx_loops::LoopError| error.to_string();
    let mut drive = None;
    let said = match command {
        Command::LoopNew(NewArgs {
            name,
            calls,
            brief,
            inputs,
            on,
        }) => {
            person()?;
            let name = loop_name(name)?;
            loops
                .create(&name, calls, brief, inputs.clone(), on.clone())
                .map_err(fail)?;
            format!("made {name}, not started")
        }
        Command::LoopEdit(EditArgs {
            name,
            revision,
            brief,
            inputs,
            on,
        }) => {
            person()?;
            let name = loop_name(name)?;
            let revision = loops
                .edit(
                    &name,
                    revision,
                    brief.as_deref(),
                    inputs.clone(),
                    on.clone(),
                )
                .map_err(fail)?;
            format!("edited {name}, now at {revision}")
        }
        Command::LoopRemove(LoopArgs { name }) => {
            let name = loop_name(name)?;
            loops.remove(&name, &person()?, now).map_err(fail)?;
            format!("removed {name}; its record stays")
        }
        Command::LoopStart(LoopArgs { name }) => {
            let name = loop_name(name)?;
            loops.start(&name, &person()?, now).map_err(fail)?;
            crate::always_on::serve_workspace(workspace)?;
            format!("started {name}")
        }
        Command::LoopStop(StopArgs { name, why }) => {
            let name = loop_name(name)?;
            loops
                .stop(
                    &name,
                    &person()?,
                    why.as_deref().unwrap_or("the person stopped it"),
                    now,
                )
                .map_err(fail)?;
            format!("stopped {name}")
        }
        Command::LoopRunNow(LoopArgs { name }) => {
            let name = loop_name(name)?;
            loops.run_now(&name, &person()?).map_err(fail)?;
            format!("{name} wakes now")
        }
        Command::LoopMessage(MessageArgs { name, text }) => {
            let name = loop_name(name)?;
            loops.message(&name, &person()?, text).map_err(fail)?;
            format!("told {name}")
        }
        Command::LoopRetry(LoopArgs { name }) => {
            let name = loop_name(name)?;
            loops.retry(&name, &person()?, now).map_err(fail)?;
            format!("{name} tries its batch again")
        }
        Command::LoopSkip(LoopArgs { name }) => {
            let name = loop_name(name)?;
            loops.skip(&name, &person()?, now).map_err(fail)?;
            format!("{name} moved past its failed batch")
        }
        Command::ProposalAccept(AcceptArgs {
            name,
            proposal,
            authority,
        }) => {
            let name = loop_name(name)?;
            loops
                .accept(&name, proposal, &person()?, authority.as_deref(), now)
                .map_err(fail)?;
            format!("accepted {proposal}")
        }
        Command::ProposalDecline(DeclineArgs {
            name,
            proposal,
            why,
        }) => {
            let name = loop_name(name)?;
            loops
                .decline(&name, proposal, &person()?, why.as_deref(), now)
                .map_err(fail)?;
            format!("declined {proposal}")
        }
        Command::Answer(AnswerArgs { run, answers }) => {
            drive = Some(answer(workspace, run, answers, by)?);
            format!("answered {run}")
        }
        Command::Seen(SeenArgs { through }) => {
            crate::seen::mark(workspace, &person()?, through)?;
            format!("seen through {through}")
        }
        Command::SkillInstall(InstallArgs { skill, version }) => {
            person()?;
            install(workspace, skill, version.as_deref())?
        }
        Command::SkillRemove(SkillArgs { skill }) => {
            person()?;
            remove(workspace, &loops, skill)?
        }
    };
    crate::always_on::ring(workspace);
    Ok(Executed {
        said,
        at: position(&loops)?,
        drive,
    })
}

/// The person the channel vouches for, which every command but an answer
/// needs: an answer's lanes take each kind as runx checks them.
fn person(command: &Command, by: &Answerers) -> Result<Actor, String> {
    by.person.clone().ok_or_else(|| {
        format!(
            "{} is a person's to give, and this channel carries no person",
            command.tool()
        )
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
) -> Result<ResumeRequest, String> {
    let orchestrator =
        crate::runtime::local_orchestrator(workspace.env()).map_err(|error| error.to_string())?;
    let request = |document: ResumeDocument, by: Answerers| ResumeRequest {
        run_id: run.to_owned(),
        answers: runx_runtime::Answers { document, by },
        receipt_dir: None,
        env: workspace.env().clone(),
        cwd: workspace.cwd().to_path_buf(),
        drive: DrivePolicy::unattended(),
        package_digest: None,
        closure_digest: None,
    };
    orchestrator
        .deliver(&request(answers.clone(), by.clone()))
        .map_err(|error| error.to_string())?;
    Ok(request(ResumeDocument::default(), Answerers::runx()))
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
    for name in loops.names().map_err(|error| error.to_string())? {
        let state = loops.state(&name).map_err(|error| error.to_string())?;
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
    let (store, sequence) = loops.position().map_err(|error| error.to_string())?;
    Ok(Position::from([(store, sequence)]))
}

/// A tool's arguments as the command it names.
///
/// # Errors
///
/// Returns why the arguments don't make that command.
pub(crate) fn from_tool(tool: &str, arguments: Map<String, Value>) -> Result<Command, String> {
    fn args<T: serde::de::DeserializeOwned>(
        tool: &str,
        arguments: Map<String, Value>,
    ) -> Result<T, String> {
        serde_json::from_value(Value::Object(arguments)).map_err(|error| format!("{tool}: {error}"))
    }
    Ok(match tool {
        "loop_new" => Command::LoopNew(args(tool, arguments)?),
        "loop_edit" => Command::LoopEdit(args(tool, arguments)?),
        "loop_remove" => Command::LoopRemove(args(tool, arguments)?),
        "loop_start" => Command::LoopStart(args(tool, arguments)?),
        "loop_stop" => Command::LoopStop(args(tool, arguments)?),
        "loop_run_now" => Command::LoopRunNow(args(tool, arguments)?),
        "loop_message" => Command::LoopMessage(args(tool, arguments)?),
        "loop_retry" => Command::LoopRetry(args(tool, arguments)?),
        "loop_skip" => Command::LoopSkip(args(tool, arguments)?),
        "proposal_accept" => Command::ProposalAccept(args(tool, arguments)?),
        "proposal_decline" => Command::ProposalDecline(args(tool, arguments)?),
        "answer" => Command::Answer(args(tool, arguments)?),
        "seen" => Command::Seen(args(tool, arguments)?),
        "skill_install" => Command::SkillInstall(args(tool, arguments)?),
        "skill_remove" => Command::SkillRemove(args(tool, arguments)?),
        other => return Err(format!("runx has no tool {other}")),
    })
}
