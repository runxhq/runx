/* Talk to runx, as the person uses it: one conversation with runx, each thing said answered by a run, with what that run
   did and what it asks drawn where it is; and one box for it, from anywhere. */
import { expect, test } from "./app.js";
import { overlapping } from "./layout.js";

test("the thread is what was said and, under each, the run that answered: how it worked, what it woke, what it said", async ({ page, open }) => {
  await open("mixed", "#talk");
  const turns = page.locator(".thread .t-turn");
  await expect(turns).toHaveCount(7);
  // A turn that woke a loop shows that loop's run, as its history has it, and the run opens.
  const ran = turns.filter({ hasText: "run inbox-brief now" });
  await expect(ran.locator(".t-woke .wake")).toContainText("runx ran");
  await expect(ran.locator(".t-woke .wake code")).toHaveCount(0);
  // One that ran another of a loop's methods names the method its run ran, there and in that loop's history.
  const method = turns.filter({ hasText: "draft one for Priya Shah" }).locator(".t-woke .wake");
  await expect(method).toContainText("runx ran");
  await expect(method.locator("code")).toHaveText("prepare");
  await expect(ran.locator(".t-says li")).toHaveCount(2);
  // How it worked opens to its calls, as its run's page lists them.
  await ran.locator(".t-work").click();
  await expect(ran.locator(".trail li").first()).toBeVisible();
  // A skill call's own run is drawn under it: memory's index, with what it read.
  await expect(ran.locator(".trail li.nested li")).toHaveCount(2);
  await expect(ran.locator(".trail li.nested").first()).toContainText("private/key.list");
  // What was said about a loop names the loop, and the last thing said is still being answered.
  await expect(turns.filter({ hasText: "cut 2.4.0 from main" }).locator(".t-about")).toContainText("releases");
  await expect(turns.last().locator(".t-live")).toBeVisible();
  await expect(page.getByRole("button", { name: "Stop the run answering" })).toBeVisible();
});

test("what's said while the turn before it is open waits for the next run, and says what that turn waits on", async ({ page, open }) => {
  await open("heavy", "#talk");
  const queued = page.locator(".thread .t-turn").filter({ hasText: "which of them can wait" });
  await expect(queued.locator(".t-none")).toHaveText("No run has taken it yet: the turn before it is still at work.");
  await expect(queued.locator(".t-none")).not.toHaveClass(/\bbad\b/);
});

test("a turn that retried a loop shows the run its retry started, and the run names who retried it", async ({ page, open }) => {
  await open("quiet", "#talk");
  const retried = page.locator(".thread .t-turn").filter({ hasText: "try deps-audit again" }).locator(".t-woke .wake");
  await expect(retried.locator(".who")).toHaveText("retried");
  await expect(retried.locator(".who")).toHaveAttribute("title", "retried by runx");
  await retried.locator("a").click();
  await expect(page.locator("section.page.run")).toContainText("its clock, retried by runx");
});

test("what's told is in the thread at once; said about a loop with @, it's in that loop's history too", async ({ page, open }) => {
  await open("mixed", "#talk");
  const box = page.getByPlaceholder("Talk to runx"), turns = page.locator(".thread .t-turn");
  await box.fill("@out");
  await page.keyboard.press("Enter");
  await expect(page.locator(".composer .t-about")).toContainText("outreach");
  await box.fill("why did you hold Marcus?");
  await page.keyboard.press("Enter");
  await expect(turns).toHaveCount(8);
  await expect(turns.last()).toContainText("why did you hold Marcus?");
  await expect(turns.last().locator(".t-about")).toContainText("outreach");
  await expect(page.locator("#toast")).toContainText("told runx, about outreach");
  // What it was about went with it: the next thing said is to runx itself.
  await expect(page.locator(".composer .t-about")).toHaveCount(0);
  await turns.last().locator(".t-about").click();
  await expect(page.locator("section.page.loop .log li.told").first()).toContainText("why did you hold Marcus?");
});

test("a turn that asks for an approval is answered where it asks, and leaves what waits", async ({ page, open }) => {
  await open("heavy", "#talk");
  const turn = page.locator(".thread .t-turn").filter({ hasText: "pay Harbor the October haulage invoice" });
  await expect(turn.locator(".t-live")).toHaveText("Waiting on you");
  await expect(turn.locator(".asked")).toContainText("Harbor Logistics Pty Ltd");
  await turn.locator(".asked").getByRole("button", { name: /^Pay AUD 1,240.00/ }).click();
  await expect(page.locator("#toast")).toContainText("Approved");
  await expect(turn.locator(".asked")).toHaveCount(0);
});

