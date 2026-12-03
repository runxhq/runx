const hardHolds = new Set(["active", "opted_out", "suppressed"]);
const historicalRole = /\b(?:former|previously|retired|ex[- ]|past|no longer|not)\b/i;
const rolePhrases = new Map([
  ["owner", /\bowned(?: and operated)? by\b/i],
  ["founder", /\bfounded by\b/i],
  ["co-founder", /\bco[- ]founded by\b/i]
]);
const roleEvidence = /\b(?:owned(?: and operated)? by|(?:co[- ])?founded by|founders?|owners?|directors?|leadership)\b/gi;
const agencyIdentity = /\bagency\b/gi;
const clientWork = /\b(?:for (?:our )?clients|our (?:services|clients|work)|we (?:can |have |also )?(?:creat(?:e|ed)|ran|run|manag(?:e|ed)|produc(?:e|ed)|deliver(?:ed)?|design(?:ed)?|build|built|develop(?:ed)?|provid(?:e|ed)|offer(?:ed)?|shap(?:e|ed))|crafting|creating|designing|developing|building|delivering)\b/gi;
const companyLink = /\b(about|team|leadership|founders?|terms|legal|services|work|case-studies|portfolio)\b/i;
const rolePage = /\/(?:team|leadership|about|people)(?:[/-]|$)/i;
const workPage = /\/(?:services|work|case-studies|portfolio)(?:[/-]|$)/i;
const catalogPage = /\/(?:products|collections|cart)(?:\/|$)/i;
const personName = "\\p{Lu}[\\p{L}'’-]+(?:[ \\t]+\\p{Lu}[\\p{L}'’-]+){1,3}";
const nameCase = new RegExp(personName, "u");
const maxEvidenceChars = 1500;
const maxCompanyPages = 4;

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
  try {
    const { provider_operation } = await ctx.skill("../web-fetch#web-fetch", {
      url, allowlist: [domain], extract
    });
    const { result: page } = await ctx.read(provider_operation);
    if (!page || !sameDomain(page.final_url, domain) || page.status !== 200
        || !/^sha256:[a-f0-9]{64}$/.test(page.content_digest ?? "")) return null;
    return page;
  } catch (rejected) {
    if (/answered HTTP (403|404|410)\b/.test(rejected.message ?? "")) return null;
    throw rejected;
  }
}

