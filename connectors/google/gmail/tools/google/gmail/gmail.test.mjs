// The Gmail tool as runx runs it: a process given its inputs and the
// connection's token, against a Gmail that answers from routes and records
// what it was asked. The fake replaces fetch before the tool loads, so the
// tool itself carries nothing for tests.

import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtempSync, readFileSync, writeFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import assert from "node:assert/strict";

const TOOL = new URL("./gmail.mjs", import.meta.url).pathname;
const FAKE = `
import { appendFileSync, readFileSync } from "node:fs";
const routes = JSON.parse(readFileSync(process.env.FAKE_ROUTES, "utf8"));
const used = new Set();
globalThis.fetch = async (input, init = {}) => {
  const url = new URL(String(input));
  const call = { method: init.method ?? "GET", path: url.pathname.replace(/^.*\\/gmail\\/v1\\/users\\/me/u, ""), query: Object.fromEntries(url.searchParams), auth: init.headers?.authorization, body: init.body ? JSON.parse(init.body) : undefined };
  appendFileSync(process.env.FAKE_CALLS, JSON.stringify(call) + "\\n");
  const index = routes.findIndex((route, at) => !(route.once && used.has(at)) && route.method === call.method && route.path === call.path
    && Object.entries(route.query ?? {}).every(([name, value]) => call.query[name] === value));
  if (index < 0) throw new Error("Gmail was asked " + call.method + " " + call.path + " " + JSON.stringify(call.query));
  used.add(index);
  return new Response(JSON.stringify(routes[index].body), { status: routes[index].status ?? 200, headers: { "content-type": "application/json" } });
};
`;

/** Run the tool for `input` against `routes`: what it answered, and what Gmail was asked. */
function run(input, routes) {
  const dir = mkdtempSync(join(tmpdir(), "gmail-tool-"));
  writeFileSync(join(dir, "fake.mjs"), FAKE);
  writeFileSync(join(dir, "routes.json"), JSON.stringify(routes));
  const out = execFileSync("node", ["--import", join(dir, "fake.mjs"), TOOL], {
    env: { ...process.env, GOOGLE_ACCESS_TOKEN: "token-1", RUNX_INPUTS_JSON: JSON.stringify(input), FAKE_ROUTES: join(dir, "routes.json"), FAKE_CALLS: join(dir, "calls.jsonl") },
    encoding: "utf8",
  });
  const calls = existsSync(join(dir, "calls.jsonl"))
    ? readFileSync(join(dir, "calls.jsonl"), "utf8").trim().split("\n").filter(Boolean).map((line) => JSON.parse(line))
    : [];
  return { answer: JSON.parse(out), calls };
}

const keyId = (key) => `<${createHash("sha256").update(key).digest("hex").slice(0, 40)}@runx.ai>`;

const sendInput = {
  connector_operation: "message.send", phase: "perform", idempotency_key: "welcome-1",
  to: "priya@northwind.example", from_email: "sam@acme.example", from_name: "Sam", subject: "Welcome", body: "Hello",
};

test("a send is one call to Gmail, under the Message-ID its key sets, answered by what Gmail acknowledged", () => {
  const { answer, calls } = run({ ...sendInput, in_reply_to: "<parent-1@acme.example>" }, [
    { method: "POST", path: "/messages/send", body: { id: "a1", threadId: "7e1", labelIds: ["SENT"] } },
  ]);
  // Send access alone: nothing is looked up before or read after.
  assert.deepEqual(calls.map((call) => `${call.method} ${call.path}`), ["POST /messages/send"]);
  assert.equal(calls[0].auth, "Bearer token-1");
  assert.deepEqual(
    { id: answer.id, thread_id: answer.thread_id, rfc_message_id: answer.rfc_message_id, body: answer.body, in_reply_to: answer.in_reply_to },
    { id: "a1", thread_id: "7e1", rfc_message_id: keyId("welcome-1"), body: "Hello", in_reply_to: "<parent-1@acme.example>" },
  );
  const raw = Buffer.from(calls[0].body.raw, "base64url").toString("utf8");
  assert.match(raw, new RegExp(`^Message-ID: ${keyId("welcome-1")}\\r$`, "m"));
  assert.match(raw, /^From: "Sam" <sam@acme\.example>\r$/m);
  assert.match(raw, /^In-Reply-To: <parent-1@acme\.example>\r$/m);
  assert.match(raw, /^References: <parent-1@acme\.example>\r$/m);
});

test("outreach, and a send held back on the recipient writing, are refused before anything is sent", () => {
  for (const extra of [{ outreach: true }, { unless_inbound_since: "2026-12-01T00:00:00Z" }]) {
    const { answer, calls } = run({ ...sendInput, ...extra }, []);
    assert.match(answer.refused, /^(outreach|unless_inbound_since)/);
    assert.equal(calls.length, 0);
  }
});

test("a token Gmail doesn't take is said so, for runx to renew it", () => {
  const { answer } = run({ connector_operation: "message.read", id: "a1" }, [{ method: "GET", path: "/messages/a1", status: 401, body: {} }]);
  assert.deepEqual(Object.keys(answer), ["unauthorized"]);
});

test("an inbox read with no cursor starts when the mailbox was connected", () => {
  const connected = "2026-12-01T00:00:00.000Z";
  const since = Date.parse(connected) / 1000;
  const { answer, calls } = run({ connector_operation: "inbox.read", connected_at: connected }, [
    { method: "GET", path: "/profile", body: { historyId: "900" } },
    { method: "GET", path: "/messages", body: { messages: [] } },
  ]);
  const scan = calls.find((call) => call.path === "/messages");
  assert.match(scan.query.q, new RegExp(`^in:inbox after:${since - 1} before:`));
  assert.deepEqual(answer.events, []);
  assert.equal(answer.more, true);
});
