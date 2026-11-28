import assert from "node:assert/strict";
import { test } from "node:test";
import { asked, finalizeConversation, finishWork } from "./conversation-review.mjs";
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
const checkpoint = source.thread.messages[0].text;
const read = (more) => ({ outcome: "nothing", asks: [], open: [], does: [], reply: null, ...more });
const review = (given) => finalizeConversation({ ...source, read: given }).conversation_packet;

test("the read is given the message, what passed before it, and what the sender can say", () => {
  const given = asked({ ...source, facts: ["Registry parity is due on Friday."] });
  assert.equal(given.complete, true);
  assert.deepEqual(given.message, { subject: source.title, text: source.body });
  assert.deepEqual(given.conversation, [{ from: "sender", text: checkpoint }]);
  assert.deepEqual(given.sources, [
    { id: 1, from: "what the sender can say", text: "Registry parity is due on Friday." },
    { id: 2, from: "the sender's own earlier message", text: checkpoint },
  ]);
  assert.deepEqual(given.does.map((thing) => thing.id), ["engineering"]);
  assert.equal(asked({ ...source, source_complete: false }).complete, false);
  assert.equal(asked({ ...source, thread: { ...source.thread, coverage_incomplete: true } }).complete, false);
});

test("every ask answered is a reply in the sources' own words", () => {
  const result = review(read({ outcome: "reply", asks: [{ quote: source.body, state: "answered", answered_by: [1] }], reply: { text: checkpoint, sources: [1], answers: [] } }));
  assert.equal(result.status, "reply");
  assert.equal(result.draft_message, checkpoint);
  assert.equal(result.summary, `It asks: "${source.body}"`);
  assert.deepEqual(result.validation, { status: "pass", findings: [] });
  assert.equal(result.delivery_status, "not_sent");
});

test("a change asked of the product is coding, an open ask needs context, and nothing asked is no action", () => {
  const coding = review(read({ asks: [{ quote: "Please fix the parser.", state: "does", calls_for: "engineering" }], does: [{ id: "engineering", quote: "Please fix the parser." }] }));
  assert.equal(coding.status, "coding");
  assert.equal(coding.request_quote, "Please fix the parser.");
  const open = review(read({ outcome: "held", asks: [{ quote: source.body, state: "open" }], open: [source.body] }));
  assert.equal(open.status, "needs_context");
  assert.equal(open.reason, `Nothing the sender can say answers: "${source.body}"`);
  assert.equal(open.draft_message, null);
  assert.equal(review(read()).status, "no_action");
});

test("a thread that wasn't read, or whose binding doesn't hold, needs context", () => {
  const unread = finalizeConversation({ ...source }).conversation_packet;
  assert.equal(unread.status, "needs_context");
  assert.equal(unread.reason, "conversation coverage is incomplete");
  const unbound = finalizeConversation({ ...source, source_digest: "sha256:other", read: read({ outcome: "reply", asks: [], reply: { text: "x", sources: [1], answers: [] } }) }).conversation_packet;
  assert.equal(unbound.status, "needs_context");
  assert.equal(unbound.validation.status, "fail");
  assert.equal(unbound.draft_message, null);
});

test("a reply or a coding request goes on the route the operator configured, or is held without one", () => {
  const packet = review(read({ outcome: "reply", asks: [{ quote: source.body, state: "answered", answered_by: [1] }], reply: { text: checkpoint, sources: [1], answers: [] } }));
  const routed = finishWork({ conversation_packet: packet, handoff_routes: { reply: "private-reply" } }).work_result;
  assert.equal(routed.state, "follow_up");
  assert.deepEqual(routed.followups[0].inputs, { draft_message: checkpoint, thread_locator: source.thread_locator });
  assert.equal(finishWork({ conversation_packet: packet }).work_result.state, "held");
  assert.equal(finishWork({ conversation_packet: review(read()) }).work_result.state, "satisfied");
});
