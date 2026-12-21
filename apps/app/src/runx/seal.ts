/* A link's sessions, sealed between the app and runx (runx docs/link.md, "Sessions"). Each session gets its own
   ECDH P-256 key, whose private half the browser never lets out, and its opening is signed with the key the browser
   linked with. runx answers with its own point, signed by the link key the app checked when it linked, and both ends
   derive the session's keys with HKDF-SHA256 over the transcript. Every message after is sealed with AES-256-GCM under
   a number neither end uses twice, so a relay or a proxy between them carries bytes it can't read, change or replay.

   `sealed` wraps fetch: mcp.ts sends and reads plain JSON-RPC, and the sealing happens on the way. */
import { base64url, type Link } from "./link.js";

const VERSION = "runx-seal-1";
/** The numbers one end remembers the other sealed with: one older than these is refused. */
const HEARD_KEPT = 1024;
const encoder = new TextEncoder(), decoder = new TextDecoder();

export const unbase64url = (text: string) =>
  Uint8Array.from(atob(text.replace(/-/g, "+").replace(/_/g, "/").padEnd(Math.ceil(text.length / 4) * 4, "=")), (c) => c.charCodeAt(0));

/** What runx signs as a session opens: whose session, which, and both its points. */
export const transcript = (home: string, client: string, session: string, appPoint: string, runxPoint: string) =>
  `${VERSION}\n${home}\n${client}\n${session}\n${appPoint}\n${runxPoint}`;
/** What the app signs to open a session: when, its session's point, and the `initialize` it sends. */
export const openingWords = (time: string, point: string, body: string) => `runx-link-2\n${time}\n${point}\n${body}`;
const requestWords = (method: string, session: string) => `${method} /link/mcp ${session}`;
const answerWords = (session: string) => `answer /link/mcp ${session}`;
const eventWords = (session: string) => `event /link/mcp ${session}`;

/** A session's two keys: the app's seals what it sends, runx's what runx sends. */
export type Keys = { readonly app: CryptoKey; readonly runx: CryptoKey };

/** The keys an ECDH secret gives for a transcript. */
export async function deriveKeys(secret: BufferSource, said: string): Promise<Keys> {
  const salt = await crypto.subtle.digest("SHA-256", encoder.encode(said));
  const input = await crypto.subtle.importKey("raw", secret, "HKDF", false, ["deriveKey"]);
  const key = (side: "app" | "runx") => crypto.subtle.deriveKey({ name: "HKDF", hash: "SHA-256", salt, info: encoder.encode(`${VERSION} ${side}`) }, input, { name: "AES-GCM", length: 256 }, false, ["encrypt", "decrypt"]);
  return { app: await key("app"), runx: await key("runx") };
}

/** Its `seq`th nonce: four zero bytes, then the number as eight bytes big-endian. */
function nonce(seq: number): Uint8Array<ArrayBuffer> {
  const bytes = new Uint8Array(12);
  new DataView(bytes.buffer).setBigUint64(4, BigInt(seq));
  return bytes;
}

/** `plain`, sealed with `key` as its `seq`th, with `words` bound to it. */
export async function seal(key: CryptoKey, seq: number, words: string, plain: BufferSource): Promise<Uint8Array<ArrayBuffer>> {
  return new Uint8Array(await crypto.subtle.encrypt({ name: "AES-GCM", iv: nonce(seq), additionalData: encoder.encode(words) }, key, plain));
}

/** What `key` sealed as its `seq`th with `words`; it throws for anything else. */
export async function open(key: CryptoKey, seq: number, words: string, sealed: BufferSource): Promise<Uint8Array<ArrayBuffer>> {
  return new Uint8Array(await crypto.subtle.decrypt({ name: "AES-GCM", iv: nonce(seq), additionalData: encoder.encode(words) }, key, sealed));
}

/** The numbers the other end has sealed with: each is taken once, so nothing it sent is taken again. */
class Heard {
  private floor = 0;
  private readonly used = new Set<number>();
  take(seq: number): boolean {
    if (!Number.isSafeInteger(seq) || seq <= this.floor || this.used.has(seq)) return false;
    this.used.add(seq);
    if (this.used.size > HEARD_KEPT) {
      const oldest = Math.min(...this.used);
      this.used.delete(oldest);
      this.floor = oldest;
    }
    return true;
  }
}

type Session = { readonly keys: Keys; sent: number; readonly heard: Heard };

const coded = (status: number, code: string, error: string) =>
  new Response(JSON.stringify({ code, error }), { status, headers: { "content-type": "application/json" } });

/** fetch for `link`'s sessions: `initialize` opens one sealed, everything after is sealed in it, and runx's answers and
    events come back opened. Something between that changes a message is answered 502, in words that say so. */
