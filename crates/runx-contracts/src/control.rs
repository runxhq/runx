//! The commands a person, an agent or a run gives runx (control.md §7), as
//! every carrier takes them: one set, given by the CLI's words, an MCP tool,
//! the app's buttons or a run's call to runx's own connector alike. Each is
//! defined here once, its tool, what it does, its arguments and whether a run
//! gives it, so no carrier holds a definition of its own (surface.md). Who
//! gives one is the channel's to say, and what it then does is its host's.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::loops::{CallsText, LoopNameText, SkillText, WakeText};
use crate::schema::{NonEmptyString, RunxSchema};
use crate::{JsonObject, ResumeDocument};

/// One command, as its tool takes it.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    LoopNew(NewArgs),
    LoopEdit(EditArgs),
    LoopRemove(LoopRemoveArgs),
    LoopStart(LoopStartArgs),
    LoopStop(StopArgs),
    LoopRunNow(LoopArgs),
    LoopRun(RunArgs),
    LoopMessage(MessageArgs),
    LoopRetry(LoopArgs),
    LoopSkip(LoopArgs),
    LoopCheck(LoopArgs),
    ProposalAccept(AcceptArgs),
    ProposalDecline(DeclineArgs),
    Answer(AnswerArgs),
    RunClose(CloseArgs),
    Seen(SeenArgs),
    SkillRun(SkillRunArgs),
    SetupInspect(LoopArgs),
    SetupApply(SetupApplyArgs),
    SetupRetry(SetupRetryArgs),
    SkillInstall(InstallArgs),
    SkillRemove(SkillArgs),
    ConnectorConnect(ConnectArgs),
    BrowserInput(BrowserInputArgs),
}

#[derive(Clone, Debug, PartialEq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct SetupApplyArgs {
    pub subject: SetupSubject,
    pub binding: crate::connector::ConnectorBinding,
    pub uses: Vec<NonEmptyString>,
    pub skill_scope: Option<NonEmptyString>,
    pub scopes: Vec<NonEmptyString>,
    pub target: Option<NonEmptyString>,
    #[serde(default)]
    pub parameters: JsonObject,
    pub action: SetupAction,
    /// What the loop of the run waiting on this setup may spend a day, in
    /// USD, written to its file as the connection is selected: a priced
    /// connector of a slot is connected with the limit that lets it serve
    /// (skill-composition §7.5, call 3).
    #[serde(default)]
    pub per_day_usd: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, RunxSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SetupAction {
    /// Start a connection this runx holds; finish it with `finish_connect`
    /// and the connection's id.
    Connect,
    BeginConnect {
        secret: Option<crate::connector::SecretName>,
    },
    FinishConnect {
        session_id: NonEmptyString,
    },
    ConfirmLocalSession,
    SelectInstance {
        instance_id: crate::connector::InstanceId,
    },
    SelectHostedGrant {
        grant_id: NonEmptyString,
    },
    OpenSecureEntry {
        credential: crate::connector::CredentialName,
        secret: crate::connector::SecretName,
    },
    BindSecret {
        credential: crate::connector::CredentialName,
        secret: crate::connector::SecretName,
        /// Additional scopes and targets the operator reviewed for the same use.
        #[serde(default)]
        checks: Vec<SetupCheck>,
    },
}

#[derive(Clone, Debug, PartialEq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct SetupCheck {
    pub scopes: Vec<NonEmptyString>,
    pub target: Option<NonEmptyString>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct SetupRetryArgs {
    pub run: NonEmptyString,
    pub request_digest: crate::Digest,
}

#[derive(Clone, Debug, PartialEq, Deserialize, RunxSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SetupSubject {
    Run {
        run: NonEmptyString,
        request_digest: crate::Digest,
    },
    Loop {
        #[serde(rename = "loop")]
        name: LoopNameText,
        revision: crate::Digest,
    },
}

/// A one-off run of the exact package and method a person selected.
#[derive(Clone, Debug, PartialEq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillRunArgs {
    pub skill: NonEmptyString,
    pub method: NonEmptyString,
    pub package_digest: crate::Digest,
    /// One client-generated UUID per submission, kept across retries.
    pub submission: NonEmptyString,
    #[serde(default)]
    pub inputs: JsonObject,
    /// The operator's brief for this run, carried as run context.
    #[serde(default)]
    pub brief: Option<NonEmptyString>,
    /// Most the submitted run and its children may spend, in integer micro-USD.
    #[serde(default)]
    pub max_spend_micro_usd: Option<u64>,
}

