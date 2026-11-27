/* A conversation with runx as a thread: what the person said, and under each the run that took it: where it stands
   and how it worked, the runs it woke, what it said back and what it asks of them. A turn is drawn as it happens: one
   line always says where it stands, from the moment the words are sent until its run ends, and its work is listed
   under that line as the run does it. Every part is drawn as its own screen draws it, a call as a run's page lists
   it, a woken run as its loop's history has it, a request on its paper with its answers, so whatever a run can do or
   ask reads the same here as anywhere. A loop's history draws a message the same way. */
import type { ComponentChildren } from "preact";
import { useState } from "preact/hooks";

import { useApp, useCore, useView } from "../../store/app.js";
import { uri, type Call, type LoopMessage, type LoopView, type RunView, type ScheduleLane, type Wake } from "../../runx/views.js";
import { Icon } from "../../ui/icons.js";
import { qid } from "../../ui/marks.js";
import { BEHIND, OUTCOME, SETUP_FIRST, WAITS } from "../../ui/labels.js";
import { Elapsed, Spin } from "../../ui/live.js";
import { callMs, callNow, loopHref, runHref, stepCalls, targetOf, underOf, wakeClass } from "../../ui/runs.js";
import { LoopTile } from "../../ui/tiles.js";
import { DAY, dayAfter, dayDate, dayStart, instant, ms, when } from "../../ui/time.js";
import { tokensIn, tookAll, WakeLine } from "../../ui/wakes.js";
import { CallRow, Nested } from "../today/Exhibit.js";
import { useHistory } from "../today/history.js";
import { Asked, AskedProposal } from "../today/Inspector.js";
import { decidedText, saidNo, wentWrong, type DecidedItem } from "../today/requests.js";
import { inline } from "../../ui/inline.js";

type Of = { readonly workspace: string; readonly lanes: readonly ScheduleLane[] };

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

/** A run's work, read from its record while the person looks: each call the model chose on a line, in the order it
    made them, with what the model wrote as it went, and a step runx ran for it, such as recalling memory, as one line
    of how many calls it made. Its page has each. In a run still going (`live`), a call under way counts its time. What
    the model wrote that became the run's reply is the reply, drawn once, under the list. */
function Calls({ workspace, run, live = false, reply }: { readonly workspace: string; readonly run: string; readonly live?: boolean; readonly reply?: string }) {
  const { data: view, error } = useView<RunView>(uri.run(workspace, run));
  if (!view) return error ? <p class="t-none bad">{error}</p> : null;
  const under = underOf(view);
  // A call on its line, and, at the run's own level, the calls of any run it started under it.
  const line = (call: Call) => <CallRow c={call} live={live} />;
  const row = (call: Call) => [line(call), <Nested under={under} address={call.address} row={line} />];
  const words = (text?: string) => { const said = text?.trim(); return said && said !== reply?.trim() ? said : undefined; };
  // A run still going with nothing to list yet says so on its line, which is enough.
  const listed = view.steps.some((step) => stepCalls(step).length || step.rounds?.some((round) => round.model_calls.some((call) => words(call.text))));
  if (!listed) return live ? null : <p class="t-none">It made no call: it answered from what it was given.</p>;
  return <ol class="trail">{view.steps.filter((step) => !step.under).flatMap((step) => {
    if (step.rounds?.length) return [...step.rounds.flatMap((round) => [...round.model_calls.map((call) => { const said = words(call.text); return said ? <li class="wrote">{inline(said)}</li> : null; }), ...(round.calls as Call[]).map(row)]), <Nested under={under} address={step.address} row={line} />];
    const calls = stepCalls(step);
    if (calls.length < 2) return [...calls.map(row), <Nested under={under} address={step.address} row={line} />];
    const failed = !!step.ended && !step.ended.succeeded;
    return [<li class={failed ? "bad" : ""}><code>{step.step}</code><span>{`${calls.length} calls`}</span><em>{failed ? step.ended?.reason ?? "failed" : step.ended ? "done" : ""}</em><i>{ms(calls.reduce((sum, call) => sum + (callMs(call) ?? 0), 0))}</i></li>];
  })}</ol>;
}

/** What a run at work is doing now, in words: the call it's on, as its own line names it, or that its model is
    thinking; and how long it has been at it since it last went to work, at its start or at the person's latest answer,
    so their time is never counted as its. Before its record is read, or while what was read of it still has it waiting
    on the person they've just answered, only that it's at work. */
function Doing({ workspace, run, wake }: { readonly workspace: string; readonly run: string; readonly wake: Wake | undefined }) {
  const { data: view } = useView<RunView>(uri.run(workspace, run));
  if (!view || view.waiting_since) return <b class="shim">Working</b>;
  const call = callNow(view);
  const since = Math.max(instant(wake?.started ?? view.run.created_at), ...(view.answers ?? []).map((answer) => instant(answer.at)), ...(view.waited ?? []).map((span) => instant(span.until)));
  return <>{call ? <><code>{targetOf(call)}</code>{call.subject ? <span>{` ${call.subject}`}</span> : null}</> : <b class="shim">Thinking</b>}<i>{" "}<Elapsed since={since} /></i></>;
}

