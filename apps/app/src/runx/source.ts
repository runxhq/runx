/* Where the app's data comes from: a person's runx, read through its views and
   steered through its commands (control.md §6 and §7). Two sources fill it:
   runx itself over MCP (mcp.ts), and fixtures shaped exactly like its views
   (fixtures/world.ts). The screens can't tell them apart. */
import type { SetupRequirementContract, ConnectorBindingContract, WrittenLoopFileContract } from "@runxhq/contracts";

/** The commands a person's client may run (control.md §7), by MCP tool name. */
export type Tool =
  | "answer"
  | "loop_new"
  | "loop_edit"
  | "loop_remove"
  | "loop_start"
  | "loop_stop"
  | "loop_run_now"
  | "loop_run"
  | "loop_message"
  | "loop_retry"
  | "loop_skip"
  | "proposal_accept"
  | "proposal_decline"
  | "seen"
  | "skill_run"
  | "setup_inspect"
  | "setup_apply"
  | "setup_retry"
  | "skill_install"
  | "skill_remove"
  | "run_close"
  | "browser_input";

/** A press, move, release, wheel, text or key on a run's tab, at fractions of its image (control.md §12). */
export type BrowserEvent =
  | { readonly type: "down" | "move" | "up"; readonly x: number; readonly y: number }
  | { readonly type: "wheel"; readonly x: number; readonly y: number; readonly dx: number; readonly dy: number }
  | { readonly type: "text"; readonly text: string }
  | { readonly type: "key"; readonly key: BrowserKey };
/** A key that isn't text. */
export type BrowserKey = "Enter" | "Backspace" | "Tab" | "Escape" | "Delete" | "ArrowLeft" | "ArrowUp" | "ArrowRight" | "ArrowDown";

/** A loop, by the workspace that keeps it and its name. */
export type LoopRef = { readonly workspace: string; readonly loop: string };

/** A person's answer to one request, as `runx.resume.v1` binds it: an
    approval, a question's `value`, a retry's `value: {retry: true}`, or a
    purchase's `choice`, with any fields revised before approving. */
export type Approval = {
  readonly request_digest: string;
  readonly approved?: boolean;
  readonly reason?: string;
  readonly choice?: string;
  readonly revise?: Readonly<Record<string, unknown>>;
  readonly value?: unknown;
};
/** `runx.resume.v1`: the person's answers by each request's address, or the
    run's close, alone. */
export type Resume =
  | { readonly approvals: Readonly<Record<string, Approval>> }
  | { readonly close: { readonly outcome: "declined" | "superseded" } };

/** What wakes a loop, as its file writes it: `{every: "1d"}`, `{at: "08:00", days?: ["mon"], tz}`,
    `{cron, tz}`, `{feed: "<connector>/<feed>"}` or `{webhook: <name>, delivery?}`, as runx's contract types it. */
export type FileTrigger = NonNullable<WrittenLoopFileContract["on"]>[number];

/** What each command takes (its tool's schema, served by tools/list). */
export type Args = {
  answer: { readonly workspace: string; readonly run: string; readonly answers: Resume };
  /** Makes a loop, its file written and not started: a start follows. `from` starts it as a skill's own loop, its goal,
      end and commands as the package writes them; else it calls `calls`, with its brief and what wakes it. */
  loop_new: LoopRef & { readonly from?: string; readonly calls?: string; readonly brief?: string; readonly inputs?: Readonly<Record<string, unknown>>; readonly on?: readonly FileTrigger[] };
  /** Replaces each field given in the loop's file as it was read, at `revision`; the rest stands. */
  loop_edit: LoopRef & { readonly revision: string; readonly brief?: string; readonly inputs?: Readonly<Record<string, unknown>>; readonly on?: readonly FileTrigger[]; readonly authority?: string; readonly per_day_usd?: number };
  /** Stops a loop and deletes its file; its record stays. */
  loop_remove: LoopRef & { readonly expected_revision?: string; readonly draft_only?: boolean };
  loop_start: LoopRef & { readonly expected_revision?: string };
  loop_stop: LoopRef & { readonly why?: string };
  loop_run_now: LoopRef;
  /** Starts or opens one named action under the loop's authority. */
  loop_run: LoopRef & { readonly method: string; readonly inputs: Readonly<Record<string, unknown>> };
  loop_message: LoopRef & { readonly text: string; readonly run?: string };
  loop_retry: LoopRef;
  loop_skip: LoopRef;
  proposal_accept: LoopRef & { readonly proposal: string; readonly authority?: string };
  proposal_decline: LoopRef & { readonly proposal: string; readonly why?: string; readonly changes?: string };
  seen: { readonly through: string; readonly workspace?: string };
  /** Ends an open run where it stands, as the person: what it already changed stays changed, and its loop wakes again. */
  run_close: { readonly workspace: string; readonly run: string };
  /** This linked client's browser, as its push subscription names it; a second replaces the first. */
  /** Installs a registry skill, `<publisher>/<name>`, into a workspace, as runx's own install verifies it. */
  skill_run: { readonly workspace: string; readonly skill: string; readonly method: string; readonly package_digest: string; readonly submission: string; readonly brief?: string; readonly inputs: Readonly<Record<string, unknown>> };
  setup_inspect: LoopRef;
  setup_retry: SetupWaitRef & { readonly workspace: string };
  setup_apply: {
    readonly subject: SetupSubject;
    readonly workspace: string;
    readonly binding: ConnectorBindingContract;
    readonly uses: readonly string[];
    readonly skill_scope?: string;
    readonly scopes: readonly string[];
    readonly target?: string;
    readonly parameters?: Readonly<Record<string, unknown>>;
    readonly action: SetupAction;
    /** What the waiting run's loop may spend a day, in USD, written as a priced connector of a slot is connected. */
    readonly per_day_usd?: number;
  };
  skill_install: { readonly workspace: string; readonly skill: string; readonly version?: string };
  skill_remove: { readonly workspace: string; readonly skill: string };
  /** The person's input on a run's tab (control.md §12), at a point given as fractions of its view's image. */
  browser_input: { readonly workspace: string; readonly run: string; readonly event: BrowserEvent };
  /** Starts a Connect grant for a connector: runx answers with the page where the person finishes it, on runx's origin. */
};