/// A loop, by its name in its workspace.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct LoopArgs {
    /// The loop's name.
    #[serde(rename = "loop")]
    pub name: LoopNameText,
}

#[derive(Clone, Debug, PartialEq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
/// Start a loop, optionally against a revision the person reviewed.
pub struct LoopStartArgs {
    /// The loop's name.
    #[serde(rename = "loop")]
    pub name: LoopNameText,
    /// The revision of its file that was read, as its view's
    /// `written.revision` gives it: a file changed since is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<crate::Digest>,
    /// Why, in the person's terms: a run's start waits for them with it.
    #[serde(default)]
    pub why: Option<NonEmptyString>,
}

/// Remove a loop, optionally against a revision the person reviewed.
#[derive(Clone, Debug, PartialEq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct LoopRemoveArgs {
    /// The loop's name.
    #[serde(rename = "loop")]
    pub name: LoopNameText,
    /// The revision of its file that was read, as its view's
    /// `written.revision` gives it: a file changed since is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<crate::Digest>,
    /// Only a draft never started: the app's discard of one.
    #[serde(default)]
    pub draft_only: bool,
    /// Why, in the person's terms: a run's removal waits for them with it.
    #[serde(default)]
    pub why: Option<NonEmptyString>,
}

/// A method of a loop's skill, run on the loop with inputs.
#[derive(Clone, Debug, PartialEq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct RunArgs {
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
pub struct StopArgs {
    /// The loop's name.
    #[serde(rename = "loop")]
    pub name: LoopNameText,
    /// Why, in the person's words.
    #[serde(default)]
    pub why: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct MessageArgs {
    /// The loop's name.
    #[serde(rename = "loop")]
    pub name: LoopNameText,
    /// What the person tells it; it wakes on it.
    pub text: NonEmptyString,
    /// The run the person is looking at as they say it, which is what "this
    /// run" means in their words: one of this workspace's runs, given whole
    /// to the run that answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<NonEmptyString>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct AcceptArgs {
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
pub struct DeclineArgs {
    /// The loop's name.
    #[serde(rename = "loop")]
    pub name: LoopNameText,
    /// The proposal's id, as the loop view gives it.
    pub proposal: NonEmptyString,
    /// Why, in the person's words.
    #[serde(default)]
    pub why: Option<String>,
    /// What the person asks the proposal's maker to change, in their words,
    /// in place of `why` (control.md section 5b): the loop or the
    /// conversation that made it is told, and proposes again. Only a change
    /// or a new loop takes changes.
    #[serde(default)]
    pub changes: Option<NonEmptyString>,
}

/// A new loop: its name, and either the loop a skill ships to start as, or
/// the method it calls, its brief and what wakes it; each as a loop file
/// writes it.
#[derive(Clone, Debug, PartialEq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct NewArgs {
    /// The new loop's name.
    #[serde(rename = "loop")]
    pub name: LoopNameText,
    /// A skill whose shipped loop it starts as: what it calls, its goal,
    /// end and commands as the package writes them. Its brief, inputs and
    /// wakes are the package's unless given here.
    #[serde(default)]
    pub from: Option<SkillText>,
    /// The method it calls; a skill's shipped loop names its own.
    #[serde(default)]
    pub calls: Option<CallsText>,
    /// What it's for, in a sentence or two: it's given to every run. Needed
    /// unless it starts as a skill's loop.
    #[serde(default)]
    pub brief: Option<NonEmptyString>,
    /// The method's inputs, as runx://skills gives each method's. Starting as
    /// a skill's loop, each given replaces that loop's own.
    #[serde(default)]
    pub inputs: JsonObject,
    /// What wakes it, besides the person's messages and running it now.
    /// Needed unless it starts as a skill's loop.
    #[serde(default)]
    pub on: Option<Vec<WakeText>>,
    /// The person's memory its runs read and keep, as a loop's file writes it,
    /// `{read: [personal, workspace, {brand: <name>}], keep: [said, observed]}`,
    /// in place of the memory a skill's loop ships with: where its runs work,
    /// said once, as the loop is made. Its `packages` name other publishers'
    /// packages that reach it as runx's and the workspace's do, such as
    /// `acme/*`. A loop that reads more waits for the person to start it.
    #[serde(default)]
    pub memory: Option<JsonObject>,
    /// Why, in the person's terms: a run's new loop waits for them with it.
    #[serde(default)]
    pub why: Option<NonEmptyString>,
}

/// An edit of a loop's file as the person read it.
#[derive(Clone, Debug, PartialEq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct EditArgs {
    /// The loop's name.
    #[serde(rename = "loop")]
    pub name: LoopNameText,
    /// The file's revision as the loop view's `written` showed it: an edit of
    /// a file that changed since is refused.
    pub revision: NonEmptyString,
    /// What it's for, in a sentence or two: it's given to every run.
    #[serde(default)]
    pub brief: Option<NonEmptyString>,
    /// Only the method's inputs that change, each by its name as runx://skills
    /// gives the method's and each whole; one given as null is taken away.
    /// The rest stand.
    #[serde(default)]
    pub inputs: Option<JsonObject>,
    /// What wakes it, besides the person's messages and running it now.
    #[serde(default)]
    pub on: Option<Vec<WakeText>>,
    /// The saved authority to use. An empty name uses the workspace's standing authority.
    #[serde(default)]
    pub authority: Option<String>,
    /// The daily spending limit in USD: above zero, it meters the loop's
    /// runs, each held to what's left of it; zero turns metering off.
    #[serde(default)]
    pub per_day_usd: Option<f64>,
    /// What the loop is for, judged by a check apart from its work.
    #[serde(default)]
    pub goal: Option<GoalArgs>,
    /// When its job is over: a date it runs through, such as 2027-03-31,
    /// or a time with its offset. Empty, it runs until the person stops it.
    #[serde(default)]
    pub ends: Option<String>,
    /// Why, in the person's terms: a run's change waits for them with it.
    #[serde(default)]
    pub why: Option<NonEmptyString>,
}

