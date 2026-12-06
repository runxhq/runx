import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";

import { HISTORIES, HISTORY_ACTS, historiesOf, historyEntry, report, reviewContext, sentOf, windowNotice } from "./reflect.mjs";

// A send as a sealed run's record holds it: a call to the mail slot's
// message.send, its recorded output naming the recipient and subject.
const send = ({ to = "lee@common-thread.example", subject = "Foiling your printed cartons", receipt = "sha256:aa", succeeded = true, at = "2026-11-23T05:13:56.815Z" } = {}) => ({
  stream: "run_outreach/send@1",
  committed_at: at,
  event: {
    kind: "call",
    step_id: "send",
    target: { kind: "operation", requirement: "mail", operation: "message.send" },
    outcome: {
      status: succeeded ? "completed" : "failed",
      ...(succeeded ? { succeeded: true } : {}),
      receipt_id: receipt,
      output: { provider_operation: { data: { target: to, result: { id: 3, rfc_message_id: "<x@foilworks.example>", sent_at: null, subject, to } } } },
    },
  },
});
const run = { run_id: "run_outreach_1", skill: "outreach" };

test("a run's sends are read from its record, and nothing is guessed", () => {
  const records = [
    send({ to: "Lee@Common-Thread.example" }),
    send({ succeeded: false, receipt: "sha256:bb" }),
    { ...send({ receipt: "sha256:cc" }), event: { ...send().event, target: { kind: "operation", requirement: "mail", operation: "suppression.read" } } },
    send({ to: "not an address", receipt: "sha256:dd" }),
  ];
  assert.deepEqual(sentOf(run, records), [
    { to: "lee@common-thread.example", subject: "Foiling your printed cartons", day: "2026-11-23", skill: "outreach", run: "run_outreach_1", receipt: "sha256:aa" },
  ]);
});

test("a person's history keeps each act once, newest first, and the latest few", () => {
  const first = sentOf(run, [send()]);
  const { histories, touched } = historiesOf({}, first);
  assert.deepEqual(touched, ["lee@common-thread.example"]);
  // The same send read again is one act.
  assert.equal(historiesOf(histories, first).histories["lee@common-thread.example"].length, 1);
  const later = sentOf({ run_id: "run_outreach_2", skill: "outreach" }, [send({ subject: "Re: Foiling", receipt: "sha256:ee", at: "2026-12-07T09:00:00.000Z" })]);
  const next = historiesOf(histories, later).histories["lee@common-thread.example"];
  assert.deepEqual(next.map((act) => act.day), ["2026-12-07", "2026-11-23"]);
  const many = Array.from({ length: HISTORY_ACTS + 5 }, (_, at) => send({ receipt: `sha256:${at}`, at: `2026-11-${String(at + 10).padStart(2, "0")}T00:00:00.000Z` }));
  assert.equal(historiesOf({}, sentOf(run, many)).histories["lee@common-thread.example"].length, HISTORY_ACTS);
});

test("a history a window had no room for is written by the next, and only a kept one is", () => {
  const { histories } = historiesOf({}, sentOf(run, [send()]));
  // Sent to no one, the next window still writes who the last one couldn't.
  assert.deepEqual(historiesOf(histories, [], ["lee@common-thread.example"]).touched, ["lee@common-thread.example"]);
  assert.deepEqual(historiesOf(histories, [], ["nobody@kept.example"]).touched, []);
  // More people on one day than the mark keeps: each to write is a kept one.
  const crowd = Array.from({ length: HISTORIES + 50 }, (_, at) => send({ to: `p${at}@crowd.example`, receipt: `sha256:p${at}` }));
  const wide = historiesOf({}, sentOf(run, crowd));
  assert.equal(wide.touched.length, HISTORIES);
  assert.ok(wide.touched.every((to) => Object.hasOwn(wide.histories, to)));
});

test("a history is kept under the person, saying what was sent and where it's recorded", () => {
  const { histories } = historiesOf({}, sentOf(run, [send()]));
  const entry = historyEntry("lee@common-thread.example", histories["lee@common-thread.example"]);
  assert.equal(entry.subject, "people/lee@common-thread.example/history");
  assert.equal(entry.level, "workspace");
  assert.equal(entry.date, "2026-11-23");
  assert.deepEqual(entry.sources, ["sha256:aa"]);
  assert.match(entry.text, /2026-11-23: outreach sent "Foiling your printed cartons", receipt sha256:aa\./);
  assert.ok(entry.summary.length <= 120);
});


test("a healthy sampled success asks for no report and sends no notice", async () => {
  const survey = {
    runs: 1,
    resistance: [],
    sampled: [{ skill: "example", method: "read", purpose: "Read a metric.", evidence: "sha256:sampled" }],
  };
  const findings = [{ criterion: "sampled_1", finding: { met: true, evidence: ["sha256:sampled"] } }];
  const ctx = { skill() { assert.fail("A healthy sample does not need a reporting turn"); } };
  const result = await report(ctx, { survey, findings });
  assert.deepEqual(result.report, { quiet: true });
  assert.deepEqual(windowNotice({
    survey, proposals: [], observed: [], closed: [], report: result.report,
  }), { changed: false, notices: [] });
});

// A result's parts come out in the order its method lists them, and a person reads them in that order: what a
// reflection concluded is listed before what it read to get there.
test("a reflection's result lists what it concluded before what it read", async () => {
  const manifest = await readFile(new URL("./run.yaml", import.meta.url), "utf8");
  const listed = (method) => new RegExp(`^  ${method}:\\n(?:.*\\n)*?    result_from: \\[(.*)\\]$`, "m").exec(manifest)[1].split(", ");
  assert.equal(listed("reflect")[0], "report");
  assert.deepEqual(listed("review-memory"), ["recommendations", "preview", "review", "recorded"]);
});

// The audit's R23: a review cited a loop as runx://loops/<name>, which runx
// serves no view at. Its reference is the address runx serves the loop at.
test("a review cites each loop at the address runx serves it", async () => {
  const home = await readFile(new URL("../../crates/runx-loops/src/home.rs", import.meta.url), "utf8");
  const template = home.match(/uri: "(runx:\/\/loops\/[^"]+)"/)[1];
  const ctx = {
    operation: async (name, input) => ({ provider_operation: { name, input } }),
    read: async (value) => {
      if (value?.name === "runx/loop.list") return { result: { loops: { workspace: "ws_7f3a", loops: [{ name: "inbox-sweep", state: "on", calls: 3 }] } } };
      if (value?.name === "runx/loop.read") return { result: { loop: null } };
      return [];
    },
    skill: async () => ({ entries: "entries" }),
  };
  const { context } = await reviewContext(ctx);
  assert.deepEqual(context.loops.map(({ ref }) => ref), [template.replace("{workspace}", "ws_7f3a").replace("{loop}", "inbox-sweep")]);
});
