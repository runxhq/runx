// runx/reflect's code (reflection.md): a worker with no I/O. Everything
// survey reads is a call the kernel admits and records, so the same record
// gives the same survey, by digest.

/** This skill's name, whose runs no survey reads. */
const SELF = "reflect";
/** Reflection's own stream: one mark per reader, which only keep moves. */
export const MARKS = "marks";
/** Reflection's own stream of declined changes, one per change and its evidence. */
export const DECLINES = "declines";
/** The most runs one run.list call returns. */
const LIST_LIMIT = 1000;
/** How many skills' latest success the purpose-only reader is given. */
const SAMPLED_SKILLS = 8;
/** The instruction file a promoted rule goes into, read as HEAD holds it. */
export const INSTRUCTIONS = "AGENTS.md";
/** The purposes that make the person's words a standing rule (memory.md). */
const STANDING = new Set(["mandate", "procedure"]);

/**
 * Who owns a run's package, from where its record says it was: the
 * workspace's own, a path inside it outside `.runx`, is changed where it
 * lies; one runx installed or bundles, or one outside the workspace, is never
 * changed here, and its fix is kept for whoever owns it.
 */
export function ownerOf(skillPath) {
  const path = String(skillPath ?? "");
  if (path === "" || path.startsWith("/") || path === ".." || path.startsWith("../")) return { owned: false, why: `its package lies outside this workspace, at ${path || "an unrecorded path"}, so its fix belongs where it lives` };
  if (path === ".runx" || path.startsWith(".runx/")) {
    const installed = /^\.runx\/added-skills\/([^/]+)\/([^/]+)\//.exec(`${path}/`);
    if (installed) {
      const copy = `skills/${installed[1]}/${installed[2]}`;
      return { owned: false, copy, why: `its package is one runx installed, at ${path}: copy it to ${copy}/, which runx then runs in its place, and reflection fixes it there; until then its fix is kept for its publisher` };
    }
    return { owned: false, why: `its package is runx's own, at ${path}, which reflection never changes` };
  }
  return { owned: true, target_dir: path };
}

/**
 * A file of the package at `target_dir` as the workspace names it: the
 * workspace's own root package is `.`, and its files are named bare.
 */
export function inPackage(target_dir, relative) {
  return target_dir === "." ? relative : `${target_dir}/${relative}`;
}

/** Survey's own check, answered by whether every run was read to its end. */
export const RECORD_READ = {
  id: "record_read",
  required: true,
  question: "Was every run in the window read to its last event, and every run still open kept for the next?",
};

/**
 * A step's or a call's output field as the record holds it: a packet's
 * envelope, its schema beside its data, or a plain value.
 */
function packetOf(value) {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return undefined;
  if (typeof value.schema === "string" && "data" in value) return { schema: value.schema, data: value.data };
  if (typeof value.schema === "string") return { schema: value.schema, data: value };
  return undefined;
}

/** Where an event is in the record, as evidence a verdict can cite. */
function addressOf(record) {
  return `runx:run:${record.stream}@${record.version}`;
}

/**
 * What resisted in one run's events: every refused, declined and failed call,
 * failed step, declined ask with the person's reason, and unmet verdict, each
 * with its evidence, the sealed receipt when there is one and otherwise the
 * event's address. A run that sealed other than completed with nothing else to
 * show is one item itself.
 */
export function resisted(summary, records) {
  const items = [];
  // Each item's date is its run's: the fact's own date, never when it's read.
  const at = (record, fields) => ({ run: summary.run_id, skill: summary.skill, skill_path: summary.skill_path, stream: record.stream, date: summary.updated_at.slice(0, 10), ...fields });
  for (const record of records) {
    const event = record.event;
    if (event.kind === "call") {
      const outcome = event.outcome;
      if (["refused", "declined", "failed"].includes(outcome.status)) {
        items.push(at(record, { kind: `${outcome.status}_call`, step: event.step_id, index: event.index, target: event.target, reason: outcome.reason, evidence: addressOf(record) }));
      } else if (outcome.status === "completed" && outcome.succeeded === false) {
        items.push(at(record, { kind: "failed_call", step: event.step_id, index: event.index, target: event.target, reason: outcome.reason ?? null, evidence: outcome.receipt_id }));
      }
    } else if (event.kind === "step") {
      if (event.succeeded === false) {
        items.push(at(record, { kind: "failed_step", step: event.step_id, reason: event.reason ?? null, evidence: event.receipt_id }));
      }
      // What the person said about how something should work, as the run
      // that answered them heard it in their own words: resistance from them.
      for (const heard of Array.isArray(event.output?.heard) ? event.output.heard : []) {
        if (typeof heard?.about === "string" && typeof heard?.said === "string" && event.receipt_id) {
          items.push(at(record, { kind: "said", step: event.step_id, about: heard.about, said: heard.said, ...(heard.on ? { on: heard.on } : {}), reason: heard.said, evidence: event.receipt_id }));
        }
      }
      for (const value of Object.values(event.output ?? {})) {
        const packet = packetOf(value);
        if (packet?.schema === "runx.approval.decision.v1" && packet.data?.approved === false) {
          items.push(at(record, { kind: "declined_ask", step: event.step_id, gate: packet.data.gate_id ?? null, reason: packet.data.reason ?? null, evidence: event.receipt_id }));
        }
        if (packet?.schema === "runx.verdict.v1" && packet.data?.verdict !== "met") {
          items.push(at(record, { kind: "unmet_verdict", step: event.step_id, verdict: packet.data?.verdict ?? null, subject: packet.data?.subject ?? null, evidence: event.receipt_id }));
        }
      }
    }
  }
  const sealed = records.find((record) => record.event.kind === "sealed" && record.stream === summary.run_id);
  if (items.length === 0 && sealed && sealed.event.outcome !== "completed") {
    items.push(at(sealed, { kind: `sealed_${sealed.event.outcome}`, reason: summary.why ?? null, evidence: sealed.event.receipt_id }));
  }
  return items;
}

/** The latest success of each skill, by skill name: a fixed rule over the record. */
export function sampledOf(successes) {
  const latest = new Map();
  for (const run of successes) {
    const held = latest.get(run.skill);
    if (!held || later(run, held)) latest.set(run.skill, run);
  }
  return [...latest.values()]
    .sort((left, right) => (left.skill < right.skill ? -1 : left.skill > right.skill ? 1 : 0))
    .map(({ run_id, skill, skill_path, method, description, receipt_id, updated_at }) => ({ run: run_id, skill, skill_path, method, description, evidence: receipt_id, date: updated_at.slice(0, 10) }));
}

function later(left, right) {
  return left.created_at > right.created_at || (left.created_at === right.created_at && left.run_id > right.run_id);
}

/**
 * The line that holds a rule in the instruction file: the person's exact
 * words, then their date and handle. Promotion writes this one form, and a
 * rule is held only where the file holds it as it is.
 */
export function ruleLine(rule) {
  return `- ${rule.text} (${rule.date}, ${rule.handle})`;
}

/**
 * Each standing said:workspace rule, split by what the instruction file
 * holds of it: its line as promotion writes it (held), its handle under other
 * words (edited, which keeps its memory active and shows the person both), or
 * nothing (unheld).
 */
export function rulesOf(indexEntries, instructions) {
  const rules = [];
  for (const entry of indexEntries ?? []) {
    for (const item of entry?.data?.entries ?? []) {
      if (item?.kind === "said" && STANDING.has(item.purpose) && String(item.handle).startsWith("memory:said:workspace")) rules.push(item);
    }
  }
  const sorted = rules
    .sort((left, right) => (left.handle < right.handle ? -1 : left.handle > right.handle ? 1 : 0))
    .map(({ handle, text, summary, date, purpose }) => ({ handle, text, summary, date, purpose }));
  const lines = instructions.split("\n").map((line) => line.trimEnd());
  // Held where the file holds the rule's line whole: its own lines, each as
  // a line of the file, never as part of a longer one.
  const held = (rule) => {
    const wanted = ruleLine(rule).split("\n");
    return lines.some((_, at) => wanted.every((line, offset) => lines[at + offset] === line));
  };
  return {
    unheld: sorted.filter((rule) => !held(rule) && !instructions.includes(rule.handle)),
    held: sorted.filter(held),
    edited: sorted
      .filter((rule) => !held(rule) && instructions.includes(rule.handle))
      .map((rule) => ({ ...rule, wording: lines.find((line) => line.includes(rule.handle))?.trim() ?? "" })),
  };
}

/** The checks, one per item, after survey's own: laid out before anything is judged. */
export function checksOf({ resistance, unheld, sampled }) {
  const where = (item) => `${item.stream}${item.step ? `#${item.step}` : ""}${item.index === undefined ? "" : `/${item.index}`}`;
  return [
    RECORD_READ,
    ...resistance.map((item, index) => ({
      id: `resisted_${index + 1}`,
      required: true,
      question: (item.kind === "said"
        ? `Is what the person said about ${item.about}, "${item.said}", traced to what ${item.skill}'s runs did, and kept as a fix with a case that fails on the old revision and passes on the fix, or as an observation with its sources?`
        : `Is why the ${item.kind.replaceAll("_", " ")} at ${where(item)} happened found from its evidence, and kept as a fix with a case that fails on the old revision and passes on the fix, or as an observation with its sources?`).slice(0, 1024),
    })),
    ...unheld.map((rule, index) => ({
      id: `unheld_${index + 1}`,
      required: true,
      question: `Does ${INSTRUCTIONS} hold ${rule.handle} word for word, with its date and handle?`.slice(0, 1024),
    })),
    ...sampled.map((run, index) => ({
      id: `sampled_${index + 1}`,
      required: true,
      question: `Did run ${run.run} of ${run.skill}#${run.method} meet the invoked method's purpose, and is any shortfall kept as a fix with a case that fails before and passes after, or as a sourced observation?`.slice(0, 1024),
    })),
  ];
}

