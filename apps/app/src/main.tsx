/* Boot: the app draws the person's runx it's linked to, through the relay at
   its own origin, painting what it kept from last time while it reads runx
   again. Unlinked, or at `?link`, it asks for the code `runx link` printed.
   In development `?fixture=<situation>` draws that fixture instead, whether
   or not a runx is linked. */
import "./app.css";
import "@preact/signals";
import { render } from "preact";

import { createNotify, runxTeller, type Teller } from "./notify/teller.js";
import { createPush } from "./notify/push.js";
import { forgetLink, readLink, type Link } from "./runx/link.js";
import { enrollBrowser, signInMode, signInUrl, signOut, type SignIn } from "./runx/sign-in.js";
import { mcpSource } from "./runx/mcp.js";
import { sealed } from "./runx/seal.js";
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

async function start(source: Source, teller: Teller, cache: ViewCache, scope: string, extra: { here?: string; linked?: Linked; fixtures?: Fixtures }, denied?: () => void) {
  const kept = await cache.load(scope);
  const views = createViewStore({ source, cache, scope, kept }), ui = createUi();
  source.link?.((state) => {
    if (!state.ok && state.why === "signed_out" && denied) return denied();
    ui.link.value = state;
  });
  const clock = createClock(views, !!extra.fixtures);
  const app: App = { source, views, ui, draftScope: scope, commands: createCommands(source, views, ui), ...clock, day: createDay(clock.now, !!extra.fixtures), push: createPush(worker), notify: createNotify(teller), tools: createTools(source, ui), ...extra };
  render(<AppRoot app={app} />, root);
}

async function drawRunx(made: Link, signIn?: SignIn, proveRelay = false) {
  const scope = `link:${made.home}:${made.client}`, cache = signIn ? memoryCache() : indexedCache(__BUILD__);
  const source = mcpSource(`${made.relay}/link/mcp`, { fetch: sealed(made) });
  // A relay can lack a policy endpoint. Confirm the sealed connection to
  // this exact home before allowing any of its local state to render.
  if (proveRelay) await source.ask("ping", {});
  const changes = signIn && typeof BroadcastChannel !== "undefined" ? new BroadcastChannel("runx-sign-in") : null;
  function hide() {
    source.close();
    if (changes) changes.onmessage = null;
    changes?.close();
    render(null, root);
    forgetDrafts(scope);
  }
  function denied() {
    changes?.postMessage(null);
    hide();
    drawSignIn(signIn, "Sign in again to open this home.");
  }
  if (changes) {
    changes.onmessage = ({ data }) => {
      if (data === made.client) return;
      hide();
      drawSignIn(signIn, "This browser’s sign-in changed. Reload to check access.");
    };
    changes.postMessage(made.client);
  }
  if (signIn) {
    window.addEventListener("pageshow", (event) => { if (event.persisted) { hide(); location.reload(); } });
  }
  async function logout() {
    if (changes?.onmessage) {
      changes.postMessage(null);
      changes.onmessage = null;
    }
    hide();
    render(<div class="pal link"><p role="status">Signing out…</p></div>, root);
    try {
      await signOut();
      await forgetLink();
      await cache.forget(scope);
      history.replaceState(null, "", pairingUrl(false));
      drawSignIn(signIn);
    } catch {
      render(<div class="pal link"><div class="pbox"><div class="lk">
        <p role="alert">Sign-out could not be confirmed. Retry before leaving this browser.</p>
        <button type="button" class="btn go" onClick={() => void logout()}>Retry sign-out</button>
      </div></div></div>, root);
    }
  }
  return start(source, runxTeller(source.ask), cache, scope, {
    here: made.client,
    linked: {
      client: made.client,
      relink() { location.assign(signIn ? signInUrl() : pairingUrl(true)); },
      signIn: !!signIn,
      async unlink() {
        if (signIn) return logout();
        await forgetLink();
        forgetDrafts(scope);
        await cache.forget(scope);
        location.replace(pairingUrl(true));
      },
    },
  }, denied);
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

function drawSignIn(mode?: SignIn, error?: string) {
  render(<div class="pal link"><div class="pbox"><div class="lk">
    <h1>Sign in to runx</h1>
    {error && <p class="said" role="alert">{error}</p>}
    <div class="link-actions">
      {mode
        ? <a class="btn go" href={signInUrl()}>Continue with {mode.label}</a>
        : <button class="btn go" type="button" onClick={() => location.reload()}>Try again</button>}
    </div>
  </div></div></div>, root);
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
  let mode: SignIn | null = null;
  const linked = await readLink();
  const paired = linked && !linked.signedIn && !params.has("link") ? linked : undefined;
  // Never paint a previous pairing’s cached workspace before checking the home’s policy.
  try {
    const access = await signInMode();
    if (access && "label" in access) {
      mode = access;
      const failed = params.get("signin");
      if (failed === "denied") drawSignIn(mode, "This account doesn't have access to this runx home.");
      else if (failed) drawSignIn(mode, "runx couldn't verify that sign-in. Try again.");
      else if (mode.role && !params.has("link")) await drawRunx(await enrollBrowser(mode, linked), mode);
      else drawSignIn(mode);
    } else if (paired && (!access || access.home === paired.home)) await drawRunx(paired, undefined, !access);
    else drawLink(access && linked?.home === access.home && !linked.signedIn ? linked : undefined);
  } catch (error) {
    drawSignIn(mode ?? undefined, error instanceof Error ? error.message : "runx couldn't open this home.");
  }
}
