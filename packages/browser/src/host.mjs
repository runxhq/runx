#!/usr/bin/env node
import { lstat, mkdir, readFile, realpath, unlink } from "node:fs/promises";
import { createServer } from "node:http";
import { join } from "node:path";
import { connect } from "node:net";
import { chromium } from "playwright-core";
import { browserSession, Refused, sitePolicy } from "./session.mjs";

const config = JSON.parse(await readFile(process.argv[2], "utf8"));
const policy = sitePolicy(config.site);
if (!["local", "cdp"].includes(config.backend))
  throw Error("Choose a local or pre-provisioned CDP browser.");
if (config.backend === "cdp" && !process.env.RUNX_BROWSER_CDP)
  throw Error("A dedicated CDP endpoint is required.");
if (config.backend === "cdp" && (config.profile || policy.account))
  throw Error("Use a dedicated local profile for authenticated actions.");
const profile = config.binding;
if (typeof profile !== "string" || !/^[a-z0-9][a-z0-9_-]{0,47}$/.test(profile))
  throw Error("A browser binding name is required.");
const root = join(await realpath("/tmp"), "runx-browser-" + process.getuid());
await mkdir(root, { mode: 0o700, recursive: true });
const stat = await lstat(root);
if (!stat.isDirectory() || stat.uid !== process.getuid() || stat.mode & 0o077)
  throw Error("The socket directory must be private.");

const sessions = new Map();
const inFlight = new Set();
const contextOptions = { serviceWorkers: "block", acceptDownloads: false };
const idleMs = 30 * 60_000;
let browser;
let launch;
let seed;
const options = {
  headless: config.headless !== false,
  ...(config.executablePath
    ? { executablePath: config.executablePath }
    : { channel: config.channel ?? "chromium" }),
};
if (config.profile && (!/^[a-z0-9_-]{1,64}$/.test(config.profile) || !policy.account)) {
  throw Error("A dedicated profile needs a valid name and site account probe.");
}

async function chromiumForBinding() {
  if (browser?.isConnected()) return browser;
  launch ??= config.backend === "cdp"
    ? chromium.connectOverCDP(process.env.RUNX_BROWSER_CDP, { timeout: 10_000 })
    : chromium.launch(options);
  try { browser = await launch; }
  finally { launch = undefined; }
  return browser;
}

async function storageState() {
  if (!config.profile) return undefined;
  seed ??= readProfile();
  try { return await seed; }
  catch (error) { seed = undefined; throw error; }
}

async function readProfile() {
  const source = await chromium.launchPersistentContext(join(root, "profiles", config.profile), {
    ...options,
    ...contextOptions,
  });
  try {
    const state = await source.storageState({ indexedDB: true });
    const hosts = [...policy.origins].map(origin => new URL(origin).hostname);
    return {
      cookies: state.cookies.filter(({ domain }) => {
        const host = domain.replace(/^\./, "");
        return hosts.some(name => name === host || name.endsWith("." + host));
      }),
      origins: state.origins.filter(({ origin }) => policy.origins.has(origin)),
    };
  } finally { await source.close(); }
}

async function open() {
  const storage = await storageState();
  const chromium = await chromiumForBinding();
  const context = await chromium.newContext({ ...contextOptions, ...(storage && { storageState: storage }) });
  try {
    return { context, driver: await browserSession(context, policy, undefined, profile), touched: Date.now() };
  } catch (error) {
    await context.close();
    throw error;
  }
}

async function sessionFor(scope, operation) {
  let session = sessions.get(scope);
  if (!session) {
    if (operation !== "page.open" && operation !== "session")
      throw new Refused("The workflow's browser session is unavailable. Reopen the site to inspect it. Do not retry an unconfirmed submission.");
    session = await open();
    sessions.set(scope, session);
    session.context.once("close", () => {
      if (sessions.get(scope) === session) sessions.delete(scope);
    });
  }
  return session.driver;
}

