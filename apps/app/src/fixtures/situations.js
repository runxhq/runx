/* Round 9's five situations (mockups/ui-2026-11-19/round-9/data.js), as they were drawn:
   the world fixtures/world.ts folds into runx's views. Times are minutes from
   midnight today. Nothing here is drawn directly. */
const H = (h, m = 0) => h * 60 + m; // minutes into today
const D = (d, h, m = 0) => d * 1440 + H(h, m); // d days from today

const SKILLS = [
  { name: "cold-outreach", ref: "runx/cold-outreach", version: "1.4.0", tier: "first_party", mark: "assets/skill-cold-outreach.svg", template: true,
    says: "Prepare one relevant, evidence-bound cold email for an exact prospect using scoped brand and taste context; hold unsafe or unsupported contact and leave delivery to an approved mail capability.",
    methods: [
      { name: "batch", purpose: "Find, qualify and draft for the next prospects on a list", inputs: ["audience", "offer", "sender", "max_per_wake"], pauses: true, spends: false, turns: true },
      { name: "prepare", purpose: "Draft one email for one prospect", inputs: ["lead", "offer", "sender"], pauses: true, spends: false, turns: true },
    ] },
  { name: "lead-enrichment", ref: "runx/lead-enrichment", version: "1.1.2", tier: "first_party", mark: "assets/skill-lead-enrichment.svg",
    says: "Normalize factual person and company evidence for one confidently matched lead, preserving provenance, freshness, missing fields and conflicts.",
    methods: [{ name: "enrich", purpose: "Gather and normalise what is known about one lead", inputs: ["lead"], pauses: false, spends: false, turns: true }] },
  { name: "lead-qualify", ref: "runx/lead-qualify", version: "1.0.4", tier: "first_party", mark: "assets/skill-lead-qualify.svg",
    says: "Assess known person or company facts against supplied ICP criteria, keeping commercial fit separate from contact eligibility.",
    methods: [{ name: "assess", purpose: "Judge one lead against the criteria given", inputs: ["lead", "criteria"], pauses: false, spends: false, turns: true }] },
  { name: "github-issue-to-pr", ref: "runx/github-issue-to-pr", version: "2.0.1", tier: "first_party", template: true,
    says: "Implement one scafld-governed repository issue with normal host tools, prove the tested change through its finalize wall, and optionally publish the exact pull request through scoped provider authority with readback.",
    methods: [{ name: "implement", purpose: "Take one issue to a tested change and a pull request", inputs: ["repository", "issue", "publish"], pauses: true, spends: false, turns: true }] },
  { name: "invoice-pay", ref: "runx/invoice-pay", version: "0.9.3", tier: "first_party", template: true,
    says: "Bind one invoice to exact buyer payment terms, then use pay with native authority, approval and independent readback.",
    methods: [{ name: "pay", purpose: "Check one invoice against its order and pay it", inputs: ["invoice", "terms"], pauses: true, spends: true, turns: false }] },
  { name: "support-triage", ref: "runx/support-triage", version: "1.2.0", tier: "first_party", template: true,
    says: "Triage a customer request against supplied product evidence and return a grounded, unsent reply or a specialist review route.",
    methods: [{ name: "triage", purpose: "Answer one request from the evidence, or route it", inputs: ["request", "evidence"], pauses: true, spends: false, turns: true }] },
  { name: "message", ref: "runx/message", version: "0.2.0", tier: "first_party",
    says: "Send one digest-bound message on behalf of a principal, posting to a channel or replying in a bound conversation through a compatible connector, after exact approval and independent provider readback.",
    methods: [{ name: "send", purpose: "Send one exact message and read it back", inputs: ["message", "principal"], pauses: true, spends: false, turns: false }] },
  { name: "release", ref: "runx/release", version: "1.0.0", tier: "first_party", template: true,
    says: "Prepare, approve, execute, and independently verify a versioned release through a project-owned exact-command profile.",
    methods: [{ name: "prepare", purpose: "Prepare a release and run its profile's commands", inputs: ["project", "version"], pauses: true, spends: false, turns: false }] },
  { name: "cve-audit", ref: "runx/cve-audit", version: "1.1.0", tier: "first_party", template: true,
    says: "Audit exact npm dependency versions against OSV through runx native HTTP and emit replay-verified evidence with no unverified findings.",
    methods: [{ name: "audit", purpose: "Check a lockfile's exact versions against OSV", inputs: ["lockfile"], pauses: false, spends: false, turns: false }] },
  { name: "attention-review", ref: "runx/attention-review", version: "0.8.0", tier: "first_party", template: true,
    says: "Decide which bounded personal observations warrant attention, then return a source-bound private briefing intent and next-check proposal.",
    methods: [{ name: "review", purpose: "Read what arrived and say what deserves attention", inputs: ["sources"], pauses: false, spends: false, turns: true }] },
  { name: "content-package", ref: "runx/content-package", version: "1.0.2", tier: "first_party", template: true,
    says: "Turn governed source evidence into a citation-bound reader-facing draft, channel package, and provider-neutral publication handoff.",
    methods: [{ name: "draft", purpose: "Write one piece from the sources given", inputs: ["sources", "channel"], pauses: true, spends: false, turns: true }] },
  { name: "web-fetch", ref: "runx/web-fetch", version: "1.2.2", tier: "first_party",
    says: "Fetch and extract one public web source, optionally restrict its hosts, and return the content by digest with full provenance.",
    methods: [{ name: "fetch", purpose: "Fetch one page and extract its text", inputs: ["url", "hosts"], pauses: false, spends: false, turns: false }] },
  { name: "reflect", ref: "runx/reflect", version: "0.12.0", tier: "first_party", template: true,
    says: "Read the record since its mark, judge it against checks laid out first, and keep what holds up as a change the person approves.",
    methods: [{ name: "review", purpose: "Review the runs since the last review", inputs: ["since"], pauses: true, spends: false, turns: true }] },
  { name: "stripe-reconcile", ref: "harborworks/stripe-reconcile", version: "0.3.1", tier: "community",
    says: "Match a day's Stripe payouts to ledger entries and list what doesn't match.",
    methods: [{ name: "reconcile", purpose: "Match one day's payouts to the ledger", inputs: ["day"], pauses: false, spends: false, turns: false }] },
];

const MEMORY = {
  levels: [
    { id: "personal", label: "Personal", stream: "personal" },
    { id: "workspace", label: "Workspace", name: "quaywise", stream: "workspace:ws_7c21e0a94f3b8d6c1e5a2f907b4d3c18" },
    { id: "project", label: "Project", name: "api", stream: "project:ws_7c21e0a94f3b8d6c1e5a2f907b4d3c18:api" },
    { id: "brand", label: "Brand", name: "quaywise", stream: "brand:ws_7c21e0a94f3b8d6c1e5a2f907b4d3c18:quaywise" },
  ],
  entries: [
    { key: "0c5e88a1", v: 1, level: "personal", kind: "said", purpose: "mandate", date: "2026-09-02", line: "Never send anything in my name on a weekend.", text: "never send anything in my name on a weekend", sources: ["you, in Brave on this Mac"], confirmed: "2 Sep 2026, 18:04", read: 212 },
    { key: "5d02b7ee", v: 2, level: "personal", kind: "said", purpose: "procedure", date: "2026-10-11", state: "edited", line: "For any price, quote the page it came from.", text: "for any price, quote the page it came from", sources: ["you, answering outreach on 11 Oct"], confirmed: "14 Oct 2026, 09:31", read: 188,
      history: [{ v: 1, date: "2026-10-11", text: "always link the pricing page" }] },
    { key: "e7719c40", v: 1, level: "personal", kind: "said", purpose: "confirmed_memory", date: "2026-11-03", valid_until: "2026-12-29", line: "I'm away 22 to 29 December.", text: "I'm away 22 to 29 December", sources: ["you, in Brave on this Mac"], confirmed: "3 Nov 2026, 11:20", read: 41 },
    { key: "81fa2d9b", v: 1, level: "workspace", kind: "said", purpose: "procedure", date: "2026-10-20", line: "Pull requests target main and carry a changelog line.", text: "PRs go to main, and every one needs its changelog line", sources: ["you, declining issues#implement on 20 Oct"], confirmed: "20 Oct 2026, 15:48", read: 64 },
    { key: "b3340e17", v: 1, level: "workspace", kind: "said", purpose: "confirmed_memory", date: "2026-10-28", line: "The staging database is quay_stg; quay_dev is abandoned.", text: "staging is quay_stg. quay_dev is abandoned, don't touch it", sources: ["you, answering issues on 28 Oct"], confirmed: "28 Oct 2026, 10:02", read: 19,
      answers: { asked: "Which database do the booking tests run against?", by: "issues", where: "run r4be21c, round 2" } },
    { key: "4be17c02", v: 1, level: "brand", kind: "said", purpose: "mandate", date: "2026-10-02", line: "Never name a customer without a public case study.", text: "never name a customer unless there's a public case study", sources: ["you, in Brave on this Mac"], confirmed: "2 Oct 2026, 08:15", read: 96 },
    { key: "a91d33f0", v: 1, level: "brand", kind: "said", purpose: "confirmed_memory", date: "2026-11-04", valid_until: "2027-03-31", line: "The pilot price is AUD 450 a month per depot, to 31 March 2027.", text: "pilot is AUD 450 a month per depot until 31 March 2027", sources: ["you, answering outreach on 4 Nov"], confirmed: "4 Nov 2026, 14:12", read: 58,
      answers: { asked: "What may I quote for the pilot?", by: "outreach", where: "run r19ac04, round 3" } },
    { key: "c20f6a55", v: 3, level: "brand", kind: "observed", purpose: "observation", date: "2026-11-18", line: "Replies arrive at ops@ addresses more often than named ones (7 of 11).", text: "Of 11 replies since 20 October, 7 came from an ops@ or dispatch@ address, 4 from the named person.", sources: ["11 runs of outreach", "receipt 6e0b…41c2"], read: 22,
      history: [{ v: 2, date: "2026-11-11", text: "Of 8 replies, 5 came from an ops@ address." }, { v: 1, date: "2026-11-04", text: "Of 4 replies, 3 came from an ops@ address." }] },
    { key: "1f8d47c3", v: 1, level: "brand", kind: "observed", purpose: "observation", date: "2026-11-19", line: "Harbor Freight's Port Botany depot books docks by phone the day before.", text: "Harbor Freight's notice of 14 October says carriers at Port Botany book a dock by phone the day before.", sources: ["web-fetch harborfreight.example/news/depot-booking", "receipt 9f2c…e3b8"], read: 1 },
    { key: "77a0be12", v: 1, level: "project", kind: "observed", purpose: "observation", date: "2026-11-12", line: "CI takes about 9 minutes; the booking tests are 6 of them.", text: "Across 14 pull requests, CI took 8 to 10 minutes. The booking suite alone took 5 to 6.", sources: ["14 runs of issues"], read: 9 },
    { key: "d94c1e08", v: 2, level: "project", kind: "observed", purpose: "observation", date: "2026-11-15", state: "superseded", line: "Booking changes are usually reviewed by jchen.", text: "jchen reviewed 9 of the last 11 pull requests that touched src/booking.", sources: ["github pull requests 441 to 480"], read: 6,
      history: [{ v: 1, date: "2026-11-01", text: "jchen reviewed 4 of 5 booking pull requests." }] },
    { key: "3ab6f219", v: 1, level: "workspace", kind: "observed", purpose: "observation", date: "2026-11-09", line: "Invoices from Harbor Logistics arrive on the 18th or 19th.", text: "The last 4 invoices from Harbor Logistics arrived on the 18th or 19th of the month.", sources: ["4 runs of payables"], read: 3 },
  ],
  changes: [
    { id: "m1", state: "proposed", request: "q11", what: "Keep your words as a mandate", line: "Never state how many forwarders use Quaywise.", level: "brand", at: H(3, 35), evidence: ["run reflect 03:30", "your decline, Tue 09:12"] },
    { id: "m2", state: "kept", what: "Observation superseded", line: "Replies arrive at ops@ addresses more often than named ones (7 of 11).", level: "brand", at: D(-1, 3, 33), evidence: ["11 runs of outreach", "receipt 6e0b…41c2"] },
    { id: "m3", state: "approved", what: "Words corrected", line: "For any price, quote the page it came from.", level: "personal", at: D(-36, 9, 31), evidence: ["your answer, 14 Oct 09:31"] },
    { id: "m4", state: "declined", what: "Keep your words as a procedure", line: "Send drafts before 10:00 only.", level: "brand", at: D(-9, 3, 36), evidence: ["3 runs of outreach"], reason: "that was about one week, not a rule" },
  ],
};

