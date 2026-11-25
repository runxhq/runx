/// <reference lib="webworker" />
/* The app's service worker, at its base (/app/). It keeps the app's own files
   so it opens at once and offline: the page from the network first, so a new
   build is the next load; hashed assets from the cache, which never change;
   the rest from the cache while it fetches again. It never touches what isn't
   the app's: the relay's /link, runx's views, anything cross-origin. And it
   shows what runx pushes, opening the app where the notification points.
   It imports nothing, so it builds to one file. */
export {};
declare const self: ServiceWorkerGlobalScope;
declare const __BUILD__: string;

const BASE = new URL(self.registration.scope).pathname;
/** The build this worker came with: a build defines it; development serves the worker without Vite's page-side defines. */
const BUILD = typeof __BUILD__ === "string" ? __BUILD__ : "dev";
const SHELL = `runx-app-${BUILD}`;
/** Development serves modules that change on every save: there, nothing is kept. */
const KEEPS = !import.meta.env.DEV;

self.addEventListener("install", (event) => {
  self.skipWaiting();
  if (KEEPS) event.waitUntil(caches.open(SHELL).then((cache) => cache.add(BASE)));
});

self.addEventListener("activate", (event) => {
  event.waitUntil((async () => {
    for (const name of await caches.keys()) if (name.startsWith("runx-app-") && name !== SHELL) await caches.delete(name);
    await self.clients.claim();
  })());
});

self.addEventListener("fetch", (event) => {
  const request = event.request, url = new URL(request.url);
  if (!KEEPS || request.method !== "GET" || url.origin !== self.location.origin || !url.pathname.startsWith(BASE)) return;
  if (request.mode === "navigate") event.respondWith(networkFirst(request));
  else if (url.pathname.startsWith(`${BASE}assets/`)) event.respondWith(cacheFirst(request));
  else event.respondWith(fromCacheThenFetch(request, event));
});

async function networkFirst(request: Request): Promise<Response> {
  const cache = await caches.open(SHELL);
  try {
    const response = await fetch(request);
    if (response.ok) await cache.put(BASE, response.clone());
    return response;
  } catch {
    return (await cache.match(BASE)) ?? new Response("runx is offline", { status: 503, headers: { "content-type": "text/plain" } });
  }
}
async function cacheFirst(request: Request): Promise<Response> {
  const cache = await caches.open(SHELL), kept = await cache.match(request);
  if (kept) return kept;
  const response = await fetch(request);
  if (response.ok) await cache.put(request, response.clone());
  return response;
}
async function fromCacheThenFetch(request: Request, event: FetchEvent): Promise<Response> {
  const cache = await caches.open(SHELL), kept = await cache.match(request);
  const fetched = fetch(request).then(async (response) => { if (response.ok) await cache.put(request, response.clone()); return response; });
  if (kept) { event.waitUntil(fetched.catch(() => undefined)); return kept; }
  return fetched;
}

/** What runx pushes: its words, a tag a newer one replaces, and where the app should open. */
type Pushed = {
  readonly title?: string; readonly body?: string; readonly tag?: string; readonly at?: string;
  readonly open?: { readonly workspace: string; readonly run?: string; readonly loop?: string };
};
/** The app's address for where a notification points: a run that waits, a loop, or Today. */
function addressOf(open: Pushed["open"]): string {
  const part = encodeURIComponent;
  if (open?.run) return `${BASE}#wait/${part(open.workspace)}/${part(open.run)}`;
  if (open?.loop) return `${BASE}#loop/${part(open.workspace)}/${part(open.loop)}`;
  return `${BASE}#today`;
}

self.addEventListener("push", (event) => {
  let pushed: Pushed = {};
  try { pushed = event.data?.json() ?? {}; } catch { pushed = { body: event.data?.text() }; }
  event.waitUntil(self.registration.showNotification(pushed.title ?? "runx", {
    body: pushed.body ?? "Something waits on you.",
    tag: pushed.tag,
    icon: `${BASE}icon-192.png`,
    badge: `${BASE}badge-96.png`,
    timestamp: pushed.at ? Date.parse(pushed.at) : Date.now(),
    data: { address: addressOf(pushed.open) },
  } as NotificationOptions));
});

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  const address = (event.notification.data as { address?: string } | null)?.address ?? `${BASE}#today`;
  event.waitUntil((async () => {
    const open = (await self.clients.matchAll({ type: "window", includeUncontrolled: true })).find((client) => new URL(client.url).pathname.startsWith(BASE));
    if (!open) { await self.clients.openWindow(address); return; }
    await open.focus();
    open.postMessage({ open: new URL(address, self.location.origin).hash });
  })());
});
