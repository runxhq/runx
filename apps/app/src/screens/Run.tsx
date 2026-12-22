/* One run: where it came from, how long its model and calls took and what
   it waited on the person, what it asked and what was answered, what it
   returned, each round's calls and what the model wrote, what each round
   sent the model and the receipt. */
import type { ComponentChildren } from "preact";
import { useId, useState } from "preact/hooks";

import { SetupWait } from "../forms/SetupConnections.js";
import { useApp, useCore, useView } from "../store/app.js";
import { pickToday } from "../store/ui.js";
import { uri, type Call, type Finding, type RunView, type Sent, type Step, type WaitingRun } from "../runx/views.js";
import { Icon } from "../ui/icons.js";
import { Block, Btn, Chip, Facts, Reading, Unread } from "../ui/kit.js";
import { KIND, OUTCOME, PART, PART_CLASS, TALK } from "../ui/labels.js";
import { qid, waitingSel } from "../ui/marks.js";
import { callBad, callMs, callWait, loopHref, runHref, skillOf, stepAddressOf, stepCalls, targetOf, underOf, wokenWords } from "../ui/runs.js";
import { useKeptMonth } from "../ui/schedule.js";
import { LoopTile } from "../ui/tiles.js";
import { ago, clock, instant, ms, num, tok, when } from "../ui/time.js";
import { CallRow, Nested, Result } from "./today/Exhibit.js";
import { AnsweredExhibit, AnswerWords } from "./today/Inspector.js";
import { kindOf, saidWords, titleOf } from "./today/requests.js";
import { inline, Said } from "../ui/inline.js";
import { partsOf, ResultReader } from "../ui/result.js";

type Answer = NonNullable<RunView["answers"]>[number];
/** An answer as it reads wherever the page draws it, among a round's calls or with what the run asked: what was
    asked, what was said to it, in Today's words for an answer, and by whom. */
const answerWords = (a: Answer) => ({ title: a.request ? titleOf(a.request) : a.address, said: saidWords(a.request, a.said, a.value), who: a.by.kind === "person" ? "you" : a.by.kind });

/** One step of a run, or one round of a step at its model, with its calls. */
type Part = { readonly step: Step; readonly round?: number; readonly calls: readonly Call[]; readonly mc: NonNullable<Step["rounds"]>[number]["model_calls"] };

function stepStatus(step: Step, sealed: boolean, waiting = false) {
  return step.ended ? (step.ended.succeeded ? "Completed" : "Failed") : sealed ? "Stopped" : waiting ? "Waiting" : "Running";
}

// A native step with only a completion event uses that event’s time for both endpoints.
const recordedDuration = (from: number, to: number): number | null => to > from ? to - from : null;

