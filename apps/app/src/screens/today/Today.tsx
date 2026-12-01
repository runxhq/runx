/* Today: the day's runs across every loop above, and below, what waits on
   the person, what's wrong, what runs told them and what's next, with the
   item picked beside it. What they decided is their history, a press away
   beside the list's heading: each decision with what they said and how its
   run stands since, by day. A runx with no loops yet offers the skills that
   ship one. */
import type { ComponentChildren, RefObject } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";

import { useApp, useCore } from "../../store/app.js";
import type { Count } from "../../store/ui.js";
import type { ScheduleLane, Stranded, TodayView } from "../../runx/views.js";
import { Icon } from "../../ui/icons.js";
import { Btn, Chip, Seg, Unread } from "../../ui/kit.js";
import { ASKS, MANY, OUTCOME, STATE, UNREADY } from "../../ui/labels.js";
import { comingSel, Track, Usage } from "../../ui/marks.js";
import { proposalTitle, runHref, skillOf, wakeClass, wakeWord } from "../../ui/runs.js";
import { useMonth, useSchedule } from "../../ui/schedule.js";
import { LoopName, LoopTile, SkillTile } from "../../ui/tiles.js";
import { wakeLine } from "../../ui/wakes.js";
import { ago, clock, dayAfter, dayDate, dayLabel, dayStart, hour, instant, longDay, monthName, shortDay, when } from "../../ui/time.js";
import { behind } from "../../store/views.js";
import { useHistory } from "./history.js";
import { Inspector, isGoing, leaving } from "./Inspector.js";
import { asked, askedChanges, asks, changedFields, counted, decidedOf, decidedText, exhibitOf, loopsOf, noticesOf, rowText, runOf, saidNo, setupConnectors, todayItems, unreadyTitle, waits, wentWrong, type DecidedItem, type Item, type Listed } from "./requests.js";
import { SetupMarks } from "../../ui/connector.js";
import { inline } from "../../ui/inline.js";

type Range = "6h" | "day" | "week" | "month";

/** The span of time the chart shows: a kind of range, stepped earlier or later. */
function spanOf(range: string, at: number, t: number): [number, number] {
  const d0 = dayStart(t);
  if (range === "6h") { const hour = new Date(t - 4 * 3600000); hour.setMinutes(0, 0, 0); const start = hour.getTime() + at * 6 * 3600000; return [start, start + 6 * 3600000]; }
  if (range === "week") return [dayAfter(d0, 7 * at - 3), dayAfter(d0, 7 * at + 4)];
  if (range === "month") return [dayAfter(d0, 28 * at - 24), dayAfter(d0, 28 * at + 4)];
  return [dayAfter(d0, at), dayAfter(d0, at + 1)];
}
function spanLabel(range: string, d0: number, d1: number) {
  const from = new Date(d0), to = new Date(d1 - 1), day = longDay(d0);
  if (range === "day") return day;
  if (range === "6h") return `${day}, ${clock(d0)} to ${clock(d1)}`;
  return from.getMonth() === to.getMonth() ? `${from.getDate()} to ${to.getDate()} ${monthName(d1 - 1)}` : `${shortDay(d0)} to ${shortDay(d1 - 1)}`;
}
/* The title keeps the width of its widest neighbour, three steps either way, so the arrows
   beside it stay under the pointer while the date changes. */
let measure: CanvasRenderingContext2D | null = null;
function titleWidth(range: string, at: number, t: number) {
  if (typeof document === "undefined") return 0;
  measure ??= document.createElement("canvas").getContext("2d")!;
  measure.font = '600 19px "Geist", system-ui, sans-serif';
  (measure as CanvasRenderingContext2D & { letterSpacing: string }).letterSpacing = "-0.456px";
  let widest = 0;
  for (let k = -3; k <= 3; k++) widest = Math.max(widest, measure.measureText(spanLabel(range, ...spanOf(range, at + k, t)).replace(/\d/g, "0")).width);
  return Math.ceil(widest) + 1;
}

