import test from "node:test";
import assert from "node:assert/strict";
import { checkClaims } from "./workflow/analyze/claims.mjs";

const sources = [
  { source_digest: "one", extracted: "The current report counts\n  accounts." },
  { source_digest: "two", extracted: "The earlier report counts people." },
];
const observation = { source_digest: "one", confidence: "verified", claim: "The current report counts accounts." };
const inference = { source_digest: "one", confidence: "inference", claim: "The cohorts might differ." };

function review(entries, decision = "ready", open_questions = []) {
  return checkClaims({ sources, candidate: { decision, evidence_log: entries, research_brief: { open_questions } } });
}

test("a cited observation can support separate inferences, with layout whitespace normalized", () => {
  assert.equal(review([observation, inference]).candidate.decision, "ready");
  assert.equal(review([inference]).candidate.decision, "needs_more_evidence");
});

test("a passage from a different document, added words and invented punctuation are withheld", () => {
  for (const change of [
    { source_digest: "two" },
    { claim: "The current report counts paying accounts." },
    { claim: "The current report. Counts accounts." },
    { claim: " " },
  ]) {
    const result = review([observation, { ...observation, ...change }]);
    assert.equal(result.candidate.decision, "needs_more_evidence");
    assert.match(result.questions[0], /claim 2/);
  }
});

test("a deliberate stop preserves the reason and disposition", () => {
  const questions = ["Which cohort should be measured?"];
  assert.deepEqual(review([], "needs_more_evidence", questions).questions, questions);
  assert.equal(review([], "not_worth_publishing").blocked_decision, "not_worth_publishing");
});
