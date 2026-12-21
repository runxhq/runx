import { describe, expect, it } from "vitest";

import { base64url, makeKeys, type Link } from "./link.js";
import { mcpSource } from "./mcp.js";
import { deriveKeys, open, openingWords, seal, sealed, transcript, unbase64url, type Keys } from "./seal.js";

const encoder = new TextEncoder(), decoder = new TextDecoder();
const hex = (bytes: Uint8Array) => Buffer.from(bytes).toString("hex");

/** runx's side of a sealed session, in miniature, behind a relay that can change what runx answers: the link key it
    signs each opening with, each session's keys, a view it reads, and a stream it tells a moved view down. What the
    relay carried from the app is kept. */
async function fakeRunx() {
  const linkKey = await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, false, ["sign", "verify"]) as CryptoKeyPair;
  const keys = await makeKeys();
  const link: Link = { relay: "https://relay.example", home: "h_1", client: "client_1", keys, runx: base64url(await crypto.subtle.exportKey("spki", linkKey.publicKey)) };
  const sessions = new Map<string, { keys: Keys; said: number }>();
  const carried: string[] = [];
  let changing = false, opened = 0, push: ((text: string) => void) | null = null, listening!: () => void;
  const streamOpen = new Promise<void>((resolve) => (listening = resolve));

  async function answer(id: string, message: object, extra: Record<string, string> = {}) {
    const session = sessions.get(id)!, seq = ++session.said;
    const sealedBytes = await seal(session.keys.runx, seq, `answer /link/mcp ${id}`, encoder.encode(JSON.stringify(message)));
    if (changing) sealedBytes[0]! ^= 1;
    return new Response(base64url(sealedBytes.buffer), { headers: { "content-type": "text/plain", "mcp-session-id": id, "runx-seq": String(seq), ...extra } });
  }

  const fetch = (async (_url: string, init: RequestInit) => {
    const headers = new Headers(init.headers), method = init.method ?? "GET", id = headers.get("mcp-session-id");
    if (!id) {
      const body = String(init.body), point = headers.get("runx-seal")!;
      const signedBy = await crypto.subtle.verify({ name: "ECDSA", hash: "SHA-256" }, keys.publicKey, unbase64url(headers.get("runx-signature")!), encoder.encode(openingWords(headers.get("runx-time")!, point, body)));
      if (!signedBy) return new Response(JSON.stringify({ code: "link_signature_invalid" }), { status: 401 });
      const ours = await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, false, ["deriveBits"]) as CryptoKeyPair;
      const theirs = base64url(await crypto.subtle.exportKey("raw", ours.publicKey));
      const session = `s_${++opened}`, said = transcript(link.home, link.client, session, point, theirs);
      const appPoint = await crypto.subtle.importKey("raw", unbase64url(point), { name: "ECDH", namedCurve: "P-256" }, false, []);
      sessions.set(session, { keys: await deriveKeys(await crypto.subtle.deriveBits({ name: "ECDH", public: appPoint }, ours.privateKey, 256), said), said: 0 });
      const signature = base64url(await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, linkKey.privateKey, encoder.encode(said)));
      return answer(session, { jsonrpc: "2.0", id: JSON.parse(body).id, result: { serverInfo: { name: "runx" } } }, { "runx-seal": theirs, "runx-seal-signature": signature });
    }
    const session = sessions.get(id)!, seq = Number(headers.get("runx-seq"));
    if (method === "GET") {
      await open(session.keys.app, seq, `GET /link/mcp ${id}`, unbase64url(headers.get("runx-sealed")!));
      const body = new ReadableStream<Uint8Array>({ start(controller) { push = (text) => controller.enqueue(encoder.encode(text)); listening(); } });
      return new Response(body, { headers: { "content-type": "text/event-stream", "mcp-session-id": id } });
    }
    carried.push(String(init.body));
    const message = JSON.parse(decoder.decode(await open(session.keys.app, seq, `POST /link/mcp ${id}`, unbase64url(String(init.body)))));
    if (message.id == null) return new Response(null, { status: 202, headers: { "mcp-session-id": id } });
    const result = message.method === "resources/read" ? { contents: [{ uri: message.params.uri, text: JSON.stringify({ schema: "runx.loops.v1", loops: ["outreach"] }) }] } : {};
    return answer(id, { jsonrpc: "2.0", id: message.id, result });
  }) as typeof globalThis.fetch;

  /** runx tells the session's stream that `uri` moved, sealed; and a beat. */
  async function moved(uri: string) {
    const [id, session] = [...sessions].at(-1)!, seq = ++session.said;
    const sealedBytes = await seal(session.keys.runx, seq, `event /link/mcp ${id}`, encoder.encode(JSON.stringify({ jsonrpc: "2.0", method: "notifications/resources/updated", params: { uri } })));
    push?.(`: beat\n\nid: ${seq}\nevent: message\ndata: ${base64url(sealedBytes.buffer)}\n\n`);
  }
  return { link, fetch, carried, streamOpen, moved, change: () => (changing = true) };
}

describe("a session sealed between the app and runx", () => {
  it("seals the bytes runx seals, from the same secret and transcript", async () => {
    const keys = await deriveKeys(Uint8Array.from({ length: 32 }, (_, i) => i + 1), "runx-seal-1\nh_1\nclient_1\ns_1\napp-point\nrunx-point");
    expect(hex(await seal(keys.app, 1, "POST /link/mcp s_1", encoder.encode('{"jsonrpc":"2.0"}')))).toBe("119db284e19ff53e5e2df4622fcfe6a39f9399383765dc530988ef7c83dab5a495");
    expect(hex(await seal(keys.runx, 7, "answer /link/mcp s_1", encoder.encode('{"id":1}')))).toBe("481d9b8f51417dd725d256122fa61017987c810b13846de1");
  });

  it("reads a view and hears a watched one move, while the relay carries nothing it can read", async () => {
    const runx = await fakeRunx();
    const source = mcpSource("https://relay.example/link/mcp", { fetch: sealed(runx.link, runx.fetch) });
    expect((await source.read("runx://loops"))[0]).toEqual({ schema: "runx.loops.v1", loops: ["outreach"] });
    const moved = new Promise<void>((resolve) => source.watch("runx://today", resolve));
    await runx.streamOpen;
    await runx.moved("runx://today");
    await moved;
    expect(runx.carried.length).toBeGreaterThan(2);
    for (const body of runx.carried) expect(body).not.toMatch(/runx:\/\/|jsonrpc|method/);
  });

  it("refuses runx's answer once something between changed it", async () => {
    const runx = await fakeRunx();
    runx.change();
    const source = mcpSource("https://relay.example/link/mcp", { fetch: sealed(runx.link, runx.fetch) });
    await expect(source.read("runx://loops")).rejects.toThrow("didn't open");
  });

  it("refuses a session that the runx it linked to didn't open", async () => {
    const runx = await fakeRunx();
    const other = await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, true, ["sign", "verify"]) as CryptoKeyPair;
    const link = { ...runx.link, runx: base64url(await crypto.subtle.exportKey("spki", other.publicKey)) };
    const source = mcpSource("https://relay.example/link/mcp", { fetch: sealed(link, runx.fetch) });
    await expect(source.read("runx://loops")).rejects.toThrow("wasn't opened by the runx this browser linked to");
  });
});

it.each([201, 202, 204, 206])("rejects an unverified %i opening", async (status) => {
  const runx = await fakeRunx();
  const source = mcpSource("https://relay.example/link/mcp", { fetch: sealed(runx.link, async () => new Response(null, { status })) });
  await expect(source.ask("ping", {})).rejects.toThrow("prove this session");
});
