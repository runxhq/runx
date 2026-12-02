import { existsSync, readFileSync } from "node:fs";
import path from "node:path";

import {
  escapeRegExp,
  productionRustFiles,
  productionRustSource,
  relative,
  rustFiles,
  skillProductionFiles,
  walk,
  workspaceRoot,
} from "./context.mjs";

export function checkCliCommandOwnership(findings) {
  const commandSpecPath = path.join(workspaceRoot, "crates/runx-cli/src/command_spec.rs");
  const commandSpec = existsSync(commandSpecPath) ? readFileSync(commandSpecPath, "utf8") : "";
  if (!/pub fn specs_json\(\)/u.test(commandSpec) || !/CommandSpecs/u.test(commandSpec)) {
    findings.push(`${relative(commandSpecPath)} must project the native help specs as JSON`);
  }

  const specsPath = path.join(workspaceRoot, "crates/runx-cli/src/command_spec/specs.rs");
  const specs = existsSync(specsPath) ? readFileSync(specsPath, "utf8") : "";
  if (!/ROOT_COMMAND_SPEC/u.test(specs) || !/--secret name/u.test(specs)) {
    findings.push(`${relative(specsPath)} must own root help and the complete native option list`);
  }

  const parityPath = path.join(workspaceRoot, "tests/cli-feature-parity-contract.ts");
  const parity = existsSync(parityPath) ? readFileSync(parityPath, "utf8") : "";
  for (const required of [
    'spawnSync(runx, ["--help", "--json"]',
    "bindNativeCommands(readNativeCommandSpecs(runx), commandAnnotations)",
  ]) {
    if (!parity.includes(required)) {
      findings.push(`${relative(parityPath)} must consume the native JSON command specs (${required})`);
    }
  }
}

export function checkRegistryOwnership(findings) {
  const cliRegistryPaths = [
    path.join(workspaceRoot, "crates/runx-cli/src/registry.rs"),
    path.join(workspaceRoot, "crates/runx-cli/src/registry"),
  ];
  const files = cliRegistryPaths.flatMap((candidate) => {
    if (!existsSync(candidate)) return [];
    return path.extname(candidate) ? [candidate] : walk(candidate).filter((filePath) => filePath.endsWith(".rs"));
  });
  for (const filePath of files) {
    const source = readFileSync(filePath, "utf8");
    if (/\b(?:reqwest|ureq|isahc|attohttpc)::/u.test(source)) {
      findings.push(`${relative(filePath)} owns registry transport instead of using runx-runtime registry services`);
    }
    if (/\b(?:load_validated_skill_package|parse_test_fixture)\b/u.test(source)) {
      findings.push(`${relative(filePath)} prepares registry packages in the CLI instead of using the runtime publish service`);
    }
  }
  const runtimeRegistryPath = path.join(workspaceRoot, "crates/runx-runtime/src/registry.rs");
  const runtimeRegistry = existsSync(runtimeRegistryPath)
    ? readFileSync(runtimeRegistryPath, "utf8")
    : "";
  if (!runtimeRegistry.includes("canonical_registry_url")) {
    findings.push(`${relative(runtimeRegistryPath)} must expose the canonical registry source URL owner`);
  }

  const publishPackagePath = path.join(
    workspaceRoot,
    "crates/runx-runtime/src/registry/publish_package.rs",
  );
  const publishPackage = existsSync(publishPackagePath)
    ? readFileSync(publishPackagePath, "utf8")
    : "";
  for (const token of [
    "prepare_registry_publish_package",
    "RegistryPublishPackageRequest",
    "run_test",
  ]) {
    if (!publishPackage.includes(token)) {
      findings.push(`${relative(publishPackagePath)} lacks canonical registry publish owner token ${token}`);
    }
  }
  const publishFilesPath = path.join(
    workspaceRoot,
    "crates/runx-runtime/src/registry/publish_package/files.rs",
  );
  const publishFiles = existsSync(publishFilesPath) ? readFileSync(publishFilesPath, "utf8") : "";
  if (!publishFiles.includes("loaded.package.consumed_files")) {
    findings.push(`${relative(publishFilesPath)} must project parser-owned package material`);
  }
}

