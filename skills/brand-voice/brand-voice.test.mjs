import assert from "node:assert/strict";
import {test} from "node:test";
import {finalizeVoice, indexSources} from "./brand-voice.mjs";
test("the declared character budget admits Unicode examples without treating each surrogate as a character",()=>{const content="A clear source example. "+"🟠".repeat(11000);const result=indexSources({brand:"runx",source_material:[{kind:"approved",content}]}).source_index;assert.equal(result.decision,"ready");assert.equal(result.sources[0].content,content);});
test("a context remains held when its distinguishing source requirement is missing",()=>{const result=indexSources({brand:"runx",source_material:[{kind:"rejected",content:"Run anything effortlessly."}]}).source_index;assert.equal(result.decision,"needs_more_evidence");});

test("the workspace's VOICE.md is an approved source by its digest, never repeated, and a declined example keeps the person's reason", () => {
  const digest = `sha256:${"a".repeat(64)}`;
  const { source_index: index } = indexSources({
    brand: "Shipwright",
    voice: { files: [{ path: "VOICE.md", contents: "Plain words.", content_digest: digest }], missing: [] },
    source_material: [
      { kind: "rejected", label: "a declined draft", content: "We've reviewed 40 pipelines!", note: "It reads as a boast." },
    ],
  });
  assert.equal(index.decision, "ready");
  assert.deepEqual(index.sources[0], {
    source_id: "voice",
    kind: "approved",
    label: "VOICE.md, the brand's own voice guide, given whole in <voice>",
    digest,
  });
  assert.equal(index.sources[1].note, "It reads as a boast.");
});

test("an operator's note is a voice principle in its own words, first, whatever the synthesis made of it", () => {
  const { source_index: index } = indexSources({
    brand: "Shipwright",
    source_material: [
      { kind: "approved", content: "Hi Ana, one hour of one engineer's time." },
      { kind: "operator_note", content: "Never say how many pipelines we've reviewed." },
    ],
  });
  const packet = finalizeVoice({
    brand: "Shipwright",
    source_index: index,
    evidence_digest: `sha256:${"b".repeat(64)}`,
    brand_voice_draft: {
      decision: "ready",
      brand: "Shipwright",
      applicability: { channels: ["email"], audience: "engineering leaders", boundaries: [] },
      brand_voice: {
        voice_principles: [
          { rule: "Avoid counting past reviews.", source_ids: ["source:2"] },
          { rule: "Say what it costs them in time.", source_ids: ["source:1"] },
        ],
        claim_rules: { safe: [], requires_proof: [], forbidden: [] },
      },
      redactions: [],
      stop_conditions: [],
    },
  }).brand_voice_packet;
  assert.equal(packet.validation.status, "pass");
  assert.deepEqual(packet.brand_voice.voice_principles, [
    "Never say how many pipelines we've reviewed.",
    "Avoid counting past reviews.",
    "Say what it costs them in time.",
  ]);
  assert.deepEqual(packet.evidence.bindings[0], {
    rule: "Never say how many pipelines we've reviewed.",
    source_ids: ["source:2"],
  });
});
