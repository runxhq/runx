import assert from "node:assert/strict";
import test from "node:test";
import { admitContact, assembleEmail, finalizeReview, sequenceBlockers } from "./cold-outreach.mjs";

function inputs() {
  return {
    sender: { name: "Example team", from_address: "hello@example.com", reply_to: "hello@example.com" },
    prospect: { email: "operator@example.org", company: "Example" },
    purpose: "Offer a useful documentation review", offer: "A bounded review of public docs",
    required_footer: "Example team",
    contact_policy: { recipient: "operator@example.org", status: "eligible", suppressed: false, policy_id: "policy:outreach", evidence_ids: ["decision:recipient-1"] },
    evidence_context: { decision: "ready", blockers: [] },
  };
}

test("admission returns the structured brief the draft is written from, with no assembled prose", () => {
  const value = inputs();
  const { contact_brief } = admitContact(value);
  assert.equal(contact_brief.decision, "eligible_for_draft");
  assert.deepEqual(
    { sender: contact_brief.sender, prospect: contact_brief.prospect, purpose: contact_brief.purpose, offer: contact_brief.offer, required_footer: contact_brief.required_footer },
    { sender: value.sender, prospect: value.prospect, purpose: value.purpose, offer: value.offer, required_footer: value.required_footer },
  );
  assert.deepEqual(Object.keys(contact_brief).sort(), [
    "blockers", "decision", "follows", "offer", "policy_evidence_ids", "policy_id", "prospect", "purpose", "required_footer", "sender",
  ]);
});

test("holds suppression, unknown eligibility, unbound policy and a different policy recipient", () => {
  const changes = [
    (value) => { value.contact_policy.suppressed = true; },
    (value) => { value.contact_policy.status = "unknown"; },
    (value) => { value.contact_policy.evidence_ids = []; },
    (value) => { value.contact_policy.recipient = "other@example.org"; },
  ];
  for (const change of changes) {
    const value = inputs(); change(value);
    const { contact_brief } = admitContact(value);
    const { outreach_review } = finalizeReview({ contact_brief });
    assert.equal(outreach_review.decision, "hold");
    assert.equal(outreach_review.draft_status, "withheld");
    assert.equal(outreach_review.delivery_status, "not_sent");
  }
});

test("withheld evidence or writing context holds an otherwise eligible contact with its reasons", () => {
  const value = inputs();
  value.evidence_context = { decision: "needs_more_evidence", blockers: ["brand_voice context does not apply to the requested audience"] };
  const { contact_brief } = admitContact(value);
  assert.equal(contact_brief.decision, "hold");
  const { outreach_review } = finalizeReview({ contact_brief });
  assert.equal(outreach_review.decision, "hold");
  assert.equal(outreach_review.draft, null);
  assert.deepEqual(outreach_review.blockers, ["brand_voice context does not apply to the requested audience"]);
});

test("requires a supported draft and the exact footer before review readiness", () => {
  const { contact_brief } = admitContact(inputs());
  const valid = { decision: "ready", validation: { status: "pass" }, draft: { title: "A useful review", body: "Useful offer.\nExample team" } };
  const draft_packet_digest = `sha256:${"a".repeat(64)}`;
  const review = (content_draft_packet) => finalizeReview({ contact_brief, content_draft_packet, draft_packet_digest }).outreach_review;
  assert.equal(review(valid).decision, "ready_for_review");
  assert.equal(review({ ...valid, validation: { status: "fail" } }).decision, "hold");
  assert.equal(review({ ...valid, draft: { body: "Useful offer." } }).decision, "hold");
  assert.equal(review(valid).delivery_status, "not_sent");
  assert.deepEqual(review(valid).sender, inputs().sender);
  assert.equal(review(valid).draft.subject, valid.draft.title);
  assert.equal(review({ ...valid, draft: { body: "Useful offer." } }).draft, null);
  assert.equal(review({ ...valid, draft: { title: "Subject\nBcc: other@example.org", body: valid.draft.body } }).draft, null);
  assert.deepEqual(review({ ...valid, draft: { title: "A useful review", body: "Useful offer." } }).blockers, ["the exact required footer is missing"]);
});

test("a draft recalls standing rules and recipient facts only at the levels the caller names", () => {
  const levels = [{ level: "personal" }];
  assert.deepEqual(admitContact({ ...inputs(), memory: levels }).memory_recall, {
    path: "index",
    levels,
    focus: "operator@example.org",
    standing_only: false,
  });
  // A caller that admits its own evidence of the recipient recalls rules alone.
  assert.equal(admitContact({ ...inputs(), memory: levels, recipient_memory: false }).memory_recall.standing_only, true);
  assert.deepEqual(admitContact(inputs()).memory_recall, { path: "none" });
  const held = { ...inputs(), memory: levels };
  held.contact_policy = { ...held.contact_policy, suppressed: true };
  assert.deepEqual(admitContact(held).memory_recall, { path: "none" });
});

