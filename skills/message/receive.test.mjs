import { test } from "node:test";
import assert from "node:assert/strict";
import { given, message, receive } from "./receive.mjs";

/** A script's ctx over an inbox that always has more, one event a page. */
function inbox(max_calls) {
  const reads = [];
  return {
    reads,
    ctx: {
      max_calls,
      async operation(name, input) {
        reads.push({ name, input });
        const at = Number(input.after ?? "0");
        return {
          provider_operation: {
            result: {
              events: [
                {
                  id: `evt_${at}`,
                  type: "email.received",
                  timestamp: "2026-11-25T04:00:00Z",
                  data: { from: "a@b.example", text: "hi" },
                },
              ],
              cursor: String(at + 1),
              more: true,
            },
          },
        };
      },
      async read(value) {
        return value;
      },
    },
  };
}

test("a read that spends the step's calls stops where it stands and says there's more", async () => {
  const { ctx, reads } = inbox(5);
  const got = await receive(ctx, {
    mail: { connector: "mailsim", arrives: { webhook: "inbound" } },
    after: "7",
  });
  // Two calls a page (the read and its answer's read): two pages in five.
  assert.deepEqual(
    reads.map((read) => read.input.after),
    ["7", "8"],
  );
  assert.deepEqual(
    got.messages.map((read) => read.id),
    ["evt_7", "evt_8"],
  );
  assert.equal(got.cursor, "9");
  assert.equal(got.more, true);
});

test("an envelope is mail, mail that asks nothing, or unreadable", () => {
  const at = "2026-11-25T04:00:00Z";
  assert.equal(message({ id: "x", type: "email.opened", timestamp: at, data: {} }), false);
  assert.equal(
    message({ id: "x", type: "email.bounced", timestamp: at, data: { to: "a@b.example" } }),
    false,
  );
  assert.equal(message({ id: "x", type: "email.received", timestamp: at }), null);
  assert.equal(message({ type: 7, data: {} }), null);
  assert.equal(
    message({ id: "x", type: "email.received", timestamp: "soon", data: { from: "a@b.example" } }),
    null,
  );
  assert.equal(
    message({ type: "email.received", timestamp: at, data: { from: "A@B.example" } }, "dlv_1").id,
    "dlv_1",
  );
  assert.equal(
    message({
      id: "x",
      type: "email.received",
      timestamp: at,
      data: { from: "a@b.example", auto_submitted: "no" },
    }).kind,
    "reply",
  );
});

test("with no feed to keep the cursor, the inbox is read on from after", async () => {
  const { ctx, reads } = inbox(2);
  const got = await receive(ctx, { mail: { connector: "mailsim" }, after: "3" });
  assert.deepEqual(reads.map((read) => read.input), [{ after: "3", limit: 100 }]);
  assert.deepEqual(got.messages.map((read) => read.id), ["evt_3"]);
  assert.equal(got.cursor, "4");
});

test("an after given with a feed finishes a catch-up, and a gap starts one again", async () => {
  const fed = { connector: "mailsim", arrives: { feed: "mail.events" } };
  const going = inbox(2);
  await receive(going.ctx, { mail: fed, after: "9" });
  assert.deepEqual(going.reads.map((read) => read.input.after), ["9"]);
  const gapped = inbox(2);
  await receive(gapped.ctx, {
    mail: fed,
    after: "9",
    batch: [{ kind: "gap", connector: "mailsim", feed: "mail.events" }],
  });
  assert.deepEqual(gapped.reads.map((read) => read.input.after), [undefined]);
});

/** What a loop's batch gives as mail, before any inbox read: given, then each envelope read. */
function arrived(batch, mail) {
  const { envelopes, gap } = given(batch, mail);
  const events = [];
  let unreadable = 0;
  for (const { envelope, delivery } of envelopes) {
    const read = message(envelope, delivery);
    if (read) events.push(read);
    else if (read === null) unreadable += 1;
  }
  return { events, gap, unreadable };
}

