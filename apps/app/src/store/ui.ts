/* What the person has chosen on the screens, apart from runx's views: where
   they are, what they picked, what they're editing. It lives as long as the
   app does; the theme alone is kept across loads, as a convenience. */
import { signal } from "@preact/signals";

import type { LinkState } from "../runx/source.js";
import type { Schema } from "../forms/schema.js";
import type { TodayView } from "../runx/views.js";

/** One of the day's counts, as runx's tally names it. */
export type Count = keyof TodayView["tally"];

/** Where the person is: a screen, and the workspace and id its address names. */
export type Route = { readonly name: string; readonly workspace: string; readonly id: string; readonly package: string };
export function parseRoute(hash: string): Route {
  const parts = decodeURIComponent(hash.replace(/^#/, "") || "today").split("/");
  return { name: parts[0], workspace: parts[1] ?? "", id: parts.slice(2).join("/"), package: parts.slice(1).join("/") };
}

/** A toast: what was done, then what it was done to, or why runx refused it. A refusal stays until the person puts it
    away or says something else to runx: what went wrong is never gone before it's read. */
export type Toast = { readonly parts: readonly string[]; readonly at: number; readonly refused?: true };

/** What stands over the screens: the loop sheet (a new loop, from a skill or not, or the file of one), a run's or an
    action's sheet, or the cards a first loop is started from. */
type Configuration = { readonly digest: string; readonly schema?: Schema };
export type SheetOpen = { readonly mode: "new"; readonly skill?: string; readonly workspace?: string } | { readonly mode: "start" } | { readonly mode: "run"; readonly skill: string; readonly workspace: string; readonly method?: string; readonly inputs?: Readonly<Record<string, unknown>>; readonly configuration?: Configuration } | { readonly mode: "action"; readonly workspace: string; readonly loop: string; readonly method: string; readonly inputs?: Readonly<Record<string, unknown>>; readonly configuration?: Configuration } | { readonly mode: "edit"; readonly workspace: string; readonly loop: string };

const stored = {
  get(key: string, otherwise: string) { try { return localStorage.getItem(key) ?? otherwise; } catch { return otherwise; } },
  set(key: string, value: string) { try { if (value) localStorage.setItem(key, value); else localStorage.removeItem(key); } catch { /* a private window */ } },
};

export type Ui = ReturnType<typeof createUi>;

export function createUi(hash = typeof location === "undefined" ? "" : location.hash) {
  const theme = signal(stored.get("runx.theme", ""));
  theme.subscribe((value) => stored.set("runx.theme", value));
  return {
    route: signal(parseRoute(hash)),
    /** How the way to runx stands, as the source says it. */
    link: signal<LinkState>({ ok: true }),
    /** "", "light" or "dark": the system's, or the person's. */
    theme,
    toast: signal<Toast | null>(null),
    sheet: signal<SheetOpen | null>(null),
    /** On a phone, whether the picked item's detail covers its list. */
    picked: signal(false),
    /** Today: the item picked, the chart's range and step, and beside its list, whether the person reads what waits
        (`now`) or what they decided (`history`) and how many days back that history goes; with nothing picked, the
        loops whose runs of the day are open; and the one of the day's counts the person narrowed the day to. */
    today: { sel: signal<string | null>(null), range: signal("day"), at: signal(0), tab: signal<"now" | "history">("now"), back: signal(7), open: signal<ReadonlySet<string>>(new Set()), only: signal<Count | null>(null) },
    /** Talk to runx: the workspace whose conversation is drawn, the loop the next words are said about, the run the
        person was looking at when they came, which goes with the next words, where they came from, which Esc goes
        back to, and what they've said that runx hasn't yet answered for, which the thread draws from the moment it's
        sent. */
    talk: { workspace: signal(""), about: signal<string | null>(null), run: signal<string | null>(null), from: signal(""), sending: signal<{ readonly workspace: string; readonly text: string; readonly about?: string; readonly at: number; readonly shown: ReadonlySet<string> } | null>(null) },
    loops: { filter: signal("all") },
    loop: { days: signal(7) },
    run: { round: signal(0) },
    memory: { level: signal("all"), entry: signal<string | null>(null), view: signal("list") },
    /** Skills: the workspace looked at, what's searched for, and whether the list is what's installed or the registry. */
    skills: { workspace: signal(""), q: signal(""), tab: signal<"here" | "registry">("here") },
    /** Text the person changed in a request before answering it, by request, by field. */
    edits: signal<ReadonlyMap<string, Readonly<Record<string, string>>>>(new Map()),
  };
}

/** The other of light and dark, from whichever shows now. */
export function toggleTheme(ui: Ui) {
  const theme = ui.theme.peek(), dark = theme ? theme === "dark" : matchMedia("(prefers-color-scheme: dark)").matches;
  ui.theme.value = dark ? "light" : "dark";
}

/** Picks an item of Today from anywhere, beside the list that holds it: a decision is in the person's history (by its
    id, or `a:<instant>` for the answer given then), anything else in what waits and what's coming. */
export function pickToday(ui: Ui, sel: string, back = 0) {
  const past = sel.startsWith("d:") || sel.startsWith("a:");
  ui.today.tab.value = past ? "history" : "now";
  if (past && back > ui.today.back.peek()) ui.today.back.value = back;
  ui.today.sel.value = sel;
}
