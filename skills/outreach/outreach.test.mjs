import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import test from "node:test";
import { acquire, check } from "./outreach.mjs";

function capturedPage(url, extracted) {
  return {
    skill: async () => ({ provider_operation: "page" }),
    read: async () => ({ result: {
      final_url: url, status: 200, extracted,
      content_digest: `sha256:${createHash("sha256").update(JSON.stringify(extracted)).digest("hex")}`,
    } }),
  };
}

test("a claimed role must be supported inside one continuous passage", async () => {
  const domain = "example.com";
  const url = `https://${domain}/about`;
  const opening = "Nora Reed interviewed founders";
  const realQuote = "The owner of the company is Kai Patel.";
  const filler = " The annual bulletin describes several unrelated projects.".repeat(30);
  const extracted = `${opening}.${filler} ${realQuote}${filler}`;
  const ownerStart = extracted.indexOf("owner");
  const joinedQuote = [
    extracted.slice(0, opening.length + 185),
    extracted.slice(ownerStart - 100, ownerStart + "owner".length + 185),
  ].join("\n\n");
  const ctx = capturedPage(url, extracted);
  const input = { domain, roles: ["owner"], known_pages: [url], company_type: "any" };
  const acquired = await acquire(ctx, input);
  const { research } = check(ctx, {
    ...input,
    ...acquired,
    candidates: [
      { name: "Nora Reed", role: "owner", quote: joinedQuote, page_number: 1 },
      { name: "Kai Patel", role: "owner", quote: realQuote, page_number: 1 },
    ],
  });

  assert.deepEqual(research.people.map(({ name }) => name), ["Kai Patel"]);
  assert.equal(research.candidates_rejected, 1);
});

test("a concrete client service stays visible when nearby evidence windows overlap", async () => {
  const domain = "example.com";
  const url = `https://${domain}/about`;
  const heading = "Our work".padEnd(78);
  const description = "Our clients choose an independent team.".padEnd(158);
  const work = "We plan and buy media in accordance with the campaign strategy and the behaviours of the specific audiences we are targeting for our clients.";
  const navigation = "Explore the public portfolio. ".repeat(55);
  const extracted = `${navigation}${heading}${description}${work} Our clients value our independence. ${navigation}`;
  const { pages } = await acquire(capturedPage(url, extracted), {
    domain, roles: ["owner"], known_pages: [url], company_type: "agency",
  });

  assert(pages[0].excerpts.some(excerpt => excerpt.includes(work)));
});

test("keeps short source pages intact and locates titles outside ASCII", async () => {
  const domain = "example.com";
  const url = `https://${domain}/about`;
  const input = { domain, roles: ["Éditrice"], known_pages: [url], company_type: "any" };
  const opening = "Projects and services. ".repeat(38);
  const shortPage = `${opening} Aïcha Ndiaye manages our publishing department.`;
  const short = await acquire(capturedPage(url, shortPage), input);
  assert.deepEqual(short.pages[0].excerpts, [shortPage]);

  const rolePassage = "Aïcha Ndiaye, Éditrice, leads the publishing department.";
  const long = await acquire(capturedPage(url, `${opening.repeat(3)} ${rolePassage}`), input);
  assert(long.pages[0].excerpts.some(excerpt => excerpt.includes(rolePassage)));
});

test("a linked work page can complete first-party research before a paid search", async () => {
  const domain = "example.com";
  const site = `https://${domain}/`;
  const about = `${site}about`;
  const work = `${site}the-work`;
  const excerpts = {
    [site]: "Independent Creative Agency.",
    [about]: "This agency is owned and operated by Nora Reed.",
    [work]: "Our team delivers integrated advertising campaigns.",
  };
  const searches = [];
  const ctx = {
    async skill(ref, input) {
      if (ref === "../web-search#search") {
        searches.push(input);
        return { search_result: { sources: [], reported_cost_usd: 0.007 } };
      }
      const { url, extract } = input;
      const extracted = extract === "links" ? [{ url: about, text: "About" }, { url: work, text: "Our work" }] : excerpts[url];
      return { provider_operation: await capturedPage(url, extracted).read() };
    },
    read: async operation => operation,
  };

  for (const roles of [["owner"], []]) {
    const report = await acquire(ctx, { domain, roles, company_type: "agency", page_strategy: "site_first" });

    assert.deepEqual(searches, []);
    assert.deepEqual(report.pages.map(({ url }) => url), [site, about, work]);
    assert.equal(report.search_cost_usd, null);
  }
});

test("only current named role clues suppress a fallback search", async () => {
  const domain = "example.com";
  const site = `https://${domain}/`;
  const about = `${site}about`;
  const filler = "Independent teams develop campaigns across strategy, design and production. ".repeat(100);
  const titles = [
    ["This agency was founded by Nora Reed.", 0],
    ["Nora Reed is our founder.", 0],
    ["Founder: Nora Reed.", 0],
    ["Nora Reed is our former founder.", 1],
    ["Our founder works with independent companies.", 1],
  ];

  for (const [aboutText, expectedSearches] of titles) {
    let searches = 0;
    const ctx = {
      async skill(ref, input) {
        if (ref === "../web-search#search") {
          searches += 1;
          return { search_result: { sources: [], reported_cost_usd: 0.007 } };
        }
        const { url, extract } = input;
        const extracted = extract === "links" ? [{ url: about, text: "About" }]
          : url === about ? `${filler}${aboutText}`
            : `Independent Digital Agency. We design campaigns for our clients. ${filler}`;
        return { provider_operation: await capturedPage(url, extracted).read() };
      },
      read: async operation => operation,
    };

    await acquire(ctx, { domain, roles: ["Founder", "Owner"], company_type: "agency", page_strategy: "site_first" });
    assert.equal(searches, expectedSearches, aboutText);
  }
});

test("an open role search only retains named people with an exact current title passage", () => {
  const domain = "example.com";
  const excerpts = ["Kai Patel is our Managing Partner.", "Nora Reed is a former owner."];
  const { research } = check(null, {
    domain, roles: [], pages: [{ url: `https://${domain}/about`, digest: "digest", excerpts }], failures: 0,
    candidates: [
      { name: "Kai Patel", role: "Managing Partner", quote: excerpts[0], page_number: 1 },
      { name: "Kai Patel", role: "Chief Executive", quote: excerpts[0], page_number: 1 },
      { name: "Nora Reed", role: "owner", quote: excerpts[1], page_number: 1 },
    ],
  });

  assert.deepEqual(research.people.map(({ name, role }) => [name, role]), [["Kai Patel", "Managing Partner"]]);
  assert.equal(research.candidates_rejected, 2);
});

test("reads an approved biography before generic company links", async () => {
  const domain = "example.com";
  const site = `https://${domain}/`;
  const profile = `${site}about-nora-reed`;
  const scheduled = [];
  const ctx = {
    async skill(ref, { url, extract }) {
      assert.equal(ref, "../web-fetch#web-fetch");
      scheduled.push([url, extract]);
      const text = url === profile ? "Nora Reed is our Founder." :
        "We are an independent marketing agency. We design websites for our clients.";
      const extracted = extract === "links" ? [{url: profile, text: "About"}] : text;
      return { provider_operation: await capturedPage(url, extracted).read() };
    },
    read: async operation => operation,
  };
  const report = await acquire(ctx, {
    domain, roles: ["Founder"], known_pages: [profile], company_type: "agency", page_strategy: "site_first",
  });
  assert.deepEqual(scheduled, [[profile, "text"], [site, "text"], [site, "links"]]);
  assert.equal(report.has_pages, true);
});
