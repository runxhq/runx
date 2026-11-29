/* How a request reads: what it asks of the person, in words drawn from its
   own content, and the answers it takes, each bound as runx.resume.v1 binds
   it. And Today's list, in the order a person works it. */
import type { Schema } from "../../forms/schema.js";
import type { Approval } from "../../runx/source.js";
import type {
  Call, Changed, Content, Decided, FailingLoop, NextWake, Overdue, Request, RunAfter, ScheduleLane, TodayView, Unready, Wake, WaitingProposal, WaitingRequest, WaitingRun,
} from "../../runx/views.js";
import type { Count } from "../../store/ui.js";
import { APPROVE, ASKS, connectorWords, KIND, OUTCOME, proposedWords, SAID } from "../../ui/labels.js";
import { proposalTitle, targetOf, wakeClass } from "../../ui/runs.js";
import { dayAfter, dayStart, instant } from "../../ui/time.js";
import { qid } from "../../ui/marks.js";

/** One row of Today's list. */
export type Item =
  | { readonly id: string; readonly type: "group"; readonly run: WaitingRun }
  | { readonly id: string; readonly type: "request"; readonly run: WaitingRun; readonly q: WaitingRequest; readonly group?: boolean }
  | { readonly id: string; readonly type: "proposal"; readonly p: WaitingProposal }
  | { readonly id: string; readonly type: "unready"; readonly u: Unready }
  | { readonly id: string; readonly type: "failing"; readonly f: FailingLoop }
  | { readonly id: string; readonly type: "overdue"; readonly o: Overdue }
  /** Something the person decided. `from` is the id it had in the list while it waited on them. */
  | { readonly id: string; readonly type: "decided"; readonly d: Decided; readonly from: string }
  | { readonly id: string; readonly type: "changed"; readonly c: Changed }
  | { readonly id: string; readonly type: "next"; readonly e: NextWake }
  | { readonly id: string; readonly type: "run"; readonly lane: ScheduleLane; readonly wake: Wake };

/** The notices an item of Today stands for, as runx ids them: what waits on the person, and loops failing. */
export function noticesOf(item: Item): string[] {
  switch (item.type) {
    case "group": return item.run.requests.map((q) => q.notice);
    case "request": return [item.q.notice];
    case "proposal": return [item.p.notice];
    case "failing": return [item.f.notice];
    default: return [];
  }
}

/** Whether an item waits on the person's answer. */
export const waits = (item: Item) => item.type === "group" || item.type === "request" || item.type === "proposal";
/** What asks something of the person: what waits on them, and what's wrong that only they can put right, which is
    something runx can't run without or a loop it paused until they say. What runs told them and what's next ask
    nothing, so Today never picks one for them. */
export const asks = (item: Item) => waits(item) || item.type === "unready" || (item.type === "failing" && !!item.f.paused);
/** How much asks something of the person: what Today's heading counts, and the side beside Today. */
export const asked = (today: TodayView) => today.tally.waiting + today.unready.length + today.failing.filter((f) => f.paused).length;

/** What Today's list can hold as a row: anything but a wake to come, which is picked from its mark on the chart. */
export type Listed = Exclude<Item, { readonly type: "next" }>;

/** Today's list: what waits on the person, oldest first, each run's requests under it; then what's wrong and what
    runs told them. What they decided is not in it: that's their history, beside it (`decidedItems`). Runs an earlier
    runx left are not in it either: they are leftovers, drawn quietly at its foot (Today's Strays). What wakes next is
    not in it: each loop says its next wake beside its name, and the chart draws it. */
export function todayItems(t: TodayView): Listed[] {
  const items: Listed[] = [];
  const waiting = [...t.waiting.map((run) => ({ at: instant(run.requests[0].since), run })), ...t.proposals.map((p) => ({ at: instant(p.proposal.at), p }))].sort((a, b) => a.at - b.at);
  for (const entry of waiting) {
    if ("p" in entry) { items.push({ id: `p:${entry.p.proposal.id}`, type: "proposal", p: entry.p }); continue; }
    const run = entry.run;
    if (run.requests.length > 1) { items.push({ id: `g:${run.run}`, type: "group", run }); for (const q of run.requests) items.push({ id: qid(run, q), type: "request", run, q, group: true }); }
    else items.push({ id: qid(run, run.requests[0]), type: "request", run, q: run.requests[0] });
  }
  for (const u of t.unready) items.push({ id: `u:${u.name}`, type: "unready", u });
  for (const f of t.failing) items.push({ id: `f:${f.workspace}/${f.loop}`, type: "failing", f });
  for (const o of t.overdue) items.push({ id: `o:${o.workspace}/${o.loop}`, type: "overdue", o });
  t.changed.forEach((c, i) => items.push({ id: `c:${i}`, type: "changed", c }));
  return items;
}

