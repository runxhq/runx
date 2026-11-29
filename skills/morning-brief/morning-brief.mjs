// The morning brief: what arrived and changed since the last brief, and the
// rest of the day, chosen and written for the person. Mail comes
// through message, GitHub through github's activity and the calendar through
// google-calendar; attention-review chooses what needs the person and
// ghostwrite writes it. It sends nothing.
//
// Its places, the mail cursor and each repository's position, are one record
// in its own store, per reader. They move once, together, only after a brief
// is written, so a brief that fails or is held reads the same again next
// time. A first brief, with no places, covers the day before it.

const PLACES = "places";
const DAY_MS = 24 * 60 * 60 * 1000;
// attention-review reviews at most twenty observations at once (its
// evidence's maxItems), so a busier day is reviewed twenty at a time.
const REVIEW_BATCH = 20;
// ghostwrite takes at most a hundred facts (its facts' maxItems).
const MAX_FACTS = 100;
const SUMMARY_CHARS = 1000;
const EXCERPT_CHARS = 400;
const PRIORITY = { high: 0, medium: 1, low: 2 };

/** A call counter: every call and read counts against the step's calls. */
function budget(ctx) {
  let calls = 0;
  return {
    room: (needed) => calls + needed <= ctx.max_calls,
    skill: async (ref, inputs) => {
      calls += 1;
      return ctx.skill(ref, inputs);
    },
    operation: async (name, inputs, options) => {
      calls += 1;
      return ctx.operation(name, inputs, options);
    },
    tool: async (name, inputs) => {
      calls += 1;
      return ctx.tool(name, inputs);
    },
    read: async (value) => {
      calls += 1;
      return ctx.read(value);
    },
  };
}

const clip = (text, chars) => {
  const value = String(text ?? "")
    .replace(/\s+/g, " ")
    .trim();
  return value.length > chars ? `${value.slice(0, chars - 1)}…` : value;
};

const failure = (error) => ({
  code: typeof error?.code === "string" ? error.code : "failed",
  message: clip(error?.message ?? String(error), 300),
});

/**
 * read: the places as held, then each source the brief is given, from
 * there. A source that fails is in the coverage with its error, and the
 * others are still read.
 */
