/* The app's side of the link (runx docs/link.md): the code runx printed, a key
   pair the browser keeps and never lets out, the proof that the key is the
   one the code was typed with, and a signature on every message, so a relay
   can carry the app's MCP to a person's runx without being able to forge it. */

/** A link, as the app keeps it: where the relay is, the home it reached, the client runx named it, and its keys. */
export type Link = { readonly relay: string; readonly home: string; readonly client: string; readonly keys: CryptoKeyPair };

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

/** Links to the runx waiting on `code` through the relay at `relay`; its refusal is thrown in its words. */
export async function link(relay: string, typed: string, name: string, options: { readonly fetch?: typeof fetch; readonly keys?: CryptoKeyPair } = {}): Promise<Link> {
  const code = readCode(typed);
  if (!code) throw new Error("A code is twelve letters and digits, as runx link prints it.");
  const keys = options.keys ?? await makeKeys();
  const response = await (options.fetch ?? fetch)(`${relay}/link/clients`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(await linkRequest(code, name, keys)) });
  const body = await response.json().catch(() => ({})) as { client?: string; home?: string; error?: string };
  if (!response.ok || !body.client || !body.home) throw new Error(body.error ?? `the relay answered ${response.status}`);
  return { relay, home: body.home, client: body.client, keys };
}

/** The headers a linked client sends with a message: its home, its client id, when it signed, and the signature
    (ECDSA P-256 with SHA-256, as r and s, base64url) over `{time}\n{session}\n{body}`. */
export async function signed(link: Link, body: string, session: string, time = new Date()): Promise<Record<string, string>> {
  const at = time.toISOString();
  const signature = await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, link.keys.privateKey, bytes(`${at}\n${session}\n${body}`));
  return { "runx-home": link.home, "runx-client": link.client, "runx-time": at, "runx-signature": base64url(signature) };
}

/** The headers a linked client sends with a request the relay answers itself, never runx: signed over
    `runx-cloud\n{time}\n{METHOD} {path}\n{body}`, a first line no MCP message has, so neither is ever taken for the
    other. A session's stream signs its session as its body. */
export async function relaySigned(link: Link, method: string, path: string, body: string, time = new Date()): Promise<Record<string, string>> {
  const at = time.toISOString();
  const signature = await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, link.keys.privateKey, bytes(`runx-cloud\n${at}\n${method.toUpperCase()} ${path}\n${body}`));
  return { "runx-home": link.home, "runx-client": link.client, "runx-time": at, "runx-signature": base64url(signature) };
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
export const readLink = () => inStore<Link | undefined>("readonly", (store) => store.get(KEY)).catch(() => undefined);
export const keepLink = (link: Link) => inStore("readwrite", (store) => store.put(link, KEY));
export const forgetLink = () => inStore("readwrite", (store) => store.delete(KEY));