/** What one of the day's counts counts, as rows of Today's list: what waits on the person, what's not ready, failing
    or overdue, as the list has them; and for the runs working now or the runs that ended in the day, each run as a
    line, the newest first. */
export function counted(count: Count, items: readonly Listed[], lanes: readonly ScheduleLane[], now: number): Listed[] {
  if (count === "waiting") return items.filter(waits);
  if (count !== "running" && count !== "ran") return items.filter((item) => item.type === count);
  const d0 = dayStart(now), d1 = dayAfter(d0, 1), at = (wake: Wake) => instant(count === "ran" && wake.ended ? wake.ended.at : wake.started);
  const counts = (wake: Wake) => (count === "running" ? wakeClass(wake) === "running" : !!wake.ended && at(wake) >= d0 && at(wake) < d1);
  return lanes.flatMap((lane) => lane.wakes.filter(counts).map((wake) => ({ lane, wake }))).sort((a, b) => at(b.wake) - at(a.wake)).map(({ lane, wake }) => ({ id: `r:${wake.run}`, type: "run", lane, wake }));
}
/** The loops a row of Today is of, each as the chart keys its lanes: `workspace/name`. */
export function loopsOf(item: Item): string[] {
  switch (item.type) {
    case "group": case "request": return item.run.loop ? [`${item.run.workspace}/${item.run.loop}`] : [];
    case "proposal": return [`${item.p.workspace}/${item.p.loop}`];
    case "unready": return [...item.u.loops];
    case "failing": return [`${item.f.workspace}/${item.f.loop}`];
    case "overdue": return [`${item.o.workspace}/${item.o.loop}`];
    case "run": return [`${item.lane.workspace}/${item.lane.name}`];
    default: return [];
  }
}

/** A decision as a row of the person's history. */
export type DecidedItem = Extract<Item, { type: "decided" }>;
/** The person's history: what they decided, newest first, each a row. */
export const decidedItems = (decided: readonly Decided[]): DecidedItem[] => decided.map((d) => { const from = decidedFrom(d); return { id: `d:${from}@${d.at}`, type: "decided", d, from }; });

/** The id a decision had in Today's list while it waited on the person: its request's, its proposal's, or, for a run
    they stopped, the run's. */
export const decidedFrom = (d: Decided) => (d.what.kind === "answer" ? `q:${d.what.run}/${d.what.waited.address}` : d.what.kind === "close" ? `x:${d.what.run}` : `p:${d.what.proposal.id}`);
/** The decision a pick became once it was answered: the request, the proposal, the first of a run's requests, or the
    run stopped under it. */
export function decidedOf(decided: readonly DecidedItem[], sel: string | null): DecidedItem | undefined {
  if (!sel) return undefined;
  const run = runOf(sel);
  // The request's own decision; else the newest of its run, which is where an answer kept at another address is.
  return decided.find((item) => item.from === sel) ?? (run ? decided.find((item) => item.from.startsWith(`q:${run}/`) || item.from === `x:${run}`) : undefined);
}
/** The run a pick of something waiting is of: a run's requests together (`g:`), or one of them (`q:`). */
export const runOf = (sel: string) => (sel.startsWith("g:") ? sel.slice(2) : sel.startsWith("q:") ? sel.slice(2).split("/")[0] : null);

