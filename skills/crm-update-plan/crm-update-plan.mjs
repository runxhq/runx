/** A key as a JSON Pointer segment. */
const segment = (key) => key.replaceAll("~", "~0").replaceAll("/", "~1");
/** How much of a record its description shows the reader. */
const SHOWN = 1000;

/**
 * What extract reads the call into: each record the call changes, by id,
 * holding each field's final value, and the transcript's words for it. A
 * record's description is how it stands now; the allowlist is checked after.
 */
export function reading({crm_records, crm_schema}) {
  const properties = {};
  for (const {id, ...fields} of crm_records) {
    properties[id] = {
      type: "object",
      description: "This record as it stands now: " + JSON.stringify(fields).slice(0, SHOWN),
      additionalProperties: true,
      properties: Object.fromEntries(crm_schema.allowed_fields.map((field) => [field, {description: "Its final value as the call states it."}])),
    };
  }
  return {
    schema: {type: "object", additionalProperties: false, properties},
    objective: "For each CRM record whose fields this call changes, give each changed field's final value as the call states it, after reading the whole call, and quote the transcript's exact words that support it. Each record's description says how it stands now. Use an empty string only for a field the call explicitly clears. Leave out every record and field the call doesn't change. Never invent a record, a quote or a value.",
  };
}

export function finalizeUpdates({transcript, crm_records, crm_schema, extraction, transcript_digest, records_digest}) {
  // What extract read, each value bound to the transcript's words for it.
  const read = extraction?.data ?? extraction ?? {};
  const quotes = new Map((read.citations ?? []).map((citation) => [citation.pointer, citation.quote]));
  const update_draft = {updates: Object.entries(read.decision === "ready" && read.value ? read.value : {}).flatMap(([record_id, fields]) =>
    Object.entries(fields ?? {}).map(([field, to]) => ({record_id, field, to, evidence_quote: quotes.get("/" + segment(record_id) + "/" + segment(field)) ?? ""})))};
  const records = new Map(crm_records.map(record => [record.id, record]));
  const allowed = new Set(crm_schema.allowed_fields);
  const findings = [];
  const updates = [];
  const rejected = [];
  if (records.size !== crm_records.length) findings.push({code:"records.ambiguous",message:"Record ids must identify one exact CRM snapshot."});
  if (read.decision !== "ready") findings.push({code:"update.unsupported_evidence",message:"The call's changes couldn't be bound to its words: "+((read.validation?.findings ?? []).join("; ") || "extract held them")+"."});
  for (const update of update_draft.updates) {
    const {record_id,field,to,evidence_quote} = update;
    const target = records.get(record_id);
    if (!target) {
      findings.push({code:"update.unknown_record",message:"Unknown CRM record "+record_id+"."});
      break;
    }
    if (!allowed.has(field)) {
      rejected.push({record_id,field,reason:"field is outside the crm_schema allowlist"});
      continue;
    }
    if (!transcript.includes(evidence_quote)) {
      findings.push({code:"update.unsupported_evidence",message:"The quote for "+record_id+"."+field+" is absent from the transcript."});
      break;
    }
    updates.push({record_id,field,from:Object.hasOwn(target,field) ? target[field] : null,to,evidence_quote});
  }
  const failed = findings.length > 0;
  return {crm_update_proposal:{
    schema:"runx/crm-update-plan.proposal.v1",
    decision:failed ? "refused" : updates.length ? "proposed" : "no_action",
    reason:failed ? "The proposed changes do not reconcile with one unambiguous record snapshot and transcript." :
      updates.length ? "Proposed "+updates.length+" allowlisted field change(s), each traced to the transcript; no write performed." :
      rejected.length ? "No allowed changes remain; inspect the named rejected fields." : "The transcript supports no field changes.",
    updates:failed ? [] : updates,rejected_updates:rejected,write_performed:false,
    gate:"crm-operator-or-human-approver",transcript_digest,records_digest,
    validation:{status:failed ? "fail" : "pass",findings},
  }};
}