/// A loop's goal as the person sets it (loop.md §19): what success looks
/// like, the method that judges it apart from the work, and over what
/// window. An empty `says` takes the goal away.
#[derive(Clone, Debug, PartialEq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalArgs {
    /// What success looks like, in the person's words. Empty, the loop has
    /// no goal.
    pub says: String,
    /// The method that judges it, `<skill>#<method>`: it declares effects
    /// none, takes the window and subject each check gives it, and returns
    /// a runx.verdict.v1 with its criteria.
    #[serde(default)]
    pub evaluator: Option<CallsText>,
    /// The evaluator's inputs.
    #[serde(default)]
    pub inputs: Option<JsonObject>,
    /// How far back each check looks, such as 14d.
    #[serde(default)]
    pub window: Option<String>,
    /// What a met goal does: go_on, or stop.
    #[serde(default)]
    pub met: Option<crate::loops::GoalMet>,
    /// A method of the loop's own skill, `<skill>#<method>`, started when the
    /// goal is missed over a window.
    #[serde(default)]
    pub revise: Option<CallsText>,
}

/// Answers to what a paused run waits on, as a resume document holds them:
/// each bound to the digest of the request it answers.
#[derive(Clone, Debug, PartialEq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct AnswerArgs {
    pub run: String,
    pub answers: ResumeDocument,
}

/// The person's input on a run's tab (control.md §12), at a point given as
/// fractions of its view's image.
#[derive(Clone, Debug, PartialEq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct BrowserInputArgs {
    /// The run whose browser it is, as its view names it.
    pub run: NonEmptyString,
    pub event: BrowserEvent,
}

/// A press, move, release, wheel, text or key on a run's tab.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrowserEvent {
    Down { x: f64, y: f64 },
    Move { x: f64, y: f64 },
    Up { x: f64, y: f64 },
    Wheel { x: f64, y: f64, dx: f64, dy: f64 },
    Text { text: String },
    Key { key: BrowserKey },
}

/// A key that isn't text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum BrowserKey {
    Enter,
    Backspace,
    Tab,
    Escape,
    Delete,
    ArrowLeft,
    ArrowUp,
    ArrowRight,
    ArrowDown,
}