export function Run({ workspace, id }: { readonly workspace: string; readonly id: string }) {
  const { now, ui } = useApp(), { today, homeOf } = useCore(), { data: view, error } = useView<RunView>(uri.run(workspace, id));
  // A run is named by its skill and method, which only its view says: until then it's a run, never its id, and its
  // page stands as it will while it's read.
  if (!view) return error ? <Unread title="Run" error={error} /> : <RunReading workspace={workspace} id={id} />;
  const run = view.run, loop = view.wake?.loop, home = homeOf(workspace, loop), t = now.value;
  // Today owns human requests. Runtime waits also include model turns
  // and decisions a driver has yet to consume.
  const asks = run.state === "sealed" ? undefined : today?.waiting.find((w) => w.workspace === workspace && w.run === run.run_id);
  const requests = asks?.requests ?? [], waiting = requests.length > 0;
  const pending = requests.map(({ waited }) => waited);
  const cls = waiting ? "waiting" : run.outcome === "completed" ? "done" : run.outcome ?? run.state;
  const failed = run.outcome === "failed" || run.outcome === "blocked" || run.outcome === "timed_out";
  // Its own steps, each round of one a part. A run one of them started is drawn under what started it, inside its time.
  const parts: Part[] = view.steps.filter((step) => !step.under).flatMap((step): Part[] => step.rounds?.length ? step.rounds.map((round) => ({ step, round: round.round, calls: round.calls as Call[], mc: round.model_calls })) : [{ step, calls: (step.calls ?? []) as Call[], mc: [] }]);
  const lastPart = new Map(parts.map((part) => [part.step.address, part]));
  const under = underOf(view);
  const modelMs = (part: Part) => part.mc.reduce((sum, mc) => sum + (instant(mc.ended_at) - instant(mc.started_at)), 0);
  const sentOf = (part: Part) => part.mc.reduce<Record<string, number> | null>((sum, mc) => { if (!mc.sent) return sum; const out = sum ?? {}; for (const [k, v] of Object.entries(mc.sent as Sent)) out[k] = (out[k] ?? 0) + v; return out; }, null);
  const usageOf = (part: Part) => part.mc.reduce((sum, mc) => ({ inp: sum.inp + (mc.usage?.input_tokens ?? 0), out: sum.out + (mc.usage?.output_tokens ?? 0), cached: sum.cached + (mc.usage?.cached_input_tokens ?? 0) }), { inp: 0, out: 0, cached: 0 });
  const pick = Math.min(ui.run.round.value || parts.findIndex((p) => sentOf(p)) + 1 || 1, parts.length), round = parts[pick - 1];
  // A wait is the person's time, not the run's: drawn as one span at the strip's end, as round 9 draws it, and taken
  // out of the call that asked, whose own time is what it took less what it waited.
  const spans = view.waited ?? [], waited = spans.reduce((sum, span) => sum + (instant(span.until) - instant(span.from)), 0);
  const own = (c: Call) => { const all = callMs(c); if (!all || !c.ended) return 0; const from = instant(c.started), to = instant(c.ended); return Math.max(0, all - spans.reduce((sum, span) => sum + Math.max(0, Math.min(to, instant(span.until)) - Math.max(from, instant(span.from))), 0)); };
  const model = parts.reduce((sum, p) => sum + modelMs(p), 0), acts = parts.reduce((sum, p) => sum + p.calls.reduce((s, c) => s + own(c), 0), 0), total = model + acts || 1;
  const hasBreakdown = model > 0 || acts > 0 || waiting || waited > 0;
  const scale = waiting || waited ? 0.8 : 1, waitFrom = requests.reduce((from, q) => Math.min(from, instant(q.since)), t);
  /** The person's answers, each drawn under the call it answered. One that answered its step itself, a step that is
      one gated call, is drawn at the step's end. */
  const called = new Set(view.steps.flatMap((step) => stepCalls(step).map((c) => c.address)));
  const answersAt = (address: string) => (view.answers ?? []).filter((a) => a.address === address);
  const answersOf = (step: string) => (view.answers ?? []).filter((a) => stepAddressOf(a.address) === step && !called.has(a.address));
  const said = (a: Answer) => { const words = answerWords(a); return <li class="said"><code>{words.who}</code><span>{words.title}</span><em>{words.said}</em><i>{when(instant(a.at), t)}</i></li>; };
  const nativeChild = (step: Step) => stepCalls(step).length || step.rounds?.length ? null
    : <li><code>{step.step}</code><span>{step.ended?.reason ?? stepStatus(step, !!sealed)}</span>
      {step.ended ? <i>{ms(recordedDuration(instant(step.started), instant(step.ended.at))) || "Timing unavailable"}</i> : null}</li>;
  const sent = round ? sentOf(round) : null, sentTotal = sent ? Object.values(sent).reduce((a, b) => a + b, 0) : 0, roundUse = round ? usageOf(round) : { inp: 0, out: 0, cached: 0 };
  const finding = (f: Finding) => f.kind === "repeated" ? [<b>{PART[f.part] ?? f.part}</b>, `${num(f.bytes)} bytes sent in ${f.rounds} of ${f.of} rounds · ${Math.round(f.share_bp / 100)}% of what ${f.step} sent`]
    : [<b>{`Round ${f.round}`}</b>, "spent on one read · ", <code>{f.address}</code>, ` · ${num(f.bytes)} bytes`];
  const started = instant(run.created_at), sealed = run.state === "sealed" ? instant(run.updated_at) : null;
  const elapsed = sealed == null ? null : recordedDuration(started, sealed);
  const go = (sel?: string) => { if (asks) { pickToday(ui, sel ?? waitingSel(asks)); location.hash = "#today"; } };
  return <section class="page run">
    <header class="rhead">
      <Crumbs workspace={workspace} loop={loop} home={home}><span class="crumb line" title={run.run_id}>{when(started, t)}</span></Crumbs>
      <div class="rt"><LoopTile workspace={workspace} name={loop ?? skillOf(run.skill)} cls="xl" /><h1><code>{`${run.skill}#${run.method}`}</code></h1><Chip text={OUTCOME[cls] ?? cls} cls={cls} /></div>
      {view.line ? <p class={`brief${failed && run.why?.trim() === view.line ? " bad" : ""}`}>{inline(view.line)}</p> : null}
      <Facts rows={[view.wake && ["Woken by", view.wake.woken_by.by?.kind === "run" ? <a href={runHref(workspace, view.wake.woken_by.by.id)}>{wokenWords(view.wake.woken_by)}</a> : wokenWords(view.wake.woken_by)], view.wake?.late && ["Due", `${clock(instant(view.wake.late.due))}${view.wake.late.away ? ` · runx was off until ${clock(instant(view.wake.late.away.until))}` : ""}`, "late"], [waiting && pending.some(({ request }) => request.kind === "setup") ? "Requested" : "Started", when(started, t)],
        [sealed ? "Ended" : waiting ? "Waiting since" : run.state === "running" ? "Running for" : "Last active", sealed ? when(sealed, t) : waiting ? when(waitFrom, t) : run.state === "running" ? ago(t - started) : when(instant(run.updated_at), t)], elapsed != null && ["Elapsed", ms(elapsed)], ["Rounds", parts.filter((p) => p.round != null).length],
        ["Model", view.usage ? `${tok(view.usage.tokens.input_tokens)} in · ${tok(view.usage.tokens.output_tokens)} out · ${tok(view.usage.tokens.cached_input_tokens ?? 0)} cached` : "–"], run.why?.trim() && run.why.trim() !== view.line && ["Reason", inline(run.why), failed ? "bad" : ""]]} />
      {hasBreakdown ? <><div class="strip">
        {parts.flatMap((p, i) => [modelMs(p) ? <i class="m" title={`${i + 1} · model · ${ms(modelMs(p))}`} style={{ width: `${(modelMs(p) / total) * scale * 100}%` }} /> : null, ...p.calls.filter((c) => own(c)).map((c) => <i class={callBad(c) ? "bad" : "c"} title={`${targetOf(c)} · ${ms(own(c))}`} style={{ width: `${(own(c) / total) * scale * 100}%` }} />)])}
        {waiting ? <i class="w" style={{ width: "20%" }}>{ago(t - waitFrom)}</i> : waited ? <i class="w" style={{ width: "20%" }}>{ms(waited)}</i> : null}
      </div>
      <div class="legend">{model > 0 ? <span class="m">Model<b>{ms(model)}</b></span> : null}{acts > 0 ? <span class="c">Calls<b>{ms(acts)}</b></span> : null}{waiting ? <span class="w">Waiting on you<b>{ago(t - waitFrom)}</b></span> : waited ? <span class="w">Waited on you<b>{ms(waited)}</b></span> : null}</div></> : null}
    </header>
    <div class="rbody">
      <div class="rmain" key={`${workspace}/${run.run_id}`}>
        {waiting && pending.filter((waited) => waited.request.kind === "setup").map((waited) => <section class="run-result" key={waited.address}><SetupWait workspace={workspace} run={id} waited={waited} /></section>)}
        <RunAsked view={view} workspace={workspace} loop={loop} asks={asks} go={go} />
        {view.result !== undefined && view.result !== null && <RunResult value={view.result} workspace={workspace} />}
        {view.result_too_large && <section class="run-result"><header><h2>Result</h2></header><p>The result is saved in the run record. It is too large to show here.</p></section>}
        <div class="rounds">
          {parts.map((p, i) => {
            const use = usageOf(p), wait = p.calls.some(callWait) && waiting, last = lastPart.get(p.step.address) === p;
            const modelTime = modelMs(p), started = instant(p.step.started), ended = p.step.ended && instant(p.step.ended.at);
            const stepTime = ended == null ? null : recordedDuration(started, ended);
            const time = p.round == null ? stepTime : modelTime > 0 ? modelTime : null;
            const status = stepStatus(p.step, !!sealed, wait);
            // A call nested under another, with what the person answered it.
            const nested = (c: Call) => [<CallRow c={c} live={!sealed} />, answersAt(c.address).map(said)];
            return <RunPart key={`${p.step.address}/${p.step.attempt}/${p.round ?? 0}`} active={i + 1 === pick} wait={wait}
              opened={p.round != null || p.calls.length > 0}
              pick={() => { ui.run.round.value = i + 1; }}
              heading={<><span class="rn">{i + 1}</span><code>{p.step.step}</code><span class="round-meta">
                {p.round == null ? <em>{status}</em> : null}
                {time != null ? <em>{ms(time)}</em> : ended != null && p.round == null ? <em>Timing unavailable</em> : null}
                {use.inp ? <em class="round-tokens">{`${tok(use.inp)} in · ${tok(use.out)} out`}</em> : null}
              </span></>}>
              {p.round == null ? <Facts rows={[["Status", status], (ended == null || stepTime != null) && ["Started", when(started, t)],
                ended != null && ["Ended", when(ended, t)], p.step.ended?.reason && ["Reason", inline(p.step.ended.reason)]]} /> : null}
              {p.mc.map((mc) => (mc.text?.trim() ? <div class="text"><Said text={mc.text} /></div> : null))}
              <ol class="trail">{p.calls.map((c) => { const given = answersAt(c.address); return [<CallRow c={c} live={!sealed} />, i + 1 === pick && !(c.target.kind === "ask" && given.length) ? <Result key={c.address} c={c} workspace={workspace} /> : null, given.map(said), <Nested under={under} address={c.address} row={nested} heading={nativeChild} />]; })}
                {last ? [<Nested under={under} address={p.step.address} row={nested} heading={nativeChild} />, answersOf(p.step.address).map(said)] : null}</ol>
              {wait ? <Btn cls="go" onClick={() => go()}>{`${KIND[pending[0].request.kind]} · ${pending.length}`}<Icon name="arrow" /></Btn> : null}
            </RunPart>;
          })}
          {view.findings?.length ? <div class="finds"><h3>Worth a look<b>{view.findings.length}</b></h3>{view.findings.map((f) => <p>{finding(f)}</p>)}</div> : null}
        </div>
      </div>
      <aside class="sent">
        {parts.some((p) => p.mc.length) ? <Block label={round?.mc.length ? `Sent to the model · ${round.step.step}${round.round != null ? ` · round ${round.round}` : ""}` : "Sent to the model"}>{sent ? [
          <div class="stack">{Object.entries(sent).filter(([, n]) => n).map(([part, n]) => <i class={PART_CLASS[part] ?? part} style={{ width: `${(n / sentTotal) * 100}%` }} title={PART[part] ?? part} />)}</div>,
          <ul class="parts">{Object.entries(sent).filter(([, n]) => n).map(([part, n]) => <li><i class={PART_CLASS[part] ?? part} /><span>{PART[part] ?? part}</span><b>{num(n)}</b><em>{`${Math.round((n / sentTotal) * 100)}%`}</em></li>)}</ul>,
          <Facts rows={[["Bytes", num(sentTotal)], ["Tokens in", num(roundUse.inp)], ["Cached", num(roundUse.cached)], ["Tokens out", num(roundUse.out)]]} />,
        ] : <p class="dim">–</p>}</Block> : null}
        <Block label="Receipt"><Facts rows={[["Run", <code>{run.run_id}</code>], ["State", run.state], ["Receipt", <code>{run.receipt_id ?? "–"}</code>]]} /></Block>
      </aside>
    </div>
  </section>;
}

