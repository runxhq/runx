import { decidedItems, decidedOf, decidedText, todayItems } from "../screens/today/requests.js";
import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";

import Ajv2020 from "ajv/dist/2020.js";
import { describe, expect, it } from "vitest";

import type { FileTrigger } from "../runx/source.js";
import type { LoopView, LoopsView, MemoryView, RegistryView, RunView, ScheduleView, SkillsView, TodayView } from "../runx/views.js";
import { WORKSPACE, World, fixtureSource, situations } from "./world.js";

/* The fixtures are runx's views, exactly: each validates against OSS's own
   schema, less only the fields agreed with OSS and not yet in it (views.ts). */
const schemas = path.resolve(import.meta.dirname, "../../../../schemas");
const ajv = new Ajv2020({ strict: false, validateFormats: false, allErrors: true });
for (const file of readdirSync(schemas).filter((name) => name.endsWith(".json"))) ajv.addSchema(JSON.parse(readFileSync(path.join(schemas, file), "utf8")));
const valid = (id: string, view: unknown) => {
  const check = ajv.getSchema(`https://schemas.runx.ai/runx/${id}/v1.json`)!;
  expect(check(view), JSON.stringify(check.errors?.slice(0, 3))).toBe(true);
};

/** Drops the agreed fields, each at its one place. */
function unagreed<T>(view: T, kind: "loops" | "loop" | "today" | "run" | "settings"): T {
  const copy = structuredClone(view) as any;
  if (kind === "today") for (const run of copy.waiting) for (const request of run.requests) delete request.limits;
  // Proposed (§7, edge 27): the connector that served a slot's call.
  if (kind === "run") for (const step of copy.steps) for (const call of [...(step.calls ?? []), ...(step.rounds ?? []).flatMap((round: { calls: unknown[] }) => round.calls)]) delete (call as { served?: unknown }).served;
  return copy;
}

const TODAY = new Date(2026, 10, 19, 12);

describe.each(situations.order)("the %s fixture", (key) => {
  const world = new World(key, TODAY);

  it("serves today, loops and each loop as runx's views", () => {
    valid("today", unagreed(world.today(), "today"));
    for (const view of world.loops()) {
      valid("loops", unagreed(view, "loops"));
      for (const loop of view.loops) valid("loop", unagreed(world.loop(view.workspace, loop.name), "loop"));
    }
    valid("settings", unagreed(world.settings(), "settings"));
    valid("skills", world.skills());
    valid("connectors", world.connectors());
    valid("memory", world.memory());
    valid("registry", world.registry(""));
  });

  it("serves the schedule over a day and four weeks, and every run its lanes name", () => {
    const day = world.schedule_(world.iso(0), world.iso(1440));
    valid("schedule", day);
    const month = world.schedule_(world.iso(-27 * 1440), world.iso(1440));
    valid("schedule", month);
    for (const lane of month.lanes) for (const wake of lane.wakes.slice(-3)) valid("run", unagreed(world.run(wake.run), "run"));
    for (const run of world.today().waiting) valid("run", unagreed(world.run(run.run), "run"));
  });
});