/// A run the person ends where it stands.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct CloseArgs {
    /// The run, as runx://today or a loop's view names it.
    pub run: NonEmptyString,
}

/// The person has seen everything up to `through`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct SeenArgs {
    /// An RFC 3339 time.
    pub through: String,
}

/// A registry skill, `<publisher>/<name>`, and the version to install when
/// it isn't the newest this runx reads.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct InstallArgs {
    /// The skill's package, `<publisher>/<name>`, as runx://registry gives it.
    pub skill: NonEmptyString,
    /// Its version; the newest this runx reads when none is given.
    #[serde(default)]
    pub version: Option<NonEmptyString>,
}

/// A registry skill a workspace holds, `<publisher>/<name>`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillArgs {
    /// The skill's package, `<publisher>/<name>`.
    pub skill: NonEmptyString,
}

/// A connector to connect, as runx://connectors names it, and the operation
/// it's wanted for, when it's wanted for one.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectArgs {
    /// The connector's name, as runx://connectors gives it.
    pub connector: crate::connector::ConnectorName,
    /// The operation it's wanted for; its first when none is given.
    #[serde(default)]
    pub operation: Option<crate::connector::OperationName>,
}

/// Each command apart from its arguments, in the order its tools are
/// listed: one list makes both the kinds and that order, and every kind
/// decides below what its tool is, what it does, what it takes and whether
/// a run gives it, so a new command can't leave one out.
macro_rules! kinds {
    ($($kind:ident),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Kind {
            $($kind),+
        }

        impl Kind {
            /// Every command's kind, in its tools' order.
            pub const ALL: &'static [Self] = &[$(Self::$kind),+];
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
    LoopCheck,
    ProposalAccept,
    ProposalDecline,
    Answer,
    RunClose,
    Seen,
    SkillRun,
    SetupInspect,
    SetupApply,
    SetupRetry,
    SkillInstall,
    SkillRemove,
    ConnectorConnect,
    BrowserInput,
);

impl Kind {
    /// The tool that gives it.
    pub const fn tool(self) -> &'static str {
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
            Self::LoopCheck => "loop_check",
            Self::ProposalAccept => "proposal_accept",
            Self::ProposalDecline => "proposal_decline",
            Self::Answer => "answer",
            Self::RunClose => "run_close",
            Self::Seen => "seen",
            Self::SkillRun => "skill_run",
            Self::SetupInspect => "setup_inspect",
            Self::SetupApply => "setup_apply",
            Self::SetupRetry => "setup_retry",
            Self::SkillInstall => "skill_install",
            Self::SkillRemove => "skill_remove",
            Self::ConnectorConnect => "connector_connect",
            Self::BrowserInput => "browser_input",
        }
    }

    /// How a run gives it, as an operation of runx's own connector; none for
    /// a person's command, which a run never gives (control.md §7).
    pub const fn run_gives(self) -> Option<ByRun> {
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
                "From a run it waits for the person to accept it, unless the run's own loop file lets it write that loop's brief, inputs and wakes.",
                false,
            ),
            // A start takes the file as written, which may widen what the
            // loop does, and a stop may be the person's: only they start a
            // loop, so a run's start waits for them, as its edit does.
            Self::LoopStart => by_run(
                "loop.start",
                "From a run it waits for the person to accept it, then starts the loop on the file the run read.",
                false,
            ),
            Self::LoopRemove => by_run(
                "loop.remove",
                "From a run it waits for the person to accept it.",
                false,
            ),
            Self::LoopStop => by_run("loop.stop", "", false),
            Self::LoopRunNow => by_run(
                "loop.run_now",
                "From a run it answers once the wake is put, and the run doesn't wait for it: loop.read names the run it starts, and run.read gives what that returned once it ends. A run never wakes a stopped loop: loop.start proposes its start.",
                false,
            ),
            Self::LoopRun => by_run(
                "loop.run",
                "From a run it never runs that run's own loop or a stopped one, and the run doesn't wait for it: its result names the run it started, and run.read gives what that returned once it ends.",
                false,
            ),
            Self::LoopMessage => by_run(
                "loop.message",
                "From a run it tells only a loop that answers messages, never its own.",
                false,
            ),
            Self::LoopRetry => by_run("loop.retry", "", false),
            Self::LoopSkip => by_run("loop.skip", "", false),
            // A skill's code reaches the workspace: each install and removal
            // waits for the person's approval, as a save through skill-lab
            // does.
            Self::SkillInstall => by_run("skill.install", "", true),
            Self::SkillRemove => by_run("skill.remove", "", true),
            // Connecting is the person's: a connector not connected yet waits
            // on them connecting it in runx's own form, where a key goes
            // without passing through the run, and that is their consent.
            Self::ConnectorConnect => by_run(
                "connector.connect",
                "From a run, a connector not connected yet waits on the person connecting it in runx's own form; its key never reaches the run.",
                false,
            ),
            // A run calls a skill it needs as its own child. Giving skill.run
            // is another act: it asks the person to start a root run of a
            // skill in their workspace, under its standing authority, as a
            // request from outside does (Fieldwork's registry entries submit
            // their private skills so). So it always waits on the person.
            Self::SkillRun => by_run(
                "skill.run",
                "From a run it asks the person to start the run, and the run doesn't wait for it: its result names the run it started, which run.read reads.",
                true,
            ),
            // A goal is judged apart from the work: no run asks for its own
            // loop's check, or another's.
            Self::LoopCheck
            | Self::ProposalAccept
            | Self::ProposalDecline
            | Self::Answer
            | Self::RunClose
            | Self::Seen
            | Self::SetupInspect
            | Self::SetupApply
            | Self::SetupRetry
            | Self::BrowserInput => None,
        }
    }

    /// What it does.
    pub const fn description(self) -> &'static str {
        match self {
            Self::LoopNew => {
                "Make a loop, its file written, not started: from a skill's own loop, or from the method it calls, its brief and what wakes it."
            }
            Self::LoopEdit => {
                "Change a loop: the revision its file was read at, and only the fields that change."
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
            Self::LoopCheck => {
                "Check a loop's goal now: a run apart from its work judges it, and changes nothing."
            }
            Self::ProposalAccept => {
                "Accept what a run proposed: a change, a start, a removal, a new loop, or that its loop's job is done, which stops the loop."
            }
            Self::ProposalDecline => {
                "Decline what a run proposed: a change, a start, a removal, a new loop, or that its loop's job is done, which lets the loop go on."
            }
            Self::Answer => {
                "Answer what a paused run waits on: approvals and questions are a person's, turns an agent's."
            }
            Self::RunClose => {
                "End an open run where it stands, as the person: one an earlier runx started with an act under way, which only that runx goes on with, or any other they're done with. What it already changed stays changed, and its loop wakes again."
            }
            Self::Seen => "Mark everything up to a time as seen.",
            Self::SkillRun => "Submit one standalone run of the selected skill and method.",
            Self::SetupInspect => "Read the written loop's setup requirements without starting it.",
            Self::SetupApply => {
                "Set up the selected pinned connector with its exact scopes. Only the person can bind it."
            }
            Self::SetupRetry => {
                "Continue the recorded run after verifying its current prerequisites."
            }
            Self::SkillInstall => {
                "Install a registry skill in a workspace to keep it there, verified as it's written. Running one needs no install."
            }
            Self::SkillRemove => {
                "Remove a registry skill from a workspace; refused while a loop calls it."
            }
            Self::ConnectorConnect => {
                "Connect a connector to the workspace, so the skills that use it can: one connected already says so."
            }
            Self::BrowserInput => {
                "Work a run's browser as the person: a press, move, release, wheel, text or key on its tab, at a point given as fractions of its view's image. The agent's next step takes the tab back."
            }
        }
    }

    /// The schema of its arguments.
    pub fn arguments(self) -> Value {
        match self {
            Self::LoopNew => NewArgs::accepted_schema(),
            Self::LoopEdit => EditArgs::accepted_schema(),
            Self::LoopRemove => LoopRemoveArgs::accepted_schema(),
            Self::LoopStart => LoopStartArgs::accepted_schema(),
            Self::LoopStop => StopArgs::accepted_schema(),
            Self::LoopRunNow => LoopArgs::accepted_schema(),
            Self::LoopRun => RunArgs::accepted_schema(),
            Self::LoopMessage => MessageArgs::accepted_schema(),
            Self::LoopRetry => LoopArgs::accepted_schema(),
            Self::LoopSkip => LoopArgs::accepted_schema(),
            Self::LoopCheck => LoopArgs::accepted_schema(),
            Self::ProposalAccept => AcceptArgs::accepted_schema(),
            Self::ProposalDecline => DeclineArgs::accepted_schema(),
            Self::Answer => AnswerArgs::accepted_schema(),
            Self::RunClose => CloseArgs::accepted_schema(),
            Self::Seen => SeenArgs::accepted_schema(),
            Self::SkillRun => SkillRunArgs::accepted_schema(),
            Self::SetupInspect => LoopArgs::accepted_schema(),
            Self::SetupApply => SetupApplyArgs::accepted_schema(),
            Self::SetupRetry => SetupRetryArgs::accepted_schema(),
            Self::SkillInstall => InstallArgs::accepted_schema(),
            Self::SkillRemove => SkillArgs::accepted_schema(),
            Self::ConnectorConnect => ConnectArgs::accepted_schema(),
            Self::BrowserInput => BrowserInputArgs::accepted_schema(),
        }
    }
}