/** Open a step's own record without changing which details another header keeps open. */
function RunPart({ active, wait, opened, pick, heading, children }: {
  readonly active: boolean; readonly wait: boolean; readonly opened: boolean; readonly pick: () => void;
  readonly heading: ComponentChildren; readonly children: ComponentChildren;
}) {
  const [open, setOpen] = useState(opened), id = useId();
  return <article class={`round${active ? " on" : ""}${wait ? " wait" : ""}`}>
    <header><button type="button" class="round-head" aria-expanded={open} aria-controls={id} onClick={() => {
      setOpen(!open);
      pick();
    }}>{heading}<Icon name="chevron" /></button></header>
    <div class="round-body" id={id} hidden={!open}>{open ? children : null}</div>
  </article>;
}

/** Where a run belongs, as its page's head leads back: Talk to runx, or Loops and its loop, or Skills. */
function Crumbs({ workspace, loop, home, children }: { readonly workspace: string; readonly loop?: string; readonly home: "talk" | "loops" | "skills"; readonly children?: ComponentChildren }) {
  return <div class="crumbs">{home === "talk" ? <a class="crumb" href="#talk">{TALK}</a>
    : <><a class="crumb" href={`#${home}`}>{home === "loops" ? "Loops" : "Skills"}</a>{loop && <a class="crumb" href={loopHref(workspace, loop)}>{loop}</a>}</>}{children}</div>;
}