const SETTINGS = {
  runx: { on: true, version: "0.12.0", port: 4680, at_login: true, since: D(-6, 12, 14) },
  model: { provider: "openai-compatible", endpoint: "http://127.0.0.1:8080/v1", model: "qwen3-32b-q5", window: 131072, output_cap: 8192, price_in: 0, price_out: 0, ready: true, ms: 38 },
  answers: { policy: "proof" },
  connections: [
    { connector: "gmail", binding: "alex@quaywise.example", ready: true, loops: ["outreach", "support", "payables"] },
    { connector: "github", binding: "quaywise (app installation)", ready: true, loops: ["issues", "releases"] },
    { connector: "link", binding: "card ending 4821", ready: true, loops: ["payables"] },
    { connector: "osv", binding: "public", ready: true, loops: ["deps-audit"] },
    { connector: "google-calendar", binding: "alex@quaywise.example", ready: true, loops: ["inbox-brief"] },
    { connector: "nitrosend", binding: "alex@quaywise.example", ready: true, loops: [] },
  ],
  clients: [
    { name: "Brave on this Mac", paired: "4 Nov 2026", seen: "now", here: true },
    { name: "Claude Code", paired: "4 Nov 2026", seen: "16:31", agent: true },
    { name: "Chrome on the studio iMac", paired: "21 Oct 2026", seen: "2 Nov", revoked: "2 Nov 2026" },
  ],
};