/// What only the person sets of a loop, in `EditArgs`' order: what it may
/// act and spend under, and what it's for and when it's over, so no run
/// grades its own work. A run proposes them, its change waiting for the
/// person whatever its own loop lets it write; an agent is refused them, and
/// told where the person sets each.
pub const PERSON_SETS: [&str; 4] = ["authority", "per_day_usd", "goal", "ends"];

/// Why an agent is refused `field` of loop `name`, one of what only the
/// person sets, saying where the person sets it: its file, where a change
/// that widens the loop waits for a start, and runx's app for what its
/// editor sets.
#[must_use]
pub fn person_sets_why(field: &str, name: &str) -> String {
    let (what, key, in_app) = match field {
        "authority" => ("authority", "authority", true),
        "per_day_usd" => ("daily spend", "policy.spend.per_day_usd", true),
        "goal" => ("goal", "goal", false),
        _ => ("end", "ends", false),
    };
    let file = format!(
        "loops/{name}.yaml as `{key}`, where a change that widens what the loop may do waits for `runx start {name}`"
    );
    let place = if in_app {
        format!("in runx's app, or in {file}")
    } else {
        format!("in {file}")
    };
    format!("a loop's {what} is the person's to set, so tell them: they set it {place}")
}

/// How a run gives a command: the operation of runx's own connector it's
/// given by, what a run is told of it beyond what it does, and whether each
/// call waits for the person's approval of its exact intent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ByRun {
    pub operation: &'static str,
    pub note: &'static str,
    pub asks: bool,
}