test("a withheld draft stays held when its recorded reasons exceed the review packet bounds", () => {
  const { contact_brief } = admitContact(inputs());
  const review_checklist = ["The supplied evidence does not establish a timely need.", "📝".repeat(1002)];
  const findings = Array.from({ length: 32 }, (_, index) => ({ message: `Missing source ${index + 1}` }));
  const { outreach_review } = finalizeReview({
    contact_brief, content_draft_packet: { decision: "needs_more_evidence", review_checklist, validation: { status: "fail", findings } },
  });
  assert.equal(outreach_review.decision, "hold");
  assert.equal(outreach_review.draft, null);
  assert.equal(outreach_review.blockers.length, 32);
  assert.equal(outreach_review.blockers[0], `the draft was withheld: ${review_checklist[0]}`);
  assert.equal(Array.from(outreach_review.blockers[1]).length, 1000);
  assert.equal(outreach_review.blockers[2], findings[0].message);
  assert.equal(outreach_review.blockers.at(-1), "Further reasons are in the draft record.");
});

test("a follow-up holds past the limit or after a reply, opt-out, complaint or bounce, and never repeats", () => {
  const earlier = [{ subject: "A useful review", body: "Useful offer.\nExample team", sent_at: "2026-11-17T00:00:00Z" }];
  const follows = (since, number = 1, limit = 2) => ({ earlier, since, number, limit });
  const at = (kind) => ({ kind, received_at: "2026-11-18T00:00:00Z" });
  assert.deepEqual(sequenceBlockers(follows([at("auto_reply")])), [], "an away message is no answer");
  assert.deepEqual(sequenceBlockers(follows([], 3)), ["follow-up 3 is past the 2 the user allows"]);
  assert.deepEqual(sequenceBlockers(follows([at("reply")])), ["a reply ends the cold sequence"]);
  assert.deepEqual(sequenceBlockers(follows([at("unsubscribed"), at("bounce")])), ["an opt-out stops the sequence", "an invalid address stops the sequence"]);
  const value = { ...inputs(), follows: follows([]) };
  const { contact_brief, previous_subject } = admitContact(value);
  assert.equal(contact_brief.decision, "eligible_for_draft");
  const { content_draft } = assembleEmail({
    content_draft: {
      decision: "ready",
      draft: { title: "A differently worded title", body: "The review can now cover two repositories.\n\nExample team" },
    },
    required_footer: value.required_footer,
    sender_name: value.sender.name,
    previous_subject,
  });
  assert.equal(content_draft.draft.title, earlier[0].subject);
  // A sentence the sequence already said, word for word, withholds it; a
  // greeting or the footer doesn't.
  const said = "We will review one release pipeline for free and show you where the risk hides.";
  const first = { subject: "A useful review", body: `Hi Ana,\n\n${said}\n\nExample team`, sent_at: "2026-11-17T00:00:00Z" };
  const brief = admitContact({ ...inputs(), follows: { earlier: [first], since: [], number: 1, limit: 2 } }).contact_brief;
  const review = (body) => finalizeReview({ contact_brief: brief, content_draft_packet: { decision: "ready", validation: { status: "pass" }, draft: { title: "A useful review", body } }, draft_packet_digest: `sha256:${"a".repeat(64)}` }).outreach_review;
  const run = "we will review one release pipeline for free and show you where the risk hides";
  assert.deepEqual(review(`Hi Ana,\n\nOne more thing.  ${said}\n\nExample team`).blockers, [`a follow-up says what the sequence hasn't, and this repeats: "${run}"`]);
  // The same clause inside a reworded sentence is still said twice.
  assert.deepEqual(review("Hi Ana,\n\nAs I said, we will review one release pipeline for free, and that still stands.\n\nExample team").blockers, [`a follow-up says what the sequence hasn't, and this repeats: "we will review one release pipeline for free and"`]);
  assert.equal(review("Hi Ana,\n\nTeams that ship weekly usually find their rollback steps were never rehearsed.\n\nExample team").decision, "ready_for_review");
  // A follow-up goes to someone who hasn't answered: a phrase its reviewer
  // quoted from it that says they did, or that the two spoke, withholds it.
  // A phrase the body doesn't hold, and one about the sender's own email,
  // count for nothing.
  const fresh = "Hi Ana,\n\nSince we last spoke, the team has added a rollback rehearsal to the review.\n\nExample team";
  const quoted = (contact) => finalizeReview({ contact_brief: brief, content_draft_packet: { decision: "ready", validation: { status: "pass" }, draft: { title: "A useful review", body: fresh } }, draft_packet_digest: `sha256:${"a".repeat(64)}`, contact }).outreach_review;
  assert.deepEqual(quoted([{ quote: "Since we last spoke", says: "they_spoke" }]).blockers, [`a follow-up goes to someone who hasn't answered, and this says otherwise: "Since we last spoke"`]);
  assert.equal(quoted([{ quote: "thanks for your reply", says: "recipient_replied" }, { quote: "the team has added", says: "sender_wrote" }]).decision, "ready_for_review");
  assert.equal(brief.follows.history, "You have sent the recipient one email, on 17 November 2026. They have not replied. You have not spoken or met, and nothing else has passed between you.");
});
