/* Boot: the app draws the person's runx it's linked to, through the relay at
   its own origin, painting what it kept from last time while it reads runx
   again. Unlinked, or at `?link`, it asks for the code `runx link` printed.
   In development `?fixture=<situation>` draws that fixture instead, whether
   or not a runx is linked. */
import "./app.css";
import "@preact/signals";
import { render } from "preact";

import { cloudTeller, createNotify, type Teller } from "./notify/cloud.js";
import { createPush } from "./notify/push.js";
import { forgetLink, readLink, relaySigned, signed, type Link } from "./runx/link.js";
import { mcpSource } from "./runx/mcp.js";
import type { Source } from "./runx/source.js";
import { createClock, createDay, createCommands, createTools, type App, type Fixtures, type Linked } from "./store/app.js";
import { indexedCache, memoryCache, type ViewCache } from "./store/cache.js";
import { createUi } from "./store/ui.js";
import { createViewStore } from "./store/views.js";
import { AppRoot } from "./shell/App.js";
import { LinkScreen } from "./shell/LinkScreen.js";
import { forgetDrafts } from "./forms/setupDrafts.js";

const BASE = import.meta.env.BASE_URL;
/** This build of the app, as Vite names it: views kept by another build aren't drawn. */
declare const __BUILD__: string;
const params = new URLSearchParams(location.search);
/** The app's relay is its own origin: its runx, or a host that forwards to it. */
const relay = location.origin;
const root = document.getElementById("app")!;

/** The app's service worker: its files kept for offline, and runx's pushes shown. Development serves it as a module. */
const worker: Promise<ServiceWorkerRegistration | null> = "serviceWorker" in navigator
  ? navigator.serviceWorker.register(import.meta.env.DEV ? `${BASE}src/sw.ts` : `${BASE}sw.js`, { scope: BASE, type: import.meta.env.DEV ? "module" : "classic" })
    .then(() => navigator.serviceWorker.ready).catch(() => null)
  : Promise.resolve(null);

async function start(source: Source, teller: Teller, cache: ViewCache, scope: string, extra: { here?: string; linked?: Linked; fixtures?: Fixtures }) {
  const kept = await cache.load(scope);
  const views = createViewStore({ source, cache, scope, kept }), ui = createUi();
  source.link?.((state) => { ui.link.value = state; });
  const clock = createClock(views, !!extra.fixtures);
  const app: App = { source, views, ui, draftScope: scope, commands: createCommands(source, views, ui), ...clock, day: createDay(clock.now, !!extra.fixtures), push: createPush(worker), notify: createNotify(teller), tools: createTools(source, ui), ...extra };
  render(<AppRoot app={app} />, root);
}

function drawRunx(made: Link) {
  const scope = `link:${made.home}:${made.client}`, cache = indexedCache(__BUILD__);
  const endpoint = `${made.relay}/link/mcp`;
  const sign = (body: string | null, session: string) =>
    body === null ? relaySigned(made, "GET", new URL(endpoint).pathname, session) : signed(made, body, session);
  void start(mcpSource(endpoint, { sign }), cloudTeller(made), cache, scope, {
    here: made.client,
    linked: {
      client: made.client,
      relink() { location.assign(pairingUrl(true)); },
      async unlink() {
        await forgetLink();
        forgetDrafts(scope);
        await cache.forget(scope);
        location.replace(pairingUrl(true));
      },
    },
  });
}

function pairingUrl(pairing: boolean) {
  const url = new URL(location.href);
  if (pairing) url.searchParams.set("link", "");
  else url.searchParams.delete("link");
  return url;
}

function drawLink(previous?: Link) {
  const resume = (made: Link) => {
    history.replaceState(null, "", pairingUrl(false));
    drawRunx(made);
  };
  render(<LinkScreen relay={relay} linked={resume}
    cancel={previous ? () => resume(previous) : undefined} />, root);
}

/** The fixture the address asks for, in development only: one of the situations, else the first. */
const fixture = import.meta.env.DEV ? params.get("fixture") : null;
if (fixture != null) {
  // The fixtures load only when they're drawn, and keep nothing between loads.
  const { fixtureSource, situations, HERE } = await import("./fixtures/world.js");
  const { fixtureTeller } = await import("./fixtures/notify.js");
  const { START_CARDS } = await import("./fixtures/start.js");
  const current = situations.order.includes(fixture) ? fixture : situations.order[0];
  // `&takes=<ms>` draws it as a runx reached over its relay answers: each command a moment on its way.
  const source = fixtureSource(current, undefined, Number(params.get("takes")) || 0);
  void start(source, fixtureTeller(source, HERE), memoryCache(), `fixtures:${current}`, {
    here: HERE,
    fixtures: {
      order: situations.order, labels: situations.labels, current, cards: START_CARDS,
      pick(key) { location.assign(`${location.pathname}?fixture=${encodeURIComponent(key)}#today`); },
      link() { location.search = "?link"; },
    },
  });
} else {
  const linked = await readLink();
  if (linked && !params.has("link")) drawRunx(linked);
  else drawLink(linked);
}
