import { DESK } from "./view.js";
import type { SetupRequirementContract } from "@runxhq/contracts";
/* A runx made of fixtures: round 9's situations, folded into the views runx
   serves and answering the commands it takes. It is the only place the app's
   data is made up; everything it returns is typed as runx's own views, so the
   screens draw a fixture exactly as they draw a person's runx. Its clock
   stands still at the situation's time, today, in the person's zone. */
import type { JsonObject, JsonValue, ReadinessContract } from "@runxhq/contracts";
import type { Args, Executed, FileTrigger, Source, Tool } from "../runx/source.js";
import { Refused } from "../runx/source.js";
import type {
  RegistrySkill, RegistryView,
  Actor, ActsOn, LoopMessage, LoopProposal, MessageAnswer, Call, Ending, FailingLoop, Finding, Limit, LoopState, LoopSummary, LoopView, LoopsView, MemoryEntry, MemoryView, NextWake, Overdue, Request,
  RunView, ScheduleLane, ScheduleView, SettingsView, SkillsView, Step, TodayView, Trigger, Unready, Wake, WaitingProposal, WaitingRequest, WaitingRun, WokenBy,
  Connector, ConnectorsView,
} from "../runx/views.js";
import { stepCalls } from "../ui/runs.js";
import { TOOLS } from "./tools.js";
import { SITUATIONS, type ChangedFile, type On, type Raw, type RawLoop, type RawMemoryEntry, type RawRequest, type Round, type Script, type TrailCall, type What } from "./situations.js";
import coldOutreach from "./marks/skill-cold-outreach.svg?raw";
import leadEnrichment from "./marks/skill-lead-enrichment.svg?raw";
import leadQualify from "./marks/skill-lead-qualify.svg?raw";
import browserMark from "./marks/connector-browser.svg?raw";
import exaMark from "./marks/connector-exa.svg?raw";
import githubMark from "./marks/connector-github.svg?raw";
import linearMark from "./marks/connector-linear.svg?raw";
import linkMark from "./marks/connector-link.svg?raw";
import notionMark from "./marks/connector-notion.svg?raw";
import osvMark from "./marks/connector-osv.svg?raw";
import paypalMark from "./marks/connector-paypal.svg?raw";
import slackMark from "./marks/connector-slack.svg?raw";
import stripeMark from "./marks/connector-stripe.svg?raw";

/** The marks round 9 drew, as their packages carry them. */
const MARKS: Record<string, string> = { "cold-outreach": coldOutreach, "lead-enrichment": leadEnrichment, "lead-qualify": leadQualify };

/** The connectors a person can connect, as runx reads them from their manifests: the marks are each connector's own
    mark.svg (runx's browser's is drawn for it), and a connector that ships none has its initials. Tavily, Brave Search
    and Firecrawl stand for connectors §7.4 adds to the search slot, with no price stated until they declare one. */
const CONNECTORS: Connector[] = [
  { name: "browser", title: "runx's browser", description: "Reads the web as a person does, in a browser runx runs on this machine.", mark: browserMark, connects: ["session"], reaches: ["duckduckgo.com", "bing.com", "mojeek.com"], costs: { "search.query": 0, "page.open": 0 } },
  { name: "exa", title: "Exa", description: "A search engine built for agents, on your Exa account.", mark: exaMark, connects: ["key"], reaches: ["api.exa.ai"], costs: { "search.query": 14000 } },
  { name: "tavily", title: "Tavily", description: "A search API for agents.", connects: ["key"], reaches: ["api.tavily.com"] },
  { name: "brave-search", title: "Brave Search", description: "Brave's own index, through its search API.", connects: ["key"], reaches: ["api.search.brave.com"] },
  { name: "firecrawl", title: "Firecrawl", description: "Search and read pages through Firecrawl.", connects: ["key"], reaches: ["api.firecrawl.dev"] },
  { name: "github", title: "GitHub", description: "Issues, pull requests and repositories.", mark: githubMark, connects: ["account"], reaches: ["api.github.com"] },
  { name: "linear", title: "Linear", description: "Issues and projects.", mark: linearMark, connects: ["account"], reaches: ["api.linear.app"] },
  { name: "link", title: "Link", description: "Pay with a saved card through Link.", mark: linkMark, connects: ["account"], reaches: ["api.link.com"] },
  { name: "notion", title: "Notion", description: "Pages and databases.", mark: notionMark, connects: ["account"], reaches: ["api.notion.com"] },
  { name: "osv", title: "OSV", description: "Open source vulnerabilities.", mark: osvMark, connects: ["nothing"], reaches: ["api.osv.dev"], costs: { "query.batch": 0 } },
  { name: "paypal", title: "PayPal", description: "Payments and refunds.", mark: paypalMark, connects: ["account"], reaches: ["api-m.paypal.com"] },
  { name: "slack", title: "Slack", description: "Channels, threads and messages.", mark: slackMark, connects: ["account"], reaches: ["slack.com"] },
  { name: "stripe", title: "Stripe", description: "Charges, refunds and disputes.", mark: stripeMark, connects: ["key"], reaches: ["api.stripe.com"] },
  { name: "gmail", title: "Gmail", description: "Your mail, through Google.", connects: ["account"], reaches: ["gmail.googleapis.com"] },
  { name: "google-calendar", title: "Google Calendar", description: "Your calendars, through Google.", connects: ["account"], reaches: ["www.googleapis.com"] },
  { name: "nitrosend", title: "Nitrosend", description: "Send mail from your own domain.", connects: ["account"], reaches: ["api.nitrosend.com"] },
];

/** How a slot's connector is connected: runx's browser at a press, a keyed one by its key. */
const slotSetup = (connector: string): NonNullable<ReadinessContract["setup"]> => ({
  binding: { connector, connector_digest: setupRevision, manifest_digest: setupRevision },
  reason: "missing_instance",
  scopes: [connector === "browser" ? "browser.search" : "search.read"],
  uses: [`search=${connector}`],
  ...(connector === "browser" ? { parameters: { type: "object", required: ["profile"], properties: { profile: { type: "string", default: "default" } } } } : {}),
  choices: CONNECTORS.find((c) => c.name === connector)?.connects.includes("session") ? [{ kind: "confirm_local_session" }] : [{ kind: "bind_credential", credential: "api_key" }],
});
/** Why a slot's connector can't serve a search now, as runx projects it: not connected, its quote, how to connect it. */
const slotChoice = (slot: string, operation: string, connector: string): ReadinessContract => {
  const quote = CONNECTORS.find((c) => c.name === connector)?.costs?.[operation];
  return {
    requirement: slot, connector, operation, ready: false,
    reasons: [{ check: "instance", outcome: "fail", detail: `no instance is selected for connector ${connector}` }],
    setup: slotSetup(connector),
    ...(quote != null ? { cost: { usd_micro: quote, per: "request", source: quote ? "docs" : "observed" } } : {}),
  };
};

export const WORKSPACE = "ws_7c21e0a94f3b8d6c1e5a2f907b4d3c18";
/** The workspaces runx serves, by id, as the person named them: the 24-loop situation serves a second. */
const NAMES: Record<string, string> = { [WORKSPACE]: "quaywise", ws_19e4b27c05d8a3f61e9c4a0d7b2e8f53: "harbor-ops" };
const PERSON: Actor = { kind: "person", id: "p_alex", client: "this browser", proof: "local_user" };
/** The client the fixtures' app is: the first linked one, this browser. */
export const HERE = "c_1";
/** The fixture runx's VAPID public key, a real P-256 point, so a browser can subscribe with it. */
/** The connectors here that send mail, as runx would read them from their manifests. */

type RawSkill = Raw["skills"][number];
/** The registry the fixture runx installs from: round 9's skills, as runx publishes them, and a few it doesn't hold. */
const REGISTRY: (RawSkill & { title: string; publisher: { slug: string; name: string; verified: boolean }; maturity: string })[] = [
  { name: "outreach", ref: "fieldwork/outreach", version: "0.1.0", tier: "verified", title: "Outreach", publisher: { slug: "fieldwork", name: "Fieldwork", verified: true }, maturity: "beta",
    says: "Prepare first contacts, follow up on replies and review every message before it goes out.",
    methods: [{ name: "setup", purpose: "Propose an outreach loop for the operator to review and start", inputs: ["loop", "brief", "why", "details", "on"], pauses: true, spends: false, turns: true }] },
  { name: "agent-inbox", ref: "ausca/agent-inbox", version: "0.4.2", tier: "verified", title: "Agent Inbox", publisher: { slug: "ausca", name: "Ausca", verified: true }, maturity: "stable",
    says: "Read an inbox the way a person does, sort what needs an answer, and draft each reply for your approval.",
    methods: [{ name: "triage", purpose: "Sort new mail and draft the replies it needs", inputs: ["mailbox"], pauses: true, spends: false, turns: true }] },
  { name: "nitrosend", ref: "nitrosend/nitrosend", version: "1.2.0", tier: "verified", title: "Nitrosend", publisher: { slug: "nitrosend", name: "Nitrosend", verified: true }, maturity: "beta",
    says: "Send and track email and campaigns through Nitrosend, each send approved and read back.",
    methods: [{ name: "send", purpose: "Send one message, approved", inputs: ["message"], pauses: true, spends: true, turns: false }] },
  { name: "dock-schedule", ref: "openfreight/dock-schedule", version: "0.1.3", tier: "community", title: "Dock schedule", publisher: { slug: "openfreight", name: "OpenFreight", verified: false }, maturity: "alpha",
    says: "Read a depot's booking page and say which dock windows are open this week.",
    methods: [{ name: "read", purpose: "Read one depot's open windows", inputs: ["depot"], pauses: false, spends: false, turns: false }] },
];
const MODEL = "qwen3-32b-q5";

/** How a run stands. `couldnt_run` never began; `unavailable` began, and its model stopped answering before it ended. */
type Outcome = "done" | "failed" | "couldnt_run" | "unavailable" | "closed" | "running" | "waiting";
type Run = {
  id: string; loop: string; calls: string; wake: number; due: number | null; at: number; end: number | null; secs: number; on: On;
  outcome: Outcome; failure?: { decided_by: string; reason: string; next: string }; requests: RawRequest[]; rounds: number;
  usage: { inp: number; out: number; cached: number }; waitFrom?: number; waited?: [number, number]; by?: "person";
  /** What a person's own run of a skill was given. */
  inputs?: Readonly<Record<string, unknown>>;
  /** The run that woke it, when a turn of the conversation did. */
  asked?: string;
  /** The script its calls follow, where it isn't its skill's own. */
  script?: string;
  /** Who retried the failed batch it runs again, when a retry started it. */
  retried?: Actor;
  /** The loop's method it ran, when that turn ran one of them rather than waking the loop (loop.run). */
  method?: string;
};

/** The workspace's conversation: the loop Talk to runx messages, which runx makes the first time anything is said to it
    and which answers what's said about a loop whose own method answers no message (control §10). */
const CONVERSATION = "runx";
const conversation = (): RawLoop => ({ name: CONVERSATION, calls: "agent#converse", state: "running", on: [{ trigger: "message", source: "your message" }],
  brief: "Answer what the person tells runx about this workspace, from the record of its runs and loops, its files and their memory, and do what they ask as far as they allow.",
  typical: { secs: [9, 80], inp: [6e3, 32e3], out: [300, 1200] }, inputs: {}, limits: [], watches: [], records: [],
  authority: ["read this workspace's runs, loops, files and memory", "wake a loop, as you would", "changes to loops and skills, each on your approval"] });