export async function read(ctx, input) {
  const call = budget(ctx);
  // A loop's brief is for the time it woke, and its day ahead is the rest of
  // the loop's day, in the loop's own zone; outside a loop, the time given or
  // now, and the next twenty-four hours.
  const wake = (ctx.context?.current ?? []).find(
    (entry) => entry.type === "runx.loop.wake",
  )?.data;
  const as_of = new Date(
    input.as_of ?? wake?.now ?? (await ctx.now()),
  ).toISOString();
  const dayEnd = wake?.day?.end ? Date.parse(wake.day.end) : Number.NaN;
  const until = new Date(
    dayEnd > Date.parse(as_of) ? dayEnd : Date.parse(as_of) + DAY_MS,
  ).toISOString();
  // Whose places these are: the reader given, else the loop that woke it,
  // so two briefs, from one template or not, never share their places.
  const reader = input.reader ?? wake?.loop;
  if (typeof reader !== "string" || reader === "") {
    throw new Error("reader names whose places these are, and no loop woke this brief to name its own");
  }
  const key = `brief:${reader}`;
  const inspected = await call.operation("store/key.inspect", {
    stream: PLACES,
    key,
  });
  const held_record = (await call.read(inspected?.provider_operation))?.result;
  const version = held_record?.version ?? 0;
  const held = held_record?.last_event?.data ?? {};
  const since =
    held.written_at ?? new Date(Date.parse(as_of) - DAY_MS).toISOString();
  const next = { github: { ...(held.github ?? {}) }, written_at: as_of };
  if (held.mail_cursor !== undefined) next.mail_cursor = held.mail_cursor;
  const coverage = [];
  const observations = [];
  const digest = async (value) =>
    (await call.tool("data.digest", { value })).digest_result.digest;

  if (input.mail) {
    try {
      const mail = await readMail(call, input.mail, held.mail_cursor, since);
      if (mail.cursor !== undefined && mail.cursor !== null)
        next.mail_cursor = mail.cursor;
      for (const thread of threads(mail.messages)) {
        observations.push({
          ...mailObservation(thread),
          source_digest: await digest(thread),
        });
      }
      coverage.push({
        source: "mail",
        connector: input.mail.connector,
        complete: !mail.more,
        read: mail.messages.length,
        threads: new Set(mail.messages.map(threadOf)).size,
        unreadable: mail.unreadable,
        ...(mail.gap ? { gap: true } : {}),
      });
    } catch (error) {
      coverage.push({
        source: "mail",
        connector: input.mail.connector,
        complete: false,
        read: 0,
        error: failure(error),
      });
    }
  }

  if (input.repositories?.length) {
    try {
      const activity = await call.skill("../github#activity", {
        repositories: input.repositories.map((repository) =>
          held.github?.[repository] === undefined
            ? { repository, since }
            : { repository, position: held.github[repository] },
        ),
      });
      for (const entry of await call.read(activity.coverage)) {
        if (entry.started) next.github[entry.repository] = entry.position;
        for (const item of entry.items) {
          observations.push({
            ...githubObservation(entry.repository, item),
            source_digest: await digest(item),
          });
        }
        coverage.push({
          source: "github",
          repository: entry.repository,
          complete: entry.complete,
          read: entry.items.length,
          ...(entry.error ? { error: failure(entry.error) } : {}),
        });
      }
    } catch (error) {
      for (const repository of input.repositories) {
        coverage.push({
          source: "github",
          repository,
          complete: false,
          read: 0,
          error: failure(error),
        });
      }
    }
  }

  let agenda = [];
  if (input.calendar_id) {
    try {
      const calendar = await readCalendar(
        call,
        input.calendar_id,
        as_of,
        until,
      );
      agenda = calendar.events;
      coverage.push({
        source: "calendar",
        calendar_id: input.calendar_id,
        complete: calendar.complete,
        read: agenda.length,
      });
    } catch (error) {
      coverage.push({
        source: "calendar",
        calendar_id: input.calendar_id,
        complete: false,
        read: 0,
        error: failure(error),
      });
    }
  }

  observations.sort(
    (left, right) =>
      Date.parse(left.observed_at) - Date.parse(right.observed_at),
  );
  return {
    as_of,
    since,
    until,
    observations,
    agenda,
    coverage,
    place: { key, version, next },
  };
}

/**
 * The inbox from the held cursor, read on until it says there's no more or
 * the calls run out. With no cursor yet, only mail since the brief's start
 * is kept, though the cursor reads past the rest.
 */
async function readMail(call, mail, cursor, since) {
  const messages = [];
  let unreadable = 0;
  let gap = false;
  let more = true;
  let at = cursor;
  const first = cursor === undefined;
  // A receive is a call and a read of its messages.
  while (more && call.room(2)) {
    const page = await call.skill("../message#receive", {
      mail: { connector: mail.connector },
      ...(at === undefined || at === null ? {} : { after: at }),
    });
    for (const message of await call.read(page.messages)) {
      if (!first || Date.parse(message.received_at) >= Date.parse(since))
        messages.push(message);
    }
    unreadable += page.unreadable ?? 0;
    gap = gap || Boolean(page.gap);
    const advanced = page.cursor !== at;
    at = page.cursor ?? at;
    more = Boolean(page.more) && advanced;
  }
  return { messages, cursor: at, more, unreadable, gap };
}

const threadOf = (message) => message.thread_id ?? `message:${message.id}`;

/** Messages grouped by thread, each thread oldest first. */
function threads(messages) {
  const grouped = new Map();
  for (const message of messages) {
    const id = threadOf(message);
    if (!grouped.has(id)) grouped.set(id, []);
    grouped.get(id).push(message);
  }
  return [...grouped.entries()].map(([thread_id, items]) => ({
    thread_id,
    messages: items.sort(
      (left, right) =>
        Date.parse(left.received_at) - Date.parse(right.received_at),
    ),
  }));
}

