/* The app's shell: the screens runx's views make, the sidebar, and what sits
   over them. It reads the views every screen leans on once, keeps the address
   bar and the screen in step, and takes the keyboard. */
import type { ComponentChildren } from "preact";
import { useEffect, useErrorBoundary, useRef } from "preact/hooks";

import { AppContext, RunxContext, useApp, useCore, useRunx, useView, type App } from "../store/app.js";
import { uri, type RunView } from "../runx/views.js";
import { parseRoute, pickToday, toggleTheme } from "../store/ui.js";
import { Loop } from "../screens/Loop.js";
import { Loops } from "../screens/Loops.js";
import { Memory } from "../screens/Memory.js";
import { Run } from "../screens/Run.js";
import { Settings } from "../screens/Settings.js";
import { Skills } from "../screens/Skills.js";
import { Talk } from "../screens/talk/Talk.js";
import { Today } from "../screens/today/Today.js";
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

const SCREENS = new Set(["today", "loops", "loop", "run", "skills", "skill", "memory", "settings", "talk"]);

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

/** The address bar and the screen in step; the theme and a phone's open detail on the page itself. */
function useAddress() {
  const { ui } = useApp();
  useEffect(() => {
    // Where the person was when they went to talk to runx is where Esc takes them back.
    let last = location.hash;
    const moved = () => {
      const next = parseRoute(location.hash);
      if (next.name === "talk" && parseRoute(last).name !== "talk") ui.talk.from.value = last;
      last = location.hash;
      ui.route.value = next; ui.run.round.value = 0; ui.picked.value = false;
    };
    addEventListener("hashchange", moved);
    // A notification clicked while the app is open says where to go.
    const told = (event: MessageEvent) => { const open = (event.data as { open?: string } | null)?.open; if (open) location.hash = open; };
    navigator.serviceWorker?.addEventListener("message", told);
    return () => { removeEventListener("hashchange", moved); navigator.serviceWorker?.removeEventListener("message", told); };
  }, []);
  const theme = ui.theme.value, picked = ui.picked.value;
  useEffect(() => { if (theme) document.documentElement.dataset.theme = theme; else delete document.documentElement.dataset.theme; }, [theme]);
  useEffect(() => { document.body.classList.toggle("picked", picked); }, [picked]);
}

/** The keyboard: ⌘K or / goes to Talk to runx, the box ready; T turns the lights; on Today, J and K walk the list, A
    answers, R runs now. While a fixture is drawn, a digit draws the fixture of that place. */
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
      else if (k === "r") { const button = [...document.querySelectorAll(".if .btn")].find((b) => b.querySelector("kbd")?.textContent === "R"); (button as HTMLElement | undefined)?.click(); }
      else if (k === "escape") ui.picked.value = false;
    };
    document.addEventListener("keydown", key);
    return () => document.removeEventListener("keydown", key);
  }, [today]);
}
