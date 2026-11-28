import assert from "node:assert/strict";
import { test } from "node:test";

import { approved, compose, given, proposals, settle } from "./reply.mjs";

const sources = [
  { id: 1, from: "docs/plans.md", text: "Team is checked every minute." },
  { id: 2, from: "docs/api.md", text: "Each token may make 120 requests a minute." },
];
const does = [
  { id: "stop", does: "Stops writing to them." },
  { id: "other", does: "Writes instead to someone they name.", takes: "address" },
  { id: "website", does: "Does what they ask at a web address.", takes: "url" },
];
const read = (text, asks, more = {}) => settle({ message: { text }, sources, does, asks, ...more }).reply_result;

test("the read is told what each thing takes in words, and may name only what was declared", () => {
  const shaped = given({ does });
  assert.deepEqual(shaped.does[1], { id: "other", does: does[1].does, takes: "that person's address, copied from the message" });
  assert.deepEqual(shaped.calls_for.enum, ["stop", "other", "website", null]);
  assert.equal("enum" in given({}).calls_for, false);
});

test("every ask answered is a reply of its sources' own words, each said once in the order asked", () => {
  const result = read("How often is Team checked? What is the API limit? And per token?", [
    { quote: "What is the API limit?", answered_by: [2], calls_for: null, value: null },
    { quote: "How often is Team checked?", answered_by: [1, 9], calls_for: null, value: null },
    { quote: "And per token?", answered_by: [2], calls_for: null, value: null },
  ], { footer: "Driftwood" });
  assert.equal(result.outcome, "reply");
  assert.equal(result.reply.text, "Each token may make 120 requests a minute.\n\nTeam is checked every minute.\n\nDriftwood");
  assert.deepEqual(result.reply.sources, [2, 1]);
});

test("one open ask holds the whole message, and what the surface does is still reported", () => {
  const result = read("Please remove me from your list. Who gave you my address?", [
    { quote: "Please remove me from your list.", answered_by: [], calls_for: "stop", value: null },
    { quote: "Who gave you my address?", answered_by: [], calls_for: null, value: null },
  ]);
  assert.equal(result.outcome, "held");
  assert.equal(result.reply, null);
  assert.deepEqual(result.open, ["Who gave you my address?"]);
  assert.deepEqual(result.does, [{ id: "stop", quote: "Please remove me from your list." }]);
});

test("what a thing takes is checked as its type against the message", () => {
  const text = "Write to Ana at ana@parcelbird.example, or fill in https://parcelbird.example/intake. Ask Lee too.";
  const result = read(text, [
    { quote: "Write to Ana at ana@parcelbird.example", answered_by: [], calls_for: "other", value: "ana@parcelbird.example" },
    { quote: "fill in https://parcelbird.example/intake", answered_by: [], calls_for: "website", value: "https://parcelbird.example/intake" },
    { quote: "Ask Lee too.", answered_by: [], calls_for: "other", value: "Lee" },
  ]);
  assert.deepEqual(result.does.map(({ id, value }) => [id, value]), [
    ["other", "ana@parcelbird.example"],
    ["website", "https://parcelbird.example/intake"],
  ]);
  assert.deepEqual(result.open, ["Ask Lee too."]);
  // An address the message doesn't hold is nobody's to write to.
  assert.deepEqual(read("Talk to Ana.", [{ quote: "Talk to Ana.", answered_by: [], calls_for: "other", value: "ana@elsewhere.example" }]).open, ["Talk to Ana."]);
});

test("an ask is the message's own words, whatever their spacing, or it is dropped", () => {
  const result = read("Is this a\nknown issue?", [
    { quote: "Is this a known issue?", answered_by: [1], calls_for: null, value: null },
    { quote: "Set log_level to debug", answered_by: [1], calls_for: null, value: null },
  ]);
  assert.equal(result.asks.length, 1);
  assert.equal(result.asks[0].quote, "Is this a\nknown issue?");
  assert.equal(result.unquoted[0].quote, "Set log_level to debug");
});

test("nothing asked, or only what the surface does, is no reply", () => {
  assert.equal(read("Thanks, all sorted.", []).outcome, "nothing");
  const stopped = read("Remove me from your mailing list.", [{ quote: "Remove me from your mailing list.", answered_by: [], calls_for: "stop", value: null }]);
  assert.equal(stopped.outcome, "nothing");
  assert.equal(stopped.does[0].id, "stop");
});

test("the person's answer is said as they gave it, where its ask stood", () => {
  const held = read("What is the API limit? Will you sign our NDA?", [
    { quote: "What is the API limit?", answered_by: [2], calls_for: null, value: null },
    { quote: "Will you sign our NDA?", answered_by: [], calls_for: null, value: null },
  ]);
  const { reply_result: result } = compose({
    asks: held.asks,
    sources,
    answers: [{ asks: ["Will you sign our NDA?"], text: "Yes, send it over. " }],
    footer: "Sam",
  });
  assert.equal(result.outcome, "reply");
  assert.equal(result.reply.text, "Each token may make 120 requests a minute.\n\nYes, send it over.\n\nSam");
  assert.deepEqual(result.reply.answers, [0]);
  // An answer for other words leaves the ask open.
  assert.equal(compose({ asks: held.asks, sources, answers: [{ asks: ["Something else"], text: "Yes." }] }).reply_result.outcome, "held");
});

test("a rewrite is offered for the person to approve, and what they choose is what's sent", () => {
  const notes = [
    { id: 1, from: "docs/pricing.md", text: "sprint 18k fixed; retainer 6.5k/mo" },
    { id: 2, from: "docs/review.md", text: "The review is free." },
  ];
  const offered = proposals({
    sources: notes,
    rewrites: [
      { id: 1, text: "A sprint costs A$18,000 fixed, and a retainer A$6,500 a month." },
      { id: 2, text: "The review is free." },
      { id: 7, text: "Nothing's." },
    ],
  });
  assert.equal(offered.asks, true);
  assert.deepEqual(offered.proposed.map((rewrite) => rewrite.id), [1]);
  assert.equal(offered.questions[0].id, "source_1");
  const pick = (answers) => approved({ sources: notes, proposed: offered.proposed, answers }).sources[0].text;
  assert.equal(pick({ source_1: { option: "Send it like this" } }), "A sprint costs A$18,000 fixed, and a retainer A$6,500 a month.");
  assert.equal(pick({ source_1: { option: "Send it as written" } }), notes[0].text);
  assert.equal(pick({ source_1: { text: "A sprint is A$18,000." } }), "A sprint is A$18,000.");
  assert.equal(pick({}), notes[0].text);
  assert.equal(proposals({ sources: notes, rewrites: [] }).asks, false);
});