function prng(text: string) {
  let a = 2166136261;
  for (const c of text) a = Math.imul(a ^ c.charCodeAt(0), 16777619);
  return () => { a = (a + 0x6d2b79f5) | 0; let t = Math.imul(a ^ (a >>> 15), 1 | a); t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t; return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
}
const hex = (r: () => number, n = 6) => Array.from({ length: n }, () => Math.floor(r() * 16).toString(16)).join("");
/** An item's notice, as runx makes it: a digest of its kind and what it is, the same on every read while it stands. */
const noticeOf = (...identity: readonly unknown[]) => `sha256:${hex(prng(JSON.stringify(identity)), 64)}`;
/** A fixture skill and all runs of its methods share one package digest. */
const packageDigest = (skill: string) => `sha256:${hex(prng(`${skill}#package`), 64)}`;
/** The view's page digest, as the skills view gives it. */
const pageDigest = `sha256:${hex(prng(`${DESK.name}#page`), 64)}`;
type Input = { readonly name: string; readonly required: boolean; readonly type: string; readonly description?: string };
/** The method's properties and required fields, as the native view declares them. */
const inputSchema = (inputs: readonly Input[]) => ({
  type: "object",
  properties: Object.fromEntries(inputs.map((input) => [input.name, { ...(input.type === "json" ? {} : { type: input.type }), ...(input.description ? { description: input.description } : {}) }])),
  required: inputs.filter((input) => input.required).map((input) => input.name),
  additionalProperties: false,
});
const lerp = ([a, b]: [number, number], t: number) => a + (b - a) * t;
const pad = (n: number) => String(n).padStart(2, "0");
const clockOf = (m: number) => { const x = ((Math.round(m) % 1440) + 1440) % 1440; return `${pad(Math.floor(x / 60))}:${pad(x % 60)}`; };
const DAYS = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
/** Each fixture input's JSON type, where it isn't text; the ones a method can go without; and what some are for. */
const TYPES: Record<string, string> = { max_per_wake: "integer", publish: "boolean", hosts: "array", sources: "array", criteria: "object" };
const OPTIONAL = new Set(["max_per_wake", "publish", "hosts"]);
const ABOUT: Record<string, string> = {
  audience: "Who it writes to: a segment, or a list's name", offer: "What it offers, in a sentence", sender: "The address it sends from",
  max_per_wake: "The most it sends in one wake", url: "The page to fetch", hosts: "Hosts it may fetch from besides the page's own",
  publish: "Whether it opens the pull request, or leaves a branch", since: "How far back it reads, such as 1d", lockfile: "The lockfile it audits, from the workspace",
};

/** The days a loop file writes, Monday first. */
const WEEK = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"] as const;
const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const holds = (q: RawRequest) => q.kind !== "proposal" && q.kind !== "pairing";
/** runx's why for a run an earlier runx started. */
const STRANDED = "a run with an act in flight resumes only under the implementation that started it. The previous runtime stopped while an act of its was under way. Check the outcome before closing this run.";

/** Why an answer to questions is refused, as runx's check_answer says it: `{<id>: {option?, text?}}`, each an option
    of its question or, where it takes them, words of the person's own, and every required one answered. */
/** What an answer said, in runx's word for it (`Said::label`): a decision approved or declined, a retry sent again or
    not, anything else answered. */
function saidOf(asked: Request, entry: { readonly approved?: boolean; readonly changes?: string; readonly value?: unknown }): string {
  if (entry.approved === true) return "approved";
  if (entry.approved === false) return entry.changes ? "changes asked" : "declined";
  const retry = (entry.value as { retry?: unknown } | undefined)?.retry;
  if (asked.kind === "retry" || typeof retry === "boolean") return retry === false ? "not sent again" : "sent again";
  return "answered";
}

function checkAnswer(questions: Extract<Request, { kind: "input" }>["questions"], answer: unknown): string | null {
  if (!answer || typeof answer !== "object" || Array.isArray(answer)) return "an answer to questions is an object by question id";
  const given = answer as Record<string, unknown>;
  for (const [id, entry] of Object.entries(given)) {
    const question = questions.find((q) => q.id === id);
    if (!question) return `${id} is not one of the questions`;
    if (!entry || typeof entry !== "object" || Array.isArray(entry)) return `the answer to ${id} is {option?, text?}`;
    const { option, text, ...rest } = entry as Record<string, unknown>;
    const other = Object.keys(rest)[0];
    if (other) return `the answer to ${id} takes option and text, not ${other}`;
    if (option === undefined && text === undefined) return `the answer to ${id} names an option or text`;
    if (option !== undefined && !question.options?.some((o) => o.label === option)) return `${String(option)} is not an option of ${id}`;
    if (text !== undefined && !question.free_text) return `${id} takes one of its options, not text`;
  }
  const missing = questions.find((q) => q.required && !(q.id in given));
  return missing ? `${missing.id} is required` : null;
}
/** A list runx leaves out when it's empty, as its schemas take it. */
/** Tokens as runx counts them: cached input only when there was some. */
const tokens = (input: number, output: number, cached: number) => ({ input_tokens: input, output_tokens: output, ...(cached ? { cached_input_tokens: cached } : {}) });
const some = <K extends string, V>(key: K, list: V[]) => (list.length ? ({ [key]: list } as { [P in K]: V[] }) : {});

/** A loop as its file writes it, in a loop summary's words. */
const actsOn = (loop: { readonly calls: string; readonly brief: string; readonly on: readonly On[] }): ActsOn =>
  ({ calls: loop.calls, ...(loop.brief ? { brief: loop.brief.split("\n")[0] } : {}), wakes_on: loop.on.map(triggerWords) });

/** A trigger as its loop file writes it. */
function triggerWords(on: On): string {
  if (on.trigger === "time") {
    const days = !on.days || on.days.length === 7 ? "daily" : on.days.join() === "1,2,3,4,5" ? "weekdays" : on.days.map((d) => DAYS[d]).join(", ");
    return `${days} ${on.at!.length > 4 ? `every ${Math.round(1440 / on.at!.length)} minutes` : on.at!.map(clockOf).join(", ")}`;
  }
  return on.source ?? on.trigger;
}

const setupLoop = "team-calendar";
const setupRevision = `sha256:${"a".repeat(64)}`;
const needsSetup = (connector: string, operation: string, scope: string): SetupRequirementContract => ({
  kind: "connector",
  readiness: {
    connector, requirement: connector, operation, ready: false, reasons: [],
    ...(CONNECTORS.find((c) => c.name === connector)?.costs?.[operation] ? { cost: { usd_micro: CONNECTORS.find((c) => c.name === connector)!.costs![operation], per: "request", source: "docs" } } : {}),
    setup: {
      binding: { connector, connector_digest: setupRevision, manifest_digest: setupRevision },
      reason: "missing_instance",
      scopes: [scope],
      uses: connector === "calendar" ? ["calendar=calendar", "feed#calendar=calendar"] : [`${connector}=${connector}`],
      choices: connector === "calendar" ? [{ kind: "begin_connect" }] : [{ kind: "bind_credential", credential: connector === "mail" ? "token" : "api_key" }],
    },
  },
});
const setupConnections = [needsSetup("calendar", "events.list", "events.read"), needsSetup("calendar", "feeds.poll", "events.read"), needsSetup("mail", "inbox.read", "mail.read")];

/** What wakes a fixture skill's own loop. */
const TEMPLATE_ON = [{ at: "09:00", days: ["mon", "tue", "wed", "thu", "fri"], tz: "Australia/Hobart" }] as const;

export class World {
  readonly raw: Raw;
  readonly key: string;
  private readonly base: number;
  private runs: Run[] = [];
  private sched: { loop: string; at: number; on: On }[] = [];
  private controls = new Map<string, { authority?: string; per_day_usd?: number }>();
  private pendingControls = new Map<string, { authority?: string; per_day_usd?: number }>();
  /** Each removed loop's file as its record keeps it, which a start or a removal of it is drawn as. */
  private kept = new Map<string, ActsOn>();
  private seq = 1;
  private connected = new Set<string>();
  private checkedAuthorization = false;

  constructor(key: string, today: Date = new Date()) {
    this.key = SITUATIONS.make[key] ? key : "mixed";
    this.raw = SITUATIONS.make[this.key]();
    // A workspace that holds skills of its own holds a view too: one that ships a page.
    if (this.raw.skills.some((s) => !s.ref.startsWith("runx/"))) this.raw.skills.push({ name: DESK.name, ref: DESK.ref, version: "0.1.0", tier: "", says: DESK.says, methods: [DESK.method] });
    const midnight = new Date(today);
    midnight.setHours(0, 0, 0, 0);
    this.base = midnight.getTime();
    this.load();
  }

  /** An instant, from minutes after midnight today. */
  iso(m: number): string { return new Date(this.base + m * 60000).toISOString(); }
  private minutes(at: string): number { return (Date.parse(at) - this.base) / 60000; }
  private get now() { return this.raw.now; }
  private loopNamed(name: string) { return this.raw.loops.find((loop) => loop.name === name); }
  /** The workspace a loop is in. */
  private wsOf(name: string) { return this.loopNamed(name)?.workspace ?? WORKSPACE; }
  private workspaces() { return [...new Set([WORKSPACE, ...this.raw.loops.map((loop) => loop.workspace ?? WORKSPACE)])]; }
  private live(loop: RawLoop | undefined) { return !!loop && loop.state !== "stopped" && loop.state !== "paused" && loop.state !== "new"; }

  /* round 9's load and settle: the runs a situation's loops made. */
  private load() {
    const S = this.raw;
    for (const loop of S.loops) {
      const r = prng(loop.name);
      for (let d = -28; d <= 7; d++) {
        const weekday = (((new Date(this.base + d * 86400000).getDay()) % 7) + 7) % 7;
        for (const on of loop.on) {
          let times: number[] = [];
          if (on.trigger === "time") { if (!on.days || on.days.includes(weekday)) times = on.at!.slice(); }
          else {
            if (d === 0 && on.today) times = on.today.slice();
            else if (on.rate && (on.days ? on.days.includes(weekday) : weekday >= 1 && weekday <= 5)) {
              const [from, to] = on.hours ?? [8, 19];
              for (let m = from * 60; m < to * 60; m += 5) if (r() < (on.rate * 5) / 60) times.push(m + Math.floor(r() * 5));
            }
            if (d === 0 && on.pins) times.push(...on.pins);
          }
          for (const at of times.sort((a, b) => a - b)) {
            const wake = d * 1440 + at;
            if (wake > S.now) { if (on.trigger === "time") this.sched.push({ loop: loop.name, at: wake, on }); continue; }
            const over = (d === 0 && S.over[`${loop.name}@${at}`]) || {};
            const secs = over.secs ?? Math.round(lerp(loop.typical.secs, r()));
            const start = wake + (over.late ?? 0);
            const run: Run = { id: "r" + hex(r), loop: loop.name, calls: loop.calls, wake, due: over.late ? wake : null, at: start, end: start + secs / 60, secs, on,
              outcome: (over.outcome as Outcome) ?? "done", requests: [], rounds: 2 + Math.floor(r() * 3),
              usage: { inp: Math.round(lerp(loop.typical.inp, r())), out: Math.round(lerp(loop.typical.out, r())), cached: 0 } };
            run.usage.cached = Math.round(run.usage.inp * (0.3 + r() * 0.4));
            const none = { usage: { inp: 0, out: 0, cached: 0 }, rounds: 0 };
            if (loop.fails && wake >= loop.fails.from) Object.assign(run, none, { outcome: "failed", failure: loop.fails.failure });
            if (S.down && wake >= S.down.from) Object.assign(run, none, { outcome: "couldnt_run", failure: S.down.failure, end: start });
            if (run.outcome === "running") run.end = null;
            this.runs.push(run);
          }
        }
      }
    }
    // Each message woke the conversation, whose run answered it; a run it asked for is the woken loop's own.
    for (const m of S.messages) if (m.at <= S.now) this.take(m);
    for (const q of S.requests) {
      if (q.kind === "pairing") continue;
      const home = q.run?.[0] ?? q.loop;
      let run = q.run ? this.runs.find((x) => x.loop === q.run![0] && x.wake === q.run![1]) : this.runs.filter((x) => x.loop === q.loop && x.at <= q.since).at(-1);
      if (run && !q.run && q.since - run.at > 20) run = undefined;
      if (!run && home && this.loopNamed(home)) {
        const loop = this.loopNamed(home)!;
        run = { id: "r" + hex(prng(q.id)), loop: home, calls: loop.calls, wake: q.since - 2, due: null, at: q.since - 2, end: null, secs: 100, on: loop.on[0], outcome: "done", requests: [], rounds: 3, usage: { inp: 24000, out: 1400, cached: 9000 } };
        this.runs.push(run!);
      }
      if (!run) continue;
      (q as RawRequest & { runId?: string }).runId = run.id;
      if (holds(q)) run.requests.push(q);
    }
    this.runs.sort((a, b) => a.at - b.at);
    this.settle();
  }
  private settle() {
    for (const run of this.runs) {
      if (!run.requests.length) { if (run.outcome === "done" && run.end! > this.now) Object.assign(run, { outcome: "running", end: null }); continue; }
      const open = run.requests.filter((q) => !q.decided);
      if (open.length) Object.assign(run, { outcome: "waiting", waitFrom: Math.min(...open.map((q) => q.since)), end: null, waited: undefined });
      else { const last = Math.max(...run.requests.map((q) => q.decided!.at)); Object.assign(run, { outcome: "done", waited: [Math.min(...run.requests.map((q) => q.since)), last], end: last + 0.4 }); }
    }
  }
  /** A request made again in `run` after the person asked `q` for changes: what it asks, as the model says it made it
      again, waiting on them from now. */
  private again(run: (typeof this.runs)[number], q: RawRequest, said: string) {
    const again = { ...q, id: `${q.id}.again`, digest: hex(prng(q.digest + said), 16), since: this.now, said, decided: undefined } as RawRequest & { runId?: string };
    again.runId = run.id;
    run.requests.push(again);
    this.raw.requests.push(again);
    this.settle();
  }
  /** Where a run's request sits, as runx addresses it: the step that asked, and its place among the run's requests. */
  private addressOf(q: RawRequest): string {
    const run = this.runOf(q)!, script = this.raw.scripts[run.calls];
    const step = script?.rounds.find((round) => round.wait)?.step ?? run.calls.split("#")[1];
    return `${step}/${run.requests.indexOf(q)}`;
  }
  private runOf(q: RawRequest) { return this.runs.find((run) => run.id === (q as RawRequest & { runId?: string }).runId); }
  private openRequests() { return this.raw.requests.filter((q) => !q.decided && q.kind !== "pairing" && this.runOf(q)).sort((a, b) => a.since - b.since); }
  private schedule() { return this.sched.filter((entry) => this.live(this.loopNamed(entry.loop))).sort((a, b) => a.at - b.at); }

  /** The conversation takes a message: made the first time, then a run of it that answers, and the loop it wakes. */
  private take(m: Raw["messages"][number]) {
    const loop = this.loopNamed(CONVERSATION) ?? (this.raw.loops.push(conversation()), this.loopNamed(CONVERSATION)!), down = this.raw.down;
    // While the model can't be reached no run takes it: it waits in the conversation's inbox, which is overdue.
    if (down && m.at >= down.from) return;
    // Said while the turn before it is open, it waits in the inbox until that turn ends.
    if (m.queued) return;
    const r = prng(`${CONVERSATION}@${m.at}`), done = m.reply != null, secs = done ? m.took ?? 20 : 0, inp = Math.round(lerp(loop.typical.inp, r()));
    const run: Run = { id: "r" + hex(r), loop: CONVERSATION, calls: loop.calls, ...(m.script ? { script: m.script } : {}), wake: m.at, due: null, at: m.at, end: done ? m.at + secs / 60 : null, secs, on: { trigger: "message", source: "you" }, by: "person",
      outcome: done ? "done" : "running", requests: [], rounds: 2, usage: done ? { inp, out: Math.round(lerp(loop.typical.out, r())), cached: Math.round(inp * 0.4) } : { inp: 0, out: 0, cached: 0 } };
    // A turn still at work when the model went down ends then, unavailable, with no reply.
    if (down && run.end == null && this.now >= down.from) Object.assign(run, { outcome: "unavailable", failure: down.failure, end: down.from, secs: (down.from - m.at) * 60 });
    this.runs.push(run);
    const woken = m.woke && this.loopNamed(m.woke);
    if (!woken) return;
    // A turn that retried the loop's failed batch started its run, woken as that batch was; any other turn woke it.
    const giver: Pick<Run, "asked" | "retried"> = m.retried ? { retried: { kind: "run", id: run.id } } : { asked: run.id };
    const theirs = this.runs.find((x) => x.loop === woken.name && x.wake === m.at);
    if (theirs) { Object.assign(theirs, giver); return; }
    const took = Math.round(lerp(woken.typical.secs, r())), at = m.at + 1 / 6;
    const calls = m.method ? `${woken.calls.split("#")[0]}#${m.method}` : woken.calls;
    this.runs.push({ id: "r" + hex(r), loop: woken.name, calls, ...(m.method ? { method: m.method } : {}), wake: at, due: null, at, end: at + took / 60, secs: took, on: m.retried ? woken.on[0] : { trigger: "message", source: "runx" }, ...giver,
      outcome: "done", requests: [], rounds: 2, usage: { inp: Math.round(lerp(woken.typical.inp, r())), out: Math.round(lerp(woken.typical.out, r())), cached: 0 } });
  }
  /** A message as a lane serves it: about its loop where the conversation took it, with how its run answered, or why
      it ended with no reply. */
  private told(m: Raw["messages"][number]): LoopMessage {
    const run = this.runs.find((x) => x.loop === CONVERSATION && x.wake === m.at);
    return { id: `m${m.at}`, at: this.iso(m.at), by: m.who === "you" ? PERSON : { kind: "run", id: m.who }, text: m.text, ...(m.loop === CONVERSATION ? {} : { about: m.loop }), ...(run ? { answer: this.answerOf(run, m.reply) } : {}) };
  }
  private answerOf(run: Run, reply: string | undefined): MessageAnswer {
    const of = { loop: CONVERSATION, run: run.id };
    if (run.end == null) return { as: "answering", ...of };
    if (reply != null) return { as: "replied", at: this.iso(run.end), ...of, text: reply };
    // In runx's words (OSS conversation.rs), by how the run ended.
    const why = run.failure?.reason.replace(/\.$/, "");
    return { as: "unanswered", ...of, why: run.outcome === "closed" ? "You stopped it before it replied."
      : run.outcome === "unavailable" ? `Its model couldn't answer before it replied: ${why}.` : why ? `It failed before it replied: ${why}.` : "It ended without a reply." };
  }

  /* ------------------------------------------------------------ the views */
  private at() { return { [WORKSPACE]: this.seq }; }
  private ending(run: Run): Ending {
    if (run.outcome === "failed") return { as: "failed", outcome: "failed", why: run.failure?.reason };
    if (run.outcome === "couldnt_run" || run.outcome === "unavailable") return { as: "unavailable", outcome: "failed", why: run.failure?.reason };
    if (run.outcome === "closed") return { as: "closed", outcome: "killed" };
    return { as: "answered", outcome: "completed" };
  }
  private wokenBy(run: Run): WokenBy {
    // A run a retry started runs the failed batch again, woken as that batch was, and names who retried it.
    return { ...this.wokenOf(run), ...(run.retried ? { retried_by: run.retried } : {}) };
  }
  private wokenOf(run: Run): WokenBy {
    // A run a turn of the conversation asked for is a wake by that run: a run of one of the loop's methods names it.
    if (run.asked) return run.method ? { kind: "person", events: 0, name: run.method, by: { kind: "run", id: run.asked } } : { kind: "manual", events: 0, by: { kind: "run", id: run.asked } };
    if (run.by === "person") return run.method ? { kind: "person", events: 0, name: run.method, by: PERSON }
      : { kind: run.on.trigger === "message" ? "message" : "manual", events: run.on.trigger === "message" ? 1 : 0, by: PERSON };
    const kind = run.on.trigger === "time" ? "clock" : run.on.trigger === "message" ? "message" : run.on.trigger;
    return { kind, events: 1, ...(kind === "feed" || kind === "webhook" ? { name: run.on.source } : {}), ...(kind === "message" ? { by: PERSON } : {}) };
  }
  private state(loop: RawLoop): LoopState { return loop.state; }
  private summary(loop: RawLoop): LoopSummary {
    const runs = this.runs.filter((run) => run.loop === loop.name);
    const ended = runs.filter((run) => run.end != null && run.end <= this.now);
    // Its latest ten settled runs, counted by how each ended, the last of them its `last`: one source, as runx keeps it.
    // runx works a loop through one live run; where a fixture leaves several open, the newest is it.
    const latest = ended.slice(-10), last = latest.at(-1), live = runs.findLast((run) => run.outcome === "running" || run.outcome === "waiting");
    // How its latest runs have ended since the last that ended otherwise.
    const outcomeOf = (run: Run) => this.ending(run).outcome;
    let held = latest.length - 1;
    while (held > 0 && outcomeOf(latest[held - 1]) === outcomeOf(latest[latest.length - 1])) held--;
    const next = this.schedule().find((entry) => entry.loop === loop.name);
    const waiting = this.openRequests().filter((q) => holds(q) && this.runOf(q)?.loop === loop.name).length;
    const why = loop.fails?.failure.reason ?? (loop.state === "couldnt_run" ? this.raw.down?.failure.reason : undefined);
    const state = this.state(loop);
    // The conversation is told things and nothing else: runx starts it each time.
    const talk = loop.name === CONVERSATION;
    const can: LoopSummary["can"] = [...(talk || (!this.pendingControls.has(loop.name) && (state === "running" || state === "failing" || state === "couldnt_run")) ? [] : ["start" as const]),
      ...(talk || state === "stopped" || state === "new" ? [] : ["stop" as const]), ...(talk ? [] : ["run_now" as const]), "message",
      ...(state === "paused" ? ["retry" as const] : []), ...(state === "paused" && !live ? ["skip" as const] : [])];
    return {
      name: loop.name, calls: loop.calls, brief: loop.brief.split("\n")[0], state, ...(why ? { why } : {}), can,
      ...(last ? { last: { at: this.iso(last.at), ending: this.ending(last), run: last.id, ...(this.lineOf(last) ? { line: this.lineOf(last) } : {}) } } : {}),
      ...(latest.length ? { runs: { of: latest.length, since: this.iso(latest[0].end!), ended: latest.reduce<Record<string, { count: number; last: string }>>((by, run) => { const { outcome } = this.ending(run); by[outcome] = { count: (by[outcome]?.count ?? 0) + 1, last: this.iso(run.end!) }; return by; }, {}),
        holding: { outcome: outcomeOf(last!), count: latest.length - held, since: this.iso(latest[held].end!) } } } : {}),
      ...(live ? { live: { run: live.id, since: this.iso(live.at), waits_on: live.outcome === "waiting" ? "person" : "nothing" } } : {}),
      ...(next && this.live(loop) ? { next_wake: this.iso(next.at) } : {}),
      ...(loop.fails ? { retry_at: this.iso(this.schedule().find((entry) => entry.loop === loop.name)?.at ?? this.now + 600) } : {}),
      ...some("proposals", this.proposals().filter((p) => p.loop === loop.name).map((p) => p.proposal)),
      waiting, wakes_on: loop.on.map(triggerWords), ...(loop.goal ? { goal: loop.goal } : {}), ...(loop.ends ? { ends: loop.ends } : {}),
    };
  }
  private trigger(on: On, loop: RawLoop): Trigger {
    const watch = loop.watches[0]?.position;
    if (on.trigger === "feed") return { trigger: triggerWords(on), feed: { feed: on.source!.replace(": ", "/"), ...(watch ? { read_up_to: watch } : {}) } };
    if (on.trigger === "webhook") return { trigger: triggerWords(on), webhook: { name: on.source!, has_address: true } };
    return { trigger: triggerWords(on) };
  }

  /** One loops document per workspace runx serves, as runx serves them. */
  loops(): LoopsView[] {
    const s = this.raw.settings.runx;
    return this.workspaces().map((workspace) => {
      const here = this.raw.loops.filter((loop) => (loop.workspace ?? WORKSPACE) === workspace), talk = here.find((loop) => loop.name === CONVERSATION);
      // The conversation goes beside the person's loops, as it stands before anything is said to it too.
      return { schema: "runx.loops.v1", workspace, at: this.at(), host: { on: s.on, status: s.on ? `on since ${this.iso(s.since)}` : "off" },
        conversation: talk ? this.summary(talk) : { name: CONVERSATION, state: "new", can: ["message"], waiting: 0 },
        loops: here.filter((loop) => loop !== talk).map((loop) => this.summary(loop)) };
    });
  }

  /** What wakes a loop, as its file writes it: what the person wrote, else round 9's triggers in the file's words. */
  private fileOn(loop: RawLoop): FileTrigger[] {
    if (loop.file) return [...loop.file];
    const zone = "Australia/Hobart";
    return loop.on.flatMap((on): FileTrigger[] => {
      if (on.trigger === "time") {
        if (on.at!.length > 4) return [{ every: `${Math.round(1440 / on.at!.length)}m` }];
        const days = on.days && on.days.length < 7 ? { days: on.days.map((d) => WEEK[(d + 6) % 7]) } : {};
        return on.at!.map((m) => ({ at: clockOf(m), ...days, tz: zone }));
      }
      if (on.trigger === "feed") return [{ feed: on.source!.replace(": ", "/") }];
      if (on.trigger === "webhook") return [{ webhook: on.source!.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "") }];
      return [];
    });
  }
  /** The loop's file as written now, which an edit names by its revision. */
  /** A loop's authority and daily limit as its view shows them: the limit only while it's above zero, which meters the
      loop's runs, as runx shows it. */
  private metered(name: string) {
    const { authority = `${name}.authority`, per_day_usd } = this.controls.get(name) ?? {};
    return { authority, ...(per_day_usd ? { per_day_usd } : {}) };
  }
  /** An edit written into a loop's file as the person's own edit writes it: theirs, or a run's change they accept.
      As runx holds it, one that widens what the loop runs under waits for its next start: another authority, or a
      daily limit that lets it spend more, a higher one or none where there was one. Any other, a lower limit or one
      where there was none included, is what it runs under now. */
  private edit(loop: RawLoop, a: { readonly brief?: string; readonly inputs?: JsonObject; readonly on?: readonly FileTrigger[]; readonly authority?: string; readonly per_day_usd?: number }) {
    const now = this.written(loop);
    if (typeof a.brief === "string") loop.brief = a.brief;
    // Only the inputs it gives change, each whole; one given as null is taken away.
    if (a.inputs) loop.inputs = Object.fromEntries([...Object.entries(loop.inputs).filter(([key]) => !(key in a.inputs!)),
      ...Object.entries(a.inputs).filter(([, value]) => value !== null)]);
    if (a.on) { loop.file = a.on; loop.on = this.onOf(a.on); this.plan(loop); }
    if (a.authority !== undefined || a.per_day_usd !== undefined) {
      const next = { authority: now.authority ?? `${loop.name}.authority`, per_day_usd: now.per_day_usd ?? 0,
        ...(a.authority !== undefined ? { authority: a.authority || undefined } : {}),
        ...(a.per_day_usd !== undefined ? { per_day_usd: a.per_day_usd } : {}) };
      const active = this.controls.get(loop.name) ?? { authority: `${loop.name}.authority`, per_day_usd: 0 };
      // A limit meters only above zero: zero, or none, is no limit.
      const limit = (usd?: number) => (usd && usd > 0 ? usd : undefined), [was, will] = [limit(active.per_day_usd), limit(next.per_day_usd)];
      if (next.authority !== active.authority || (was !== undefined && (will === undefined || will > was))) this.pendingControls.set(loop.name, next);
      else { this.controls.set(loop.name, next); this.pendingControls.delete(loop.name); }
    }
  }
  private written(loop: RawLoop) {
    const on = this.fileOn(loop), inputs = loop.inputs ?? {};
    const file = { calls: this.calls(loop), brief: loop.brief, ...(Object.keys(inputs).length ? { inputs } : {}), ...(on.length ? { on } : {}), ...this.pendingControls.get(loop.name) ?? this.controls.get(loop.name) };
    return { revision: `sha256:${hex(prng(JSON.stringify(file)), 64)}`, ...file };
  }

  private calls(loop: RawLoop): string {
    const [skill, method] = loop.calls.split("#");
    const bundled = this.raw.skills.find((entry) => entry.name === skill && entry.ref.startsWith("runx/"));
    return bundled ? `${bundled.ref}#${method}` : loop.calls;
  }
  /** A file's triggers as round 9's: clock times laid out across the day, a feed or webhook that waits on its source. */
  private onOf(file: readonly FileTrigger[]): On[] {
    return file.flatMap((t): On[] => {
      const span = "every" in t ? /^(\d+)([smhd])$/.exec(t.every) : null;
      if (span) {
        const minutes = Math.max(1, Number(span[1]) * ({ s: 1 / 60, m: 1, h: 60, d: 1440 } as Record<string, number>)[span[2]]);
        return [{ trigger: "time", at: minutes >= 1440 ? [Math.round(this.now) % 1440] : Array.from({ length: Math.floor(1440 / minutes) }, (_, i) => Math.round(i * minutes)) }];
      }
      if ("at" in t) {
        const [hour, minute] = t.at.split(":").map(Number);
        return [{ trigger: "time", at: [hour * 60 + minute], ...(t.days ? { days: t.days.map((d) => (WEEK.indexOf(d) + 1) % 7) } : {}) }];
      }
      if ("feed" in t) return [{ trigger: "feed", source: t.feed.replace("/", ": "), rate: 0 }];
      if ("webhook" in t) return [{ trigger: "webhook", source: t.webhook, rate: 0 }];
      return [];
    });
  }
  /** The clock wakes a loop has coming this week, as load lays them out. */
  private plan(loop: RawLoop) {
    this.sched = this.sched.filter((entry) => entry.loop !== loop.name);
    for (let d = 0; d <= 7; d++) {
      const weekday = new Date(this.base + d * 86400000).getDay();
      for (const on of loop.on) if (on.trigger === "time" && (!on.days || on.days.includes(weekday))) for (const at of on.at!) if (d * 1440 + at > this.now) this.sched.push({ loop: loop.name, at: d * 1440 + at, on });
    }
  }

  loop(workspace: string, name: string): LoopView {
    const loop = this.loopNamed(name);
    if (!loop || this.wsOf(name) !== workspace) throw new Refused(`no loop ${name} in ${workspace}`);
    const written = this.written(loop);
    const last = this.runs.findLast((run) => run.loop === name && run.outcome === "done");
    return {
      schema: "runx.loop.v1", workspace, messages_to: CONVERSATION, ...(loop.unfiled ? {} : { written }), at: this.at(), answered_through: this.runs.filter((run) => run.loop === name).length,
      ...(this.pendingControls.has(name) ? { pending_revision: written.revision } : {}),
      ...(name === "outreach" && last ? { notices: [{ id: "notice-preview", run: last.id, at: this.iso(last.end ?? last.at), text: "One prospect is ready for a draft.",
        action: { method: "prepare", label: "Draft for Jordan", inputs: { lead: "Jordan Example" } } }] } : {}),
      file: { brief: loop.brief, calls: this.calls(loop), ...(Object.keys(loop.inputs).length ? { inputs: loop.inputs } : {}),
        ...this.metered(name), wakes_on: loop.on.map((on) => this.trigger(on, loop)) },
      summary: this.summary(loop),
    };
  }

  /** A run in one line, as runx says it from the run's record: why it stopped short, else what its model last
      wrote, at most 120 characters cut at a word. A run still going, or one whose model wrote nothing, has none. */
  private lineOf(run: Run): string | undefined {
    const ended = run.end != null && run.end <= this.now;
    if (!ended || run.outcome === "waiting" || run.outcome === "running") return undefined;
    const said = run.failure?.reason ?? this.raw.scripts[run.calls]?.rounds.filter((round) => round.text).at(-1)?.text ?? `${run.calls} for ${triggerWords(run.on)}.`;
    if (said.length <= 120) return said;
    const cut = said.slice(0, 119), at = cut.lastIndexOf(" ");
    return `${(at > 60 ? cut.slice(0, at) : cut).replace(/[\s,;:.]+$/, "")}…`;
  }

  private wake(run: Run): Wake {
    const ended = run.end != null && run.end <= this.now;
    const line = this.lineOf(run);
    // Its model's calls: recalling memory is runx's own.
    const calls = this.roundsOf(run).filter((round) => round.step !== "recall").reduce((sum, round) => sum + round.calls.length, 0);
    return {
      run: run.id, started: this.iso(run.at), woken_by: this.wokenBy(run), ...(line ? { line } : {}),
      ...(run.due != null ? { late: { due: this.iso(run.due), away: { from: this.iso(run.due - 9 * 60 - 2), until: this.iso(run.at) } } } : {}),
      ...(ended ? { ended: { at: this.iso(run.end!), ending: this.ending(run) } } : { open: run.outcome === "waiting" ? "person" : "nothing" }),
      ...(run.outcome === "waiting" ? { waiting_since: this.iso(run.waitFrom!) } : {}),
      ...(run.waited ? { waited: [{ from: this.iso(run.waited[0]), until: this.iso(run.waited[1]) }] } : {}),
      ...(run.usage.inp ? { usage: { calls: run.rounds, tokens: tokens(run.usage.inp, run.usage.out, run.usage.cached) } } : {}),
      ...(calls ? { calls } : {}),
    };
  }

  schedule_(from: string, until: string): ScheduleView {
    const f = this.minutes(from), u = this.minutes(until);
    const lanes: ScheduleLane[] = this.raw.loops.map((loop) => {
      const runs = this.runs.filter((run) => run.loop === loop.name && run.at < u && (run.end ?? this.now) >= f);
      const decisions = this.raw.decisions.filter((d) => d.loop === loop.name && d.at >= f && d.at < u);
      return {
        name: loop.name, calls: loop.calls, state: this.state(loop), workspace: this.wsOf(loop.name),
        listens: this.live(loop) && !this.raw.down && loop.on.some((on) => on.trigger === "feed" || on.trigger === "webhook"),
        wakes: runs.filter((run) => run.outcome !== "couldnt_run").map((run) => this.wake(run)),
        ...some("couldnt", runs.filter((run) => run.outcome === "couldnt_run").map((run) => ({ at: this.iso(run.at), why: run.failure!.reason }))),
        ...some("coming", this.live(loop) ? this.sched.filter((entry) => entry.loop === loop.name && entry.at >= f && entry.at < u).map((entry) => ({ at: this.iso(entry.at), kind: "clock" as const, what: triggerWords(entry.on) })) : []),
        ...some("answers", decisions.flatMap((d) => Array.from({ length: d.n }, () => ({ at: this.iso(d.at), by: PERSON, said: d.said })))),
        ...some("messages", this.raw.messages.filter((m) => (m.loop === loop.name || loop.name === CONVERSATION) && m.at >= f && m.at < u && m.at <= this.now).map((m) => this.told(m))),
      };
    });
    return { schema: "runx.schedule.v1", at: this.at(), from, until, now: this.iso(this.now), lanes };
  }

  /* --------------------------------------------------------- requests */
  /** A call as a run's view has it. One that hasn't ended by `until` is under way: begun, and not yet settled. */
  private call(c: TrailCall & { asks?: RawRequest }, step: string, i: number, at: number, until = Infinity): Call {
    const target = c.target.includes("#") ? { kind: "skill" as const, skill: c.target.split("#")[0], method: c.target.split("#")[1] } : c.target === "command" || c.target === "script" ? { kind: "tool" as const, tool: c.target } : { kind: "operation" as const, operation: c.target, requirement: c.target };
    const end = c.ms != null ? at + c.ms / 60000 : null, going = end != null && end > until;
    const output = c.view?.kind === "table" ? { rows: c.view.rows.map((row) => Object.fromEntries(c.view!.kind === "table" ? c.view!.cols.map((col, k) => [col, row[k]]) : [])) } : c.view?.kind === "lines" ? { text: c.view.lines.join("\n") } : undefined;
    return {
      address: `${step}/${i}`, claimed: true, started: this.iso(at), ...(end != null && !c.waiting && !going ? { ended: this.iso(end) } : {}), target,
      outcome: c.waiting && c.asks ? { status: "pending", address: this.addressOf(c.asks), request_digest: `sha256:${c.asks.digest}` } : going ? (c.inside && target.kind === "skill" ? { status: "child", run_id: `r${hex(prng(c.target + c.arg), 6)}` } : { status: "executing" })
        : c.bad ? { status: "failed", reason: c.result } : { status: "completed", succeeded: true, receipt_id: `rc_${hex(prng(c.target + c.arg), 10)}`, ...(output ? { output } : {}) },
      subject: c.arg, ...(going ? {} : { result: c.result }), ...(c.served && !going ? { served: c.served } : {}),
    };
  }
  private trail(q: RawRequest): Call[] {
    let at = q.since - (q.trail ?? []).reduce((sum, c) => sum + (c.ms ?? 0), 0) / 60000;
    return (q.trail ?? []).map((c, i) => { const call = this.call(c, "ask", i, at); at += (c.ms ?? 0) / 60000; return call; });
  }
  private request(q: RawRequest): Request {
    const w = q.what;
    const gate = (content: object, unmapped: JsonObject | null, revisable: string[], reason: string): Request => ({
      kind: "approval", id: q.id, gate: { id: q.id, reason, presented: { content: content as never, ...(unmapped ? { unmapped } : {}) }, ...(revisable.length ? { revisable } : {}) },
    });
    const files = (changed: readonly ChangedFile[]) => changed.map((f) => ({ path: f.path, diff: f.hunks ? f.hunks.map((hunk) => [hunk.at, ...hunk.lines.map(([sign, text]) => `${sign}${text}`)].join("\n")).join("\n") : `@@ -0,0 +${f.add ? 1 : 0},${f.add} @@` }));
    switch (w.type) {
      case "message": return gate({ kind: "message", from: w.from, to: [w.to], subject: w.subject, body: w.body.join("\n\n"), format: "text" }, null, ["subject", "body"], "message#send");
      case "change": return gate({ kind: "change", files: files(w.files) }, { "/title": w.title, "/repository": w.repo, "/head": w.head, "/base": w.base }, [], "github#pull.create");
      case "skill": return gate({ kind: "change", files: files(w.files) }, null, [], "runx.skill.apply");
      case "operation": return { kind: "approval", id: q.id, gate: { id: q.id, reason: w.reason, payload: w.payload as never } };
      case "purchase": return gate({ kind: "payment", amount_minor: Math.round(Number(w.amount.replace(/,/g, "")) * 100), currency: w.currency, payee: w.payee, memo: w.memo, method: "link" },
        { "/due": w.due, "/lines": w.lines.map(([label, amount]) => ({ label, amount })) }, [], "link#pay");
      case "command": return gate({ kind: "command", argv: w.argv, cwd: w.cwd }, { "/method": w.method, "/network": w.network, "/writes": w.writes }, [], "command");
      case "memory": return gate({ kind: "document", title: w.line, body: w.quote, format: "text" }, { "/purpose": w.purpose, "/stream": w.stream, "/from": w.from }, ["title"], "memory#remember");
      // Round 9's note on a question is a second question, in the person's own words.
      case "question": return { kind: "input", id: q.id, questions: [{ id: "answer", prompt: w.text, type: "choice", required: true, options: q.options.map((o) => ({ label: o.label })) },
        ...(w.note ? [{ id: "note", prompt: "Anything to say with it?", description: "Kept with your answer, in your words.", type: "text", required: false, free_text: true as const }] : [])] };
      case "retry": return { kind: "retry", id: q.id, reason: w.failure.reason, retry_after_seconds: 600 };
      case "setup": return { kind: "setup", id: q.id, requirements: [needsSetup(w.connector, w.operation, w.scope)] };
      case "slot": return { kind: "setup", id: q.id, requirements: [{ kind: "slot", slot: w.slot, operation: w.operation, choices: w.choices.map((connector) => slotChoice(w.slot, w.operation, connector)), money_limit_micro_usd: 0 }] };
      default: throw new Refused(`no request for ${w.type}`);
    }
  }
  private waitingRequest(q: RawRequest): WaitingRequest {
    return {
      since: this.iso(q.since), ...(q.said ? { said: q.said } : {}), trail: this.trail(q),
      // What a model's turn made can be asked to change: the pull request an issue's turn opened and the line reflect
      // would remember. A batch's sends are its script's, and a payment or a command is no model's draft.
      waited: { address: this.addressOf(q), request: this.request(q), request_digest: `sha256:${q.digest}`, ...(q.what.type === "change" || q.what.type === "memory" ? { changes: true } : {}) },
      notice: noticeOf("waits", this.wsOf(q.loop ?? ""), this.runOf(q)?.id, this.addressOf(q), q.digest),
      ...(q.limits ? { limits: q.limits.map(({ label, used, add, of, unit }): Limit => ({ label, used, adds: add ?? 0, of, ...(unit ? { unit } : {}) })) } : {}),
      ...(q.uses ? { through: { connector: q.uses.connector, operation: ({ message: "message.send", change: "pull.create", purchase: "pay", retry: "message.send" } as Record<string, string>)[q.what.type] ?? q.what.type } } : {}),
    };
  }
  private proposals(): WaitingProposal[] {
    // A proposal is to a loop's file: one for a loop that's been removed goes with it.
    return this.raw.requests.filter((q) => q.kind === "proposal" && !q.decided && (q.what.type === "new_loop" ? !!q.loop && !!this.loopNamed(q.loop)
      : (q.what.type === "proposal" || q.what.type === "start" || q.what.type === "remove") && this.loopNamed(q.what.target))).map((q): WaitingProposal => {
      const { by, proposal } = this.proposed(q);
      return { loop: by, workspace: this.wsOf(by), notice: noticeOf("proposal", this.wsOf(by), by, q.id), proposal };
    });
  }
  /** A proposal as runx keeps it: in the record of the loop whose run proposed it, a change naming the loop it changes
      where that's another, as the conversation's do. Its brief is the loop's with the change made. */
  private proposed(q: RawRequest): { readonly by: string; readonly proposal: LoopProposal } {
    const by = this.runOf(q)?.loop ?? q.loop!, at = { at: this.iso(q.since), id: q.id, outdated: false, run: this.runOf(q)?.id ?? "" };
    if (q.what.type === "new_loop") {
      const { name, calls, brief, inputs, on, wakes_on } = q.what;
      return { by, proposal: { ...at, wakes_on, proposal: { kind: "new_loop", name, calls, brief, inputs: inputs ?? {}, on, why: q.said ?? "" } } };
    }
    // A start or a removal names the loop it acts on, as the conversation's change does.
    if (q.what.type === "start" || q.what.type === "remove") {
      const acting = this.loopNamed(q.what.target), acts_on = acting ? actsOn(acting) : this.kept.get(q.what.target);
      return { by, proposal: { ...at, ...(acts_on ? { acts_on } : {}), proposal: { kind: q.what.type, loop: q.what.target, why: q.said ?? "" } } };
    }
    const w = q.what as Extract<RawRequest["what"], { type: "proposal" }>;
    let brief = this.loopNamed(w.target)?.brief ?? ""; const inputs: Record<string, JsonValue> = {};
    for (const c of w.changes) { if (c.field === "brief") brief = brief.includes(c.after) ? brief : brief.replace(c.before, c.after); else inputs[c.field.replace(/^inputs\./, "")] = Number.isNaN(Number(c.after)) ? c.after : Number(c.after); }
    return { by, proposal: { ...at, proposal: { kind: "change", ...(by === w.target ? {} : { loop: w.target }), brief, inputs, why: q.said ?? "" } } };
  }

  /** An answer as runx records it: a question's or a retry's value alone, else the decision with what came beside it. */
  private given(asked: Request, entry: Record<string, unknown>): unknown {
    return asked.kind === "input" || asked.kind === "retry" ? (entry.value ?? {}) : Object.fromEntries(Object.entries(entry).filter(([key]) => key !== "request_digest" && key !== "value"));
  }

  /** What the person decided, newest first, as runx lists it: each answer a run took, with how the run stands since,
      and each answer to a proposal. A run they stopped is closed, which is no answer. */
  private decided(): TodayView["decided"] {
    const out: TodayView["decided"][number][] = [];
    const stopped = new Set<string>();
    for (const q of this.raw.requests) {
      const d = q.decided, entry = d?.entry;
      // A run the person stopped is one decision, however many requests it held.
      if (d && entry === null) {
        const run = this.runOf(q);
        if (run && !stopped.has(run.id)) { stopped.add(run.id); out.push({ workspace: this.wsOf(run.loop), loop: run.loop, at: this.iso(d.at), by: PERSON, what: { kind: "close", run: run.id, skill: run.calls.split("#")[0], method: run.calls.split("#")[1], outcome: "declined" } }); }
        continue;
      }
      if (!d || !entry) continue;
      if (q.kind === "proposal") {
        const { by, proposal } = this.proposed(q);
        out.push({ workspace: this.wsOf(by), loop: by, at: this.iso(d.at), by: PERSON, what: { kind: "proposal", accepted: entry.approved === true, ...(d.reason ? { words: d.reason } : {}), ...(entry.changes ? { changes: true } : {}), proposal } });
        continue;
      }
      const run = this.runOf(q);
      if (!run) continue;
      const asked = this.request(q), open = run.requests.some((other) => !other.decided), value = this.given(asked, entry);
      out.push({ workspace: this.wsOf(run.loop), loop: run.loop, at: this.iso(d.at), by: PERSON,
        what: { kind: "answer", run: run.id, skill: run.calls.split("#")[0], method: run.calls.split("#")[1],
          waited: { address: this.addressOf(q), request: asked, request_digest: `sha256:${q.digest}` },
          said: saidOf(asked, entry), value: value as never,
          after: open ? { as: "waiting" } : run.end != null && run.end <= this.now ? { as: "ended", at: this.iso(run.end), outcome: "completed" } : { as: "running" } } });
    }
    return out.sort((a, b) => Date.parse(b.at) - Date.parse(a.at));
  }

  today(): TodayView {
    const open = this.openRequests().filter(holds);
    const byRun = new Map<string, WaitingRun>();
    for (const q of open) {
      const run = this.runOf(q)!;
      const entry = byRun.get(run.id) ?? { loop: run.loop, method: run.calls.split("#")[1], skill: run.calls.split("#")[0], run: run.id, workspace: this.wsOf(run.loop), requests: [] };
      byRun.set(run.id, { ...entry, requests: [...entry.requests, this.waitingRequest(q)] });
    }
    const model = this.raw.settings.model, unready: Unready[] = [];
    if (!model.ready) unready.push({ what: "model", name: model.model, why: model.why ?? "", since: this.iso(this.raw.down?.from ?? this.now), loops: this.raw.loops.map((loop) => `${this.wsOf(loop.name)}/${loop.name}`) });
    for (const c of this.raw.settings.connections) if (!c.ready) {
      const at = /at (\d\d):(\d\d)/.exec(c.why ?? "");
      unready.push({ what: "connection", name: `${c.connector}/${c.binding}`, why: c.why ?? "", since: this.iso(at ? Number(at[1]) * 60 + Number(at[2]) : this.now), loops: c.loops.filter((name) => this.loopNamed(name)).map((name) => `${this.wsOf(name)}/${name}`) });
    }
    // A served workspace runx couldn't read: its loops are in it, so it names none.
    // A served folder that doesn't load where it lies, by its path and in runx's words; one that's gone holds no loop file.
    for (const u of this.raw.unread ?? []) unready.push({ what: "workspace", name: u.name, why: u.why, since: this.iso(u.at), loops: [] });
    const failing: FailingLoop[] = this.raw.loops.filter((loop) => loop.fails).map((loop) => {
      const runs = this.runs.filter((run) => run.loop === loop.name && run.at <= this.now);
      let n = 0;
      for (let i = runs.length - 1; i >= 0 && runs[i].outcome === "failed"; i--) n++;
      const since = this.iso((runs[runs.length - n] ?? runs.at(-1))?.at ?? this.now);
      return { loop: loop.name, workspace: this.wsOf(loop.name), in_a_row: n, why: `${loop.fails!.failure.decided_by}: ${loop.fails!.failure.reason}`,
        since, notice: noticeOf("failing", this.wsOf(loop.name), loop.name, loop.fails!.from), paused: loop.state === "paused",
        ...(this.schedule().find((entry) => entry.loop === loop.name) ? { retry_at: this.iso(this.schedule().find((entry) => entry.loop === loop.name)!.at) } : {}) };
    });
    const overdue: Overdue[] = this.raw.overdue.map((o) => ({ loop: o.loop, workspace: this.wsOf(o.loop), due: this.iso(o.due), queued: o.queued, why: o.why }));
    const next: NextWake[] = [];
    for (const entry of this.schedule()) if (!next.some((x) => x.loop === entry.loop)) next.push({ at: this.iso(entry.at), kind: "clock", loop: entry.loop, what: triggerWords(entry.on), workspace: this.wsOf(entry.loop) });
    const changed = this.raw.changed.filter((c) => c.at > this.raw.seen_through && c.at <= this.now).sort((a, b) => b.at - a.at)
      .map((c) => ({ at: this.iso(c.at), loop: c.loop, run: this.runs.filter((run) => run.loop === c.loop && run.at <= c.at).at(-1)?.id ?? "", text: c.what, workspace: this.wsOf(c.loop) }));
    const today = this.runs.filter((run) => run.at >= 0 && run.at <= this.now);
    const proposals = this.proposals();
    return {
      schema: "runx.today.v1", at: this.at(), now: this.iso(this.now), seen_through: this.iso(this.raw.seen_through),
      waiting: [...byRun.values()], proposals, unready, failing, overdue, decided: this.decided(), changed, next: next.slice(0, 6),
      stranded: (this.raw.stranded ?? []).map((s) => ({ workspace: this.wsOf(s.loop ?? ""), ...(s.loop ? { loop: s.loop } : {}), run: s.run, skill: s.calls.split("#")[0], method: s.calls.split("#")[1], started_by: "sha256:3f9a0c41d2e8b7a65c1d0e9f8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d2e1f0a9b", why: STRANDED, since: this.iso(s.since) })),
      tally: { waiting: open.length + proposals.length, running: today.filter((run) => run.outcome === "running").length, unready: unready.length, failing: failing.length, overdue: overdue.length, ran: this.runs.filter((run) => run.outcome !== "couldnt_run" && run.end != null && run.end >= 0 && run.end <= this.now).length },
    };
  }

  /** A workspace skill's page, as runx serves it at `runx://views/{workspace}/{its path}`: the fixture's one view. */
  view(workspace: string, path: string) {
    if (path !== `skills/${DESK.name}` || !this.raw.skills.some((s) => s.name === DESK.name)) return null;
    return { schema: "runx.skill_page.v1", workspace, calls: `./skills/${DESK.name}`, package_digest: packageDigest(DESK.name), page: DESK.page, page_digest: pageDigest };
  }

  /** The connectors a person can connect, each as runx reads its manifest and mark. */
  connectors(): ConnectorsView {
    return { schema: "runx.connectors.v1", connectors: CONNECTORS };
  }

  skills(): SkillsView {
    return {
      schema: "runx.skills.v1", at: this.at(),
      skills: this.raw.skills.map((s) => {
        const bundled = s.ref.startsWith("runx/"), calls = bundled ? s.ref : `./skills/${s.name}`, held = s.workspace ?? WORKSPACE;
        return {
          name: s.name, package: s.ref, calls, ...(bundled ? {} : { workspace: held }), version: s.version,
          package_digest: packageDigest(s.name),
          ...(s.methods.length ? { default_method: s.methods[0].name } : {}),
          ...(s.tier ? { tier: s.tier as SkillsView["skills"][number]["tier"] & string } : {}), description: s.says, ...(s.name === DESK.name ? { view: pageDigest } : {}), ...(MARKS[s.name] ? { mark: MARKS[s.name] } : {}),
          ...(s.template ? { template: { calls: `${calls}#${s.methods[0].name}`, brief: s.says, on: [...TEMPLATE_ON] } } : {}),
          methods: s.methods.map((m) => {
            const inputs = m.inputs.map((input) => ({ name: input, required: !OPTIONAL.has(input), type: TYPES[input] ?? "string", ...(ABOUT[input] ? { description: ABOUT[input] } : {}) }));
            const loopMethod = (!!s.template && m.name === s.methods[0].name) || this.raw.loops.some((loop) => loop.calls === `${s.name}#${m.name}`);
            const action = s.name === "cold-outreach" && m.name === "prepare";
            return { name: m.name, purpose: m.purpose, inputs, input_schema: inputSchema(inputs), ...(action ? { launches: ["run", "loop_action"] as const } : {}), step_outputs: loopMethod ? ["loop"] : [], pauses: m.pauses, spends: m.spends, turns: m.turns };
          }),
          ...some("loops", this.raw.loops.filter((loop) => loop.calls.split("#")[0] === s.name).map((loop) => ({ workspace: this.wsOf(loop.name), loop: loop.name }))),
        };
      }),
      ...(this.key === "heavy" ? { broken: [{ workspace: WORKSPACE, path: ".runx/skills/invoice-ocr", why: "SKILL.md names no entry method" }] } : {}),
    };
  }

  settings(): SettingsView {
    const s = this.raw.settings, m = s.model;
    // The newest call a loop's wake made to the model, as its run recorded it: nothing probes the model.
    const called = this.runs.filter((run) => run.at <= this.now && (run.usage.inp > 0 || run.outcome === "couldnt_run")).sort((a, b) => a.at - b.at).at(-1);
    return {
      schema: "runx.settings.v1", at: this.at(),
      runx: { on: s.runx.on, version: s.runx.version, port: s.runx.port, since: this.iso(s.runx.since), at_login: s.runx.at_login },
      models: [{ name: "default", provider: m.provider, dialect: "chat_completions", model: m.model, endpoint: m.endpoint, output_cap: m.output_cap,
        ...(m.price_in || m.price_out ? { prices: { input: m.price_in * 1e6, output: m.price_out * 1e6, cached_input: m.price_in * 1e6 } } : {}),
        ...(called ? { last_call: { at: this.iso(called.end ?? called.at), answered: called.outcome !== "couldnt_run", ms: called.outcome === "couldnt_run" ? 40000 : m.ms ?? Math.round(called.secs * 380), workspace: this.wsOf(called.loop), run: called.id } } : {}) }],
      connections: s.connections.map((c) => ({ workspace: WORKSPACE, connector: c.connector, instance: `${c.connector}-1`,
        principal: c.binding.includes("@") ? `runx:principal:${c.connector}:${c.binding}` : `runx:principal:local-secret:${c.connector}:${c.binding}`,
        ...(c.binding.includes("@") ? { account: c.binding } : {}), selected: true })),
      clients: (s.clients as { name: string; paired: string; agent?: boolean; revoked?: string }[]).filter((c) => !c.agent && !c.revoked).map((c, i) => ({ id: `c_${i + 1}`, name: c.name, linked_at: new Date(Date.parse(c.paired)).toISOString() })),
      link: { relay: "https://runx.ai", connected_since: this.iso(s.runx.since) },
      // A workspace with no saved authority says none, as runx leaves the field out.
      workspaces: this.workspaces().map((id) => ({ id, name: NAMES[id] ?? id, ...(id === WORKSPACE ? { available_authorities: ["outreach-fixture"] } : {}) })),
    };
  }

  /** What the memory runx bundles keeps for the person, as runx reads it: each entry
      as its newest version stands, its key whole, newest kept first. Round 9's
      superseded observation is what memory#disable leaves, one version on. */
  memory(): MemoryView {
    const m = this.raw.memory;
    const local = (date: string, time: string) => new Date(`${date}T${time}`).toISOString();
    const kept = (e: RawMemoryEntry) => {
      if (e.kept != null) return this.iso(e.kept);
      const [, day, month, year, hour, minute] = /^(\d+) (\w{3}) (\d{4}), (\d\d):(\d\d)$/.exec(e.confirmed ?? "") ?? [];
      return day ? new Date(+year, MONTHS.indexOf(month), +day, +hour, +minute).toISOString() : local(e.date, "03:33");
    };
    const entries = m.entries.map((e): MemoryEntry => {
      const stream = `${e.kind}:${m.levels.find((level) => level.id === e.level)!.stream}`;
      const [, , workspace, name] = stream.split(":");
      const disabled = e.state === "superseded";
      return {
        handle: `memory:${stream}#${e.key.repeat(8).slice(0, 64)}@${e.v + (disabled ? 1 : 0)}`,
        kind: e.kind, level: e.level as MemoryEntry["level"], ...(workspace ? { workspace } : {}), ...(name ? { name } : {}),
        purpose: e.purpose, line: e.line, text: e.text, version: e.v, date: e.date, ...some("sources", e.sources),
        ...(e.valid_until ? { valid_until: e.valid_until } : {}),
        ...(e.answers ? { answers: { asked_by: e.answers.by, question: e.answers.asked } } : {}),
        kept: kept(e),
        ...(disabled ? { disabled: { at: local(e.date, "03:34"), reason: "superseded" } } : {}),
        ...some("history", (e.history ?? []).map((old) => ({ version: old.v, kept: local(old.date, "10:00"), text: old.text, date: old.date }))),
      };
    });
    return {
      schema: "runx.memory.v1", at: this.at(), entries: entries.sort((a, b) => b.kept.localeCompare(a.kept)),
      ...(this.key === "heavy" ? { unread: [{ workspace: "ws_19e4b27c05d8a3f61e9c4a0d7b2e8f53", why: "its private store is a server's, which only a run's call reaches, with its password" }] } : {}),
    };
  }

  /** A registry skill installed into a workspace, or removed from one, as runx's install does it. */
  private install(tool: Tool, a: Record<string, any>): Executed {
    const ref = String(a.skill ?? ""), held = this.raw.skills.find((s) => s.ref === ref && (s.workspace ?? WORKSPACE) === a.workspace);
    if (tool === "skill_install") {
      const listed = REGISTRY.find((r) => r.ref === ref);
      if (!listed) throw new Refused(`the registry has no ${ref}`);
      if (held) { this.seq++; return { said: `${ref} ${held.version} was installed already, which the registry vouches for as ${listed.tier}`, at: this.at() }; }
      if (listed.tier === "community") throw new Refused(`${listed.publisher.slug} isn't a publisher this runx trusts yet: trust it, then install`);
      const { title: _title, publisher: _publisher, maturity: _maturity, ...skill } = listed;
      this.raw.skills.push({ ...skill, workspace: a.workspace });
    } else {
      if (!held) throw new Refused(`${ref} isn't installed in ${a.workspace}`);
      const callers = this.raw.loops.filter((loop) => loop.calls.split("#")[0].split("/").at(-1) === held.name).map((loop) => loop.name);
      if (callers.length) throw new Refused(`${ref} is called by ${callers.join(", ")}: remove those loops, or change what they call, first`);
      this.raw.skills = this.raw.skills.filter((s) => s !== held);
    }
    this.seq++;
    const listed = REGISTRY.find((r) => r.ref === ref);
    return { said: tool === "skill_install" ? `installed ${ref} ${listed?.version ?? ""}, which the registry vouches for as ${listed?.tier ?? "community"}` : `removed ${ref} ${held!.version}`, at: this.at() };
  }

  /** A loop made from the person's file: written, not started. */
  private make(asked: Record<string, any>): Executed {
    let a = asked;
    // A loop from a skill's own loop is that loop, with what's asked in place of its own.
    if (a.from != null) {
      const shipping = this.raw.skills.find((s) => s.template && (s.ref.startsWith("runx/") ? s.ref : `./skills/${s.name}`) === a.from);
      if (!shipping) throw new Refused(`${a.from} ships no loop`, "/from");
      const calls = `${a.from}#${shipping.methods[0].name}`;
      if (a.calls != null && a.calls !== calls) throw new Refused(`${a.from}'s loop calls ${calls}: leave calls out to start as it`, "/calls");
      a = { ...a, calls, brief: a.brief ?? shipping.says, on: a.on ?? [...TEMPLATE_ON] };
    }
    if (a.calls == null) throw new Refused("a new loop names the method it calls, unless it starts as a skill's own loop, with from", "/calls");
    if (!/^[a-z][a-z0-9-]{0,63}$/.test(a.loop ?? "")) throw new Refused(`${a.loop} isn't a loop's name: lowercase letters, digits and hyphens, starting with a letter`, "/loop");
    if (this.loopNamed(a.loop)) throw new Refused(`there's a loop called ${a.loop} already`, "/loop");
    const [skill, method] = String(a.calls).split("#"), known = this.raw.skills.find((s) => skill === s.ref || skill === s.name || skill.endsWith(`/${s.name}`));
    const entry = known?.methods.find((m) => m.name === method);
    if (!entry) throw new Refused(`${a.calls} names no method runx has`, "/calls");
    const missing = entry.inputs.filter((input) => !OPTIONAL.has(input) && a.inputs?.[input] == null);
    if (missing.length) throw new Refused(`${a.calls} needs ${missing.join(", ")}`, `/inputs/${missing[0]}`);
    const like: RawLoop = structuredClone(this.raw.loops.find((loop) => loop.calls === a.calls) ?? this.raw.loops[0])
      ?? { name: "", calls: "", state: "new", brief: "", on: [], typical: { secs: [20, 90], inp: [12e3, 40e3], out: [800, 3e3] }, inputs: {}, authority: [], limits: [], watches: [], records: [] };
    const on = this.onOf(a.on ?? []);
    const loop: RawLoop = { ...like, workspace: a.workspace === WORKSPACE ? undefined : a.workspace, name: a.loop, calls: a.calls, brief: a.brief, inputs: a.inputs ?? {}, on, file: a.on ?? [], state: "new", fails: null, records: [], watches: [] };
    this.raw.loops.push(loop);
    this.plan(loop);
    this.seq++;
    return { said: `made ${a.loop}, not started`, at: this.at(), setup_revision: loop.name === setupLoop ? setupRevision : this.written(loop).revision };
  }

  /** The registry, searched as runx searches it: by name, title and words, a page at a time. */
  registry(q: string, cursor?: string): RegistryView {
    const search = q.trim().toLowerCase();
    const words = search.split(/\s+/).filter(Boolean);
    const all: RegistrySkill[] = [...REGISTRY, ...this.raw.skills.filter((s) => !s.ref.startsWith("project:") && !REGISTRY.some((r) => r.ref === s.ref))].map((s) => {
      const listed = REGISTRY.find((r) => r.ref === s.ref), held = this.raw.skills.find((h) => h.ref === s.ref && !h.ref.startsWith("runx/"));
      const [slug] = s.ref.split("/");
      return {
        package: s.ref, name: s.name, title: listed?.title ?? s.name.replace(/-/g, " ").replace(/^./, (c) => c.toUpperCase()), description: s.says,
        publisher: listed?.publisher ?? { slug, name: slug === "runx" ? "runx" : slug, verified: slug === "runx" },
        tier: s.tier as RegistrySkill["tier"], ...(listed ? { maturity: listed.maturity as RegistrySkill["maturity"] } : {}), version: s.version,
        ...(held ? { installed: [{ workspace: held.workspace ?? WORKSPACE, version: held.version }] } : {}),
      };
    }).filter((s) => s.package === search || words.every((w) => `${s.name} ${s.title} ${s.description} ${s.publisher.slug}`.toLowerCase().includes(w)));
    const from = Number(cursor ?? 0), page = all.slice(from, from + 20);
    return { schema: "runx.registry.v1", registry: "https://api.runx.ai", q, skills: page, ...(from + 20 < all.length ? { next: String(from + 20) } : {}) };
  }

  /** The person's confirmed words, kept by memory#remember as a new entry. */
  private remember(w: Extract<What, { type: "memory" }>, revise: Readonly<Record<string, unknown>> | undefined, digest: string) {
    const [kind, level] = w.stream.split(":");
    this.raw.memory.entries.push({ key: digest, v: 1, level, kind: kind as RawMemoryEntry["kind"], purpose: w.purpose, date: w.date,
      line: typeof revise?.title === "string" ? revise.title : w.line, text: w.quote, sources: [w.from], kept: this.now });
  }

  /* ------------------------------------------------------------- a run */
  /** The rounds a run's record holds: its script's, or runx recalling memory and then its own round. */
  private roundsOf(run: Run): Round[] {
    const script: Script | undefined = this.raw.scripts[run.script ?? run.calls];
    const bad = run.outcome === "failed" || run.outcome === "couldnt_run" || run.outcome === "unavailable";
    const recall: Round = { step: "recall", calls: [{ target: "runx/memory#index", arg: "personal, workspace", ms: 96, result: bad ? "" : "lines",
      ...(bad ? {} : { inside: [{ target: "private/key.list", arg: "said:personal", ms: 28, result: "keys listed" }, { target: "private/key.list", arg: "observed:workspace", ms: 31, result: "keys listed" }] }) }] };
    // The conversation's own model writes its reply, which the thread draws: a run of a loop says what it ran.
    return script && !bad ? script.rounds : run.outcome === "running" ? [recall] : [recall,
      { step: run.calls.split("#")[1], ms: bad ? undefined : Math.round(run.secs * 380), usage: bad ? undefined : run.usage, sent: bad ? undefined : { policy: 3300, step: 2100, manuals: 5200, context: 2400, tools: 1900, transcript: 1200 },
        text: bad || run.loop === CONVERSATION ? undefined : `${run.calls} for ${triggerWords(run.on)}.`,
        calls: run.loop === CONVERSATION && !bad && !run.requests.length ? []
          : [{ target: bad ? run.failure!.decided_by : run.calls, arg: run.on.source ?? triggerWords(run.on), ms: bad ? 40000 : Math.round(run.secs * 600), result: bad ? run.failure!.reason : "done", bad, waiting: run.requests.length > 0 }], wait: true },
    ];
  }

  run(id: string): RunView {
    const run = this.runs.find((r) => r.id === id);
    if (!run) throw new Refused(`no run ${id} in ${WORKSPACE}`);
    const script: Script | undefined = this.raw.scripts[run.script ?? run.calls];
    const bad = run.outcome === "failed" || run.outcome === "couldnt_run" || run.outcome === "unavailable";
    // A run at work now holds only what has happened by now: a round its model hasn't answered isn't in its record, a
    // call that hasn't ended is under way, and what would follow either hasn't begun.
    const going = run.outcome === "running", until = going ? this.now : Infinity;
    const rounds = this.roundsOf(run);
    const open = run.requests.filter((q) => !q.decided);
    let at = run.at, cut = false;
    // A skill call that started a run of its own: that run's one step, under the call, at the call's own address.
    const under: Step[] = [];
    const childOf = (c: TrailCall, call: Call, from: number) => {
      if (!c.inside || (call.target.kind !== "skill" && !(call.target.kind === "tool" && call.target.tool === "script"))) return;
      // A skill call starts a run, its step under the call; a script's own calls are a step at the call's own address.
      const address = call.target.kind === "skill" ? `${call.address}#${call.target.method}` : call.address;
      let t = from;
      const calls = c.inside.flatMap((inner, j) => { if (t >= until) return []; const made = this.call(inner, address, j, t, until); t += (inner.ms ?? 0) / 60000; return [made]; });
      // A run that has made no call yet has no step in its record yet.
      const step = call.target.kind === "skill" ? call.target.method ?? call.target.skill : call.address;
      if (calls.length) under.push({ step, address, under: call.address, attempt: 1, started: call.started, calls, ...(call.ended ? { ended: { at: this.iso(t), succeeded: true } } : {}) });
    };
    // Rounds of one step are that step's rounds, their calls numbered on through it, as runx's record has them.
    const steps: Step[] = [];
    let turn: Step | undefined;
    for (const round of rounds) {
      const started = at;
      // Its model's reply to this round isn't in yet: the run is at its model, and its record ends with what came before.
      if (cut || (round.ms && at + round.ms / 60000 > until)) { cut = true; break; }
      const same = turn?.step === round.step && !!turn.rounds?.length && !!round.ms ? turn : undefined;
      const from = same ? stepCalls(same).length : 0, n = (same?.rounds?.length ?? 0) + 1;
      const sent = round.sent ? { policy: (round.sent.policy ?? 0) + (round.sent.budget ?? 0) + (round.sent.work ?? 0), instructions: round.sent.step ?? 0, manuals: round.sent.manuals ?? 0, context: round.sent.context ?? 0, calls: 0, tools: round.sent.tools ?? 0, transcript: round.sent.transcript ?? 0 } : undefined;
      const modelCalls = round.ms ? [{ round: n, model: MODEL, served_by: MODEL, started_at: this.iso(at), ended_at: this.iso((at += round.ms / 60000)), outcome: { as: "replied" as const },
        ...(round.text ? { text: round.text } : {}), ...(round.reasoning ? { reasoning: round.reasoning } : {}), ...(round.usage ? { usage: tokens(round.usage.inp, round.usage.out, round.usage.cached) } : {}), ...(sent ? { sent } : {}) }] : [];
      const calls = round.calls.flatMap((c, i) => {
        if (cut) return [];
        const waiting = c.waiting && open.length > 0;
        const answered = c.waiting && !waiting ? run.requests.find((q) => q.decided)?.decided : undefined;
        const call = this.call({ ...c, waiting, asks: open[0], ...(answered ? { result: answered.label, ms: 400 } : {}) }, round.step, from + i, at, until);
        childOf(c, call, at);
        at += (c.ms ?? 0) / 60000;
        if (at > until) cut = true;
        return [call];
      });
      const waits = (round.wait && open.length > 0) || cut;
      const ended = waits ? {} : { ended: { at: this.iso(at), succeeded: !bad, ...(bad ? { reason: run.failure!.reason } : {}) } };
      if (same) { turn = { ...same, rounds: [...same.rounds!, { round: n, model_calls: modelCalls, calls }], ...ended }; steps[steps.indexOf(same)] = turn; }
      else { turn = modelCalls.length ? { step: round.step, address: round.step, attempt: 1, started: this.iso(started), rounds: [{ round: 1, model_calls: modelCalls, calls }], ...ended } : { step: round.step, address: round.step, attempt: 1, started: this.iso(started), ...(calls.length ? { calls } : {}), ...ended }; steps.push(turn); }
      // The runs its calls started began after it did, so their steps follow it.
      steps.push(...under.splice(0));
    }
    const findings: Finding[] = !script || bad ? [] : script.findings.map((f) => f.rule === "repeated"
      ? { kind: "repeated", part: f.part, bytes: f.chars, rounds: f.rounds, of: f.of, share_bp: Math.round(f.share * 10000), step: "find" }
      : { kind: "one_read", address: f.target, bytes: f.chars, round: f.round, step: "qualify" });
    const sealed = run.end != null && run.end <= this.now;
    return {
      schema: "runx.run.v1", at: this.at(), ...(this.lineOf(run) ? { line: this.lineOf(run) } : {}),
      run: { run_id: run.id, skill: run.calls.split("#")[0], method: run.calls.split("#")[1], skill_path: `.runx/skills/${run.calls.split("#")[0]}`, driver: "managed", driven: !sealed,
        state: sealed ? "sealed" : run.outcome === "waiting" ? "paused" : "running", created_at: this.iso(run.at), updated_at: this.iso(run.end ?? this.now),
        closure_digest: `sha256:${hex(prng(run.id + "c"), 64)}`, package_digest: packageDigest(run.calls.split("#")[0]),
        ...(sealed ? { outcome: bad ? "failed" : "completed", receipt_id: `rc_${hex(prng(run.id), 16)}` } : {}), ...(bad ? { why: run.failure!.reason } : {}) },
      steps,
      ...(run.usage.inp ? { usage: { calls: run.rounds, tokens: tokens(run.usage.inp, run.usage.out, run.usage.cached) } } : {}),
      ...(run.waited ? { waited: [{ from: this.iso(run.waited[0]), until: this.iso(run.waited[1]) }] } : {}),
      waiting: open.map((q) => this.waitingRequest(q).waited),
      ...(run.outcome === "waiting" ? { waiting_since: this.iso(run.waitFrom!) } : {}),
      ...some("answers", run.requests.filter((q) => q.decided?.entry).map((q) => { const asked = this.request(q); return { address: this.addressOf(q), at: this.iso(q.decided!.at), by: PERSON, said: saidOf(asked, q.decided!.entry!), request: asked, value: this.given(asked, q.decided!.entry!) as never }; })),
      ...(findings.length ? { findings } : {}),
      // A loop's run that completed is sealed with what its method returned, where it returns something.
      ...(run.loop ? { wake: { workspace: this.wsOf(run.loop), loop: run.loop, woken_by: this.wokenBy(run), ...(run.due != null ? { late: { due: this.iso(run.due), away: { from: this.iso(run.due - 9 * 60 - 2), until: this.iso(run.at) } } } : {}) },
        ...(sealed && !bad && this.loopNamed(run.loop)?.returns ? { result: this.loopNamed(run.loop)!.returns } : {}) }
        : { result: run.calls === `${DESK.name}#${DESK.method.name}` ? DESK.read(run.inputs, this.base + run.at * 60000) : { status: "completed" } }),
    };
  }

  /* ---------------------------------------------------------- commands */
  /** A command, done as runx does it, and said in runx's words (`commands::execute`). */
  execute<K extends Tool>(tool: K, args: Args[K]): Executed {
    const a = args as Record<string, any>;
    if (tool === "loop_new") return this.make(a);
    if (tool === "skill_run") {
      const skill = this.skills().skills.find((entry) => entry.calls === a.skill && (!entry.workspace || entry.workspace === a.workspace));
      if (!skill || skill.package_digest !== a.package_digest || !skill.methods.some((method) => method.name === a.method)) throw new Refused("The selected skill changed.");
      const id = `run_ui_${a.submission}`;
      if (!this.runs.some((run) => run.id === id)) this.runs.push({
        id, loop: "", calls: `${skill.name}#${a.method}`, wake: this.now, due: null, at: this.now, end: this.now,
        secs: 0, outcome: "done", requests: [], rounds: 0, on: { trigger: "message", source: "you" }, usage: { inp: 0, out: 0, cached: 0 }, by: "person",
        ...(a.inputs ? { inputs: a.inputs } : {}),
      });
      this.seq++;
      return { at: this.at(), said: `started ${skill.name}#${a.method}`, run: id };
    }
    if (tool === "skill_install" || tool === "skill_remove") return this.install(tool, a);
    if (tool === "setup_apply") {
      const setup = args as Args["setup_apply"];
      const connector = setup.binding.connector;
      // A slot's connector, connected for the run that waits on it: runx's browser at a press, a keyed one by its key.
      if (setup.subject.kind === "run" && setup.uses?.some((use) => use.startsWith("search="))) {
        if (setup.action.kind === "open_secure_entry") return { said: "Enter your credential on the runx host", at: this.at(), connection: { status: "entry_opened" } };
        this.connected.add(connector);
        this.seq++;
        return { said: "Confirmed the connection", at: this.at(), connection: { status: "selected", instance: `fixture-${connector}` } };
      }
      if (setup.subject.kind !== "loop" || setup.subject.loop !== setupLoop || setup.subject.revision !== setupRevision) throw new Refused("The loop revision changed.");
      const authorization = { status: "pending", session_id: `fixture-${connector}`, authorization_url: "https://example.invalid/authorize" } as const;
      if (setup.action.kind === "begin_connect") {
        this.checkedAuthorization = false;
        return { said: "Finish authorizing the connection", at: this.at(), connection: authorization };
      }
      const choices = setupConnections.find((row) => row.kind === "connector" && row.readiness.connector === connector);
      if (choices?.kind !== "connector" || JSON.stringify(choices.readiness.setup?.uses) !== JSON.stringify(setup.uses)) throw new Refused("The connection uses changed.");
      if (setup.action.kind === "open_secure_entry" && connector === "mail" && setup.action.credential === "token") {
        return { said: "Enter your credential on the runx host", at: this.at(), connection: { status: "entry_opened" } };
      }
      if (connector === "mail") {
        if (setup.action.kind !== "bind_secret" || setup.action.credential !== "token" || setup.action.secret !== "mail-test") throw new Refused("Choose the stored secret reference.");
      } else if (setup.action.kind !== "finish_connect" || setup.action.session_id !== `fixture-${connector}`) {
        throw new Refused("The Connect session changed.");
      } else if (!this.checkedAuthorization) {
        this.checkedAuthorization = true;
        return { said: "Finish authorizing the connection", at: this.at(), connection: authorization };
      }
      this.connected.add(connector);
      this.seq++;
      return { said: "Confirmed the connection", at: this.at(), connection: { status: "selected", instance: `fixture-${connector}` } };
    }
    const loop = a.loop ? this.loopNamed(a.loop) : undefined;
    let said: string;
    // The conversation is there to be told before it's made: runx makes it with the first message.
    if (a.loop && !(tool === "loop_message" && a.loop === CONVERSATION) && (!loop || this.wsOf(loop.name) !== a.workspace)) throw new Refused(`no loop ${a.loop} in ${a.workspace}`);
    // As runx refuses them: the conversation isn't one of the person's loops.
    if (a.loop === CONVERSATION && ["loop_start", "loop_stop", "loop_run_now", "loop_run", "loop_remove"].includes(tool))
      throw new Refused(`${CONVERSATION} is Talk to runx, not one of your loops: it answers what you tell it, and runx starts it each time`);
    if (tool === "loop_run") {
      const id = "r" + hex(prng(loop!.name + a.method + this.runs.length));
      this.runs.push({ id, loop: loop!.name, calls: `${loop!.calls.split("#")[0]}#${a.method}`, method: a.method,
        wake: this.now, due: null, at: this.now, end: null, secs: 0, on: { trigger: "time", source: "you" }, by: "person",
        outcome: "running", requests: [], rounds: 0, usage: { inp: 0, out: 0, cached: 0 } });
      this.seq++;
      return { at: this.at(), said: `started ${loop!.name}'s ${a.method}`, run: id };
    }
    switch (tool) {
      // A run whose setup is connected now goes on: what it waited on is answered.
      case "setup_retry": {
        const run = this.runs.find((r) => r.id === a.run);
        const q = run?.requests.find((r) => !r.decided && `sha256:${r.digest}` === a.request_digest);
        if (!run || !q) throw new Refused(`${a.run} doesn't wait on a setup`);
        q.decided = { at: this.now, label: "Connected", entry: null };
        // Connected, the run goes on as runx takes it on: the conversation's turn makes its call and replies.
        const told = run.loop === CONVERSATION ? this.raw.messages.find((m) => m.loop === CONVERSATION && m.at === run.wake) : undefined;
        if (q.then && told) {
          told.reply = q.then.reply;
          Object.assign(run, { script: q.then.script, outcome: "done", end: this.now, secs: Math.round((this.now - run.at) * 60) });
        }
        this.settle();
        said = "took the run on";
        break;
      }
      case "answer": {
        const run = this.runs.find((r) => r.id === a.run);
        if (!run) throw new Refused(`no run ${a.run}`);
        const open = run.requests.filter((q) => !q.decided);
        const entries: [RawRequest, Record<string, any> | null][] = "close" in a.answers
          ? open.map((q) => [q, null])
          : Object.entries(a.answers.approvals as Record<string, Record<string, any>>).map(([address, entry]) => {
            const q = run.requests.find((r) => this.addressOf(r) === address);
            if (!q || q.decided) throw new Refused(`${address} doesn't wait on you`);
            if (`sha256:${q.digest}` !== entry.request_digest) throw new Refused(`${address} changed since you read it`);
            return [q, entry];
          });
        for (const [q, entry] of entries) {
          const asked = this.request(q);
          if (entry && asked.kind === "input") { const why = checkAnswer(asked.questions, entry.value); if (why) throw new Refused(`the answer to ${this.addressOf(q)} was refused: ${why}`); }
        }
        const words: string[] = [];
        for (const [q, entry] of entries) {
          const first = Object.values((entry?.value ?? {}) as Record<string, { option?: string; text?: string }>)[0];
          if (entry?.changes && !this.waitingRequest(q).waited.changes) throw new Refused(`${this.addressOf(q)} can't be asked to change: only a call a model made itself can be. Decline it, or edit it before approving`);
          const label = !entry ? "Stopped" : entry.changes ? "Asked for changes" : entry.approved === true ? q.options[0].label : entry.approved === false ? q.options.find((o) => o.id === "decline")?.label ?? "Declined"
            : q.what.type === "retry" ? q.options[0].label : first?.option ?? first?.text ?? q.options[0].label;
          q.decided = { at: this.now, label, ...(entry?.reason ? { reason: entry.reason } : {}), entry };
          if (entry?.approved === true && q.what.type === "memory") this.remember(q.what, entry.revise, q.digest);
          // Asked for changes, what made it makes it again in the same run, and it waits on the person again.
          if (entry?.changes) this.again(run, q, `I made it again as you asked: ${entry.changes}`);
          // runx keeps an answer, never a close: a run the person stopped has no mark of an answer.
          if (entry) words.push(saidOf(this.request(q), entry));
        }
        this.settle();
        const same = this.raw.decisions.find((d) => d.loop === run.loop && d.at === this.now && d.said === words[0]);
        if (words.length) { if (same) same.n += words.length; else this.raw.decisions.push({ loop: run.loop, at: this.now, said: words[0], n: words.length }); }
        said = `${"close" in a.answers ? "closed" : "answered"} a run of ${run.calls}${"close" in a.answers ? " where it stood" : ""}`;
        break;
      }
      case "loop_message": {
        // No loop here answers messages itself: the conversation takes each, about the loop it was said to.
        if (!String(a.text ?? "").trim()) throw new Refused("say something: the message is empty", "/text");
        const said_to = a.loop === CONVERSATION ? CONVERSATION : loop!.name, m = { loop: said_to, who: "you", text: String(a.text), at: this.now + this.raw.messages.filter((x) => x.at >= this.now).length / 600 };
        this.raw.messages.push(m); this.take(m);
        said = said_to === CONVERSATION ? "told runx" : `told runx, about ${said_to}`;
        break;
      }
      case "loop_run_now": {
        this.runs.push({ id: "r" + hex(prng(loop!.name + this.runs.length)), loop: loop!.name, calls: loop!.calls, wake: this.now, due: null, at: this.now, end: null, secs: 0,
          on: { trigger: "time", source: "you" }, by: "person", outcome: "running", requests: [], rounds: 1, usage: { inp: 0, out: 0, cached: 0 } });
        said = `request queued for ${loop!.name}`;
        break;
      }
      case "loop_stop": loop!.state = "stopped"; said = `stopped ${loop!.name}`; break;
      case "loop_edit": {
        const now = this.written(loop!);
        if (a.revision !== now.revision) throw new Refused(`${loop!.name}'s file changed since you read it: read it again`, "/revision");
        this.edit(loop!, a);
        // runx starts the conversation each time the person tells it something, and their own edit of it as their
        // message would: what it waits on in its inbox is taken.
        if (loop!.name === CONVERSATION && this.pendingControls.has(CONVERSATION)) {
          this.controls.set(CONVERSATION, this.pendingControls.get(CONVERSATION)!);
          this.pendingControls.delete(CONVERSATION);
          for (const m of this.raw.messages) if (m.loop === CONVERSATION && !this.runs.some((run) => run.loop === CONVERSATION && run.wake === m.at)) this.take(m);
        }
        said = `edited ${loop!.name}`;
        break;
      }
      case "loop_remove": {
        const revision = loop!.name === setupLoop ? setupRevision : this.written(loop!).revision;
        if (a.expected_revision && a.expected_revision !== revision) throw new Refused("The written loop changed. Check setup before removing it.");
        if (a.draft_only && loop!.state !== "new") throw new Refused("Discard only removes an unstarted draft.");
        this.raw.loops = this.raw.loops.filter((other) => other !== loop);
        this.sched = this.sched.filter((entry) => entry.loop !== loop!.name);
        said = `removed ${loop!.name}; its record stays`;
        break;
      }
      case "setup_inspect": case "loop_start": case "loop_retry": case "loop_skip":
        if (tool === "setup_inspect" || tool === "loop_start") {
          const setup = loop!.name === setupLoop ? setupConnections.filter((r) => r.kind === "connector" && !this.connected.has(r.readiness.connector ?? "")) : [];
          const revision = loop!.name === setupLoop ? setupRevision : this.written(loop!).revision;
          if (tool === "loop_start" && a.expected_revision && a.expected_revision !== revision)
            throw new Refused("The written loop changed. Check setup again before starting.");
          if (setup.length || tool === "setup_inspect") return { said: "Checked loop setup", at: this.at(), setup, setup_revision: revision };
          const saved = this.pendingControls.get(loop!.name);
          if (saved) this.controls.set(loop!.name, saved);
          this.pendingControls.delete(loop!.name);
        }
        loop!.state = "running";
        said = tool === "loop_start" ? `started ${loop!.name}` : tool === "loop_retry" ? `${loop!.name} tries its batch again` : `${loop!.name} moved past its failed batch`;
        break;
      case "proposal_accept": case "proposal_decline": {
        const proposal = this.proposals().find((p) => p.proposal.id === a.proposal);
        const q = this.raw.requests.find((r) => r.id === a.proposal && !r.decided);
        if (!q || !proposal) throw new Refused(`no proposal ${a.proposal} waits on you`);
        const proposed = proposal.proposal.proposal;
        // A change is to the loop it names, else to the loop that proposed it.
        const changes = proposed.kind === "change" ? this.loopNamed(proposed.loop ?? loop!.name) : undefined;
        if (tool === "proposal_accept" && proposed.kind === "change" && changes) this.edit(changes, proposed);
        // A new loop is made as the person's own file would make it: written, not started.
        if (tool === "proposal_accept" && proposed.kind === "new_loop") this.make({ workspace: proposal.workspace, loop: proposed.name, calls: proposed.calls, brief: proposed.brief, inputs: proposed.inputs, on: proposed.on });
        // A start or a removal is the person's own, of the loop it names.
        const acted = proposed.kind === "start" || proposed.kind === "remove" ? this.loopNamed(proposed.loop) : undefined;
        if (tool === "proposal_accept" && proposed.kind === "start" && acted) acted.state = "running";
        if (tool === "proposal_accept" && proposed.kind === "remove" && acted) {
          this.kept.set(acted.name, actsOn(acted));
          this.raw.loops = this.raw.loops.filter((other) => other !== acted);
          this.sched = this.sched.filter((entry) => entry.loop !== acted.name);
        }
        said = proposed.kind === "new_loop" ? (tool === "proposal_accept" ? `made ${proposed.name}, not started` : `declined the new loop ${proposed.name}`)
          : proposed.kind === "start" ? (tool === "proposal_accept" ? `started ${proposed.loop} as ${proposal.loop}'s run proposed` : `declined starting ${proposed.loop}: it stays as it is`)
          : proposed.kind === "remove" ? (tool === "proposal_accept" ? `removed ${proposed.loop} as ${proposal.loop}'s run proposed; its record stays` : `declined removing ${proposed.loop}: it stays`)
          : tool === "proposal_accept" ? `changed ${changes?.name} as proposed` : `declined the change to ${changes?.name}`;
        // Changes asked of a change or a new loop answer it so, and go back to what made it, which proposes it again.
        const asks = tool === "proposal_decline" && typeof a.changes === "string" && a.changes.trim() ? a.changes.trim() : undefined;
        if (asks && proposed.kind !== "change" && proposed.kind !== "new_loop") throw new Refused("only a proposed change or a new loop can be asked to change: accept or decline this one");
        if (asks) {
          // The answer and the message to what made it land together: the person's words go where the proposing
          // loop's messages go, and its turn proposes it again.
          const to = proposal.loop === CONVERSATION ? CONVERSATION : proposal.loop, m = { loop: to, who: "you", text: asks, at: this.now + this.raw.messages.filter((x) => x.at >= this.now).length / 600 };
          this.raw.messages.push(m); this.take(m);
          said = proposed.kind === "new_loop" ? `asked runx to propose the new loop ${proposed.name} again, changed as you said` : `asked runx to propose ${proposal.loop}'s change again, changed as you said`;
          // The turn the words started proposes it again, as a new proposal.
          const turn = this.runs.filter((r) => r.loop === to).at(-1);
          if (turn) this.again(turn, q, `I proposed it again as you asked: ${asks}`);
        }
        q.decided = { at: this.now, label: tool === "proposal_accept" ? q.options[0].label : asks ? "Asked for changes" : "Declined", ...(asks ? { reason: asks } : {}), entry: { approved: tool === "proposal_accept", ...(a.why ? { reason: a.why } : {}), ...(asks ? { changes: asks } : {}) } };
        this.raw.decisions.push({ loop: loop!.name, at: this.now, said: tool === "proposal_accept" ? "accepted" : asks ? "changes asked" : "declined", n: 1 });
        break;
      }
      case "seen": this.raw.seen_through = this.minutes(a.through); said = `seen through ${a.through}`; break;
      case "run_close": {
        // A run still at work is sealed where it stands: a turn of the conversation, stopped, ends with no reply.
        const live = this.runs.find((run) => run.id === a.run && run.end == null && run.outcome === "running");
        if (live) { Object.assign(live, { outcome: "closed", end: this.now }); said = `stopped a run of ${live.calls}`; break; }
        const was = (this.raw.stranded ?? []).find((s) => s.run === a.run);
        if (!was) throw new Refused(`no open run ${a.run}`, "/run");
        this.raw.stranded = this.raw.stranded!.filter((s) => s !== was);
        said = `closed a run of ${was.calls} where it stood`;
        break;
      }
      default: throw new Refused(`runx has no command ${tool}`);
    }
    this.seq++;
    return { said, at: this.at() };
  }
}

