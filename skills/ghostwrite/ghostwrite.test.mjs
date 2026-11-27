import assert from "node:assert/strict";
import test from "node:test";
import { createHash } from "node:crypto";
import {
  assembled,
  assembleDraft,
  bound,
  inSourceWords,
  sentencesHolding,
  unboundStatements,
  draftFeedback,
  finished,
  foldReading,
  prepareContent,
  prepareEvidence,
  prepareHandoff,
  inventedNumbers,
  recallPlan,
  repeated,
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

test("a draft states only numbers something admitted holds", () => {
  const context = {
    objective: "Reply to Priya",
    audience: "engineering leads",
    evidence_log: [{ claim: 'Priya wrote: "a 15-minute call next Tuesday"' }, { claim: "Shipwright has reviewed 40 pipelines since 2024." }],
  };
  const draft = (body) => ({ title: "Re: review", body });
  assert.deepEqual(inventedNumbers(context, draft("A 15-minute call works; we've reviewed forty pipelines since 2024.")), []);
  assert.deepEqual(inventedNumbers(context, draft("Tuesday at 2 PM works, for 15 minutes.")), ["2 pm"]);
  assert.deepEqual(inventedNumbers(context, draft("Since 2024, the team has reviewed 40 pipelines.")), []);
  assert.deepEqual(inventedNumbers(context, draft("Since 2024, the team has reviewed 41 pipelines.")), ["41 pipelines"]);
  // A number ending a sentence counts nothing in the next one.
  assert.deepEqual(inventedNumbers(context, draft("We've reviewed 40 pipelines since 2024.\n\nSam at Shipwright")), []);
  assert.deepEqual(inventedNumbers(context, draft("Reviews since 2024. Sam reviewed 41 pipelines.")), ["41 pipelines"]);
  assert.deepEqual(inventedNumbers(context, draft("Our review “since 2024.”\n\nSam at Shipwright")), []);
  assert.deepEqual(inventedNumbers(context, draft("(We've reviewed 40 pipelines since 2024.) Sam at Shipwright")), []);
  // Text the draft carries unchanged, as a footer, is the caller's, not invented.
  assert.deepEqual(inventedNumbers(context, draft("Thanks.\n12 Salamanca Place"), ["12 Salamanca Place"]), []);
  // A number is held counting what it counts: a currency, a unit, a scale.
  assert.deepEqual(inventedNumbers(context, draft("Reviews start at $40, or 40 dollars.")), ["$40", "40 dollars"]);
  assert.deepEqual(inventedNumbers(context, draft("It takes two weeks.")), ["two weeks"]);
  const scaled = { evidence_log: [{ claim: "Two engineers ship a million deploys over an hour of one engineer's time." }] };
  assert.deepEqual(inventedNumbers(scaled, draft("Two million deploys.")), ["two million deploys"]);
  // "One" is a number where it measures, which "an hour" holds.
  assert.deepEqual(inventedNumbers(scaled, draft("One engineer, one hour, in one day.")), ["one day"]);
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

test("a draft goes out under its thread's subject with the footer once, and a follow-up repeats nothing", () => {
  const follows = { earlier: [{ subject: "Your guide", body: "We will review one release pipeline for free and show you where the risk hides.", sent_at: "2026-11-17T00:00:00Z" }], history: "One email, no reply." };
  const done = finished({ title: "New", body: "Hi Lee,\n\nOne more thing.\n\nThanks,\nJo" }, "Jo\nPrint shop", follows);
  assert.deepEqual(done, { title: "Your guide", body: "Hi Lee,\n\nOne more thing.\n\nJo\nPrint shop" });
  assert.equal(repeated("As I said, we will review one release pipeline for free.", follows.earlier), "we will review one release pipeline for free");
  assert.equal(repeated("The review now covers rollback rehearsals.", follows.earlier), null);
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
      { said_by: "sender", source_digests: [digest], support: ["A review needs one engineer for about an hour."], text: "A review needs one engineer for about an hour." },
      { said_by: "none", source_digests: [], support: [], text: "It needs:", starts_paragraph: true },
      { said_by: "sender", source_digests: [digest], support: ["Read-only access."], text: "- read-only access", starts_line: true },
    ],
  });
  assert.equal(joined.body, "Hi Hana,\n\nA review needs one engineer for about an hour.\n\nIt needs:\n- read-only access");
  assert.deepEqual(joined.claims.map(({ claim }) => claim), ["A review needs one engineer for about an hour.", "- read-only access"]);
});

