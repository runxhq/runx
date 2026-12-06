import { describe, expect, it, vi } from "vitest";

import type { Source } from "../runx/source.js";
import { KEEP, memoryCache } from "./cache.js";
import { createViewStore, LINGER_MS } from "./views.js";

/** A runx whose reads the test answers by hand, and whose watches it can move. */
function fakeRunx() {
  const reads: { uri: string; answer: (docs: unknown[]) => void; refuse: (why: string) => void }[] = [];
  const watched = new Map<string, () => void>(), stopped: string[] = [];
  const source: Source = {
    kind: "fixtures",
    read: (uri) => new Promise((resolve, reject) => reads.push({ uri, answer: resolve as (docs: unknown[]) => void, refuse: (why) => reject(new Error(why)) })),
    call: async () => ({ said: "", at: {} }),
    tools: async () => [],
    watch: (uri, moved) => { watched.set(uri, moved); return () => { watched.delete(uri); stopped.push(uri); }; },
  };
  return { source, reads, watched, stopped };
}
const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

describe("runx's views, as the app holds them", () => {
  it("paints what the cache kept, reads it, and keeps what it read", async () => {
    const runx = fakeRunx(), cache = memoryCache(), at = Date.now();
    const store = createViewStore({ source: runx.source, cache, scope: "s", kept: new Map([["runx://today", { docs: [{ kept: true }], read: at - 1000 }]]), now: () => at });
    const view = store.view("runx://today");
    expect(view.docs.value).toEqual([{ kept: true }]);
    expect(view.fresh.value).toBe(false);

    store.hold("runx://today");
    runx.reads[0].answer([{ read: true }]);
    await settle();
    expect(view.docs.value).toEqual([{ read: true }]);
    expect(view.fresh.value).toBe(true);
    expect((await cache.load("s")).get("runx://today")).toEqual({ docs: [{ read: true }], read: at });
  });

  it("reads afresh what was only kept, unheld, for a screen that couldn't draw it, and counts each read that lands", async () => {
    const runx = fakeRunx(), at = Date.now();
    const kept = new Map([["runx://loops/w/reflect", { docs: [{ old: true }], read: at - 1000 }], ["runx://today", { docs: [{ old: true }], read: at - 1000 }]]);
    const store = createViewStore({ source: runx.source, cache: memoryCache(), scope: "s", kept });
    store.view("runx://loops/w/reflect");
    store.hold("runx://today");
    runx.reads[0].answer([{ today: true }]);
    await settle();
    expect(store.landed.value).toBe(1);
    store.refresh();
    // Only the view drawn from what was kept is read again: today's is fresh.
    expect(runx.reads.map((r) => r.uri)).toEqual(["runx://today", "runx://loops/w/reflect"]);
    runx.reads[1].answer([{ fresh: true }]);
    await settle();
    expect(store.view("runx://loops/w/reflect").docs.value).toEqual([{ fresh: true }]);
    expect(store.landed.value).toBe(2);
  });

  it("reads a view once however many hold it, and once more for a move during a read", async () => {
    const runx = fakeRunx(), store = createViewStore({ source: runx.source, cache: memoryCache(), scope: "s" });
    store.hold("runx://loops");
    store.hold("runx://loops");
    expect(runx.reads).toHaveLength(1);
    runx.watched.get("runx://loops")!();
    runx.watched.get("runx://loops")!();
    expect(runx.reads).toHaveLength(1);
    runx.reads[0].answer([{ n: 1 }]);
    await settle();
    expect(runx.reads).toHaveLength(2);
  });

  it("keeps why a read failed until one succeeds, and what it last read meanwhile", async () => {
    const runx = fakeRunx(), store = createViewStore({ source: runx.source, cache: memoryCache(), scope: "s" }), view = store.view("runx://memory");
    store.hold("runx://memory");
    runx.reads[0].answer([{ n: 1 }]);
    await settle();
    store.read("runx://memory");
    runx.reads[1].refuse("runx isn't connected");
    await settle();
    expect(view.error.value).toBe("runx isn't connected");
    expect(view.docs.value).toEqual([{ n: 1 }]);
    store.read("runx://memory");
    runx.reads[2].answer([{ n: 2 }]);
    await settle();
    expect(view.error.value).toBeUndefined();
  });

  it("stops watching a view a minute after the last screen lets it go, and not if one takes it back", () => {
    vi.useFakeTimers();
    try {
      const runx = fakeRunx(), store = createViewStore({ source: runx.source, cache: memoryCache(), scope: "s" });
      const release = store.hold("runx://schedule?a");
      release();
      vi.advanceTimersByTime(LINGER_MS - 1);
      const again = store.hold("runx://schedule?a");
      vi.advanceTimersByTime(LINGER_MS);
      expect(runx.stopped).toEqual([]);
      again();
      vi.advanceTimersByTime(LINGER_MS);
      expect(runx.stopped).toEqual(["runx://schedule?a"]);
      expect(runx.reads).toHaveLength(1);
    } finally { vi.useRealTimers(); }
  });

  it("lets go of the oldest views no screen watches once more than the cache keeps are let go", async () => {
    vi.useFakeTimers();
    try {
      const runx = fakeRunx(), store = createViewStore({ source: runx.source, cache: memoryCache(), scope: "s" });
      const uris = Array.from({ length: KEEP + 1 }, (_, index) => `runx://runs/w/run_${index}`);
      const releases = uris.map((uri) => store.hold(uri));
      for (const [index, read] of runx.reads.entries()) read.answer([{ index }]);
      await vi.runAllTimersAsync();
      for (const release of releases) release();
      vi.advanceTimersByTime(LINGER_MS);
      expect(store.view(uris[0]).docs.value).toBeUndefined();
      expect(store.view(uris[1]).docs.value).toEqual([{ index: 1 }]);
      expect(store.view(uris[KEEP]).docs.value).toEqual([{ index: KEEP }]);
    } finally { vi.useRealTimers(); }
  });

  // The audit's R15: every view behind a command's positions was read again, beside runx's notices of what it moved.
  it("after a command, reads again only the view that draws it, and only when it's behind where the command left a store", async () => {
    const runx = fakeRunx(), store = createViewStore({ source: runx.source, cache: memoryCache(), scope: "s" });
    store.hold("runx://today");
    store.hold("runx://memory");
    runx.reads[0].answer([{ at: { w_1: 4 } }]);
    runx.reads[1].answer([{ at: { "memory.db": 9 } }]);
    await settle();
    void store.moved({ w_1: 5 }, "runx://memory");
    expect(runx.reads.length).toBe(2);
    void store.moved({ w_1: 5 }, "runx://today");
    expect(runx.reads.slice(2).map((read) => read.uri)).toEqual(["runx://today"]);
  });

  // The audit's R14: a slow Settings read held a sent message's "Sending" copy on screen after the thread drew it.
  it("after a command, settles once the view that draws it is read, whatever other view is still being read", async () => {
    const runx = fakeRunx(), store = createViewStore({ source: runx.source, cache: memoryCache(), scope: "s" });
    store.hold("runx://schedule");
    store.hold("runx://settings");
    runx.reads[0].answer([{ at: { w_1: 4 } }]);
    runx.reads[1].answer([{ at: { w_1: 4 } }]);
    await settle();
    let shown = false;
    void store.moved({ w_1: 5 }, "runx://schedule").then(() => { shown = true; });
    expect(runx.reads.slice(2).map((read) => read.uri)).toEqual(["runx://schedule"]);
    runx.reads[2].answer([{ at: { w_1: 5 } }]);
    await settle();
    expect(shown).toBe(true);
  });
});
