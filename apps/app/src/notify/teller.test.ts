import { describe, expect, it } from "vitest";

import { createNotify, runxTeller } from "./teller.js";

describe("what the app tells runx it showed", () => {
  it("tells each notice once, in the session, and again one runx didn't take", async () => {
    const asked: [string, object][] = [];
    let takes = false, last: Promise<unknown> = Promise.resolve();
    const ask = (method: string, params: object) => {
      asked.push([method, params]);
      last = takes ? Promise.resolve({}) : Promise.reject(new Error("runx closed the session"));
      return last;
    };
    const notify = createNotify(runxTeller(ask));
    notify.shown(["sha256:a"]);
    await last.catch(() => {});
    takes = true;
    notify.shown(["sha256:a", "sha256:b"]);
    await last;
    notify.shown(["sha256:a", "sha256:b"]);
    expect(asked).toEqual([
      ["runx/notify/shown", { notices: ["sha256:a"] }],
      ["runx/notify/shown", { notices: ["sha256:a", "sha256:b"] }],
    ]);
  });
});
