const MAX_PROVIDER_ROWS = 500;
const MAX_SITE_SOURCES = 20;
const MAX_SITE_SUMMARY = 12000;

export function admitGrowthEvidence(inputs) {
  const objective = text(inputs.objective);
  const siteUrl = text(inputs.site_url);
  const findings = [];
  const blockers = [];
  const caveats = stringArray(inputs.collection_notes);
  const sources = [];
  const sourceRecords = [];
  const evidence = [];
  const seenDigests = new Set();

  if (!objective) {
    findings.push(finding("growth.objective.missing", "objective is required"));
  }
  if (!validSite(siteUrl)) {
    findings.push(finding("growth.site_url.invalid", "site_url must be an absolute HTTPS site root"));
  }

  admitSearch(
    object(inputs.search_evidence),
    siteUrl,
    findings,
    caveats,
    sources,
    sourceRecords,
    evidence,
    seenDigests,
  );
  admitAnalytics(
    object(inputs.analytics_evidence),
    findings,
    caveats,
    sources,
    sourceRecords,
    evidence,
    seenDigests,
  );
  // Only normalized reports establish measurement coverage. A public
  // page's caller-provided kind cannot stand in for a provider packet.
  const search = evidence.find((entry) => entry.kind === "search_performance");
  const analytics = evidence.find((entry) => entry.kind === "analytics_report");
  if (!search) caveats.push("No Search Console evidence was admitted. Search performance is unknown.");
  if (!analytics) caveats.push("No GA4 report was admitted. Acquisition and conversion are unmeasured.");
  if (search && analytics) {
    const { start_date, end_date } = search.request;
    const ranges = analytics.request.date_ranges;
    if (!text(start_date) || !text(end_date) || !Array.isArray(ranges) || ranges.length !== 1 ||
        ranges[0]?.start_date !== start_date || ranges[0]?.end_date !== end_date) {
      blockers.push("Use one identical date range in Search Console and GA4 before comparing reports.");
    }
  }
  admitProduct(inputs, findings, caveats, sources, sourceRecords, evidence, seenDigests);
  admitSite(
    inputs.site_evidence,
    findings,
    caveats,
    sources,
    sourceRecords,
    evidence,
    seenDigests,
  );

  if (sources.length === 0) {
    blockers.push("No valid search, analytics, product, site, or market evidence was admitted.");
  }
  // The stopped packet exposes blockers as missing_evidence. Keep the
  // actionable admission reason even when no analysis turn opens.
  blockers.push(...new Set(findings.map(item => item.message)));

  const sourceKinds = sources.map((source) => source.kind);
  return {
    growth_context: {
      decision: blockers.length === 0 ? "ready" : "needs_more_evidence",
      objective,
      site_url: siteUrl,
      business_context: object(inputs.business_context),
      constraints: object(inputs.constraints),
      evidence,
      sources,
      source_digests: sources.map((source) => source.source_digest),
      source_records: sourceRecords,
      analysis_scope: {
        source_count: sources.length,
        source_kinds: sourceKinds,
        search_rows_exposed: exposedRows(evidence, "search_performance"),
        analytics_rows_exposed: exposedRows(evidence, "analytics_report"),
        max_rows_per_provider_packet: MAX_PROVIDER_ROWS,
        complete_source_packets_bound_by_digest: true,
      },
      caveats,
      blockers,
      validation: {
        status: blockers.length === 0 ? "pass" : "fail",
        findings,
      },
    },
  };
}

function usableReport(packet, provider) {
  return packet.provider === provider && text(packet.property) &&
    ["ready", "usable_with_caveats"].includes(packet.decision) &&
    packet.validation?.status === "pass" && Array.isArray(packet.rows) &&
    ((packet.source_status === "provider_readback" && packet.provider_status === "readback_verified") ||
     (packet.source_status === "supplied_result" && packet.provider_status === "not_called"));
}