const LOOPS = [
  { name: "outreach", calls: "cold-outreach#batch", state: "running",
    goal: { says: "Five positive replies a fortnight, from people who fit.", evaluator: "cold-outreach#measure", window: "14d", met: "go_on", revise: "strategise", standing: "met" },
    ends: { written: "2027-03-31", at: "2027-03-31T13:00:00Z" },
    brief: "Operations leads at freight forwarders with 50 to 500 staff, about cutting dock wait times.\nOne email each, no follow-up unless they reply. Hold anyone whose role we can't verify.",
    on: [{ trigger: "time", days: [1, 2, 3, 4, 5], at: [H(9), H(14)] }],
    typical: { secs: [70, 160], inp: [38e3, 64e3], out: [2200, 4600] },
    inputs: { audience: "ops leads, freight forwarders, 50 to 500 staff", offer: "quaywise pilot", sender: "alex@quaywise.example", max_per_wake: 6 },
    authority: ["read runx/memory/said:*", "write runx/memory/observed:brand:*", "web-fetch, any host", "message as alex@quaywise.example, each on your approval"],
    limits: [{ label: "messages a day", used: 4, of: 20 }],
    watches: [{ what: "store leads", position: "row 218 of 640" }],
    records: [{ view: "stream", name: "prospects", stages: [["found", 38], ["qualified", 14], ["drafted", 4], ["sent", 9], ["replied", 2], ["held", 6]] }] },
  { name: "issues", calls: "github-issue-to-pr#implement", state: "running",
    brief: "Issues labelled runx in quaywise/api. Small fixes only: one change, its tests, its changelog line.\nAsk before touching the booking schema.",
    on: [{ trigger: "webhook", source: "github: issue labelled runx", rate: 0.22, hours: [9, 18], today: [H(10, 12), H(13, 5), H(16, 31)] }],
    typical: { secs: [380, 900], inp: [140e3, 320e3], out: [9e3, 22e3] },
    inputs: { repository: "quaywise/api", publish: "on approval" },
    authority: ["files in ~/work/quaywise/api", "commands: pnpm, git", "github: quaywise/api, pull requests on your approval"],
    limits: [{ label: "open pull requests", used: 1, of: 3 }],
    watches: [{ what: "github webhook", position: "delivery 3 of 3 today" }],
    records: [{ view: "stream", name: "issues", stages: [["taken", 3], ["tested", 2], ["published", 1], ["merged", 14], ["handed back", 2]] }] },
  { name: "payables", calls: "invoice-pay#pay", state: "running",
    brief: "Invoices that reach invoices@quaywise.example. Pay what matches a purchase order, within the month's limit.\nAnything else waits for me.",
    on: [{ trigger: "feed", source: "gmail: invoices@quaywise.example", rate: 0.07, hours: [8, 18], today: [H(8, 41), H(11, 30)] }],
    typical: { secs: [40, 90], inp: [18e3, 30e3], out: [900, 1800] },
    inputs: { terms: "net 30, matched to a purchase order", ledger: "store ledger" },
    authority: ["gmail: read invoices@quaywise.example", "store: purchase-orders, ledger", "pay with link, each on your approval"],
    limits: [{ label: "payables this month", used: 3180, of: 5000, unit: "AUD" }],
    watches: [{ what: "gmail invoices@", position: "message 2 of 2 today" }],
    records: [{ view: "table", name: "ledger", rows: 46 }] },
  { name: "support", calls: "support-triage#triage", state: "running",
    brief: "Requests to support@quaywise.example. Answer from the product docs and the account's record.\nRefunds, legal and anything angry come to me.",
    on: [{ trigger: "feed", source: "gmail: support@quaywise.example", rate: 2.6, hours: [7, 22], days: [0, 1, 2, 3, 4, 5, 6], pins: [H(15, 22), H(16, 1)] }],
    typical: { secs: [20, 70], inp: [9e3, 21e3], out: [500, 1400] },
    inputs: { evidence: "docs/, store accounts", tone: "brand quaywise" },
    authority: ["gmail: read and reply as support@quaywise.example", "store: accounts, read", "files: docs/, read"],
    limits: [{ label: "replies an hour", used: 6, of: 30 }],
    watches: [{ what: "gmail support@", position: "message 33 of 33 today" }],
    records: [{ view: "stream", name: "requests", stages: [["new", 0], ["answered", 31], ["routed to you", 2], ["waiting on them", 5]] }] },
  { name: "releases", calls: "release#prepare", state: "running",
    brief: "Cut a release of quaywise/api when I ask. Run the project's release profile and nothing else.",
    on: [{ trigger: "message", source: "your message", today: [H(12, 40)] }],
    typical: { secs: [200, 300], inp: [30e3, 50e3], out: [2e3, 4e3] },
    inputs: { project: "quaywise/api", profile: "release.yaml" },
    authority: ["files in ~/work/quaywise/api", "commands in release.yaml, each on your approval"],
    limits: [],
    watches: [],
    records: [{ view: "table", name: "releases", rows: 12 }] },
  { name: "inbox-brief", calls: "attention-review#review", state: "running",
    brief: "Each morning, what in my inbox and calendar needs me today. Five lines at most.",
    on: [{ trigger: "time", at: [H(7, 30)] }],
    typical: { secs: [50, 80], inp: [22e3, 30e3], out: [600, 900] },
    inputs: { sources: ["gmail alex@", "google-calendar"] },
    authority: ["gmail: read alex@quaywise.example", "google-calendar: read"],
    limits: [], watches: [],
    records: [{ view: "document", name: "today's brief", rows: 5 }] },
  { name: "deps-audit", calls: "cve-audit#audit", state: "failing",
    brief: "Audit quaywise/api's lockfile against OSV every night. Tell me only about what's new.",
    on: [{ trigger: "time", at: [H(2)] }],
    typical: { secs: [30, 50], inp: [6e3, 9e3], out: [300, 500] },
    inputs: { lockfile: "~/work/quaywise/api/pnpm-lock.yaml" },
    authority: ["files: pnpm-lock.yaml, read", "http: api.osv.dev"],
    limits: [], watches: [],
    fails: { from: D(-2, 2), told: D(-1, 8, 10), failure: { decided_by: "runx", reason: "`api.osv.dev` answered 503 three times in 40 s", next: "tomorrow 02:00" } },
    records: [{ view: "table", name: "findings", rows: 3 }] },
  { name: "weekly-digest", calls: "content-package#draft", state: "running",
    brief: "A Friday note to customers: what shipped this week, from the changelog and merged pull requests.",
    on: [{ trigger: "time", days: [5], at: [H(15)] }],
    typical: { secs: [120, 200], inp: [40e3, 60e3], out: [3e3, 5e3] },
    inputs: { sources: ["CHANGELOG.md", "merged pull requests"], channel: "email, customers list" },
    authority: ["files: CHANGELOG.md, read", "github: quaywise/api, read", "message to the customers list, on your approval"],
    limits: [], watches: [],
    records: [{ view: "document", name: "drafts", rows: 7 }] },
  { name: "reflect", calls: "reflect#review", state: "running",
    brief: "Each night, read the day's runs. Propose what would have gone better, with the runs that show it.",
    on: [{ trigger: "time", at: [H(3, 30)] }],
    typical: { secs: [150, 260], inp: [60e3, 110e3], out: [3e3, 6e3] },
    inputs: { since: "the last review" },
    authority: ["run.list, run.read", "write runx/memory/observed:*", "changes to loops and memory, each on your approval"],
    limits: [], watches: [{ what: "the record", position: "through 03:30 today" }],
    records: [{ view: "table", name: "changes", rows: 4 }],
    // What a night's review returns, in the order reflect lists it: what it recommends and the changes it would make,
    // each with its diff, before what it found of each check and the window it read.
    returns: {
      recommendations: [
        { change: "Have `outreach` read the lead's latest news before it drafts, and open with what it finds.", reason: "The six drafts you approved each opened with a fact from the company's own site. The three you declined didn't.",
          measure: "Compare how many of a week's drafts you decline, against 3 of 9 this week.", evidence: ["runx://loops/outreach", "runx://loops/reflect"] },
        { change: "Run `deps-audit` once a week instead of each night.", reason: "Its last six runs found nothing new and each read the same lockfile.",
          measure: "Compare the advisories it reports in a month against the month before.", evidence: ["runx://loops/deps-audit"] },
      ],
      proposals: [
        { subject: "outreach/openings", proposal: { title: "Open outreach drafts with a fact about the company", rationale: "The three drafts you declined this week opened with Quaywise's own figures.",
          files: [{ path: "loops/outreach.yaml", diff: "@@ -2,1 +2,1 @@\n-brief: Draft a first email to each new lead that fits.\n+brief: Draft a first email to each new lead that fits. Open with a fact about their company, never with our own figures." }] } },
        { subject: "memory/forwarders", proposal: { title: "Keep “Never state how many forwarders use Quaywise.”", rationale: "You said it when you declined the draft to Victor Lund.",
          files: [{ path: "said:brand/quaywise", diff: "@@ -0,0 +1,1 @@\n+Never state how many forwarders use Quaywise." }] } },
      ],
      findings: [
        { check: "outreach_openings", finding: { met: false, summary: "Three of the nine drafts you reviewed this week opened with Quaywise's own figures, and you declined all three. The six you approved opened with a fact about the company the draft was for.", evidence: ["runx://loops/outreach", "sha256:4c1d9a7e02b5f8366e0a1c9d7b3f5e2a8c4d6f0b1a3e5c7d9f2b4a6c8e0d1f3a"] } },
        { check: "support_answers", finding: { met: true, summary: "Every thread `support` read this week was answered or routed inside its window.", evidence: ["runx://loops/support"] } },
        { check: "deps_audit_noise", dropped: "it cites a run the record doesn't hold" },
      ],
      window: { reader: "reflect", runs: 41, read_to_end: true, checks: { laid_out: 3, met: 1 } },
      unread: [],
    } },
];

const mail = (to, subject, body) => ({ type: "message", channel: "email", from: "Alex Moreno <alex@quaywise.example>", to, subject, body });
const outreachTrail = (host, who, words) => [
  { target: "lead-enrichment#enrich", arg: host, ms: 2140, result: "11 facts, 2 missing" },
  { target: "web-fetch#fetch", arg: host + "/news", ms: 880, result: "1 page, by digest",
    view: { kind: "lines", lines: ["Carrier notice, 14 October", "From 1 November, carriers delivering to the depot book a dock by phone the day before arrival.", "Bookings close at 16:00. A truck without one waits for the next free window."] } },
  { target: "lead-qualify#assess", arg: who, ms: 1460, result: "fits 4 of 4 criteria",
    view: { kind: "table", cols: ["criterion", "found"], rows: [["freight forwarder", "yes"], ["50 to 500 staff", "yes"], ["names an operations role", "yes"], ["role on its own site", "yes"]] } },
  { target: "cold-outreach#prepare", arg: who, ms: 5210, result: `draft, ${words} words` },
];
const OUT = { run: ["outreach", H(14)], loop: "outreach", kind: "approval", together: "outreach 14:00", uses: { connector: "gmail", binding: "alex@quaywise.example" }, proof: true,
  options: [{ id: "approve", label: "Approve and send", primary: true }, { id: "decline", label: "Decline" }] };

