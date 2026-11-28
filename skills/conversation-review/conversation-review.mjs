// A conversation's latest message, answered through `reply`: the thread and
// what the sender can say go in, and what comes back is packed as the
// review. Nothing here reads a message's words.

/** What this surface does itself when a message calls for it. */
const DOES = [
  { id: "engineering", does: "Passes a fault in the product, or a change wanted in it, to engineering." },
];

/**
 * The conversation as `reply#read` takes it: the message under review, what
 * passed before it, and what the sender can say, which is the facts they
 * gave and what they already wrote in this thread. A thread its reader
 * couldn't prove whole isn't `complete`, and is read by nobody.
 */
export function asked({title, body, thread, source_complete, facts}) {
  const messages = thread.messages.filter((entry) => entry.text?.trim());
  const at = messages.findLastIndex((entry) => entry.text === body && entry.is_self !== true);
  const earlier = (at < 0 ? messages : messages.slice(0, at)).slice(-50);
  const selected = at < 0 ? null : messages[at];
  const own = earlier.filter((entry) => entry.is_self === true);
  const given = Array.isArray(facts) ? facts : [];
  return {
    complete: source_complete === true && !thread.coverage_incomplete,
    sender: {name: own.at(-1)?.author_id ?? "the sender"},
    recipient: {name: selected?.author_id ?? "them"},
    conversation: earlier.map((entry) => ({
      from: entry.is_self === true ? "sender" : "recipient",
      ...(entry.occurred_at ? {at: entry.occurred_at} : {}),
      text: entry.text,
    })),
    message: {subject: title, ...(selected?.occurred_at ? {at: selected.occurred_at} : {}), text: body},
    sources: [
      ...given.map((text, index) => ({id: index + 1, from: "what the sender can say", text})),
      ...own.map((entry, index) => ({id: given.length + index + 1, from: "the sender's own earlier message", text: entry.text})),
    ],
    does: DOES,
  };
}

/**
 * The review, from the read as `reply` settled it, first that applies: a
 * change asked of the product is `coding`, with the words that ask it; an
 * ask nothing answers is `needs_context`, with each open ask; every ask
 * answered is a `reply` in the sources' own words; nothing asked is
 * `no_action`. Without a read, the thread wasn't whole.
 */
export function finalizeConversation({source_locator, source_digest, thread_locator, thread, read}) {
  const findings = [];
  if (thread.source_locator !== source_locator || thread.source_digest !== source_digest ||
      thread.thread_locator !== thread_locator) findings.push("source binding is incomplete or inconsistent");
  const valid = findings.length === 0;
  const coding = read?.does.find((called) => called.id === "engineering");
  const status = !valid || !read ? "needs_context"
    : coding ? "coding" : read.open.length > 0 ? "needs_context" : read.outcome === "reply" ? "reply" : "no_action";
  const quoted = (quotes) => quotes.map((quote) => `"${quote}"`).join("; ");
  const reason = !valid ? findings.join("; ")
    : !read ? "conversation coverage is incomplete"
    : status === "coding" ? "It asks for a change to the product."
    : status === "needs_context" ? "Nothing the sender can say answers: " + quoted(read.open)
    : status === "reply" ? "Every ask is answered by what the sender can say."
    : "The message asks nothing.";
  return {conversation_packet: {
    schema: "runx/conversation-review.review.v1", status,
    source_locator, source_digest, thread_locator,
    summary: read && valid && read.asks.length > 0 ? "It asks: " + quoted(read.asks.map((ask) => ask.quote)) : "",
    reason,
    asks: read && valid ? read.asks : [],
    open: read && valid ? read.open : [],
    draft_message: status === "reply" ? read.reply.text : null,
    request_quote: status === "coding" ? coding.quote : null,
    delivery_status: "not_sent", validation: {status: valid ? "pass" : "fail", findings},
  }};
}

export function prepareWork({source_context: source}) {
  const evidence = source.workflow_inputs;
  if (!evidence || source.source_ref.uri !== evidence.source_locator) {
    throw new Error("conversation work requires bound normalized source evidence");
  }
  return {review_inputs: {
    source_locator: evidence.source_locator, source_digest: evidence.source_digest,
    thread_locator: evidence.thread_locator, title: evidence.title, body: evidence.body,
    thread: evidence.thread, source_complete: evidence.source_complete,
    facts: Array.isArray(evidence.facts) ? evidence.facts : [],
  }};
}

export function finishWork({conversation_packet: review, handoff_routes: routes = {}}) {
  let state = "held";
  let summary = review.reason;
  const followups = [];
  const completion_evidence = [];
  if (review.validation.status === "pass" && review.status === "no_action") {
    state = "satisfied";
    summary = review.reason;
    completion_evidence.push(review.source_locator + "@" + review.source_digest + ": no action required");
  } else if (review.validation.status === "pass" && ["reply", "coding"].includes(review.status)) {
    const route = routes?.[review.status];
    if (route) {
      state = "follow_up";
      summary = review.summary;
      const next = review.status === "reply" ? {draft_message: review.draft_message, thread_locator: review.thread_locator}
        : {request_quote: review.request_quote};
      followups.push({route_id: route, target_locator: review.thread_locator, inputs: next, due_at_unix_seconds: 0});
    } else summary = "Held: " + review.status + " needs a configured handoff route. " + review.summary;
  }
  return {work_result: {state, summary, completion_evidence, followups}};
}
