/* A loop's runs across a span of time, as marks: the same drawing on every
   screen. A mark says what it is on hover, and opens it in Today on a click;
   the run picked in Today stays marked wherever it's drawn. */
import { signal } from "@preact/signals";
import { useLayoutEffect, useRef } from "preact/hooks";

import { type Runx, useApp, useCore } from "../store/app.js";
import type { ScheduleLane, WaitingProposal, WaitingRequest, WaitingRun, Wake } from "../runx/views.js";
import { pickToday } from "../store/ui.js";
import { KIND, OUTCOME, SAID } from "./labels.js";
import { live, outcomeOf, proposalTitle, wakeClass, whyOf, wokenWords } from "./runs.js";
import { ago, clock, DAY, dayAfter, dayLabel, dayStart, instant, took, tok, when } from "./time.js";
import { inline } from "./inline.js";

/** What a mark is. */
export type Tip = {
  readonly lane?: ScheduleLane; readonly wake?: Wake;
  readonly coming?: { readonly at: string; readonly what: string; readonly name: string; readonly workspace: string };
  readonly answer?: { readonly at: string; readonly said: string; readonly n: number };
  readonly proposal?: WaitingProposal;
  readonly couldnt?: { readonly at: string; readonly why: string; readonly name: string };
};

/** The mark under the pointer, and where it is. */
const hovered = signal<{ readonly tip: Tip; readonly box: DOMRect } | null>(null);

/** A request's id in Today's list. */
export const qid = (run: WaitingRun, q: WaitingRequest) => `q:${run.run}/${q.waited.address}`;
/** What Today picks for a run that waits: its one request, or its group. */
export const waitingSel = (run: WaitingRun) => (run.requests.length > 1 ? `g:${run.run}` : qid(run, run.requests[0]));
/** A wake to come as Today picks it: by its loop, from its mark on the chart. */
export const comingSel = (workspace: string, loop: string) => `n:${workspace}/${loop}`;
/** The run a Today pick names, if it names one. */
export const pickedRun = (sel: string | null) => (sel?.startsWith("r:") || sel?.startsWith("g:") ? sel.slice(2) : sel?.startsWith("q:") ? sel.slice(2).split("/")[0] : null);

