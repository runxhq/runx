/** What came back that ends a cold sequence, and why. */
const ENDS = {
  reply: "a reply ends the cold sequence",
  bounce: "an invalid address stops the sequence",
  complaint: "a complaint stops the sequence",
  unsubscribed: "an opt-out stops the sequence",
};

/**
 * Why a follow-up to `follows` can't be sent: past the user's limit, or a
 * reply, opt-out, complaint or bounce since the first email. An away message
 * is no answer, so it neither ends nor stops the sequence.
 */
export function sequenceBlockers(follows) {
  if (!follows) return [];
  const blockers = [];
  if (follows.number > follows.limit) {
    blockers.push(`follow-up ${follows.number} is past the ${follows.limit} the user allows`);
  }
  const first = Date.parse(follows.earlier[0].sent_at);
  for (const event of follows.since.filter((answer) => Date.parse(answer.received_at) >= first)) {
    if (ENDS[event.kind]) blockers.push(ENDS[event.kind]);
  }
  return [...new Set(blockers)];
}

const MONTHS = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/** A day as an email says it, 20 November 2026, in UTC: a worker has no locale. */
function day(at) {
  const date = new Date(at);
  return `${date.getUTCDate()} ${MONTHS[date.getUTCMonth()]} ${date.getUTCFullYear()}`;
}

/**
 * What has passed between the sender and the recipient, said plainly, from
 * the sequence itself: what was sent and when, and that nothing came back.
 * A follow-up is only prepared while the recipient hasn't answered, since a
 * reply ends the sequence, so its writer is told so in words.
 */
export function history(follows, prospect) {
  const them = prospect.name ?? "the recipient";
  const sent = follows.earlier.map((email) => day(email.sent_at));
  const away = follows.since.some((event) => event.kind === "auto_reply");
  return [
    `You have sent ${them} ${sent.length === 1 ? "one email" : `${sent.length} emails`}, on ${sent.join(" and ")}.`,
    `${prospect.name ? `${them} has` : "They have"} not replied${away ? ": an automatic reply came back, which is no answer" : ""}.`,
    "You have not spoken or met, and nothing else has passed between you.",
  ].join(" ");
}

/** A line as a sentence, ending as one. */
const sentence = (line) => (/[.!?]$/u.test(line.trim()) ? line.trim() : `${line.trim()}.`);

/** Who the email goes to, as its writer is told: their name and company, or their address. */
function addressee(prospect) {
  const name = prospect.name ?? prospect.email;
  return prospect.company ? `${name} at ${prospect.company}` : name;
}

export function admitContact({
  sender, prospect, audience, purpose, offer, required_footer, contact_policy, qualification,
  evidence_pack, facts, brand_context, memory, recipient_memory = true, verbatim, follows,
}) {
  const blockers = [];
  if (qualification) {
    if (qualification.decision !== "qualified") blockers.push("lead qualification does not support outreach");
    if (!prospect.id || qualification.subject.id !== prospect.id) {
      blockers.push("lead qualification belongs to a different or unbound prospect");
    }
  }
  if (contact_policy.suppressed) blockers.push("recipient is suppressed");
  if (contact_policy.recipient !== prospect.email) blockers.push("contact policy belongs to a different recipient");
  if (contact_policy.status !== "eligible") blockers.push(`contact eligibility is ${contact_policy.status}`);
  if (!contact_policy.policy_id.trim() || contact_policy.evidence_ids.length === 0) {
    blockers.push("contact eligibility has no policy evidence");
  }
  if (!required_footer.trim()) blockers.push("the sender sign-off is empty");
  blockers.push(...sequenceBlockers(follows));
  const thread = follows ? { earlier: follows.earlier, history: history(follows, prospect) } : null;
  // ghostwrite writes it: the objective says who writes to whom and why,
  // a follow-up gets the sequence it follows, and the offer and footer are
  // the sender's own words. What memory holds about the recipient is
  // recalled where the run works, unless the caller admits its own evidence
  // of them; the person's standing rules come with every turn.
  const them = addressee(prospect);
  const writing = {
    objective: follows
      ? `${sender.name} follows up with ${them}, in a cold sequence they haven't answered. ${sentence(purpose)}`
      : `${sender.name} writes to ${them} for the first time. ${sentence(purpose)} The offer, in the sender's words${verbatim === true ? "" : " to put in a sentence of your own"}: "${sentence(offer)}"`,
    audience,
    channel: "email",
    ...(evidence_pack !== undefined ? { evidence_pack } : {}),
    ...(facts !== undefined ? { facts } : {}),
    ...(brand_context !== undefined ? { brand_context } : {}),
    quoted: [offer],
    footer: required_footer,
    // A cold email makes at least one claim its evidence holds: the reason
    // this reader is written to. The offer alone is the sender's to say to
    // anyone.
    requires_claim: true,
    // The caller knows whether its facts and its offer are sentences to say
    // as they stand.
    ...(verbatim === true ? { verbatim: true } : {}),
    ...(thread ? { follows: thread } : {}),
    ...(memory ? { memory } : {}),
    ...(recipient_memory === false ? {} : { focus: prospect.email }),
  };
  return {
    writing,
    contact_brief: {
      decision: blockers.length === 0 ? "eligible_for_draft" : "hold",
      sender,
      prospect,
      purpose,
      offer,
      required_footer,
      policy_id: contact_policy.policy_id,
      policy_evidence_ids: contact_policy.evidence_ids,
      blockers,
      follows: follows ? { ...follows, history: thread.history } : null,
    },
  };
}

