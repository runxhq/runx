/* The cards a first loop is started from, as a person meets them on a runx that runs none of their loops yet. */
import { expect, test } from "./app.js";

test("a first morning opens on the cards; one opens in another's place, starts its loop from its skill, and put away stays away", async ({ page, open }) => {
  await open("fresh");
  const start = page.locator("dialog.start[open]"), lead = start.locator(".st-card.on");
  await expect(lead.locator("h2")).toHaveText("Outreach");
  await start.getByRole("button", { name: /^Socials/ }).click();
  await expect(lead.locator("h2")).toHaveText("Socials");
  await expect(lead.locator(".st-does li")).toHaveCount(4);
  // The arrows walk the cards, once the button pressed has gone with its card's opening, and the open card's button is
  // the loop sheet, filled from the skill it names.
  await expect(start.getByRole("button", { name: /^Socials/ })).toBeHidden();
  await page.keyboard.press("ArrowLeft");
  await page.keyboard.press("ArrowLeft");
  await expect(lead.locator("h2")).toHaveText("Outreach");
  await lead.getByRole("button", { name: /^Start outreach/ }).click();
  await expect(start).toHaveCount(0);
  await expect(page.locator("dialog.sheet-dialog[open]")).toContainText("runx/cold-outreach#batch");
  await page.keyboard.press("Escape");
  await expect(page.locator("dialog[open]")).toHaveCount(0);
});

test("a runx that runs loops opens on its day, with no cards over it", async ({ page, open }) => {
  await open("quiet");
  // Its loops drawn, runx is read, and a sheet that would open over it has.
  await expect(page.locator('a[href^="#loop/"]').first()).toBeVisible();
  await expect(page.locator("dialog.start")).toHaveCount(0);
});