function evidenceText(text, markers, limit = maxEvidenceChars) {
  if (text.length <= limit) return text;
  const ranges = [];
  for (const match of text.matchAll(markers)) {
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
  if (!ranges.length) return text.slice(0, limit);
  return ranges.map(({ start, end }) => text.slice(start, end)).join("\n\n").slice(0, limit);
}

function path(url) {
  return url.replace(/^https:\/\/[^/]+/i, "").split("?", 1)[0];
}

function companyUrls(urls, domain) {
  return [...new Set(urls.filter(url => sameDomain(url, domain))
    .map(url => url.split("#", 1)[0])
    .filter(url => !catalogPage.test(path(url))))];
}

function hasResearchClues(pages, roles, companyType) {
  const text = pages.map(page => page.text).join("\n");
  const hasRole = roles.some(role => {
    const label = `\\b${role.toLowerCase().replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}\\b`;
    const phrase = rolePhrases.get(role.toLowerCase())?.source;
    const beforeName = phrase ? `(?:${label}[, :]+|${phrase}\\s+)` : `${label}[, :]+`;
    const clues = new RegExp(`${beforeName}${personName}|${personName}(?:[, :–—-]+|\\s+is\\s+(?:our\\s+|the\\s+)?)${label}`, "giu");
    return [...text.matchAll(clues)].some(match =>
      nameCase.test(match[0]) &&
      !historicalRole.test(text.slice(Math.max(0, match.index - 22), match.index + match[0].length)));
  });
  return hasRole && (companyType !== "agency" || (text.search(agencyIdentity) >= 0 && text.search(clientWork) >= 0));
}

export async function acquire(ctx, { domain, roles, known_pages, company_type, page_strategy = "site_only" }) {
  const root = `https://${domain}/`;
  const known = companyUrls(known_pages ?? [], domain);
  const agency = company_type === "agency";
  let failures = 0;
  let search_cost_usd = null;
  const pages = [];
  const attempted = new Set();

  async function directPages() {
    const linked = await capture(ctx, root, domain, "links");
    if (!Array.isArray(linked?.extracted)) failures += 1;
    return companyUrls((Array.isArray(linked?.extracted) ? linked.extracted : [])
      .filter(({ url, text }) => companyLink.test(`${url} ${text}`))
      .map(({ url }) => url), domain);
  }

  async function searchPages() {
    const services = agency ? " agency client services portfolio case studies" : "";
    const query = `site:${domain} full names of current ${roles.join(" OR ")} team leadership about author biographies ownership terms${services}`;
    try {
      const { search_result } = await ctx.skill("../web-search#search", { query, limit: 10, include_domains: [domain] });
      search_cost_usd = search_result.reported_cost_usd ?? null;
      return companyUrls(search_result.sources.map(({ url }) => url), domain);
    } catch {
      failures += 1;
      return [];
    }
  }

  async function readPages(urls, limit = maxCompanyPages) {
    for (const url of urls) {
      if (attempted.size >= limit) break;
      if (attempted.has(url)) continue;
      attempted.add(url);
      const page = await capture(ctx, url, domain, "text");
      if (typeof page?.extracted !== "string") {
        failures += 1;
        continue;
      }
      if (pages.some(({ url }) => url === page.final_url)) continue;
      const opening = page.extracted.slice(0, 700);
      const snippets = [evidenceText(page.extracted, roleEvidence)];
      if (agency) {
        snippets.push(evidenceText(page.extracted, agencyIdentity, maxEvidenceChars / 2));
        snippets.push(evidenceText(page.extracted, clientWork, maxEvidenceChars / 2));
      }
      if (!snippets.some(snippet => snippet.startsWith(opening))) snippets.unshift(opening);
      pages.push({ url: page.final_url, digest: page.content_digest, text: [...new Set(snippets)].join("\n\n") });
    }
  }

  if (page_strategy === "site_first") {
    const direct = await directPages();
    const siteUrls = [...known, ...direct];
    const firstRolePage = siteUrls.find(url => rolePage.test(path(url)));
    const firstKnownPage = known.find(url => path(url) !== "" && path(url) !== "/");
    await readPages([root, firstRolePage ?? firstKnownPage ?? direct[0]].filter(Boolean), 2);
    // The saved result can point straight to client work that the home page
    // does not link. Keep one slot for a fallback when this evidence is thin.
    const savedWork = agency && known.find(url => !attempted.has(url) && workPage.test(path(url)));
    if (savedWork && !hasResearchClues(pages, roles, company_type)) await readPages([savedWork], 3);
    const found = hasResearchClues(pages, roles, company_type) ? [] : await searchPages();
    const work = agency && [...found, ...siteUrls].find(url => !attempted.has(url) && workPage.test(path(url)));
    await readPages([work, ...found, ...siteUrls].filter(Boolean));
  } else if (known.length) {
    await readPages(known);
  } else {
    const found = page_strategy === "search_first" ? await searchPages() : [];
    const urls = found.length ? found : [...await directPages(), root];
    const work = agency && found.find(url => workPage.test(path(url)));
    await readPages(agency && found.length ? [root, work, ...urls].filter(Boolean) : urls);
  }
  return { pages, failures, search_cost_usd };
}

export function check(_ctx, { domain, roles, pages, failures, candidates, company_type, agency_services = [], search_cost_usd = null }) {
  const accepted = [];
  const requested = new Set(roles.map(role => role.toLowerCase()));
  let partialIdentity = false;
  for (const { name, role, quote, page_number } of candidates) {
    const page = pages[page_number - 1];
    const observed = quote.toLowerCase();
    const statedRole = role.toLowerCase();
    if (!page || !page.text.includes(quote) || historicalRole.test(quote)
        || !observed.includes(name.toLowerCase()) || !requested.has(statedRole)) continue;
    if (!observed.includes(statedRole) && !rolePhrases.get(statedRole)?.test(quote)) continue;
    if (name.trim().split(/\s+/).length < 2) {
      partialIdentity = true;
      continue;
    }

    const key = name.toLowerCase();
    if (accepted.some(({ name }) => name.toLowerCase() === key)) continue;
    accepted.push({ name, role, quote, source: page.url, content_digest: page.digest });
  }
  const evidence = company_type === "agency" && agency_services[0];
  const agency = evidence && Object.fromEntries(["identity", "client_work"].map(type => {
    const { quote, page_number } = evidence[type];
    const page = pages[page_number - 1];
    return [type, quote.trim() && page?.text.includes(quote) ? { quote, source: page.url } : null];
  }));
  return { search_cost_usd, research: {
    domain,
    outcome: accepted.length ? "supported_people" : failures || partialIdentity ? "incomplete" : "no_supported_person",
    pages_read: pages.length,
    candidates_rejected: candidates.length - accepted.length,
    people: accepted,
    ...(agency?.identity && agency.client_work ? { agency_services: agency } : {})
  } };
}
