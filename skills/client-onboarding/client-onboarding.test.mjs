import assert from "node:assert/strict";
import test from "node:test";
import { freeTimes, kickoffHeld, missing, reading, takeIn } from "./client-onboarding.mjs";

const items = [
  { id: "brand_assets", ask: "your logo and brand colours" },
  { id: "access", ask: "access to your analytics account" },
];

test("extract reads each item in the client's words, and which offered kickoff time they agree to", () => {
  const offered = [{ id: "time-1", start: "2026-12-01T23:00:00.000Z", end: "2026-12-01T23:30:00.000Z" }];
  const { schema, objective } = reading(items, offered);
  assert.deepEqual(Object.keys(schema.properties), ["brand_assets", "access", "kickoff"]);
  assert.deepEqual(schema.properties.kickoff.enum, ["time-1", null]);
  assert.match(objective, /time-1, 2026-12-01T23:00:00.000Z/);
  assert.deepEqual(Object.keys(reading(items, []).schema.properties), ["brand_assets", "access"]);
});

test("an item comes in once, in the words that gave it, and a kickoff once agreed stays agreed", () => {
  const offered = [{ id: "time-1", start: "2026-12-01T23:00:00.000Z", end: "2026-12-01T23:30:00.000Z" }];
  const message = { id: "m1", received_at: "2026-11-26T01:00:00Z" };
  const read = {
    decision: "ready",
    value: { brand_assets: "The logo is attached.", access: null, kickoff: "time-1" },
    citations: [
      { pointer: "/brand_assets", quote: "The logo is attached." },
      { pointer: "/kickoff", quote: "Tuesday at 10 works." },
    ],
  };
  const state = takeIn({ items: {}, sent: [] }, read, message, offered);
  assert.deepEqual(state.items, { brand_assets: { quote: "The logo is attached.", message_id: "m1", at: message.received_at } });
  assert.equal(state.kickoff.agreed.start, offered[0].start);
  assert.equal(state.kickoff.agreed.quote, "Tuesday at 10 works.");
  assert.deepEqual(missing(items, state), [items[1]]);
  // A reading extract held takes nothing in.
  assert.equal(takeIn(state, { decision: "held", value: null }, message, offered), state);
});

test("only the person's times the calendar shows free are offered, three at most, after now", () => {
  const times = ["2026-12-01T23:00:00Z", "2026-12-02T23:00:00Z", "2026-12-03T23:00:00Z", "2026-12-04T23:00:00Z", "2026-11-20T23:00:00Z"];
  const busy = [{ start: "2026-12-02T22:45:00Z", end: "2026-12-02T23:15:00Z" }];
  assert.deepEqual(freeTimes(times, 30, busy, "2026-11-26T00:00:00Z").map((slot) => slot.start), [
    "2026-12-01T23:00:00.000Z",
    "2026-12-03T23:00:00.000Z",
    "2026-12-04T23:00:00.000Z",
  ]);
});

test("the kickoff is held when the calendar has an event at its time, not cancelled, that's over", () => {
  const agreed = { start: "2026-12-01T23:00:00.000Z", end: "2026-12-01T23:30:00.000Z" };
  const event = { start: "2026-12-01T23:00:00Z", end: "2026-12-01T23:30:00Z", status: "confirmed" };
  assert.equal(kickoffHeld([event], agreed, "2026-12-02T00:00:00Z"), true);
  assert.equal(kickoffHeld([event], agreed, "2026-12-01T23:10:00Z"), false, "it isn't over");
  assert.equal(kickoffHeld([{ ...event, status: "cancelled" }], agreed, "2026-12-02T00:00:00Z"), false);
  assert.equal(kickoffHeld([{ ...event, start: "2026-12-01T22:00:00Z" }], agreed, "2026-12-02T00:00:00Z"), false);
});

