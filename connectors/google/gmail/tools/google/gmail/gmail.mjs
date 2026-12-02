// The mail slot on Gmail, run by the person's own runx with their
// connection's token (runx plans/connections.md): message.send, message.read,
// thread.read and inbox.read, each mail as the slot's Standard Webhooks
// envelope. Gmail backs no feed here: a feed is a read runx carries out
// itself, never a process (loop contract E4), so a mail loop on Gmail reads
// its inbox on from its cursor.
//
// A cursor is what Gmail can resume from, in base 36 to stay within the
// slot's 64 characters:
//   h<history id>.<seconds>   Gmail's history after that id. The time is when
//                             everything before the id had been read, so
//                             when Gmail no longer holds that history, the
//                             inbox is read from that time instead.
//   s<history id>.<since>.<anchored>.<until>[.<page token>]
//                             the inbox from `since` to `until`, a page at a
//                             time, then Gmail's history after the id, which
//                             Gmail gave between `anchored` and `until`.
// Each time errs early: a time a cursor resumes from is read before Gmail
// answers, and an end after, so a catch-up may read a message twice (the
// caller keeps each once, by its id) but never misses one.
// Without a cursor inbox.read starts when the mailbox was connected, never
// before.
//
// It answers {"refused": why} for what it won't do, before anything is sent,
// and {"unauthorized": why} when Gmail doesn't take the token, so runx renews
// it once. Anything else it can't do it says on stderr and exits non-zero.

import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";

const GMAIL = "https://gmail.googleapis.com/gmail/v1/users/me";
const CURSOR_MAX = 64;
const TEXT_MAX = 262_144;
const ADDRESS = /^[^\s<>@,;]+@[^\s<>@,;]+$/u;
const ANGLE_ID = /^<[^<>\s]+>$/u;
const MESSAGE_ID = /^[0-9a-f]{1,64}$/u;
const PAGE_TOKEN = /^[A-Za-z0-9_-]{1,40}$/u;
const SKIPPED_LABELS = ["DRAFT", "SPAM", "TRASH"];

const token = process.env.GOOGLE_ACCESS_TOKEN ?? "";
/** Set once Gmail took a send: from then on, whatever goes wrong may have sent it. */
let performed = false;

/** What the tool won't do, said before anything is sent. */
class Refusal extends Error {}
/** Gmail didn't take the token. */
class Unauthorized extends Error {}
/** Gmail answered with a status; 404 under a history cursor means its history ran out. */
class GmailError extends Error {
  constructor(status, text) {
    super(`Gmail answered ${status}: ${text.slice(0, 300)}`);
    this.status = status;
  }
}

async function gmail(method, path, query, body) {
  const url = new URL(`${GMAIL}${path}`);
  for (const [name, value] of Object.entries(query ?? {})) {
    if (value !== undefined) url.searchParams.set(name, String(value));
  }
  const response = await fetch(url, {
    method,
    headers: {
      authorization: `Bearer ${token}`,
      accept: "application/json",
      ...(body === undefined ? {} : { "content-type": "application/json" }),
    },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });
  if (response.status === 401) throw new Unauthorized("Gmail didn't take the connection's token");
  if (!response.ok) throw new GmailError(response.status, await response.text());
  return await response.json();
}

const record = (value) => {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("Gmail returned an invalid object.");
  return value;
};
const recordArray = (value) => {
  if (value === undefined) return [];
  if (!Array.isArray(value) || value.some((item) => !item || typeof item !== "object")) throw new Error("Gmail returned an invalid list.");
  return value;
};
function requiredText(value, maximum, label) {
  if (typeof value !== "string" || !value.trim() || value.trim().length > maximum) {
    throw new Refusal(`${label} must be a non-empty string of at most ${maximum} characters.`);
  }
  return value.trim();
}
const optionalText = (value, maximum) => (typeof value === "string" && value.trim() && value.trim().length <= maximum ? value.trim() : undefined);
function boundedInteger(value, minimum, maximum, fallback, label) {
  const resolved = value === undefined ? fallback : value;
  if (!Number.isSafeInteger(resolved) || resolved < minimum || resolved > maximum) {
    throw new Refusal(`${label} must be an integer between ${minimum} and ${maximum}.`);
  }
  return resolved;
}

