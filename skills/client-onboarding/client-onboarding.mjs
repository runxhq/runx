// Client onboarding: one loop per client, which ends when every item its
// file lists has come in and the kickoff was held, and the person accepts
// that it's done. Its record is one key in its own store: where it read the
// mail to, what each item came as, the kickoff times offered and agreed, and
// the message waiting for the person's review.

const STREAM = "onboarding";
/** The most kickoff times one message offers. */
const OFFERED = 3;

/** A call counter: every call and read counts against the step's calls. */
function budget(ctx) {
  let calls = 0;
  const count = (run) => async (...args) => {
    calls += 1;
    return run(...args);
  };
  return {
    room: (needed) => calls + needed <= ctx.max_calls,
    skill: count((ref, inputs) => ctx.skill(ref, inputs)),
    operation: count((name, inputs, options) => ctx.operation(name, inputs, options)),
    read: count((value) => ctx.read(value)),
  };
}

const keyOf = (client) => `onboarding:${client.email.toLowerCase()}`;
const from = (message, client) => String(message.from ?? "").toLowerCase().includes(client.email.toLowerCase());
const at = (instant) => new Date(instant).toISOString();

/** The record as held, and its version, or a new one. */
async function held(call, client) {
  const inspected = await call.operation("store/key.inspect", { stream: STREAM, key: keyOf(client) });
  const record = (await call.read(inspected?.provider_operation))?.result;
  return { version: record?.version ?? 0, state: record?.last_event?.data ?? { items: {}, sent: [] } };
}

/**
 * Append `event` to the client's record at the version it was read at, and
 * whether it landed: committed, or replayed because this same append landed
 * before. Another call that moved the record first leaves it unlanded.
 */
async function record(call, client, version, type, data) {
  const appended = await call.operation(
    "store/events.append",
    { stream: STREAM, key: keyOf(client), expected_version: version, type, data },
    { idempotency_key: `${keyOf(client)}@${version}` },
  );
  const status = (await call.read(appended?.provider_operation))?.result?.status;
  return status === "committed" || status === "replayed";
}

/** The client's mail since the record's cursor, oldest first. */
async function readMail(call, mail, cursor, client) {
  const messages = [];
  let after = cursor;
  let more = true;
  while (more && call.room(2)) {
    const page = await call.skill("../message#receive", {
      mail: { connector: mail.connector },
      ...(after === undefined || after === null ? {} : { after }),
    });
    for (const message of await call.read(page.messages)) {
      if (message.kind === "reply" && from(message, client) && message.body) messages.push(message);
    }
    const moved = page.cursor !== after;
    after = page.cursor ?? after;
    more = Boolean(page.more) && moved;
  }
  messages.sort((left, right) => Date.parse(left.received_at) - Date.parse(right.received_at));
  return { messages, cursor: after };
}

/**
 * What extract reads one of the client's messages for: each item it
 * provides, in their words, and which offered kickoff time they agree to.
 */
export function reading(items, offered) {
  const properties = Object.fromEntries(items.map((item) => [item.id, { type: ["string", "null"], description: `What they give for: ${item.ask}` }]));
  if (offered.length) properties.kickoff = { enum: [...offered.map((slot) => slot.id), null], description: "The offered kickoff time they agree to, if they agree to one." };
  return {
    schema: { type: "object", additionalProperties: false, properties },
    objective: [
      "Read the client's email and quote, for each item it names, the words in which they provide it or say where it is.",
      ...(offered.length
        ? ["The kickoff times offered were: " + offered.map((slot) => slot.id + ", " + slot.start).join("; ") + ". Set kickoff to the one they agree to, quoting their agreement, or null when they agree to none."]
        : []),
      "Leave a field null when the email doesn't provide it; never treat a promise to send something later as the thing itself.",
    ].join(" "),
  };
}

/** The record with what one reading took in. */
export function takeIn(state, read, message, offered) {
  if (read?.decision !== "ready" || !read.value) return state;
  const quotes = new Map((read.citations ?? []).map((citation) => [citation.pointer, citation.quote]));
  const items = { ...state.items };
  for (const [id, value] of Object.entries(read.value)) {
    if (id === "kickoff" || typeof value !== "string" || items[id]) continue;
    items[id] = { quote: quotes.get(`/${id}`) ?? value, message_id: message.id, at: message.received_at };
  }
  const slot = offered.find((entry) => entry.id === read.value.kickoff);
  return {
    ...state,
    items,
    ...(slot && !state.kickoff?.agreed
      ? { kickoff: { ...state.kickoff, agreed: { ...slot, quote: quotes.get("/kickoff") ?? "", message_id: message.id } } }
      : {}),
  };
}

