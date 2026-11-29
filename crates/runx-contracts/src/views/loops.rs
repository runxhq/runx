//! The loops of a workspace, and one loop in full.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::Position;
use crate::JsonObject;
use crate::loops::{Action, Ending, Proposal};
use crate::schema::{NonEmptyString, RunxSchema};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum LoopsViewSchema {
    #[serde(rename = "runx.loops.v1")]
    V1,
}

/// `runx loops --json`: every loop of a workspace, and its conversation
/// beside them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.loops.v1")]
pub struct LoopsView {
    pub schema: LoopsViewSchema,
    /// The workspace's id, which runx minted for it.
    pub workspace: NonEmptyString,
    pub at: Position,
    /// The person's loops. The conversation isn't one of them.
    pub loops: Vec<LoopSummary>,
    /// Whether the always-on runx is on to wake them.
    pub host: HostStatus,
    /// What "Talk to runx" messages: the workspace's conversation, by its
    /// name and how it stands. runx makes it the first time anything is said
    /// to it, and starts it each time it's told something, so it's never
    /// started, stopped, run or removed by anyone.
    pub conversation: LoopSummary,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum LoopViewSchema {
    #[serde(rename = "runx.loop.v1")]
    V1,
}

/// `runx loop show <loop> --json`: one loop in full.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.loop.v1")]
pub struct LoopView {
    pub schema: LoopViewSchema,
    /// The workspace's id, which runx minted for it.
    pub workspace: NonEmptyString,
    pub at: Position,
    /// The loop as its listing shows it.
    pub summary: LoopSummary,
    /// The file it runs; absent when it runs none that validates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<LoopFileView>,
    /// Its file as written now, which an edit names by its revision; absent
    /// when it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub written: Option<WrittenLoopFile>,
    /// The inbox position it has answered for.
    pub answered_through: u64,
    /// A revision of its file that widens what it may do, waiting for a
    /// start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_revision: Option<String>,
    /// Prerequisites for the currently written revision, or the running one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<LoopSetup>,
    /// Every notice it keeps, newest last; its summary holds the latest.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notices: Vec<LoopNotice>,
    /// The loop whose run answers what the person says on this loop's page:
    /// this one, when its method answers messages, else the workspace's
    /// conversation, which answers it about this loop.
    pub messages_to: NonEmptyString,
    /// Its latest runs, as its schedule's lane has them, oldest first: the
    /// runs its summary's `runs` counts, and any open or started since, a
    /// method's run among them. Absent when it has run nothing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wakes: Vec<super::ScheduledWake>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct LoopSetup {
    /// The exact written revision of this loop as it now exists.
    pub revision: String,
    pub requirements: Vec<crate::SetupRequirement>,
}

/// A loop as its listing shows it, and what may be done with it now.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct LoopSummary {
    pub name: NonEmptyString,
    /// The entry method it calls, `<skill>#<method>`; absent when no file of
    /// it validates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calls: Option<String>,
    /// Its brief's first line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brief: Option<String>,
    /// What wakes it, each trigger as its file writes it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wakes_on: Vec<String>,
    pub state: LoopStateName,
    /// Why it's paused, stopped, failing, couldn't run or isn't ready.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<LiveRun>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<LastRun>,
    /// How its latest runs ended, counted; absent until one settles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs: Option<RunCounts>,
    /// When it next wakes by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_wake: Option<String>,
    /// When a wake it couldn't run or that failed is tried again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<String>,
    /// What it can't do now, each with since when and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failing: Vec<Failing>,
    /// The latest thing a run told the person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<LoopNotice>,
    /// Changes and new loops its runs proposed, waiting on the person.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proposals: Vec<LoopProposal>,
    /// The person's own runs on it still open.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open: Vec<OpenRun>,
    /// How many of its runs wait on the person.
    pub waiting: u32,
    /// What may be done with it now.
    pub can: Vec<LoopAction>,
    /// What it's for, as checks a run apart from the work answers (§19).
    /// Absent, it repeats its method: a playbook on a trigger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<LoopGoal>,
    /// When its job is over (§20). Absent, it runs until the person stops
    /// it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ends: Option<LoopEnds>,
}

/// When a loop's job is over: its `ends` as its file writes it, a date it
/// runs through or a time, and the instant that comes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct LoopEnds {
    pub written: NonEmptyString,
    pub at: NonEmptyString,
}

