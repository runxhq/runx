import { createHash, createHmac } from "node:crypto";

import { describe, expect, it } from "vitest";

import { base64url, link, linkRequest, makeKeys, readCode, signed } from "./link.js";

const b64 = (text: string) => Buffer.from(text, "base64url");

describe("the app's side of the link", () => {
  it("reads a code as a person types it, and refuses what can't be one", () => {
    expect(readCode("abcd-1234-efgh")).toBe("ABCD1234EFGH");
    expect(readCode(" o1il 2345 6789 ")).toBe("0111" + "23456789");
    expect(readCode("ABCD1234EFG")).toBeNull();
    expect(readCode("ABCD1234EFGU")).toBeNull();
  });

  it("sends the code's digest, never the code, with an HMAC of its key keyed by the code", async () => {
    const keys = await makeKeys();
    const request = await linkRequest("ABCD1234EFGH", "Safari on Kam's phone", keys);
    const spki = Buffer.from(await crypto.subtle.exportKey("spki", keys.publicKey));

    expect(request.code).toBe(`sha256:${createHash("sha256").update("ABCD1234EFGH").digest("hex")}`);
    expect(b64(request.key)).toEqual(spki);
    expect(request.proof).toBe(createHmac("sha256", "ABCD1234EFGH").update(spki).digest("base64url"));
    expect(JSON.stringify(request)).not.toContain("ABCD1234EFGH");
    await expect(crypto.subtle.exportKey("pkcs8", keys.privateKey)).rejects.toThrow();
  });

  it("signs each message over its time, its session and its body, so the key's holder alone could", async () => {
    const keys = await makeKeys();
    const linked = { relay: "https://runx.ai", home: "h_1", client: "c_1", keys };
    const body = `{"jsonrpc":"2.0","id":1,"method":"initialize"}`;
    const headers = await signed(linked, body, "", new Date("2026-11-20T01:00:00.000Z"));

    expect(headers).toMatchObject({ "runx-home": "h_1", "runx-client": "c_1", "runx-time": "2026-11-20T01:00:00.000Z" });
    const signature = b64(headers["runx-signature"]);
    expect(signature).toHaveLength(64);
    const verify = (text: string) => crypto.subtle.verify({ name: "ECDSA", hash: "SHA-256" }, keys.publicKey, signature, new TextEncoder().encode(text));
    expect(await verify(`2026-11-20T01:00:00.000Z\n\n${body}`)).toBe(true);
    expect(await verify(`2026-11-20T01:00:00.000Z\ns_1\n${body}`)).toBe(false);
  });

  it("links through the relay, and says runx's refusal in its words", async () => {
    const asked: unknown[] = [];
    const relay = (status: number, answer: object) => (async (_url: string, init: RequestInit) => { asked.push(JSON.parse(String(init.body))); return new Response(JSON.stringify(answer), { status }); }) as typeof fetch;

    const linked = await link("http://relay", "abcd 1234 efgh", "Firefox", { fetch: relay(200, { client: "c_1", home: "h_1" }) });
    expect(linked).toMatchObject({ relay: "http://relay", home: "h_1", client: "c_1" });
    expect(asked[0]).toMatchObject({ name: "Firefox", code: expect.stringMatching(/^sha256:/) });

    await expect(link("http://relay", "ABCD1234EFGH", "Firefox", { fetch: relay(403, { code: "link_refused", error: "the proof doesn't match the code" }) })).rejects.toThrow("the proof doesn't match the code");
    await expect(link("http://relay", "nope", "Firefox", { fetch: relay(200, {}) })).rejects.toThrow("twelve letters and digits");
    expect(base64url(new Uint8Array([251, 255]).buffer)).toBe("-_8");
  });
});
