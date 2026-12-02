// Google Search Console, run by the person's own runx with their
// connection's token (runx plans/connections.md): sites.list,
// search.analytics.query, url.inspect, sitemaps.list, sitemaps.get and
// sitemaps.submit, which is read back from the sitemaps Search Console holds.
//
// It answers {"refused": why} for input it won't send, and {"unauthorized":
// why} when Google doesn't take the token, so runx renews it once. Anything
// else it can't do it says on stderr and exits non-zero.

import { readFileSync } from "node:fs";

const APIS = "https://www.googleapis.com";
const SEARCH_CONSOLE = "https://searchconsole.googleapis.com";
const IDEMPOTENCY_KEY = /^[A-Za-z0-9][A-Za-z0-9._:-]{7,199}$/;
const DIMENSIONS = new Set(["query", "page", "country", "device", "date", "hour", "searchAppearance"]);
const SEARCH_TYPES = new Set(["web", "image", "video", "news", "googleNews", "discover"]);
const DATA_STATES = new Set(["final", "all", "hourly_all"]);

class Refusal extends Error {}
class Unauthorized extends Error {}
/** Set once Search Console took a submission: from then on, whatever goes wrong may have submitted it. */
let performed = false;

async function google(method, url, body) {
  const response = await fetch(url, {
    method,
    headers: {
      authorization: `Bearer ${process.env.GOOGLE_ACCESS_TOKEN ?? ""}`,
      accept: "application/json",
      ...(body === undefined ? {} : { "content-type": "application/json" }),
    },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });
  if (response.status === 401) throw new Unauthorized("Google didn't take the connection's token");
  if (!response.ok) throw new Error(`Search Console answered ${response.status}: ${(await response.text()).slice(0, 300)}`);
  const text = await response.text();
  return text ? JSON.parse(text) : {};
}

const isRecord = (value) => Boolean(value) && typeof value === "object" && !Array.isArray(value);
const record = (value) => {
  if (!isRecord(value)) throw new Error("Search Console returned an invalid object.");
  return value;
};
const recordArray = (value) => {
  if (value === undefined) return [];
  if (!Array.isArray(value) || value.some((item) => !isRecord(item))) throw new Error("Search Console returned an invalid list.");
  return value;
};
function requiredText(value, maximum, label) {
  if (typeof value !== "string" || !value.trim() || value.trim().length > maximum) {
    throw new Refusal(`${label} must be a non-empty string of at most ${maximum} characters.`);
  }
  return value.trim();
}
const optionalText = (value, maximum) => (typeof value === "string" && value.trim() ? value.trim().slice(0, maximum) : undefined);
function requiredPatternText(value, pattern, label) {
  const text = requiredText(value, 4_000, label);
  if (!pattern.test(text)) throw new Refusal(`${label} has an invalid format.`);
  return text;
}
function boundedInteger(value, minimum, maximum, fallback, label) {
  const resolved = value === undefined ? fallback : value;
  if (!Number.isSafeInteger(resolved) || resolved < minimum || resolved > maximum) {
    throw new Refusal(`${label} must be an integer between ${minimum} and ${maximum}.`);
  }
  return resolved;
}
function optionalEnum(value, allowed, fallback, label) {
  const resolved = value === undefined ? fallback : requiredText(value, 100, label);
  if (!allowed.has(resolved)) throw new Refusal(`${label} is not supported.`);
  return resolved;
}
function boundedResponseInteger(value, maximum, label) {
  if (value === undefined) return 0;
  const number = typeof value === "string" && /^\d+$/.test(value) ? Number(value) : value;
  if (!Number.isSafeInteger(number) || number < 0 || number > maximum) throw new Error(`Search Console returned an invalid ${label}.`);
  return number;
}
function responseStringArray(value, maximum) {
  if (value === undefined) return [];
  if (!Array.isArray(value) || value.length > maximum || value.some((item) => typeof item !== "string")) throw new Error("Search Console returned an invalid string list.");
  return value;
}
const deepSnakeValue = (value) => Array.isArray(value)
  ? value.map(deepSnakeValue)
  : isRecord(value)
    ? Object.fromEntries(Object.entries(value).map(([key, entry]) => [key.replace(/([a-z0-9])([A-Z])/g, "$1_$2").toLowerCase(), deepSnakeValue(entry)]))
    : value;
const deepSnakeRecord = (value) => (isRecord(value) ? deepSnakeValue(value) : {});

