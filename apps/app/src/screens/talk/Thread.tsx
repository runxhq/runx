/* A conversation with runx as a thread: what the person said, and under each the turn that answers it. A turn shows its
   progress from the moment the words are sent: one line says where it stands now and opens, at any time, to each step
   so far, in order: runx having the words, its run starting, each round its model thought and each call it made, and,
   once it's done, its run and what it read. Under that, what it woke, what it said back and what it asks. Every call
   is drawn as a run's page lists it, a woken run as its loop's history has it, a request on its paper with its
   answers, so whatever a run can do or ask reads the same here as anywhere. A loop's history draws a message the same
   way. */
import type { ComponentChildren } from "preact";
import { useState } from "preact/hooks";

import { useApp, useCore, useView } from "../../store/app.js";
import { uri, type Call, type LoopMessage, type LoopView, type RunView, type ScheduleLane, type WaitingRun, type Wake } from "../../runx/views.js";
import { Icon } from "../../ui/icons.js";
import { qid } from "../../ui/marks.js";
import { BEHIND, OUTCOME, SETUP_FIRST, WAITS } from "../../ui/labels.js";
import { Elapsed, Spin } from "../../ui/live.js";
import { callMs, callNow, loopHref, runHref, stepCalls, targetOf, underOf, wakeClass, wakeWord } from "../../ui/runs.js";
import { LoopTile } from "../../ui/tiles.js";
import { clock, DAY, dayAfter, dayDate, dayStart, instant, ms, tok, when } from "../../ui/time.js";
import { tookAll, WakeLine } from "../../ui/wakes.js";
import { CallRow, Nested } from "../today/Exhibit.js";
import { useHistory } from "../today/history.js";
import { Asked, AskedProposal } from "../today/Inspector.js";
import { decidedText, saidNo, wentWrong, type DecidedItem } from "../today/requests.js";
import { inline, Said } from "../../ui/inline.js";

type Of = { readonly workspace: string; readonly lanes: readonly ScheduleLane[] };

/** A step of a turn's progress that isn't a call: what happened, in words, beside what came of it and when. How it
    stands (`cls`) marks it: done, `going`, `wait` on the person, or `bad`. */
function Step({ cls = "", what, detail, time }: { readonly cls?: string; readonly what: ComponentChildren; readonly detail?: ComponentChildren; readonly time?: ComponentChildren }) {
  return <li class={`t-step ${cls}`.trim()}><b>{what}</b><span>{detail}</span><em /><i>{time}</i></li>;
}

/** The line a turn's progress opens from: where it stands now. A turn a run has taken is `t-work`; one no run has yet
    is `t-queued`. */
function Line({ kind = "t-work", cls = "", open, toggle, children }: { readonly kind?: "t-work" | "t-queued"; readonly cls?: string; readonly open: boolean; readonly toggle: () => void; readonly children: ComponentChildren }) {
  return <button type="button" class={`t-line ${kind} ${cls}`.trim()} aria-expanded={open} onClick={toggle}>{children}<Icon name="chevron" /></button>;
}

/** A turn no run has taken yet. Its words are on their way to runx (`sending`, since `at`); or runx has had them since
    `at` and is starting the run that takes them; or, where runx says why it isn't yet (`why`, the rest of the line),
    they're queued, on the person (`on` "you") or on trouble. Its progress is open while it's moving, and opens at any
    time: when runx had them, and how long it has been starting or waiting since. */
export function Pending({ at, sending = false, why, on }: { readonly at: number; readonly sending?: boolean; readonly why?: string; readonly on?: "you" | "trouble" }) {
  const [chosen, setChosen] = useState<boolean | null>(null), open = chosen ?? !why;
  const moving = sending || !why, mark = on === "trouble" ? "bad" : on === "you" ? "wait" : "";
  return <>
    <Line kind="t-queued" cls={moving ? "live" : on === "you" ? "you" : on === "trouble" ? "bad" : ""} open={open} toggle={() => setChosen(!open)}>
      {moving ? <Spin /> : <i class={`dot ${on === "you" ? "you" : on === "trouble" ? "failing" : "stopped"}`} />}
      {sending ? <b class="shim">Sending</b> : why ? <><b>Queued</b><span>{why}</span></> : <b class="shim">Starting</b>}
    </Line>
    {open ? <ol class="trail">{sending
      ? <Step cls="going" what="Sending to runx" time={<Elapsed since={at} />} />
      : [<Step what="runx has it" time={clock(at)} />, why
        ? <Step cls={mark} what="Waiting for its run" time={<Elapsed since={at} />} />
        : <Step cls="going" what="Starting its run" time={<Elapsed since={at} />} />]}</ol> : null}
  </>;
}

