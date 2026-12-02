/* The shape of round 9's situation data, as fixtures/world.ts reads it. */
import type { JsonObject, LoopEndsContract, LoopGoalContract } from "@runxhq/contracts";
import type { FileTrigger } from "../runx/source.js";

export type On = { trigger: "time" | "feed" | "webhook" | "message"; days?: number[]; at?: number[]; source?: string; rate?: number; hours?: [number, number]; today?: number[]; pins?: number[] };
export type Failure = { decided_by: string; reason: string; next: string; at?: number };
export type RawLoop = {
  /** The workspace it's in, when it isn't the first. */
  workspace?: string;
  name: string; calls: string; state: "new" | "running" | "failing" | "couldnt_run" | "stopped" | "paused"; brief: string; on: On[];
  /** What wakes it, as the person wrote it in its file, once they have; else read from `on`. */
  file?: readonly FileTrigger[];
  /** Its file went outside runx, which keeps only its record. */
  unfiled?: boolean;
  typical: { secs: [number, number]; inp: [number, number]; out: [number, number] };
  inputs: JsonObject; authority: string[];
  limits: { label: string; used: number; of: number; unit?: string }[];
  watches: { what: string; position: string }[];
  records: unknown[];
  /** What a run of it that completed returned: the result runx sealed it with. */
  returns?: JsonObject;
  fails?: { from: number; told?: number; failure: Failure } | null;
  /** What it's for, judged apart from its work, and how its last check came out. */
  goal?: LoopGoalContract;
  /** When its job is over. */
  ends?: LoopEndsContract;
};
/** A call a run made. A skill call's `inside` is what the run it started called, its one step's calls. */
export type TrailCall = { target: string; arg: string; ms?: number; result: string; bad?: boolean; waiting?: boolean; served?: { connector: string; passed?: { connector: string; why: string }[] }; view?: { kind: "lines"; lines: string[] } | { kind: "table"; cols: string[]; rows: string[][] }; inside?: TrailCall[] };
export type ChangedFile = { path: string; add: number; del: number; hunks?: { at: string; lines: [string, string][] }[] };
export type What =
  | { type: "message"; channel: string; from: string; to: string; subject: string; body: string[] }
  | { type: "change"; act: string; repo: string; head: string; base: string; title: string; files: ChangedFile[] }
  /** A skill package's files as skill-lab saves them, written through runx.skill.apply on the person's approval. */
  | { type: "skill"; files: ChangedFile[] }
  /** An operation whose approval presents nothing but itself, such as one of runx's own commands from a run: its
      description, and what it's given. */
  | { type: "operation"; reason: string; payload: Record<string, unknown> }
  | { type: "purchase"; amount: string; currency: string; payee: string; memo: string; due: string; lines: [string, string][] }
  | { type: "command"; argv: string[]; cwd: string; method: string; network: string[]; writes: string[] }
  | { type: "question"; text: string; note?: boolean }
  | { type: "retry"; target: string; arg: string; attempts: number; failure: Failure }
  /** A connection a run's call needs and doesn't have, asked at the call. */
  | { type: "setup"; connector: string; operation: string; scope: string }
  /** A slot none of whose connectors can serve, each in the order runx tries them (skill-composition §7.2.5). */
  | { type: "slot"; slot: string; operation: string; choices: string[] }
  | { type: "proposal"; target: string; validated: boolean; checks: string[]; changes: { field: string; before: string; after: string }[] }
  /** A start or a removal of a loop the conversation's run proposes, which only the person's accept does. */
  | { type: "start" | "remove"; target: string }
  /** A loop a run proposes making, its wakes in runx's words as well as its file's. */
  | { type: "new_loop"; name: string; calls: string; brief: string; inputs?: JsonObject; on: FileTrigger[]; wakes_on: string[] }
  | { type: "memory"; method: string; quote: string; line: string; purpose: string; stream: string; date: string; from: string; likely?: { handle: string; line: string }[] }
  | { type: "pairing"; client: string; origin: string; passkey: string; address: string; approving: string };
