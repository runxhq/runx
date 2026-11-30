/* Moving around the app as a person does: a page opened over the relay stands as it will from the press, Back returns
   them where they were, and on a phone an open item is closed before the screen is left. */
import { expect, test } from "./app.js";

test("a loop opened over the relay stands at once on what the app holds, and what only its file says comes in place", async ({ page, open }) => {
  await open("mixed", "#loops", 900);
  await page.locator("a.tr").filter({ hasText: "support" }).locator(".lname").click();
  // Its head, its days and what waits in it are the app's already: drawn from the press, while its file is read.
  await expect(page.locator(".lhead2 h1")).toHaveText("support");
  await expect(page.locator(".lc .lanes .lane")).toHaveCount(7);
  await expect(page.locator(".lmain .row")).toHaveCount(3);
  await expect(page.locator(".lside .reading")).toBeVisible();
  await expect(page.locator(".page .ph")).toHaveCount(0);
  await expect(page.locator(".lside")).toContainText("gmail: support@quaywise.example");
  await expect(page.locator(".lside .reading")).toHaveCount(0);
  // A run stands in its page's place while its record is read: its loop and when, where the page will say them.
  await page.locator(".wake a").first().click();
  await expect(page.locator(".page.run.reading .crumbs")).toContainText("support");
  await expect(page.locator(".rt h1")).toHaveText("support-triage#triage");
});

test("Back returns the person to where they were on a screen, and a screen opened anew starts at its top", async ({ page, open }) => {
  await open("heavy", "#loops");
  const table = page.locator(".table");
  await expect(page.locator("a.tr").nth(16)).toBeAttached();
  await table.evaluate((el) => { el.scrollTop = 600; });
  await page.locator("a.tr .lname").nth(16).click();
  await expect(page.locator(".lhead2")).toBeVisible();
  await page.goBack();
  await expect.poll(() => table.evaluate((el) => el.scrollTop)).toBe(600);
  await page.goForward();
  await expect(page.locator(".lhead2")).toBeVisible();
  await page.goBack();
  await expect.poll(() => table.evaluate((el) => el.scrollTop)).toBe(600);
  await page.getByRole("link", { name: /^Today/ }).click();
  await page.getByRole("link", { name: /^Loops/ }).click();
  await expect(page.locator("a.tr").first()).toBeVisible();
  expect(await table.evaluate((el) => el.scrollTop)).toBe(0);
});

test.describe("on a phone", () => {
  test.use({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });

  test("Back closes an open item before it leaves Today, as the window's own back arrow does", async ({ page, open }) => {
    await open("mixed", "#loops");
    await expect(page.locator("a.tr").first()).toBeVisible();
    await page.evaluate(() => { location.hash = "#today"; });
    const row = page.locator(".work .list .row").nth(3), picked = () => page.evaluate(() => document.body.classList.contains("picked"));
    await row.tap();
    await expect.poll(picked).toBe(true);
    await page.goBack();
    await expect.poll(picked).toBe(false);
    await expect(page).toHaveURL(/#today$/);
    await row.tap();
    await expect.poll(picked).toBe(true);
    await page.locator(".insp .ih .back").tap();
    await expect.poll(picked).toBe(false);
    await page.goBack();
    await expect(page).toHaveURL(/#loops$/);
  });

  test("the item open over Today opens again when the page is reloaded, never another", async ({ page, open }) => {
    await open("mixed");
    const on = () => page.locator(".work .list .row.on").textContent();
    await page.locator(".work .list .row").nth(3).tap();
    const was = await on();
    expect(was).not.toBe(await page.locator(".work .list .row").first().textContent());
    // The place keeps the item once it's open, which a reload then reads.
    await expect.poll(() => page.evaluate(() => typeof history.state?.picked === "string")).toBe(true);
    await page.reload();
    await expect.poll(() => page.evaluate(() => document.body.classList.contains("picked"))).toBe(true);
    await expect.poll(on).toBe(was);
  });

  test("a decision open over History opens again in History when the person comes back to it", async ({ page, open }) => {
    await open("mixed");
    const history = page.getByRole("tab", { name: "History" }), on = () => page.locator(".work .list .row.on").textContent();
    const picked = () => page.evaluate(() => document.body.classList.contains("picked"));
    // Something decided first: the first item approved, and the list come back to.
    await page.locator(".work .list .row").first().tap();
    await page.locator(".insp footer.if .btn.go").tap();
    await expect(page.locator("#toast")).toBeVisible();
    if (await picked()) await page.locator(".insp .ih .back").tap();
    await expect.poll(picked).toBe(false);
    await history.tap();
    await page.locator(".work .list .row").first().tap();
    const was = await on();
    await expect.poll(() => page.evaluate(() => window.history.state?.tab)).toBe("history");
    // Away and back: the place opens that decision again, in History, never Today's first item.
    await page.evaluate(() => { location.hash = "#loops"; });
    await expect(page).toHaveURL(/#loops$/);
    await page.goBack();
    await expect.poll(picked).toBe(true);
    await expect(history).toHaveAttribute("aria-selected", "true");
    await expect.poll(on).toBe(was);
  });
});
