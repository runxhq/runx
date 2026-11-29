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

/** The longest focus memory's index takes. */
const FOCUS_BYTES = 512;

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
  const message = said(ctx).map(({ text, about }) => about ? `${text} (about ${about})` : text).join(" / ").replace(/\s+/g, " ").trim();
  let bytes = 0;
  let focus = "";
  for (const character of message) {
    const point = character.codePointAt(0);
    bytes += point <= 0x7f ? 1 : point <= 0x7ff ? 2 : point <= 0xffff ? 3 : 4;
    if (bytes > FOCUS_BYTES) break;
    focus += character;
  }
  focus = focus.trimEnd();
  if (!/[\p{L}\p{N}]/u.test(focus)) focus = "";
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