function admitSearch(packet, siteUrl, findings, caveats, sources, sourceRecords, evidence, seen) {
  if (Object.keys(packet).length === 0) return;
  const local = [];
  if (text(packet.schema) !== "runx/google-search-console.performance_evidence.v1") {
    local.push(finding("growth.search.schema_invalid", "search evidence schema is not supported"));
  }
  if (!usableReport(packet, "google-search-console")) {
    local.push(finding("growth.search.validation_failed", "search evidence lacks valid report data, source identity or validation"));
  }
  const sourceDigest = text(packet.evidence_digest);
  if (!isDigest(sourceDigest)) {
    local.push(finding("growth.search.digest_missing", "search evidence requires a SHA-256 evidence_digest"));
  }
  if (siteUrl && text(packet.property) && !propertyCovers(text(packet.property), siteUrl)) {
    local.push(finding("growth.search.site_mismatch", "search property does not cover site_url"));
  }
  if (local.length > 0) {
    findings.push(...local);
    return;
  }
  if (!register(sourceDigest, "search_performance", {
    provider: text(packet.provider),
    provider_status: text(packet.provider_status),
    source_status: text(packet.source_status),
    property: text(packet.property),
    decision: text(packet.decision),
  }, sources, sourceRecords, seen)) return;

  const rows = Array.isArray(packet.rows) ? packet.rows : [];
  const packetCaveats = stringArray(packet.caveats);
  caveats.push(...packetCaveats.map((value) => `Search evidence: ${value}`));
  if (rows.length > MAX_PROVIDER_ROWS) {
    caveats.push(`Search analysis view exposes the first ${MAX_PROVIDER_ROWS} rows; the complete packet remains digest-bound.`);
  }
  if (text(packet.provider_status) === "not_called") {
    caveats.push("Search evidence was supplied rather than read through the current runx provider boundary.");
  }
  evidence.push({
    kind: "search_performance",
    source_digest: sourceDigest,
    property: text(packet.property),
    request: object(packet.request),
    rows: rows.slice(0, MAX_PROVIDER_ROWS),
    row_count: integer(packet.row_count, rows.length),
    pagination: object(packet.pagination),
    freshness: object(packet.freshness),
    caveats: packetCaveats,
  });
}

function admitAnalytics(packet, findings, caveats, sources, sourceRecords, evidence, seen) {
  if (Object.keys(packet).length === 0) return;
  const local = [];
  if (text(packet.schema) !== "runx/google-analytics.report_evidence.v1") {
    local.push(finding("growth.analytics.schema_invalid", "analytics evidence schema is not supported"));
  }
  if (!usableReport(packet, "google-analytics")) {
    local.push(finding("growth.analytics.validation_failed", "analytics evidence lacks valid report data, source identity or validation"));
  }
  const sourceDigest = text(packet.evidence_digest);
  if (!isDigest(sourceDigest)) {
    local.push(finding("growth.analytics.digest_missing", "analytics evidence requires a SHA-256 evidence_digest"));
  }
  if (local.length > 0) {
    findings.push(...local);
    return;
  }
  if (!register(sourceDigest, "analytics_report", {
    provider: text(packet.provider),
    provider_status: text(packet.provider_status),
    source_status: text(packet.source_status),
    property: text(packet.property),
    decision: text(packet.decision),
  }, sources, sourceRecords, seen)) return;

  const rows = Array.isArray(packet.rows) ? packet.rows : [];
  const packetCaveats = stringArray(packet.caveats);
  caveats.push(...packetCaveats.map((value) => `Analytics evidence: ${value}`));
  if (rows.length > MAX_PROVIDER_ROWS) {
    caveats.push(`Analytics analysis view exposes the first ${MAX_PROVIDER_ROWS} rows; the complete packet remains digest-bound.`);
  }
  if (text(packet.provider_status) === "not_called") {
    caveats.push("Analytics evidence was supplied rather than read through the current runx provider boundary.");
  }
  evidence.push({
    kind: "analytics_report",
    source_digest: sourceDigest,
    property: text(packet.property),
    report_type: text(packet.report_type),
    request: object(packet.request),
    rows: rows.slice(0, MAX_PROVIDER_ROWS),
    row_count: integer(packet.row_count, rows.length),
    pagination: object(packet.pagination),
    measurement: object(packet.measurement),
    privacy: object(packet.privacy),
    caveats: packetCaveats,
  });
}

function admitProduct(inputs, findings, caveats, sources, records, evidence, seen) {
  const metrics = object(inputs.metric_context);
  const review = object(inputs.product_analytics_review);
  if (!Object.keys(metrics).length && !Object.keys(review).length) return;

  // The producer calculates this digest over the entire native metric
  // context, including the definition, observation time and exclusions.
  const reports = metrics.reports;
  const digests = metrics.source_digests;
  if (metrics.decision !== "ready" || review.decision !== "ready" ||
      review.validation?.status !== "pass" || review.objective !== metrics.objective ||
      !isDigest(review.measurement_digest) || review.measurement_digest !== inputs.measurement_digest ||
      !Array.isArray(reports) || reports.length > 2 || !reports.some(r => r?.name === "current") ||
      !Array.isArray(digests) || !Array.isArray(metrics.comparison_blockers) ||
      !reports.every(r => r?.complete === true && isDigest(r.source_digest) && digests.includes(r.source_digest)) ||
      !Array.isArray(review.findings) || !review.findings.every(f =>
        Array.isArray(f?.source_digests) && f.source_digests.length &&
        f.source_digests.every(d => reports.some(r => r.source_digest === d)))) {
    findings.push(finding("growth.product.unbound", "Supply a ready product review and its unchanged metric context together."));
    return;
  }

  for (const report of reports) {
    if (!register(report.source_digest, "product_report", {
      observed_at: report.observed_at, decision: review.decision,
    }, sources, records, seen)) {
      findings.push(finding("growth.product.duplicate", "A product report repeats another source digest."));
      return;
    }
  }
  evidence.push({ kind: "product_analytics", metric_context: metrics, product_analytics_review: review });
  for (const reason of stringArray(metrics.comparison_blockers)) {
    caveats.push(`Product comparison withheld: ${reason}`);
  }
  for (const note of [...stringArray(metrics.collection_notes), ...stringArray(review.limitations)]) {
    caveats.push(`Product evidence: ${note}`);
  }
  caveats.push("Product aggregates alone cannot identify the same visitors in search or GA4.");
}

