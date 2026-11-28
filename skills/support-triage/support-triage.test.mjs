import test from 'node:test';
import assert from 'node:assert/strict';
import finalize, {asked} from './support-triage.mjs';

const request={source:'thread:domain-1',subject:'Domain',body:'I added the DNS records. What should I check next? Also, refund last month.'};
const documents=[{source_id:'docs:domains',text:'Open Settings > Domains and select Verify.'}];
const finish=(read)=>finalize({support_request:request,product_evidence:documents,read:{asks:[],open:[],does:[],reply:null,...read},request_digest:'request-digest',context_digest:'context-digest'}).support_triage_packet;

test('a request goes to the read as a message, its documents as sources and its desks as what the desk does',()=>{
  const given=asked({support_request:{...request,customer_name:'Alex'},product_evidence:documents});
  assert.deepEqual(given.message,{subject:'Domain',text:request.body});
  assert.deepEqual(given.sources,[{id:1,from:'docs:domains',text:documents[0].text}]);
  assert.deepEqual(given.does.map((desk)=>desk.id),['engineering','billing','account','abuse']);
  assert.equal(given.recipient.name,'Alex');
  assert.throws(()=>asked({support_request:request,product_evidence:[...documents,...documents]}),/unique/);
});
test('every ask answered is a reply ready, in the documentation\'s own words',()=>{
  const result=finish({outcome:'reply',asks:[{quote:'What should I check next?',state:'answered',answered_by:[1]}],reply:{text:documents[0].text,sources:[1],answers:[]}});
  assert.equal(result.decision,'ready');assert.equal(result.delivery_status,'not_sent');
  assert.deepEqual(result.draft_email,{subject:'Domain',body:documents[0].text});
  assert.deepEqual(result.asks,[{quote:'What should I check next?',state:'answered',answered_by:['docs:domains']}]);
  assert.deepEqual(result.evidence,[{source_id:request.source,quote:'What should I check next?'},{source_id:'docs:domains',quote:documents[0].text}]);
  assert.equal(result.request_digest,'request-digest');assert.equal(result.context_digest,'context-digest');
});
test('an open ask or a desk called for holds the request, and nothing asked is nothing',()=>{
  const held=finish({outcome:'held',asks:[{quote:'What should I check next?',state:'answered',answered_by:[1]},{quote:'refund last month',state:'does',calls_for:'billing'},{quote:'Also',state:'open'}],open:['Also'],does:[{id:'billing',quote:'refund last month'}]});
  assert.equal(held.decision,'held');assert.equal(held.draft_email,null);assert.deepEqual(held.desks,['billing']);assert.deepEqual(held.open,['Also']);
  assert.equal(finish({outcome:'nothing',does:[{id:'abuse',quote:'x'}]}).decision,'held');
  assert.equal(finish({outcome:'nothing'}).decision,'nothing');
});
