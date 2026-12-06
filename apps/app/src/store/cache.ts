/* What the app last read of each of runx's views, kept across loads so it
   paints at once, offline included, and then reads again. Kept per link, so
   one browser linked to another runx never shows the first's. The browser
   keeps it in IndexedDB; tests keep it in memory. */

/** A view as last read: every document runx served at its address, and when. */
export type Cached = { readonly docs: readonly unknown[]; readonly read: number };

export interface ViewCache {
  /** Every view kept for `scope`. */
  load(scope: string): Promise<Map<string, Cached>>;
  /** Keeps a view, and within what a scope keeps as it does. */
  put(scope: string, uri: string, cached: Cached): void;
  /** Forgets everything kept for `scope`, as unlinking does: what waits to be written with it, and whatever is put
      for it after. */
  forget(scope: string): Promise<void>;
}

/** The most views a scope keeps, and the longest one is kept unread: the oldest go first. */
export const KEEP = 160;
const FOR = 14 * 86_400_000;

/** Of what's kept, what to keep: at most KEEP, none older than FOR, newest first. */
export function kept(all: Iterable<[string, Cached]>, now = Date.now()): [string, Cached][] {
  return [...all].filter(([, cached]) => now - cached.read < FOR).sort((a, b) => b[1].read - a[1].read).slice(0, KEEP);
}

export function memoryCache(): ViewCache {
  const scopes = new Map<string, Map<string, Cached>>(), forgotten = new Set<string>();
  return {
    async load(scope) { return new Map(kept(scopes.get(scope) ?? [])); },
    put(scope, uri, cached) {
      if (forgotten.has(scope)) return;
      const views = scopes.get(scope) ?? new Map<string, Cached>();
      views.set(uri, cached);
      scopes.set(scope, new Map(kept(views)));
    },
    async forget(scope) { forgotten.add(scope); scopes.delete(scope); },
  };
}

const DB = "runx-views", STORE = "views";
type Row = { scope: string; uri: string; build?: string } & Cached;

/** IndexedDB, keyed by [scope, uri]; writes are batched into one transaction a frame, which keeps each scope it
    wrote to within KEEP and FOR, read from the index of each scope's views by when they were read, keys alone. A view
    is kept by the build of the app that read it, and only that build draws it: a newer app may need what an older
    one's views never held. */
export function indexedCache(build: string): ViewCache {
  let db: Promise<IDBDatabase> | null = null;
  const open = () => (db ??= new Promise((resolve, reject) => {
    const request = indexedDB.open(DB, 2);
    let blocked = false;
    request.onupgradeneeded = (event) => {
      const store = event.oldVersion < 1
        ? request.result.createObjectStore(STORE, { keyPath: ["scope", "uri"] })
        : request.transaction!.objectStore(STORE);
      if (event.oldVersion < 1) store.createIndex("scope", "scope");
      if (event.oldVersion < 2) store.createIndex("read", ["scope", "read"]);
    };
    request.onblocked = () => {
      // An older app can hold this upgrade open. Read from runx while it does.
      blocked = true;
      db = null;
      reject(new Error("Another runx tab is using the view cache."));
    };
    request.onsuccess = () => {
      const connection = request.result;
      if (blocked) {
        connection.close();
        return;
      }
      connection.onversionchange = () => {
        connection.close();
        db = null;
      };
      resolve(connection);
    };
    request.onerror = () => {
      if (!blocked) db = null;
      reject(request.error);
    };
  }));
  const done = (tx: IDBTransaction) => new Promise<void>((resolve, reject) => { tx.oncomplete = () => resolve(); tx.onerror = tx.onabort = () => reject(tx.error); });
  let pending = new Map<string, Row>(), flushing: number | null = null;
  const forgotten = new Set<string>();
  async function flush() {
    flushing = null;
    const rows = [...pending.values()];
    pending = new Map();
    const tx = (await open()).transaction(STORE, "readwrite"), store = tx.objectStore(STORE), now = Date.now();
    // A scope forgotten while this flush waited on the database is written no more.
    for (const row of rows) if (!forgotten.has(row.scope)) store.put(row);
    // Newest first: past the KEEP newest, or unread for FOR, a view goes.
    for (const scope of new Set(rows.map((row) => row.scope))) {
      let seen = 0;
      const request = store.index("read").openKeyCursor(IDBKeyRange.bound([scope, -Infinity], [scope, Infinity]), "prev");
      request.onsuccess = () => {
        const cursor = request.result;
        if (!cursor) return;
        const [, read] = cursor.key as [string, number];
        seen += 1;
        if (seen > KEEP || now - read >= FOR) store.delete(cursor.primaryKey);
        cursor.continue();
      };
    }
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
      if (forgotten.has(scope)) return;
      pending.set(`${scope}\u0000${uri}`, { scope, uri, build, ...cached });
      flushing ??= requestAnimationFrame(() => { void flush().catch(() => { /* a private window keeps nothing */ }); });
    },
    async forget(scope) {
      // Nothing waiting is written for it, and nothing put for it after.
      forgotten.add(scope);
      for (const [key, row] of pending) if (row.scope === scope) pending.delete(key);
      try {
        const tx = (await open()).transaction(STORE, "readwrite"), index = tx.objectStore(STORE).index("scope");
        const request = index.openKeyCursor(IDBKeyRange.only(scope));
        request.onsuccess = () => { const cursor = request.result; if (cursor) { tx.objectStore(STORE).delete(cursor.primaryKey); cursor.continue(); } };
        await done(tx);
      } catch { /* nothing kept */ }
    },
  };
}