/// Each tool: its name, what it does, and the schema of its arguments.
pub fn tools() -> Vec<(&'static str, &'static str, Value)> {
    Kind::ALL
        .iter()
        .map(|kind| (kind.tool(), kind.description(), kind.arguments()))
        .collect()
}

impl Command {
    /// What it is, apart from its arguments.
    pub const fn kind(&self) -> Kind {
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
            Self::LoopCheck(_) => Kind::LoopCheck,
            Self::ProposalAccept(_) => Kind::ProposalAccept,
            Self::ProposalDecline(_) => Kind::ProposalDecline,
            Self::Answer(_) => Kind::Answer,
            Self::RunClose(_) => Kind::RunClose,
            Self::Seen(_) => Kind::Seen,
            Self::SkillRun(_) => Kind::SkillRun,
            Self::SetupInspect(_) => Kind::SetupInspect,
            Self::SetupApply(_) => Kind::SetupApply,
            Self::SetupRetry(_) => Kind::SetupRetry,
            Self::SkillInstall(_) => Kind::SkillInstall,
            Self::SkillRemove(_) => Kind::SkillRemove,
            Self::ConnectorConnect(_) => Kind::ConnectorConnect,
            Self::BrowserInput(_) => Kind::BrowserInput,
        }
    }
}

