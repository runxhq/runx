import assert from "node:assert/strict";
import test from "node:test";
import acquire from "./acquire.mjs";

test("explicit files and URLs bypass discovery and preserve the original readbacks", async () => {
  const local = { path: "notes.txt", content: "é" };
  const remote = { result: { final_url: "https://example.com/", extracted: "Read me." } };
  const ctx = {
    async tool(name, inputs) {
      assert.equal(name, "fs.read_bundle");
      assert.deepEqual(inputs.paths, [local.path]);
      return { file_read_bundle: "files" };
    },
    async skill(name, inputs) {
      assert.equal(name, "../web-fetch");
      assert.deepEqual(inputs, { url: remote.result.final_url, extract: "text" });
      return { provider_operation: "page" };
    },
    async read(ref) { return { files: { files: [local] }, page: remote }[ref]; },
  };
  const result = await acquire(ctx, { paths: [local.path], urls: [remote.result.final_url] });
  assert.deepEqual(result.source_packets, [local, remote]);
});

test("discovery selects URLs and each read goes through the fetch skill", async () => {
  const urls = ["https://example.com/a", "https://example.com/b"];
  const calls = [];
  const ctx = {
    async skill(name, inputs) {
      calls.push([name, inputs]);
      return name === ".#discover" ? { urls } : { provider_operation: { url: inputs.url } };
    },
    async read(value) { return value; },
  };
  const result = await acquire(ctx, { objective: "Compare the options.", paths: [], urls: [] });
  assert.deepEqual(calls, [
    [".#discover", { objective: "Compare the options." }],
    ...urls.map(url => ["../web-fetch", { url, extract: "text" }]),
  ]);
  assert.deepEqual(result.source_packets, urls.map(url => ({ url })));
});

test("the combined input limit applies before any read", async () => {
  await assert.rejects(acquire({}, { paths: ["one"], urls: Array(20).fill("https://example.com/") }), /at most 20/);
});
