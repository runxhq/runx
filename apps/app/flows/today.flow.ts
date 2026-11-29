/* Today, as the person works it: what waits on them is answered, leaves the list, and is in their History with what
   came of it. Nothing they decided disappears, and the panel never jumps to something unrelated. */
import { expect, requestCount, test, today, waitingCount } from "./app.js";

test("an approval answered leaves what waits, says what was done, and is in History with what came of it", async ({ page, open }) => {
  await open("mixed");
  const t = today(page), before = await waitingCount(page);
  await t.row("Never state how many forwarders").click();
  await expect(t.head).toContainText("Approval");
  await t.foot.getByRole("button", { name: /^Approve/ }).click();

  await expect(t.toast).toContainText("Approved");
  await expect(t.toast).toContainText("Never state how many forwarders");
  await expect(t.row("Never state how many forwarders")).toHaveCount(0);
  await expect(t.waiting).toContainText(String(before - 1));
  // The panel moves to the next thing that waits on them, never to a notice or a run.
  await expect(t.head.locator(".ik.you")).toBeVisible();

  await t.history.click();
  await expect(t.history).toHaveAttribute("aria-selected", "true");
  const decided = t.row("Never state how many forwarders");
  await expect(decided).toContainText("Approved");
  await decided.click();
  await expect(t.head).toContainText("Approved");
  await expect(t.panel).toContainText("What happened next");
});

test("the last answer stays on screen with what came of it", async ({ page, open }) => {
  await open("trouble");
  const t = today(page);
  // What's wrong and theirs to put right is counted with what waits, and no answer clears it.
  const asked = await waitingCount(page), requests = await requestCount(page);
  for (let answered = 1; answered <= requests; answered++) {
    await t.primary.click();
    await expect(t.waiting).toContainText(String(asked - answered));
  }
  // No request waits: the pick stays on what they last answered, as a decision, and the list holds no request.
  await expect(t.list.locator(".row.request")).toHaveCount(0);
  await expect(t.head).toContainText("you,");
  await expect(t.panel).toContainText("What happened next");

  await t.history.click();
  await expect(t.list.locator(".row.decided")).toHaveCount(4);
  await expect(t.list.locator(".sh").first()).toContainText("Today");
});

test("a run's four messages are approved together, and each is in History", async ({ page, open }) => {
  await open("mixed");
  const t = today(page);
  await t.list.locator(".row.group").filter({ hasText: "outreach" }).click();
  await expect(t.primary).toContainText("×4");
  await t.primary.click();
  // The toast names what was approved as the list named it: four messages of outreach's, not the first one's recipient.
  await expect(t.toast).toHaveText(/^Approved\s*4 messages\s*outreach$/);
  await t.history.click();
  await expect(t.list.locator(".row.decided").filter({ hasText: "outreach" }).filter({ hasText: "Approved" })).toHaveCount(4);
});

test("a question's form says what's missing, and keeps the person's words with their choice", async ({ page, open }) => {
  await open("mixed");
  const t = today(page);
  await t.row("Mira Castellanos").click();
  await t.primary.click();
  await expect(t.panel.getByRole("alert").first()).toBeVisible();
  await expect(t.row("Mira Castellanos")).toHaveCount(1);

  const choice = t.panel.getByRole("radio").first(), label = (await choice.textContent()) ?? "";
  await choice.click();
  await t.panel.locator("textarea").fill("She asked twice, so refund it today.");
  await t.primary.click();
  await expect(t.toast).toContainText("Answered");
  await expect(t.row("Mira Castellanos")).toHaveCount(0);

  await t.history.click();
  await t.row("Mira Castellanos").click();
  await expect(t.panel.locator(".ask.answered .choices .on")).toHaveText(label);
  await expect(t.panel.locator(".ask.answered .said")).toHaveText("She asked twice, so refund it today.");
});

test("a loop made from a proposal is said not started, and starts from its decision", async ({ page, open }) => {
  await open("mixed");
  const t = today(page);
  await t.row("New loop lead-refresh").click();
  await t.foot.getByRole("button", { name: "Make the loop" }).click();
  await expect(t.toast).toContainText("Made the loop");

  await t.history.click();
  await t.row("New loop lead-refresh").click();
  await expect(t.panel).toContainText("made and not started");
  await t.foot.getByRole("button", { name: "Start lead-refresh" }).click();
  await expect(t.panel).toContainText("lead-refresh is made and started");
  await expect(t.foot.getByRole("button", { name: "Start lead-refresh" })).toHaveCount(0);
});

test("a start the conversation proposes is the person's to accept, and its decision names the loop it started", async ({ page, open }) => {
  await open("heavy");
  const t = today(page);
  await t.row("Start weekly-digest").click();
  // The person starts it knowing what it is: what it calls, and how it stands.
  await expect(t.panel).toContainText("content-package#draft");
  await expect(t.panel).toContainText("A Friday note to customers");
  await expect(t.panel).toContainText("Stopped");
  await t.foot.getByRole("button", { name: "Start it" }).click();
  await expect(t.toast).toContainText("Started");

  await t.history.click();
  await t.row("Start weekly-digest").click();
  await expect(t.panel).toContainText("weekly-digest started.");
  await expect(t.foot.getByRole("link", { name: "Manage weekly-digest" })).toBeVisible();
});

