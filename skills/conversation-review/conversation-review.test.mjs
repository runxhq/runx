import assert from "node:assert/strict";
import { test } from "node:test";
import { finalizeConversation, writing } from "./conversation-review.mjs";
const source = {
  source_locator: "host://qa/conversation/registry-status/message-2",
  source_digest: "sha256:72f89585f9e2a3001e88ad62245daa0dcab37d60670634f1a9b22a7ae55b852b",
  thread_locator: "host://qa/conversation/registry-status",
  title: "Registry completion status",
  body: "Can you confirm the registry work is finished?",
  thread: {
    source_locator: "host://qa/conversation/registry-status/message-2",
    source_digest: "sha256:72f89585f9e2a3001e88ad62245daa0dcab37d60670634f1a9b22a7ae55b852b",
    thread_locator: "host://qa/conversation/registry-status",
    coverage_incomplete: false,
    messages: [
      {
        message_locator: "host://qa/conversation/registry-status/message-1",
        author_id: "operator",
        is_self: true,
        text: "Current checkpoint: native fixes passed full local acceptance and independent review. Other exported skill work and final registry parity are still unfinished. No CI or release was run.",
      },
      {
        message_locator: "host://qa/conversation/registry-status/message-2",
        author_id: "requester",
        is_self: false,
        text: "Can you confirm the registry work is finished?",
      },
    ],
  },
  source_complete: true,
};
const draft = {
  kind: "reply",
  summary: "A status reply is requested.",
  reason: "Use the admitted checkpoint only.",
  request_quote: "",
};
const written = { decision: "ready", validation: { status: "pass" }, draft: { title: "Re", body: "  Exact reply text.\n", claims: [] } };
test("preserves the exact reply ghostwrite wrote and the source binding", () => {
  const result = finalizeConversation({ ...source, draft, written }).conversation_packet;
  assert.equal(result.status, "reply");
  assert.equal(result.draft_message, written.draft.body);
  assert.equal(result.source_locator, source.source_locator);
  assert.equal(result.delivery_status, "not_sent");
});
test("a reply is written from the sender's own messages and facts, answering the message under review", () => {
  assert.deepEqual(writing({ ...source, draft }), {
    write: true,
    writing: {
      objective: "Reply in this conversation to the latest message, answering only what the thread and the sender's facts support.",
      audience: "the people in this conversation",
      channel: "conversation reply",
      replying_to: "requester wrote in \"Registry completion status\":\n\nCan you confirm the registry work is finished?",
      // What the sender already wrote is theirs to say again: the
      // conversation before the message it answers.
      earlier: [{ by: "sender", text: source.thread.messages[0].text }],
    },
  });
  // With nothing the sender may say, no reply is written, and the review holds for context.
  const silent = structuredClone(source);
  silent.thread.messages = silent.thread.messages.slice(1);
  assert.equal(writing({ ...silent, draft }).write, false);
  const held = finalizeConversation({ ...silent, draft }).conversation_packet;
  assert.equal(held.status, "needs_context");
  assert.equal(held.reason, "a reply needs what the sender can say: their own messages in the thread, or facts");
  assert.equal(writing({ ...silent, facts: ["I'm free Tuesday afternoon."], draft }).write, true);
  const withheld = finalizeConversation({ ...source, draft, written: { decision: "needs_more_evidence", review_checklist: ["Nothing says the work is finished."] } }).conversation_packet;
  assert.equal(withheld.status, "needs_context");
  assert.equal(withheld.reason, "the reply was withheld: Nothing says the work is finished.");
});
test("a coding quote must occur within one admitted source, not bridge separate messages", () => {
  const input = structuredClone(source);
  input.title = "General discussion";
  input.body = "Please fix";
  input.thread.messages = [{ text: "the parser" }];
  const result = finalizeConversation({
    ...input,
    draft: {
      kind: "coding",
      summary: "An alleged request.",
      reason: "Test exact source fidelity.",
      request_quote: "Please fix\nthe parser",
    },
  }).conversation_packet;
  assert.equal(result.status, "needs_context");
  assert.equal(result.request_quote, null);
  assert.equal(result.validation.status, "fail");
});
