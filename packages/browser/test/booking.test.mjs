import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { once } from "node:events";
import { cp, lstat, mkdir, mkdtemp, readFile, realpath, rm, writeFile } from "node:fs/promises";
import { createServer, request } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { after, before, test } from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { chromium } from "playwright-core";
import { browserSession, sitePolicy } from "../src/session.mjs";
import { serveView } from "../src/view.mjs";

let site;
let origin;
let browser;
let records;
let lost;
let outside;
let forged;
let accepted;
let slow;
let pinged;
let guarded;
before(async () => {
  site = createServer(async (request, response) => {
    response.setHeader("content-type", "text/html");
    const { url, method } = request;
    if (url === "/slow") {
      await slow?.();
      return response.end("Slow workflow");
    }
    if (url === "/state?set") response.setHeader("set-cookie", "workflow=first; Path=/; HttpOnly");
    if (url.startsWith("/state")) {
      return response.end(request.headers.cookie?.includes("workflow=first") ? "First workflow" : "Empty workflow");
    }
    if (url === "/redirect") return response.writeHead(302, { location: "/outside" }).end();
    if (url === "/live") {
      return response.end(`<p id="load">Loading</p><button id="ping">Ping</button><p id="sent"></p><script>
        fetch('/pinged').then(() => load.textContent = 'Loaded');
        ping.onclick = () => fetch('/unexpected').then(() => sent.textContent = 'Sent', () => sent.textContent = 'Held');
      </script>`);
    }
    if (url === "/guarded" && method === "GET") {
      return response.end(`<form method="post" action="/guarded">
        <input type="hidden" name="authenticity_token" value="csrf-1">
        <input type="hidden" name="cf-turnstile-response" id="answer">
        <label>Guest <input name="guest[name]" required></label><button>Book</button>
      </form><script>answer.value = 'answer-' + Math.random();</script>`);
    }
    if (url === "/guarded" && method === "POST") {
      let data = "";
      for await (const part of request) data += part;
      guarded = Object.fromEntries(new URLSearchParams(data));
      return response.writeHead(201).end("Booked");
    }
    if (url === "/drag") {
      return response.end(`<div id="knob" style="position:absolute;left:0;top:0;width:40px;height:40px;background:#333"></div>
        <p id="moved">Waiting</p><script>
        let from;
        knob.onmousedown = event => { from = event.clientX; };
        onmouseup = event => {
          if (from === undefined) return;
          moved.textContent = 'Dragged ' + Math.round(event.clientX - from);
          fetch('/pinged');
        };
      </script>`);
    }
    if (url === "/pinged") {
      pinged++;
      return response.end("ok");
    }
    if (url === "/outside") {
      outside++;
      return response.end("External destination");
    }
    if (url === "/unexpected") {
      forged++;
      return response.end("Unexpected effect");
    }
    if (url === "/" && method === "GET") return response.end('<a href="/booking">Find a slot</a>');
    if (url === "/form-owners") {
      return response.end(`<form id="tour" method="post">
        <p>Tour terms.</p><label>Tour guest <input name="guest"></label><button>Reserve tour</button>
      </form>
      <form id="visit" method="post"><p>Visit terms.</p><button>Reserve visit</button></form>
      <label>Visit guest <input name="guest" form="visit"></label>`);
    }
    if (["/booking", "/booking?prefill"].includes(url) && method === "GET") {
      return response.end(`<form method="post" action="/booking">
        <label>Guest <input name="guest" required value="${url.endsWith("?prefill") ? "Morgan Test" : ""}"></label>
        <label>Time <select name="time"><option>18:00</option><option>19:00</option></select></label>
        <button>Book</button>
      </form>
      <button id="explore">Explore nearby times</button>
      <script>explore.onclick = () => {
        fetch('/unexpected').catch(() => {});
        document.body.insertAdjacentHTML('beforeend', '<p>Nearby times</p>');
      };</script>`);
    }
    if (url === "/booking" && method === "POST") {
      let data = "";
      for await (const part of request) data += part;
      const id = 'R-' + (records.size + 1);
      records.set(id, Object.fromEntries(new URLSearchParams(data)));
      accepted?.();
      if (lost) return response.destroy();
      response.writeHead(201, { location: '/records/' + id });
      return response.end(`<a href="/records/${id}">View reservation</a>`);
    }
    if (url.startsWith("/records/") && records.has(url.split("/").at(-1))) {
      const id = url.split("/").at(-1);
      return response.end(`<h1>${id}</h1><p>${records.get(id).time}</p>`);
    }
    response.writeHead(404).end();
  });
  await new Promise(resolve => site.listen(0, "127.0.0.1", resolve));
  origin = "http://127.0.0.1:" + site.address().port;
  browser = await chromium.launch({ channel: "chromium", headless: process.env.BROWSER_TEST_HEADED !== "1" });
});
after(async () => {
  await browser?.close();
  site?.closeAllConnections();
  if (site) await new Promise(resolve => site.close(resolve));
});