/** The Message-ID a key sets: the same key always names the same message. */
const keyMessageId = (key) => `<${createHash("sha256").update(key, "utf8").digest("hex").slice(0, 40)}@runx.ai>`;

function parseCursor(value) {
  const text = requiredText(value, CURSOR_MAX, "after");
  const history = text.match(/^h([0-9a-z]{1,14})\.([0-9a-z]{1,8})$/u);
  if (history) return { mode: "history", history: fromBase36(history[1]), since: Number.parseInt(history[2], 36) };
  const scan = text.match(/^s([0-9a-z]{1,14})\.([0-9a-z]{1,8})\.([0-9a-z]{1,8})\.([0-9a-z]{1,8})(?:\.([A-Za-z0-9_-]{1,40}))?$/u);
  if (scan) {
    return {
      mode: "scan",
      history: fromBase36(scan[1]),
      since: Number.parseInt(scan[2], 36),
      anchored: Number.parseInt(scan[3], 36),
      until: Number.parseInt(scan[4], 36),
      ...(scan[5] ? { pageToken: scan[5] } : {}),
    };
  }
  throw new Refusal("after is not a Gmail cursor this connector gave.");
}

function formatCursor(cursor) {
  const history = BigInt(cursor.history).toString(36);
  const text = cursor.mode === "history"
    ? `h${history}.${cursor.since.toString(36)}`
    : `s${history}.${cursor.since.toString(36)}.${cursor.anchored.toString(36)}.${cursor.until.toString(36)}${cursor.pageToken ? `.${cursor.pageToken}` : ""}`;
  if (text.length > CURSOR_MAX) throw new Error("Gmail's page token doesn't fit the mail slot's cursor.");
  return text;
}

function fromBase36(text) {
  let value = 0n;
  for (const digit of text) value = value * 36n + BigInt(Number.parseInt(digit, 36));
  return value.toString();
}

function historyId(value) {
  const text = typeof value === "number" ? String(value) : requiredText(value, 20, "history id");
  if (!/^[1-9][0-9]{0,19}$/u.test(text)) throw new Error("Gmail returned an invalid history id.");
  return text;
}

function pageToken(value) {
  if (!PAGE_TOKEN.test(value)) throw new Error("Gmail returned a page token the mail slot's cursor can't carry.");
  return value;
}

function gmailId(value, label) {
  const text = requiredText(value, 64, label);
  if (!MESSAGE_ID.test(text)) throw new Refusal(`${label} is not a Gmail id.`);
  return text;
}

function address(value, label) {
  const text = requiredText(value, 320, label).toLowerCase();
  if (!ADDRESS.test(text)) throw new Refusal(`${label} must be one email address.`);
  return text;
}

function angleId(value, label) {
  const text = requiredText(value, 998, label);
  if (!ANGLE_ID.test(text)) throw new Refusal(`${label} must be one Message-ID in angle brackets.`);
  return text;
}

function angleOrNull(value) {
  const bare = value?.trim().replace(/^<|>$/gu, "");
  return bare ? `<${bare}>` : null;
}

function requiredBody(value) {
  if (typeof value !== "string" || !value.trim() || value.length > TEXT_MAX) {
    throw new Refusal(`body must be non-empty plain text of at most ${TEXT_MAX} characters.`);
  }
  return value;
}

function instant(value, label) {
  const at = Date.parse(requiredText(value, 64, label));
  if (Number.isNaN(at)) throw new Refusal(`${label} must be a time.`);
  return at;
}

const labels = (message) => (Array.isArray(message.labelIds) ? message.labelIds.filter((label) => typeof label === "string") : []);

function internalDate(message) {
  const at = Number(message.internalDate);
  if (!Number.isSafeInteger(at) || at <= 0) throw new Error("Gmail returned a message without its time.");
  return new Date(at).toISOString();
}

