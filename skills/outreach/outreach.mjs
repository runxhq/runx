const hardHolds = new Set(["active", "opted_out", "suppressed"]);
const historicalRole = /\b(?:former|previously|retired|ex[- ]|past|no longer|not)\b/i;
const rolePhrases = new Map([
  ["owner", /\bowned(?: and operated)? by\b/i],
  ["founder", /\bfounded by\b/i],
  ["co-founder", /\bco[- ]founded by\b/i]
]);
const leadershipTitles = [...rolePhrases.keys(), "director", "chief executive", "ceo", "partner", "president"];
const roleEvidence = /\b(?:owned(?: and operated)? by|(?:co[- ])?founded by|founders?|owners?|directors?|leadership|chief executive|ceo|partners?|presidents?)\b/gi;
const agencyIdentity = /\bagency\b/gi;
const clientWork = /\b(?:for (?:our )?clients|our (?:services|clients|work)|(?:we|our team(?: of [^.!?]{1,120}?)?) (?:can |have |also )?(?:create[sd]?|ran|runs?|manage[sd]?|produce[sd]?|deliver(?:s|ed)?|design(?:s|ed)?|builds?|built|develop(?:s|ed)?|provide[sd]?|offer(?:s|ed)?|shape[sd]?)|crafting|creating|designing|developing|building|delivering)\b/gi;
const companyLink = /\b(about|team|leadership|founders?|terms|legal|services|work|case-stud(?:y|ies)|portfolio)\b/i;
const rolePage = /\/(?:team|leadership|about|people)(?:[/-]|$)/i;
const workPage = /(?:^|[/-])(?:services|work|case-stud(?:y|ies)|portfolio)(?:[/-]|$)/i;
const shopPage = /\/(?:products|collections|cart)(?:\/|$)/i;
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

function evidenceRanges(text, markers, limit = maxEvidenceChars) {
  if (text.length <= limit) return [{ start: 0, end: text.length }];
  const ranges = [];
  for (const match of text.matchAll(markers)) {
    const start = Math.max(0, match.index - 150);
    const end = Math.min(text.length, match.index + match[0].length + 185);
    const previous = ranges.at(-1);
    if (previous && start <= previous.end && end - previous.start <= 520) {
      previous.end = end;
    } else {
      ranges.push({ start, end });
    }
    if (ranges.length >= 6) break;
  }
  let remaining = limit;
  return ranges.map(({ start, end }) => {
    const stop = Math.min(end, start + remaining);
    remaining -= stop - start;
    return { start, end: stop };
  }).filter(({ start, end }) => end > start);
}

function compactEvidence(text, ranges) {
  const merged = [];
  for (const range of ranges.sort((a, b) => a.start - b.start || a.end - b.end)) {
    const last = merged.at(-1);
    if (last && range.start <= last.end) last.end = Math.max(last.end, range.end);
    else merged.push(range);
  }
  return merged.map(({ start, end }) => text.slice(start, end));
}

function path(url) {
  return url.replace(/^https:\/\/[^/]+/i, "").split("?", 1)[0];
}

function companyUrls(urls, domain) {
  return [...new Set(urls.filter(url => sameDomain(url, domain))
    .map(url => url.split("#", 1)[0])
    .filter(url => !shopPage.test(path(url))))];
}

function titlePatterns(role) {
  const title = role.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  return [
    `(?<![\\p{L}\\p{N}])${title}(?![\\p{L}\\p{N}])`,
    rolePhrases.get(role.toLowerCase())?.source
  ].filter(Boolean);
}

function hasResearchClues(pages, roles, companyType) {
  const excerpts = pages.flatMap(page => page.excerpts);
  const hasRole = (roles.length ? roles : leadershipTitles).some(role => {
    const title = role.toLowerCase();
    const roleMarker = new RegExp(titlePatterns(role).join("|"), "giu");
    const nameBefore = new RegExp(`(${personName})(?:[, :–—-]+|\\s+is\\s+(?:our\\s+|the\\s+)?)$`, "iu");
    const nameAfter = new RegExp(`^(?:[, :]+)(${personName})`, "iu");
    const nameAfterPhrase = new RegExp(`^\\s+(${personName})`, "iu");
    return excerpts.some(text => {
      for (const marker of text.matchAll(roleMarker)) {
        // Looking for names across prose first makes the worker backtrack over
        // unrelated text. Examine the immediate context of each title instead.
        const start = marker.index;
        const end = start + marker[0].length;
        const before = text.slice(Math.max(0, start - 180), start);
        const after = text.slice(end, end + 180);
        const explicitTitle = marker[0].toLowerCase() === title;
        const leading = explicitTitle && before.match(nameBefore);
        if (leading && nameCase.test(leading[1]) && !historicalRole.test(before.slice(Math.max(0, leading.index - 22)))) return true;

        const trailing = after.match(explicitTitle ? nameAfter : nameAfterPhrase);
        if (trailing && nameCase.test(trailing[1]) && !historicalRole.test(text.slice(Math.max(0, start - 22), end + trailing[0].length))) return true;
      }
      return false;
    });
  });
  return hasRole && (companyType !== "agency" ||
    (excerpts.some(text => text.search(agencyIdentity) >= 0) && excerpts.some(text => text.search(clientWork) >= 0)));
}