/** One mail thread as an observation: its latest message, and how many came. */
function mailObservation({ thread_id, messages }) {
  const last = messages[messages.length - 1];
  const count = messages.length > 1 ? ` (${messages.length} messages)` : "";
  const subject = last.subject ? ` "${clip(last.subject, 200)}"` : "";
  const lead =
    {
      reply: `Mail from ${last.from}${count}${subject}`,
      auto_reply: `Away message from ${last.from}${subject}`,
      bounce: `Mail to ${last.from} bounced${subject}`,
      complaint: `${last.from} marked mail as spam${subject}`,
    }[last.kind] ?? `Mail from ${last.from}${subject}`;
  const body =
    last.kind === "reply" && last.body
      ? `: ${clip(last.body, EXCERPT_CHARS)}`
      : "";
  return {
    source: "mail",
    source_id: clip(`mail:${thread_id}`, 300),
    thread_locator: clip(thread_id, 1000),
    source_kind: "mail",
    observed_at: last.received_at,
    summary: clip(`${lead}${body}`, SUMMARY_CHARS),
  };
}

/** One GitHub change as an observation. */
function githubObservation(repository, item) {
  const kind = item.kind === "pull_request" ? "pull request" : "issue";
  const verb = item.new ? "opened" : `updated, now ${item.state}`;
  const by = item.author
    ? ` by ${item.author}${item.bot ? " (a bot)" : ""}`
    : "";
  const title = item.title ? `: ${clip(item.title, 300)}` : "";
  return {
    source: "github",
    source_id: clip(`github:${repository}#${item.number}`, 300),
    ...(item.url ? { thread_locator: clip(item.url, 1000) } : {}),
    source_kind: "task",
    observed_at: item.updated_at ?? item.created_at,
    summary: clip(
      `${repository} ${kind} #${item.number} ${verb}${by}${title}`,
      SUMMARY_CHARS,
    ),
  };
}

/**
 * The calendar from now to the end of the day ahead, a page at a time, as
 * Calendar gives each event's times. A cancelled event is left out.
 */
async function readCalendar(call, calendar_id, as_of, until) {
  const window = { calendar_id, time_min: as_of, time_max: until };
  const events = [];
  let token;
  let complete = false;
  // A page is a call and a read of its context.
  while (call.room(2)) {
    const page = await call.skill("../google-calendar#events", {
      ...window,
      page_size: 250,
      ...(token ? { page_token: token } : {}),
    });
    const context = await call.read(page.calendar_context);
    for (const event of context.events ?? []) {
      if (event.status === "cancelled") continue;
      events.push({
        start: event.start,
        end: event.end,
        all_day: Boolean(event.all_day),
        summary: event.summary ?? null,
        ...(event.self_response && event.self_response !== "unknown"
          ? { response: event.self_response }
          : {}),
      });
    }
    token = context.next_page_token || undefined;
    if (!token) {
      complete =
        context.coverage === "complete" ||
        context.complete === true ||
        context.decision === "ready";
      break;
    }
  }
  events.sort((left, right) =>
    String(left.start).localeCompare(String(right.start)),
  );
  return { events, complete };
}

/**
 * choose: attention-review over the observations, twenty at a time. What it
 * holds is counted, never chosen. Its next-check proposal goes unused, since
 * the brief runs on its loop's schedule, so it's given a day's bounds.
 */
export async function choose(ctx, { as_of, priorities, observations }) {
  const call = budget(ctx);
  const objective = clip(
    `What in this morning's mail and GitHub changes needs the person.${priorities ? ` What matters to them: ${priorities}` : ""}`,
    500,
  );
  const chosen = [];
  let unreviewed = 0;
  for (let at = 0; at < observations.length; at += REVIEW_BATCH) {
    const batch = observations.slice(at, at + REVIEW_BATCH);
    if (!call.room(2)) {
      unreviewed += observations.length - at;
      break;
    }
    const review = await call.skill("../attention-review#review", {
      objective,
      as_of,
      evidence: batch.map(
        ({
          source_id,
          source_digest,
          thread_locator,
          source_kind,
          observed_at,
          summary,
        }) => ({
          source_id,
          source_digest,
          ...(thread_locator === undefined ? {} : { thread_locator }),
          source_kind,
          observed_at,
          summary,
        }),
      ),
      current_actions: [],
      allowed_action_ids: [],
    });
    const packet = await call.read(review.attention_packet);
    if (packet?.decision === "held") {
      unreviewed += batch.length;
      continue;
    }
    for (const item of packet?.items ?? []) {
      const observation = batch.find(
        (candidate) => candidate.source_id === item.source_id,
      );
      if (observation) chosen.push({ ...observation, priority: item.priority });
    }
  }
  chosen.sort(
    (left, right) =>
      PRIORITY[left.priority] - PRIORITY[right.priority] ||
      Date.parse(left.observed_at) - Date.parse(right.observed_at),
  );
  return { chosen, unreviewed };
}

