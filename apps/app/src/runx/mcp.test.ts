import { describe, expect, it, vi } from "vitest";

import { mcpSource } from "./mcp.js";

/** A runx MCP server in miniature: it answers a POST as JSON or as an event
    stream, and holds a GET stream it pushes notifications down. */
function fakeRunx(streamed: boolean) {
  const seen: { method: string; params?: any; session?: string | null }[] = [];
  let push: ((text: string) => void) | null = null;
  let opened!: () => void, subscribed!: () => void;
  const listening = new Promise<void>((resolve) => (opened = resolve)), subscribe = new Promise<void>((resolve) => (subscribed = resolve));
  const sse = (messages: object[]) => messages.map((m) => `event: message\ndata: ${JSON.stringify(m)}\n\n`).join("");
  const fetch = async (_url: string | URL | Request, init?: RequestInit): Promise<Response> => {
    const headers = new Headers(init?.headers);
    if (init?.method === "GET") {
      const body = new ReadableStream<Uint8Array>({ start(controller) { push = (text) => controller.enqueue(new TextEncoder().encode(text)); opened(); } });
      return new Response(body, { headers: { "content-type": "text/event-stream" } });
    }
    const message = JSON.parse(String(init?.body));
    seen.push({ method: message.method, params: message.params, session: headers.get("mcp-session-id") });
    if (message.method === "resources/subscribe") subscribed();
    if (message.id == null) return new Response(null, { status: 202 });
    const result = message.method === "initialize" ? { protocolVersion: "2025-06-18", capabilities: { resources: { subscribe: true } }, serverInfo: { name: "runx" } }
      : message.method === "resources/read" ? { contents: [{ uri: message.params.uri, mimeType: "application/json", text: JSON.stringify({ schema: "runx.loops.v1", loops: [] }) }] }
      : message.method === "tools/call" && message.params.name === "loop_stop" ? { isError: true, content: [{ type: "text", text: "the loop changed since you read it" }] }
      : message.method === "tools/call" ? { structuredContent: { said: "outreach runs now", at: { w_1: 7 } }, content: [{ type: "text", text: "outreach runs now" }] }
      : {};
    const answer = { jsonrpc: "2.0", id: message.id, result };
    const responseHeaders = { "mcp-session-id": "s-1", "content-type": streamed ? "text/event-stream" : "application/json" };
    return new Response(streamed ? sse([{ jsonrpc: "2.0", method: "notifications/progress", params: {} }, answer]) : JSON.stringify(answer), { headers: responseHeaders });
  };
  return { fetch: fetch as typeof globalThis.fetch, seen, listening, subscribe, notify: (uri: string) => push?.(sse([{ jsonrpc: "2.0", method: "notifications/resources/updated", params: { uri } }])) };
}

describe.each([false, true])("runx over MCP, answers streamed: %s", (streamed) => {
  it("initializes once, then reads a view and runs a command in its session", async () => {
    const runx = fakeRunx(streamed);
    const source = mcpSource("https://relay.example/mcp", { fetch: runx.fetch });

    expect((await source.read("runx://loops"))[0]).toEqual({ schema: "runx.loops.v1", loops: [] });
    expect(await source.call("loop_run_now", { workspace: "w_1", loop: "outreach" })).toEqual({ said: "outreach runs now", at: { w_1: 7 } });

    expect(runx.seen.map((m) => m.method)).toEqual(["initialize", "notifications/initialized", "resources/read", "tools/call"]);
    expect(runx.seen.at(-1)).toMatchObject({ params: { name: "loop_run_now", arguments: { workspace: "w_1", loop: "outreach" } }, session: "s-1" });
  });

  it("says runx's refusal in runx's words", async () => {
    const source = mcpSource("https://relay.example/mcp", { fetch: fakeRunx(streamed).fetch });
    await expect(source.call("loop_stop", { workspace: "w_1", loop: "outreach" })).rejects.toThrow("the loop changed since you read it");
  });
});

describe("runx's updates over MCP", () => {
  it("subscribes to a watched view and calls back when runx says it moved", async () => {
    const runx = fakeRunx(false);
    const source = mcpSource("https://relay.example/mcp", { fetch: runx.fetch });
    const moved = new Promise<void>((resolve) => source.watch("runx://today", resolve));
    await Promise.all([runx.subscribe, runx.listening]);
    runx.notify("runx://today");
    await moved;
    expect(runx.seen.find((m) => m.method === "resources/subscribe")?.params).toEqual({ uri: "runx://today" });
  });
});

