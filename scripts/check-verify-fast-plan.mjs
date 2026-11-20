#!/usr/bin/env node
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const workspaceRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const source = readFileSync(path.join(workspaceRoot, "scripts", "verify-fast.mjs"), "utf8");
const parallelSourceGroup = sliceBetween(
  source,
  'await runParallelGroup("source checks"',
  'await runSerialGroup("rust structure checks"',
);

for (const forbidden of [
  "rustfmt",
  "rust:crate-graph",
  "build rust binaries",
  "test:fast",
  "test:skills",
  "test:product",
]) {
  if (parallelSourceGroup.includes(forbidden)) {
    throw new Error(`verify:fast launches ${forbidden} inside the parallel source-check group`);
  }
}

for (const required of [
  'step("readiness structural guard"',
  'step("demo inventory guard"',
  'step("release version sync"',
  'step("rustfmt"',
  'step("runtime architecture"',
  'step("deterministic module engine decision"',
  'step("docs:api:check"',
  'step("test:skills"',
  'step("test:product"',
  'await runSerialGroup("rust structure checks"',
  'step("build rust binaries"',
  'step("build workspace"',
]) {
  if (!source.includes(required)) {
    throw new Error(`verify:fast is missing required serialized step marker: ${required}`);
  }
}

const builtChecks = sliceBetween(source, "if (rustBuild.status === 0)", "} else {");
if (!builtChecks.includes('["scripts/check-skill-version-drift.mjs", "--core-only"]')) {
  throw new Error("verify:fast must check the core skill catalog with the built binary");
}

console.log("verify:fast checks the core skill catalog after the build and serializes Rust-heavy checks.");

function sliceBetween(contents, start, end) {
  const startIndex = contents.indexOf(start);
  if (startIndex === -1) {
    throw new Error(`missing start marker: ${start}`);
  }
  const endIndex = contents.indexOf(end, startIndex);
  if (endIndex === -1) {
    throw new Error(`missing end marker: ${end}`);
  }
  return contents.slice(startIndex, endIndex);
}