/** What the day is narrowed to: one of its counts, the loops its rows are of, and the press that narrows or lets back. */
type Narrowed = { readonly only: Count | null; readonly loops: ReadonlySet<string> | null; readonly narrow: (count: Count) => void };

function Timeline({ today, only, loops: among, narrow }: { readonly today: TodayView } & Narrowed) {
  const { now, ui } = useApp(), t = now.value, range = ui.today.range.value, at = ui.today.at.value;
  const [d0, d1] = spanOf(range, at, t), width = d1 - d0;
  // While a span is read, its loops are drawn by name with nothing on them, and the model's use isn't counted: a
  // span not yet read isn't a span where nothing ran.
  const { loops, hrefOf } = useCore(), read = useSchedule(d0, d1);
  const every = read?.lanes ?? loops.map((loop): ScheduleLane => ({ name: loop.name, workspace: loop.workspace, calls: loop.calls, state: loop.state, listens: false, wakes: [] }));
  // A count that names no loop, a store that can't be read, narrows the list alone.
  const narrowed = among?.size ? every.filter((lane) => among.has(`${lane.workspace}/${lane.name}`)) : every;
  // A loop that isn't running and has nothing in the span is folded into one line under the rest: the span shows
  // what ran and what's due, and Loops lists the others.
  const idle = (lane: ScheduleLane) => (lane.state === "new" || lane.state === "stopped") && !lane.wakes.length;
  const lanes = among?.size ? narrowed : narrowed.filter((lane) => !idle(lane)), folded = narrowed.length - lanes.length;
  const x = (m: number) => `${((m - d0) / width) * 100}%`;
  const ruler: preact.JSX.Element[] = [];
  if (range === "6h") for (let m = d0; m < d1; m += 3600000) ruler.push(<span style={{ left: x(m) }}>{clock(m)}</span>);
  else if (range === "day") for (let h = 0; h < 24; h += 3) ruler.push(<span style={{ left: `${(h / 24) * 100}%` }}>{hour(h)}</span>);
  else if (range === "week") for (let m = d0; m < d1; m = dayAfter(m, 1)) ruler.push(<span class={dayStart(m) === dayStart(t) ? "today" : ""} style={{ left: x(m) }}>{dayLabel(m)}</span>);
  else for (let m = d0; m < d1; m = dayAfter(m, 7)) ruler.push(<span style={{ left: x(m) }}>{shortDay(m)}</span>);
  const p = (t - d0) / width, step = (by: number) => () => { ui.today.at.value += by; };
  // A count is there while it counts something, and it's a press: the day narrowed to what it counts, and let back.
  const tally = (count: Count, label: string, cls = "") => (today.tally[count] ? <button type="button" class={`${cls}${only === count ? " on" : ""}`} aria-pressed={only === count} onClick={() => narrow(count)}><b>{today.tally[count]}</b>{label}</button> : null);
  return <div class={`tl ${range === "week" || range === "month" ? "week" : "day"}${lanes.length > 12 ? " dense" : ""}`} style={{ "--p": Math.min(1, Math.max(0, p)), "--n": ({ "6h": 6, day: 8, week: 7, month: 4 } as Record<string, number>)[range] }}>
    <div class="dayline">
      <h1 style={{ minWidth: `${titleWidth(range, at, t)}px` }}>{spanLabel(range, d0, d1)}</h1>
      <div class="step"><button type="button" aria-label="Earlier" title="Earlier (←)" onClick={step(-1)}><Icon name="arrow" /></button><button type="button" aria-label="Later" title="Later (→)" onClick={step(1)}><Icon name="arrow" /></button></div>
      {at ? <button type="button" class="back" onClick={() => { ui.today.at.value = 0; }}>Now</button> : null}
      <div class="tally">
        {tally("waiting", "waiting on you", "you")}{tally("running", "running", "live")}{tally("unready", "not ready", "bad")}
        {tally("failing", "failing", "bad")}{tally("overdue", "overdue", "late")}{tally("ran", "ran")}
      </div>
      <Seg<Range> options={[["6h", "6 hours"], ["day", "Day"], ["week", "Week"], ["month", "4 weeks"]]} value={range as Range} pick={(value) => { ui.today.range.value = value; ui.today.at.value = 0; }} />
    </div>
    <div class="chart">
      <div class="tl-head"><span class="ll" /><div class="ruler">{ruler}</div></div>
      <div class="lanes">{lanes.map((lane) => <div class="lane">
        <a class="ll" href={hrefOf(lane.workspace, lane.name)}><LoopTile workspace={lane.workspace} name={lane.name} /><LoopName workspace={lane.workspace} name={lane.name} />{lane.wakes.some((w) => wakeClass(w) === "running") ? <i class="dot live" /> : null}{lane.state === "running" ? null : <Chip text={STATE[lane.state]} cls={lane.state} />}</a>
        <Track lane={lane} d0={d0} d1={d1} marked />
      </div>)}{folded ? <div class="lane fold"><a class="ll" href="#loops">{folded === 1 ? "1 loop isn't running" : `${folded} loops aren't running`}</a></div> : null}</div>
      {read ? <Usage wakes={lanes.flatMap((lane) => lane.wakes)} d0={d0} d1={d1} n={({ "6h": 72, day: 96, week: 168, month: 336 } as Record<string, number>)[range]} fold={(m) => (m - d0) / width} /> : null}
      {p < 1 ? <i class="future" /> : null}{p >= 0 && p <= 1 ? <i class="now"><b>{clock(t)}</b></i> : null}
    </div>
  </div>;
}