export async function acquire(ctx, { domain, roles, known_pages, company_type, page_strategy = "site_only" }) {
  const root = `https://${domain}/`;
  const known = companyUrls(known_pages ?? [], domain);
  const agency = company_type === "agency";
  const requestedMarkers = roles.flatMap(titlePatterns);
  const markers = requestedMarkers.length ? new RegExp(requestedMarkers.join("|"), "giu") : roleEvidence;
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
    const titles = roles.length ? roles.join(" OR ") : "company leaders";
    const query = `site:${domain} full names of current ${titles} team leadership about author biographies ownership terms${services}`;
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
      if (pages.some(({ url, digest }) => url === page.final_url || digest === page.content_digest)) continue;
      const text = page.extracted;
      const preferred = evidenceRanges(text, markers);
      const roleContext = preferred.length || markers === roleEvidence ? preferred : evidenceRanges(text, roleEvidence);
      const opening = roleContext.length ? 700 : maxEvidenceChars;
      const ranges = [{ start: 0, end: Math.min(opening, text.length) }, ...roleContext];
      if (agency) {
        ranges.push(...evidenceRanges(text, agencyIdentity, maxEvidenceChars / 2));
        ranges.push(...evidenceRanges(text, clientWork, maxEvidenceChars / 2));
      }
      pages.push({ url: page.final_url, digest: page.content_digest,
        excerpts: compactEvidence(text, ranges) });
    }
  }

  if (page_strategy === "site_first") {
    const knownPage = known.find(url => rolePage.test(path(url))) ??
      known.find(url => path(url) && path(url) !== "/" && !workPage.test(path(url)));
    if (knownPage) await readPages([knownPage, root], 2);
    const direct = await directPages();
    const siteUrls = [...known, ...direct];
    const firstRolePage = siteUrls.find(url => rolePage.test(path(url)));
    if (!knownPage) await readPages([root, firstRolePage ?? direct[0]].filter(Boolean), 2);
    const siteWork = agency && siteUrls.find(url => !attempted.has(url) && workPage.test(path(url)));
    if (siteWork && !hasResearchClues(pages, roles, company_type)) await readPages([siteWork], 3);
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
  return { pages, failures, search_cost_usd, has_pages: pages.length > 0 };
}

export function check(_ctx, { domain, roles, pages, failures, candidates = [], company_type, agency_services = [], search_cost_usd = null }) {
  const accepted = [];
  const requested = new Set(roles.map(role => role.toLowerCase()));
  let partialIdentity = false;
  for (const { name, role, quote, page_number } of candidates) {
    const page = pages[page_number - 1];
    const observed = quote.toLowerCase();
    const statedRole = role.toLowerCase();
    if (!page?.excerpts.some(excerpt => excerpt.includes(quote)) || historicalRole.test(quote)
        || !observed.includes(name.toLowerCase()) || (requested.size > 0 && !requested.has(statedRole))) continue;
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
    const { quote, page_number, organization, actor } = evidence[type];
    const page = pages[page_number - 1];
    const supported = quote.trim() && page?.excerpts.some(excerpt => excerpt.includes(quote));
    const attribution = type === "identity" ? organization : actor;
    if (!supported || (attribution && !quote.includes(attribution))) return [type, null];

    const claim = { quote, source: page.url };
    if (organization) claim.organization = organization;
    if (actor) claim.actor = actor;
    return [type, claim];
  }));
  const outcome = pages.length === 0 ? "source_unavailable" :
    accepted.length ? "supported_people" : failures || partialIdentity ? "incomplete" : "no_supported_person";
  return { search_cost_usd, research: {
    domain,
    outcome,
    pages_read: pages.length,
    candidates_rejected: candidates.length - accepted.length,
    people: accepted,
    ...(agency?.identity && agency.client_work ? { agency_services: agency } : {})
  } };
}
