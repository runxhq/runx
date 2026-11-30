import { describe, expect, it } from "vitest";

import type { Call, RunView, Step } from "../runx/views.js";
import { addressHref, callNow } from "./runs.js";

const call = (address: string, started: string, outcome: Call["outcome"], ended?: string): Call => ({ address, target: { kind: "tool", tool: "fs.read" }, started, outcome, claimed: true, ...(ended ? { ended } : {}) });
const done: Call["outcome"] = { status: "completed", succeeded: true, receipt_id: "rc_1" };
const view = (steps: readonly Step[]) => ({ steps }) as RunView;
const step = (address: string, calls: readonly Call[], under?: string): Step => ({ step: address, address, attempt: 1, started: "2026-11-27T10:00:00Z", calls, ...(under ? { under } : {}) });

describe("the call a run at work is on", () => {
  it("is none while every call it made has ended: the run is at its model", () => {
    expect(callNow(view([step("recall", [call("recall/0", "2026-11-27T10:00:00Z", done, "2026-11-27T10:00:01Z")])]))).toBeUndefined();
    expect(callNow(view([]))).toBeUndefined();
  });

  it("is the run's own call under way that began last: what a skill call's run does is that call's", () => {
    const skill = call("converse/1", "2026-11-27T10:00:02Z", { status: "child", run_id: "run_1" });
    const inner = call("converse/1#read/0", "2026-11-27T10:00:03Z", { status: "executing" });
    expect(callNow(view([step("converse", [call("converse/0", "2026-11-27T10:00:01Z", done, "2026-11-27T10:00:02Z"), skill]), step("converse/1#read", [inner], "converse/1")]))?.address).toBe("converse/1");
  });

  it("is never a call that waits on the person: the run isn't at work on it", () => {
    expect(callNow(view([step("converse", [call("converse/0", "2026-11-27T10:00:01Z", { status: "pending", address: "converse/0", request_digest: "sha256:0" })])]))).toBeUndefined();
  });
});

describe("an address of runx's, as a result writes one", () => {
  const loopAt = (workspace: string, name: string) => (name === "outreach" ? `#loop/${workspace}/outreach` : undefined);
  it("leads to the run or the loop it names, in the workspace it names", () => {
    expect(addressHref("runx://runs/ws_2/run_b", "ws_1", loopAt)).toBe("#run/ws_2/run_b");
    expect(addressHref("runx://loops/ws_2/outreach", "ws_1", loopAt)).toBe("#loop/ws_2/outreach");
    // One that names no workspace is of the workspace it's read in.
    expect(addressHref("runx://loops/outreach", "ws_1", loopAt)).toBe("#loop/ws_1/outreach");
    expect(addressHref("run_runx-agent_01a2224b712ce4a5", "ws_1", loopAt)).toBe("#run/ws_1/run_runx-agent_01a2224b712ce4a5");
    // A receipt's reference to a run, or to a stream under it, leads to the run.
    expect(addressHref("runx:run:run_support_01a2252e@7", "ws_1", loopAt)).toBe("#run/ws_1/run_support_01a2252e");
    expect(addressHref("runx:run:run_a/step@1@7", "ws_1", loopAt)).toBe("#run/ws_1/run_a");
    // An id a person pinned may hold a colon: it's read whole, never up to it.
    expect(addressHref("runx:run:ops:42", "ws_1", loopAt)).toBe("#run/ws_1/ops%3A42");
  });
  it("leads nowhere where it names nothing the app opens, or doesn't read", () => {
    expect(addressHref("runx://loops/billing", "ws_1", loopAt)).toBeUndefined();
    expect(addressHref("runx://loops/%ZZ", "ws_1", loopAt)).toBeUndefined();
    expect(addressHref("runx://runs/run_b", "ws_1", loopAt)).toBeUndefined();
    expect(addressHref("runx:run:run_a!junk", "ws_1", loopAt)).toBeUndefined();
    expect(addressHref("doc/company-operating-context.md", "ws_1", loopAt)).toBeUndefined();
  });
});