const REQUESTS = [
  { ...OUT, id: "q1", since: H(14, 2), digest: "9f2c41d07a6be3b8", limits: [{ label: "messages today", used: 4, add: 1, of: 20 }],
    what: mail("Dana Whitlock <dana.whitlock@harborfreight.example>", "Dock waits at Port Botany", [
      "Hi Dana,",
      "Harbor Freight's notice last month says carriers at your Port Botany depot now book a dock by phone the day before. Quaywise replaces that step: carriers pick a window online, and the yard sees the day's queue in one list.",
      "Would 15 minutes next week be worth it?",
      "Alex Moreno\nQuaywise" ]),
    said: "Dana runs the Port Botany depot. Their October notice says carriers book by phone the day before, which is the step Quaywise replaces. I kept to that one fact and left our own figures out.",
    trail: outreachTrail("harborfreight.example", "Dana Whitlock", 58) },
  { ...OUT, id: "q2", since: H(14, 2), digest: "41b07ce2d95a0f13", limits: [{ label: "messages today", used: 5, add: 1, of: 20 }],
    what: mail("Marcus Oyelaran <m.oyelaran@tasmanlines.example>", "Your Brisbane cross-dock", [
      "Hi Marcus,",
      "Tasman Lines' job ad for a second yard coordinator in Brisbane mentions \"managing the morning queue by radio\". Quaywise gives carriers a booked window, so the queue is a list the coordinator reads, not a channel they run.",
      "Happy to show you on a call, if that's useful.",
      "Alex Moreno\nQuaywise" ]),
    said: "Marcus is operations manager for Queensland. The job ad is the only public statement about how the yard runs, so the email rests on it and quotes it.",
    trail: outreachTrail("tasmanlines.example", "Marcus Oyelaran", 61) },
  { ...OUT, id: "q3", since: H(14, 3), digest: "c7730aa19e42b6d0", limits: [{ label: "messages today", used: 6, add: 1, of: 20 }],
    what: mail("Priya Raman <priya@keelhaul.example>", "Two-hour turnarounds", [
      "Hi Priya,",
      "Keelhaul's customer page promises a two-hour truck turnaround at Fremantle. Booked dock windows are how other forwarders hold a promise like that on a busy day.",
      "Can I send you a two-minute walkthrough?",
      "Alex Moreno\nQuaywise" ]),
    said: "Priya is head of operations. The two-hour promise is on their own customer page. I did not state that other forwarders are customers, only what booked windows do.",
    trail: outreachTrail("keelhaul.example", "Priya Raman", 49) },
  { ...OUT, id: "q4", since: H(14, 3), digest: "08de5b6f31c9a724", limits: [{ label: "messages today", used: 7, add: 1, of: 20 }],
    what: mail("Tom Achterberg <tom.a@northquay.example>", "Booking windows at Fremantle", [
      "Hi Tom,",
      "North Quay's terminal update of 3 November lists three days in October when the gate queue passed 40 trucks. Quaywise spreads arrivals across booked windows, so the gate sees them in order.",
      "Would it help to see how the yard view works?",
      "Alex Moreno\nQuaywise" ]),
    said: "Tom is yard manager. The terminal update is theirs and dated. The 40-truck figure is quoted from it, with the page kept by digest.",
    trail: outreachTrail("northquay.example", "Tom Achterberg", 55) },
  { id: "q5", kind: "approval", loop: "issues", run: ["issues", H(13, 5)], since: H(13, 19), digest: "5a1e0c88f2b3d761", proof: true,
    uses: { connector: "github", binding: "quaywise (app installation)" },
    limits: [{ label: "open pull requests", used: 1, add: 1, of: 3 }],
    what: { type: "change", act: "open a pull request", repo: "quaywise/api", head: "runx/issue-481-window-overlap", base: "main", title: "Reject overlapping dock windows (#481)",
      files: [
        { path: "src/booking/windows.ts", add: 21, del: 4, hunks: [
          { at: "@@ -38,8 +38,8 @@ export function reserve(dock: Dock, window: Window)", lines: [
            [" ", "  assertOpen(dock, window);"],
            ["-", "  if (dock.windows.some((w) => w.start === window.start)) {"],
            ["-", "    throw new Conflict(\"window taken\");"],
            ["+", "  const clash = dock.windows.find((w) => overlaps(w, window));"],
            ["+", "  if (clash) {"],
            ["+", "    throw new Conflict(`overlaps ${clash.id}`);"],
            [" ", "  }"],
            [" ", "  dock.windows.push(window);"]] },
          { at: "@@ -61,0 +62,4 @@", lines: [
            ["+", "function overlaps(a: Window, b: Window) {"],
            ["+", "  return a.start < b.end && b.start < a.end;"],
            ["+", "}"]] }] },
        { path: "test/booking/windows.test.ts", add: 24, del: 0 },
        { path: "CHANGELOG.md", add: 3, del: 0 }] },
    said: "Issue #481: two carriers booked 09:00 to 10:00 and 09:30 to 10:30 on dock 4. reserve() compared start times only. The change compares whole windows. The two new tests fail on main and pass on this branch.",
    trail: [
      { target: "github#issue.read", arg: "quaywise/api #481", ms: 420, result: "1 issue, 3 comments" },
      { target: "files#read", arg: "src/booking/windows.ts", ms: 12, result: "88 lines" },
      { target: "files#edit", arg: "src/booking/windows.ts", ms: 9, result: "+21 −4" },
      { target: "command", arg: "pnpm test", ms: 41200, result: "exit 0, 214 passed" }],
    options: [{ id: "approve", label: "Approve and open", primary: true }, { id: "decline", label: "Decline" }] },
  { id: "q6", kind: "purchase", loop: "payables", run: ["payables", H(11, 30)], since: H(11, 31), digest: "e09b3f7712ac45d8", proof: true,
    uses: { connector: "link", binding: "card ending 4821" },
    limits: [{ label: "payables this month", used: 3180, add: 1240, of: 5000, unit: "AUD" }],
    what: { type: "purchase", amount: "1,240.00", currency: "AUD", payee: "Harbor Logistics Pty Ltd", memo: "Invoice INV-2291, container haulage, October", due: "26 Nov 2026",
      lines: [["Haulage, 8 containers", "1,040.00"], ["Fuel levy", "87.27"], ["GST", "112.73"]] },
    said: "The invoice matches purchase order PO-0931: 8 containers at AUD 130. The payee's ABN and bank details are the ones on the last three invoices paid.",
    trail: [
      { target: "gmail#message.read", arg: "INV-2291.pdf", ms: 610, result: "1 attachment, by digest" },
      { target: "extract#document", arg: "INV-2291.pdf", ms: 3900, result: "14 fields, each quoted" },
      { target: "store#read", arg: "purchase-orders/PO-0931", ms: 104, result: "1 order, open" }],
    options: [{ id: "approve", label: "Pay AUD 1,240.00", primary: true }, { id: "decline", label: "Decline" }] },
  { id: "q7", kind: "question", loop: "support", run: ["support", H(15, 22)], since: H(15, 23), digest: "77c4d1e0a93b52f6", proof: false,
    what: { type: "question", text: "Mira Castellanos was charged twice on 2 November. The refund rule covers 30 days and this is day 17, but the second charge sits on an account she closed. Refund it?", note: true },
    said: "The account record shows both charges, AUD 89.00 each, 4 minutes apart. The docs' refund rule doesn't say whether a closed account still qualifies.",
    trail: [
      { target: "store#read", arg: "accounts/mira.castellanos", ms: 96, result: "2 charges on 2 Nov" },
      { target: "files#search", arg: "docs/ refund", ms: 31, result: "3 hits in docs/billing.md" }],
    options: [{ id: "refund", label: "Refund AUD 89.00", primary: true }, { id: "ask", label: "Ask for her bank reference first" }, { id: "mine", label: "Leave it with me" }] },
  { id: "q8", kind: "retry", loop: "support", run: ["support", H(16, 1)], since: H(16, 2), digest: "b21f9e04c6d8a370", proof: false,
    uses: { connector: "gmail", binding: "support@quaywise.example" },
    what: { type: "retry", target: "message#send", arg: "reply to Jonah Petrie", attempts: 3, failure: { decided_by: "gmail", at: H(16, 2), reason: "429: user rate limit exceeded", next: "runx tries again at 16:42" } },
    trail: [
      { target: "support-triage#triage", arg: "Jonah Petrie, export fails", ms: 6200, result: "reply, grounded in docs/export.md" },
      { target: "message#send", arg: "reply to Jonah Petrie", ms: 900, result: "refused by gmail, 3 times", bad: true }],
    options: [{ id: "retry", label: "Retry now", primary: true }, { id: "stop", label: "Stop this run" }] },
  { id: "q9", kind: "approval", loop: "releases", run: ["releases", H(12, 40)], since: H(12, 44), digest: "3d6a08b5e1f2c947", proof: true,
    what: { type: "command", argv: ["pnpm", "release", "--version", "2.4.0", "--publish"], cwd: "~/work/quaywise/api", method: "develop", network: ["registry.npmjs.org", "github.com"], writes: ["package.json", "CHANGELOG.md", "tag v2.4.0"] },
    said: "main is at 3c1e9f2, six commits past 2.3.2, and its checks passed. This is the publish step of release.yaml, exactly as the file has it.",
    trail: [
      { target: "files#read", arg: "release.yaml", ms: 8, result: "4 steps" },
      { target: "command", arg: "git log v2.3.2..main --oneline", ms: 140, result: "exit 0, 6 lines" },
      { target: "command", arg: "pnpm build", ms: 38400, result: "exit 0" }],
    options: [{ id: "approve", label: "Approve and run", primary: true }, { id: "decline", label: "Decline" }] },
  { id: "q12", kind: "proposal", loop: "reflect", run: ["reflect", H(3, 30)], since: H(3, 35), digest: "d71a04c25e9b38f6", proof: false,
    what: { type: "new_loop", name: "lead-refresh", calls: "lead-enrichment#enrich", brief: "Each Monday morning, refresh what's known about the leads outreach will write to that week, so its drafts start from this week's facts.",
      inputs: { lead: "outreach's list for the week" }, on: [{ at: "07:00", days: ["mon"], tz: "Australia/Hobart" }], wakes_on: ["at 07:00 on mon in Australia/Hobart"] },
    said: "Three of this week's declined drafts quoted a company fact more than a month old. Outreach reads its leads as it drafts; a loop that refreshes them first would hand it current ones.",
    trail: [{ target: "run.list", arg: "outreach, since 12 Nov", ms: 60, result: "9 runs" }],
    options: [{ id: "accept", label: "Make the loop", primary: true }, { id: "decline", label: "Decline" }] },
  { id: "q10", kind: "proposal", loop: "outreach", run: ["reflect", H(3, 30)], since: H(3, 34), digest: "64e2c0917fab3d58", proof: false,
    what: { type: "proposal", target: "outreach", validated: true, checks: ["the loop file parses", "inputs fit cold-outreach#batch", "no new authority"],
      changes: [
        { field: "brief", before: "One email each, no follow-up unless they reply.", after: "One email each, no follow-up unless they reply. Open with one fact about their company, never our own numbers." },
        { field: "inputs.max_per_wake", before: "6", after: "4" }] },
    said: "You reviewed 9 drafts this week and declined 3. All 3 opened with Quaywise's own figures. The 6 you approved opened with a fact about the company. Two wakes drafted six and you approved four of each.",
    trail: [
      { target: "run.list", arg: "outreach, since 12 Nov", ms: 60, result: "9 runs" },
      { target: "verdict.decide", arg: "3 checks laid out first", ms: 2100, result: "3 hold" }],
    options: [{ id: "accept", label: "Accept the change", primary: true }, { id: "decline", label: "Decline" }] },
  // The conversation's run, told about support, edits its loop: a run's edit is a proposal, kept in the
  // conversation's record and naming the loop it changes.
  { id: "q41", kind: "proposal", loop: "support", run: ["runx", H(14, 10)], since: H(14, 10.4), digest: "a93e0d51c7b24f68", proof: false,
    what: { type: "proposal", target: "support", validated: true, checks: ["the loop file parses", "inputs fit support-triage#triage", "no new authority"],
      changes: [{ field: "brief", before: "Refunds, legal and anything angry come to me.", after: "Refunds, legal and anything angry come to me. A refund over AUD 500 comes to me before you draft it." }] },
    said: "You asked for refunds over AUD 500 before support drafts them. Its brief sends refunds to you but lets it draft first, so one line changes.",
    trail: [{ target: "loop_edit", arg: "support's brief", ms: 140, result: "proposed: it waits on you" }],
    options: [{ id: "accept", label: "Accept the change", primary: true }, { id: "decline", label: "Decline" }] },
  { id: "q11", kind: "memory", loop: "reflect", run: ["reflect", H(3, 30)], since: H(3, 35), digest: "f80a7d3c25e619b4", proof: false,
    what: { type: "memory", method: "remember", quote: "don't mention how many forwarders we work with, it reads as a boast", line: "Never state how many forwarders use Quaywise.", purpose: "mandate", stream: "said:brand:ws_7c21e0a94f3b8d6c1e5a2f907b4d3c18:quaywise", date: "2026-11-17", from: "your decline of the draft to Victor Lund, Tue 09:12",
      likely: [{ handle: "4be17c02@1", line: "Never name a customer without a public case study." }] },
    said: "These are your words from a decline. Kept as a mandate they would apply to every draft for this brand, so the line and the force it's given are yours to confirm.",
    trail: [{ target: "run.read", arg: "outreach, Tue 09:00", ms: 44, result: "1 decline, with your reason" }],
    options: [{ id: "keep", label: "Keep as a mandate", primary: true }, { id: "fact", label: "Keep as a fact only" }, { id: "decline", label: "Decline" }] },
  { id: "q12", kind: "pairing", since: H(16, 22), digest: "a4c97b10d3e86f25", proof: true,
    what: { type: "pairing", client: "Safari on iPhone", origin: "https://runx.quaywise.example", passkey: "iCloud Keychain", address: "203.0.113.24", approving: "Brave on this Mac" },
    options: [{ id: "pair", label: "Pair this client", primary: true }, { id: "refuse", label: "Refuse" }] },
];