function reference(view, name) {
  const row = view.page.split("\n").find(line => line.includes(name));
  assert.ok(row, view.page);
  const ref = row.match(/\[ref=((?:f\d+)?e\d+)\]/)?.[1];
  assert.ok(ref, row);
  return ref;
}

async function visit(t) {
  records = new Map();
  outside = 0;
  forged = 0;
  lost = false;
  const context = await browser.newContext({ serviceWorkers: "block" });
  t.after(() => context.close());
  const session = await browserSession(context, sitePolicy({ origin, submitOrigins: [origin] }));
  const call = (op, args = {}) => session.call({ ...args, connector_operation: op, session_network: "held" });
  return { ...await prepare(call), context };
}

async function prepare(call) {
  const begin = await call("page.open", { url: origin + "/" });
  const action = (view, name, action, value) => call("page.act", {
    url: view.url, snapshot: view.snapshot, ref: reference(view, name), action, value,
  });
  const form = await action(begin, '"Find a slot"', "follow");
  const filled = await action(form, '"Guest"', "fill", "Morgan Test");
  const selected = await action(filled, '"Time"', "select", "19:00");
  const proposal = await call("page.prepare", {
    url: selected.url, snapshot: selected.snapshot, ref: reference(selected, '"Book"'),
  });
  const identity = await call("session");
  return { call, action, selected, proposal,
    approved: { ...proposal, phase: "perform", session_account: identity.login } };
}

test("a fresh generic form is approved once and its record can be opened independently", async t => {
  const { call, approved } = await visit(t);
  assert.equal(records.size, 0);
  assert.deepEqual(approved.terms, { guest: "Morgan Test", time: "19:00" });
  const [accepted, duplicate] = await Promise.allSettled([
    call("page.release", approved), call("page.release", approved),
  ]);
  assert.equal(accepted.status, "fulfilled");
  assert.equal(duplicate.status, "rejected");
  assert.equal(records.size, 1);
  assert.equal(accepted.value.response_status, 201);
  const readback = await call("page.open", { url: accepted.value.confirmation_url });
  assert.match(readback.page, /R-1/);
  assert.match(readback.page, /19:00/);
});

test("changing the visible terms or destination invalidates the exact proposal", async t => {
  const { call, approved, context } = await visit(t);
  await assert.rejects(call("page.release", { ...approved, destination: origin + "/outside" }),
    /different/);
  await context.pages()[0].locator("select").selectOption({ label: "18:00" });
  await assert.rejects(call("page.release", approved), /changed/);
  assert.equal(records.size, 0);
  assert.equal(outside, 0);
});

test("exploration clicks cannot submit or fetch an unreviewed effect route", async t => {
  const { action, selected, call, approved } = await visit(t);
  await assert.rejects(action(selected, '"Book"', "click"), /Prepare/);
  assert.equal((await call("page.read")).snapshot, selected.snapshot);
  const fresh = await action(selected, '"Explore nearby times"', "click");
  assert.match(fresh.page, /Nearby times/);
  assert.notEqual(fresh.snapshot, selected.snapshot);
  await assert.rejects(call("page.release", approved), /changed/);
  assert.equal(records.size, 0);
  assert.equal(forged, 0);
});

