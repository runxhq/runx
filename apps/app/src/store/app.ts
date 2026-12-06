/* One app: the runx it draws (or the fixtures), its views, what the person
   chose, its commands and its clock, handed to every screen through context.
   A screen holds each view it draws for as long as it draws it. */
import { computed, signal, type ReadonlySignal } from "@preact/signals";
import { createContext } from "preact";
import { useContext, useEffect, useMemo, useState } from "preact/hooks";

import { answered, type Args, type Executed, type Source, type Tool } from "../runx/source.js";
import { uri, type Connector, type ConnectorsView, type LoopsView, type LoopSummary, type MemoryView, type SettingsView, type Skill, type SkillsView, type StartCard, type TodayView } from "../runx/views.js";
import { TALK, knowConnectorTitles } from "../ui/labels.js";
import { loopHref } from "../ui/runs.js";
import { dayAfter, dayStart, instant } from "../ui/time.js";
import type { Notify } from "../notify/teller.js";
import type { Push } from "../notify/push.js";
import type { Schema } from "../forms/schema.js";
import type { ViewStore } from "./views.js";
import type { Ui } from "./ui.js";

/** The link this app reaches runx by, when it has one. */
export type Linked = { readonly client: string; readonly relink: () => void; readonly unlink: () => void };
/** The fixtures, in development at `?fixture=<situation>`: which situation, and how to draw another or link a runx. */
/** `cards` are sample Start cards, where a package's own will be once runx's skills view carries one. */
export type Fixtures = { readonly order: readonly string[]; readonly labels: Readonly<Record<string, string>>; readonly current: string; readonly pick: (key: string) => void; readonly link: () => void; readonly cards: readonly StartCard[] };

export type Commands = ReturnType<typeof createCommands>;
export type App = {
  readonly source: Source;
  readonly views: ViewStore;
  readonly ui: Ui;
  readonly commands: Commands;
  readonly draftScope: string;
  /** Now, as the screens draw it: runx's clock moving, or the fixtures' standing still. */
  readonly now: ReadonlySignal<number>;
  /** Whether now moves as the person watches. Sim mode's and the fixtures' stand where runx or the fixture put them. */
  readonly moves: ReadonlySignal<boolean>;
  /** Where the person's day is read: Today's address for the day `now` falls in. */
  readonly day: ReadonlySignal<string>;
  readonly push: Push;
  /** What runx tells the person, and where. */
  readonly notify: Notify;
  /** Each command's schema, by name, as runx serves it. */
  readonly tools: ReadonlySignal<ReadonlyMap<string, Schema>>;
  /** The linked client this app is, as runx names it, when it is one. */
  readonly here?: string;
  readonly linked?: Linked;
  readonly fixtures?: Fixtures;
};

export const AppContext = createContext<App | null>(null);
export function useApp(): App {
  const app = useContext(AppContext);
  if (!app) throw new Error("no app around this component");
  return app;
}

const said = (error: unknown) => (error instanceof Error ? error.message : String(error));

export function createCommands(source: Source, views: ViewStore, ui: Ui) {
  let timer: ReturnType<typeof setTimeout> | undefined;
  /** Says what a command did, for a moment; or why runx refused it, until the person puts it away or does something
      else. */
  function toast(parts: readonly (string | null | undefined | false)[], refused = false) {
    ui.toast.value = { parts: parts.filter((part): part is string => !!part), at: Date.now(), ...(refused ? { refused: true as const } : {}) };
    clearTimeout(timer);
    if (!refused) timer = setTimeout(() => { ui.toast.value = null; }, 2600);
  }
  return {
    toast,
    /** Runs a command for the person; the toast says what runx did, in its words, or its refusal. Whether it was done. */
    async run<K extends Tool>(tool: K, args: Args[K]): Promise<boolean> {
      try {
        const done = await source.call(tool, args);
        void views.moved(done.at);
        toast(answered(done));
        return true;
      } catch (error) {
        toast([said(error)], true);
        return false;
      }
    },
    /** Runs a command whose refusal the caller shows in place, as a form does. With `shown`, it's done only once the
        views it moved are read again, or only the one `shown` names, so the screen already holds what the command did
        when its caller says so. */
    async attempt<K extends Tool>(tool: K, args: Args[K], shown: boolean | string = false): Promise<Executed> {
      const done = await source.call(tool, args), read = views.moved(done.at, typeof shown === "string" ? shown : undefined);
      if (shown) await read;
      return done;
    },
  };
}