/** The person's kickoff times the calendar shows free, in order, at most three. */
export function freeTimes(times, minutes, busy, after) {
  const span = minutes * 60_000;
  return times
    .map((time) => Date.parse(time))
    .filter((start) => Number.isFinite(start) && start > Date.parse(after))
    .filter((start) => !busy.some((interval) => start < Date.parse(interval.end) && Date.parse(interval.start) < start + span))
    .sort((left, right) => left - right)
    .slice(0, OFFERED)
    .map((start, index) => ({ id: `time-${index + 1}`, start: at(start), end: at(start + span) }));
}

/** Whether the calendar shows the agreed kickoff held: an event at its start, not cancelled, now over. */
export function kickoffHeld(events, agreed, as_of) {
  return events.some((event) =>
    event.status !== "cancelled" &&
    Date.parse(event.start) === Date.parse(agreed.start) &&
    Date.parse(event.end) <= Date.parse(as_of));
}

/** What's still to come in: the items not in yet, and the kickoff. */
export function missing(items, state) {
  return items.filter((item) => !state.items[item.id]);
}

async function busyBetween(call, calendar_id, time_min, time_max) {
  const page = await call.skill("../google-calendar#freebusy", { calendar_id, time_min, time_max });
  const context = await call.read(page.calendar_context);
  if (context.coverage !== "complete") throw new Error("the calendar's free/busy isn't complete, so no time is offered");
  return context.busy ?? [];
}

async function eventsAround(call, calendar_id, agreed) {
  const page = await call.skill("../google-calendar#events", { calendar_id, time_min: agreed.start, time_max: agreed.end, page_size: 50 });
  return (await call.read(page.calendar_context)).events ?? [];
}

