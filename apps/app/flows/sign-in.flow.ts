import { expect, test } from "@playwright/test";

test("a hosted home offers its configured provider and preserves the Talk destination", async ({ page }) => {
  await page.route("**/link/sign-in", (route) => route.fulfill({ json: {
    label: "Example identity", home: "test-home", role: null, client: null,
  } }));
  await page.goto("./#talk");
  await expect(page.getByRole("heading", { name: "Sign in to runx" })).toBeVisible();
  const continueWith = page.getByRole("link", { name: "Continue with Example identity" });
  await expect(continueWith).toHaveAttribute("href", "/link/sign-in/start?return=%23talk");
  await expect(page.getByRole("heading", { name: "Link runx" })).toHaveCount(0);
});

test("the sign-in link follows a destination change in the open tab", async ({ page }) => {
  await page.route("**/link/sign-in", (route) => route.fulfill({ json: {
    label: "Work account", home: "test-home", role: null, client: null,
  } }));
  await page.goto("./");
  const link = page.getByRole("link", { name: "Continue with Work account" });
  await expect(link).toHaveAttribute("href", "/link/sign-in/start?return=");
  await page.evaluate(() => { location.hash = "views/home/skills/example"; });
  await expect(link).toHaveAttribute("href", "/link/sign-in/start?return=%23views%2Fhome%2Fskills%2Fexample");
  await page.evaluate(() => { location.hash = "talk"; });
  await expect(link).toHaveAttribute("href", "/link/sign-in/start?return=%23talk");
  await page.goBack();
  await expect(link).toHaveAttribute("href", "/link/sign-in/start?return=%23views%2Fhome%2Fskills%2Fexample");
  await page.evaluate(() => { location.hash = ""; });
  await expect(link).toHaveAttribute("href", "/link/sign-in/start?return=");
});

test("the app checks the home before offering a sign-in start", async ({ page }) => {
  let release!: () => void;
  const ready = new Promise<void>((resolve) => { release = resolve; });
  await page.route("**/link/sign-in", async (route) => {
    await ready;
    await route.fulfill({ json: { label: "Work account", home: "home", role: null, client: null } });
  });
  const checking = page.waitForRequest("**/link/sign-in");
  await page.goto("./#talk", { waitUntil: "domcontentloaded" });
  await checking;
  await expect(page.locator('a[href^="/link/sign-in/start"]')).toHaveCount(0);
  release();
  await expect(page.getByRole("link", { name: "Continue with Work account" })).toBeVisible();
});

test("a second tab waits for the first browser identity check", async ({ context, page }) => {
  let release!: () => void;
  const first = new Promise<void>((resolve) => { release = resolve; });
  let requests = 0;
  await context.route("**/link/sign-in", async (route) => {
    if (++requests === 1) await first;
    await route.fulfill({ json: { label: "Work account", home: "home", role: null, client: null } });
  });
  const started = page.waitForRequest("**/link/sign-in");
  await page.goto("./#talk", { waitUntil: "domcontentloaded" });
  await started;
  const other = await context.newPage();
  try {
    await other.goto("./#talk", { waitUntil: "domcontentloaded" });
    await expect.poll(() => other.evaluate(async () =>
      (await navigator.locks.query()).pending?.some((lock) => lock.name === "runx-browser-identity")
    )).toBe(true);
    expect(requests).toBe(1);
  } finally {
    release();
  }
  for (const tab of [page, other]) await expect(tab.getByRole("link", { name: "Continue with Work account" })).toBeVisible();
  expect(requests).toBe(2);
});

