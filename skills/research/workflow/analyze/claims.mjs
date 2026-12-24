// Research owns the meaning of "verified". The native artifact verifier
// still owns source admission, digest pairing and the final packet.
export function checkClaims({ candidate, sources }) {
  const questions = [];
  if (candidate.decision === "ready") {
    const passages = new Map(sources.map(source => [source.source_digest, words(source.extracted)]));
    let observations = 0;
    for (const [index, entry] of candidate.evidence_log.entries()) {
      if (entry.confidence !== "verified") continue;
      observations++;
      const claim = words(entry.claim);
      if (!claim || !passages.get(entry.source_digest)?.includes(claim)) {
        questions.push(`Verified claim ${index + 1} needs an exact passage from its cited source.`);
      }
    }
    if (!observations) questions.push("Supply a source passage supporting the decision before drawing inferences.");
  }
  const held = questions.length > 0;
  const open = held ? questions : candidate.research_brief.open_questions;
  return {
    candidate: held ? { ...candidate, decision: "needs_more_evidence" } : candidate,
    blocked_decision: candidate.decision === "not_worth_publishing" ? candidate.decision : "needs_more_evidence",
    questions: open.length ? open : ["Evidence bindings did not validate."],
  };
}

function words(value) {
  return (value ?? "").trim().replace(/\s+/gu, " ");
}