const count = (n, one, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

/** One source's coverage as a sentence the brief can state. */
function covered(entry) {
  const where = {
    mail: () => `Mail through ${entry.connector}`,
    github: () => `GitHub ${entry.repository}`,
    calendar: () => `Calendar ${entry.calendar_id}`,
  }[entry.source]();
  if (entry.error)
    return `${where} couldn't be read: ${entry.error.message.replace(/[.\s]+$/, "")}.`;
  const what = {
    mail: () =>
      `${count(entry.read, "message")} in ${count(entry.threads, "thread")}`,
    github: () => count(entry.read, "change"),
    calendar: () => `${count(entry.read, "event")} in the day ahead`,
  }[entry.source]();
  const extra = [
    entry.unreadable
      ? `${count(entry.unreadable, "message")} couldn't be read as mail`
      : "",
    entry.gap ? "the feed had a gap, so the inbox was read again" : "",
  ].filter(Boolean);
  const tail = entry.complete
    ? "read to the end"
    : "not all of it read yet; the next brief reads on";
  return `${where}: ${what}, ${tail}${extra.length ? `; ${extra.join("; ")}` : ""}.`;
}

/**
 * facts: what ghostwrite may say, as plain statements: the window, what
 * needs the person, the day ahead, how much else arrived, and each source's
 * coverage, so a fluent brief can't hide what wasn't read.
 */
export function facts({
  as_of,
  since,
  until,
  observations,
  agenda,
  coverage,
  chosen,
  unreviewed,
}) {
  const lines = [
    `This brief covers what arrived from ${since} to ${as_of}, and the day ahead to ${until}.`,
  ];
  for (const item of chosen)
    lines.push(`Needs the person (${item.priority}): ${item.summary}`);
  if (chosen.length === 0) lines.push("Nothing that arrived needs the person.");
  const agendaLines = agenda.map((event) =>
    event.all_day
      ? `All day ${event.start}: ${event.summary ?? "busy"}.`
      : `From ${event.start} to ${event.end}: ${event.summary ?? "busy"}${event.response ? ` (${event.response})` : ""}.`,
  );
  const others = observations.length - chosen.length - unreviewed;
  const tailLines = [
    ...(others > 0
      ? [
          `${count(others, "other thread or change", "other threads and changes")} arrived that didn't need the person.`,
        ]
      : []),
    ...(unreviewed > 0
      ? [
          `${count(unreviewed, "thread or change", "threads and changes")} couldn't be reviewed and ${unreviewed === 1 ? "is" : "are"} left out.`,
        ]
      : []),
    ...coverage.map(covered),
  ];
  const room = MAX_FACTS - lines.length - tailLines.length;
  if (agendaLines.length > room)
    lines.push(`The day ahead: ${agendaLines.join(" ")}`);
  else lines.push(...agendaLines);
  if (
    agenda.length === 0 &&
    coverage.some((entry) => entry.source === "calendar" && !entry.error)
  ) {
    lines.push("Nothing is on the calendar for the day ahead.");
  }
  lines.push(...tailLines);
  return { facts: lines.slice(0, MAX_FACTS).map((line) => clip(line, 4000)) };
}

/**
 * keep: once the brief is written, the places move past what it read, at
 * the version they were read at. A brief ghostwrite held leaves them where
 * they were, and so does a brief that lost a concurrent move.
 */
export async function keep(
  ctx,
  { place, draft, as_of, since, coverage, agenda, chosen },
) {
  const packet = draft ? await ctx.read(draft) : null;
  const body = packet?.draft?.body;
  const written = typeof body === "string" && body.trim() !== "";
  let moved = false;
  if (written) {
    const appended = await ctx.operation(
      "store/events.append",
      {
        stream: PLACES,
        key: place.key,
        expected_version: place.version,
        type: "places.moved",
        data: place.next,
      },
      { idempotency_key: `${place.key}@${place.version}` },
    );
    const status = (await ctx.read(appended?.provider_operation))?.result
      ?.status;
    moved = status === "committed" || status === "replayed";
  }
  return {
    brief: written ? { title: packet.draft.title ?? null, body } : null,
    written,
    since,
    as_of,
    coverage,
    chosen,
    agenda,
    moved,
  };
}
