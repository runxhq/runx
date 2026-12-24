import assert from "node:assert/strict";
import test from "node:test";
import { createHash } from "node:crypto";
import {
  assembled,
  assembleDraft,
  bound,
  unboundStatements,
  draftFeedback,
  finished,
  foldReading,
  prepareContent,
  prepareEvidence,
  prepareHandoff,
  recallPlan,
  reviewContextUse,
} from "./ghostwrite.mjs";
globalThis.Runx ??= { sha256: (value) => createHash("sha256").update(value).digest("hex") };
const digest = "sha256:" + "a".repeat(64);
const otherDigest = "sha256:" + "b".repeat(64);
const evidence_pack = {
  decision: "ready",
  validation: { status: "pass" },
  source_evidence: [{ evidence_digest: digest }],
  evidence_log: [{ source_digest: digest }],
};
const brandContext = (applicability) => ({
  decision: "ready",
  validation: { status: "pass" },
  applicability,
  brand_voice: {
    vocabulary: { use: ["proof"], avoid: ["magic"] },
    cadence: ["short"],
    claim_rules: { forbidden: ["guaranteed outcomes"] },
  },
  evidence: {
    bindings: [{ rule: "one ask" }],
    sources: [{ content: "raw evidence stays upstream" }],
  },
  stop_conditions: ["unsupported claims"],
});
const prepare = (contexts) =>
  prepareEvidence({
    objective: "Offer a useful review",
    audience: "operators",
    channel: "email",
    evidence_pack,
    evidence_kind: "research_packet",
    evidence_packet_digest: digest,
    brand_context_digest: digest,
    ...contexts,
  }).evidence_context;
// A draft with nothing to check but its binding: one question, resting on nothing.
const draft = {
  title: "One release",
  statements: [{ said_by: "none", source_digests: [], support: [], text: "Could we look at one release?" }],
};
const binding = (
  packet_digest,
  decision = "applies",
  reason = "The selected audience and surface are the same operator email task described by this profile.",
) => ({
  packet_digest,
  applied_rules: ["one ask"],
  scope_review: { decision, reason },
});

test("admission preserves source applicability and target scope without treating prose as identity", () => {
  const brand = brandContext({
    channels: ["Email"],
    audience: "Operators",
    boundaries: ["public facts only"],
  });
  const ctx = prepare({ brand_context: brand });
  assert.equal(ctx.decision, "ready");
  assert.deepEqual(ctx.writing_contexts[0].profile, brand.brand_voice);
  assert.deepEqual(
    ctx.writing_contexts[0].applicability,
    brand.applicability,
  );
  assert.deepEqual(ctx.writing_contexts[0].scope, {
    audience: "operators",
    channel: "email",
  });
  assert.equal(ctx.writing_contexts[0].sources, undefined);
  const result = reviewContextUse({
    evidence_context: ctx,
    content_draft: {
      decision: "ready",
      draft,
      context_binding: { applied: [binding(digest)] },
    },
  });
  assert.equal(result.reviewed_draft.decision, "ready");
});

test("writing keeps the voice typed and builds its binding checklist only during verification", () => {
  const packet = brandContext({ channels: ["email"], audience: "operators", boundaries: [] });
  packet.brand_voice = {
    voice_principles: ["Be specific."],
    vocabulary: { use: ["one release"], avoid: ["Boasting about scale."] },
    cadence: ["Could we look at one release?"],
    claim_rules: { safe: [], requires_proof: [], forbidden: ["We reviewed forty pipelines."] },
  };
  const entries = ["Be specific.", "Boasting about scale.", "We reviewed forty pipelines."];
  packet.evidence.bindings = entries.map((rule) => ({ rule }));
  const context = prepare({ brand_context: packet });
  assert.deepEqual(context.writing_contexts[0].profile, packet.brand_voice);
  assert.equal(context.writing_contexts[0].rules, undefined, "examples must not become flat instructions");
  assert.equal(context.context_requirements, undefined, "a verification allowlist is not writing guidance");
  const checked = reviewContextUse({
    evidence_context: context,
    content_draft: {
      decision: "ready",
      draft,
      context_binding: { applied: [{ ...binding(digest), applied_rules: ["Be specific."] }] },
    },
  });
  assert.equal(checked.reviewed_draft.decision, "ready");
  assert.deepEqual(checked.review_context.context_requirements[0].rules, entries);
});

