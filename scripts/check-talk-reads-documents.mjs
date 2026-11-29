#!/usr/bin/env node
// Talk to runx answers from the workspace's documents on a real model: a new
// workspace with a fact in one of its notes, a new home, and the first thing
// the person says asks for that fact. It passes only when the first request
// runx sent the model names the note, and runx's answer says the fact. A
// test of a turn's tools can't show either: a request can offer every tool
// and still not say where the answer is. A model that searches finds it
// anyway, and a smaller one may not look, so the answer alone isn't enough
// either: the opening has to say where.
//
//   node scripts/check-talk-reads-documents.mjs [--runx <binary>] --set <key>=<value> ...
//
// Each --set is a `runx config set` for the model it runs on, as a person
// sets theirs up, e.g. --set agent.provider=local --set agent.endpoint_url=...
// The workspace and home are left behind on a failure, and their place said.
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { setTimeout as pause } from "node:timers/promises";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const flags = process.argv.slice(2);
const runxBin = flags.includes("--runx")
  ? path.resolve(flags[flags.indexOf("--runx") + 1])
  : path.join(root, "crates", "target", "debug", process.platform === "win32" ? "runx.exe" : "runx");
const settings = flags.flatMap((flag, at) => (flag === "--set" ? [flags[at + 1]] : []));
if (settings.length === 0 || settings.some((setting) => !setting?.includes("="))) {
  console.error("Say the model to check on: --set agent.provider=<provider> --set agent.model=<model> ...");
  process.exit(2);
}

// The fact is in a note among others, under a folder, as a person keeps one.
const FACT = "4471";
const NOTE = "sites/northside.md";
const QUESTION = "What's the gate code at the Northside depot?";
const DOCUMENTS = {
  "README.md": "# Depot operations\n\nNotes on running the depots.\n",
  [NOTE]: `# Northside depot\n\nOpen 6am to 6pm on weekdays.\n\n## Access\n\nThe gate code is ${FACT}. Visitors sign in at the front office.\n`,
  "sites/harbour.md": "# Harbour depot\n\nOpen 7am to 3pm. Deliveries use the east gate.\n",
  "plans/2027.md": "# Plans for 2027\n\nA second loading bay at Harbour.\n",
};

const place = mkdtempSync(path.join(os.tmpdir(), "runx-talk-reads-"));
const workspace = path.join(place, "workspace");
const env = { ...process.env, RUNX_HOME: path.join(place, "home") };
for (const [file, text] of Object.entries(DOCUMENTS)) {
  mkdirSync(path.dirname(path.join(workspace, file)), { recursive: true });
  writeFileSync(path.join(workspace, file), text);
}

const runx = (...args) => {
  const ran = spawnSync(runxBin, args, { cwd: workspace, env, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] });
  if (ran.error) throw ran.error;
  return ran;
};
const must = (...args) => {
  const ran = runx(...args);
  if (ran.status !== 0) throw new Error(`runx ${args.join(" ")} failed: ${ran.stderr || ran.stdout}`);
  return ran.stdout;
};

let passed = false;
try {
  spawnSync("git", ["init", "-q"], { cwd: workspace });
  for (const setting of settings) {
    const at = setting.indexOf("=");
    must("config", "set", setting.slice(0, at), setting.slice(at + 1));
  }
  must("on", "--not-at-login");
  const conversation = JSON.parse(must("loops", "--json")).conversation?.name ?? "runx";
  must("loop", "message", conversation, QUESTION);
  // The message is answered once the run it woke has ended: runx's own
  // limits end every run, so this waits on that, or on the loop saying it
  // couldn't run it. What the run told the person is its line.
  let woke;
  for (;;) {
    const view = JSON.parse(must("loop", "show", conversation, "--json"));
    woke = (view.wakes ?? []).find((wake) => wake.woken_by?.kind === "message");
    if (woke?.ended) break;
    if (!woke && view.summary?.state === "couldnt_run") throw new Error(`runx couldn't run the conversation: ${view.summary.why}`);
    await pause(1000);
  }
  const answered = woke.ended.ending?.as === "answered";
  const said = answered && (woke.line ?? "").includes(FACT);
  // The first request runx sent the model, as its record keeps it.
  const [first] = JSON.parse(must("history", woke.run, "--requests", "--json"));
  const named = JSON.stringify(first?.request?.messages ?? []).includes(NOTE);
  passed = said && named;
  console.log(`asked: ${QUESTION}\nrunx said: ${woke.line ?? "nothing"}${answered ? "" : ` (it ended ${woke.ended.ending?.as})`}\nrun: ${woke.run}`);
  console.log(`${named ? "the opening names" : "the opening doesn't name"} ${NOTE}; ${said ? "the answer has" : "the answer doesn't have"} ${FACT}`);
  console.log(passed ? "passed" : "failed");
} finally {
  runx("off");
  if (passed) rmSync(place, { recursive: true, force: true });
  else console.log(`kept for a look: ${place}`);
}
process.exit(passed ? 0 : 1);