/** One pass: the client's mail taken in, the kickoff checked, and the next ask written, or done proposed. */
export async function cycle(ctx, input) {
  const call = budget(ctx);
  const wake = (ctx.context?.current ?? []).find((entry) => entry.type === "runx.loop.wake")?.data;
  const as_of = at(input.as_of ?? wake?.now ?? (await ctx.now()));
  const { version, state: before } = await held(call, input.client);
  let state = before;
  const { messages, cursor } = await readMail(call, input.mail, state.cursor, input.client);
  const offered = state.kickoff?.offered ?? [];
  for (const message of messages) {
    const { schema, objective } = reading(input.items, offered);
    const extracted = await call.skill("../extract#extract", { content: message.body, source_id: message.id, schema, objective });
    state = takeIn(state, await call.read(extracted.structured_extraction_result), message, offered);
  }
  if (cursor !== undefined && cursor !== null) state = { ...state, cursor };
  const latest = messages.at(-1) ?? null;
  if (latest) state = { ...state, last_from_client: { id: latest.id, rfc_message_id: latest.rfc_message_id ?? null, at: latest.received_at, subject: latest.subject } };

  const agreed = state.kickoff?.agreed;
  const held_kickoff = agreed ? kickoffHeld(await eventsAround(call, input.kickoff.calendar_id, agreed), agreed, as_of) : false;
  if (held_kickoff && !state.kickoff.held_at) state = { ...state, kickoff: { ...state.kickoff, held_at: agreed.end } };
  const outstanding = missing(input.items, state);
  const notices = [];
  let done = null;
  if (!outstanding.length && held_kickoff) {
    done = { why: `${input.client.name} has sent every item, ${input.items.map((item) => item.id).join(", ")}, and the kickoff was held on ${agreed.start}.` };
  } else if (!state.pending && (latest || !state.sent.length)) {
    // Something is still to come and nothing waits for the person: one
    // message asks for it, offering kickoff times until one is agreed.
    const times = agreed
      ? []
      : freeTimes(input.kickoff.times, input.kickoff.minutes, await busyBetween(call, input.kickoff.calendar_id, as_of, at(Math.max(...input.kickoff.times.map((time) => Date.parse(time))) + input.kickoff.minutes * 60_000)), as_of);
    if (outstanding.length || times.length) {
      const asks = outstanding.map((item) => `${item.id}: ${item.ask}`);
      const { content_draft_packet: written } = await call.skill("../ghostwrite#draft", {
        objective: `${input.sender.name} writes to ${input.client.name} to finish onboarding: ask for ${outstanding.length ? outstanding.map((item) => item.ask).join("; ") : "nothing more"}${times.length ? ", and offer the kickoff times listed, asking which suits them" : ""}.`,
        audience: `${input.client.name}, a new client`,
        channel: "email",
        facts: [
          ...(input.facts ?? []),
          ...asks.map((ask) => `Onboarding still needs ${ask}.`),
          ...times.map((slot) => `A ${input.kickoff.minutes}-minute kickoff can start at ${slot.start}.`),
          ...(agreed ? [`The kickoff is agreed for ${agreed.start}.`] : []),
        ],
        ...(latest ? { replying_to: `${input.client.name} wrote on ${latest.received_at}:\n\n${latest.body}`.slice(0, 65536) } : {}),
        ...(input.footer ? { footer: input.footer } : {}),
        ...(input.memory ? { memory: input.memory, focus: input.client.email } : {}),
      });
      const packet = await call.read(written);
      if (packet?.decision === "ready" && packet.validation?.status === "pass") {
        state = {
          ...state,
          ...(times.length ? { kickoff: { ...state.kickoff, offered: times } } : {}),
          pending: { subject: packet.draft.title, body: packet.draft.body, written_at: as_of, ...(latest?.rfc_message_id ? { in_reply_to: latest.rfc_message_id } : {}) },
        };
        notices.push({ text: `A message to ${input.client.name} is ready for review: ${packet.draft.title}`, action: { method: "send", label: "Review and send" } });
      } else {
        const why = packet?.review_checklist?.[0] ?? packet?.validation?.findings?.[0]?.message ?? "what it would say isn't supported";
        notices.push({ text: "The message to " + input.client.name + " was held: " + why });
      }
    }
  }
  if (agreed && !held_kickoff && !before.kickoff?.agreed) {
    notices.push({ text: `${input.client.name} agreed the kickoff for ${agreed.start}. Put it on the calendar; onboarding is done once it's held.` });
  }
  let changed = JSON.stringify(state) !== JSON.stringify(before);
  // What this pass found is kept only if the record is still as it read it:
  // a send recorded meanwhile wins, and the next pass reads again from it.
  if (changed && !(await record(call, input.client, version, "onboarding.moved", state))) {
    return {
      loop: { changed: false },
      summary: { as_of, read: messages.length, moved: "the record moved while this pass read it, so nothing was kept; the next pass reads again" },
    };
  }
  return {
    loop: { changed, ...(notices.length ? { notices } : {}), ...(done ? { done } : {}) },
    summary: {
      as_of,
      read: messages.length,
      items_in: input.items.length - outstanding.length,
      items_missing: outstanding.map((item) => item.id),
      kickoff: held_kickoff ? "held" : agreed ? "agreed" : state.kickoff?.offered?.length ? "offered" : "not_offered",
      pending: Boolean(state.pending),
    },
  };
}

/** The person's review: the waiting message sent once at its gate, and recorded. */
export async function send(ctx, input) {
  const call = budget(ctx);
  const { version, state } = await held(call, input.client);
  if (!state.pending) return { loop: { changed: false }, sent: null };
  const key = `${keyOf(input.client)}:${state.sent.length + 1}`;
  const result = await call.skill("../message#send", {
    mail: { connector: input.mail.connector },
    to: input.client.email,
    from_email: input.sender.from_address,
    from_name: input.sender.name,
    subject: state.pending.subject,
    body: state.pending.body,
    ...(state.pending.in_reply_to ? { in_reply_to: state.pending.in_reply_to } : {}),
    idempotency_key: key,
    approval_reason: `Send this onboarding message to ${input.client.name}.`,
  });
  const sent = (await call.read(result.provider_operation))?.result ?? {};
  const { pending, ...rest } = state;
  const next = { ...rest, sent: [...state.sent, { key, subject: pending.subject, message_id: sent.id ?? null }] };
  // Sent as approved; recorded only if the record is still as it was read.
  if (!(await record(call, input.client, version, "onboarding.sent", next))) {
    return {
      loop: {
        changed: false,
        notices: [{ text: `The message to ${input.client.name} was sent, but onboarding's record changed while it waited for approval, so the send isn't recorded. Look at the record before the next message.` }],
      },
      sent: { key, subject: pending.subject, recorded: false },
    };
  }
  return { loop: { changed: true }, sent: { key, subject: pending.subject, recorded: true } };
}
