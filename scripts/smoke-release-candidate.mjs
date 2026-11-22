#!/usr/bin/env node

import { spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { startLoopbackRegistry } from "./lib/loopback-registry.mjs";

const options = parseArgs(process.argv.slice(2));
const runx = path.resolve(options.runxBin);
const expectedVersion = options.expectedVersion;
const worker = path.join(
  path.dirname(runx),
  process.platform === "win32" ? "runx-js-worker.exe" : "runx-js-worker",
);
const root = mkdtempSync(path.join(os.tmpdir(), "runx-release-candidate-"));
const home = path.join(root, "home");
const receipts = path.join(root, "receipts");
const registry = await startLoopbackRegistry({ publisher: "acme" });

try {
  requireFile(runx, "--runx-bin");
  requireFile(worker, "adjacent JavaScript worker");
  if (process.platform !== "win32") {
    chmodSync(runx, 0o755);
    chmodSync(worker, 0o755);
  }

  const version = run(["--version"]).stdout.trim();
  if (expectedVersion && !version.includes(expectedVersion)) {
    throw new Error(`candidate version mismatch: ${version}`);
  }

  writeFileSync(
    path.join(root, ".env"),
    [
      "RELEASE_SMOKE_MARKER=workspace-env",
      "RELEASE_SMOKE_UNDECLARED=must-not-cross",
      "",
    ].join("\n"),
  );
  const quickstart = proveQuickstart();
  const nested = proveNestedRegistryExecution();
  const environment = proveDeclaredEnvironment();
  const fileScope = proveFileScope();
  const context = proveOperatorContext();
  const approval = proveSingleApproval();
  const interruption = await proveInterruption();

  process.stdout.write(`${JSON.stringify({
    status: "passed",
    version,
    checks: {
      adjacent_worker: true,
      readme_quickstart: quickstart,
      nested_signed_registry: nested,
      declared_workspace_environment: environment,
      file_scope: fileScope,
      operator_context_digest: context,
      single_approval: approval,
      interruption,
    },
  })}\n`);
} finally {
  await registry.stop();
  rmSync(root, { recursive: true, force: true });
}

/**
 * The README's first run, on every release platform: a checked-in Node.js
 * command that starts with the platform's own environment (on Windows,
 * node.exe aborts without SystemRoot) and seals the greeting it was given.
 */
function proveQuickstart() {
  const example = path.join(path.dirname(fileURLToPath(import.meta.url)), "..", "examples", "hello-world");
  const output = runJson([
    "skill",
    example,
    "--run-id",
    "first-run",
    "-i",
    "message=Hello, runx.",
    "--receipt-dir",
    receipts,
    "--json",
  ]);
  if (
    output.status !== "sealed"
    || output.result?.message !== "Hello, runx."
    || output.outcome !== "completed"
  ) {
    throw new Error(`the README quickstart did not seal its greeting: ${JSON.stringify(output)}`);
  }
  return true;
}

function proveNestedRegistryExecution() {
  const child = path.join(root, "registry-child");
  writeSkill(
    child,
    "registry-child",
    `version: "1.0.0"
minimum_runx: 0.12.0
methods:
  run:
    steps:
      - id: run
        tool: {module: child.mjs}
        outputs:
          nested: {type: object}
`,
    "",
    { "release-candidate-child": "name: release-candidate-child\nmethod: run\nexpect: {status: sealed}\n" },
  );
  writeFileSync(
    path.join(child, "child.mjs"),
    `export default (_inputs, context) => ({
  nested: {
    message: "registry child",
    frozen: Object.isFrozen(context.environment),
  },
});
`,
  );
  // Published to a hosted registry on loopback, which signs it; its version
  // is its run.yaml's.
  run([
    "registry",
    "publish",
    child,
    "--registry",
    registry.url,
    "--publisher",
    "acme",
    "--json",
  ], { env: registry.publisherEnv });

  const parent = path.join(root, "registry-parent");
  writeSkill(
    parent,
    "registry-parent",
    `minimum_runx: 0.12.0
methods:
  run:
    result_from: [nested]
    steps:
      - id: nested
        skill: registry:acme/registry-child@1.0.0
`,
  );
  const output = runJson([
    "skill",
    parent,
    "--registry",
    registry.url,
    "--receipt-dir",
    receipts,
    "--json",
  ]);
  if (output.status !== "sealed") {
    throw new Error(`nested registry run was ${output.status}`);
  }
  const nested = output.result?.nested;
  if (
    nested?.message !== "registry child"
    || nested?.frozen !== true
  ) {
    throw new Error(`nested registry result drifted: ${JSON.stringify(nested)}`);
  }
  return true;
}

function proveDeclaredEnvironment() {
  const skill = path.join(root, "environment-probe");
  writeSkill(
    skill,
    "environment-probe",
    `minimum_runx: 0.12.0
methods:
  run:
    steps:
      - id: run
        tool: {module: environment.mjs, environment: {required: [RELEASE_SMOKE_MARKER]}}
        outputs:
          environment: {type: object}
`,
  );
  writeFileSync(
    path.join(skill, "environment.mjs"),
    `export default (_inputs, context) => ({
  environment: {
    marker: context.environment.RELEASE_SMOKE_MARKER,
    frozen: Object.isFrozen(context.environment),
    hasUndeclared: Object.hasOwn(
      context.environment,
      "RELEASE_SMOKE_UNDECLARED",
    ),
    keys: Object.keys(context.environment).sort(),
  },
});
`,
  );
  const output = runJson([
    "skill",
    skill,
    "--receipt-dir",
    receipts,
    "--json",
  ]);
  if (
    output.status !== "sealed"
    || output.result?.environment?.marker !== "workspace-env"
    || output.result?.environment?.frozen !== true
    || output.result?.environment?.hasUndeclared !== false
    || JSON.stringify(output.result?.environment?.keys)
      !== JSON.stringify(["RELEASE_SMOKE_MARKER"])
  ) {
    throw new Error(
      "declared workspace environment did not reach JavaScript intact and exclusively",
    );
  }
  return true;
}

function proveFileScope() {
  const workspace = path.join(root, "file-workspace");
  const external = path.join(root, "file-input");
  const ordinary = path.join(external, "notes.txt");
  const secret = path.join(external, ".env");
  const skill = path.join(workspace, "scope-probe");
  const marker = "release-file-scope";
  const visible = `${marker}-ordinary`;
  const protectedValue = `${marker}-secret`;
  mkdirSync(external);
  writeFileSync(ordinary, visible);
  writeFileSync(secret, `SYNTHETIC_SECRET=${protectedValue}\n`);
  writeSkill(skill, "scope-probe", `minimum_runx: 0.12.0
methods:
  read:
    inputs:
      file: {type: string}
    steps:
      - id: probe
        tool: fs.read
        inputs: {path: $input.file}
  unlisted:
    steps:
      - id: probe
        tool: fs.read
        inputs: {path: ${JSON.stringify(ordinary)}}
  search:
    inputs:
      directory: {type: string}
    steps:
      - id: probe
        tool: fs.search
        inputs: {path: $input.directory, pattern: ${marker}}
`);

  const probe = (method, args, status) => parseJson(run([
    "skill", `${skill}#${method}`, ...args, "--receipt-dir", receipts, "--json",
  ], {
    env: { RUNX_CWD: workspace },
    expectedStatuses: [status],
  }).stdout, `filesystem scope ${method}`);

  const unlisted = probe("unlisted", [], 1);
  const read = probe("read", ["-i", `file=${ordinary}`], 0);
  const search = probe("search", ["-i", `directory=${external}`], 0);
  const refused = probe("read", ["-i", `file=${secret}`], 1);
  if (unlisted.outcome !== "failed" || refused.outcome !== "failed") {
    throw new Error("the raw archive admitted an unlisted path or a secret file");
  }
  if (read.outcome !== "completed" || !JSON.stringify(read.result).includes(visible)) {
    throw new Error("the raw archive could not read the exact file its input named");
  }
  if (search.outcome !== "completed" || !JSON.stringify(search.result).includes(visible)) {
    throw new Error("the raw archive could not search the directory its input named");
  }
  if ([unlisted, read, search, refused].some((output) => JSON.stringify(output).includes(protectedValue))) {
    throw new Error("a native file tool exposed a protected file");
  }
  return true;
}

function proveOperatorContext() {
  const skill = path.join(root, "context-probe");
  const tail = "RUNX_RELEASE_CONTEXT_TAIL";
  const contextWitness = "Complete operating context remains available to the agent.\n"
    .repeat(22_000);
  writeSkill(
    skill,
    "context-probe",
    `minimum_runx: 0.12.0
methods:
  inspect:
    steps:
      - id: inspect
        agent: inspect-context
        outputs:
          report: {type: object}
`,
    [
      "## Agent task: inspect-context",
      "",
      "This manual proves that a packaged candidate carries the complete operating",
      "context into a turn. The final marker must survive without truncation.",
      "",
      contextWitness,
      `## Tail marker`,
      "",
      tail,
    ].join("\n"),
  );
  const result = run(
    ["skill", skill, "--receipt-dir", receipts, "--json"],
    { expectedStatuses: [2] },
  );
  if (preparedRunCount(result.stderr) !== 1) {
    throw new Error("operator context was not printed exactly once");
  }
  const output = parseJson(result.stdout, "operator context");
  const request = output.requests?.[0];
  if (request?.request_digest !== request?.artifact?.digest) {
    throw new Error("agent request digest does not match its artifact");
  }
  const envelope = readArtifact(request?.artifact).invocation?.envelope;
  const instructions = envelope?.instructions;
  if (
    typeof instructions !== "string"
    || Buffer.byteLength(instructions) <= 1024 * 1024
    || !instructions.includes(tail)
  ) {
    throw new Error("agent envelope omitted the complete skill manual");
  }
  const digest = `sha256:${createHash("sha256").update(instructions).digest("hex")}`;
  if (envelope.instructions_digest !== digest) {
    throw new Error("agent instructions digest does not match the delivered manual");
  }
  return true;
}

function proveSingleApproval() {
  const skill = path.join(root, "approval-probe");
  writeSkill(
    skill,
    "approval-probe",
    `minimum_runx: 0.12.0
methods:
  approve:
    result_from: [apply]
    steps:
      - id: approve
        ask: {gate: release-candidate.single-approval, reason: Prove one consequential action has one approval owner.}
      - id: apply
        guard:
          - {value: $steps.approve.approval_decision.approved, equals: true}
        tool: fs.write
        inputs:
          path: approval-proof.txt
          contents: one host-attested human approval
`,
  );
  const pausedResult = run(
    [
      "skill",
      skill,
      "--receipt-dir",
      receipts,
      "--json",
    ],
    { expectedStatuses: [2] },
  );
  const paused = parseJson(pausedResult.stdout, "approval pause");
  if (paused.requests?.length !== 1 || paused.requests[0]?.kind !== "approval") {
    throw new Error("approval probe did not yield exactly one approval");
  }
  if (preparedRunCount(pausedResult.stderr) !== 1) {
    throw new Error("approval probe did not emit exactly one initial Prepared run");
  }
  const { id: requestId, request_digest: requestDigest } = paused.requests[0];
  const agentAnswers = path.join(root, "agent-approval-answers.json");
  writeFileSync(
    agentAnswers,
    `${JSON.stringify({ answers: { [requestId]: { request_digest: requestDigest, value: { approved: true } } } })}\n`,
  );
  const rejectedAgentResult = run(
    [
      "resume",
      paused.run_id,
      agentAnswers,
      "--receipt-dir",
      receipts,
      "--json",
    ],
    { expectedStatuses: [1] },
  );
  if (
    !`${rejectedAgentResult.stdout}\n${rejectedAgentResult.stderr}`.includes(
      "is a person's to answer, under approvals",
    )
    || preparedRunCount(rejectedAgentResult.stderr) !== 0
  ) {
    throw new Error("agent-authored answer did not fail closed at the approval gate");
  }
  const answers = path.join(root, "approval-answers.json");
  writeFileSync(
    answers,
    `${JSON.stringify({ approvals: { [requestId]: { request_digest: requestDigest, approved: true } } })}\n`,
  );
  const resumedResult = run([
    "resume",
    paused.run_id,
    answers,
    "--receipt-dir",
    receipts,
    "--json",
  ]);
  const resumed = parseJson(resumedResult.stdout, "approval resume");
  const diagnostics = readArtifact(resumed.diagnostics_artifact);
  const actor = diagnostics.context?.step_outputs?.approve?.approval_decision?.by?.kind;
  const proof = path.join(root, "approval-proof.txt");
  if (
    resumed.status !== "sealed"
    || (resumed.requests?.length ?? 0) !== 0
    || actor !== "person"
    || !existsSync(proof)
    || readFileSync(proof, "utf8") !== "one host-attested human approval"
    || preparedRunCount(resumedResult.stderr) !== 0
  ) {
    throw new Error(
      `approved consequential run did not close through exactly one host-attested human gate: ${
        JSON.stringify({
          status: resumed.status,
          pending_requests: resumed.requests?.length ?? 0,
          actor,
          proof_exists: existsSync(proof),
          proof_contents: existsSync(proof) ? readFileSync(proof, "utf8") : null,
          prepared_runs_on_resume: preparedRunCount(resumedResult.stderr),
        })
      }`,
    );
  }
  return true;
}

function preparedRunCount(stderr) {
  return (stderr.match(/^Prepared run$/gmu) ?? []).length;
}

async function proveInterruption() {
  if (process.platform === "win32") {
    return "covered_by_windows_process_containment";
  }
  // A stand-in worker that answers nothing on its protocol pipe. It connects
  // to this script once it's running and answers on that connection while it
  // lives, so its connection closes when it dies.
  const server = net.createServer();
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  const connected = new Promise((resolve) => server.once("connection", resolve));
  const blockingWorker = path.join(root, "blocking-worker");
  writeFileSync(
    blockingWorker,
    `#!${process.execPath}\nconst s = require("node:net").connect(${port}, "127.0.0.1"); s.on("data", () => s.write("alive")); process.stdin.resume();\n`,
    { mode: 0o755 },
  );
  const skill = path.join(root, "interrupt-probe");
  writeSkill(
    skill,
    "interrupt-probe",
    `minimum_runx: 0.12.0
methods:
  run:
    steps:
      - id: run
        tool: {module: interrupt.mjs}
        outputs:
          completed: {type: boolean}
`,
  );
  writeFileSync(path.join(skill, "interrupt.mjs"), "export default () => ({ completed: true });\n");
  const child = spawn(
    runx,
    ["skill", skill, "--receipt-dir", receipts, "--json"],
    {
      cwd: root,
      env: {
        ...isolatedEnvironment(),
        RUNX_JS_WORKER_PATH: blockingWorker,
      },
      stdio: ["ignore", "pipe", "pipe"],
    },
  );
  const closed = new Promise((resolve) => {
    child.once("error", (error) => resolve({ error }));
    child.once("close", (code, signal) => resolve({ code, signal }));
  });
  // Interrupt once the worker is running; the candidate exiting first fails.
  const first = await Promise.race([
    connected.then((worker) => ({ worker })),
    closed.then((result) => ({ result })),
  ]);
  if (!first.worker) {
    server.close();
    throw new Error(
      `candidate exited before its JavaScript context became active: ${JSON.stringify(first.result)}`,
    );
  }
  if (!child.kill("SIGINT")) {
    throw new Error("candidate exited before SIGINT could be delivered");
  }
  // The candidate exits by its own path or its interrupt watchdog.
  const result = await closed;
  if (result.error) {
    throw result.error;
  }
  if (result.code !== 130 || result.signal) {
    throw new Error(
      `candidate did not close interruption with exit 130: ${JSON.stringify(result)}`,
    );
  }
  // The interrupt killed the worker before the candidate exited, so it can't
  // answer: its connection closes. One that survived answers.
  const fate = await new Promise((resolve) => {
    if (first.worker.destroyed) return resolve("gone");
    first.worker.once("data", () => resolve("alive"));
    first.worker.once("close", () => resolve("gone"));
    first.worker.once("error", () => resolve("gone"));
    first.worker.write("ping");
  });
  server.close();
  if (fate !== "gone") {
    throw new Error("the JavaScript worker survived the candidate's interruption");
  }
  return true;
}

function writeSkill(directory, name, profile, manualBody = "", tests = {}) {
  mkdirSync(directory, { recursive: true });
  writeFileSync(
    path.join(directory, "SKILL.md"),
    `---
name: ${name}
description: Release-candidate integration probe.
---

# ${name}

This package exercises a bounded release-candidate invariant.

${manualBody}
`,
  );
  writeFileSync(path.join(directory, "run.yaml"), profile);
  for (const [test, source] of Object.entries(tests)) {
    mkdirSync(path.join(directory, "tests"), { recursive: true });
    writeFileSync(path.join(directory, "tests", `${test}.yaml`), source);
  }
}

function runJson(args, expectedStatuses = [0]) {
  const result = run(args, { expectedStatuses });
  return parseJson(result.stdout, args.join(" "));
}

function run(args, { expectedStatuses = [0], env = {} } = {}) {
  const result = spawnSync(runx, args, {
    cwd: root,
    env: { ...isolatedEnvironment(), ...env },
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
  });
  if (result.error) throw result.error;
  if (!expectedStatuses.includes(result.status)) {
    throw new Error(
      `candidate ${args.join(" ")} exited ${result.status}\n${result.stderr}\n${result.stdout}`,
    );
  }
  return result;
}

function isolatedEnvironment() {
  return {
    ...Object.fromEntries(
      Object.entries(process.env).filter(([name]) => !name.startsWith("RUNX_")),
    ),
    INIT_CWD: root,
    RUNX_HOME: home,
    ...registry.env,
  };
}

function parseJson(value, context) {
  try {
    return JSON.parse(value);
  } catch {
    throw new Error(`${context} did not return JSON: ${value}`);
  }
}

function readArtifact(reference) {
  if (reference?.schema !== "runx.artifact.v1" || !reference.ref?.startsWith("runx:project-artifact:")) {
    throw new Error("candidate omitted the expected project artifact reference");
  }
  const bytes = readFileSync(path.resolve(root, reference.path));
  const digest = `sha256:${createHash("sha256").update(bytes).digest("hex")}`;
  if (bytes.length !== reference.size_bytes || digest !== reference.digest) {
    throw new Error("candidate artifact content does not match its reference");
  }
  return parseJson(bytes.toString("utf8"), "candidate artifact");
}

function requireFile(file, label) {
  if (!existsSync(file)) throw new Error(`${label} is missing: ${file}`);
}

function parseArgs(argv) {
  let runxBin = "";
  let expectedVersion = "";
  for (let index = 0; index < argv.length; index += 1) {
    const argument = argv[index];
    if (argument === "--runx-bin") {
      runxBin = argv[index + 1] ?? "";
      index += 1;
    } else if (argument === "--expected-version") {
      expectedVersion = argv[index + 1] ?? "";
      index += 1;
    } else {
      throw new Error(`unknown argument: ${argument}`);
    }
  }
  if (!runxBin) throw new Error("--runx-bin is required");
  return { runxBin, expectedVersion };
}
