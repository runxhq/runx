import { expect, test } from "@playwright/test";

test("a linked tab starts while the previous build holds its view cache open", async ({ context, page }) => {
  await page.goto("?fixture=fresh");
  await page.evaluate(async () => {
    const request = indexedDB.open("runx-views", 1);
    request.onupgradeneeded = () => {
      request.result.createObjectStore("views", { keyPath: ["scope", "uri"] }).createIndex("scope", "scope");
    };
    // The previous build leaves its connection open when the database changes version.
    const old = await new Promise<IDBDatabase>((resolve, reject) => {
      request.onsuccess = () => resolve(request.result);
      request.onerror = () => reject(request.error);
    });
    window.addEventListener("pagehide", () => old.close(), { once: true });

    const keys = await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, false, ["sign", "verify"]);
    const publicKey = await crypto.subtle.exportKey("spki", keys.publicKey);
    const runx = btoa(String.fromCharCode(...new Uint8Array(publicKey))).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
    await new Promise<void>((resolve, reject) => {
      const link = indexedDB.open("runx", 1);
      link.onupgradeneeded = () => link.result.createObjectStore("link");
      link.onerror = () => reject(link.error);
      link.onsuccess = () => {
        const db = link.result;
        const transaction = db.transaction("link", "readwrite");
        transaction.objectStore("link").put({
          relay: location.origin, home: "test-home", client: "test-client", runx, keys,
        }, "link");
        transaction.oncomplete = () => { db.close(); resolve(); };
        transaction.onabort = () => { db.close(); reject(transaction.error); };
      };
    });
  });

  const linked = await context.newPage();
  let status = 405;
  let releaseProbe: () => void = () => {};
  const waiting = new Promise<void>((resolve) => { releaseProbe = resolve; });
  await linked.route("**/link/sign-in", async (route) => {
    await waiting;
    await route.fulfill({ status, contentType: "text/html", body: "<p>Legacy relay</p>" });
  });
  await linked.route("**/link/mcp", (route) => route.fulfill({
    status: 503,
    json: { code: "link_runx_offline", error: "runx is offline" },
  }));
  try {
    await linked.goto("./#talk");
    await expect(linked.getByRole("region", { name: "Talk to runx" })).toBeVisible();
  } finally {
    releaseProbe();
  }
  await expect(linked.getByRole("heading", { name: "Link runx" })).toHaveCount(0);
  await page.close();
  await linked.reload();
  await expect(linked.getByRole("region", { name: "Talk to runx" })).toBeVisible();
  status = 200;
  await linked.reload();
  await expect(linked.getByRole("region", { name: "Talk to runx" })).toBeVisible();
});