test("a day, a date or a time is never a writer's own, however it's said", () => {
  const context = {
    objective: "Write as Sam at Shipwright to April Chen.",
    evidence_log: [{ source_digest: digest, claim: "Ledgerline's changelog shows a rollback in October. A review can start within five business days of a kickoff call." }],
  };
  const asked = (text) => unboundStatements(context, { statements: [{ said_by: "none", source_digests: [], support: [], text: "Hi April," }, { said_by: "none", source_digests: [], support: [], text }] });
  // A question rests on nothing, so it names none.
  for (const [question, named] of [
    ["Could we start in January?", "january"],
    ["Would Tue or Thurs suit?", "tuesday, thursday"],
    ["Are Mondays easier for you?", "monday"],
    ["Shall we talk at noon?", "noon"],
    ["Is the weekend any good?", "weekend"],
    ["Could you reply by the end of the month?", "end of the month"],
    ["Would Q1 work for a start?", "q1"],
    ["Could we have this done in a few days?", "a few days"],
    ["Shall I send it over shortly?", "shortly"],
    ["Is early May too late?", "may"],
    ["Would April suit you?", "april"],
  ])
    assert.match(asked(question).join(" "), new RegExp(`states (?:.+, )?${named}, which the words it rests on don't`), question);
  // A name, a plain word and a number of days are none of these.
  for (const question of ["May I send the report over?", "Thus, would a review help?", "Which pipeline should we look at first?", "Would you like to schedule it now?"])
    assert.deepEqual(asked(question), [], question);
  // The sender's statement names a day its source names, however each writes it.
  const sender = (text, support) => unboundStatements(context, { statements: [{ said_by: "sender", source_digests: [digest], support, text }] });
  assert.deepEqual(sender("I saw Ledgerline's rollback in Oct.", ["Ledgerline's changelog shows a rollback in October."]), []);
  assert.match(sender("I saw Ledgerline's rollback in September.", ["Ledgerline's changelog shows a rollback in October."]).join(" "), /states september/);
  assert.match(sender("A review can start soon after a kickoff call.", ["A review can start within five business days of a kickoff call."]).join(" "), /states soon/);
  // A title names a day only where what's admitted does.
  const titled = (title) => inventedNumbers(context, { title });
  assert.deepEqual(titled("Ledgerline's October rollback"), []);
  assert.deepEqual(titled("A call on Tuesday?"), ["tuesday"]);
  assert.deepEqual(titled("Shipwright for April Chen"), []);
  // What's admitted names a part of the day in a longer name, and the plain one is held by it, never the other way.
  const brief = { objective: "This morning's brief: what needs the person." };
  assert.deepEqual(inventedNumbers(brief, { title: "A quiet morning, and GitHub unread" }), []);
  assert.deepEqual(inventedNumbers({ objective: "A brief of the morning." }, { title: "This morning's brief" }), ["this morning"]);
});