/** A question's answers as the person gave them, in the order asked: each choice or their own words. */
export function answersGiven(r: Request, value: unknown): string[] {
  if (r.kind !== "input" || !value || typeof value !== "object") return [];
  const given = value as Record<string, { option?: string; text?: string } | undefined>;
  return r.questions.flatMap((q) => { const a = given[q.id]; return a ? [a.option, a.text].filter((part): part is string => !!part) : []; });
}
/** How a run stands since the person answered it, in a few words. */
export function afterWords(after: RunAfter): string {
  if (after.as === "running") return "running";
  if (after.as === "waiting") return "asks again";
  return after.outcome === "completed" ? "done" : (OUTCOME[after.outcome] ?? after.outcome).toLowerCase();
}
/** Whether a run ended short of completing after the person said yes to it. */
export const wentWrong = (d: Decided) => d.what.kind === "answer" && d.what.after.as === "ended" && d.what.after.outcome !== "completed" && d.what.said !== "declined";
/** Whether the person said no: declined, not sent again, or stopped the run. */
export const saidNo = (d: Decided) => (d.what.kind === "answer" ? d.what.said === "declined" || d.what.said === "not sent again" : d.what.kind === "close" || (!d.what.accepted && !d.what.changes));
/** Whether the person asked for what was decided to be made again, changed: neither a yes nor a no. */
export const askedChanges = (d: Decided) => (d.what.kind === "answer" ? d.what.said === "changes asked" : d.what.kind === "proposal" && !!d.what.changes);
/** A decision as its row reads: what it was, then what the person said and what came of it. */
export function decidedText(d: Decided): readonly [string, string] {
  if (d.what.kind === "close") return [`${d.what.skill}#${d.what.method}`, "Stopped the run"];
  if (d.what.kind === "proposal") {
    const pr = d.what.proposal.proposal;
    const said = proposedWords(pr.kind);
    return [proposalTitle(d.loop ?? "", pr), d.what.accepted ? said.accepted : d.what.changes ? SAID["changes asked"] : said.declined];
  }
  const r = d.what.waited.request, given = answersGiven(r, d.what.value).join(", ");
  const said = [SAID[d.what.said] ?? d.what.said, given].filter(Boolean).join(": ");
  // A run the person declined stopped there: the word says it already.
  return [titleOf(r), d.what.said === "declined" && d.what.after.as === "ended" ? said : `${said} · ${afterWords(d.what.after)}`];
}

/** Where a workspace runx couldn't read lay, when runx names it by that (moved or removed): a path, where an id has
    no separator. Null when runx names it by its id, or for a model or connection. */
export const laidAt = (u: Unready): string | null => (u.what === "workspace" ? u.name : null);
/** What Not ready names, as its row's title: a workspace by its folder, else its id; a model or connection by name. */
export function unreadyTitle(u: Unready): string {
  const path = laidAt(u);
  return path ? path.replace(/[\\/]+$/, "").split(/[\\/]/).at(-1) || path : u.name;
}

/** What a request asks of the person, as its exhibit draws it. */
export function exhibitOf(r: Request): string {
  if (r.kind === "approval") { const kind = r.gate.presented?.content.kind; return kind === "payment" ? "purchase" : kind ?? "document"; }
  return r.kind === "input" ? "question" : r.kind;
}
export const nameOf = (address: string) => address.replace(/\s*<.*>/, "");
export const money = (minor: number, currency: string) => `${currency} ${(minor / 100).toLocaleString(undefined, { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`;
export const content = (r: Request): Content | undefined => (r.kind === "approval" ? r.gate.presented?.content : undefined);
/** What executes that the content doesn't draw, by JSON pointer. */
export const unmapped = (r: Request): Record<string, unknown> => (r.kind === "approval" ? (r.gate.presented?.unmapped as Record<string, unknown>) ?? {} : {});