/** A row of Today's list. What asks something of the person is a row with its mark, what it is and how long it has
    waited. What a run told them asks nothing: it's a line, the loop it's of and then when. */
function Row({ item }: { readonly item: Listed }) {
  const { now, ui } = useApp(), t = now.value;
  const on = ui.today.sel.value === item.id, pick = () => { ui.today.sel.value = item.id; ui.picked.value = true; };
  if (item.type === "changed" || item.type === "run") {
    const line = item.type === "run" ? { workspace: item.lane.workspace, loop: item.lane.name, at: item.wake.started, text: wakeLine(item.wake) ?? OUTCOME[wakeWord(item.wake)] ?? OUTCOME[wakeClass(item.wake)] } : item.c;
    return <button type="button" class={`row line${on ? " on" : ""}`} data-id={item.id} onClick={pick}>
      <LoopTile workspace={line.workspace} name={line.loop} /><LoopName workspace={line.workspace} name={line.loop} /><em>{inline(line.text)}</em><time>{when(instant(line.at), t)}</time>
    </button>;
  }
  // A loop's name, as its title or under its time, is drawn as the person knows it: a code name, or Talk to runx.
  const { nameOf } = useCore(), loopName = (workspace: string, name: string, tag?: "em") => <LoopName workspace={workspace} name={name} tag={tag} />;
  let ic: preact.JSX.Element, title: preact.JSX.Element, sub: ComponentChildren, right: string, under: preact.JSX.Element | string | null | undefined = null, cls: string = item.type;
  if (item.type === "group") { const run = item.run; ic = <LoopTile workspace={run.workspace} name={run.loop ?? skillOf(run.skill)} />; title = run.loop ? loopName(run.workspace, run.loop) : <b class="nm">{run.skill}</b>; const kind = exhibitOf(run.requests[0].waited.request); sub = `${ASKS[kind]} ${run.requests.length} ${MANY[kind]} · ${run.skill}#${run.method}`; right = ago(t - instant(run.requests[0].since)); }
  else if (item.type === "request") { const r = item.q.waited.request, [words, what] = rowText(r, !!item.group, item.q.trail); const named = setupConnectors(r); ic = named.length ? <span class="ri cri"><SetupMarks names={named} /></span> : <span class="ri"><Icon name={exhibitOf(r)} /></span>; title = <b>{words}</b>; sub = what; right = ago(t - instant(item.q.since)); under = item.group || !item.run.loop ? null : loopName(item.run.workspace, item.run.loop, "em"); cls = `request ${exhibitOf(r)}${item.group ? " child" : ""}`; }
  else if (item.type === "proposal") { const p = item.p, pr = p.proposal.proposal; ic = <span class="ri"><Icon name="proposal" /></span>; title = <b>{proposalTitle(p.loop, pr)}</b>; sub = [ASKS.proposal, pr.kind === "new_loop" ? `from ${nameOf(p.workspace, p.loop)}` : changedFields(p).join(", ")].filter(Boolean).join(" · "); right = ago(t - instant(p.proposal.at)); cls = "request proposal"; }
  else if (item.type === "decided") { const d = item.d, no = saidNo(d), [words, what] = decidedText(d); ic = <span class="ri"><Icon name={askedChanges(d) ? "proposal" : no ? "cross" : "check"} /></span>; title = <b>{words}</b>; sub = what; right = clock(instant(d.at)); under = d.loop ? loopName(d.workspace, d.loop, "em") : null; cls = `decided${no ? " no" : ""}${wentWrong(d) ? " bad" : ""}${d.what.kind === "answer" && d.what.after.as === "running" ? " live" : ""}`; }
  else if (item.type === "unready") { const u = item.u, n = u.loops.length; ic = <span class="ri"><Icon name="failing" /></span>; title = <b>{unreadyTitle(u)}</b>; sub = inline(u.why); right = UNREADY[u.what]; under = !n ? null : n === 1 ? "1 loop" : `${n} loops`; cls = "failing"; }
  else if (item.type === "failing") { ic = <span class="ri"><Icon name="failing" /></span>; title = loopName(item.f.workspace, item.f.loop); sub = inline(item.f.why); right = `${item.f.in_a_row}×`; under = item.f.paused ? STATE.paused : when(instant(item.f.since), t); }
  else { ic = <span class="ri"><Icon name="overdue" /></span>; title = loopName(item.o.workspace, item.o.loop); sub = inline(item.o.why); right = clock(instant(item.o.due)); under = item.o.queued ? `${item.o.queued}×` : null; }
  const going = isGoing(item.id);
  return <button type="button" class={`row ${cls}${on ? " on" : ""}${going ? " gone" : ""}`} data-id={item.id} onClick={pick}>
    {ic}<span class="rm">{title}{sub && <em>{sub}</em>}</span><span class="rr"><b>{right}</b>{typeof under === "string" ? <em>{under}</em> : under}</span>
  </button>;
}

