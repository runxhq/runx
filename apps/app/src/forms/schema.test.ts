import { describe, expect, it } from "vitest";

import { TOOLS } from "../fixtures/tools.js";
import { at, branchOf, problems, visibleSchema, type Schema } from "./schema.js";

const loopNew = TOOLS.find((tool) => tool.name === "loop_new")!.inputSchema;
const good = { workspace: "w", loop: "outreach-west", calls: "runx/cold-outreach#batch", brief: "Write to forwarders.", on: [{ every: "1d" }, { at: "07:15", days: ["mon"], tz: "Australia/Hobart" }] };

describe("a command's arguments, checked against its schema", () => {
  it("finds nothing wrong with what fits", () => {
    expect([...problems(loopNew, good)]).toEqual([]);
  });

  it("says each thing wrong at the field that holds it, in the schema's words when it has them", () => {
    const found = problems(loopNew, { ...good, loop: "7-up", brief: "", on: [{ every: "soon" }, { at: "25:00", tz: "" }, { feed: "inbox" }] });
    expect(Object.fromEntries(found)).toEqual({
      "/loop": "A loop's name is lowercase letters, digits and hyphens, starting with a letter",
      "/brief": "Brief is needed",
      "/on/0/every": "How often is a whole number then s, m, h or d, such as 30m or 1d",
      "/on/1/tz": "Time zone is needed",
      "/on/1/at": "Time must be a time of day, HH:MM",
      "/on/2/feed": "A feed is <connector>/<feed>, such as gmail/inbox",
    });
  });

  it("checks types, choices, formats and bounds", () => {
    const schema: Schema = { type: "object", properties: { n: { type: "integer", title: "Count", minimum: 1 }, kind: { type: "string", enum: ["a", "b"], title: "Kind" }, to: { type: "string", format: "email", title: "To" }, tags: { type: "array", minItems: 1, items: { type: "string", minLength: 2 }, title: "Tags" } }, required: ["tags"] };
    expect(Object.fromEntries(problems(schema, { n: 1.5, kind: "c", to: "nope", tags: ["x"] }))).toEqual({ "/n": "Count is a whole number", "/kind": "Kind is one of a, b", "/to": "To must be an email address", "/tags/0": "Tags takes at least 2 characters" });
    expect(Object.fromEntries(problems(schema, { n: 0, tags: [] }))).toEqual({ "/tags": "Tags is needed", "/n": "Count is at least 1" });
  });

  it("projects a dependency and rejects an excluded combination", () => {
    const schema: Schema = {
      type: "object",
      properties: { sender: { type: "string" }, reply_to: { type: "string", title: "Reply address" }, forwarding: { type: "boolean" } },
      dependentRequired: { sender: ["reply_to"] },
      not: { required: ["reply_to", "forwarding"] },
    };
    expect(visibleSchema(schema, { sender: "work" }).required).toEqual(["reply_to"]);
    expect([...problems(schema, { sender: "work" })]).toEqual([["/reply_to", "Reply address is needed"]]);
    expect([...problems(schema, { sender: "work", reply_to: "inbox" })]).toEqual([]);
    expect([...problems(schema, { reply_to: "inbox", forwarding: true })]).toEqual([["", "This combination is excluded"]]);
  });

  it("finds a field's schema through items, the branch a value takes, and free-form maps", () => {
    expect(at(loopNew, "/on/1/days", good)).toMatchObject({ type: "array", title: "Days" });
    expect(branchOf(loopNew.properties!.on.items!, { webhook: "x" })?.title).toBe("A webhook");
    const answer = TOOLS.find((tool) => tool.name === "answer")!.inputSchema;
    expect(at(answer, "/answers/approvals/anything/reason")).toMatchObject({ title: "Reason", minLength: 1 });
  });
});
