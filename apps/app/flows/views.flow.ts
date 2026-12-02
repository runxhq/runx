/* A skill's page, opened from Views: it runs under the app's own policy, set first in its document, and still lays out
   what its skill's read returns through the app. */
import { test as bare } from "@playwright/test";

import { expect, test, to } from "./app.js";

test("a skill's page runs under the app's policy and still reads its skill", async ({ page, open }) => {
  await open("mixed");
  await to(page, "#views");
  await page.locator('a[href^="#views/"]').first().click();
  const frame = page.frameLocator("iframe.view-frame");
  // Its read came back through the app and was laid out.
  await expect(frame.locator(".card").first()).toBeVisible();
  // The first thing in its head is the app's policy, as the browser parsed it, so nothing of the page's runs before it.
  const first = await frame.locator("head > :first-child").evaluate((element) => [element.getAttribute("http-equiv"), element.getAttribute("content")]);
  expect(first[0]).toBe("Content-Security-Policy");
  expect(first[1]).toContain("default-src 'none'");
});

// The app's own policy, which its skills' pages inherit: it reaches no origin but its own. The browser says each
// refusal on the console, so this flow is the one that leaves it unwatched: every other stays quiet under the policy.
bare("the app connects to no origin but its own", async ({ page }) => {
  await page.goto("?fixture=mixed#today");
  const refused = await page.evaluate(() => new Promise<string>((resolve) => {
    addEventListener("securitypolicyviolation", (event) => resolve(event.effectiveDirective), { once: true });
    void fetch("https://elsewhere.example/").catch(() => undefined);
  }));
  expect(refused).toBe("connect-src");
});
