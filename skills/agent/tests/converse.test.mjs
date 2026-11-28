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
