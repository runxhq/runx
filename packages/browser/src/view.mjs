// The live view: a person sees a workflow's tab and works it with their own
// clicks and keys, wherever the browser runs. It streams the tab over CDP,
// so it works headed, headless or attached, and shows only that tab.
import { randomBytes, timingSafeEqual } from "node:crypto";
import { writeFile } from "node:fs/promises";
import { createServer } from "node:http";

const KEYS = {
  Enter: 13, Backspace: 8, Tab: 9, Escape: 27, Delete: 46,
  ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39, ArrowDown: 40,
};

const PAGE = `<!doctype html>
<meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>runx browser</title>
<style>
body{margin:0;font:15px system-ui,sans-serif;background:#16161a;color:#eee}
nav{padding:12px 16px;display:flex;gap:8px;flex-wrap:wrap}
button{font:inherit;padding:6px 10px;border-radius:6px;border:1px solid #555;background:#26262c;color:#eee;cursor:pointer}
img{display:block;max-width:100vw;max-height:calc(100vh - 60px);margin:0 auto;outline:none;cursor:pointer}
p{padding:0 16px;color:#aaa}
</style>
<nav id="sessions"></nav><p id="note">Loading browser sessions.</p><img id="tab" tabindex="0" hidden alt="">
<script>
const [list, note, view] = ["sessions", "note", "tab"].map(id => document.getElementById(id));
const token = location.hash.slice(1);
const headers = { authorization: "Bearer " + token };
let stream;
async function load() {
  const response = await fetch("sessions", { headers });
  if (!response.ok) return note.textContent = "This view needs its access link.";
  const open = await response.json();
  note.textContent = open.length ? "Choose a browser session." : "No browser session is open.";
  list.replaceChildren(...open.map(item => {
    const button = document.createElement("button");
    button.textContent = item.title || item.url;
    button.title = item.url;
    button.onclick = () => watch(item.scope);
    return button;
  }));
}
function watch(scope) {
  stream?.close();
  stream = new EventSource("sessions/" + scope + "/frames?token=" + encodeURIComponent(token));
  stream.onmessage = event => { view.src = "data:image/jpeg;base64," + event.data; view.hidden = false; };
  stream.onerror = () => { note.textContent = "The session ended."; };
  note.textContent = "Click and type in the page. The agent takes over again when it resumes.";
  view.focus();
  // One request at a time, in order, so a drag arrives as it was made.
  let queue = Promise.resolve();
  const send = body => queue = queue.then(() => fetch("sessions/" + scope + "/input", {
    method: "POST", headers: { ...headers, "content-type": "application/json" }, body: JSON.stringify(body),
  })).catch(() => {});
  const at = event => {
    const box = view.getBoundingClientRect();
    return { x: (event.clientX - box.left) / box.width, y: (event.clientY - box.top) / box.height };
  };
  let pressed = false;
  let moving = false;
  view.style.touchAction = "none";
  view.ondragstart = event => event.preventDefault();
  view.onpointerdown = event => {
    view.focus();
    view.setPointerCapture(event.pointerId);
    pressed = true;
    send({ type: "down", ...at(event) });
  };
  view.onpointermove = event => {
    if (!pressed || moving) return;
    moving = true;
    send({ type: "move", ...at(event) }).then(() => { moving = false; });
  };
  view.onpointerup = event => {
    if (!pressed) return;
    pressed = false;
    send({ type: "up", ...at(event) });
  };
  view.onwheel = event => { event.preventDefault(); send({ type: "wheel", ...at(event), dx: event.deltaX, dy: event.deltaY }); };
  view.onkeydown = event => {
    if (event.metaKey || event.ctrlKey) return;
    event.preventDefault();
    send(event.key.length === 1 ? { type: "text", text: event.key } : { type: "key", key: event.key });
  };
}
load();
</script>`;

/**
 * Serve the live view on 127.0.0.1:`port`. Its access link, with a fresh
 * token, is written to `linkFile` for the operator or the host's gateway.
 */
