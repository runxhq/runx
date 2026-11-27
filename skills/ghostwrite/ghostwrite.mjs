/**
 * Whether the draft recalls from memory first: what memory holds about what
 * the draft is about, its focus, where the run works, `place`, or at the
 * levels its caller narrows it to. A draft that says what it's about recalls
 * it, and one that answers a message doesn't, since the message speaks for
 * itself. The person's standing rules aren't recalled here: every turn of the
 * run is given them already.
 */
export function recallPlan({ memory, place, focus, replying_to }) {
  const levels = Array.isArray(memory) ? memory : Array.isArray(place) ? place : [];
  const about = typeof focus === "string" && focus.trim() && !(typeof replying_to === "string" && replying_to.trim());
  if (!about || levels.length === 0) return { memory_recall: { path: "none" } };
  return { memory_recall: { path: "index", inputs: { levels, focus: focus.trim() } } };
}

export function selectEvidence({ evidence_pack, facts }) {
  const research = evidence_pack !== undefined;
  const supplied = facts !== undefined;
  return {
    selected_source: {
      kind:
        research && supplied
          ? "conflicting_sources"
          : research
            ? "research_packet"
            : supplied
              ? "operator_supplied_facts"
              : "missing",
      evidence:
        research && supplied
          ? { evidence_pack, facts }
          : research
            ? evidence_pack
            : supplied
              ? { facts }
              : {},
    },
  };
}

export function prepareEvidence(inputs) {
  const objective = text(inputs.objective);
  const audience = text(inputs.audience);
  const channel = text(inputs.channel);
  const evidence = object(inputs.evidence_pack);
  const evidencePacketDigest = text(inputs.evidence_packet_digest);
  const supplied = inputs.evidence_kind === "operator_supplied_facts";
  const blockers = [];
  // The message a reply answers is evidence of what its writer said, by its
  // own digest: a claim may report it as theirs, and none made for the
  // sender rests on it.
  const theirs = text(inputs.replying_to);
  const theirDigest = text(inputs.their_message_digest);
  if (theirs && !isDigest(theirDigest)) blockers.push("the message it answers has no digest");
  const theirMessage = theirs && isDigest(theirDigest) ? { digest: theirDigest, text: theirs } : null;
  // The messages before the one a reply answers, each by its own digest:
  // the sender's are the sender's evidence, theirs are evidence of what they
  // said, as the message it answers is.
  const earlier = (Array.isArray(inputs.earlier) ? inputs.earlier : []).map((message) => {
    const by = object(message).by === "sender" ? "sender" : "them";
    const at = text(object(message).at);
    const said = typeof object(message).text === "string" ? message.text : "";
    const digest = `sha256:${Runx.sha256(JSON.stringify(["runx/ghostwrite.earlier.v1", by, at, said]))}`;
    return { by, at, digest, text: said };
  });
  if (earlier.length > 0 && !theirs)
    blockers.push("earlier messages are a reply's: give the message it answers as replying_to");
  // A reply may rest on what the sender already wrote in its conversation alone.
  const conversation =
    inputs.evidence_kind === "missing" && Boolean(theirMessage) && earlier.some(({ by }) => by === "sender");

  if (!objective) blockers.push("objective is missing");
  if (!audience) blockers.push("audience is missing");
  if (!channel) blockers.push("channel is missing");
  if (inputs.evidence_kind === "conflicting_sources")
    blockers.push("supply either facts or a research packet, not both");
  else if (inputs.evidence_kind === "missing" && !conversation)
    blockers.push("supply facts, a ready research packet, or for a reply the sender's earlier messages");
  else if (!supplied && !conversation) {
    if (evidence.decision !== "ready")
      blockers.push("evidence decision is not ready");
    if (object(evidence.validation).status !== "pass")
      blockers.push("evidence validation did not pass");
  }

  const sourceEvidence = supplied
    ? [{ evidence_digest: evidencePacketDigest }]
    : Array.isArray(evidence.source_evidence)
      ? evidence.source_evidence
      : [];
  const sourceDigests = [
    ...new Set(
      sourceEvidence
        .map((source) => text(source?.evidence_digest))
        .filter(isDigest),
    ),
  ];
  if (sourceDigests.length === 0 && !conversation)
    blockers.push("evidence has no source digests");
  const evidenceLog = supplied
    ? evidence.facts.map((claim) => ({
        claim,
        source_digest: evidencePacketDigest,
        content_digest: evidencePacketDigest,
        confidence: "operator_supplied",
        relevance:
          "Factual material supplied for this writing task; not independently verified.",
      }))
    : Array.isArray(evidence.evidence_log)
      ? evidence.evidence_log
      : [];
  if (evidenceLog.length === 0 && !conversation) blockers.push("evidence log is empty");
  for (const entry of evidenceLog) {
    if (!sourceDigests.includes(text(entry?.source_digest))) {
      blockers.push("evidence log cites an unknown source digest");
    }
  }
  const scope = { audience, channel };
  const writingContexts = [
    admitWritingContext(
      inputs.brand_context,
      "brand_voice",
      inputs.brand_context_digest,
      scope,
      blockers,
    ),
  ].filter(Boolean);

  if (!isDigest(evidencePacketDigest))
    blockers.push("native evidence packet digest is missing");

  const applied = inputs.profile_schema?.properties?.applied;
  return {
    // Constrain the writer's offer to this admission. Verification still
    // judges every scope decision and applied rule against the source packet.
    profile_schema: writingContexts.length ? {
      type: "object",
      required: ["applied"],
      properties: {
        applied: {
          ...applied,
          maxItems: writingContexts.length,
          items: {
            ...applied?.items,
            properties: {
              ...applied?.items?.properties,
              packet_digest: { enum: writingContexts.map(({ packet_digest }) => packet_digest) },
            },
          },
        },
      },
    } : { const: { applied: [] } },
    evidence_context: {
      decision: blockers.length === 0 ? "ready" : "needs_more_evidence",
      objective,
      audience,
      channel,
      evidence_packet_digest: evidencePacketDigest,
      evidence_assurance: blockers.length
        ? "not_admitted"
        : supplied
          ? "operator_supplied_facts"
          : conversation
            ? "sender_messages"
            : "validated_research_packet",
      research_brief: object(evidence.research_brief),
      evidence_log: evidenceLog,
      decision_support: Array.isArray(evidence.decision_support)
        ? evidence.decision_support
        : [],
      source_digests: [
        ...sourceDigests,
        ...(theirMessage ? [theirMessage.digest] : []),
        ...earlier.map(({ digest }) => digest),
      ],
      ...(theirMessage ? { their_message: theirMessage } : {}),
      ...(earlier.length > 0 ? { earlier } : {}),
      writing_contexts: writingContexts,
      blockers: [...new Set(blockers)],
    },
  };
}

