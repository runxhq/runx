/* A conversation with runx as a thread: what the person said, and under each the run that took it: how it worked,
   the runs it woke, what it said back and what it asks of them. Every part is drawn as its own screen draws it, a
   call as a run's page lists it, a woken run as its loop's history has it, a request on its paper with its answers,
   so whatever a run can do or ask reads the same here as anywhere. A loop's history draws a message the same way. */
import { useState } from "preact/hooks";

import { useApp, useCore, useView } from "../../store/app.js";
import { uri, type Call, type LoopMessage, type RunView, type ScheduleLane, type Wake } from "../../runx/views.js";
import { Icon } from "../../ui/icons.js";
import { qid } from "../../ui/marks.js";
import { BEHIND, OUTCOME } from "../../ui/labels.js";
import { callMs, loopHref, runHref, stepCalls, targetOf, underOf, wakeClass } from "../../ui/runs.js";
import { LoopTile } from "../../ui/tiles.js";
import { ago, DAY, dayAfter, dayDate, dayStart, instant, ms, when } from "../../ui/time.js";
import { tokensIn, tookAll, WakeLine } from "../../ui/wakes.js";
import { CallRow, Nested } from "../today/Exhibit.js";
import { useHistory } from "../today/history.js";
import { Asked, AskedProposal } from "../today/Inspector.js";
import { decidedText, saidNo, wentWrong, type DecidedItem } from "../today/requests.js";
import { inline } from "../../ui/inline.js";

type Of = { readonly workspace: string; readonly lanes: readonly ScheduleLane[] };

/** A run's calls in the order it made them, whichever step or round made each. */
const callsOf = (view: RunView): Call[] => view.steps.flatMap(stepCalls);

/** What runx said back: paragraphs, lists, **bold** and `code`, which is all a reply carries, and a command set apart
    between ``` fences. Never markup of its own. A fence closes at a line of backticks alone, so one a model closed
    with fewer still ends. */
export function Said({ text }: { readonly text: string }) {
  // Lines gather into paragraphs, and lines that start as a list's do into lists; a blank line ends either.
  const blocks: ({ readonly list?: "ul" | "ol"; readonly code?: true; readonly lines: string[] })[] = [];
  let fenced = false;
  for (const line of text.trim().split("\n")) {
    if (fenced) { if (/^\s*`+\s*$/.test(line)) fenced = false; else blocks.at(-1)!.lines.push(line); continue; }
    if (/^\s*```/.test(line)) { fenced = true; blocks.push({ code: true, lines: [] }); continue; }
    const item = /^\s*(?:([-*])|\d+[.)])\s+(.*)$/.exec(line), list = item ? (item[1] ? "ul" : "ol") : undefined, last = blocks.at(-1);
    if (!line.trim()) blocks.push({ lines: [] });
    else if (last && !last.code && last.list === list && (list || last.lines.length || !blocks.at(-2))) last.lines.push(item ? item[2] : line);
    else blocks.push({ list, lines: [item ? item[2] : line] });
  }
  return <div class="t-says">{blocks.filter((block) => block.lines.length).map((block) => {
    if (block.code) return <pre><code>{block.lines.join("\n")}</code></pre>;
    if (block.list) { const items = block.lines.map((line) => <li>{inline(line)}</li>); return block.list === "ul" ? <ul>{items}</ul> : <ol>{items}</ol>; }
    return <p>{block.lines.flatMap((line, i) => (i ? [<br />, ...inline(line)] : inline(line)))}</p>;
  })}</div>;
}

/** The calls a run made, read from its record while the person looks: the model's one by one, as it chose them, and a
    step runx ran for it, such as recalling memory, as one line of how many calls it made. Its page has each. */
