import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import test from "node:test";

const tool = fileURLToPath(new URL("../tools/google/analytics/analytics.mjs", import.meta.url));

// Exercise the shipped process. Only fetch is replaced. An extra call is a failure.
function invoke(input, pages) {
  const stub = `
    import assert from "node:assert/strict";
    const pages = ${JSON.stringify(pages)};
    globalThis.fetch = async (url, init) => {
      const page = pages.shift();
      assert.ok(page, "unexpected provider request");
      assert.equal(init.headers.authorization, "Bearer test");
      assert.equal(String(url), page.url);
      assert.equal(init.method, page.method ?? "GET");
      if (page.body) assert.deepEqual(JSON.parse(init.body), page.body);
      return Response.json(page.result);
    };
    process.on("beforeExit", () => assert.equal(pages.length, 0));
  `;
  return spawnSync(process.execPath, ["--import", "data:text/javascript," + encodeURIComponent(stub), tool], {
    encoding: "utf8", env: { GOOGLE_ACCESS_TOKEN: "test", RUNX_INPUTS_JSON: JSON.stringify(input) },
  });
}

const list = { connector_operation: "properties.list" };
const first = "https://analyticsadmin.googleapis.com/v1beta/accountSummaries?pageSize=200";
test("property discovery follows empty pages and returns account resources, preserving subproperty parents", () => {
  const answer = invoke(list, [
    { url: first, result: { nextPageToken: "more" } },
    { url: first + "&pageToken=more", result: { accountSummaries: [{
      name: "accountSummaries/8", account: "accounts/8", displayName: "Test",
      propertySummaries: [{ property: "properties/2" }, { property: "properties/3", parent: "properties/2" }],
    }] } },
  ]);
  assert.equal(answer.status, 0, answer.stderr);
  assert.deepEqual(JSON.parse(answer.stdout).properties.map(({ account, parent }) => [account, parent]), [
    ["accounts/8", "accounts/8"], ["accounts/8", "properties/2"],
  ]);
});

test("a cycle of empty property pages stops before repeating any request", () => {
  const answer = invoke(list, [
    { url: first, result: { nextPageToken: "a" } },
    { url: first + "&pageToken=a", result: { nextPageToken: "b" } },
    { url: first + "&pageToken=b", result: { nextPageToken: "a" } },
  ]);
  assert.equal(answer.status, 1);
  assert.match(answer.stderr, /repeated.*page token/i);
  assert.equal(answer.stdout, "");
});

test("a partial realtime report offers no unsupported offset", () => {
  const answer = invoke({
    connector_operation: "reports.run_realtime", property: "properties/2", dimensions: ["city"], metrics: ["activeUsers"], limit: 1,
  }, [{
    method: "POST", url: "https://analyticsdata.googleapis.com/v1beta/properties/2:runRealtimeReport",
    body: { dimensions: [{ name: "city" }], metrics: [{ name: "activeUsers" }], limit: "1", returnPropertyQuota: true },
    result: { rowCount: 2, rows: [{ dimensionValues: [{ value: "Sydney" }], metricValues: [{ value: "4" }] }] },
  }]);
  assert.equal(answer.status, 0, answer.stderr);
  assert.deepEqual(JSON.parse(answer.stdout).pagination, { complete: false, returned_rows: 1 });
});

test("a standard report preserves a continuation and the absence of a total", () => {
  const answer = invoke({
    connector_operation: "reports.run", property: "properties/2", dimensions: [], metrics: ["sessions"],
    date_ranges: [{ start_date: "7daysAgo", end_date: "yesterday" }], limit: 1, offset: 5,
  }, [{
    method: "POST", url: "https://analyticsdata.googleapis.com/v1beta/properties/2:runReport",
    body: { dimensions: [], metrics: [{ name: "sessions" }], dateRanges: [{ startDate: "7daysAgo", endDate: "yesterday" }],
      limit: "1", offset: "5", returnPropertyQuota: true },
    result: { rows: [{ metricValues: [{ value: "0" }] }] },
  }]);
  assert.equal(answer.status, 0, answer.stderr);
  const data = JSON.parse(answer.stdout);
  assert.deepEqual(data.pagination, { complete: false, returned_rows: 1, next_offset: 6 });
  assert.equal(Object.hasOwn(data, "row_count"), false);
});

test("realtime accepts the Analytics 360 window and rejects unsupported continuations before dispatch", () => {
  const input = { connector_operation: "reports.run_realtime", property: "properties/2", dimensions: [], metrics: ["activeUsers"],
    minute_ranges: [{ start_minutes_ago: 59, end_minutes_ago: 30 }] };
  const answer = invoke(input, [{
    method: "POST", url: "https://analyticsdata.googleapis.com/v1beta/properties/2:runRealtimeReport",
    body: { dimensions: [], metrics: [{ name: "activeUsers" }], limit: "1000", returnPropertyQuota: true,
      minuteRanges: [{ startMinutesAgo: 59, endMinutesAgo: 30 }] },
    result: { rowCount: 0 },
  }]);
  assert.equal(answer.status, 0, answer.stderr);
  assert.deepEqual(JSON.parse(answer.stdout).pagination, { complete: true, returned_rows: 0 });
  for (const bad of [{ offset: 1 }, { minute_ranges: [{ start_minutes_ago: 60, end_minutes_ago: 0 }] },
    { minute_ranges: Array(3).fill(input.minute_ranges[0]) }]) {
    const refusal = invoke({ ...input, ...bad }, []);
    assert.equal(refusal.status, 0, refusal.stderr);
    assert.ok(JSON.parse(refusal.stdout).refused);
  }
});