/** Where a turn's run stands, on one line that opens to its work. While runx works it, the line says what it's doing
    now and counts how long it has worked, and its work is open under it, each call landing as it ends. A run that
    waits says what on: the person, whose answer is asked under this line, or something of runx's. One that ended says
    how long it worked. The work folds away once the run stops working, unless the person opened or shut it. */
function Work({ workspace, loop, run, wake, answering, reply }: { readonly workspace: string; readonly loop: string; readonly run: string; readonly wake: Wake | undefined; readonly answering: boolean; readonly reply?: string }) {
  const { now } = useApp(), { loopAt } = useCore(), [chosen, setChosen] = useState<boolean | null>(null);
  // A run that still answers is at work unless its wake says it waits on something.
  const waits = answering ? wake?.open ?? "nothing" : undefined, working = waits === "nothing", open = chosen ?? working;
  const head = () => {
    if (working) return <><Spin /><Doing workspace={workspace} run={run} wake={wake} /></>;
    if (waits === "person") return <><i class="dot you" /><b>{OUTCOME.waiting}</b>{wake?.waiting_since ? <i>{` since ${when(instant(wake.waiting_since), now.value)}`}</i> : null}</>;
    if (waits) {
      // The time it waits for is its loop's to say: its wake says only that it waits for one.
      const live = loopAt(workspace, loop)?.live, until = waits === "time" && live?.run === run ? live.until : undefined;
      return <><i class="dot stopped" /><b>{until ? `Waiting until ${when(instant(until), now.value)}` : WAITS[waits]}</b></>;
    }
    const took = wake ? tookAll([wake]) : "", read = wake ? tokensIn([wake]) : "";
    return <><b>{took ? `Worked ${took}` : "How it worked"}</b>{read ? <i title="What its model read, in tokens">{` ${read}`}</i> : null}</>;
  };
  return <>
    <button type="button" class={`t-work${working ? " live" : waits === "person" ? " you" : ""}`} aria-expanded={open} onClick={() => setChosen(!open)}>{head()}<Icon name="chevron" /></button>
    {open ? <Calls workspace={workspace} run={run} live={answering} reply={reply} /> : null}
  </>;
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
    return <li key={id} class={`t-dec${no ? " no" : ""}${wentWrong(d) ? " bad" : ""}`}><Icon name={no ? "cross" : "check"} /><b title={words}>{words}</b><span>{what}</span><time>{when(instant(d.at), now.value)}</time></li>;
  })}</ul>;
}

/** How a message is answered: the run that took it, at work or done, with what it woke, said and asks. One no run has
    taken yet is queued in the conversation's inbox, and says why where runx says: the conversation couldn't run, failed
    or paused, with when it tries again; the turn before it is still open, and what that turn waits on; or it's overdue.
    A runx that serves no conversation says nothing of an answer, and nothing is drawn of one. What the person decided
    of what it asked is drawn where it asked, when `decided` is given. */
export function Answer({ workspace, lanes, message, decided }: Of & { readonly message: LoopMessage; readonly decided?: readonly DecidedItem[] }) {
  const { now } = useApp(), t = now.value, a = message.answer;
  if (!a) return <Queued workspace={workspace} />;
  const wake = indexOf(lanes).runs.get(`${workspace} ${a.run}`)?.wake, answering = a.as === "answering";
  return <div class="t-run">
    <Work workspace={workspace} loop={a.loop} run={a.run} wake={wake} answering={answering} reply={a.as === "replied" ? a.text : undefined} />
    <Woke workspace={workspace} lanes={lanes} run={a.run} />
    {/* A run the person stopped ended as they meant it to: only one that failed reads as trouble. */}
    {a.as === "replied" ? <Said text={a.text} /> : a.as === "unanswered" ? <p class={`t-none${wake && wakeClass(wake) === "done" ? "" : " bad"}`}>{a.why}</p> : null}
    <Decisions items={decided} />
    <Asks workspace={workspace} run={a.run} />
    {answering ? null : <div class="t-meta">{a.as === "replied" ? <time>{when(instant(a.at), t)}</time> : null}<a href={runHref(workspace, a.run)} title={a.run}>its run</a></div>}
  </div>;
}

/** A message runx has that no run has taken yet, and why where runx says: the conversation needs setting up first; it
    couldn't run, failed or paused, with when it tries again; the turn before it is still open, and what that turn
    waits on; or it's overdue. A runx that serves no conversation says nothing of it. */