function Calls({ workspace, run }: { readonly workspace: string; readonly run: string }) {
  const { data: view, error } = useView<RunView>(uri.run(workspace, run));
  if (!view) return error ? <p class="t-none bad">{error}</p> : null;
  // Its own steps' calls, each with the calls of any run it started under it.
  const under = underOf(view), row = (call: Call) => [<CallRow c={call} />, <Nested under={under} address={call.address} />];
  const rows = view.steps.filter((step) => !step.under).flatMap((step) => {
    const calls = stepCalls(step);
    if (step.rounds?.length || calls.length < 2) return [...calls.map(row), <Nested under={under} address={step.address} />];
    const failed = !!step.ended && !step.ended.succeeded;
    return [<li class={failed ? "bad" : ""}><code>{step.step}</code><span>{`${calls.length} calls`}</span><em>{failed ? step.ended?.reason ?? "failed" : step.ended ? "done" : ""}</em><i>{ms(calls.reduce((sum, call) => sum + (callMs(call) ?? 0), 0))}</i></li>];
  });
  return view.steps.some((step) => stepCalls(step).length) ? <ol class="trail">{rows}</ol> : <p class="t-none">It made no call: it answered from what it was given.</p>;
}

/** How a run that ended worked, on a line that opens to its calls. */
function Work({ workspace, run, wake }: { readonly workspace: string; readonly run: string; readonly wake: Wake | undefined }) {
  const [open, setOpen] = useState(false), took = wake ? tookAll([wake]) : "", read = wake ? tokensIn([wake]) : "";
  return <>
    <button type="button" class="t-work" aria-expanded={open} onClick={() => setOpen(!open)}><Icon name="chevron" /><b>{took ? `Worked ${took}` : "How it worked"}</b>{read ? <i>{read}</i> : null}</button>
    {open ? <Calls workspace={workspace} run={run} /> : null}
  </>;
}

/** A run still answering: the call it's on, and how long it has been at it; or that it waits on the person, whose
    answer it asks under this line. */
function Live({ workspace, run, wake }: { readonly workspace: string; readonly run: string; readonly wake: Wake | undefined }) {
  const { now } = useApp(), { data: view } = useView<RunView>(uri.run(workspace, run));
  if (wake && wakeClass(wake) === "waiting") return <span class="t-live you">{OUTCOME.waiting}</span>;
  const last = view ? callsOf(view).at(-1) : undefined, since = wake ? instant(wake.started) : view ? instant(view.run.created_at) : null;
  return <span class="t-live"><i class="dot live" />{last ? <><code>{targetOf(last)}</code>{last.subject ? <span>{last.subject}</span> : null}</> : <span>Answering</span>}{since === null ? null : <i>{ago(Math.max(0, now.value - since))}</i>}</span>;
}

/** A run as its loop's lane has it. */
type Ran = { readonly lane: ScheduleLane; readonly wake: Wake };
/** The schedule's wakes by run, and by the run that woke or retried them: built once for each read of the schedule,
    never by each turn as it draws. */
const indexes = new WeakMap<readonly ScheduleLane[], { readonly runs: Map<string, Ran>; readonly woke: Map<string, Ran[]> }>();
function indexOf(lanes: readonly ScheduleLane[]) {
  let index = indexes.get(lanes);
  if (!index) {
    const runs = new Map<string, Ran>(), woke = new Map<string, Ran[]>();
    for (const lane of lanes) for (const wake of lane.wakes) {
      const ran = { lane, wake }, givers = new Set([wake.woken_by.by, wake.woken_by.retried_by].flatMap((actor) => (actor?.kind === "run" ? [actor.id] : [])));
      runs.set(`${lane.workspace} ${wake.run}`, ran);
      for (const id of givers) { const key = `${lane.workspace} ${id}`; woke.set(key, [...(woke.get(key) ?? []), ran]); }
    }
    indexes.set(lanes, (index = { runs, woke }));
  }
  return index;
}