test("a removal the conversation proposes is the person's to accept, and its decision names the loop it removed", async ({ page, open }) => {
  await open("heavy");
  const t = today(page);
  await t.row("Remove inbox-brief").click();
  await expect(t.panel).toContainText("attention-review#review");
  await t.foot.getByRole("button", { name: "Remove it" }).click();
  await expect(t.toast).toContainText("Removed");

  await t.history.click();
  await t.row("Remove inbox-brief").click();
  await expect(t.panel).toContainText("inbox-brief was removed. Its record stays.");
  // What was removed stays said, from the file its record keeps.
  await expect(t.panel).toContainText("attention-review#review");
  await expect(t.foot.getByRole("button", { name: /^Manage/ })).toHaveCount(0);
});

test("what came of an answer to the conversation names Talk to runx, never its code name", async ({ page, open }) => {
  await open("heavy");
  const t = today(page);
  await t.row("skills/rate-check/SKILL.md").click();
  await t.foot.getByRole("button", { name: /^Decline/ }).click();
  await t.history.click();
  await t.row("skills/rate-check/SKILL.md").click();
  await expect(t.panel.locator(".then")).toHaveText(/^Talk to runx /);
});

test("a run the person stops is in History as stopped", async ({ page, open }) => {
  await open("mixed");
  const t = today(page);
  await t.list.locator(".row.request.retry").first().click();
  await t.foot.getByRole("button", { name: "Stop this run" }).click();
  await expect(t.toast).toContainText("Stopped the run");
  await t.history.click();
  await expect(t.list.locator(".row.decided.no").filter({ hasText: "Stopped the run" })).toHaveCount(1);
});

test("J and K walk the list on screen, and A answers what's picked", async ({ page, open }) => {
  await open("mixed");
  const t = today(page), before = await waitingCount(page);
  const first = await t.picked.getAttribute("data-id");
  await page.keyboard.press("j");
  await expect(t.picked).not.toHaveAttribute("data-id", first ?? "");
  await page.keyboard.press("k");
  await expect(t.picked).toHaveAttribute("data-id", first ?? "");
  await page.keyboard.press("a");
  await expect(t.waiting).toContainText(String(before - 1));
});

test("an answer given while the last is still on its way is sent too", async ({ page, open }) => {
  await open("trouble");
  const t = today(page), before = await waitingCount(page);
  await t.row("Never state how many forwarders").click();
  await expect(t.list.locator(".row.on + .row")).toHaveClass(/\brequest purchase\b/);
  // The person answers, steps to the next request and answers it a frame later, before runx has said where the first
  // landed, as a press does over a link to a real runx.
  await page.evaluate(async () => {
    for (const key of ["a", "j", "a"]) {
      document.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true }));
      await new Promise((drawn) => requestAnimationFrame(() => requestAnimationFrame(drawn)));
    }
  });
  await expect(t.waiting).toContainText(String(before - 2));
  await t.history.click();
  await expect(t.list.locator(".row.decided")).toHaveCount(2);
});

test("a mark of the person's answer on the chart opens that decision in History", async ({ page, open }) => {
  await open("mixed");
  const t = today(page);
  await t.row("Never state how many forwarders").click();
  await t.foot.getByRole("button", { name: /^Approve/ }).click();
  await expect(t.row("Never state how many forwarders")).toHaveCount(0);

  const mark = page.locator(".tl .lane").filter({ hasText: "reflect" }).locator(".mk.you").last();
  await mark.hover();
  await expect(page.locator("#tip")).toContainText("Approved");
  await mark.click();
  await expect(t.history).toHaveAttribute("aria-selected", "true");
  await expect(t.picked).toContainText("Never state how many forwarders");
  await expect(t.head).toContainText("Approved");
});

test("what wakes next is no row of the list: its mark on the chart opens it, to run now", async ({ page, open }) => {
  await open("mixed");
  const t = today(page);
  await expect(t.list.locator("h3").filter({ hasText: "Scheduled" })).toHaveCount(0);
  await page.locator(".today").getByRole("tab", { name: "Week", exact: true }).click();
  await page.locator(".tl .lane").filter({ hasText: "outreach" }).locator(".mk.sched").first().click();
  await expect(t.head).toContainText("Scheduled");
  await expect(t.panel.getByRole("button", { name: /^Run now/ })).toBeVisible();
  await expect(t.picked).toHaveCount(0);
});

