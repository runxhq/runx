/* The app's shell: the screens runx's views make, the sidebar, and what sits
   over them. It reads the views every screen leans on once, keeps the address
   bar and the screen in step, and takes the keyboard. */
import type { ComponentChildren } from "preact";
import { useEffect, useErrorBoundary, useRef } from "preact/hooks";

import { AppContext, RunxContext, useApp, useCore, useRunx, useView, type App } from "../store/app.js";
import { uri, type RunView } from "../runx/views.js";
import { parseRoute, pickToday, toggleTheme, type Ui } from "../store/ui.js";
import { Loop } from "../screens/Loop.js";
import { Loops } from "../screens/Loops.js";
import { Memory } from "../screens/Memory.js";
import { Run } from "../screens/Run.js";
import { Settings } from "../screens/Settings.js";
import { Skills } from "../screens/Skills.js";
import { Talk } from "../screens/talk/Talk.js";
import { Today } from "../screens/today/Today.js";
import { Views } from "../screens/Views.js";
import { TipLayer, waitingSel } from "../ui/marks.js";
import { runHref } from "../ui/runs.js";
import { Down, Toast } from "./Bars.js";
import { RunSheet } from "./RunSheet.js";
import { LoopSheet } from "./LoopSheet.js";
import { Side } from "./Side.js";
import { Start } from "./Start.js";

export function AppRoot({ app }: { readonly app: App }) {
  return <AppContext.Provider value={app}><WithRunx /></AppContext.Provider>;
}
function WithRunx() {
  return <RunxContext.Provider value={useRunx()}><Shell /></RunxContext.Provider>;
}

const SCREENS = new Set(["today", "views", "loops", "loop", "run", "skills", "skill", "memory", "settings", "talk"]);

/** A screen that fails to draw says why in its place, and draws again once a view is read afresh: its own among them,
    which it alone held, and which may be what it couldn't draw as it was kept. */
function Guard({ children }: { readonly children: ComponentChildren }) {
  const [error, reset] = useErrorBoundary(), { views } = useApp(), failedAt = useRef<number | null>(null);
  const landed = error ? views.landed.value : null;
  useEffect(() => {
    if (landed === null) { failedAt.current = null; return; }
    if (failedAt.current === null) { failedAt.current = landed; views.refresh(); }
    else if (landed > failedAt.current) { failedAt.current = null; reset(); }
  }, [landed]);
  return error ? <section class="page"><p class="unread">{`This screen couldn't be drawn: ${error instanceof Error ? error.message : String(error)}`}</p></section> : <>{children}</>;
}

function Shell() {
  const { ui } = useApp(), { today, isConversation, homeOf } = useCore(), route = ui.route.value;
  useAddress();
  useReadAhead();
  useKeys();
  // The conversation isn't one of the person's loops: an address of it as one opens Talk to runx.
  const talking = (route.name === "loop" || route.name === "setup") && isConversation(route.workspace, route.id);
  useEffect(() => {
    if (!talking) return;
    ui.talk.workspace.value = route.workspace;
    location.replace("#talk");
  }, [talking, route]);
  // A notification's address: a run that waits opens on Today with its requests picked, else the run itself.
  useEffect(() => {
    if (route.name !== "wait" || !today) return;
    const run = today.waiting.find((w) => w.workspace === route.workspace && w.run === route.id);
    if (run) { pickToday(ui, waitingSel(run)); location.replace("#today"); }
    else location.replace(runHref(route.workspace, route.id));
  }, [route, today]);
  // A run's page is marked where its crumb leads. Only its view says where, so until it's read the run is under Loops.
  const ran = useView<RunView>(route.name === "run" ? uri.run(route.workspace, route.id) : null).data;
  const of = ran ? homeOf(route.workspace, ran.wake?.loop) : "loops";
  const at = talking ? "talk" : route.name === "run" ? of : route.name === "loop" || route.name === "setup" ? "loops" : route.name === "skill" || route.name === "install" ? "skills" : SCREENS.has(route.name) ? route.name : "today";
  const screen = route.name === "loops" ? <Loops />
    : talking ? <Talk />
    : route.name === "loop" || route.name === "setup" ? <Loop key={`${route.workspace}/${route.id}`} workspace={route.workspace} name={route.id} resume={route.name === "setup"} />
    : route.name === "run" ? <Run key={`${route.workspace}/${route.id}`} workspace={route.workspace} id={route.id} />
    : route.name === "skills" ? <Skills />
    : route.name === "skill" ? <Skills pkg={route.package} />
    : route.name === "install" ? <Skills installRef={route.package} />
    : route.name === "views" ? <Views workspace={route.workspace || undefined} path={route.id || undefined} />
    : route.name === "memory" ? <Memory />
    : route.name === "settings" ? <Settings />
    : route.name === "talk" ? <Talk />
    : <Today />;
  return <>
    <Side at={at} />
    {/* Skills is one screen whichever skill is open, so its list keeps its place as the person walks it. */}
    <main><Guard key={at === "skills" ? at : `${route.name}/${route.workspace}/${route.id}`}>{screen}</Guard></main>
    <Down />
    <Start />
    <LoopSheet />
    <RunSheet />
    <TipLayer />
    <Toast />
  </>;
}

