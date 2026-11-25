// What arrived for a mailbox, as messages. The mail slot's event is the
// Standard Webhooks envelope {id, type, timestamp, data} every mail
// connector gives (plans/0.12/contracts/fieldwork.md §7.9): email.received,
// email.bounced and email.complained. A loop is given some of it, by its
// connector's feed or posted to its webhook; the rest is read from the
// inbox after a cursor. This returns each once and keeps nothing: the
// caller keeps the cursor and what it made of each message.

const KINDS = {
  "email.received": "reply",
  "email.bounced": "bounce",
  "email.complained": "complaint",
};

/**
 * A provider's time as RFC 3339 with milliseconds. Providers give fractions
 * of any length; JavaScript's portable form has exactly three.
 */
function iso(at) {
  const exact = String(at).replace(
    /(\d{2}:\d{2}:\d{2})(?:\.(\d+))?(Z|[+-]\d{2}:\d{2})$/,
    (_, seconds, fraction = "", zone) => `${seconds}.${fraction.padEnd(3, "0").slice(0, 3)}${zone}`,
  );
  const millis = Date.parse(exact);
  if (Number.isNaN(millis)) throw new Error(`${at} isn't a time`);
  return new Date(millis).toISOString();
}

/**
 * One envelope as a message: null when it can't be read, false when it's
 * mail that asks nothing (a type the slot doesn't name, a soft bounce the
 * provider retries itself). The person is `data.from` for mail received and
 * `data.to` for a bounce or a complaint; an away message is a reply whose
 * `auto_submitted` isn't "no". `delivery` is a pushed delivery's own id.
 */
export function message(envelope, delivery = null) {
  if (envelope === null || typeof envelope !== "object") return null;
  const { data } = envelope;
  if (data === null || typeof data !== "object") return null;
  const kind = KINDS[envelope.type];
  if (!kind) return typeof envelope.type === "string" ? false : null;
  if (kind === "bounce" && data.bounce?.type !== "hard") return false;
  const id = envelope.id ?? delivery;
  const person = kind === "reply" ? data.from : Array.isArray(data.to) ? data.to[0] : data.to;
  const at = envelope.timestamp ?? data.received_at;
  if (
    !["string", "number"].includes(typeof id) ||
    typeof person !== "string" ||
    !person.trim() ||
    typeof at !== "string"
  )
    return null;
  let received_at;
  try {
    received_at = iso(at);
  } catch {
    return null;
  }
  const automatic =
    kind === "reply" &&
    Boolean(data.auto_submitted) &&
    String(data.auto_submitted).toLowerCase() !== "no";
  return {
    id: String(id),
    kind: automatic ? "auto_reply" : kind,
    thread_id: data.thread_id ?? null,
    rfc_message_id: data.rfc_message_id ?? null,
    from: person.trim().toLowerCase(),
    subject: data.subject ?? null,
    body: data.text ?? null,
    received_at,
  };
}

/**
 * The mail in a loop's batch: each event the connector's feed gave, or each
 * request posted to the loop's webhook, as `arrives` names it, and whether
 * the feed couldn't replay from its cursor.
 */
export function given(batch, mail) {
  const envelopes = [];
  let gap = false;
  for (const entry of batch) {
    const feed =
      mail.arrives?.feed !== undefined &&
      entry.connector === mail.connector &&
      entry.feed === mail.arrives.feed;
    if (entry.kind === "gap" && feed) gap = true;
    const pushed =
      entry.kind === "webhook" &&
      mail.arrives?.webhook !== undefined &&
      entry.name === mail.arrives.webhook;
    const envelope =
      entry.kind === "feed" && feed ? entry.data : pushed ? entry.payload : undefined;
    if (envelope === undefined) continue;
    // A pushed delivery's id is the last part of its identity, webhook/<name>/<id>.
    const delivery =
      pushed && typeof entry.identity === "string"
        ? entry.identity.split("/").slice(2).join("/") || null
        : null;
    envelopes.push({ envelope, delivery });
  }
  return { envelopes, gap };
}

/**
 * What arrived: what the loop was given, then the inbox, unless the
 * connector's feed keeps the cursor itself and the caller gives none. Mail
 * posted to a webhook, or read with no `arrives`, is read on from `after` (a
 * post can be lost, so every wake reads on); a feed with a gap is read from
 * the start, since it can't replay from its cursor; and an `after` given with
 * a feed reads on from it, as a caller does to finish a catch-up. Each
 * message once, by its id. A read stops when the inbox says there's no more,
 * or when the step's calls run out, and `more` says which, so the caller
 * reads on from `cursor`.
 */
export async function receive(ctx, input) {
  const { mail } = input;
  const seen = new Set();
  const messages = [];
  let unreadable = 0;
  const take = (envelope, delivery) => {
    const read = message(envelope, delivery);
    if (read === null) unreadable += 1;
    else if (read && !seen.has(read.id)) {
      seen.add(read.id);
      messages.push(read);
    }
  };
  const { envelopes, gap } = given(input.batch ?? [], mail);
  for (const { envelope, delivery } of envelopes) take(envelope, delivery);
  const fed = mail.arrives?.feed !== undefined;
  if (fed && !gap && input.after === undefined)
    return { messages, unreadable, gap, cursor: null, more: false };
  let cursor = gap ? null : (input.after ?? null);
  let more = true;
  // Each page is a call and the read of its answer.
  let calls = 0;
  while (more && calls + 2 <= ctx.max_calls) {
    calls += 2;
    const call = await ctx.operation(
      "mail/inbox.read",
      { ...(cursor === null ? {} : { after: cursor }), limit: 100 },
      { connector: mail.connector },
    );
    const page = (await ctx.read(call?.provider_operation))?.result ?? null;
    for (const envelope of page?.events ?? []) take(envelope, null);
    const next = page?.cursor ?? cursor;
    more = Boolean(page?.more) && next !== cursor;
    cursor = next;
  }
  return { messages, unreadable, gap, cursor, more };
}