/** A message's headers by lowercased name, the first of each. */
function headersOf(message) {
  const headers = new Map();
  for (const header of recordArray(record(message.payload ?? {}).headers)) {
    const name = typeof header.name === "string" ? header.name.toLowerCase() : undefined;
    if (name && typeof header.value === "string" && !headers.has(name)) headers.set(name, header.value);
  }
  return headers;
}

const addressList = (value) => (value ? [...value.matchAll(/<?([^\s<>@,;"]+@[^\s<>@,;"]+)>?/gu)].map((match) => match[1].toLowerCase()) : []);
const firstAddress = (value) => addressList(value)[0] ?? null;

/** A sent message as the slot's send answers it. */
function sentMessage(message) {
  const headers = headersOf(message);
  const from = headers.get("from");
  return {
    id: gmailId(message.id, "message id"),
    thread_id: gmailId(message.threadId, "thread id"),
    rfc_message_id: angleOrNull(headers.get("message-id")),
    to: firstAddress(headers.get("to")),
    from_email: firstAddress(from),
    from_name: displayName(from),
    subject: headers.get("subject") ?? null,
    body: textOf(message),
    in_reply_to: angleOrNull(headers.get("in-reply-to")),
    sent_at: internalDate(message),
    scheduled_for: null,
  };
}

function displayName(value) {
  const name = value?.replace(/<[^>]*>/u, "").trim().replace(/^"|"$/gu, "").trim();
  return name ? decodeWords(name) : null;
}

/** RFC 2047 encoded-words, as Gmail keeps a header a client encoded. */
function decodeWords(value) {
  return value.replace(/=\?([^?]+)\?([BbQq])\?([^?]*)\?=/gu, (_, charset, encoding, text) => {
    const bytes = encoding.toUpperCase() === "B"
      ? Buffer.from(text, "base64")
      : Buffer.from(text.replace(/_/gu, " ").replace(/=([0-9A-Fa-f]{2})/gu, (_m, hex) => String.fromCharCode(Number.parseInt(hex, 16))), "latin1");
    return decode(bytes, charset);
  });
}

/** The delivery-status part of a multipart/report, when the message is one. */
function deliveryReport(payload) {
  if (String(payload.mimeType ?? "").toLowerCase() !== "multipart/report") return undefined;
  return parts(payload).find((part) => String(part.mimeType ?? "").toLowerCase() === "message/delivery-status");
}

const parts = (part) => [part, ...recordArray(part.parts).flatMap(parts)];

/** A message as plain, untrusted text: its text part, or its HTML part with the markup taken out. */
function textOf(message) {
  const all = parts(record(message.payload ?? {})).filter((part) => !String(part.filename ?? ""));
  const plain = all.find((part) => String(part.mimeType ?? "").toLowerCase() === "text/plain");
  const html = all.find((part) => String(part.mimeType ?? "").toLowerCase() === "text/html");
  const chosen = plain ?? html;
  if (!chosen) return null;
  const body = record(chosen.body ?? {});
  if (typeof body.data !== "string") return null;
  const charset = headerParameter(chosen, "content-type", "charset") ?? "utf-8";
  let text = decode(Buffer.from(body.data, "base64url"), charset).replace(/\r\n/gu, "\n");
  if (!plain) text = plainFromHtml(text);
  return text.length > TEXT_MAX ? text.slice(0, TEXT_MAX) : text;
}

function headerParameter(part, header, parameter) {
  const value = recordArray(part.headers).find((item) => String(item.name ?? "").toLowerCase() === header)?.value;
  return typeof value === "string" ? value.match(new RegExp(`${parameter}="?([^";\\s]+)"?`, "iu"))?.[1] : undefined;
}

function decode(bytes, charset) {
  try {
    return new TextDecoder(charset.toLowerCase()).decode(bytes);
  } catch {
    return new TextDecoder("utf-8").decode(bytes);
  }
}

