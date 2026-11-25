/* Every screen in every situation, as a person reaches it: each draws with a quiet console, each item of Today and of
   History opens, and at a phone's width nothing runs off the screen's edge. */
import type { Page } from "@playwright/test";

import { expect, SITUATIONS, test, to, today, type Situation } from "./app.js";
import { overlapping, pastTheEdge, sideways } from "./layout.js";

const SCREENS = ["#today", "#loops", "#skills", "#memory", "#settings", "#talk"] as const;

/** The page reached by following the first link to a loop, and from there the first to one of its runs. */
async function aLoopAndARun(page: Page) {
  await to(page, "#loops");
  const loop = page.locator('a[href^="#loop/"]').first();
  if (!(await loop.count())) return [];
  const loopAt = (await loop.getAttribute("href"))!;
  await to(page, loopAt);
  await expect(page.locator("section.page.loop")).toBeVisible();
  const run = page.locator('section.page.loop a[href^="#run/"]').first();
  return [loopAt, ...((await run.count()) ? [(await run.getAttribute("href"))!] : [])];
}

/** A first morning, the fresh situation, opens on the cards a first loop is started from once runx is read. They're
    checked as any screen is, then put away, as a person puts them away to reach the screens under them. */
async function pastTheStart(page: Page, situation: Situation, phone = false) {
  if (situation !== "fresh") return;
  const start = page.locator("dialog.start[open]");
  await expect(start.locator(".st-card.on .btn.go")).toBeVisible();
  expect([...(phone ? [...await pastTheEdge(page), ...await sideways(page)] : []), ...await overlapping(page)], "the start cards").toEqual([]);
  await start.getByRole("button", { name: "Close" }).click();
  await expect(start).toHaveCount(0);
}

for (const situation of SITUATIONS) {
  test.describe(`${situation}`, () => {
    test("every screen draws with no words over others, and every item of Today and of History opens", async ({ page, open }) => {
      await open(situation);
      await pastTheStart(page, situation);
      for (const screen of [...SCREENS, ...(await aLoopAndARun(page))]) {
        await to(page, screen);
        await expect(page.locator("main")).not.toBeEmpty();
        expect(await overlapping(page), screen).toEqual([]);
      }
      await to(page, "#today");
      const t = today(page);
      for (const tab of [t.waiting, t.history]) {
        if (!(await tab.count())) continue;
        await tab.click();
        const rows = t.list.locator(".row");
        for (let i = 0, n = await rows.count(); i < n; i++) {
          await rows.nth(i).click();
          await expect(rows.nth(i)).toHaveClass(/\bon\b/);
          await expect(t.head).toBeVisible();
          expect(await overlapping(page), await t.head.innerText()).toEqual([]);
        }
      }
    });

    test.describe("on a phone", () => {
      test.use({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });

      test("nothing runs off the screen's edge or over other words, on any screen or any item of Today", async ({ page, open }) => {
        await open(situation);
        await pastTheStart(page, situation, true);
        for (const screen of [...SCREENS, ...(await aLoopAndARun(page))]) {
          await to(page, screen);
          await expect(page.locator("main")).not.toBeEmpty();
          expect([...await pastTheEdge(page), ...await sideways(page), ...await overlapping(page)], screen).toEqual([]);
        }
        // A memory entry opens over its list, and Back returns to it.
        await to(page, "#memory");
        const entries = page.locator(".entries .entry");
        if (await entries.count()) {
          await entries.nth(Math.min(3, (await entries.count()) - 1)).click();
          await expect(page.locator(".mem .edetail")).toBeVisible();
          expect([...await pastTheEdge(page), ...await sideways(page), ...await overlapping(page)], "a memory entry").toEqual([]);
          await page.locator(".edetail").getByRole("button", { name: "Back" }).click();
          await expect(page.locator(".mem .edetail")).toBeHidden();
          await expect(entries.first()).toBeVisible();
        }
        // A skill opens over its list, and Back returns to it; then the registry, a skill of it, and a run's sheet.
        await to(page, "#skills");
        const skills = page.locator(".mlist .row");
        await skills.first().click();
        await expect(page.locator(".mdetail h2")).toBeVisible();
        expect([...await pastTheEdge(page), ...await sideways(page), ...await overlapping(page)], "a skill").toEqual([]);
        await page.locator(".skacts").getByRole("button", { name: "Run" }).click();
        await expect(page.locator(".pal.sheet .sform")).toBeVisible();
        expect([...await pastTheEdge(page), ...await sideways(page), ...await overlapping(page)], "a skill's run").toEqual([]);
        await page.keyboard.press("Escape");
        await page.getByRole("button", { name: "All skills" }).click();
        await expect(skills.first()).toBeVisible();
        await page.getByRole("tab", { name: "Registry" }).click();
        await expect(skills.first()).toBeVisible();
        expect([...await pastTheEdge(page), ...await sideways(page), ...await overlapping(page)], "registry").toEqual([]);
        await skills.first().click();
        await expect(page.getByRole("button", { name: /^Install in / })).toBeVisible();
        expect([...await pastTheEdge(page), ...await sideways(page), ...await overlapping(page)], "a registry skill").toEqual([]);
        // A new loop's sheet, its skill picked and its form open.
        await to(page, "#loops");
        await page.locator(".ph .btn").filter({ hasText: "New loop" }).click();
        const sheet = page.locator(".pal.sheet");
        await expect(sheet).toBeVisible();
        expect([...await pastTheEdge(page), ...await sideways(page), ...await overlapping(page)], "a new loop's skills").toEqual([]);
        await sheet.locator(".picks .row").first().click();
        await expect(sheet.locator(".sform")).toBeVisible();
        expect([...await pastTheEdge(page), ...await sideways(page), ...await overlapping(page)], "a new loop's form").toEqual([]);
        await page.keyboard.press("Escape");
        await to(page, "#today");
        const t = today(page), rows = t.list.locator(".row");
        for (const tab of [t.waiting, t.history]) {
          if (!(await tab.count())) continue;
          await tab.click();
          for (let i = 0, n = await rows.count(); i < n; i++) {
            await rows.nth(i).click();
            await expect(page.locator("body.picked")).toBeAttached();
            expect([...await pastTheEdge(page), ...await sideways(page), ...await overlapping(page)], await t.head.innerText()).toEqual([]);
            await t.head.getByRole("button", { name: "Back" }).click();
            await expect(page.locator("body.picked")).toHaveCount(0);
          }
        }
      });
    });
  });
}
