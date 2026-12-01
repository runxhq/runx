/* What Cloud tells the person and where (cloud/plans/notifications.md §5):
   Cloud's push key, the person's choices and each linked browser, from
   Cloud's own routes. runx never sees these, so each request is signed by
   this browser's link key over `runx-cloud\n{time}\n{METHOD} {path}\n{body}`,
   a first line no MCP message has. */
import { signal, type ReadonlySignal } from "@preact/signals";

import { base64url, type Link } from "../runx/link.js";

/** How a delivery to one browser went. */
export type Delivery = { readonly at: string; readonly ok: boolean; readonly why?: string };
/** Which kinds of notice the person is told of. */
export type Choices = { readonly waits: boolean; readonly failing: boolean };
export type NotifyView = {
  /** Cloud's VAPID public key, which a browser subscribes with; null where the relay doesn't push. */
  readonly key: string | null;
  readonly on: Choices;
  readonly browsers: readonly { readonly client: string; readonly name: string; readonly since: string; readonly last?: Delivery }[];
};
export type Tested = { readonly sent: number; readonly failed: readonly { readonly client: string; readonly why: string }[]; readonly gone: number };
export type Subscription = { readonly endpoint: string; readonly keys: { readonly p256dh: string; readonly auth: string } };

/** Cloud's notify routes, as one place answers them: Cloud through the link, or the fixtures. */
export type Teller = {
  read(): Promise<NotifyView>;
  subscribe(subscription: Subscription): Promise<void>;
  unsubscribe(): Promise<void>;
  choose(on: Partial<Choices>): Promise<void>;
  shown(notices: readonly string[]): Promise<void>;
  test(): Promise<Tested>;
};

/** Cloud's notify routes at the relay this browser is linked through; a refusal is thrown in Cloud's words. */
export function cloudTeller(link: Link, fetcher: typeof fetch = (...args) => fetch(...args)): Teller {
  async function call<T>(method: string, route: string, body?: unknown): Promise<T> {
    const url = new URL(`${link.relay}/link/notify${route}`), text = body === undefined ? "" : JSON.stringify(body), at = new Date().toISOString();
    const signature = await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, link.keys.privateKey, new TextEncoder().encode(`runx-cloud\n${at}\n${method} ${url.pathname}\n${text}`));
    const headers: Record<string, string> = { "runx-home": link.home, "runx-client": link.client, "runx-time": at, "runx-signature": base64url(signature), ...(text ? { "content-type": "application/json" } : {}) };
    const response = await fetcher(url, { method, headers, ...(text ? { body: text } : {}) });
    if (response.status === 204) return undefined as T;
    const answer = await response.json().catch(() => ({})) as { error?: string; code?: string };
    // A relay that serves no notify routes at all answers them unknown: it doesn't send notifications, said as that.
    if (response.status === 404 && !answer.code) throw Object.assign(new Error("This relay doesn't send notifications"), { code: "notify_not_offered" });
    if (!response.ok) throw Object.assign(new Error(answer.error ?? `the relay answered ${response.status}`), { code: answer.code });
    return answer as T;
  }
  return {
    read: () => call("GET", ""),
    subscribe: (subscription) => call("POST", "/push", subscription),
    unsubscribe: () => call("DELETE", "/push"),
    choose: (on) => call("POST", "/choices", on),
    shown: (notices) => call("POST", "/shown", { notices }),
    test: () => call("POST", "/test"),
  };
}

/** What the app holds of Cloud's telling: its last read and why it couldn't read, and each change, read again after it. */
export type Notify = ReturnType<typeof createNotify>;
export function createNotify(teller: Teller) {
  const view = signal<NotifyView | null>(null), error = signal<string | null>(null), relink = signal(false), offered = signal(true), reported = new Set<string>();
  /** Whether a refusal says the relay doesn't know this browser's key: then nothing is asked of it until it's linked again. */
  const unknown = (failure: unknown) => (failure as { code?: string } | null)?.code === "link_client_unknown";
  async function read() {
    try { view.value = await teller.read(); error.value = null; relink.value = false; offered.value = true; }
    catch (failure) {
      offered.value = (failure as { code?: string } | null)?.code !== "notify_not_offered";
      error.value = offered.value ? (failure instanceof Error ? failure.message : String(failure)) : null;
      relink.value = unknown(failure);
    }
  }
  const andRead = async (work: Promise<unknown>) => { await work; await read(); };
  return {
    view: view as ReadonlySignal<NotifyView | null>,
    error: error as ReadonlySignal<string | null>,
    /** Whether the relay doesn't know this browser's key, so it's linked again before it's told anything. */
    relink: relink as ReadonlySignal<boolean>,
    /** Whether the relay sends notifications at all: one that serves none is never asked again. */
    offered: offered as ReadonlySignal<boolean>,
    read,
    subscribe: (subscription: Subscription) => andRead(teller.subscribe(subscription)),
    unsubscribe: () => andRead(teller.unsubscribe()),
    choose: (on: Partial<Choices>) => andRead(teller.choose(on)),
    async test() { const tested = await teller.test(); await read(); return tested; },
    /** Tells Cloud what Today drew while the page was in sight, each notice once; one Cloud didn't take is told again next
        time. A relay that doesn't know this browser isn't told: Settings says to link it again. */
    shown(notices: readonly string[]) {
      if (relink.value || !offered.value) return;
      const fresh = notices.filter((notice) => !reported.has(notice));
      if (!fresh.length) return;
      for (const notice of fresh) reported.add(notice);
      teller.shown(fresh).catch((failure) => {
        for (const notice of fresh) reported.delete(notice);
        if (unknown(failure)) relink.value = true;
      });
    },
  };
}
