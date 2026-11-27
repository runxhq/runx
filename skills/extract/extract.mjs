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
  // A quotation binds by its words, and keeps the source's own: the value
  // stays as validated and digested.
  const claims = citations
    .filter((citation) => !nulls.includes(citation.pointer))
    .map((citation) => ({ ...citation, quote: bound(content, citation.quote) ?? citation.quote }));
  const cited = new Set();
  for (const citation of claims) {
    if (!leaves.has(citation.pointer) || !bound(content, citation.quote)) {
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

/**
 * A text as words are matched in it: any run of whitespace, or a line break
 * written out as \n, \r or \t, is one space, and a written-out \" is ". Each
 * character kept says where in the text it came from. Ghostwrite binds a
 * claim's supporting words the same way (ghostwrite.mjs, `bound`).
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
 * where the source doesn't hold them: a quotation binds by its words,
 * whatever its spacing or a line break written out in it.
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
