import { expect, it } from "vitest";
import type { Request } from "../../runx/views.js";
import { ASKS, MANY } from "../../ui/labels.js";
import { exhibitOf, kindOf, options, rowText, titleOf } from "./requests.js";

const turn = { kind: "turn", id: "internal_id", invocation: { task: "Read the queue" } } as Request;

it("explains the held turn in Today and leaves completed work in the past", () => {
  expect(titleOf(turn)).toBe("Read the queue");
  expect(kindOf(turn)).toBe("Model turn");
  for (const grouped of [false, true])
    expect(rowText(turn, grouped)).toEqual(["Read the queue", "A model driver is needed to continue"]);
  expect(options(turn)).toEqual([{ label: "Stop this run", primary: true, close: true }]);
});

it("names a group of model turns without offering approval", () => {
  const kind = exhibitOf(turn);
  expect(`${ASKS[kind]} 2 ${MANY[kind]}`).toBe("Review 2 model turns");
});