test("a signed-in browser enrolls once across two tabs and reopens Talk", async ({ context, page }) => {
  let client: string | null = null;
  const enrollments: string[] = [];
  let challenge = "first";
  await context.route("**/link/sign-in", (route) => route.fulfill({ json: {
    label: "Another issuer", home: "test-home", role: "staff", challenge, client,
  } }));
  await context.route("**/link/sign-in/client", async (route) => {
    client = "test-client";
    // The in-browser flow supplies a valid public key. For this fixture it
    // also serves as the mock home's key, since MCP stays offline.
    const body = route.request().postDataJSON() as { key: string };
    enrollments.push(body.key);
    await route.fulfill({ json: { home: "test-home", client, runx: body.key } });
  });
  await context.route("**/link/mcp", (route) => route.fulfill({
    status: 503, json: { code: "link_runx_offline", error: "Temporarily unavailable" },
  }));
  const otherTab = await context.newPage();
  await Promise.all([page.goto("./#talk"), otherTab.goto("./#talk")]);
  await expect(page.getByRole("region", { name: "Talk to runx" })).toBeVisible();
  await expect(otherTab.getByRole("region", { name: "Talk to runx" })).toBeVisible();
  await page.reload();
  await expect(page.getByRole("region", { name: "Talk to runx" })).toBeVisible();
  expect(enrollments).toHaveLength(1);
  client = null;
  await page.reload();
  await expect(page.getByRole("region", { name: "Talk to runx" })).toBeVisible();
  expect(enrollments).toEqual([enrollments[0], enrollments[0]]);

  let logout = 0;
  await page.route("**/link/sign-in/logout", async (route) => {
    const { home, client: retiring, proof, challenge: signed } = route.request().postDataJSON();
    expect([home, retiring]).toEqual(["test-home", "test-client"]);
    const valid = await page.evaluate(async ({ key, proof, challenge }) => {
      const bytes = (s: string) => Uint8Array.from(atob(s.replace(/-/g, "+").replace(/_/g, "/")), c => c.charCodeAt(0));
      const publicKey = await crypto.subtle.importKey("spki", bytes(key), { name: "ECDSA", namedCurve: "P-256" }, true, ["verify"]);
      return crypto.subtle.verify({ name: "ECDSA", hash: "SHA-256" }, publicKey, bytes(proof), new TextEncoder().encode(`runx.browser.logout\ntest-home\ntest-client\n${challenge}`));
    }, { key: enrollments[0], proof, challenge: signed });
    expect(valid).toBe(true);
    if (signed !== challenge) return route.fulfill({ status: 409, json: { code: "link_logout_renewed", challenge } });
    return route.fulfill({ status: logout++ ? 204 : 200 });
  });
  await page.getByRole("navigation").getByRole("link", { name: "Settings", exact: true }).click();
  await page.getByRole("button", { name: "Sign out", exact: true }).click();
  await expect(page.getByRole("button", { name: "Retry sign-out" })).toBeVisible();
  await expect(otherTab.getByRole("heading", { name: "Sign in to runx" })).toBeVisible();
  await expect(otherTab.getByRole("region", { name: "Talk to runx" })).toHaveCount(0);
  const between = await context.newPage();
  await between.goto("./#talk");
  await expect(between.getByRole("region", { name: "Talk to runx" })).toBeVisible();
  challenge = "renewed";
  const renewed = await context.newPage();
  await renewed.goto("./#talk");
  await expect(renewed.getByRole("region", { name: "Talk to runx" })).toBeVisible();
  // No access check or login cookie can supply the new challenge.
  await context.route("**/link/sign-in", (route) => route.fulfill({ status: 503 }));
  await page.getByRole("button", { name: "Retry sign-out" }).click();
  for (const tab of [between, renewed]) {
    await expect(tab.getByRole("heading", { name: "Sign in to runx" })).toBeVisible();
    await expect(tab.getByRole("region", { name: "Talk to runx" })).toHaveCount(0);
  }
  await expect(page.getByRole("heading", { name: "Sign in to runx" })).toBeVisible();
  expect(logout).toBe(2);
});

for (const [status, code] of [
  [401, "link_sign_in_required"],
  [404, "link_home_unknown"],
  [410, "link_session_closed"],
  [503, "link_sign_in_unavailable"],
] as const) test(`${code} hides private views in both tabs`, async ({ context, page }) => {
  let client: string | null = null;
  let retired = false;
  await context.route("**/link/sign-in", (route) => route.fulfill({ json: {
    label: "Work", home: "before", role: "staff", challenge: "test", client,
  } }));
  await context.route("**/link/sign-in/client", (route) => {
    client = "private-device";
    const { key } = route.request().postDataJSON();
    return route.fulfill({ json: { home: "before", client, runx: key } });
  });
  await context.route("**/link/mcp", (route) => route.fulfill(retired
    ? { status, json: { code, error: "Check access" } }
    : { status: 503, json: { code: "link_runx_offline", error: "Temporarily unavailable" } }));
  const other = await context.newPage();
  for (const tab of [page, other]) {
    await tab.goto("./#talk");
    await expect(tab.getByRole("region", { name: "Talk to runx" })).toBeVisible();
  }
  const draft = "runx.draft.link%3Abefore%3Aprivate-device.test";
  await page.evaluate((key) => localStorage.setItem(key, "unfinished"), draft);
  retired = true;
  await page.reload();
  for (const tab of [page, other]) {
    await expect(tab.getByRole("heading", { name: "Sign in to runx" })).toBeVisible();
    await expect(tab.getByRole("region", { name: "Talk to runx" })).toHaveCount(0);
  }
  expect(await page.evaluate((key) => localStorage.getItem(key), draft)).toBe("unfinished");
  if (code === "link_sign_in_unavailable" || code === "link_session_closed") {
    retired = false;
    await page.getByRole("button", { name: "Try again" }).click();
    await expect(page.getByRole("region", { name: "Talk to runx" })).toBeVisible();
    expect(await page.evaluate((key) => localStorage.getItem(key), draft)).toBe("unfinished");
  }
});

test("a managed home withholds private views without cross-tab retirement", async ({ context, page }) => {
  await context.addInitScript(() => Object.defineProperty(window, "BroadcastChannel", { value: undefined }));
  await context.route("**/link/sign-in", (route) => route.fulfill({ json: {
    label: "Work", home: "private", role: "staff", challenge: "test", client: null,
  } }));
  await page.goto("./#talk");
  await expect(page.getByRole("alert")).toContainText("all tabs");
  await expect(page.getByRole("region", { name: "Talk to runx" })).toHaveCount(0);
});
