import { signal } from "@preact/signals";
import { render } from "preact-render-to-string";
import { describe, expect, it, vi } from "vitest";

import { HERE, WORKSPACE, fixtureSource, situations } from "./fixtures/world.js";
import { fixtureTeller } from "./fixtures/notify.js";
import { createNotify } from "./notify/teller.js";
import { noPush } from "./notify/push.js";
import { uri, type LoopsView, type SettingsView, type SkillsView } from "./runx/views.js";
import { AppRoot } from "./shell/App.js";
import { createClock, createCommands, createDay, type App } from "./store/app.js";
import { memoryCache, type Cached } from "./store/cache.js";
import { createUi } from "./store/ui.js";
import { createViewStore } from "./store/views.js";
import { monthAt } from "./ui/schedule.js";
import { skillHref } from "./ui/runs.js";

const TODAY = new Date(2026, 10, 19, 12);

/** The app on a fixture, at an address, with every view its screens lean on already kept, as a load paints from the cache. */
async function drawn(key: string, hash: string, beforeSkillRun = false, chosen: (ui: ReturnType<typeof createUi>) => void = () => {}, more: readonly string[] = [], holdConversation = false) {
  const source = fixtureSource(key, TODAY), world = source.world;
  const run = world.today().waiting[0]?.run ?? world.schedule_(world.iso(-27 * 1440), world.iso(1440)).lanes.flatMap((lane) => lane.wakes).at(-1)?.run;
  const addresses = [uri.today(), uri.loops(), uri.skills(), uri.memory(), uri.settings(), uri.registry(""), ...(world.raw.loops.length ? [uri.loop(WORKSPACE, world.raw.loops[0].name)] : []), ...(run ? [uri.run(WORKSPACE, run)] : []), ...more];
  const kept = new Map<string, Cached>();
  for (const address of addresses) kept.set(address, { docs: await source.read(address), read: Date.now() });
  if (holdConversation) {
    const docs = await source.read<LoopsView>(uri.loops());
    kept.set(uri.loops(), { docs: docs.map((doc) => ({ ...doc, conversation: { ...doc.conversation, can: [] } })), read: Date.now() });
  }
  if (beforeSkillRun) {
    const [view] = await source.read<SkillsView>(uri.skills());
    const skills = view.skills.map(({ package_digest: _digest, default_method: _default, methods, ...skill }) => ({
      ...skill,
      methods: methods.map(({ step_outputs: _outputs, input_schema: _schema, ...method }) => method),
    }));
    kept.set(uri.skills(), { docs: [{ ...view, skills }], read: Date.now() });
  }
  const views = createViewStore({ source, cache: memoryCache(), scope: "test", kept }), ui = createUi(hash);
  chosen(ui);
  const tools = signal(new Map((await source.tools()).filter((tool) => !beforeSkillRun || tool.name !== "skill_run").map((tool) => [tool.name, tool.inputSchema])));
  const notify = createNotify(fixtureTeller(source, HERE));
  await notify.read();
  const clock = createClock(views, true), now = clock.now;
  const app: App = { draftScope: "screens-test", source, views, ui, commands: createCommands(source, views, ui), ...clock, day: createDay(now, true), push: noPush(), notify, tools, here: HERE };
  return { html: render(<AppRoot app={app} />), world, run };
}

it("keeps the Talk thread visible while the conversation refuses new messages", async () => {
  const { html } = await drawn("mixed", "#talk", false, undefined, [monthAt(TODAY.getTime())], true);
  expect(html).toContain("This conversation cannot receive new messages");
  expect(html).toContain('aria-label="Stop the run answering"');
  expect(html).toContain("Meridian already has an active conversation.");
  expect(html).not.toContain('class="c-text"');
});

