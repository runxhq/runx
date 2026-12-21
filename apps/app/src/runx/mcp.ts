/* A person's runx over MCP, on the always-on runx's port (control.md §6):
   views are resources, commands are tools, and a view that moves is a
   `notifications/resources/updated`. Streamable HTTP: each request is a POST
   whose answer is JSON or an event stream, and a GET holds the stream runx
   sends its notifications on.

   It keeps itself connected: a session runx no longer knows is begun again,
   with every subscription renewed and every watched view read again, and how
   the way to runx stands is said to whoever listens, in the relay's words.
   Over a link, the fetch it's given seals each session (seal.ts). */
import type { Args, Executed, LinkState, Source, Tool, ToolSpec } from "./source.js";
import { Refused } from "./source.js";

const PROTOCOL = "2025-06-18";
type Message = { jsonrpc: "2.0"; id?: number; method?: string; params?: any; result?: any; error?: { code: number; message: string } };
type Fetch = typeof fetch;
type Down = Extract<LinkState, { ok: false }>["why"];

/** How long the update stream may go without a byte: the relay beats every 15 s, so silence past this is a
    stream that died somewhere between, whatever the connection still says. */
const QUIET_MS = 45_000;

/** What a relay's coded refusal says about the way to runx; anything else is runx's own answer. */
const DOWN: Record<string, Down> = { link_runx_offline: "offline", link_runx_silent: "silent", link_session_closed: "unlinked", link_home_unknown: "unlinked", link_sign_in_required: "signed_out", link_sign_in_refused: "signed_out", link_sign_in_unavailable: "unverified", link_session_unproven: "unverified", link_session_unsealed: "unverified" };

/** A source on runx's MCP, which can also ask a method of its own: the link's notifications. */
export type McpSource = Source & { close(): void; ask(method: string, params: object): Promise<any> };

