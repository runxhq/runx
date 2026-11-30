/* Every screen as a person who can't see it, or can't use a pointer, meets it: each control is named, each part of the
   page is what its role says, and what's read as words can be read. Looking at the screen is still the check of its
   design: this is the floor under it. */
import AxeBuilder from "@axe-core/playwright";

import { expect, test, today } from "./app.js";

const SCREENS = ["#today", "#loops", "#skills", "#memory", "#settings"] as const;

for (const theme of ["light", "dark"] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });
    for (const screen of SCREENS) {
      test(`${screen.slice(1)} names every control and reads at its contrast`, async ({ page, open }) => {
        await open("mixed", screen);
        await expect(page.locator("main")).not.toBeEmpty();
        const found = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa"]).analyze();
        expect(found.violations.map((v) => `${v.id}: ${v.help} (${v.nodes.length}) ${v.nodes.slice(0, 3).map((n) => n.target.join(" ")).join(" | ")}`)).toEqual([]);
      });
    }
    test("a run's result, open, names every control and reads at its contrast", async ({ page, open }) => {
      await open("mixed", "#loops");
      await page.locator("a.tr").filter({ hasText: "reflect" }).locator(".lname").click();
      await page.locator("section.page.loop .log .wake a").filter({ hasText: "Done" }).last().click();
      const result = page.getByRole("region", { name: "Result" });
      for (const part of ["findings", "proposals", "recommendations"]) await result.locator(`#result-${part} .rd-all`).click();
      await result.locator(".rd > .rd-rows > .rd-row > .rd-head").first().click();
      await expect(result.locator(".code .ln.add").first()).toBeVisible();
      const found = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa"]).analyze();
      expect(found.violations.flatMap((v) => v.nodes.map((n) => `${v.id}: ${n.target.join(" ")} ${n.failureSummary}`))).toEqual([]);
    });
    test("a skill found by the search names its methods and what each takes, and the arrow keys walk the list", async ({ page, open }) => {
      await open("mixed", "#skills");
      const search = page.getByRole("searchbox", { name: "Search skills" });
      await search.fill("web-fetch");
      await expect(page.getByRole("region", { name: "Comes with runx" }).getByRole("link", { name: /^web-fetch/ })).toHaveAttribute("aria-current", "true");
      const methods = page.getByRole("region", { name: "Methods" });
      await expect(methods.getByText("Fetch one page and extract its text")).toBeVisible();
      await expect(methods.getByText("url", { exact: true })).toBeVisible();
      await expect(methods.getByText(/· optional$/)).toBeVisible();
      const found = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa"]).analyze();
      expect(found.violations.flatMap((v) => v.nodes.map((n) => `${v.id}: ${n.target.join(" ")} ${n.failureSummary}`))).toEqual([]);
      // Cleared with Esc, the whole list is back, and the keys walk it from the search, what's open following.
      await search.press("Escape");
      await expect(search).toHaveValue("");
      const rows = page.locator(".mlist .row");
      await search.press("ArrowDown");
      await expect(rows.nth(1)).toHaveAttribute("aria-current", "true");
      await expect(page.locator(".mdetail h2")).toHaveText(await rows.nth(1).locator("b").innerText());
      await expect(search).toBeFocused();
    });
    test("the registry, a skill installed from it and a skill's run each name every control", async ({ page, open }) => {
      await open("mixed", "#skills");
      const clean = async (what: string) => {
        const found = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa"]).analyze();
        expect(found.violations.flatMap((v) => v.nodes.map((n) => `${v.id}: ${n.target.join(" ")} ${n.failureSummary}`)), what).toEqual([]);
      };
      await page.getByRole("tab", { name: "Registry" }).click();
      await page.getByRole("button", { name: /^Agent Inbox/ }).click();
      await expect(page.getByRole("button", { name: "Install in quaywise" })).toBeVisible();
      await clean("a registry skill");
      await page.getByRole("button", { name: "Install in quaywise" }).click();
      // Installed, its page is the workspace's own: its methods, a run of it, and the press that removes it.
      await expect(page.locator("#toast")).toContainText("installed ausca/agent-inbox");
      await expect(page.getByRole("region", { name: "Methods" })).toBeVisible();
      await expect(page.getByRole("button", { name: "Remove" })).toBeVisible();
      await page.locator(".skacts").getByRole("button", { name: "Run" }).click();
      const sheet = page.getByRole("dialog", { name: "Run agent-inbox" });
      await expect(sheet.getByRole("textbox", { name: /^mailbox/i })).toBeVisible();
      await clean("a skill's run");
    });
    test("Outreach's registry link opens a confirmed install in the selected workspace", async ({ page, open }) => {
      await open("mixed", "#install/fieldwork%2Foutreach%400.1.0");
      const detail = page.locator(".mdetail");
      await expect(detail.getByRole("heading", { name: "Outreach", exact: true })).toBeVisible();
      await expect(detail).toContainText("Fieldwork");
      await expect(detail).toContainText("0.1.0");
      await expect(page.locator("#toast")).not.toContainText("installed fieldwork/outreach");
      await detail.getByRole("button", { name: "Install in quaywise" }).click();
      await expect(page.locator("#toast")).toContainText("installed fieldwork/outreach 0.1.0");
      await expect(page).toHaveURL(/#skill\/fieldwork%2Foutreach%400\.1\.0$/u);
      await expect(detail.getByRole("region", { name: "Methods" })).toContainText("setup");
    });
    test("a question open beside the list names every control", async ({ page, open }) => {
      await open("mixed");
      const t = today(page);
      await t.row("Mira Castellanos").click();
      const asked = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa"]).analyze();
      expect(asked.violations.map((v) => `${v.id}: ${v.help} (${v.nodes.length}) ${v.nodes.slice(0, 3).map((n) => n.target.join(" ")).join(" | ")}`)).toEqual([]);
    });
  });
}
