import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import test from "node:test";

import { choose, facts, keep, read } from "./morning-brief.mjs";

const NOW = "2026-11-26T07:00:00.000Z";

/** A script's ctx, answering each composed skill from `skills` by its reference. */
function fakeCtx({
  now = NOW,
  wake,
  held,
  skills = {},
  max_calls = 1000,
} = {}) {
  const calls = [];
  return {
    calls,
    max_calls,
    context: { current: wake ? [{ type: "runx.loop.wake", data: wake }] : [] },
    now: async () => now,
    read: async (value) => value,
    tool: async (_name, { value }) => ({
      digest_result: {
        digest: `sha256:${createHash("sha256").update(JSON.stringify(value)).digest("hex")}`,
      },
    }),
    operation: async (name, inputs, options) => {
      calls.push({ operation: name, inputs, options });
      if (name === "store/key.inspect")
        return { provider_operation: { result: held ?? { version: 0 } } };
      return { provider_operation: { result: { status: "committed" } } };
    },
    skill: async (ref, inputs) => {
      calls.push({ skill: ref, inputs });
      const answer = skills[ref];
      if (answer instanceof Error) throw answer;
      return typeof answer === "function" ? answer(inputs) : answer;
    },
  };
}

const received = (
  id,
  thread_id,
  received_at,
  from = "priya@northwind.example",
  subject = "Re: Your release notes",
) => ({
  id,
  kind: "reply",
  thread_id,
  rfc_message_id: `<${id}@northwind.example>`,
  from,
  subject,
  body: "Can we move the review to Thursday?",
  received_at,
});

const calendar = (events, extra = {}) => ({
  calendar_context: {
    coverage: "complete",
    events,
    next_page_token: "",
    ...extra,
  },
});

test("a first brief covers the day before it, by thread, and holds where each source stopped", async () => {
  const ctx = fakeCtx({
    skills: {
      "../message#receive": {
        messages: [
          received("old", "thr_0", "2026-11-24T09:00:00.000Z"),
          received("m1", "thr_1", "2026-11-25T21:10:00.000Z"),
          received("m2", "thr_1", "2026-11-25T22:00:00.000Z"),
          {
            ...received(
              "b1",
              "thr_2",
              "2026-11-26T01:00:00.000Z",
              "ola@northwind.example",
            ),
            kind: "bounce",
            body: null,
          },
        ],
        unreadable: 1,
        gap: false,
        cursor: "4",
        more: false,
      },
      "../github#activity": (inputs) => {
        assert.deepEqual(inputs.repositories, [
          { repository: "runxhq/runx", since: "2026-11-25T07:00:00.000Z" },
        ]);
        return {
          coverage: [
            {
              repository: "runxhq/runx",
              started: true,
              complete: true,
              position: {
                updated_at: "2026-11-26T02:00:00Z",
                ids_at_mark: [553],
              },
              items: [
                {
                  number: 553,
                  kind: "issue",
                  state: "open",
                  new: true,
                  author: "ada",
                  title: "Install fails",
                  url: "https://github.com/runxhq/runx/issues/553",
                  updated_at: "2026-11-26T02:00:00Z",
                },
              ],
            },
          ],
        };
      },
      "../google-calendar#events": calendar([
        {
          status: "confirmed",
          summary: "Design review",
          all_day: false,
          start: "2026-11-26T10:00:00+11:00",
          end: "2026-11-26T10:30:00+11:00",
          self_response: "accepted",
        },
        { status: "cancelled", summary: "Dropped" },
      ]),
    },
  });
  const result = await read(ctx, {
    reader: "morning",
    mail: { connector: "mailsim" },
    repositories: ["runxhq/runx"],
    calendar_id: "primary",
  });

  assert.equal(result.as_of, NOW);
  assert.equal(result.since, "2026-11-25T07:00:00.000Z");
  assert.equal(result.until, "2026-11-27T07:00:00.000Z");
  assert.deepEqual(
    result.observations.map((item) => item.source_id),
    ["mail:thr_1", "mail:thr_2", "github:runxhq/runx#553"],
  );
  assert.match(
    result.observations[0].summary,
    /^Mail from priya@northwind\.example \(2 messages\) "Re: Your release notes": Can we move/,
  );
  assert.match(
    result.observations[1].summary,
    /^Mail to ola@northwind\.example bounced/,
  );
  assert.match(
    result.observations[2].summary,
    /^runxhq\/runx issue #553 opened by ada: Install fails$/,
  );
  assert.ok(
    result.observations.every((item) =>
      /^sha256:[0-9a-f]{64}$/.test(item.source_digest),
    ),
  );
  assert.deepEqual(result.agenda, [
    {
      start: "2026-11-26T10:00:00+11:00",
      end: "2026-11-26T10:30:00+11:00",
      all_day: false,
      summary: "Design review",
      response: "accepted",
    },
  ]);
  assert.deepEqual(result.coverage, [
    {
      source: "mail",
      connector: "mailsim",
      complete: true,
      read: 3,
      threads: 2,
      unreadable: 1,
    },
    { source: "github", repository: "runxhq/runx", complete: true, read: 1 },
    { source: "calendar", calendar_id: "primary", complete: true, read: 1 },
  ]);
  assert.deepEqual(result.place, {
    key: "brief:morning",
    version: 0,
    next: {
      github: {
        "runxhq/runx": {
          updated_at: "2026-11-26T02:00:00Z",
          ids_at_mark: [553],
        },
      },
      written_at: NOW,
      mail_cursor: "4",
    },
  });
  assert.deepEqual(
    ctx.calls.find((call) => call.skill === "../message#receive").inputs,
    { mail: { connector: "mailsim" } },
  );
  assert.deepEqual(
    ctx.calls.find((call) => call.skill === "../google-calendar#events").inputs,
    {
      calendar_id: "primary",
      time_min: NOW,
      time_max: "2026-11-27T07:00:00.000Z",
      page_size: 250,
    },
  );
});