export function sealed(link: Link, send: typeof fetch = fetch.bind(globalThis)): typeof fetch {
  const sessions = new Map<string, Session>();
  const runxKey = crypto.subtle.importKey("spki", unbase64url(link.runx), { name: "ECDSA", namedCurve: "P-256" }, false, ["verify"]);

  async function opening(input: RequestInfo | URL, init: RequestInit, headers: Headers): Promise<Response> {
    const body = String(init.body ?? "");
    const pair = await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, false, ["deriveBits"]) as CryptoKeyPair;
    const point = base64url(await crypto.subtle.exportKey("raw", pair.publicKey));
    const time = new Date().toISOString();
    const signature = await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, link.keys.privateKey, encoder.encode(openingWords(time, point, body)));
    for (const [name, value] of Object.entries({ "runx-home": link.home, "runx-client": link.client, "runx-time": time, "runx-signature": base64url(signature), "runx-seal": point })) headers.set(name, value);
    const response = await send(input, { ...init, headers });
    if (response.status !== 200) return response.ok
      ? coded(502, "link_session_unsealed", "runx didn't prove this session")
      : response;
    const id = response.headers.get("mcp-session-id"), theirs = response.headers.get("runx-seal"), signed = response.headers.get("runx-seal-signature");
    if (!id || !theirs || !signed) return coded(502, "link_session_unsealed", "runx opened the session without sealing it");
    const said = transcript(link.home, link.client, id, point, theirs);
    if (!await crypto.subtle.verify({ name: "ECDSA", hash: "SHA-256" }, await runxKey, unbase64url(signed), encoder.encode(said))) {
      return coded(502, "link_session_unproven", "the session wasn't opened by the runx this browser linked to");
    }
    const public_ = await crypto.subtle.importKey("raw", unbase64url(theirs), { name: "ECDH", namedCurve: "P-256" }, false, []);
    const secret = await crypto.subtle.deriveBits({ name: "ECDH", public: public_ }, pair.privateKey, 256);
    const session: Session = { keys: await deriveKeys(secret, said), sent: 0, heard: new Heard() };
    sessions.set(id, session);
    return answered(response, session, id);
  }

  /** runx's sealed answer, opened. */
  async function answered(response: Response, session: Session, id: string): Promise<Response> {
    const seq = Number(response.headers.get("runx-seq"));
    try {
      if (!session.heard.take(seq)) throw new Error("again");
      const plain = await open(session.keys.runx, seq, answerWords(id), unbase64url(await response.text()));
      return new Response(plain, { status: 200, headers: { "content-type": "application/json", "mcp-session-id": id } });
    } catch {
      return coded(502, "link_message_unopened", "runx's answer didn't open: something between changed or repeated it");
    }
  }

  /** runx's stream, each sealed event opened as it comes; a beat passes as it is, and an event sent again is dropped. */
  function streamed(response: Response, session: Session, id: string): Response {
    const reader = response.body!.getReader();
    let buffer = "";
    const events = new ReadableStream<Uint8Array>({
      async pull(controller) {
        for (;;) {
          const cut = buffer.indexOf("\n\n");
          if (cut >= 0) {
            const event = buffer.slice(0, cut);
            buffer = buffer.slice(cut + 2);
            const field = (name: string) => event.split("\n").find((line) => line.startsWith(`${name}:`))?.slice(name.length + 1).trim();
            const seq = field("id"), data = field("data");
            if (seq == null || data == null) { controller.enqueue(encoder.encode(`${event}\n\n`)); return; }
            if (!session.heard.take(Number(seq))) continue;
            try {
              const plain = await open(session.keys.runx, Number(seq), eventWords(id), unbase64url(data));
              controller.enqueue(encoder.encode(`event: message\ndata: ${decoder.decode(plain)}\n\n`));
            } catch {
              controller.error(new Error("runx's event didn't open: something between changed it"));
            }
            return;
          }
          const { done, value } = await reader.read();
          if (done) { controller.close(); return; }
          buffer += decoder.decode(value, { stream: true }).replace(/\r\n/g, "\n");
        }
      },
      cancel(reason) { return reader.cancel(reason); },
    });
    return new Response(events, { status: 200, headers: { "content-type": "text/event-stream", "mcp-session-id": id } });
  }

  return async (input, init = {}) => {
    const headers = new Headers(init.headers);
    const method = (init.method ?? "GET").toUpperCase();
    const id = headers.get("mcp-session-id");
    if (!id) return opening(input, init, headers);
    const session = sessions.get(id);
    // A session this page didn't open, or opened before runx forgot it, is begun again.
    if (!session) return coded(404, "link_session_unknown", "no such session; initialize again");
    const seq = ++session.sent;
    headers.set("runx-home", link.home);
    headers.set("runx-seq", String(seq));
    const words = requestWords(method, id);
    let response: Response;
    if (method === "POST") {
      headers.set("content-type", "text/plain");
      const body = await seal(session.keys.app, seq, words, encoder.encode(String(init.body ?? "")));
      response = await send(input, { ...init, headers, body: base64url(body.buffer) });
    } else {
      headers.set("runx-sealed", base64url((await seal(session.keys.app, seq, words, new Uint8Array())).buffer));
      response = await send(input, { ...init, headers });
    }
    if (response.status === 404 || response.status === 410 || method === "DELETE") sessions.delete(id);
    if (!response.ok) return response;
    if (method === "DELETE" && response.status === 204) return response;
    if (method === "POST" && response.status === 202 && JSON.parse(String(init.body)).id == null
      && !(await response.clone().text())) return response;
    if (response.status !== 200 || (method === "GET" && !response.body)) {
      return coded(502, "link_message_unopened", "runx didn't seal its answer");
    }
    return method === "POST" ? answered(response, session, id) : streamed(response, session, id);
  };
}