export function Track({ lane, d0, d1, cls = "", marked = false }: { readonly lane: ScheduleLane | undefined; readonly d0: number; readonly d1: number; readonly cls?: string; readonly marked?: boolean }) {
  const { now, ui } = useApp(), { today } = useCore();
  if (!lane) return <div class={`track ${cls}`} />;
  const t = now.value, span = d1 - d0, sel = marked ? pickedRun(ui.today.sel.value) : null;
  const x = (m: number) => `${(((m - d0) / span) * 100).toFixed(3)}%`;
  // A mark opens what it is in Today: a run, what it waits on, a wake to come, or the person's own answer, which is in
  // their history, read back to its day.
  const open = (tip: Tip) => {
    const waiting = tip.wake ? today?.waiting.find((w) => w.run === tip.wake!.run) : undefined;
    const sel = tip.proposal ? `p:${tip.proposal.proposal.id}` : waiting ? waitingSel(waiting) : tip.wake ? `r:${tip.wake.run}` : tip.coming ? comingSel(tip.coming.workspace, tip.coming.name) : tip.answer ? `a:${tip.answer.at}` : null;
    if (sel) pickToday(ui, sel, tip.answer ? Math.ceil((dayAfter(dayStart(t), 1) - instant(tip.answer.at)) / DAY) : 0);
    hovered.value = null;
    if (location.hash && location.hash !== "#today") location.hash = "#today";
  };
  const marks: preact.JSX.Element[] = [];
  const mark = (kind: string, from: number, to: number | null, tip: Tip) => {
    if (to == null ? from < d0 || from >= d1 : to < d0 || from >= d1) return;
    if (to != null) { from = Math.max(from, d0); to = Math.min(to, d1); }
    const width = to == null ? undefined : `${((Math.max(to - from, 0) / span) * 100).toFixed(3)}%`;
    marks.push(<i class={`mk ${kind}${tip.wake && tip.wake.run === sel ? " sel" : ""}`} style={{ left: x(from), width }} data-run={tip.wake?.run}
      onMouseEnter={(event) => { hovered.value = { tip, box: (event.currentTarget as Element).getBoundingClientRect() }; }}
      onMouseLeave={() => { hovered.value = null; }}
      onClick={(event) => { event.preventDefault(); open(tip); }} />);
  };
  if (live(lane.state)) for (const coming of lane.coming ?? []) mark("sched", instant(coming.at), null, { coming: { ...coming, name: lane.name, workspace: lane.workspace } });
  if (lane.listens && t < d1) marks.push(<i class="listen" style={{ left: x(Math.max(t, d0)) }} />);
  for (const wake of lane.wakes) {
    const start = instant(wake.started), end = wake.ended ? instant(wake.ended.at) : t;
    if (start >= d1 || end < d0) continue;
    const tip = { lane, wake };
    if (wake.late) mark("lead", instant(wake.late.due), start, tip);
    if (wake.open === "person" && wake.waiting_since) { mark("done", start, instant(wake.waiting_since), tip); mark("wait", instant(wake.waiting_since), t, tip); }
    else if (wake.waited?.length) {
      let from = start;
      for (const waited of wake.waited) { mark("done", from, instant(waited.from), tip); mark("waited", instant(waited.from), instant(waited.until), tip); from = instant(waited.until); }
      if (end > from) mark(wakeClass(wake) === "running" ? "running" : outcomeOf(wake.ended?.ending), from, end, tip);
    } else mark(wakeClass(wake), start, end, tip);
  }
  for (const couldnt of lane.couldnt ?? []) mark("couldnt_run", instant(couldnt.at), instant(couldnt.at), { couldnt: { ...couldnt, name: lane.name } });
  const answers = new Map<string, { at: string; said: string; n: number }>();
  for (const answer of lane.answers ?? []) { const key = `${answer.at}|${answer.said}`; const got = answers.get(key); if (got) got.n++; else answers.set(key, { at: answer.at, said: answer.said, n: 1 }); }
  for (const answer of answers.values()) mark("you", instant(answer.at), null, { answer });
  for (const proposal of today?.proposals ?? []) if (proposal.workspace === lane.workspace && proposal.loop === lane.name) mark("flag", instant(proposal.proposal.at), null, { proposal });
  return <div class={`track ${cls}`}>{marks}</div>;
}

/** A lane's last days, one cell a day, coloured by the worst of what ran. */
export function History({ lane, days = 14 }: { readonly lane: ScheduleLane | undefined; readonly days?: number }) {
  const { now } = useApp(), t = now.value;
  return <div class="hist">{Array.from({ length: days }, (_, i) => {
    const d0 = dayAfter(t, i - days + 1), d1 = dayAfter(d0, 1);
    const wakes = (lane?.wakes ?? []).filter((wake) => instant(wake.started) >= d0 && instant(wake.started) < d1), couldnt = (lane?.couldnt ?? []).filter((c) => instant(c.at) >= d0 && instant(c.at) < d1);
    const classes = wakes.map(wakeClass), n = wakes.length + couldnt.length;
    const worst = couldnt.length || classes.some((c) => c === "failed" || c === "couldnt_run") ? "failed" : classes.includes("waiting") ? "wait" : n ? "done" : "none";
    return <i class={worst} title={`${dayLabel(d0)} · ${n}`} style={{ "--a": n ? Math.min(1, 0.4 + n / 12) : undefined }} />;
  })}</div>;
}

