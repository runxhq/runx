import { describe, expect, it } from "vitest";

import { groundedRecommendations, observationPlan, observe, patternsOf, reviewContext, signatureOf, stillObserved } from "../skills/reflect/reflect.mjs";

/** A reflection's calls, answered as runx would: a digest of what it's
 * given, and memory's observe keeping each write under its subject, its
 * version counted, or saying a subject the person disabled stays so. */
function calls(disabled = new Set<string>()) {
  const versions = new Map<string, number>();
  const writes: Array<Record<string, unknown>> = [];
  const ctx = {
    async tool(name: string, { value }: { value: unknown }) {
      expect(name).toBe("data.digest");
      const text = JSON.stringify(value);
      let hash = 0;
      for (const char of text) hash = (hash * 31 + char.charCodeAt(0)) >>> 0;
      return { digest_result: { digest: `sha256:${hash.toString(16).padStart(16, "0")}${"0".repeat(48)}` } };
    },
    async skill(name: string, inputs: Record<string, unknown>) {
      expect(name).toBe("runx/memory#observe");
      const subject = String(inputs.subject);
      // Memory keeps nothing more of an entry the person disabled, and says so in its result.
      if (disabled.has(subject)) return { disabled: true };
      const version = (versions.get(subject) ?? 0) + 1;
      versions.set(subject, version);
      writes.push(inputs);
      return { handle: `memory:observed:workspace:ws#${subject}@${version}` };
    },
  };
  return { ctx, writes };
}

const blocked = { kind: "sealed_blocked", skill: "greet", reason: "blocked: guard expected true (runx, at insist).", date: "2026-11-22", run: "run_greet_2" };

function window(resistance: Array<Record<string, unknown>>, mark: Record<string, unknown> = {}) {
  return {
    resistance,
    sampled: [],
    patterns: patternsOf(resistance),
    mark: { seen: {}, observed: {}, ...mark },
  };
}

const repair = (criterion: string) => ({
  criterion,
  finding: { action: "repair", summary: "The guard stopped the run.", cause: "Its insist step compares the wrong field.", evidence: ["sha256:abc"] },
});

describe("reflection's observations", () => {
  it("keeps a cause as one entry under its own subject, its count and last date from every window", async () => {
    const { ctx, writes } = calls();
    const signature = signatureOf(blocked);
    const survey = window([blocked, { ...blocked, run: "run_greet_3" }], {
      seen: { [signature]: { count: 2, windows: 1, first: "2026-11-20", last: "2026-11-20" } },
    });
    const { observed } = await observe(ctx, await observationPlan(ctx, { survey, findings: [repair("resisted_1"), repair("resisted_2")] }));

    // Two repairs that met one cause write it once, and share its handle.
    expect(writes).toHaveLength(1);
    expect(observed.map((entry: Record<string, unknown>) => [entry.criterion, entry.handle])).toEqual([
      ["resisted_1", `memory:observed:workspace:ws#${writes[0].subject}@1`],
      ["resisted_2", `memory:observed:workspace:ws#${writes[0].subject}@1`],
    ]);
    expect(writes[0].subject).toMatch(/^reflect\/cause\/[0-9a-f]{16}$/);
    expect(writes[0].text).toContain("Seen 4 times in 2 windows, from 2026-11-20 to 2026-11-22.");
    expect(writes[0].date).toBe("2026-11-22");
    expect(writes[0].valid_until).toBeUndefined();

    // The mark keeps it, as it was written, for the next window.
    const kept = stillObserved({}, observed);
    expect(Object.keys(kept)).toEqual([signature]);
    expect(kept[signature].subject).toBe(writes[0].subject);
  });

  it("ends a cause an earlier window kept once this one no longer sees it, and keeps a disabled one out", async () => {
    const { ctx, writes } = calls(new Set(["reflect/cause/gone"]));
    const prior = { subject: "reflect/cause/stopped", text: "greet: The guard stopped the run. Seen 2 times in 1 window, from 2026-11-19 to 2026-11-20.", summary: "greet: The guard stopped the run.", last: "2026-11-20", sources: ["sha256:abc"] };
    const survey = window([], {
      observed: { "sealed_blocked|greet|stopped": prior, "declined_ask|greet|gone": { ...prior, subject: "reflect/cause/gone" } },
    });
    const { observed } = await observe(ctx, await observationPlan(ctx, { survey, findings: [] }));

    expect(writes).toEqual([
      expect.objectContaining({
        subject: "reflect/cause/stopped",
        text: `${prior.text} It hasn't been seen since.`,
        date: "2026-11-20",
        valid_until: "2026-11-20",
      }),
    ]);
    expect(observed).toEqual([
      expect.objectContaining({ signature: "sealed_blocked|greet|stopped", ended: true, handle: "memory:observed:workspace:ws#reflect/cause/stopped@1" }),
      expect.objectContaining({ signature: "declined_ask|greet|gone", ended: false, disabled: true }),
    ]);
    // Neither is kept for the next window: one ended, the person stopped the other.
    expect(stillObserved(survey.mark.observed, observed)).toEqual({});
  });
});