test("an open page sends as a person's browser does, and a held page stops once the agent acts", async t => {
  for (const network of ["open", "held"]) {
    forged = 0;
    pinged = 0;
    const context = await browser.newContext({ serviceWorkers: "block" });
    t.after(() => context.close());
    const session = await browserSession(context, sitePolicy({ origin }));
    const call = (op, args = {}) => session.call({ ...args, connector_operation: op, session_network: network });
    const read = async pattern => {
      for (;;) {
        const view = await call("page.read");
        if (pattern.test(view.page)) return view;
        await delay(50);
      }
    };
    await call("page.open", { url: origin + "/live" });
    const loaded = await read(/Loaded/);
    assert.equal(pinged, 1);
    await call("page.act", { url: loaded.url, snapshot: loaded.snapshot, ref: reference(loaded, '"Ping"'), action: "click" });
    await read(network === "open" ? /Sent/ : /Held/);
    assert.equal(forged, network === "open" ? 1 : 0);
  }
});

test("the live view streams the tab to the person, carries their drag, and the agent takes the tab back", async t => {
  pinged = 0;
  const context = await browser.newContext({ serviceWorkers: "block" });
  t.after(() => context.close());
  const driver = await browserSession(context, sitePolicy({ origin }));
  const call = (op, args = {}) => driver.call({ ...args, connector_operation: op, session_network: "held" });
  await call("page.open", { url: origin + "/drag" });
  const scope = "a".repeat(64);
  const folder = await mkdtemp(join(tmpdir(), "runx-view-"));
  t.after(() => rm(folder, { recursive: true, force: true }));
  const server = await serveView(0, new Map([[scope, { context, driver, run: { id: "root" } }]]), join(folder, "view"));
  t.after(() => { server.closeAllConnections(); server.close(); });
  const link = new URL((await readFile(join(folder, "view"), "utf8")).trim());
  const token = link.hash.slice(1);
  const base = link.origin + "/sessions";
  assert.equal((await fetch(base)).status, 401);
  const listed = await (await fetch(base, { headers: { authorization: "Bearer " + token } })).json();
  assert.deepEqual(listed.map(entry => entry.scope), [scope]);
  const frames = await fetch(`${base}/${scope}/frames?token=${token}`);
  const reader = frames.body.getReader();
  for (let text = ""; !text.includes("data: ");) text += new TextDecoder().decode((await reader.read()).value);
  const input = body => fetch(`${base}/${scope}/input?token=${token}`, {
    method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body),
  }).then(response => assert.equal(response.status, 200));
  const { width, height } = await driver.page.evaluate(() => ({ width: innerWidth, height: innerHeight }));
  const at = (x, y) => ({ x: x / width, y: y / height });
  await input({ type: "down", ...at(20, 20) });
  await input({ type: "move", ...at(170, 20) });
  await input({ type: "move", ...at(320, 20) });
  await input({ type: "up", ...at(320, 20) });
  // The page was held, but the person's own request goes out as theirs.
  while (pinged !== 1) await delay(50);
  const view = await call("page.read");
  assert.match(view.page, /Dragged 300/);
  await reader.cancel();
});

test("a form's own hidden values are shown and bound, and a bot check's answer rides along", async t => {
  guarded = undefined;
  const context = await browser.newContext({ serviceWorkers: "block" });
  t.after(() => context.close());
  const driver = await browserSession(context, sitePolicy({ origin, submitOrigins: [origin] }));
  const call = (op, args = {}) => driver.call({ ...args, connector_operation: op, session_network: "held" });
  const opened = await call("page.open", { url: origin + "/guarded" });
  const filled = await call("page.act", {
    url: opened.url, snapshot: opened.snapshot, ref: reference(opened, '"Guest"'), action: "fill", value: "Morgan Test",
  });
  const prepare = () => call("page.prepare", { url: filled.url, snapshot: filled.snapshot, ref: reference(filled, '"Book"') });
  const proposal = await prepare();
  assert.deepEqual(proposal.terms, { "guest[name]": "Morgan Test" });
  assert.deepEqual(proposal.hidden, { authenticity_token: "csrf-1" });
  const login = (await call("session")).login;
  await driver.page.evaluate(() => { document.querySelector("[name=authenticity_token]").value = "csrf-2"; });
  await assert.rejects(call("page.release", { ...proposal, phase: "perform", session_account: login }), /changed/);
  await driver.page.evaluate(() => { document.querySelector("[name=authenticity_token]").value = "csrf-1"; });
  const result = await call("page.release", { ...await prepare(), phase: "perform", session_account: login });
  assert.equal(result.response_status, 201);
  assert.equal(guarded.authenticity_token, "csrf-1");
  assert.equal(guarded["guest[name]"], "Morgan Test");
  assert.match(guarded["cf-turnstile-response"], /^answer-/);
});