/** How many of a subject's runs a said item carries. */
const SUBJECT_RUNS = 10;
/** How many causes a reader's mark remembers, the latest seen kept. */
const SEEN = 200;

/**
 * What an item resisted on, as one cause across runs: where it happened,
 * never what its message says, so the same failure in two runs, or two
 * windows, is one. A call's or a step's cause is its kind, its skill, its
 * step and what it called; a person's words are themselves, with what they
 * were about; a declined ask is its gate, and an unmet verdict its subject.
 */
export function signatureOf(item) {
  const where = {
    said: [item.about, item.said],
    declined_ask: [item.step, item.gate],
    unmet_verdict: [item.step, item.subject],
  }[item.kind] ?? [item.step, item.target];
  return JSON.stringify([item.kind, item.skill ?? "", ...where.map((part) => part ?? null)]);
}

/** The skill a loop file's `calls` names: its package's last path segment. */
export function skillOfCalls(text) {
  const calls = /^calls:\s*(\S+)/m.exec(text ?? "")?.[1];
  const skill = calls?.split("#")[0];
  return skill ? skill.split("/").filter(Boolean).at(-1) : undefined;
}

/**
 * The window's resistance grouped by cause, most runs first: each cause's
 * kind, skill, an example reason and its evidence, how many items and which
 * runs, the first and last date, and what the reader's mark saw of it before.
 */
export function patternsOf(resistance, seen = {}) {
  const groups = new Map();
  for (const item of resistance) {
    const signature = signatureOf(item);
    const group = groups.get(signature) ?? { signature, kind: item.kind, skill: item.skill, reason: item.reason ?? null, evidence: item.evidence, count: 0, runs: [], first: item.date, last: item.date };
    group.count += 1;
    if (!group.runs.includes(item.run) && group.runs.length < 5) group.runs.push(item.run);
    if (item.date < group.first) group.first = item.date;
    if (item.date > group.last) group.last = item.date;
    groups.set(signature, group);
  }
  return [...groups.values()]
    .map((group) => ({ ...group, before: seen[group.signature] ?? null }))
    .sort((left, right) => right.count - left.count || (left.signature < right.signature ? -1 : 1));
}

/**
 * What a reader's mark remembers once a window is kept: every cause it saw,
 * with how often, in how many windows, and its first and last date, the
 * latest `SEEN` of them.
 */
export function remembered(seen = {}, patterns = []) {
  const next = { ...seen };
  for (const pattern of patterns) {
    const before = next[pattern.signature];
    next[pattern.signature] = {
      count: (before?.count ?? 0) + pattern.count,
      windows: (before?.windows ?? 0) + 1,
      first: before?.first && before.first < pattern.first ? before.first : pattern.first,
      last: pattern.last,
    };
  }
  return Object.fromEntries(
    Object.entries(next)
      .sort(([, left], [, right]) => (left.last < right.last ? 1 : left.last > right.last ? -1 : 0))
      .slice(0, SEEN),
  );
}

/**
 * Read the mark, the record since it, the workspace's standing memory and its
 * revision, and lay out the checks. The window is every run that started from
 * the mark's `through` to `until`, oldest first, less those already read at
 * `through`, and every run open at the mark. A run not yet sealed is kept open
 * for the next survey. A survey that runs out of calls stops before the run it
 * can't finish, says so, and its mark moves only past what it read.
 */
/** The most acts a person's history keeps, newest first. */
export const HISTORY_ACTS = 10;
/** The most people a reader's mark keeps the history of, latest first. */
export const HISTORIES = 200;
/** The most people one window writes the history of. */
export const HISTORIES_WRITTEN = 50;

const ADDRESS = /^[^\s@/]+@[^\s@/]+\.[^\s@/]+$/u;

/**
 * What a sealed run sent through the `mail` slot, by code: each call to
 * `message.send` that succeeded, with its recipient, subject and day as the
 * call's recorded output names them, and the run's skill and the call's
 * receipt. A send whose output names no recipient is passed over, never
 * guessed (reflection.md, what each run did with a person).
 */
export function sentOf(summary, records) {
  const sent = [];
  for (const { event, committed_at } of records ?? []) {
    const target = event?.target;
    if (event?.kind !== "call" || target?.kind !== "operation" || target.requirement !== "mail" || target.operation !== "message.send") continue;
    if (event.outcome?.succeeded !== true) continue;
    const data = event.outcome.output?.provider_operation?.data;
    const named = [data?.result?.to, data?.target].find((value) => typeof value === "string" && ADDRESS.test(value));
    if (!named) continue;
    const subject = typeof data?.result?.subject === "string" ? data.result.subject.replace(/\s+/g, " ").trim().slice(0, 200) : undefined;
    sent.push({
      to: named.toLowerCase(),
      ...(subject ? { subject } : {}),
      day: String(committed_at ?? "").slice(0, 10),
      skill: summary?.skill ?? null,
      run: summary?.run_id ?? null,
      receipt: event.outcome.receipt_id ?? null,
    });
  }
  return sent;
}

/**
 * Each person's history with what this window sent folded in: the acts
 * the mark holds and the new ones, one an act by its receipt, newest first,
 * the latest `HISTORY_ACTS` a person and `HISTORIES` people. The people whose
 * history is to be written come back as `touched`, the latest first: those
 * the window sent to, and those an earlier window had no room for, among
 * the people kept.
 */
export function historiesOf(held = {}, sent = [], unwritten = []) {
  const histories = Object.fromEntries(Object.entries(held).map(([to, acts]) => [to, [...acts]]));
  const touched = new Set(unwritten);
  for (const act of sent) {
    const acts = histories[act.to] ?? [];
    if (!acts.some((known) => known.receipt && known.receipt === act.receipt)) acts.push(act);
    histories[act.to] = acts;
    touched.add(act.to);
  }
  const newest = (acts) => acts.reduce((day, act) => (act.day > day ? act.day : day), "");
  for (const [to, acts] of Object.entries(histories)) {
    histories[to] = acts.sort((left, right) => (left.day < right.day ? 1 : left.day > right.day ? -1 : 0)).slice(0, HISTORY_ACTS);
  }
  const kept = Object.fromEntries(
    Object.entries(histories)
      .sort(([, left], [, right]) => (newest(left) < newest(right) ? 1 : newest(left) > newest(right) ? -1 : 0))
      .slice(0, HISTORIES),
  );
  return {
    histories: kept,
    touched: [...touched]
      .filter((to) => Object.hasOwn(kept, to))
      .sort((left, right) => (newest(kept[left]) < newest(kept[right]) ? 1 : newest(kept[left]) > newest(kept[right]) ? -1 : 0)),
  };
}

/** A person's history as memory keeps it: a line, and the acts in full. */
export function historyEntry(to, acts) {
  const line = (act) => `${act.day}: ${act.skill ?? "a run"} sent ${act.subject ? `"${act.subject}"` : "an email"}`;
  const latest = acts[0];
  return {
    level: "workspace",
    subject: `people/${to}/history`,
    summary: `What runx sent ${to}: ${acts.length === 1 ? "one email" : `${acts.length} emails`}, the latest on ${latest.day}.`.slice(0, 120),
    text: [`What runx sent ${to}, newest first, from the record of each run:`, ...acts.map((act) => `- ${line(act)}, receipt ${act.receipt ?? "unrecorded"}.`)].join("\n").slice(0, 4000),
    date: latest.day,
    sources: [...new Set(acts.map((act) => act.receipt).filter(Boolean))].slice(0, 16),
  };
}