describe("runx over a link", () => {
  it("begins again when runx forgets its session", async () => {
    let forget = true;
    const sessions: (string | null)[] = [];
    const fetch = (async (_url: string, init: RequestInit) => {
      const headers = new Headers(init.headers);
      const message = JSON.parse(String(init.body));
      sessions.push(headers.get("mcp-session-id"));
      if (message.method === "resources/read" && forget) { forget = false; return new Response(JSON.stringify({ code: "link_session_unknown", error: "no such session" }), { status: 404 }); }
      if (message.id == null) return new Response(null, { status: 202 });
      const result = message.method === "initialize" ? {} : { contents: [{ uri: "runx://today", text: "{}" }] };
      return new Response(JSON.stringify({ jsonrpc: "2.0", id: message.id, result }), { headers: { "content-type": "application/json", "mcp-session-id": `s-${sessions.filter((s) => s === null).length}` } });
    }) as typeof globalThis.fetch;
    const source = mcpSource("https://relay.example/link/mcp", { fetch });

    expect((await source.read("runx://today"))[0]).toEqual({});
    expect(sessions).toEqual([null, "s-1", "s-1", null, "s-2", "s-2"]);
  });
});

/** A relay with a runx behind it that can go offline, forget its sessions as a
    restarted runx does, or stop knowing the client; each request it gets is
    seen, and a test can wait on one by what it is. */
function fakeRelay() {
  let mode: "up" | "offline" | "unlinked" | "gateway" = "up", sessions = 0;
  const known = new Set<string>(), seen: { method: string; session: string | null }[] = [], waits: { test: (m: { method: string; session: string | null }) => boolean; resolve: () => void }[] = [];
  const json = (status: number, body: object, session?: string) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json", ...(session ? { "mcp-session-id": session } : {}) } });
  const fetch = (async (_url: string, init: RequestInit) => {
    const session = new Headers(init.headers).get("mcp-session-id");
    if (mode === "offline") return json(503, { code: "link_runx_offline", error: "runx isn't connected" });
    if (mode === "gateway") return new Response("", { status: 502, headers: { "content-type": "text/plain" } });
    const unknown = () => json(404, { code: "link_session_unknown", error: "no such session; initialize again" });
    if (init.method === "GET") return session && known.has(session) ? new Response(new ReadableStream(), { headers: { "content-type": "text/event-stream" } }) : unknown();
    const message = JSON.parse(String(init.body));
    const entry = { method: message.method as string, session };
    seen.push(entry);
    for (const wait of waits.splice(0)) if (wait.test(entry)) wait.resolve(); else waits.push(wait);
    if (message.method === "initialize") {
      if (mode === "unlinked") return json(410, { code: "link_session_closed", error: "runx closed the session: it doesn't know this client, or this session" });
      const id = `s-${++sessions}`;
      known.add(id);
      return json(200, { jsonrpc: "2.0", id: message.id, result: {} }, id);
    }
    if (!session || !known.has(session)) return unknown();
    if (message.id == null) return new Response(null, { status: 202 });
    return json(200, { jsonrpc: "2.0", id: message.id, result: message.method === "resources/read" ? { contents: [{ uri: message.params.uri, text: JSON.stringify({ session }) }] } : {} }, session);
  }) as typeof globalThis.fetch;
  const until = (test: (m: { method: string; session: string | null }) => boolean) => new Promise<void>((resolve) => (seen.some(test) ? resolve() : waits.push({ test, resolve })));
  return { fetch, seen, until, set: (to: typeof mode) => (mode = to), restart: () => known.clear() };
}