/** A turn's progress, read from its run's record while the person looks, in order: runx having the words at `said`,
    its run starting, and each step of it: one runx ran for it, such as recalling memory, as a line of how many calls it
    made; each round its model thought, with what it read and what it wrote as it went; and each call it made, with the
    calls of any run that call started under it. In a run still going (`live`), a call under way counts its time, and
    while its model thinks a last line says so; once it's done, a last line goes to its run, with what its model read in
    all and when it replied. What the model wrote that became the reply is the reply, drawn once, under all this. */
function Progress({ workspace, run, said, live = false, reply, replied }: { readonly workspace: string; readonly run: string; readonly said: number; readonly live?: boolean; readonly reply?: string; readonly replied?: string }) {
  const { now } = useApp(), { data: view, error } = useView<RunView>(uri.run(workspace, run));
  if (!view) return error ? <p class="t-none bad">{error}</p> : null;
  const under = underOf(view), started = instant(view.run.created_at);
  // A call on its line, and, at the run's own level, the calls of any run it started under it.
  const line = (call: Call) => <CallRow c={call} live={live} />;
  const row = (call: Call) => [line(call), <Nested under={under} address={call.address} row={line} />];
  const words = (text?: string) => { const wrote = text?.trim(); return wrote && wrote !== reply?.trim() ? wrote : undefined; };
  const steps = view.steps.filter((step) => !step.under).flatMap((step) => {
    if (step.rounds?.length) return [...step.rounds.flatMap((round) => [
      ...round.model_calls.flatMap((call) => {
        const wrote = words(call.text), read = call.usage?.input_tokens;
        return [<Step what="Thought" detail={read ? `${tok(read)} read` : undefined} time={ms(instant(call.ended_at) - instant(call.started_at))} />, wrote ? <li class="wrote">{inline(wrote)}</li> : null];
      }),
      ...(round.calls as Call[]).map(row)]), <Nested under={under} address={step.address} row={line} />];
    const calls = stepCalls(step);
    if (calls.length < 2) return [...calls.map(row), <Nested under={under} address={step.address} row={line} />];
    const failed = !!step.ended && !step.ended.succeeded;
    return [<li class={failed ? "bad" : ""}><code>{step.step}</code><span>{`${calls.length} calls`}</span><em>{failed ? step.ended?.reason ?? "failed" : step.ended ? "done" : ""}</em><i>{ms(calls.reduce((sum, call) => sum + (callMs(call) ?? 0), 0))}</i></li>];
  });
  // While its model thinks, since what it did last: its start, a call's end, a round's reply or the person's answer.
  const thinking = live && !view.waiting_since && !callNow(view);
  const last = thinking ? Math.max(started, ...view.steps.flatMap((step) => [...stepCalls(step).flatMap((call) => (call.ended ? [instant(call.ended)] : [])), ...(step.rounds ?? []).flatMap((round) => round.model_calls.map((call) => instant(call.ended_at)))]), ...(view.answers ?? []).map((answer) => instant(answer.at))) : 0;
  const read = view.usage?.tokens.input_tokens;
  return <ol class="trail">
    <Step what="runx has it" time={clock(said)} />
    <Step what="Its run started" detail={`after ${ms(Math.max(0, started - said))}`} time={clock(started)} />
    {steps}
    {thinking ? <Step cls="going" what="Thinking" time={<Elapsed since={last} />} /> : null}
    {live ? null : <li class="foot"><a href={runHref(workspace, run)} title={run}>Its run</a><span>{read ? `${tok(read)} read in all` : ""}</span><em />{replied ? <i>{when(instant(replied), now.value)}</i> : <i />}</li>}
  </ol>;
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

// Today contains only the requests the host has handed to the person.
// A managed turn is still ordinary work. Never obscure a separate human ask.
export function heldTurn(waiting: readonly WaitingRun[] | undefined, workspace: string, run: string): boolean {
  const requests = waiting?.find(w => w.workspace === workspace && w.run === run)?.requests;
  return !!requests?.length && requests.every(q => q.waited.request.kind === "turn");
}

/** An approval or input belongs to its own message. Requests that block
    later messages explain what the person can do in Today. */
export function blockingRequest(waiting: readonly WaitingRun[] | undefined, workspace: string, run: string): string | undefined {
  const requests = waiting?.find(w => w.workspace === workspace && w.run === run)?.requests;
  const request = requests?.map(q => q.waited.request).find(q => q.kind !== "turn" && q.kind !== "approval" && q.kind !== "input");
  if (!request) return undefined;
  if (request.kind === "setup") return "Finish setup for the previous reply in Today.";
  if (request.kind === "purchase") return "Review the purchase for the previous reply in Today.";
  return "Review the previous reply’s request in Today.";
}

/** Where a turn's run stands, on the line that opens to its progress. While runx works it, the line says what it's
    doing now and counts how long, and its progress is open, each step landing as it ends. A run that waits says what
    on: the person, whose answer is asked under it, or something of runx's. One that ended says how long it worked,
    and how many things it changed, each a call its progress lists as runx recorded it; one whose model made no call
    only replied, whatever its reply says it did. Its progress folds away once the run stops working, unless the
    person opened or shut it. */
function Work({ workspace, loop, run, wake, said, answering, reply, replied }: { readonly workspace: string; readonly loop: string; readonly run: string; readonly wake: Wake | undefined; readonly said: number; readonly answering: boolean; readonly reply?: string; readonly replied?: string }) {
  const { now } = useApp(), { loopAt, today } = useCore(), [chosen, setChosen] = useState<boolean | null>(null);
  // A run that still answers is at work unless its wake says it waits on something.
  const waiting = today?.waiting.some((item) => item.workspace === workspace && item.run === run);
  const waits = answering ? wake?.open ?? (waiting ? "person" : "nothing") : undefined, working = waits === "nothing", open = chosen ?? working;
  const head = () => {
    if (working) return <><Spin /><Doing workspace={workspace} run={run} wake={wake} /></>;
    if (waits === "person") return <><i class="dot you" /><b>{heldTurn(today?.waiting, workspace, run) ? "Waiting for a model driver" : OUTCOME.waiting}</b>{wake?.waiting_since ? <i>{` since ${when(instant(wake.waiting_since), now.value)}`}</i> : null}</>;
    if (waits) {
      // The time it waits for is its loop's to say: its wake says only that it waits for one.
      const live = loopAt(workspace, loop)?.live, until = waits === "time" && live?.run === run ? live.until : undefined;
      return <><i class="dot stopped" /><b>{until ? `Waiting until ${when(instant(until), now.value)}` : WAITS[waits]}</b></>;
    }
    // Until its wake is read, only that it worked: the time lands beside the word.
    const took = wake ? tookAll([wake]) : "", word = wake ? wakeWord(wake) : "done";
    if (word === "failed" || word === "couldnt_run") return <><i class="dot failing" /><b>{took ? `Failed after ${took}` : "Failed"}</b></>;
    if (wake && !wake.calls) return <b>{took ? `Replied in ${took}` : "Replied"}</b>;
    const changed = wake?.changed ?? 0;
    return <><b>{took ? `Worked ${took}` : "Worked"}</b>{changed ? <span>{changed === 1 ? "1 change" : `${changed} changes`}</span> : null}</>;
  };
  return <>
    <Line cls={working ? "live" : waits === "person" ? "you" : ""} open={open} toggle={() => setChosen(!open)}>{head()}</Line>
    {open ? <Progress workspace={workspace} run={run} said={said} live={answering} reply={reply} replied={replied} /> : null}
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
  const a = message.answer;
  if (!a) return <Queued workspace={workspace} at={instant(message.at)} />;
  const wake = indexOf(lanes).runs.get(`${workspace} ${a.run}`)?.wake, answering = a.as === "answering";
  return <div class="t-run">
    <Work workspace={workspace} loop={a.loop} run={a.run} wake={wake} said={instant(message.at)} answering={answering} reply={a.as === "replied" ? a.text : undefined} replied={a.as === "replied" ? a.at : undefined} />
    <Woke workspace={workspace} lanes={lanes} run={a.run} />
    {/* A run the person stopped ended as they meant it to: only one that failed reads as trouble. */}
    {a.as === "replied" ? <Said text={a.text} /> : a.as === "unanswered" ? <p class={`t-none${wake && wakeClass(wake) === "done" ? "" : " bad"}`}>{inline(a.why)}</p> : null}
    <Decisions items={decided} />
    <Asks workspace={workspace} run={a.run} />
  </div>;
}

/** A message runx has that no run has taken yet, and why where runx says: the conversation needs setting up first; it
    couldn't run, failed or paused, with when it tries again; the turn before it is still open, and what that turn
    waits on; or it's overdue. With none of those, runx is starting the run that takes it. A runx that serves no
    conversation says nothing of it. */
function Queued({ workspace, at }: { readonly workspace: string; readonly at: number }) {
  const { now } = useApp(), { loopsDocs, today, loopAt } = useCore(), conversation = loopsDocs?.find((doc) => doc.workspace === workspace)?.conversation.name;
  const { data: view } = useView<LoopView>(conversation ? uri.loop(workspace, conversation) : null);
  if (!conversation) return null;
  const loop = loopAt(workspace, conversation), overdue = today?.overdue.find((o) => o.workspace === workspace && o.loop === conversation);
  const live = loop?.live;
  const setup = view?.setup?.requirements.length ? SETUP_FIRST
    : live?.waits_on === "person" ? blockingRequest(today?.waiting, workspace, live.run) : undefined;
  const held = live?.waits_on === "person" && heldTurn(today?.waiting, workspace, live.run);
  const behind = held ? "until a model driver continues the previous reply or you stop that run."
    : live && live.waits_on !== "person" ? BEHIND[live.waits_on] : undefined;
  const due = loop?.next_wake ? instant(loop.next_wake) : undefined;
  const queue = due !== undefined && due > now.value ? `Next check ${when(due, now.value)}` : undefined;
  const stuck = loop?.state !== "running" && loop?.state !== "new" ? loop?.why : undefined;
  const why = (setup ?? stuck ?? behind ?? overdue?.why ?? queue)?.replace(/\.$/, "");
  const detail = why ? (behind && !setup && !stuck ? ` ${why}.` : ` · ${why}.`) : "";
  const again = stuck && !setup && loop?.retry_at ? ` runx tries again at ${when(instant(loop.retry_at), now.value)}.` : "";
  const on = setup ? "you" : stuck ? "trouble" : undefined;
  return <div class="t-run"><Pending at={at} why={detail ? `${detail}${again}` : undefined} on={on} /></div>;
}

/** Stop belongs to the foreground reply. An older request can still be open in the thread. */
export function answeringRun(messages: readonly LoopMessage[], live: string | undefined): string | undefined {
  return live && messages.some(({ answer }) => answer?.as === "answering" && answer.run === live) ? live : undefined;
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

/** What the person has said that runx hasn't yet answered for: its words, the loop they're about, and when they said
    it. */
export type Sending = { readonly text: string; readonly about?: string; readonly at: number };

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
  const last = turns.at(-1);
  const sendingDay = sending ? dayStart(sending.at) : undefined;
  return <ol class="thread">{turns.map((said, i) => {
    const day = dayStart(instant(said[0].at)), last = said[said.length - 1];
    return [i && dayStart(instant(turns[i - 1][0].at)) === day ? null : <li class="t-day" key={`day ${day}`}>{name(day)}</li>,
      <li class="t-turn" key={said[0].id ?? said[0].at}>
        {said.map(({ by, id, at, about: topic, text }) => by.kind === "person"
          ? <div class="t-you" key={id ?? at}>{about(topic)}<p>{text}</p></div>
          : <div class="t-run t-sender" key={id ?? at}>
              <span class="who">{by.kind === "run" ? `Run ${by.id}` : by.kind}</span>
              {about(topic)}<p>{text}</p>
            </div>)}
        <Answer workspace={workspace} lanes={lanes} message={last} decided={last.answer ? decided.get(last.answer.run) : undefined} />
      </li>];
  })}{sendingDay !== undefined && (!last || dayStart(instant(last[0].at)) !== sendingDay)
    ? <li class="t-day" key={`day ${sendingDay}`}>{name(sendingDay)}</li> : null}{sending ? <li class="t-turn sending" key="sending">
    <div class="t-you">{about(sending.about)}<p>{sending.text}</p></div>
    <div class="t-run" role="status"><Pending at={sending.at} sending /></div>
  </li> : null}{asks ? <li class="t-turn t-asks" key="asks">{asks}</li> : null}</ol>;
}

/** A message in a loop's history: when, who, what they said, and under it how it was answered. A run that told the
    loop is runx telling it, as a run it woke is runx's. One of several a run took together says only its words unless
    it's the last of them (`answered`), which carries the run's one answer. */
export function Told({ workspace, lanes, message, answered = true }: Of & { readonly message: LoopMessage; readonly answered?: boolean }) {
  const { now } = useApp(), by = message.by.kind;
  return <li class="msg told"><time>{when(instant(message.at), now.value)}</time><span class="who">{by === "person" ? "you" : by === "run" ? "runx" : by}</span><div><p>{by === "person" ? message.text : inline(message.text)}</p>{answered ? <Answer workspace={workspace} lanes={lanes} message={message} /> : null}</div></li>;
}
