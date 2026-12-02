/* The fixture's one view: a workspace skill that ships a page, as a skill's view.html does. Its page asks the app to run
   its `read` and lays out what comes back; the fixture answers that read from the day it's drawn on, so the page reads
   the same as a real view's does. */

const DAY = 24 * 60 * 60 * 1000;

/** The page, as a skill's view.html is: it lays out what `read` returns, and runx draws none of it. */
const PAGE = `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Support desk</title>
<style>
:root { --bg: #f7f6f4; --panel: #fff; --raise: #efede9; --text: #1b1a18; --sec: #55524c; --mut: #8a867e; --hair: rgba(0,0,0,.08); --accent: #e8702a; --good: #1f8a4c; --good-soft: #e3f3e8; --bad: #c2362b; --bad-soft: #f8e3e0; color-scheme: light; }
:root[data-theme="dark"] { --bg: #0f0e0c; --panel: #1a1917; --raise: #23211e; --text: #f1efea; --sec: #c4c0b8; --mut: #8f8a81; --hair: rgba(255,255,255,.09); --good: #4cc47e; --good-soft: #17301f; --bad: #f06a5e; --bad-soft: #3a1a17; color-scheme: dark; }
* { box-sizing: border-box; }
html, body { margin: 0; background: var(--bg); color: var(--text); font: 14px/1.45 ui-sans-serif, system-ui, -apple-system, sans-serif; }
main { max-width: 1080px; margin: 0 auto; padding: 22px 20px 32px; }
header { display: flex; align-items: flex-end; justify-content: space-between; gap: 16px; flex-wrap: wrap; margin-bottom: 18px; }
h1 { margin: 0; font-size: 22px; font-weight: 600; }
.as-of { margin-top: 3px; color: var(--mut); font-size: 12.5px; }
.seg { display: inline-flex; padding: 3px; border-radius: 10px; background: var(--raise); box-shadow: inset 0 0 0 1px var(--hair); }
.seg button { border: 0; background: transparent; color: var(--sec); font: 500 12.5px inherit; font-family: inherit; padding: 6px 12px; border-radius: 7px; cursor: pointer; }
.seg button[aria-pressed="true"] { background: var(--panel); color: var(--text); box-shadow: 0 1px 2px rgba(0,0,0,.12), 0 0 0 1px var(--hair); }
.cards { display: grid; grid-template-columns: repeat(auto-fill, minmax(220px, 1fr)); gap: 12px; }
.card { background: var(--panel); border-radius: 14px; padding: 16px 18px; box-shadow: 0 0 0 1px var(--hair); }
.label { color: var(--sec); font-size: 13px; }
.value { font-size: 28px; font-weight: 600; margin-top: 4px; font-variant-numeric: tabular-nums; }
.delta { display: inline-block; margin-top: 6px; padding: 2px 7px; border-radius: 999px; font-size: 12px; font-weight: 600; cursor: default; }
.delta.good { color: var(--good); background: var(--good-soft); } .delta.bad { color: var(--bad); background: var(--bad-soft); }
.chart { margin-top: 12px; background: var(--panel); border-radius: 14px; padding: 16px 18px; box-shadow: 0 0 0 1px var(--hair); }
.chart h2 { margin: 0; font-size: 14px; font-weight: 600; } .chart .sub { color: var(--mut); font-size: 12.5px; margin-bottom: 10px; }
.bars { display: flex; align-items: flex-end; gap: 4px; height: 140px; }
.bars i { flex: 1; background: var(--accent); border-radius: 3px 3px 0 0; min-height: 2px; }
.tip { position: fixed; pointer-events: none; padding: 6px 9px; border-radius: 8px; background: var(--text); color: var(--bg); font-size: 12px; white-space: pre; line-height: 1.55; opacity: 0; }
</style>
</head>
<body>
<main>
  <header><div><h1>Support desk</h1><div class="as-of" id="as-of">Reading…</div></div><div class="seg" id="spans"></div></header>
  <div class="cards" id="cards"></div>
  <div class="chart"><h2>Cases opened</h2><div class="sub" id="sub"></div><div class="bars" id="bars"></div></div>
</main>
<div class="tip" id="tip"></div>
<script>
const $ = (id) => document.getElementById(id);
const SPANS = [{ label: "7 days", days: 7 }, { label: "30 days", days: 30 }];
let asked = SPANS[0], next = 1;
const waiting = new Map();
addEventListener("message", (event) => {
  const m = event.data || {};
  if (m.runx === "theme") document.documentElement.dataset.theme = m.theme;
  if ((m.runx === "result" || m.runx === "error") && waiting.has(m.id)) { const [done, failed] = waiting.get(m.id); waiting.delete(m.id); m.runx === "result" ? done(m.result) : failed(new Error(m.message)); }
});
const run = (method, inputs) => new Promise((done, failed) => { const id = next++; waiting.set(id, [done, failed]); parent.postMessage({ runx: "run", id, method, inputs }, "*"); });
const shown = (m, v) => m.unit === "hours" ? v + " h" : v.toLocaleString("en-US");
function draw() {
  run("read", { days: asked.days }).then((data) => {
    $("as-of").textContent = "As of " + new Date(data.as_of).toLocaleString("en-US", { dateStyle: "medium", timeStyle: "short" }) + " · " + data.span.words;
    $("spans").replaceChildren(...SPANS.map((span) => { const b = document.createElement("button"); b.textContent = span.label; b.setAttribute("aria-pressed", String(span === asked)); b.onclick = () => { asked = span; draw(); }; return b; }));
    $("cards").replaceChildren(...data.measures.map((m) => {
      const card = document.createElement("div"); card.className = "card";
      const up = m.change_percent > 0, good = up === (m.good === "up");
      card.innerHTML = '<div class="label"></div><div class="value"></div><span class="delta"></span>';
      card.querySelector(".label").textContent = m.label;
      card.querySelector(".value").textContent = shown(m, m.value);
      const pill = card.querySelector(".delta"); pill.className = "delta " + (good ? "good" : "bad"); pill.textContent = (up ? "▲ " : "▼ ") + Math.abs(m.change_percent) + "%";
      const text = shown(m, m.value) + "  " + m.value_words + "\\n" + shown(m, m.previous) + "  " + m.previous_words;
      pill.onpointermove = (e) => { const tip = $("tip"); tip.textContent = text; tip.style.opacity = 1; tip.style.left = Math.min(e.clientX + 12, innerWidth - tip.offsetWidth - 8) + "px"; tip.style.top = e.clientY - tip.offsetHeight - 10 + "px"; };
      pill.onpointerleave = () => { $("tip").style.opacity = 0; };
      return card;
    }));
    const points = data.series.opened, most = Math.max(...points.map((p) => p.value), 1);
    $("sub").textContent = "Each day, " + data.span.words;
    $("bars").replaceChildren(...points.map((p) => { const bar = document.createElement("i"); bar.style.height = (p.value / most) * 100 + "%"; bar.title = p.at + ": " + p.value; return bar; }));
  }, (error) => { $("as-of").textContent = error.message; });
}
new ResizeObserver(() => parent.postMessage({ runx: "size", height: document.documentElement.scrollHeight }, "*")).observe(document.body);
draw();
</script>
</body>
</html>`;