/// A tool's arguments as the command it names.
///
/// # Errors
///
/// Returns why the arguments don't make that command.
pub fn from_tool(tool: &str, arguments: Map<String, Value>) -> Result<Command, String> {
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
        Kind::LoopCheck => Command::LoopCheck(args(tool, arguments)?),
        Kind::ProposalAccept => Command::ProposalAccept(args(tool, arguments)?),
        Kind::ProposalDecline => Command::ProposalDecline(args(tool, arguments)?),
        Kind::Answer => Command::Answer(args(tool, arguments)?),
        Kind::RunClose => Command::RunClose(args(tool, arguments)?),
        Kind::Seen => Command::Seen(args(tool, arguments)?),
        Kind::SkillRun => Command::SkillRun(args(tool, arguments)?),
        Kind::SetupInspect => Command::SetupInspect(args(tool, arguments)?),
        Kind::SetupApply => Command::SetupApply(args(tool, arguments)?),
        Kind::SetupRetry => Command::SetupRetry(args(tool, arguments)?),
        Kind::SkillInstall => Command::SkillInstall(args(tool, arguments)?),
        Kind::SkillRemove => Command::SkillRemove(args(tool, arguments)?),
        Kind::ConnectorConnect => Command::ConnectorConnect(args(tool, arguments)?),
        Kind::BrowserInput => Command::BrowserInput(args(tool, arguments)?),
    })
}

/// runx's own connector: the commands a run may give and its host's views
/// read, as operations, each a run gives taking its tool's arguments from the
/// same type and naming its tool, which the `control` implementation gives to
/// its host's one execute as the run. The runtime embeds what this renders,
/// and `connectors/runx/connector.yaml` is that text, held to it by a test.
pub fn connector_manifest() -> String {
    let mut lines = vec![
        "# Rendered from runx's commands (runx-contracts, src/control.rs); a test holds".to_owned(),
        "# this file to them. Regenerate with RUNX_WRITE_RUNX_CONNECTOR=1 cargo test".to_owned(),
        "# -p runx-contracts runx_connector.".to_owned(),
        "schema: runx.connector.v1".to_owned(),
        "name: runx".to_owned(),
        "title: runx".to_owned(),
        "description: The workspace's own runx, as the run that calls it. Read the views its person's app draws, and give the commands its authority grants, each as the run, through the one execute the person's channels use. A loop edit or a new loop from a run waits for the person, unless its loop's file lets it write that loop.".to_owned(),
        "category: agent-tools".to_owned(),
        "auth:".to_owned(),
        "  none: {}".to_owned(),
        "placements:".to_owned(),
        "  local:".to_owned(),
        "    auth: [none]".to_owned(),
        "operations:".to_owned(),
    ];
    let mut operation = |name: &str, description: &str, schema: &Value, does: Does<'_>| {
        let write = matches!(does, Does::Command { .. });
        lines.push(format!("  {name}:"));
        lines.push(format!("    description: {}", yaml_text(description)));
        lines.push(format!(
            "    verb: {}",
            if write { "write" } else { "read" }
        ));
        // Each operation is its own permission: a grant of the loops is no
        // grant of the day.
        lines.push(format!("    scopes: [runx.{name}]"));
        lines.push("    # Runs in runx itself, so nothing charges for it.".to_owned());
        lines.push("    cost: {usd_micro: 0, per: request, source: observed}".to_owned());
        lines.push(match does {
            Does::Read {
                at: Some(address), ..
            } => format!("    target:\n      template: {}", yaml_text(address)),
            _ => format!(
                "    target:\n      template: {{\"$argument\": \"{}\"}}",
                target_of(schema)
            ),
        });
        if write {
            // Its host's answer confirms it: it commits and says where.
            lines.push("    guarantees: {readback: unavailable}".to_owned());
        }
        if let Does::Command { asks: true, .. } = does {
            lines.push("    approval: required".to_owned());
        }
        lines.push(format!("    input_schema: {schema}"));
        lines.push(match does {
            Does::Read { view, .. } => {
                format!("    implementation:\n      control: {{view: {view}}}")
            }
            Does::Command { tool, .. } => {
                format!("    implementation:\n      control: {{command: {tool}}}")
            }
        });
    };
    // The views a run reads, each by its own typed arguments: nothing a
    // model is given builds an address (surface.md, rule 6).
    let instant = |what: &str| json!({"type": "string", "minLength": 1, "description": what});
    operation(
        "loop.list",
        "Every loop of this workspace: what each calls, what wakes it and when it next wakes, whether it's started, how its last run ended, and what waits on the person.",
        &json!({"type": "object", "additionalProperties": false, "properties": {}}),
        Does::Read {
            view: "loops",
            at: Some("runx://loops"),
        },
    );
    operation(
        "loop.read",
        "One loop in full: its file, its state, its runs and what they told the person, how far it has answered its inbox, and what it proposes.",
        &json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["loop"],
            "properties": {"loop": {"type": "string", "minLength": 1, "description": "The loop's name, as loop.list gives it."}},
        }),
        Does::Read {
            view: "loop",
            at: None,
        },
    );
    operation(
        "today.read",
        "The person's day in this workspace: what waits on them, what's failing or overdue, what they decided and what came of it, what changed and what's next.",
        &json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "from": instant("The start of the day to read, an RFC 3339 time. Left out, it is today."),
                "until": instant("Its end, an RFC 3339 time. Left out, it is a day after from."),
            },
        }),
        Does::Read {
            view: "today",
            at: Some("runx://today"),
        },
    );
    for kind in Kind::ALL {
        let Some(by_run) = kind.run_gives() else {
            continue;
        };
        let description = match by_run.note {
            "" => kind.description().to_owned(),
            note => format!("{} {note}", kind.description()),
        };
        operation(
            by_run.operation,
            &description,
            &kind.arguments(),
            Does::Command {
                tool: kind.tool(),
                asks: by_run.asks,
            },
        );
    }
    let mut manifest = lines.join("\n");
    manifest.push('\n');
    manifest
}