/** A run's page while its record is read: the page as it will stand, with what the wake that started it already says,
    its loop and when, and quiet bars where the rest goes. A run the app holds no wake of waits with bars alone. */
function RunReading({ workspace, id }: { readonly workspace: string; readonly id: string }) {
  const { now } = useApp(), { homeOf } = useCore(), month = useKeptMonth();
  const lane = month?.lanes.find((l) => l.workspace === workspace && l.wakes.some((w) => w.run === id)), wake = lane?.wakes.find((w) => w.run === id);
  return <section class="page run reading" aria-busy="true">
    <header class="rhead">
      {wake && lane ? <Crumbs workspace={workspace} loop={lane.name} home={homeOf(workspace, lane.name)}><span class="crumb line">{when(instant(wake.started), now.value)}</span></Crumbs> : <div class="crumbs"><Reading w="9em" /></div>}
      <div class="rt">{lane ? <LoopTile workspace={workspace} name={lane.name} cls="xl" /> : <Reading cls="tile xl" w="" />}<h1><Reading w="10em" /></h1></div>
      <div class="facts"><Reading w="min(36em, 100%)" /></div>
      <div class="strip" />
      <div class="legend"><Reading w="15em" /></div>
    </header>
    <div class="rbody"><div class="rounds" /><aside class="sent" /></div>
  </section>;
}

