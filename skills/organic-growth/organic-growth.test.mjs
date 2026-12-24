import test from 'node:test';
import assert from 'node:assert/strict';
import {admitGrowthEvidence} from './organic-growth.mjs';
// The native worker supplies this API; this test checks the growth view,
// not native URL parsing or provider execution.
globalThis.Runx={parseUrl(value){const url=new URL(value);return {href:url.href,origin:url.origin,protocol:url.protocol,hostname:url.hostname,username:url.username,password:url.password};}};
test('a long native page remains usable as an explicitly bounded source view',()=>{
  const digest='sha256:'+'a'.repeat(64), source='Evidence-backed product documentation. '.repeat(1000);
  const result=admitGrowthEvidence({objective:'Prioritize improvements to this page.',site_url:'https://example.com/',collection_notes:['Private measurement evidence is unavailable; no traffic conclusion is supported.'],site_evidence:[{final_url:'https://example.com/',content_digest:digest,extracted:source,provenance:{fetched_at:'2026-11-03T00:00:00Z'}}]}).growth_context;
  assert.equal(result.decision,'ready');
  assert.equal(result.sources[0].source_digest,digest);
  assert(result.evidence[0].summary.length<source.length);
  assert(source.startsWith(result.evidence[0].summary));
  assert(result.caveats.some(note=>note.includes('omitted content was not assessed')));
  assert(result.caveats.some(note=>note.includes('Private measurement evidence is unavailable')));
  assert.equal(result.evidence[0].observed_at,'2026-11-03T00:00:00Z');
});

test('the bounded view cannot split an astral Unicode character',()=>{
  const source='A'+'😀'.repeat(10_000);
  const context=admitGrowthEvidence({objective:'Review this page.',site_url:'https://example.com/',site_evidence:[{source_uri:'https://example.com/',content_digest:'sha256:'+'b'.repeat(64),extracted:source}]}).growth_context;
  assert.equal(context.decision,'ready');
  assert(source.startsWith(context.evidence[0].summary));
  assert.doesNotThrow(()=>encodeURIComponent(context.evidence[0].summary));
  assert(context.caveats.some(note=>note.includes('omitted content was not assessed')));
});

test('search property association uses URL origins and bounded property scope',()=>{
  const source_digest='sha256:'+'c'.repeat(64);
  const admit=(property,site_url='https://example.com/')=>admitGrowthEvidence({
    objective:'Review the supplied search evidence.',site_url,
    search_evidence:{schema:'runx/google-search-console.performance_evidence.v1',provider:'google-search-console',source_status:'supplied_result',provider_status:'not_called',decision:'ready',validation:{status:'pass'},evidence_digest:source_digest,property,rows:[]},
  }).growth_context;
  for(const property of ['https://example.com.evil/','https://example.com:8443/','https://user@example.com/','not-a-url','sc-domain:badexample.com']){
    const result=admit(property);
    assert.equal(result.decision,'needs_more_evidence',property);
    assert(result.validation.findings.some(item=>item.code==='growth.search.site_mismatch'),property);
    assert.deepEqual(result.sources,[],property);
  }
  for(const property of ['https://example.com/','https://EXAMPLE.com','https://example.com/guides/','sc-domain:example.com']){
    const result=admit(property);
    assert.equal(result.decision,'ready',property);
    assert.equal(result.sources[0].source_digest,source_digest);
  }
  assert.equal(admit('sc-domain:example.com','https://docs.example.com/').decision,'ready');
  assert.equal(admit('https://example.com/a/','https://example.com/b/').decision,'needs_more_evidence');
});