export function mcpSource(endpoint: string, options: { fetch?: Fetch } = {}): McpSource {
  const send = options.fetch ?? fetch.bind(globalThis);
  let session: string | null = null;
  let ready: Promise<void> | null = null;
  const lifetime = new AbortController();
  let begun = 0;
  let next = 1;
  const watchers = new Map<string, Set<() => void>>();
  let listening: AbortController | null = null;
  let state: LinkState = { ok: true };
  const listeners = new Set<(state: LinkState) => void>();

  /** Says how the way to runx stands, when that changes; coming back, every watched view is read again. */
  function settle(now: LinkState) {
    const was = state;
    if (now.ok ? was.ok : !was.ok && was.why === now.why) return;
    state = now.ok || was.ok ? now : { ...now, since: was.since };
    for (const listener of listeners) listener(state);
    if (now.ok && !was.ok) everyView();
  }
  const down = (why: Down, said: string) => settle({ ok: false, why, said, since: Date.now() });
  function everyView() { for (const set of watchers.values()) for (const moved of set) queueMicrotask(moved); }
  function forgetSession() { session = null; ready = null; }

  const headers = (body: string | null): Record<string, string> => ({
    ...(body != null ? { "content-type": "application/json" } : {}),
    accept: body != null ? "application/json, text/event-stream" : "text/event-stream",
    "mcp-protocol-version": PROTOCOL,
    ...(session ? { "mcp-session-id": session } : {}),
  });
  /** A session the far end no longer knows: it's begun again once. */
  class Gone extends Error {}

  /** Sends to the relay; a relay it can't reach is said, and refused. */
  async function reach(init: RequestInit): Promise<Response> {
    lifetime.signal.throwIfAborted();
    const signal = init.signal ? AbortSignal.any([init.signal, lifetime.signal]) : lifetime.signal;
    try { return await send(endpoint, { ...init, signal, credentials: "include" }); }
    catch (error) {
      if ((error as Error)?.name === "AbortError") throw error;
      down("unreachable", "the relay can't be reached");
      throw new Refused("the relay can't be reached");
    }
  }

  /** A response the relay refused: the way to runx it says is down, or a refusal in its words. */
  async function refusal(response: Response): Promise<Refused> {
    const text = await response.text();
    let body: { code?: string; error?: string } = {};
    try { body = JSON.parse(text); } catch { /* not a coded refusal */ }
    const said = body.error ?? `${response.status} ${text.slice(0, 300)}`;
    // A gateway in front of the relay (a proxy, or the dev server) answers 502 to 504, uncoded, when the relay is down.
    const why = body.code ? DOWN[body.code] : [502, 503, 504].includes(response.status) ? "unreachable" : undefined;
    if (why) down(why, said);
    return new Refused(said);
  }

  /** Every message a response carries, whether its body is JSON or a stream; a stream quiet for `quiet` ms is given up. */
  async function messages(response: Response, each: (message: Message) => boolean | void, quiet?: number): Promise<void> {
    if (!(response.headers.get("content-type") ?? "").includes("text/event-stream")) {
      const text = await response.text();
      if (!text) return;
      const body = JSON.parse(text) as Message | Message[];
      for (const message of Array.isArray(body) ? body : [body]) if (each(message)) return;
      return;
    }
    const reader = response.body!.getReader(), decoder = new TextDecoder();
    const next = () => quiet == null ? reader.read() : new Promise<ReadableStreamReadResult<Uint8Array>>((resolve, reject) => {
      const timer = setTimeout(() => { void reader.cancel(); reject(new Error("the stream went quiet")); }, quiet);
      reader.read().then((read) => { clearTimeout(timer); resolve(read); }, (error) => { clearTimeout(timer); reject(error); });
    });
    let buffer = "";
    for (;;) {
      const { done, value } = await next();
      if (done) return;
      buffer += decoder.decode(value, { stream: true }).replace(/\r\n/g, "\n");
      let cut: number;
      while ((cut = buffer.indexOf("\n\n")) >= 0) {
        const event = buffer.slice(0, cut);
        buffer = buffer.slice(cut + 2);
        const data = event.split("\n").filter((line) => line.startsWith("data:")).map((line) => line.slice(5).replace(/^ /, "")).join("\n");
        if (data && each(JSON.parse(data) as Message)) { await reader.cancel(); return; }
      }
    }
  }

  function notice(message: Message) {
    if (message.method === "notifications/resources/updated") for (const moved of watchers.get(message.params?.uri) ?? []) moved();
  }

  async function post(message: Message): Promise<Message | null> {
    const body = JSON.stringify(message);
    const sent = session;
    const response = await reach({ method: "POST", headers: headers(body), body });
    // runx no longer knows the session: it's begun again. A new session closed at once is a client runx doesn't know.
    if (sent && message.method !== "initialize" && (response.status === 404 || response.status === 410)) {
      if (session === sent) forgetSession();
      throw new Gone();
    }
    if (!response.ok && response.status !== 202) throw await refusal(response);
    settle({ ok: true });
    if (message.method === "initialize") session = response.headers.get("mcp-session-id");
    if (message.id == null) return null;
    let answer: Message | null = null;
    await messages(response, (got) => { if (got.id === message.id) { answer = got; return true; } notice(got); });
    if (!answer) throw new Refused(`runx gave no answer to ${message.method}`);
    return answer;
  }

  async function request(method: string, params: object, again = true): Promise<any> {
    if (method !== "initialize") await begin();
    let answer: Message;
    try { answer = (await post({ jsonrpc: "2.0", id: next++, method, params }))!; }
    catch (error) {
      if (!(error instanceof Gone)) throw error;
      if (again && ["ping", "tools/list", "resources/read", "resources/subscribe", "resources/unsubscribe", "runx/notify/read"].includes(method)) {
        return request(method, params, false);
      }
      everyView();
      throw new Refused("The session closed before runx answered. Check the result before trying again.");
    }
    if (answer.error) throw new Refused(answer.error.message);
    return answer.result;
  }

  /** The session every request goes in, begun once; one that fails to begin is tried again next time. */
  function begin(): Promise<void> {
    if (ready) return ready;
    const starting = start().catch((error) => {
      if (ready === starting) ready = null;
      throw error;
    });
    ready = starting;
    return starting;
  }
  async function start(): Promise<void> {
    await request("initialize", { protocolVersion: PROTOCOL, capabilities: {}, clientInfo: { name: "runx-app", version: "0.12" } });
    await post({ jsonrpc: "2.0", method: "notifications/initialized" });
    // A session begun again has none of the last one's subscriptions, and missed what moved between them.
    if (begun++ === 0) return;
    for (const uri of watchers.keys()) await post({ jsonrpc: "2.0", id: next++, method: "resources/subscribe", params: { uri } }).catch(() => { /* the next read still shows where it is */ });
    everyView();
  }

  /** The stream runx sends notifications on, held open while anything watches, and opened again when it ends. */
  function listen() {
    if (listening) return;
    const stop = (listening = new AbortController());
    let opened = false;
    (async () => {
      for (let wait = 1000; !stop.signal.aborted; wait = Math.min(wait * 2, 30000)) {
        try {
          await begin();
          const sent = session;
          const response = await reach({ method: "GET", headers: headers(null), signal: stop.signal });
          if (response.status === 404 || response.status === 410) { if (sent === session) forgetSession(); wait = 500; }
          else if (!response.ok) await refusal(response);
          else {
            wait = 1000;
            settle({ ok: true });
            // A stream opened again missed whatever moved while it was shut.
            if (opened) everyView();
            opened = true;
            await messages(response, (message) => { notice(message); }, QUIET_MS);
          }
        } catch { /* runx is off or unreachable, as settled; try again */ }
        if (!stop.signal.aborted) await new Promise((resolve) => setTimeout(resolve, wait));
      }
    })();
  }

  return {
    kind: "runx",
    close() {
      lifetime.abort();
      listening?.abort();
      listeners.clear();
      watchers.clear();
      forgetSession();
    },
    ask: (method, params) => request(method, params),
    async read<T>(uri: string): Promise<readonly T[]> {
      const result = await request("resources/read", { uri });
      return ((result?.contents ?? []) as { text?: string }[]).map((content) => {
        if (!content?.text) throw new Refused(`runx gave nothing at ${uri}`);
        return JSON.parse(content.text) as T;
      });
    },
    async call<K extends Tool>(tool: K, args: Args[K]): Promise<Executed> {
      const result = await request("tools/call", { name: tool, arguments: args });
      const text = result?.content?.find((c: { type: string }) => c.type === "text")?.text as string | undefined;
      // runx names the field of the arguments a refusal is about, when it knows it, beside its words.
      if (result?.isError) throw new Refused(text ?? `${tool} was refused`, typeof result.structuredContent?.field === "string" ? result.structuredContent.field : undefined);
      return (result?.structuredContent ?? { said: text ?? "", at: {} }) as Executed;
    },
    async tools() {
      const result = await request("tools/list", {});
      return (result?.tools ?? []) as readonly ToolSpec[];
    },
    watch(uri, moved) {
      if (!watchers.has(uri)) {
        watchers.set(uri, new Set());
        request("resources/subscribe", { uri }).catch(() => { /* the next read still shows where it is */ });
      }
      watchers.get(uri)!.add(moved);
      listen();
      return () => {
        const set = watchers.get(uri);
        set?.delete(moved);
        if (set && !set.size) { watchers.delete(uri); request("resources/unsubscribe", { uri }).catch(() => {}); }
        if (!watchers.size) { listening?.abort(); listening = null; }
      };
    },
    link(changed) {
      listeners.add(changed);
      changed(state);
      return () => { listeners.delete(changed); };
    },
  };
}
