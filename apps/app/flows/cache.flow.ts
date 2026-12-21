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
  let status = 200;
  let releaseProbe: () => void = () => {};
  let sawProbe = () => {};
  const requested = new Promise<void>((resolve) => { sawProbe = resolve; });
  const waiting = new Promise<void>((resolve) => { releaseProbe = resolve; });
  await linked.route("**/link/sign-in", async (route) => {
    sawProbe();
    await waiting;
    if (status === 200) return route.fulfill({ json: { pairing: true, home: "test-home" } });
    await route.fulfill({ status, contentType: "text/html", body: "<p>Legacy relay</p>" });
  });
  let uncertain = false;
  await linked.route("**/link/mcp", (route) => route.fulfill({
    status: 503,
    json: { code: uncertain ? "link_sign_in_unavailable" : "link_runx_offline", error: "runx is offline" },
  }));
  await linked.goto("./#talk", { waitUntil: "commit" });
  await requested;
  const talk = linked.getByRole("region", { name: "Talk to runx" });
  await expect(talk).toHaveCount(0);
  releaseProbe();
  await expect(talk).toBeVisible();
  await page.close();
  uncertain = true;
  await linked.reload();
  await expect(linked.getByRole("button", { name: "Try again" })).toBeVisible();
  await expect(talk).toHaveCount(0);
  uncertain = false;
  await linked.getByRole("button", { name: "Try again" }).click();
  await expect(talk).toBeVisible();
  for (status of [404, 405, 503]) {
    await linked.reload();
    await expect(linked.getByRole("alert")).toBeVisible();
    await expect(talk).toHaveCount(0);
  }
  await linked.route("**/link/sign-in", (route) => route.fulfill({
    json: { label: "Example", home: "test-home", role: null, client: null },
  }));
  await linked.reload();
  await expect(linked.getByRole("link", { name: "Continue with Example" })).toBeVisible();
  await expect(talk).toHaveCount(0);
});
