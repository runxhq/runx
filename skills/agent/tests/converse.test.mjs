import assert from "node:assert/strict";
import { test } from "node:test";
import { answer, recall } from "../converse.mjs";

const run = "run_skills-count_01a203285824d3610508f292";
const context = (question) => ({
  context: { current: [
    {type: "runx.loop.message", data: {messages: [{text: question, about: "orders"}]}},
  ]},
});

test("the reply goes as the turn wrote it, and what was heard only in the person's words", () => {
  const reply = `Orders finished. Its run is \`${run}\`.`;
  const result = answer(context("Orders should run before nine. What's the run id?"), {
    turn: { reply, heard: [{ about: "orders", said: "Orders should run before nine." }, { about: "orders", said: "Run it at eight." }] },
  });
  assert.equal(result.loop.reply, reply);
  assert.deepEqual(result.heard, [{ about: "orders", said: "Orders should run before nine.", on: "orders" }]);
  assert.equal(result.unquoted.length, 1);
});

test("recall reads where the run works and where each loop it's told about works", async () => {
  const asked = [];
  const ctx = {
    context: { current: [
      {type: "runx.loop.message", data: {messages: [{text: "Keep to the 50 to 500 staff criterion.", about: "shipwright"}]}},
      {type: "runx.loop.about", data: {loop: "shipwright", reads_memory: [
        {level: "personal"}, {level: "workspace"}, {level: "brand", brand: "shipwright"},
      ]}},
      {type: "runx.loop.about", data: {loop: "tidy", reads_memory: [{level: "brand", brand: "tidy"}]}},
    ]},
    skill: async (ref, inputs) => {
      asked.push({ref, inputs});
      return {entries: []};
    },
    read: async (value) => value,
  };
  await recall(ctx, {place: [{level: "personal"}, {level: "workspace"}]});
  const index = asked.find(({ref}) => ref === "runx/memory#index");
  assert.deepEqual(index.inputs.levels, [
    {level: "personal"}, {level: "workspace"}, {level: "brand", brand: "shipwright"},
  ], "a loop nobody spoke of isn't read, and no level twice");
  asked.length = 0;
  await recall({...ctx, context: {current: [
    {type: "runx.loop.message", data: {messages: [{text: "Hello", about: "runx"}]}},
    {type: "runx.loop.about", data: {loop: "runx", reads_memory: [{level: "brand", brand: "*"}]}},
  ]}}, {place: [{level: "personal"}]});
  assert.deepEqual(asked.find(({ref}) => ref === "runx/memory#index").inputs.levels, [{level: "personal"}],
    "every brand is no one stream to read");
});


/** Recall's calls for a turn on `question`, each with its inputs. */
async function recalled(question) {
  const calls = [];
  await recall({
    ...context(question),
    async skill(ref, inputs) { calls.push({ref, inputs}); return {entries: []}; },
    async read(entries) { return entries; },
  });
  return calls;
}

test("a turn describes the workspace's documents before it reads memory's index", async () => {
  const calls = await recalled("What changed in the plan?");
  assert.deepEqual(calls.map(({ref}) => ref), ["runx/memory#describe", "runx/memory#index"],
    "a document added since the last turn is described before the turn reads what memory holds");
  assert.deepEqual(calls[0].inputs, {only_whole: true});
});

test("a long message is cut to the focus's bytes between characters", async () => {
  const focus = (await recalled("Queue status " + "’".repeat(400))).at(-1).inputs.focus;
  assert.ok(Buffer.byteLength(focus, "utf8") <= 512);
  assert.equal(Buffer.from(focus, "utf8").toString("utf8"), focus, "no character is cut in two");
  const wide = (await recalled("😀".repeat(200))).at(-1).inputs.focus;
  assert.ok(Buffer.byteLength(wide, "utf8") <= 512);
  assert.deepEqual([...wide], Array(128).fill("😀"), "four bytes each, whole");
});

test("a message of only punctuation or emoji keeps its focus", async () => {
  for (const question of ["?!", "👍🎉"]) {
    const focus = (await recalled(question)).at(-1).inputs.focus;
    assert.ok(focus?.startsWith(question), `${question} is its own focus`);
  }
});