function Queued({ workspace }: { readonly workspace: string }) {
  const { now } = useApp(), { loopsDocs, today, loopAt } = useCore(), conversation = loopsDocs?.find((doc) => doc.workspace === workspace)?.conversation.name;
  const { data: view } = useView<LoopView>(conversation ? uri.loop(workspace, conversation) : null);
  if (!conversation) return null;
  const loop = loopAt(workspace, conversation), overdue = today?.overdue.find((o) => o.workspace === workspace && o.loop === conversation);
  const setup = view?.setup?.requirements.length ? SETUP_FIRST : undefined;
  // A turn still open holds the next message until it ends, so what that turn waits on is why this one waits.
  const stuck = loop?.why && loop.state !== "running" && loop.state !== "new" ? loop.why : undefined, behind = loop?.live ? BEHIND[loop.live.waits_on] : undefined;
  const why = (setup ?? stuck ?? behind ?? overdue?.why)?.replace(/\.$/, "");
  const detail = why ? (behind && !setup && !stuck ? ` ${why}.` : ` · ${why}.`) : "";
  const again = stuck && !setup && loop?.retry_at ? ` runx tries again at ${when(instant(loop.retry_at), now.value)}.` : "";
  const bad = !!stuck && !setup;
  return <div class="t-run"><p class={`t-queued${bad ? " bad" : ""}`}><i class={`dot ${bad ? "failing" : setup ? "you" : "stopped"}`} /><b>Queued</b>{detail ? <span>{detail}{again}</span> : null}</p></div>;
}

/** The messages a run took together, oldest first: it answers them once, so they're one exchange. Messages no run has
    taken yet that follow one another wait together, as the next run takes them together. */
export function exchanges(messages: readonly LoopMessage[]): LoopMessage[][] {
  const out: LoopMessage[][] = [];
  for (const message of [...messages].sort((a, b) => instant(a.at) - instant(b.at))) {
    const last = out.at(-1), run = message.answer?.run;
    if (last && (run ? last[0].answer?.run === run : !last[0].answer)) last.push(message); else out.push([message]);
  }
  return out;
}

/** What the person has said that runx hasn't yet answered for: its words, and the loop they're about. */
export type Sending = { readonly text: string; readonly about?: string };

/** The thread: each exchange oldest first, the messages a run took and then its one answer, a day named where it starts.
    The person's decisions are read back to its first day, so each answer keeps what they decided of what it asked.
    What's being sent is its last turn from the moment it's sent, until runx says it has it, and what the conversation
    still needs set up (`asks`) comes after everything, where what's said waits for it. */
export function Thread({ workspace, lanes, messages, sending, asks }: Of & { readonly messages: readonly LoopMessage[]; readonly sending?: Sending | null; readonly asks?: ComponentChildren }) {
  const { now } = useApp(), d0 = dayStart(now.value);
  const name = (day: number) => (day === d0 ? "Today" : day === dayAfter(d0, -1) ? "Yesterday" : dayDate(day));
  const turns = exchanges(messages), first = turns[0] ? dayStart(instant(turns[0][0].at)) : d0;
  const decided = byRun(useHistory(Math.round((d0 - first) / DAY) + 1).past);
  const about = (loop?: string) => (loop ? <a class="t-about" href={loopHref(workspace, loop)}><LoopTile workspace={workspace} name={loop} />{loop}</a> : null);
  return <ol class="thread">{turns.map((said, i) => {
    const day = dayStart(instant(said[0].at)), last = said[said.length - 1];
    return [i && dayStart(instant(turns[i - 1][0].at)) === day ? null : <li class="t-day" key={`day ${day}`}>{name(day)}</li>,
      <li class="t-turn" key={said[0].id ?? said[0].at}>
        {said.map((message) => <div class="t-you" key={message.id ?? message.at}>{about(message.about)}<p>{message.text}</p></div>)}
        <Answer workspace={workspace} lanes={lanes} message={last} decided={last.answer ? decided.get(last.answer.run) : undefined} />
      </li>];
  })}{sending ? <li class="t-turn sending" key="sending">
    <div class="t-you">{about(sending.about)}<p>{sending.text}</p></div>
    <div class="t-run"><p class="t-queued" role="status"><Spin /><b>Sending</b></p></div>
  </li> : null}{asks ? <li class="t-turn t-asks" key="asks">{asks}</li> : null}</ol>;
}

/** A message in a loop's history: when, who, what they said, and under it how it was answered. A run that told the
    loop is runx telling it, as a run it woke is runx's. One of several a run took together says only its words unless
    it's the last of them (`answered`), which carries the run's one answer. */
export function Told({ workspace, lanes, message, answered = true }: Of & { readonly message: LoopMessage; readonly answered?: boolean }) {
  const { now } = useApp(), by = message.by.kind;
  return <li class="msg told"><time>{when(instant(message.at), now.value)}</time><span class="who">{by === "person" ? "you" : by === "run" ? "runx" : by}</span><div><p>{message.text}</p>{answered ? <Answer workspace={workspace} lanes={lanes} message={message} /> : null}</div></li>;
}
