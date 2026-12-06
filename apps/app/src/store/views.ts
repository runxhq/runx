/* runx's views, as the app holds them. A view is read when something first
   draws it, watched while anything does and for a minute after, so stepping
   back to a screen finds it live, and read again whenever runx says it moved.
   Each starts from what the cache kept, so the app paints before runx answers,
   and every read goes back to the cache. Reads that overlap are one read, and
   a move during a read is read once more after it, so the last move is never
   lost. After a command, the views behind the store positions it moved to are
   read again; runx's own notices bring the rest. */
import { signal, type ReadonlySignal, type Signal } from "@preact/signals";

import type { Executed, Source } from "../runx/source.js";
import { KEEP, type Cached, type ViewCache } from "./cache.js";

/** How long a view nobody draws stays watched. */
export const LINGER_MS = 60_000;

/** Where each store a view folds stood when it was read. */
type Positions = Readonly<Record<string, number>>;

/** A view as the app holds it. */
export type View<T> = {
  /** Every document runx serves at the address, as last read or kept; undefined before either. */
  readonly docs: ReadonlySignal<readonly T[] | undefined>;
  /** Why the last read failed, until one succeeds. */
  readonly error: ReadonlySignal<string | undefined>;
  /** Whether it has been read since the app started, not only found in the cache. */
  readonly fresh: ReadonlySignal<boolean>;
};

type Entry = {
  readonly docs: Signal<readonly unknown[] | undefined>;
  readonly error: Signal<string | undefined>;
  readonly fresh: Signal<boolean>;
  at: Positions | undefined;
  holds: number;
  reading?: Promise<void>;
  again: boolean;
  stop?: () => void;
  linger?: ReturnType<typeof setTimeout>;
};

/** Every store position a view's documents carry: one document per workspace for some views. */
function positionsOf(docs: readonly unknown[] | undefined): Positions | undefined {
  if (!docs?.length) return undefined;
  const at: Record<string, number> = {};
  for (const doc of docs) for (const [store, position] of Object.entries((doc as { at?: Positions })?.at ?? {})) at[store] = Math.max(at[store] ?? 0, position);
  return Object.keys(at).length ? at : undefined;
}
/** Whether a view read at `seen` folds a store that has since moved past where it read it. */
export const behind = (seen: Positions | undefined, now: Positions) => !!seen && Object.entries(now).some(([store, position]) => seen[store] !== undefined && seen[store] < position);

export type ViewStore = ReturnType<typeof createViewStore>;

export function createViewStore(options: { readonly source: Source; readonly cache: ViewCache; readonly scope: string; readonly kept?: ReadonlyMap<string, Cached>; readonly now?: () => number }) {
  const { source, cache, scope } = options, now = options.now ?? Date.now;
  const entries = new Map<string, Entry>();
  /** The views no screen watches any more, the longest let go first. Past KEEP of them the oldest goes, as the cache
      keeps no more, so a long session holds no more than a screen can step back to. */
  const idle = new Set<string>();
  /** How many reads have landed: what a screen that failed to draw waits on to try again. */
  const landed = signal(0);

  function entry(uri: string): Entry {
    let found = entries.get(uri);
    if (!found) {
      const kept = options.kept?.get(uri);
      found = { docs: signal(kept?.docs), error: signal(undefined), fresh: signal(false), at: positionsOf(kept?.docs), holds: 0, again: false };
      entries.set(uri, found);
    }
    return found;
  }

  function read(uri: string): Promise<void> {
    const found = entry(uri);
    if (found.reading) { found.again = true; return found.reading; }
    found.reading = source.read(uri).then(
      (docs) => {
        found.docs.value = docs;
        found.error.value = undefined;
        found.fresh.value = true;
        found.at = positionsOf(docs);
        cache.put(scope, uri, { docs, read: now() });
        landed.value++;
      },
      (error: unknown) => { found.error.value = error instanceof Error ? error.message : String(error); },
    ).finally(() => {
      found.reading = undefined;
      if (found.again) { found.again = false; return read(uri); }
    });
    return found.reading;
  }

  return {
    view<T>(uri: string): View<T> { return entry(uri) as View<T>; },

    /** Keeps the view at `uri` read and watched until the returned release, and a while after. */
    hold(uri: string): () => void {
      const found = entry(uri);
      idle.delete(uri);
      clearTimeout(found.linger);
      found.linger = undefined;
      if (found.holds++ === 0 && !found.stop) {
        found.stop = source.watch(uri, () => read(uri));
        read(uri);
      }
      let held = true;
      return () => {
        if (!held) return;
        held = false;
        if (--found.holds > 0) return;
        found.linger = setTimeout(() => {
          found.linger = undefined;
          found.stop?.();
          found.stop = undefined;
          idle.add(uri);
          for (const oldest of idle) {
            if (idle.size <= KEEP) break;
            idle.delete(oldest);
            const gone = entries.get(oldest);
            if (gone && gone.holds === 0 && !gone.stop && !gone.reading) entries.delete(oldest);
          }
        }, LINGER_MS);
      };
    },

    /** After a command: every watched view behind where it left a store is read again; with no positions, every one.
        It settles once they're read, or once `shown` is, the view that draws what the command did, for a caller that
        shows it only once the screen holds it: a view it never draws doesn't hold it up. */
    moved(at: Executed["at"], shown?: string): Promise<void> {
      const any = Object.keys(at).length > 0, reads: Promise<void>[] = [];
      for (const [uri, found] of entries) {
        if (!found.stop || (any && !behind(found.at, at))) continue;
        const reading = read(uri);
        if (shown === undefined || uri === shown) reads.push(reading);
      }
      return Promise.all(reads).then(() => undefined);
    },

    /** Reads the view at `uri` now, held or not: a search the person asked for again. */
    read,

    /** Reads afresh every view drawn only from what was kept. A screen that fails to draw does this: it may have
        failed on a view kept from before, which it never got to hold and so never had read. */
    refresh() { for (const [uri, found] of entries) if (!found.fresh.value && found.docs.value !== undefined) void read(uri); },

    landed: landed as ReadonlySignal<number>,
  };
}