/// A loop's goal as its listing shows it: its words, and how its last check
/// came out, since when.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct LoopGoal {
    /// The goal in the person's words.
    pub says: String,
    /// The method that judges it, `<skill>#<method>`.
    pub evaluator: String,
    /// How far back each check looks, as its file writes it.
    pub window: String,
    /// What a met goal does to the loop.
    pub met: crate::loops::GoalMet,
    /// The method of the loop's skill a miss starts, when it names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revise: Option<String>,
    /// How its last check came out.
    pub standing: GoalStanding,
    /// Since when that has held; absent before its first check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// When it was last checked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<String>,
    /// Each criterion its last check found not met or couldn't answer, with
    /// what was expected and what happened.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<LoopGoalFailure>,
    /// Why its last check couldn't check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// The check under way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checking: Option<NonEmptyString>,
    /// The latest window it was missed over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missed: Option<GoalWindow>,
    /// When it's next checked by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check: Option<String>,
}

/// How a goal's last check came out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum GoalStanding {
    /// Not checked yet.
    Unchecked,
    Met,
    NotMet,
    /// Its check couldn't tell.
    Inconclusive,
    /// Its check couldn't run or returned no verdict it could read.
    CouldntCheck,
}

/// A criterion a goal's check found not met, or couldn't answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct LoopGoalFailure {
    pub criterion: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual: Option<String>,
}

/// A span a goal was judged over, `from` up to `until`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalWindow {
    pub from: String,
    pub until: String,
}

/// Whether a loop runs, as a person reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum LoopStateName {
    /// Made, never started.
    New,
    Running,
    Paused,
    Stopped,
    /// Running, its last wakes failing and tried again.
    Failing,
    /// Running, and it couldn't start its last wake.
    CouldntRun,
    /// Its file, as written now, doesn't validate.
    NotReady,
}

/// The wake whose run works the loop now, and what it waits on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct LiveRun {
    pub run: NonEmptyString,
    pub since: String,
    pub waits_on: WaitsOn,
    /// When it waits for a time, that time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
}

/// What a run waits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum WaitsOn {
    /// Nothing: it's working.
    Nothing,
    /// The person's answer: an approval, a question, a purchase.
    Person,
    /// A time runx keeps.
    Time,
    /// runx finding out how an effect ended.
    Reconciliation,
    /// Its model's turn, which runx drives next.
    Turn,
    /// Its process stopped mid-run, and runx takes it up again.
    Orphaned,
    /// An earlier runx started it while an act of its was under way, so it
    /// goes on only under that runx: only the person's close ends it.
    OlderRunx,
}

/// How the loop's run last settled.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct LastRun {
    pub run: NonEmptyString,
    /// The run in one line, as a wake's says it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    pub at: String,
    pub ending: Ending,
}

/// How a loop's latest runs ended, counted from its record: its wakes and
/// the person's runs on it alike.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct RunCounts {
    /// How many runs these count: its latest, at most ten.
    pub of: u32,
    /// When the earliest of them settled.
    pub since: String,
    /// How many ended each way, and when the latest of them did, by the
    /// outcome each one's ending names, as its receipt does: `completed`,
    /// `failed`, `timed_out` and the rest.
    pub ended: BTreeMap<String, EndedCount>,
    /// How its latest runs have ended since the last that ended otherwise:
    /// whether what came before still happens.
    pub holding: Holding,
}

/// A loop's latest runs that all ended one way, up to the one before them
/// that ended otherwise.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct Holding {
    /// The outcome its ending names.
    pub outcome: String,
    pub count: u32,
    /// When the first of them settled.
    pub since: String,
}

/// How many of a loop's latest runs ended one way, and when the latest of
/// them did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct EndedCount {
    pub count: u32,
    pub last: String,
}

/// Something a loop can't do now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct Failing {
    pub what: FailingWhat,
    /// The feed, `<connector>/<feed>`, when it's a feed that fails.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed: Option<String>,
    pub since: String,
    pub why: String,
}

/// What of a loop fails, beside a wake it couldn't run, which its state
/// says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum FailingWhat {
    /// A feed it can't read.
    Feed,
    /// What the always-on runx can't do for it.
    Host,
}

/// Something a run told the person, with the action it offers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct LoopNotice {
    pub id: NonEmptyString,
    /// The run that told it; absent for an ending runx tells (§20).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<NonEmptyString>,
    pub text: String,
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<Action>,
}

