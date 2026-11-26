import { createHash, randomUUID } from "node:crypto";
import { setTimeout as delay } from "node:timers/promises";
import { isDeepStrictEqual } from "node:util";
import { formSubmission, matchesSubmission, observedForms, shownHidden } from "./form.mjs";
import { httpUrl, requireThat } from "./protocol.mjs";

export { Refused } from "./protocol.mjs";

const TIMEOUT = 7_000;
const MAX_TREE = 24_000;
const ASSET_TYPES = new Set(["stylesheet", "script", "image", "font"]);
// Cloudflare's managed challenge stands in for a page with a 403. It runs
// from Cloudflare's challenge hosts and the site's challenge path, nowhere else.
const CHALLENGE_HOST = "challenges.cloudflare.com";
const CHALLENGE_PATH = "/cdn-cgi/challenge-platform/";
const SAMPLE = 250;

function digest(value) {
  return createHash("sha256").update(JSON.stringify(value)).digest("hex");
}

function sha256(text) {
  return createHash("sha256").update(text).digest("hex");
}

export function sitePolicy(raw) {
  const origins = raw.readOrigins ?? [raw.origin];
  requireThat(Array.isArray(origins) && origins.length > 0 && origins.length <= 32,
    "Choose up to 32 exact browser origins.");
  for (const value of origins) {
    requireThat(httpUrl(value).origin === value, "Use exact browser origins.");
  }
  const submitOrigins = raw.submitOrigins ?? [];
  requireThat(Array.isArray(submitOrigins) && submitOrigins.every(origin => origins.includes(origin)),
    "Submit origins must be among the bound origins.");
  const account = raw.account;
  if (account) {
    requireThat(origins.length === 1 && typeof account.path === "string" &&
      account.path.startsWith("/") && typeof account.id === "string" &&
      typeof account.login === "string", "The account probe needs a route, id and login.");
  }
  return { origins: new Set(origins), submitOrigins: new Set(submitOrigins), account };
}

