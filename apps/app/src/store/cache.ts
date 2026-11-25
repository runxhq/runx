/* What the app last read of each of runx's views, kept across loads so it
   paints at once, offline included, and then reads again. Kept per link, so
   one browser linked to another runx never shows the first's. The browser
   keeps it in IndexedDB; tests keep it in memory. */

/** A view as last read: every document runx served at its address, and when. */
export type Cached = { readonly docs: readonly unknown[]; readonly read: number };

export interface ViewCache {
  /** Every view kept for `scope`. */
  load(scope: string): Promise<Map<string, Cached>>;
  put(scope: string, uri: string, cached: Cached): void;
  /** Forgets everything kept for `scope`, as unlinking does. */
  forget(scope: string): Promise<void>;
}

/** The most views a scope keeps, and the longest one is kept unread: the oldest go first. */
const KEEP = 160;
const FOR = 14 * 86_400_000;

/** Of what's kept, what to keep: at most KEEP, none older than FOR, newest first. */
export function kept(all: Iterable<[string, Cached]>, now = Date.now()): [string, Cached][] {
  return [...all].filter(([, cached]) => now - cached.read < FOR).sort((a, b) => b[1].read - a[1].read).slice(0, KEEP);
}

export function memoryCache(): ViewCache {
  const scopes = new Map<string, Map<string, Cached>>();
  return {
    async load(scope) { return new Map(kept(scopes.get(scope) ?? [])); },
    put(scope, uri, cached) { if (!scopes.has(scope)) scopes.set(scope, new Map()); scopes.get(scope)!.set(uri, cached); },
    async forget(scope) { scopes.delete(scope); },
  };
}

const DB = "runx-views", STORE = "views";
type Row = { scope: string; uri: string; build?: string } & Cached;

/** IndexedDB, keyed by [scope, uri]; writes are batched into one transaction a frame. A view is kept by the build of
    the app that read it, and only that build draws it: a newer app may need what an older one's views never held. */
export function indexedCache(build: string): ViewCache {
  let db: Promise<IDBDatabase> | null = null;
  const open = () => (db ??= new Promise((resolve, reject) => {
    const request = indexedDB.open(DB, 1);
    request.onupgradeneeded = () => request.result.createObjectStore(STORE, { keyPath: ["scope", "uri"] }).createIndex("scope", "scope");
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => { db = null; reject(request.error); };
  }));
  const done = (tx: IDBTransaction) => new Promise<void>((resolve, reject) => { tx.oncomplete = () => resolve(); tx.onerror = tx.onabort = () => reject(tx.error); });
  let pending = new Map<string, Row>(), flushing: number | null = null;
  async function flush() {
    flushing = null;
    const rows = [...pending.values()];
    pending = new Map();
    const tx = (await open()).transaction(STORE, "readwrite");
    for (const row of rows) tx.objectStore(STORE).put(row);
    await done(tx);
  }
  return {
    async load(scope) {
      try {
        const store = (await open()).transaction(STORE, "readonly").objectStore(STORE).index("scope");
        const rows = await new Promise<Row[]>((resolve, reject) => { const request = store.getAll(scope); request.onsuccess = () => resolve(request.result); request.onerror = () => reject(request.error); });
        const keep = kept(rows.filter((row) => row.build === build).map((row) => [row.uri, { docs: row.docs, read: row.read }] as [string, Cached]));
        const gone = rows.filter((row) => !keep.some(([uri]) => uri === row.uri));
        if (gone.length) { const tx = (await open()).transaction(STORE, "readwrite"); for (const row of gone) tx.objectStore(STORE).delete([scope, row.uri]); void done(tx).catch(() => {}); }
        return new Map(keep);
      } catch { return new Map(); }
    },
    put(scope, uri, cached) {
      pending.set(`${scope}\u0000${uri}`, { scope, uri, build, ...cached });
      flushing ??= requestAnimationFrame(() => { void flush().catch(() => { /* a private window keeps nothing */ }); });
    },
    async forget(scope) {
      try {
        const tx = (await open()).transaction(STORE, "readwrite"), index = tx.objectStore(STORE).index("scope");
        const request = index.openKeyCursor(IDBKeyRange.only(scope));
        request.onsuccess = () => { const cursor = request.result; if (cursor) { tx.objectStore(STORE).delete(cursor.primaryKey); cursor.continue(); } };
        await done(tx);
      } catch { /* nothing kept */ }
    },
  };
}
