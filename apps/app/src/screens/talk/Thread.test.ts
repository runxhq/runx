import { describe, expect, it } from "vitest";

import type { LoopMessage } from "../../runx/views.js";
import { exchanges } from "./Thread.js";

const said = (at: string, text: string, run?: string): LoopMessage => ({ at, text, by: { kind: "person", id: "person_1" }, ...(run ? { answer: { as: "replied", run, text: "ok", at } } : {}) }) as LoopMessage;

describe("exchanges", () => {
  it("the messages one run took are one exchange, and messages no run has taken yet wait together", () => {
    const out = exchanges([said("2026-11-22T10:02:00Z", "forget that", "run_b"), said("2026-11-22T10:00:00Z", "what's up", "run_a"), said("2026-11-22T10:01:00Z", "remember this", "run_b"), said("2026-11-22T10:03:00Z", "one more"), said("2026-11-22T10:04:00Z", "and another")]);
    expect(out.map((messages) => messages.map((message) => message.text))).toEqual([["what's up"], ["remember this", "forget that"], ["one more", "and another"]]);
  });
});