/* What a run's record holds, by the method it ran. */
const SCRIPTS = {
  // The Rust 2024 turn, once runx's browser was connected for it: its search served by the browser, Exa passed over as
  // not connected, then the edition guide read.
  "converse:searched-rust": {
    findings: [],
    rounds: [
      { step: "converse", text: "I'll search for the edition's changes, then read the edition guide.", ms: 2400,
        sent: { policy: 1180, budget: 240, work: 600, step: 1400, manuals: 3100, context: 2100, tools: 1700, transcript: 900 }, usage: { inp: 9600, out: 220, cached: 4000 },
        calls: [
          { target: "runx/web-search#search", arg: "Rust 2024 edition changes", ms: 3600, result: "8 sources",
            inside: [{ target: "search/search.query", arg: "Rust 2024 edition changes", ms: 3300, result: "8 results",
              served: { connector: "browser", passed: [{ connector: "exa", why: "no instance is selected for connector exa" }] } }] },
          { target: "runx/web-fetch#web-fetch", arg: "doc.rust-lang.org/edition-guide/rust-2024", ms: 1300, result: "read 28 KB",
            inside: [{ target: "web/page.read", arg: "doc.rust-lang.org/edition-guide/rust-2024", ms: 1200, result: "28 KB" }] }] },
      { step: "reply", text: "Replied with the edition's headline changes and the guide it read.", ms: 3700, usage: { inp: 13800, out: 480, cached: 9400 }, calls: [] }] },
  // A turn that searched the web: its search's slot passed Exa over, at the conversation's $0 money limit, and runx's
  // browser served it; then the page it found was read.
  "converse:searched": {
    findings: [],
    rounds: [
      { step: "converse", text: "I'll search for the release notes, then read the page itself.", ms: 2600,
        sent: { policy: 1180, budget: 240, work: 600, step: 1400, manuals: 3100, context: 2100, tools: 1700, transcript: 900 }, usage: { inp: 9800, out: 230, cached: 4100 },
        calls: [
          { target: "runx/web-search#search", arg: "PostgreSQL 18 release notes", ms: 3400, result: "8 sources",
            inside: [{ target: "search/search.query", arg: "PostgreSQL 18 release notes", ms: 3100, result: "8 results",
              served: { connector: "browser", passed: [{ connector: "exa", why: "it quotes $0.014 a search, and Talk to runx states no daily limit to spend it within" }] } }] },
          { target: "runx/web-fetch#web-fetch", arg: "postgresql.org/docs/18/release-18.html", ms: 1200, result: "read 41 KB",
            inside: [{ target: "web/page.read", arg: "postgresql.org/docs/18/release-18.html", ms: 1100, result: "41 KB" }] }] },
      { step: "reply", text: "Replied with the notes' headline changes and the page it read.", ms: 3900, usage: { inp: 14100, out: 520, cached: 9800 }, calls: [] }] },
  // A turn still at work: it has read what's overdue and the loop behind it, and the read it handed runx's agent is on
  // a page that's slow to answer.
  "converse:overdue": {
    findings: [],
    rounds: [
      { step: "converse", text: "I'll read what's overdue today, then the loop it names.", ms: 3800,
        sent: { policy: 1180, budget: 240, work: 600, step: 1400, manuals: 3100, context: 2100, tools: 1700, transcript: 900 }, usage: { inp: 9400, out: 180, cached: 4000 },
        calls: [
          { target: "script", arg: "today, then the loop it names", ms: 340, result: "2 calls",
            inside: [{ target: "runx/view.read", arg: "today", ms: 140, result: "1 overdue" }, { target: "runx/view.read", arg: "loops/deps-audit", ms: 180, result: "failing since Sat" }] }] },
      { step: "converse", text: "`deps-audit` has failed four runs in a row on its advisory feed. I'll have its last run read before I say why.", ms: 4600, usage: { inp: 12100, out: 240, cached: 8800 },
        calls: [
          { target: "runx/run.read", arg: "deps-audit, Sat 03:00", ms: 220, result: "failed at osv/advisory.query" },
          { target: "runx/agent#read", arg: "why osv/advisory.query fails", ms: 95000, result: "read",
            inside: [
              { target: "fs.search", arg: "osv", ms: 1700, result: "3 files" },
              { target: "fs.read", arg: "skills/deps-audit/audit.mjs", ms: 60, result: "212 lines" },
              { target: "web/page.read", arg: "status.osv.dev", ms: 90000, result: "9 KB" }] }] },
      { step: "converse", ms: 4000, usage: { inp: 14800, out: 420, cached: 11200 }, calls: [] }] },
  "cold-outreach#batch": {
    findings: [
      { rule: "repeated", part: "manuals", chars: 8400, rounds: 4, of: 4, share: 0.47 },
      { rule: "round_for_one_read", target: "runx/memory#read", chars: 238, round: 3 }],
    rounds: [
      { step: "recall", calls: [{ target: "runx/memory#index", arg: "personal, brand quaywise", ms: 110, result: "2 streams, 5 lines",
          view: { kind: "lines", lines: ["memory:said:personal", "0c5e88a1@1 2026-09-02 Never send anything in my name on a weekend.", "5d02b7ee@2 2026-10-11 For any price, quote the page it came from.", "memory:said:brand:ws_7c21e0a94f3b8d6c1e5a2f907b4d3c18:quaywise", "4be17c02@1 2026-10-02 Never name a customer without a public case study.", "a91d33f0@1 2026-11-04 The pilot price is AUD 450 a month per depot, to 31 March 2027."] },
          // The run memory#index started: its streams, each listed.
          inside: [{ target: "private/key.list", arg: "said:personal", ms: 34, result: "2 keys" }, { target: "private/key.list", arg: "said:brand quaywise", ms: 31, result: "3 keys" }] }] },
      { step: "find", text: "The leads store has 640 rows and my position is 212. I'll take the next six that name a role and check each company's own pages.", ms: 4100,
        sent: { policy: 1180, budget: 240, work: 1900, step: 2100, manuals: 8400, context: 3100, tools: 1900, transcript: 0 }, usage: { inp: 5200, out: 410, cached: 0 },
        calls: [
          { target: "store#read", arg: "leads, rows 212 to 218", ms: 108, result: "6 rows",
            view: { kind: "table", cols: ["name", "company", "role"], rows: [["Dana Whitlock", "Harbor Freight", "Depot manager"], ["Marcus Oyelaran", "Tasman Lines", "Operations manager, QLD"], ["Priya Raman", "Keelhaul", "Head of operations"], ["Tom Achterberg", "North Quay", "Yard manager"], ["Lena Fors", "Baltic Forwarding", "unknown"], ["S. Idowu", "Meridian Cargo", "unknown"]] } },
          { target: "lead-enrichment#enrich", arg: "6 leads", ms: 9400, result: "4 matched, 2 with no role found" }] },
      { step: "qualify", text: "Four fit. Lena Fors and S. Idowu have no role I can verify, so they are held, as the brief says.", ms: 3600,
        sent: { policy: 1180, budget: 240, work: 1900, step: 1700, manuals: 8400, context: 5200, tools: 1900, transcript: 2400 }, usage: { inp: 7100, out: 380, cached: 4900 },
        calls: [
          { target: "lead-qualify#assess", arg: "6 leads against the audience", ms: 5800, result: "4 fit, 2 held" },
          { target: "runx/memory#read", arg: "a91d33f0", ms: 70, result: "1 entry, 238 characters", inside: [{ target: "private/key.inspect", arg: "a91d33f0", ms: 22, result: "version 1" }] },
          // Memory read twice in one step: two runs of the same method, each under its own call.
          { target: "runx/memory#read", arg: "4be17c02", ms: 64, result: "1 entry, 61 characters", inside: [{ target: "private/key.inspect", arg: "4be17c02", ms: 19, result: "version 1" }] }] },
      { step: "draft", text: "One draft each, opening with the fact from their own page. None states a price, so the pricing rule isn't in play.", ms: 9800,
        sent: { policy: 1180, budget: 240, work: 1900, step: 2600, manuals: 8400, context: 6900, tools: 1900, transcript: 4100 }, usage: { inp: 8900, out: 1650, cached: 6800 },
        calls: [
          { target: "web-fetch#fetch", arg: "4 pages, by digest", ms: 3300, result: "4 pages" },
          { target: "cold-outreach#prepare", arg: "4 leads", ms: 20100, result: "4 drafts, 49 to 61 words" }] },
      { step: "send", text: "Each message waits for your approval. Nothing is sent until then.", ms: 1900, wait: true,
        reasoning: "Four of the six leads name a role I could check against the company's own pages. Lena Fors and S. Idowu don't, and the brief says to hold anyone whose role can't be verified, so they stay out of this batch.\n\nEach draft opens with one fact from the lead's own site and leaves Quaywise's figures out: the three drafts declined this week all opened with our numbers. None of the four states a price, so the pricing rule doesn't come into it.\n\nSending is gated, and four more keeps today's messages at 8 of 20. I ask for all four together and send nothing until each is approved.",
        sent: { policy: 1180, budget: 240, work: 1900, step: 900, manuals: 8400, context: 7400, tools: 1900, transcript: 6000 }, usage: { inp: 9600, out: 210, cached: 8800 },
        calls: [{ target: "message#send", arg: "4 messages as alex@quaywise.example", result: "waiting on you", waiting: true }] }] },
  "github-issue-to-pr#implement": {
    findings: [],
    rounds: [
      { step: "read", text: "Issue #481 reports two overlapping bookings on dock 4. I'll read reserve() and its tests before changing anything.", ms: 5200,
        sent: { policy: 1180, budget: 240, work: 1900, step: 2400, manuals: 5100, context: 2200, tools: 3400, transcript: 0 }, usage: { inp: 6100, out: 520, cached: 0 },
        calls: [
          { target: "github#issue.read", arg: "quaywise/api #481", ms: 420, result: "1 issue, 3 comments" },
          { target: "files#read", arg: "src/booking/windows.ts", ms: 12, result: "88 lines",
            view: { kind: "lines", lines: ["38  export function reserve(dock: Dock, window: Window) {", "39    assertOpen(dock, window);", "40    if (dock.windows.some((w) => w.start === window.start)) {", "41      throw new Conflict(\"window taken\");", "42    }"] } },
          { target: "files#search", arg: "reserve( in test/", ms: 28, result: "5 hits in 1 file" }] },
      { step: "change", text: "reserve() only compares start times. I'll compare whole windows and add two tests that fail on main.", ms: 11400,
        sent: { policy: 1180, budget: 240, work: 1900, step: 2400, manuals: 5100, context: 2200, tools: 3400, transcript: 5900 }, usage: { inp: 9800, out: 1900, cached: 5600 },
        calls: [
          { target: "files#edit", arg: "src/booking/windows.ts", ms: 9, result: "+21 −4" },
          { target: "files#edit", arg: "test/booking/windows.test.ts", ms: 8, result: "+24 −0" },
          { target: "command", arg: "pnpm test", ms: 41200, result: "exit 0, 214 passed",
            view: { kind: "lines", lines: ["$ pnpm test", " ✓ test/booking/windows.test.ts (9)", " ✓ test/booking/docks.test.ts (14)", " Test Files  31 passed (31)", "      Tests  214 passed (214)"] } }] },
      { step: "publish", text: "The change is tested and has its changelog line. Opening the pull request needs your approval.", ms: 2300, wait: true,
        sent: { policy: 1180, budget: 240, work: 1900, step: 1300, manuals: 5100, context: 2200, tools: 3400, transcript: 9700 }, usage: { inp: 11200, out: 240, cached: 9900 },
        calls: [
          { target: "files#edit", arg: "CHANGELOG.md", ms: 7, result: "+3 −0" },
          { target: "github#pull.create", arg: "runx/issue-481-window-overlap into main", result: "waiting on you", waiting: true }] }] },
};

