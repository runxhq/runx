const hardHolds = new Set(["active", "opted_out", "suppressed"]);
const historicalRole = /\b(?:former|previously|retired|ex[- ]|past|no longer|not)\b/i;
const rolePhrases = new Map([
  ["owner", /\bowned(?: and operated)? by\b/i],
  ["founder", /\bfounded by\b/i],
  ["co-founder", /\bco[- ]founded by\b/i]
]);
const roleEvidence = /\b(?:owned(?: and operated)? by|(?:co[- ])?founded by|founders?|owners?|directors?|leadership)\b/gi;
const maxEvidenceChars = 1500;

export function reviewHistory(_ctx, { state, route }) {
  const people = state.people.map(({ reference, eligibility, history, evidence }) => {
    const disposition = hardHolds.has(history) || eligibility === "held"
      ? "held"
      : eligibility !== "eligible" || history === "unknown" || state.history_coverage === "unavailable"
        ? "check_history"
        : history === "new" ? "eligible" : "history_warning";
    return { reference, disposition, history, evidence };
  });
  const canPrepare = people.some(({ disposition }) => ["eligible", "history_warning"].includes(disposition));
  const next = {
    identify: { discover: "estimate_search", import: "preview_import", existing: "read_people" }[route],
    prepare: canPrepare ? "prepare_candidates" : "review_holds",
    review: canPrepare ? "build_send_review" : "review_holds",
    approve: canPrepare ? "request_send_approval" : "review_holds",
    monitor: "read_outcomes"
  }[state.stage];
  return { assessed: { next, history_coverage: state.history_coverage, people } };
}

export function assemble(_ctx, { brand_ref, approved_proof, assessed, proposal }) {
  const allowedProof = new Set(approved_proof.map(({ id }) => id));
  if (proposal.proof_ids.some(id => !allowedProof.has(id))) {
    throw Error("The plan cited evidence outside the supplied offer proof.");
  }
  return { plan: { brand_ref, ...assessed, ...proposal } };
}

function sameDomain(url, domain) {
  const match = /^https:\/\/([a-z0-9.-]+)(?:[/?#]|$)/i.exec(url);
  const host = match?.[1]?.toLowerCase();
  return host === domain || host === `www.${domain}`;
}

async function capture(ctx, url, domain, extract) {
  const { provider_operation } = await ctx.skill("../web-fetch#web-fetch", {
    url, allowlist: [domain], extract
  });
  const { result: page } = await ctx.read(provider_operation);
  if (!page || !sameDomain(page.final_url, domain) || page.status !== 200
      || !/^sha256:[a-f0-9]{64}$/.test(page.content_digest ?? "")) return null;
  return page;
}

function evidenceText(text) {
  if (text.length <= maxEvidenceChars) return text;
  const ranges = [];
  for (const match of text.matchAll(roleEvidence)) {
    const start = Math.max(0, match.index - 100);
    const end = Math.min(text.length, match.index + match[0].length + 185);
    const previous = ranges.at(-1);
    if (previous && start <= previous.end && end - previous.start <= 520) {
      previous.end = end;
    } else if (!previous || start >= previous.end) {
      ranges.push({ start, end });
    }
    if (ranges.length >= 6) break;
  }
  if (!ranges.length) return text.slice(0, maxEvidenceChars);
  return ranges.map(({ start, end }) => text.slice(start, end)).join("\n\n").slice(0, maxEvidenceChars);
}

export async function acquire(ctx, { domain, known_pages }) {
  const root = `https://${domain}/`;
  const known = [...new Set(known_pages ?? [])].filter(url => sameDomain(url, domain));
  let failures = 0;
  let urls = known;
  if (!urls.length) {
    const linked = await capture(ctx, root, domain, "links");
    if (!Array.isArray(linked?.extracted)) failures += 1;
    const relevant = (Array.isArray(linked?.extracted) ? linked.extracted : [])
      .filter(({ url, text }) => sameDomain(url, domain) &&
        /\b(about|team|leadership|founders?|terms|legal)\b/i.test(`${url} ${text}`))
      .map(({ url }) => url.split("#", 1)[0]);
    urls = [...new Set([...relevant, root])].slice(0, 4);
  }

  const pages = [];
  for (const url of urls) {
    const page = await capture(ctx, url, domain, "text");
    if (typeof page?.extracted === "string") {
      pages.push({ url: page.final_url, digest: page.content_digest, text: evidenceText(page.extracted) });
    } else {
      failures += 1;
    }
  }
  return { pages, failures };
}

export function check(_ctx, { domain, roles, pages, failures, candidates }) {
  const accepted = [];
  const requested = new Set(roles.map(role => role.toLowerCase()));
  for (const { name, role, quote, page_number } of candidates) {
    const page = pages[page_number - 1];
    const observed = quote.toLowerCase();
    const statedRole = role.toLowerCase();
    if (!page || !page.text.includes(quote) || historicalRole.test(quote)
        || !observed.includes(name.toLowerCase()) || !requested.has(statedRole)) continue;
    if (!observed.includes(statedRole) && !rolePhrases.get(statedRole)?.test(quote)) continue;

    const key = name.toLowerCase();
    if (accepted.some(({ name }) => name.toLowerCase() === key)) continue;
    accepted.push({ name, role, quote, source: page.url, content_digest: page.digest });
  }
  return { research: {
    domain,
    outcome: accepted.length ? "supported_people" : failures ? "incomplete" : "no_supported_person",
    pages_read: pages.length,
    candidates_rejected: candidates.length - accepted.length,
    people: accepted
  } };
}