/** What the person has looked at. Once Changed has been on screen, the day is seen through the `now` of the view
    drawn there, and runx is told so when the person leaves Today or the page goes out of sight: next time, Changed
    holds only what came after. */
function useSeen(today: TodayView) {
  const { commands } = useApp(), ref = useRef<HTMLElement>(null), shown = useRef<string | null>(null), marked = useRef(today.seen_through);
  marked.current = today.seen_through;
  const now = today.now, any = today.changed.length > 0;
  useEffect(() => {
    const el = ref.current;
    if (!el || !any || typeof IntersectionObserver === "undefined") return;
    const watch = new IntersectionObserver((entries) => { if (!document.hidden && entries.some((entry) => entry.isIntersecting)) shown.current = now; });
    watch.observe(el);
    return () => watch.disconnect();
  }, [now, any]);
  useEffect(() => {
    const tell = () => {
      const through = shown.current;
      shown.current = null;
      if (!through || (marked.current && instant(marked.current) >= instant(through))) return;
      commands.attempt("seen", { through }).catch((error: unknown) => commands.toast([error instanceof Error ? error.message : String(error)], true));
    };
    const hidden = () => { if (document.hidden) tell(); };
    document.addEventListener("visibilitychange", hidden);
    return () => { document.removeEventListener("visibilitychange", hidden); tell(); };
  }, []);
  return ref;
}

/** Tells Cloud each notice Today draws while the page is in sight, so nothing the person has seen here is pushed to them. */
function useShown(items: readonly Listed[]) {
  const { notify } = useApp(), notices = [...new Set(items.flatMap(noticesOf))].join(" ");
  useEffect(() => {
    const tell = () => { if (!document.hidden && notices) notify.shown(notices.split(" ")); };
    tell();
    document.addEventListener("visibilitychange", tell);
    return () => document.removeEventListener("visibilitychange", tell);
  }, [notify, notices]);
}

