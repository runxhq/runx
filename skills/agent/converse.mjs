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
const FOCUS = 512;

/** Their memory for this turn: the index of what the run may read, the
 * entries that match what they said now first. */
export async function recall(ctx) {
  // What they said, with the loop each thing was said about.
  const focus = said(ctx).map((message) => (message.about ? `${message.text} (about ${message.about})` : message.text)).join(" / ").replace(/\s+/g, " ").trim().slice(0, FOCUS);
  const index = await ctx.skill("runx/memory#index", {
    levels: [{ level: "personal" }, { level: "workspace" }],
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
    loop: { reply: turn.reply },
    heard,
    ...(unquoted.length > 0 ? { unquoted } : {}),
  };
}