test("an out-of-scope or uncertain writer judgment withholds and preserves the actual reason", () => {
  const ctx = prepare({
    brand_context: brandContext({
      channels: ["reddit"],
      audience: "engineers",
      boundaries: [],
    }),
  });
  assert.equal(ctx.decision, "ready");
  for (const decision of ["out_of_scope", "uncertain"]) {
    const result = reviewContextUse({
      evidence_context: ctx,
      content_draft: {
        decision: "ready",
        draft,
        context_binding: {
          applied: [
            binding(
              digest,
              decision,
              "This source is scoped to an engineering Reddit discussion, not this buyer email.",
            ),
          ],
        },
      },
    });
    assert.equal(result.reviewed_draft.decision, "needs_more_evidence");
    assert.match(result.review_context.blockers[0], /engineering Reddit/);
  }
  // A writer that withheld wrote no draft: verification is given an empty
  // one, whole, and the writer's decision as why.
  const withheld = reviewContextUse({ evidence_context: ctx, content_draft: { decision: "needs_more_evidence" } });
  assert.deepEqual(withheld.reviewed_draft.draft, { title: "", body: "", claims: [] });
  assert.deepEqual(withheld.reviewed_draft.context_binding, { applied: [] });
  assert.match(withheld.review_context.blockers[0], /writer returned needs_more_evidence/);
});

test("the admitted context needs exactly one explicit review, even when labels happen to match", () => {
  const ctx = prepare({
    brand_context: brandContext({
      channels: ["email"],
      audience: "operators",
      boundaries: [],
    }),
  });
  for (const applied of [[], [binding(otherDigest)], [binding(digest), binding(digest)]]) {
    assert.equal(
      reviewContextUse({
        evidence_context: ctx,
        content_draft: { decision: "ready", draft, context_binding: { applied } },
      }).reviewed_draft.decision,
      "needs_more_evidence",
    );
  }
  assert.equal(
    reviewContextUse({
      evidence_context: ctx,
      content_draft: {
        decision: "ready",
        draft,
        context_binding: { applied: [binding(digest)] },
      },
    }).reviewed_draft.decision,
    "ready",
  );
});

test("missing declared source scope still blocks structural admission", () => {
  for (const applicability of [
    undefined,
    { channels: [], audience: "", boundaries: [] },
  ]) {
    const ctx = prepare({ brand_context: brandContext(applicability) });
    assert.equal(ctx.decision, "needs_more_evidence");
    assert.equal(ctx.evidence_assurance, "not_admitted");
    assert.match(ctx.blockers.join(" "), /no declared/);
  }
  const wrongField = prepare({
    brand_context: brandContext({
      surfaces: ["email"],
      audience: "operators",
      boundaries: [],
    }),
  });
  assert.equal(wrongField.decision, "needs_more_evidence");
});

const boundDraft = (overrides = {}) => ({
  decision: "ready",
  validation: { status: "pass", findings: [] },
  draft: {
    title: "Evidence-bound execution",
    body: "Receipts bind actions.",
    claims: [{ claim: "Receipts bind actions.", source_digests: [digest] }],
  },
  evidence_binding: {
    evidence_packet_digest: digest,
    source_digests: [digest],
  },
  ...overrides,
});
test("packaging retains source checks and does not bypass a missing context review", () => {
  assert.equal(
    prepareContent({ channel: "blog", draft: boundDraft() }).publish_draft
      .decision,
    "ready_for_handoff",
  );
  assert.equal(
    prepareContent({
      channel: "blog",
      draft: boundDraft({ evidence_binding: {} }),
    }).publish_draft.decision,
    "needs_input",
  );
  const unreviewed = boundDraft({
    context_binding: {
      required: [{ type: "brand_voice", packet_digest: digest }],
      applied: [{ packet_digest: digest, applied_rules: ["one ask"] }],
    },
  });
  assert.equal(
    prepareContent({ channel: "blog", draft: unreviewed }).publish_draft
      .decision,
    "needs_input",
  );
  const stray = boundDraft({
    draft: {
      title: "t",
      body: "b",
      claims: [{ claim: "c", source_digests: [otherDigest] }],
    },
  });
  assert.equal(
    prepareContent({ channel: "blog", draft: stray }).publish_draft.decision,
    "needs_input",
  );
});
test("handoff still binds exact digest and channel without granting external authority", () => {
  const packet = {
    decision: "ready_for_handoff",
    channel: "email",
    payload_digest: digest,
    delivery_status: "not_sent",
  };
  const target = { thread_locator: "github://acme/app/issues/7" };
  const ready = prepareHandoff({
    channel: "email",
    boundary_kind: "external",
    packet,
    target,
  });
  assert.equal(ready.handoff_packet.decision, "handoff_ready");
  assert.equal(ready.boundary_state.approval_required_for_delivery, true);
  for (const bad of [
    { ...packet, payload_digest: "" },
    { ...packet, channel: "blog" },
  ])
    assert.equal(
      prepareHandoff({
        channel: "email",
        boundary_kind: "external",
        packet: bad,
        target,
      }).handoff_packet.decision,
      "needs_input",
    );
  assert.equal(
    prepareHandoff({
      channel: "email",
      boundary_kind: "internal",
      packet,
      target,
    }).boundary_state.approval_required_for_delivery,
    false,
  );
});