function plainFromHtml(html) {
  return html
    .replace(/<(script|style)[^>]*>[\s\S]*?<\/\1>/giu, "")
    .replace(/<br\s*\/?>/giu, "\n")
    .replace(/<\/(p|div|li|tr|h[1-6])>/giu, "\n")
    .replace(/<[^>]+>/gu, "")
    .replace(/&nbsp;/gu, " ")
    .replace(/&lt;/gu, "<")
    .replace(/&gt;/gu, ">")
    .replace(/&quot;/gu, "\"")
    .replace(/&#39;/gu, "'")
    .replace(/&amp;/gu, "&")
    .replace(/\n{3,}/gu, "\n\n")
    .trim();
}

/** A display name as a header phrase: quoted when it's ASCII, encoded when it isn't. */
const encodedPhrase = (name) => (/^[\x20-\x7e]*$/u.test(name) ? `"${name.replace(/["\\]/gu, "\\$&")}"` : encodedWord(name));

/** RFC 2047 B encoding, each word at most 75 characters. */
function encodedWord(text) {
  if (/^[\x20-\x7e]*$/u.test(text)) return text;
  const words = [];
  let chunk = "";
  for (const character of text) {
    if (Buffer.byteLength(chunk + character, "utf8") > 45) {
      words.push(chunk);
      chunk = "";
    }
    chunk += character;
  }
  if (chunk) words.push(chunk);
  return words.map((word) => `=?UTF-8?B?${Buffer.from(word, "utf8").toString("base64")}?=`).join("\r\n ");
}

function rfc2822Date(date) {
  const days = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
  const months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
  const pad = (value) => String(value).padStart(2, "0");
  return `${days[date.getUTCDay()]}, ${pad(date.getUTCDate())} ${months[date.getUTCMonth()]} ${date.getUTCFullYear()} `
    + `${pad(date.getUTCHours())}:${pad(date.getUTCMinutes())}:${pad(date.getUTCSeconds())} +0000`;
}

/** One plain-text message, CRLF throughout, its body base64 in 76-character lines. */
function mime(message) {
  const body = Buffer.from(message.body.replace(/\r?\n/gu, "\r\n"), "utf8").toString("base64").match(/.{1,76}/gu) ?? [];
  return [
    `From: ${message.from}`,
    `To: ${message.to}`,
    `Subject: ${encodedWord(message.subject)}`,
    `Date: ${rfc2822Date(message.date)}`,
    `Message-ID: ${message.messageId}`,
    ...(message.inReplyTo ? [`In-Reply-To: ${message.inReplyTo}`, `References: ${message.references}`] : []),
    "MIME-Version: 1.0",
    "Content-Type: text/plain; charset=UTF-8",
    "Content-Transfer-Encoding: base64",
    "",
    ...body,
    "",
  ].join("\r\n");
}

const seconds = (round) => Math[round](Date.now() / 1000);

async function findByMessageId(messageId) {
  const page = record(await gmail("GET", "/messages", { q: `rfc822msgid:${messageId.slice(1, -1)}`, includeSpamTrash: true, maxResults: 1 }));
  const [first] = recordArray(page.messages);
  return first ? await getMessage(gmailId(first.id, "message id")) : undefined;
}

async function getMessage(id, format = "full") {
  try {
    return record(await gmail("GET", `/messages/${id}`, { format }));
  } catch (error) {
    if (error instanceof GmailError && error.status === 404) return undefined;
    throw error;
  }
}

/** The send-as address must be the mailbox's own or one Gmail verified. */
async function assertSender(fromEmail) {
  const listed = record(await gmail("GET", "/settings/sendAs"));
  const allowed = recordArray(listed.sendAs).some((alias) =>
    String(alias.sendAsEmail ?? "").toLowerCase() === fromEmail
    && (alias.isPrimary === true || alias.verificationStatus === "accepted"));
  if (!allowed) throw new Refusal("from_email is neither the Gmail mailbox nor one of its verified send-as addresses.");
}

/** Whether `from` wrote to the mailbox after `since`, to the millisecond. */
async function wroteSince(from, since) {
  const page = record(await gmail("GET", "/messages", { q: `from:${from} after:${Math.floor(since / 1000) - 1}`, maxResults: 100 }));
  // A further page holds more of their mail than one second could.
  if (optionalText(page.nextPageToken, 2000)) return true;
  for (const item of recordArray(page.messages)) {
    const message = await getMessage(gmailId(item.id, "message id"), "minimal");
    if (message && Number(message.internalDate) > since) return true;
  }
  return false;
}

// message.send: one message per key, read back from Sent by the Message-ID
// the key sets. A lookup finds what was sent under the key; a readback finds
// it or fails.
async function send(input) {
  const key = requiredText(input.idempotency_key, 255, "idempotency_key");
  const messageId = keyMessageId(key);
  if (input.phase === "lookup") {
    const held = await findByMessageId(messageId);
    return held ? sentMessage(held) : null;
  }
  if (input.phase === "readback") {
    const held = await findByMessageId(messageId);
    if (!held) throw new Error("no message was sent under the key");
    return sentMessage(held);
  }
  const to = address(input.to, "to");
  const fromEmail = address(input.from_email, "from_email");
  const fromName = requiredText(input.from_name, 255, "from_name");
  const subject = requiredText(input.subject, 998, "subject");
  const body = requiredBody(input.body);
  const inReplyTo = input.in_reply_to === undefined ? undefined : angleId(input.in_reply_to, "in_reply_to");
  if (input.outreach === true) {
    throw new Refusal("outreach: Gmail keeps no opt-out list, so a first contact or follow-up doesn't go out through it.");
  }
  const held = await findByMessageId(messageId);
  if (held) {
    const sent = sentMessage(held);
    if (sent.to !== to || sent.subject !== subject || sent.body !== body.replace(/\r\n/gu, "\n") || sent.from_email !== fromEmail) {
      throw new Refusal("key_reused: another message was sent under this key.");
    }
    return sent;
  }
  await assertSender(fromEmail);
  if (input.unless_inbound_since !== undefined) {
    const since = instant(input.unless_inbound_since, "unless_inbound_since");
    if (await wroteSince(to, since)) throw new Refusal("inbound_since: the recipient has written since then.");
  }
  const parent = inReplyTo ? await findByMessageId(inReplyTo) : undefined;
  const parentHeaders = parent ? headersOf(parent) : undefined;
  const references = inReplyTo ? [parentHeaders?.get("references"), inReplyTo].filter(Boolean).join(" ") : undefined;
  const raw = mime({
    from: `${encodedPhrase(fromName)} <${fromEmail}>`,
    to,
    subject,
    body,
    messageId,
    date: new Date(),
    ...(inReplyTo ? { inReplyTo, references } : {}),
  });
  const threadId = parent ? requiredText(parent.threadId, 64, "parent thread") : undefined;
  performed = true;
  const accepted = record(await gmail("POST", "/messages/send", undefined, {
    raw: Buffer.from(raw, "utf8").toString("base64url"),
    ...(threadId ? { threadId } : {}),
  }));
  const copy = record(await gmail("GET", `/messages/${gmailId(accepted.id, "sent message id")}`, { format: "full" }));
  const sent = sentMessage(copy);
  if (sent.rfc_message_id?.toLowerCase() !== messageId.toLowerCase()) {
    throw new Error("Gmail sent the message under a Message-ID of its own, so it can't be read back by its key; it was sent once and must not be sent again.");
  }
  return sent;
}

// message.read: one sent message by its key or its Gmail id.
async function readMessage(input) {
  const message = input.key !== undefined
    ? await findByMessageId(keyMessageId(requiredText(input.key, 255, "key")))
    : await getMessage(gmailId(input.id, "id"));
  if (!message || !labels(message).includes("SENT")) return { item: null };
  return { item: { ...sentMessage(message), status: "sent" } };
}

// thread.read: a thread's messages, both ways, oldest first.
async function readThread(input) {
  const threadId = gmailId(input.thread_id, "thread_id");
  const thread = record(await gmail("GET", `/threads/${threadId}`, { format: "full" }));
  const messages = recordArray(thread.messages)
    .filter((message) => !labels(message).some((label) => label === "DRAFT" || label === "TRASH"))
    .map((message) => {
      const headers = headersOf(message);
      return {
        direction: labels(message).includes("SENT") ? "out" : "in",
        at: internalDate(message),
        id: gmailId(message.id, "message id"),
        thread_id: threadId,
        rfc_message_id: angleOrNull(headers.get("message-id")),
        from: firstAddress(headers.get("from")),
        to: addressList(headers.get("to")),
        subject: headers.get("subject") ?? null,
        body: textOf(message),
      };
    })
    .sort((left, right) => Date.parse(left.at) - Date.parse(right.at));
  return { thread_id: threadId, messages };
}

/** A scan of the inbox from `since` to now, then history from now's id. */
async function scanFrom(since) {
  const anchored = seconds("floor");
  const profile = record(await gmail("GET", "/profile"));
  return { mode: "scan", history: historyId(profile.historyId), since, anchored, until: seconds("ceil") };
}

/** One page of the inbox between the scan's two times. When the scan is done, history from its id follows at once, so `more` stays true. */
async function scan(cursor, limit) {
  const until = cursor.until;
  const page = record(await gmail("GET", "/messages", {
    q: `in:inbox after:${cursor.since - 1} before:${until + 1}`,
    maxResults: limit,
    ...(cursor.pageToken ? { pageToken: cursor.pageToken } : {}),
  }));
  const ids = recordArray(page.messages).map((item) => gmailId(item.id, "message id"));
  const events = await envelopes(ids, (message) => {
    const at = Number(message.internalDate);
    return at >= cursor.since * 1000 && at < until * 1000;
  });
  const next = optionalText(page.nextPageToken, 40)
    ? { ...cursor, pageToken: pageToken(optionalText(page.nextPageToken, 40)) }
    : { mode: "history", history: cursor.history, since: cursor.anchored };
  return { events, cursor: formatCursor(next), more: true };
}

/** Gmail's history ran out under a cursor: Gmail answers 404 for it. */
class HistoryGone extends Error {}

/** One page of Gmail's history: what was added to the inbox after the cursor's id. */
async function history(cursor, limit) {
  const asked = seconds("floor");
  let page;
  try {
    page = record(await gmail("GET", "/history", { startHistoryId: cursor.history, historyTypes: "messageAdded", labelId: "INBOX", maxResults: limit }));
  } catch (error) {
    if (error instanceof GmailError && error.status === 404) throw new HistoryGone();
    throw error;
  }
  const records = recordArray(page.history);
  const ids = [...new Set(records.flatMap((item) => recordArray(item.messagesAdded).map((added) => gmailId(record(added.message).id, "message id"))))];
  const events = await envelopes(ids, () => true);
  const token = optionalText(page.nextPageToken, 2000);
  // A page that stops part way resumes after its last record, keeping the
  // time everything before the cursor had been read; the last page resumes
  // from the mailbox's id now.
  const next = token && records.length > 0
    ? { mode: "history", history: historyId(records[records.length - 1].id), since: cursor.since }
    : { mode: "history", history: historyId(page.historyId ?? cursor.history), since: asked };
  return { events, cursor: formatCursor(next), more: Boolean(token) && records.length > 0 };
}

/** The slot's events for these messages, oldest first. A message gone since, a draft, spam or trash, or one only sent, is none. */
async function envelopes(ids, within) {
  const events = [];
  // One at a time: Gmail allows each user 250 quota units a second, and a
  // messages.get costs 5.
  for (const id of ids) {
    const message = await getMessage(id);
    if (!message || !within(message)) continue;
    const labelIds = labels(message);
    if (labelIds.some((label) => SKIPPED_LABELS.includes(label))) continue;
    if (labelIds.includes("SENT") && !labelIds.includes("INBOX")) continue;
    events.push(await envelope(message));
  }
  return events.sort((left, right) => Date.parse(left.timestamp) - Date.parse(right.timestamp));
}

/** One message as the mail slot's event: mail received, or a delivery report as a bounce. */
async function envelope(message) {
  const headers = headersOf(message);
  const id = gmailId(message.id, "message id");
  const common = {
    thread_id: gmailId(message.threadId, "thread id"),
    rfc_message_id: angleOrNull(headers.get("message-id")),
    subject: headers.get("subject") ?? null,
  };
  const timestamp = internalDate(message);
  const report = deliveryReport(record(message.payload));
  if (report) {
    const status = await deliveryStatus(id, report);
    const recipient = status.recipient ?? firstAddress(headers.get("x-failed-recipients"));
    return {
      id,
      type: "email.bounced",
      timestamp,
      data: { ...(recipient ? { to: recipient } : {}), ...common, text: null, bounce: { type: status.hard ? "hard" : "soft", status: status.code } },
    };
  }
  return {
    id,
    type: "email.received",
    timestamp,
    data: { from: firstAddress(headers.get("from")), to: addressList(headers.get("to")), ...common, text: textOf(message), auto_submitted: headers.get("auto-submitted") ?? null },
  };
}

/** The delivery-status part of a report (RFC 3464): its recipient, action and status. */
async function deliveryStatus(messageId, part) {
  const body = record(part.body ?? {});
  let data = typeof body.data === "string" ? body.data : undefined;
  if (data === undefined && typeof body.attachmentId === "string") {
    const attachment = record(await gmail("GET", `/messages/${messageId}/attachments/${encodeURIComponent(body.attachmentId)}`));
    data = typeof attachment.data === "string" ? attachment.data : undefined;
  }
  const text = data === undefined ? "" : Buffer.from(data, "base64url").toString("utf8");
  const field = (name) => text.match(new RegExp(`^${name}:\\s*(.+)$`, "imu"))?.[1]?.trim();
  const recipient = field("Final-Recipient")?.replace(/^rfc822;\s*/iu, "").trim().toLowerCase();
  const code = field("Status")?.match(/^\d\.\d{1,3}\.\d{1,3}/u)?.[0] ?? null;
  const action = field("Action")?.toLowerCase();
  return { ...(recipient && ADDRESS.test(recipient) ? { recipient } : {}), hard: action === "failed" && (code === null || code.startsWith("5")), code };
}

// inbox.read: from when the mailbox was connected, then Gmail's history.
async function readInbox(input) {
  const limit = boundedInteger(input.limit, 1, 100, 100, "limit");
  const after = input.after === undefined ? undefined : parseCursor(input.after);
  if (after?.mode === "scan") return await scan(after, limit);
  if (after?.mode === "history") {
    try {
      return await history(after, limit);
    } catch (error) {
      if (!(error instanceof HistoryGone)) throw error;
      return await scan(await scanFrom(after.since), limit);
    }
  }
  const connected = Date.parse(requiredText(input.connected_at, 64, "connected_at"));
  if (Number.isNaN(connected)) throw new Refusal("connected_at is not a time.");
  return await scan(await scanFrom(Math.floor(connected / 1000)), limit);
}

const operations = {
  "message.send": send,
  "message.read": readMessage,
  "thread.read": readThread,
  "inbox.read": readInbox,
};

const input = JSON.parse(process.env.RUNX_INPUTS_JSON ?? readFileSync(process.env.RUNX_INPUTS_PATH, "utf8"));
const operation = operations[input.connector_operation];
if (!operation) {
  process.stderr.write(`google.gmail has no operation ${input.connector_operation}\n`);
  process.exit(2);
}
try {
  process.stdout.write(`${JSON.stringify(await operation(input))}\n`);
} catch (error) {
  if (!performed && error instanceof Refusal) process.stdout.write(`${JSON.stringify({ refused: error.message })}\n`);
  else if (!performed && error instanceof Unauthorized) process.stdout.write(`${JSON.stringify({ unauthorized: error.message })}\n`);
  else {
    process.stderr.write(`${error?.message ?? error}\n`);
    process.exit(1);
  }
}