/** The runs a run woke or retried, each under its loop as that loop's history has it. */
function Woke({ workspace, lanes, run }: Of & { readonly run: string }) {
  const { now } = useApp(), { hrefOf, nameOf } = useCore(), woken = indexOf(lanes).woke.get(`${workspace} ${run}`) ?? [];
  if (!woken.length) return null;
  return <ul class="t-woke">{woken.map(({ lane, wake }) => <li key={wake.run}><a class="t-loop" href={hrefOf(workspace, lane.name)}><LoopTile workspace={workspace} name={lane.name} />{nameOf(workspace, lane.name)}</a><ol class="log"><WakeLine workspace={workspace} wake={wake} now={now.value} /></ol></li>)}</ul>;
}

/** What a run asks of the person, its requests and its proposals, each answered where it's drawn. A run waiting on them
    hasn't replied: what it wrote as it asked is what it says. */
function Asks({ workspace, run }: { readonly workspace: string; readonly run: string }) {
  const { today } = useCore();
  const waiting = (today?.waiting ?? []).filter((w) => w.workspace === workspace && w.run === run), proposals = (today?.proposals ?? []).filter((p) => p.workspace === workspace && p.proposal.run === run);
  return <>{waiting.flatMap((w) => w.requests.map((q) => [q.said ? <Said key={`${qid(w, q)} said`} text={q.said} /> : null, <Asked key={qid(w, q)} run={w} q={q} />]))}{proposals.map((p) => <AskedProposal key={p.proposal.id} p={p} />)}</>;
}

/** The person's decisions by the run that asked them, oldest first. A run they stopped says so in its own answer. */
function byRun(past: readonly DecidedItem[]): ReadonlyMap<string, readonly DecidedItem[]> {
  const out = new Map<string, DecidedItem[]>();
  for (const item of [...past].reverse()) {
    const w = item.d.what, run = w.kind === "answer" ? w.run : w.kind === "proposal" ? w.proposal.run : undefined;
    if (run) out.set(run, [...(out.get(run) ?? []), item]);
  }
  return out;
}

/** What the person decided of what a run asked stays where it was asked, a quiet line each: what it was, what they
    said and what came of it, as Today's history words it. */
function Decisions({ items }: { readonly items?: readonly DecidedItem[] }) {
  const { now } = useApp();
  if (!items?.length) return null;
  return <ul class="t-decs">{items.map(({ id, d }) => {
    const no = saidNo(d), [words, what] = decidedText(d);
    return <li key={id} class={`t-dec${no ? " no" : ""}${wentWrong(d) ? " bad" : ""}`}><Icon name={no ? "cross" : "check"} /><b>{words}</b><span>{what}</span><time>{when(instant(d.at), now.value)}</time></li>;
  })}</ul>;
}

/** How a message is answered: the run that took it, at work or done, with what it woke, said and asks. One no run has
    taken yet waits in the conversation's inbox, and says why where runx says: the conversation couldn't run, failed or
    paused, with when it tries again; the turn before it is still open, and what that turn waits on; or it's overdue. A runx that serves no conversation says nothing of an answer, and
    nothing is drawn of one. What the person decided of what it asked is drawn where it asked, when `decided` is given. */
