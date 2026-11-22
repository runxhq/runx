//! The commands a person, an agent or a run gives runx (control §7): one
//! set, given by the CLI's words, an MCP tool, the app's buttons or a run's
//! call to runx's own connector alike. Who gives one is the channel's to
//! say, never the command's, and who gives it decides what it does: a
//! person's loop edit writes the file, a run's waits for the person unless
//! its loop's file lets it write that loop. Each act records who gave it,
//! and returns where the workspace's store stands after it, so the next read
//! shows it.

use chrono::{DateTime, Utc};
use runx_contracts::loops::{CallsText, LoopNameText, WakeText};
use runx_contracts::schema::{NonEmptyString, RunxSchema};
use runx_contracts::views::Position;
use runx_contracts::{Actor, Answerers, JsonObject, ResumeDocument};
use runx_loops::{LoopName, Loops};
use runx_runtime::WorkspaceEnv;
use runx_runtime::control::ControlRefusal;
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
    LoopRun(RunArgs),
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
    /// The operator's brief for this run, carried as run context.
    #[serde(default)]
    brief: Option<NonEmptyString>,
    /// Most the submitted run and its children may spend, in integer micro-USD.
    #[serde(default)]
    max_spend_micro_usd: Option<u64>,
}

/// A loop, by its name in its workspace.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct LoopArgs {
    /// The loop's name.
    #[serde(rename = "loop")]
    pub name: LoopNameText,
}

/// A method of a loop's skill, run on the loop with inputs.
#[derive(Clone, Debug, PartialEq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RunArgs {
    /// The loop's name.
    #[serde(rename = "loop")]
    pub name: LoopNameText,
    /// The method to run: one of its skill's that a person starts, as
    /// runx://skills lists each.
    pub method: NonEmptyString,
    /// The method's inputs, over the loop's own.
    #[serde(default)]
    pub inputs: JsonObject,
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
    /// Why, in the person's terms: a run's new loop waits for them with it.
    #[serde(default)]
    pub why: Option<NonEmptyString>,
}

/// An edit of a loop's file as the person read it.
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
    /// The saved authority to use. An empty name uses the workspace's standing authority.
    #[serde(default)]
    pub authority: Option<String>,
    /// The daily spending limit in USD. Zero forbids spending.
    #[serde(default)]
    pub per_day_usd: Option<f64>,
    /// Why, in the person's terms: a run's change waits for them with it.
    #[serde(default)]
    pub why: Option<NonEmptyString>,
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

/// Each command apart from its arguments, in the order its tools are
/// listed: one list makes both the kinds and that order, and every kind
/// decides below what its tool is, what it does, what it takes and whether
/// a run gives it, so a new command can't leave one out.
macro_rules! kinds {
    ($($kind:ident),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(crate) enum Kind {
            $($kind),+
        }

        impl Kind {
            /// Every command's kind, in its tools' order.
            pub(crate) const ALL: &'static [Self] = &[$(Self::$kind),+];
        }
    };
}

kinds!(
    LoopNew,
    LoopEdit,
    LoopRemove,
    LoopStart,
    LoopStop,
    LoopRunNow,
    LoopRun,
    LoopMessage,
    LoopRetry,
    LoopSkip,
    ProposalAccept,
    ProposalDecline,
    Answer,
    RunClose,
    Seen,
    SkillRun,
    SkillInstall,
    SkillRemove,
);

