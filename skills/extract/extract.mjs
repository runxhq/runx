export function fileContent({ page }) {
  if (page.eof !== true || page.offset !== 0 || typeof page.data !== "string") {
    throw new Error("Extraction requires one complete admitted text document within the one-million-byte bound; partial artifact pages are not a document.");
  }
  return { content: page.data };
}

/** Address exact spans in the admitted text without changing their contents. */
export function quoteChoices({ content }) {
  const spans = [];
  for (const match of content.matchAll(/[^\r\n]+/gu)) {
    for (const part of match[0].split(/(?<=[.!?])\s+|(?<=[。！？])/u)) {
      const text = part.trim();
      if (text) spans.push({ id: spans.length + 1, text });
    }
  }
  return { spans, available: spans.length > 0 };
}

/** Resolve only supplied IDs. Each source span may be selected once. */
export function resolveQuotes({ spans, labels, selected }) {
  const seen = new Set();
  const quotes = (selected ?? []).map(({ id, label }) => {
    const span = spans[id - 1];
    if (!Number.isInteger(id) || !span || seen.has(id) || !labels.includes(label)) {
      throw new Error("Each quote must name one admitted span and one supplied label.");
    }
    seen.add(id);
    return { label, text: span.text };
  });
  return { quotes };
}

export function finalize(inputs) {
  const { value, content, citations, validation } = inputs;
  const findings = [];
  if (validation.results.length !== 1 || !validation.valid) findings.push("Extracted value does not satisfy the caller's schema.");
  const leaves = new Set(leafPointers(value));
  // A field left null is missing, whether or not the answer said so, and
  // a quote cited for it supports no value, so it's set aside, never held.
  const nulls = nullPointers(value);
  const missing_fields = [...new Set([...(inputs.missing_fields ?? []), ...nulls])];
  const claims = citations.filter((citation) => !nulls.includes(citation.pointer));
  const cited = new Set();
  for (const citation of claims) {
    if (!leaves.has(citation.pointer) || !content.includes(citation.quote)) {
      findings.push(`Unbound extraction citation: ${citation.pointer}`);
    } else cited.add(citation.pointer);
  }
  for (const pointer of leaves) if (!cited.has(pointer)) findings.push(`Missing source quotation: ${pointer}`);
  return { structured_extraction_result: {
    schema: "runx/extract.result.v1",
    decision: findings.length ? "held" : "ready",
    source_id: inputs.source_id,
    source_digest: inputs.source_digest,
    schema_digest: validation.schema_digest,
    output_digest: inputs.output_digest,
    value: findings.length ? null : value,
    citations: claims,
    missing_fields,
    validation: { ...validation, findings },
  }};
}

function nullPointers(value, pointer = "") {
  if (value === null) return pointer === "" ? [] : [pointer];
  if (typeof value !== "object") return [];
  return Object.entries(value).flatMap(([key, child]) => nullPointers(child, `${pointer}/${key.replaceAll("~", "~0").replaceAll("/", "~1")}`));
}

function leafPointers(value, pointer = "") {
  if (value === null) return [];
  if (typeof value !== "object") return [pointer];
  return Object.entries(value).flatMap(([key, child]) => leafPointers(child, `${pointer}/${key.replaceAll("~", "~0").replaceAll("/", "~1")}`));
}