/** Each command's schema, read once and again whenever the way to runx comes back: a runx that restarted may serve new ones. */
export function createTools(source: Source, ui: Ui): ReadonlySignal<ReadonlyMap<string, Schema>> {
  const tools = signal<ReadonlyMap<string, Schema>>(new Map());
  const read = () => { source.tools().then((list) => { tools.value = new Map(list.map((tool) => [tool.name, tool.inputSchema])); }, () => { /* the next return of the link reads them */ }); };
  read();
  let was = ui.link.peek().ok;
  ui.link.subscribe((state) => { if (state.ok && !was) read(); was = state.ok; });
  return tools;
}
/** A command's schema, as runx serves it. */
export const useTool = (name: string): Schema | undefined => useApp().tools.value.get(name);

/** runx's clock, ticking every 30 s and when the page comes back into view; in sim mode, the time runx stands at, as
    its settings say it; the fixtures' stands at their `now`. `moves` is whether it's the first of these. */
export function createClock(views: ViewStore, fixtures: boolean): Pick<App, "now" | "moves"> {
  if (fixtures) {
    const today = views.view<TodayView>(uri.today());
    return { now: computed(() => { const now = today.docs.value?.[0]?.now; return now ? instant(now) : Date.now(); }), moves: signal(false) };
  }
  const tick = signal(Date.now());
  const step = () => { tick.value = Date.now(); };
  setInterval(step, 30_000);
  if (typeof document !== "undefined") document.addEventListener("visibilitychange", () => { if (!document.hidden) step(); });
  const settings = views.view<SettingsView>(uri.settings()), sim = computed(() => settings.docs.value?.[0]?.runx.sim);
  return { now: computed(() => (sim.value ? instant(sim.value.at) : tick.value)), moves: computed(() => !sim.value) };
}

/** Now to the second, for as long as the component draws: what's counted while it happens, as a run's time at work
    is. Only what reads it draws again each second. Where the clock stands still, it's the clock's own now. */