impl Kind {
    /// The tool that gives it.
    pub(crate) const fn tool(self) -> &'static str {
        match self {
            Self::LoopNew => "loop_new",
            Self::LoopEdit => "loop_edit",
            Self::LoopRemove => "loop_remove",
            Self::LoopStart => "loop_start",
            Self::LoopStop => "loop_stop",
            Self::LoopRunNow => "loop_run_now",
            Self::LoopRun => "loop_run",
            Self::LoopMessage => "loop_message",
            Self::LoopRetry => "loop_retry",
            Self::LoopSkip => "loop_skip",
            Self::ProposalAccept => "proposal_accept",
            Self::ProposalDecline => "proposal_decline",
            Self::Answer => "answer",
            Self::RunClose => "run_close",
            Self::Seen => "seen",
            Self::SkillRun => "skill_run",
            Self::SkillInstall => "skill_install",
            Self::SkillRemove => "skill_remove",
        }
    }

    /// How a run gives it, as an operation of runx's own connector; none for
    /// a person's command, which a run never gives (control.md §7).
    pub(crate) const fn run_gives(self) -> Option<ByRun> {
        const fn by_run(operation: &'static str, note: &'static str, asks: bool) -> Option<ByRun> {
            Some(ByRun {
                operation,
                note,
                asks,
            })
        }
        match self {
            Self::LoopNew => by_run(
                "loop.new",
                "From a run it waits for the person to accept it, choosing its authority.",
                false,
            ),
            Self::LoopEdit => by_run(
                "loop.edit",
                "From a run it's the loop's brief and inputs, and it waits for the person to accept it; what wakes a loop stays theirs, unless the run's own loop file lets it write that loop.",
                false,
            ),
            Self::LoopStart => by_run(
                "loop.start",
                "From a run it starts a loop again only on the revision it already runs.",
                false,
            ),
            Self::LoopStop => by_run("loop.stop", "", false),
            Self::LoopRunNow => by_run("loop.run_now", "", false),
            Self::LoopRun => by_run(
                "loop.run",
                "From a run it never runs that run's own loop, and the run doesn't wait for it: its result names the run it started, which run.read reads.",
                false,
            ),
            Self::LoopMessage => by_run(
                "loop.message",
                "From a run it tells only a loop that answers messages, never its own.",
                false,
            ),
            Self::LoopRetry => by_run("loop.retry", "", false),
            Self::LoopSkip => by_run("loop.skip", "", false),
            // A skill's code reaches the workspace: each install, removal and
            // run waits for the person's approval, as a save through
            // skill-lab does.
            Self::SkillRun => by_run("skill.run", "", true),
            Self::SkillInstall => by_run("skill.install", "", true),
            Self::SkillRemove => by_run("skill.remove", "", true),
            Self::LoopRemove
            | Self::ProposalAccept
            | Self::ProposalDecline
            | Self::Answer
            | Self::RunClose
            | Self::Seen => None,
        }
    }

    /// What it does.
    pub(crate) const fn description(self) -> &'static str {
        match self {
            Self::LoopNew => "Make a loop: its file written, not started.",
            Self::LoopEdit => {
                "Edit a loop as its file was read. Only the person sets authority and daily spend."
            }
            Self::LoopRemove => "Remove a loop: stopped, and its file deleted. Its record stays.",
            Self::LoopStart => "Start a loop, on its file as written now.",
            Self::LoopStop => "Stop a loop.",
            Self::LoopRunNow => "Wake a loop now.",
            Self::LoopRun => {
                "Run a method on a loop, with its inputs: started now, for runx to drive."
            }
            Self::LoopMessage => "Send a loop a message; it wakes on it.",
            Self::LoopRetry => "Try a paused loop's failed batch again.",
            Self::LoopSkip => "Move a paused loop past its failed batch.",
            Self::ProposalAccept => "Accept a change or a new loop a run proposed.",
            Self::ProposalDecline => "Decline a change or a new loop a run proposed.",
            Self::Answer => {
                "Answer what a paused run waits on: approvals and questions are a person's, turns an agent's."
            }
            Self::RunClose => {
                "End an open run where it stands, as the person: one an earlier runx started with an act under way, which only that runx goes on with, or any other they're done with. What it already changed stays changed, and its loop wakes again."
            }
            Self::Seen => "Mark everything up to a time as seen.",
            Self::SkillRun => "Submit one standalone run of the selected skill and method.",
            Self::SkillInstall => {
                "Install a registry skill in a workspace, verified as it's written."
            }
            Self::SkillRemove => {
                "Remove a registry skill from a workspace; refused while a loop calls it."
            }
        }
    }

    /// The schema of its arguments.
    pub(crate) fn arguments(self) -> Value {
        match self {
            Self::LoopNew => NewArgs::accepted_schema(),
            Self::LoopEdit => EditArgs::accepted_schema(),
            Self::LoopRemove => LoopArgs::accepted_schema(),
            Self::LoopStart => LoopArgs::accepted_schema(),
            Self::LoopStop => StopArgs::accepted_schema(),
            Self::LoopRunNow => LoopArgs::accepted_schema(),
            Self::LoopRun => RunArgs::accepted_schema(),
            Self::LoopMessage => MessageArgs::accepted_schema(),
            Self::LoopRetry => LoopArgs::accepted_schema(),
            Self::LoopSkip => LoopArgs::accepted_schema(),
            Self::ProposalAccept => AcceptArgs::accepted_schema(),
            Self::ProposalDecline => DeclineArgs::accepted_schema(),
            Self::Answer => AnswerArgs::accepted_schema(),
            Self::RunClose => CloseArgs::accepted_schema(),
            Self::Seen => SeenArgs::accepted_schema(),
            Self::SkillRun => SkillRunArgs::accepted_schema(),
            Self::SkillInstall => InstallArgs::accepted_schema(),
            Self::SkillRemove => SkillArgs::accepted_schema(),
        }
    }
}

