/* The app's only words of its own: fixed labels, each for one of runx's enums.
   Everything else on a screen is runx's. */

import type { Actor, LoopProposal, LoopSummary, Unready } from "../runx/views.js";

/** The workspace's conversation, by the name the person talks to runx through, wherever its loop would be named. */
export const TALK = "Talk to runx";
/** A connector by the name the person reads it by: `exa` is Exa, `google-calendar` is Google Calendar. */
export const connectorWords = (id: string) => id.replace(/[\/_.-]+/g, " ").replace(/\b\p{L}/gu, (letter) => letter.toUpperCase());
/** Each connector's own title, as runx serves its connectors, kept as the app reads them: a request names a connector by
    it wherever no screen's hook can read it. One runx hasn't served yet is named by its id in words. */
const TITLES = new Map<string, string>();
export function knowConnectorTitles(connectors: readonly { readonly name: string; readonly title: string }[]) {
  TITLES.clear();
  for (const connector of connectors) TITLES.set(connector.name, connector.title);
}
export const connectorTitle = (id: string) => TITLES.get(id) ?? connectorWords(id);
/** A value in words, never JSON: a text as it is, yes or no, a number, a list's items, and an object's fields each as
    its name and its value. */
export function valueWords(value: unknown): string {
  if (value === null || value === undefined) return "none";
  if (typeof value === "string") return value;
  if (typeof value === "boolean") return value ? "yes" : "no";
  if (typeof value === "number") return value.toLocaleString();
  if (Array.isArray(value)) return value.length ? value.map(valueWords).join(", ") : "none";
  return Object.entries(value as Record<string, unknown>).map(([name, held]) => `${name.replace(/_/g, " ")} ${valueWords(held)}`).join(" · ");
}
/** What a connector operation reaches, as a person would say it: `balance_transactions.list` is "Balance transactions"
    and `support.summary` "Support summary". A verb that only reads is dropped; one that changes something is kept. */
export function operationWords(operation: string): string {
  const parts = operation.split(".");
  const reads = new Set(["read", "list", "page", "get", "show", "inspect", "search"]);
  const kept = parts.length > 1 && reads.has(parts[parts.length - 1]) ? parts.slice(0, -1) : parts;
  const words = kept.join(" ").replace(/[_-]+/g, " ").trim();
  return words.charAt(0).toUpperCase() + words.slice(1);
}
const LOCAL_SECRET = "runx:principal:local-secret:", LOCAL_VARIABLE = "runx:principal:local-environment:";
/** What a connection acts as, in words: the account it signed in as, or the name of the key or variable it reads on the
    runx host, never runx's principal URI. */
export function accountWords({ principal, account }: { readonly principal: string; readonly account?: string | null }): { readonly name: string; readonly kind: string } {
  const named = (prefix: string) => principal.slice(prefix.length).split(":").slice(1).join(":");
  if (account) return { name: account, kind: "Signed-in account" };
  if (principal.startsWith(LOCAL_SECRET)) return { name: named(LOCAL_SECRET) || principal, kind: "Key stored on the runx host" };
  if (principal.startsWith(LOCAL_VARIABLE)) return { name: named(LOCAL_VARIABLE) || principal, kind: "Variable set on the runx host" };
  return { name: principal, kind: "Connection" };
}
export const KIND: Record<string, string> = { turn: "Model turn", approval: "Approval", input: "Question", retry: "Retry", purchase: "Purchase", setup: "Setup", proposal: "Proposal" };
/** What each way on from a paused loop does, said where its button is pointed at: runx calls the second a skip. */
export const PAUSED = { retry: "Try what failed again", skip: "Leave what failed, and run again from its next wake" } as const;
/** The decision a request asks of the person, in a word: what their yes does to what it shows. */
export const ASKS: Record<string, string> = { turn: "Review", message: "Send", command: "Run", purchase: "Pay", change: "Approve", document: "Approve", table: "Approve", question: "Answer", retry: "Retry", proposal: "Accept" };
export const MANY: Record<string, string> = { turn: "model turns", message: "messages", change: "changes", command: "commands", purchase: "purchases", document: "documents", table: "tables", question: "questions", retry: "retries", proposal: "proposals" };
export const OUTCOME: Record<string, string> = { done: "Done", failed: "Failed", couldnt_run: "Couldn't run", running: "Running", stopped: "Stopped", paused: "Paused", waiting: "Waiting on you", stranded: "Waiting on an older runx", declined: "Declined", superseded: "Superseded", blocked: "Blocked", killed: "Killed", timed_out: "Timed out", deferred: "Deferred" };
/** What the person said to a request, by runx's word for it. */
export const SAID: Record<string, string> = { approved: "Approved", declined: "Declined", "changes asked": "Asked for changes", answered: "Answered", "sent again": "Sent again", "not sent again": "Not sent again" };
export const SERVING: Record<string, string> = { answers: "answers", busy: "busy", starting: "starting", fails: "fails", waiting: "waiting" };
/** How a loop stands now, as a sentence says it after the loop's name: one phrase for each of runx's states. */
export const STATE_NOW: Record<LoopSummary["state"], string> = { running: "started", new: "is new", not_ready: "isn't ready", stopped: "is stopped", paused: "is paused", failing: "is failing", couldnt_run: "couldn't run" };
export const STATE: Record<string, string> = { new: "New", not_ready: "Not ready", running: "On", stopped: "Stopped", paused: "Paused", failing: "Failing", couldnt_run: "Couldn't run" };
export const WOKEN: Record<string, string> = { clock: "its clock", proposed: "a wake it proposed", feed: "its feed", gap: "a gap in its feed", webhook: "its webhook", message: "your message", manual: "you", person: "you" };
/** Who woke a run, in a loop's history's narrow column. */
export const WHO: Record<string, string> = { clock: "clock", proposed: "planned", feed: "feed", gap: "gap", webhook: "webhook", message: "message", manual: "you ran", person: "you ran" };
/** Why a message no run has taken yet waits, by what the conversation's live run waits on: the next run takes it when
    that one ends. */