export function prepareContent(inputs) {
  const channel = text(inputs.channel);
  const packet = object(inputs.draft);
  const draft = object(packet.draft);
  const binding = object(packet.evidence_binding);
  const evidencePacketDigest = text(binding.evidence_packet_digest);
  const sourceDigests = strings(binding.source_digests);
  const blockers = [];
  const priorContextRequirements = Array.isArray(
    object(packet.context_binding).required,
  )
    ? packet.context_binding.required
    : [];
  if (priorContextRequirements.length) {
    reviewApplicability(priorContextRequirements, object(packet.context_binding).applied ?? [], blockers);
  }
  if (!channel) blockers.push("channel is missing");
  if (
    packet.decision !== "ready" ||
    object(packet.validation).status !== "pass"
  ) {
    blockers.push("draft is not ready and validated");
  }
  if (!text(draft.title) || !text(draft.body))
    blockers.push("draft has no title and body");
  if (
    !isDigest(evidencePacketDigest) ||
    sourceDigests.length === 0 ||
    !sourceDigests.every(isDigest)
  ) {
    blockers.push("draft is not bound to its evidence");
  }
  const claims = Array.isArray(draft.claims) ? draft.claims : [];
  if (
    claims.some((claim) => {
      const cited = strings(object(claim).source_digests);
      return (
        cited.length === 0 ||
        cited.some((digest) => !sourceDigests.includes(digest))
      );
    })
  ) {
    blockers.push("a claim cites a source the draft is not bound to");
  }
  const ready = blockers.length === 0;
  const payload = ready
    ? { title: text(draft.title), body: text(draft.body) }
    : { title: "", body: "" };
  return {
    publish_draft: {
      decision: ready ? "ready_for_handoff" : "needs_input",
      channel,
      headline: payload.title,
      body: payload.body,
      evidence_binding: ready
        ? {
            evidence_packet_digest: evidencePacketDigest,
            source_digests: sourceDigests,
          }
        : {},
      delivery_status: "not_sent",
      blockers,
    },
    digest_input: ready ? JSON.stringify({ channel, payload }) : "",
  };
}

export function bindContent(inputs) {
  const draft = object(inputs.publish_draft);
  const ready = draft.decision === "ready_for_handoff";
  const payloadDigest = text(object(inputs.digest_result).digest);
  if (ready && !isDigest(payloadDigest))
    throw new Error("native payload digest is missing");
  return {
    content_publish_packet: {
      ...draft,
      payload_digest: ready ? payloadDigest : "",
    },
  };
}

export function prepareHandoff(inputs) {
  const channel = text(inputs.channel);
  const boundaryKind = inputs.boundary_kind;
  const packet = object(inputs.packet);
  const target = object(inputs.target);
  const blockers = [];
  if (
    packet.decision !== "ready_for_handoff" ||
    packet.delivery_status !== "not_sent"
  ) {
    blockers.push("publication packet is not ready and unsent");
  }
  if (!isDigest(text(packet.payload_digest)))
    blockers.push("publication packet has no payload digest");
  if (!channel || text(packet.channel) !== channel)
    blockers.push("publication packet is for another channel");
  if (Object.keys(target).length === 0) blockers.push("target is missing");
  const ready = blockers.length === 0;
  const external = boundaryKind === "external";
  return {
    handoff_packet: {
      decision: ready ? "handoff_ready" : "needs_input",
      channel,
      payload_digest: text(packet.payload_digest),
      packet,
      target,
      delivery_status: "not_sent",
      blockers,
    },
    boundary_state: {
      boundary_kind: boundaryKind,
      completion_state: ready ? "handoff_ready" : "needs_input",
      next_actor: ready ? "governed_provider_adapter" : "operator",
      approval_required_for_delivery: external,
      ack_expected: external,
    },
  };
}

// The applicability field each writing-context packet declares its channels in:
// runx/brand-voice.context.v1 names `channels`.
const CONTEXT_CHANNEL_FIELD = {
  brand_voice: "channels",
};

function admitWritingContext(raw, type, packetDigest, scope, blockers) {
  if (raw === undefined || raw === null) return null;
  const packet = object(raw);
  if (
    packet.decision !== "ready" ||
    object(packet.validation).status !== "pass"
  ) {
    blockers.push(`${type} context is not ready and validated`);
  }
  const bindings = Array.isArray(object(packet.evidence).bindings)
    ? object(packet.evidence).bindings
    : [];
  if (!bindings.some((binding) => text(binding?.rule))) blockers.push(`${type} context has no bounded rules`);
  const admittedDigest = text(packetDigest);
  if (!isDigest(admittedDigest))
    blockers.push(`${type} native context digest is missing`);
  const applicability = object(packet.applicability);
  if (!text(applicability.audience))
    blockers.push(`${type} context has no declared audience`);
  if (strings(applicability[CONTEXT_CHANNEL_FIELD[type]]).length === 0)
    blockers.push(`${type} context has no declared channel or surface`);
  return {
    type,
    packet_digest: admittedDigest,
    scope: { audience: scope.audience, channel: scope.channel },
    applicability,
    profile: object(packet[type]),
    evidence_bindings: bindings,
    stop_conditions: strings(packet.stop_conditions),
  };
}

function object(value) {
  return value && typeof value === "object" && !Array.isArray(value)
    ? value
    : {};
}

function text(value) {
  return typeof value === "string" ? value.trim() : "";
}

function strings(value) {
  return Array.isArray(value) ? value.map(text).filter(Boolean) : [];
}

function isDigest(value) {
  return /^sha256:[0-9a-f]{64}$/u.test(value);
}

/**
 * A text as words are matched in it: any run of whitespace, or a line break
 * written out as \n, \r or \t, is one space, and a written-out \" is ". Each
 * character kept says where in the text it came from.
 */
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