const base = {
  now: H(16, 40), seen_through: H(9, 12),
  skills: SKILLS, memory: MEMORY, settings: SETTINGS, scripts: SCRIPTS,
  loops: LOOPS, requests: REQUESTS,
  over: {
    [`inbox-brief@${H(7, 30)}`]: { late: 42, lateWhy: "runx was off until 08:12" },
    [`issues@${H(16, 31)}`]: { outcome: "running" },
  },
  decisions: [{ loop: "outreach", at: H(9, 12), said: "approved", n: 4 }, { loop: "payables", at: H(8, 44), said: "approved", n: 1 }],
  messages: [
    { loop: "outreach", who: "you", text: "skip anyone at Meridian, we already talk to them", at: D(-2, 10, 5), took: 18,
      reply: "Meridian Freight is out for `outreach`. I kept it as your words, so every wake of it reads that before it drafts." },
    { loop: "runx", who: "you", text: "run inbox-brief now, I've been out since Thursday", at: H(11, 20), took: 72, woke: "inbox-brief",
      reply: "Nine need you. Harbor Logistics is chasing AUD 1,240.00 for the second time, and Mira Castellanos was charged twice on the 14th: `support` drafted her refund, and it waits on you.\n\nThe rest can wait:\n- 3 are replies you were copied on\n- 41 are noise" },
    { loop: "releases", who: "you", text: "cut 2.4.0 from main", at: H(12, 40), took: 9, woke: "releases",
      reply: "Woke `releases` to cut 2.4.0 from main. It asks you before it publishes anything." },
    // A turn that ran one of a loop's other methods, with the person's input (loop.run).
    { loop: "runx", who: "you", text: "draft one for Priya Shah at Kestrel Freight", at: H(13, 25), took: 14, woke: "outreach", method: "prepare",
      reply: "Started `outreach`'s prepare for Priya Shah at Kestrel Freight. Its draft comes to you before anything is sent." },
    // Said about a loop whose method answers no message: the conversation's run proposes the change (q41).
    { loop: "support", who: "you", text: "refunds over AUD 500 come to me before support drafts anything", at: H(14, 10), took: 26,
      reply: "Refunds already come to you, but `support` drafts them first, as it did Mira Castellanos's. I've proposed one line for its brief so a refund over AUD 500 reaches you before anything is drafted.\n\nNothing changes until you accept it." },
    { loop: "outreach", who: "you", text: "stop opening with our own numbers. the ones I approve open with a fact about them", at: H(16, 31), took: 22,
      reply: "You declined 3 of the 9 drafts you reviewed this week, and all 3 opened with Quaywise's own figures. The 6 you approved opened with a fact about the company.\n\n`reflect` already proposed that line for `outreach`'s brief last night. It waits on you, and nothing changes until you accept it." },
    { loop: "runx", who: "you", text: "what's overdue, and why", at: H(16, 39) }],
  changed: [
    { loop: "outreach", what: "4 messages sent, each read back from gmail", at: H(9, 14) },
    { loop: "issues", what: "pull request **#480** merged by jchen", at: H(10, 48) },
    { loop: "payables", what: "INV-2288 paid, AUD 310.00, read back from link", at: H(8, 45) },
    { loop: "support", what: "31 requests answered, 2 routed to you", at: H(16, 20) },
    { loop: "releases", what: "started by your message", at: H(12, 40) },
    { loop: "reflect", what: "1 observation kept, 2 changes proposed", at: H(3, 35) }],
  overdue: [],
};

const clone = (value) => JSON.parse(JSON.stringify(value));

/* The same loops late in the evening, with everything answered. */
function quiet() {
  const s = clone(base);
  s.now = H(21, 40); s.seen_through = H(17, 5);
  const at = { q1: H(16, 52), q2: H(16, 52), q3: H(16, 52), q4: H(16, 53), q5: H(16, 58), q6: H(17, 1), q7: H(17, 2), q8: H(16, 55), q9: H(17, 4), q10: H(17, 6), q11: H(17, 6), q12: H(16, 50), q41: H(16, 51) };
  for (const request of s.requests) request.decided = { at: at[request.id], label: request.options[0].label };
  s.over[`issues@${H(16, 31)}`] = { secs: 780 };
  s.loops.find((loop) => loop.name === "deps-audit").fails = null;
  s.loops.find((loop) => loop.name === "deps-audit").state = "running";
  Object.assign(s.messages.find((message) => message.text === "what's overdue, and why"), { took: 41,
    reply: "One thing is overdue. `deps-audit` hasn't completed a run since Saturday: its advisory feed, osv, has refused every call since then, so its batch is still waiting.\n\nNothing else is late." });
  // The person had runx retry it once the advisory feed answered again.
  s.messages.push({ loop: "runx", who: "you", text: "osv is back up, try deps-audit again", at: H(17, 30), took: 11, woke: "deps-audit", retried: true,
    reply: "Retried `deps-audit`'s failed batch, and its run has started." });
  // Later, a turn that searched the web: its slot passed Exa over and runx's browser served it.
  s.messages.push({ loop: "runx", who: "you", text: "find the PostgreSQL 18 release notes", at: H(20, 15), took: 19, script: "converse:searched",
    reply: "PostgreSQL 18's release notes are on postgresql.org. The headline changes are an asynchronous I/O subsystem, faster upgrades that keep planner statistics, and virtual generated columns by default. I read them from the page itself: postgresql.org/docs/18/release-18.html." });
  s.changed = [
    { loop: "outreach", what: "4 messages sent, each read back from gmail", at: H(16, 54) },
    { loop: "issues", what: "pull request #482 opened", at: H(16, 59) },
    { loop: "issues", what: "pull request #483 opened", at: H(17, 20) },
    { loop: "releases", what: "2.4.0 published, read back from the registry", at: H(17, 9) },
    { loop: "support", what: "47 requests answered", at: H(21, 31) },
    { loop: "payables", what: "INV-2291 paid, AUD 1,240.00, read back from link", at: H(17, 2) }].filter((entry) => entry.at > s.seen_through);
  return s;
}