/** What the run asked of a person: each request Today holds as waiting on them, which leads to it there, where it's
    answered; and each answer the run was given, a row that opens to what was asked as it was answered, with the words
    that came with the answer. Whether a wait is the person's is Today's to say: one that's the driver's, a call it
    will try again by itself, is among the run's rounds and not here. */
function RunAsked({ view, workspace, loop, asks, go }: { readonly view: RunView; readonly workspace: string; readonly loop?: string; readonly asks?: WaitingRun; readonly go: (sel: string) => void }) {
  const { now } = useApp(), t = now.value;
  const waits = view.run.state === "sealed" ? [] : (asks?.requests ?? []).filter((q) => q.waited.request.kind !== "setup"), answers = view.answers ?? [];
  if (!waits.length && !answers.length) return null;
  return <section class="run-result run-asked" aria-label="What it asked">
    <header><h2>What it asked<span class="count">{waits.length + answers.length}</span></h2></header>
    <ol class="rd-rows">
      {waits.map((q) => <li class="rd-row wait" key={q.waited.address}><button type="button" class="rd-head" onClick={() => go(qid(asks!, q))}>
        <i class="rd-n"><Icon name="proposal" /></i>
        <span class="rd-what"><span class="rd-title">{inline(titleOf(q.waited.request, q.trail))}</span><span class="rd-says"><span><b>{`${kindOf(q.waited.request)}, waiting on you`}</b></span><span>{`since ${when(instant(q.since), t)}`}</span></span></span>
        <Icon name="arrow" />
      </button></li>)}
      {answers.map((answer) => <AskedRow key={`${answer.address}@${answer.at}`} answer={answer} workspace={workspace} loop={loop} run={view.run.run_id} />)}
    </ol>
  </section>;
}

