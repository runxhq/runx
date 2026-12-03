/** The workspace's own voice guide, as every turn of the run is given it whole in <voice>. */
const VOICE_SOURCE = "voice";

export function indexSources(inputs) {
  const brand = text(inputs.brand);
  const supplied = Array.isArray(inputs.source_material) ? inputs.source_material : [];
  const blockers = [];
  const sources = [];
  const allowedKinds = new Set(["approved", "rejected", "draft", "operator_note"]);

  if (!brand) blockers.push("brand is missing");
  // VOICE.md is the brand's own guide: an approved source, read once by its
  // digest, whose words each turn is given whole in <voice>, never twice.
  const [voice] = Array.isArray(object(inputs.voice).files) ? inputs.voice.files : [];
  if (text(voice?.contents)) {
    sources.push({
      source_id: VOICE_SOURCE,
      kind: "approved",
      label: `${text(voice.path)}, the brand's own voice guide, given whole in <voice>`,
      digest: text(voice.content_digest),
    });
  }
  if (supplied.length === 0 && sources.length === 0) blockers.push("source_material is empty");
  if (supplied.length > 50) blockers.push("source_material exceeds 50 items");

  for (const [index, raw] of supplied.slice(0, 50).entries()) {
    const item = object(raw);
    const kind = text(item.kind);
    const content = text(item.content);
    const note = text(item.note);
    if (!allowedKinds.has(kind)) {
      blockers.push(`source_material[${index}].kind is invalid`);
      continue;
    }
    if (!content || [...content].length > 20_000) {
      blockers.push(`source_material[${index}].content is missing or too large`);
      continue;
    }
    sources.push({
      source_id: `source:${index + 1}`,
      kind,
      label: text(item.label),
      content,
      // The person's own words about this example, such as why they declined
      // it, go with it: an example without its reason is read for one.
      ...(note ? { note } : {}),
    });
  }

  if (!sources.some((source) => source.kind === "approved")) {
    blockers.push("at least one approved source is required");
  }
  return {
    source_index: {
      decision: blockers.length === 0 ? "ready" : "needs_more_evidence",
      brand,
      sources,
      blockers,
    },
  };
}

export function finalizeVoice(inputs) {
  const brand = text(inputs.brand);
  const channel = text(inputs.channel);
  const audience = text(inputs.audience);
  const index = object(inputs.source_index);
  const draft = object(inputs.brand_voice_draft);
  const sources = Array.isArray(index.sources) ? index.sources : [];
  const sourcesById = new Map(sources.map((source) => [text(source.source_id), source]));
  const evidenceDigest = text(inputs.evidence_digest);
  const voice = object(draft.brand_voice);
  const claims = object(voice.claim_rules);
  const principles = Array.isArray(voice.voice_principles) ? voice.voice_principles : [];
  const safeClaims = Array.isArray(claims.safe) ? claims.safe : [];
  const bindings = [...principles, ...safeClaims].map((item) => ({
    rule: text(item?.rule),
    source_ids: strings(item?.source_ids),
  }));
  const findings = strings(index.blockers).map((message) => ({
    code: "brand_voice.source.invalid",
    message,
  }));

  if (index.decision === "ready") {
    if (text(draft.decision) !== "ready") {
      findings.push({ code: "brand_voice.draft.not_ready", message: "draft decision is not ready" });
    }
    if (text(draft.brand) !== brand) {
      findings.push({ code: "brand_voice.brand.changed", message: "draft brand does not match input" });
    }
    if (!isDigest(evidenceDigest)) {
      findings.push({ code: "brand_voice.evidence.unbound", message: "native evidence digest is missing" });
    }
    for (const [position, binding] of bindings.entries()) {
      const { rule, source_ids: sourceIds } = binding;
      if (!rule || sourceIds.length === 0 || sourceIds.some((sourceId) => !sourcesById.has(sourceId))) {
        findings.push({ code: "brand_voice.binding.invalid", message: `rule is not bound to admitted evidence: ${rule}` });
      }
      if (position >= principles.length && !sourceIds.some((sourceId) => sourcesById.get(sourceId)?.kind === "approved")) {
        findings.push({ code: "brand_voice.safe_claim.unapproved", message: `safe claim lacks approved evidence: ${rule}` });
      }
    }
  }

  // An operator's note is a principle in the words it was written in, first,
  // whatever the synthesis made of it: a summary of a stated rule isn't the rule.
  const stated = sources
    .filter((source) => source.kind === "operator_note")
    .map((source) => ({ rule: text(source.content), source_ids: [text(source.source_id)] }));
  const kept = new Set(stated.map(({ rule }) => rule));
  const released = [...stated, ...principles.filter((item) => !kept.has(text(item?.rule)))];
  const ready = index.decision === "ready" && findings.length === 0;
  return {
    brand_voice_packet: {
      decision: ready ? "ready" : "needs_more_evidence",
      brand,
      applicability: ready ? object(draft.applicability) : {
        channels: channel ? [channel] : [],
        audience,
        boundaries: [],
      },
      brand_voice: ready ? {
        ...voice,
        voice_principles: released.map((item) => text(item.rule)),
        claim_rules: { ...claims, safe: safeClaims.map((item) => text(item.rule)) },
      } : {
        voice_principles: [],
        vocabulary: { use: [], avoid: [] },
        cadence: [],
        claim_rules: { safe: [], requires_proof: [], forbidden: [] },
        channel_adjustments: [],
      },
      evidence: {
        evidence_digest: evidenceDigest,
        sources: sources.map((source) => ({
          source_id: text(source.source_id),
          kind: text(source.kind),
          label: text(source.label),
          ...(text(source.digest) ? { digest: text(source.digest) } : {}),
        })),
        bindings: ready
          ? [...stated, ...bindings.filter(({ rule }) => !kept.has(rule))]
          : [],
      },
      redactions: ready && Array.isArray(draft.redactions) ? draft.redactions : [],
      stop_conditions: ready && Array.isArray(draft.stop_conditions) ? draft.stop_conditions : [],
      receipt_notes: { authority: "context-only", mutation: false },
      validation: { status: ready ? "pass" : "fail", findings },
    },
  };
}

function object(value) {
  return value && typeof value === "object" && !Array.isArray(value) ? value : {};
}

function text(value) {
  return typeof value === "string" ? value.trim() : "";
}

function strings(value) {
  return Array.isArray(value)
    ? value.filter((entry) => typeof entry === "string").map((entry) => entry.trim()).filter(Boolean)
    : [];
}

function isDigest(value) {
  return /^sha256:[0-9a-f]{64}$/u.test(value);
}
