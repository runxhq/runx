#!/usr/bin/env node
import { spawn } from "node:child_process";
import os from "node:os";
import { performance } from "node:perf_hooks";
import { cargo, prebuiltBinEnv, rustBuildArgs, workspaceRoot } from "./rust-build.mjs";

const rustKernelBin = prebuiltBinEnv.RUNX_RUST_CLI_BIN;
const evalBinEnv = prebuiltBinEnv;
const rustBuildEnv = {
  CARGO_BUILD_JOBS: process.env.CARGO_BUILD_JOBS ?? defaultCargoBuildJobs(),
};

const results = [];

await runParallelGroup("source checks", [
  step("readiness structural guard", "node", ["scripts/check-readiness-structural.mjs"]),
  step("demo inventory guard", "node", ["scripts/check-demo-inventory.mjs", "--examples-only"]),
  step("boundary:check", "pnpm", ["boundary:check"]),
  step("license manifest", "node", ["scripts/check-license-edges.mjs", "--check", "manifest-complete"]),
  step("license identifiers", "node", ["scripts/check-license-edges.mjs", "--check", "identifiers"]),
  step("runtime architecture", "pnpm", ["runtime:architecture-check"]),
  step("runtime architecture's reading of tests", "node", ["--test", "scripts/runtime-architecture/context.test.mjs"]),
  step("test:boundary", "pnpm", ["test:boundary"]),
  step("typecheck", "pnpm", ["typecheck"]),
  step("public domain URLs", "pnpm", ["domains:check", "--core-only"]),
  step("release version sync", "pnpm", ["release:version:check"]),
  step("deterministic module engine decision", "node", [
    "scripts/check-deterministic-module-engine-decision.mjs",
    "docs/architecture/deterministic-module-engine.json",
  ]),
  step("integration module guard", "node", ["scripts/check-integration-test-modules.mjs"]),
  // A Criterion bench runs only as a target with its own main: under
  // libtest's test runner it runs nothing, and nothing else would notice.
  step("bench targets", "node", ["scripts/check-bench-targets.mjs"]),
  step("bench targets check's test", "node", ["--test", "scripts/check-bench-targets.test.mjs"]),
  step("example binary's test", "node", ["--test", "scripts/lib/rust-example.test.mjs"]),
  // Offline over fixed fixtures, so the performance gate can't drift unseen.
  step("perf:test-check", "node", ["scripts/check-runtime-perf-test.mjs"]),
  // The audit's own rules over fixed inspections; the audit itself needs the
  // built binary and runs in CI's core skills job.
  step("core skill audit self-test", "node", ["scripts/audit-core-skills.mjs", "--self-test"]),
  step("runx-py", "python3", ["-m", "unittest", "discover", "-s", "packages/sdk-python/tests", "-q"]),
]);

await runSerialGroup("rust structure checks", [
  step("rustfmt", cargo, ["fmt", "--manifest-path", "crates/Cargo.toml", "--all", "--check"]),
  step("rust:crate-graph", "pnpm", ["rust:crate-graph"]),
]);

// One invocation for every shipped binary and build-only example (see
// rust-build.mjs): the resolver unifies runx-runtime's feature set once, and
// every later step and test wrapper reads these binaries instead of building.
const rustBuild = await runStep(
  step("build rust binaries", cargo, rustBuildArgs),
  rustBuildEnv,
);

