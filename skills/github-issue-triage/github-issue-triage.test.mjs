import assert from "node:assert/strict";
import { test } from "node:test";
import { admitIssue, asked, finalizeResponse, indexIssues } from "./github-issue-triage.mjs";
const digest = "sha256:" + "a".repeat(64);
const snapshot = {
  repository: "runxhq/runx",
  number: "557",
  title: "Quickstart failure",
  state: "open",
  body:
    "    preserve indentation\n" + "x".repeat(30000) + "\n  trailing spaces  ",
};
test("prepared issue evidence preserves a long report byte for byte", () => {
  const result = admitIssue({
    issue_snapshot: snapshot,
    snapshot_digest: digest,
  }).issue_evidence;
  assert.equal(result.body, snapshot.body);
  assert.equal(result.digest, digest);
});
test("queue normalization preserves the same complete source text", () => {
  const result = indexIssues({
    issue_snapshots: [snapshot],
    query: "Find the blocking repro",
    snapshot_digest: digest,
  }).issue_index;
  assert.equal(result.issues[0].body, snapshot.body);
});
test("source character bounds agree for Unicode, and malformed bodies do not become empty", () => {
  const result = admitIssue({
    issue_snapshot: { ...snapshot, body: "🟠".repeat(40000) },
    snapshot_digest: digest,
  }).issue_evidence;
  assert.equal([...result.body].length, 40000);
  assert.throws(
    () =>
      admitIssue({
        issue_snapshot: { ...snapshot, body: 42 },
        snapshot_digest: digest,
      }),
    /must be text/,
  );
  assert.equal(
    admitIssue({
      issue_snapshot: { ...snapshot, body: null },
      snapshot_digest: digest,
    }).issue_evidence.body,
    "",
  );
});

test("an issue is read as a message, with the maintainer's facts as what they can say", () => {
  const evidence = { repository: "runxhq/runx", number: "241", title: "Output path is unclear", state: "open", body: "The docs name two output directories.", digest };
  const given = asked({ issue_evidence: evidence, facts: ["The site is written to dist/docs."] });
  assert.deepEqual(given.message, { subject: evidence.title, text: evidence.body });
  assert.deepEqual(given.sources, [{ id: 1, from: "what the maintainer can say", text: "The site is written to dist/docs." }]);
  // An issue with no body asks what its title says.
  assert.equal(asked({ issue_evidence: { ...evidence, body: "" } }).message.text, evidence.title);
  const read = (more) => ({ outcome: "nothing", asks: [], open: [], does: [], reply: null, ...more });
  const triage = (given) => finalizeResponse({ issue_evidence: evidence, read: given }).issue_triage_packet;
  const ready = triage(read({ outcome: "reply", asks: [{ quote: evidence.body, state: "answered", answered_by: [1] }], reply: { text: "The site is written to dist/docs.", sources: [1], answers: [] } }));
  assert.equal(ready.decision, "draft_ready");
  assert.deepEqual(ready.response_draft, { channel: "github_issue_comment", body: "The site is written to dist/docs." });
  assert.deepEqual(ready.issue_profile, { repository: "runxhq/runx", number: "241", title: evidence.title, state: "open" });
  assert.deepEqual(ready.evidence_digests, [digest]);
  const held = triage(read({ outcome: "held", asks: [{ quote: evidence.body, state: "open" }], open: [evidence.body] }));
  assert.equal(held.decision, "held");
  assert.equal(held.response_draft.body, "");
  assert.equal(triage(read()).decision, "nothing");
  const long = triage(read({ outcome: "reply", reply: { text: "x".repeat(10_001), sources: [1], answers: [] } }));
  assert.equal(long.decision, "held");
  assert.equal(long.validation.status, "fail");
});
