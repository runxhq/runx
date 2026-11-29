/* What every flow shares: the app opened on a fixture situation at a screen, and the console watched, so a flow that
   leaves an error or a warning behind fails even when the screen looks right. */
import { expect, test as base, type Locator, type Page } from "@playwright/test";

export type Situation = "mixed" | "quiet" | "trouble" | "heavy" | "fresh";
export const SITUATIONS: readonly Situation[] = ["mixed", "quiet", "trouble", "heavy", "fresh"];

/** `takes` draws the fixture as a runx reached over its relay answers: each read and command that long on its way, in ms. */
export const test = base.extend<{ open: (situation: Situation, hash?: string, takes?: number) => Promise<void> }>({
  page: async ({ page }, use) => {
    const said: string[] = [];
    page.on("console", (message) => { if (message.type() === "error" || message.type() === "warning") said.push(message.text()); });
    page.on("pageerror", (error) => said.push(error.message));
    await use(page);
    expect(said, "the console stayed quiet").toEqual([]);
  },
  open: async ({ page }, use) => {
    await use(async (situation, hash = "#today", takes = 0) => {
      await page.goto(`?fixture=${situation}${takes ? `&takes=${takes}` : ""}${hash}`);
      await expect(page.locator("#toast")).toBeAttached();
    });
  },
});
export { expect };

/** Moves to a screen by its address within the fixture drawn, as a link in the app does. */
export const to = (page: Page, hash: string) => page.evaluate((address) => { location.hash = address; }, hash);

/** Today's list, its two tabs, the item picked beside it and the panel's foot. */
export function today(page: Page) {
  const list = page.locator(".work .list");
  return {
    list,
    waiting: page.getByRole("tab", { name: /Waiting on you/ }),
    history: page.getByRole("tab", { name: "History" }),
    /** A row of the list, by words it shows. */
    row: (words: string | RegExp): Locator => list.locator(".row").filter({ hasText: words }),
    picked: list.locator(".row.on"),
    head: page.locator(".insp .ih"),
    panel: page.locator(".insp"),
    foot: page.locator(".insp footer.if"),
    primary: page.locator(".insp footer.if .btn.go"),
    toast: page.locator("#toast"),
  };
}

/** How much asks something of the person, as the list's heading counts it: what waits on them, and what's wrong that
    only they can put right. */
export async function waitingCount(page: Page): Promise<number> {
  return Number(await today(page).waiting.locator("b").textContent());
}
/** How many requests wait on the person's answer, as the day's head line counts them. */
export async function requestCount(page: Page): Promise<number> {
  const count = page.locator(".dayline .tally .you b");
  return (await count.count()) ? Number(await count.textContent()) : 0;
}
