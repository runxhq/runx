/* Push, on this browser's side: whether it can, whether the person let it,
   and its subscription, made with runx's key, so that runx alone can push to
   it. The subscription goes to runx (notify/teller.ts), which tells this
   browser when something new waits on the person (runx docs/link.md). */
import { signal, type ReadonlySignal } from "@preact/signals";

/** What this browser can do: push nowhere, push but the person said no, or push, subscribed or not. */
export type PushState = "unsupported" | "denied" | "off" | "on";

export type Push = {
  readonly state: ReadonlySignal<PushState>;
  /** The subscription's endpoint, when there is one. */
  readonly endpoint: ReadonlySignal<string | null>;
  /** Asks the person, then subscribes with runx's key and hands runx the subscription. */
  enable(key: string, give: (subscription: { endpoint: string; keys: { p256dh: string; auth: string } }) => Promise<unknown>): Promise<void>;
  /** Tells runx to stop, then drops the subscription. */
  disable(take: () => Promise<unknown>): Promise<void>;
};

const bytes = (base64url: string) => Uint8Array.from(atob(base64url.replace(/-/g, "+").replace(/_/g, "/").padEnd(Math.ceil(base64url.length / 4) * 4, "=")), (c) => c.charCodeAt(0));
const sameKey = (subscription: PushSubscription, key: string) => {
  const held = subscription.options.applicationServerKey;
  if (!held) return false;
  const a = new Uint8Array(held), b = bytes(key);
  return a.length === b.length && a.every((byte, i) => byte === b[i]);
};

/** Push for a browser whose service worker is `worker`; none where the browser has no push. */
export function createPush(worker: Promise<ServiceWorkerRegistration | null>): Push {
  const supported = typeof window !== "undefined" && "PushManager" in window && "Notification" in window && "serviceWorker" in navigator;
  const state = signal<PushState>(supported ? (Notification.permission === "denied" ? "denied" : "off") : "unsupported");
  const endpoint = signal<string | null>(null);
  const registration = async () => { const found = await worker; if (!found) throw new Error("this browser has no service worker for runx"); return found; };
  async function look() {
    if (!supported) return;
    const found = await worker;
    const subscription = await found?.pushManager.getSubscription();
    endpoint.value = subscription?.endpoint ?? null;
    state.value = Notification.permission === "denied" ? "denied" : subscription ? "on" : "off";
  }
  void look();
  return {
    state,
    endpoint,
    async enable(key, give) {
      if (!supported) throw new Error("this browser can't take notifications");
      const permission = await Notification.requestPermission();
      if (permission !== "granted") { state.value = permission === "denied" ? "denied" : "off"; throw new Error(permission === "denied" ? "notifications are blocked for this site in the browser's settings" : "notifications weren't allowed"); }
      const manager = (await registration()).pushManager;
      let subscription = await manager.getSubscription();
      // A subscription made with another key can't carry this one's pushes.
      if (subscription && !sameKey(subscription, key)) { await subscription.unsubscribe(); subscription = null; }
      try {
        subscription ??= await manager.subscribe({ userVisibleOnly: true, applicationServerKey: bytes(key) });
      } catch (error) {
        throw new Error(pushRefused(error, "brave" in navigator));
      }
      const json = subscription.toJSON() as { endpoint: string; keys: { p256dh: string; auth: string } };
      await give({ endpoint: json.endpoint, keys: { p256dh: json.keys.p256dh, auth: json.keys.auth } });
      await look();
    },
    async disable(take) {
      await take();
      const subscription = await (await worker)?.pushManager.getSubscription();
      await subscription?.unsubscribe();
      await look();
    },
  };
}

/**
 * Why the browser's push service refused a subscription, in words the person
 * can act on. Brave keeps Google's push service off until its privacy settings
 * turn it on, and its refusal says only "push service error".
 */
export function pushRefused(error: unknown, brave: boolean): string {
  if (brave) return "Brave keeps web push off: turn on \"Use Google services for push messaging\" in Brave's privacy settings, relaunch Brave, then try again";
  return `this browser's push service refused: ${error instanceof Error ? error.message : String(error)}`;
}

/** Push where there's none: tests, and pages rendered without a browser. */
export function noPush(): Push {
  return { state: signal<PushState>("unsupported"), endpoint: signal(null), enable: async () => { throw new Error("no push here"); }, disable: async () => {} };
}
