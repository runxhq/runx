import { createHash, createHmac } from "node:crypto";

import { describe, expect, it } from "vitest";

import { base64url, link, linkRequest, makeKeys, readCode, runxProof } from "./link.js";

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

  it("links through the relay once runx proves its key with the code, and says a refusal in runx's words", async () => {
    const asked: { key: string }[] = [];
    const relay = (status: number, answer: (key: string) => Promise<object>) => (async (_url: string, init: RequestInit) => {
      const body = JSON.parse(String(init.body));
      asked.push(body);
      return new Response(JSON.stringify(await answer(body.key)), { status });
    }) as typeof fetch;
    const proved = (code: string) => async (key: string) => ({ client: "c_1", home: "h_1", runx: "runx-key", proof: await runxProof(code, "h_1", "c_1", "runx-key", key) });

    const linked = await link("http://relay", "abcd 1234 efgh", "Firefox", { fetch: relay(200, proved("ABCD1234EFGH")) });
    expect(linked).toMatchObject({ relay: "http://relay", home: "h_1", client: "c_1", runx: "runx-key" });
    expect(asked[0]).toMatchObject({ name: "Firefox", code: expect.stringMatching(/^sha256:/) });
    // runx's proof is keyed by the code: a relay that only held its digest couldn't make one, so its key isn't taken.
    await expect(link("http://relay", "ABCD1234EFGH", "Firefox", { fetch: relay(200, proved("ABCD1234EFGJ")) })).rejects.toThrow("doesn't prove its key");
    await expect(link("http://relay", "ABCD1234EFGH", "Firefox", { fetch: relay(200, async () => ({ client: "c_1", home: "h_1" })) })).rejects.toThrow("doesn't prove its key");

    await expect(link("http://relay", "ABCD1234EFGH", "Firefox", { fetch: relay(403, async () => ({ code: "link_refused", error: "the proof doesn't match the code" })) })).rejects.toThrow("the proof doesn't match the code");
    await expect(link("http://relay", "nope", "Firefox", { fetch: relay(200, async () => ({})) })).rejects.toThrow("twelve letters and digits");
    expect(base64url(new Uint8Array([251, 255]).buffer)).toBe("-_8");
  });
});