const sweep = setInterval(() => {
  const now = Date.now();
  for (const [scope, session] of sessions) {
    if (inFlight.has(scope) || now - session.touched < idleMs) continue;
    sessions.delete(scope);
    void session.context.close().catch(() => {});
  }
}, 60_000).unref();

async function principal() {
  if (!policy.account) return { id: profile, login: "guest" };
  const probe = await open();
  try { return await probe.driver.call({ connector_operation: "session" }); }
  finally { await probe.context.close(); }
}

const operations = new Set([
  "session",
  "page.open",
  "page.read",
  "page.act",
  "page.release",
  "page.prepare",
]);
const server = createServer(async (req, res) => {
  const response = (code, value) => {
    res.writeHead(code, {
      "content-type": "application/json",
      "cache-control": "no-store",
    });
    res.end(JSON.stringify(value));
  };
  const operation = req.url?.slice(1);
  if (req.method !== "POST" || !operations.has(operation))
    return response(404, { refused: "Unknown operation." });
  let held;
  try {
    let length = 0;
    const chunks = [];
    for await (const chunk of req) {
      if ((length += chunk.length) > 65536)
        return response(413, { refused: "Browser input is too large." });
      chunks.push(chunk);
    }
    const input = JSON.parse(Buffer.concat(chunks).toString("utf8"));
    const scope = input.session_workflow;
    if (operation === "session" && scope === undefined)
      return response(200, await principal());
    if (typeof scope !== "string" || !/^[a-f0-9]{64}$/.test(scope))
      return response(409, { refused: "Runx must bind this browser operation to its workflow." });
    if (inFlight.has(scope))
      return response(409, { refused: "Another operation is still running in this workflow." });
    inFlight.add(scope);
    held = scope;
    if (operation === "session" && !policy.account)
      return response(200, await principal());
    const driver = await sessionFor(scope, operation);
    response(200, await driver.call({ ...input, connector_operation: operation }));
  } catch (error) {
    if (error instanceof Refused)
      return response(409, { refused: error.message });
    // Playwright errors can contain page text, filled secrets, or a CDP URL.
    response(502, {
      error:
        "Browser operation did not complete. Inspect current site state before retrying.",
    });
  } finally {
    if (held !== undefined) {
      const session = sessions.get(held);
      if (session) session.touched = Date.now();
      inFlight.delete(held);
    }
  }
});
server.requestTimeout = 30000;
const socket = join(root, profile + ".sock");
function listen() {
  return new Promise((resolve, reject) => {
    const failed = error => { server.off("listening", ready); reject(error); };
    const ready = () => { server.off("error", failed); resolve(); };
    server.once("error", failed);
    server.once("listening", ready);
    server.listen(socket);
  });
}

function occupied() {
  return new Promise((resolve, reject) => {
    const probe = connect(socket);
    probe.once("connect", () => { probe.destroy(); resolve(true); });
    probe.once("error", error => {
      if (["ECONNREFUSED", "ENOENT"].includes(error.code)) resolve(false);
      else reject(error);
    });
    probe.setTimeout(1000, () => probe.destroy(new Error("The browser binding is still in use.")));
  });
}

try {
  await listen();
} catch (error) {
  if (error.code !== "EADDRINUSE") throw error;
  const held = await lstat(socket);
  if (!held.isSocket() || held.uid !== process.getuid() || await occupied()) throw error;
  const same = await lstat(socket);
  if (same.dev !== held.dev || same.ino !== held.ino) throw error;
  await unlink(socket);
  await listen();
}
process.stdout.write("ready\n");

async function close() {
  clearInterval(sweep);
  server.close();
  for (const { context } of sessions.values()) await context.close().catch(() => {});
  if (browser) await browser.close();
  server.closeAllConnections();
}
for (const signal of ["SIGTERM", "SIGINT"]) {
  process.once(signal, () => {
    void close().catch(() => {
      process.exitCode = 1;
    });
  });
}
