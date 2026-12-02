// Google Calendar, run by the person's own runx with their connection's
// token (runx plans/connections.md): events.list and freebusy.query.
//
// It answers {"refused": why} for input it won't send, and {"unauthorized":
// why} when Google doesn't take the token, so runx renews it once. Anything
// else it can't do it says on stderr and exits non-zero.

import { readFileSync } from "node:fs";

const CALENDAR = "https://www.googleapis.com/calendar/v3";
const OFFSET_INSTANT = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d{1,3})?(?:Z|[+-]\d{2}:\d{2})$/;
const CALENDAR_ID = /^(?:primary|[A-Za-z0-9][A-Za-z0-9._@+%-]{0,254})$/;

class Refusal extends Error {}
class Unauthorized extends Error {}

async function google(method, path, query, body) {
  const url = new URL(`${CALENDAR}${path}`);
  for (const [name, value] of Object.entries(query ?? {})) {
    if (value !== undefined) url.searchParams.set(name, String(value));
  }
  const response = await fetch(url, {
    method,
    headers: {
      authorization: `Bearer ${process.env.GOOGLE_ACCESS_TOKEN ?? ""}`,
      accept: "application/json",
      ...(body === undefined ? {} : { "content-type": "application/json" }),
    },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });
  if (response.status === 401) throw new Unauthorized("Google didn't take the connection's token");
  if (!response.ok) throw new Error(`Google Calendar answered ${response.status}: ${(await response.text()).slice(0, 300)}`);
  return await response.json();
}

const record = (value) => {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("Calendar returned an invalid object.");
  return value;
};
const recordArray = (value) => {
  if (value === undefined) return [];
  if (!Array.isArray(value) || value.some((item) => !item || typeof item !== "object")) throw new Error("Calendar returned an invalid list.");
  return value;
};
function requiredText(value, maximum, label) {
  if (typeof value !== "string" || !value.trim() || value.trim().length > maximum) {
    throw new Refusal(`${label} must be a non-empty string of at most ${maximum} characters.`);
  }
  return value.trim();
}
const optionalText = (value, maximum) => (typeof value === "string" && value.trim() ? value.trim().slice(0, maximum) : undefined);
function boundedInteger(value, minimum, maximum, fallback, label) {
  const resolved = value === undefined ? fallback : value;
  if (!Number.isSafeInteger(resolved) || resolved < minimum || resolved > maximum) {
    throw new Refusal(`${label} must be an integer between ${minimum} and ${maximum}.`);
  }
  return resolved;
}

function calendarIdFrom(value) {
  const id = requiredText(value, 255, "calendar_id");
  if (!CALENDAR_ID.test(id)) throw new Refusal("calendar_id must be a selected Google calendar identifier.");
  return id;
}

function requiredInstant(value, label) {
  const text = requiredText(value, 40, label);
  if (!OFFSET_INSTANT.test(text) || Number.isNaN(Date.parse(text))) throw new Refusal(`${label} must include an explicit UTC offset.`);
  return text;
}

function windowFrom(input) {
  const timeMin = requiredInstant(input.time_min, "time_min");
  const timeMax = requiredInstant(input.time_max, "time_max");
  if (Date.parse(timeMax) - Date.parse(timeMin) <= 0) throw new Refusal("Calendar window end must follow its start.");
  return { timeMin, timeMax };
}

function eventDateTime(value) {
  if (value.date !== undefined) return { date: requiredText(value.date, 10, "original event date") };
  const dateTime = requiredInstant(value.dateTime, "original event start");
  const timeZone = optionalText(value.timeZone, 100);
  return { date_time: dateTime, ...(timeZone ? { time_zone: timeZone } : {}) };
}