/** Model use across a span: each wake's tokens in its bucket, drawn as bars, and how many runs called the model. */
export function Usage({ wakes, d0, d1, n, fold = (t: number) => t }: { readonly wakes: readonly Wake[]; readonly d0: number; readonly d1: number; readonly n: number; readonly fold?: (t: number) => number }) {
  const use = new Array<number>(n).fill(0);
  let inp = 0, out = 0, called = 0;
  for (const wake of wakes) {
    const t = instant(wake.started);
    if (!wake.usage || t < d0 || t >= d1) continue;
    use[Math.min(n - 1, Math.floor(fold(t) * n))] += wake.usage.tokens.input_tokens + wake.usage.tokens.output_tokens;
    inp += wake.usage.tokens.input_tokens; out += wake.usage.tokens.output_tokens; called++;
  }
  const top = Math.max(1, ...use);
  return <div class="lane use">
    <span class="ll"><b>Model<i>{called === 1 ? "1 run" : `${called} runs`}</i></b><em>{`${tok(inp)} in · ${tok(out)} out`}</em></span>
    <div class="track"><svg class="area" viewBox={`0 0 ${n} 100`} preserveAspectRatio="none">{use.map((v, i) => (v ? <rect x={i + 0.12} y={100 - (v / top) * 100} width={0.76} height={(v / top) * 100} /> : null))}</svg></div>
  </div>;
}

/** What the mark under the pointer is, beside it, inside the window. */
export function TipLayer() {
  const { now } = useApp(), { nameOf } = useCore(), ref = useRef<HTMLDivElement>(null), shown = hovered.value;
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el || !shown) return;
    const box = shown.box;
    el.style.left = `${Math.min(Math.max(8, box.left + box.width / 2 - el.offsetWidth / 2), innerWidth - el.offsetWidth - 8)}px`;
    el.style.top = `${box.top - el.offsetHeight - 8 < 8 ? box.bottom + 8 : box.top - el.offsetHeight - 8}px`;
  });
  return <div id="tip" ref={ref} class={shown ? "on" : ""}>{shown && tipOf(shown.tip, now.value, nameOf)}</div>;
}

function tipOf(tip: Tip, t: number, nameOf: Runx["nameOf"]) {
  if (tip.wake && tip.lane) {
    const wake = tip.wake, cls = wakeClass(wake), start = instant(wake.started), end = wake.ended ? instant(wake.ended.at) : null, why = whyOf(wake.ended?.ending);
    return [
      <b>{nameOf(tip.lane.workspace, tip.lane.name)}<span>{tip.lane.calls}</span></b>,
      wake.line && <div class="line">{inline(wake.line)}</div>,
      <div>{`${clock(start)}${end && clock(end) !== clock(start) ? ` to ${clock(end)}` : ""} · ${wokenWords(wake.woken_by)}`}</div>,
      wake.late && <div class="late">{`due ${clock(instant(wake.late.due))}${wake.late.away ? ` · runx was off until ${clock(instant(wake.late.away.until))}` : ""}`}</div>,
      <div class={cls}>{OUTCOME[cls]}{cls === "waiting" && wake.waiting_since ? ` · ${ago(t - instant(wake.waiting_since))}` : end ? ` · ${took((end - start) / 1000)}` : ""}</div>,
      why && <div class="bad">{inline(why)}</div>,
      wake.usage && <div class="dim">{`${tok(wake.usage.tokens.input_tokens)} in · ${tok(wake.usage.tokens.output_tokens)} out`}</div>,
    ];
  }
  if (tip.coming) return [<b>{tip.coming.name}</b>, <div>{`${when(instant(tip.coming.at), t)} · ${tip.coming.what}`}</div>];
  if (tip.couldnt) return [<b>{tip.couldnt.name}<span>{clock(instant(tip.couldnt.at))}</span></b>, <div class="couldnt_run">{OUTCOME.couldnt_run}</div>, <div class="bad">{inline(tip.couldnt.why)}</div>];
  if (tip.answer) return [<b>You<span>{clock(instant(tip.answer.at))}</span></b>, <div>{SAID[tip.answer.said] ?? tip.answer.said}{tip.answer.n > 1 ? ` ×${tip.answer.n}` : ""}</div>];
  if (tip.proposal) return [<b>{KIND.proposal}<span>{clock(instant(tip.proposal.proposal.at))}</span></b>, <div>{proposalTitle(tip.proposal.loop, tip.proposal.proposal.proposal)}</div>, <div class="waiting">Waits on you</div>];
  return null;
}
