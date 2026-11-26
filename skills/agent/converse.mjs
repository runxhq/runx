// The conversation's turn, as its loop reads it: the reply, and what the
// person said about how something here should work. What it did in the
// workspace it did as it went, through runx's own commands. A heard item is
// kept only where what they said now holds its exact words, so reflection
// learns from their words, never from a model's paraphrase; one their
// message doesn't hold is returned as unquoted, with why.

const plain = (text) => String(text ?? "").replace(/\s+/g, " ").trim().toLowerCase();

/** The person's messages this wake took, in their words. */
function said(ctx) {
  return (ctx.context?.current ?? [])
    .filter((entry) => entry?.type === "runx.loop.message")
    .flatMap((entry) => entry.data?.messages ?? [])
    .filter((message) => typeof message?.text === "string")
    .map((message) => ({ text: message.text, about: message.about ?? null }));
}

// The reply is published here. Keep the model's evidence and tool results
// intact, and render only the machine references in the person's reply.
const requestKinds = {
  run: /\b(?:run|exact) (?:identifiers?|ids?)\b/i,
  address: /\b(?:(?:runx|(?:run|loop|receipt)(?:'s)?|exact) (?:links?|address(?:es)?|urls?)|(?:link|address|url) (?:to|for|of) (?:the |that )?(?:run|loop|receipt))\b/i,
  receipt: /\b(?:receipt (?:ids?|identifiers?)|(?:output |file )?(?:hash(?:es)?|digests?))\b/i,
  time: /\b(?:timestamps?|iso(?:[- ]?8601)? (?:times?|dates?)|exact (?:times?|dates?))\b/i,
};
const exactReferences = /\b(?:exact|raw|technical) (?:refs?|references?)\b/i;
const requestedKinds = Object.values(requestKinds);
const request = /\b(?:give|show|include|provide|list|return|paste|tell me|what(?:'s| (?:is|are|was|were))|which|i (?:need|want))\b/i;
const omit = /\b(?:don't|do not|without|no|omit|skip|exclude|leave out)\b/i;

function wantedReferences(message) {
  const wanted = new Set();
  const text = message.replace(/`[^`]*`/g, "");
  for (const clause of text.split(/[;.!?\n]|\bbut\b/i)) {
    const kinds = Object.entries(requestKinds).filter(([, pattern]) => pattern.test(clause)).map(([kind]) => kind);
    if (exactReferences.test(clause)) kinds.push(...Object.keys(requestKinds));
    if (omit.test(clause)) {
      for (const kind of kinds) wanted.delete(kind);
    } else if (request.test(clause) || [exactReferences, ...requestedKinds].some((pattern) => clause.trimStart().search(pattern) === 0)) {
      for (const kind of kinds) wanted.add(kind);
    }
  }
  return wanted;
}

const runId = "run_[a-z0-9-]*_[0-9a-f]{24}";
const address = "runx:(?://)?[a-z0-9_./:@%~+#?&={}\\-]*[a-z0-9_/@%~+#?&=}\\-]";
const receipt = "sha256:[0-9a-f]{64}";
const timestamp = "\\d{4}-\\d{2}-\\d{2}T\\d{2}:\\d{2}:\\d{2}(?:\\.\\d+)?(?:Z|[+-]\\d{2}:\\d{2})";
const ref = `(?:${address}|${runId}|${receipt}|${timestamp})`;
const referenceText = new RegExp(ref, "i");
const runReference = new RegExp(runId, "i");
const referenceNoun = "((?:\\bthe +)?(?:run(?: +(?:id|identifier))?|receipt(?: +(?:id|identifier|digest))?|(?:output +|file +)?digest)[:= ]+)?";
const references = new RegExp(`\\[([^\\]\\n]+)\\]\\((${ref})\\)|` +
  `[ \\t]*\\(\\s*` + "`?" + `(${ref})` + "`?" + `\\s*\\)|` +
  referenceNoun + "(?:`(" + ref + ")`|(?<![\\w:/])(" + ref + ")(?![\\w]))", "gi");
const months = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

function ordinaryTime(value) {
  const time = new Date(value);
  if (!Number.isFinite(time.getTime())) return "the recorded time";
  const clock = time.toISOString().slice(11, 16);
  return `${clock} UTC on ${time.getUTCDate()} ${months[time.getUTCMonth()]} ${time.getUTCFullYear()}`;
}

function renderReply(ctx, reply, message) {
  const wanted = wantedReferences(message);
  const names = new Map();
  for (const { type, data } of ctx.context?.current ?? []) {
    if (type !== "runx.loop.about" || !data?.loop) continue;
    const name = data.loop;
    const last = data.view?.summary?.last?.run;
    if (last) names.set(last, `the latest ${name} run`);
    for (const { run } of data.view?.wakes ?? []) {
      if (run !== last) names.set(run, `a recorded ${name} run`);
    }
    if (data.view?.workspace) names.set(`runx://loops/${data.view.workspace}/${name}`, `the ${name} loop`);
  }

  return reply.replace(references, (match, label, link, aside, noun, code, bare) => {
    const value = link ?? aside ?? code ?? bare;
    const lower = value.toLowerCase();
    const kind = lower.startsWith("runx:") ? "address" :
      lower.startsWith("run_") ? "run" : lower.startsWith("sha256:") ? "receipt" : "time";
    if (wanted.has(kind)) return match;
    const run = kind === "address" ? value.match(runReference)?.[0] : undefined;
    if (run && wanted.has("run")) return (noun ?? "") + "`" + run + "`";
    if (aside && kind === "run" && match.startsWith(" ")) return "";
    if (label && !referenceText.test(label) && /[a-z]{2}/i.test(label) && !/^(?:here|link|source)$/i.test(label)) {
      return label;
    }
    if (kind === "time") {
      const time = ordinaryTime(value);
      return aside ? (match.startsWith(" ") ? ` (${time})` : `(${time})`) : (noun ?? "") + time;
    }
    const name = kind === "receipt" ? "the recorded digest" :
      kind === "run" ? names.get(value) ?? "the recorded run" :
      run ? names.get(run) ?? "the run record" : names.get(value) ?? "the runx record";
    if (aside) return match.startsWith(" ") ? ` (${name})` : `(${name})`;
    const removesNoun = kind === "run" ? /\brun\b/i.test(noun ?? "") : /\b(?:receipt|digest)\b/i.test(noun ?? "");
    if (!removesNoun) return (noun ?? "") + name;
    return /^[A-Z]/.test(noun) ? name[0].toUpperCase() + name.slice(1) : name;
  });
}

/** The longest focus memory's index takes. */
const FOCUS = 512;

/** The levels a turn reads: where its run works, `place`, and where each
 * loop a message is about works, as its view says, so what was kept for
 * that loop is in view. A level naming every brand or project, `*`, names
 * no one stream, and is read by none. */
function levelsOf(ctx, place) {
  const about = new Set(said(ctx).map((message) => message.about).filter(Boolean));
  const levels = [...(Array.isArray(place) ? place : [])];
  for (const { type, data } of ctx.context?.current ?? []) {
    if (type !== "runx.loop.about" || !about.has(data?.loop)) continue;
    for (const level of data.view?.file?.reads_memory ?? []) {
      const name = level?.brand ?? level?.project;
      if (name !== "*") levels.push(level);
    }
  }
  const seen = new Set();
  return levels
    .filter((level) => {
      const key = `${level?.level}:${level?.brand ?? level?.project ?? ""}`;
      return !seen.has(key) && seen.add(key);
    })
    .slice(0, INDEX_LEVELS);
}

/** The most levels memory's index reads at once. */
const INDEX_LEVELS = 8;

/** Their memory for this turn: the index of what the run may read, the
 * entries that match what they said now first. */
export async function recall(ctx, { place } = {}) {
  // Memory's description of the workspace's documents is current before the
  // turn reads it: one pass, where one pass covers the workspace, which
  // takes under a second for one that hasn't changed. A larger workspace is
  // reflection's to keep current, and search reads its files where they are
  // either way. A run with no workspace, or no memory to write, describes
  // nothing, and the turn reads what memory holds.
  try {
    await ctx.skill("runx/memory#describe", { only_whole: true });
  } catch (error) {
    if (error?.code !== "failed" && error?.code !== "refused") throw error;
  }
  // What they said, with the loop each thing was said about.
  const focus = said(ctx).map((message) => (message.about ? `${message.text} (about ${message.about})` : message.text)).join(" / ").replace(/\s+/g, " ").trim().slice(0, FOCUS);
  const levels = levelsOf(ctx, place);
  const index = await ctx.skill("runx/memory#index", {
    ...(levels.length ? { levels } : {}),
    ...(focus ? { focus } : {}),
  });
  return { entries: await ctx.read(index.entries) };
}

export function answer(ctx, { turn }) {
  const messages = said(ctx);
  const heard = [];
  const unquoted = [];
  for (const item of turn.heard ?? []) {
    const words = plain(item.said);
    const message = words ? messages.find((candidate) => plain(candidate.text).includes(words)) : undefined;
    if (message) {
      heard.push({ about: item.about, said: item.said.trim(), ...(message.about ? { on: message.about } : {}) });
    } else {
      unquoted.push({ about: item.about, said: item.said, why: "the person's message doesn't hold these words" });
    }
  }
  return {
    loop: { reply: renderReply(ctx, turn.reply, messages.at(-1)?.text ?? "") },
    heard,
    ...(unquoted.length > 0 ? { unquoted } : {}),
  };
}