test("a draft recalls what memory holds of what it's about, where the run works", () => {
  const place = [{ level: "personal" }, { level: "workspace" }, { level: "brand", brand: "acme" }];
  assert.deepEqual(recallPlan({}), { memory_recall: { path: "none" } });
  assert.deepEqual(recallPlan({ place, focus: " lee@example.org " }), { memory_recall: { path: "index", inputs: { levels: place, focus: "lee@example.org" } } });
  const levels = [{ level: "brand", brand: "acme" }];
  assert.deepEqual(recallPlan({ memory: levels, place, focus: "their question" }), { memory_recall: { path: "index", inputs: { levels, focus: "their question" } } }, "a caller narrows it");
  assert.deepEqual(recallPlan({ memory: [], place, focus: "their question" }), { memory_recall: { path: "none" } }, "or turns it off");
  // The person's rules come with every turn, so a draft about nothing in
  // particular, or answering a message, recalls nothing.
  assert.deepEqual(recallPlan({ place }), { memory_recall: { path: "none" } });
  assert.deepEqual(recallPlan({ place, focus: "lee@example.org", replying_to: "Their reply" }), { memory_recall: { path: "none" } });
});

test("a reader's hold is revised once, then withholds the draft", () => {
  const candidate = { decision: "ready", draft: { title: "T", body: "B", claims: [] } };
  const hold = { decision: "hold", reason: "\"Since we last spoke\": they haven't spoken." };
  const held = foldReading({ content_draft: candidate, reading: hold }).content_draft;
  assert.deepEqual(draftFeedback({ candidate: held, verified: { validation: { status: "pass" } } }), { revise: true, findings: [hold.reason] });
  assert.deepEqual(foldReading({ content_draft: candidate, reading: hold, revision: {} }).content_draft, { ...candidate, decision: "needs_more_evidence", review_checklist: [hold.reason] });
  assert.deepEqual(foldReading({ content_draft: candidate, reading: { decision: "ready", reason: "" } }).content_draft, candidate);
});

test("a draft goes out under its thread's subject with the footer once", () => {
  const follows = { earlier: [{ subject: "Your guide", body: "We will review one release pipeline for free.", sent_at: "2026-11-17T00:00:00Z" }], history: "One email, no reply." };
  const done = finished({ title: "New", body: "Hi Lee,\n\nOne more thing.\n\nThanks,\nJo" }, "Jo\nPrint shop", follows);
  assert.deepEqual(done, { title: "Your guide", body: "Hi Lee,\n\nOne more thing.\n\nJo\nPrint shop" });
  // A last paragraph that doesn't end on a line of the footer is the draft's own.
  assert.equal(finished({ title: "T", body: "Hi Lee,\n\nOne more thing." }, "Jo\nPrint shop", {}).body, "Hi Lee,\n\nOne more thing.\n\nJo\nPrint shop");
  assert.equal(finished({ title: "T", body: "One more thing.\n\nJo\nPrint shop" }, "Jo\nPrint shop", {}).body, "One more thing.\n\nJo\nPrint shop");
});