/// How a run gives a command: the operation of runx's own connector it's
/// given by, what a run is told of it beyond what it does, and whether each
/// call waits for the person's approval of its exact intent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ByRun {
    pub(crate) operation: &'static str,
    pub(crate) note: &'static str,
    pub(crate) asks: bool,
}

/// Each tool: its name, what it does, and the schema of its arguments.
pub(crate) fn tools() -> Vec<(&'static str, &'static str, Value)> {
    Kind::ALL
        .iter()
        .map(|kind| (kind.tool(), kind.description(), kind.arguments()))
        .collect()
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
    /// The run the command started: a skill submission's, or a loop's
    /// method's.
    pub run: Option<String>,
    /// For a command that asks for a wake, while runx isn't on for its
    /// workspace, the host's line saying so: nothing wakes until it is.
    pub not_on: Option<String>,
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

impl Command {
    /// What it is, apart from its arguments.
    pub(crate) const fn kind(&self) -> Kind {
        match self {
            Self::LoopNew(_) => Kind::LoopNew,
            Self::LoopEdit(_) => Kind::LoopEdit,
            Self::LoopRemove(_) => Kind::LoopRemove,
            Self::LoopStart(_) => Kind::LoopStart,
            Self::LoopStop(_) => Kind::LoopStop,
            Self::LoopRunNow(_) => Kind::LoopRunNow,
            Self::LoopRun(_) => Kind::LoopRun,
            Self::LoopMessage(_) => Kind::LoopMessage,
            Self::LoopRetry(_) => Kind::LoopRetry,
            Self::LoopSkip(_) => Kind::LoopSkip,
            Self::ProposalAccept(_) => Kind::ProposalAccept,
            Self::ProposalDecline(_) => Kind::ProposalDecline,
            Self::Answer(_) => Kind::Answer,
            Self::RunClose(_) => Kind::RunClose,
            Self::Seen(_) => Kind::Seen,
            Self::SkillRun(_) => Kind::SkillRun,
            Self::SkillInstall(_) => Kind::SkillInstall,
            Self::SkillRemove(_) => Kind::SkillRemove,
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
            (None, Kind::Answer) => Ok(Self::Agent(by.agent.clone())),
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
            why: "say why, in the person's terms: it waits for them with it".to_owned(),
            field: Some("/why".to_owned()),
        })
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
    let said = match command {
        Command::LoopNew(NewArgs {
            name,
            calls,
            brief,
            inputs,
            on,
            why,
        }) => {
            let wakes: Vec<_> = on.iter().map(|wake| wake.0.clone()).collect();
            match &giver {
                Giver::Person(_) | Giver::Agent(_) => {
                    let name = loop_name(name)?;
                    loops
                        .create(&name, &calls.0, brief.as_str(), inputs.clone(), wakes)
                        .map_err(fail)?;
                    format!("made {name}, not started")
                }
                // A run's new loop is the person's to make, choosing its
                // authority: it waits for them.
                Giver::Run(run) => {
                    let (from, revision) = ran_from(&loops, run)?;
                    loops
                        .propose_new_loop(
                            (&from, run, &revision),
                            runx_loops::NewLoop {
                                calls: calls.0.clone(),
                                name: name.0.clone(),
                                brief: brief.as_str().to_owned(),
                                inputs: inputs.clone(),
                                on: wakes,
                                why: why_of(why.as_ref())?.to_owned(),
                            },
                            now,
                        )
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
            why,
        }) => {
            let name = loop_name(name)?;
            let control_field = authority
                .as_ref()
                .map(|_| "/authority")
                .or_else(|| per_day_usd.map(|_| "/per_day_usd"));
            if let Some(field) = control_field
                && !matches!(&giver, Giver::Person(_))
            {
                return Err(ControlRefusal {
                    why: "Only the operator can change a loop's authority and daily spend."
                        .to_owned(),
                    field: Some(field.to_owned()),
                });
            }
            if let Some(authority) = authority.as_deref().filter(|name| !name.is_empty()) {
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
            // file lets it write this loop; any other run's waits for the
            // person. Authority and spend changes stay subject to Start.
            let proposing = match &giver {
                Giver::Run(run) => {
                    let (from, revision) = ran_from(&loops, run)?;
                    (!loops.writes(&from, &revision, &name).map_err(fail)?).then_some((from, run))
                }
                Giver::Person(_) | Giver::Agent(_) => None,
            };
            if let Some((from, run)) = proposing {
                if on.is_some() {
                    return Err(ControlRefusal {
                        why: "a run proposes a loop's brief and inputs: what wakes it is the person's to change".to_owned(),
                        field: Some("/on".to_owned()),
                    });
                }
                loops
                    .propose_change(
                        (&from, run),
                        &name,
                        revision.as_str(),
                        brief.as_ref().map(NonEmptyString::as_str),
                        inputs.as_ref(),
                        why_of(why.as_ref())?,
                        now,
                    )
                    .map_err(fail)?;
                format!("proposed a change to {name}: it waits for the person to accept it")
            } else {
                loops
                    .edit(
                        &name,
                        revision.as_str(),
                        runx_loops::Edit {
                            brief: brief.as_ref().map(NonEmptyString::as_str),
                            inputs: inputs.clone(),
                            on: on
                                .as_ref()
                                .map(|on| on.iter().map(|wake| wake.0.clone()).collect()),
                            authority: authority.as_deref(),
                            per_day_usd: *per_day_usd,
                        },
                    )
                    .map_err(fail)?;
                format!("edited {name}")
            }
        }
        Command::LoopRemove(LoopArgs { name }) => {
            let name = loop_name(name)?;
            loops.remove(&name, &giver.actor(), now).map_err(fail)?;
            format!("removed {name}; its record stays")
        }
        Command::LoopStart(LoopArgs { name }) => {
            let name = loop_name(name)?;
            loops.start(&name, &giver.actor(), now).map_err(fail)?;
            crate::always_on::serve_workspace(workspace)?;
            format!("started {name}")
        }
        Command::LoopStop(StopArgs { name, why }) => {
            let name = loop_name(name)?;
            let stopped = match &giver {
                Giver::Run(run) => format!("run {run} stopped it"),
                Giver::Person(_) | Giver::Agent(_) => "the person stopped it".to_owned(),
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
            loops.run_now(&name, &giver.actor()).map_err(fail)?;
            format!("{name} wakes now")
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
                    crate::loops::converse(&loops, workspace, &to, person, now)?;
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
                    &giver.actor(),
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
            let method = method_of(workspace, run.as_str())?;
            close(workspace, run.as_str(), by)?;
            format!("closed a run of {method} where it stood")
        }
        Command::Seen(SeenArgs { through }) => {
            crate::seen::mark(workspace, &giver.actor(), through)?;
            format!("seen through {through}")
        }
        Command::SkillRun(args) => {
            let id = submit_skill(workspace, args, &giver, now)?;
            drive = Some(id.clone());
            started = Some(id);
            format!("started {}#{}", args.skill, args.method)
        }
        Command::SkillInstall(InstallArgs { skill, version }) => install(
            workspace,
            skill.as_str(),
            version.as_ref().map(NonEmptyString::as_str),
        )?,
        Command::SkillRemove(SkillArgs { skill }) => remove(workspace, &loops, skill.as_str())?,
    };
    if drive.is_none() {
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
    );
    Ok(Executed {
        said,
        at: position(&loops)?,
        drive,
        run: started,
        not_on: asks_a_wake
            .then(|| crate::always_on::not_on_here(workspace))
            .flatten(),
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
) -> Result<String, ControlRefusal> {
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
    runx_runtime::check_method_inputs(&path, args.method.as_str(), &args.inputs).map_err(
        |why| ControlRefusal {
            why,
            field: Some("/inputs".to_owned()),
        },
    )?;
    let mut authority = runx_runtime::saved_authorities::standing(workspace.paths())
        .map_err(|error| error.to_string())?;
    if let Some(limit) = args.max_spend_micro_usd {
        crate::skill::set_run_limit(authority.get_or_insert_with(Default::default), limit)?;
    }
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
    Ok(id)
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
    let bytes = serde_json::to_vec(&data).map_err(|error| error.to_string())?;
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
    let kind = Kind::ALL
        .iter()
        .copied()
        .find(|kind| kind.tool() == tool)
        .ok_or_else(|| format!("runx has no tool {tool}"))?;
    Ok(match kind {
        Kind::LoopNew => Command::LoopNew(args(tool, arguments)?),
        Kind::LoopEdit => Command::LoopEdit(args(tool, arguments)?),
        Kind::LoopRemove => Command::LoopRemove(args(tool, arguments)?),
        Kind::LoopStart => Command::LoopStart(args(tool, arguments)?),
        Kind::LoopStop => Command::LoopStop(args(tool, arguments)?),
        Kind::LoopRunNow => Command::LoopRunNow(args(tool, arguments)?),
        Kind::LoopRun => Command::LoopRun(args(tool, arguments)?),
        Kind::LoopMessage => Command::LoopMessage(args(tool, arguments)?),
        Kind::LoopRetry => Command::LoopRetry(args(tool, arguments)?),
        Kind::LoopSkip => Command::LoopSkip(args(tool, arguments)?),
        Kind::ProposalAccept => Command::ProposalAccept(args(tool, arguments)?),
        Kind::ProposalDecline => Command::ProposalDecline(args(tool, arguments)?),
        Kind::Answer => Command::Answer(args(tool, arguments)?),
        Kind::RunClose => Command::RunClose(args(tool, arguments)?),
        Kind::Seen => Command::Seen(args(tool, arguments)?),
        Kind::SkillRun => Command::SkillRun(args(tool, arguments)?),
        Kind::SkillInstall => Command::SkillInstall(args(tool, arguments)?),
        Kind::SkillRemove => Command::SkillRemove(args(tool, arguments)?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A run gives only what a run may: a person's command, an answer, an
    /// accept or decline, a loop's removal, a run closed or what was seen, is
    /// refused from a run on any channel, saying so.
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
            ("loop_remove", serde_json::json!({"loop": "acme"})),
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
            let command = from_tool(tool, arguments)?;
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