export const BEHIND: Record<NonNullable<LoopSummary["live"]>["waits_on"], string> = {
  nothing: "until the current reply finishes.",
  turn: "until the current reply finishes.",
  person: "while the previous request waits for your response.",
  time: "until the previous request resumes.",
  reconciliation: "while runx checks the previous action.",
  orphaned: "while runx resumes the interrupted request.",
  older_runx: "until you close the earlier run.",
};
/** Why what's said to runx waits, while its conversation still needs something set up: asked under it, in Talk. */
export const SETUP_FIRST = "Talk to runx needs setting up first";
/** What a run that's open and not being worked waits for, as its own line says it: a run that waits on the person says
    so as every screen does, and one at work says what it's doing. */
export const WAITS: Record<Exclude<NonNullable<LoopSummary["live"]>["waits_on"], "nothing" | "person">, string> = {
  time: "Waiting for a time", reconciliation: "Finding out how an action ended", turn: "Waiting for the model",
  orphaned: "Stopped mid-run: runx is taking it up again", older_runx: OUTCOME.stranded,
};
/** Who gave a retry, by runx's kind of giver: the person, or a run of runx's on their word. Its narrow column says only
    that the run was retried. */
export const RETRIER: Record<Actor["kind"], string> = { person: "you", run: "runx", agent: "an agent", runx: "runx" };
export const UNREADY: Record<Unready["what"], string> = { model: "Model", connection: "Connection", store: "Workspace", workspace: "Workspace" };
export const PART: Record<string, string> = { policy: "runx's own words", instructions: "The step's instructions", manuals: "Manuals", context: "Run context", calls: "Earlier calls", tools: "Tools", transcript: "Transcript" };
export const PART_CLASS: Record<string, string> = { policy: "policy", instructions: "step", manuals: "manuals", context: "context", calls: "work", tools: "tools", transcript: "transcript" };
/** The kinds of a run's proposal that wait on the person: a wake, a notice and a reply never do. */
export type Proposes = Exclude<LoopProposal["proposal"]["kind"], "wake" | "notice" | "reply">;
/** What the person's answer to each kind of proposal reads: its accept and decline, and the word each is kept as, the
    one set its panel, its history and the thread say. */
export const PROPOSED: Record<Proposes, { readonly accept: string; readonly accepted: string; readonly decline: string; readonly declined: string }> = {
  change: { accept: "Accept the change", accepted: "Accepted", decline: "Decline", declined: "Declined" },
  start: { accept: "Start it", accepted: "Started", decline: "Decline", declined: "Declined" },
  remove: { accept: "Remove it", accepted: "Removed", decline: "Decline", declined: "Declined" },
  new_loop: { accept: "Make the loop", accepted: "Made the loop", decline: "Decline", declined: "Declined" },
  done: { accept: "Stop the loop", accepted: "Stopped", decline: "Keep it going", declined: "Kept going" },
};
/** The words for the answers to a proposal of `kind`: only a kind that waits on the person reaches an answer. */
export const proposedWords = (kind: LoopProposal["proposal"]["kind"]) => PROPOSED[kind as Proposes];
export const APPROVE: Record<string, string> = { message: "Approve and send", change: "Approve", command: "Approve and run", document: "Approve", table: "Approve" };
/** Why runx can't be reached, as the link says it: in full, and in a word for the sidebar. */
export const DOWN: Record<string, string> = { offline: "runx isn't connected", silent: "runx didn't answer", unreachable: "runx can't be reached", unlinked: "runx no longer knows this browser", signed_out: "Sign in to runx again", unverified: "runx couldn’t check access" };
export const DOWN_SHORT: Record<string, string> = { offline: "offline", silent: "no answer", unreachable: "unreachable", unlinked: "unlinked", signed_out: "signed out", unverified: "access unknown" };
export const TIER: Record<string, string> = { first_party: "First party", verified: "Verified", community: "Community" };
export const MATURITY: Record<string, string> = { stable: "Stable", beta: "Beta", alpha: "Alpha", experimental: "Experimental", deprecated: "Deprecated" };
export const PURPOSE: Record<string, string> = { mandate: "Mandate", procedure: "Procedure", confirmed_memory: "Confirmed", observation: "Observation" };
export const LEVEL: Record<string, string> = { personal: "Personal", workspace: "Workspace", project: "Project", brand: "Brand" };
export const TRUST: Record<string, string> = { said: "Said and confirmed", observed: "Observed, evidence only" };
