import { describe, expect, it } from "vitest";

import { kept, memoryCache } from "./cache.js";

describe("what the app keeps between loads", () => {
  it("keeps the newest views, none a fortnight unread, and each link's apart", async () => {
    const now = Date.now(), day = 86_400_000;
    const all = Array.from({ length: 170 }, (_, i) => [`runx://v${i}`, { docs: [i], read: now - i * 60_000 }] as [string, { docs: unknown[]; read: number }]);
    const keep = kept([...all, ["runx://old", { docs: [], read: now - 15 * day }]], now);
    expect(keep).toHaveLength(160);
    expect(keep[0][0]).toBe("runx://v0");
    expect(keep.some(([uri]) => uri === "runx://old")).toBe(false);

    const cache = memoryCache();
    cache.put("link:a", "runx://today", { docs: [1], read: now });
    cache.put("link:b", "runx://today", { docs: [2], read: now });
    await cache.forget("link:a");
    expect((await cache.load("link:a")).size).toBe(0);
    expect((await cache.load("link:b")).get("runx://today")?.docs).toEqual([2]);
    // A read that lands after its link is forgotten keeps nothing for it.
    cache.put("link:a", "runx://today", { docs: [3], read: now });
    expect((await cache.load("link:a")).size).toBe(0);
  });
});
