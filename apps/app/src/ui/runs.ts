/* How runs, wakes and calls read: their outcome, why, and where they lead.
   Each is a reading of runx's own fields, never a guess. */
import type { Call, Ending, RunView, Step, Wake, WokenBy } from "../runx/views.js";
import { RETRIER, WOKEN } from "./labels.js";
import { instant } from "./time.js";

/** How a wake ended, as the mark's class and label. */
export function outcomeOf(ending?: Ending): string {
  if (!ending) return "running";
  if (ending.as === "answered" || ending.as === "closed") return "done";
  if (ending.as === "unavailable") return "couldnt_run";
  return "failed";
}
/** How a wake ended, in a word: a run the person stopped or declined says so, where its mark is only that it ended. */
export const endedAs = (ending?: Ending) => (ending?.as === "closed" && ending.outcome !== "completed" ? ending.outcome : outcomeOf(ending));
export const whyOf = (ending?: Ending) => (ending && ("reason" in ending ? ending.reason : "why" in ending ? ending.why : undefined));
export const wakeClass = (wake: Wake) => (wake.open === "person" ? "waiting" : wake.ended ? outcomeOf(wake.ended.ending) : "running");
/** A wake in a word, as `OUTCOME` labels it: how it stands, and for one that ended, how the person or runx ended it. */
export const wakeWord = (wake: Wake) => { const cls = wakeClass(wake); return cls === "done" ? endedAs(wake.ended?.ending) : cls; };
/** What woke a run, in words, and who retried it when a retry started it. */
export function wokenWords(w: WokenBy): string {
  const actor = w.by && RETRIER[w.by.kind];
  const origin = (w.kind === "manual" || w.kind === "person") && actor
    ? (w.name ? `${w.name} · ${actor}` : actor)
    : w.name ?? WOKEN[w.kind] ?? w.kind;
  return w.retried_by ? `${origin}, retried by ${RETRIER[w.retried_by.kind]}` : origin;
}
/** Whether a loop's state is one that wakes. */
export const live = (state?: string) => state != null && state !== "stopped" && state !== "paused" && state !== "new";

export const targetOf = (call: Call) => { const t = call.target; return t.kind === "tool" ? t.tool : t.kind === "operation" ? t.operation : t.kind === "skill" ? `${t.skill}${t.method ? `#${t.method}` : ""}` : t.kind; };
export const callBad = (call: Call) => call.outcome.status === "failed" || call.outcome.status === "refused" || (call.outcome.status === "completed" && !call.outcome.succeeded);
export const callWait = (call: Call) => call.outcome.status === "pending";
export const callMs = (call: Call) => (call.ended ? instant(call.ended) - instant(call.started) : null);

/** Whether a call is under way: begun, and neither settled nor waiting on the person. A skill call whose own run is
    still going is one. */
export const callGoing = (call: Call) => !call.ended && !callWait(call);

/** A step's calls: its rounds', or its own where it has no model. */
export const stepCalls = (step: Step): Call[] => (step.rounds?.length ? step.rounds.flatMap((round) => round.calls as Call[]) : ((step.calls ?? []) as Call[]));
/** The call a run at work is on now: of its own calls under way, the one that began last. What a call it made does
    in turn, a skill's run or a script's calls, is that call's, listed under it. With none under way the run is at its
    model: runx records a model's call when its reply is in, so a run at work between calls is waiting on that reply. */
export function callNow(view: RunView): Call | undefined {
  let now: Call | undefined;
  for (const step of view.steps) if (!step.under) for (const call of stepCalls(step)) if (callGoing(call) && (!now || instant(call.started) >= instant(now.started))) now = call;
  return now;
}
/** The steps of the runs a call or a step started, by the address of what started them, as each names it (`under`). */
export function underOf(view: RunView): (address: string) => readonly Step[] {
  const by = new Map<string, Step[]>();
  for (const step of view.steps) if (step.under) by.set(step.under, [...(by.get(step.under) ?? []), step]);
  return (address) => by.get(address) ?? [];
}
/** The address of the step a call's or a request's address is at: it less the call's place in its step. */
export const stepAddressOf = (address: string) => address.replace(/\/\d+$/, "");

/** A skill's name from `<skill>#<method>`, where the skill may be a path to it: its last segment. */
export const skillOf = (calls?: string) => (calls ?? "").split("#")[0].split("/").filter((part) => part && part !== "." && part !== "..").at(-1)?.split("@")[0] ?? "";

const part = encodeURIComponent;
export const loopHref = (workspace: string, name: string) => `#loop/${part(workspace)}/${part(name)}`;
export const loopSetupHref = (workspace: string, name: string) => `#setup/${part(workspace)}/${part(name)}`;
export const runHref = (workspace: string, run: string) => `#run/${part(workspace)}/${part(run)}`;
export const skillHref = (pkg: string) => `#skill/${part(pkg)}`;

/** Where an address of runx's leads in the app, as a result or a call's output writes one: a run by its id, and a
    loop where `loopAt` says where that loop opens. Each leads to the workspace its address names, and one that names
    none to `workspace`. An address that doesn't read, or names nothing the app opens, leads nowhere: it stays text. */
export function addressHref(text: string, workspace: string, loopAt: (workspace: string, name: string) => string | undefined): string | undefined {
  const read = (raw: string) => { try { return decodeURIComponent(raw); } catch { return null; } };
  const at = /^runx:\/\/(loops|runs)\/([^/?#]+)(?:\/([^/?#]+))?$/.exec(text);
  if (at) {
    const first = read(at[2]), second = at[3] === undefined ? undefined : read(at[3]);
    if (first === null || second === null) return undefined;
    if (at[1] === "loops") return second === undefined ? loopAt(workspace, first) : loopAt(first, second);
    return second === undefined ? undefined : runHref(first, second);
  }
  // A receipt's reference to a run, whole: its id, in the letters runx gives one (`validate_run_id`), then at most
  // what it points at within it, a stream under it, a step, an event (`runx:run:<run>/<step>@<n>`). And a run's bare id.
  const run = /^runx:run:([A-Za-z0-9_.:-]+)(?:[/#@]\S*)?$/.exec(text)?.[1] ?? /^(run_[A-Za-z0-9_.:-]+)$/.exec(text)?.[1];
  return run ? runHref(workspace, run) : undefined;
}

/** The loop a proposal acts on: the one that made it, or the loop it names, as the workspace's conversation proposes
    a change, a start or a removal of any loop. */
export const proposedFor = (loop: string, pr: { readonly kind: string; readonly loop?: string }) => pr.loop ?? loop;
/** What a proposal is, as its title: the loop it would make, or the loop it changes, starts, removes or stops. */
export const proposalTitle = (loop: string, pr: { readonly kind: string; readonly name?: string; readonly loop?: string }) =>
  pr.kind === "new_loop" ? `New loop ${pr.name ?? ""}` : pr.kind === "done" ? `Stop ${loop}: its job is done`
    : pr.kind === "start" ? `Start ${proposedFor(loop, pr)}` : pr.kind === "remove" ? `Remove ${proposedFor(loop, pr)}` : `Change ${proposedFor(loop, pr)}`;
