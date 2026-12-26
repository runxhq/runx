// Google Analytics 4, run by the person's own runx with their connection's
// token (runx plans/connections.md): properties.list, metadata.get,
// reports.run and reports.run_realtime.
//
// It answers {"refused": why} for input it won't send, and {"unauthorized":
// why} when Google doesn't take the token, so runx renews it once. Anything
// else it can't do it says on stderr and exits non-zero.

import { readFileSync } from "node:fs";

const ADMIN = "https://analyticsadmin.googleapis.com";
const DATA = "https://analyticsdata.googleapis.com";
const GA_PROPERTY = /^properties\/[1-9][0-9]*$/;
const DATE_EXPRESSION = /^(?:\d{4}-\d{2}-\d{2}|today|yesterday|[0-9]+daysAgo)$/;

class Refusal extends Error {}
class Unauthorized extends Error {}

async function google(method, url, query, body) {
  const at = new URL(url);
  for (const [name, value] of Object.entries(query ?? {})) {
    if (value !== undefined) at.searchParams.set(name, String(value));
  }
  const response = await fetch(at, {
    method,
    headers: {
      authorization: `Bearer ${process.env.GOOGLE_ACCESS_TOKEN ?? ""}`,
      accept: "application/json",
      ...(body === undefined ? {} : { "content-type": "application/json" }),
    },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });
  if (response.status === 401) throw new Unauthorized("Google didn't take the connection's token");
  if (!response.ok) throw new Error(`Google Analytics answered ${response.status}: ${(await response.text()).slice(0, 300)}`);
  return await response.json();
}