/** The list's heading, which is also where its history is: what waits on the person, and beside it History. */
function Head({ today, first, past }: { readonly today: TodayView; readonly first: Listed | undefined; readonly past: readonly DecidedItem[] }) {
  const { ui } = useApp(), tab = ui.today.tab.value, n = asked(today);
  // Each opens with the pick on something of its own, unless the pick is already there.
  const open = (to: "now" | "history") => () => {
    if (ui.today.tab.peek() === to) return;
    const sel = ui.today.sel.peek(), isPast = !!sel?.startsWith("d:"), into = to === "history" ? past[0] : first;
    ui.today.tab.value = to;
    if (isPast !== (to === "history")) ui.today.sel.value = into?.id ?? null;
  };
  return <header class="lhd" role="tablist">
    <button type="button" role="tab" aria-selected={tab === "now"} class={`${tab === "now" ? "on" : ""}${n ? "" : " none"}`} onClick={open("now")}>Waiting on you<b>{n}</b></button>
    <button type="button" role="tab" aria-selected={tab === "history"} class={`past${tab === "history" ? " on" : ""}`} onClick={open("history")}><Icon name="history" />History{today.decided?.length ? <i>{today.decided.length}</i> : null}</button>
  </header>;
}

function List({ today, items, only }: { readonly today: TodayView; readonly items: readonly Listed[]; readonly only: Count | null }) {
  const { now } = useApp(), seen = useSeen(today);
  useShown(items);
  const sections: [string, (i: Listed) => boolean, number, string?, RefObject<HTMLElement>?][] = [
    ["Not ready", (i) => i.type === "unready", today.unready.length, "bad"],
    ["Failing", (i) => i.type === "failing", today.failing.length, "bad"],
    ["Overdue", (i) => i.type === "overdue", today.overdue.length, "late"],
    // Runs are rows only where the day is narrowed to them.
    [only === "running" ? "Running" : "Ran today", (i) => i.type === "run", items.filter((i) => i.type === "run").length],
    [today.seen_through ? `Told you since ${when(instant(today.seen_through), now.value)}` : "Told you", (i) => i.type === "changed", today.changed.length, undefined, seen],
  ];
  // What waits on the person is the list's own heading, there even at none, and at none it says so in a line. Any
  // other section lists while it holds something: the tally above already says what there is none of.
  const waiting = items.filter(waits);
  const drawn = sections.map(([label, test, n, cls, ref]) => {
    const rows = items.filter(test);
    return rows.length ? <section ref={ref}><h3 class={`sh ${cls ?? ""}`}>{label}<b>{n}</b></h3>{rows.map((item) => <Row key={item.id} item={item} />)}</section> : null;
  });
  // What runs told the person and what an update left behind are the day's news, not their work: they stand apart
  // from it, under it. What wakes next isn't listed: each loop says it beside its name, and the chart draws it.
  const news = [...drawn.slice(4), !only && today.stranded.length ? <Strays runs={today.stranded} /> : null];
  return <>
    {waiting.length ? <section>{waiting.map((item) => <Row key={item.id} item={item} />)}</section> : only || asked(today) ? null : <p class="quiet">Nothing waits on you.</p>}
    {drawn.slice(0, 4)}
    {news.some(Boolean) ? <div class="feed">{news}</div> : null}
  </>;
}

/** History: what the person decided, by day, newest first, and a way to the days before. */
function Past({ past }: { readonly past: readonly DecidedItem[] }) {
  const { now, ui, fixtures } = useApp(), t = now.value, d0 = dayStart(t), back = ui.today.back.value, from = dayAfter(d0, 1 - back);
  const name = (day: number) => (day === d0 ? "Today" : day === dayAfter(d0, -1) ? "Yesterday" : dayDate(day));
  const days = new Map<number, DecidedItem[]>();
  for (const item of past) { const day = dayStart(instant(item.d.at)); days.set(day, [...(days.get(day) ?? []), item]); }
  return <>
    {[...days].map(([day, rows]) => <section><h3 class="sh">{name(day)}<b>{rows.length}</b></h3>{rows.map((item) => <Row key={item.id} item={item} />)}</section>)}
    {past.length ? null : <p class="quiet">{fixtures ? "Nothing decided yet." : `Nothing decided since ${name(from)}.`}</p>}
    {fixtures ? null : <button type="button" class="more" onClick={() => { ui.today.back.value = back + 7; }}>{`Before ${name(from)}`}<Icon name="arrow" /></button>}
  </>;
}