/** A runtime for cycle and send: the store, the client's mail, and each skill's answer, scripted per pass. */
function runtime(script) {
  const store = new Map();
  const sends = [];
  let version = 0;
  const ctx = {
    max_calls: 600,
    context: { current: [] },
    now: async () => script.now,
    read: async (value) => value,
    operation: async (name, inputs) => {
      if (name === "store/key.inspect") {
        const data = store.get(inputs.key);
        return { provider_operation: { result: data ? { version, last_event: { data } } : null } };
      }
      assert.equal(inputs.expected_version, version, "each pass appends on the version it read");
      store.set(inputs.key, structuredClone(inputs.data));
      version += 1;
      return { provider_operation: { result: { status: "committed" } } };
    },
    skill: async (ref, inputs) => {
      if (ref === "../message#receive") return { messages: script.mail.splice(0), cursor: String(version + 1), more: false };
      if (ref === "../extract#extract") return { structured_extraction_result: script.read(inputs) };
      if (ref === "../google-calendar#freebusy") return { calendar_context: { coverage: "complete", busy: [] } };
      if (ref === "../google-calendar#events") return { calendar_context: { events: script.events } };
      if (ref === "../ghostwrite#draft") return { content_draft_packet: { decision: "ready", validation: { status: "pass" }, draft: { title: "Onboarding", body: inputs.facts.join(" ") } } };
      if (ref === "../message#send") {
        sends.push(inputs);
        return { provider_operation: { result: { id: `sent-${sends.length}` } } };
      }
      throw new Error(`unexpected ${ref}`);
    },
  };
  return { ctx, store, sends };
}

test("onboarding asks, takes in what comes, and proposes done once every item is in and the kickoff was held", async () => {
  const { cycle, send } = await import("./client-onboarding.mjs");
  const input = {
    client: { name: "Priya", email: "priya@northwind.example" },
    sender: { name: "Sam at Shipwright", from_address: "sam@shipwright.example" },
    mail: { connector: "mailsim" },
    items,
    kickoff: { calendar_id: "primary", minutes: 30, times: ["2026-12-01T23:00:00Z", "2026-12-03T23:00:00Z"] },
  };
  const script = { now: "2026-11-26T00:00:00Z", mail: [], events: [], read: () => ({ decision: "ready", value: {}, citations: [] }) };
  const { ctx, sends } = runtime(script);

  // First pass: everything is asked for, with both times, and waits for review.
  let pass = await cycle(ctx, input);
  assert.equal(pass.loop.notices[0].action.method, "send");
  assert.deepEqual(pass.summary.items_missing, ["brand_assets", "access"]);
  assert.equal(pass.summary.kickoff, "offered");
  // With a message waiting, a pass with nothing new asks nothing more.
  assert.equal((await cycle(ctx, input)).loop.notices, undefined);
  await send(ctx, input);
  assert.equal(sends.length, 1);
  assert.equal(sends[0].to, "priya@northwind.example");

  // They send the logo and agree the first time: the access is asked for again.
  script.mail.push({ id: "m1", kind: "reply", from: "Priya <priya@northwind.example>", rfc_message_id: "<m1@northwind.example>", subject: "Re: Onboarding", body: "Logo attached. Tuesday at ten works.", received_at: "2026-11-27T01:00:00Z" });
  script.read = () => ({ decision: "ready", value: { brand_assets: "Logo attached.", access: null, kickoff: "time-1" }, citations: [{ pointer: "/brand_assets", quote: "Logo attached." }, { pointer: "/kickoff", quote: "Tuesday at ten works." }] });
  script.now = "2026-11-27T02:00:00Z";
  pass = await cycle(ctx, input);
  assert.deepEqual(pass.summary.items_missing, ["access"]);
  assert.equal(pass.summary.kickoff, "agreed");
  assert.match(pass.loop.notices.map((notice) => notice.text).join(" "), /agreed the kickoff for 2026-12-01T23:00:00.000Z/);
  await send(ctx, input);
  assert.equal(sends[1].in_reply_to, "<m1@northwind.example>");

  // They grant access, and the calendar shows the kickoff held: done is proposed.
  script.mail.push({ id: "m2", kind: "reply", from: "priya@northwind.example", rfc_message_id: "<m2@northwind.example>", subject: "Re: Onboarding", body: "You're in as an analyst.", received_at: "2026-11-30T01:00:00Z" });
  script.read = () => ({ decision: "ready", value: { brand_assets: null, access: "You're in as an analyst." }, citations: [{ pointer: "/access", quote: "You're in as an analyst." }] });
  script.events = [{ start: "2026-12-01T23:00:00Z", end: "2026-12-01T23:30:00Z", status: "confirmed" }];
  script.now = "2026-12-02T00:00:00Z";
  pass = await cycle(ctx, input);
  assert.match(pass.loop.done.why, /every item, brand_assets, access, and the kickoff was held/);
  assert.equal(pass.summary.kickoff, "held");
  assert.equal(sends.length, 2, "nothing more is asked once it's done");
});