/// What an operation does: reads a view by its name from typed arguments,
/// or gives a command by its tool. A read is about the address `at`, or with
/// none, the thing its arguments name.
#[derive(Clone, Copy)]
enum Does<'a> {
    Read { view: &'a str, at: Option<&'a str> },
    Command { tool: &'a str, asks: bool },
}

/// The argument an operation's target is, as its schema names it: the skill,
/// or the loop it acts on.
fn target_of(schema: &Value) -> &'static str {
    let names = |field: &str| schema["properties"].get(field).is_some();
    if names("skill") {
        "/skill"
    } else if names("connector") {
        "/connector"
    } else {
        "/loop"
    }
}

/// Text as a YAML scalar: JSON's quoting is YAML's.
fn yaml_text(text: &str) -> String {
    Value::String(text.to_owned()).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_apply_requires_one_exact_subject() -> Result<(), Box<dyn std::error::Error>> {
        let schema = SetupApplyArgs::accepted_schema();
        let subject = &schema["properties"]["subject"];
        assert!(
            schema["required"]
                .as_array()
                .is_some_and(|keys| keys.contains(&Value::from("subject")))
        );
        assert_eq!(subject["anyOf"].as_array().map(Vec::len), Some(2));

        let digest = crate::sha256_prefixed(b"setup subject");
        assert!(
            serde_json::from_value::<SetupSubject>(serde_json::json!({
                "kind": "run", "run": "held", "request_digest": digest,
            }))
            .is_ok()
        );
        assert!(
            serde_json::from_value::<SetupSubject>(serde_json::json!({
                "kind": "loop", "loop": "outreach", "revision": digest,
            }))
            .is_ok()
        );
        assert!(
            serde_json::from_value::<SetupSubject>(serde_json::json!({
                "kind": "loop", "loop": "outreach", "revision": digest, "run": "held",
            }))
            .is_err()
        );
        Ok(())
    }

    /// The published manifest is the one the commands render: each command
    /// a run may give is an operation taking its tool's arguments.
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "a test reads the environment it runs in, never a run's"
    )]
    fn runx_connector_is_the_commands_a_run_may_give() -> Result<(), Box<dyn std::error::Error>> {
        let crate_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let rendered = connector_manifest();
        let path = crate_dir.join("../../connectors/runx/connector.yaml");
        if std::env::var_os("RUNX_WRITE_RUNX_CONNECTOR").is_some() {
            std::fs::write(&path, &rendered)?;
        }
        assert!(
            std::fs::read_to_string(&path)? == rendered,
            "{} is stale: RUNX_WRITE_RUNX_CONNECTOR=1 cargo test -p runx-contracts runx_connector",
            path.display()
        );
        Ok(())
    }
}