/** What the app keeps of a place in the person's history: which it is, and on a phone the item open over its list,
    by what the screen picks it by, with Today's tab it was open on, so a decision opens again in History. */
type Place = { readonly place?: string; readonly picked?: string | true; readonly tab?: "now" | "history" };
const placeHere = () => (history.state ?? {}) as Place;
/** Where a phone draws a picked item over its list, as the page's layout does below 900 px. */
const phone = () => matchMedia("(max-width: 900px)").matches;

/** Each scrolled part of the screen drawn now, by where it is in the screen, and how far it's scrolled. */
function scrolled(): [string, number][] {
  const pathOf = (el: Element) => {
    const steps: string[] = [];
    for (let at: Element | null = el; at?.parentElement && at.tagName !== "MAIN"; at = at.parentElement) steps.unshift(`:nth-child(${[...at.parentElement.children].indexOf(at) + 1})`);
    return `main > ${steps.join(" > ")}`;
  };
  return [...document.querySelectorAll("main *")].filter((el) => el.scrollTop > 0).map((el) => [pathOf(el), el.scrollTop]);
}
/** Scrolls the screen as it was kept, again each time more of what it scrolls over is drawn, however long that takes to
    be read, until each part is where it was. The person scrolling, pressing or going elsewhere first ends it: where
    they are then is theirs. */
function rescroll(kept: readonly [string, number][]) {
  let left = kept;
  const ends = ["wheel", "touchstart", "pointerdown", "keydown", "hashchange"] as const;
  const drawn = new MutationObserver(() => apply());
  const stop = () => { drawn.disconnect(); for (const end of ends) removeEventListener(end, stop, true); };
  const apply = () => {
    left = left.filter(([path, top]) => { const el = document.querySelector(path); if (el) el.scrollTop = top; return !el || Math.abs(el.scrollTop - top) > 1; });
    if (!left.length) stop();
  };
  const main = document.querySelector("main");
  if (main) drawn.observe(main, { childList: true, subtree: true, characterData: true });
  for (const end of ends) addEventListener(end, stop, { capture: true, passive: true });
  requestAnimationFrame(apply);
}

/** Talk to runx opened from a page speaks where that page is: in its workspace, and about the run or the loop it shows,
    which go with the next words until the person takes them off. A page of no one workspace leaves Talk as it was. */
function talkFrom(ui: Ui, from: ReturnType<typeof parseRoute>) {
  const placed = from.name === "run" || from.name === "loop" || from.name === "setup" || from.name === "views";
  if (!placed || !from.workspace) return;
  ui.talk.workspace.value = from.workspace;
  ui.talk.run.value = from.name === "run" ? from.id : null;
  ui.talk.about.value = from.name === "loop" || from.name === "setup" ? from.id : null;
}

/** The address bar and the screen in step; the theme and a phone's open detail on the page itself. Each place in the
    person's history keeps where they were in it: Back and Forward return them there, scrolled as they left it, with a
    phone's item still open, and a place newly opened starts at its top. On a phone an open item is a place of its own,
    so Back closes it before it leaves the screen. Talk to runx keeps its own place, at its newest turn. */
function useAddress() {
  const { ui } = useApp();
  // What a phone's open item is picked by, on the screen it's open on: Memory's entry, else Today's item.
  const picking = () => (ui.route.peek().name === "memory" ? ui.memory.entry : ui.today.sel);
  useEffect(() => {
    const places = new Map<string, [string, number][]>();
    // A place in history where a phone's item was open opens that item again.
    const reopen = () => {
      const { picked, tab } = placeHere(), open = phone() && !!picked;
      if (open && tab && ui.route.peek().name !== "memory") ui.today.tab.value = tab;
      if (open && typeof picked === "string") picking().value = picked;
      ui.picked.value = open;
    };
    reopen();
    const name = () => { const here = placeHere(); if (here.place) return here.place; const place = `${Date.now().toString(36)}.${Math.random().toString(36).slice(2)}`; history.replaceState({ ...here, place }, ""); return place; };
    let at = name();
    // Where the person was when they went to talk to runx is where Esc takes them back.
    let last = location.hash;
    const moved = () => {
      // The screen drawn is still the one left: what the new address draws comes after this.
      places.set(at, scrolled());
      at = name();
      const next = parseRoute(location.hash), from = parseRoute(last);
      if (next.name === "talk" && from.name !== "talk") { ui.talk.from.value = last; talkFrom(ui, from); }
      last = location.hash;
      ui.route.value = next; ui.run.round.value = 0; reopen();
      const kept = places.get(at);
      if (kept?.length && next.name !== "talk") rescroll(kept);
    };
    // Back or Forward within a screen: a phone's item closed or opened again.
    const stepped = reopen;
    addEventListener("hashchange", moved);
    addEventListener("popstate", stepped);
    // A notification clicked while the app is open says where to go.
    const told = (event: MessageEvent) => { const open = (event.data as { open?: string } | null)?.open; if (open) location.hash = open; };
    navigator.serviceWorker?.addEventListener("message", told);
    return () => { removeEventListener("hashchange", moved); removeEventListener("popstate", stepped); navigator.serviceWorker?.removeEventListener("message", told); };
  }, []);
  const theme = ui.theme.value, picked = ui.picked.value;
  useEffect(() => { if (theme) document.documentElement.dataset.theme = theme; else delete document.documentElement.dataset.theme; }, [theme]);
  const was = useRef(picked);
  useEffect(() => {
    document.body.classList.toggle("picked", picked);
    const changed = was.current !== picked;
    was.current = picked;
    if (!changed || !phone()) return;
    const here = placeHere();
    if (picked && !here.picked) {
      const tab = ui.route.peek().name === "memory" ? undefined : ui.today.tab.peek();
      history.pushState({ ...here, picked: picking().peek() ?? true, ...(tab ? { tab } : {}) }, "");
    }
    else if (!picked && here.picked) history.back();
  }, [picked]);
}