test("a loop's brief is for when it woke, and its day ahead ends with the loop's day", async () => {
  const ctx = fakeCtx({
    now: "2026-11-26T08:00:00.000Z",
    wake: {
      now: "2026-11-25T20:00:00.000Z",
      day: {
        date: "2026-11-26",
        start: "2026-11-25T13:00:00Z",
        end: "2026-11-26T13:00:00Z",
      },
    },
    skills: { "../google-calendar#events": calendar([]) },
  });
  const result = await read(ctx, { reader: "morning", calendar_id: "primary" });
  assert.equal(result.as_of, "2026-11-25T20:00:00.000Z");
  assert.equal(result.until, "2026-11-26T13:00:00.000Z");
});

test("a later brief reads on from its places, and a source that fails is named while the others are read", async () => {
  const ctx = fakeCtx({
    held: {
      version: 3,
      last_event: {
        data: {
          mail_cursor: "40",
          github: {
            "runxhq/runx": {
              updated_at: "2026-11-25T02:00:00Z",
              ids_at_mark: [9],
            },
          },
          written_at: "2026-11-25T07:00:00.000Z",
        },
      },
    },
    skills: {
      "../message#receive": (inputs) => {
        assert.equal(inputs.after, "40");
        return {
          messages: [received("m1", "thr_1", "2026-11-24T00:00:00.000Z")],
          unreadable: 0,
          gap: false,
          cursor: "41",
          more: false,
        };
      },
      "../github#activity": (inputs) => {
        assert.deepEqual(inputs.repositories, [
          {
            repository: "runxhq/runx",
            position: { updated_at: "2026-11-25T02:00:00Z", ids_at_mark: [9] },
          },
        ]);
        throw Object.assign(new Error("GitHub answered 502"), {
          code: "provider_error",
        });
      },
      "../google-calendar#events": new Error("Calendar isn't connected"),
    },
  });
  const result = await read(ctx, {
    reader: "morning",
    mail: { connector: "nitrosend" },
    repositories: ["runxhq/runx"],
    calendar_id: "primary",
  });

  // Mail past a held cursor is all new, whenever it was written.
  assert.deepEqual(
    result.observations.map((item) => item.source_id),
    ["mail:thr_1"],
  );
  assert.equal(result.since, "2026-11-25T07:00:00.000Z");
  assert.deepEqual(result.coverage, [
    {
      source: "mail",
      connector: "nitrosend",
      complete: true,
      read: 1,
      threads: 1,
      unreadable: 0,
    },
    {
      source: "github",
      repository: "runxhq/runx",
      complete: false,
      read: 0,
      error: { code: "provider_error", message: "GitHub answered 502" },
    },
    {
      source: "calendar",
      calendar_id: "primary",
      complete: false,
      read: 0,
      error: { code: "failed", message: "Calendar isn't connected" },
    },
  ]);
  // A failed repository keeps its place; mail moves on.
  assert.equal(result.place.version, 3);
  assert.deepEqual(result.place.next.github, {
    "runxhq/runx": { updated_at: "2026-11-25T02:00:00Z", ids_at_mark: [9] },
  });
  assert.equal(result.place.next.mail_cursor, "41");
});

test("mail is read on until the inbox has no more, and says so when the calls run out first", async () => {
  let page = 0;
  const pages = () => {
    page += 1;
    return {
      messages: [
        received(`m${page}`, `thr_${page}`, "2026-11-26T01:00:00.000Z"),
      ],
      unreadable: 0,
      cursor: String(page),
      more: true,
    };
  };
  const ctx = fakeCtx({
    max_calls: 6,
    skills: { "../message#receive": pages },
  });
  const result = await read(ctx, {
    reader: "morning",
    mail: { connector: "mailsim" },
  });
  // Two calls for the place, then two for each page of mail.
  assert.equal(page, 2);
  assert.deepEqual(result.coverage[0], {
    source: "mail",
    connector: "mailsim",
    complete: false,
    read: 2,
    threads: 2,
    unreadable: 0,
  });
  assert.equal(result.place.next.mail_cursor, "2");
});