export type RawRequest = {
  id: string; kind: string; loop?: string; run?: [string, number] | null; since: number; digest: string; proof?: boolean; together?: string;
  uses?: { connector: string; binding: string }; limits?: { label: string; used: number; add?: number; of: number; unit?: string }[];
  what: What; said?: string; trail?: TrailCall[]; options: { id: string; label: string; primary?: boolean }[];
  /** What the run does once what it waited on is set up: the script its calls then follow, and the conversation's reply. */
  then?: { script: string; reply: string };
  decided?: { at: number; label: string; reason?: string; entry?: Record<string, unknown> | null };
};
export type Round = { step: string; text?: string; reasoning?: string; ms?: number; wait?: boolean; sent?: Record<string, number>; usage?: { inp: number; out: number; cached: number }; calls: TrailCall[] };
export type Script = { findings: ({ rule: "repeated"; part: string; chars: number; rounds: number; of: number; share: number } | { rule: "round_for_one_read"; target: string; chars: number; round: number })[]; rounds: Round[] };
export type RawMemoryEntry = {
  key: string; v: number; level: string; kind: "said" | "observed"; purpose: string; date: string; line: string; text: string; sources: string[];
  valid_until?: string; confirmed?: string; kept?: number; state?: "edited" | "superseded"; read?: number;
  answers?: { asked: string; by: string; where: string }; history?: { v: number; date: string; text: string }[];
};
export type RawMemory = { levels: { id: string; label: string; name?: string; stream: string }[]; entries: RawMemoryEntry[]; changes: unknown[] };
export type Raw = {
  now: number; seen_through: number; down?: { from: number; failure: Failure };
  /** Runs an earlier runx started, which this one can't go on with: each loop's, its method, and when it last moved. */
  stranded?: { loop?: string; run: string; calls: string; since: number }[];
  /** Served workspaces runx couldn't read: by id when its store won't read, else where it lay, a path. */
  unread?: { name: string; why: string; at: number }[];
  skills: { name: string; ref: string; version: string; tier: string; mark?: string; template?: boolean; says: string; workspace?: string; methods: { name: string; purpose: string; inputs: string[]; pauses: boolean; spends: boolean; turns: boolean }[] }[];
  memory: RawMemory;
  settings: {
    runx: { on: boolean; version: string; port: number; at_login: boolean; since: number };
    model: { provider: string; endpoint: string; model: string; window: number; output_cap: number; price_in: number; price_out: number; ready: boolean; ms?: number; why?: string };
    answers: { policy: string };
    connections: { connector: string; binding: string; ready: boolean; why?: string; loops: string[] }[];
    clients: unknown[];
  };
  scripts: Record<string, Script>;
  loops: RawLoop[];
  requests: RawRequest[];
  over: Record<string, { late?: number; lateWhy?: string; outcome?: string; secs?: number }>;
  /** The person's answers a loop's runs took, each in runx's word for what it said (`approved`, `declined`, `answered`, `sent again`, `accepted`), n at once. */
  decisions: { loop: string; at: number; said: string; n: number }[];
  /** What the person said: to the workspace's conversation (`runx`) or about a loop of theirs. How long its run took
      and what it said back, when it has; the loop it woke, when it woke one. One with no reply is still answering. */
  /** What the person said, to runx or about a loop, and how the conversation's run took it: how long it worked, what
      it said back and the loop it woke. One with no reply is still being answered, or couldn't run while the model
      was down. */
  /** `woke` names a loop the turn woke; with `method`, it ran that method of the loop's skill instead of its own, and
      with `retried`, it retried the loop's failed batch. One `queued` was said while the turn before it was open, and
      no run has taken it yet. */
  messages: { loop: string; who: string; text: string; at: number; took?: number; reply?: string; woke?: string; method?: string; retried?: true; queued?: true; script?: string }[];
  changed: { loop: string; what: string; at: number }[];
  overdue: { loop: string; due: number; why: string; queued: number }[];
};
export declare const SITUATIONS: {
  order: string[];
  labels: Record<string, string>;
  make: Record<string, () => Raw>;
};