test("the mail a loop is given is what its connector's feed or its mail webhook brought, each the slot's envelope, each readable event once", () => {
  // The mail slot's event, the Standard Webhooks envelope, as every mail connector sends it.
  const received = {
    id: "evt_1",
    type: "email.received",
    timestamp: "2026-11-18T01:00:00Z",
    data: {
      from: " Priya@Northwind.example ",
      thread_id: "m7",
      rfc_message_id: "<a@b>",
      subject: "Re: Hi",
      text: "Yes, let's talk.",
    },
  };
  const reply = {
    id: "evt_1",
    kind: "reply",
    thread_id: "m7",
    rfc_message_id: "<a@b>",
    from: "priya@northwind.example",
    subject: "Re: Hi",
    body: "Yes, let's talk.",
    received_at: "2026-11-18T01:00:00.000Z",
  };
  const batch = [
    // Pushed: its id is its delivery's when the body carries none.
    {
      kind: "webhook",
      name: "inbound",
      identity: "webhook/inbound/evt_1",
      payload: { ...received, id: undefined },
    },
    { kind: "webhook", name: "billing", identity: "webhook/billing/x", payload: received },
    {
      kind: "webhook",
      name: "inbound",
      identity: "webhook/inbound/evt_2",
      payload: { type: "email.received", data: { text: "no sender" } },
    },
    // An email delivered asks nothing of Fieldwork, and a soft bounce the provider retries.
    {
      kind: "webhook",
      name: "inbound",
      identity: "webhook/inbound/evt_3",
      payload: {
        type: "email.delivered",
        timestamp: "2026-11-18T01:00:00Z",
        data: { to: "x@example.org" },
      },
    },
    {
      kind: "webhook",
      name: "inbound",
      identity: "webhook/inbound/evt_4",
      payload: {
        type: "email.bounced",
        timestamp: "2026-11-18T01:00:00Z",
        data: { to: "x@example.org", bounce: { type: "soft" } },
      },
    },
    { kind: "message", text: "Focus on fintech." },
  ];
  assert.deepEqual(arrived(batch, { connector: "mailsim", arrives: { webhook: "inbound" } }), {
    events: [reply],
    gap: false,
    unreadable: 1,
  });
  const bounced = {
    id: "evt_9",
    type: "email.bounced",
    timestamp: "2026-11-18T02:00:00Z",
    data: { to: "Nobody@Northwind.example", thread_id: "m7", bounce: { type: "hard" } },
  };
  const away = {
    id: "evt_10",
    type: "email.received",
    timestamp: "2026-11-18T03:00:00Z",
    data: { from: "priya@northwind.example", text: "I'm away.", auto_submitted: "auto-replied" },
  };
  const fed = [
    { kind: "feed", connector: "acme/mail", feed: "inbox", data: bounced },
    { kind: "feed", connector: "acme/mail", feed: "inbox", data: away },
    { kind: "feed", connector: "acme/mail", feed: "events", data: received },
    { kind: "gap", connector: "acme/mail", feed: "inbox", cursor: '"9"' },
  ];
  const { events, gap, unreadable } = arrived(fed, {
    connector: "acme/mail",
    arrives: { feed: "inbox" },
  });
  assert.deepEqual(
    events.map((event) => [event.id, event.kind, event.from]),
    [
      ["evt_9", "bounce", "nobody@northwind.example"],
      ["evt_10", "auto_reply", "priya@northwind.example"],
    ],
  );
  assert.deepEqual([gap, unreadable], [true, 0]);
  // A webhook loop takes nothing from a feed, nor a feed loop from a webhook.
  assert.deepEqual(arrived(fed, { connector: "acme/mail", arrives: { webhook: "inbound" } }), {
    events: [],
    gap: false,
    unreadable: 0,
  });
  assert.deepEqual(arrived(batch, { connector: "mailsim", arrives: { feed: "inbox" } }), {
    events: [],
    gap: false,
    unreadable: 0,
  });
});

test("with no arrives named, nothing in the batch is this mailbox's mail", () => {
  const envelope = {
    id: "evt_1",
    type: "email.received",
    timestamp: "2026-11-25T04:00:00Z",
    data: { from: "a@b.example" },
  };
  const batch = [
    { kind: "webhook", payload: envelope },
    { kind: "feed", connector: "mailsim", data: envelope },
  ];
  assert.deepEqual(given(batch, { connector: "mailsim" }), { envelopes: [], gap: false });
});