export function checkHttpTransportOwnership(findings) {
  const runtimeHttpRoot = path.join(workspaceRoot, "crates/runx-runtime/src/http");
  for (const filePath of productionRustFiles("crates/runx-cli/src")) {
    const production = productionRustSource(readFileSync(filePath, "utf8"));
    if (/\bRuntimeHttp(?:Request|Header)\b|\.send\(\s*(?:HttpRequest|RuntimeHttpRequest)\b/u.test(production)) {
      findings.push(`${relative(filePath)} constructs hosted HTTP requests instead of calling a runtime service`);
    }
  }
  for (const filePath of rustFiles("crates")) {
    if (filePath.startsWith(`${runtimeHttpRoot}${path.sep}`)) continue;
    const source = readFileSync(filePath, "utf8");
    if (/\breqwest::/u.test(source)) {
      findings.push(`${relative(filePath)} bypasses the canonical runtime HTTP transport`);
    }
  }

  const requestOwners = [
    "crates/runx-runtime/src/hosted_api/environment.rs",
    "crates/runx-runtime/src/hosted_api/request.rs",
    // The purchase claim: a buyer's signed claim to a seller's endpoint (S10).
    "crates/runx-runtime/src/purchase.rs",
    "crates/runx-runtime/src/registry/http.rs",
    "crates/runx-runtime/src/adapters/agent_anthropic_messages.rs",
    "crates/runx-runtime/src/adapters/agent_chat_completions.rs",
    "crates/runx-runtime/src/adapters/agent_openai_responses.rs",
    "crates/runx-runtime/src/kernel/session.rs",
    // A model's window, as the Ollama server running it reports.
    "crates/runx-runtime/src/adapters/window.rs",
    // A simulation's providers, told the time sim mode stands at.
    "crates/runx-runtime/src/simulation.rs",
    // A push to a linked browser's push service (RFC 8030), encrypted to it
    // and signed with the home's key (RFC 8291, 8292).
    "crates/runx-runtime/src/link/push.rs",
    // A connection's token refresh (RFC 6749 6), at the provider's token
    // endpoint or at runx.ai, signed with the home's connect key.
    "crates/runx-runtime/src/connections/mod.rs",
    "crates/runx-runtime/src/connections/key.rs",
  ];
  const requestOwnerRoots = [
    "crates/runx-runtime/src/http/",
    "crates/runx-runtime/src/drivers/",
    "crates/runx-runtime/src/tools/native/http/",
  ];
  for (const filePath of productionRustFiles("crates")) {
    const rel = relative(filePath);
    const source = productionRustSource(readFileSync(filePath, "utf8"));
    const alias = source.match(/RuntimeHttpRequest\s+as\s+([A-Za-z_][A-Za-z0-9_]*)/u)?.[1];
    const constructsRequest = /\bRuntimeHttpRequest\s*\{/u.test(source)
      || (alias !== undefined && new RegExp(`\\b${escapeRegExp(alias)}\\s*\\{`, "u").test(source));
    if (!constructsRequest) continue;
    const allowed = requestOwners.includes(rel)
      || requestOwnerRoots.some((root) => rel.startsWith(root));
    if (!allowed) {
      findings.push(`${rel} constructs RuntimeHttpRequest outside a transport or named protocol owner`);
    }
  }

  const networkPattern = /\bfetch\s*\(|\bXMLHttpRequest\b|\b(?:https?|axios|undici|got)\.(?:get|request)\s*\(|from\s+["'](?:node:)?https?["']|require\(["'](?:node:)?https?["']\)/u;
  const allowed = new Map();
  for (const filePath of skillProductionFiles()) {
    const source = readFileSync(filePath, "utf8");
    if (!networkPattern.test(source)) continue;
    const rel = relative(filePath);
    const marker = allowed.get(rel);
    if (!marker || !source.includes(marker)) {
      findings.push(`${rel} implements skill-owned HTTP; call a connector operation`);
    }
  }
}
