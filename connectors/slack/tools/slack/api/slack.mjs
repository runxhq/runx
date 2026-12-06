// Slack, run by the person's own runx with their connection's user token
// (runx plans/connections.md): messages.search, thread.read, thread.reply,
// thread.reply.read, file.read, channel.post and channel.post.read. A post
// carries a client_msg_id derived from runx's key, and is read back as the
// connected member's message with the text it was sent with.
//
// It answers {"refused": why} for input it won't send, and {"unauthorized":
// why} when Slack doesn't take the token, so runx renews it once. Anything
// else it can't do it says on stderr and exits non-zero.

import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";

const API = "https://slack.com/api";
const CHANNEL_TYPES = ["public_channel", "private_channel", "mpim", "im"];
const CHANNEL_ID = /^[CDG][A-Z0-9]{2,}$/;
const USER_ID = /^[UW][A-Z0-9]{2,}$/;
const MESSAGE_AUTHOR_ID = /^[BUW][A-Z0-9]{2,}$/;
const MESSAGE_TS = /^\d{10,}\.\d{6}$/;
const THREAD_LOCATOR = /^slack:\/\/([A-Z][A-Z0-9]{2,})\/([CDG][A-Z0-9]{2,})\/(\d{10,}\.\d{6})$/;
const CHANNEL_LOCATOR = /^slack:\/\/([A-Z][A-Z0-9]{2,})\/([CDG][A-Z0-9]{2,})$/;
const SLACK_WORKSPACE_HOST = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.slack\.com$/i;
const SLACK_ARCHIVE_PATH = /^\/archives\/([CDG][A-Z0-9]{2,})\/p(\d{16,})\/?$/;
const FILE_ID = /^F[A-Z0-9]{2,}$/;
const FILE_LOCATOR = /^slack-file:\/\/([A-Z][A-Z0-9]{2,})\/(F[A-Z0-9]{2,})$/;
const IDEMPOTENCY_UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[1-8][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i;
const NATIVE_RUNX_IDEMPOTENCY_KEY = /^runx:sha256:([0-9a-f]{64})$/;
const SLACK_FILE_ORIGIN = "https://files.slack.com";
const MAX_IMAGE_BYTES = 5 * 1_048_576;

class Refusal extends Error {}
class Unauthorized extends Error {}
/** Set once Slack took a post: from then on, whatever goes wrong may have posted it. */
let performed = false;
const token = process.env.SLACK_ACCESS_TOKEN ?? "";
const isRecord = (value) => Boolean(value) && typeof value === "object" && !Array.isArray(value);

/** The longest Retry-After a call waits out once; Slack's tier 1 methods ask for up to a minute. */
const MAX_RETRY_AFTER_SECONDS = 60;

async function slack(method, name, query, body) {
  const url = new URL(`${API}/${name}`);
  for (const [key, value] of Object.entries(query ?? {})) if (value !== undefined) url.searchParams.set(key, String(value));
  const send = () => fetch(url, {
    method,
    headers: {
      authorization: `Bearer ${token}`,
      accept: "application/json",
      ...(body === undefined ? {} : { "content-type": "application/json; charset=utf-8" }),
    },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });
  let response = await send();
  // A rate-limited call did nothing. Slack holds a distributed app outside its
  // Marketplace to one conversations.replies or .history call a minute, so a
  // reply's readback can land in the minute a thread read used: wait out the
  // Retry-After Slack names, once.
  if (response.status === 429) {
    const seconds = Number(response.headers.get("retry-after"));
    if (!Number.isInteger(seconds) || seconds < 0 || seconds > MAX_RETRY_AFTER_SECONDS) {
      throw new Error(`Slack ${name} is rate limited; retry after ${response.headers.get("retry-after") ?? "a while"} seconds.`);
    }
    await new Promise((resolve) => setTimeout(resolve, seconds * 1_000));
    response = await send();
    if (response.status === 429) throw new Error(`Slack ${name} is still rate limited after its Retry-After.`);
  }
  if (response.status === 401) throw new Unauthorized("Slack didn't take the connection's token");
  if (!response.ok) throw new Error(`Slack ${name} answered ${response.status}`);
  const answer = await response.json();
  if (!isRecord(answer) || answer.ok !== true) {
    const error = isRecord(answer) && typeof answer.error === "string" ? answer.error : "invalid_response";
    if (["invalid_auth", "token_expired", "token_revoked", "not_authed"].includes(error)) throw new Unauthorized(`Slack ${name}: ${error}`);
    throw new Error(`Slack ${name} failed: ${error}.`);
  }
  return answer;
}

/** The workspace and member the connection's token is, asked of Slack once. */
let identity;
async function connected() {
  if (!identity) {
    const answer = await slack("POST", "auth.test", undefined, {});
    const team = typeof answer.team_id === "string" ? answer.team_id : "";
    const user = typeof answer.user_id === "string" ? answer.user_id : "";
    if (!team || !USER_ID.test(user)) throw new Error("Slack auth.test did not return a workspace and user identity.");
    identity = { team, user };
  }
  return identity;
}

function optionalText(value, maxLength, field) {
  if (value === undefined) return undefined;
  if (typeof value !== "string") throw new Refusal(`${field} must be a string.`);
  const text = value.trim();
  if (!text || text.length > maxLength || /[\u0000-\u0008\u000b\u000c\u000e-\u001f]/.test(text)) throw new Refusal(`${field} is invalid.`);
  return text;
}
function requiredText(value, maxLength, field) {
  const text = optionalText(value, maxLength, field);
  if (!text) throw new Refusal(`${field} is required.`);
  return text;
}
function optionalMessageText(value, field) {
  if (value === undefined) return undefined;
  if (typeof value !== "string" || !value.trim() || [...value].length > 40_000 || /[\u0000-\u0008\u000b\u000c\u000e-\u001f]/.test(value)) {
    throw new Refusal(`${field} is invalid.`);
  }
  return value;
}
function requiredMessageText(value, field) {
  const text = optionalMessageText(value, field);
  if (text === undefined) throw new Refusal(`${field} is required.`);
  return text;
}
function boundedInteger(value, minimum, maximum, fallback, field) {
  if (value === undefined) return fallback;
  if (!Number.isSafeInteger(value) || value < minimum || value > maximum) throw new Refusal(`${field} must be an integer from ${minimum} to ${maximum}.`);
  return value;
}
function optionalPatternText(value, pattern, field) {
  const text = optionalText(value, 100, field);
  if (text && !pattern.test(text)) throw new Refusal(`${field} is invalid.`);
  return text;
}
function optionalBoolean(value, fallback, field) {
  if (value === undefined) return fallback;
  if (typeof value !== "boolean") throw new Refusal(`${field} must be a boolean.`);
  return value;
}
function optionalTimestampSeconds(value, field) {
  if (value === undefined) return undefined;
  if (typeof value !== "string" || value.length > 100) throw new Refusal(`${field} must be an ISO-8601 timestamp.`);
  const milliseconds = Date.parse(value);
  if (!/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d{1,3})?(?:Z|[+-]\d{2}:\d{2})$/.test(value) || !Number.isFinite(milliseconds)) {
    throw new Refusal(`${field} must be an ISO-8601 timestamp with an explicit UTC offset.`);
  }
  return Math.floor(milliseconds / 1_000);
}
function optionalKeywords(value) {
  const text = optionalText(value, 500, "keywords");
  if (text && /[\r\n\u0000-\u001f]/.test(text)) throw new Refusal("keywords must be a single keyword-mode search phrase.");
  const keywords = text?.replace(/\s+/g, " ");
  if (keywords && (/<[@#][A-Z0-9]+>/.test(keywords) || /(?:^|\s)(?:after|before|creator|during|from|has|hasmy|in|is|on|threads|type|types|with):/i.test(keywords))) {
    throw new Refusal("keywords must not contain provider search modifiers.");
  }
  return keywords;
}
function optionalChannelTypes(value) {
  if (value === undefined) return CHANNEL_TYPES;
  if (!Array.isArray(value) || value.length === 0) throw new Refusal("channel_types must be a non-empty array.");
  const normalized = value.map((entry) => requiredText(entry, 30, "channel_types"));
  if (normalized.some((entry) => !CHANNEL_TYPES.includes(entry))) throw new Refusal("channel_types contains an unsupported Slack conversation type.");
  return [...new Set(normalized)];
}

const optionalResponseText = (value, maxLength) => (typeof value === "string" && value.trim() && value.trim().length <= maxLength ? value.trim() : undefined);
const responsePatternText = (value, pattern) => {
  const text = optionalResponseText(value, 300);
  return text && pattern.test(text) ? text : undefined;
};
function requiredResponsePatternText(value, pattern, field) {
  const text = responsePatternText(value, pattern);
  if (!text) throw new Error(`Slack returned an invalid ${field}.`);
  return text;
}
function requiredResponseText(value, maxLength, field) {
  const text = optionalResponseText(value, maxLength);
  if (!text) throw new Error(`Slack returned an invalid ${field}.`);
  return text;
}
function requiredResponseInteger(value, minimum, maximum, field) {
  if (!Number.isSafeInteger(value) || value < minimum || value > maximum) throw new Error(`Slack returned an invalid ${field}.`);
  return value;
}
const optionalPositiveInteger = (value) => (Number.isSafeInteger(value) && value > 0 ? value : undefined);
const optionalNonNegativeInteger = (value) => (Number.isSafeInteger(value) && value >= 0 ? value : undefined);
function optionalResponseUrl(value) {
  const text = optionalResponseText(value, 2_000);
  if (!text) return undefined;
  try {
    const url = new URL(text);
    return url.protocol === "https:" ? url.toString() : undefined;
  } catch {
    return undefined;
  }
}
const boundedPreview = (value) => (typeof value === "string" ? value.replace(/\s+/g, " ").trim().slice(0, 2_000) : "");
function slackTimestampToIso(timestamp) {
  const milliseconds = Number(timestamp) * 1_000;
  if (!Number.isFinite(milliseconds)) throw new Error("Slack message timestamp is invalid.");
  return new Date(milliseconds).toISOString();
}
const digest = (text) => `sha256:${createHash("sha256").update(text).digest("hex")}`;
const slackDisplayedText = (value) => value
  .replace(/<@([UW][A-Z0-9]+)\|[^>]+>/gu, "<@$1>")
  .replace(/<(slack:\/\/[^<>\s|]+)(?:\|[^>]*)?>/gu, "$1")
  .replace(/\s+/gu, " ").trim();

function slackClientMessageId(idempotencyKey) {
  if (IDEMPOTENCY_UUID.test(idempotencyKey)) return idempotencyKey;
  const native = NATIVE_RUNX_IDEMPOTENCY_KEY.exec(idempotencyKey);
  if (!native) throw new Refusal("idempotency_key is invalid.");
  const hex = native[1];
  const variant = ((Number.parseInt(hex[16] ?? "0", 16) & 3) | 8).toString(16);
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-8${hex.slice(13, 16)}-${variant}${hex.slice(17, 20)}-${hex.slice(20, 32)}`;
}

function nextCursor(response) {
  const metadata = isRecord(response.response_metadata) ? response.response_metadata : {};
  if (metadata.next_cursor !== undefined && (typeof metadata.next_cursor !== "string" || metadata.next_cursor.length > 500)) throw new Error("Slack returned an invalid page cursor.");
  const cursor = optionalResponseText(metadata.next_cursor, 500) ?? "";
  if (response.has_more === true && !cursor) throw new Error("Slack reported more messages without a continuation cursor.");
  return cursor;
}

function threadTarget(team, value, allowPermalink = false) {
  const target = requiredText(value, 500, "thread_locator");
  const match = THREAD_LOCATOR.exec(target);
  if (match) {
    if (match[1] !== team) throw new Refusal("thread_locator does not belong to the connected Slack workspace.");
    return { team, channel: match[2], timestamp: match[3], threadLocator: target };
  }
  if (!allowPermalink) throw new Refusal("thread_locator is invalid.");
  let url;
  try { url = new URL(target); } catch { throw new Refusal("thread_locator is invalid."); }
  const path = SLACK_ARCHIVE_PATH.exec(url.pathname);
  if (url.protocol !== "https:" || !SLACK_WORKSPACE_HOST.test(url.hostname) || url.port || url.username || url.password || url.hash || !path) {
    throw new Refusal("thread_locator is invalid.");
  }
  const [, channel, digits] = path;
  const fields = [...url.searchParams.keys()];
  if (fields.some((field) => !["thread_ts", "cid"].includes(field)) || url.searchParams.getAll("thread_ts").length > 1 || url.searchParams.getAll("cid").length > 1) {
    throw new Refusal("thread_locator is invalid.");
  }
  const cid = url.searchParams.get("cid");
  if (cid !== null && cid !== channel) throw new Refusal("thread_locator is invalid.");
  const timestamp = url.searchParams.get("thread_ts") ?? `${digits.slice(0, -6)}.${digits.slice(-6)}`;
  if (!MESSAGE_TS.test(timestamp)) throw new Refusal("thread_locator is invalid.");
  return { team, channel, timestamp, threadLocator: `slack://${team}/${channel}/${timestamp}` };
}

function messageTarget(team, value) {
  const messageLocator = requiredText(value, 500, "message_locator");
  const match = THREAD_LOCATOR.exec(messageLocator);
  if (!match) throw new Refusal("message_locator is invalid.");
  if (match[1] !== team) throw new Refusal("message_locator does not belong to the connected Slack workspace.");
  return { team, channel: match[2], timestamp: match[3], messageLocator };
}

function channelTarget(team, value) {
  const channelLocator = requiredText(value, 500, "channel_locator");
  const match = CHANNEL_LOCATOR.exec(channelLocator);
  if (!match) throw new Refusal("channel_locator is invalid.");
  if (match[1] !== team) throw new Refusal("channel_locator does not belong to the connected Slack workspace.");
  return { team, channel: match[2], channelLocator };
}

function normalizeFile(value, team, field) {
  const fileId = requiredResponsePatternText(value.id, FILE_ID, `${field}.id`);
  const width = optionalPositiveInteger(value.original_w);
  const height = optionalPositiveInteger(value.original_h);
  return {
    file_locator: `slack-file://${team}/${fileId}`,
    name: requiredResponseText(value.name, 500, `${field}.name`),
    mimetype: requiredResponsePatternText(value.mimetype, /^[a-z0-9][a-z0-9!#$&^_.+-]*\/[a-z0-9][a-z0-9!#$&^_.+-]*$/i, `${field}.mimetype`).toLowerCase(),
    size_bytes: requiredResponseInteger(value.size, 0, MAX_IMAGE_BYTES * 20, `${field}.size`),
    ...(width ? { image_width: width } : {}),
    ...(height ? { image_height: height } : {}),
  };
}
function normalizeFiles(value, team, field) {
  if (value === undefined) return [];
  if (!Array.isArray(value)) throw new Error(`Slack ${field} must be an array.`);
  return value.slice(0, 10).map((file, index) => {
    if (!isRecord(file)) throw new Error(`Slack ${field}[${index}] is invalid.`);
    return normalizeFile(file, team, `${field}[${index}]`);
  });
}

function threadTimestamp(permalink) {
  if (!permalink) return undefined;
  try {
    const ts = new URL(permalink).searchParams.get("thread_ts") ?? undefined;
    return ts && MESSAGE_TS.test(ts) ? ts : undefined;
  } catch {
    return undefined;
  }
}

const TEAM_ID = /^[A-Z][A-Z0-9]{2,}$/;
const BOT_ID = /^B[A-Z0-9]{2,}$/;
/** search.messages serves pages 1 to 100 of up to 100 matches each. */
const SEARCH_PAGE_SIZE = 100;
const SEARCH_LAST_PAGE = 100;
/** A cursor is the page and the index in it where the next search page starts. */
const SEARCH_CURSOR = /^([1-9][0-9]?|100)\.([1-9]?[0-9])$/;
/** search.messages is a tier 2 method, 20 calls a minute: one search spends at most five. */
const SEARCH_CALLS = 5;

/** The UTC date `days` away from an instant, as Slack's after: and before: modifiers take a day. */
const searchDay = (seconds, days) => new Date((seconds + days * 86_400) * 1_000).toISOString().slice(0, 10);

/** One search.messages match: its kind of conversation, its time, and the message as runx gives it. */
function searchMatch(value, user, fallbackTeam) {
  if (!isRecord(value) || !isRecord(value.channel)) throw new Error("Slack message search returned an invalid message.");
  const team = responsePatternText(value.team, TEAM_ID) ?? fallbackTeam;
  const channel = requiredResponsePatternText(value.channel.id, CHANNEL_ID, "channel.id");
  const messageTs = requiredResponsePatternText(value.ts, MESSAGE_TS, "ts");
  const member = responsePatternText(value.user, USER_ID);
  const bot = responsePatternText(value.bot_id, BOT_ID);
  const authorName = optionalResponseText(value.username, 300);
  const permalink = optionalResponseUrl(value.permalink);
  const threadTs = threadTimestamp(permalink) ?? messageTs;
  // A direct message's channel name is the other member's id, never a name.
  const direct = value.channel.is_im === true || channel.startsWith("D");
  const channelName = direct ? undefined : optionalResponseText(value.channel.name, 300);
  const kind = direct ? "im" : value.channel.is_mpim === true ? "mpim" : value.channel.is_private === true ? "private_channel" : "public_channel";
  // A message with no member behind it is an app's or an integration's.
  const external = member ?? bot;
  return {
    kind,
    seconds: Number(messageTs),
    message: {
      provider: "slack",
      external_tenant_ref: team,
      connected_subject_ref: user,
      message_locator: `slack://${team}/${channel}/${messageTs}`,
      thread_locator: `slack://${team}/${channel}/${threadTs}`,
      author: {
        ...(external ? { external_id: external } : {}),
        provider_actor_type: member ? "user_account" : "app_or_bot",
        ...(authorName ? { display_name: authorName } : {}),
      },
      conversation: {
        external_id: channel,
        ...(channelName ? { display_name: channelName } : {}),
        type: kind === "im" ? "direct" : kind === "mpim" ? "multi_direct" : "channel",
      },
      occurred_at: slackTimestampToIso(messageTs),
      preview: boundedPreview(value.text),
      ...(permalink ? { permalink } : {}),
      context: [],
    },
  };
}

// Search runs on search.messages, the method Slack gives a distributed app
// outside its Marketplace. Its query takes days, not instants, and no
// conversation type or bot switch, so the query asks two days wider each side
// (a day's edge is the member's own time zone) and the matches are held to the
// exact bounds, types and bot policy here.
//
// Matches come newest first, a hundred to a Slack page. A search reads on from
// its cursor, the page and index it stopped at, until it has `limit` messages,
// passes `after` (no later match is newer), runs out of pages, or has made
// SEARCH_CALLS calls; so an empty page with no cursor means nothing was found,
// and one with a cursor that nothing was found in the messages read so far.
async function searchMessages(input) {
  const { team, user } = await connected();
  const author = optionalPatternText(input.author_external_id, USER_ID, "author_external_id");
  const channel = optionalPatternText(input.channel_id, CHANNEL_ID, "channel_id");
  const mentioned = optionalPatternText(input.mentions_external_id, USER_ID, "mentions_external_id");
  const mentionsMe = optionalBoolean(input.mentions_connected_subject, false, "mentions_connected_subject");
  const keywords = optionalKeywords(input.keywords);
  const expression = optionalText(input.expression, 1000, "expression");
  if (expression && /[\r\n\u0000-\u001f]/.test(expression)) throw new Refusal("expression must be one Slack search expression.");
  if (expression && (author || channel || mentioned || mentionsMe || keywords)) throw new Refusal("expression cannot be combined with structured search selectors.");
  if (!author && !channel && !mentioned && !mentionsMe && !keywords && !expression) {
    throw new Refusal("messages.search requires a channel, author, mention, keywords, or expression selector.");
  }
  const after = optionalTimestampSeconds(input.after, "after");
  const before = optionalTimestampSeconds(input.before, "before");
  if (after !== undefined && before !== undefined && after >= before) throw new Refusal("messages.search after must be earlier than before.");
  const types = optionalChannelTypes(input.channel_types);
  const bots = optionalBoolean(input.include_bots, true, "include_bots");
  const limit = boundedInteger(input.limit, 1, 20, 20, "limit");
  const cursor = optionalText(input.cursor, 500, "cursor");
  const position = cursor === undefined ? ["", "1", "0"] : SEARCH_CURSOR.exec(cursor);
  if (!position) throw new Refusal("cursor is invalid.");
  let page = Number(position[1]);
  let index = Number(position[2]);
  const query = [
    ...(expression ? [expression] : [
      channel ? `in:<#${channel}>` : undefined,
      author ? `from:<@${author}>` : undefined,
      mentioned ? `<@${mentioned}>` : undefined,
      mentionsMe ? `<@${user}>` : undefined,
      keywords,
    ]),
    after !== undefined ? `after:${searchDay(after, -2)}` : undefined,
    before !== undefined ? `before:${searchDay(before, 2)}` : undefined,
  ].filter(Boolean).join(" ");
  const messages = [];
  let next = "";
  for (let calls = 1; ; calls += 1) {
    const response = await slack("GET", "search.messages", { query, count: SEARCH_PAGE_SIZE, page, sort: "timestamp", sort_dir: "desc", highlight: false });
    const found = response.messages;
    if (!isRecord(found) || (found.matches !== undefined && !Array.isArray(found.matches)) || !isRecord(found.paging)) {
      throw new Error("Slack returned malformed search results.");
    }
    const matches = (found.matches ?? []).map((match) => searchMatch(match, user, team));
    if (matches.length > SEARCH_PAGE_SIZE) throw new Error("Slack exceeded the requested search page size.");
    if (requiredResponseInteger(found.paging.page, 1, SEARCH_LAST_PAGE, "paging.page") !== page) throw new Error("Slack returned a different search page.");
    const lastPage = Math.min(requiredResponseInteger(found.paging.pages, 0, Number.MAX_SAFE_INTEGER, "paging.pages"), SEARCH_LAST_PAGE);
    let ended = false;
    for (; index < matches.length && messages.length < limit; index += 1) {
      const match = matches[index];
      if (after !== undefined && match.seconds < after) {
        ended = true;
        break;
      }
      if (types.includes(match.kind)
        && (bots || match.message.author.provider_actor_type === "user_account")
        && (before === undefined || match.seconds < before)) {
        messages.push(match.message);
      }
    }
    if (ended) {
      next = "";
      break;
    }
    if (index < matches.length) {
      next = `${page}.${index}`;
      break;
    }
    if (page >= lastPage || matches.length < SEARCH_PAGE_SIZE) {
      next = "";
      break;
    }
    page += 1;
    index = 0;
    next = `${page}.0`;
    if (messages.length === limit || calls === SEARCH_CALLS) break;
  }
  if (messages.some((message) => (channel && message.conversation.external_id !== channel) || (author && message.author.external_id !== author))) {
    throw new Error("Slack returned a message outside the selected channel or author.");
  }
  return { provider: "slack", external_tenant_ref: team, connected_subject_ref: user, messages, next_cursor: next };
}

async function readThread(input) {
  const { team, user } = await connected();
  const { channel, timestamp, threadLocator } = threadTarget(team, input.thread_locator, true);
  const limit = boundedInteger(input.limit, 1, 1000, 15, "limit");
  const cursor = optionalText(input.cursor, 500, "cursor");
  const response = await slack("GET", "conversations.replies", { channel, ts: timestamp, limit, ...(cursor ? { cursor } : {}) });
  if (!Array.isArray(response.messages)) throw new Error("Slack returned malformed thread messages.");
  if (response.messages.length > limit) throw new Error("Slack conversations.replies exceeded the requested bound.");
  const messages = response.messages.map((value, index) => {
    if (!isRecord(value)) throw new Error(`Slack conversations.replies message ${index} is invalid.`);
    const ts = requiredResponsePatternText(value.ts, MESSAGE_TS, `messages[${index}].ts`);
    const author = responsePatternText(value.user, MESSAGE_AUTHOR_ID);
    const bot = responsePatternText(value.bot_id, MESSAGE_AUTHOR_ID);
    if (!(author ?? bot)) throw new Error(`Slack conversations.replies message ${index} has no supported author.`);
    const name = optionalResponseText(value.username, 300);
    return {
      message_locator: `slack://${team}/${channel}/${ts}`,
      author: {
        external_id: author ?? bot,
        ...(name ? { display_name: name } : {}),
        provider_actor_type: bot || value.app_id || value.subtype === "bot_message" ? "app_or_bot" : author && value.subtype === undefined ? "user_account" : "unknown",
      },
      occurred_at: slackTimestampToIso(ts),
      preview: boundedPreview(value.text),
      attachments: normalizeFiles(value.files, team, `messages[${index}].files`),
    };
  });
  const next = nextCursor(response);
  if (cursor && next === cursor) throw new Error("Slack repeated the requested thread cursor.");
  return { provider: "slack", external_tenant_ref: team, connected_subject_ref: user, thread_locator: threadLocator, messages, next_cursor: next };
}

/** The connected member's message at `timestamp`, as Slack holds it, with the text it was sent with when that's given. */
async function readMessage(method, query, team, user, channel, timestamp, messageLocator, threadLocator, expectedText) {
  const response = await slack("GET", method, query);
  const raw = Array.isArray(response.messages) ? response.messages : [];
  if (raw.length !== 1 || !isRecord(raw[0])) throw new Error(`Slack ${method} did not return the requested message.`);
  const message = raw[0];
  if (requiredResponsePatternText(message.ts, MESSAGE_TS, "messages[0].ts") !== timestamp) throw new Error(`Slack ${method} returned a different message.`);
  if (message.user !== user) throw new Error(`Slack ${method} returned a message not authored by the connected account.`);
  const text = optionalMessageText(message.text, "message.text");
  if (text === undefined) throw new Error(`Slack ${method} returned a message without text.`);
  if (expectedText !== undefined && slackDisplayedText(text) !== slackDisplayedText(expectedText)) throw new Error(`Slack ${method} returned different message content.`);
  return {
    provider: "slack",
    external_tenant_ref: team,
    connected_subject_ref: user,
    conversation_locator: `slack://${team}/${channel}`,
    ...(threadLocator ? { thread_locator: threadLocator } : {}),
    message_locator: messageLocator,
    occurred_at: slackTimestampToIso(timestamp),
    content_digest: digest(expectedText ?? text),
  };
}

async function readThreadReply(input) {
  const { team, user } = await connected();
  const thread = threadTarget(team, input.thread_locator);
  const message = messageTarget(team, input.message_locator);
  if (message.channel !== thread.channel) throw new Refusal("message_locator does not belong to the requested Slack thread channel.");
  return await readMessage("conversations.replies", { channel: thread.channel, ts: thread.timestamp, oldest: message.timestamp, latest: message.timestamp, inclusive: true, limit: 1 },
    team, user, thread.channel, message.timestamp, message.messageLocator, thread.threadLocator, optionalMessageText(input.expected_text, "expected_text"));
}

async function readChannelPost(input) {
  const { team, user } = await connected();
  const { channel, timestamp, messageLocator } = messageTarget(team, input.message_locator);
  return await readMessage("conversations.history", { channel, oldest: timestamp, latest: timestamp, inclusive: true, limit: 1 },
    team, user, channel, timestamp, messageLocator, undefined, optionalMessageText(input.expected_text, "expected_text"));
}

/** A post Slack took, as delivery evidence; read back as the member's message with the text it was sent with. */
async function post(input, threaded) {
  const { team, user } = await connected();
  const text = requiredMessageText(input.text, "text");
  const idempotencyKey = requiredText(input.idempotency_key, 100, "idempotency_key");
  const target = threaded ? threadTarget(team, input.thread_locator) : channelTarget(team, input.channel_locator);
  const conversationLocator = `slack://${team}/${target.channel}`;
  if (input.phase === "readback") {
    const acknowledged = messageTarget(team, input.acknowledgement?.message_locator);
    const read = threaded
      ? await readMessage("conversations.replies", { channel: target.channel, ts: target.timestamp, oldest: acknowledged.timestamp, latest: acknowledged.timestamp, inclusive: true, limit: 1 },
        team, user, target.channel, acknowledged.timestamp, acknowledged.messageLocator, target.threadLocator, text)
      : await readMessage("conversations.history", { channel: target.channel, oldest: acknowledged.timestamp, latest: acknowledged.timestamp, inclusive: true, limit: 1 },
        team, user, target.channel, acknowledged.timestamp, acknowledged.messageLocator, undefined, text);
    return { ...read, idempotency_key: idempotencyKey };
  }
  const clientMessageId = slackClientMessageId(idempotencyKey);
  performed = true;
  const response = await slack("POST", "chat.postMessage", undefined, {
    channel: target.channel,
    ...(threaded ? { thread_ts: target.timestamp, reply_broadcast: false } : {}),
    text,
    client_msg_id: clientMessageId,
    unfurl_links: false,
    unfurl_media: false,
  });
  const channel = requiredResponsePatternText(response.channel, CHANNEL_ID, "channel");
  const ts = requiredResponsePatternText(response.ts, MESSAGE_TS, "ts");
  if (channel !== target.channel) throw new Error("Slack chat.postMessage returned a different channel.");
  const returned = isRecord(response.message) ? optionalResponseText(response.message.text, 40_000) : undefined;
  if (returned !== undefined && slackDisplayedText(returned) !== slackDisplayedText(text)) {
    throw new Error("Slack accepted a post but returned different message content; reconcile the exact message before retrying.");
  }
  return {
    provider: "slack",
    external_tenant_ref: team,
    connected_subject_ref: user,
    conversation_locator: threaded ? conversationLocator : target.channelLocator,
    ...(threaded ? { thread_locator: target.threadLocator } : {}),
    message_locator: `slack://${team}/${channel}/${ts}`,
    occurred_at: slackTimestampToIso(ts),
    content_digest: digest(text),
    idempotency_key: idempotencyKey,
  };
}

async function readFile(input) {
  const { team, user } = await connected();
  const fileLocator = requiredText(input.file_locator, 500, "file_locator");
  const match = FILE_LOCATOR.exec(fileLocator);
  if (!match) throw new Refusal("file_locator is invalid.");
  if (match[1] !== team) throw new Refusal("file_locator does not belong to the connected Slack workspace.");
  const info = await slack("GET", "files.info", { file: match[2] });
  if (!isRecord(info.file)) throw new Error("Slack files.info did not return the requested file.");
  const attachment = normalizeFile(info.file, team, "file");
  if (attachment.file_locator !== fileLocator) throw new Error("Slack files.info returned a different file.");
  if (!attachment.mimetype.startsWith("image/")) throw new Refusal("Slack file.read supports image attachments only.");
  if (attachment.size_bytes > MAX_IMAGE_BYTES) throw new Refusal(`Slack image exceeds the ${MAX_IMAGE_BYTES}-byte read limit.`);
  const download = new URL(requiredResponseText(info.file.url_private_download, 4_000, "file.url_private_download"));
  if (download.origin !== SLACK_FILE_ORIGIN || !download.pathname.startsWith("/files-pri/") || download.username || download.password || download.hash) {
    throw new Error("Slack file download URL is outside the governed file origin.");
  }
  const response = await fetch(download, { headers: { authorization: `Bearer ${token}` } });
  if (response.status === 401) throw new Unauthorized("Slack didn't take the connection's token");
  const type = response.headers.get("content-type") ?? "";
  if (!response.ok || !type.startsWith("image/") || type !== attachment.mimetype) throw new Error("Slack image download returned an invalid content type.");
  const bytes = Buffer.from(await response.arrayBuffer());
  if (bytes.byteLength > MAX_IMAGE_BYTES) throw new Error(`Slack image exceeds the ${MAX_IMAGE_BYTES}-byte read limit.`);
  return {
    provider: "slack",
    external_tenant_ref: team,
    connected_subject_ref: user,
    ...attachment,
    size_bytes: bytes.byteLength,
    content_digest: `sha256:${createHash("sha256").update(bytes).digest("hex")}`,
    data_base64: bytes.toString("base64"),
  };
}

const operations = {
  "messages.search": searchMessages,
  "thread.read": readThread,
  "thread.reply": (input) => post(input, true),
  "thread.reply.read": readThreadReply,
  "file.read": readFile,
  "channel.post": (input) => post(input, false),
  "channel.post.read": readChannelPost,
};

const input = JSON.parse(process.env.RUNX_INPUTS_JSON ?? readFileSync(process.env.RUNX_INPUTS_PATH, "utf8"));
const operation = operations[input.connector_operation];
if (!operation) {
  process.stderr.write(`slack.api has no operation ${input.connector_operation}\n`);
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
