/* runx's views, as runx serves them (control.md §6). The app reads these and
   nothing else: every type here is OSS's generated contract.

   A field marked `agreed` is agreed with OSS and not yet in the generated
   contract: optional here, so the app draws without it, and gone when the
   contract carries it. */
import type {
  ActorContract,
  ActsOnContract,
  ApprovalGateContract,
  BrowserViewContract,
  ContentContract,
  EndingContract,
  FailingLoopContract,
  FindingContract,
  LoopFileViewContract,
  LoopProposalContract,
  LoopStateNameContract,
  LoopSummaryContract,
  LoopViewContract,
  LoopsViewContract,
  ModelCallContract,
  ModelCallSentContract,
  ModelCallUsageContract,
  NextWakeContract,
  OverdueContract,
  PresentedContract,
  ProposalContract,
  PurchaseRequestContract,
  QuestionContract,
  ConnectorEntryContract,
  ConnectorsViewContract,
  SetupRequirementContract,
  ResolutionRequestContract,
  RunCallContract,
  RunRoundContract,
  RunStepContract,
  RunViewContract,
  ScheduleLaneContract,
  ScheduleViewContract,
  ScheduledWakeContract,
  TodayViewContract,
  TriggerContract,
  UnreadyContract,
  WaitingRequestContract,
  WaitingRunContract,
  WaitingProposalContract,
  WokenByContract,
  ChangedContract,
  StrandedRunContract,
  LateContract,
  SettingsViewContract,
  SkillPageContract,
  SkillsViewContract,
  MemoryViewContract,
  RegistryViewContract,
  RegistrySkillContract,
} from "@runxhq/contracts";

export type MemoryView = MemoryViewContract;
export type MemoryEntry = MemoryViewContract["entries"][number];

export type SkillsView = SkillsViewContract;
export type Skill = SkillsViewContract["skills"][number];
/** A workspace skill's page, whole: the app frames it and hands it what the skill's methods return. */
export type SkillPage = SkillPageContract;

export type SettingsView = SettingsViewContract;
/** `runx://registry`: a page of the registry runx installs from, searched live, so it has no store position. */
export type RegistryView = RegistryViewContract;
export type RegistrySkill = RegistrySkillContract;

export type Actor = ActorContract;
export type Content = ContentContract;
export type Ending = EndingContract;
export type Finding = FindingContract;
export type Gate = ApprovalGateContract;
export type LoopFile = LoopFileViewContract;
export type LoopProposal = LoopProposalContract;
export type ActsOn = ActsOnContract;
export type LoopState = LoopStateNameContract;
export type LoopView = LoopViewContract;
export type ModelCall = ModelCallContract;
export type Sent = ModelCallSentContract;
export type Tokens = ModelCallUsageContract;
export type NextWake = NextWakeContract;
export type Overdue = OverdueContract;
export type Presented = PresentedContract;
export type Proposal = ProposalContract;
export type Purchase = PurchaseRequestContract;
export type Question = QuestionContract;
export type Request = ResolutionRequestContract;
export type Round = RunRoundContract;
export type Step = RunStepContract;
/** A message the person sent a loop, with how it's answered: by the run of the loop that took it, still going,
    replied, or ended without a reply (control §10). */
export type LoopMessage = NonNullable<ScheduleLaneContract["messages"]>[number];
export type MessageAnswer = NonNullable<LoopMessage["answer"]>;
export type ScheduleLane = ScheduleLaneContract;
export type ScheduleView = ScheduleViewContract;
export type Wake = ScheduledWakeContract;

/** What a skill publishes about the loop it ships, as the Start sheet draws it. Proposed: runx's skills view carries
    no card yet, so this is the app's own shape until the contract has one, and only the fixtures hold any. */