/**
 * Whether a follow-up's own words are read for what they say of earlier
 * contact: only a follow-up's, and only a draft ghostwrite finished.
 */
export function contactCheck({ contact_brief: brief, content_draft_packet: draft }) {
  const body = draft?.decision === "ready" && draft?.validation?.status === "pass" ? draft.draft?.body : null;
  const read = Boolean(brief.follows) && typeof body === "string" && body.trim() !== "";
  return { read, body: read ? body : "" };
}

/**
 * The first phrase of a follow-up that says the recipient answered, or that
 * the two spoke or met, as extract read and quoted it from the draft. A cold
 * follow-up goes to someone who hasn't answered, so the sequence holds none.
 */
function inventedContact(read) {
  const value = read?.value ?? {};
  return [...(value.replied ?? []), ...(value.spoke ?? []), ...(value.met ?? [])][0] ?? null;
}

export function finalizeReview({ contact_brief: brief, content_draft_packet: draft, draft_packet_digest, contact }) {
  const blockers = [...brief.blockers];
  if (brief.decision === "eligible_for_draft") {
    if (draft?.decision !== "ready" || draft?.validation?.status !== "pass") {
      // The person is told why: the reasons ghostwrite withheld it for, or,
      // when it gave none, what its verifier found. A verifier's findings
      // about a withheld draft only follow from the reasons.
      const reasons = (list) => (Array.isArray(list) ? list : [])
        .filter((reason) => typeof reason === "string" && reason.trim()).map((reason) => reason.trim());
      const given = reasons(draft?.review_checklist);
      const [reason, ...more] = given.length
        ? given
        : reasons(Array.isArray(draft?.validation?.findings) ? draft.validation.findings.map((finding) => finding?.message) : []);
      blockers.push(reason ? `the draft was withheld: ${reason}` : "a validated, supported draft is required", ...more);
    } else if (typeof draft.draft?.title !== "string" || typeof draft.draft?.body !== "string"
        || /[\r\n]/u.test(draft.draft.title)) {
      blockers.push("a single-line subject and plain-text body are required");
    } else if (!draft.draft.body.trimEnd().endsWith(brief.required_footer)) {
      blockers.push("the exact required footer is missing");
    } else if (brief.follows) {
      const read = contact?.data ?? contact;
      const invented = read?.decision === "ready" ? inventedContact(read) : null;
      if (read?.decision !== "ready") blockers.push("what the follow-up says of earlier contact couldn't be read from its words");
      else if (invented) blockers.push(`a follow-up goes to someone who hasn't answered, and this says otherwise: "${invented}"`);
    }
  }
  const ready = blockers.length === 0;
  // The review packet bounds its list and text. The draft retains the full
  // reasons. Keep separate reasons visible in the review when they fit.
  const reasons = [...new Set(blockers)];
  if (reasons.length > 32) reasons.splice(31, reasons.length - 31, "Further reasons are in the draft record.");
  const reviewBlockers = reasons.map((reason) => {
    const characters = Array.from(reason);
    return characters.length <= 1000 ? reason : `${characters.slice(0, 999).join("")}…`;
  });
  return {
    outreach_review: {
      decision: ready ? "ready_for_review" : "hold",
      sender: brief.sender,
      recipient: brief.prospect.email,
      policy_id: brief.policy_id,
      policy_evidence_ids: brief.policy_evidence_ids,
      draft_status: ready ? "prepared" : "withheld",
      draft: ready ? { subject: draft.draft.title, body: draft.draft.body } : null,
      draft_packet_digest: ready ? draft_packet_digest : null,
      delivery_status: "not_sent",
      blockers: reviewBlockers,
    },
  };
}