export type LoopSetupRef = { readonly loop: string; readonly revision: string };
export type SetupWaitRef = { readonly run: string; readonly request_digest: string };

export type SetupSubject = ({ readonly kind: "run" } & SetupWaitRef) | ({ readonly kind: "loop" } & LoopSetupRef);

export type SetupAction =
  | { readonly kind: "connect" }
  | { readonly kind: "begin_connect"; readonly secret?: string }
  | { readonly kind: "finish_connect"; readonly session_id: string }
  | { readonly kind: "confirm_local_session" }
  | { readonly kind: "select_instance"; readonly instance_id: string }
  | { readonly kind: "select_hosted_grant"; readonly grant_id: string }
  | { readonly kind: "open_secure_entry"; readonly credential: string; readonly secret: string }
  | { readonly kind: "bind_secret"; readonly credential: string; readonly secret: string;
      readonly checks?: readonly { readonly scopes: readonly string[]; readonly target: string | null }[] };

export type ConnectionResult =
  | { readonly status: "entry_opened" }
  | { readonly status: "selected"; readonly instance: string }
  | { readonly status: "ended"; readonly reason: "expired" | "failed" }
  | { readonly status: "pending"; readonly session_id: string; readonly authorization_url?: string | null;
      readonly poll_after_ms?: number | null; readonly expires_at?: string | null };

/** A command's answer: what runx did in its words, and the position after it,
    so the next read shows it. `not_on` is runx's line that it isn't on for the workspace, where what was asked waits
    on that. */
export type Executed = { readonly said: string; readonly at: Readonly<Record<string, number>>; readonly run?: string; readonly not_on?: string; readonly setup?: readonly SetupRequirementContract[]; readonly setup_revision?: string; readonly connection?: ConnectionResult };
/** What a command's answer says to the person: what runx did, then that it isn't on for the workspace when it isn't. */
export const answered = (done: Pick<Executed, "said" | "not_on">): string[] => [done.said, ...(done.not_on ? [done.not_on] : [])];

/** How the way to runx stands: answering, or why not, since when.
    `offline`: runx isn't connected to its relay. `silent`: runx didn't answer in time.
    `unlinked`: runx no longer knows this client. `signed_out`: the home requires a fresh sign-in. `unverified`: the home cannot check access. `unreachable`: the relay can't be reached. */
export type LinkState =
  | { readonly ok: true }
  | { readonly ok: false; readonly why: "offline" | "silent" | "unlinked" | "signed_out" | "unverified" | "unreachable"; readonly said: string; readonly since: number };

/** A command as runx serves it: its name and the schema of what it takes. */
export type ToolSpec = { readonly name: string; readonly description?: string; readonly inputSchema: import("../forms/schema.js").Schema };

export interface Source {
  /** What it is, for the one line that says so. */
  readonly kind: "runx" | "fixtures";
  /** Every document runx serves at `uri`: one for most views, one per workspace for `runx://loops`. */
  read<T>(uri: string): Promise<readonly T[]>;
  call<K extends Tool>(tool: K, args: Args[K]): Promise<Executed>;
  /** Every command runx serves, with the schema of its arguments. */
  tools(): Promise<readonly ToolSpec[]>;
  /** Calls back when the view at `uri` may have moved; returns the stop. */
  watch(uri: string, moved: () => void): () => void;
  /** Calls back whenever the way to runx changes; returns the stop. A source that can't fail has none. */
  link?(changed: (state: LinkState) => void): () => void;
}

/** A command runx refused, in its words, and the field of its arguments it names, by JSON pointer, when it names one. */
export class Refused extends Error {
  constructor(message: string, readonly field?: string) { super(message); }
}