/** Runs an earlier runx started, which this one can't go on with. They are leftovers of an update, seldom there and
    nothing to decide, so one quiet line at the foot of the list, which opens to them, each closed where it stands. */
function Strays({ runs }: { readonly runs: readonly Stranded[] }) {
  const { now, commands } = useApp(), t = now.value, [open, setOpen] = useState(false), [closing, setClosing] = useState<ReadonlySet<string>>(new Set());
  const close = async (s: Stranded) => {
    setClosing((was) => new Set([...was, s.run]));
    if (!(await commands.run("run_close", { workspace: s.workspace, run: s.run }))) setClosing((was) => new Set([...was].filter((run) => run !== s.run)));
  };
  return <section class={`strays${open ? " open" : ""}`}>
    <button type="button" class="sw" aria-expanded={open} onClick={() => setOpen(!open)}>{runs.length === 1 ? "1 run" : `${runs.length} runs`} from before runx updated<Icon name="arrow" /></button>
    {open ? runs.map((s) => <div key={s.run} class={`stray${closing.has(s.run) ? " gone" : ""}`}>
      <LoopTile workspace={s.workspace} name={s.loop ?? skillOf(s.skill)} />
      <a class="rm" href={runHref(s.workspace, s.run)}><b>{s.loop ?? s.skill}</b><em>{`${s.skill}#${s.method}`}</em></a>
      <span class="rr">{ago(t - instant(s.since))}</span>
      <Btn cls="sm" title={s.why} disabled={closing.has(s.run)} onClick={() => void close(s)}>Close</Btn>
    </div>) : null}
  </section>;
}

/** The skills that ship a loop to start from, where Today has no loops yet. */
export function Templates() {
  const { ui } = useApp(), { skills } = useCore(), templates = (skills?.skills ?? []).filter((skill) => skill.template);
  return <div class="start">
    <h3 class="sh">Start a loop<b>{templates.length}</b></h3>
    <div class="tpl">{templates.map((skill) => <button type="button" onClick={() => { ui.sheet.value = { mode: "new", skill: skill.calls, workspace: skill.workspace }; }}>
      <SkillTile name={skill.name} cls="lg" /><b>{skill.name}</b><p>{skill.description ?? ""}</p><div class="ms">{skill.methods.map((m) => <code>{`#${m.name}`}</code>)}<Icon name="arrow" /></div>
    </button>)}</div>
  </div>;
}

export function Today() {
  const { now } = useApp(), { today, loops, served, unread } = useCore(), month = useMonth();
  if (!today) return <Unread title={longDay(now.value)} error={unread.today} cls="today-unread" />;
  return <Day today={today} month={month} bare={served && loops.length === 0} />;
}