/**
 * Where in `source` the words `quote` gives are, or null where the source
 * doesn't hold them: words bind by their words, whatever their spacing or a
 * line break written out in them.
 */
function spanOf(source, quote) {
  const whole = typeof source === "string" ? source : "";
  const words = typeof quote === "string" ? quote.trim() : "";
  if (!whole || !words) return null;
  const exact = whole.indexOf(words);
  if (exact >= 0) return { from: exact, to: exact + words.length };
  const haystack = spaced(whole);
  const needle = spaced(words).text;
  const from = needle ? haystack.text.indexOf(needle) : -1;
  if (from < 0) return null;
  const last = haystack.at[from + needle.length - 1];
  return { from: haystack.at[from], to: last + (whole[last] === "\\" ? 2 : 1) };
}

/** The words of `source` that `quote` gives, as the source has them, or null. */
export function bound(source, quote) {
  const at = spanOf(source, quote);
  return at ? source.slice(at.from, at.to) : null;
}

/** Words that end in a stop and end no sentence. */
const ABBREVIATIONS = new Set("etc vs approx no mr mrs ms dr st inc ltd co pty jr sr".split(" "));

/** A line that starts something of its own: a heading or a list item, after its marker. */
const MARKED = /^\s*(?:(#{1,6})\s+|[-*+•]\s+|\d+[.)]\s+)/u;

/** A stop the next sentence starts after: with a capital, a figure or an opening quotation mark. */
const STOP = /[.!?]+["”’')\]]*(?=\s+["“‘'(\[]?[\p{Lu}\d])/gu;

/**
 * A source's sentences, each by where it starts and ends in it. A paragraph,
 * a heading and a list item each hold their own, and within one a sentence
 * ends at its stop. A stop after an abbreviation, an initial or a word with
 * a stop inside it, as "e.g." has, ends none: two sentences read as one still
 * say what the source says, and half of one might not.
 */
function sentencesOf(source) {
  const found = [];
  const split = (from, to) => {
    const block = source.slice(from, to);
    let start = 0;
    const keep = (end) => {
      const lead = block.slice(start, end).search(/\S/u);
      if (lead >= 0) found.push({ from: from + start + lead, to: from + start + block.slice(start, end).trimEnd().length });
      start = end;
    };
    for (const stop of block.matchAll(STOP)) {
      const word = /([\p{L}.]+)$/u.exec(block.slice(start, stop.index))?.[1].toLowerCase() ?? "";
      if (stop[0].startsWith(".") && (word.length === 1 || word.includes(".") || ABBREVIATIONS.has(word))) continue;
      keep(stop.index + stop[0].length);
    }
    keep(block.length);
  };
  let from = null;
  let to = 0;
  let at = 0;
  const close = () => {
    if (from !== null) split(from, to);
    from = null;
  };
  for (const line of source.split("\n")) {
    const marked = MARKED.exec(line);
    if (line.trim() === "") close();
    else {
      if (marked) close();
      if (from === null) from = at + (marked ? marked[0].length : 0);
      to = at + line.length;
      // A heading is its line.
      if (marked?.[1]) close();
    }
    at += line.length + 1;
  }
  close();
  return found;
}

/**
 * The whole sentences of `source` that hold the words `quote` gives, each as
 * the source has it, on one line, or null where it doesn't hold them.
 */
export function sentencesHolding(source, quote) {
  const at = spanOf(source, quote);
  if (!at) return null;
  const held = sentencesOf(source).filter((sentence) => sentence.from < at.to && sentence.to > at.from);
  return held.length > 0 ? held.map((sentence) => spaced(source.slice(sentence.from, sentence.to)).text) : null;
}

/** Whether `known` holds `stated`: the same number, counting what it counts. */
function holds(known, stated) {
  return known.value === stated.value && (stated.unit === null || known.window.includes(stated.unit));
}

/**
 * Whether the words a statement rests on hold a number it states: the same
 * number counting the same thing, so "40 pipelines" never holds "40
 * dollars" nor "in 2024" "2024 classes". A time of day is itself, whatever
 * follows it, and a number a name gives, as "SOC 2" in "SOC 2 or ISO
 * 27001", holds the same name's number in other words.
 */
function counts(known, stated) {
  if (known.value !== stated.value) return false;
  if (stated.unit === null || /^\d{1,2}:\d\d$/u.test(String(stated.value))) return true;
  return known.window.includes(stated.unit) || (stated.before !== null && stated.before === known.before);
}

/**
 * What each admitted digest says, and whose words they are: the sender's
 * evidence, or a message of theirs. A claim's supporting words are bound to
 * what the digests it cites say.
 */
function sources(context) {
  const said = new Map();
  const add = (digest, side, words) => {
    if (!isDigest(digest) || typeof words !== "string") return;
    const entry = said.get(digest) ?? { side, texts: [] };
    entry.texts.push(words);
    said.set(digest, entry);
  };
  for (const entry of Array.isArray(context.evidence_log) ? context.evidence_log : [])
    add(text(entry?.source_digest), "sender", entry?.claim);
  const theirs = object(context.their_message);
  add(text(theirs.digest), "them", theirs.text);
  for (const message of Array.isArray(context.earlier) ? context.earlier : [])
    add(text(message?.digest), message?.by === "sender" ? "sender" : "them", message?.text);
  return said;
}

/**
 * Whether words ask a question and say nothing first: one sentence ending
 * in a question mark. "I've sent the invite. Which address should I use?"
 * says something before it asks.
 */
function asks(words) {
  return /\?["”’')\]]*$/u.test(words) && !/[.!?]["”’')\]]*\s+\S/u.test(words);
}

/**
 * Whether a statement is its writer's own words in a verbatim draft: one
 * resting on nothing that asks a question, or that opens the draft as a
 * greeting does, in one clause ending with a comma.
 */
function ownWords(statements, at) {
  const statement = object(statements[at]);
  const words = text(statement.text);
  return statement.said_by === "none" && (asks(words) || (at === 0 && /^[^.!?]*,$/u.test(words)));
}

/**
 * A statement in its source's own words: the whole sentences that hold the
 * words it gives, as its support or, with none there, as its text. Whose it
 * is and what it cites are where those words are found, in a source it
 * cites first, then any admitted, then the sender's own words: the sender's
 * are said as they stand, and theirs as theirs, in quotation marks. Null
 * where no source holds them, or they're both the sender's and theirs.
 */
function sourceWording(statement, said, own) {
  const made = object(statement);
  const given = strings(made.support).length > 0 ? strings(made.support) : strings([made.text]);
  const cited = strings(made.source_digests).filter((digest) => said.has(digest));
  const places = [
    ...[...cited, ...[...said.keys()].filter((digest) => !cited.includes(digest))].flatMap((digest) =>
      said.get(digest).texts.map((source) => ({ source, digest, side: said.get(digest).side })),
    ),
    ...own.map((source) => ({ source, digest: null, side: "sender" })),
  ];
  const held = given.map((quote) => {
    for (const place of places) {
      const sentences = sentencesHolding(place.source, quote);
      if (sentences) return { ...place, sentences };
    }
    return null;
  });
  if (held.length === 0 || held.includes(null) || new Set(held.map(({ side }) => side)).size !== 1) return null;
  const sentences = [...new Set(held.flatMap((found) => found.sentences))];
  return {
    said_by: held[0].side,
    source_digests: [...new Set(held.map(({ digest }) => digest).filter(Boolean))],
    support: sentences,
    text: held[0].side === "them" ? `You wrote: "${sentences.join(" ")}"` : sentences.join(" "),
  };
}

/**
 * A draft that says everything but its greeting and its question in its
 * sources' own words: each other statement becomes the sentences it gave
 * words of, whole, and what its writer worded there isn't kept. One no
 * source holds stays as written, for its check to refuse.
 */
export function inSourceWords(context, draft, quoted = []) {
  const said = sources(object(context));
  const own = strings(quoted);
  const written = object(draft);
  if (!Array.isArray(written.statements)) return written;
  return {
    ...written,
    statements: written.statements.map((statement, at) => {
      const wording = ownWords(written.statements, at) ? null : sourceWording(statement, said, own);
      return wording ? { ...statement, ...wording } : statement;
    }),
  };
}

/**
 * Every way a day, a date or a time is said in words, each a quantity as a
 * number is: a weekday, a month, a part of the day, the end of a week, a
 * quarter, a span with no number in it ("a few days") and when something is
 * promised for ("shortly"). A writer who names one names it from a source.
 */
const WHEN = new RegExp(
  String.raw`\b(?:` +
    [
      String.raw`(?:mon|tues|wednes|thurs|fri|satur|sun)days?`,
      String.raw`today|tonight|tomorrow|yesterday`,
      String.raw`(?:this|next|last|the coming|the following) (?:week|weekend|fortnight|month|year|morning|afternoon|evening|quarter)`,
      String.raw`weekends?|fortnights?`,
      String.raw`january|february|april|june|july|august|september|october|november|december`,
      String.raw`noon|midday|midnight|mornings?|afternoons?|evenings?`,
      String.raw`(?:end|start|beginning|middle) of (?:the |this |next )?(?:day|week|month|quarter|year)|eod|cob|close of business`,
      String.raw`q[1-4]`,
      String.raw`(?:a few|a couple of|several) (?:minutes|hours|days|weeks|months|years)`,
      String.raw`immediately|right away|straight away|asap|shortly|soon`,
    ].join("|") +
    String.raw`)\b`,
  "giu",
);

/**
 * Names that are also plain words, read as a day where they're written as
 * one: "March" and a short name with its capital, and "May" beside a day of
 * the month or after a word that places it in time.
 */
const WHEN_NAMED =
  /\b(?:(?:in|by|until|till|before|after|from|since|during|early|late|mid|of|this|next|last)[ -](May)|(May) \d{1,2}|\d{1,2}(?:st|nd|rd|th)? (May)|(March|Mon|Tues?|Wed|Thu(?:rs?)?|Fri|Sat|Sun|Jan|Feb|Mar|Apr|Jun|Jul|Aug|Sept?|Oct|Nov|Dec))\b/gu;

/**
 * Whether what's admitted names a day a text states: by the same name, or
 * within a longer one, as "this morning" names the morning. The longer name
 * says more, so "morning" never holds "this morning".
 */
function namesDay(named, day) {
  return named.has(day) || [...named].some((known) => known.split(" ").includes(day));
}

/** A short name's day or month in full. */
const NAMED_IN_FULL = {
  mon: "monday", tue: "tuesday", tues: "tuesday", wed: "wednesday", thu: "thursday", thur: "thursday", thurs: "thursday",
  fri: "friday", sat: "saturday", sun: "sunday", jan: "january", feb: "february", mar: "march", apr: "april", jun: "june",
  jul: "july", aug: "august", sep: "september", sept: "september", oct: "october", nov: "november", dec: "december",
};

/** A day said relative to now: it holds where what it rests on gives a date or a time. */
const RELATIVE = /^(?:today|tonight|tomorrow|yesterday|(?:this|next|last) .+)$/u;

/** The sender speaking of themselves, or of the reader. */
const SPEAKS_OF = /(?<![\p{L}'’])(?:I|I['’](?:m|ve|ll|d)|we|we['’](?:re|ve|ll|d)|my|our|you|you['’](?:re|ve|ll|d)|your)(?![\p{L}'’])/iu;

/** Whether a text gives a date or a time a relative day can be read from. */
function dated(value) {
  return /\b\d{4}-\d\d-\d\d|\b\d{1,2}:\d\d\b|\b\d{1,2} (?:january|february|march|april|may|june|july|august|september|october|november|december)\b/iu.test(text(value));
}

/**
 * Whether a draft's statements open with a greeting: a first statement
 * resting on nothing that ends as a greeting does, with a comma, or stands as
 * a paragraph of its own.
 */
function greets(statements) {
  const first = object(statements[0]);
  return (
    first.said_by === "none" &&
    (/,$/u.test(text(first.text)) || object(statements[1]).starts_paragraph === true)
  );
}

/** A text's words that name something, each as what it names: "invites" is "invite". */
function contentWords(value) {
  return new Set(
    (text(value).toLowerCase().match(/[\p{L}']+/gu) ?? [])
      .filter((word) => isContent(word))
      .map(singular),
  );
}

/** What a text quotes, each between its quotation marks. */
function quotations(value) {
  return [...text(value).matchAll(/["“]([^"”]+)["”]/gu)].map((match) => match[1].trim()).filter(Boolean);
}

/** A text without what it quotes. */
function unquoted(value) {
  return text(value).replace(/["“][^"”]+["”]/gu, " ");
}

/**
 * The days, dates and times a text names in words, each as it says it:
 * "Tue" and "Tuesdays" are "tuesday", so a statement and what it rests on
 * name the same day however each writes it.
 */
function daysIn(value) {
  const words = text(value);
  const said = [...words.matchAll(WHEN)].map((match) =>
    match[0]
      .toLowerCase()
      .replace(/\s+/gu, " ")
      .replace(/^((?:mon|tues|wednes|thurs|fri|satur|sun)day)s$/u, "$1"),
  );
  const named = [...words.matchAll(WHEN_NAMED)].map((match) => {
    const name = (match[1] ?? match[2] ?? match[3] ?? match[4]).toLowerCase();
    return NAMED_IN_FULL[name] ?? name;
  });
  return [...said, ...named];
}

/**
 * A draft's body, joined from the statements its writer gave in order: a
 * statement that starts a paragraph or a line, such as a list item, starts
 * one, and the rest follow on its line. What the reader reads is what was
 * checked. Its claims are the statements made for someone.
 */
export function assembled(draft) {
  const statements = Array.isArray(object(draft).statements) ? draft.statements : [];
  const paragraphs = [];
  statements.forEach((statement, index) => {
    const words = text(object(statement).text);
    if (!words) return;
    // The greeting is a line of its own.
    const afterGreeting = index === 1 && greets(statements);
    if (paragraphs.length === 0 || object(statement).starts_paragraph === true || afterGreeting) paragraphs.push([[]]);
    else if (object(statement).starts_line === true) paragraphs.at(-1).push([]);
    paragraphs.at(-1).at(-1).push(words);
  });
  return {
    title: text(object(draft).title),
    body: paragraphs.map((lines) => lines.map((line) => line.join(" ")).join("\n")).join("\n\n"),
    // A statement resting on the sender's own words alone, as the offer is,
    // is theirs to say and no claim.
    claims: statements
      .filter((statement) => ["sender", "them"].includes(object(statement).said_by) && strings(statement.source_digests).length > 0)
      .map((statement) => ({
        claim: text(statement.text),
        source_digests: strings(statement.source_digests),
        said_by: statement.said_by,
      })),
  };
}

/**
 * The writer's draft as its reader and its verification read it: its body
 * and claims joined from its statements, which it keeps beside them. A
 * `verbatim` draft's statements are put in their sources' words first, so
 * its reader reads what's sent.
 */
export function assembleDraft({ content_draft, evidence_context, quoted, verbatim }) {
  const written = object(content_draft);
  if (!written.draft || typeof written.draft !== "object") return { content_draft: written };
  const draft = verbatim === true ? inSourceWords(evidence_context, written.draft, quoted) : written.draft;
  return {
    content_draft: {
      ...written,
      draft: { ...assembled(draft), statements: Array.isArray(draft.statements) ? draft.statements : [] },
    },
  };
}

/**
 * Every statement's binding. One made for the sender rests on the sender's
 * evidence, or the sender's own words in `quoted`; one of theirs on their
 * messages; each gives the words of what it rests on that say it, and states
 * no number, date, day or time those words don't. What rests on nothing
 * states none of those, and speaks of neither the sender nor the reader,
 * but for a question and the opening greeting. In a `verbatim` draft the
 * writer's own words are the opening greeting and a question, and every
 * other statement is its source's own sentences, so no fact in it is in its
 * writer's words.
 */
export function unboundStatements(context, draft, quoted = [], verbatim = false) {
  const said = sources(context);
  const own = strings(quoted);
  const findings = [];
  const statements = Array.isArray(object(draft).statements) ? draft.statements : [];
  if (statements.length === 0) findings.push("The draft has no statements.");
  for (const [at, statement] of statements.entries()) {
    const words = text(object(statement).text);
    const by = object(statement).said_by;
    // What rests on nothing says nothing of the sender or of the reader:
    // what the sender did, does or will do is the sender's to vouch for, and
    // what the reader did or said is theirs. Filed as resting on nothing, "I
    // will send the invite." would be checked for its numbers and days
    // alone. A question asks, and the opening greeting greets.
    const asksOrGreets = asks(words) || (at === 0 && greets(statements));
    // A statement with no words and none given says nothing, and nothing of it is sent.
    if (verbatim && !words && strings(object(statement).support).length === 0) continue;
    // In a verbatim draft the writer's own words are the greeting and a
    // question, and every other statement is its source's own sentences.
    if (verbatim && !ownWords(statements, at)) {
      if (sourceWording(statement, said, own)?.text !== words)
        findings.push(
          `"${words || strings(object(statement).support).join(" ")}" isn't words of any source. In this draft your own words are the greeting and a question alone, and everything else is a source's sentence, pointed at with words copied from it: copy words from the sentence that says it, or leave it out.`,
        );
      // Its source's own sentences, whole, state nothing the source doesn't.
      continue;
    }
    if (by === "none" && SPEAKS_OF.test(words) && !asksOrGreets)
      findings.push(`"${words}" speaks of the sender or the reader, so it says something: say whose it is, and give the words it rests on.`);
    const cited = strings(object(statement).source_digests);
    const support = strings(object(statement).support);
    const theirs = cited.filter((digest) => said.get(digest)?.side === "them");
    if (by === "them") {
      if (cited.length === 0 || theirs.length !== cited.length)
        findings.push(`"${words}" reports what they said, so it cites their messages alone.`);
    } else if (theirs.length > 0) {
      findings.push(
        by === "none"
          ? `"${words}" rests on their messages, so it reports what they said.`
          : `"${words}" is the sender's, so it rests on the sender's evidence, never on their messages: what they say isn't the sender's to vouch for.`,
      );
    }
    // A greeting, a question or a request states nothing it must give words
    // for; any number, date or time in it is still its support's.
    if (support.length === 0 && by !== "none")
      findings.push(`"${words}" gives no words of what it rests on that say it.`);
    const texts = [...cited.flatMap((digest) => said.get(digest)?.texts ?? []), ...(by === "them" ? [] : own)];
    // What it rests on, in the source's own words; the sender's own words
    // are the sender's to say in any statement of theirs.
    const rests = support.map((quote) => texts.map((source) => bound(source, quote)).find(Boolean) ?? null);
    support.forEach((quote, at) => {
      if (!rests[at]) findings.push(`"${quote}" isn't in what "${words}" rests on.`);
    });
    // Words it rests on that share none of its own aren't what say it.
    if (support.length > 0 && rests.every(Boolean)) {
      const named = contentWords(words);
      if (named.size > 0 && !rests.some((source) => [...contentWords(source)].some((word) => named.has(word))))
        findings.push(`"${words}" shares no word with what it rests on, so that isn't what says it.`);
    }
    // What's specific in what they said, the draft gives in their words: a
    // statement of theirs says its numbers, dates and times inside quotation
    // marks, where its quoted words are theirs.
    const stating = by === "them" ? unquoted(words) : words;
    if (by === "them") {
      for (const quote of quotations(words))
        if (!texts.some((source) => bound(source, quote)))
          findings.push(`"${quote}" is quoted as theirs, and their messages don't say it.`);
      if (quantitiesIn(stating, false).length > 0 || daysIn(stating).length > 0)
        findings.push(`"${words}" reports what they said, so the number, date or time in it is quoted in their words.`);
      continue;
    }
    const held = [...rests.filter(Boolean), ...own].flatMap((source) => quantitiesIn(source, true));
    const unheld = quantitiesIn(stating, false).filter((stated) => !held.some((known) => counts(known, stated)));
    // The opening greeting names its reader, whose name is in what was
    // asked for: "Hi April," names no month.
    const grounds = [...rests.filter(Boolean), ...own, ...(at === 0 && greets(statements) ? [text(object(context).objective)] : [])];
    const days = new Set(grounds.flatMap(daysIn));
    const undated = daysIn(stating).filter((day) => !namesDay(days, day) && !(RELATIVE.test(day) && grounds.some(dated)));
    if (unheld.length > 0 || undated.length > 0)
      findings.push(
        `"${words}" states ${[...unheld.map(({ said: as }) => as), ...undated].join(", ")}, which the words it rests on don't.`,
      );
  }
  if (verbatim && statements.length > 0) {
    // A source's sentence is read once, and a draft that only greets them
    // and says back what they wrote gives them nothing.
    const sent = statements.filter((statement) => object(statement).said_by !== "none").flatMap((statement) => strings(statement.support));
    for (const sentence of new Set(sent.filter((sentence, at) => sent.indexOf(sentence) !== at)))
      findings.push(`"${sentence}" is in the draft more than once: send it once.`);
    const asked = statements.some((statement) => object(statement).said_by === "none" && asks(text(statement.text)));
    if (!asked && !statements.some((statement) => object(statement).said_by === "sender"))
      findings.push("The draft sends nothing of the sender's and asks nothing: send the sentence of the sender's that the message is for, or the question.");
  }
  return [...new Set(findings)];
}

// Source readiness and digests are mechanical; applicability of prose-scoped
// writing guidance is the writer’s bounded judgment, recorded for each context.
/** Numbers written in words, by what each is worth. */
const ONES = Object.fromEntries(
  "zero one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen"
    .split(" ")
    .map((word, value) => [word, value]),
);
const TENS = { twenty: 20, thirty: 30, forty: 40, fifty: 50, sixty: 60, seventy: 70, eighty: 80, ninety: 90 };
const SCALES = { thousand: 1e3, million: 1e6, billion: 1e9 };

/** What a number measures when "one" or "a" states it: "one" is otherwise mostly a pronoun. */
const MEASURES = new Set(["second", "minute", "hour", "day", "week", "fortnight", "month", "quarter", "year", "percent", "dollar", "euro", "pound", "cent"]);

/** Words that name nothing a number counts. */
const FUNCTION_WORDS = new Set(
  ("a an the of in on at to for from by with about as and or but nor so than then since per into onto over under after before " +
    "between through during within without across around is are was were be been being has have had do does did will would " +
    "can could should may might must shall it its this that these those we our ours you your they their them he she his her " +
    "i my me us who whom which what when where why how more less most least other another each every any some all no not " +
    "only just also very too up out off if because while till until ago now").split(" "),
);

function isNumberWord(word) {
  return word in ONES || word in TENS || word in SCALES || word === "hundred" || word === "dozen";
}

function isContent(word) {
  return /^[\p{L}']+$/u.test(word ?? "") && !FUNCTION_WORDS.has(word) && !isNumberWord(word);
}

/** A word as what it counts, whatever its number: "pipelines" and "pipeline's" are "pipeline". */
function singular(word) {
  return word.replace(/'s?$/u, "").replace(/ies$/u, "y").replace(/(?<!s)s$/u, "");
}

/** The number a run of number words from `from` states, as "two hundred and fifty", and where it ends. */
function spelled(tokens, from) {
  let total = 0;
  let current = 0;
  let end = from;
  for (let at = from; at < tokens.length; at += 1) {
    const word = tokens[at];
    if (word === "and" && at > from && isNumberWord(tokens[at + 1])) continue;
    if (word in ONES) current += ONES[word];
    else if (word in TENS) current += TENS[word];
    else if (word === "hundred" || word === "dozen") current = (current || 1) * (word === "hundred" ? 100 : 12);
    else if (word in SCALES) {
      total += (current || 1) * SCALES[word];
      current = 0;
    } else break;
    end = at + 1;
  }
  return { value: total + current, end };
}

/**
 * The quantities a text states, each a number and what it counts: a
 * figure's currency or percent, else the word after it. `window`, the words
 * after it, is what a quantity of the same number stated in other words may
 * count. `admitting` reads a text for every quantity it holds, "an hour"
 * among them; a draft's "one" counts only where it measures.
 */
function quantitiesIn(value, admitting) {
  // Sentence and clause punctuation ends the unit scan. A separator inside
  // a formatted number stays in the number token.
  const tokens = text(value).toLowerCase().match(/[$€£¥]?\d+(?:[.,:]\d+)*%?|[\p{L}']+|[.!?;,](?=["'”’)\]]*(?:\s|$))/gu) ?? [];
  const found = [];
  for (let at = 0; at < tokens.length; at += 1) {
    const figure = /^([$€£¥]?)(\d+(?:[.,:]\d+)*)(%?)$/u.exec(tokens[at]);
    let number;
    let end;
    if (figure) {
      const plain = /^(?:\d{1,3}(?:,\d{3})+|\d+)(?:\.\d+)?$/u.test(figure[2]);
      number = plain ? Number(figure[2].replaceAll(",", "")) : figure[2];
      end = at + 1;
      // A figure with its scale in words, as "2 million".
      while (typeof number === "number" && tokens[end] in SCALES) number *= SCALES[tokens[end++]];
    } else if (isNumberWord(tokens[at])) {
      ({ value: number, end } = spelled(tokens, at));
    } else if (admitting && (tokens[at] === "a" || tokens[at] === "an") && MEASURES.has(singular(tokens[at + 1] ?? ""))) {
      number = 1;
      end = at + 1;
    } else continue;
    const symbol = figure ? figure[1] || figure[3] || null : null;
    const following = tokens.slice(end, end + 4);
    const stop = following.findIndex((token) => /^[.!?;,]$/u.test(token));
    const after = stop < 0 ? following : following.slice(0, stop);
    const unit = symbol ?? (isContent(after[0]) ? singular(after[0]) : null);
    const said = tokens.slice(at, end).join(" ") + (!symbol && unit ? ` ${after[0]}` : "");
    const one = !figure && end === at + 1 && tokens[at] === "one";
    // The word a name gives a number by, as "SOC" gives "SOC 2".
    const before = isContent(tokens[at - 1]) ? tokens[at - 1] : null;
    if (admitting || !one || MEASURES.has(unit)) {
      found.push({ value: number, unit, window: [symbol, ...after.filter(isContent).map(singular)].filter(Boolean), said, before });
    }
    at = end - 1;
  }
  return found;
}

/**
 * The quantities a draft states that nothing admitted holds: not the
 * evidence's claims, the brief, nor the text the caller gives it to carry
 * unchanged. A quantity is held when something admitted states its number
 * counting what it counts, so "40 pipelines" never holds "40 dollars" nor
 * "two" and "a million" "two million". A time, a price, a date or a metric
 * a writer made up is one of them.
 */
export function inventedNumbers(context, draft, quoted = []) {
  // What their messages say counts only where a claim rests on their words
  // for it; what the sender wrote earlier is the sender's own.
  const quotes = (Array.isArray(draft.claims) ? draft.claims : []).flatMap((claim) => strings(object(claim).support));
  const supported = quotes.flatMap((quote) => quantitiesIn(quote, true));
  const values = [
    context.objective,
    context.audience,
    object(context.research_brief).summary,
    ...(Array.isArray(context.evidence_log) ? context.evidence_log.map((entry) => entry?.claim) : []),
    ...(Array.isArray(context.earlier) ? context.earlier : [])
      .filter((message) => message?.by === "sender")
      .map((message) => message.text),
    ...strings(quoted),
  ];
  const admitted = values.flatMap((value) => quantitiesIn(value, true));
  const held = (stated) => [...admitted, ...supported].some((known) => holds(known, stated));
  const stated = [draft.title, draft.body].flatMap((value) => quantitiesIn(value, false));
  // A day, a date or a time said in words is held the same way: by what's
  // admitted naming it, or a claim's own support.
  const named = new Set([...values, ...quotes].flatMap(daysIn));
  const days = [draft.title, draft.body].flatMap(daysIn).filter((day) => !namesDay(named, day));
  return [...new Set([...stated.filter((quantity) => !held(quantity)).map((quantity) => quantity.said), ...days])];
}

/**
 * A submitted draft is revised once, for what verification found or what its
 * reader held it for.
 */
export function draftFeedback({ candidate, verified }) {
  const result = object(verified?.data ?? verified);
  if (candidate?.decision !== "ready") return { revise: false, findings: [] };
  const reading = object(candidate.reading);
  const findings = [...new Set([
    ...(result.validation?.status === "fail"
      ? [...strings(result.review_checklist), ...(result.validation.findings ?? []).map((finding) => finding.message)]
      : []),
    ...(reading.decision === "hold" ? [text(reading.reason)] : []),
  ].filter(Boolean))];
  return { revise: findings.length > 0, findings };
}

/** A draft its writer withheld goes to verification as written. */
export function asWritten({ content_draft }) {
  return { content_draft };
}

/**
 * The reader's read of a draft. A hold on a first draft is a finding its one
 * revision answers; a hold on the revision withholds it, for the reader's reason.
 */
export function foldReading({ content_draft, reading, revision }) {
  if (object(reading).decision !== "hold") return { content_draft };
  const reason = text(reading.reason) || "Its reader held it.";
  return revision
    ? { content_draft: { ...content_draft, decision: "needs_more_evidence", review_checklist: [reason] } }
    : { content_draft: { ...content_draft, reading: { decision: "hold", reason } } };
}

/** The fewest words in a row a reader would notice said twice. */
const SUBSTANTIVE_WORDS = 8;

/** A text's words as compared: lower case, with no punctuation around them. */
function wordsOf(value) {
  return value
    .toLowerCase()
    .split(/\s+/u)
    .map((word) => word.replace(/^[^\p{L}\p{N}]+|[^\p{L}\p{N}]+$/gu, ""))
    .filter((word) => word.length > 0);
}

/**
 * The longest run of words `body` shares with an earlier message of the
 * thread, when it's long enough for a reader to notice: a follow-up says
 * something the thread hasn't. A sentence reworded around the same clause
 * still repeats the clause, so runs of words are compared, never whole
 * sentences. The footer is the sender's own, and never a repeat.
 */
export function repeated(body, earlier, footer = "") {
  const strip = (value) => (footer ? value.replace(footer, "") : value);
  const said = earlier.map((message) => ` ${wordsOf(strip(message.body)).join(" ")} `);
  const words = wordsOf(strip(body));
  let longest = [];
  for (let from = 0; from + SUBSTANTIVE_WORDS <= words.length; from += 1) {
    let to = from + SUBSTANTIVE_WORDS;
    if (!said.some((known) => known.includes(` ${words.slice(from, to).join(" ")} `))) continue;
    while (to < words.length && said.some((known) => known.includes(` ${words.slice(from, to + 1).join(" ")} `))) to += 1;
    if (to - from > longest.length) longest = words.slice(from, to);
    from = to - SUBSTANTIVE_WORDS;
  }
  return longest.length > 0 ? longest.join(" ") : null;
}

/**
 * The draft as it goes out: the subject of the thread it follows, and the
 * sender's footer after the writer's last line. A sign-off the writer added
 * that the footer gives again goes, so the reader sees it once.
 */
export function finished(draft, footer, follows) {
  const subject = text(object(object(follows).earlier?.[0]).subject);
  const done = { ...draft, ...(subject ? { title: subject } : {}) };
  const body = typeof draft.body === "string" ? draft.body.trimEnd() : "";
  if (!text(footer) || !body) return done;
  if (body.endsWith(footer.trimEnd())) return { ...done, body };
  const lines = new Set(footer.split(/\r?\n/u).map((line) => line.trim()).filter(Boolean));
  const last = body.match(/(?:\r?\n[ \t]*){2}([^\r\n]*(?:\r?\n[^\r\n]*)?)$/u);
  const signOff = last?.[1].split(/\r?\n/u).map((line) => line.trim()) ?? [];
  const repeats = lines.has(signOff.at(-1)) && (
    signOff.length === 1 || /^(?:best|thanks|thank you|cheers|regards|kind regards)[,.]?$/iu.test(signOff[0])
  );
  return { ...done, body: `${repeats ? body.slice(0, last.index) : body}\n\n${footer}` };
}

export function draftResult({ verified }) {
  return { content_draft_packet: verified.data ?? verified };
}

/** A field name of the draft's own answer, which no title or sentence holds. */
const ANSWER_FIELD = /\b(?:content_draft|review_checklist|said_by|source_digests|starts_paragraph|starts_line)\b/u;
export function reviewContextUse({ evidence_context, content_draft, quoted, footer, follows, verbatim, requires_claim }) {
  const context = object(evidence_context);
  // What its reader said was for its revision; the draft is what's checked.
  const { reading: _reading, ...written } = object(content_draft);
  // The body is joined from the statements here too, so what's checked and
  // sealed is what they say, whatever body a caller passed; a verbatim
  // draft's are put in their sources' words here too, whatever a caller's say.
  const drafted = verbatim === true ? inSourceWords(context, written.draft, quoted) : object(written.draft);
  const candidate = written.decision === "ready" && written.draft
    ? { ...written, draft: finished({ ...drafted, ...assembled(drafted) }, footer, follows) }
    : written;
  const bindings = Array.isArray(object(candidate.context_binding).applied)
    ? candidate.context_binding.applied
    : [];
  // Binding membership is checked after writing. The writer receives the
  // typed profile, where a dislike and an example retain their meaning.
  const requirements = (context.writing_contexts ?? []).map(({ type, packet_digest, scope, applicability, evidence_bindings, stop_conditions }) => ({
    type, packet_digest, scope, applicability, stop_conditions,
    rules: [...new Set(evidence_bindings.map((binding) => binding.rule))],
  }));
  const blockers = strings(context.blockers);
  if (candidate.decision !== "ready") {
    blockers.push(...strings(candidate.review_checklist));
    if (blockers.length === 0)
      blockers.push(
        `The writer returned ${text(candidate.decision) || "no decision"}: the evidence supports no draft.`,
      );
  } else {
    const draft = object(candidate.draft);
    // Its body is its statements, each checked against what it rests on;
    // its title is checked whole.
    blockers.push(...unboundStatements(context, draft, strings(quoted), verbatim === true));
    // A draft that must make a claim makes one of the sender's: what they
    // said, given back to them, tells them nothing. One with no claim at
    // all is refused where its claims are verified.
    const claims = Array.isArray(draft.claims) ? draft.claims : [];
    if (requires_claim === true && claims.length > 0 && !claims.some((claim) => object(claim).said_by === "sender"))
      blockers.push("The draft makes no claim of the sender's: it only reports what they said.");
    if ((Array.isArray(draft.statements) ? draft.statements : []).some((statement) => text(object(statement).text).includes("\\n")))
      blockers.push("The draft writes a line break out as \\n: write each as a line break.");
    // Text stays text: one of the answer's own field names in the title or
    // a statement is a piece of the answer written out as words.
    const leaked = [draft.title, ...(Array.isArray(draft.statements) ? draft.statements : []).map((statement) => object(statement).text)]
      .map(text)
      .find((words) => ANSWER_FIELD.test(words));
    if (leaked) blockers.push(`"${leaked}" holds part of the answer's own structure: write its words alone.`);
    const invented = inventedNumbers(context, { title: draft.title }, [...strings(quoted), ...strings([footer])]);
    if (invented.length > 0)
      blockers.push(
        `The draft states ${invented.join(", ")}, which nothing admitted holds: a number, a day or a time comes from the evidence.`,
      );
    const earlier = object(follows).earlier;
    const again = Array.isArray(earlier) && typeof candidate.draft?.body === "string"
      ? repeated(candidate.draft.body, earlier, text(footer))
      : null;
    if (again) blockers.push(`A follow-up says what the thread hasn't, and this repeats: "${again}"`);
  }
  reviewApplicability(requirements, bindings, blockers);
  // A withheld draft reaches verification whole: a writer that withheld
  // wrote no draft, so it's an empty one, and nothing it binds.
  const draft = object(candidate.draft);
  const reviewed = {
    review_checklist: [],
    context_binding: { applied: [] },
    ...candidate,
  };
  return {
    reviewed_draft: blockers.length
      ? {
          ...reviewed,
          decision: "needs_more_evidence",
          draft: {
            title: text(draft.title),
            body: text(draft.body),
            claims: Array.isArray(draft.claims) ? draft.claims : [],
          },
          context_binding: { ...object(candidate.context_binding), applied: bindings },
        }
      : reviewed,
    review_context: { ...context, context_requirements: requirements, blockers: [...new Set(blockers)] },
  };
}

/** The same applicability review follows a draft into packaging. */
function reviewApplicability(requirements, bindings, blockers) {
  for (const requirement of requirements) {
    const matching = bindings.filter(
      (binding) =>
        text(binding?.packet_digest) === text(requirement?.packet_digest),
    );
    const review = object(matching[0]?.scope_review);
    if (matching.length !== 1 || !text(review.reason))
      blockers.push(
        `Review applicability once for the admitted ${text(requirement?.type)} context and record its reason.`,
      );
    else if (review.decision !== "applies")
      blockers.push(
        `${text(requirement?.type)} context applicability is ${text(review.decision) || "unresolved"}: ${text(review.reason)}`,
      );
  }
}