test("a change runx makes to a loop is a proposal of its turn, accepted in the thread and the same in what waits", async ({ page, open }) => {
  await open("mixed", "#talk");
  const turn = page.locator(".thread .t-turn").filter({ hasText: "refunds over AUD 500" });
  await expect(turn.locator(".t-about")).toContainText("support");
  await expect(turn.locator(".asked .propose")).toContainText("Change support");
  await turn.locator(".asked").getByRole("button", { name: /^Accept the change/ }).click();
  await expect(page.locator("#toast")).toContainText("Accepted");
  await expect(turn.locator(".asked")).toHaveCount(0);
  // The decision stays where it was asked, a line saying what it was and what the person said.
  await expect(turn.locator(".t-dec")).toHaveCount(1);
  await expect(turn.locator(".t-dec")).toContainText("Change support");
  await expect(turn.locator(".t-dec")).toContainText("Accepted");
  await page.evaluate(() => { location.hash = "#today"; });
  await expect(page.locator(".list .row", { hasText: "Change support" })).toHaveCount(0);
});

test("a skill runx makes for itself is saved on the person's approval, its files shown as they'll be written", async ({ page, open }) => {
  await open("heavy", "#talk");
  const turn = page.locator(".thread .t-turn").filter({ hasText: "rate card" });
  await expect(turn.locator(".t-live")).toHaveText("Waiting on you");
  await expect(turn.locator(".t-says")).toContainText("4 of 4 cases");
  await expect(turn.locator(".asked .files li")).toHaveCount(3);
  await expect(turn.locator(".asked .ln.add").first()).toHaveCSS("display", "block");
  // A skill from the registry is installed the same way: the command's approval says what it does and what it's given.
  const install = page.locator(".thread .t-turn").filter({ hasText: "install the redact-pii skill" });
  await expect(install.locator(".asked .gate .what")).toHaveText("Install a registry skill in a workspace to keep it there, verified as it's written. Running one needs no install.");
  await expect(install.locator(".asked .gate .facts")).toContainText("proof/redact-pii");
  await install.locator(".asked").getByRole("button", { name: /^Decline/ }).click();
  await expect(install.locator(".asked")).toHaveCount(0);
});

test("a search nothing can serve asks, in the thread, for any one of its slot's connectors, the free one first", async ({ page, open }) => {
  await open("heavy", "#talk");
  const asked = page.locator(".thread .t-turn").filter({ hasText: "Rust 2024 edition" }).locator(".asked");
  await expect(asked).toContainText("Connect one for search");
  const rows = asked.locator(".slot-list > li");
  // runx's browser first: free, no account; then Exa, with its price.
  await expect(rows.first()).toContainText("runx's browser");
  await expect(rows.first()).toContainText("Free");
  await expect(rows.nth(1)).toContainText("$0.014 a search");
  // Connecting takes the run on by itself, so nothing offers to continue it by hand.
  await expect(asked.getByRole("button", { name: "Continue run" })).toHaveCount(0);
  // Choosing Exa opens its key's entry at once, under what the conversation may spend a day.
  await rows.nth(1).getByRole("button", { name: "Connect" }).click();
  const spend = asked.locator(".slot-spend");
  await expect(spend).toContainText("Talk to runx may spend up to");
  await expect(asked.getByRole("textbox", { name: "Stored secret name" })).toBeVisible();
  // A limit that doesn't read, or of nothing, is refused where it's typed, and nothing can be connected until it reads.
  const limit = spend.getByRole("textbox");
  for (const typed of ["abc", "0", "-5"]) {
    await limit.fill(typed);
    await expect(spend.getByRole("alert")).toBeVisible();
    await expect(asked.getByRole("button", { name: "Enter secret on host" })).toBeDisabled();
  }
  // A comma decimal reads as the person means it.
  await limit.fill("1,50");
  await expect(spend).toContainText("About 107 searches a day");
  // What the card folds is drawn clear of what follows it once it's open.
  await asked.getByText("Review permissions").click();
  await expect(asked).toContainText("search.read");
  expect(await overlapping(page)).toEqual([]);
  // Changing their mind, the person uses runx's browser: it's connected at a press, and the turn goes on to answer,
  // its search served by the browser.
  await asked.getByRole("button", { name: "Change" }).click();
  await rows.first().getByRole("button", { name: "Use" }).click();
  const turn = page.locator(".thread .t-turn").filter({ hasText: "Rust 2024 edition" });
  await expect(turn.locator(".slot-choice")).toHaveCount(0);
  await expect(turn).toContainText("shipped with Rust 1.85");
  await expect(turn).not.toContainText("ended without a reply");
});