export function Answer({ workspace, lanes, message, decided }: Of & { readonly message: LoopMessage; readonly decided?: readonly DecidedItem[] }) {
  const { now } = useApp(), { loopsDocs, today, loopAt } = useCore(), t = now.value, a = message.answer;
  if (!a) {
    const conversation = loopsDocs?.find((doc) => doc.workspace === workspace)?.conversation.name;
    if (!conversation) return null;
    const loop = loopAt(workspace, conversation), overdue = today?.overdue.find((o) => o.workspace === workspace && o.loop === conversation);
    // A turn still open holds the next message until it ends, so what that turn waits on is why this one waits.
    const stuck = loop?.why && loop.state !== "running" && loop.state !== "new" ? loop.why : undefined, behind = loop?.live ? BEHIND[loop.live.waits_on] : undefined;
    const why = (stuck ?? behind ?? overdue?.why)?.replace(/\.$/, "");
    const again = stuck && loop?.retry_at ? ` runx tries again at ${when(instant(loop.retry_at), t)}.` : "";
    return <div class="t-run"><span class={`t-none${stuck ? " bad" : ""}`}>{why ? `No run has taken it yet: ${why}.${again}` : "No run has taken it yet."}</span></div>;
  }
  const wake = indexOf(lanes).runs.get(`${workspace} ${a.run}`)?.wake;
  return <div class="t-run">
    {a.as === "answering" ? <Live workspace={workspace} run={a.run} wake={wake} /> : <Work workspace={workspace} run={a.run} wake={wake} />}
    <Woke workspace={workspace} lanes={lanes} run={a.run} />
    {/* A run the person stopped ended as they meant it to: only one that failed reads as trouble. */}
    {a.as === "replied" ? <Said text={a.text} /> : a.as === "unanswered" ? <p class={`t-none${wake && wakeClass(wake) === "done" ? "" : " bad"}`}>{a.why}</p> : null}
    <Decisions items={decided} />
    <Asks workspace={workspace} run={a.run} />
    {a.as === "answering" ? null : <div class="t-meta">{a.as === "replied" ? <time>{when(instant(a.at), t)}</time> : null}<a href={runHref(workspace, a.run)} title={a.run}>its run</a></div>}
  </div>;
}

/** The messages a run took together, oldest first: it answers them once, so they're one exchange. A message no run has
    taken stands alone. */
export function exchanges(messages: readonly LoopMessage[]): LoopMessage[][] {
  const out: LoopMessage[][] = [];
  for (const message of [...messages].sort((a, b) => instant(a.at) - instant(b.at))) {
    const last = out.at(-1), run = message.answer?.run;
    if (last && run && last[0].answer?.run === run) last.push(message); else out.push([message]);
  }
  return out;
}

/** The thread: each exchange oldest first, the messages a run took and then its one answer, a day named where it starts.
    The person's decisions are read back to its first day, so each answer keeps what they decided of what it asked. */
export function Thread({ workspace, lanes, messages }: Of & { readonly messages: readonly LoopMessage[] }) {
  const { now } = useApp(), d0 = dayStart(now.value);
  const name = (day: number) => (day === d0 ? "Today" : day === dayAfter(d0, -1) ? "Yesterday" : dayDate(day));
  const turns = exchanges(messages), first = turns[0] ? dayStart(instant(turns[0][0].at)) : d0;
  const decided = byRun(useHistory(Math.round((d0 - first) / DAY) + 1).past);
  return <ol class="thread">{turns.map((said, i) => {
    const day = dayStart(instant(said[0].at)), last = said[said.length - 1];
    return [i && dayStart(instant(turns[i - 1][0].at)) === day ? null : <li class="t-day" key={`day ${day}`}>{name(day)}</li>,
      <li class="t-turn" key={said[0].id ?? said[0].at}>
        {said.map((message) => <div class="t-you" key={message.id ?? message.at}>{message.about ? <a class="t-about" href={loopHref(workspace, message.about)}><LoopTile workspace={workspace} name={message.about} />{message.about}</a> : null}<p>{message.text}</p></div>)}
        <Answer workspace={workspace} lanes={lanes} message={last} decided={last.answer ? decided.get(last.answer.run) : undefined} />
      </li>];
  })}</ol>;
}

/** A message in a loop's history: when, who, what they said, and under it how it was answered. A run that told the
    loop is runx telling it, as a run it woke is runx's. One of several a run took together says only its words unless
    it's the last of them (`answered`), which carries the run's one answer. */
export function Told({ workspace, lanes, message, answered = true }: Of & { readonly message: LoopMessage; readonly answered?: boolean }) {
  const { now } = useApp(), by = message.by.kind;
  return <li class="msg told"><time>{when(instant(message.at), now.value)}</time><span class="who">{by === "person" ? "you" : by === "run" ? "runx" : by}</span><div><p>{message.text}</p>{answered ? <Answer workspace={workspace} lanes={lanes} message={message} /> : null}</div></li>;
}
