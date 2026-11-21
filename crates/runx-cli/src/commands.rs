//! The commands a person or an agent gives runx (control §7): one set,
//! given by the CLI's words, an MCP tool or the app's buttons alike. Who
//! gives one is the channel's to say, never the command's; each act records
//! them, and returns where the workspace's store stands after it, so the
//! next read shows it.

use chrono::{DateTime, Utc};
use runx_contracts::loops::{CallsText, LoopNameText, WakeText};
use runx_contracts::schema::{NonEmptyString, RunxSchema};
use runx_contracts::views::Position;
use runx_contracts::{Actor, Answerers, JsonObject, ResumeDocument};
use runx_loops::{LoopName, Loops};
use runx_runtime::WorkspaceEnv;
use runx_runtime::adapters::mcp::ControlRefusal;
use runx_runtime::orchestrator::{DrivePolicy, ResumeRequest, SkillRunRequest};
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
    RunClose(CloseArgs),
    Seen(SeenArgs),
    SkillRun(SkillRunArgs),
    SkillInstall(InstallArgs),
    SkillRemove(SkillArgs),
}

/// A one-off run of the exact package and method a person selected.
#[derive(Clone, Debug, PartialEq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SkillRunArgs {
    skill: NonEmptyString,
    method: NonEmptyString,
    package_digest: runx_contracts::Digest,
    /// One client-generated UUID per submission, kept across retries.
    submission: NonEmptyString,
    #[serde(default)]
    inputs: JsonObject,
}

/// A loop, by its name in its workspace.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct LoopArgs {
    /// The loop's name.
    #[serde(rename = "loop")]
    pub name: LoopNameText,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct StopArgs {
    /// The loop's name.
    #[serde(rename = "loop")]
    pub name: LoopNameText,
    /// Why, in the person's words.
    #[serde(default)]
    pub why: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct MessageArgs {
    /// The loop's name.
    #[serde(rename = "loop")]
    pub name: LoopNameText,
    /// What the person tells it; it wakes on it.
    pub text: NonEmptyString,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AcceptArgs {
    /// The loop's name.
    #[serde(rename = "loop")]
    pub name: LoopNameText,
    /// The proposal's id, as the loop view gives it.
    pub proposal: NonEmptyString,
    /// The saved authority a new loop runs under.
    #[serde(default)]
    pub authority: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeclineArgs {
    /// The loop's name.
    #[serde(rename = "loop")]
    pub name: LoopNameText,
    /// The proposal's id, as the loop view gives it.
    pub proposal: NonEmptyString,
    /// Why, in the person's words.
    #[serde(default)]
    pub why: Option<String>,
}

/// A new loop: its name, the method it calls, its brief, its inputs, and
/// what wakes it, each as a loop file writes it.
#[derive(Clone, Debug, PartialEq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewArgs {
    /// The new loop's name.
    #[serde(rename = "loop")]
    pub name: LoopNameText,
    /// The method it calls.
    pub calls: CallsText,
    /// What it's for, in a sentence or two: it's given to every run.
    pub brief: NonEmptyString,
    /// The method's inputs, as runx://skills gives each method's.
    #[serde(default)]
    pub inputs: JsonObject,
    /// What wakes it, besides the person's messages and running it now.
    pub on: Vec<WakeText>,
}

/// An edit of a loop's file as the person read it: its brief, inputs or
/// wakes, each when given.
#[derive(Clone, Debug, PartialEq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct EditArgs {
    /// The loop's name.
    #[serde(rename = "loop")]
    pub name: LoopNameText,
    /// The file's revision as the loop view's `written` showed it: an edit of
    /// a file that changed since is refused.
    pub revision: NonEmptyString,
    /// What it's for, in a sentence or two: it's given to every run.
    #[serde(default)]
    pub brief: Option<NonEmptyString>,
    /// The method's inputs, as runx://skills gives each method's.
    #[serde(default)]
    pub inputs: Option<JsonObject>,
    /// What wakes it, besides the person's messages and running it now.
    #[serde(default)]
    pub on: Option<Vec<WakeText>>,
}

/// Answers to what a paused run waits on, as a resume document holds them:
/// each bound to the digest of the request it answers.
#[derive(Clone, Debug, PartialEq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AnswerArgs {
    pub run: String,
    pub answers: ResumeDocument,
}