export function useSecond(): number {
  const { now, moves } = useApp(), ticking = moves.value, [at, setAt] = useState(Date.now);
  useEffect(() => {
    if (!ticking) return;
    setAt(Date.now());
    const timer = setInterval(() => setAt(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [ticking]);
  return ticking ? Math.max(at, now.value) : now.value;
}

/** Today's address: the person's own day by their clock, from their midnight to the next, so what they decided and
    what ran is counted as they'd count it. The fixtures have one day, which is theirs. */
export function createDay(now: ReadonlySignal<number>, fixtures: boolean): ReadonlySignal<string> {
  return computed(() => { if (fixtures) return uri.today(); const d0 = dayStart(now.value); return uri.today(new Date(d0), new Date(dayAfter(d0, 1))); });
}

/** The view at `address` while the component draws: held, read, watched; and how its last read went. */
export function useViews<T>(address: string | null) {
  const { views } = useApp();
  useEffect(() => (address ? views.hold(address) : undefined), [views, address]);
  const view = address ? views.view<T>(address) : null;
  return { docs: view?.docs.value, error: view?.error.value, fresh: view?.fresh.value ?? false };
}
export function useView<T>(address: string | null) {
  const { docs, error, fresh } = useViews<T>(address);
  return { data: docs?.[0], error, fresh };
}

/** A loop, with the workspace it's in: runx serves one loops document per workspace, and a name is one workspace's. */
export type Loop = LoopSummary & { readonly workspace: string };

/** The views every screen leans on, held by the shell for the app's life, and what's looked up in them. */
export function useRunx() {
  const day = useView<TodayView>(useApp().day.value), loopsRead = useViews<LoopsView>(uri.loops()), skillsRead = useView<SkillsView>(uri.skills());
  const memoryRead = useView<MemoryView>(uri.memory()), settingsRead = useView<SettingsView>(uri.settings());
  const connectors = useView<ConnectorsView>(uri.connectors()).data;
  const today = day.data, loopsDocs = loopsRead.docs, skills = skillsRead.data, memory = memoryRead.data, settings = settingsRead.data;
  // Why runx couldn't read a view a screen stands on, while nothing of it is kept: the screen says so, never blank.
  const unread = { today: day.error, loops: loopsRead.error, skills: skillsRead.error, memory: memoryRead.error, settings: settingsRead.error };
  // The person's loops, and every loop runx serves: theirs and each workspace's conversation, which runx serves beside
  // them, Talk to runx's, reached from there and never one of theirs.
  const [every, loops, conversations] = useMemo<[Loop[], Loop[], ReadonlySet<string>]>(() => {
    const docs = loopsDocs ?? [], conversations = new Set(docs.map((doc) => `${doc.workspace}/${doc.conversation.name}`));
    const theirs = docs.flatMap((doc) => doc.loops.map((loop) => ({ ...loop, workspace: doc.workspace })));
    return [[...theirs, ...docs.map((doc) => ({ ...doc.conversation, workspace: doc.workspace }))], theirs, conversations];
  }, [loopsDocs]);
  return useMemo(() => {
    const loopAt = (workspace: string, name: string) => every.find((loop) => loop.workspace === workspace && loop.name === name);
    /** Whether loop `name` is its workspace's conversation, the loop Talk to runx messages. */
    const isConversation = (workspace: string, name: string) => conversations.has(`${workspace}/${name}`);
    /** A loop's name in words, as the person knows it. */
    const nameOf = (workspace: string, name: string) => (isConversation(workspace, name) ? TALK : name);
    /** Where a loop's name leads: its page, or Talk to runx for the conversation, which isn't one of the person's loops. */
    const hrefOf = (workspace: string, name: string) => (isConversation(workspace, name) ? "#talk" : loopHref(workspace, name));
    /** Where a run belongs: Talk to runx for the conversation's, Loops for a loop's, Skills for one a person ran. */
    const homeOf = (workspace: string, loop: string | undefined): "talk" | "loops" | "skills" => (!loop ? "skills" : isConversation(workspace, loop) ? "talk" : "loops");
    /** A workspace as the person named it: its directory's name. */
    const wsName = (id: string) => settings?.workspaces?.find((w) => w.id === id)?.name ?? id;
    /** A workspace's name once runx has said it, and nothing before: a place that names it draws no id meanwhile. */
    const wsNamed = (id: string): string | undefined => settings?.workspaces?.find((w) => w.id === id)?.name;
    /** The skill a name means here: a workspace's own before one runx bundles. */
    const skillNamed = (name: string): Skill | undefined => { const all = skills?.skills.filter((skill) => skill.name === name) ?? []; return all.find((skill) => skill.workspace) ?? all[0]; };
    /** Who it is: its publisher, or the workspace that holds it. */
    const publisherOf = (skill: Skill) => (skill.workspace ? wsName(skill.workspace) : skill.package.split("/")[0]);
    /** A connector by its name, as every screen draws it. */
    const connectorNamed = (name: string): Connector | undefined => connectors?.connectors.find((connector) => connector.name === name);
    if (connectors) knowConnectorTitles(connectors.connectors);
    return { today, loopsDocs, loops, skills, memory, settings, unread, loopAt, isConversation, nameOf, hrefOf, homeOf, wsName, wsNamed, skillNamed, publisherOf, connectorNamed, served: loopsDocs !== undefined };
  }, [today, loopsDocs, every, loops, conversations, skills, memory, settings, connectors, unread.today, unread.loops, unread.skills, unread.memory, unread.settings]);
}
export type Runx = ReturnType<typeof useRunx>;

/** The views every screen leans on, read once by the shell and handed down. */
export const RunxContext = createContext<Runx | null>(null);
export function useCore(): Runx {
  const runx = useContext(RunxContext);
  if (!runx) throw new Error("no runx around this component");
  return runx;
}
