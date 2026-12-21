import { afterEach, describe, expect, it, vi } from "vitest";

import { Refused, type Source } from "../runx/source.js";
import { createCommands } from "./app.js";
import { memoryCache } from "./cache.js";
import { createUi } from "./ui.js";
import { createViewStore } from "./views.js";

/** A runx that does what it's told, or refuses in its words. */
function runx(refuse?: string): Source {
  return {
    kind: "fixtures",
    read: async () => [],
    call: async () => { if (refuse) throw new Refused(refuse); return { said: "request queued for outreach", at: {} }; },
    tools: async () => [],
    watch: () => () => {},
  };
}

describe("what a command says", () => {
  afterEach(() => { vi.useRealTimers(); });

  it("says what was done for a moment, and why runx refused until the person puts it away", async () => {
    vi.useFakeTimers();
    const ui = createUi(""), source = runx("outreach is running already");
    const commands = createCommands(source, createViewStore({ source, cache: memoryCache(), scope: "t" }), ui);
    expect(await commands.run("loop_start", { workspace: "w", loop: "outreach" })).toBe(false);
    // In runx's words alone: never the command's name.
    expect(ui.toast.value).toEqual({ parts: ["outreach is running already"], at: expect.any(Number), refused: true });
    vi.advanceTimersByTime(60_000);
    expect(ui.toast.value?.parts).toEqual(["outreach is running already"]);

    const done = createCommands(runx(), createViewStore({ source: runx(), cache: memoryCache(), scope: "t" }), ui);
    expect(await done.run("loop_run_now", { workspace: "w", loop: "outreach" })).toBe(true);
    expect(ui.toast.value).toEqual({ parts: ["request queued for outreach"], at: expect.any(Number) });
    vi.advanceTimersByTime(2_600);
    expect(ui.toast.value).toBeNull();
  });
});