export function titleOf(r: Request, trail?: readonly Call[]): string {
  const c = content(r), u = unmapped(r);
  if (c) switch (c.kind) {
    case "message": return nameOf(c.to?.[0] ?? "");
    case "change": return String(u["/title"] ?? c.files?.[0]?.path ?? "");
    case "payment": return money(c.amount_minor ?? 0, c.currency ?? "");
    case "command": return (c.argv ?? []).join(" ");
    case "document": return c.title ?? "";
    case "table": return `${c.rows?.length ?? 0}`;
  }
  if (r.kind === "approval") return r.gate.reason;
  // A slot none of whose connectors can serve asks for any one of them (§7.2.5).
  if (r.kind === "setup") { const slot = r.requirements.find((req) => req.kind === "slot"); if (slot?.kind === "slot") return `Connect one for ${slot.slot}`; }
  if (r.kind === "setup") { const named = [...new Set(r.requirements.flatMap((req) => (req.kind === "connector" ? [req.readiness.setup?.binding.connector ?? req.readiness.connector] : [])).filter(Boolean))]; return named.length ? `Connect ${named.map((id) => connectorWords(String(id))).join(" and ")}` : "Connect the accounts this run needs"; }
  if (r.kind === "input") return r.questions[0]?.prompt ?? "";
  if (r.kind === "retry") { const failed = trail?.at(-1); return failed ? [targetOf(failed), failed.subject].filter(Boolean).join(" · ") : r.reason; }
  if (r.kind === "purchase") return money(r.purchase.amount_minor, r.purchase.currency);
  return r.id;
}
export function subOf(r: Request): string | null {
  const c = content(r), u = unmapped(r);
  if (c) switch (c.kind) {
    case "message": return c.subject ?? null;
    case "change": return [u["/repository"], `${c.files?.length ?? 0}`].filter(Boolean).join(" · ");
    case "payment": return c.payee ?? null;
    case "command": return c.cwd ?? null;
    default: return null;
  }
  if (r.kind === "purchase") return r.purchase.skill;
  if (r.kind === "retry") return r.reason;
  return null;
}
/** What a request is to the person: a payment's approval is a purchase. */
export const kindOf = (r: Request) => (exhibitOf(r) === "purchase" ? KIND.purchase : KIND[r.kind]);
/** A request's row: what it's about, and under it the decision it asks, in a word, before its detail. */
export const rowText = (r: Request, inGroup: boolean, trail?: readonly Call[]) => [titleOf(r, trail), inGroup ? subOf(r) : [ASKS[exhibitOf(r)] ?? kindOf(r), subOf(r)].filter(Boolean).join(" · ")] as const;

/** A proposal's changes, by field. */
export function changedFields(p: WaitingProposal): string[] {
  const pr = p.proposal.proposal;
  if (pr.kind === "change") {
    const fields = (["on", "authority", "per_day_usd", "goal", "ends"] as const).filter((field) => pr[field] != null);
    return [...(pr.brief != null ? ["brief"] : []), ...Object.keys(pr.inputs ?? {}).map((key) => `inputs.${key}`), ...fields];
  }
  if (pr.kind === "new_loop") return [pr.name];
  // A run's done asks whether its loop's job is over, and its start or removal acts on a loop whole: what each says
  // is why.
  if (pr.kind === "done" || pr.kind === "start" || pr.kind === "remove") return [pr.why];
  return [pr.kind];
}

type Input = Extract<Request, { kind: "input" }>;
/** The most choices drawn as buttons along the panel's foot: more are chosen on the question's paper. */
const FOOT_CHOICES = 4;
/** Whether a request is one question answered by a choice alone, of few enough to press at the panel's foot. */
export const byChoice = (r: Input) => r.questions.length === 1 && !!r.questions[0].options?.length && r.questions[0].options.length <= FOOT_CHOICES && !r.questions[0].free_text;
/** A request's questions as a form's schema, whose value is runx's answer to them: `{<id>: {option?, text?}}`, a choice
    from its options, words of the person's own where the question takes them, and every required one answered. */
export function questionsOf(r: Input): Schema {
  return {
    type: "object", required: r.questions.filter((q) => q.required).map((q) => q.id),
    properties: Object.fromEntries(r.questions.map((q) => {
      const choices = q.options?.length ? q.options.map((o) => o.label) : null, words = q.free_text || !choices;
      return [q.id, {
        type: "object", title: q.prompt, description: q.description, ...(q.required ? { minProperties: 1 } : {}),
        errorMessage: choices && words ? "Choose one, or answer in your own words" : choices ? "Choose one" : "This needs an answer",
        properties: { ...(choices ? { option: { type: "string", enum: choices } } : {}), ...(words ? { text: { type: "string" } } : {}) },
      } satisfies Schema];
    })),
  };
}
/** A questions form's value as runx takes it: an optional question left alone is left out. */
export const answerOf = (value: Record<string, { option?: string; text?: string }>) =>
  Object.fromEntries(Object.entries(value).filter(([, given]) => given && (given.option || given.text?.trim())).map(([id, given]) => [id, { ...(given.option ? { option: given.option } : {}), ...(given.text?.trim() ? { text: given.text.trim() } : {}) }]));