export async function browserSession(context, policy, existingTab, guestId) {
  const id = randomUUID();
  const page = existingTab ?? await context.newPage();
  page.setDefaultTimeout(TIMEOUT);
  const navigation = new Map();
  const challenges = new Map();
  const touched = new Set();
  const sockets = new Set();
  // runx's browser.network setting, sent with each operation.
  let network = "open";
  let attended = false;
  let staged;
  let sending;
  let revision = 0;
  let tail = Promise.resolve();

  function admitted(url) {
    return policy.origins.has(url.origin);
  }

  // What a page may send besides moving the tab. Open, as a person's
  // browser does. Held, the same until the agent first acts on the page, then
  // only a bot check's own traffic, so a form's check keeps working.
  function sends(tab, url) {
    return network === "open" || !touched.has(tab) || checkTraffic(url);
  }

  function touch(tab) {
    touched.add(tab);
    if (network !== "held") return;
    for (const socket of sockets) void socket.close().catch(() => {});
    sockets.clear();
  }

  // The host also enforces its network boundary outside the browser. The
  // tab moves only within the bound origins, and a held page's assets load
  // only while runx navigates it.
  await context.routeWebSocket("**/*", socket => {
    let url;
    try { url = httpUrl(socket.url().replace(/^ws/, "http")); }
    catch { return socket.close(); }
    if (!attended && !sends(page, url)) return socket.close();
    socket.connectToServer();
    sockets.add(socket);
  });
  await context.route("**/*", async route => {
    const request = route.request();
    let frame;
    try { frame = request.frame(); }
    catch { return route.abort("blockedbyclient"); }
    const tab = frame.page();
    let url;
    try { url = httpUrl(request.url()); }
    catch { return route.abort("blockedbyclient"); }
    // The person working the live view acts for themselves.
    if (attended && tab === page) return route.continue();
    const top = frame === tab.mainFrame();
    const challenge = challenges.get(tab);
    if (challenge && challengeTraffic(challenge, url, request, top)) return route.continue();
    if (!(top && request.isNavigationRequest()) && sends(tab, url)) return route.continue();
    if (!top) return route.abort("blockedbyclient");
    const scope = navigation.get(tab);
    if (scope && ["GET", "HEAD"].includes(request.method()) && admitted(url) &&
        (request.isNavigationRequest() ? url.href === scope.href :
          url.origin === scope.origin && ASSET_TYPES.has(request.resourceType()))) {
      return route.continue();
    }
    const action = sending;
    if (tab !== page || !action || action.dispatched || request.method() !== "POST" ||
        url.href !== action.destination || !request.isNavigationRequest() || !matchesSubmission(request, action)) {
      return route.abort("blockedbyclient");
    }
    action.dispatched = true;
    try {
      // Chromium may resend a POST after a lost connection. Forward only
      // the held request, with transport retries and redirects disabled.
      const response = await route.fetch({ maxRetries: 0, maxRedirects: 0, timeout: TIMEOUT });
      try {
        const status = response.status();
        const location = response.headers().location;
        if (status >= 200 && status < 400) {
          action.acknowledgement = { status, confirmation_url: null };
          if (location) {
            const receipt = httpUrl(location, url);
            if (receipt.origin === url.origin && admitted(receipt))
              action.acknowledgement.confirmation_url = receipt.href;
          }
        }
        if (status >= 300 && status < 400) return await route.abort("blockedbyclient");
        return await route.fulfill({ response });
      } finally {
        await response.dispose();
      }
    } catch {
      await route.abort("failed").catch(() => {});
    }
  });

  async function navigate(tab, address, signal) {
    const url = httpUrl(address);
    requireThat(admitted(url), "The address is outside the bound browser scope.");
    endChallenge(tab);
    touched.delete(tab);
    if (tab === page) sockets.clear();
    // Playwright request routes apply only to the first hop. The browser's
    // response-stage hook prevents additional navigation from a redirect.
    const client = await context.newCDPSession(tab);
    client.on("Fetch.requestPaused", event => {
      const status = event.responseStatusCode;
      const location = event.responseHeaders?.find(header => header.name.toLowerCase() === "location");
      const challenge = challenges.get(tab);
      const isRedirect = status >= 300 && status < 400 && location !== undefined &&
        !(challenge && challengeDocument(challenge, location.value, event.request.url));
      const method = isRedirect ? "Fetch.failRequest" : "Fetch.continueRequest";
      const arguments_ = { requestId: event.requestId };
      if (isRedirect) arguments_.errorReason = "BlockedByClient";
      void client.send(method, arguments_).catch(() => {});
    });
    await client.send("Network.setBypassServiceWorker", { bypass: true });
    await client.send("Fetch.enable", { patterns: [{ urlPattern: "*", requestStage: "Response" }] });
    navigation.set(tab, url);
    try {
      let response = await tab.goto(url.href, { waitUntil: "domcontentloaded", timeout: TIMEOUT });
      if (response?.headers()["cf-mitigated"] === "challenge") {
        response = await passChallenge(tab, url, client, signal);
        await tab.waitForLoadState("domcontentloaded", { timeout: TIMEOUT });
      }
      const refused = [403, 429].includes(response?.status());
      requireThat(response?.ok() && new URL(tab.url()).origin === url.origin, refused
        ? "The site refused this browser. If its page asks for a person, hand off to the person to clear it in the live view, then read the page again."
        : "The site did not return the admitted page.");
    } finally {
      navigation.delete(tab);
      if (challenges.get(tab)?.client !== client) await client.detach().catch(() => {});
    }
  }

  // Let the challenge's own traffic through and tick its checkbox once, when
  // it shows one. The page Cloudflare then releases is the admitted page. A
  // fresh challenge after that click means Cloudflare refused this browser.
  // The challenge then stays open in the window for the person to clear.
  async function passChallenge(tab, url, client, signal) {
    const challenge = { origin: url.origin, pathname: url.pathname, client };
    challenges.set(tab, challenge);
    let clicked = false;
    let released;
    let refused = false;
    const watch = response => {
      if (response.frame() !== tab.mainFrame() || !response.request().isNavigationRequest() ||
          !challengeDocument(challenge, response.url())) return;
      if (response.headers()["cf-mitigated"] !== "challenge") released = response;
      else if (clicked) refused = true;
    };
    tab.on("response", watch);
    try {
      for (;;) {
        if (released) {
          challenges.delete(tab);
          return released;
        }
        requireThat(!refused,
          "Cloudflare did not accept this browser. Hand off to the person to clear the check in the open window, then open the page again.");
        requireThat(!signal?.aborted && !tab.isClosed(),
          "The operation ended before the site's check cleared. Inspect the page again.");
        if (!clicked) {
          const point = await challengeCheckbox(tab).catch(() => null);
          if (point) {
            await tab.mouse.click(point.x, point.y);
            clicked = true;
          }
        }
        await delay(SAMPLE);
      }
    } finally {
      tab.off("response", watch);
    }
  }

  async function challengeCheckbox(tab) {
    const frame = tab.frames().find(child => child.parentFrame() === tab.mainFrame() &&
      URL.canParse(child.url()) && challengeHost(new URL(child.url())));
    if (!frame) return null;
    const owner = await (await frame.frameElement()).boundingBox();
    if (!owner) return null;
    // The checkbox sits in a closed shadow root that page scripts cannot
    // reach. The frame's DOM, read over CDP, includes it.
    const client = await context.newCDPSession(frame);
    try {
      const { root } = await client.send("DOM.getDocument", { depth: -1, pierce: true });
      const box = findCheckbox(root);
      if (!box) return null;
      const { model } = await client.send("DOM.getBoxModel", { nodeId: box.nodeId });
      if (!model.width || !model.height) return null;
      const [left, top, , , right, bottom] = model.content;
      return { x: owner.x + (left + right) / 2, y: owner.y + (top + bottom) / 2 };
    } finally {
      await client.detach().catch(() => {});
    }
  }

  function endChallenge(tab) {
    const challenge = challenges.get(tab);
    if (!challenge) return;
    challenges.delete(tab);
    void challenge.client.detach().catch(() => {});
  }

  async function principal() {
    if (!policy.account) return { id: guestId ?? id, login: "guest" };
    const probe = await context.newPage();
    try {
      const url = httpUrl(policy.account.path, [...policy.origins][0]);
      await navigate(probe, url.href);
      const fields = await Promise.all(
        [policy.account.id, policy.account.login].map(selector => probe.locator(selector).innerText()),
      );
      requireThat(fields.every(value => value.length > 0 && value.length <= 256),
        "The site did not identify the signed-in account.");
      return { id: fields[0], login: fields[1] };
    } finally { await probe.close(); }
  }

  async function observe(offset = 0) {
    const url = page.url();
    requireThat(url !== "about:blank" && admitted(httpUrl(url)), "Open a scoped page first.");
    const tree = await page.ariaSnapshot({ mode: "ai", timeout: TIMEOUT });
    requireThat(Number.isSafeInteger(offset) && offset >= 0 && offset <= tree.length, "Invalid offset.");
    const end = offset + MAX_TREE;
    const forms = await observedForms(page, tree.slice(0, MAX_TREE));
    const owner = await principal();
    requireThat(page.url() === url, "The page changed during observation.");
    return {
      url,
      snapshot: digest([id, revision, url, tree, forms, owner]),
      page: tree.slice(offset, end),
      forms,
      next_offset: end < tree.length ? end : null,
      tree,
    };
  }

  async function current(input) {
    requireThat(!challenges.has(page),
      "The site's check is still open. Once the person clears it, open the page again.");
    const view = await observe();
    requireThat(view.url === input.url && view.snapshot === input.snapshot,
      "The page or account changed. Observe it again.");
    return view;
  }

  async function control(input, view) {
    requireThat(/^(?:f\d{1,8})?e\d{1,8}$/.test(input.ref) && view.tree.includes(`[ref=${input.ref}]`),
      "Use a control reference from the current observation.");
    const target = page.getByRef(input.ref);
    requireThat(await target.count() === 1 && await target.isVisible(),
      "The referenced control is missing or ambiguous.");
    return target;
  }

  async function act(input, view, signal) {
    const target = await control(input, view);
    let perform;
    if (input.action === "follow") {
      const href = await target.evaluate(el => el instanceof HTMLAnchorElement ? el.href : null);
      requireThat(href, "Follow needs a rendered link.");
      perform = () => navigate(page, href, signal);
    } else if (input.action === "click") {
      const submits = await target.evaluate(el => Boolean(el.form && el.type === "submit"));
      requireThat(!submits, "Prepare the form before asking runx to submit it.");
      perform = () => target.click();
    } else if (input.action === "fill") {
      requireThat(typeof input.value === "string", "Fill needs a value.");
      const secret = await target.evaluate(el => ["password", "file"].includes(el.type));
      requireThat(!secret, "This field needs the person's input.");
      perform = () => target.fill(input.value);
    } else if (input.action === "select") {
      requireThat(typeof input.value === "string", "Select needs an option label.");
      perform = () => target.selectOption({ label: input.value });
    } else if (input.action === "scroll") {
      perform = () => target.scrollIntoViewIfNeeded();
    } else {
      requireThat(false, "Unknown browser action.");
    }
    // A rejected request leaves the observation intact. Once dispatched, an
    // action may change the page even if its acknowledgement is lost.
    revision++;
    staged = undefined;
    if (["click", "fill", "select"].includes(input.action)) touch(page);
    await perform();
    return publicView(await observe());
  }

  async function prepare(input, view) {
    const form = await formSubmission(await control(input, view));
    const destination = httpUrl(form.destination, view.url);
    requireThat(destination.origin === httpUrl(view.url).origin &&
      policy.submitOrigins.has(destination.origin),
      "This site is outside the binding's submission authority.");
    // The person approves the terms and the site's own hidden values as
    // shown. The proposal also binds the hidden values whole and which
    // bot-check answers must ride along.
    const shown = { url: view.url, snapshot: view.snapshot, ref: input.ref,
      destination: destination.href, terms: form.terms, hidden: shownHidden(form.hidden, sha256) };
    staged = { ...shown, values: form.hidden, tokens: form.tokens };
    return { ...shown, proposal: digest(staged) };
  }

  async function release(input) {
    requireThat(input.phase === "perform", "runx must perform this native write.");
    const view = await current(input);
    const identity = await principal();
    requireThat(input.session_account === identity.login, "The browser account changed.");
    requireThat(staged && input.proposal === digest(staged) && input.ref === staged.ref &&
      input.snapshot === staged.snapshot && input.destination === staged.destination &&
      isDeepStrictEqual(input.terms, staged.terms) && isDeepStrictEqual(input.hidden ?? {}, staged.hidden),
      "The approved proposal is unavailable or different.");
    const button = await control(input, view);
    const live = await formSubmission(button);
    requireThat(httpUrl(live.destination, view.url).href === staged.destination &&
      isDeepStrictEqual(live.terms, staged.terms) && isDeepStrictEqual(live.hidden, staged.values) &&
      isDeepStrictEqual(live.tokens, staged.tokens), "The form terms or destination changed.");
    const action = { ...staged, dispatched: false, acknowledgement: undefined };
    staged = undefined;
    sending = action;
    revision++;
    try {
      // A navigation triggered by the submit may itself report an aborted
      // move if the transport response was lost or required a fresh read.
      await button.click().catch(() => {});
      if (!action.acknowledgement) {
        throw new Error("Submission outcome unknown. Inspect the site before any retry.");
      }
      return { destination: action.destination, terms: action.terms,
        response_status: action.acknowledgement.status,
        confirmation_url: action.acknowledgement.confirmation_url };
    } finally { sending = undefined; }
  }

  async function handle(input, signal) {
    if (input.session_network !== undefined) {
      requireThat(["open", "held"].includes(input.session_network),
        "runx sent an unknown browser.network setting.");
      network = input.session_network;
    }
    if (attended) {
      // The agent takes the tab back. The page may hold what the person
      // typed, and its observations are stale.
      attended = false;
      endChallenge(page);
      touch(page);
      staged = undefined;
      revision++;
    }
    switch (input.connector_operation) {
      case "session": return principal();
      case "page.open":
        staged = undefined;
        revision++;
        await navigate(page, input.url, signal);
        return publicView(await observe());
      case "page.read": {
        const view = await observe(input.offset);
        if (input.offset) requireThat(input.snapshot === view.snapshot, "Read the changed page from the beginning.");
        return publicView(view);
      }
      case "page.act": return act(input, await current(input), signal);
      case "page.prepare": return prepare(input, await current(input));
      case "page.release": return release(input);
      default: requireThat(false, "Unknown browser operation.");
    }
  }

  return {
    page,
    call(input, signal) {
      const next = tail.then(() => handle(input, signal));
      tail = next.catch(() => {});
      return next;
    },
    // The person is working the tab through the live view until the
    // agent's next operation.
    attend() { attended = true; },
  };
}