test("with nothing asked, the window is the day by loop, and a loop's line opens to its runs", async ({ page, open }) => {
  await open("quiet");
  const t = today(page), ran = page.locator(".insp .ran");
  await expect(t.list).toContainText("Nothing waits on you.");
  await expect(t.picked).toHaveCount(0);
  await expect(t.head).toContainText("Ran today");
  const issues = ran.locator("> li").filter({ hasText: "issues" });
  await issues.getByRole("button").click();
  await expect(issues.locator(".log .wake")).toHaveCount(Number.parseInt(await issues.locator(".k").innerText(), 10));
  // What's open stays open across a look at one of its runs.
  await issues.locator(".log .wake a").first().click();
  await expect(page).toHaveURL(/#run\//);
  await page.goBack();
  await expect(issues.locator(".log .wake").first()).toBeVisible();
});

test("a count of the day is there while it counts something, and pressed narrows the day to what it counts", async ({ page, open }) => {
  await open("trouble");
  const t = today(page), counts = page.locator(".dayline .tally button"), lanes = page.locator(".tl .lanes .lane"), rows = page.locator(".work .list .row");
  // Nothing runs now in this day, so nothing says "0 running".
  await expect(page.locator(".dayline .tally")).not.toContainText("running");
  const every = await lanes.count(), all = await rows.count();
  const failing = counts.filter({ hasText: "failing" });
  await failing.click();
  await expect(failing).toHaveAttribute("aria-pressed", "true");
  await expect(rows).toHaveCount(1);
  await expect(lanes).toHaveCount(1);
  await expect(t.picked).toContainText("deps-audit");
  // The runs that ended in the day are its rows, as many as the count says, and one opens as a run.
  const ran = counts.filter({ hasText: "ran" });
  await ran.click();
  await expect(failing).toHaveAttribute("aria-pressed", "false");
  await expect(rows).toHaveCount(Number.parseInt(await ran.locator("b").innerText(), 10));
  await rows.first().click();
  await expect(t.foot).toContainText("Open run");
  // Pressed again, the day is whole.
  await ran.click();
  await expect(lanes).toHaveCount(every);
  await expect(rows).toHaveCount(all);
});

test("runx's words keep their marks in the window as in the row, and ↵ opens the run the window offers", async ({ page, open }) => {
  await open("mixed");
  const t = today(page);
  await t.row("deps-audit").click();
  await expect(t.picked.locator(".rm em code")).toHaveText("api.osv.dev");
  await expect(t.panel.locator(".facts dd.bad code")).toHaveText("api.osv.dev");
  const told = t.row("pull request #480");
  await told.click();
  await expect(told.locator("em b")).toHaveText("#480");
  await expect(t.panel.locator(".facts dd b")).toHaveText("#480");
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/#run\//);
});

test("what a model made is asked to change in the person's words, never without them, and History keeps them", async ({ page, open }) => {
  await open("mixed");
  const t = today(page), ask = t.foot.getByRole("button", { name: "Ask for changes" }), box = t.foot.locator(".reason");
  // A payment and a batch's send are no model's draft: only a yes or a no.
  await t.row("AUD 1,240.00").click();
  await expect(t.head).toContainText("Purchase");
  await expect(ask).toHaveCount(0);
  await t.row("Dana Whitlock").click();
  await expect(ask).toHaveCount(0);
  // The pull request an issue's turn opened is.
  await t.row("Reject overlapping dock windows").click();
  await ask.click();
  // With no words yet, nothing is sent: the box asks for them.
  await expect(box).toBeFocused();
  await expect(box).toHaveAttribute("placeholder", "What should change?");
  await expect(t.row("Reject overlapping dock windows")).toHaveCount(1);
  await box.fill("Keep the 5-minute buffer between windows");
  await ask.click();
  await expect(t.toast).toContainText("Asked for changes");
  // What made it makes it again with their words, and it waits on them again.
  const again = t.row("Reject overlapping dock windows");
  await expect(again).toHaveCount(1);
  await again.click();
  await expect(t.panel).toContainText("I made it again as you asked: Keep the 5-minute buffer between windows");
  await t.history.click();
  const decided = t.row("Reject overlapping dock windows");
  await expect(decided).toContainText("Asked for changes");
  await decided.click();
  await expect(t.head).toContainText("Asked for changes");
  await expect(t.panel).toContainText("What you asked to change");
  await expect(t.panel).toContainText("Keep the 5-minute buffer between windows");
});

test("a proposed change is asked to change in the person's words, and goes back to what made it", async ({ page, open }) => {
  await open("mixed");
  const t = today(page);
  await t.row("Change support").click();
  await t.foot.locator(".reason").fill("Make it AUD 1,000, not 500");
  await t.foot.getByRole("button", { name: "Ask for changes" }).click();
  await expect(t.toast).toContainText("Asked for changes");
  // What proposed it proposes it again with their words.
  const again = t.row("Change support");
  await expect(again).toHaveCount(1);
  await again.click();
  await expect(t.panel).toContainText("I proposed it again as you asked: Make it AUD 1,000, not 500");
  await t.history.click();
  await t.row("Change support").click();
  await expect(t.head).toContainText("Asked for changes");
  await expect(t.panel).toContainText("Your words went back to what proposed it, to propose it again with them.");
  await expect(t.panel).toContainText("Make it AUD 1,000, not 500");
  // They went back: runx has them, and the turn of its that took them is the one that proposed it again.
  await page.locator("a.cmd").click();
  const turn = page.locator(".thread .t-turn").last();
  await expect(turn).toContainText("Make it AUD 1,000, not 500");
});