test("a statement rests on what it cites and states nothing those words don't", () => {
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
  assert.match(findings(sender("The workshop ran 2024 classes.", ["The workshop ran 12 classes in 2024."]))[0], /states 2024 class/);
  assert.match(findings(sender("We can start this week.", ["The workshop ran 12 classes in 2024."]))[0], /shares no word|states this week/);
  assert.match(findings(sender("I will send the calendar invite.", ["Shipwright doesn't hold SOC 2 or ISO 27001."]))[0], /shares no word/);
  assert.match(findings(sender("We don't hold SOC 3.", ["We hold SOC 3."]))[0], /isn't in what/);
  // Theirs is never the sender's to vouch for, and what's specific in it is quoted.
  assert.match(findings({ said_by: "sender", source_digests: [theirs], support: ["this Thursday at 10:00 AM"], text: "Thursday at 10:00 AM works." })[0], /rests on the sender's evidence/);
  assert.match(findings({ said_by: "them", source_digests: [theirs], support: ["I'm free this Thursday at 10:00 AM"], text: "Thursday at 10:00 AM works." })[0], /quoted in their words/);
  assert.deepEqual(findings({ said_by: "them", source_digests: [theirs], support: ["I'm free this Thursday at 10:00 AM"], text: 'You\'re free "this Thursday at 10:00 AM".' }), []);
  assert.match(findings({ said_by: "them", source_digests: [theirs], support: ["I'm free this Thursday"], text: 'You\'re free "on Friday".' })[0], /their messages don't say it/);
  // What rests on nothing speaks of neither the sender nor the reader,
  // however it's filed, but for a question and the opening greeting.
  const none = (text) => ({ said_by: "none", source_digests: [], support: [], text });
  assert.match(findings(none("I will send the invite."))[0], /speaks of the sender or the reader/);
  assert.match(findings(none("We've signed your NDA."))[0], /speaks of the sender or the reader/);
  assert.match(unboundStatements(context, { statements: [none("Hi Hana,"), none("You moved to weekly releases.")] })[0], /speaks of the sender or the reader/);
  assert.deepEqual(unboundStatements(context, { statements: [none("Hi Hana, I hope you are well,"), none("Which day suits you?"), none("Happy to talk.")] }), []);
  assert.deepEqual(findings(none("This follows the supplied conventions; it does not establish that every route does.")), []);
  assert.match(findings(none("I've sent the invite. Which address should I use?"))[0], /speaks of the sender or the reader/);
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

test("a piece of the answer written out in a title or a statement is a finding", () => {
  const ctx = prepare({});
  const review = (draft) =>
    reviewContextUse({ evidence_context: ctx, content_draft: { decision: "ready", draft, context_binding: { applied: [] } } }).review_context.blockers.join(" ");
  const greeting = { said_by: "none", source_digests: [], support: [], text: "Hi Grace," };
  assert.match(review({ title: "Email to Grace Liu at Stackmint}},review_checklist:[", statements: [greeting] }), /holds part of the answer's own structure/);
  assert.match(review({ title: "One release", statements: [{ ...greeting, text: "},{said_by:" }] }), /holds part of the answer's own structure/);
  assert.doesNotMatch(review({ title: "One release", statements: [greeting] }), /own structure/);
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

test("a source's sentence is found whole from words of it", () => {
  const doc = "One engineer's time for about an hour: a 45-minute kickoff call and a few\nquestions by email. Read-only access to the pipeline's repository and its CI\nlogs for the two weeks.";
  assert.deepEqual(sentencesHolding(doc, "a 45-minute kickoff call"), ["One engineer's time for about an hour: a 45-minute kickoff call and a few questions by email."]);
  // Words that run over two sentences give both, and a line break written out binds as one does.
  assert.deepEqual(sentencesHolding(doc, "questions by email. Read-only access"), [
    "One engineer's time for about an hour: a 45-minute kickoff call and a few questions by email.",
    "Read-only access to the pipeline's repository and its CI logs for the two weeks.",
  ]);
  assert.deepEqual(sentencesHolding(doc, "its CI\\nlogs"), ["Read-only access to the pipeline's repository and its CI logs for the two weeks."]);
  assert.equal(sentencesHolding(doc, "write access"), null);
  // A heading, a list item and a paragraph each hold their own, without their marker.
  const page = "## Timing\n\nA review starts within five days, e.g. on a Monday. The report follows.\n\n- Read-only access to one repository\n- Its CI logs\n1. A kickoff call";
  assert.deepEqual(sentencesHolding(page, "Timing"), ["Timing"]);
  assert.deepEqual(sentencesHolding(page, "five days"), ["A review starts within five days, e.g. on a Monday."]);
  assert.deepEqual(sentencesHolding(page, "CI logs"), ["Its CI logs"]);
  assert.deepEqual(sentencesHolding(page, "kickoff"), ["A kickoff call"]);
  // A stop after an abbreviation or an initial ends no sentence.
  assert.deepEqual(sentencesHolding("Ask J. Okoro at Shipwright Pty. Ltd. for the report. It's free.", "Okoro"), ["Ask J. Okoro at Shipwright Pty. Ltd. for the report."]);
});

test("a verbatim draft says what it says for someone in its source's own sentences", () => {
  const theirs = "sha256:" + "c".repeat(64);
  const context = {
    evidence_log: [
      { source_digest: digest, claim: "Mobile release pipelines built with Fastlane on GitHub Actions or Bitrise. We don't review Jenkins pipelines." },
      { source_digest: digest, claim: "If you want help with the fixes, a two-week remediation sprint costs A$18,000 fixed." },
    ],
    their_message: { digest: theirs, text: "Hi Sam,\n\nDoes this cover Fastlane on Bitrise? Also, who does the fixes?\n\nVictor" },
  };
  const none = (text, more = {}) => ({ said_by: "none", source_digests: [], support: [], text, ...more });
  const sender = (support, text = "") => ({ said_by: "sender", source_digests: [digest], support, text });
  const them = (support, text = "") => ({ said_by: "them", source_digests: [theirs], support, text });
  const written = {
    title: "Re: Release pipeline review",
    statements: [
      none("Hi Victor,"),
      sender(["Fastlane on GitHub Actions or Bitrise"], "We do review mobile release pipelines built with Fastlane on Bitrise."),
      them(["who does the fixes?"], "You asked who would do the fixes."),
      sender(["a two-week remediation sprint costs A$18,000 fixed"], "Your team does the work, or you can hire us."),
      none("Which pipeline should we look at first?", { starts_paragraph: true }),
    ],
  };
  const draft = inSourceWords(context, written);
  assert.equal(
    assembled(draft).body,
    'Hi Victor,\n\nMobile release pipelines built with Fastlane on GitHub Actions or Bitrise. You wrote: "Also, who does the fixes?" If you want help with the fixes, a two-week remediation sprint costs A$18,000 fixed.\n\nWhich pipeline should we look at first?',
  );
  assert.deepEqual(unboundStatements(context, draft, [], true), []);
  // Put in its sources' words again, it's the same draft.
  assert.deepEqual(inSourceWords(context, draft), draft);
  // The sender's own words are the sender's to say, whole.
  const offered = inSourceWords(context, { statements: [{ said_by: "sender", source_digests: [], support: ["two-week review"], text: "We'd love to help." }] }, ["A free two-week review of one release pipeline."]);
  assert.equal(offered.statements[0].text, "A free two-week review of one release pipeline.");
  // Whose words they are is where they're found, whatever their writer filed them as.
  const misfiled = inSourceWords(context, { statements: [none("Hi Victor,"), { said_by: "sender", source_digests: [], support: [], text: "who does the fixes?" }, none("We don't review Jenkins pipelines.")] });
  assert.deepEqual(misfiled.statements.slice(1).map(({ said_by, source_digests, text }) => [said_by, source_digests, text]), [
    ["them", [theirs], 'You wrote: "Also, who does the fixes?"'],
    ["sender", [digest], "We don't review Jenkins pipelines."],
  ]);
  assert.deepEqual(unboundStatements(context, misfiled, [], true), []);
  // What no source holds stays as written, and is refused: the writer's
  // own words are the opening greeting and a question, and nothing else.
  const refused = (...statements) => unboundStatements(context, inSourceWords(context, { statements }), [], true).join(" ");
  assert.match(refused(sender(["We review Jenkins pipelines."], "We review Jenkins pipelines.")), /"We review Jenkins pipelines\." isn't words of any source/);
  assert.match(refused(sender([], "I will send the review details over.")), /isn't words of any source/);
  assert.match(refused(none("Hi Victor,"), none("Happy to talk.")), /"Happy to talk\." isn't words of any source/);
  assert.match(refused(none("Here are the review details.", { starts_paragraph: true }), sender(["Bitrise"])), /"Here are the review details\." isn't words of any source/);
  assert.equal(refused(none("Hi Victor, thanks for confirming,"), none("Which day suits you?")), "");
  assert.match(refused(none("Hi Victor,"), none("Does Tuesday at 10:00 suit you?")), /states 10:00 suit, tuesday/);
  // A statement left empty says nothing, and isn't held against the draft.
  assert.equal(refused(none("Hi Victor,"), sender(["Bitrise"]), none("")), "");
  assert.match(refused(none("Hi Victor,"), sender(["Bitrise"]), none("I've sent the invite. Which address should I use?")), /"I've sent the invite\. Which address should I use\?" isn't words of any source/);
  // A sentence is sent once, and a draft that only says back what they wrote gives them nothing.
  assert.match(refused(none("Hi Victor,"), sender(["Bitrise"]), sender(["GitHub Actions or Bitrise"])), /is in the draft more than once/);
  assert.match(refused(none("Hi Victor,"), them(["who does the fixes?"])), /sends nothing of the sender's and asks nothing/);
  // Without verbatim the draft is checked as its writer worded it.
  assert.deepEqual(unboundStatements(context, { statements: [none("Hi Victor,"), none("Happy to talk.")] }), []);
});

test("a verbatim draft is read and sealed in its sources' words, whatever its writer worded", () => {
  const fact = "A review needs one engineer's time for about an hour.";
  const ctx = prepareEvidence({
    objective: "Answer Mei",
    audience: "operators",
    channel: "email",
    evidence_pack: { facts: [fact] },
    evidence_kind: "operator_supplied_facts",
    evidence_packet_digest: digest,
  }).evidence_context;
  const content_draft = {
    decision: "ready",
    draft: {
      title: "One release",
      statements: [
        { said_by: "none", source_digests: [], support: [], text: "Hi Mei," },
        { said_by: "sender", source_digests: [digest], support: ["one engineer's time"], text: "I will send the review details over." },
      ],
    },
    context_binding: { applied: [] },
  };
  const read = assembleDraft({ content_draft, evidence_context: ctx, verbatim: true }).content_draft.draft;
  assert.equal(read.body, `Hi Mei,\n\n${fact}`);
  const sealed = reviewContextUse({ evidence_context: ctx, content_draft, verbatim: true });
  assert.equal(sealed.reviewed_draft.decision, "ready");
  assert.equal(sealed.reviewed_draft.draft.body, `Hi Mei,\n\n${fact}`);
  assert.deepEqual(sealed.reviewed_draft.draft.claims.map(({ claim }) => claim), [fact]);
  // Where it must make a claim, one that only reports what they said is refused.
  const theirs = { ...ctx, their_message: { digest: otherDigest, text: "Our legal team will send the NDA." }, source_digests: [...ctx.source_digests, otherDigest] };
  const echo = { decision: "ready", draft: { title: "Re: NDA", statements: [{ said_by: "them", source_digests: [otherDigest], support: ["Our legal team will send the NDA."], text: "" }, { said_by: "none", source_digests: [], support: [], text: "Shall we look out for it?" }] }, context_binding: { applied: [] } };
  assert.equal(reviewContextUse({ evidence_context: theirs, content_draft: echo, verbatim: true }).reviewed_draft.decision, "ready");
  assert.match(reviewContextUse({ evidence_context: theirs, content_draft: echo, verbatim: true, requires_claim: true }).review_context.blockers.join(" "), /makes no claim of the sender's/);
  // As its writer worded it, the same draft says what its source doesn't.
  assert.equal(assembleDraft({ content_draft, evidence_context: ctx }).content_draft.draft.body, "Hi Mei,\n\nI will send the review details over.");
});
