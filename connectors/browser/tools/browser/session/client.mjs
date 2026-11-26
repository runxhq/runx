// A trusted runx process operation. The caller cannot choose a socket, CDP
// endpoint or browser profile. The native host_browser binding names the profile.
import { spawn } from "node:child_process";
import { accessSync, constants } from "node:fs";
import { lstat, readFile, realpath } from "node:fs/promises";
import { request } from "node:http";
import { delimiter, dirname, join } from "node:path";
import { createInterface } from "node:readline";

// The browser package this connector drives. A binding with no executor
// running gets its own, started here.
const PACKAGE = "@runxhq/browser@0.1.0";
const UNSTARTED = "runx's browser isn't installed on this machine. Install it with npm i -g @runxhq/browser, then try again.";

const input = JSON.parse(await readFile(process.env.RUNX_INPUTS_PATH, "utf8"));
const profile = input.parameters?.profile;
if (typeof profile !== "string" || !/^[a-z0-9][a-z0-9_-]{0,47}$/.test(profile))
  throw Error("Invalid native browser binding.");
// The tool starts with a scrubbed environment. Use the same fixed rendezvous
// directory as the executor and trust only a socket owned by this user.
const uid = process.getuid();
const root = join(await realpath("/tmp"), "runx-browser-" + uid);
const socketPath = join(root, profile + ".sock");
const operation =
  input.connector_operation ?? (input.operation === "session" ? "session" : "");

try {
  const ready = await listening() || await start() || await listening();
  let answer = ready && await call().catch(error => {
    // Nothing listened, so nothing was done: start the browser and call it.
    if (!["ENOENT", "ECONNREFUSED"].includes(error.code)) throw error;
    return again();
  });
  // It was stopping as the call came, before doing anything.
  if (answer?.status === 503) answer = await again();
  // No browser could be started, so nothing was sent: a refusal, with its fix.
  answer ||= { status: 409, body: JSON.stringify({ refused: UNSTARTED }) };
  if (answer.status === 200 || answer.status === 409) {
    process.stdout.write(JSON.stringify(JSON.parse(answer.body)));
  } else {
    process.stderr.write(
      "The browser could not confirm the operation. Inspect site state before retrying.\n",
    );
    process.exitCode = 1;
  }
} catch {
  process.stderr.write("The bound browser executor is unavailable.\n");
  process.exitCode = 1;
}

/** Whether the binding's executor socket stands, in this user's private directory. */
async function listening() {
  const directory = await lstat(root).catch(() => null);
  const socket = await lstat(socketPath).catch(() => null);
  if (directory && (!directory.isDirectory() || directory.uid !== uid || directory.mode & 0o077))
    throw Error("The browser socket directory isn't private.");
  if (socket && (!socket.isSocket() || socket.uid !== uid))
    throw Error("The browser socket isn't this user's.");
  return Boolean(socket);
}

function call() {
  return new Promise((resolve, reject) => {
    const job = request(
      { socketPath, path: "/" + operation, method: "POST", headers: { "content-type": "application/json" } },
      async res => {
        let body = "";
        for await (const chunk of res) {
          body += chunk;
          if (body.length > 262144) return reject(Error("Browser response exceeds the limit."));
        }
        resolve({ status: res.statusCode, body });
      },
    );
    job.on("error", reject);
    job.setTimeout(25000, () => job.destroy());
    job.end(JSON.stringify(input));
  });
}

// A browser started, then the call; nothing when none could be started.
async function again() {
  return await start() || await listening() ? call() : undefined;
}

// The binding's own browser, in a session of its own so it outlives this
// call, ready once it listens. One that ends first lost the start to another
// call's, or couldn't start.
function start() {
  const [command, ...args] = executor();
  return new Promise(resolve => {
    const child = spawn(command, [...args, "--binding", profile], {
      detached: true,
      stdio: ["ignore", "pipe", "ignore"],
    });
    child.once("error", () => resolve(false));
    child.once("exit", () => resolve(false));
    createInterface({ input: child.stdout }).once("line", line => {
      if (line !== "ready") return;
      child.removeAllListeners("exit");
      child.stdout.destroy();
      child.unref();
      resolve(true);
    });
  });
}

// The package's own command, where an installed or linked package puts it on
// PATH, else the pinned package through the npx beside this Node.
function executor() {
  for (const directory of (process.env.PATH ?? "").split(delimiter)) {
    if (directory && runnable(join(directory, "runx-browser"))) return [join(directory, "runx-browser")];
  }
  const npx = join(dirname(process.execPath), "npx");
  return [runnable(npx) ? npx : "npx", "--yes", PACKAGE];
}

function runnable(path) {
  try {
    accessSync(path, constants.X_OK);
    return true;
  } catch {
    return false;
  }
}