test("a lost acknowledgement remains unknown with one record and no replay", async t => {
  const { call, approved } = await visit(t);
  lost = true;
  await assert.rejects(call("page.release", approved), /outcome unknown/);
  assert.equal(records.size, 1);
  await assert.rejects(call("page.release", approved));
  assert.equal(records.size, 1);
});

test("the browser denies automatic redirects before the target receives traffic", async t => {
  const { call } = await visit(t);
  await assert.rejects(call("page.open", { url: origin + "/redirect" }));
  assert.equal(outside, 0);
});

test("a new browser context cannot submit an earlier context's approval", async t => {
  const earlier = await visit(t);
  const replacement = await visit(t);
  assert.notEqual(earlier.approved.snapshot, replacement.approved.snapshot);
  await assert.rejects(replacement.call("page.release", earlier.approved));
  assert.equal(records.size, 0);
});

async function executor(t, runtime, maxContexts) {
  const binding = "test-" + randomUUID();
  const tmp = await mkdtemp(join(await realpath("/tmp"), "runx-browser-test-"));
  const config = join(tmp, "browser.json");
  const socketPath = join(await realpath("/tmp"), "runx-browser-" + process.getuid(), binding + ".sock");
  await writeFile(config, JSON.stringify({
    binding, backend: "local", headless: process.env.BROWSER_TEST_HEADED !== "1", maxContexts,
    site: { origin, submitOrigins: [origin] },
  }));
  const children = [];
  t.after(async () => {
    accepted = undefined;
    slow = undefined;
    for (const { child, exited } of children) {
      child.kill("SIGTERM");
      await exited;
    }
    await rm(socketPath, { force: true });
    await rm(tmp, { recursive: true });
  });
  async function start() {
    const child = spawn(process.execPath, [fileURLToPath(new URL("../src/host.mjs", import.meta.url)), config], {
      env: { ...process.env, ...(runtime && { RUNX_BROWSER_RUNTIME: runtime }) },
    });
    const exited = once(child, "exit");
    children.push({ child, exited });
    const lines = createInterface({ input: child.stdout });
    try {
      assert.equal(await Promise.race([once(lines, "line").then(([line]) => line), exited]), "ready");
    } finally { lines.close(); }
    return { child, exited };
  }
  const store = join(tmp, "workspace", ".runx", "kernel-v2.sqlite");
  const client = (scope, id = scope) => (operation, input = {}) => new Promise((resolve, reject) => {
    const job = request({ socketPath, path: "/" + operation, method: "POST" }, response => {
      void (async () => {
        let data = "";
        for await (const part of response) data += part;
        const value = JSON.parse(data);
        if (response.statusCode !== 200) throw Error(value.refused ?? value.error);
        resolve(value);
      })().catch(reject);
    });
    job.on("error", reject);
    job.setTimeout(25_000, () => job.destroy(Error("Browser fixture timed out.")));
    job.end(JSON.stringify({ ...input, session_workflow: scope, ...(scope && { session_run: { id, store } }) }));
  });
  return { tmp, start, client, store, binding, socketPath };
}

