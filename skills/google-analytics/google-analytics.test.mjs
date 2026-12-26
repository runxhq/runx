import { test } from "node:test";
import assert from "node:assert/strict";
import { normalizeReport } from "./google-analytics.mjs";
const request = { property: "properties/123456", report_type: "standard", date_ranges: [{ start_date: "2026-10-01", end_date: "2026-10-31" }], dimensions: ["landingPage"], metrics: ["sessions"], limit: 2, offset: 0 };
const result = { property: request.property, dimension_headers: [{name: "landingPage"}], metric_headers: [{name: "sessions"}], rows: [{ dimension_values: ["/docs"], metric_values: ["50"] }], row_count: 10, pagination: { returned_rows: 1, complete: true } };
const report = (req=request, data=result) => normalizeReport({request: req, provider_result: data}).report_draft;
test("a short page cannot override a larger reported total", () => {
  const r=report(); assert.equal(r.decision,"usable_with_caveats"); assert.deepEqual(r.pagination,{returned_rows:1,complete:false,next_offset:1});
});
test("a final nonzero-offset page is partial evidence without another page", () => {
  const r=report({...request,offset:9}); assert.equal(r.decision,"usable_with_caveats"); assert.deepEqual(r.pagination,{returned_rows:1,complete:false,next_offset:null});
});
test("unknown totals remain explicit even if a connector says complete", () => {
  const {row_count,...data}=result; const r=report(request,data); assert.equal(r.pagination.complete,false); assert.equal(r.row_count,1); assert.ok(r.caveats.some(c=>c.includes("lower bound")));
});
test("inconsistent counts and skipped or stalled pages block interpretation", () => {
  for(const data of [{...result,pagination:{returned_rows:2,complete:false}},{...result,pagination:{next_offset:5,complete:false}},{...result,rows:[],pagination:{returned_rows:0,complete:false}}]) assert.equal(report(request,data).decision,"blocked");
});
test("one full result and a truly empty result retain complete coverage", () => {
  for(const data of [{...result,row_count:1},{...result,rows:[],row_count:0,pagination:{returned_rows:0,complete:true}}]) {const r=report(request,data); assert.equal(r.validation.status,"pass");assert.equal(r.pagination.complete,true);assert.equal(r.pagination.next_offset,null);}
});

test("partial realtime evidence cannot be continued by offset", () => {
  const query = { property: request.property, report_type: "realtime", dimensions: ["city"], metrics: ["activeUsers"], limit: 1 };
  const partial = {
    ...result, dimension_headers: [{ name: "city" }], metric_headers: [{ name: "activeUsers" }],
    pagination: { complete: false, returned_rows: 1 },
  };
  const packet = report(query, partial);
  assert.deepEqual(packet.pagination, { returned_rows: 1, complete: false, next_offset: null });
  assert.equal(packet.decision, "usable_with_caveats");
  assert.ok(packet.caveats.some((line) => line.includes("limit")));
  assert.equal(report({ ...query, offset: 1 }, partial).decision, "blocked");
  assert.equal(report(query, { ...partial, pagination: { next_offset: 1 } }).decision, "blocked");
});

test("multi-range rows must identify exactly one requested range without masking header drift", () => {
  const dates = [{ ...request.date_ranges[0], name: "first" }, { start_date: "2026-11-01", end_date: "2026-11-30" }];
  for (const query of [
    { ...request, date_ranges: dates },
    { ...request, report_type: "realtime", date_ranges: [], minute_ranges: [
      { start_minutes_ago: 10, end_minutes_ago: 6, name: "first" }, { start_minutes_ago: 5, end_minutes_ago: 0 },
    ] },
  ]) {
    const data = { ...result, dimension_headers: [{ name: "landingPage" }, { name: "dateRange" }],
      rows: ["first", "date_range_1"].map(range => ({ dimension_values: ["/docs", range], metric_values: ["1"] })),
      row_count: 2, pagination: { returned_rows: 2, complete: true } };
    const packet = report(query, data);
    assert.equal(packet.validation.status, "pass");
    assert.equal(packet.rows[1].dimensions.dateRange, "date_range_1");
    assert.equal(report(query, result).decision, "blocked");
    assert.equal(report(query, { ...data, dimension_headers: ["city", "dateRange"] }).decision, "blocked");
    data.rows[1].dimension_values[1] = "foreign";
    assert.equal(report(query, data).decision, "blocked");
  }
});