function admitSite(value, findings, caveats, sources, sourceRecords, evidence, seen) {
  const records = Array.isArray(value) ? value : [];
  if (records.length > MAX_SITE_SOURCES) {
    findings.push(finding("growth.site_evidence.too_many", `site_evidence cannot exceed ${MAX_SITE_SOURCES} records`));
  }
  records.slice(0, MAX_SITE_SOURCES).forEach((raw, index) => {
    const record = object(raw);
    const sourceDigest = text(record.source_digest || record.evidence_digest || record.content_digest);
    const sourceUri = text(record.source_uri || record.final_url);
    const kind = text(record.kind || "site_evidence");
    const summary = text(record.summary || record.extracted);
    const local = [];

    if (!isDigest(sourceDigest)) {
      local.push(finding("growth.site_evidence.digest_missing", `site evidence ${index} requires a SHA-256 digest`));
    }
    if (!sourceUri) {
      local.push(finding("growth.site_evidence.uri_missing", `site evidence ${index} requires source_uri or final_url`));
    }
    if (!summary) {
      local.push(finding("growth.site_evidence.summary_missing", `site evidence ${index} requires a bounded summary or extracted value`));
    }
    const cut = summary.charCodeAt(MAX_SITE_SUMMARY - 1);
    const summaryView = summary.slice(0, MAX_SITE_SUMMARY - (cut >= 0xd800 && cut <= 0xdbff ? 1 : 0));
    if (summaryView !== summary) caveats.push(`${kind}: analysis text is a bounded prefix; omitted content was not assessed. The complete source identity remains ${sourceDigest}.`);
    if (local.length > 0) {
      findings.push(...local);
      return;
    }
    if (["search_performance", "analytics_report", "product_report", "product_analytics"].includes(kind)) {
      findings.push(finding("growth.site_evidence.kind", "Pass measurement reports through their dedicated inputs."));
      return;
    }
    if (!register(sourceDigest, kind, {
      source_uri: sourceUri,
      observed_at: text(record.observed_at || object(record.provenance).fetched_at),
      decision: text(record.decision),
    }, sources, sourceRecords, seen)) return;

    evidence.push({
      kind,
      source_digest: sourceDigest,
      source_uri: sourceUri,
      observed_at: text(record.observed_at || object(record.provenance).fetched_at),
      summary: summaryView,
    });
    const recordCaveats = stringArray(record.caveats);
    caveats.push(...recordCaveats.map((item) => `${kind}: ${item}`));
  });
}

function register(digest, kind, details, sources, records, seen) {
  if (seen.has(digest)) return false;
  seen.add(digest);
  sources.push({ kind, source_digest: digest, ...details });
  records.push({ source_digest: digest });
  return true;
}

function exposedRows(evidence, kind) {
  const entry = evidence.find((item) => item.kind === kind);
  return entry && Array.isArray(entry.rows) ? entry.rows.length : 0;
}

function propertyCovers(property, siteUrl) {
  try {
    const site = Runx.parseUrl(siteUrl);
    if (property.startsWith("sc-domain:")) {
      const domain = property.slice("sc-domain:".length).toLowerCase();
      const host = site.hostname.toLowerCase();
      return host === domain || host.endsWith(`.${domain}`);
    }
    const selected = Runx.parseUrl(property);
    return selected.origin === site.origin && !selected.username && !selected.password &&
      (site.href.startsWith(selected.href) || selected.href.startsWith(site.href));
  } catch {
    return false;
  }
}

function validSite(value) {
  try {
    const parsed = Runx.parseUrl(value);
    return parsed.protocol === "https:" && Boolean(parsed.hostname);
  } catch {
    return false;
  }
}

function isDigest(value) {
  return /^sha256:[0-9a-f]{64}$/u.test(value);
}

function integer(value, fallback) {
  return Number.isInteger(value) && value >= 0 ? value : fallback;
}

function finding(code, message) {
  return { code, message };
}

function object(value) {
  return value && typeof value === "object" && !Array.isArray(value) ? value : {};
}

function text(value) {
  return typeof value === "string" ? value.trim() : "";
}

function stringArray(value) {
  return Array.isArray(value) ? value.map((item) => text(item)).filter(Boolean) : [];
}