it("reads each loop's shape and memory, never an input's value, grounds no recommendation on memory alone, and checks what one says of the record", async () => {
  const loop = { name: "support", state: "running", calls: "./skills/support#triage", last: { run: "run_a", ending: { outcome: "completed" } } };
  const memory = { handle: "memory:observed:workspace:ws#support@1", subject: "support/queue", text: "The queue grew." };
  const rule = { change: "Measure the oldest open request.", reason: "The queue grew.", measure: "Compare the weekly median age." };
  const asked: Array<{ name: string; input: unknown }> = [];
  const ctx = {
    async operation(name: string, input: unknown) {
      asked.push({ name, input });
      const result = name === "runx/loop.list" ? { loops: { workspace: "ws", loops: [loop] } } : {
        loop: {
          file: { brief: "Triage support", inputs: { queue: "private input" }, wakes_on: [{ every: "5m" }] },
          written: { revision: "r1" },
        },
      };
      return { provider_operation: { result } };
    },
    async skill(name: string, input: unknown) {
      asked.push({ name, input });
      return { entries: [{ data: { entries: [memory] } }] };
    },
    async read(value: unknown) { return value; },
  };
  const { context } = await reviewContext(ctx);
  expect(context.coverage).toEqual({ loops_seen: 1, loop_definitions_read: 1, memory_entries_read: 1 });
  expect(context.loops[0]).toMatchObject({ ref: "runx://loops/ws/support", input_names: ["queue"], triggers: [{ every: "5m" }] });
  expect(JSON.stringify(context)).not.toContain("private input");
  // Memory is asked for as it stands, chosen by no words of reflect's own.
  expect(asked.find(({ name }) => name === "runx/memory#index")?.input).toEqual({ levels: [{ level: "workspace" }] });
  const findings = [{ finding: { evidence: ["run_a#events/3"] } }];
  const support = "runx://loops/ws/support";
  const retry = { change: "Retry the last run.", reason: "The last run failed.", measure: "Compare the next run's outcome.", evidence: [support] };
  const { change, reason, measure } = rule;
  const judged = { change, judgment: reason, measure };
  expect(groundedRecommendations({ context, findings, recommendations: [
    { ...rule, premises: [], evidence: [memory.handle] },
    { ...rule, premises: [], evidence: [memory.handle, support] },
    { ...rule, premises: [], evidence: ["run_a#events/3"] },
    { ...rule, premises: [], evidence: ["another workspace", support] },
    // Its reason is the model's to judge, and isn't read: what it states of the record is checked.
    { ...retry, premises: [{ ref: support, field: "last_outcome", value: "failed" }] },
    { ...retry, premises: [{ ref: support, field: "last_outcome", value: "completed" }, { ref: support, field: "state", value: "running" }] },
    { ...retry, premises: [{ ref: "runx://loops/billing", field: "state", value: "running" }] },
  ] }).recommendations).toEqual([
    { change, dropped: "it cites no loop definition or run event, and memory alone grounds nothing" },
    { ...judged, evidence: [memory.handle, support] },
    { ...judged, evidence: ["run_a#events/3"] },
    { change, dropped: "it cites another workspace, which the review wasn't given" },
    { change: retry.change, dropped: "it rests on support's last run's outcome being failed, and the record says completed" },
    { change: retry.change, judgment: retry.reason, measure: retry.measure, evidence: [support],
      checked: [{ ref: support, field: "last_outcome", value: "completed" }, { ref: support, field: "state", value: "running" }] },
    { change: retry.change, dropped: "it rests on runx://loops/billing's state, which the review wasn't given" },
  ]);
});
