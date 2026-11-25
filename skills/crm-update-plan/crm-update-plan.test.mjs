import assert from "node:assert/strict";
import {test} from "node:test";
import {finalizeUpdates, reading} from "./crm-update-plan.mjs";
const read=(value,citations)=>({decision:"ready",value,citations});
const base={transcript:"Clear the secondary email.",crm_records:[{id:"northstar",email:"old@example.test"}],crm_schema:{allowed_fields:["email"]},extraction:read({northstar:{email:""}},[{pointer:"/northstar/email",quote:"Clear the secondary email."}]),transcript_digest:"sha256:"+"a".repeat(64),records_digest:"sha256:"+"b".repeat(64)};
const run=(change={})=>finalizeUpdates({...base,...change}).crm_update_proposal;
test("extract reads each record the call changes by id, its allowlisted fields described and the record shown as it stands",()=>{
 const {schema,objective}=reading(base);
 assert.deepEqual(schema,{type:"object",additionalProperties:false,properties:{northstar:{type:"object",description:'This record as it stands now: {"email":"old@example.test"}',additionalProperties:true,properties:{email:{description:"Its final value as the call states it."}}}}});
 assert.match(objective,/Use an empty string only for a field the call explicitly clears/);
});
test("deliberate clearing preserves the before value, the empty value and the exact transcript quote",()=>{
 const result=run();assert.equal(result.decision,"proposed");assert.equal(result.updates[0].from,"old@example.test");assert.equal(result.updates[0].to,"");assert.equal(result.updates[0].evidence_quote,"Clear the secondary email.");assert.equal(result.write_performed,false);
});
test("duplicate record identities, and words extract couldn't bind, refuse atomically",()=>{
 for(const change of [{crm_records:[...base.crm_records,{id:"northstar",email:"other@example.test"}]},{extraction:{decision:"held",value:null,citations:[],validation:{findings:["Missing source quotation: /northstar/email"]}}}]){
  const result=run(change);assert.equal(result.decision,"refused");assert.deepEqual(result.updates,[]);
 }
});
test("disallowed fields remain explicit and unrelated valid changes remain reviewable",()=>{
 const result=run({extraction:read({northstar:{email:"",owner:"Kim"}},[{pointer:"/northstar/email",quote:"Clear the secondary email."},{pointer:"/northstar/owner",quote:"Clear the secondary email."}])});
 assert.equal(result.decision,"proposed");assert.equal(result.rejected_updates[0].field,"owner");assert.equal(result.updates.length,1);
});