/** What a link leads to is read the moment the person points at it, presses it or tabs to it, so by the time the press
    lands its page is usually there to draw. It's held a moment, as anything drawn is, and let go. */
function useReadAhead() {
  const { views } = useApp();
  useEffect(() => {
    const ahead = (event: Event) => {
      const href = (event.target as Element | null)?.closest?.("a[href^='#']")?.getAttribute("href");
      if (!href) return;
      const to = parseRoute(href), address = to.name === "loop" || to.name === "setup" ? uri.loop(to.workspace, to.id) : to.name === "run" ? uri.run(to.workspace, to.id) : null;
      if (address) views.hold(address)();
    };
    const kinds = ["pointerover", "pointerdown", "focusin"] as const;
    for (const kind of kinds) document.addEventListener(kind, ahead, { passive: true });
    return () => { for (const kind of kinds) document.removeEventListener(kind, ahead); };
  }, [views]);
}

/** The keyboard: ⌘K or / goes to Talk to runx, the box ready; T turns the lights; on Today, J and K walk the list, A
    answers, R runs now, ↵ opens the item's run. While a fixture is drawn, a digit draws the fixture of that place. */
function useKeys() {
  const { ui, fixtures } = useApp(), { today } = useCore();
  useEffect(() => {
    const key = (event: KeyboardEvent) => {
      const talk = () => { event.preventDefault(); if (ui.route.peek().name === "talk") document.querySelector<HTMLElement>(".talk .composer textarea")?.focus(); else location.hash = "#talk"; };
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k") { talk(); return; }
      if ((event.target as Element).matches?.("input, textarea, select, [contenteditable]") || event.metaKey || event.ctrlKey || event.altKey || ui.sheet.peek()) return;
      const k = event.key.toLowerCase(), onToday = ui.route.peek().name === "today";
      if (fixtures && k >= "1" && k <= String(fixtures.order.length)) { fixtures.pick(fixtures.order[Number(k) - 1]); return; }
      if (k === "t") { toggleTheme(ui); return; }
      if (k === "/") { talk(); return; }
      if (!onToday || !today) return;
      // The rows as the list draws them, what waits or the person's history: J and K walk what's on screen.
      const rows = [...document.querySelectorAll<HTMLElement>(".list .row[data-id]")].map((row) => row.dataset.id ?? ""), i = rows.indexOf(ui.today.sel.peek() ?? "");
      const go = (to: number) => { event.preventDefault(); ui.today.sel.value = rows[to] ?? ui.today.sel.peek(); ui.picked.value = true; requestAnimationFrame(() => document.querySelector(".row.on")?.scrollIntoView({ block: "nearest" })); };
      if (k === "j" || k === "arrowdown") go(Math.min(i + 1, rows.length - 1));
      else if (k === "k" || k === "arrowup") go(Math.max(i - 1, 0));
      else if (k === "arrowleft" || k === "arrowright") ui.today.at.value += k === "arrowleft" ? -1 : 1;
      else if (k === "a") (document.querySelector(".if .btn.go") as HTMLElement | null)?.click();
      else if (k === "r" || (k === "enter" && !(event.target as Element).closest?.("button, a"))) {
        // A press the window's foot offers by its key: R runs now, ↵ opens what the item leads to.
        const button = [...document.querySelectorAll<HTMLElement>(".if .btn")].find((b) => b.querySelector("kbd")?.textContent === (k === "r" ? "R" : "↵"));
        if (button) { event.preventDefault(); button.click(); }
      }
      else if (k === "escape") ui.picked.value = false;
    };
    document.addEventListener("keydown", key);
    return () => document.removeEventListener("keydown", key);
  }, [today]);
}