test("a quotation binds by its words, and keeps the source's own", () => {
  const email = "Please name two references.\n\nAlso, how does it work with GitLab CI?";
  assert.equal(bound(email, "Please name two references. \\n\\nAlso, how does it work with GitLab CI?"), email);
  assert.equal(bound(email, "name two  references."), "name two references.");
  assert.equal(bound('He said "yes" twice.', 'He said \\"yes\\" twice.'), 'He said "yes" twice.');
  assert.equal(bound(email, "name three references."), null);
});

test("a draft's body is its statements, joined as they're read", () => {
  const joined = assembled({
    title: "Kickoff",
    statements: [
      { said_by: "none", source_digests: [], support: [], text: "Hi Hana," },
      { said_by: "sender", source_digests: [digest], support: ["A review needs one engineer for about an hour."], text: "A review needs one engineer for about an hour.", starts_paragraph: true },
      { said_by: "none", source_digests: [], support: [], text: "It needs:", starts_paragraph: true },
      { said_by: "sender", source_digests: [digest], support: ["Read-only access."], text: "- read-only access", starts_line: true },
    ],
  });
  assert.equal(joined.body, "Hi Hana,\n\nA review needs one engineer for about an hour.\n\nIt needs:\n- read-only access");
  assert.deepEqual(joined.claims.map(({ claim }) => claim), ["A review needs one engineer for about an hour.", "- read-only access"]);
});

test("only a research draft requesting visible support selects whole claims", () => {
  const inputs = {
    objective: "Decide when to start.", audience: "operators", channel: "brief",
    evidence_kind: "research_packet", evidence_packet_digest: digest,
    evidence_pack: { ...evidence_pack, evidence_log: [
      { source_digest: digest, claim: "Delivery takes two weeks." },
      { source_digest: digest, claim: "Delivery takes two weeks." },
    ] },
  };
  assert.deepEqual(prepareEvidence(inputs).support_schema, { type: "string" });
  const brief = prepareEvidence({ ...inputs, show_support: true });
  assert.deepEqual(brief.support_schema, { type: "string", enum: ["Delivery takes two weeks."] });
  assert.equal(brief.evidence_context.show_support, true);
  const facts = prepareEvidence({ ...inputs, show_support: true, evidence_kind: "operator_supplied_facts",
    evidence_pack: { facts: ["Keep this internal."] } });
  assert.deepEqual(facts.support_schema, { type: "string" });
  assert.equal(facts.evidence_context.show_support, undefined);
});

test("a brief shows its cited passages once, with the same text at review and verification", () => {
  const evidence_context = {
    show_support: true,
    evidence_log: [
      { source_digest: digest, claim: "A week has seven days." },
      { source_digest: otherDigest, claim: "Delivery takes  two weeks." },
    ],
  };
  const draft = {
    statements: [{
      said_by: "sender", source_digests: [digest, otherDigest],
      text: "Allow fourteen days. A week has seven days.",
      support: ["A week has seven days.", "Delivery takes two weeks.", "Delivery takes  two weeks."],
    }],
  };
  const plain = assembled(draft);
  const content_draft = { decision: "ready", draft };
  const reader = assembleDraft({ content_draft, evidence_context }).content_draft;
  assert.equal(plain.body, draft.statements[0].text);
  assert.equal(reader.draft.body, plain.body + "\n\n“Delivery takes  two weeks.”");
  assert.deepEqual(reader.draft.claims, plain.claims);
  assert.deepEqual(reader.draft.statements, draft.statements);
  const checked = reviewContextUse({ evidence_context, content_draft });
  assert.equal(checked.reviewed_draft.decision, "ready");
  assert.equal(checked.reviewed_draft.draft.body, reader.draft.body);
});

test("showing evidence cannot promote uncited text, correspondence or unbound support", () => {
  const evidence_context = {
    show_support: true,
    evidence_log: [{ source_digest: digest, claim: "Private evidence." }],
    their_message: { digest: otherDigest, text: "Private reply." },
  };
  const draft = { statements: [
    { said_by: "them", source_digests: [otherDigest], text: "They replied.", support: ["Private reply."] },
    { said_by: "sender", source_digests: [], text: "A statement.", support: ["Private evidence."] },
    { said_by: "sender", source_digests: [digest], text: "A guess.", support: ["Invented."] },
  ] };
  assert.equal(assembled(draft, evidence_context).body, "They replied. A statement. A guess.");
  const result = reviewContextUse({ evidence_context, content_draft: { decision: "ready", draft } });
  assert.equal(result.reviewed_draft.decision, "needs_more_evidence");
});