describe("the way to runx, kept", () => {
  it("renews a concurrently closed session once without rejecting its browser", async () => {
    const relay = fakeRelay();
    const held: ((response: Response) => void)[] = [];
    const source = mcpSource("https://relay.example/link/mcp", {
      fetch: async (url, init) => {
        const id = new Headers(init?.headers).get("mcp-session-id");
        if (id === "s-1" && JSON.parse(String(init?.body)).method === "resources/read") {
          return new Promise<Response>((resolve) => held.push(resolve));
        }
        return relay.fetch(url, init);
      },
    });
    const states: string[] = [];
    source.link!((state) => states.push(state.ok ? "ok" : state.why));
    await source.ask("ping", {});
    const reads = [source.read("runx://today"), source.read("runx://loops")];
    await Promise.resolve();
    expect(held).toHaveLength(2);
    for (const release of held) release(Response.json({ code: "link_session_closed" }, { status: 410 }));
    expect(await Promise.all(reads)).toEqual([[{ session: "s-2" }], [{ session: "s-2" }]]);
    expect(states).toEqual(["ok"]);
    source.close();
  });
  it("says runx is offline, and that it's back, beginning a session that failed to begin", async () => {
    const relay = fakeRelay();
    relay.set("offline");
    const source = mcpSource("https://relay.example/link/mcp", { fetch: relay.fetch });
    const states: string[] = [];
    source.link!((state) => states.push(state.ok ? "ok" : state.why));

    await expect(source.read("runx://today")).rejects.toThrow("runx isn't connected");
    relay.set("up");
    expect((await source.read("runx://today"))[0]).toEqual({ session: "s-1" });
    expect(states).toEqual(["ok", "offline", "ok"]);
  });

  it("begins again with a runx that restarted, renews what it watched and reads it again", async () => {
    const relay = fakeRelay();
    const source = mcpSource("https://relay.example/link/mcp", { fetch: relay.fetch });
    let moved = 0;
    const stop = source.watch("runx://today", () => moved++);
    await relay.until((m) => m.method === "resources/subscribe");

    relay.restart();
    expect((await source.read("runx://loops"))[0]).toEqual({ session: "s-2" });
    expect(relay.seen.filter((m) => m.method === "resources/subscribe").map((m) => m.session)).toEqual(["s-1", "s-2"]);
    expect(moved).toBe(1);
    stop();
  });

  it("says runx can't be reached when what stands in front of the relay answers for it", async () => {
    const relay = fakeRelay();
    relay.set("gateway");
    const source = mcpSource("https://relay.example/link/mcp", { fetch: relay.fetch });
    const states: string[] = [];
    source.link!((state) => states.push(state.ok ? "ok" : state.why));

    await expect(source.read("runx://today")).rejects.toThrow("502");
    relay.set("up");
    await source.read("runx://today");
    expect(states).toEqual(["ok", "unreachable", "ok"]);
  });

  it("says when runx no longer knows this client, in the relay's words", async () => {
    const relay = fakeRelay();
    relay.set("unlinked");
    const source = mcpSource("https://relay.example/link/mcp", { fetch: relay.fetch });
    const states: string[] = [];
    source.link!((state) => states.push(state.ok ? "ok" : state.why));

    await expect(source.read("runx://today")).rejects.toThrow("runx closed the session");
    expect(states).toEqual(["ok", "unlinked"]);
  });
});

describe("the update stream, kept", () => {
  it("gives up a stream that goes quiet past the relay's heartbeat, opens another, and reads what it watched again", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      const gets: number[] = [];
      let reads = 0;
      const fetch = (async (_url: string, init: RequestInit) => {
        if (init.method === "GET") { gets.push(gets.length); return new Response(new ReadableStream(), { headers: { "content-type": "text/event-stream" } }); }
        const message = JSON.parse(String(init.body));
        if (message.id == null) return new Response(null, { status: 202 });
        if (message.method === "resources/read") reads++;
        return new Response(JSON.stringify({ jsonrpc: "2.0", id: message.id, result: message.method === "resources/read" ? { contents: [{ uri: "runx://today", text: "{}" }] } : {} }), { headers: { "content-type": "application/json", "mcp-session-id": "s-1" } });
      }) as typeof globalThis.fetch;
      const source = mcpSource("https://relay.example/link/mcp", { fetch });
      let moved = 0;
      const stop = source.watch("runx://today", () => moved++);
      await vi.waitFor(() => expect(gets).toHaveLength(1));

      await vi.advanceTimersByTimeAsync(45_000);
      await vi.advanceTimersByTimeAsync(1_000);
      await vi.waitFor(() => expect(gets).toHaveLength(2));
      expect(moved).toBe(1);
      expect(reads).toBe(0);
      stop();
    } finally { vi.useRealTimers(); }
  });
});

it("does not replay a command whose response was lost", async () => {
  const server = fakeRunx(false);
  let calls = 0;
  const source = mcpSource("https://relay.example/link/mcp", { fetch: async (input, init) => {
    if (JSON.parse(String(init?.body)).method === "tools/call") {
      calls++;
      return new Response(null, { status: 410 });
    }
    return server.fetch(input, init);
  } });
  await expect(source.call("loop_run_now", { workspace: "w_1", loop: "outreach" })).rejects.toThrow("Check the result");
  expect(calls).toBe(1);
  expect((await source.read("runx://loops"))[0]).toEqual({ schema: "runx.loops.v1", loops: [] });
});