test("isolates workflows, allows independent concurrency and recovers after the host dies during a submit", { timeout: 60_000 }, async t => {
  records = new Map();
  lost = true;
  const { start, client, socketPath } = await executor(t);
  const first = client("a".repeat(64)), second = client("b".repeat(64));
  const { child, exited } = await start();
  const identity = await client()("session");
  assert.deepEqual(await first("session"), identity);
  await first("page.open", { url: origin + "/state?set" });
  assert.match((await second("page.open", { url: origin + "/state" })).page, /Empty workflow/);
  assert.match((await first("page.open", { url: origin + "/state" })).page, /First workflow/);

  const { approved } = await prepare(first);
  await assert.rejects(second("page.release", approved));
  assert.equal(records.size, 0);
  for (let index = 0; index < 10; index++) {
    const task = client(index.toString(16).padStart(64, "0"));
    assert.match((await task("page.open", { url: origin + "/state" })).page, /Empty workflow/);
  }
  const entered = Promise.withResolvers(), resume = Promise.withResolvers();
  slow = () => { entered.resolve(); return resume.promise; };
  const reading = second("page.open", { url: origin + "/slow" });
  try {
    await Promise.race([entered.promise, reading]);
    await assert.rejects(second("page.read"), /still running in this workflow/);
    await assert.doesNotReject(first("page.read"));
  } finally { resume.resolve(); }
  assert.match((await reading).page, /Slow workflow/);

  accepted = () => child.kill("SIGKILL");
  await assert.rejects(first("page.release", approved), /socket hang up|ECONNRESET|could not|did not complete/);
  assert.equal((await exited)[1], "SIGKILL");
  assert.equal((await lstat(socketPath)).isSocket(), true);
  assert.equal(records.size, 1);

  await start();
  assert.deepEqual(await first("session"), identity);
  const readback = await first("page.open", { url: origin + "/records/R-1" });
  assert.match(readback.page, /R-1/);
  assert.match(readback.page, /19:00/);
  await assert.rejects(first("page.release", approved), /changed|Prepare|prepared/i);
  assert.equal(records.size, 1);
});

const runtime = process.env.RUNX_BROWSER_TEST_RUNTIME;
test("browser observations bind unnamed forms and external fields to their DOM owners", async t => {
  const context = await browser.newContext();
  t.after(() => context.close());
  const driver = await browserSession(context, sitePolicy({ origin }));
  const view = await driver.call({ connector_operation: "page.open", url: origin + "/form-owners" });
  assert.deepEqual(view.forms.map(({ label, quotes, fields }) => ({
    label, quotes, refs: fields.map(({ ref }) => ref),
  })), [
    { label: "Reserve tour", quotes: ["Tour terms."], refs: [reference(view, '"Tour guest"')] },
    { label: "Reserve visit", quotes: ["Visit terms."], refs: [reference(view, '"Visit guest"')] },
  ]);
});

