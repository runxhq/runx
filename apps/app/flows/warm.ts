/* Before any flow, the dev server compiles the app once, so no flow's first page waits on what every flow shares. */
import { chromium, type FullConfig } from "@playwright/test";

export default async function warm(config: FullConfig) {
  const base = config.projects[0].use.baseURL!;
  const browser = await chromium.launch();
  const page = await browser.newPage();
  await page.goto(base + "?fixture=mixed#today");
  await page.locator(".work .list .row").first().waitFor();
  for (const screen of ["#loops", "#skills", "#memory", "#settings"]) { await page.goto(base + "?fixture=mixed" + screen); await page.locator("main > *").first().waitFor(); }
  await browser.close();
}