describe("the fixtures as runx", () => {
  it("answers a run's requests, and the next read shows them answered", async () => {
    const source = fixtureSource("mixed", TODAY);
    const today = (await source.read<TodayView>("runx://today"))[0];
    const outreach = today.waiting.find((run) => run.loop === "outreach")!;
    expect(outreach.requests).toHaveLength(4);
    const moved: string[] = [];
    source.watch("runx://today", () => moved.push("today"));

    const executed = await source.call("answer", { workspace: WORKSPACE, run: outreach.run, answers: { approvals: Object.fromEntries(outreach.requests.map((q) => [q.waited.address, { request_digest: q.waited.request_digest, approved: true }])) } });
    await Promise.resolve();

    // Said as runx says it: the run by the method it calls, never by its id.
    expect(executed).toMatchObject({ said: `answered a run of ${outreach.skill}#${outreach.method}`, at: { [WORKSPACE]: today.at[WORKSPACE] + 1 } });
    expect(moved).toEqual(["today"]);
    const after = (await source.read<TodayView>("runx://today"))[0];
    expect(after.waiting.some((run) => run.run === outreach.run)).toBe(false);
    expect(after.tally.waiting).toBe(today.tally.waiting - 4);
    // What the person decided stays in their day: each request as it was asked, and what they said.
    const decided = after.decided.flatMap((d) => (d.what.kind === "answer" && d.what.run === outreach.run ? [d.what] : []));
    expect(decided.map((what) => what.waited.address).sort()).toEqual(outreach.requests.map((q) => q.waited.address).sort());
    expect(decided.every((what) => what.said === "approved" && what.waited.request.kind === "approval")).toBe(true);
    // They leave Today's list for the person's history, each saying what was said and how its run stands.
    expect(todayItems(after).some((item) => item.type === "decided")).toBe(false);
    const history = decidedItems(after.decided);
    expect(history.filter((item) => item.d.what.kind === "answer" && item.d.what.run === outreach.run).map((item) => decidedText(item.d)[1])).toEqual(Array(4).fill("Approved · running"));
    // A pick on the run's requests follows them there.
    expect(decidedOf(history, `g:${outreach.run}`)?.d.what).toMatchObject({ kind: "answer", run: outreach.run });
    const schedule = (await source.read<ScheduleView>(`runx://schedule?from=${source.world.iso(0)}&until=${source.world.iso(1440)}`))[0];
    expect(schedule.lanes.find((lane) => lane.name === "outreach")!.answers!.filter((a) => a.said === "approved")).toHaveLength(8);
  });

  it("refuses an answer to a request that changed since it was read", async () => {
    const source = fixtureSource("mixed", TODAY);
    const run = ((await source.read<TodayView>("runx://today"))[0]).waiting[0];
    await expect(source.call("answer", { workspace: WORKSPACE, run: run.run, answers: { approvals: { [run.requests[0].waited.address]: { request_digest: "sha256:stale", approved: true } } } }))
      .rejects.toThrow("changed since you read it");
  });

  it("stops and starts a loop, accepts a change into its file, and makes a proposed loop", async () => {
    const source = fixtureSource("mixed", TODAY);
    await source.call("loop_stop", { workspace: WORKSPACE, loop: "issues" });
    const loops = (await source.read<LoopsView>("runx://loops"))[0];
    expect(loops.loops.find((loop) => loop.name === "issues")).toMatchObject({ state: "stopped", can: expect.arrayContaining(["start"]) });

    const proposals = ((await source.read<TodayView>("runx://today"))[0]).proposals;
    const change = proposals.find((p) => p.proposal.proposal.kind === "change")!, made = proposals.find((p) => p.proposal.proposal.kind === "new_loop")!;
    // A change one loop's run proposes for another is kept by the loop that proposed it, naming the loop it changes.
    expect(change).toMatchObject({ loop: "reflect", proposal: { proposal: { loop: "outreach" } } });
    await source.call("proposal_accept", { workspace: WORKSPACE, loop: change.loop, proposal: change.proposal.id });
    const loop = (await source.read<LoopView>(`runx://loops/${WORKSPACE}/outreach`))[0];
    expect(loop.file!.brief).toContain("Open with one fact about their company");
    expect(loop.file!.inputs).toMatchObject({ max_per_wake: 4 });

    expect(made.proposal.wakes_on).toEqual(["at 07:00 on mon in Australia/Hobart"]);
    await source.call("proposal_accept", { workspace: WORKSPACE, loop: made.loop, proposal: made.proposal.id });
    const after = (await source.read<LoopsView>("runx://loops"))[0];
    expect(after.loops.find((l) => l.name === "lead-refresh")).toMatchObject({ state: "new", calls: "lead-enrichment#enrich" });
    const day = (await source.read<TodayView>("runx://today"))[0];
    // What stays is the conversation's, told about support.
    expect(day.proposals).toMatchObject([{ loop: "runx", proposal: { proposal: { kind: "change", loop: "support" } } }]);
    expect(day.decided.map((d) => decidedText(d)).sort()).toEqual([["Change outreach", "Accepted"], ["New loop lead-refresh", "Made the loop"]]);
  });

  it("keeps a run the person stopped in their history, where a pick on its request follows", async () => {
    const source = fixtureSource("trouble", TODAY);
    const today = (await source.read<TodayView>("runx://today"))[0];
    const run = today.waiting.find((w) => w.requests.some((q) => q.waited.request.kind === "retry"))!;
    await source.call("answer", { workspace: WORKSPACE, run: run.run, answers: { close: { outcome: "declined" } } });
    const history = decidedItems(((await source.read<TodayView>("runx://today"))[0]).decided);
    const stopped = decidedOf(history, `q:${run.run}/${run.requests[0].waited.address}`)!;
    expect(stopped.d.what).toMatchObject({ kind: "close", run: run.run, outcome: "declined" });
    expect(decidedText(stopped.d)).toEqual([`${run.skill}#${run.method}`, "Stopped the run"]);
  });

  it("keeps the person's words once they confirm them, as the line they revised", async () => {
    const source = fixtureSource("mixed", TODAY);
    const reflect = ((await source.read<TodayView>("runx://today"))[0]).waiting.find((run) => run.loop === "reflect")!;
    const q = reflect.requests[0];
    await source.call("answer", { workspace: WORKSPACE, run: reflect.run, answers: { approvals: { [q.waited.address]: { request_digest: q.waited.request_digest, approved: true, revise: { title: "Never say how many forwarders use Quaywise." } } } } });

    const memory = (await source.read<MemoryView>("runx://memory"))[0];
    expect(memory.entries[0]).toMatchObject({ kind: "said", level: "brand", workspace: WORKSPACE, name: "quaywise", purpose: "mandate",
      line: "Never say how many forwarders use Quaywise.", text: "don't mention how many forwarders we work with, it reads as a boast", version: 1, handle: expect.stringMatching(/^memory:said:brand:ws_7c21e0a94f3b8d6c1e5a2f907b4d3c18:quaywise#[0-9a-f]{64}@1$/) });
    expect(memory.entries.find((e) => e.disabled)).toMatchObject({ version: 2, handle: expect.stringMatching(/@3$/) });
    valid("memory", memory);
  });

  it("draws a run's rounds with what each sent, and the request that waits", async () => {
    const source = fixtureSource("mixed", TODAY);
    const outreach = ((await source.read<TodayView>("runx://today"))[0]).waiting.find((run) => run.loop === "outreach")!;
    const run = (await source.read<RunView>(`runx://runs/${WORKSPACE}/${outreach.run}`))[0];
    expect(run.run.state).toBe("paused");
    expect(run.waiting).toHaveLength(4);
    expect(run.findings?.map((f) => f.kind)).toEqual(["repeated", "one_read"]);
    expect(run.steps.flatMap((step) => step.rounds ?? []).every((round) => round.model_calls[0]?.sent)).toBe(true);
  });
});

describe("a person's loops, made, edited and removed", () => {
  it("makes a loop from a skill's method, not started until it's started, and serves its file as written", async () => {
    const source = fixtureSource("fresh", TODAY);
    const on: FileTrigger[] = [{ at: "08:00", days: ["mon", "fri"], tz: "Australia/Hobart" }, { every: "2h" }];
    await expect(source.call("loop_new", { workspace: WORKSPACE, loop: "Bad Name", calls: "runx/web-fetch#fetch", brief: "x", on })).rejects.toThrow("isn't a loop's name");
    await expect(source.call("loop_new", { workspace: WORKSPACE, loop: "watch", calls: "runx/web-fetch#fetch", brief: "x", on })).rejects.toThrow("needs url");

    await source.call("loop_new", { workspace: WORKSPACE, loop: "watch", calls: "runx/web-fetch#fetch", brief: "Fetch the status page.", inputs: { url: "https://status.example", hosts: ["status.example"] }, on });
    const loop = (await source.read<LoopView>(`runx://loops/${WORKSPACE}/watch`))[0];
    expect(loop.summary).toMatchObject({ state: "new", can: expect.arrayContaining(["start"]) });
    expect(loop.written).toMatchObject({ calls: "runx/web-fetch#fetch", brief: "Fetch the status page.", inputs: { url: "https://status.example", hosts: ["status.example"] }, on });
    valid("loop", unagreed(loop, "loop"));
    await expect(source.call("loop_new", { workspace: WORKSPACE, loop: "watch", calls: "runx/web-fetch#fetch", brief: "x", inputs: { url: "u" }, on })).rejects.toThrow("already");

    await source.call("loop_start", { workspace: WORKSPACE, loop: "watch" });
    expect((await source.read<LoopsView>("runx://loops"))[0].loops.find((l) => l.name === "watch")).toMatchObject({ state: "running", next_wake: expect.any(String) });
  });

  it("edits a loop's file at the revision read, refuses a stale one, and removes it, its runs kept", async () => {
    const source = fixtureSource("mixed", TODAY);
    const read = async () => (await source.read<LoopView>(`runx://loops/${WORKSPACE}/outreach`))[0];
    const before = await read();
    const edited = await source.call("loop_edit", { workspace: WORKSPACE, loop: "outreach", revision: before.written!.revision, brief: "Shorter.", on: [{ every: "1d" }] });
    expect(edited.said).toBe("edited outreach");
    const after = await read();
    expect(after.written).toMatchObject({ brief: "Shorter.", on: [{ every: "1d" }], inputs: before.written!.inputs });
    await expect(source.call("loop_edit", { workspace: WORKSPACE, loop: "outreach", revision: before.written!.revision, brief: "again" })).rejects.toThrow("changed since you read it");

    const run = (await source.read<TodayView>("runx://today"))[0].waiting.find((w) => w.loop === "outreach")!.run;
    await source.call("loop_remove", { workspace: WORKSPACE, loop: "outreach" });
    expect((await source.read<LoopsView>("runx://loops"))[0].loops.some((l) => l.name === "outreach")).toBe(false);
    expect((await source.read<RunView>(`runx://runs/${WORKSPACE}/${run}`))[0].run.run_id).toBe(run);
  });
});

describe("the registry, searched and installed from", () => {
  it("searches by words, a page at a time, says where each is installed, and installs and removes as runx says", async () => {
    const source = fixtureSource("mixed", TODAY);
    const page = async (q: string) => (await source.read<RegistryView>(`runx://registry?q=${encodeURIComponent(q)}`))[0];
    expect((await page("agent inbox")).skills.map((s) => s.package)).toEqual(["ausca/agent-inbox"]);
    expect((await page("")).skills.find((s) => s.package === "harborworks/stripe-reconcile")?.installed).toEqual([{ workspace: WORKSPACE, version: "0.3.1" }]);

    expect((await source.call("skill_install", { workspace: WORKSPACE, skill: "ausca/agent-inbox" })).said).toBe("installed ausca/agent-inbox 0.4.2, which the registry vouches for as verified");
    expect((await page("agent inbox")).skills[0].installed).toEqual([{ workspace: WORKSPACE, version: "0.4.2" }]);
    expect((await source.read<SkillsView>("runx://skills"))[0].skills.some((s) => s.package === "ausca/agent-inbox" && s.workspace === WORKSPACE)).toBe(true);
    await expect(source.call("skill_install", { workspace: WORKSPACE, skill: "openfreight/dock-schedule" })).rejects.toThrow("isn't a publisher this runx trusts");
    await expect(source.call("skill_remove", { workspace: WORKSPACE, skill: "harborworks/stripe-reconcile" })).resolves.toMatchObject({ said: "removed harborworks/stripe-reconcile 0.3.1" });
    expect((await source.call("skill_remove", { workspace: WORKSPACE, skill: "ausca/agent-inbox" })).said).toBe("removed ausca/agent-inbox 0.4.2");
  });
});