/** A small deterministic number from a seed, so a day reads the same every time it's drawn. */
function seeded(seed: string): number {
  let h = 2166136261;
  for (const c of seed) h = Math.imul(h ^ c.charCodeAt(0), 16777619);
  return (h >>> 0) / 4294967296;
}

const dayOf = (ms: number) => new Date(ms).toISOString().slice(0, 10);
const words = (from: number, to: number) => {
  const day = (ms: number) => new Date(ms).toLocaleDateString("en-GB", { day: "numeric", month: "short", timeZone: "UTC" });
  return day(from) + " to " + day(to);
};
const change = (now: number, then: number) => (then ? Math.round(((now - then) / then) * 1000) / 10 : 0);

/** What the desk's `read` returns for the last `days` whole UTC days before `now`, against the same span before them. */
function read(inputs: Readonly<Record<string, unknown>> | undefined, now: number) {
  const days = inputs?.days === 30 ? 30 : 7;
  const end = Math.floor(now / DAY) * DAY, from = end - days * DAY, before = from - days * DAY;
  const opened = (ms: number) => 6 + Math.round(seeded(dayOf(ms) + "opened") * 14);
  const resolved = (ms: number) => 5 + Math.round(seeded(dayOf(ms) + "resolved") * 14);
  const sum = (start: number, each: (ms: number) => number) => Array.from({ length: days }, (_, i) => each(start + i * DAY)).reduce((a, b) => a + b, 0);
  const reply = (start: number) => Math.round((2 + seeded(dayOf(start) + "reply") * 4) * 10) / 10;
  const span = words(from, end - DAY), prior = words(before, from - DAY);
  const measure = (key: string, label: string, unit: string, good: string, value: number, previous: number) =>
    ({ key, label, unit, good, value, previous, change_percent: change(value, previous), value_words: span, previous_words: prior });
  return {
    as_of: new Date(now).toISOString(),
    span: { words: span },
    measures: [
      measure("opened", "Cases opened", "count", "down", sum(from, opened), sum(before, opened)),
      measure("resolved", "Cases resolved", "count", "up", sum(from, resolved), sum(before, resolved)),
      measure("first_reply", "Median first reply", "hours", "down", reply(from), reply(before)),
    ],
    series: { opened: Array.from({ length: days }, (_, i) => ({ at: dayOf(from + i * DAY), value: opened(from + i * DAY) })) },
  };
}

/** The view's skill, as a workspace holds it, with its page and what its read returns. */
export const DESK = {
  name: "desk",
  ref: "project:desk",
  says: "Harborworks' support desk as a view: cases opened and resolved, and the median first reply, over any span its page asks.",
  method: { name: "read", purpose: "Read the desk over a span", inputs: ["days"], pauses: false, spends: false, turns: false },
  page: PAGE,
  read,
};