export async function serveView(port, sessions, linkFile) {
  const token = randomBytes(32).toString("base64url");
  const streams = new Map();

  function authorized(req, url) {
    const given = url.searchParams.get("token") ??
      req.headers.authorization?.replace(/^Bearer /, "") ?? "";
    const a = Buffer.from(given);
    const b = Buffer.from(token);
    return a.length === b.length && timingSafeEqual(a, b);
  }

  async function streamFor(scope, session) {
    let stream = streams.get(scope);
    if (stream) return stream;
    const client = await session.context.newCDPSession(session.driver.page);
    stream = { client, viewers: new Set(), metadata: undefined, pressed: false };
    client.on("Page.screencastFrame", ({ data, metadata, sessionId }) => {
      stream.metadata = metadata;
      void client.send("Page.screencastFrameAck", { sessionId }).catch(() => {});
      for (const viewer of stream.viewers) viewer.write(`data: ${data}\n\n`);
    });
    session.context.once("close", () => end(scope));
    await client.send("Page.startScreencast", { format: "jpeg", quality: 70 });
    streams.set(scope, stream);
    return stream;
  }

  function end(scope) {
    const stream = streams.get(scope);
    if (!stream) return;
    streams.delete(scope);
    for (const viewer of stream.viewers) viewer.end();
    void stream.client.detach().catch(() => {});
  }

  async function dispatch(stream, event) {
    const { client, metadata } = stream;
    const x = event.x * metadata.deviceWidth;
    const y = event.y * metadata.deviceHeight;
    if (event.type === "down") {
      stream.pressed = true;
      await client.send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
      await client.send("Input.dispatchMouseEvent", { type: "mousePressed", x, y, button: "left", buttons: 1, clickCount: 1 });
    } else if (event.type === "move") {
      await client.send("Input.dispatchMouseEvent", {
        type: "mouseMoved", x, y, ...(stream.pressed && { button: "left", buttons: 1 }),
      });
    } else if (event.type === "up") {
      stream.pressed = false;
      await client.send("Input.dispatchMouseEvent", { type: "mouseReleased", x, y, button: "left", buttons: 0, clickCount: 1 });
    } else if (event.type === "wheel") {
      await client.send("Input.dispatchMouseEvent", {
        type: "mouseWheel", x, y, deltaX: Number(event.dx) || 0, deltaY: Number(event.dy) || 0,
      });
    } else if (event.type === "text" && typeof event.text === "string") {
      await client.send("Input.insertText", { text: event.text.slice(0, 64) });
    } else if (event.type === "key" && KEYS[event.key]) {
      const key = { key: event.key, code: event.key, windowsVirtualKeyCode: KEYS[event.key] };
      await client.send("Input.dispatchKeyEvent", {
        ...key, type: event.key === "Enter" ? "keyDown" : "rawKeyDown", ...(event.key === "Enter" && { text: "\r" }),
      });
      await client.send("Input.dispatchKeyEvent", { ...key, type: "keyUp" });
    }
  }

  const server = createServer(async (req, res) => {
    const url = new URL(req.url ?? "/", "http://view");
    const send = (code, value) => {
      res.writeHead(code, { "content-type": "application/json", "cache-control": "no-store" });
      res.end(JSON.stringify(value));
    };
    if (req.method === "GET" && url.pathname === "/") {
      res.writeHead(200, { "content-type": "text/html; charset=utf-8", "cache-control": "no-store" });
      return res.end(PAGE);
    }
    if (!authorized(req, url)) return send(401, { refused: "The live view needs its access link." });
    try {
      if (req.method === "GET" && url.pathname === "/sessions") {
        return send(200, await Promise.all([...sessions].map(async ([scope, session]) => ({
          scope,
          run: session.run.id,
          url: session.driver.page.url(),
          title: await session.driver.page.title().catch(() => ""),
        }))));
      }
      const [, scope, verb] = url.pathname.match(/^\/sessions\/([a-f0-9]{64})\/(frames|input)$/) ?? [];
      const session = scope && sessions.get(scope);
      if (!session) return send(404, { refused: "No such browser session." });
      const stream = await streamFor(scope, session);
      if (req.method === "GET" && verb === "frames") {
        res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-store" });
        stream.viewers.add(res);
        res.once("close", () => {
          stream.viewers.delete(res);
          if (!stream.viewers.size) end(scope);
        });
        return;
      }
      if (req.method === "POST" && verb === "input") {
        let body = "";
        for await (const chunk of req) {
          body += chunk;
          if (body.length > 4096) return send(413, { refused: "Input is too large." });
        }
        requireMetadata(stream);
        session.driver.attend();
        await dispatch(stream, JSON.parse(body));
        return send(200, { ok: true });
      }
      return send(404, { refused: "Unknown view request." });
    } catch {
      return send(502, { error: "The live view could not reach the browser." });
    }
  });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(port, "127.0.0.1", resolve);
  });
  await writeFile(linkFile, `http://127.0.0.1:${server.address().port}/#${token}\n`, { mode: 0o600 });
  return server;
}

function requireMetadata(stream) {
  if (!stream.metadata) throw Error("No frame has arrived yet.");
}
