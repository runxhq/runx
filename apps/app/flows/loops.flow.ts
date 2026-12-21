/* A loop as the person keeps it: told something, run now, made from a skill and started, edited, each said on its page
   at once and in their words. */
import type { Page } from "@playwright/test";

import { expect, test, to, today } from "./app.js";
import { overlapping, pastTheEdge, sideways } from "./layout.js";

/** A loop's row on Loops, pressed on its name as a person does: a mark in the row's day opens that run on Today. */
const openLoop = (page: Page, name: string) => page.locator("a.tr").filter({ hasText: name }).locator(".lname").click();

/** The Loop setup from Reflect's page, with its brief and reader filled. */
async function aNewLoop(page: Page) {
  await page.locator(".mlist .row").filter({ hasText: "reflect" }).click();
  await page.locator(".skacts").getByRole("button", { name: "Set up loop" }).click();
  const sheet = page.locator(".pal.sheet");
  await expect(sheet).toBeVisible();
  // Its name is the field runx needs first: left empty, the field says so and nothing is made.
  await sheet.getByPlaceholder("lowercase, digits and hyphens").fill("");
  await sheet.getByRole("button", { name: "Make", exact: true }).click();
  await expect(sheet.locator("[aria-invalid=true]").first()).toBeVisible();
  await sheet.getByPlaceholder("lowercase, digits and hyphens").fill("watch-docs");
  await sheet.getByPlaceholder(/What it's for/).fill("Read the docs page each morning and say what changed.");
  await sheet.getByRole("textbox", { name: /^since/i }).fill("1d");
  if (!(await sheet.locator(".wake").count())) {
    await sheet.getByRole("button", { name: "Add a wake" }).click();
    await sheet.getByRole("spinbutton", { name: "How often" }).fill("1");
  }
  return sheet;
}

test("a loop's page says what it's for, how it's checked and revised, and when its job is over", async ({ page, open }) => {
  await open("mixed", "#loops");
  await openLoop(page, "outreach");
  const goal = page.locator(".lside .blk").filter({ has: page.getByRole("heading", { name: "What it's for" }) });
  await expect(goal).toContainText("Five positive replies a fortnight, from people who fit.");
  await expect(goal).toContainText("cold-outreach#measure over 14d");
  await expect(goal).toContainText("strategise");
  await expect(goal).toContainText("2027-03-31");
});

test("what's told to a loop is in its History at once, in the person's words, with the run that takes it", async ({ page, open }) => {
  await open("mixed", "#loops");
  await openLoop(page, "outreach");
  const log = page.locator("section.page.loop .log").last(), box = page.getByPlaceholder("Talk to outreach");
  // The box says who answers, as runx says it: this loop's method answers no message, so runx does, about it.
  await expect(page.locator(".lmain .composer .c-who")).toHaveText("runx answers, about outreach");
  await box.fill("Hold Fremantle until Monday");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(log.locator("li.told").first()).toContainText("Hold Fremantle until Monday");
  await expect(log.locator("li.told").first()).toContainText("you");
  await expect(log.locator("li.told").first().locator(".t-work.live")).toBeVisible();
  await expect(box).toHaveValue("");
  // An earlier message keeps what runx said back, under the person's words.
  await expect(log.locator("li.told").filter({ hasText: "stop opening with our own numbers" }).locator(".t-says")).toContainText("You declined 3 of the 9 drafts");
});

test("a loop's latest runs say how they've ended since one ended otherwise, and a run of another method names it", async ({ page, open }) => {
  await open("mixed", "#loops");
  await openLoop(page, "deps-audit");
  const runs = page.locator("section.page.loop .blk").filter({ hasText: "Its last 10 runs" });
  await expect(runs.locator("dt").first()).toHaveText("Last 3");
  await expect(runs.locator("dd.bad").first()).toContainText(/^Failed · since /);
  // outreach's history has the run of its prepare method a turn of the conversation started.
  await page.evaluate(() => { location.hash = "#loops"; });
  await openLoop(page, "outreach");
  await expect(page.locator("section.page.loop .log .wake code").filter({ hasText: "prepare" })).toHaveCount(1);
});

test("a run's page draws the run each skill call started under that call, two of one skill apart", async ({ page, open }) => {
  await open("mixed", "#loops");
  await openLoop(page, "outreach");
  await page.locator("section.page.loop .log .wake a").filter({ hasText: "Done" }).last().click();
  const qualify = page.locator(".rounds .round").filter({ hasText: "qualify" });
  // Memory read twice in one step: each read's run under its own call, never merged into one.
  await expect(qualify.locator(".trail li.nested")).toHaveCount(2);
  await expect(qualify.locator(".trail li.nested").nth(0)).toContainText("a91d33f0");
  await expect(qualify.locator(".trail li.nested").nth(1)).toContainText("4be17c02");
  // The whole heading is a keyboard-operated disclosure and collapsed steps align.
  const heads = page.locator(".round-head");
  for (const head of await heads.all()) if (await head.getAttribute("aria-expanded") === "true") await head.click();
  const heights = await heads.evaluateAll((buttons) => buttons.map((button) => button.getBoundingClientRect().height));
  expect(new Set(heights).size).toBe(1);
  const heading = qualify.locator(".round-head");
  await expect(heading).toHaveAttribute("aria-expanded", "false");
  await expect(qualify.locator(".trail li.nested")).toHaveCount(0);
  await heading.press("Space");
  await expect(heading).toHaveAttribute("aria-expanded", "true");
  await expect(qualify.locator(".trail li.nested")).toHaveCount(2);
  // A started run's steps are no rounds of the run's own.
  await expect(page.locator(".rounds .round header code").filter({ hasText: /^read$/ })).toHaveCount(0);
});

test("a run's result reads by its parts: its lists as rows that open, what it refers to as links, a change as its diff", async ({ page, open }) => {
  await open("mixed", "#loops");
  await openLoop(page, "reflect");
  await page.locator("section.page.loop .log .wake a").filter({ hasText: "Done" }).last().click();
  const result = page.getByRole("region", { name: "Result" });
  // Each list it holds is a section under its name with how many, in the order it lists them; what it holds beside
  // them is a row.
  await expect(result.locator(".rd-sec > h3")).toHaveText([/^Recommendations2/, /^Proposals2/, /^Findings3/]);
  await expect(result.locator(".rd > .rd-rows > .rd-row")).toContainText(["Window"]);
  await expect(result.locator("pre")).toHaveCount(0);
  const heights = await result.locator("button.rd-head").evaluateAll((buttons) => buttons.map((button) => button.getBoundingClientRect().height));
  expect(new Set(heights).size).toBe(1);
  const windowRow = result.locator("#result-window");
  const windowJump = result.getByRole("navigation", { name: "Parts of the result" }).getByRole("button", { name: "Window" });
  await windowJump.click();
  await expect(windowRow.locator(":scope > .rd-head")).toHaveAttribute("aria-expanded", "true");
  await expect(windowRow.locator(":scope > .rd-body")).toBeVisible();
  // A row says its item's fields in their order while it's closed, and opens to all of it: its words under their
  // names, and what it cites.
  const rows = result.locator("#result-recommendations .rd-row"), first = rows.first();
  await expect(first.locator(".rd-says")).toContainText("Change");
  await expect(first.locator(".rd-says")).toContainText("read the lead's latest news before it drafts");
  await expect(first.locator(".rd-body")).toHaveCount(0);
  await first.locator("> .rd-head").click();
  await expect(first.locator(".rd-body")).toContainText("Compare how many of a week's drafts you decline");
  // An address of runx's own leads to what it names, from the open item: a row's head is one button, with no link in it.
  await expect(first.locator(".rd-refs a").first()).toHaveAttribute("href", /^#loop\/[^/]+\/outreach$/);
  await expect(result.locator(".rd-head a")).toHaveCount(0);
  // Every row of a list opens and closes from its heading, which says what's left to do whichever way each row got
  // there: with every row opened by hand, it closes them.
  const all = result.locator("#result-recommendations .rd-all");
  await expect(all).toHaveText("Open all");
  await rows.nth(1).locator("> .rd-head").click();
  await expect(all).toHaveText("Close all");
  await all.click();
  await expect(result.locator("#result-recommendations .rd-body")).toHaveCount(0);
  await all.click();
  await expect(result.locator("#result-recommendations .rd-body")).toHaveCount(2);
  await all.click();
  // A check says whether it was met in its row: what an item holds directly is read after its own fields.
  await expect(result.locator("#result-findings .rd-row").first().locator(".rd-says")).toContainText(/Met\s*No/);
  // An item that holds a change says what it adds and takes beside its fields, and opens to its diff.
  const proposal = result.locator("#result-proposals .rd-row").first();
  await expect(proposal.locator(".rd-says")).toContainText("Open outreach drafts with a fact about the company");
  await expect(proposal.locator(".rd-diff")).toHaveText("+1−1");
  await proposal.locator("> .rd-head").click();
  await expect(proposal.locator(".code .ln.add")).toContainText("Open with a fact about their company");
  // A part is a press away from the result's head.
  await result.getByRole("navigation", { name: "Parts of the result" }).getByRole("button", { name: /^Findings/ }).click();
  await expect(result.locator("#result-findings")).toBeInViewport();
  // Open as it is, nothing in it runs over other words or off the screen, at this width or a phone's.
  await result.locator("#result-findings .rd-all").click();
  expect(await overlapping(page)).toEqual([]);
  await page.setViewportSize({ width: 390, height: 844 });
  expect([...await pastTheEdge(page), ...await sideways(page), ...await overlapping(page)]).toEqual([]);
});

test("a run's page says what it asked: each request that waits leads to itself in Today, and what was answered opens as it was answered", async ({ page, open }) => {
  // A run that waits on four requests, entered from its loop with nothing picked in Today: its second leads to itself.
  await open("mixed", "#loops");
  await openLoop(page, "outreach");
  await page.locator("section.page.loop .log .wake a").filter({ hasText: "Waiting on you" }).last().click();
  const asked = page.getByRole("region", { name: "What it asked" }), t = today(page);
  await expect(asked.locator(".rd-row.wait")).toHaveCount(4);
  await expect(asked.locator(".rd-row.wait").nth(1)).toContainText("waiting on you");
  const second = await asked.locator(".rd-row.wait").nth(1).locator(".rd-title").innerText();
  await asked.locator(".rd-row.wait").nth(1).locator(".rd-head").click();
  await expect(t.picked).toContainText(second);
  // A request answered reads on its run's page as what was said, by whom, and opens to what was asked, as approved.
  await t.row("Never state how many forwarders use Quaywise.").click();
  await t.primary.click();
  await t.history.click();
  await t.row("Never state how many forwarders use Quaywise.").click();
  await t.foot.getByRole("link", { name: "Open run" }).click();
  const row = asked.locator(".rd-row").first();
  await expect(asked.locator(".rd-row.wait")).toHaveCount(0);
  await expect(row.locator(".rd-says")).toContainText("Approved");
  await expect(row.locator(".rd-says")).toContainText("you,");
  await row.locator("> .rd-head").click();
  await expect(row.locator(".rd-body .remember blockquote")).toContainText("don't mention how many forwarders we work with");
  // Changes asked of what a model made read on its run's page with the person's words, beside what it made again.
  await to(page, "#today");
  await t.waiting.click();
  await t.row("Reject overlapping dock windows").click();
  await t.foot.getByRole("button", { name: "Ask for changes" }).click();
  await t.foot.locator(".reason").fill("Keep the 5-minute buffer between windows");
  await t.foot.getByRole("button", { name: "Ask for changes" }).click();
  await expect(t.toast).toContainText("Asked for changes");
  await t.row("Reject overlapping dock windows").click();
  await t.head.getByRole("link", { name: /Record/ }).click();
  await expect(asked.locator(".rd-row.wait")).toHaveCount(1);
  const changed = asked.locator(".rd-row").filter({ hasText: "Asked for changes" });
  // Its mark is the size every row's is: what was said never takes the row's width from what was asked.
  expect((await changed.locator(".rd-n").boundingBox())!.width).toBeLessThan(30);
  await changed.locator("> .rd-head").click();
  await expect(changed.locator(".rd-body")).toContainText("What you asked to change");
  await expect(changed.locator(".rd-body .msaid")).toHaveText("Keep the 5-minute buffer between windows");
});

test("with nothing typed there's nothing to send", async ({ page, open }) => {
  await open("mixed", "#loops");
  await openLoop(page, "outreach");
  await expect(page.locator("section.page.loop .log li").first()).toBeVisible();
  const before = await page.locator("section.page.loop .log li.told").count();
  await expect(page.getByRole("button", { name: "Send" })).toBeDisabled();
  await page.getByPlaceholder("Talk to outreach").press("Enter");
  await expect(page.locator("section.page.loop .log li.told")).toHaveCount(before);
});

test("Run now starts a run the loop's History shows running", async ({ page, open }) => {
  await open("mixed", "#loops");
  await openLoop(page, "inbox-brief");
  const log = page.locator("section.page.loop .log").last(), runs = log.locator("li:not(.msg):not(.dec)");
  await expect(runs.first()).toBeVisible();
  const before = await runs.count();
  await page.locator(".lacts").getByRole("button", { name: "Run now" }).click();
  await expect(page.locator("#toast")).toHaveText("request queued for inbox-brief");
  await expect(runs).toHaveCount(Math.min(before + 1, 14));
  await expect(runs.first()).toContainText("Running");
});

test("a loop made from a skill and not started says so, and starts from its page", async ({ page, open }) => {
  await open("mixed", "#skills");
  const sheet = await aNewLoop(page);
  await sheet.getByRole("button", { name: "Make", exact: true }).click();

  await expect(sheet).toHaveCount(0);
  await expect(page.locator("section.page.loop h1")).toHaveText("watch-docs");
  await expect(page.locator(".lhead2")).toContainText("Not started");
  const start = page.locator(".lacts").getByRole("button", { name: "Start" });
  await expect(start).toHaveClass(/\bgo\b/);
  await start.click();
  await expect(page.locator(".lhead2")).not.toContainText("Not started");
  await expect(page.locator(".lacts").getByRole("button", { name: "Stop" })).toBeVisible();
});

test("Make and start opens the loop on its page, running, and says so in runx's words", async ({ page, open }) => {
  await open("mixed", "#skills");
  const sheet = await aNewLoop(page);
  await sheet.getByRole("button", { name: "Make and start" }).click();
  await expect(sheet).toHaveCount(0);
  await expect(page.locator("section.page.loop h1")).toHaveText("watch-docs");
  await expect(page.locator("#toast")).toHaveText("started watch-docs");
  await expect(page.locator(".lhead2")).not.toContainText("Not started");
});

test("Make and start groups shared connection setup and waits for the other connection", async ({ page, open }) => {
  await open("mixed", "#skills");
  const sheet = await aNewLoop(page);
  await sheet.getByPlaceholder("lowercase, digits and hyphens").fill("team-calendar");
  await sheet.getByRole("button", { name: "Make and start" }).click();
  const setup = sheet.getByRole("region", { name: "Setup required" });
  await expect(setup).toContainText("Events, Feeds poll");
  await expect(setup.getByRole("button", { name: "Connect Calendar" })).toHaveCount(1);
  // Each connection is a row of the checklist, the one being set up open under it.
  const step = (name: string) => setup.locator("button.conn-row").filter({ has: page.locator(".conn-name > b", { hasText: new RegExp(`^${name}$`) }) });
  // A connector a key is the only way into opens its entry at once.
  await step("Mail").click();
  await setup.getByRole("textbox", { name: "Key name" }).fill("mail-test");
  await step("Calendar").click();
  await step("Mail").click();
  await expect(setup.getByRole("textbox", { name: "Key name" })).toHaveValue("mail-test");
  await expect(setup.getByRole("button", { name: "Open the secure prompt" })).toBeEnabled();
  await step("Calendar").click();
  await setup.getByRole("button", { name: "Connect Calendar" }).click();
  await expect(setup.getByRole("link", { name: "Open Calendar", exact: true })).toBeVisible();
  await page.keyboard.press("Escape");
  await page.locator(".sloops").getByRole("link", { name: "team-calendar" }).click();
  await page.getByRole("button", { name: "Check setup" }).click();
  const restored = setup.getByRole("link", { name: "Open Calendar again" });
  await expect(restored).toHaveAttribute("href", "https://example.invalid/authorize");
  await page.context().route("https://example.invalid/authorize", (route) => route.fulfill({
    contentType: "text/html", body: "<h1>Provider authorization complete</h1>",
  }));
  const opened = page.waitForEvent("popup");
  await restored.click();
  const provider = await opened;
  await expect(provider.getByRole("heading", { name: "Provider authorization complete" })).toBeVisible();
  await provider.close();
  await page.bringToFront();
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  await expect(setup).toContainText("Inbox");
  const done = setup.locator(".conn.done");
  await expect(done).toContainText("Calendar");
  await expect(done).toContainText("Connected");
  await expect(setup.getByRole("textbox", { name: "Key name" })).toHaveValue("mail-test");
  await setup.getByRole("button", { name: "Open the secure prompt" }).click();
  await expect(setup.getByText("Type the key into the prompt on the runx host", { exact: false })).toBeVisible();
  await setup.getByRole("button", { name: "Use this key" }).click();
  await expect(sheet.getByRole("status")).toHaveText("team-calendar is ready to start");
  await page.keyboard.press("ControlOrMeta+Enter");
  await expect(sheet.getByRole("button", { name: "Start loop" })).toBeEnabled();
  await sheet.getByRole("button", { name: "Start loop" }).click();
  await expect(sheet).toHaveCount(0);
  await expect(page.locator("section.page.loop h1")).toHaveText("team-calendar");
  await expect(page.locator(".lhead2")).not.toContainText("Not started");
});

test("a draft survives a reload, resumes from Loops and can be discarded", async ({ page, open }) => {
  await open("mixed", "#skills");
  const sheet = await aNewLoop(page);
  const brief = sheet.getByPlaceholder(/What it's for/);
  await sheet.getByPlaceholder("lowercase, digits and hyphens").fill("team-calendar");
  await brief.fill("Recover the unsaved configuration.");
  await expect(sheet.getByRole("status")).toHaveText("Draft saved on this device");
  await page.keyboard.press("Escape");
  await to(page, "#loops");
  await page.reload();
  await page.getByRole("button", { name: "Resume draft" }).click();
  await expect(brief).toHaveValue("Recover the unsaved configuration.");
  await sheet.getByRole("button", { name: "Make and start" }).click();
  await sheet.getByRole("button", { name: "Finish later" }).click();
  await to(page, "#loops");
  await page.getByRole("link", { name: /team-calendar.*Set up/ }).click();
  await expect(sheet.getByRole("button", { name: "Start loop" })).toBeDisabled();
  await sheet.getByRole("button", { name: "Discard setup" }).click();
  await sheet.getByRole("button", { name: "Keep it" }).click();
  await expect(sheet.getByRole("button", { name: "Discard setup" })).toBeVisible();
  await sheet.getByRole("button", { name: "Discard setup" }).click();
  await sheet.getByRole("button", { name: "Discard draft" }).click();
  await expect(page.getByRole("link", { name: /team-calendar/ })).toHaveCount(0);
  await expect(page.getByRole("main").getByRole("button", { name: "New loop" })).toBeVisible();
});

test("an edit to a loop's brief is on its page once saved", async ({ page, open }) => {
  await open("mixed", "#loops");
  await openLoop(page, "weekly-digest");
  await page.locator(".lacts").getByRole("button", { name: "Edit" }).click();
  const sheet = page.locator(".pal.sheet"), brief = sheet.getByPlaceholder(/What it's for/);
  await expect(brief).not.toHaveValue("");
  await brief.fill("A Friday note to customers: what shipped, in five lines.");
  await sheet.getByRole("button", { name: /^Save/ }).click();
  await expect(sheet).toHaveCount(0);
  await expect(page.locator(".lhead2 .brief")).toHaveText("A Friday note to customers: what shipped, in five lines.");
});

test("a notice opens its named action with the loop and notice inputs", async ({ page, open }) => {
  await open("mixed", "#loops");
  await openLoop(page, "outreach");
  await page.getByRole("button", { name: "Draft for Jordan" }).click();
  const sheet = page.getByRole("dialog", { name: "Run prepare on outreach" });
  await expect(sheet.getByRole("textbox", { name: /^Lead\b/i })).toHaveValue("Jordan Example");
  await expect(sheet.getByRole("textbox", { name: /^Offer\b/i })).toHaveValue("quaywise pilot");
  await expect(sheet.getByRole("textbox", { name: /^Sender\b/i })).toHaveValue("alex@quaywise.example");
  await sheet.getByRole("button", { name: /^Run\b/ }).click();
  await expect(page).toHaveURL(/#run\//);
  await expect(sheet).toHaveCount(0);
});

test("a loop waits for a start to take another authority or spend more, and runs under a lower limit at once", async ({ page, open }) => {
  await open("mixed", "#loops");
  await openLoop(page, "outreach");
  const buttons = page.locator(".lacts");
  await buttons.getByRole("button", { name: "Edit", exact: true }).click();
  const sheet = page.locator(".pal.sheet");
  await sheet.getByRole("combobox", { name: "Authority" }).selectOption("outreach-fixture");
  // Spending is a switch: off, nothing meters the loop; on, it takes the amount that meters it.
  const meter = sheet.getByRole("switch", { name: "Meter its spending" });
  await expect(meter).toHaveAttribute("aria-checked", "false");
  await meter.click();
  await sheet.getByRole("spinbutton", { name: "Its daily limit in US dollars" }).fill("2.50");
  await sheet.getByRole("button", { name: /^Save\b/ }).click();
  await expect(page.getByText("Start to apply changes")).toBeVisible();
  await expect(page.locator(".lside")).not.toContainText("$2.50");
  await expect(buttons.getByRole("button", { name: "Stop", exact: true })).toBeVisible();
  await buttons.getByRole("button", { name: "Start", exact: true }).click();
  await expect(page.getByText("Start to apply changes")).toHaveCount(0);
  await expect(page.locator(".lside")).toContainText("outreach-fixture");
  await expect(page.locator(".lside")).toContainText("$2.50");
  // A lower limit is what it runs under now.
  await buttons.getByRole("button", { name: "Edit", exact: true }).click();
  await sheet.getByRole("spinbutton", { name: "Its daily limit in US dollars" }).fill("1");
  await sheet.getByRole("button", { name: /^Save\b/ }).click();
  await expect(page.locator(".lside")).toContainText("$1.00");
  await expect(page.getByText("Start to apply changes")).toHaveCount(0);
  // Metering turned off lets it spend without a limit, so that waits for a start.
  await buttons.getByRole("button", { name: "Edit", exact: true }).click();
  await meter.click();
  await sheet.getByRole("button", { name: /^Save\b/ }).click();
  await expect(page.getByText("Start to apply changes")).toBeVisible();
  await expect(page.locator(".lside")).toContainText("$1.00");
});

test("Talk to runx finds a loop by its name and opens it", async ({ page, open }) => {
  await open("mixed");
  await page.keyboard.press("ControlOrMeta+k");
  const box = page.getByPlaceholder("Talk to runx");
  await expect(box).toBeFocused();
  await box.fill("payables");
  // Beside each thing found, what kind of thing it is: never a tool's name or an address.
  await expect(page.locator(".c-menu code").first()).toBeVisible();
  for (const hint of await page.locator(".c-menu code").allTextContents()) expect(["command", "loop", "screen", "registry", "say it about this loop"]).toContain(hint);
  await box.fill("open payables");
  await box.press("ArrowDown");
  await page.keyboard.press("Enter");
  await expect(page.locator("section.page.loop h1")).toHaveText("payables");
});

test("authorization stays manual if the browser cannot save a pending check", async ({ page, open }) => {
  await open("mixed", "#skills");
  const sheet = await aNewLoop(page);
  await sheet.getByPlaceholder("lowercase, digits and hyphens").fill("team-calendar");
  await sheet.getByRole("button", { name: "Make and start" }).click();
  const setup = sheet.getByRole("region", { name: "Setup required" });
  await page.evaluate(() => {
    const save = Storage.prototype.setItem;
    Storage.prototype.setItem = function (key, value) {
      if (key.startsWith("runx.draft.") && value.includes("fixture-calendar")) throw new DOMException("Storage full", "QuotaExceededError");
      save.call(this, key, value);
    };
  });
  await setup.getByRole("button", { name: "Connect Calendar" }).click();
  await page.context().route("https://example.invalid/authorize", (route) => route.fulfill({ body: "Approved" }));
  const popup = page.waitForEvent("popup");
  await setup.getByRole("link", { name: "Open Calendar" }).click();
  await (await popup).close();
  await page.bringToFront();
  await expect(setup).toContainText("Automatic checks are unavailable");
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  const check = setup.getByRole("button", { name: "Check connection" });
  await check.click();
  await expect(setup).toContainText("Automatic checks are unavailable");
  await check.click();
  await expect(setup.locator(".conn.done")).toContainText("Calendar");
});
