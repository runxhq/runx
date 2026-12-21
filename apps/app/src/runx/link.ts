/* The app's side of the link (runx docs/link.md): the code runx printed, a key
   pair the browser keeps and never lets out, the proof that the key is the
   one the code was typed with, and runx's proof in turn that the key it
   answers with is its own. Each session is then sealed between the app and
   that runx (seal.ts), so a relay can carry it without reading or forging it. */

/** A link, as the app keeps it: where the relay is, the home it reached, the client runx named it, its keys, and
    runx's link key (base64url SPKI), which signs each session runx opens. */
export type Link = { readonly relay: string; readonly home: string; readonly client: string; readonly keys: CryptoKeyPair; readonly runx: string; readonly signedIn?: true };

const CROCKFORD = /^[0-9ABCDEFGHJKMNPQRSTVWXYZ]{12}$/;
const bytes = (text: string) => new TextEncoder().encode(text);
const hex = (buffer: ArrayBuffer) => [...new Uint8Array(buffer)].map((b) => b.toString(16).padStart(2, "0")).join("");
export const base64url = (buffer: ArrayBuffer) => btoa(String.fromCharCode(...new Uint8Array(buffer))).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");

/** The code as runx minted it: twelve Crockford base32 characters, read as a person types them
    (any case, spaces or dashes, O for 0 and I or L for 1). Null when it can't be one. */
export function readCode(typed: string): string | null {
  const code = typed.toUpperCase().replace(/[\s-]/g, "").replace(/O/g, "0").replace(/[IL]/g, "1");
  return CROCKFORD.test(code) ? code : null;
}

/** A key pair whose private half the browser keeps: it signs and can't be read out. */
export const makeKeys = () => crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, false, ["sign", "verify"]) as Promise<CryptoKeyPair>;

/** What the relay is sent to link: the code's digest, never the code, and a proof only the code's holder can make. */
export async function linkRequest(code: string, name: string, keys: CryptoKeyPair) {
  const spki = await crypto.subtle.exportKey("spki", keys.publicKey);
  const hmac = await crypto.subtle.importKey("raw", bytes(code), { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  return {
    code: `sha256:${hex(await crypto.subtle.digest("SHA-256", bytes(code)))}`,
    name,
    key: base64url(spki),
    proof: base64url(await crypto.subtle.sign("HMAC", hmac, spki)),
  };
}

/** runx's proof, keyed by the code, that `runx` is the key of the runx that printed it. */
export async function runxProof(code: string, home: string, client: string, runx: string, key: string): Promise<string> {
  const hmac = await crypto.subtle.importKey("raw", bytes(code), { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  return base64url(await crypto.subtle.sign("HMAC", hmac, bytes(`runx-link-1\n${home}\n${client}\n${runx}\n${key}`)));
}

/** Links to the runx waiting on `code` through the relay at `relay`, once runx proves its key with the code; a refusal
    is thrown in its words. */
export async function link(relay: string, typed: string, name: string, options: { readonly fetch?: typeof fetch; readonly keys?: CryptoKeyPair } = {}): Promise<Link> {
  const code = readCode(typed);
  if (!code) throw new Error("A code is twelve letters and digits, as runx link prints it.");
  const keys = options.keys ?? await makeKeys();
  const asked = await linkRequest(code, name, keys);
  const response = await (options.fetch ?? fetch)(`${relay}/link/clients`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(asked) });
  const body = await response.json().catch(() => ({})) as { client?: string; home?: string; runx?: string; proof?: string; error?: string };
  if (!response.ok || !body.client || !body.home) throw new Error(body.error ?? `the relay answered ${response.status}`);
  if (!body.runx || body.proof !== await runxProof(code, body.home, body.client, body.runx, asked.key)) {
    throw new Error("runx's answer doesn't prove its key with this code, so this browser didn't link: run runx link for a new code.");
  }
  return { relay, home: body.home, client: body.client, keys, runx: body.runx };
}

/* The link is kept in the browser's IndexedDB, which holds a key pair as it
   is: the private key goes in unreadable and comes back unreadable. */
const DB = "runx", STORE = "link", KEY = "link";
function database(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const open = indexedDB.open(DB, 1);
    open.onupgradeneeded = () => open.result.createObjectStore(STORE);
    open.onsuccess = () => resolve(open.result);
    open.onerror = () => reject(open.error);
  });
}
async function inStore<T>(mode: IDBTransactionMode, act: (store: IDBObjectStore) => IDBRequest<T>): Promise<T> {
  const db = await database();
  try {
    return await new Promise<T>((resolve, reject) => {
      const transaction = db.transaction(STORE, mode);
      const request = act(transaction.objectStore(STORE));
      transaction.oncomplete = () => resolve(request.result);
      transaction.onabort = () => reject(transaction.error ?? new Error("The browser couldn't save the link."));
    });
  } finally { db.close(); }
}
/** The kept link. One made before sessions were sealed has no runx key, so the browser links again once. */
export const readLink = () => inStore<Link | undefined>("readonly", (store) => store.get(KEY)).then((kept) => kept?.runx ? kept : undefined).catch(() => undefined);
export const keepLink = (link: Link) => inStore("readwrite", (store) => store.put(link, KEY));
export const forgetLink = () => inStore("readwrite", (store) => store.delete(KEY));