/// What a run proposed of a loop, waiting on the person: a change, a start,
/// a removal, a new loop, or that its job is done.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct LoopProposal {
    pub id: NonEmptyString,
    pub run: NonEmptyString,
    pub at: String,
    pub proposal: Proposal,
    /// What would wake a proposed new loop, or the loop a change proposes
    /// new wakes for, each in runx's words, as a loop's own wakes are said.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wakes_on: Vec<String>,
    /// The loop a start or a removal acts on, as the file the run read
    /// writes it: its record keeps that file, so it's said whether or not
    /// the loop still stands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acts_on: Option<ActsOn>,
    /// Made against a file that's no longer what it acts on, or a start of a
    /// loop that runs since, so only declined.
    pub outdated: bool,
}

/// A loop as a file of it writes it, in a loop summary's words.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ActsOn {
    /// The entry method it calls, `<skill>#<method>`.
    pub calls: String,
    /// Its brief's first line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brief: Option<String>,
    /// What wakes it, each trigger in runx's words.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wakes_on: Vec<String>,
}

/// A person's own run on a loop, still open, and what it waits on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct OpenRun {
    pub run: NonEmptyString,
    pub method: NonEmptyString,
    pub waits_on: WaitsOn,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
}

/// What a person may do with a loop now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum LoopAction {
    Start,
    Stop,
    RunNow,
    Message,
    Retry,
    Skip,
}

/// A level of the person's memory a loop's runs read, as memory takes it, so
/// a turn can name it to memory as it reads it here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct LoopMemoryLevel {
    pub level: super::memory::MemoryLevel,
    /// The brand's name, when the level is a brand's; `*` for every brand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brand: Option<NonEmptyString>,
    /// The project's name, when the level is a project's; `*` for every
    /// project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<NonEmptyString>,
}

/// A loop's file as it runs: what it calls, its brief, what wakes it and how
/// far each is taken, and its inputs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct LoopFileView {
    pub calls: String,
    pub brief: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wakes_on: Vec<Trigger>,
    #[serde(default, skip_serializing_if = "JsonObject::is_empty")]
    pub inputs: JsonObject,
    /// The saved authority its runs act under, when it names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority: Option<String>,
    /// Its daily spending limit in USD, which meters its runs: absent when
    /// its file says zero or nothing, which meters nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_day_usd: Option<f64>,
    /// The person's memory its runs read, each level as memory takes it:
    /// `{level: personal}`, `{level: workspace}`, or a brand's or a project's
    /// in the workspace, `{level: brand, brand: <name>}`, `*` naming every
    /// one. Its runs read the levels but `*` when a call names none, and keep
    /// the person's words at any of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads_memory: Vec<LoopMemoryLevel>,
    /// What its runs keep in memory: `said`, the person's words, only as
    /// they confirm them; `observed`, what a run found, in the workspace's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keeps_memory: Vec<String>,
    /// Other publishers' packages its runs compose that reach that memory
    /// as the person's own code does, as its file names them: `acme/writer`,
    /// or `acme/*` for every one of acme's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub memory_packages: Vec<String>,
    /// What its runs ask of the workspace's runx, as runx's own connector's
    /// operations: each view they read, such as `loop.read`, and each command
    /// they give, such as `loop.message`. A loop edit or a new loop from one of its runs waits
    /// for the person.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gives_commands: Vec<String>,
    /// The loops whose files its runs' `loop.edit` writes outright, waiting
    /// for no one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub writes_loops: Vec<String>,
}

/// A loop's file as written now: what a person edits, in its own words.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct WrittenLoopFile {
    /// Revision token for this file and the lifetime of its loop.
    /// Edits are refused once the file changes or the loop is removed.
    pub revision: NonEmptyString,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calls: Option<crate::loops::CallsText>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brief: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_day_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "JsonObject::is_empty")]
    pub inputs: JsonObject,
    /// What wakes it, each as the file writes it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub on: Vec<crate::loops::WakeText>,
}

/// One thing that wakes a loop, and how far its events are taken.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct Trigger {
    /// The trigger in its file's words.
    pub trigger: String,
    /// A feed, and how far it's read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed: Option<FeedRead>,
    /// A webhook, and whether it has an address yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook: Option<Webhook>,
}

/// How far a loop's feed is read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct FeedRead {
    /// `<connector>/<feed>`.
    pub feed: String,
    /// Its cursor; absent while it's read from its start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_up_to: Option<String>,
}

/// A loop's webhook, by its name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct Webhook {
    pub name: String,
    pub has_address: bool,
}

/// Whether the always-on runx is on for this workspace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct HostStatus {
    pub on: bool,
    /// How it stands, in its own words, as `runx status` says it.
    pub status: String,
}
