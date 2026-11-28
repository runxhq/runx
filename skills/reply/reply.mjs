// A reply is read, matched and assembled: the model says what a message asks
// and what answers each ask, and this code makes everything that is sent or
// held from the sender's own words. No sentence here is a model's.

/** What a thing the surface does takes from the message, as its reader is told. */
const TAKES = {
  address: "that person's address, copied from the message",
  url: "the web address, copied from the message",
};

/**
 * What the read is given of `does`, and the place in its answer where an ask
 * names one of them: the ids the surface declared, or none.
 */
export function given({ does = [] }) {
  const ids = does.map((thing) => thing.id);
  return {
    does: does.map(({ id, does: what, takes }) => ({
      id,
      does: what,
      ...(takes ? { takes: TAKES[takes] } : {}),
    })),
    calls_for: {
      type: ["string", "null"],
      ...(ids.length > 0 ? { enum: [...ids, null] } : {}),
      description: "The id of the one thing in `does` this ask calls for. Null when none is.",
    },
  };
}

/**
 * The read, settled. An ask whose words the message doesn't hold is dropped.
 * An ask that calls for something the surface does has it done, once what it
 * takes is there as its type. An ask a source answers is answered by it, and
 * one nothing answers is open: the person's. With the person's `answers`,
 * each bound to the asks it was given for, those asks are answered in their
 * words. A reply is the answers in the order asked, each source or answer
 * said once as it stands, and it exists only when no ask is open.
 */
export function settle({ message, sources = [], does = [], footer, asks = [], answers = [] }) {
  const text = message?.text ?? "";
  const known = new Map(sources.map((source) => [source.id, source]));
  const can = new Map(does.map((thing) => [thing.id, thing]));
  const settled = [];
  const unquoted = [];
  for (const ask of asks) {
    const quote = bound(text, ask?.quote);
    if (!quote) {
      unquoted.push({ quote: String(ask?.quote ?? ""), why: "The message doesn't hold these words." });
      continue;
    }
    const thing = can.get(ask.calls_for);
    if (thing) {
      const value = taken(thing.takes, ask.value, text);
      settled.push(
        value === undefined
          ? { quote, state: "open", calls_for: thing.id, why: `It names no ${thing.takes} the message holds.` }
          : { quote, state: "does", calls_for: thing.id, ...(value === null ? {} : { value }) },
      );
      continue;
    }
    const by = [...new Set((ask.answered_by ?? []).filter((id) => known.has(id)))];
    settled.push(by.length > 0 ? { quote, state: "answered", answered_by: by } : { quote, state: "open" });
  }
  return { reply_result: composed({ asks: settled, sources, answers, footer, unquoted }) };
}

/**
 * A read already settled, given the person's answers to its open asks. No
 * model reads anything here: an answer is bound to its asks by their words
 * as the read quoted them, and said as the person gave it.
 */
export function compose({ asks = [], sources = [], answers = [], footer }) {
  return { reply_result: composed({ asks, sources, answers, footer, unquoted: [] }) };
}

function composed({ asks, sources, answers, footer, unquoted }) {
  const known = new Map(sources.map((source) => [source.id, source]));
  const theirs = answers.filter((answer) => typeof answer?.text === "string" && answer.text.trim() !== "");
  const read = asks.map((ask) => {
    if (ask.state !== "open") return ask;
    const answer = theirs.findIndex((held) => (held.asks ?? []).includes(ask.quote));
    return answer < 0 ? ask : { quote: ask.quote, state: "answered", answer };
  });
  const open = read.filter((ask) => ask.state === "open");
  const answered = read.filter((ask) => ask.state === "answered");
  const done = read.filter((ask) => ask.state === "does");
  let reply = null;
  if (open.length === 0 && answered.length > 0) {
    const said = [];
    const used = { sources: [], answers: [] };
    for (const ask of answered) {
      if (ask.answer !== undefined) {
        if (used.answers.includes(ask.answer)) continue;
        used.answers.push(ask.answer);
        said.push(theirs[ask.answer].text.trim());
        continue;
      }
      for (const id of ask.answered_by) {
        if (used.sources.includes(id)) continue;
        used.sources.push(id);
        said.push(known.get(id).text.trim());
      }
    }
    const closing = typeof footer === "string" && footer.trim() !== "" ? [footer.trim()] : [];
    reply = { text: [...said, ...closing].join("\n\n"), sources: used.sources, answers: used.answers };
  }
  return {
    schema: "runx/reply.result.v1",
    outcome: open.length > 0 ? "held" : reply ? "reply" : "nothing",
    asks: read,
    open: open.map((ask) => ask.quote),
    does: done.map(({ quote, calls_for: id, value }) => ({ id, quote, ...(value === undefined ? {} : { value }) })),
    reply,
    unquoted,
  };
}

