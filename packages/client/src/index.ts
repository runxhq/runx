import path from "node:path";
import { validateProcessContract, validateProcessListContract, validateProcessOutputContract, validateRunReadContract, validateRunxListReportContract, validateSkillInspectionContract } from "@runxhq/contracts";
import { readProjectArtifact } from "./artifacts.js";
import { decodeSkill, parseJson, parseValue, record } from "./decode.js";
import { invoke, RunxClientError } from "./process.js";
import type { ExecutionBinding, InvocationOptions, NativeConnectorPackageOutput, NativeTestOutput, NativePackageOutput, NativeRecordInstallOutput, ReceiptVerifyOutput, RunAuthority, RunxClient, RunxClientConfig, SkillInspection } from "./types.js";

export { hostEnvironmentFrom } from "./environment.js";
export { RunxClientError } from "./process.js";
export { executionBindingFromInspection, closureFromInspection, assertInspectionMatchesBinding } from "./inspection.js";
export type * from "./types.js";
export type { ExecutionPackageBinding, ClosureInspection } from "./inspection.js";

export function createRunxClient(configuration: RunxClientConfig): RunxClient {
  const config = { ...configuration, environment: { ...configuration.environment } };
  for (const name of ["command", "cwd", "projectDir", "home"] as const) {
    if (!config[name]?.trim()) throw new TypeError(`runx client requires ${name}.`);
  }
  for (const name of ["cwd", "projectDir", "home"] as const) {
    if (!path.isAbsolute(config[name])) throw new TypeError(`runx ${name} must be absolute.`);
  }
  const timeoutMs = positive(config.timeoutMs ?? 15 * 60 * 1000, "timeoutMs");
  const terminationGraceMs = positive(config.terminationGraceMs ?? 1000, "terminationGraceMs");
  if (timeoutMs > 2147483647 || terminationGraceMs > 2147483647) throw new TypeError("runx timer limits exceed the platform timer range.");
  const maxOutputBytes = positive(config.maxOutputBytes ?? 64 * 1024 * 1024, "maxOutputBytes");
  const maxInputBytes = positive(config.maxInputBytes ?? 8 * 1024 * 1024, "maxInputBytes");
  const maxArtifactBytes = positive(config.maxArtifactBytes ?? 64 * 1024 * 1024, "maxArtifactBytes");
  const maxConcurrency = config.maxConcurrency === undefined ? undefined : positive(config.maxConcurrency, "maxConcurrency");
  const trustedEnv = { ...config.environment, NO_COLOR: "1", RUNX_RUST_CLI: "1", RUNX_CWD: config.cwd, RUNX_PROJECT_DIR: config.projectDir, RUNX_HOME: config.home, ...(maxConcurrency === undefined ? {} : { RUNX_MAX_CONCURRENCY: String(maxConcurrency) }) };
  const execute = (args: readonly string[], options: InvocationOptions, input?: string) => invoke({
    command: config.command, args, cwd: config.cwd, env: { ...skillEnvironment(options.environment), ...trustedEnv },
    timeoutMs, terminationGraceMs, maxOutputBytes, maxInputBytes, input, signal: options.signal,
  });
  // A run's inputs and a resume's resolutions travel on stdin: never in
  // argv, and never in a file another process could read.
  const payload = (value: unknown): string => {
    const text = JSON.stringify(value);
    if (text === undefined) throw new RunxClientError("input_limit", "runx input is not JSON.");
    return text;
  };
  return {
    skills: {
      list: async (options = {}) => {
        const output = parseJson(await execute(["list", "skills", "--json"], options), [0]);
        try { return validateRunxListReportContract(output); } catch (error) { throw new RunxClientError("contract", "Invalid native skill listing.", { cause: error }); }
      },
      inspect: async (options) => {
        const output = parseJson(await execute(["skill", "inspect", skillReference(options.skillPath, options.method), ...authorityArgs(options.runAuthority), ...(options.inputs ? ["--inputs", "-"] : []), "--json"], options, options.inputs ? payload(options.inputs) : undefined), [0]);
        try { return validateSkillInspectionContract(output); } catch (error) { throw new RunxClientError("contract", "Invalid native skill inspection.", { cause: error }); }
      },
      run: async (options) => {
        const receiptDir = absolute(options.receiptDir);
        if (options.binding && options.method && options.method !== options.binding.method) throw new TypeError("Selected method differs from the execution binding.");
        const result = await execute(["skill", skillReference(options.skillPath, options.binding?.method ?? options.method), ...bindingArgs(options.binding), ...authorityArgs(options.runAuthority), ...(options.act ? ["--act", JSON.stringify(options.act)] : []), ...(options.context ? ["--context", JSON.stringify(options.context)] : []), ...(options.runId ? ["--run-id", options.runId] : []), "--inputs", "-", "--receipt-dir", receiptDir, "--json"], options, payload(options.inputs ?? {}));
        return await decodeSkill(result, { projectDir: config.projectDir, receiptDir, maxArtifactBytes });
      },
    },
    runs: {
      bindSetup: async (options) => {
        const output = parseJson(await execute(["connector", "setup", "--json"], options, payload(options.action)), [0]);
        if (output.status === "selected" && typeof output.instance === "string") {
          return { status: output.status, instance: output.instance };
        }
        if (output.status === "pending" && typeof output.session_id === "string"
            && (output.authorization_url == null || typeof output.authorization_url === "string")
            && (output.poll_after_ms == null || typeof output.poll_after_ms === "number")
            && (output.expires_at == null || typeof output.expires_at === "string")) {
          return {
            status: output.status,
            session_id: output.session_id,
            ...(output.authorization_url !== undefined ? { authorization_url: output.authorization_url } : {}),
            ...(output.poll_after_ms !== undefined ? { poll_after_ms: output.poll_after_ms } : {}),
            ...(output.expires_at !== undefined ? { expires_at: output.expires_at } : {}),
          };
        }
        if (output.status === "entry_opened") return { status: output.status };
        if (output.status === "ended" && (output.reason === "cancelled" || output.reason === "expired" || output.reason === "failed")) {
          return { status: output.status, reason: output.reason };
        }
        throw new RunxClientError("contract", "runx returned an invalid setup action result.");
      },
      read: async (options) => {
        if (options.after !== undefined && !/^[A-Za-z0-9_-]+$/u.test(options.after)) throw new TypeError("Invalid run read cursor.");
        // The cursor goes inline: base64url may begin with "-".
        const output = parseJson(await execute(["history", argument(options.runId), ...(options.after ? [`--after=${options.after}`] : []), "--json"], options), [0]);
        try { return validateRunReadContract(output); } catch (error) { throw new RunxClientError("contract", "Invalid native run read.", { cause: error }); }
      },
      resume: async (options) => {
        const receiptDir = absolute(options.receiptDir);
        const result = await execute(["resume", argument(options.runId), "-", ...bindingArgs(options.binding), "--receipt-dir", receiptDir, "--json"], options, payload(options.resolutions));
        return await decodeSkill(result, { projectDir: config.projectDir, receiptDir, maxArtifactBytes });
      },
    },
    turns: {
      server: (options) => ({
        command: config.command,
        args: ["mcp", "--run", argument(options.runId), "--receipt-dir", absolute(options.receiptDir)],
        env: Object.fromEntries(
          Object.entries({ ...skillEnvironment(options.environment), ...trustedEnv })
            .filter((entry): entry is [string, string] => typeof entry[1] === "string"),
        ),
        cwd: config.cwd,
      }),
    },
    processes: {
      list: async (options = {}) => {
        const output = parseJson(await execute(["process", "list", ...(options.actor ? [`--actor=${options.actor}`] : []), "--json"], options), [0]);
        try { return validateProcessListContract(output); } catch (error) { throw new RunxClientError("contract", "Invalid native process listing.", { cause: error }); }
      },
      read: async (options) => {
        for (const [name, value] of [["after", options.after], ["maxBytes", options.maxBytes]] as const) {
          if (value !== undefined && (!Number.isSafeInteger(value) || value < 0)) throw new TypeError(`Invalid process read ${name}.`);
        }
        const output = parseJson(await execute(["process", "read", argument(options.processId), ...(options.after !== undefined ? ["--after", String(options.after)] : []), ...(options.maxBytes !== undefined ? ["--max-bytes", String(options.maxBytes)] : []), "--json"], options), [0]);
        try { return validateProcessOutputContract(output); } catch (error) { throw new RunxClientError("contract", "Invalid native process read.", { cause: error }); }
      },
      stop: async (options) => {
        const output = parseJson(await execute(["process", "stop", argument(options.processId), "--json"], options), [0]);
        try { return validateProcessContract(output); } catch (error) { throw new RunxClientError("contract", "Invalid native process.", { cause: error }); }
      },
    },
    packages: {
      materialize: async (options) => {
        const output = parseJson(await execute(["registry", "package", argument(options.skillPath), "--json"], options), [0]);
        if (output.status !== "success" || !record(output.registry) || output.registry.action !== "package" || !record(output.registry.package)
          || typeof output.registry.package.markdown !== "string" || typeof output.registry.package_digest !== "string"
          || !/^sha256:[0-9a-f]{64}$/u.test(output.registry.package_digest)) throw new RunxClientError("contract", "Invalid native package material.");
        return output as NativePackageOutput;
      },
      materializeConnector: async (options) => {
        const output = parseJson(await execute(["registry", "package", argument(options.connectorPath), "--json"], options), [0]);
        const connector = record(output.registry) ? output.registry.connector : undefined;
        if (output.status !== "success" || !record(output.registry) || output.registry.action !== "connector_package" || !record(connector)
          || !["connector", "version", "content_digest", "manifest_digest", "connector_digest"].every((field) => typeof connector[field] === "string")
          || !record(connector.manifest) || !record(connector.digests) || !Array.isArray(connector.files)
          || !connector.files.every((file) => record(file) && typeof file.path === "string" && typeof file.content === "string")) {
          throw new RunxClientError("contract", "Invalid native connector package.");
        }
        return output as NativeConnectorPackageOutput;
      },
    },
    registry: {
      install: async (options) => {
        if (!Array.isArray(options.records) || options.records.length === 0) throw new TypeError("runx registry install takes at least one record.");
        const args = ["registry", "install", "--records", "-", ...(options.registry !== undefined ? ["--registry", registryUrl(options.registry)] : []), "--json"];
        const output = parseJson(await execute(args, options, payload(options.records)), [0]);
        const installs = record(output.registry) ? output.registry.installs : undefined;
        if (output.status !== "success" || !record(output.registry) || output.registry.action !== "record_install" || typeof output.registry.source !== "string"
          || !Array.isArray(installs) || installs.length !== options.records.length
          || !installs.every((entry) => record(entry) && typeof entry.package === "string" && record(entry.install)
            && ["installed", "unchanged"].includes(String(entry.install.status))
            && ["destination", "skill_id", "version", "digest", "trust_tier"].every((field) => typeof (entry.install as Record<string, unknown>)[field] === "string"))) {
          throw new RunxClientError("contract", "Invalid native record install.");
        }
        return output as NativeRecordInstallOutput;
      },
    },
    tests: {
      run: async (options) => {
        const output = parseJson(await execute(["test", argument(options.skillPath), "--json", "--receipt-dir", absolute(options.receiptDir)], options), [0, 1]);
        if (!["passed", "failed", "not_declared"].includes(String(output.status)) || ![output.case_count, output.assertion_error_count, output.workflow_case_count].every((value) => typeof value === "number" && Number.isSafeInteger(value) && value >= 0) || !strings(output.receipt_ids) || !Array.isArray(output.cases) || !output.cases.every((item) => record(item) && typeof item.name === "string" && ["passed", "failed"].includes(String(item.status)) && strings(item.failures))) throw new RunxClientError("contract", "Invalid native test summary.");
        return output as unknown as NativeTestOutput;
      },
    },
    artifacts: {
      read: async (reference, options = {}) => await readProjectArtifact(reference, config.projectDir, positive(options.maxBytes ?? maxArtifactBytes, "maxBytes")),
    },
    secrets: {
      read: async (options) => parseValue(await execute(["secret", "read", argument(options.name)], options)),
    },
    receipts: {
      verify: async (options) => {
        const output = parseJson(await execute(["verify", "--receipt", "-", "--trust", options.trust ?? "home", "--json"], options, options.receipt), [0, 3]);
        if (output.schema !== "runx.verify_verdict.v1" || typeof output.valid !== "boolean" || (output.receipt_id !== null && typeof output.receipt_id !== "string")) throw new RunxClientError("contract", "Invalid native receipt verification verdict.");
        return output as ReceiptVerifyOutput;
      },
    },
  };
}