function Day({ today, month, bare }: { readonly today: TodayView; readonly month: ReturnType<typeof useMonth>; readonly bare: boolean }) {
  const { now, ui } = useApp(), history = ui.today.tab.value === "history", { past, reading } = useHistory(ui.today.back.value, history), items = todayItems(today), sel = ui.today.sel.value;
  // One of the day's counts, pressed, narrows the day to what it counts: the list to those rows and the chart to their
  // loops. A count gone to none since narrows nothing, and leaving Today lets the day back.
  const only = ui.today.only.value && today.tally[ui.today.only.value] ? ui.today.only.value : null;
  const rowsOf = (count: Count) => counted(count, items, month?.lanes ?? [], now.value), rows = only ? rowsOf(only) : items;
  const narrow = (count: Count) => {
    const to = only === count ? null : count;
    ui.today.only.value = to; ui.today.tab.value = "now";
    // The pick stays where the narrowed list still holds it; else the list makes it again, as when Today opens.
    if (to && !rowsOf(to).some((row) => row.id === sel)) ui.today.sel.value = null;
  };
  useEffect(() => () => { ui.today.only.value = null; }, []);
  // Rows answered stay going until Today is read at where their answer left runx's stores: then what it shows is so.
  const landed = leaving.value.filter((answer) => answer.until && !behind(today.at, answer.until));
  if (landed.length) queueMicrotask(() => { leaving.value = leaving.peek().filter((answer) => !landed.includes(answer)); });
  // A wake to come is picked from its mark on the chart, and shown beside the list without being a row of it.
  const coming = sel?.startsWith("n:") ? today.next.find((e) => comingSel(e.workspace, e.loop) === sel) : undefined;
  let item: Item | undefined = items.find((i) => i.id === sel) ?? past.find((i) => i.id === sel) ?? (coming && sel ? { id: sel, type: "next", e: coming } : undefined);
  // What was picked has been answered: it's in the person's history now, and the pick follows it there. So does a
  // pick that names an answer by its instant, as a mark on the chart does, once the days back to it are read.
  const named = sel?.startsWith("a:") ? sel.slice(2) : null;
  const became = item ? undefined : named ? past.find((i) => i.d.at === named) : decidedOf(past, sel);
  if (became) { item = became; queueMicrotask(() => { if (ui.today.sel.peek() === sel) ui.today.sel.value = became.id; }); }
  // What was picked was answered, and Today doesn't hold its decision: the pick goes to its run, so what the person
  // answered is never swapped for something else. What came of it is the run's to say.
  const ran = !item && !named && sel ? runOf(sel) : null;
  if (ran) queueMicrotask(() => { if (ui.today.sel.peek() === sel) ui.today.sel.value = `r:${ran}`; });
  if (!item && sel?.startsWith("r:")) {
    const id = sel.slice(2);
    for (const lane of month?.lanes ?? []) { const wake = lane.wakes.find((w) => w.run === id); if (wake) { item = { id: sel, type: "run", lane, wake }; break; } }
  }
  // Nothing picked, or what was picked is gone: the first thing that asks something of the person, picked once the
  // drawing settles. With nothing asked of them, nothing is picked: what runs told them and what's next are theirs to
  // open, never put before them as work.
  const first = history ? past[0] : rows.find(asks);
  // A pick that names a run or an answer waits for it to be read, and is never swapped for another item meanwhile:
  // a decision picked in History, too, while the weeks that may hold it are read.
  const held = !!ran || !!sel?.startsWith("r:") || (!!named && reading) || (history && reading && !!sel && !item);
  if (!item && first && sel !== first.id && !held) queueMicrotask(() => { if (ui.today.sel.peek() === sel) ui.today.sel.value = first.id; });
  if (!held) item ??= first;
  // A pick made from outside the list, a mark on the chart or another screen, may be a row out of sight: the list
  // brings it to its middle. Where the list doesn't scroll by itself, on a phone, the page is left where it is.
  const picked = item?.id;
  useEffect(() => {
    const list = document.querySelector<HTMLElement>(".work .list"), row = list?.querySelector<HTMLElement>(".row.on");
    if (!list || !row || list.scrollHeight <= list.clientHeight) return;
    const box = list.getBoundingClientRect(), at = row.getBoundingClientRect(), head = list.querySelector(".lhd")?.clientHeight ?? 0;
    if (at.top < box.top + head || at.bottom > box.bottom) list.scrollTop += at.top - box.top - (list.clientHeight - at.height) / 2;
  }, [picked, sel, history]);
  return <section class="today">
    <Timeline today={today} only={only} loops={only ? new Set(rows.flatMap(loopsOf)) : null} narrow={narrow} />
    {bare && !items.length && !past.length ? <Templates /> : <div class="work">
      <div class="list"><Head today={today} first={rows.find(asks)} past={past} />{history ? <Past past={past} /> : <List today={today} items={rows} only={only} />}</div>
      <Inspector item={item} />
    </div>}
  </section>;
}
