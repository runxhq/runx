import assert from "node:assert/strict";
import { test } from "node:test";
import { admitIssue, finalizeResponse, indexIssues, writing } from "./github-issue-triage.mjs";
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

test("ghostwrite writes the comment from the issue's identity and the maintainer's facts, answering the issue's words", () => {
  const issue_evidence = { repository: "runxhq/runx", number: "241", title: "Sourcey output path is unclear", state: "open", body: "The docs name two output directories.", digest: `sha256:${"a".repeat(64)}` };
  assert.deepEqual(writing({ issue_evidence, maintainer_context: "Short, friendly replies.", facts: ["The canonical directory is dist/."] }).writing, {
    objective: "Draft the next helpful maintainer response.",
    audience: "the issue's reporter and the people following it",
    channel: "github_issue_comment",
    facts: ['runxhq/runx#241 is open, titled "Sourcey output path is unclear".', "The canonical directory is dist/."],
    replying_to: issue_evidence.body,
    voice_guide: "Short, friendly replies.",
  });
  const profile = { repository: "runxhq/runx", number: "241", title: issue_evidence.title, state: "open" };
  const ready = finalizeResponse({ issue_evidence, issue_profile: profile, written: { decision: "ready", validation: { status: "pass" }, draft: { body: "Thanks. It's dist/." } } }).issue_triage_packet;
  assert.equal(ready.decision, "draft_ready");
  assert.deepEqual(ready.response_draft, { channel: "github_issue_comment", body: "Thanks. It's dist/." });
  const held = finalizeResponse({ issue_evidence, issue_profile: profile, written: { decision: "needs_more_evidence", review_checklist: ["Nothing says the fix shipped."] } }).issue_triage_packet;
  assert.equal(held.decision, "blocked");
  assert.equal(held.validation.findings[0].message, "the reply was withheld: Nothing says the fix shipped.");
});