if (rustBuild.status === 0) {
  await runSerialGroup(
    "generated artifacts and fixtures",
    [
      step("core skills", "node", ["scripts/check-skill-version-drift.mjs", "--core-only"]),
      step("bundled core skills", "pnpm", ["bundled-skills:check"]),
      step("native capability snapshot", "pnpm", ["capabilities:snapshot:check"]),
      step("runtime capabilities", "pnpm", ["runtime-capabilities:check"]),
      step("registry taxonomy", "pnpm", ["registry-taxonomy:check"]),
      step("service records", "pnpm", ["service-records:check"]),
      step("build workspace", "node", ["scripts/build-workspace.mjs"]),
      step("publishable manifests", "node", ["scripts/check-publishable-package-manifests.mjs"]),
      step("fixtures:kernel:validate", "pnpm", ["fixtures:kernel:validate"]),
      step("fixtures:kernel:check", "pnpm", ["fixtures:kernel:check"]),
      step("fixtures:kernel:keys", "pnpm", ["fixtures:kernel:keys"]),
      step("fixtures:parser:check", "pnpm", ["fixtures:parser:check"]),
      step("contracts:schemas:check", "pnpm", ["contracts:schemas:check"]),
      // Every package's packets: ownership, declarations, immutability, the site copy.
      step("packets:check", "pnpm", ["packets:check"]),
      step("x402 contract conformance", "pnpm", ["x402:contract-conformance"]),
      step("fixtures:contracts:check", "pnpm", ["fixtures:contracts:check"]),
      step("fixtures:contracts:keys", "pnpm", ["fixtures:contracts:keys"]),
      step("fixtures:test:check", "pnpm", ["fixtures:test:check"]),
      step("fixtures:doctor:check", "pnpm", ["fixtures:doctor:check"]),
      step("fixtures:tools:check", "pnpm", ["fixtures:tools:check"]),
      step("docs:api:check", "pnpm", ["docs:api:check"]),
      step("docs:exit-codes", "pnpm", ["docs:exit-codes"]),
      step("release candidate smoke", "node", [
        "scripts/smoke-release-candidate.mjs", "--runx-bin", rustKernelBin,
      ]),
      step("one word for each thing", "pnpm", ["words:check"]),
      step("test:fast", "pnpm", ["test:fast"]),
      // Every skill's and connector's own tests. The connector checks inspect
      // through the binary built above.
      step("test:skills", "pnpm", ["test:skills"]),
      // Offline and deterministic: the product journeys run on every loop,
      // so they cannot drift unseen.
      step("test:product", "pnpm", ["test:product"]),
    ],
    evalBinEnv,
  );
} else {
  console.error("Skipping eval-binary-dependent checks because a required Rust binary failed to build.");
}

printSummaryAndExit();

function step(name, command, args) {
  return { name, command, args };
}

function defaultCargoBuildJobs() {
  const available = typeof os.availableParallelism === "function" ? os.availableParallelism() : os.cpus().length;
  return String(Math.max(1, Math.min(available, 4)));
}

async function runSerialGroup(name, steps, envExtra = {}) {
  console.log(`\n== ${name} ==`);
  for (const current of steps) {
    await runStep(current, envExtra);
  }
}

async function runParallelGroup(name, steps, envExtra = {}) {
  console.log(`\n== ${name} ==`);
  await Promise.all(steps.map((current) => runStep(current, envExtra)));
}

function runStep(current, envExtra = {}) {
  const started = performance.now();
  console.log(`\n[verify:fast] start ${current.name}`);
  return new Promise((resolve) => {
    const child = spawn(current.command, current.args, {
      cwd: workspaceRoot,
      env: { ...process.env, ...envExtra },
      stdio: "inherit",
    });
    child.on("close", (status, signal) => {
      const durationMs = Math.round(performance.now() - started);
      const result = {
        ...current,
        status: status ?? 1,
        signal,
        durationMs,
      };
      results.push(result);
      const label = result.status === 0 ? "pass" : "fail";
      const signalSuffix = signal ? ` signal=${signal}` : "";
      console.log(`[verify:fast] ${label} ${current.name} (${durationMs}ms)${signalSuffix}`);
      resolve(result);
    });
    child.on("error", (error) => {
      const durationMs = Math.round(performance.now() - started);
      const result = {
        ...current,
        status: 1,
        signal: undefined,
        durationMs,
        error,
      };
      results.push(result);
      console.log(`[verify:fast] fail ${current.name} (${durationMs}ms): ${error.message}`);
      resolve(result);
    });
  });
}

function printSummaryAndExit() {
  const failed = results.filter((result) => result.status !== 0);
  console.log("\n== verify:fast summary ==");
  for (const result of results) {
    const label = result.status === 0 ? "PASS" : "FAIL";
    console.log(`${label} ${result.name} ${result.durationMs}ms`);
  }
  if (failed.length > 0) {
    console.error(`\nverify:fast failed ${failed.length} required step(s):`);
    for (const result of failed) {
      console.error(`- ${result.name}`);
    }
    process.exit(1);
  }
}