test("native root sealing releases browser contexts while an approval survives a runx restart", {
  skip: !runtime, timeout: 60_000,
}, async t => {
  records = new Map();
  lost = false;
  const host = await executor(t, runtime, 5);
  await host.start();
  const workspace = join(host.tmp, "workspace"), home = join(host.tmp, "home"), fake = join(host.tmp, "fake");
  const skill = join(workspace, "skills", "lifecycle");
  await Promise.all([skill, home, fake].map(path => mkdir(path, { recursive: true, mode: 0o700 })));
  await Promise.all(["security", "secret-tool", "op", "vault"].map(tool =>
    writeFile(join(fake, tool), "#!/bin/sh\nexit 79\n", { mode: 0o700 })));
  await cp(fileURLToPath(new URL("../../../connectors/browser", import.meta.url)),
    join(workspace, "connectors", "browser"), { recursive: true });
  await writeFile(join(skill, "SKILL.md"), "---\nname: lifecycle\ndescription: Exercise a test browser binding.\n---\n");
  const bookingUrl = origin + "/booking?prefill";
  const probe = await browser.newContext();
  let submit;
  try {
    const driver = await browserSession(probe, sitePolicy({ origin, submitOrigins: [origin] }));
    submit = reference(await driver.call({ connector_operation: "page.open", url: bookingUrl }), '"Book"');
  } finally { await probe.close(); }
  await writeFile(join(skill, "run.yaml"), `minimum_runx: 0.12.0
methods:
  read:
    steps:
      - id: open
        operation: browser/page.open
        inputs: {url: ${origin}/slow}
  book:
    steps:
      - id: open
        operation: browser/page.open
        inputs: {url: ${bookingUrl}}
      - id: prepare
        operation: browser/page.prepare
        inputs:
          url: $steps.open.provider_operation.result.url
          snapshot: $steps.open.provider_operation.result.snapshot
          ref: ${submit}
      - id: release
        operation: browser/page.release
        inputs: $steps.prepare.provider_operation.result
        idempotency_key: $steps.prepare.provider_operation.result.proposal
      - id: verify
        operation: browser/page.open
        inputs: {url: $steps.release.provider_operation.result.confirmation_url}
`);
  const env = {
    HOME: home, RUNX_HOME: home, RUNX_CWD: workspace,
    PATH: [fake, dirname(process.execPath), "/usr/bin", "/bin"].join(":"),
  };
  const exec = promisify(execFile);
  const run = async (...args) => {
    try {
      const { stdout } = await exec(runtime, [...args, "--json"], { env, cwd: workspace, timeout: 15_000 });
      return JSON.parse(stdout);
    } catch (error) {
      if (error.code === 2 && error.stdout?.trim()) return JSON.parse(error.stdout);
      throw error;
    }
  };
  const bound = await run("connector", "use", "browser", "--session", "--parameter",
    "profile=" + host.binding, "--scope", "browser.read", "--scope", "browser.release");
  assert.equal(bound.status, "success", JSON.stringify(bound));
  const authority = JSON.stringify({ delegations: [{ connector: "browser", terms: [{
    verbs: ["read", "write"],
    bounds: { operations: ["browser/*"], scopes: ["browser.read", "browser.release"],
      targets: [origin + "/*"], packages: ["project:lifecycle"] },
  }] }] });
  const start = (method, id) => run("skill", "./skills/lifecycle#" + method, "--run-id", id,
    "--run-authority", authority);
  const client = id => host.client(createHash("sha256").update(join(workspace, ".runx", "artifacts"))
    .update("\0").update(id).digest("hex"), id);

  const id = "paused-booking";
  await start("book", id);
  const history = await run("history", id);
  const approval = history.waiting.find(entry => entry.request.kind === "approval");
  assert.ok(approval, JSON.stringify(history.run));
  const before = await client(id)("page.read");
  assert.match(before.page, /Morgan Test/);
  assert.equal(records.size, 0);

  const roots = ["reader-1", "reader-2", "reader-3", "reader-4"];
  let arrived = 0;
  const readingTogether = Promise.withResolvers(), releaseReads = Promise.withResolvers();
  slow = () => {
    if (++arrived === roots.length) readingTogether.resolve();
    return releaseReads.promise;
  };
  const readers = Promise.all(roots.map(root => start("read", root)));
  try {
    await Promise.race([readingTogether.promise, readers]);
    assert.equal(arrived, roots.length);
    await assert.rejects(client("overflow")("page.open", { url: bookingUrl }), /context limit/);
  } finally {
    releaseReads.resolve();
  }
  await readers;
  const sealed = await new Promise((resolve, reject) => {
    const child = execFile(runtime, ["--browser-sealed-roots"], { env }, (error, stdout) =>
      error ? reject(error) : resolve(stdout));
    child.stdin.end(JSON.stringify([host.store, [id, ...roots]]) + "\n");
  });
  assert.deepEqual(JSON.parse(sealed), roots);
  for (const root of roots) await expectReclaimed(client(root));
  assert.equal((await client(id)("page.read")).snapshot, before.snapshot);
  const after = await run("history", id);
  assert.equal(after.waiting[0].request_digest, approval.request_digest);

  const answer = join(host.tmp, "approve.json");
  await writeFile(answer, JSON.stringify({ approvals: { [approval.address]: {
    request_digest: approval.request_digest, approved: true, reason: "Approve the local fixture booking.",
  } } }));
  await run("resume", id, answer);
  assert.deepEqual(records.get("R-1"), { guest: "Morgan Test", time: "18:00" });
  assert.equal(records.size, 1);
  await expectReclaimed(client(id));
});

async function expectReclaimed(call) {
  for (let attempt = 0; attempt < 20; attempt++) {
    try { await call("page.read"); }
    catch (error) {
      if (/session is unavailable/.test(error.message)) return;
      assert.match(error.message, /still running in this workflow/);
    }
    await delay(200);
  }
  assert.fail("Browser context remained available after the root sealed.");
}