/// A run the person ends where it stands.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CloseArgs {
    /// The run, as runx://today or a loop's view names it.
    pub run: NonEmptyString,
}

/// The person has seen everything up to `through`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SeenArgs {
    /// An RFC 3339 time.
    pub through: String,
}

/// A registry skill, `<publisher>/<name>`, and the version to install when
/// it isn't the newest this runx reads.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct InstallArgs {
    /// The skill's package, `<publisher>/<name>`, as runx://registry gives it.
    pub skill: NonEmptyString,
    /// Its version; the newest this runx reads when none is given.
    #[serde(default)]
    pub version: Option<NonEmptyString>,
}

/// A registry skill a workspace holds, `<publisher>/<name>`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SkillArgs {
    /// The skill's package, `<publisher>/<name>`.
    pub skill: NonEmptyString,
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
            "run_close",
            "End an open run where it stands, as the person: one an earlier runx started with an act under way, which only that runx goes on with, or any other they're done with. What it already changed stays changed, and its loop wakes again.",
            CloseArgs::accepted_schema(),
        ),
        (
            "seen",
            "Mark everything up to a time as seen.",
            SeenArgs::accepted_schema(),
        ),
        (
            "skill_run",
            "Submit one standalone run of the selected skill and method.",
            SkillRunArgs::accepted_schema(),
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
    /// The run the command answered, which its host drives on.
    pub drive: Option<String>,
    /// The new run a skill submission admitted.
    pub run: Option<String>,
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
            Self::RunClose(_) => "run_close",
            Self::Seen(_) => "seen",
            Self::SkillRun(_) => "skill_run",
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
) -> Result<Executed, ControlRefusal> {
    let loops = crate::loops::open(workspace)?;
    let person = || person(command, by);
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
    let mut submitted = None;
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
                .create(
                    &name,
                    &calls.0,
                    brief.as_str(),
                    inputs.clone(),
                    on.iter().map(|wake| wake.0.clone()).collect(),
                )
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
            loops
                .edit(
                    &name,
                    revision.as_str(),
                    brief.as_ref().map(NonEmptyString::as_str),
                    inputs.clone(),
                    on.as_ref()
                        .map(|on| on.iter().map(|wake| wake.0.clone()).collect()),
                )
                .map_err(fail)?;
            format!("edited {name}")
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
            loops
                .message(&name, &person()?, text.as_str())
                .map_err(fail)?;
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
            let proposed = proposed(&loops, &name, proposal.as_str());
            loops
                .accept(
                    &name,
                    proposal.as_str(),
                    &person()?,
                    authority.as_deref(),
                    now,
                )
                .map_err(fail)?;
            match proposed {
                Some(runx_loops::Proposal::NewLoop { name: made, .. }) => {
                    format!("made {made}, not started")
                }
                _ => format!("changed {name} as it proposed"),
            }
        }
        Command::ProposalDecline(DeclineArgs {
            name,
            proposal,
            why,
        }) => {
            let name = loop_name(name)?;
            let proposed = proposed(&loops, &name, proposal.as_str());
            loops
                .decline(&name, proposal.as_str(), &person()?, why.as_deref(), now)
                .map_err(fail)?;
            match proposed {
                Some(runx_loops::Proposal::NewLoop { name: made, .. }) => {
                    format!("declined the new loop {made}")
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
        Command::RunClose(CloseArgs { run }) => {
            person()?;
            let method = method_of(workspace, run.as_str())?;
            close(workspace, run.as_str(), by)?;
            format!("closed a run of {method} where it stood")
        }
        Command::Seen(SeenArgs { through }) => {
            crate::seen::mark(workspace, &person()?, through)?;
            format!("seen through {through}")
        }
        Command::SkillRun(args) => {
            person()?;
            let id = submit_skill(workspace, args)?;
            drive = Some(id.clone());
            submitted = Some(id);
            format!("started {}#{}", args.skill, args.method)
        }
        Command::SkillInstall(InstallArgs { skill, version }) => {
            person()?;
            install(
                workspace,
                skill.as_str(),
                version.as_ref().map(NonEmptyString::as_str),
            )?
        }
        Command::SkillRemove(SkillArgs { skill }) => {
            person()?;
            remove(workspace, &loops, skill.as_str())?
        }
    };
    crate::always_on::ring(workspace);
    Ok(Executed {
        said,
        at: position(&loops)?,
        drive,
        run: submitted,
    })
}

/// The person the channel vouches for, which every command but an answer
/// needs: an answer's lanes take each kind as runx checks them.
fn person(command: &Command, by: &Answerers) -> Result<Actor, ControlRefusal> {
    by.person.clone().ok_or_else(|| {
        format!(
            "{} is a person's to give, and this channel carries no person",
            command.tool()
        )
        .into()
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

/// The method run `run` calls, as runx names it (`skill#method`): how a
/// command says which run it acted on, since a person never sees its id.
fn method_of(workspace: &WorkspaceEnv, run: &str) -> Result<String, String> {
    let read = runx_runtime::run_record::read_run(workspace.env(), workspace.cwd(), run, None)
        .map_err(|error| error.to_string())?;
    Ok(format!("{}#{}", read.run.skill, read.run.method))
}

/// What loop `name`'s open proposal `id` proposes, read before it's
/// answered, so the command says what it did by what it was. None when
/// there's no such proposal, which its answer refuses.
fn proposed(loops: &Loops, name: &LoopName, id: &str) -> Option<runx_loops::Proposal> {
    let state = loops.state(name).ok()?;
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

/// The resume that takes run `run` on once its person answered, bringing
/// nothing itself, so it applies what the run's inbox holds: driven by runx,
/// as nobody's watching, when runx drives the run's turns; when its host
/// does, as far as runx goes before that host's next turn.
///
/// # Errors
///
/// Returns why the run's record couldn't be read.
pub(crate) fn drive_on(workspace: &WorkspaceEnv, run: &str) -> Result<ResumeRequest, String> {
    let read = runx_runtime::run_record::read_run(workspace.env(), workspace.cwd(), run, None)
        .map_err(|error| error.to_string())?;
    Ok(ResumeRequest {
        run_id: run.to_owned(),
        answers: runx_runtime::Answers {
            document: ResumeDocument::default(),
            by: Answerers::runx(),
        },
        receipt_dir: None,
        env: workspace.env().clone(),
        cwd: workspace.cwd().to_path_buf(),
        drive: match read.run.driver {
            runx_contracts::RunDriver::Managed => DrivePolicy::unattended(),
            runx_contracts::RunDriver::Attached => DrivePolicy::HostDriven,
        },
        package_digest: None,
        closure_digest: None,
    })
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

fn submit_skill(workspace: &WorkspaceEnv, args: &SkillRunArgs) -> Result<String, ControlRefusal> {
    let submission = args.submission.as_str();
    if !is_submission_uuid(submission) {
        return Err("skill submission must be a UUID".to_owned().into());
    }
    let id = format!("{SKILL_SUBMISSION_PREFIX}{submission}");
    let path = runx_runtime::registry::resolve::resolve_skill_path(
        std::path::Path::new(args.skill.as_str()),
        workspace.cwd(),
        workspace.env(),
    )
    .map_err(|why| ControlRefusal {
        why,
        field: Some("/skill".to_owned()),
    })?;
    runx_runtime::check_method_inputs(&path, args.method.as_str(), &args.inputs).map_err(
        |why| ControlRefusal {
            why,
            field: Some("/inputs".to_owned()),
        },
    )?;
    let authority = runx_runtime::saved_authorities::standing(workspace.paths())
        .map_err(|error| error.to_string())?;
    let orchestrator =
        crate::runtime::local_orchestrator(workspace.env()).map_err(|error| error.to_string())?;
    orchestrator
        .submit_skill(
            &SkillRunRequest {
                skill_path: path,
                run_id: Some(id.clone()),
                inputs: args.inputs.clone().into_iter().collect(),
                run_authority: authority,
                act: None,
                current_context: Vec::new(),
                historical_context: Vec::new(),
                receipt_dir: None,
                answers: None,
                env: workspace.env().clone(),
                cwd: workspace.cwd().to_path_buf(),
                drive: DrivePolicy::unattended(),
            },
            args.method.as_str(),
            &args.package_digest.to_string(),
        )
        .map_err(|error| error.to_string())?;
    Ok(id)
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
        "run_close" => Command::RunClose(args(tool, arguments)?),
        "seen" => Command::Seen(args(tool, arguments)?),
        "skill_run" => Command::SkillRun(args(tool, arguments)?),
        "skill_install" => Command::SkillInstall(args(tool, arguments)?),
        "skill_remove" => Command::SkillRemove(args(tool, arguments)?),
        other => return Err(format!("runx has no tool {other}")),
    })
}