export async function survey(ctx, { reader: given_reader, until: given }) {
  // Who reflects: the reader given, else the loop that woke it, so two
  // reflections, from one template or not, never move each other's mark.
  const reader = given_reader ?? (ctx.context?.current ?? []).find((entry) => entry.type === "runx.loop.wake")?.data?.loop;
  if (typeof reader !== "string" || reader === "") {
    throw new Error("reader names who reflects, and no loop woke this reflection to name its own");
  }
  // A window ends when it's given, or now: a loop's wake reads up to its time.
  const until = given ?? new Date(await ctx.now()).toISOString();
  let calls = 0;
  const room = (needed) => calls + needed <= ctx.max_calls;
  const tool = async (name, inputs) => {
    calls += 1;
    return ctx.tool(name, inputs);
  };
  const read = async (value) => {
    calls += 1;
    return ctx.read(value);
  };

  // The repository first: the checks are bound to its HEAD, and a rule is
  // held when AGENTS.md holds its handle there. Once HEAD reads, a failed
  // read of AGENTS.md is a HEAD without one, which holds no rule.
  let head;
  try {
    head = (await read((await tool("git.log", { revision: "HEAD", max_count: 1 })).git_log)).commits?.[0]?.commit;
  } catch (rejection) {
    throw new Error(`reflection reads a workspace that is a git repository, and this one's HEAD can't be read: ${rejection?.message ?? rejection}`);
  }
  if (!head) throw new Error("reflection reads a workspace that is a git repository, and this one has no commit at HEAD");
  let instructions = "";
  try {
    const shown = await read((await tool("git.show", { revision: "HEAD", path: INSTRUCTIONS })).git_show);
    if (shown.truncated) throw new Error(`${INSTRUCTIONS} at HEAD is past what git.show reads whole, so which rules it holds can't be known`);
    instructions = shown.text;
  } catch (rejection) {
    if (rejection?.code !== "failed") throw rejection;
  }

  calls += 1;
  const inspected = (await read((await ctx.operation("store/key.inspect", { stream: MARKS, key: reader }))?.provider_operation))?.result;
  const mark = { version: inspected?.version ?? 0, ...(inspected?.last_event?.data ?? {}) };
  const readAt = new Set(mark.at_through ?? []);
  const previouslyOpen = mark.open ?? [];

  // Every listed run, newest first, paged older until a page comes back short.
  const listed = new Map();
  let bound = until;
  for (;;) {
    if (!room(2)) break;
    const page = (await read((await tool("run.list", { ...(mark.through ? { since: mark.through } : {}), until: bound, limit: LIST_LIMIT })).run_list)).runs ?? [];
    for (const run of page) listed.set(run.run_id, run);
    if (page.length < LIST_LIMIT) break;
    const oldest = page.at(-1).created_at;
    if (oldest === bound) break;
    bound = oldest;
  }
  // Reflection never judges its own runs: its walls keep its package its own.
  const window = [...listed.values()]
    .filter((run) => run.skill !== SELF && !readAt.has(run.run_id) && !previouslyOpen.includes(run.run_id))
    .sort((left, right) => (later(left, right) ? 1 : later(right, left) ? -1 : 0));

  // One run's record, every page of it.
  const recordOf = async (run_id) => {
    const records = [];
    let after;
    let summary;
    for (;;) {
      const page = await read((await tool("run.read", { run_id, ...(after ? { after } : {}) })).run_read);
      summary = page.run;
      records.push(...page.events);
      if (!page.more) return { summary, records };
      if (!room(2)) return undefined;
      after = page.cursor;
    }
  };

  const resistance = [];
  const successes = [];
  const readRuns = [];
  const open = [];
  let read_to_end = true;
  const sent = [];
  const take = ({ summary, records }) => {
    readRuns.push(summary.run_id);
    sent.push(...sentOf(summary, records));
    const items = resisted(summary, records);
    resistance.push(...items);
    if (items.length === 0 && summary.outcome === "completed") {
      const start = records.find(({ stream, event }) => stream === summary.run_id && event.kind === "started");
      successes.push({ ...summary, description: start?.event.description });
    }
  };
  // The runs still owed at the mark first: each read again once it seals.
  // A run whose judgement was unresolved is here too, until its checks are met.
  // One the workspace no longer holds, its store set aside or moved, can never
  // be read again: it's owed no longer, and the notice says why.
  const gone = [];
  for (const run_id of previouslyOpen) {
    if (!room(2)) {
      read_to_end = false;
      open.push(run_id);
      continue;
    }
    let recorded;
    try {
      recorded = await recordOf(run_id);
    } catch (rejection) {
      if (rejection?.code !== "failed") throw rejection;
      gone.push({ run_id, reason: rejection.message });
      continue;
    }
    if (recorded === undefined) {
      read_to_end = false;
      open.push(run_id);
    } else if (recorded.summary.state !== "sealed") open.push(run_id);
    else take(recorded);
  }
  // Then the window, oldest first, stopping before a run it can't finish.
  let through = mark.through ?? null;
  let atThrough = [...readAt];
  for (const run of window) {
    if (run.state !== "sealed") {
      open.push(run.run_id);
    } else {
      // Room for its read and what follows it: memory, the subject's digest
      // and the checks.
      if (!room(2 + 6)) {
        read_to_end = false;
        break;
      }
      const recorded = await recordOf(run.run_id);
      if (recorded === undefined) {
        read_to_end = false;
        break;
      }
      take(recorded);
    }
    if (run.created_at !== through) {
      through = run.created_at;
      atThrough = [];
    }
    atThrough.push(run.run_id);
  }

  // What the person said is about a loop, a skill or a run: each said item
  // is judged against that subject's runs in the window, and a fix is its
  // package's.
  for (const item of resistance.filter((entry) => entry.kind === "said")) {
    if (!room(4)) break;
    const named = item.about.trim();
    let skill = listed.get(named)?.skill;
    if (!skill && /^[a-z][a-z0-9-]{0,63}$/.test(named)) {
      try {
        skill = skillOfCalls((await read((await tool("fs.read", { path: `loops/${named}.yaml` })).file_read)).contents);
      } catch (rejection) {
        if (rejection?.code !== "failed") throw rejection;
      }
    }
    skill ??= named;
    const runs = [...listed.values()]
      .filter((run) => run.skill === skill && run.state === "sealed")
      .sort((left, right) => (later(left, right) ? -1 : later(right, left) ? 1 : 0))
      .slice(0, SUBJECT_RUNS);
    let skill_path = null;
    if (runs[0]) skill_path = (await read((await tool("run.read", { run_id: runs[0].run_id })).run_read)).run.skill_path ?? null;
    Object.assign(item, {
      skill,
      skill_path,
      subject: { named, skill, runs: runs.map(({ run_id, outcome, receipt_id, created_at }) => ({ run: run_id, outcome, receipt_id, created_at })) },
    });
  }
  const patterns = patternsOf(resistance, mark.seen ?? {});

  calls += 3;
  const memory = await ctx.skill("runx/memory#index", { levels: [{ level: "workspace" }] });
  const entries = await ctx.read(memory.entries);

  // The check uses the method as the run admitted it. Older records and
  // methods without descriptions use the package purpose from HEAD.
  const sampled = [];
  for (const candidate of sampledOf(successes)) {
    if (sampled.length === SAMPLED_SKILLS || !room(1 + 3)) break;
    const owner = ownerOf(candidate.skill_path);
    if (!owner.owned) continue;
    const { description, ...run } = candidate;
    let purpose = description;
    if (!purpose) {
      try {
        purpose = purposeOf((await read((await tool("git.show", { revision: "HEAD", path: inPackage(owner.target_dir, "SKILL.md") })).git_show)).text);
      } catch (rejection) {
        if (rejection?.code !== "failed") throw rejection;
      }
    }
    if (purpose) sampled.push({ ...run, purpose });
  }
  const { unheld, held, edited } = rulesOf(entries, instructions);
  const revision = (await tool("data.digest", { value: { head, runs: [...readRuns].sort(), open: [...open].sort() } })).digest_result.digest;
  const subject = { ref: `runx/reflect/window/${reader}`, revision };
  const { criteria } = await tool("verdict.criteria", { criteria: checksOf({ resistance, unheld, sampled }) });
  return {
    reader,
    criteria,
    subject,
    head,
    resistance,
    sampled,
    unheld,
    held,
    edited,
    mark: { version: mark.version, through, at_through: atThrough.sort(), open: [...new Set(open)].sort(), seen: mark.seen ?? {}, observed: mark.observed ?? {}, histories: mark.histories ?? {}, unwritten: mark.unwritten ?? [], ...(mark.reported ? { reported: mark.reported } : {}) },
    read_to_end,
    runs: readRuns.length,
    gone,
    patterns,
    sent,
  };
}

function eventRefs(record) {
  return [addressOf(record), record.event.receipt_id, record.event.outcome?.receipt_id].filter((ref) => typeof ref === "string");
}

/** A historical output names evidence. It is not a reference returned by
 * this review's script step. The original descriptor stays in run.read. */
function reviewEvent(event) {
  if (event.kind !== "call" || !event.outcome.outputs?.length) return event;
  const outputs = event.outcome.outputs.map(({ output, artifact }) => ({
    output, ref: artifact.ref, digest: artifact.digest, size_bytes: artifact.size_bytes,
  }));
  return { ...event, outcome: { ...event.outcome, outputs } };
}

/**
 * A finding a turn returned, kept only when it cites evidence, and every ref
 * it cites is a sealed receipt or an event of the run it judged. Otherwise
 * it's dropped, and says why: a diagnosis that rests on nothing the record
 * holds is no diagnosis.
 */
function canReplayInputs(records) {
  return records.every(({ event }) => {
    switch (event.kind) {
      case "answered":
      case "clock":
        return false;
      case "step":
        return !event.model && !event.host && !event.usage;
      case "call":
        return !event.turn && !event.standing && ["skill", "read"].includes(event.target.kind);
      default:
        return true;
    }
  });
}

function kept(criterion, finding, { method, records }, linked = []) {
  const refs = new Set([...records.flatMap(eventRefs), ...linked]);
  const evidence = Array.isArray(finding?.evidence) ? finding.evidence : [];
  const unknown = evidence.filter((ref) => !refs.has(ref));
  if (evidence.length === 0) return { criterion, dropped: "it cites no evidence" };
  if (unknown.length > 0) return { criterion, dropped: `it cites what the record doesn't hold: ${unknown.join(", ")}` };
  if (finding.met === null) return { criterion, dropped: finding.summary };
  if (finding.met === true) return { criterion, finding };
  const citations = new Set(evidence);
  const events = records
    .filter((record) => eventRefs(record).some((ref) => citations.has(ref)))
    .map((record) => ({ address: addressOf(record), event: reviewEvent(record.event) }));
  return { criterion, finding, observation: { method, events }, replay_inputs: canReplayInputs(records) };
}