function strings(value: unknown): value is readonly string[] {
  return Array.isArray(value) && value.every((item) => typeof item === "string");
}

function positive(value: number, name: string): number {
  if (!Number.isSafeInteger(value) || value <= 0) throw new TypeError(`runx ${name} must be a positive safe integer.`);
  return value;
}
function argument(value: string): string {
  if (!value.trim() || value.startsWith("-") || value.includes("\0")) throw new TypeError("Invalid native positional argument.");
  return value;
}
function absolute(value: string): string {
  if (!path.isAbsolute(value)) throw new TypeError("runx receiptDir must be absolute.");
  return argument(value);
}
function registryUrl(value: string): string {
  if (!/^https?:\/\/\S+$/u.test(value)) throw new TypeError("A registry is named by its http(s) URL.");
  return value;
}
/** The skill and its method as the CLI names them: `<ref>#<method>`, never a separate argument. */
function skillReference(skillPath: string, method?: string): string {
  if (method === undefined) return argument(skillPath);
  // The CLI splits a reference at its first `#`, so the path can't hold one.
  if (skillPath.includes("#")) throw new TypeError("A skill path names its method once: pass the method or `<ref>#<method>`, not both.");
  if (!method) throw new TypeError("Invalid method name.");
  return argument(`${skillPath}#${method}`);
}
/** The authority a host states for this run or inspection, as the CLI reads it: one argument, never a saved file. */
function authorityArgs(authority?: RunAuthority): string[] { return authority ? ["--run-authority", JSON.stringify(authority)] : []; }
function bindingArgs(binding?: ExecutionBinding): string[] {
  if (!binding) return [];
  argument(binding.method);
  if (![binding.packageDigest, binding.closureDigest].every((value) => /^sha256:[0-9a-f]{64}$/u.test(value))) throw new TypeError("Invalid native execution binding digests.");
  return ["--package-digest", binding.packageDigest, "--closure-digest", binding.closureDigest];
}
function skillEnvironment(environment?: Readonly<Record<string, string>>): NodeJS.ProcessEnv {
  for (const [name, value] of Object.entries(environment ?? {})) {
    if (!/^[_A-Za-z][_A-Za-z0-9]*$/u.test(name) || typeof value !== "string" || value.includes("\0")) throw new TypeError(`Invalid skill environment variable '${name}'.`);
    if (/^(RUNX_|NODE_|LD_|DYLD_)/u.test(name.toUpperCase()) || ["PATH", "HOME", "NO_COLOR", "BASH_ENV", "ENV", "COMSPEC", "PATHEXT"].includes(name.toUpperCase())) throw new TypeError(`Skill environment cannot override runtime-owned variable '${name}'.`);
  }
  return { ...environment };
}
