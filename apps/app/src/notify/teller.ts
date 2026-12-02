/* What runx tells the person and where (runx docs/link.md, "Notifications"):
   runx's push key, the person's choices and each linked browser. The app asks
   in its session, sealed like every other message, with methods runx's link
   answers itself. */
import { signal, type ReadonlySignal } from "@preact/signals";

/** How a delivery to one browser went. */
export type Delivery = { readonly at: string; readonly ok: boolean; readonly why?: string };
/** Which kinds of notice the person is told of. */
export type Choices = { readonly waits: boolean; readonly failing: boolean };
export type NotifyView = {
  /** runx's VAPID public key, which a browser subscribes with. */
  readonly key: string;
  readonly on: Choices;
  readonly browsers: readonly { readonly client: string; readonly name: string; readonly since: string; readonly last?: Delivery }[];
};
export type Tested = { readonly sent: number; readonly failed: readonly { readonly client: string; readonly why: string }[]; readonly gone: number };
export type Subscription = { readonly endpoint: string; readonly keys: { readonly p256dh: string; readonly auth: string } };

/** runx's notifications, as one place answers them: runx in the session, or the fixtures. */
export type Teller = {
  read(): Promise<NotifyView>;
  subscribe(subscription: Subscription): Promise<void>;
  unsubscribe(): Promise<void>;
  choose(on: Partial<Choices>): Promise<void>;
  shown(notices: readonly string[]): Promise<void>;
  test(): Promise<Tested>;
};

/** runx's notifications, asked in the session `ask` speaks in; a refusal is thrown in runx's words. */
export function runxTeller(ask: (method: string, params: object) => Promise<any>): Teller {
  return {
    read: () => ask("runx/notify/read", {}),
    subscribe: async (subscription) => { await ask("runx/notify/push", subscription); },
    unsubscribe: async () => { await ask("runx/notify/unpush", {}); },
    choose: async (on) => { await ask("runx/notify/choices", on); },
    shown: async (notices) => { await ask("runx/notify/shown", { notices }); },
    test: () => ask("runx/notify/test", {}),
  };
}

/** What the app holds of runx's telling: its last read and why it couldn't read, and each change, read again after it. */
export type Notify = ReturnType<typeof createNotify>;
export function createNotify(teller: Teller) {
  const view = signal<NotifyView | null>(null), error = signal<string | null>(null), reported = new Set<string>();
  async function read() {
    try { view.value = await teller.read(); error.value = null; }
    catch (failure) { error.value = failure instanceof Error ? failure.message : String(failure); }
  }
  const andRead = async (work: Promise<unknown>) => { await work; await read(); };
  return {
    view: view as ReadonlySignal<NotifyView | null>,
    error: error as ReadonlySignal<string | null>,
    read,
    subscribe: (subscription: Subscription) => andRead(teller.subscribe(subscription)),
    unsubscribe: () => andRead(teller.unsubscribe()),
    choose: (on: Partial<Choices>) => andRead(teller.choose(on)),
    async test() { const tested = await teller.test(); await read(); return tested; },
    /** Tells runx what Today drew while the page was in sight, each notice once; one runx didn't take is told again
        next time. */
    shown(notices: readonly string[]) {
      const fresh = notices.filter((notice) => !reported.has(notice));
      if (!fresh.length) return;
      for (const notice of fresh) reported.add(notice);
      teller.shown(fresh).catch(() => { for (const notice of fresh) reported.delete(notice); });
    },
  };
}