/** One answer the run was given. */
function AskedRow({ answer, workspace, loop, run }: { readonly answer: Answer; readonly workspace: string; readonly loop?: string; readonly run: string }) {
  const { now } = useApp(), [open, setOpen] = useState(false), r = answer.request, words = answerWords(answer);
  const no = answer.said === "declined" || answer.said === "not sent again", redo = answer.said === "changes asked";
  // What was asked opens where the run kept it; a setup or a turn handed to a host has nothing more to show.
  const opens = !!r && (r.kind === "approval" || r.kind === "input" || r.kind === "retry" || r.kind === "purchase");
  const head = <>
    <i class={`rd-n ${redo ? "redo" : no ? "no" : "yes"}`}><Icon name={redo ? "proposal" : no ? "cross" : "check"} /></i>
    <span class="rd-what"><span class="rd-title">{inline(words.title)}</span><span class="rd-says"><span><b>{words.said}</b></span><span>{`${words.who}, ${when(instant(answer.at), now.value)}`}</span></span></span>
  </>;
  return <li class={`rd-row${open ? " open" : ""}`}>
    {opens ? <button type="button" class="rd-head" aria-expanded={open} onClick={() => setOpen(!open)}>{head}<Icon name="chevron" /></button> : <div class="rd-head">{head}</div>}
    {open && r ? <div class="rd-body asked-as"><AnsweredExhibit r={r} value={answer.value} rkey={`r:${run}/${answer.address}`} at={{ workspace, loop }} /><AnswerWords value={answer.value} mine={words.who === "you"} /></div> : null}
  </li>;
}

/** What the run returned, as runx recorded it when it sealed the run: read by its parts, each one a step away, with
    the exact JSON to download. */
function RunResult({ value, workspace }: { readonly value: unknown; readonly workspace: string }) {
  const parts = partsOf(value);
  function openPart(id: string) {
    const part = document.getElementById(id);
    part?.querySelector<HTMLButtonElement>(':scope > button.rd-head[aria-expanded="false"]')?.click();
    part?.scrollIntoView({ block: "start" });
  }
  function download() {
    const url = URL.createObjectURL(new Blob([JSON.stringify(value, null, 2)], { type: "application/json" }));
    const link = document.createElement("a");
    link.href = url;
    link.download = "run-result.json";
    link.click();
    setTimeout(() => URL.revokeObjectURL(url), 0);
  }
  return <section class="run-result" aria-label="Result">
    <header><h2>Result</h2>
      {parts.length > 1 ? <nav class="rd-jump" aria-label="Parts of the result">{parts.map((part) => <button type="button" onClick={() => openPart(part.id)}>{part.label}{part.count != null ? <i>{part.count}</i> : null}</button>)}</nav> : null}
      <Btn cls="sm" onClick={download}>Download JSON</Btn></header>
    <ResultReader value={value} workspace={workspace} anchored />
  </section>;
}