describe.each(situations.order)("every screen of the %s fixture", (key) => {
  it("draws Today, Loops, Skills and the registry, Memory and Settings from the views", async () => {
    const today = await drawn(key, "#today");
    expect(today.html).toContain('class="tally"');
    expect(today.html).toContain("Talk to runx");
    // What waits heads Today's list with the person's history a press beside it: no decision is listed among what waits.
    if (today.html.includes('class="work"')) expect(today.html).toContain(">History</button>");
    expect(today.html).not.toContain("Decided today");
    const loops = await drawn(key, "#loops");
    expect(loops.html).toContain("New loop");
    for (const loop of loops.world.raw.loops) expect(loops.html).toContain(`>${loop.name}<`);
    // Skills lists what's installed under its search, the first open beside the list; the registry is a tab beside it.
    const library = await drawn(key, "#skills");
    expect(library.html).toContain('aria-label="Search skills"');
    expect(library.html).toContain('aria-label="Comes with runx"');
    expect(library.html).toContain('aria-label="Methods"');
    const skill = library.world.skills().skills.at(-1);
    if (skill) {
      const detail = (await drawn(key, skillHref(skill.package))).html;
      expect(detail).toContain(`<h2 class="nm">${skill.name}</h2>`);
      expect(detail).toContain(`<code>${skill.methods[0].name}</code>`);
    }
    const registry = (await drawn(key, "#skills", false, (ui) => { ui.skills.tab.value = "registry"; })).html;
    expect(registry).toContain('aria-label="Search the registry"');
    expect(registry).toContain("Agent Inbox");
    expect(registry).toContain("Install in ");
    expect((await drawn(key, "#memory")).html).toContain("As a turn reads it");
    const settings = (await drawn(key, "#settings")).html;
    expect(settings).toContain("Notifications");
    expect(settings).toContain("Something waits on me");
    expect(settings).toContain("Comes with signing in to runx");
  });

  it("draws a loop and a run, each from its own view", async () => {
    const { world, run } = await drawn(key, "#today");
    if (!world.raw.loops.length || !run) return;
    const loop = world.raw.loops[0].name;
    expect((await drawn(key, `#loop/${WORKSPACE}/${loop}`)).html).toContain(`<h1>${loop}</h1>`);
    expect((await drawn(key, `#run/${WORKSPACE}/${run}`)).html).toContain('class="rounds"');
  });
});

it("draws a run's result by its parts, never as its JSON", async () => {
  const { world } = await drawn("mixed", "#today");
  const sealed = world.schedule_(world.iso(-27 * 1440), world.iso(1440)).lanes.find((lane) => lane.name === "reflect")!.wakes.find((wake) => wake.ended?.ending.outcome === "completed")!;
  const { html } = await drawn("mixed", `#run/${WORKSPACE}/${sealed.run}`, false, undefined, [uri.run(WORKSPACE, sealed.run)]);
  const result = html.slice(html.indexOf('aria-label="Result"'), html.indexOf('class="rounds"'));
  // Its lists are sections of rows, each led by what it says; an item it holds under a name is a row that opens.
  for (const part of ["Findings", "Proposals", "Recommendations"]) expect(result).toContain(`<span>${part}</span>`);
  expect(result).toContain("<b>Window</b>");
  expect(result).toContain("Open outreach drafts with a fact about the company");
  expect(result).toContain("<em>Change</em>Run <code>deps-audit</code> once a week instead of each night.");
  expect(result).toContain("Nothing in Unread");
  expect(result).not.toContain("<pre");
});

it("draws skills from runx builds that did not report method outputs", async () => {
  const { html: library, world } = await drawn("mixed", "#skills", true);
  const skill = world.skills().skills.find((entry) => entry.template)!;
  expect(library).toContain('aria-label="Search skills"');
  expect(library).toContain(skill.name);
  const { html: detail } = await drawn("mixed", skillHref(skill.package), true);
  expect(detail).toContain('aria-label="Methods"');
  expect(detail).toContain(skill.methods[0].name);
  // With neither a run nor a loop to offer, a skill's page draws no buttons.
  expect(detail).not.toContain('class="skacts"');
});

