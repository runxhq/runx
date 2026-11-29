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

/** The most bytes of UTF-8 memory's index takes as its focus. */
const FOCUS_BYTES = 512;

/** `text` cut to the whole characters that fit in `bytes` of UTF-8. */
function within(text, bytes) {
  let used = 0;
  let cut = "";
  for (const character of text) {
    const point = character.codePointAt(0);
    used += point <= 0x7f ? 1 : point <= 0x7ff ? 2 : point <= 0xffff ? 3 : 4;
    if (used > bytes) break;
    cut += character;
  }
  return cut;
}

/** The levels a turn reads: where its run works, `place`, and where each
 * loop a message is about works, as its view says, so what was kept for
 * that loop is in view. A level naming every brand or project, `*`, names
 * no one stream, and is read by none. */
function levelsOf(ctx, place) {
  const about = new Set(said(ctx).map((message) => message.about).filter(Boolean));
  const levels = [...(Array.isArray(place) ? place : [])];
  for (const { type, data } of ctx.context?.current ?? []) {
    if (type !== "runx.loop.about" || !about.has(data?.loop)) continue;
    for (const level of data.reads_memory ?? []) {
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
  // What they said, with the loop each thing was said about, as much as
  // the focus holds, cut between characters.
  const focus = within(said(ctx).map((message) => (message.about ? `${message.text} (about ${message.about})` : message.text)).join(" / ").replace(/\s+/g, " ").trim(), FOCUS_BYTES).trimEnd();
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
  // The reply is the turn's, as it wrote it: its task says to name runs and
  // loops in plain words, and exact ids only when the person asks for them.
  return {
    loop: { reply: turn.reply },
    heard,
    ...(unquoted.length > 0 ? { unquoted } : {}),
  };
}