test("observations are reviewed twenty at a time, and what attention-review holds is counted, never chosen", async () => {
  const observations = Array.from({ length: 25 }, (_, index) => ({
    source: "mail",
    source_id: `mail:thr_${index}`,
    source_digest: `sha256:${"a".repeat(64)}`,
    source_kind: "mail",
    observed_at: `2026-11-26T0${Math.floor(index / 10)}:${String(index % 10).padStart(2, "0")}:00.000Z`,
    summary: `Mail ${index}`,
  }));
  const reviews = [];
  const ctx = fakeCtx({
    skills: {
      "../attention-review#review": (inputs) => {
        reviews.push(inputs);
        return reviews.length === 1
          ? {
              attention_packet: {
                decision: "ready",
                items: [
                  { source_id: "mail:thr_3", priority: "low" },
                  { source_id: "mail:thr_1", priority: "high" },
                ],
              },
            }
          : { attention_packet: { decision: "held", items: [] } };
      },
    },
  });
  const result = await choose(ctx, {
    as_of: NOW,
    priorities: "Customers first.",
    observations,
  });
  assert.deepEqual(
    reviews.map((review) => review.evidence.length),
    [20, 5],
  );
  assert.ok(reviews[0].evidence.every((item) => !("source" in item)));
  assert.match(
    reviews[0].objective,
    /What matters to them: Customers first\.$/,
  );
  assert.deepEqual(
    result.chosen.map((item) => [item.source_id, item.priority]),
    [
      ["mail:thr_1", "high"],
      ["mail:thr_3", "low"],
    ],
  );
  assert.equal(result.unreviewed, 5);
});

test("the facts state the window, what needs the person, the day ahead and each source's coverage", () => {
  const { facts: lines } = facts({
    as_of: NOW,
    since: "2026-11-25T07:00:00.000Z",
    until: "2026-11-27T07:00:00.000Z",
    observations: [{ source_id: "a" }, { source_id: "b" }, { source_id: "c" }],
    agenda: [
      {
        start: "2026-11-26T10:00:00+11:00",
        end: "2026-11-26T10:30:00+11:00",
        all_day: false,
        summary: "Design review",
      },
    ],
    coverage: [
      {
        source: "mail",
        connector: "google/gmail",
        complete: false,
        read: 12,
        threads: 7,
        unreadable: 0,
      },
      {
        source: "github",
        repository: "runxhq/runx",
        complete: false,
        read: 0,
        error: { code: "provider_error", message: "GitHub answered 502" },
      },
    ],
    chosen: [
      {
        source_id: "a",
        priority: "high",
        summary: "Mail from priya@northwind.example: Can we move the review?",
      },
    ],
    unreviewed: 0,
  });
  assert.deepEqual(lines, [
    "This brief covers what arrived from 2026-11-25T07:00:00.000Z to 2026-11-26T07:00:00.000Z, and the day ahead to 2026-11-27T07:00:00.000Z.",
    "Needs the person (high): Mail from priya@northwind.example: Can we move the review?",
    "From 2026-11-26T10:00:00+11:00 to 2026-11-26T10:30:00+11:00: Design review.",
    "2 other threads and changes arrived that didn't need the person.",
    "Mail through google/gmail: 12 messages in 7 threads, not all of it read yet; the next brief reads on.",
    "GitHub runxhq/runx couldn't be read: GitHub answered 502.",
  ]);
});

test("a day too full for a hundred facts states its agenda as one", () => {
  const agenda = Array.from({ length: 120 }, (_, index) => ({
    start: `s${index}`,
    end: `e${index}`,
    all_day: false,
    summary: `Event ${index}`,
  }));
  const { facts: lines } = facts({
    as_of: NOW,
    since: NOW,
    until: NOW,
    observations: [],
    agenda,
    coverage: [],
    chosen: [],
    unreviewed: 0,
  });
  assert.equal(lines.length, 3);
  assert.match(lines[2], /^The day ahead: From s0 to e0: Event 0\./);
});

test("the places move once the brief is written, at the version they were read at, and not when it's held", async () => {
  const place = {
    key: "brief:morning",
    version: 3,
    next: { mail_cursor: "41", github: {}, written_at: NOW },
  };
  const written = fakeCtx();
  const result = await keep(written, {
    place,
    draft: {
      draft: { title: "Thursday", body: "Priya asks to move the review." },
    },
    as_of: NOW,
    since: NOW,
    coverage: [],
    agenda: [],
    chosen: [],
  });
  assert.equal(result.written, true);
  assert.equal(result.moved, true);
  assert.deepEqual(result.brief, {
    title: "Thursday",
    body: "Priya asks to move the review.",
  });
  assert.deepEqual(written.calls, [
    {
      operation: "store/events.append",
      inputs: {
        stream: "places",
        key: "brief:morning",
        expected_version: 3,
        type: "places.moved",
        data: place.next,
      },
      options: { idempotency_key: "brief:morning@3" },
    },
  ]);

  const held = fakeCtx();
  const none = await keep(held, {
    place,
    draft: null,
    as_of: NOW,
    since: NOW,
    coverage: [],
    agenda: [],
    chosen: [],
  });
  assert.deepEqual(
    [none.written, none.moved, none.brief],
    [false, false, null],
  );
  assert.deepEqual(held.calls, []);
});
