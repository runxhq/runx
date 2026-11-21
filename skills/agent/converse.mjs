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