/** The answers a request takes: each binds an approval in runx.resume.v1, or closes the run. The first is the one A answers. */
export type Option = { readonly label: string; readonly primary?: boolean; readonly close?: true; readonly changes?: true; readonly approval?: (reason?: string) => Omit<Approval, "request_digest"> };
/** The connector an approval asks to connect, where its payload names one. */
export const connectorOf = (r: Request): string | undefined => {
  const given = r.kind === "approval" ? r.gate.payload : undefined;
  return given && typeof given === "object" && !Array.isArray(given) && typeof (given as Record<string, unknown>).connector === "string" ? String((given as Record<string, unknown>).connector) : undefined;
};
/** The connectors a setup asks to connect: any one of a slot's, or each the run needs. */
export const setupConnectors = (r: Request): string[] => r.kind !== "setup" ? [] : [...new Set(r.requirements.flatMap((req) => {
  return req.kind === "slot" ? req.choices.map((choice) => choice.setup?.binding.connector ?? choice.connector ?? "") : req.kind === "connector" ? [req.readiness.setup?.binding.connector ?? req.readiness.connector ?? ""] : [];
}).filter(Boolean))];

export function options(r: Request): Option[] {
  const why = (reason?: string) => (reason ? { reason } : {});
  if (r.kind === "approval") {
    const c = content(r), named = connectorOf(r);
    const yes = c?.kind === "payment" ? `Pay ${money(c.amount_minor ?? 0, c.currency ?? "")}` : named ? `Connect ${connectorWords(named)}` : APPROVE[c?.kind ?? ""] ?? "Approve";
    return [{ label: yes, primary: true, approval: (reason) => ({ approved: true, ...why(reason) }) }, { label: "Decline", approval: (reason) => ({ approved: false, ...why(reason) }) }];
  }
  // One question that takes only a choice is answered by its choices, as round 9 draws it; any other is a form (questionsOf).
  if (r.kind === "input") { const q = r.questions[0]; return byChoice(r) ? q.options!.map((option, i) => ({ label: option.label, primary: i === 0, approval: (reason) => ({ value: { [q.id]: { option: option.label } }, ...why(reason) }) })) : []; }
  // A call that can't be sent again without repeating what it did is never resent: its run can only be closed.
  if (r.kind === "retry") return r.resend === "unsafe" ? [{ label: "Stop this run", primary: true, close: true }]
    : [{ label: "Retry now", primary: true, approval: (reason) => ({ value: { retry: true }, ...why(reason) }) }, { label: "Stop this run", close: true }];
  // A model's turn is the person's on a model whose spend runx can't bound: what they can do here is stop its run.
  if (r.kind === "turn") return [{ label: "Stop this run", primary: true, close: true }];
  if (r.kind === "purchase") {
    // Each way to pay the person was shown is its own answer, naming its choice: the app never picks one for them.
    const total = money(r.purchase.amount_minor, r.purchase.currency), methods = r.purchase.methods;
    const pays = methods.map((m, i): Option => {
      const choice = m.kind === "balance" ? "runx:balance" : m.choice;
      const label = methods.length > 1 ? `Pay ${total} from ${m.kind === "balance" ? "runx balance" : m.connector}` : `Pay ${total}`;
      return { label, primary: i === 0, approval: (reason) => ({ approved: true, choice, ...why(reason) }) };
    });
    return [...pays, { label: "Decline", approval: (reason) => ({ approved: false, ...why(reason) }) }];
  }
  return [];
}

/** A change's diff, as hunks of lines with their signs, and its counts: from its lines, else its headers. */
export function diffLines(diff = "") {
  const hunks: { at: string; lines: [string, string][] }[] = [];
  for (const line of diff.split("\n")) {
    if (line.startsWith("@@")) hunks.push({ at: line, lines: [] });
    else if (hunks.length && line) hunks.at(-1)!.lines.push([line[0], line.slice(1)]);
  }
  const header = /^@@ -\d+(?:,(\d+))? \+\d+(?:,(\d+))? @@/;
  const counted = hunks.flatMap((hunk) => hunk.lines);
  const add = counted.length ? counted.filter(([s]) => s === "+").length : hunks.reduce((n, hunk) => n + Number(header.exec(hunk.at)?.[2] ?? 0), 0);
  const del = counted.length ? counted.filter(([s]) => s === "-").length : hunks.reduce((n, hunk) => n + Number(header.exec(hunk.at)?.[1] ?? 0), 0);
  return { hunks: hunks.filter((hunk) => hunk.lines.length), add, del };
}
