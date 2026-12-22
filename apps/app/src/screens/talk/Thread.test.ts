import { describe, expect, it } from "vitest";

import type { LoopMessage } from "../../runx/views.js";
import type { WaitingRun } from "../../runx/views.js";
import { answeringRun, blockingRequest, exchanges, heldTurn } from "./Thread.js";

const said = (at: string, text: string, run?: string): LoopMessage => ({ at, text, by: { kind: "person", id: "person_1" }, ...(run ? { answer: { as: "replied", run, text: "ok", at } } : {}) }) as LoopMessage;

describe("exchanges", () => {
  it("the messages one run took are one exchange, and messages no run has taken yet wait together", () => {
    const out = exchanges([said("2026-11-22T10:02:00Z", "forget that", "run_b"), said("2026-11-22T10:00:00Z", "what's up", "run_a"), said("2026-11-22T10:01:00Z", "remember this", "run_b"), said("2026-11-22T10:03:00Z", "one more"), said("2026-11-22T10:04:00Z", "and another")]);
    expect(out.map((messages) => messages.map((message) => message.text))).toEqual([["what's up"], ["remember this", "forget that"], ["one more", "and another"]]);
  });
});

describe("heldTurn", () => {
  const waiting = (...kinds: string[]) => [{ workspace: "w", run: "r",
    requests: kinds.map(kind => ({ waited: { request: { kind } } })) }] as unknown as WaitingRun[];
  it("explains only the matching requests that block a later message", () => {
    expect(blockingRequest(waiting("setup"), "w", "r")).toContain("setup");
    expect(blockingRequest(waiting("approval", "purchase"), "w", "r")).toContain("purchase");
    expect(blockingRequest(waiting("retry"), "w", "r")).toContain("Today");
    expect(blockingRequest(waiting("setup"), "w", "other")).toBeUndefined();
    expect(blockingRequest(waiting("approval", "turn", "input"), "w", "r")).toBeUndefined();
  });
  it("only describes the same live run and workspace", () => {
    expect(heldTurn(waiting("turn"), "w", "r")).toBe(true);
    expect(heldTurn(waiting("turn"), "elsewhere", "r")).toBe(false);
    expect(heldTurn(waiting("turn"), "w", "other")).toBe(false);
  });
  it("preserves other requests, mixed groups and unknown waits", () => {
    for (const rows of [undefined, [], waiting(), waiting("approval"), waiting("turn", "input")])
      expect(heldTurn(rows, "w", "r")).toBe(false);
  });
});

it("Stop targets only the current reply and leaves earlier requests open", () => {
  const waiting = (run: string) => ({ ...said("2026-11-22T10:00:00Z", run), answer: { as: "answering", run, loop: "runx" } }) as LoopMessage;
  const messages = [waiting("earlier"), waiting("newer")];
  expect(answeringRun(messages, "newer")).toBe("newer");
  expect(answeringRun(messages.toReversed(), "newer")).toBe("newer");
  expect(answeringRun(messages, undefined)).toBeUndefined();
  expect(answeringRun(messages, "another")).toBeUndefined();
  expect(answeringRun([said("2026-11-22T10:02:00Z", "ok", "done")], "done")).toBeUndefined();
});