/**
 * What a thing takes, as its type: null when it takes nothing, the value
 * when it is one the message itself holds, undefined when it isn't. An
 * address has one `@` and no space, a web address begins `http://` or
 * `https://`: each is the form of a value, and reads no language.
 */
function taken(takes, value, message) {
  if (!takes) return null;
  const held = typeof value === "string" ? value.trim() : "";
  if (held === "" || held !== held.split(/\s/u)[0]) return undefined;
  if (!message.toLowerCase().includes(held.toLowerCase())) return undefined;
  if (takes === "address") return held.split("@").length === 2 ? held : undefined;
  return held.startsWith("http://") || held.startsWith("https://") ? held : undefined;
}

/**
 * What `prepare` asks the person: each source its reader put as sentences,
 * beside how it was written down, to approve as it reads or say in their
 * own words. A rewrite of no source given, or one that changes nothing, asks
 * nothing.
 */
export function proposals({ sources = [], rewrites = [] }) {
  const known = new Map(sources.map((source) => [source.id, source]));
  const seen = new Set();
  const proposed = rewrites.filter((rewrite) => {
    const source = known.get(rewrite?.id);
    const text = typeof rewrite?.text === "string" ? rewrite.text.trim() : "";
    if (!source || text === "" || text === source.text.trim() || seen.has(rewrite.id)) return false;
    seen.add(rewrite.id);
    return true;
  });
  return {
    asks: proposed.length > 0,
    proposed: proposed.map(({ id, text }) => ({ id, text: text.trim() })),
    questions: proposed.map(({ id, text }) => ({
      id: `source_${id}`,
      prompt: `${known.get(id).from} is written down as:\n\n${known.get(id).text.trim()}\n\nIn a reply it would be sent as:\n\n${text.trim()}`,
      options: [
        { label: "Send it like this", detail: "A reply that needs it says these sentences." },
        { label: "Send it as written", detail: "A reply that needs it says it as it was written down." },
      ],
      free_text: true,
      required: false,
    })),
  };
}

/**
 * The sources as they will be sent: one the person approved says its
 * sentences, one they put in their own words says those, and every other
 * says what it said.
 */
export function approved({ sources = [], proposed = [], answers = {} }) {
  const put = new Map(proposed.map((rewrite) => [rewrite.id, rewrite.text]));
  return {
    sources: sources.map((source) => {
      const answer = answers?.[`source_${source.id}`];
      const own = typeof answer?.text === "string" ? answer.text.trim() : "";
      if (own !== "") return { ...source, text: own };
      return answer?.option === "Send it like this" && put.has(source.id)
        ? { ...source, text: put.get(source.id) }
        : source;
    }),
  };
}

/**
 * The words of `source` that `quote` gives, as the source has them, or null
 * where the source doesn't hold them: a quotation binds by its words,
 * whatever its spacing or a line break written out in it. Extract and
 * ghostwrite bind the same way (`bound` in each).
 */
export function bound(source, quote) {
  const whole = typeof source === "string" ? source : "";
  const words = typeof quote === "string" ? quote.trim() : "";
  if (!whole || !words) return null;
  if (whole.includes(words)) return words;
  const haystack = spaced(whole);
  const needle = spaced(words).text;
  const from = needle ? haystack.text.indexOf(needle) : -1;
  if (from < 0) return null;
  const last = haystack.at[from + needle.length - 1];
  return whole.slice(haystack.at[from], last + (whole[last] === "\\" ? 2 : 1));
}

function spaced(value) {
  const kept = [];
  const at = [];
  let space = false;
  for (let index = 0; index < value.length; index += 1) {
    const char = value[index];
    const escaped = char === "\\" ? value[index + 1] : undefined;
    if (/\s/u.test(char) || (escaped !== undefined && "nrt".includes(escaped))) {
      if (!space && kept.length > 0) {
        kept.push(" ");
        at.push(index);
      }
      space = true;
      if (escaped !== undefined && !/\s/u.test(char)) index += 1;
      continue;
    }
    space = false;
    kept.push(escaped === '"' ? '"' : char);
    at.push(index);
    if (escaped === '"') index += 1;
  }
  if (kept.at(-1) === " ") {
    kept.pop();
    at.pop();
  }
  return { text: kept.join(""), at };
}