const isDomain = (value) => value.length <= 253 && value.split(".").length >= 2
  && value.split(".").every((label) => /^[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?$/.test(label));

function requiredProperty(value) {
  const property = requiredText(value, 2_000, "property");
  if (property.startsWith("sc-domain:")) {
    if (!isDomain(property.slice("sc-domain:".length))) throw new Refusal("property must be an HTTP(S) URL-prefix or sc-domain property.");
    return property;
  }
  let url;
  try { url = new URL(property); } catch { throw new Refusal("property must be an HTTP(S) URL-prefix or sc-domain property."); }
  if (!["http:", "https:"].includes(url.protocol) || url.username || url.password || url.search || url.hash) {
    throw new Refusal("property must be an HTTP(S) URL-prefix or sc-domain property.");
  }
  return property;
}

function requiredWebUrl(value, label) {
  const text = requiredText(value, 4_000, label);
  let url;
  try { url = new URL(text); } catch { throw new Refusal(`${label} must be an absolute HTTP(S) URL.`); }
  if (!["http:", "https:"].includes(url.protocol) || url.username || url.password || url.hash) {
    throw new Refusal(`${label} must be an absolute HTTP(S) URL without credentials or a fragment.`);
  }
  return text;
}

function assertCovers(property, candidate, label) {
  const url = new URL(candidate);
  if (property.startsWith("sc-domain:")) {
    const domain = property.slice("sc-domain:".length).toLowerCase();
    const hostname = url.hostname.toLowerCase();
    if (hostname !== domain && !hostname.endsWith(`.${domain}`)) throw new Refusal(`${label} is outside the Search Console property.`);
    return;
  }
  if (!candidate.startsWith(property)) throw new Refusal(`${label} is outside the Search Console property.`);
}

function finiteNumber(value, label) {
  const number = typeof value === "string" && value.trim() ? Number(value) : value;
  if (typeof number !== "number" || !Number.isFinite(number)) throw new Error(`Search Console returned an invalid ${label}.`);
  return number;
}

const sitesPath = (property) => `${APIS}/webmasters/v3/sites/${encodeURIComponent(property)}`;

function normalizeSitemap(value, property) {
  const sitemapUrl = requiredWebUrl(value.path, "sitemap path");
  return {
    property,
    sitemap_url: sitemapUrl,
    status: value.isPending ? "pending" : "processed",
    last_submitted: optionalText(value.lastSubmitted, 100) ?? "",
    last_downloaded: optionalText(value.lastDownloaded, 100) ?? "",
    error_count: boundedResponseInteger(value.errors, 1_000_000_000, "sitemap errors"),
    warning_count: boundedResponseInteger(value.warnings, 1_000_000_000, "sitemap warnings"),
  };
}

async function listSites() {
  const response = record(await google("GET", `${APIS}/webmasters/v3/sites`));
  return {
    sites: recordArray(response.siteEntry).map((site) => ({
      property: requiredProperty(site.siteUrl),
      permission_level: optionalText(site.permissionLevel, 100) ?? "unknown",
    })),
  };
}

async function queryPerformance(input) {
  const property = requiredProperty(input.property);
  const startDate = requiredPatternText(input.start_date, /^\d{4}-\d{2}-\d{2}$/, "start_date");
  const endDate = requiredPatternText(input.end_date, /^\d{4}-\d{2}-\d{2}$/, "end_date");
  if (startDate > endDate) throw new Refusal("start_date must not be later than end_date.");
  const dimensions = input.dimensions === undefined ? ["page"] : input.dimensions;
  if (!Array.isArray(dimensions) || dimensions.length > 7 || dimensions.some((dimension) => !DIMENSIONS.has(dimension))) {
    throw new Refusal("dimensions contains an unsupported Search Console dimension.");
  }
  if (new Set(dimensions).size !== dimensions.length) throw new Refusal("dimensions must not contain duplicates.");
  const searchType = optionalEnum(input.search_type, SEARCH_TYPES, "web", "search_type");
  const dataState = optionalEnum(input.data_state, DATA_STATES, "final", "data_state");
  if (dataState === "hourly_all" && !dimensions.includes("hour")) throw new Refusal("hourly_all data_state requires the hour dimension.");
  if (dimensions.includes("hour") && dataState !== "hourly_all") throw new Refusal("The hour dimension requires hourly_all data_state.");
  const rowLimit = boundedInteger(input.row_limit, 1, 25_000, 1_000, "row_limit");
  const startRow = boundedInteger(input.start_row, 0, Number.MAX_SAFE_INTEGER, 0, "start_row");
  const response = record(await google("POST", `${sitesPath(property)}/searchAnalytics/query`, {
    startDate, endDate, dimensions, type: searchType, dataState, rowLimit, startRow,
  }));
  const rows = recordArray(response.rows).map((row) => {
    if (!Array.isArray(row.keys) || row.keys.length !== dimensions.length || row.keys.some((key) => typeof key !== "string")) {
      throw new Error("Search Console returned invalid row keys.");
    }
    return {
      keys: row.keys,
      clicks: finiteNumber(row.clicks, "row clicks"),
      impressions: finiteNumber(row.impressions, "row impressions"),
      ctr: finiteNumber(row.ctr, "row ctr"),
      position: finiteNumber(row.position, "row position"),
    };
  });
  const complete = rows.length < rowLimit;
  return {
    property,
    start_date: startDate,
    end_date: endDate,
    dimensions,
    search_type: searchType,
    data_state: dataState,
    rows,
    row_count: rows.length,
    aggregation_type: optionalText(response.responseAggregationType, 100) ?? "",
    metadata: deepSnakeRecord(response.metadata),
    pagination: { start_row: startRow, row_limit: rowLimit, returned_rows: rows.length, complete, ...(complete ? {} : { next_start_row: startRow + rows.length }) },
    fetched_at: new Date().toISOString(),
  };
}

async function inspectUrl(input) {
  const property = requiredProperty(input.property);
  const inspectionUrl = requiredWebUrl(input.inspection_url, "inspection_url");
  assertCovers(property, inspectionUrl, "inspection_url");
  const languageCode = optionalText(input.language_code, 35) ?? "en-US";
  const response = record(await google("POST", `${SEARCH_CONSOLE}/v1/urlInspection/index:inspect`, { inspectionUrl, siteUrl: property, languageCode }));
  const inspection = record(response.inspectionResult);
  const index = record(inspection.indexStatusResult);
  return {
    property,
    inspection_url: inspectionUrl,
    verdict: optionalText(index.verdict, 100) ?? "",
    coverage_state: optionalText(index.coverageState, 500) ?? "",
    robots_txt_state: optionalText(index.robotsTxtState, 100) ?? "",
    indexing_state: optionalText(index.indexingState, 100) ?? "",
    page_fetch_state: optionalText(index.pageFetchState, 100) ?? "",
    crawled_as: optionalText(index.crawledAs, 100) ?? "",
    last_crawl_time: optionalText(index.lastCrawlTime, 100) ?? "",
    referring_urls: responseStringArray(index.referringUrls, 1_000),
    sitemap: responseStringArray(index.sitemap, 1_000),
    amp: deepSnakeRecord(inspection.ampResult),
    mobile_usability: deepSnakeRecord(inspection.mobileUsabilityResult),
    rich_results: deepSnakeRecord(inspection.richResultsResult),
    inspection_link: optionalText(inspection.inspectionResultLink, 4_000) ?? "",
    fetched_at: new Date().toISOString(),
  };
}

async function listSitemaps(input) {
  const property = requiredProperty(input.property);
  const response = record(await google("GET", `${sitesPath(property)}/sitemaps`));
  return { property, sitemaps: recordArray(response.sitemap).map((sitemap) => normalizeSitemap(sitemap, property)) };
}

async function getSitemap(input) {
  const property = requiredProperty(input.property);
  const sitemapUrl = requiredWebUrl(input.sitemap_url, "sitemap_url");
  assertCovers(property, sitemapUrl, "sitemap_url");
  const sitemap = normalizeSitemap(record(await google("GET", `${sitesPath(property)}/sitemaps/${encodeURIComponent(sitemapUrl)}`)), property);
  if (sitemap.sitemap_url !== sitemapUrl) throw new Error("Search Console returned a different sitemap URL.");
  return sitemap;
}

// sitemaps.submit: submitting a sitemap again changes nothing more, so a
// retry is safe; it's read back as one of the sitemaps Search Console holds.
async function submitSitemap(input) {
  const property = requiredProperty(input.property);
  const sitemapUrl = requiredWebUrl(input.sitemap_url, "sitemap_url");
  assertCovers(property, sitemapUrl, "sitemap_url");
  const idempotencyKey = requiredPatternText(input.idempotency_key, IDEMPOTENCY_KEY, "idempotency_key");
  if (input.phase === "readback") {
    const sitemap = await getSitemap({ property, sitemap_url: sitemapUrl });
    return { property, sitemap_url: sitemap.sitemap_url, accepted_at: input.acknowledgement?.accepted_at ?? "", idempotency_key: idempotencyKey };
  }
  performed = true;
  await google("PUT", `${sitesPath(property)}/sitemaps/${encodeURIComponent(sitemapUrl)}`);
  return { property, sitemap_url: sitemapUrl, accepted_at: new Date().toISOString(), idempotency_key: idempotencyKey };
}

const operations = {
  "sites.list": listSites,
  "search.analytics.query": queryPerformance,
  "url.inspect": inspectUrl,
  "sitemaps.list": listSitemaps,
  "sitemaps.get": getSitemap,
  "sitemaps.submit": submitSitemap,
};

const input = JSON.parse(process.env.RUNX_INPUTS_JSON ?? readFileSync(process.env.RUNX_INPUTS_PATH, "utf8"));
const operation = operations[input.connector_operation];
if (!operation) {
  process.stderr.write(`google.search-console has no operation ${input.connector_operation}\n`);
  process.exit(2);
}
try {
  process.stdout.write(`${JSON.stringify(await operation(input))}\n`);
} catch (error) {
  if (!performed && error instanceof Refusal) process.stdout.write(`${JSON.stringify({ refused: error.message })}\n`);
  else if (!performed && error instanceof Unauthorized) process.stdout.write(`${JSON.stringify({ unauthorized: error.message })}\n`);
  else {
    process.stderr.write(`${error?.message ?? error}\n`);
    process.exit(1);
  }
}
