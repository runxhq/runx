import { describe, expect, it } from "vitest";

import { createNotify, type NotifyView, type Teller } from "./cloud.js";

const VIEW: NotifyView = { key: null, on: { waits: true, failing: true }, browsers: [] };

/** A relay that doesn't know this browser's key until it's linked again, and what it was told. */
function relay() {
  const told: string[][] = [];
  let knows = false, last: Promise<void> = Promise.resolve();
  const refused = () => Promise.reject(Object.assign(new Error("this relay hasn't seen runx link this client; link it again"), { code: "link_client_unknown" }));
  const teller: Teller = {
    read: async () => { if (!knows) return refused(); return VIEW; },
    shown: (notices) => { told.push([...notices]); last = knows ? Promise.resolve() : refused(); return last; },
    subscribe: async () => {}, unsubscribe: async () => {}, choose: async () => {}, test: async () => ({ sent: 0, failed: [], gone: 0 }),
  };
  return { teller, told, linked: () => { knows = true; }, answered: () => last.catch(() => {}) };
}

describe("what the app tells a relay that doesn't know this browser", () => {
  it("is asked once, then nothing until the browser is known, when what it didn't take is told", async () => {
    const cloud = relay(), notify = createNotify(cloud.teller);
    notify.shown(["sha256:a"]);
    await cloud.answered();
    expect(notify.relink.value).toBe(true);
    notify.shown(["sha256:a", "sha256:b"]);
    expect(cloud.told).toEqual([["sha256:a"]]);

    cloud.linked();
    await notify.read();
    expect(notify.relink.value).toBe(false);
    notify.shown(["sha256:a", "sha256:b"]);
    expect(cloud.told).toEqual([["sha256:a"], ["sha256:a", "sha256:b"]]);
  });
});