test('the same report period is required before comparing search with analytics', () => {
  const search = {
    schema: 'runx/google-search-console.performance_evidence.v1',
    decision: 'usable_with_caveats', validation: {status: 'pass'},
    provider: 'google-search-console', provider_status: 'not_called', source_status: 'supplied_result',
    property: 'https://example.com/', evidence_digest: 'sha256:' + 'a'.repeat(64),
    request: {start_date: '2026-11-01', end_date: '2026-11-30'}, rows: []
  };
  const analytics = {
    schema: 'runx/google-analytics.report_evidence.v1',
    decision: 'ready', validation: {status: 'pass'},
    provider: 'google-analytics', provider_status: 'readback_verified', source_status: 'provider_readback',
    property: 'properties/123', evidence_digest: 'sha256:' + 'b'.repeat(64),
    request: {date_ranges: [search.request]}, rows: []
  };
  const admit = (report) => admitGrowthEvidence({
    site_url: 'https://example.com/', objective: 'Compare the two reports.',
    search_evidence: search, analytics_evidence: report
  }).growth_context;
  const ok = admit(analytics);
  assert.equal(ok.decision, 'ready');
  assert.deepEqual(ok.sources.map(source => source.provider_status), ['not_called', 'readback_verified']);
  for (const ranges of [[], [{...search.request, end_date: '2026-12-01'}], [search.request, search.request]]) {
    const result = admit({...analytics, request: {date_ranges: ranges}});
    assert.equal(result.decision, 'needs_more_evidence');
    assert.equal(result.sources.length, 2);
    assert(result.blockers.some(reason => reason.includes('date range')));
  }
  for (const bad of [{property: ''}, {decision: 'unknown'}, {provider_status: 'not_called'}, {provider: 'other'}]) {
    const result = admit({...analytics, ...bad});
    assert.equal(result.decision, 'needs_more_evidence');
    assert.equal(result.sources.length, 1);
  }
});

test('public evidence alone carries its measurement limits into the analysis', () => {
  const result = admitGrowthEvidence({
    objective: 'Review this landing page.', site_url: 'https://example.com/',
    site_evidence: [{final_url: 'https://example.com/', content_digest: 'sha256:' + 'd'.repeat(64), extracted: 'Start here.'}]
  }).growth_context;
  assert.equal(result.decision, 'ready');
  assert(result.caveats.some(note => note.includes('Search Console')));
  assert(result.caveats.some(note => note.includes('GA4')));
});

test('product findings travel with their original measurements and comparison limits', () => {
  const source = 'sha256:' + 'c'.repeat(64);
  const digest = 'sha256:' + 'd'.repeat(64);
  const metric_context = {
    decision: 'ready', objective: 'Check activation.', source_digests: [source],
    reports: [{name: 'current', complete: true, source_digest: source, observed_at: '2026-09-01T00:00:00Z'}],
    comparison_blockers: ['The baseline counts people.'], collection_notes: ['Cached result.']
  };
  const product_analytics_review = {
    decision: 'ready', objective: metric_context.objective, validation: {status: 'pass'},
    measurement_digest: digest, findings: [{source_digests: [source], claim: 'Counts accounts.'}],
    limitations: ['No traffic attribution.']
  };
  const admit = overrides => admitGrowthEvidence({
    objective: 'Check onboarding.', site_url: 'https://example.com/',
    measurement_digest: digest, metric_context, product_analytics_review, ...overrides
  }).growth_context;
  const accepted = admit({});
  assert.equal(accepted.decision, 'ready');
  assert.deepEqual(accepted.source_digests, [source]);
  assert.deepEqual(accepted.evidence[0].metric_context, metric_context);
  assert.deepEqual(accepted.evidence[0].product_analytics_review, product_analytics_review);
  for (const phrase of ['baseline counts people', 'Cached result', 'No traffic attribution']) {
    assert(accepted.caveats.some(note => note.includes(phrase)));
  }
  for (const invalid of [
    {measurement_digest: source}, {metric_context: {}}, {product_analytics_review: {}},
    {product_analytics_review: {...product_analytics_review, findings: [{source_digests: [digest]}]}},
    {metric_context: {...metric_context, decision: 'needs_more_evidence'}}
  ]) {
    const rejected = admit(invalid);
    assert.equal(rejected.decision, 'needs_more_evidence');
    assert(rejected.blockers.some(reason => reason.includes('unchanged metric context')));
  }
});

test('site records cannot claim measurement coverage by naming a provider kind', () => {
  for (const kind of ['analytics_report', 'search_performance', 'product_report']) {
    const result = admitGrowthEvidence({
      objective: 'Check the page.', site_url: 'https://example.com/',
      site_evidence: [{kind, source_digest: 'sha256:' + 'a'.repeat(64), source_uri: 'https://example.com/', summary: 'Page.'}]
    }).growth_context;
    assert.equal(result.decision, 'needs_more_evidence');
    assert.deepEqual(result.sources, []);
  }
});
