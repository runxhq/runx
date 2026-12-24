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

  const showSupport = inputs.show_support === true && inputs.evidence_kind === "research_packet";
  const passages = showSupport ? [...new Set(evidenceLog.map((entry) => text(entry?.claim)).filter(Boolean))] : [];
  const applied = inputs.profile_schema?.properties?.applied;
  return {
    // A quoted brief selects the actual passages. Verification still
    // checks that the writer attached each one to the correct source.
    support_schema: passages.length ? { type: "string", enum: passages } : { type: "string" },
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
      ...(showSupport ? { show_support: true } : {}),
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
 * The words of `source` that `quote` gives, as the source has them, or null
 * where the source doesn't hold them: words bind by their words, whatever
 * their spacing or a line break written out in them.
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
 * A draft's body, joined from the statements its writer gave in order: a
 * statement that starts a paragraph or a line, such as a list item, starts
 * one, and the rest follow on its line. What the reader reads is what was
 * checked. Its claims are the statements made for someone.
 */
export function assembled(draft, context = {}) {
  const statements = Array.isArray(object(draft).statements) ? draft.statements : [];
  const paragraphs = [];
  statements.forEach((statement) => {
    const words = text(object(statement).text);
    if (!words) return;
    if (paragraphs.length === 0 || object(statement).starts_paragraph === true) paragraphs.push([[]]);
    else if (object(statement).starts_line === true) paragraphs.at(-1).push([]);
    paragraphs.at(-1).at(-1).push(words);
  });
  const body = paragraphs.map((lines) => lines.map((line) => line.join(" ")).join("\n")).join("\n\n");
  const excerpts = new Set();
  if (body && context.show_support === true && Array.isArray(context.evidence_log)) {
    // Only quote cited research. A writer's own words and conversation
    // history can support a statement but do not belong in an evidence list.
    for (const statement of statements) {
      if (statement?.said_by !== "sender" || !text(statement.text)) continue;
      const cited = strings(statement.source_digests);
      const evidence = context.evidence_log.filter((entry) => cited.includes(entry?.source_digest));
      for (const quote of strings(statement.support)) {
        if (bound(body, quote)) continue;
        for (const entry of evidence) {
          const passage = bound(entry.claim, quote);
          if (passage) {
            excerpts.add(passage);
            break;
          }
        }
      }
    }
  }
  return {
    title: text(object(draft).title),
    body: [body, ...Array.from(excerpts, (quote) => `“${quote}”`)].join("\n\n"),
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
 * and claims joined from its statements, which it keeps beside them.
 */
export function assembleDraft({ content_draft, evidence_context }) {
  const written = object(content_draft);
  if (!written.draft || typeof written.draft !== "object") return { content_draft: written };
  return {
    content_draft: {
      ...written,
      draft: { ...assembled(written.draft, evidence_context), statements: Array.isArray(written.draft.statements) ? written.draft.statements : [] },
    },
  };
}

/**
 * Every statement's binding. One made for the sender rests on the sender's
 * evidence, or the sender's own words in `quoted`; one of theirs on their
 * messages alone; and each gives the words of what it rests on that say it,
 * which have to be in what it cites, as extract binds a quotation. What
 * rests on nothing, a greeting, a question or a join, gives none. Whether a
 * statement says more than those words is its reader's to judge, and the
 * sender's at their gate: nothing here reads what a statement means.
 */
export function unboundStatements(context, draft, quoted = []) {
  const said = sources(context);
  const own = strings(quoted);
  const findings = [];
  const statements = Array.isArray(object(draft).statements) ? draft.statements : [];
  if (statements.length === 0) findings.push("The draft has no statements.");
  for (const statement of statements) {
    const words = text(object(statement).text);
    const by = object(statement).said_by;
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
    if (support.length === 0 && by !== "none")
      findings.push(`"${words}" gives no words of what it rests on that say it.`);
    // What it rests on, in the source's own words; the sender's own words
    // are the sender's to say in any statement of theirs.
    const texts = [...cited.flatMap((digest) => said.get(digest)?.texts ?? []), ...(by === "them" ? [] : own)];
    for (const quote of support)
      if (!texts.some((source) => bound(source, quote))) findings.push(`"${quote}" isn't in what "${words}" rests on.`);
  }
  return [...new Set(findings)];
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
 * revision answers; a hold on the revision withholds it, for the reader's
 * reason.
 */
export function foldReading({ content_draft, reading, revision }) {
  const read = object(reading);
  if (read.decision !== "hold") return { content_draft };
  const reason = text(read.reason) || "Its reader held it.";
  return revision
    ? { content_draft: { ...content_draft, decision: "needs_more_evidence", review_checklist: [reason] } }
    : { content_draft: { ...content_draft, reading: { decision: "hold", reason } } };
}

/**
 * The draft as it goes out: the subject of the thread it follows, and the
 * sender's footer after the writer's last line. A last paragraph the writer
 * ended on one of the footer's own lines is a sign-off of theirs, which the
 * footer gives, so it goes and the reader sees one.
 */
export function finished(draft, footer, follows) {
  const subject = text(object(object(follows).earlier?.[0]).subject);
  const done = { ...draft, ...(subject ? { title: subject } : {}) };
  const body = typeof draft.body === "string" ? draft.body.trimEnd() : "";
  if (!text(footer) || !body) return done;
  if (body.endsWith(footer.trimEnd())) return { ...done, body };
  const lines = new Set(footer.split(/\r?\n/u).map((line) => line.trim()).filter(Boolean));
  const breaks = [...body.matchAll(/\r?\n[ \t]*\r?\n/gu)];
  const from = breaks.at(-1);
  const signOff = from ? body.slice(from.index + from[0].length).split(/\r?\n/u).map((line) => line.trim()) : [];
  const repeats = lines.has(signOff.at(-1));
  return { ...done, body: `${repeats ? body.slice(0, from.index) : body}\n\n${footer}` };
}

export function draftResult({ verified }) {
  return { content_draft_packet: verified.data ?? verified };
}

export function reviewContextUse({ evidence_context, content_draft, quoted, footer, follows }) {
  const context = object(evidence_context);
  // What its reader said was for its revision; the draft is what's checked.
  const { reading: _reading, ...written } = object(content_draft);
  // The body is joined from the statements here too, so what's checked and
  // sealed is what they say, whatever body a caller passed.
  const candidate = written.decision === "ready" && written.draft
    ? { ...written, draft: finished({ ...object(written.draft), ...assembled(written.draft, context) }, footer, follows) }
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
    // Its body is its statements, each checked against what it rests on.
    blockers.push(...unboundStatements(context, draft, strings(quoted)));
    if ((Array.isArray(draft.statements) ? draft.statements : []).some((statement) => text(object(statement).text).includes("\\n")))
      blockers.push("The draft writes a line break out as \\n: write each as a line break.");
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