test("asked to use a connector, the conversation connects it in runx's own form, with what it may spend a day", async ({ page, open }) => {
  await open("heavy", "#talk");
  const asked = page.locator(".thread .t-turn").filter({ hasText: "use Exa for my web searches" }).locator(".asked");
  await expect(asked).toContainText("Connect Exa");
  await expect(asked.locator(".slot-spend")).toContainText("Talk to runx may spend up to");
  await expect(asked.locator(".slot-spend")).toContainText("$0.014 a search");
  await expect(asked.getByRole("button", { name: "Use an API key" })).toBeVisible();
  expect(await overlapping(page)).toEqual([]);
});

test("a call a slot served names its connector, and the one passed over says why", async ({ page, open }) => {
  await open("quiet", "#talk");
  const turn = page.locator(".thread .t-turn").filter({ hasText: "PostgreSQL 18" });
  await turn.locator(".t-work").click();
  await expect(turn.locator(".trail .cchip").filter({ hasText: "runx's browser" })).toHaveCount(1);
  await expect(turn.locator(".trail li.passed")).toContainText("Talk to runx may spend $0 a day");
});

test("Stop ends the turn answering, which then says it was stopped; a turn the model failed says why", async ({ page, open }) => {
  await open("mixed", "#talk");
  const turns = page.locator(".thread .t-turn");
  await page.getByRole("button", { name: "Stop the run answering" }).click();
  await expect(turns.last()).toContainText("You stopped it before it replied.");
  await expect(page.getByRole("button", { name: "Stop the run answering" })).toHaveCount(0);
  await open("trouble", "#talk");
  await expect(turns.filter({ hasText: "October summary" })).toContainText("Its model couldn't answer before it replied: the model at 127.0.0.1:8080 refused the connection.");
  await expect(turns.last()).toContainText("No run has taken it yet: the model can't be reached.");
  await expect(turns.filter({ hasText: "what's overdue" })).toHaveCount(0);
});

test("the conversation is Talk to runx's, never one of the person's loops, and its runs are on the day under that name", async ({ page, open }) => {
  await open("mixed", "#today");
  await expect(page.locator(".chart .lane .ll", { hasText: "Talk to runx" })).toHaveCount(1);
  await expect(page.locator(".sloops a > span")).not.toHaveCount(0);
  await expect(page.locator(".sloops a > span", { hasText: /^runx$/ })).toHaveCount(0);
  await page.evaluate(() => { location.hash = "#loops"; });
  await expect(page.locator("section.page.loops .tr .lname b.nm")).not.toHaveCount(0);
  await expect(page.locator("section.page.loops .tr .lname b.nm", { hasText: /^runx/ })).toHaveCount(0);
  // Its lane on the day opens Talk to runx itself, and so does an address of it as a loop: it has no loop page.
  await page.evaluate(() => { location.hash = "#today"; });
  await page.locator(".chart .lane a.ll", { hasText: "Talk to runx" }).click();
  await expect(page.locator("section.page.talk")).toBeVisible();
  await page.evaluate(() => { location.hash = "#today"; });
  await page.evaluate(() => { location.hash = "#loop/ws_7c21e0a94f3b8d6c1e5a2f907b4d3c18/runx"; });
  await expect(page.locator("section.page.talk")).toBeVisible();
  await expect(page).toHaveURL(/#talk$/);
});

test("⌘K goes to Talk to runx from anywhere, and Esc goes back where the person was", async ({ page, open }) => {
  await open("mixed", "#memory");
  await expect(page.locator("section.page.memory")).toBeVisible();
  await page.keyboard.press("ControlOrMeta+k");
  await expect(page.getByPlaceholder("Talk to runx")).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(page.locator("section.page.memory")).toBeVisible();
});