test("a statement's words are in what it cites, and whose they are is whose it rests on", () => {
  const theirs = "sha256:" + "c".repeat(64);
  const context = {
    evidence_log: [
      { source_digest: digest, claim: "Shipwright doesn't hold SOC 2 or ISO 27001. The workshop ran 12 classes in 2024." },
    ],
    their_message: { digest: theirs, text: "I'm free this Thursday at 10:00 AM or 2:00 PM." },
  };
  const findings = (statement) => unboundStatements(context, { statements: [statement] });
  const sender = (text, support) => ({ said_by: "sender", source_digests: [digest], support, text });
  assert.deepEqual(findings(sender("We don't hold a SOC 2 certification.", ["Shipwright doesn't hold SOC 2 or ISO 27001."])), []);
  assert.match(findings(sender("We don't hold SOC 3.", ["We hold SOC 3."]))[0], /isn't in what/);
  assert.match(findings(sender("We don't hold SOC 3.", []))[0], /gives no words/);
  // Theirs is never the sender's to vouch for, and a report of theirs cites theirs alone.
  assert.match(findings({ said_by: "sender", source_digests: [theirs], support: ["this Thursday at 10:00 AM"], text: "Thursday at 10:00 AM works." })[0], /rests on the sender's evidence/);
  assert.deepEqual(findings({ said_by: "them", source_digests: [theirs], support: ["I'm free this Thursday at 10:00 AM"], text: "You're free this Thursday at 10:00 AM." }), []);
  assert.match(findings({ said_by: "them", source_digests: [digest], support: ["The workshop ran 12 classes in 2024."], text: "You ran 12 classes." })[0], /cites their messages alone/);
  assert.match(findings({ said_by: "none", source_digests: [theirs], support: [], text: "Thursday works." })[0], /reports what they said/);
  // What rests on nothing gives no words; what it says is its reader's to judge.
  const none = (text) => ({ said_by: "none", source_digests: [], support: [], text });
  assert.deepEqual(unboundStatements(context, { statements: [none("Hi Hana,"), none("Which day suits you?"), none("Happy to talk.")] }), []);
});

test("a reply's earlier messages are admitted, the sender's as the sender's evidence", () => {
  const admitted = prepareEvidence({
    objective: "Answer Hana",
    audience: "operators",
    channel: "email",
    evidence_pack: { facts: ["A review needs one engineer for about an hour."] },
    evidence_kind: "operator_supplied_facts",
    evidence_packet_digest: digest,
    replying_to: "Hana wrote: Tuesday 8 December at 10:00 works for me.",
    their_message_digest: otherDigest,
    earlier: [{ by: "sender", at: "2026-11-27T10:00:00Z", text: "I can do Tuesday 8 December at 10:00 or Wednesday 9 December at 14:00, Hobart time." }],
  }).evidence_context;
  assert.equal(admitted.decision, "ready");
  const [sam] = admitted.earlier;
  assert.ok(admitted.source_digests.includes(sam.digest));
  const accepted = { said_by: "sender", source_digests: [sam.digest], support: ["I can do Tuesday 8 December at 10:00"], text: "Tuesday 8 December at 10:00 it is." };
  assert.deepEqual(unboundStatements(admitted, { statements: [accepted] }), []);
  const alone = prepareEvidence({ objective: "x", audience: "y", channel: "email", evidence_pack: { facts: ["f"] }, evidence_kind: "operator_supplied_facts", evidence_packet_digest: digest, earlier: [{ by: "them", at: "2026-11-27T10:00:00Z", text: "Hi" }] }).evidence_context;
  assert.match(alone.blockers.join(" "), /earlier messages are a reply's/);
});

test("a line break written out as \\n is a finding its revision answers", () => {
  const ctx = prepare({});
  const result = reviewContextUse({
    evidence_context: ctx,
    content_draft: {
      decision: "ready",
      draft: { title: "One release", statements: [{ said_by: "none", source_digests: [], support: [], text: "Hi Mei,\\n\\nCould we look at one release?" }] },
      context_binding: { applied: [] },
    },
  });
  assert.equal(result.reviewed_draft.decision, "needs_more_evidence");
  assert.match(result.review_context.blockers.join(" "), /line break out as/);
});
