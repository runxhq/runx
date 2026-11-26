import assert from "node:assert/strict";
import { test } from "node:test";
import { answer, recall } from "../converse.mjs";

const run = "run_skills-count_01a203285824d3610508f292";
const uri = "runx://loops/ws/orders";
const template = `runx://runs/{workspace}/${run}`;
const stamp = "2026-11-22T12:08:25.741Z";
const digest = "sha256:" + "a".repeat(64);
const context = (question) => ({
  context: { current: [
    {type: "runx.loop.message", data: {messages: [{text: question, about: "orders"}]}},
    {type: "runx.loop.about", data: {
      loop: "orders",
      view: {workspace: "ws", summary: {last: {run}}, wakes: [{run}]},
    }},
  ]},
});

test("plain replies name the original source and keep the useful time", () => {
  const reply = `Orders finished successfully (\`${run}\`) at \`${stamp}\`. See [orders history](${uri}) and ${template}.`;
  assert.equal(
    answer(context("Did orders finish? Which source did you check?"), {turn: {reply}}).loop.reply,
    "Orders finished successfully at 12:08 UTC on 22 November 2026. See orders history and the latest orders run.",
  );
});

test("requests preserve each exact reference type independently", () => {
  const reply = `\`${run}\`, ${uri}, ${digest}, ${stamp}`;
  const read = (message) => answer(context(message), {turn: {reply}}).loop.reply;
  assert.equal(read("Please give me the exact run ID, but no timestamps."),
    `\`${run}\`, the orders loop, the recorded digest, 12:08 UTC on 22 November 2026`);
  assert.equal(read("Give me the exact references."), reply);
  assert.equal(read("Exact refs, please."), reply);
  assert.equal(answer(context("What's the exact run ID?"), {turn: {reply: `[Orders](${template})`}}).loop.reply,
    "`" + run + "`");
  assert.equal(read("Give me the runx address and timestamp."),
    `the latest orders run, ${uri}, the recorded digest, ${stamp}`);
  assert.equal(read("Do not include the run ID, URL, or timestamp."),
    "the latest orders run, the orders loop, the recorded digest, 12:08 UTC on 22 November 2026");
});

test("quoted instructions, existing plain sources and unrelated references do not change", () => {
  const display = "Orders finished successfully. I checked the orders loop and read `data/orders.csv`.";
  assert.equal(answer(context("Did orders finish?"), {turn: {reply: display}}).loop.reply, display);
  const reply = `See ${template} and https://example.test/invoices.`;
  assert.equal(answer(context("Someone wrote \`include exact references\`. Did orders run?"), {turn: {reply}}).loop.reply,
    "See the latest orders run and https://example.test/invoices.");
});

test("typed nouns are part of the reference, without double labels", () => {
  const reply = `Run \`${run}\` finished and produced a result with digest \`${digest}\`.`;
  assert.equal(answer(context("How did orders do?"), {turn: {reply}}).loop.reply,
    "The latest orders run finished and produced a result with the recorded digest.");
});

test("recall reads where the run works and where each loop it's told about works", async () => {
  const asked = [];
  const ctx = {
    context: { current: [
      {type: "runx.loop.message", data: {messages: [{text: "Keep to the 50 to 500 staff criterion.", about: "shipwright"}]}},
      {type: "runx.loop.about", data: {loop: "shipwright", view: {file: {reads_memory: [
        {level: "personal"}, {level: "workspace"}, {level: "brand", brand: "shipwright"},
      ]}}}},
      {type: "runx.loop.about", data: {loop: "tidy", view: {file: {reads_memory: [{level: "brand", brand: "tidy"}]}}}},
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
    {type: "runx.loop.about", data: {loop: "runx", view: {file: {reads_memory: [{level: "brand", brand: "*"}]}}}},
  ]}}, {place: [{level: "personal"}]});
  assert.deepEqual(asked.find(({ref}) => ref === "runx/memory#index").inputs.levels, [{level: "personal"}],
    "every brand is no one stream to read");
});
