import { expect, test } from "vitest";
import { draftValue } from "./setupDrafts.js";

test("drafts preserve declared edits and exclude secret fields at every depth", () => {
  expect(draftValue({
    type: "object",
    properties: {
      day: { type: "string", format: "date" },
      secret: { type: "string", format: "password" },
      accounts: {
        type: "array",
        items: {
          type: "object",
          properties: {
            id: { type: "string" },
            token: { type: "string", writeOnly: true },
          },
        },
      },
    },
  }, {
    day: "an unfinished date",
    secret: "fixture-secret",
    accounts: [{ id: "example", token: "fixture-token", unknown: "discard me" }],
  })).toEqual({ day: "an unfinished date", accounts: [{ id: "example" }] });
});