function publicView({ tree, ...value }) {
  return value;
}

// The page the challenge stands in for, with whatever query the challenge adds.
function challengeDocument(challenge, address, base) {
  try {
    const url = new URL(address, base);
    return url.origin === challenge.origin && url.pathname === challenge.pathname;
  } catch {
    return false;
  }
}

function challengeHost(url) {
  return url.protocol === "https:" &&
    (url.hostname === CHALLENGE_HOST || url.hostname.endsWith("." + CHALLENGE_HOST));
}

// Cloudflare's, Google's and hCaptcha's checks verify from these alone.
function checkTraffic(url) {
  if (url.protocol !== "https:") return false;
  const under = domain => url.hostname === domain || url.hostname.endsWith("." + domain);
  return challengeHost(url) || under("hcaptcha.com") ||
    (["www.google.com", "www.recaptcha.net", "www.gstatic.com"].includes(url.hostname) &&
      url.pathname.startsWith("/recaptcha/"));
}

function challengeTraffic(challenge, url, request, top) {
  const navigates = top && request.isNavigationRequest();
  if (challengeHost(url)) return !navigates;
  if (url.origin !== challenge.origin) return false;
  if (url.pathname.startsWith(CHALLENGE_PATH)) return !navigates;
  return navigates && url.pathname === challenge.pathname;
}

function findCheckbox(node) {
  if (!node) return null;
  const attributes = node.nodeName === "INPUT" ? node.attributes ?? [] : [];
  for (let index = 0; index < attributes.length; index += 2) {
    if (attributes[index] === "type" && attributes[index + 1] === "checkbox") return node;
  }
  for (const child of [...node.children ?? [], ...node.shadowRoots ?? [], node.contentDocument]) {
    const found = findCheckbox(child);
    if (found) return found;
  }
  return null;
}