/** A skill's purpose: its manual's front-matter description, and nothing of its design. */
export function purposeOf(manual) {
  const front = /^---\n([\s\S]*?)\n---/.exec(manual ?? "");
  const line = front?.[1].split("\n").find((entry) => entry.startsWith("description:"));
  return line?.slice("description:".length).trim().replace(/^(["'])(.*)\1$/, "$2") || undefined;
}

/** Give the reader the method's result and the facts its work left behind.
 * Keep the complete pages, even when only some events fit in the turn. */
export function challengeRun(sampled, { records, pages }) {
  const inlineBudget = 12000;
  let hasHistoricalOutputs = false;
  const events = records.map((record) => {
    const event = reviewEvent(record.event);
    if (event !== record.event) hasHistoricalOutputs = true;
    return { address: addressOf(record), ...event };
  });
  const run = { run: sampled.run, skill: sampled.skill, method: sampled.method };
  const serialized = JSON.stringify(events);
  if (serialized.length <= inlineBudget && utf8Bytes(serialized) <= inlineBudget) {
    return { ...run, events, ...(hasHistoricalOutputs ? { record: pages } : {}) };
  }

  const priorities = [[], [], []];
  const operations = new Map();
  for (const [index, { stream, event }] of records.entries()) {
    if (stream === sampled.run && ["started", "step", "sealed"].includes(event.kind)) {
      priorities[0].push(index);
    } else if (event.kind === "answered") {
      priorities[1].push(index);
    } else if (event.kind === "call" && event.target.kind === "operation") {
      const outcome = event.outcome.status;
      if (["claimed", "executing", "pending"].includes(outcome)) continue;
      const operation = `${event.target.requirement}/${event.target.operation}`;
      const key = JSON.stringify([operation, outcome]);
      const group = operations.get(key);
      if (group) {
        group.count += 1;
      } else {
        operations.set(key, { operation, outcome, count: 1, evidence: events[index].address });
        priorities[1].push(index);
      }
    } else if (event.kind === "step" && Object.keys(event.output ?? {}).length) {
      priorities[2].push(index);
    }
  }
  const inventory = [...operations.values()];
  const inventoryBytes = utf8Bytes(JSON.stringify(inventory));
  const inventoryFits = inventoryBytes <= inlineBudget / 2;
  const selected = new Map();
  let remaining = inlineBudget - 2 - (inventoryFits ? inventoryBytes : 0);
  for (const index of priorities.flat()) {
    const event = events[index];
    const serialized = JSON.stringify(event);
    if (serialized.length >= remaining) continue;
    const size = utf8Bytes(serialized) + 1;
    if (size <= remaining) {
      selected.set(index, event);
      remaining -= size;
    }
  }
  return {
    ...run,
    events: [...selected].sort(([left], [right]) => left - right).map(([, event]) => event),
    ...(inventoryFits ? { operation_outcomes: inventory } : {}),
    record: pages,
  };
}

/** Open retained pages under the challenge run before the model reads them. */
export async function challengeEvidence(ctx, { run }) {
  const { record = [], ...result } = run;
  const pages = [];
  for (const artifact of record) {
    const { artifact: page } = await ctx.tool("artifact.open", { artifact });
    pages.push({ ref: page.ref, size_bytes: page.size_bytes });
  }
  return { run: { ...result, ...(pages.length ? { record: pages } : {}) } };
}

/** Read recorded call data under its native sharing label. */
async function readCall(ctx, pin) {
  try {
    const { call } = await ctx.tool("call.read", pin);
    const artifact = await ctx.read(call);
    if (artifact.labels?.sharing === "local_only" || artifact.size_bytes > 8192) return null;
    const { artifact: opened } = await ctx.tool("artifact.open", { artifact });
    const { artifact_page } = await ctx.tool("artifact.read", { ref: opened.ref, max_bytes: 8192, encoding: "utf8" });
    const page = await ctx.read(artifact_page);
    if (!page.eof) return null;
    return JSON.parse(page.data);
  } catch (rejection) {
    if (rejection?.code !== "failed" && rejection?.code !== "refused") throw rejection;
    return null;
  }
}

/** Read one recorded decline when an operator selects it for repair. */
export async function focus(ctx, { run_id, evidence, decision }) {
  let after;
  const records = [];
  let summary;
  do {
    const page = await ctx.read((await ctx.tool("run.read", { run_id, ...(after ? { after } : {}) })).run_read);
    summary = page.run;
    records.push(...page.events);
    after = page.more ? page.cursor : undefined;
  } while (after);
  const item = resisted(summary, records).find((entry) => entry.evidence === evidence);
  if (!item || item.kind !== "declined_call" || item.target.kind !== "operation" || item.skill === SELF) {
    throw new Error("repair requires the event of a declined operation in another skill");
  }
  return { resistance: [{ ...item, ...(decision ? { decision } : {}) }], sampled: [] };
}

export function decisionContract({ brief, method }) {
  const selected = brief.target?.methods?.find(({ name }) => name === method);
  if (!selected) throw new Error(`the package's method ${method} could not be inspected`);
  return { contract: { description: selected.description, outputs: selected.output_schema } };
}

function recordedValue(result, pointer) {
  return pointer.slice(1).split("/").reduce((value, key) => {
    const field = key.replaceAll("~1", "/").replaceAll("~0", "~");
    return value && typeof value === "object" && Object.hasOwn(value, field) ? value[field] : undefined;
  }, result);
}

function approvalObservation(item, record, records) {
  const evidence = [item.evidence];
  let subject;
  if (item.kind === "declined_call") subject = "The proposed action was declined";
  if (item.kind === "declined_ask") subject = "The approval request was declined";
  if (item.kind === "sealed_declined") subject = "The run was declined";
  if (item.kind === "failed_call" && record.event.target?.kind === "skill") {
    const { index, attempt } = record.event;
    const child = records.find(({ stream, version, event }) =>
      stream === record.stream && version < record.version &&
      event.kind === "call" && event.index === index && event.attempt === attempt &&
      event.outcome.status === "child");
    const decline = child && records.find(({ stream, event }) =>
      stream === child.event.outcome.run_id && event.kind === "sealed" && event.outcome === "declined");
    if (decline) {
      subject = "The called skill ended at a declined approval";
      evidence.push(addressOf(child), addressOf(decline));
    }
  }
  if (!subject) return undefined;
  return { action: "observe", summary: `${subject}.`, cause: item.reason, evidence };
}

/** Current workspace evidence, kept distinct from the recorded window. */
export async function reviewContext(ctx) {
  const gaps = [];
  const readView = async (operation, input) => {
    try {
      const call = await ctx.operation(operation, input);
      const evidence = await ctx.read(call.provider_operation);
      return evidence.result;
    } catch (error) {
      if (!["failed", "refused"].includes(error?.code)) throw error;
      gaps.push({ source: operation, ...(input.loop ? { loop: input.loop } : {}), reason: error.message });
      return null;
    }
  };
  const inventory = (await readView("runx/loop.list", {}))?.loops;
  const listed = inventory?.loops ?? [];
  const loops = [];
  for (const { name, state, calls, last } of listed.slice(0, 40)) {
    const view = (await readView("runx/loop.read", { loop: name }))?.loop;
    const file = view?.file;
    loops.push({
      ref: `runx://loops/${name}`, name, state, calls,
      ...(last?.run ? { last_run: last.run, last_outcome: last.ending?.outcome ?? last.ending?.as ?? null } : {}),
      ...(file ? { brief: file.brief, triggers: file.wakes_on ?? [], input_names: Object.keys(file.inputs ?? {}),
        memory_reads: file.reads_memory ?? [], memory_keeps: file.keeps_memory ?? [],
        commands: file.gives_commands ?? [], revision: view.written?.revision ?? null } : {}),
    });
  }
  if (listed.length > loops.length) gaps.push({ source: "loop inventory", reason: `${listed.length - loops.length} loops are beyond the 40-definition read limit` });

  const indexed = await ctx.skill("runx/memory#index", {
    levels: [{ level: "workspace" }], max_characters: 12000,
    focus: "product status releases decisions customer support onboarding pipeline billing reliability digest",
  });
  const index = await ctx.read(indexed.entries);
  const memory = (Array.isArray(index) ? index : []).flatMap((entry) => entry.data?.entries ?? []);
  if (indexed.entries_omitted || indexed.over_budget) gaps.push({ source: "workspace memory", reason: "The index is bounded. Search and read can reach more entries." });
  const observed = [];
  for (const entry of memory.slice(0, 60)) {
    observed.push({ ref: entry.handle, subject: entry.subject ?? null, summary: entry.summary, date: entry.date,
      text: typeof entry.text === "string" ? entry.text.slice(0, 800) : null, sources: entry.sources ?? [] });
  }
  if (memory.length > observed.length) gaps.push({ source: "workspace memory", reason: `${memory.length - observed.length} indexed entries are beyond the review context limit` });
  const documents = [];
  for (const query of ["product status releases", "support onboarding", "daily digest metrics reliability"]) {
    const matches = await ctx.skill("runx/memory#search", { levels: [{ level: "workspace" }], query, limit: 8 });
    for (const { data } of await ctx.read(matches.entries)) {
      if (!data?.subject?.startsWith("docs/") || !data.matching_lines?.length) continue;
      const [path] = data.sources ?? [];
      if (typeof path !== "string" || documents.some((entry) => entry.ref === path)) continue;
      documents.push({ ref: path, evidence: data.matching_lines.slice(0, 4).map((line) => line.slice(0, 400)) });
    }
  }
  if (!documents.length) gaps.push({ source: "workspace documents", reason: "No selected document matched the review's product and operations queries." });
  return { context: { loops, memory: observed, documents, gaps, coverage: { loops_seen: listed.length,
    loop_definitions_read: loops.filter((entry) => entry.revision !== undefined).length,
    memory_entries_read: observed.length, documents_read: documents.length } } };
}

function relevantContext(context, skill) {
  if (!context) return undefined;
  const loops = context.loops.filter((loop) => loop.calls?.split("#")[0].split("/").at(-1) === skill);
  const tokens = new Set([skill, ...loops.map(({ name }) => name)]);
  const memory = context.memory.filter(({ subject, summary, text }) =>
    [...tokens].some((token) => [subject, summary, text].some((value) => value?.includes(token)))).slice(0, 12);
  return { loops, memory, documents: context.documents.filter(({ ref, evidence }) =>
    [...tokens].some((token) => ref.includes(token) || evidence.some((line) => line.includes(token)))), gaps: context.gaps };
}

/** System recommendations carry evidence already admitted by this review. */
export function groundedRecommendations({ context, findings, recommendations }) {
  const refs = new Set([
    ...[...context.loops, ...context.memory, ...context.documents].map(({ ref }) => ref),
    ...findings.flatMap(({ finding }) => finding?.evidence ?? []),
  ]);
  return { recommendations: recommendations.filter(({ evidence }) => evidence.length && evidence.every((ref) => refs.has(ref))) };
}

/** Judge recorded failures, linked decisions and sampled successes.
 * Approval outcomes without a linked decision are already facts we can keep. */
export async function judge(ctx, { survey, context }) {
  const findings = [];
  const recordOf = async (run_id) => {
    const records = [];
    const pages = [];
    let after;
    for (;;) {
      const { run_read: artifact } = await ctx.tool("run.read", { run_id, ...(after ? { after } : {}) });
      const page = await ctx.read(artifact);
      records.push(...page.events);
      pages.push(artifact);
      if (!page.more) return { method: page.run.method, records, pages };
      after = page.cursor;
    }
  };
  for (const [index, resistance] of survey.resistance.entries()) {
    const criterion = `resisted_${index + 1}`;
    const run = await recordOf(resistance.run);
    const record = run.records.find((event) => eventRefs(event).includes(resistance.evidence));
    if (!record) {
      findings.push({ criterion, dropped: "the cited event is absent from the run's record" });
      continue;
    }
    const { event, stream } = record;
    let invocation;
    let decision;
    // Why a decision link the decline carries couldn't be followed: the
    // finding says so, rather than reading as one no decision stood behind.
    let gap;
    if (event.kind === "call" && event.target.kind === "operation") {
      const step = stream.slice(resistance.run.length + 1, stream.lastIndexOf("@"));
      const read = await readCall(ctx, { run_id: resistance.run, call: `${step}/${event.index}` });
      if (read?.attempt === event.attempt) {
        const { input, claim, decision: source } = read.call.input;
        const pin = source ?? resistance.decision;
        if (pin) {
          const original = await readCall(ctx, pin);
          const { target, outcome } = original?.call ?? {};
          if (!original) gap = `its decision link names ${pin.run_id}/${pin.call}, which the record doesn't hold or reflection can't read whole (local_only, or past 8 KiB)`;
          else if (target?.kind !== "skill" || !target.skill.startsWith(".#")) gap = `its decision link names ${pin.call}, which called no method of this package`;
          else if (outcome?.status !== "completed" || !outcome.succeeded || outcome.receipt_id !== pin.receipt_id) gap = `its decision link names ${pin.call}, which didn't complete with receipt ${pin.receipt_id}`;
          else decision = { recorded: pin, method: target.skill.slice(2), inputs: original.call.input, result: outcome.output };
        }
        invocation = { input, ...(!decision && claim ? { claim } : {}) };
      }
    }
    let finding;
    if (decision && ownerOf(resistance.skill_path).owned) {
      try {
        const result = await ctx.skill(".#diagnose-decision", {
          feedback: resistance.reason ?? "",
          evidence: resistance.evidence,
          decision,
          target_dir: resistance.skill_path,
        });
        let expectation;
        if (result.action === "repair") {
          const actual = result.at ? recordedValue(decision.result, result.at) : undefined;
          if (actual === undefined || Object.is(actual, result.expected)) {
            findings.push({ criterion, dropped: "the proposed assertion does not differ from the recorded result" });
            continue;
          }
          expectation = { at: result.at, actual, exact: result.expected, requirement: result.requirement };
        }
        finding = {
          summary: result.summary,
          cause: result.requirement,
          action: result.action,
          evidence: [resistance.evidence, decision.recorded.receipt_id],
          ...(expectation ? { expectation } : {}),
        };
      } catch (rejection) {
        if (rejection?.code !== "failed") throw rejection;
        findings.push({ criterion, dropped: rejection.message });
        continue;
      }
    }
    if (!finding && !decision) finding = approvalObservation(resistance, record, run.records);
    // What the person said is judged against its subject's runs: each with
    // how it ended and why, whose receipts a diagnosis may cite.
    const linked = decision ? [decision.recorded.receipt_id] : [];
    if (resistance.kind === "said") {
      for (const subject of resistance.subject?.runs ?? []) {
        const { run: summary } = await ctx.read((await ctx.tool("run.read", { run_id: subject.run })).run_read);
        subject.why = summary.why ?? null;
        if (subject.receipt_id) linked.push(subject.receipt_id);
      }
    }
    if (!finding) {
      const related = relevantContext(context, resistance.skill);
      ({ finding } = await ctx.skill(".#diagnose", {
        resistance, record, ...(invocation ? { invocation } : {}), ...(decision ? { decision } : {}),
        ...(related ? { workspace_context: related } : {}),
      }));
    }
    const related = relevantContext(context, resistance.skill);
    const contextualRefs = [...(related?.loops ?? []), ...(related?.memory ?? []), ...(related?.documents ?? [])].map(({ ref }) => ref);
    const result = kept(criterion, finding, run, [...linked, ...contextualRefs]);
    if (gap) result.gap = gap;
    if (result.observation) Object.assign(result.observation, {
      ...(invocation ? { invocation } : {}), ...(decision ?? {}),
      ...(finding.expectation ? { expectation: finding.expectation } : {}),
    });
    findings.push(result);
  }
  for (const [index, sampled] of survey.sampled.entries()) {
    const criterion = `sampled_${index + 1}`;
    const { purpose } = sampled;
    const trace = await recordOf(sampled.run);
    const run = challengeRun(sampled, trace);
    if (run.record) {
      const retained = [];
      for (const page of run.record) {
        retained.push(page.schema === "runx.artifact.v1"
          ? page
          : (await ctx.tool("artifact.store", { value: page })).artifact);
      }
      run.record = retained;
    }
    const { record, ...inline } = run;
    const related = relevantContext(context, sampled.skill);
    const input = related ? { workspace_context: related } : {};
    let { finding } = await ctx.skill(".#challenge", { purpose, run: inline, ...input });
    if (finding.met === null && record?.length) {
      ({ finding } = await ctx.skill(".#challenge-record", { purpose, run, gap: finding.summary, ...input }));
    }
    const contextualRefs = [...(related?.loops ?? []), ...(related?.memory ?? []), ...(related?.documents ?? [])].map(({ ref }) => ref);
    findings.push(kept(criterion, finding, trace, contextualRefs));
  }
  return { findings };
}

/**
 * One assessment per check, from what survey found and the findings judge
 * kept, as a runx.verdict.v1 whose subject is survey's window. A repair, a
 * resistance or a sampled run that didn't do what its purpose asks, is met
 * once its fix and case are proven and applied, or kept as an observation,
 * and a rule once AGENTS.md holds it; until then each is not_met, saying what
 * it lacks, a declined fix with the person's reason. A sampled run that did
 * what its purpose asks is met, and one with no finding kept is unresolved.
 */
export function assessments({ survey, findings, proposals = [], promoted = [], observed = [] }) {
  const observations = new Map(observed.filter((entry) => entry.handle && entry.criterion).map((entry) => [entry.criterion, entry.handle]));
  const written = new Set(promoted.map((rule) => rule.handle));
  const by = new Map(findings.map((entry) => [entry.criterion, entry]));
  const proposed = new Map(proposals.map((entry) => [entry.criterion, entry]));
  const where = (item) => `${item.stream}${item.step ? `#${item.step}` : ""}${item.index === undefined ? "" : `/${item.index}`}`;
  // A repair's answer: met once kept, otherwise what it lacks.
  const repaired = (id, evidence, entry, at) => {
    const proposal = proposed.get(id);
    if (proposal?.applied || observations.has(id)) return { id, verdict: "met", evidence };
    return {
      id,
      verdict: "not_met",
      evidence,
      failure: {
        expected: "a fix with a case that fails on the old revision and passes on the fix, or an observation with its sources",
        actual: proposal?.declined !== undefined
          ? `its fix was declined: ${proposal.declined ?? "no reason given"}`
          : proposal?.dropped
            ? `its fix was dropped: ${proposal.dropped}`
            : entry?.finding
              ? `diagnosed, and nothing kept yet: ${entry.finding.summary ?? ""}`.trim()
              : `no diagnosis kept: ${entry?.dropped ?? "none was made"}`,
        where: at,
      },
    };
  };
  const answers = [];
  for (const criterion of survey.criteria.criteria) {
    const { id } = criterion;
    if (id === "record_read") {
      answers.push(
        survey.read_to_end
          ? { id, verdict: "met", evidence: [] }
          : { id, verdict: "not_met", evidence: [], failure: { expected: "every run in the window read to its last event", actual: "the calls ran out first", where: survey.subject.ref } },
      );
      continue;
    }
    const [kind, ordinal] = [id.slice(0, id.lastIndexOf("_")), Number(id.slice(id.lastIndexOf("_") + 1)) - 1];
    const entry = by.get(id);
    if (kind === "resisted") {
      const item = survey.resistance[ordinal];
      answers.push(repaired(id, [item.evidence], entry, where(item)));
    } else if (kind === "unheld") {
      const rule = survey.unheld[ordinal];
      answers.push(
        written.has(rule.handle)
          ? { id, verdict: "met", evidence: [] }
          : { id, verdict: "not_met", evidence: [], failure: { expected: `AGENTS.md holds ${rule.handle}`, actual: "it isn't promoted", where: "AGENTS.md" } },
      );
    } else if (kind === "sampled") {
      const run = survey.sampled[ordinal];
      if (!entry?.finding) continue;
      answers.push(entry.finding.met === true ? { id, verdict: "met", evidence: entry.finding.evidence } : repaired(id, entry.finding.evidence, entry, `runx:run:${run.run}`));
    }
  }
  const verdict = answers.some((answer) => answer.verdict === "not_met")
    ? "not_met"
    : answers.length === survey.criteria.criteria.length && answers.every((answer) => answer.verdict === "met")
      ? "met"
      : "inconclusive";
  return {
    verdict: {
      schema: "runx.verdict.v1",
      verdict,
      subject: survey.subject,
      criteria_set: { ref: "runx/reflect", revision: survey.criteria.revision },
      assessments: answers,
    },
  };
}

/**
 * What needs repair, one entry per check: each resistance whose diagnosis
 * was kept, and each sampled success its purpose-only reader found didn't do
 * what its purpose asks, citing the run. A wrong result is repaired as a
 * failure is, so a run that succeeded at the wrong thing is kept and fixed
 * the same way.
 */
export function repairsOf(survey, findings) {
  const repairs = [];
  for (const entry of findings) {
    if (!entry.finding) continue;
    const [kind, ordinal] = [entry.criterion.slice(0, entry.criterion.lastIndexOf("_")), Number(entry.criterion.slice(entry.criterion.lastIndexOf("_") + 1)) - 1];
    if (kind === "resisted") repairs.push({ criterion: entry.criterion, item: survey.resistance[ordinal], finding: entry.finding, observation: entry.observation });
    if (kind === "sampled" && entry.finding.met === false) {
      const run = survey.sampled[ordinal];
      repairs.push({
        criterion: entry.criterion,
        item: { kind: "wrong_result", run: run.run, skill: run.skill, skill_path: run.skill_path, stream: run.run, date: run.date, reason: entry.finding.summary, evidence: run.evidence },
        finding: entry.finding,
        observation: entry.observation,
        replay_inputs: entry.replay_inputs,
      });
    }
  }
  return repairs;
}

/** Bind and prove each proposed repair against its exact package base. Retain
 * the author's change through refusals and ask the person only about proven bytes. */
export async function propose(ctx, { survey, findings }) {
  const proposals = [];
  const digest = async (value) => (await ctx.tool("data.digest", { value })).digest_result.digest;
  // Whether the workspace holds the directory at `path`, from listings of
  // each directory above it, which a path that isn't there never fails.
  const holds = async (path) => {
    let parent = ".";
    for (const segment of path.split("/")) {
      const listed = await ctx.read((await ctx.tool("fs.list", { path: parent, depth: 1, max_entries: 5000 })).file_list);
      const child = parent === "." ? segment : `${parent}/${segment}`;
      if (!listed.entries.some((entry) => entry.kind === "directory" && entry.path === child)) return false;
      parent = child;
    }
    return true;
  };
  repair: for (const { criterion, item, finding, observation, replay_inputs } of repairsOf(survey, findings)) {
    if (finding.action === "observe") continue;
    // Reflection never changes its own package, its checks or its cases.
    if (item.skill === SELF) {
      proposals.push({ criterion, target_dir: null, dropped: "reflection never changes its own package" });
      continue;
    }
    // Only the workspace's own package is changed here; the fix for one runx
    // installed or bundles, or one outside the workspace, is kept for its
    // owner as the repair's observation.
    // An installed package is fixed in the person's own copy of it, which
    // runx runs in its place, once they've made one: a copy pins its version,
    // so reflection never makes one itself.
    const owner = ownerOf(item.skill_path);
    const copied = owner.copy !== undefined && (await holds(owner.copy));
    if (!owner.owned && !copied) {
      proposals.push({ criterion, target_dir: null, dropped: owner.why });
      continue;
    }
    const target_dir = owner.owned ? owner.target_dir : owner.copy;
    // Facts only, never a model's words, so a change the person declined is
    // the same change however its cause is put.
    const key = (await digest({ target_dir, kind: item.kind, evidence: item.evidence })).slice(7);
    const declined = (await ctx.read((await ctx.operation("store/key.inspect", { stream: DECLINES, key }))?.provider_operation))?.result;
    if ((declined?.version ?? 0) > 0) {
      proposals.push({ criterion, target_dir, declined: declined.last_event?.data?.reason ?? null, again: false });
      continue;
    }
    const recorded = owner.owned && replay_inputs && item.kind === "wrong_result"
      ? { run_id: item.run, receipt_id: item.evidence }
      : undefined;
    const testOutput = finding.cause ?? finding.summary;
    let correction;
    for (let attempt = 0; attempt < 2; attempt += 1) {
      let draft;
      try {
        draft = await ctx.skill("runx/skill-lab#draft", {
          objective: item.kind.startsWith("declined_")
            ? `Fix the ${item.skill} decision behind the declined proposal. Preserve the approval boundary.`
            : item.kind === "said"
              ? `Change ${item.skill} as the person asked: ${finding.summary}`
              : `Fix ${item.skill}: ${finding.summary}`,
          target_dir,
          receipt_id: item.evidence,
          receipt_summary: item.kind === "said"
            ? `the person said about ${item.about}: "${item.said}"`
            : `${item.kind} at ${item.stream}${item.step ? `#${item.step}` : ""}${item.reason ? `: ${item.reason}` : ""}`,
          evidence: { ...(observation ?? {}), ...(recorded ? { recorded } : {}), ...(correction ? { correction } : {}) },
          test_output: testOutput,
        });
      } catch (rejection) {
        // Retain a failed author turn as an observation.
        if (rejection?.code !== "failed") throw rejection;
        const reason = rejection.message ?? "no reason given";
        proposals.push({ criterion, target_dir, dropped: `the draft failed: ${reason}` });
        continue repair;
      }
      const authored = await ctx.read(draft.change_draft);
      if (authored.decision !== "write") {
        proposals.push({ criterion, target_dir, dropped: `the author returned ${authored.decision}: ${authored.summary}` });
        continue repair;
      }
      let bundle;
      let validation;
      let retained;
      try {
        const bound = await ctx.tool("runx.skill.bind", {
          mode: "improve",
          authoring_context: await ctx.read(draft.authoring_context),
          reproduction: await ctx.read(draft.reproduction),
          change_draft: authored,
        });
        bundle = await ctx.read(bound.change_bundle);
        retained = (await ctx.tool("runx.skill.prove", { target_dir, change_bundle: bundle })).proof;
        validation = await ctx.read(retained);
      } catch (rejection) {
        if (rejection?.code !== "failed") throw rejection;
        const reason = rejection.message ?? "no reason given";
        if (attempt === 0 && !bundle) {
          correction = { candidate: authored, rejection: reason };
          continue;
        }
        proposals.push({ criterion, target_dir, dropped: reason });
        continue repair;
      }
      const { cases, before, after, passed } = validation;
      const proof = { before, after, passed };
      if (!validation.proven) {
        if (attempt === 0) {
          correction = {
            candidate: authored,
            rejection: validation.reason,
            before: { test: validation.before_report },
            after: { test: validation.after_report },
            ...(retained?.schema === "runx.artifact.v1" ? { report: retained } : {}),
          };
          continue;
        }
        proposals.push({ criterion, target_dir, dropped: validation.reason, proof });
        continue repair;
      }
      try {
        const result = await ctx.tool("runx.skill.apply", { target_dir, mode: "improve", change_bundle: bundle });
        proposals.push({ criterion, target_dir, applied: await ctx.read(result.apply_result), cases, proof });
      } catch (rejection) {
        if (rejection?.code !== "declined") throw rejection;
        // A declined call's message is the person's reason.
        const reason = rejection.message ?? null;
        await ctx.operation(
          "store/events.append",
          { stream: DECLINES, key, expected_version: 0, type: "proposal.declined", data: { target_dir, evidence: item.evidence, summary: finding.summary, reason } },
          { idempotency_key: `decline:${key}` },
        );
        proposals.push({ criterion, target_dir, declined: reason, again: false, cases, proof });
      }
      break;
    }
  }
  return { proposals };
}

/** How many bytes a text is in UTF-8: the worker has no TextEncoder. */
function utf8Bytes(text) {
  let bytes = 0;
  for (const character of text) {
    const point = character.codePointAt(0);
    bytes += point < 0x80 ? 1 : point < 0x800 ? 2 : point < 0x10000 ? 3 : 4;
  }
  return bytes;
}

/** The heading a promoted rule goes under in the instruction file. */
export const RULES_HEADING = "## Rules";
/** An instruction file reaches a turn whole up to this bound (agent_invocation/profiles.rs). */
const INSTRUCTIONS_BOUND = 128 * 1024;

/**
 * The instruction file with each rule's line added at the end of its
 * Rules section, which it opens when there's none: the person's exact
 * words, then their date and handle, so the repository holds the rule and a
 * later survey reads it held at HEAD.
 */
export function withRules(current, rules) {
  const lines = rules.map(ruleLine);
  if (lines.length === 0) return current;
  const text = current.endsWith("\n") || current === "" ? current : `${current}\n`;
  const at = text.split("\n").findIndex((line) => line.trim() === RULES_HEADING);
  if (at < 0) return `${text}${text === "" ? "" : "\n"}${RULES_HEADING}\n\n${lines.join("\n")}\n`;
  const all = text.split("\n");
  let end = all.findIndex((line, index) => index > at && /^#{1,2} /.test(line));
  if (end < 0) end = all.length;
  while (end > at + 1 && all[end - 1].trim() === "") end -= 1;
  return [...all.slice(0, end), ...lines, ...all.slice(end)].join("\n").replace(/\n*$/, "\n");
}

/**
 * Promote each standing rule the repository doesn't hold: its exact words
 * into AGENTS.md under its Rules heading, with its date and handle, written
 * under effects: ask so the person approves the exact file. A write that
 * would take the file past what reaches a turn whole is refused, and the
 * rules go elsewhere. Reflection never commits: the person does, and the
 * next survey reads the rule held at HEAD.
 */
export async function promote(ctx, { survey }) {
  if (survey.unheld.length === 0) return { promotion: { promoted: [] } };
  let current = "";
  let expected_digest;
  try {
    const read = await ctx.read((await ctx.tool("fs.read", { path: INSTRUCTIONS, line_count: 100000, max_bytes: INSTRUCTIONS_BOUND + 1 })).file_read);
    if (read.truncated) return { promotion: { promoted: [], refused: `${INSTRUCTIONS} is past ${INSTRUCTIONS_BOUND} bytes already, so no rule is added to it` } };
    current = read.contents;
    expected_digest = read.content_digest;
  } catch (rejection) {
    if (rejection?.code !== "failed") throw rejection;
  }
  const rules = survey.unheld.filter((rule) => !current.includes(rule.handle));
  const next = withRules(current, rules);
  if (utf8Bytes(next) > INSTRUCTIONS_BOUND) {
    return { promotion: { promoted: [], refused: `promoting would take ${INSTRUCTIONS} past ${INSTRUCTIONS_BOUND} bytes, so these rules go elsewhere` } };
  }
  if (rules.length > 0) {
    try {
      await ctx.tool("fs.write", { path: INSTRUCTIONS, contents: next, ...(expected_digest ? { expected_digest } : { create: true }) });
    } catch (rejection) {
      if (rejection?.code !== "declined") throw rejection;
      return { promotion: { promoted: [], declined: rejection.message ?? null } };
    }
  }
  return { promotion: { promoted: survey.unheld.map(({ handle, text, date }) => ({ handle, text, date })) } };
}

/** How many causes a reader's mark keeps an observation of, the latest seen kept. */
const OBSERVED = 100;

/**
 * Keep each cause a repair met as one observation on the workspace's
 * observed stream, under a subject that is the cause's own (its signature's
 * digest), so a cause is one entry kept current, never one a run: what it
 * is, how often across how many windows, and when it was last seen, its
 * evidence as its sources. A cause an earlier window kept that this one no
 * longer sees is ended once, its last version good until it was last seen,
 * so the index leaves it out. A cause the person disabled stays disabled.
 */
export async function observationPlan(ctx, { survey, findings }) {
  const seen = remembered(survey.mark.seen ?? {}, survey.patterns ?? []);
  const kept = survey.mark.observed ?? {};
  const still = new Set((survey.patterns ?? []).map((pattern) => pattern.signature));
  const changes = [];
  const causes = new Map();
  for (const { criterion, item, finding } of repairsOf(survey, findings)) {
    const signature = signatureOf(item);
    if (!causes.has(signature)) {
      const subject = `reflect/cause/${(await ctx.tool("data.digest", { value: { cause: signature } })).digest_result.digest.slice(7, 23)}`;
      const times = seen[signature] ?? { count: 1, windows: 1, first: item.date, last: item.date };
      const summary = `${item.skill}: ${finding.summary}`.replace(/\s+/g, " ").slice(0, 120);
      const text = `${item.skill}: ${finding.summary}${finding.cause ? ` ${finding.cause}` : ""} Seen ${counted(times.count, "time")} in ${counted(times.windows, "window")}, from ${times.first} to ${times.last}.`.slice(0, 4000);
      const sources = finding.evidence.slice(0, 16);
      const change = { signature, criteria: [], reason: finding.cause ?? finding.summary,
        inputs: { level: "workspace", subject, text, summary, date: times.last, sources } };
      causes.set(signature, change);
      changes.push(change);
    }
    causes.get(signature).criteria.push(criterion);
  }
  for (const [signature, prior] of Object.entries(kept)) {
    if (causes.has(signature) || still.has(signature)) continue;
    changes.push({ signature, ended: true, reason: "This review window has no recurrence. End the entry at its last observed date.",
      inputs: { level: "workspace", subject: prior.subject, text: `${prior.text} It hasn't been seen since.`.slice(0, 4000),
        summary: prior.summary, date: prior.last, valid_until: prior.last, sources: prior.sources } });
  }
  // What each run sent a person, kept under them, so a turn asked about
  // them finds it by their address. Those past a window's room are
  // unwritten, and the next window writes them first.
  const { histories, touched } = historiesOf(survey.mark.histories ?? {}, survey.sent ?? [], survey.mark.unwritten ?? []);
  for (const to of touched.slice(0, HISTORIES_WRITTEN)) {
    changes.push({ to, reason: "Keep the recorded messages for later questions about this person.", inputs: historyEntry(to, histories[to]) });
  }
  return { plan: { changes, histories, unwritten: touched.slice(HISTORIES_WRITTEN) } };
}

export async function observe(ctx, { plan }) {
  const observed = [];
  const people = [];
  for (const change of plan.changes) {
    const result = await ctx.skill("runx/memory#observe", { ...change.inputs, review: { mode: "approve", rationale: change.reason } });
    const outcome = result.disabled ? { disabled: true } : result.handle ? { handle: result.handle } : { status: result.status };
    if (change.to) people.push({ to: change.to, ...outcome });
    else if (change.ended) observed.push({ signature: change.signature, ended: Boolean(outcome.handle), ...outcome });
    else {
      const { subject, text, summary, date: last, sources } = change.inputs;
      for (const criterion of change.criteria) {
        observed.push({ criterion, signature: change.signature, ...outcome,
          ...(outcome.handle ? { kept: { subject, text, summary, last, sources } } : {}) });
      }
    }
  }
  return { observed, histories: plan.histories, unwritten: plan.unwritten, people };
}

export async function previewObservations(ctx, { plan }) {
  const proposals = [];
  for (const change of plan.changes) {
    const read = await ctx.skill("runx/memory#observe", { ...change.inputs, review: { mode: "preview", rationale: change.reason } });
    if (read.proposal) proposals.push({ subject: change.inputs.subject, input: change.inputs, proposal: read.proposal });
  }
  return { proposals };
}

// A pending Reflect run holds the exact survey it was about to process.
export async function recordedWindow(ctx, { run_id }) {
  const survey = await recordedOutput(ctx, run_id, "reflect", "survey");
  if (!survey.subject?.ref?.startsWith("runx/reflect/window/")) throw new Error("The run has no Reflect survey.");
  return { survey };
}

async function recordedOutput(ctx, run_id, method, step, sealed = false) {
  let after;
  for (let pageNo = 0; pageNo < 24; pageNo += 1) {
    const { run_read } = await ctx.tool("run.read", { run_id, ...(after ? { after } : {}) });
    const page = await ctx.read(run_read);
    if (page.run.skill !== "reflect" || page.run.method !== method || (sealed && page.run.outcome !== "completed")) {
      throw new Error(`Select a Reflect ${method} run${sealed ? " that completed" : ""}.`);
    }
    const recorded = page.events.find(({ stream, event }) => stream === run_id && event.kind === "step" &&
      event.step_id === step && event.succeeded);
    if (recorded) return recorded.event.output;
    if (!page.more) break;
    after = page.cursor;
  }
  throw new Error(`The Reflect run did not record ${step}.`);
}

export async function selectedObservation(ctx, { run_id, subject }) {
  const { proposals } = await recordedOutput(ctx, run_id, "review-memory", "preview", true);
  const change = proposals.find((candidate) => candidate.subject === subject);
  if (!change) throw new Error("This subject has no change in that review.");
  return { observation: await ctx.skill("runx/memory#observe", {
    ...change.input,
    review: { mode: "approve", rationale: change.proposal.rationale, expected_version: change.proposal.expected_version },
  }) };
}

export function checkpointProposal({ reader, version, current, data }) {
  if ((current?.version ?? 0) !== version) throw new Error("The checkpoint moved while this window was being reviewed.");
  const before = current?.last_event ? JSON.stringify(current.last_event.data, null, 2).split("\n") : [];
  const after = JSON.stringify(data, null, 2).split("\n");
  const diff = [`@@ -${before.length ? 1 : 0},${before.length} +1,${after.length} @@`,
    ...before.map((line) => `-${line}`), ...after.map((line) => `+${line}`)].join("\n");
  return { preview: {
    title: `Advance the ${reader} checkpoint`,
    rationale: `Record the window reviewed through ${data.through}. ${counted(data.open.length, "run")} will still need review.`,
    expected_version: version, files: [{ path: `marks/${reader}`, diff }],
  }, key: `mark:${reader}@${version}` };
}

export function checkpointResult({ checkpoint }) {
  return { checkpoint };
}

/**
 * The causes a reader's mark keeps an observation of once a window is kept:
 * each one this window wrote, as it wrote it, and each earlier one it
 * neither wrote nor ended, the latest `OBSERVED` of them.
 */
export function stillObserved(kept = {}, observed = []) {
  const next = { ...kept };
  for (const entry of observed) {
    if (entry.ended || entry.disabled) delete next[entry.signature];
    else if (entry.kept) next[entry.signature] = entry.kept;
  }
  return Object.fromEntries(
    Object.entries(next)
      .sort(([, left], [, right]) => (left.last < right.last ? 1 : left.last > right.last ? -1 : 0))
      .slice(0, OBSERVED),
  );
}

/**
 * Close what the repository holds now and move the mark. Each rule AGENTS.md
 * holds at HEAD is closed through runx/memory#disable, whose own gate asks
 * the person, its reason naming the commit. A close the person declines is
 * kept in the declines stream, keyed by the rule's handle alone, so a later
 * run doesn't ask again until the rule changes. Reflection never keeps or
 * corrects a person's words. Then the mark moves past the window the verdict
 * covers, at the version survey read, so a concurrent reflection's move wins
 * and this one says it lost.
 */
export async function keep(ctx, { reader, survey, proposals = [], promotion = null, observed = [], histories, unwritten, verdict, report = null }) {
  const closed = [];
  for (const rule of survey.held) {
    const key = (await ctx.tool("data.digest", { value: { close: rule.handle } })).digest_result.digest.slice(7);
    const declined = (await ctx.read((await ctx.operation("store/key.inspect", { stream: DECLINES, key }))?.provider_operation))?.result;
    if ((declined?.version ?? 0) > 0) {
      closed.push({ handle: rule.handle, declined: declined.last_event?.data?.reason ?? null, again: false });
      continue;
    }
    const reason = `Held by ${INSTRUCTIONS} at ${survey.head}, so the repository holds it.`;
    try {
      const disabled = await ctx.skill("runx/memory#disable", { handle: rule.handle, reason });
      closed.push({ handle: rule.handle, reason, closed: disabled.handle });
    } catch (rejection) {
      if (rejection?.code !== "declined") throw rejection;
      // A declined call's message is the person's reason.
      const why = rejection.message ?? null;
      await ctx.operation(
        "store/events.append",
        { stream: DECLINES, key, expected_version: 0, type: "close.declined", data: { handle: rule.handle, reason: why } },
        { idempotency_key: `decline:${key}` },
      );
      closed.push({ handle: rule.handle, reason, declined: why, again: false });
    }
  }
  const { through, at_through, version } = survey.mark;
  const assessed = new Map((verdict?.assessments ?? []).map((answer) => [answer.id, answer.verdict]));
  const unresolved = [...new Set([
    ...survey.resistance.filter((_, index) => assessed.get(`resisted_${index + 1}`) !== "met").map((item) => item.run),
    ...survey.sampled.filter((_, index) => assessed.get(`sampled_${index + 1}`) !== "met").map((item) => item.run),
  ])];
  const open = [...new Set([...survey.mark.open, ...unresolved])].sort();
  // The mark remembers each cause it has seen, so the next window can say
  // what came back, and the headline this one told, to see if it held.
  const seen = remembered(survey.mark.seen ?? {}, survey.patterns ?? []);
  // And each cause it keeps an observation of, so the next window ends one
  // it no longer sees.
  const causes = stillObserved(survey.mark.observed ?? {}, observed);
  const date = (through ?? "").slice(0, 10);
  const reported = report?.headline ? { date, headline: report.headline } : survey.mark.reported;
  let mark;
  try {
    const data = { through, at_through, open, seen, observed: causes, histories: histories ?? survey.mark.histories ?? {}, unwritten: unwritten ?? survey.mark.unwritten ?? [], ...(reported ? { reported } : {}) };
    const approved = await ctx.skill(".#checkpoint", { reader, version, data });
    const answer = approved.checkpoint;
    mark = ["committed", "replayed"].includes(answer?.status)
      ? { moved: true, version: answer.version, through }
      : { moved: false, reason: `the mark's append answered ${answer?.status ?? "nothing"}` };
  } catch (rejection) {
    if (!["failed", "refused", "declined"].includes(rejection?.code)) throw rejection;
    mark = { moved: false, reason: rejection.message ?? null };
  }
  // A rule whose handle the file holds under other words stays active, and
  // the person sees both: the rule as they said it, and what the file says.
  const edited = (survey.edited ?? []).map(({ handle, text, wording }) => ({ handle, said: text, file_says: wording }));
  return { kept: { closed, edited, mark }, loop: windowNotice({ survey, proposals, promotion, observed, closed, unresolved, verdict, report }) };
}

/**
 * What the report's turn is given: what code found, grouped by cause, each
 * with what was done about it and its evidence, never the raw record. The
 * report may cite only evidence this holds.
 */
export function reportFacts({ survey, findings = [], proposals = [], promotion = null, observed = [] }) {
  const by = new Map(findings.map((entry) => [entry.criterion, entry]));
  const proposed = new Map(proposals.map((entry) => [entry.criterion, entry]));
  const kept = new Set(observed.filter((entry) => entry.handle && entry.criterion).map((entry) => entry.criterion));
  const outcome = (criterion) => {
    const proposal = proposed.get(criterion);
    if (proposal?.applied) return "a fix was proven by its case and applied";
    if (proposal?.declined !== undefined) return `a fix was declined: ${proposal.declined ?? "no reason given"}`;
    if (kept.has(criterion)) return "kept as an observation";
    if (proposal?.dropped) return `no fix: ${proposal.dropped}`;
    if (by.get(criterion)?.dropped) return `no diagnosis kept: ${by.get(criterion).dropped}`;
    return "nothing kept yet";
  };
  const items = survey.resistance.map((item, index) => ({ item, criterion: `resisted_${index + 1}` }));
  const patterns = (survey.patterns ?? []).slice(0, 12).map((pattern) => {
    const members = items.filter(({ item }) => signatureOf(item) === pattern.signature);
    return {
      kind: pattern.kind,
      skill: pattern.skill,
      example: pattern.reason,
      count: pattern.count,
      runs: pattern.runs,
      first: pattern.first,
      last: pattern.last,
      before: pattern.before,
      cause: members.map(({ criterion }) => by.get(criterion)?.finding?.summary).find(Boolean) ?? null,
      outcome: members[0] ? outcome(members[0].criterion) : "nothing kept yet",
      evidence: [pattern.evidence],
    };
  });
  const said = items
    .filter(({ item }) => item.kind === "said")
    .map(({ item, criterion }) => ({
      about: item.about,
      said: item.said,
      date: item.date,
      skill: item.skill,
      subject_runs: (item.subject?.runs ?? []).map(({ run, outcome: ended, why, created_at }) => ({ run, outcome: ended, why: why ?? null, created_at })),
      finding: by.get(criterion)?.finding?.summary ?? null,
      outcome: outcome(criterion),
      evidence: [item.evidence, ...(item.subject?.runs ?? []).map((run) => run.receipt_id).filter(Boolean)],
    }));
  const checked = survey.sampled.flatMap((run, index) => {
    const entry = by.get(`sampled_${index + 1}`);
    if (entry?.finding?.met !== false) return [];
    return [{ skill: run.skill, method: run.method, purpose: run.purpose, met: false, summary: entry.finding.summary, evidence: [run.evidence] }];
  });
  return {
    window: { runs: survey.runs ?? 0, through: survey.mark?.through ?? null, read_to_end: survey.read_to_end !== false, gone: (survey.gone ?? []).length },
    previously: survey.mark?.reported ?? null,
    patterns,
    said,
    checked,
    rules: (promotion?.promoted ?? []).map((rule) => rule.text),
  };
}

/**
 * The reflection the person reads: a fresh turn writes it from what code
 * found, and only what it cites holds up. A section citing nothing, or what
 * the reflection doesn't hold, is dropped and says why; with none left, there
 * is no report, only the notice code writes. A window with nothing to say
 * asks no model.
 */
export async function report(ctx, inputs) {
  const facts = reportFacts(inputs);
  if (facts.patterns.length === 0 && facts.said.length === 0 && facts.checked.length === 0) {
    return { report: { quiet: true } };
  }
  const allowed = new Set([
    ...facts.patterns.flatMap((pattern) => pattern.evidence),
    ...facts.said.flatMap((entry) => entry.evidence),
    ...facts.checked.flatMap((entry) => entry.evidence),
  ].filter(Boolean));
  let written;
  try {
    written = await ctx.skill(".#write-report", { facts });
  } catch (rejection) {
    if (rejection?.code !== "failed") throw rejection;
    return { report: { unavailable: rejection.message ?? "the report's turn failed" } };
  }
  const sections = [];
  const dropped = [];
  for (const section of written.sections ?? []) {
    const evidence = Array.isArray(section.evidence) ? section.evidence : [];
    const unknown = evidence.filter((ref) => !allowed.has(ref));
    if (evidence.length === 0) dropped.push({ title: section.title, why: "it cites no evidence" });
    else if (unknown.length > 0) dropped.push({ title: section.title, why: `it cites what the reflection doesn't hold: ${unknown.join(", ")}` });
    else sections.push({ title: section.title, body: section.body, evidence });
  }
  if (sections.length === 0) {
    return { report: { unavailable: "none of what the report said cited what the reflection holds", dropped } };
  }
  return { report: { headline: written.headline.trim(), sections, ...(dropped.length > 0 ? { dropped } : {}) } };
}

function counted(count, one, many = `${one}s`) {
  return `${count} ${count === 1 ? one : many}`;
}

/**
 * What a reflection tells its loop, rendered in code: what the window read,
 * what resisted and what was wrong, what was proven and applied, declined or
 * kept only as an observation, and the rules promoted and closed.
 */
export function windowNotice({ survey, proposals, promotion, observed, closed, unresolved = [], verdict, report = null }) {
  const applied = proposals.filter((proposal) => proposal.applied).length;
  const declined = proposals.filter((proposal) => proposal.declined !== undefined).length;
  const promoted = promotion?.promoted?.length ?? 0;
  const closes = closed.filter((rule) => rule.closed).length;
  const sampled = (survey.sampled ?? []).length;
  // One observation a cause, however many of its repairs met it.
  const kept = new Set(observed.filter((entry) => entry.handle && !entry.ended).map((entry) => entry.signature)).size;
  const ended = observed.filter((entry) => entry.ended && entry.handle).length;
  const parts = [
    `Reflected on ${counted(survey.runs ?? 0, "run")}: ${counted((survey.resistance ?? []).length, "thing", "things")} resisted, and ${counted(sampled, "success", "successes")} checked against its skill's purpose.`,
    `${counted(applied, "fix", "fixes")} proven by ${applied === 1 ? "its case" : "their cases"} and applied, ${declined} declined, ${counted(kept, "observation")} kept${ended > 0 ? `, ${counted(ended, "cause")} no longer seen ended` : ""}.`,
  ];
  if (promoted > 0 || closes > 0) parts.push(`${counted(promoted, "rule")} written into ${INSTRUCTIONS}, ${closes} closed in memory.`);
  if (survey.read_to_end === false) parts.push("The window was cut short, and the next reflection goes on from where this one stopped.");
  const gone = survey.gone ?? [];
  if (gone.length > 0) parts.push(`${counted(gone.length, "run")} still owed ${gone.length === 1 ? "has" : "have"} no record in this workspace any more, so ${gone.length === 1 ? "it's" : "they're"} owed no longer: ${gone.map((entry) => entry.run_id).join(", ")}.`);
  if (unresolved.length > 0) {
    parts.push(`${counted(unresolved.length, "run")} still ${unresolved.length === 1 ? "needs" : "need"} reflection.`);
    for (const answer of verdict?.assessments ?? []) {
      if (answer.verdict !== "met" && answer.failure?.actual) parts.push(answer.failure.actual);
    }
  }
  // The report's headline leads, what code counted under it; without a
  // report the counts are the notice.
  const text = report?.headline ? `${report.headline}\n${parts.join(" ")}` : parts.join(" ");
  const changed = applied + promoted + closes + kept + ended > 0 || Boolean(report?.headline);
  const newDecline = proposals.some((proposal) => proposal.declined !== undefined && proposal.again !== false);
  const needsAttention = newDecline || survey.read_to_end === false || gone.length > 0 || unresolved.length > 0;
  return { changed, notices: changed || needsAttention ? [{ text }] : [] };
}
