/* Talk to runx, as the person uses it: one conversation with runx, each thing said answered by a run, with what that run
   did and what it asks drawn where it is; and one box for it, from anywhere. */
import { expect, test } from "./app.js";
import { overlapping } from "./layout.js";

test("the thread is what was said and, under each, the run that answered: how it worked, what it woke, what it said", async ({ page, open }) => {
  await open("mixed", "#talk");
  await expect(page.getByRole("region", { name: "Talk to runx" }).getByRole("heading", { name: "Talk to runx" })).toHaveCount(0);
  const turns = page.locator(".thread .t-turn");
  await expect(turns).toHaveCount(7);
  const report = turns.filter({ hasText: "Meridian already has an active conversation." });
  await expect(report.locator(".t-sender .who")).toHaveText("Run run_contacts");
  await expect(report.locator(".t-you")).toHaveCount(0);
  // A turn that woke a loop shows that loop's run, as its history has it, and the run opens.
  const ran = turns.filter({ hasText: "run inbox-brief now" });
  await expect(ran.locator(".t-woke .wake")).toContainText("runx ran");
  await expect(ran.locator(".t-woke .wake code")).toHaveCount(0);
  // One that ran another of a loop's methods names the method its run ran, there and in that loop's history.
  const method = turns.filter({ hasText: "draft one for Priya Shah" }).locator(".t-woke .wake");
  await expect(method).toContainText("runx ran");
  await expect(method.locator("code")).toHaveText("prepare");
  await expect(ran.locator(".t-says li")).toHaveCount(2);
  // How it worked opens to its progress: runx having the words, its run starting, then its calls as its run's page
  // lists them, and last its run, what its model read in all and when it replied. No line under the reply repeats it.
  await ran.locator(".t-work").click();
  const steps = ran.locator(".t-run > .trail > li");
  await expect(steps.first()).toContainText("runx has it");
  await expect(steps.nth(1).locator("b")).toHaveText("Its run started");
  await expect(steps.nth(1).locator("span")).toHaveText(/^after \d/);
  await expect(steps.last().locator("a")).toHaveText("Its run");
  await expect(steps.last().locator("a")).toHaveAttribute("href", /^#run\//);
  await expect(ran.locator(".t-meta")).toHaveCount(0);
  // A skill call's own run is drawn under it: memory's index, with what it read.
  await expect(ran.locator(".trail li.nested li")).toHaveCount(2);
  await expect(ran.locator(".trail li.nested").first()).toContainText("private/key.list");
  // What was said about a loop names the loop, and the last thing said is still being answered.
  await expect(turns.filter({ hasText: "cut 2.4.0 from main" }).locator(".t-about")).toContainText("releases");
  await expect(turns.last().locator(".t-work.live")).toBeVisible();
  await expect(page.getByRole("button", { name: "Stop the run answering" })).toBeVisible();
});

test("a turn at work says what it's doing now, and lists its work as it does it", async ({ page, open }) => {
  // Between its calls a run is at its model: the line says it's thinking, how long the turn has worked, and its work
  // so far is open under it.
  await open("mixed", "#talk");
  const thinking = page.locator(".thread .t-turn").last();
  await expect(thinking.locator(".t-work.live")).toHaveText("Thinking 1m 00s");
  const steps = thinking.locator(".t-run > .trail > li");
  await expect(steps.first()).toContainText("runx has it");
  await expect(steps.nth(1)).toContainText("Its run started");
  await expect(steps.nth(2)).toContainText("runx/memory#index");
  await expect(steps.last()).toContainText("Thinking");
  // The way to Talk to runx says a turn is at work from every other screen, quietly, as a loop at work says it. In the
  // conversation the turn says it itself.
  await expect(page.locator(".side .cmd .dot")).toHaveCount(0);
  await page.getByRole("link", { name: /^Today/ }).click();
  await expect(page.locator(".side .cmd .dot.live")).toBeVisible();
  await expect(page.locator(".side .cmd .spin")).toHaveCount(0);
  // On a call, the line names the call the turn made and what it acts on; what that call's own run does is listed under
  // it.
  await open("heavy", "#talk");
  const calling = page.locator(".thread .t-turn").filter({ hasText: "what's overdue, and why" }), line = calling.locator(".t-work.live");
  await expect(line).toContainText("runx/agent#read");
  await expect(line).toContainText("why osv/advisory.query fails");
  // Under it, what its model wrote as it went and each call; the skill call under way counts its time, with what its
  // own run has done under it.
  await expect(calling.locator(".trail .wrote").first()).toHaveText("I'll read what's overdue today, then the loop it names.");
  await expect(calling.locator(".t-run > .trail > li.going")).toContainText("runx/agent#read");
  // A script's own calls are drawn once, under it; the skill call's run's, under that.
  const script = calling.locator(".trail > li", { hasText: "today, then the loop it names" });
  await expect(script.locator("+ li.nested li")).toHaveCount(2);
  await expect(calling.locator(".trail li.nested li")).toHaveCount(5);
  // The line shuts its work and opens it again.
  await line.click();
  await expect(calling.locator(".trail")).toHaveCount(0);
  await line.click();
  await expect(calling.locator(".trail").first()).toBeVisible();
});

test("the thread rests at its newest turn, lets go when the person scrolls away, and takes them back when they ask", async ({ page, open }) => {
  await open("heavy", "#talk");
  const scroll = page.locator(".t-scroll"), fromEnd = () => scroll.evaluate((el) => Math.round(el.scrollHeight - el.scrollTop - el.clientHeight));
  const grow = (px: number) => page.locator(".thread .t-turn").last().locator(".t-run").evaluate((el, height) => { el.insertAdjacentHTML("beforeend", `<p style="height:${height}px">more</p>`); }, px);
  await expect(page.locator(".thread .t-turn").last()).toBeInViewport();
  await expect.poll(fromEnd).toBeLessThan(2);
  await expect(page.locator(".t-latest")).toHaveCount(0);
  // Held there, it stays as the newest turn grows.
  await grow(60);
  await expect.poll(fromEnd).toBeLessThan(2);
  // One step up lets go: the thread growing after that leaves the person where they read, with the way back offered.
  await scroll.hover();
  await page.mouse.wheel(0, -12);
  await expect.poll(fromEnd).toBe(12);
  const read = await scroll.evaluate((el) => el.scrollTop);
  await grow(200);
  await expect.poll(fromEnd).toBeGreaterThan(200);
  expect(await scroll.evaluate((el) => el.scrollTop)).toBe(read);
  await page.locator(".t-latest").click();
  await expect.poll(fromEnd).toBeLessThan(2);
  await expect(page.locator(".t-latest")).toHaveCount(0);
  // Page Up moves it from the box, and what's said next brings the newest turn back into sight.
  await page.getByPlaceholder("Talk to runx").focus();
  await page.keyboard.press("PageUp");
  await expect.poll(fromEnd).toBeGreaterThan(200);
  await page.getByPlaceholder("Talk to runx").fill("and the rest?");
  await page.keyboard.press("Enter");
  await expect.poll(fromEnd).toBeLessThan(2);
});

test("what the person presses in the thread stays where they pressed it, and the box growing never hides the newest turn", async ({ page, open }) => {
  await open("mixed", "#talk");
  const scroll = page.locator(".t-scroll"), top = (locator: ReturnType<typeof page.locator>) => locator.evaluate((el) => Math.round(el.getBoundingClientRect().top));
  // Opening an earlier turn's work while the thread is at its end opens it under the line pressed.
  const line = page.locator(".thread .t-turn").filter({ hasText: "stop opening with our own numbers" }).locator(".t-work");
  const was = await top(line);
  await line.click();
  await expect(page.locator(".thread .t-turn").filter({ hasText: "stop opening with our own numbers" }).locator(".t-run > .trail")).toBeVisible();
  expect(await top(line)).toBe(was);
  await expect(page.locator(".t-latest")).toBeVisible();
  await line.click();
  expect(await top(line)).toBe(was);
  // As the box grows with what's typed, the thread stays at its end over it.
  const box = page.getByPlaceholder("Talk to runx");
  await box.focus();
  for (let i = 0; i < 5; i++) { await page.keyboard.type("a line"); await page.keyboard.press("Shift+Enter"); }
  await expect.poll(() => scroll.evaluate((el) => Math.round(el.scrollHeight - el.scrollTop - el.clientHeight))).toBeLessThan(2);
  const newest = await page.locator(".thread .t-turn").last().locator(".t-run").evaluate((el) => el.getBoundingClientRect().bottom);
  expect(newest).toBeLessThanOrEqual(await page.locator(".composer").evaluate((el) => el.getBoundingClientRect().top));
});

test("a long turn stays at the bottom as its reply grows", async ({ page, open }) => {
  await open("heavy", "#talk");
  const scroll = page.locator(".t-scroll"), newest = page.locator(".thread .t-turn").last();
  const fromEnd = () => scroll.evaluate((el) => Math.round(el.scrollHeight - el.scrollTop - el.clientHeight));
  await newest.locator(".t-run").evaluate((el) => { el.insertAdjacentHTML("beforeend", '<p style="height:1400px">a long answer</p>'); });
  await expect.poll(fromEnd).toBeLessThan(2);
  await newest.locator(".t-run").evaluate((el) => { el.insertAdjacentHTML("beforeend", '<p style="height:300px">and more</p>'); });
  await expect.poll(fromEnd).toBeLessThan(2);
  await expect(page.locator(".t-latest")).toHaveCount(0);
});

test("what's said is in the thread the moment it's sent, and the box is clear for the next thing", async ({ page, open }) => {
  // A runx reached over its relay takes a moment to say it has the words.
  await open("quiet", "#talk", 900);
  const box = page.getByPlaceholder("Talk to runx"), turns = page.locator(".thread .t-turn");
  // The thread is read over the relay too: what's been said comes first.
  await expect(turns.first()).toBeVisible();
  const before = await turns.count();
  const scroll = page.locator(".t-scroll");
  await scroll.evaluate((el) => {
    const thread = el.querySelector(".thread")!;
    const inspect = () => {
      const copies = [...thread.querySelectorAll(".t-you p")].filter((row) => row.textContent === "how did deps-audit go?").length;
      if (copies > 1) el.setAttribute("data-duplicate-message", String(copies));
    };
    new MutationObserver(inspect).observe(thread, { childList: true, subtree: true, characterData: true });
  });
  await box.fill("how did deps-audit go?");
  await page.keyboard.press("Enter");
  const sending = page.locator(".thread .t-turn.sending");
  await expect(sending).toContainText("how did deps-audit go?");
  await expect(sending.locator(".t-queued")).toHaveText("Sending");
  // Its progress is open from the first moment: the words on their way to runx, and for how long.
  await expect(sending.locator(".trail li.going")).toContainText("Sending to runx");
  await expect(box).toHaveValue("");
  // A scroll during submission must still hold the reader's place when the server record arrives.
  await scroll.hover();
  await page.mouse.wheel(0, -180);
  await expect(page.locator(".t-latest")).toBeVisible();
  const reading = await scroll.evaluate((el) => el.scrollTop);
  // Once runx has them, they're its own record of them, answered by a run.
  await expect(sending).toHaveCount(0);
  await expect(turns).toHaveCount(before + 1);
  await expect(turns.last()).toContainText("how did deps-audit go?");
  await expect(turns.last().locator(".t-work.live")).toBeVisible();
  expect(await scroll.getAttribute("data-duplicate-message")).toBeNull();
  expect(await scroll.evaluate((el) => el.scrollTop)).toBeCloseTo(reading, 0);
  await expect(page.locator("#toast")).not.toContainText("told runx");
});

test("on a model that charges, what's said is taken at once: nothing meters it, so nothing is asked first", async ({ page, open }) => {
  await open("fresh", "#talk");
  // A first morning opens on the cards a first loop starts from, once runx is read: put away, Talk to runx is under them.
  const start = page.locator("dialog.start[open]");
  await expect(start.locator(".st-card.on .btn.go")).toBeVisible();
  await start.getByRole("button", { name: "Close" }).click();
  await expect(start).toHaveCount(0);
  await page.getByPlaceholder("Talk to runx").fill("what's on today?");
  await page.keyboard.press("Enter");
  const turn = page.locator(".thread .t-turn").filter({ hasText: "what's on today?" });
  await expect(turn.locator(".t-work.live")).toBeVisible();
  await expect(page.locator(".thread .t-asks")).toHaveCount(0);
});

test("what's said while the turn before it is open waits for the next run, and says what that turn waits on", async ({ page, open }) => {
  await open("heavy", "#talk");
  const queued = page.locator(".thread .t-turn").filter({ hasText: "which of them can wait" });
  await expect(queued.locator(".t-queued")).toHaveText("Queued until the current reply finishes.");
  await expect(queued.locator(".t-queued")).not.toHaveClass(/\bbad\b/);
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
  // What it was about went with it: the next thing said is to runx itself.
  await expect(page.locator(".composer .t-about")).toHaveCount(0);
  await turns.last().locator(".t-about").click();
  await expect(page.locator("section.page.loop .log li.told").first()).toContainText("why did you hold Marcus?");
});

test("Enter sends matching text and Shift+Enter adds a line", async ({ page, open }) => {
  await open("mixed", "#talk");
  const box = page.getByPlaceholder("Talk to runx"), turns = page.locator(".thread .t-turn");
  await box.fill("settings");
  const suggestion = page.getByRole("option", { name: "Settings screen" });
  await expect(suggestion).toHaveAttribute("aria-selected", "false");
  await box.press("ArrowDown");
  await expect(suggestion).toHaveAttribute("aria-selected", "true");
  await box.press("Shift+Enter");
  await expect(box).toHaveValue("settings\n");
  await expect(turns).toHaveCount(7);
  await box.press("Enter");
  await expect(turns).toHaveCount(8);
  await expect(turns.last()).toContainText("settings");
  await expect(page).toHaveURL(/#talk$/);
});

test("a turn that asks for an approval is answered where it asks, and leaves what waits", async ({ page, open }) => {
  await open("heavy", "#talk");
  const turn = page.locator(".thread .t-turn").filter({ hasText: "pay Harbor the October haulage invoice" });
  await expect(turn.locator(".t-work.you")).toContainText("Waiting on you");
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
  await expect(turn.locator(".t-work.you")).toContainText("Waiting on you");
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
  await expect(asked.getByRole("textbox", { name: "Key name" })).toBeVisible();
  // A limit that doesn't read, or of nothing, is refused where it's typed, and nothing can be connected until it reads.
  const limit = spend.getByRole("textbox");
  for (const typed of ["abc", "0", "-5"]) {
    await limit.fill(typed);
    await expect(spend.getByRole("alert")).toBeVisible();
    await expect(asked.getByRole("button", { name: "Open the secure prompt" })).toBeDisabled();
  }
  // A comma decimal reads as the person means it.
  await limit.fill("1,50");
  await expect(spend).toContainText("About 107 searches a day");
  // The access it asks for is in sight, clear of what follows it.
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
  await expect(asked).toContainText("Choose how this run reaches Exa.");
  await expect(asked.locator(".slot-spend")).toContainText("Talk to runx may spend up to");
  await expect(asked.locator(".slot-spend")).toContainText("$0.014 a search");
  // A connector a key is the only way into opens its entry at once.
  await expect(asked.getByRole("textbox", { name: "Key name" })).toBeVisible();
  expect(await overlapping(page)).toEqual([]);
});

test("a call a slot served names its connector, and the one passed over says why", async ({ page, open }) => {
  await open("quiet", "#talk");
  const turn = page.locator(".thread .t-turn").filter({ hasText: "PostgreSQL 18" });
  await turn.locator(".t-work").click();
  await expect(turn.locator(".trail .cchip").filter({ hasText: "runx's browser" })).toHaveCount(1);
  await expect(turn.locator(".trail li.passed")).toContainText("Talk to runx states no daily limit");
});

test("Stop ends the turn answering, which then says it was stopped; a turn the model failed says why", async ({ page, open }) => {
  await open("mixed", "#talk");
  const turns = page.locator(".thread .t-turn");
  await page.getByRole("button", { name: "Stop the run answering" }).click();
  await expect(turns.last()).toContainText("You stopped it before it replied.");
  await expect(page.getByRole("button", { name: "Stop the run answering" })).toHaveCount(0);
  await open("trouble", "#talk");
  await expect(turns.filter({ hasText: "October summary" })).toContainText("Its model couldn't answer before it replied: the model at 127.0.0.1:8080 refused the connection.");
  await expect(turns.last().locator(".t-queued")).toHaveText("Queued · the model can't be reached.");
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