/* The model stops answering at 12:48. */
function trouble() {
  const s = clone(base);
  s.now = H(13, 15);
  s.down = { from: H(12, 48), failure: { decided_by: "runx", reason: "the model at 127.0.0.1:8080 refused the connection", next: "when the model answers" } };
  s.settings.model.ready = false; s.settings.model.why = "connection refused since 12:48";
  s.settings.connections.find((c) => c.connector === "gmail").ready = false;
  s.settings.connections.find((c) => c.connector === "gmail").why = "token refused at 12:02; sign in again";
  s.requests = s.requests.filter((request) => ["q6", "q10", "q11"].includes(request.id));
  s.requests.push({ id: "q20", kind: "retry", loop: "releases", run: ["releases", H(12, 40)], since: H(12, 49), digest: "0be4a7f1c93d2586", proof: false,
    what: { type: "retry", target: "model", arg: "round 2 of release#prepare", attempts: 5, failure: { decided_by: "runx", at: H(12, 49), reason: "the model at 127.0.0.1:8080 refused the connection", next: "runx tries again at 13:20" } },
    trail: [{ target: "files#read", arg: "release.yaml", ms: 8, result: "4 steps" }, { target: "model", arg: "round 2", ms: 30000, result: "refused, 5 times", bad: true }],
    options: [{ id: "retry", label: "Retry now", primary: true }, { id: "stop", label: "Stop this run" }] });
  for (const name of ["support", "payables"]) s.loops.find((loop) => loop.name === name).state = "couldnt_run";
  // Its file was deleted outside runx: runx keeps only its record, and the person may remove it.
  Object.assign(s.loops.find((loop) => loop.name === "weekly-digest"), { state: "stopped", unfiled: true });
  // runx paused it after its failures: it waits on the person's Retry or Skip.
  s.loops.find((loop) => loop.name === "deps-audit").state = "paused";
  // An earlier runx started this run of releases, and a host's own run of web-fetch, and this one can't go on with them.
  s.stranded = [
    { loop: "releases", run: "run_release-prepare_01a1f7b2", calls: "release#prepare", since: H(11, 52) },
    { run: "run_web-fetch-fetch_01a1f6c9", calls: "web-fetch#fetch", since: H(9, 40) },
  ];
  // A workspace runx served was moved or removed: runx names it by where it lay.
  s.unread = [{ name: "/Users/alex/work/quaywise-site", why: "/Users/alex/work/quaywise-site is gone, so runx runs nothing there", at: H(12, 40) }];
  s.loops.find((loop) => loop.name === "issues").on[0].today = [H(10, 12), H(13, 5)];
  s.over = { [`inbox-brief@${H(7, 30)}`]: s.over[`inbox-brief@${H(7, 30)}`] };
  s.overdue = [
    { loop: "support", due: H(12, 52), why: "the model can't be reached", queued: 4 },
    { loop: "issues", due: H(13, 5), why: "the model can't be reached", queued: 1 },
    { loop: "payables", due: H(12, 2), why: "gmail isn't ready: token refused at 12:02", queued: 0 }];
  s.changed = s.changed.filter((entry) => entry.at < s.now && entry.loop !== "support");
  s.decisions = s.decisions.slice();
  // One turn was at work when the model went down, and failed with no reply. One told since waits for a run to take it.
  s.messages = [...s.messages, { loop: "runx", who: "you", text: "draft the October summary for the board", at: H(12, 46) },
    { loop: "runx", who: "you", text: "why hasn't support answered anyone since lunch?", at: H(12, 58) }];
  s.overdue.push({ loop: "runx", due: H(12, 58), why: "the model can't be reached", queued: 1 });
  return s;
}

/* runx on its first morning. */
function fresh() {
  const s = clone(base);
  s.now = H(9, 2); s.seen_through = H(9, 0);
  s.loops = []; s.requests = []; s.over = {}; s.decisions = []; s.messages = []; s.changed = [];
  s.memory = { levels: s.memory.levels.slice(0, 1), entries: [], changes: [] };
  s.settings.connections = [];
  s.settings.clients = [s.settings.clients[0]];
  s.settings.runx.since = H(8, 58);
  // A hosted model that charges: what's said to runx is taken at once, unmetered.
  s.settings.model = { provider: "gemini", endpoint: "https://generativelanguage.googleapis.com/v1beta", model: "gemini-3.5-flash-lite", window: 1048576, output_cap: 8192, price_in: 0.3, price_out: 2.5, ready: true, ms: 420 };
  s.skills = s.skills.filter((skill) => skill.tier === "first_party");
  // Three sample skills that ship a loop, so each of the Start sheet's sample cards has one to start.
  s.skills.push(
    { name: "appointments", ref: "runx/appointments", version: "0.1.0", tier: "first_party", template: true,
      says: "Book, move and cancel appointments around a calendar, each confirmed by the person before it's made.",
      methods: [{ name: "keep", purpose: "Work the appointments asked for, and what changed since", inputs: ["calendar"], pauses: true, spends: false, turns: true }] },
    { name: "socials", ref: "runx/socials", version: "0.1.0", tier: "first_party", template: true,
      says: "Read each account's mentions, draft posts and replies in the person's voice, and post what they approve.",
      methods: [{ name: "tend", purpose: "Read what's new and draft what's worth posting", inputs: ["accounts"], pauses: true, spends: false, turns: true }] },
    { name: "web-errands", ref: "runx/web-errands", version: "0.1.0", tier: "first_party", template: true,
      says: "Work a website as a person would for one errand, holding every sign-in, payment and send for the person.",
      methods: [{ name: "run", purpose: "Do the errands listed, one site at a time", inputs: ["errands"], pauses: true, spends: false, turns: true }] },
  );
  return s;
}

