// Domain checks bind the support judgment to supplied evidence. Delivery and
// its approval remain the responsibility of the downstream message operation.

/** The customer's message, as the one a reply answers. */
function theirMessage(request) {
  const who = request.customer_name || request.customer_email;
  return `${who ?? "The customer"} wrote${request.subject ? ` about "${request.subject}"` : ""}:\n\n${request.body}`;
}

/** The product passages the judgment quoted that its named supplied source holds. */
function boundQuotes(request, documents, draft) {
  const texts = new Map(documents.map((document) => [document.source_id, document.text]));
  return (Array.isArray(draft.product_evidence) ? draft.product_evidence : [])
    .filter((item) => item.source_id !== request.source && typeof item.quote === "string" && item.quote.trim() && texts.get(item.source_id)?.includes(item.quote))
    .map((item) => item.quote);
}

/**
 * Why the judgment can't be answered with a reply: only a documented how-to
 * answer, with nothing missing, from supplied product passages it quoted, is.
 */
function unanswerable(request, documents, draft) {
  if (draft.recommended_path !== "reply_draft") return [];
  const reasons = [];
  if (draft.classification !== "how_to") reasons.push("This reply needs specialist review before customer drafting.");
  if (draft.missing_context.length) reasons.push("Resolve missing context before presenting a definitive reply.");
  const quoted = Array.isArray(draft.product_evidence) ? draft.product_evidence.length : 0;
  const bound = boundQuotes(request, documents, draft).length;
  if (bound === 0 || bound !== quoted) reasons.push("A product answer requires supplied product evidence.");
  return reasons;
}

/**
 * What ghostwrite is given to write the reply, from the product passages the
 * judgment quoted, answering the customer's own message.
 */
export function writing({ support_request: request, product_evidence: documents = [], policy, draft }) {
  const write = draft.recommended_path === "reply_draft" && unanswerable(request, documents, draft).length === 0;
  const who = request.customer_name || request.customer_email;
  const whose = who ? who + "'s" : "the customer's";
  const tone = typeof policy === "string" ? policy : typeof policy?.tone === "string" ? policy.tone : null;
  return {
    write,
    writing: write ? {
      objective: `Answer ${whose} support request with what the product documentation says.`,
      audience: "the customer",
      channel: "email",
      facts: boundQuotes(request, documents, draft),
      replying_to: theirMessage(request),
      ...(tone ? { voice_guide: tone } : {}),
    } : {},
  };
}

export default function finalize(inputs) {
  const { support_request: request, product_evidence: documents = [], draft, written } = inputs;
  const sources = new Map([[request.source, `${request.subject || ""}\n${request.body}`]]);
  for (const document of documents) {
    if (sources.has(document.source_id)) throw new Error("support source references must be unique");
    sources.set(document.source_id, document.text);
  }
  const findings = [];
  const requestQuote = draft.request_evidence?.quote;
  const products = Array.isArray(draft.product_evidence) ? draft.product_evidence : [];
  const evidence = typeof requestQuote === "string" && requestQuote.trim()
    ? [{ source_id: request.source, quote: requestQuote }, ...products]
    : [...products];
  if (typeof requestQuote !== "string" || !requestQuote.trim()) findings.push("Customer request evidence is missing.");
  if (products.some(item => item.source_id === request.source)) findings.push("Product evidence must name a supplied product source.");
  for (const item of evidence) {
    if (typeof item.quote !== "string" || !item.quote.trim() || !sources.get(item.source_id)?.includes(item.quote)) findings.push(`Unbound support evidence: ${item.source_id}`);
  }
  // ghostwrite wrote the reply, or withheld it for its reasons.
  const reply = written?.data ?? written;
  let draft_email = null;
  findings.push(...unanswerable(request, documents, draft));
  if (reply) {
    if (reply.decision === "ready" && reply.validation?.status === "pass") {
      draft_email = { subject: reply.draft.title, body: reply.draft.body };
    } else {
      const reasons = (Array.isArray(reply.review_checklist) ? reply.review_checklist : []).filter((reason) => typeof reason === "string" && reason.trim());
      findings.push(`The reply was withheld: ${reasons[0] ?? "it isn't supported by the product evidence"}`);
    }
  }
  return { support_triage_packet: {
    schema: "runx/support-triage.reply.v1",
    decision: findings.length ? "held" : "ready",
    classification: draft.classification,
    severity: draft.severity,
    recommended_path: findings.length ? "manual_review" : draft.recommended_path,
    rationale: draft.rationale,
    evidence,
    missing_context: draft.missing_context,
    operator_notes: draft.operator_notes,
    draft_email: findings.length ? null : draft_email,
    delivery_status: "not_sent",
    request_digest: inputs.request_digest,
    context_digest: inputs.context_digest,
    validation: { status: findings.length ? "fail" : "pass", findings },
  }};
}