/** An event as the connector answers it: a private event's summary left out, and the person's own answer among the attendees. */
function normalizeEvent(event) {
  const identity = {
    event_id: requiredText(event.id, 1024, "event id"),
    revision: optionalText(event.etag, 1024) ?? optionalText(event.updated, 100) ?? "unknown",
    status: optionalText(event.status, 40) ?? "confirmed",
    ...(optionalText(event.recurringEventId, 1024) ? { recurring_event_id: event.recurringEventId } : {}),
    ...(event.originalStartTime ? { original_start: eventDateTime(record(event.originalStartTime)) } : {}),
  };
  if (event.status === "cancelled" && (!event.start || !event.end)) return identity;
  const start = record(event.start);
  const end = record(event.end);
  const allDay = typeof start.date === "string";
  return {
    ...identity,
    visibility: optionalText(event.visibility, 40) ?? "default",
    transparency: optionalText(event.transparency, 40) ?? "opaque",
    ...(event.visibility === "private" ? {} : { summary: optionalText(event.summary, 500) ?? "" }),
    all_day: allDay,
    start: requiredText(allDay ? start.date : start.dateTime, 100, "event start"),
    end: requiredText(allDay ? end.date : end.dateTime, 100, "event end"),
    ...(optionalText(start.timeZone, 100) ? { time_zone: start.timeZone } : {}),
    self_response: recordArray(event.attendees).find((attendee) => attendee.self === true)?.responseStatus ?? "unknown",
  };
}

async function listEvents(input) {
  const calendarId = calendarIdFrom(input.calendar_id);
  const { timeMin, timeMax } = windowFrom(input);
  const pageSize = boundedInteger(input.page_size, 1, 2500, 100, "page_size");
  const pageToken = optionalText(input.page_token, 2000);
  const response = record(await google("GET", `/calendars/${encodeURIComponent(calendarId)}/events`, {
    timeMin,
    timeMax,
    maxResults: pageSize,
    singleEvents: true,
    showDeleted: true,
    orderBy: "startTime",
    pageToken,
    fields: "items(id,etag,updated,status,summary,visibility,transparency,start,end,recurringEventId,originalStartTime,organizer(self),attendees(self,responseStatus)),nextPageToken,timeZone",
  }));
  const nextPageToken = optionalText(response.nextPageToken, 2000);
  if (nextPageToken && nextPageToken === pageToken) throw new Error("Calendar repeated the requested page token.");
  return {
    calendar_id: calendarId,
    time_min: timeMin,
    time_max: timeMax,
    events: recordArray(response.items).map(normalizeEvent),
    page_token: pageToken ?? "",
    complete: !nextPageToken,
    next_page_token: nextPageToken ?? "",
    fetched_at: new Date().toISOString(),
  };
}

async function queryFreebusy(input) {
  const { timeMin, timeMax } = windowFrom(input);
  const calendarId = calendarIdFrom(input.calendar_id);
  const response = record(await google("POST", "/freeBusy", undefined, { timeMin, timeMax, items: [{ id: calendarId }] }));
  const calendars = record(response.calendars);
  if (!Object.hasOwn(calendars, calendarId)) throw new Error("Calendar omitted the selected freebusy result.");
  const result = record(calendars[calendarId]);
  if ((result.errors === undefined && result.busy === undefined)) throw new Error("Calendar returned malformed freebusy evidence.");
  const errors = recordArray(result.errors).map((error) => ({ reason: optionalText(error.reason, 200) ?? "unknown" }));
  return {
    calendar_id: calendarId,
    time_min: timeMin,
    time_max: timeMax,
    complete: errors.length === 0,
    errors,
    busy: recordArray(result.busy).map((interval) => ({
      start: requiredInstant(interval.start, "busy start"),
      end: requiredInstant(interval.end, "busy end"),
    })),
    fetched_at: new Date().toISOString(),
  };
}

const operations = { "events.list": listEvents, "freebusy.query": queryFreebusy };

const input = JSON.parse(process.env.RUNX_INPUTS_JSON ?? readFileSync(process.env.RUNX_INPUTS_PATH, "utf8"));
const operation = operations[input.connector_operation];
if (!operation) {
  process.stderr.write(`google.calendar has no operation ${input.connector_operation}\n`);
  process.exit(2);
}
try {
  process.stdout.write(`${JSON.stringify(await operation(input))}\n`);
} catch (error) {
  if (error instanceof Refusal) process.stdout.write(`${JSON.stringify({ refused: error.message })}\n`);
  else if (error instanceof Unauthorized) process.stdout.write(`${JSON.stringify({ unauthorized: error.message })}\n`);
  else {
    process.stderr.write(`${error?.message ?? error}\n`);
    process.exit(1);
  }
}
