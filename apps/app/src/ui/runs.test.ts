import { describe, expect, it } from "vitest";

import type { Call, RunView, Step } from "../runx/views.js";
import { callNow } from "./runs.js";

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