describe("a view runx refuses", () => {
  it("is said on the screen that stands on it, in runx's words, never left blank", async () => {
    const gone = "run_skills-daily-brief_01a1fb122901a3455e7fc9cb";
    const refused = ["runx://today", "runx://loops", "runx://skills", "runx://memory", "runx://settings", uri.run(WORKSPACE, gone)];
    const fixtures = fixtureSource("mixed", TODAY);
    const source = { ...fixtures, read: async (address: string) => {
      if (refused.some((view) => address.split("?")[0] === view)) throw new Error(`runx couldn't read ${address.split("?")[0]}: its store is locked by another runx`);
      return fixtures.read(address);
    } } as typeof fixtures;
    const views = createViewStore({ source, cache: memoryCache(), scope: "test" });
    const clock = createClock(views, true), day = createDay(clock.now, true);
    const addresses = [day.value, ...refused.slice(1)], held = addresses.map((address) => views.hold(address));
    await vi.waitFor(() => expect(addresses.every((address) => views.view(address).error.value)).toBe(true));
    const html = (hash: string) => {
      const ui = createUi(hash), tools = signal(new Map());
      const app: App = { draftScope: "screens-test", source, views, ui, commands: createCommands(source, views, ui), ...clock, day, push: noPush(), notify: createNotify(fixtureTeller(source, HERE)), tools, here: HERE };
      return render(<AppRoot app={app} />);
    };
    for (const [hash, view] of [["#today", "runx://today"], ["#loops", "runx://loops"], ["#skills", "runx://skills"], ["#memory", "runx://memory"], ["#settings", "runx://settings"], [`#run/${WORKSPACE}/${gone}`, uri.run(WORKSPACE, gone)]] as const)
      expect(html(hash), hash).toContain(`read ${view}: its store is locked by another runx`);
    // A run unread is titled as a run: its id is runx's, never a heading.
    expect(html(`#run/${WORKSPACE}/${gone}`)).toContain("<h1>Run</h1>");
    for (const let_go of held) let_go();
  });
});

describe("runx in sim mode", () => {
  it("takes runx's simulated time as now, and says so in Settings and beside runx's name", async () => {
    const fixtures = fixtureSource("mixed", TODAY), at = "2026-11-23T09:00:00.000Z";
    const settings = (await fixtures.read<SettingsView>(uri.settings()))[0];
    const sim = { ...settings, runx: { ...settings.runx, sim: { at, holding: true } } };
    const kept = new Map<string, Cached>([[uri.settings(), { docs: [sim], read: Date.now() }]]);
    const views = createViewStore({ source: fixtures, cache: memoryCache(), scope: "test", kept });
    const clock = createClock(views, false), now = clock.now;
    expect(now.value).toBe(Date.parse(at));
    const ui = createUi("#settings");
    const app: App = { draftScope: "screens-test", source: fixtures, views, ui, commands: createCommands(fixtures, views, ui), ...clock, day: createDay(now, false), push: noPush(), notify: createNotify(fixtureTeller(fixtures, HERE)), tools: signal(new Map()), here: HERE };
    const html = render(<AppRoot app={app} />);
    expect(html).toContain("Simulated time");
    expect(html).toContain("holding for what waits on you");
    expect(html).toContain("sim · ");
  });
});

describe("the way to runx, down", () => {
  it("is said over every screen, why and since when, with what was last read still drawn under it", async () => {
    for (const hash of ["#today", "#loops", "#settings"]) {
      const { html: up } = await drawn("mixed", hash);
      expect(up).not.toContain('class="down"');
    }
    const fixtures = fixtureSource("mixed", TODAY);
    const kept = new Map<string, Cached>();
    for (const address of [uri.today(), uri.loops(), uri.settings()]) kept.set(address, { docs: await fixtures.read(address), read: Date.now() });
    const views = createViewStore({ source: fixtures, cache: memoryCache(), scope: "test", kept }), ui = createUi("#today");
    ui.link.value = { ok: false, why: "unreachable", said: "the relay can't be reached", since: Date.parse("2026-11-19T11:50:00Z") };
    const clock = createClock(views, true), now = clock.now;
    const app: App = { draftScope: "screens-test", source: fixtures, views, ui, commands: createCommands(fixtures, views, ui), ...clock, day: createDay(now, true), push: noPush(), notify: createNotify(fixtureTeller(fixtures, HERE)), tools: signal(new Map()), here: HERE };
    const html = render(<AppRoot app={app} />);
    expect(html).toContain('class="down"');
    expect(html).toMatch(/runx can(&#39;|&#x27;|')t be reached/);
    expect(html).toContain("since ");
    expect(html).toContain("showing what it last said");
    expect(html).toContain('class="tally"');
  });
});
