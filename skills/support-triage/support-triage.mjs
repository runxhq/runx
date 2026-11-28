// A support request, answered through `reply`: the request and the product
// evidence go in as a message and what the desk can say, the desks a request
// can be passed to are what the desk does itself, and what comes back is
// packed as the desk's decision. Nothing here reads the request's words.

/** The desks a request is passed to, each as the read is told it. */
const DESKS = [
  { id: "engineering", does: "Passes a fault in the product to engineering." },
  { id: "billing", does: "Passes a wrong charge, a refund or an invoice to billing." },
  { id: "account", does: "Passes a locked or lost sign-in to account review." },
  { id: "abuse", does: "Passes abuse of the service to abuse review." },
];

/** The request as `reply#read` takes it: a message, and each document a source by its place. */
export function asked({ support_request: request, product_evidence: documents = [] }) {
  const seen = new Set([request.source]);
  for (const document of documents) {
    if (seen.has(document.source_id)) throw new Error("support source references must be unique");
    seen.add(document.source_id);
  }
  return {
    sender: { name: "the support desk" },
    recipient: {
      name: request.customer_name || "the customer",
      ...(request.customer_email ? { address: request.customer_email } : {}),
    },
    message: { ...(request.subject ? { subject: request.subject } : {}), text: request.body },
    sources: documents.map((document, index) => ({ id: index + 1, from: document.source_id, text: document.text })),
    does: DESKS,
  };
}

/**
 * The desk's decision, from the read as `reply` settled it: a reply ready
 * when every ask is answered from the documentation, held when an ask is
 * open or a desk is called for, and nothing when the request asks nothing.
 * Each ask keeps the customer's words and the documents that answer it.
 */
export default function finalize({ support_request: request, product_evidence: documents = [], read, request_digest, context_digest }) {
  const named = (id) => documents[id - 1].source_id;
  const asks = read.asks.map(({ quote, state, answered_by: by, calls_for: desk, why }) => ({
    quote,
    state,
    ...(by ? { answered_by: by.map(named) } : {}),
    ...(desk ? { desk } : {}),
    ...(why ? { why } : {}),
  }));
  const desks = [...new Set(read.does.map((called) => called.id))];
  const ready = read.outcome === "reply";
  return { support_triage_packet: {
    schema: "runx/support-triage.reply.v1",
    decision: ready ? "ready" : read.open.length > 0 || desks.length > 0 ? "held" : "nothing",
    asks,
    open: read.open,
    desks,
    evidence: [
      ...read.asks.map((ask) => ({ source_id: request.source, quote: ask.quote })),
      ...(ready ? read.reply.sources.map((id) => ({ source_id: named(id), quote: documents[id - 1].text })) : []),
    ],
    draft_email: ready ? { subject: request.subject ?? "", body: read.reply.text } : null,
    delivery_status: "not_sent",
    request_digest,
    context_digest,
  }};
}