const isRecord = (value) => Boolean(value) && typeof value === "object" && !Array.isArray(value);
const record = (value) => {
  if (!isRecord(value)) throw new Error("Google Analytics returned an invalid object.");
  return value;
};
const recordArray = (value) => {
  if (value === undefined) return [];
  if (!Array.isArray(value) || value.some((item) => !isRecord(item))) throw new Error("Google Analytics returned an invalid list.");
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
function boundedNameList(value, label, maximum, minimum = 1) {
  if (!Array.isArray(value) || value.length < minimum || value.length > maximum) {
    throw new Refusal(`${label} must contain between ${minimum} and ${maximum} names.`);
  }
  const names = value.map((entry) => requiredPatternText(entry, /^[A-Za-z][A-Za-z0-9_]{0,299}$/, label));
  if (new Set(names).size !== names.length) throw new Refusal(`${label} must not contain duplicates.`);
  return names;
}
function optionalRecord(value, label) {
  if (value === undefined) return undefined;
  if (!isRecord(value)) throw new Refusal(`${label} must be an object.`);
  return value;
}
function optionalRecordArray(value, label, maximum) {
  if (value === undefined) return undefined;
  if (!Array.isArray(value) || value.length > maximum || value.some((item) => !isRecord(item))) {
    throw new Refusal(`${label} must be an array of at most ${maximum} objects.`);
  }
  return value;
}
function boundedResponseInteger(value, maximum, label) {
  const number = typeof value === "string" && /^\d+$/.test(value) ? Number(value) : value;
  if (!Number.isSafeInteger(number) || number < 0 || number > maximum) throw new Error(`Google Analytics returned an invalid ${label}.`);
  return number;
}
function responseStringArray(value, maximum) {
  if (value === undefined) return [];
  if (!Array.isArray(value) || value.length > maximum || value.some((item) => typeof item !== "string")) {
    throw new Error("Google Analytics returned an invalid string list.");
  }
  return value;
}
const optionalScalar = (value) => (typeof value === "string" || typeof value === "number" ? value : "");
const deepCamelValue = (value) => Array.isArray(value)
  ? value.map(deepCamelValue)
  : isRecord(value)
    ? Object.fromEntries(Object.entries(value).map(([key, entry]) => [key.replace(/_([a-z])/g, (_m, letter) => letter.toUpperCase()), deepCamelValue(entry)]))
    : value;
const deepSnakeValue = (value) => Array.isArray(value)
  ? value.map(deepSnakeValue)
  : isRecord(value)
    ? Object.fromEntries(Object.entries(value).map(([key, entry]) => [key.replace(/([a-z0-9])([A-Z])/g, "$1_$2").toLowerCase(), deepSnakeValue(entry)]))
    : value;
const deepSnakeRecord = (value) => (isRecord(value) ? deepSnakeValue(value) : {});
const deepSnakeArray = (value) => (Array.isArray(value) ? value.map(deepSnakeValue) : []);

const requiredGaProperty = (value) => requiredPatternText(value, GA_PROPERTY, "property");
const requiredDateExpression = (value, label) => requiredPatternText(value, DATE_EXPRESSION, label);

function requiredDateRanges(value) {
  if (!Array.isArray(value) || value.length === 0 || value.length > 4) throw new Refusal("date_ranges must contain between one and four ranges.");
  return value.map((candidate, index) => {
    if (!isRecord(candidate)) throw new Refusal(`date_ranges[${index}] must be an object.`);
    const startDate = requiredDateExpression(candidate.start_date, `date_ranges[${index}].start_date`);
    const endDate = requiredDateExpression(candidate.end_date, `date_ranges[${index}].end_date`);
    if (/^\d{4}-\d{2}-\d{2}$/.test(startDate) && /^\d{4}-\d{2}-\d{2}$/.test(endDate) && startDate > endDate) {
      throw new Refusal(`date_ranges[${index}] start_date must not be later than end_date.`);
    }
    return { start_date: startDate, end_date: endDate, ...(optionalText(candidate.name, 100) ? { name: optionalText(candidate.name, 100) } : {}) };
  });
}

function optionalMinuteRanges(value) {
  if (value === undefined) return undefined;
  if (!Array.isArray(value) || value.length === 0 || value.length > 2) throw new Refusal("minute_ranges must contain one or two ranges.");
  return value.map((candidate, index) => {
    if (!isRecord(candidate)) throw new Refusal(`minute_ranges[${index}] must be an object.`);
    // Standard properties allow 29 minutes back, Analytics 360 allows 59.
    // Google enforces the property tier. Keep the default at 29 for both.
    const start = boundedInteger(candidate.start_minutes_ago, 0, 59, 29, `minute_ranges[${index}].start_minutes_ago`);
    const end = boundedInteger(candidate.end_minutes_ago, 0, 59, 0, `minute_ranges[${index}].end_minutes_ago`);
    if (start < end) throw new Refusal("minute range start_minutes_ago must be at least end_minutes_ago.");
    return { start_minutes_ago: start, end_minutes_ago: end, ...(optionalText(candidate.name, 100) ? { name: optionalText(candidate.name, 100) } : {}) };
  });
}

async function listProperties() {
  const properties = [];
  const seenTokens = new Set();
  let pageToken;
  do {
    const response = record(await google("GET", `${ADMIN}/v1beta/accountSummaries`, { pageSize: 200, pageToken }));
    for (const account of recordArray(response.accountSummaries)) {
      const accountName = requiredPatternText(account.account, /^accounts\/[1-9][0-9]*$/, "account resource");
      const accountDisplayName = optionalText(account.displayName, 500) ?? "";
      for (const property of recordArray(account.propertySummaries)) {
        properties.push({
          property: requiredGaProperty(property.property),
          display_name: optionalText(property.displayName, 500) ?? "",
          parent: optionalText(property.parent, 200) ?? accountName,
          account: accountName,
          account_display_name: accountDisplayName,
        });
      }
    }
    pageToken = response.nextPageToken;
    if (pageToken !== undefined && pageToken !== "") {
      if (typeof pageToken !== "string") throw new Error("Google Analytics returned an invalid page token.");
      if (seenTokens.has(pageToken)) throw new Error("Google Analytics repeated a property page token.");
      seenTokens.add(pageToken);
    }
    if (properties.length > 10_000) throw new Error("Google Analytics properties.list exceeded the bounded property limit.");
  } while (pageToken);
  return { properties };
}

function normalizeMetadataField(value) {
  return {
    name: requiredText(value.apiName, 300, "metadata apiName"),
    ui_name: optionalText(value.uiName, 500) ?? "",
    description: optionalText(value.description, 4_000) ?? "",
    category: optionalText(value.category, 500) ?? "",
    deprecated: Array.isArray(value.deprecatedApiNames) && value.deprecatedApiNames.length > 0,
    ...(Array.isArray(value.allowedInSegments) ? { allowed_in_segments: responseStringArray(value.allowedInSegments, 100) } : {}),
    ...(optionalText(value.type, 100) ? { type: optionalText(value.type, 100) } : {}),
    ...(optionalText(value.expression, 1_000) ? { expression: optionalText(value.expression, 1_000) } : {}),
  };
}

async function getMetadata(input) {
  const property = requiredGaProperty(input.property);
  const response = record(await google("GET", `${DATA}/v1beta/${property}/metadata`));
  return {
    property,
    dimensions: recordArray(response.dimensions).map(normalizeMetadataField),
    metrics: recordArray(response.metrics).map(normalizeMetadataField),
    fetched_at: new Date().toISOString(),
  };
}

function standardReportRequest(input, dimensions, metrics, limit, offset) {
  const dateRanges = requiredDateRanges(input.date_ranges);
  const dimensionFilter = optionalRecord(input.dimension_filter, "dimension_filter");
  const metricFilter = optionalRecord(input.metric_filter, "metric_filter");
  const orderBys = optionalRecordArray(input.order_bys, "order_bys", 10);
  const currencyCode = optionalText(input.currency_code, 3);
  return {
    stableRequest: {
      report_type: "standard",
      date_ranges: dateRanges,
      dimensions,
      metrics,
      ...(dimensionFilter ? { dimension_filter: dimensionFilter } : {}),
      ...(metricFilter ? { metric_filter: metricFilter } : {}),
      ...(orderBys ? { order_bys: orderBys } : {}),
      ...(currencyCode ? { currency_code: currencyCode.toUpperCase() } : {}),
      limit,
      offset,
    },
    providerBody: {
      dateRanges: dateRanges.map((range) => ({ startDate: range.start_date, endDate: range.end_date, ...(range.name ? { name: range.name } : {}) })),
      dimensions: dimensions.map((name) => ({ name })),
      metrics: metrics.map((name) => ({ name })),
      ...(dimensionFilter ? { dimensionFilter: deepCamelValue(dimensionFilter) } : {}),
      ...(metricFilter ? { metricFilter: deepCamelValue(metricFilter) } : {}),
      ...(orderBys ? { orderBys: orderBys.map(deepCamelValue) } : {}),
      ...(currencyCode ? { currencyCode: currencyCode.toUpperCase() } : {}),
      limit: String(limit),
      offset: String(offset),
      returnPropertyQuota: true,
    },
  };
}

function realtimeReportRequest(input, dimensions, metrics, limit) {
  const dimensionFilter = optionalRecord(input.dimension_filter, "dimension_filter");
  const metricFilter = optionalRecord(input.metric_filter, "metric_filter");
  const minuteRanges = optionalMinuteRanges(input.minute_ranges);
  return {
    stableRequest: {
      report_type: "realtime",
      dimensions,
      metrics,
      ...(dimensionFilter ? { dimension_filter: dimensionFilter } : {}),
      ...(metricFilter ? { metric_filter: metricFilter } : {}),
      ...(minuteRanges ? { minute_ranges: minuteRanges } : {}),
      limit,
    },
    providerBody: {
      dimensions: dimensions.map((name) => ({ name })),
      metrics: metrics.map((name) => ({ name })),
      ...(dimensionFilter ? { dimensionFilter: deepCamelValue(dimensionFilter) } : {}),
      ...(metricFilter ? { metricFilter: deepCamelValue(metricFilter) } : {}),
      ...(minuteRanges ? { minuteRanges: minuteRanges.map((range) => ({ startMinutesAgo: range.start_minutes_ago, endMinutesAgo: range.end_minutes_ago, ...(range.name ? { name: range.name } : {}) })) } : {}),
      limit: String(limit),
      returnPropertyQuota: true,
    },
  };
}

function normalizeReport(value, property, request, limit, offset) {
  const response = record(value);
  const rows = recordArray(response.rows).map((row) => ({
    dimension_values: recordArray(row.dimensionValues).map((entry) => optionalScalar(entry.value)),
    metric_values: recordArray(row.metricValues).map((entry) => optionalScalar(entry.value)),
  }));
  const rowCount = response.rowCount === undefined ? undefined : boundedResponseInteger(response.rowCount, Number.MAX_SAFE_INTEGER, "rowCount");
  const nextOffset = offset + rows.length;
  if (!Number.isSafeInteger(nextOffset) || (rowCount !== undefined && rows.length > 0 && nextOffset > rowCount)) {
    throw new Error("Google Analytics returned rows inconsistent with its total row count.");
  }
  const complete = rowCount === undefined ? rows.length < limit : nextOffset >= rowCount;
  if (!complete && rows.length === 0) throw new Error("Google Analytics returned an empty page before the reported end of the query.");
  const metadata = isRecord(response.metadata) ? response.metadata : {};
  return {
    property,
    request,
    dimension_headers: recordArray(response.dimensionHeaders).map((header) => ({ name: requiredText(header.name, 300, "dimension header name"), type: "" })),
    metric_headers: recordArray(response.metricHeaders).map((header) => ({ name: requiredText(header.name, 300, "metric header name"), type: optionalText(header.type, 100) ?? "" })),
    rows,
    ...(rowCount === undefined ? {} : { row_count: rowCount }),
    pagination: { returned_rows: rows.length, complete, ...(complete || request.report_type === "realtime" ? {} : { next_offset: nextOffset }) },
    metadata: {
      subject_to_thresholding: Boolean(metadata.subjectToThresholding),
      data_loss_from_other_row: Boolean(metadata.dataLossFromOtherRow),
      sampling_metadatas: deepSnakeArray(metadata.samplingMetadatas),
      schema_restriction_response: deepSnakeRecord(metadata.schemaRestrictionResponse),
      currency_code: optionalText(metadata.currencyCode, 20) ?? "",
      time_zone: optionalText(metadata.timeZone, 100) ?? "",
      empty_reason: optionalText(metadata.emptyReason, 1_000) ?? "",
    },
    property_quota: deepSnakeRecord(response.propertyQuota),
    fetched_at: new Date().toISOString(),
  };
}

async function runReport(input, realtime) {
  const property = requiredGaProperty(input.property);
  const dimensions = boundedNameList(input.dimensions, "dimensions", 9, 0);
  const metrics = boundedNameList(input.metrics, "metrics", 10);
  const limit = boundedInteger(input.limit, 1, 100_000, 1_000, "limit");
  const offset = boundedInteger(input.offset, 0, realtime ? 0 : Number.MAX_SAFE_INTEGER, 0, "offset");
  const request = realtime ? realtimeReportRequest(input, dimensions, metrics, limit) : standardReportRequest(input, dimensions, metrics, limit, offset);
  const answer = await google("POST", `${DATA}/v1beta/${property}:${realtime ? "runRealtimeReport" : "runReport"}`, undefined, request.providerBody);
  return normalizeReport(answer, property, request.stableRequest, limit, offset);
}

const operations = {
  "properties.list": listProperties,
  "metadata.get": getMetadata,
  "reports.run": (input) => runReport(input, false),
  "reports.run_realtime": (input) => runReport(input, true),
};

const input = JSON.parse(process.env.RUNX_INPUTS_JSON ?? readFileSync(process.env.RUNX_INPUTS_PATH, "utf8"));
const operation = operations[input.connector_operation];
if (!operation) {
  process.stderr.write(`google.analytics has no operation ${input.connector_operation}\n`);
  process.exit(2);
}
try {
  process.stdout.write(`${JSON.stringify(await operation(input))}\n`);
} catch (error) {
  if (error instanceof Refusal) process.stdout.write(`${JSON.stringify({ refused: error.message })}\n`);
  else if (error instanceof Unauthorized) process.stdout.write(`${JSON.stringify({ unauthorized: error.message })}\n`);
  else {
    process.stderr.write(`${error?.message ?? error}\n`);
    process.exit(1);
  }
}
