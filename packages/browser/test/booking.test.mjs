import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { once } from "node:events";
import { cp, lstat, mkdir, mkdtemp, readFile, realpath, rm, writeFile } from "node:fs/promises";
import { createServer, request } from "node:http";
import { dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { after, before, test } from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { chromium } from "playwright-core";
import { browserSession, sitePolicy } from "../src/session.mjs";
import { ENGINES } from "../src/search.mjs";
import { liveView } from "../src/view.mjs";

let site;
let origin;
let provider;
let idp;
let browser;
let records;
let lost;
let outside;
let forged;
let accepted;
let slow;
let pinged;
let consents;
let serps;

const body = async request => {
  let data = "";
  for await (const part of request) data += part;
  return data;
};

before(async () => {
  // An identity provider on its own origin: a signed-in person consents,
  // and it sends them back to the site with a code.
  provider = createServer(async (request, response) => {
    response.setHeader("content-type", "text/html");
    const url = new URL(request.url, "http://provider");
    if (url.pathname === "/authorize") {
      if (!request.headers.cookie?.includes("idp_session=morgan")) return response.end("<h1>Sign in to Provider</h1><input type=password>");
      return response.end(`<form method="post" action="/consent">
        <input type="hidden" name="redirect" value="${url.searchParams.get("redirect")}">
        <p>Share your name with the site?</p><button>Allow</button></form>`);
    }
    if (url.pathname === "/consent" && request.method === "POST") {
      consents++;
      const redirect = new URLSearchParams(await body(request)).get("redirect");
      return response.writeHead(302, { location: redirect + "&code=morgan" }).end();
    }
    if (url.pathname === "/landing") {
      outside++;
      return response.end("Provider landing");
    }
    response.writeHead(404).end();
  });
  await new Promise(resolve => provider.listen(0, "127.0.0.1", resolve));
  idp = "http://127.0.0.1:" + provider.address().port;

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
    if (url === "/away") return response.writeHead(302, { location: idp + "/landing" }).end();
    if (url === "/signin") {
      return response.end(`<button id="popup">Sign in with Provider</button><p id="who">Signed out</p><script>
        popup.onclick = () => window.open('${idp}/authorize?redirect=' + encodeURIComponent(location.origin + '/callback?mode=popup'), 'idp', 'width=500,height=600');
        addEventListener('message', event => { if (event.origin === location.origin) who.textContent = 'Signed in as ' + event.data; });
      </script>`);
    }
    if (url === "/login") {
      return response.writeHead(302, { location: idp + "/authorize?redirect=" + encodeURIComponent(origin + "/callback?mode=page") }).end();
    }
    if (url.startsWith("/callback?mode=popup")) {
      return response.end(`<script>opener.postMessage('Morgan', location.origin); window.close();</script>`);
    }
    if (url.startsWith("/callback?mode=page&code=morgan")) {
      return response.writeHead(302, { location: "/account", "set-cookie": "site_session=morgan; Path=/" }).end();
    }
    if (url === "/account") {
      return response.end(request.headers.cookie?.includes("site_session=morgan") ? "<h1>Signed in as Morgan</h1>" : "<h1>Signed out</h1>");
    }
    if (url === "/live") {
      return response.end(`<p id="load">Loading</p><button id="ping">Ping</button><p id="sent"></p><script>
        fetch('/pinged').then(() => load.textContent = 'Loaded');
        ping.onclick = () => fetch('/unexpected', { method: 'POST' }).then(() => sent.textContent = 'Sent', () => sent.textContent = 'Dropped');
      </script>`);
    }
    if (url === "/drag") {
      return response.end(`<div id="knob" style="position:absolute;left:0;top:0;width:40px;height:40px;background:#333"></div>
        <p id="moved">Waiting</p><script>
        let from;
        knob.onmousedown = event => { from = event.clientX; };
        onmouseup = event => {
          if (from === undefined) return;
          moved.textContent = 'Dragged ' + Math.round(event.clientX - from);
          fetch('/pinged', { method: 'POST' });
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
    // A person check, drawn as ALTCHA's widget is, by a script that may run
    // after the page's content: a checkbox that, once ticked, verifies. A
    // form with no button to press then goes on by itself, a moment later.
    if (url === "/widget.js") {
      response.setHeader("content-type", "text/javascript");
      return response.end(`customElements.define("altcha-widget", class extends HTMLElement {
        connectedCallback() {
          this.innerHTML = '<div data-state="unverified"><input type="checkbox" id="box"><label for="box">I am not a robot</label></div>';
          const state = this.querySelector("[data-state]");
          const form = this.closest("form");
          this.querySelector("input").onchange = () => {
            state.dataset.state = "verifying";
            setTimeout(() => {
              state.dataset.state = "verified";
              document.cookie = "checked=1; path=/";
              if (form && !form.querySelector("button")) setTimeout(() => form.submit(), 200);
            });
          };
        }
      });`);
    }
    const widget = '<script async src="/widget.js"></script>';
    if (url.startsWith("/find?")) {
      const q = new URL(url, origin).searchParams.get("q");
      if (!request.headers.cookie?.includes("checked=1")) {
        return response.end(`<h1>Verification required</h1><form action="/find"><input type="hidden" name="q" value="${q}"><altcha-widget></altcha-widget></form>${widget}`);
      }
      return response.end(`<input name="q" aria-label="Search" value="${q}"><a href="/result">Result for ${q}</a>`);
    }
    // Search engines' results pages, drawn as each engine draws its own:
    // results, a page with none to read, or a refusal.
    if (url.startsWith("/serp/")) {
      const address = new URL(url, origin);
      const engine = address.pathname.slice("/serp/".length);
      serps.asked.push({ engine, q: address.searchParams.get("q") });
      const shown = serps[engine];
      if (shown === "refuse") return response.writeHead(403).end("Forbidden");
      if (shown === "none") return response.end("<p>Unfortunately, bots use this engine too.</p>");
      const results = serps.results;
      if (engine === "duckduckgo") {
        return response.end('<div class="result result--ad web-result"><a class="result__a" href="//duckduckgo.com/y.js?ad=1">Sponsored</a></div>' +
          results.map(([target, title, excerpt]) => `<div class="result results_links web-result"><h2 class="result__title">
            <a class="result__a" href="//duckduckgo.com/l/?uddg=${encodeURIComponent(target)}&amp;rut=1">${title}</a></h2>
            <a class="result__snippet" href="#">${excerpt}</a></div>`).join(""));
      }
      if (engine === "bing") {
        return response.end('<ol id="b_results">' + results.map(([target, title, excerpt]) => `<li class="b_algo"><h2>
          <a href="https://www.bing.com/ck/a?!&amp;&amp;p=1&amp;u=a1${Buffer.from(target).toString("base64url")}&amp;ntb=1">${title}</a></h2>
          <div class="b_caption"><p>${excerpt}</p></div></li>`).join("") + "</ol>");
      }
      return response.end('<ul class="results-standard">' + results.map(([target, title, excerpt]) =>
        `<li><h2><a class="title" href="${target}">${title}</a></h2><p class="s">${excerpt}</p></li>`).join("") + "</ul>");
    }
    if (url === "/gate") return response.end(`<h1>One moment</h1><form action="/find"><input type="hidden" name="q" value="gate"><altcha-widget></altcha-widget><button>Continue</button></form>${widget}`);
    if (url === "/signup") return response.end(`<form><label>Email <input name="email"></label><altcha-widget></altcha-widget></form>${widget}`);
    if (url === "/hold") return response.end('<h1>Before we continue</h1><div id="px-captcha">Press and hold</div>');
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
        <input type="hidden" name="authenticity_token" value="csrf-1">
        <input type="hidden" name="cf-turnstile-response" id="answer">
        <label>Guest <input name="guest[name]" required value="${url.endsWith("?prefill") ? "Morgan Test" : ""}"></label>
        <label>Time <select name="time"><option>18:00</option><option>19:00</option></select></label>
        <button>Book</button>
      </form><script>answer.value = 'answer-1';</script>`);
    }
    if (url === "/booking" && method === "POST") {
      const id = 'R-' + (records.size + 1);
      records.set(id, Object.fromEntries(new URLSearchParams(await body(request))));
      accepted?.();
      if (lost) return response.destroy();
      response.writeHead(201, { location: '/records/' + id });
      return response.end(`<a href="/records/${id}">View reservation</a>`);
    }
    if (url === "/script") {
      return response.end(`<input id="q" aria-label="Search"><button id="book">Book</button><p id="out"></p><script>
        q.onkeydown = event => { if (event.key === 'Enter') out.textContent = 'Searched ' + q.value; };
        book.onclick = async () => {
          const answer = await fetch('/api/book', { method: 'POST', headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ guest: 'Morgan Test', time: '19:00' }) });
          out.textContent = 'Booked ' + (await answer.json()).id;
        };
      </script>`);
    }
    if (url === "/api/book" && method === "POST") {
      const id = 'R-' + (records.size + 1);
      records.set(id, JSON.parse(await body(request)));
      response.setHeader("content-type", "application/json");
      return response.end(JSON.stringify({ id }));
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
  for (const server of [site, provider]) {
    server?.closeAllConnections();
    if (server) await new Promise(resolve => server.close(resolve));
  }
});

function reference(view, name) {
  const row = view.page.split("\n").find(line => line.includes(name));
  assert.ok(row, view.page);
  const ref = row.match(/\[ref=((?:f\d+)?e\d+)\]/)?.[1];
  assert.ok(ref, row);
  return ref;
}

/** A session on its own context, its calls under runx's `network` setting. */
async function session(t, network, sites = { readOrigins: [origin, idp] }) {
  records = new Map();
  outside = 0;
  forged = 0;
  pinged = 0;
  consents = 0;
  lost = false;
  const context = await browser.newContext({ serviceWorkers: "block" });
  t.after(() => context.close());
  const driver = await browserSession(context, sitePolicy(sites));
  const call = (op, args = {}) => driver.call({ ...args, connector_operation: op, session_network: network });
  const action = (view, name, action, value) => call("page.act", {
    url: view.url, snapshot: view.snapshot, ref: reference(view, name), action, value,
  });
  const read = async pattern => {
    for (;;) {
      const view = await call("page.read");
      if (pattern.test(view.page)) return view;
      await delay(50);
    }
  };
  return { context, driver, call, action, read };
}

/** The booking form, opened from the site's front page and filled. */
async function filled(call, action) {
  const begin = await call("page.open", { url: origin + "/" });
  const form = await action(begin, '"Find a slot"', "follow");
  const guest = await action(form, '"Guest"', "fill", "Morgan Test");
  return action(guest, '"Time"', "select", "19:00");
}

test("a form posts as a person's does, with the site's own values, and its record opens", async t => {
  const { call, action } = await session(t, "open");
  const ready = await filled(call, action);
  const [form] = ready.forms;
  assert.equal(form.destination, origin + "/booking");
  assert.equal(form.method, "post");
  assert.deepEqual(Object.fromEntries(form.fields.map(({ name, value }) => [name, value])),
    { "guest[name]": "Morgan Test", time: "19:00" });
  const done = await action(ready, '"Book"', "click");
  assert.deepEqual(done.sent, [{ method: "POST", destination: origin + "/booking", bytes: done.sent[0].bytes,
    status: 201, confirmation_url: origin + "/records/R-1" }]);
  assert.deepEqual(records.get("R-1"), {
    authenticity_token: "csrf-1", "cf-turnstile-response": "answer-1", "guest[name]": "Morgan Test", time: "19:00",
  });
  const record = await action(done, '"View reservation"', "follow");
  assert.match(record.page, /R-1/);
  assert.match(record.page, /19:00/);
});

test("a script's submission goes as a person's does on an open page and waits on a held one", async t => {
  for (const network of ["open", "held"]) {
    const { call, action, read } = await session(t, network);
    await call("page.open", { url: origin + "/live" });
    const loaded = await read(/Loaded/);
    assert.equal(pinged, 1);
    const clicked = await action(loaded, '"Ping"', "click");
    if (network === "open") {
      await read(/Sent/);
      assert.equal(forged, 1);
      assert.equal(clicked.sent[0].destination, origin + "/unexpected");
    } else {
      assert.equal(forged, 0);
      assert.deepEqual(clicked.pending.map(({ method, destination }) => ({ method, destination })),
        [{ method: "POST", destination: origin + "/unexpected" }]);
      // Anything but a release drops what waited.
      await call("page.open", { url: origin + "/live" });
      assert.equal(forged, 0);
    }
  }
  const { call, action, read } = await session(t, "open");
  const booked = await call("page.open", { url: origin + "/script" });
  const typed = await action(booked, '"Search"', "fill", "slots");
  assert.match((await action(typed, '"Search"', "press", "Enter")).page, /Searched slots/);
  await action(await call("page.read"), '"Book"', "click");
  await read(/Booked R-1/);
  assert.deepEqual(records.get("R-1"), { guest: "Morgan Test", time: "19:00" });
});

test("a held page sends what it would change only on an approved release, once", async t => {
  const { call, action } = await session(t, "held", { readOrigins: [origin], submitOrigins: [origin] });
  const clicked = await action(await filled(call, action), '"Book"', "click");
  assert.equal(records.size, 0);
  const [write] = clicked.pending;
  assert.equal(write.destination, origin + "/booking");
  assert.equal(write.carries["guest[name]"], "Morgan Test");
  const login = (await call("session")).login;
  const release = () => call("page.release", { write: write.write, destination: write.destination, phase: "perform", session_account: login });
  const [sent, again] = await Promise.allSettled([release(), release()]);
  assert.equal(sent.status, "fulfilled");
  assert.equal(again.status, "rejected");
  assert.equal(records.size, 1);
  assert.equal(sent.value.response_status, 201);
  assert.match(sent.value.page, /View reservation/);

  // A lost acknowledgement stays unknown, and nothing sends it again.
  lost = true;
  const retried = await action(await filled(call, action), '"Book"', "click");
  const [held] = retried.pending;
  await assert.rejects(call("page.release", { write: held.write, destination: held.destination, phase: "perform", session_account: login }), /outcome unknown/);
  assert.equal(records.size, 2);
  await assert.rejects(call("page.release", { write: held.write, destination: held.destination, phase: "perform", session_account: login }));
  assert.equal(records.size, 2);

  // Another context never holds this one's writes.
  const other = await session(t, "held");
  await assert.rejects(other.call("page.release", { write: held.write, destination: held.destination, phase: "perform", session_account: login }), /isn't held/);
});

test("the tab follows redirects within its sites and goes nowhere else", async t => {
  const listed = await session(t, "open", { readOrigins: [origin] });
  assert.match((await listed.call("page.open", { url: origin + "/redirect" })).page, /External destination/);
  await assert.rejects(listed.call("page.open", { url: origin + "/away" }));
  await assert.rejects(listed.call("page.open", { url: idp + "/landing" }), /outside the binding's sites/);
  assert.equal(outside, 1);
  // Without a list, anywhere public: never a loopback or private address.
  const anywhere = await session(t, "open", {});
  await assert.rejects(anywhere.call("page.open", { url: origin + "/" }), /outside the binding's sites/);
});

test("a check standing in for a page is ticked once, as a person does, and one only the person can clear says so", async t => {
  const { call } = await session(t, "open");
  const found = await call("page.open", { url: origin + "/find?q=rust" });
  assert.equal(found.url, origin + "/find?q=rust");
  assert.match(found.page, /Result for rust/);
  assert.equal(found.check, undefined);
  // Cleared beside a button, the check leaves the press to whoever works the page.
  const gate = await call("page.open", { url: origin + "/gate" });
  assert.deepEqual(gate.check, { by: "ALTCHA", solved: true, stands_in: true });
  assert.match(gate.page, /button "Continue"/);
  await assert.rejects(call("page.open", { url: origin + "/hold" }), /The site's check \(HUMAN\) needs a person/);
  // A check beside a form is the person's to tick when they send it.
  const signup = await call("page.open", { url: origin + "/signup" });
  assert.deepEqual(signup.check, { by: "ALTCHA", solved: false, stands_in: false });
});

test("a search reads an engine's results page in a tab of its own, and moves on to the next engine only when one can't answer", async t => {
  const context = await browser.newContext({ serviceWorkers: "block" });
  t.after(() => context.close());
  // The engines runx reads, their pages served here.
  const engines = ENGINES.map(engine => ({ ...engine, url: query =>
    `${origin}/serp/${engine.name.toLowerCase()}?q=${encodeURIComponent(query)}` }));
  const driver = await browserSession(context, sitePolicy({ readOrigins: [origin] }), undefined, undefined, engines);
  const call = (op, args = {}) => driver.call({ ...args, connector_operation: op, session_network: "open" });
  const search = args => call("search.query", { query: "rust 2024 edition", limit: 2, ...args });
  serps = { asked: [], results: [
    ["https://doc.rust-lang.org/edition-guide/rust-2024/index.html", "Rust 2024 - The Rust Edition Guide", "The 2024 edition."],
    ["https://blog.rust-lang.org/2025/02/20/Rust-1.85.0/", "Announcing Rust 1.85.0 and Rust 2024", "Rust 1.85 stabilises it."],
    ["https://lwn.net/Articles/1002456/", "The Rust 2024 Edition takes shape", "LWN on the edition."],
  ] };
  const page = await call("page.open", { url: origin + "/" });

  // The first engine answers, its redirects unwrapped and its ad left out.
  const first = await search();
  assert.deepEqual(first, { search: { results: [
    { url: "https://doc.rust-lang.org/edition-guide/rust-2024/index.html", title: "Rust 2024 - The Rust Edition Guide", excerpt: "The 2024 edition." },
    { url: "https://blog.rust-lang.org/2025/02/20/Rust-1.85.0/", title: "Announcing Rust 1.85.0 and Rust 2024", excerpt: "Rust 1.85 stabilises it." },
  ] } });
  assert.deepEqual(serps.asked, [{ engine: "duckduckgo", q: "rust 2024 edition" }]);
  // The agent's own page is as it was.
  const after = await call("page.read");
  assert.equal(after.url, page.url);
  assert.equal(after.tabs, 1);

  // An engine with no results to read hands on to the next, once each.
  serps.asked = [];
  serps.duckduckgo = "none";
  const second = await search({ include_domains: ["rust-lang.org"], limit: 5 });
  assert.deepEqual(second.search.results.map(result => result.url), [
    "https://doc.rust-lang.org/edition-guide/rust-2024/index.html",
    "https://blog.rust-lang.org/2025/02/20/Rust-1.85.0/",
  ]);
  assert.deepEqual(serps.asked, [
    { engine: "duckduckgo", q: "rust 2024 edition site:rust-lang.org" },
    { engine: "bing", q: "rust 2024 edition site:rust-lang.org" },
  ]);

  // With none left, it refuses and says why, never answering empty.
  serps.asked = [];
  Object.assign(serps, { bing: "none", mojeek: "refuse" });
  await assert.rejects(search(), /No search engine answered this search\. DuckDuckGo showed no results to read Bing showed no results to read Mojeek: The site refused this browser/);
  assert.equal(serps.asked.length, 3);
  // A publication-date bound a results page can't honour is refused before any engine is asked.
  serps.asked = [];
  await assert.rejects(search({ start_published_at: "2026-01-01T00:00:00Z" }), /can't bound its results by publication date/);
  assert.deepEqual(serps.asked, []);
});

test("a signed-in profile signs in to a site through its provider, by popup and by redirect", async t => {
  const { context, call, action, read } = await session(t, "open");
  await context.addCookies([{ name: "idp_session", value: "morgan", url: idp }]);
  const opened = await call("page.open", { url: origin + "/signin" });
  const consent = await action(opened, '"Sign in with Provider"', "click");
  assert.equal(consent.tabs, 2);
  assert.match(consent.url, /\/authorize/);
  await action(consent, '"Allow"', "click");
  const back = await read(/Signed in as Morgan/);
  assert.equal(back.tabs, 1);
  assert.equal(back.url, origin + "/signin");

  const page = await call("page.open", { url: origin + "/login" });
  const signedIn = await action(page, '"Allow"', "click");
  assert.equal(signedIn.url, origin + "/account");
  assert.match(signedIn.page, /Signed in as Morgan/);
  assert.equal(consents, 2);
});

test("the live view shows the person the run's tab, carries their drag, and the agent takes the tab back", async t => {
  const { context, driver, call } = await session(t, "held");
  await call("page.open", { url: origin + "/drag" });
  const scope = "a".repeat(64);
  const routes = liveView(new Map([[scope, { context, driver, run: { id: "root" } }]]));
  const server = createServer(routes);
  await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
  t.after(() => { server.closeAllConnections(); server.close(); });
  const base = `http://127.0.0.1:${server.address().port}/view/`;
  assert.deepEqual(await (await fetch(base + "b".repeat(64))).json(), { live: false });
  const first = await (await fetch(base + scope + "?after=0")).json();
  assert.equal(first.live, true);
  assert.equal(first.url, origin + "/drag");
  assert.ok(first.frame >= 1 && first.image.length > 100);
  const input = body => fetch(base + scope + "/input", { method: "POST", body: JSON.stringify(body) })
    .then(async response => assert.equal(response.status, 200, await response.text()));
  const at = (x, y) => ({ x: x / first.width, y: y / first.height });
  await input({ type: "down", ...at(20, 20) });
  await input({ type: "move", ...at(170, 20) });
  await input({ type: "move", ...at(320, 20) });
  await input({ type: "up", ...at(320, 20) });
  // The page is held, but the person's own request goes out as theirs.
  while (pinged !== 1) await delay(50);
  const next = await (await fetch(base + scope + "?after=" + first.frame)).json();
  assert.ok(next.frame > first.frame);
  const view = await call("page.read");
  assert.match(view.page, /Dragged 300/);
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
        const value = JSON.parse(await body(response));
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

test("the connector starts its binding's browser when none runs, and the browser stops once nothing is open", async t => {
  const binding = "auto-" + randomUUID().slice(0, 8);
  const tmp = await mkdtemp(join(await realpath("/tmp"), "runx-browser-test-"));
  t.after(() => rm(tmp, { recursive: true }));
  // The package's command, where an installed package puts it on PATH.
  const host = fileURLToPath(new URL("../src/host.mjs", import.meta.url));
  await writeFile(join(tmp, "runx-browser"), `#!/bin/sh\nexec "${process.execPath}" "${host}" "$@"\n`, { mode: 0o755 });
  const inputs = join(tmp, "inputs.json");
  await writeFile(inputs, JSON.stringify({ parameters: { profile: binding }, operation: "session" }));
  const tool = fileURLToPath(new URL("../../../connectors/browser/tools/browser/session/client.mjs", import.meta.url));
  const socket = join(await realpath("/tmp"), "runx-browser-" + process.getuid(), binding + ".sock");
  const standing = () => lstat(socket).then(() => true, () => false);
  for (const round of ["on first use", "again once it stopped"]) {
    assert.equal(await standing(), false, round);
    const { stdout } = await promisify(execFile)(process.execPath, [tool], {
      env: { PATH: `${tmp}:${process.env.PATH}`, HOME: process.env.HOME, RUNX_INPUTS_PATH: inputs },
    });
    assert.deepEqual(JSON.parse(stdout), { id: binding, login: "guest" }, round);
    while (await standing()) await delay(50);
  }
  // A browser that can't start sent nothing: the call refuses, with its fix.
  const broken = join(tmp, "broken");
  await mkdir(broken);
  await writeFile(join(broken, "runx-browser"), "#!/bin/sh\nexit 1\n", { mode: 0o755 });
  const { stdout: refused } = await promisify(execFile)(process.execPath, [tool], {
    env: { PATH: `${broken}:${process.env.PATH}`, HOME: process.env.HOME, RUNX_INPUTS_PATH: inputs },
  });
  assert.match(JSON.parse(refused).refused, /isn't installed on this machine\. Install it with npm i -g @runxhq\/browser/);
  // The connector starts the package version it ships with.
  const pinned = (await readFile(tool, "utf8")).match(/"@runxhq\/browser@([^"]+)"/)[1];
  assert.equal(pinned, JSON.parse(await readFile(new URL("../package.json", import.meta.url), "utf8")).version);
});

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

  const action = call => (view, name, action, value) => call("page.act", {
    url: view.url, snapshot: view.snapshot, ref: reference(view, name), action, value,
  });
  const ready = await filled(first, action(first));
  await assert.rejects(action(second)(ready, '"Book"', "click"), /changed/);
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
  await assert.rejects(action(first)(ready, '"Book"', "click"), /socket hang up|ECONNRESET|could not|did not complete/);
  assert.equal((await exited)[1], "SIGKILL");
  assert.equal((await lstat(socketPath)).isSocket(), true);
  assert.equal(records.size, 1);

  await start();
  assert.deepEqual(await first("session"), identity);
  const readback = await first("page.open", { url: origin + "/records/R-1" });
  assert.match(readback.page, /R-1/);
  assert.match(readback.page, /19:00/);
  await assert.rejects(action(first)(ready, '"Book"', "click"), /changed/);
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

test("native root sealing releases browser contexts while a held write's approval survives a runx restart", {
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
      - id: click
        operation: browser/page.act
        inputs:
          url: $steps.open.provider_operation.result.url
          snapshot: $steps.open.provider_operation.result.snapshot
          ref: ${submit}
          action: click
      - id: release
        operation: browser/page.release
        inputs:
          write: $steps.click.provider_operation.result.pending.0.write
          destination: $steps.click.provider_operation.result.pending.0.destination
        idempotency_key: $steps.click.provider_operation.result.snapshot
      - id: verify
        operation: browser/page.open
        inputs: {url: $steps.release.provider_operation.result.confirmation_url}
`);
  const env = {
    HOME: home, RUNX_HOME: home, RUNX_CWD: workspace, RUNX_BROWSER_NETWORK: "held",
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
  assert.equal(before.pending.length, 1);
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
  assert.equal(records.get("R-1")["guest[name]"], "Morgan Test");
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