/** The fixtures as a Source: reads fold the world, commands change it, and
    every command moves every view. */
/** `takes` is how long a read or a command is on its way there and back, in milliseconds: a runx reached over its relay
    answers in a moment, never at once, and what a screen shows meanwhile is drawn only when there's a meanwhile. */
export function fixtureSource(key: string, today?: Date, takes = 0): Source & { world: World } {
  const world = new World(key, today);
  const watchers = new Map<string, Set<() => void>>();
  return {
    kind: "fixtures",
    world,
    async read<T>(address: string): Promise<readonly T[]> {
      if (takes) await new Promise((arrived) => setTimeout(arrived, takes));
      const url = new URL(address.replace(/^runx:\/\//, "http://runx/"));
      const [kind, ...rest] = url.pathname.split("/").filter(Boolean).map(decodeURIComponent);
      const view = url.host !== "runx" ? null
        : kind === "today" ? world.today()
        : kind === "loops" && rest.length === 0 ? world.loops()
        : kind === "loops" && rest.length === 2 ? world.loop(rest[0], rest[1])
        : kind === "runs" && rest.length === 2 ? world.run(rest[1])
        : kind === "runs" && rest.length === 3 && rest[2] === "browser" ? { schema: "runx.browser_view.v1", run: rest[1], live: false }
        : kind === "schedule" ? world.schedule_(url.searchParams.get("from")!, url.searchParams.get("until")!)
        : kind === "settings" ? world.settings()
        : kind === "skills" ? world.skills()
        : kind === "views" && rest.length >= 2 ? world.view(rest[0], rest.slice(1).join("/"))
        : kind === "connectors" ? world.connectors()
        : kind === "memory" ? world.memory()
        : kind === "registry" ? world.registry(url.searchParams.get("q") ?? "", url.searchParams.get("cursor") ?? undefined)
        : null;
      if (!view) throw new Refused(`nothing at ${address}`);
      return structuredClone(Array.isArray(view) ? view : [view]) as T[];
    },
    async tools() { return TOOLS; },
    async call(tool, args) {
      if (takes) await new Promise((arrived) => setTimeout(arrived, takes));
      const executed = world.execute(tool, args);
      for (const set of watchers.values()) for (const moved of set) queueMicrotask(moved);
      return executed;
    },
    watch(address, moved) {
      if (!watchers.has(address)) watchers.set(address, new Set());
      watchers.get(address)!.add(moved);
      return () => { watchers.get(address)?.delete(moved); };
    },
  };
}

export const situations = { order: SITUATIONS.order, labels: SITUATIONS.labels };