export type StartCard = {
  /** The skill, as a loop's file calls it. */
  readonly calls: string;
  readonly title: string;
  /** The one line under its title. */
  readonly promise: string;
  /** What it does on its own, a line each. */
  readonly does: readonly string[];
  /** What it brings to the person before it acts. */
  readonly asks: string;
  /** What it needs connected, a name each. */
  readonly needs: readonly string[];
  readonly image: string;
};
export type Trigger = TriggerContract;
export type Unready = UnreadyContract;
export type WaitingProposal = WaitingProposalContract;
export type WokenBy = WokenByContract;
export type Changed = ChangedContract;
/** Something the person decided in the day, and what came of it. */
export type Decided = TodayViewContract["decided"][number];
export type DecidedAnswer = Extract<Decided["what"], { kind: "answer" }>;
export type DecidedProposal = Extract<Decided["what"], { kind: "proposal" }>;
export type RunAfter = DecidedAnswer["after"];
export type Stranded = StrandedRunContract;
export type Late = LateContract;

/** A limit an answer uses, as runx counts it: a term's uses or a day budget,
    and what this answer adds to it. */
export type Limit = { readonly label: string; readonly used: number; readonly adds?: number; readonly of: number; readonly unit?: string };

export type Call = RunCallContract & {
  /** proposed (skill-composition §7, edge 27): the connector that served a call of a slot, and each passed over before
      it with why, as its receipt records them. */
  readonly served?: { readonly connector: string; readonly passed?: readonly { readonly connector: string; readonly why: string }[] };
};

/** The connectors a person can connect, as `runx://connectors` serves them: every screen draws a connector one way. */
export type ConnectorsView = ConnectorsViewContract;
export type Connector = ConnectorEntryContract;
/** A slot none of whose connectors can serve a call, answered by connecting any one of them (§7.2.5). */
export type SlotSetup = Extract<SetupRequirementContract, { kind: "slot" }>;
export type WaitingRequest = WaitingRequestContract & {
  /** agreed: the limits runx enforces that this answer uses. */
  readonly limits?: readonly Limit[];
};
export type WaitingRun = Omit<WaitingRunContract, "requests"> & { readonly requests: readonly WaitingRequest[] };
export type FailingLoop = FailingLoopContract;
export type TodayView = Omit<TodayViewContract, "waiting"> & { readonly waiting: readonly WaitingRun[] };
export type LoopSummary = LoopSummaryContract;
export type LoopsView = LoopsViewContract;
export type RunView = RunViewContract;
/** A run's browser tab, live (control.md §12). */
export type BrowserView = BrowserViewContract;

/** Where a view is read: each is an MCP resource (control.md, the public surface). */
export const uri = {
  /** The person's day: theirs when given, from its first instant until the next day's, else runx's own (UTC). */
  today: (from?: Date, until?: Date) => (from && until ? `runx://today?from=${encodeURIComponent(from.toISOString())}&until=${encodeURIComponent(until.toISOString())}` : "runx://today"),
  settings: () => "runx://settings",
  skills: () => "runx://skills",
  connectors: () => "runx://connectors",
  memory: () => "runx://memory",
  registry: (q: string, cursor?: string) => `runx://registry?q=${encodeURIComponent(q)}${cursor ? `&cursor=${encodeURIComponent(cursor)}` : ""}`,
  loops: () => "runx://loops",
  loop: (workspace: string, name: string) => `runx://loops/${enc(workspace)}/${enc(name)}`,
  run: (workspace: string, id: string) => `runx://runs/${enc(workspace)}/${enc(id)}`,
  /** A workspace skill's page, by its path in the workspace, such as `skills/brief`. */
  view: (workspace: string, path: string) => `runx://views/${enc(workspace)}/${path.split("/").map(enc).join("/")}`,
  /** A run's browser tab, live: its next repaint after `after` (control.md §12). */
  browser: (workspace: string, id: string, after: number) => `runx://runs/${enc(workspace)}/${enc(id)}/browser?after=${after}`,
  schedule: (from: Date, until: Date) => `runx://schedule?from=${encodeURIComponent(from.toISOString())}&until=${encodeURIComponent(until.toISOString())}`,
};
const enc = (part: string) => encodeURIComponent(part);