/* Twenty-four loops and a long queue. */
function heavy() {
  const s = clone(base);
  // Said while the turn before it is still at work, it waits for the next run.
  // The turn at work is on a call of a run it started, and what's said next waits behind it.
  s.messages.find((message) => message.text === "what's overdue, and why").script = "converse:overdue";
  s.messages = [...s.messages, { loop: "runx", who: "you", text: "and which of them can wait until tomorrow?", at: H(16, 40), queued: true }];
  const more = [
    ["outreach-us", "cold-outreach#batch", [{ trigger: "time", days: [1, 2, 3, 4, 5], at: [H(1), H(6)] }]],
    ["issues-web", "github-issue-to-pr#implement", [{ trigger: "webhook", source: "github: issue labelled runx", rate: 0.3, hours: [8, 20] }]],
    ["issues-mobile", "github-issue-to-pr#implement", [{ trigger: "webhook", source: "github: issue labelled runx", rate: 0.15, hours: [9, 18] }]],
    ["receivables", "invoice-pay#pay", [{ trigger: "time", at: [H(10)] }]],
    ["support-chat", "support-triage#triage", [{ trigger: "feed", source: "intercom: quaywise", rate: 4, hours: [0, 24], days: [0, 1, 2, 3, 4, 5, 6] }]],
    ["releases-web", "release#prepare", [{ trigger: "message", source: "your message", today: [H(15, 10)] }]],
    ["deps-audit-web", "cve-audit#audit", [{ trigger: "time", at: [H(2, 20)] }]],
    ["changelog", "content-package#draft", [{ trigger: "webhook", source: "github: pull request merged", rate: 0.5, hours: [9, 19] }]],
    ["seo-watch", "attention-review#review", [{ trigger: "time", at: [H(6)] }]],
    ["analytics-brief", "attention-review#review", [{ trigger: "time", days: [1], at: [H(8)] }]],
    ["crm-sync", "lead-enrichment#enrich", [{ trigger: "time", at: [H(0, 30), H(6, 30), H(12, 30), H(18, 30)] }]],
    ["reconcile", "stripe-reconcile#reconcile", [{ trigger: "time", at: [H(5)] }]],
    ["contracts", "content-package#draft", [{ trigger: "message", source: "your message" }]],
    ["uptime", "web-fetch#fetch", [{ trigger: "time", at: Array.from({ length: 48 }, (_, i) => i * 30 + 7) }]],
    ["partner-digest", "content-package#draft", [{ trigger: "time", days: [3], at: [H(11)] }]],
  ];
  const briefs = { "outreach-us": "The same offer to forwarders on the US west coast, in their morning.", uptime: "Fetch the status page every half hour. Tell me when it changes." };
  for (const [name, calls, on] of more) {
    const like = s.loops.find((loop) => loop.calls === calls) ?? s.loops[5];
    s.loops.push({ ...clone(like), workspace: "ws_19e4b27c05d8a3f61e9c4a0d7b2e8f53", name, calls, on, brief: briefs[name] ?? like.brief, fails: null, state: name === "contracts" ? "stopped" : name === "receivables" ? "paused" : "running", records: like.records, typical: calls.startsWith("web-fetch") ? { secs: [3, 8], inp: [0, 0], out: [0, 0] } : like.typical });
  }
  const spread = [["q1", "outreach-us", H(6, 2)], ["q2", "outreach-us", H(6, 2)], ["q3", "outreach-us", H(6, 3)], ["q5", "issues-web", H(11, 40)], ["q5", "issues-mobile", H(14, 22)], ["q7", "support-chat", H(9, 15)], ["q7", "support-chat", H(13, 48)], ["q8", "support-chat", H(16, 12)], ["q9", "releases-web", H(15, 14)], ["q6", "receivables", H(10, 2)]];
  spread.forEach(([from, loop, since], index) => {
    const request = clone(s.requests.find((r) => r.id === from));
    s.requests.push({ ...request, id: `h${index}`, loop, run: null, since, together: request.together ? `${loop} 06:00` : undefined, digest: request.digest.split("").reverse().join("") });
  });
  // The person asked runx to pay an invoice: its turn asks for the approval, in the thread and in what waits.
  s.messages.push({ loop: "runx", who: "you", text: "pay Harbor the October haulage invoice", at: H(15, 50) });
  s.requests.push({ ...clone(s.requests.find((q) => q.id === "q6")), id: "q40", loop: "runx", run: ["runx", H(15, 50)], since: H(15, 51), digest: "5c1e77a09d3b42f8",
    said: "You asked me to pay it. It matches purchase order PO-0931, and the payee's details are the ones on the last three invoices paid." });
  // The person asked runx for a skill: skill-lab designs, builds and tests it, and saving it waits on their approval.
  s.messages.push({ loop: "runx", who: "you", text: "make a skill that checks each carrier's invoice against its rate card before payables pays it", at: H(14, 30) });
  const lines = (...text) => text.map((line) => ["+", line]);
  const file = (path, ...text) => ({ path, add: text.length, del: 0, hunks: [{ at: `@@ -0,0 +1,${text.length} @@`, lines: lines(...text) }] });
  s.requests.push({ id: "q42", kind: "approval", loop: "runx", run: ["runx", H(14, 30)], since: H(14, 32), digest: "e2b9047c13d65fa8", proof: false,
    what: { type: "skill", files: [
      file("skills/rate-check/SKILL.md", "---", "name: rate-check", "description: Check one carrier's invoice against its rate card before it's paid, and name each line that doesn't match.", "---", "", "# rate-check", "",
        "Reads the invoice and the carrier's rate card and compares each line's rate for its lane and unit. A line that doesn't match is named with what the card says. Nothing is paid or changed."),
      file("skills/rate-check/run.yaml", "version: \"0.1.0\"", "minimum_runx: 0.12.0", "default_method: check", "", "methods:", "  check:", "    description: Compare one invoice's lines with its carrier's rate card.", "    effects: none",
        "    result_from: [compare]", "    steps:", "      - id: compare", "        tool: {module: check.mjs, export: compare}", "        inputs:", "          invoice: $input.invoice", "          rate_card: $input.rate_card", "        outputs:", "          mismatches: {type: array}"),
      file("skills/rate-check/check.mjs", "// Each invoice line against the card's rate for its lane and unit.", "export function compare({ invoice, rate_card }) {",
        "  const rates = new Map(rate_card.lanes.map((lane) => [`${lane.from}>${lane.to}:${lane.unit}`, lane.rate]));", "  const mismatches = invoice.lines.flatMap((line) => {",
        "    const rate = rates.get(`${line.from}>${line.to}:${line.unit}`);", "    return rate === line.rate ? [] : [{ line: line.ref, charged: line.rate, card: rate ?? null }];", "  });", "  return { mismatches };", "}")] },
    said: "rate-check passes 4 of 4 cases I made from October's Harbor and Bluewater invoices. Saving it writes these three files under skills/. Nothing calls it until you add it to payables.",
    trail: [
      { target: "runx/skill-lab#design", arg: "rate-check", ms: 21000, result: "1 method, 2 inputs" },
      { target: "runx/skill-lab#build", arg: "rate-check", ms: 48000, result: "3 files" },
      { target: "runx/skill-lab#test", arg: "rate-check", ms: 9400, result: "4 of 4 cases pass" }],
    options: [{ id: "approve", label: "Save the skill", primary: true }, { id: "decline", label: "Decline" }] });
  // Asked something only the web knows, the conversation's run searches it, and nothing in web-search's search slot can
  // serve yet: the call waits on the person connecting any one, runx's browser first, as it needs no key or money.
  s.messages.push({ loop: "runx", who: "you", text: "what changed in the Rust 2024 edition?", at: H(13, 30) });
  s.requests.push({ id: "q46", kind: "setup", loop: "runx", run: ["runx", H(13, 30)], since: H(13, 31), digest: "9c4f1e07a3b2d856", proof: false,
    what: { type: "slot", slot: "search", operation: "search.query", choices: ["exa", "browser"] },
    trail: [{ target: "runx/web-search#search", arg: "Rust 2024 edition changes", result: "needs a connection", waiting: true }],
    options: [],
    then: { script: "converse:searched-rust", reply: "The Rust 2024 edition shipped with Rust 1.85 in February 2025. Its headline changes: `impl Trait` in return position now captures every lifetime in scope, `extern` blocks must be marked `unsafe`, `gen` is reserved as a keyword, and temporaries in `if let` and tail expressions are dropped sooner. I read them from the edition guide: doc.rust-lang.org/edition-guide/rust-2024." } });
  // Asked to use Exa for searches, the conversation's run connects it: runx/connector.connect waits on the person
  // connecting Exa in runx's own form, its key never reaching the chat, with what the conversation may spend a day.
  s.messages.push({ loop: "runx", who: "you", text: "use Exa for my web searches from now on", at: H(13, 40) });
  s.requests.push({ id: "q47", kind: "setup", loop: "runx", run: ["runx", H(13, 40)], since: H(13, 40.2), digest: "e2a7c90d41b65f38", proof: false,
    what: { type: "setup", connector: "exa", operation: "search.query", scope: "search.read" },
    trail: [{ target: "connector.connect", arg: "exa", result: "needs a connection", waiting: true }],
    options: [] });
  // A loop's search with more ways to serve it than one card shows at once: the free one, then each keyed one.
  s.requests.push({ id: "q48", kind: "setup", loop: "seo-watch", run: ["seo-watch", H(6)], since: H(6, 1), digest: "5b19e3a07c2d84f6", proof: false,
    what: { type: "slot", slot: "search", operation: "search.query", choices: ["exa", "tavily", "brave-search", "firecrawl", "browser"] },
    trail: [{ target: "runx/web-search#search", arg: "quaywise freight software", result: "needs a connection", waiting: true }],
    options: [] });
  // Asked to install a skill, the conversation's run gives runx/skill.install, which waits on the person's approval.
  s.messages.push({ loop: "runx", who: "you", text: "install the redact-pii skill", at: H(13, 5) });
  s.requests.push({ id: "q43", kind: "approval", loop: "runx", run: ["runx", H(13, 5)], since: H(13, 6), digest: "7d02c9e1b84a5f36", proof: false,
    what: { type: "operation", reason: "Install a registry skill in a workspace to keep it there, verified as it's written. Running one needs no install.", payload: { skill: "proof/redact-pii" } },
    trail: [{ target: "skill.install", arg: "proof/redact-pii", result: "waiting on you", waiting: true }],
    options: [{ id: "approve", label: "Approve", primary: true }, { id: "decline", label: "Decline" }] });
  // Asked to start a loop they stopped, and to remove one, the conversation's run proposes each: only the person starts
  // or removes a loop, so each waits on their accept.
  s.loops.find((loop) => loop.name === "weekly-digest").state = "stopped";
  s.messages.push({ loop: "runx", who: "you", text: "start weekly-digest again", at: H(15, 20), took: 12,
    reply: "I've proposed starting `weekly-digest` again. It stays stopped until you accept it." });
  s.requests.push({ id: "q44", kind: "proposal", loop: "weekly-digest", run: ["runx", H(15, 20)], since: H(15, 20.2), digest: "3b8e05f2d9a1c764", proof: false,
    what: { type: "start", target: "weekly-digest" }, said: "You asked to start weekly-digest again.",
    trail: [{ target: "loop_start", arg: "weekly-digest", ms: 120, result: "proposed: it waits on you" }],
    options: [{ id: "accept", label: "Start it", primary: true }, { id: "decline", label: "Decline" }] });
  s.messages.push({ loop: "runx", who: "you", text: "remove inbox-brief, I read the inbox myself now", at: H(15, 30), took: 11,
    reply: "I've proposed removing `inbox-brief`. Its record stays, and nothing is removed until you accept it." });
  s.requests.push({ id: "q45", kind: "proposal", loop: "inbox-brief", run: ["runx", H(15, 30)], since: H(15, 30.2), digest: "c61f4a07e2b93d58", proof: false,
    what: { type: "remove", target: "inbox-brief" }, said: "You read the inbox yourself now.",
    trail: [{ target: "loop_remove", arg: "inbox-brief", ms: 110, result: "proposed: it waits on you" }],
    options: [{ id: "accept", label: "Remove it", primary: true }, { id: "decline", label: "Decline" }] });
  return s;
}

export const SITUATIONS = {
  order: ["mixed", "quiet", "trouble", "heavy", "fresh"],
  labels: { mixed: "A mixed afternoon", quiet: "A quiet evening", trouble: "The model is down", heavy: "24 loops", fresh: "First morning" },
  make: { mixed: () => clone(base), quiet, trouble, heavy, fresh },
};
