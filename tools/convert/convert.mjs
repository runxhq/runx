#!/usr/bin/env node
// Converts runx packages and connectors to the 0.12 format: run.yaml, its tests,
// its evals and its support graphs, and connector.yaml. The format and connector
// contracts (plans/0.12/contracts/run-yaml.md, connector-yaml.md) own every rule here. Every key the converter reads is named below, and a
// package holding any other key is refused, never guessed at. Comments survive.
//
//   node tools/convert/convert.mjs [--write] <package-or-connector-dir | tool manifest.json>...
//
// Without --write it changes nothing and reports what it would do. A package
// or connector already in the 0.12 shape converts again to itself, changed
// only where a rule also holds in that shape, so the program can rerun over
// a tree it has converted.

import { existsSync, mkdirSync, readFileSync, readdirSync, realpathSync, rmSync, statSync, writeFileSync } from "node:fs";
import path from "node:path";
import { isDeepStrictEqual } from "node:util";
import YAML, { isMap, isScalar, isSeq, Pair, Scalar, YAMLMap, YAMLSeq } from "yaml";

const MINIMUM_RUNX = "0.12.0";
const OUTPUT = { lineWidth: 0, flowCollectionPadding: false };

// A file keeps the list style most of its lists use, so a diff shows only what changed.
function styleOf(text) {
  const flush = (text.match(/^( *)[^\s#-][^\n]*:[ \t]*\n\1- /gm) ?? []).length;
  const indented = (text.match(/^( *)[^\s#-][^\n]*:[ \t]*\n\1  - /gm) ?? []).length;
  return { ...OUTPUT, indentSeq: indented >= flush };
}

const ROOT_KEYS = ["skill", "version", "catalog", "connectors", "tools", "skills", "asks", "input_definitions", "marketplace", "runners", "harness"];
const CATALOG_KEPT = ["visibility", "category", "tags"];
const CATALOG_GONE = ["audience", "role", "links", "kind", "execution", "completion", "approval", "publisher", "provider", "part_of", "canonical_skill"];
const CONNECTOR_KEYS = ["operations", "connector_from", "allowed_connectors", "manifest_digest"];
const METHOD_KEYS = ["asks", "default", "continuations", "description", "examples", "inputs", "outputs", "operations", "policy", "result_from", "skills", "steps", "tools"];
const STEP_KINDS = ["agent", "tool", "operation", "ask", "skill"];
const STEP_COMMON = ["id", "label", "when"];
const STEP_KIND_KEYS = {
  agent: ["inputs", "outputs", "artifacts", "context_skills"],
  tool: ["inputs", "outputs", "artifacts", "scopes"],
  skill: ["runner", "inputs", "act", "artifacts", "scopes"],
  ask: ["inputs"],
  operation: ["operation_name", "input", "approval", "amount", "expected_result", "result_fields", "optional_result_fields", "ephemeral_result_paths", "readback_of", "idempotency_key", "act", "duplicates"],
};
const TOOL_KEYS = ["module", "export", "requires", "timeout_seconds", "cpu_seconds", "environment", "pages", "command", "args", "cwd", "input_mode"];
const PAGES_KEYS = { artifact_from: "artifact", path_from: "path", path_scope_from: "path_scope", framing: "framing", media_type: "media_type", page_bytes: "page_bytes" };
const INPUT_KEYS = ["type", "required", "description", "default", "artifact", "packet", "schema"];
const OUTPUT_KEYS = ["type", "description", "required", "enum", "schema"];
const RESULT_KEYS = { result_fields: "required", optional_result_fields: "optional", expected_result: "equals", ephemeral_result_paths: "ephemeral" };
const CASE_KEYS = ["name", "kind", "target", "runner", "inputs", "env", "setup", "caller", "expect", "metadata", "operator_journeys"];
const CALLER_TO = { act: ["host", "act"], answers: ["host", "answers"], turns: ["host", "turns"], approvals: ["host", "approvals"], http_exchanges: ["providers", "http"], mcp_calls: ["providers", "mcp"], process_calls: ["providers", "processes"], provider_responses: ["providers", "hosted"] };
const TEST_ORDER = ["name", "method", "package", "setup", "inputs", "env", "host", "providers", "expect"];
const GRAPH_KEYS = ["name", "steps", "publisher"];

class Refusal extends Error {}
const refuse = (message) => { throw new Refusal(message); };

// ---- YAML nodes

const keyOf = (pair) => (isScalar(pair.key) ? pair.key.value : pair.key);
const pairOf = (map, key) => map.items.find((pair) => keyOf(pair) === key);
const has = (map, key) => pairOf(map, key) !== undefined;
const node = (map, key) => pairOf(map, key)?.value;
const plain = (value) => (value && typeof value.toJSON === "function" ? value.toJSON() : value);
const read = (map, key) => plain(node(map, key));

function take(map, key) {
  const index = map.items.findIndex((pair) => keyOf(pair) === key);
  if (index < 0) return undefined;
  const [pair] = map.items.splice(index, 1);
  return pair.value;
}

function rename(map, from, to) {
  const pair = pairOf(map, from);
  if (!pair) return false;
  if (has(map, to)) refuse(`both ${from} and ${to} are set`);
  if (isScalar(pair.key)) pair.key.value = to;
  else pair.key = new Scalar(to);
  return true;
}

function insertAt(map, index, key, value) {
  map.items.splice(Math.max(0, Math.min(index, map.items.length)), 0, new Pair(new Scalar(key), value));
}

function indexOf(map, key) {
  return map.items.findIndex((pair) => keyOf(pair) === key);
}

function only(map, allowed, where) {
  if (!isMap(map)) refuse(`${where} is not a map`);
  for (const pair of map.items) {
    if (!allowed.includes(keyOf(pair))) refuse(`${where}.${keyOf(pair)} is not a key the converter knows`);
  }
}

function flow(doc, value) {
  const created = doc.createNode(value);
  if (isMap(created) || isSeq(created)) created.flow = true;
  return created;
}

// ---- Fields: inputs and outputs

// A field is its JSON Schema, required unless it says `optional: true`.
// Today an input defaults to an optional string and an output to a required
// value of any type, so those defaults are written out where they applied.
function convertField(doc, value, role, where) {
  if (role === "output" && isScalar(value)) return flow(doc, { type: value.value });
  if (value === null || value === undefined || (isScalar(value) && value.value === null)) {
    if (role === "input") return flow(doc, { type: "string", optional: true });
    refuse(`${where} is empty`);
  }
  only(value, role === "input" ? INPUT_KEYS : OUTPUT_KEYS, where);
  if (has(value, "artifact")) refuse(`${where}.artifact is gone: an input that takes an artifact names its packet, written by hand`);

  const fieldType = read(value, "type");
  const required = read(value, "required");
  const schema = take(value, "schema");
  const out = new YAMLMap();
  out.flow = value.flow;
  if (schema !== undefined && !isMap(schema)) refuse(`${where}.schema is not a map`);
  const schemaType = schema ? read(schema, "type") : undefined;

  // A type is a name or, for a field that may also be null, a list of them,
  // as JSON Schema writes it, so types compare by value.
  const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
  let type;
  if (fieldType === undefined) type = schemaType ?? (role === "input" ? "string" : undefined);
  else if (fieldType === "json") type = schemaType;
  else {
    if (schemaType !== undefined && !same(schemaType, fieldType)) refuse(`${where} says type ${JSON.stringify(fieldType)} and its schema says ${JSON.stringify(schemaType)}`);
    type = fieldType;
  }
  if (type !== undefined) {
    const own = pairOf(value, "type");
    const schemas = schema && pairOf(schema, "type");
    if (own && same(plain(own.value), type)) out.items.push(own);
    else out.items.push(new Pair(new Scalar("type"), schemas && same(plain(schemas.value), type) ? schemas.value : flow(doc, type)));
  }
  for (const pair of value.items) {
    const key = keyOf(pair);
    if (key === "type" || key === "required") continue;
    out.items.push(pair);
  }
  for (const pair of schema?.items ?? []) {
    const key = keyOf(pair);
    if (key === "type") continue;
    if (has(out, key)) {
      if (JSON.stringify(read(out, key)) !== JSON.stringify(plain(pair.value))) refuse(`${where}.${key} differs from its schema's ${key}`);
      continue;
    }
    out.items.push(pair);
  }
  const optional = role === "input" ? required !== true : required === false;
  if (optional) out.items.push(new Pair(new Scalar("optional"), new Scalar(true)));
  return out;
}

function convertFields(doc, map, role, where) {
  if (map === undefined) return;
  if (!isMap(map)) refuse(`${where} is not a map`);
  for (const pair of map.items) pair.value = convertField(doc, pair.value, role, `${where}.${keyOf(pair)}`);
}

// ---- Steps

function stepKind(step, where) {
  const kinds = STEP_KINDS.filter((kind) => has(step, kind));
  if (kinds.length !== 1) refuse(`${where} has ${kinds.length === 0 ? "no kind" : `kinds ${kinds.join(", ")}`}`);
  return kinds[0];
}

function convertStep(doc, step, scope, notes) {
  const id = read(step, "id");
  const where = `${scope.where}.steps.${id}`;
  if (!isMap(step)) refuse(`${where} is not a map`);
  const kind = stepKind(step, where);
  const held = heldOf(step.toJSON());
  only(step, [...STEP_COMMON, kind, ...STEP_KIND_KEYS[kind]], where);
  take(step, "label");
  take(step, "scopes");

  if (kind === "agent") {
    const agent = node(step, "agent");
    if (isMap(agent)) {
      only(agent, ["role", "task"], `${where}.agent`);
      const task = read(agent, "task");
      const role = read(agent, "role");
      if (role !== undefined && scope.roles.has(task) && scope.roles.get(task) !== role) notes.push(`${where}'s task ${task} is given as ${role} here and as ${scope.roles.get(task)} elsewhere: its section names the first`);
      else if (role !== undefined) scope.roles.set(task, role);
      pairOf(step, "agent").value = new Scalar(task);
    }
    scope.tasks.add(read(step, "agent"));
    const contextSkills = take(step, "context_skills");
    if (contextSkills !== undefined) {
      const context = new YAMLMap();
      context.items.push(new Pair(new Scalar("skills"), contextSkills));
      insertAt(step, step.items.length, "context", context);
    }
    const calls = scope.calls(doc);
    if (calls) insertAt(step, indexOf(step, "agent") + 1, "calls", calls);
  }
  if (kind === "tool") {
    const tool = node(step, "tool");
    if (isMap(tool)) {
      only(tool, TOOL_KEYS, `${where}.tool`);
      const pages = node(tool, "pages");
      if (pages !== undefined) {
        only(pages, Object.keys(PAGES_KEYS), `${where}.tool.pages`);
        for (const [from, to] of Object.entries(PAGES_KEYS)) if (from !== to) rename(pages, from, to);
        rename(tool, "pages", "paged_input");
      }
      rename(tool, "input_mode", "inputs_via");
      workerLimit(tool);
    }
  }
  if (kind === "skill") {
    const method = take(step, "runner");
    if (method !== undefined) pairOf(step, "skill").value = new Scalar(`${read(step, "skill")}#${plain(method)}`);
  }
  if (kind === "operation") convertOperation(doc, step, scope, where, notes);
  if (kind === "skill" || kind === "operation") convertAct(step, where, notes);
  if (kind === "ask") only(node(step, "ask"), ["gate", "reason", "type"], `${where}.ask`);
  convertOutputs(doc, step, where);
  const emits = { held, calls: kind === "skill" ? { from: scope.dir, reference: read(step, "skill") } : undefined };
  if (scope.emits) scope.emits.set(id, emits);
}

// What a step's record holds in a `{ data }` envelope, which a test's
// expectations read through and a reader in 0.12 is given the data of: in
// 0.11 each named emit and wrap_as, and once converted each output with a
// packet and result_as; an operation's provider_operation and an ask's
// approval_decision. A skill step holds what the method it calls holds too.
function heldOf(step) {
  const held = new Set();
  for (const name of Object.keys(step?.artifacts?.named_emits ?? {})) held.add(name);
  if (step?.artifacts?.wrap_as) held.add(step.artifacts.wrap_as);
  for (const [name, declaration] of Object.entries(step?.outputs ?? {})) {
    if (declaration && typeof declaration === "object" && declaration.packet) held.add(name);
  }
  if (step?.result_as) held.add(step.result_as);
  if (step && "operation" in step) held.add("provider_operation");
  if (step && "ask" in step) held.add("approval_decision");
  return held;
}

// What a method of the package at `dir` holds, read from its run.yaml as it
// stands: the 0.11 one, or the 0.12 one when it converted first, where a
// plain emit has become a plain output. The method is the one named, else
// the default, else the only one. A package not on disk holds nothing known.
function emitsOfPackage(dir, method) {
  const file = path.join(dir, "run.yaml");
  if (!existsSync(file)) return { emits: new Map() };
  const manifest = YAML.parse(readFileSync(file, "utf8")) ?? {};
  const methods = manifest.runners ?? manifest.methods ?? {};
  const names = Object.keys(methods);
  const name = method
    ?? manifest.default_method
    ?? names.find((candidate) => methods[candidate]?.default === true)
    ?? (names.length === 1 ? names[0] : undefined);
  if (name === undefined) return { emits: new Map() };
  const key = `${path.resolve(dir)}#${name}`;
  const emits = new Map();
  for (const step of methods[name]?.steps ?? []) {
    const reference = typeof step?.skill === "string"
      ? step.skill + (step.runner ? `#${step.runner}` : "")
      : undefined;
    emits.set(step.id, { held: heldOf(step), calls: reference === undefined ? undefined : { from: dir, reference } });
  }
  return { key, emits };
}

function heldOfPackage(dir, method, seen = new Set()) {
  const held = new Set();
  const { key, emits } = emitsOfPackage(dir, method);
  if (key === undefined || seen.has(key)) return held;
  seen.add(key);
  for (const step of emits.values()) {
    for (const output of step.held) held.add(output);
    if (!step.calls) continue;
    const [reference, called] = step.calls.reference.split("#");
    for (const output of heldOfPackage(path.resolve(dir, reference), called, seen)) held.add(output);
  }
  return held;
}

// A step's act keeps its purpose and record. `decision` goes: nothing in runx
// decides with it, and a skill's decision belongs in its own typed result.
// The act a run was invoked with, which only an act reads, is `$run.act`
// (run-yaml.md, bindings): today's `$act` read as the act being written.
const ACT_KEYS = ["form", "purpose", "reason", "target", "decision", "previous"];
const INVOKING_ACT = /^\$act(?=$|\.)/;

function convertAct(step, where, notes) {
  const act = node(step, "act");
  // An act forwarded whole, or a field of it, reads the invoking act too.
  if (isScalar(act)) {
    if (typeof act.value === "string" && INVOKING_ACT.test(act.value)) act.value = act.value.replace(INVOKING_ACT, "$run.act");
    return;
  }
  if (!isMap(act)) return;
  only(act, ACT_KEYS, `${where}.act`);
  if (take(act, "decision") !== undefined) notes.push(`${where}.act.decision removed: nothing in runx decides with it, so a skill's decision belongs in its own typed result`);
  YAML.visit(act, {
    Scalar(_, scalar) {
      if (typeof scalar.value === "string" && INVOKING_ACT.test(scalar.value)) scalar.value = scalar.value.replace(INVOKING_ACT, "$run.act");
    },
  });
}

function convertOperation(doc, step, scope, where, notes) {
  const chosen = take(step, "operation_name");
  if (chosen !== undefined) {
    const requirement = read(step, "operation");
    const from = scope.requirementOperations.get(requirement);
    if (!from) refuse(`${where} chooses an operation of ${requirement}, which declares no operations`);
    const operation = new YAMLMap();
    operation.items.push(new Pair(new Scalar("connector"), new Scalar(requirement)), new Pair(new Scalar("choose"), chosen), new Pair(new Scalar("from"), flow(doc, from)));
    pairOf(step, "operation").value = operation;
  }
  rename(step, "input", "inputs");
  let resultAt = -1;
  const result = new YAMLMap();
  for (const [from, to] of Object.entries(RESULT_KEYS)) {
    const index = indexOf(step, from);
    if (index < 0) continue;
    if (resultAt < 0 || index < resultAt) resultAt = index;
  }
  for (const [from, to] of Object.entries(RESULT_KEYS)) {
    const value = take(step, from);
    if (value !== undefined) result.items.push(new Pair(new Scalar(to), value));
  }
  if (result.items.length > 0) insertAt(step, resultAt, "result", result);
  const readback = read(step, "readback_of");
  if (readback !== undefined) {
    const match = typeof readback === "string" && /^\$steps\.([^.]+)\.provider_operation$/.exec(readback);
    if (!match) refuse(`${where}.readback_of is ${JSON.stringify(readback)}, not a step's provider_operation`);
    rename(step, "readback_of", "confirms");
    pairOf(step, "confirms").value = new Scalar(match[1]);
  }
  if (take(step, "amount") !== undefined) notes.push(`${where}.amount removed: admission derives it from the operation's inputs`);
  // Whether recovery may resend a write whose outcome is unknown says what it
  // permits; `forbidden` was the default, so it says nothing.
  const duplicatesAt = indexOf(step, "duplicates");
  const duplicates = take(step, "duplicates");
  if (duplicates !== undefined) {
    const value = plain(duplicates);
    if (value === "visible" || value === "allowed") insertAt(step, duplicatesAt, "retry_unknown_outcomes", new Scalar(true));
    else if (value !== "forbidden") refuse(`${where}.duplicates is ${JSON.stringify(value)}, which the converter doesn't know`);
  }
}

// ---- The store

// 0.11's store kept a stream at a data source, under a resource and an
// aggregate. 0.12's keeps a package's own streams, a key in each (store.md),
// so a call names no source. An event was any object, its type read from its
// `type`; one is now a type and its data, and the data is the whole object,
// so nothing the event held is lost.
const STORE_PORTS = {
  "store/projection.read": { operation: "store/key.inspect", inputs: [] },
  "store/events.read": { operation: "store/events.read", inputs: ["after_version", "limit"] },
  "store/events.append": { operation: "store/events.append", inputs: ["expected_version", "event", "observed_at"] },
};
// What a 0.11 store result held, read where 0.12's result holds it: the
// projection's version is the key's, the projection is the result itself,
// and the version after an append, or after a page, is named for what it is.
const STORE_RESULT = { "projection.version": "version", projection: "", after_version: "version", next_after_version: "last_version" };

// Ports a method's 0.11 store calls, and every reference in the method to
// what they answered. The ids of the steps it ported.
function portStore(method, where, notes) {
  const ported = [];
  for (const step of node(method, "steps")?.items ?? []) {
    if (!isMap(step)) continue;
    const operation = read(step, "operation");
    const port = typeof operation === "string" ? STORE_PORTS[operation] : undefined;
    const inputs = node(step, "inputs");
    // A 0.12 call names no data source.
    if (!port || !isMap(inputs) || !has(inputs, "data_source_uri")) continue;
    const id = read(step, "id");
    const at = `${where}.steps.${id}`;
    only(inputs, ["data_source_uri", "resource", "aggregate_id", ...port.inputs], `${at}.inputs`);
    take(inputs, "data_source_uri");
    rename(inputs, "resource", "stream");
    rename(inputs, "aggregate_id", "key");
    pairOf(step, "operation").value = new Scalar(port.operation);
    if (take(inputs, "observed_at") !== undefined) notes.push(`${at}.inputs.observed_at removed: the store stamps when it appends`);
    const event = take(inputs, "event");
    if (event !== undefined) {
      const value = plain(event);
      const type = typeof value === "string" && value.startsWith("$") ? `${value}.type` : value?.type;
      if (typeof type !== "string") refuse(`${at}.inputs.event declares no type`);
      inputs.items.push(new Pair(new Scalar("type"), new Scalar(type)), new Pair(new Scalar("data"), event));
    }
    notes.push(`${at} is ${port.operation} on the package's own stream ${read(inputs, "stream")}${event === undefined ? "" : ", its event the data under the event's type"}`);
    ported.push(id);
  }
  if (ported.length === 0) return ported;
  const escaped = ported.map((id) => id.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")).join("|");
  const paths = Object.keys(STORE_RESULT).map((key) => key.replace(".", "\\.")).join("|");
  const answered = new RegExp(`(\\$steps\\.(?:${escaped})\\.provider_operation\\.result)\\.(${paths})(?![A-Za-z0-9_])`, "g");
  YAML.visit(method, {
    Scalar(_, scalar) {
      if (typeof scalar.value !== "string") return;
      scalar.value = scalar.value.replace(answered, (_, result, held) => (STORE_RESULT[held] ? `${result}.${STORE_RESULT[held]}` : result));
    },
  });
  return ported;
}

// A test's expectation of what a ported store step answered, read where 0.12's
// result holds it, its stream and key named as the call now names them; the
// data source it named is gone. Whether anything changed.
function settleStoreExpectations(test, storeSteps, where, notes) {
  const outputs = node(node(test, "expect") ?? new YAMLMap(), "step_outputs");
  if (!isMap(outputs) || storeSteps.size === 0) return false;
  let changed = false;
  for (const pair of outputs.items) {
    if (!storeSteps.has(keyOf(pair)) || !isMap(pair.value)) continue;
    const at = `${where}.expect.step_outputs.${keyOf(pair)}`;
    for (const form of ["subset", "exact"]) {
      const operation = node(node(pair.value, form) ?? new YAMLMap(), "provider_operation");
      const result = isMap(operation) ? node(operation, "result") : undefined;
      if (!isMap(result)) continue;
      const projection = take(result, "projection");
      if (projection !== undefined) {
        only(projection, ["version"], `${at}.${form}.provider_operation.result.projection`);
        result.items.push(new Pair(new Scalar("version"), node(projection, "version")));
      }
      for (const [from, to] of [["after_version", "version"], ["next_after_version", "last_version"], ["resource", "stream"], ["aggregate_id", "key"]]) rename(result, from, to);
      take(result, "data_source_uri");
      notes.push(`${at}.${form}: the store's answer is read where 0.12's result holds it`);
      changed = true;
    }
  }
  return changed;
}

// An output with a packet is an artifact. A named emit with no packet becomes
// a plain output, and `wrap_as` becomes `result_as` with its packet on that output.
function convertOutputs(doc, step, where) {
  const artifacts = take(step, "artifacts");
  let outputs = node(step, "outputs");
  convertFields(doc, outputs, "output", `${where}.outputs`);
  if (artifacts === undefined) return;
  only(artifacts, ["named_emits", "packets", "wrap_as", "packet"], `${where}.artifacts`);
  const named = read(artifacts, "named_emits") ?? {};
  const packets = read(artifacts, "packets") ?? {};
  const wrapAs = read(artifacts, "wrap_as");
  const wrapPacket = read(artifacts, "packet");
  for (const name of Object.keys(packets)) if (!(name in named)) refuse(`${where}.artifacts.packets.${name} has no named emit`);
  if (wrapPacket !== undefined && wrapAs === undefined) refuse(`${where}.artifacts.packet has no wrap_as`);

  const field = (name) => {
    if (outputs === undefined) {
      outputs = new YAMLMap();
      insertAt(step, step.items.length, "outputs", outputs);
    }
    let value = node(outputs, name);
    if (value === undefined) {
      value = flow(doc, {});
      outputs.items.push(new Pair(new Scalar(name), value));
      return { value, created: true };
    }
    return { value, created: false };
  };
  const setPacket = (map, packet, name) => {
    const existing = read(map, "packet");
    if (existing !== undefined && existing !== packet) refuse(`${where}.outputs.${name} has two packets`);
    if (existing === undefined) map.items.push(new Pair(new Scalar("packet"), new Scalar(packet)));
  };
  for (const name of Object.keys(named)) {
    const packet = packets[name];
    const { value, created } = field(name);
    if (packet !== undefined) setPacket(value, packet, name);
    // Today an emitted field that isn't returned is skipped, so one the step didn't declare is optional.
    if (created) value.items.push(new Pair(new Scalar("optional"), new Scalar(true)));
  }
  if (wrapAs !== undefined) {
    // result_as names an output the step declares, with its packet if it has one.
    const wrapped = field(wrapAs).value;
    insertAt(step, indexOf(step, "outputs") + 1, "result_as", new Scalar(wrapAs));
    if (wrapPacket !== undefined) setPacket(wrapped, wrapPacket, wrapAs);
  }
}

// ---- Offers: what a paid method charges, on the method itself

const OFFER_KEYS = ["price", "currency", "accepted_settlement_families", "input_schema_digest", "output_schema_digest", "acts_on"];
const PRICE_KEYS = ["model", "amount_minor", "selectors", "cases", "artifact_input", "base_amount_minor", "unit_bytes", "unit_amount_minor", "max_bytes"];
const PRICE_MODELS = { fixed: "fixed", input_choice: "by_input", artifact_bytes: "by_size" };

// A by_size price names the stored artifact it charges for by a pointer into
// the method's inputs (run-yaml.md's price row), and runx reads no field by a
// fixed name. The input it named today held the reference as artifact_uri,
// which is what the runtime read, so its pointer is /<input>/artifact_uri.
function pointArtifact(doc, price, key) {
  const pair = pairOf(price, key);
  if (!pair) return false;
  if (has(price, "artifact")) refuse(`both ${key} and artifact are set`);
  pair.key = new Scalar("artifact");
  pair.value = flow(doc, { $argument: `/${plain(pair.value)}/artifact_uri` });
  return true;
}

function convertOffer(doc, offer, where) {
  only(offer, OFFER_KEYS, where);
  // The registry computes these from the method's own inputs and outputs at publish.
  take(offer, "input_schema_digest");
  take(offer, "output_schema_digest");
  rename(offer, "accepted_settlement_families", "accepts");
  rename(offer, "acts_on", "requires_lease");
  const price = node(offer, "price");
  only(price, PRICE_KEYS, `${where}.price`);
  const modelPair = pairOf(price, "model");
  const model = PRICE_MODELS[plain(modelPair?.value)];
  if (model === undefined) refuse(`${where}.price.model is ${plain(modelPair?.value)}, which the converter doesn't know`);
  modelPair.value = new Scalar(model);
  modelPair.key = new Scalar("basis");
  pointArtifact(doc, price, "artifact_input");
  if (model === "by_input") {
    const selectors = plain(take(price, "selectors"));
    if (!Array.isArray(selectors) || selectors.length === 0) refuse(`${where}.price has no selectors`);
    for (const priced of node(price, "cases")?.items ?? []) {
      only(priced, ["when", "amount_minor"], `${where}.price.cases`);
      const values = read(priced, "when");
      if (!Array.isArray(values) || values.length !== selectors.length) refuse(`${where}.price.cases has a when that doesn't match its selectors`);
      const inputs = flow(doc, Object.fromEntries(selectors.map((name, index) => [name, values[index]])));
      const when = pairOf(priced, "when");
      when.key.value = "inputs";
      when.value = inputs;
    }
  }
  return offer;
}

// run.yaml's `catalog:` block is gone in 0.12 (surface.md, "The words"): the
// fields the registry lists a package by, `visibility`, `category` and `tags`,
// sit at the top of run.yaml where the block was, and the rest go. Whether
// the block was there.
function liftCatalog(root, allowed) {
  const at = indexOf(root, "catalog");
  if (at < 0) return false;
  const catalog = root.items[at].value;
  only(catalog, allowed, "catalog");
  const kept = catalog.items.filter((pair) => CATALOG_KEPT.includes(keyOf(pair)));
  for (const pair of kept) if (has(root, keyOf(pair))) refuse(`both catalog.${keyOf(pair)} and ${keyOf(pair)} are set`);
  root.items.splice(at, 1, ...kept);
  return true;
}

// A load rule's `catalog:` admitted the registry's packages, and says
// `registry:` in 0.12 (run-yaml.md). Whether the rule changed.
function loadRuleRegistry(rule) {
  return isMap(rule) && rename(rule, "catalog", "registry");
}

// ---- Methods

function allowanceCalls(allowance) {
  return (doc) => {
    const calls = {};
    if (allowance.tools?.length) calls.tools = allowance.tools;
    if (allowance.operations?.length) calls.operations = allowance.operations;
    const skills = (allowance.skills ?? []).filter((entry) => typeof entry === "string");
    const load = (allowance.skills ?? []).filter((entry) => typeof entry !== "string");
    if (skills.length) calls.skills = skills;
    if (load.length) calls.load = load;
    if (allowance.asks === true) calls.ask = true;
    if (Object.keys(calls).length === 0) return undefined;
    const map = doc.createNode(calls);
    for (const pair of map.items) if (isSeq(pair.value)) pair.value.flow = true;
    for (const rule of node(map, "load")?.items ?? []) loadRuleRegistry(rule);
    return map;
  };
}

// ---- Shared inputs

// An input is shared only where every method that names it means exactly the
// same thing. Today a method's own input is its own, even under a shared
// input's name, while in 0.12 a method takes a shared input by naming it and
// its keys override the shared one's. So where any method defines a shared
// input's name its own way, the name isn't shared at all: each method that
// took it says it inline, as the shared definition did, each that defined it
// keeps its own, and the name leaves shared_inputs, which a shared input no
// method takes leaves too. A method restating the shared definition exactly
// takes it, `{}`. No method's input changes and nothing is renamed. Only the
// old shape tells a method's own definition from an override, so this runs
// when a package converts, never over the 0.12 shape.
const canonical = (value) =>
  JSON.stringify(value, (_, item) => (item && typeof item === "object" && !Array.isArray(item) ? Object.fromEntries(Object.entries(item).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))) : item));

function settleSharedInputs(doc, root, notes) {
  const shared = node(root, "shared_inputs");
  if (!isMap(shared)) return;
  const methods = (node(root, "methods")?.items ?? []).filter((method) => isMap(method.value));
  for (const entry of [...shared.items]) {
    const name = keyOf(entry);
    const uses = methods.flatMap((method) => {
      const inputs = node(method.value, "inputs");
      const pair = isMap(inputs) ? pairOf(inputs, name) : undefined;
      return pair ? [{ method: keyOf(method), pair }] : [];
    });
    const takes = (use) => isMap(use.pair.value) && use.pair.value.items.length === 0;
    const restates = (use) => canonical(plain(use.pair.value)) === canonical(plain(entry.value));
    const own = uses.filter((use) => !takes(use) && !restates(use));
    if (uses.length > 0 && own.length === 0) {
      for (const use of uses.filter((use) => !takes(use))) {
        use.pair.value = flow(doc, {});
        notes.push(`methods.${use.method}.inputs.${name} restates shared input ${name}, so it takes it`);
      }
      continue;
    }
    const took = uses.filter(takes);
    for (const use of took) use.pair.value = entry.value.clone();
    take(shared, name);
    const methodsOf = (list) => list.map((use) => use.method).join(", ");
    notes.push(
      uses.length === 0
        ? `shared input ${name} is taken by no method, so it leaves shared_inputs`
        : `shared input ${name} isn't shared: ${methodsOf(own)} define it their own way, so ${took.length ? `${methodsOf(took)} say it inline and ` : ""}it leaves shared_inputs`,
    );
  }
  if (shared.items.length === 0) take(root, "shared_inputs");
}

// The connectors a package's steps call: an operation step's own, each one
// an agent step's calls name, and each a connector chosen per run may be.
// A connector's name may hold a slash, so it's what precedes the last one.
const connectorOf = (reference) => reference.slice(0, Math.max(0, reference.lastIndexOf("/")));

// The connectors a local package declares or calls, in either format, and
// those of the local packages it calls in turn.
function packageConnectors(dir, seen = new Set()) {
  const file = path.join(dir, "run.yaml");
  if (seen.has(dir) || !existsSync(file)) return new Set();
  seen.add(dir);
  const document = YAML.parse(readFileSync(file, "utf8")) ?? {};
  const found = new Set(Object.keys(document.connectors ?? {}));
  for (const method of Object.values(document.methods ?? document.runners ?? {})) {
    for (const step of method?.steps ?? []) {
      if (typeof step?.operation === "string") found.add(step.operation.includes("/") && !(step.operation in (document.connectors ?? {})) ? connectorOf(step.operation) : step.operation);
      for (const called of step?.calls?.operations ?? []) found.add(connectorOf(called));
    }
  }
  for (const child of calledPackages(dir, document)) for (const name of packageConnectors(child, seen)) found.add(name);
  return found;
}

// The local packages a package's skill steps and turns call, by path.
function calledPackages(dir, document) {
  const references = [];
  for (const method of Object.values(document.methods ?? document.runners ?? {})) {
    for (const step of method?.steps ?? []) {
      if (typeof step?.skill === "string") references.push(step.skill);
      for (const skill of step?.calls?.skills ?? []) if (typeof skill === "string") references.push(skill);
    }
  }
  return references
    .map((reference) => reference.split("#")[0])
    .filter((reference) => reference.startsWith("./") || reference.startsWith("../"))
    .map((reference) => path.resolve(dir, reference));
}

function reachedConnectors(root, dir) {
  const reached = new Set();
  for (const child of calledPackages(dir, root.toJSON())) for (const name of packageConnectors(child)) reached.add(name);
  for (const method of node(root, "methods")?.items ?? []) {
    for (const step of (isMap(method.value) ? node(method.value, "steps")?.items : undefined) ?? []) {
      if (!isMap(step)) continue;
      const operation = read(step, "operation");
      if (typeof operation === "string") reached.add(connectorOf(operation));
      else if (operation && typeof operation === "object" && typeof operation.connector === "string") reached.add(operation.connector);
      const calls = read(step, "calls");
      for (const called of calls?.operations ?? []) if (typeof called === "string") reached.add(connectorOf(called));
    }
  }
  for (const pair of node(root, "connectors")?.items ?? []) {
    const from = isMap(pair.value) ? read(pair.value, "from") : undefined;
    if (reached.has(keyOf(pair)) && Array.isArray(from)) for (const choice of from) reached.add(choice);
  }
  return reached;
}

function convertMethod(doc, name, method, context, notes) {
  const where = `methods.${name}`;
  only(method, METHOD_KEYS, where);
  if (has(method, "continuations")) refuse(`${where} has continuations: D42 makes it a run that waits, written by hand`);

  const inputs = node(method, "inputs");
  if (inputs !== undefined) {
    if (!isMap(inputs)) refuse(`${where}.inputs is not a map`);
    for (const pair of inputs.items) {
      const input = keyOf(pair);
      const definition = isMap(pair.value) ? read(pair.value, "definition") : undefined;
      if (definition === input) {
        if (pair.value.items.length !== 1) refuse(`${where}.inputs.${input} sets keys beside its definition`);
        if (!context.shared.has(definition)) refuse(`${where}.inputs.${input} names definition ${definition}, which isn't defined`);
        pair.value = flow(doc, {});
        continue;
      }
      if (definition === undefined) pair.value = convertField(doc, pair.value, "input", `${where}.inputs.${input}`);
      else {
        if (pair.value.items.length !== 1) refuse(`${where}.inputs.${input} sets keys beside its definition`);
        const shared = context.shared.get(definition);
        if (!shared) refuse(`${where}.inputs.${input} names definition ${definition}, which isn't defined`);
        pair.value = shared.clone();
        notes.push(`${where}.inputs.${input} copies shared input ${definition}: one name for both is its owner's call`);
      }
    }
  }
  const allowance = {
    tools: has(method, "tools") ? plain(take(method, "tools")) : context.root.tools,
    skills: has(method, "skills") ? plain(take(method, "skills")) : context.root.skills,
    asks: has(method, "asks") ? plain(take(method, "asks")) : context.root.asks,
    operations: plain(take(method, "operations")) ?? [],
  };
  const policy = take(method, "policy");
  let guards = [];
  if (policy !== undefined) {
    only(policy, ["guards"], `${where}.policy`);
    guards = plain(node(policy, "guards")) ?? [];
  }

  let steps = node(method, "steps");
  if (steps === undefined) {
    // Today's parser makes this method one agent turn named for the method,
    // given the method's input and answering in its outputs
    // (runner_definition.rs), and a test's answers are keyed by that name.
    // So the step keeps the name, binds $input and takes the outputs, which
    // the method then returns as its result step's.
    const turn = doc.createNode({ id: name, agent: name, inputs: "$input" });
    const outputs = take(method, "outputs");
    if (outputs !== undefined) turn.items.push(new Pair(new Scalar("outputs"), outputs));
    steps = new YAMLSeq();
    steps.items.push(turn);
    insertAt(method, method.items.length, "steps", steps);
    notes.push(`${where} had no steps: it's now one agent step, the task "${name}"`);
  }
  convertFields(doc, node(method, "outputs"), "output", `${where}.outputs`);
  if (!isSeq(steps)) refuse(`${where}.steps is not a list`);
  const scope = { where, calls: allowanceCalls(allowance), requirementOperations: context.requirementOperations, tasks: context.tasks, roles: context.roles, emits: new Map(), dir: context.dir };
  context.emits?.set(name, scope.emits);
  let agents = 0;
  for (const step of steps.items) {
    if (isMap(step) && has(step, "agent")) agents += 1;
    convertStep(doc, step, scope, notes);
  }
  for (const id of portStore(method, where, notes)) context.storeSteps.add(id);
  if (agents === 0 && (allowance.tools?.length || allowance.operations.length || allowance.skills?.length || allowance.asks === true)) {
    notes.push(`${where} declared what a turn may call but has no agent step, so the allowance governed nothing and is dropped`);
  }

  for (const guard of guards) {
    const keys = Object.keys(guard);
    if (!keys.includes("step") || !keys.includes("value") || keys.length !== 3 || !(keys.includes("equals") || keys.includes("not_equals"))) {
      refuse(`${where}.policy.guards has an entry the converter doesn't know: ${JSON.stringify(guard)}`);
    }
    const target = steps.items.find((step) => read(step, "id") === guard.step);
    if (!target) refuse(`${where}.policy.guards names step ${guard.step}, which isn't in the method`);
    let list = node(target, "guard");
    if (list === undefined) {
      list = new YAMLSeq();
      const at = indexOf(target, "when") >= 0 ? indexOf(target, "when") + 1 : indexOf(target, "id") + 1;
      insertAt(target, at, "guard", list);
    }
    const { step: _ignored, ...condition } = guard;
    list.items.push(flow(doc, condition));
  }
}

// ---- Tests and evals

const slug = (value) => String(value).toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "");

// The strings among a test's inputs that name a file or folder relative to its package.
function packagePaths(value, dir) {
  if (typeof value === "string") {
    if (value === "" || path.isAbsolute(value)) return [];
    const resolved = path.relative(dir, path.resolve(dir, value));
    return existsSync(path.join(dir, resolved)) ? [resolved === "" ? "." : resolved] : [];
  }
  if (Array.isArray(value)) return value.flatMap((item) => packagePaths(item, dir));
  if (value && typeof value === "object") return Object.values(value).flatMap((item) => packagePaths(item, dir));
  return [];
}

// A test's workspace and receipts are the runtime's (run-yaml.md, tests): it
// runs in a fresh workspace holding its package's fixtures/, staged whole at
// the same paths. Today `RUNX_CWD: .` ran a case in its package's own
// directory, so a test whose inputs read only under fixtures/ reads the same
// files there without it, and the key goes. Anything else it could have
// reached isn't in a test's workspace, so it's refused, as is any other value.
function settleTestEnv(test, dir, where, notes) {
  const env = node(test, "env");
  if (env === undefined) return false;
  if (!isMap(env)) refuse(`${where}.env is not a map`);
  if (has(env, "RUNX_RECEIPT_DIR")) refuse(`${where}.env.RUNX_RECEIPT_DIR is the runtime's: a test's receipts go where the runtime puts them`);
  let changed = false;
  // 0.11's store read its data sources here; a package's streams are its own.
  if (take(env, "RUNX_DATA_SOURCES") !== undefined) {
    notes.push(`${where}.env.RUNX_DATA_SOURCES removed: a package's streams are its own, at no data source`);
    changed = true;
  }
  const cwd = node(env, "RUNX_CWD");
  if (cwd !== undefined) {
    if (![".", "./"].includes(plain(cwd))) refuse(`${where}.env.RUNX_CWD is ${JSON.stringify(plain(cwd))}: a test runs in the workspace the runtime makes, so where else it runs is written by hand`);
    const outside = [...new Set(packagePaths(read(test, "inputs"), dir))].filter((file) => file !== "fixtures" && !file.startsWith("fixtures/"));
    if (outside.length) refuse(`${where} ran in its package's directory and its inputs read ${outside.join(", ")}, which a test's workspace doesn't hold: only fixtures/ is staged`);
    take(env, "RUNX_CWD");
    notes.push(`${where}.env.RUNX_CWD removed: the test's workspace holds the fixtures/ it read from its package's directory`);
    changed = true;
  }
  if (changed && env.items.length === 0) take(test, "env");
  return changed;
}

// An answer said how its turn ended in a closure; it says so at its top level
// now, the closure's outcome its ending and its reason its ending_reason, with
// the model, requirements and unsupported_requirement beside them under their
// own names. Whether any answer changed.
const CLOSURE_FIELDS = { outcome: "ending", reason: "ending_reason", model: "model", requirements: "requirements", unsupported_requirement: "unsupported_requirement" };

function settleAnswers(test, where, notes) {
  const answers = node(node(test, "host") ?? new YAMLMap(), "answers");
  if (!isMap(answers)) return false;
  let changed = false;
  for (const pair of answers.items) {
    if (!isMap(pair.value)) continue;
    const at = `${where}.host.answers.${keyOf(pair)}`;
    const index = indexOf(pair.value, "closure");
    if (index < 0) continue;
    const closure = take(pair.value, "closure");
    only(closure, Object.keys(CLOSURE_FIELDS), `${at}.closure`);
    for (const field of [...closure.items].reverse()) {
      const name = CLOSURE_FIELDS[keyOf(field)];
      if (has(pair.value, name)) refuse(`${at} sets ${name} beside its closure`);
      insertAt(pair.value, index, name, field.value);
    }
    notes.push(`${at}.closure: its turn's ending is at the answer's top level`);
    changed = true;
  }
  return changed;
}

// A test's expectations read what a step's record held as it was held: in
// its `{ data }` envelope. In 0.12 every reader is given the data, so the
// envelope's level goes from `step_outputs` and `output`. An expectation
// setting keys beside `data` says what can't be rewritten, so it's refused.
function unwrapEnvelope(pair, where, notes) {
  if (!isMap(pair.value) || !has(pair.value, "data")) return;
  if (pair.value.items.length !== 1) refuse(`${where} sets keys beside its data envelope, which a reader of its data doesn't see`);
  pair.value = node(pair.value, "data");
  notes.push(`${where}.data: the envelope's level goes, as a reader is given the data`);
}

function settleExpectedEmits(testCase, steps, where, notes, emitsOfStep) {
  const expect = node(testCase, "expect");
  if (!isMap(expect) || steps === undefined) return;
  for (const stepPair of node(expect, "step_outputs")?.items ?? []) {
    const emits = emitsOfStep(steps.get(keyOf(stepPair)), `${where}.expect.step_outputs.${keyOf(stepPair)}`);
    if (!emits || !isMap(stepPair.value)) continue;
    for (const form of ["exact", "subset"]) {
      for (const pair of node(stepPair.value, form)?.items ?? []) {
        if (emits.has(keyOf(pair))) unwrapEnvelope(pair, `${where}.expect.step_outputs.${keyOf(stepPair)}.${form}.${keyOf(pair)}`, notes);
      }
    }
  }
  const output = node(expect, "output");
  if (!isMap(output)) return;
  const held = new Set([...steps.values()].flatMap((emits) => [...emitsOfStep(emits, `${where}.expect.output`)]));
  for (const form of ["exact", "subset"]) {
    for (const pair of node(output, form)?.items ?? []) {
      const name = keyOf(pair);
      if (held.has(name)) unwrapEnvelope(pair, `${where}.expect.output.${form}.${name}`, notes);
    }
  }
}

function convertCase(doc, testCase, where, packageOf, evals, notes, dir, emitsOf) {
  only(testCase, CASE_KEYS, where);
  settleTestEnv(testCase, dir, where, notes);
  const name = read(testCase, "name");
  if (typeof name !== "string" || !name) refuse(`${where} has no name`);
  take(testCase, "metadata");
  const kind = plain(take(testCase, "kind"));
  const target = plain(take(testCase, "target"));
  if (kind === "graph") {
    const fixture = packageOf(target, where);
    insertAt(testCase, 1, "package", new Scalar(fixture));
  } else if (kind === "skill" && target !== undefined && target !== "..") {
    insertAt(testCase, 1, "package", new Scalar(packageOf(target, where, kind)));
  } else if (!(kind === undefined || (kind === "skill" && (target === ".." || target === undefined)))) {
    refuse(`${where} targets ${kind} ${JSON.stringify(target)}, not its own package or a support graph`);
  }
  rename(testCase, "runner", "method");

  const caller = take(testCase, "caller");
  const host = new YAMLMap();
  const providers = new YAMLMap();
  if (caller !== undefined) {
    only(caller, Object.keys(CALLER_TO), `${where}.caller`);
    for (const pair of caller.items) {
      const [into, key] = CALLER_TO[keyOf(pair)];
      (into === "host" ? host : providers).items.push(new Pair(new Scalar(key), pair.value));
    }
  }
  // What Connect already holds for the case's principal: its leases.
  const hosted = node(providers, "hosted");
  if (hosted !== undefined && isMap(hosted)) rename(hosted, "holds", "leases");
  if (host.items.length) testCase.items.push(new Pair(new Scalar("host"), host));
  if (providers.items.length) testCase.items.push(new Pair(new Scalar("providers"), providers));
  settleAnswers(testCase, where, notes);

  settleExpectedEmits(testCase, emitsOf(testCase), where, notes, emitsOf.ofStep);
  const journeys = plain(take(testCase, "operator_journeys")) ?? [];
  const method = read(testCase, "method");
  for (const journey of journeys) evals.push({ ...journey, case: name, method });

  testCase.items.sort((a, b) => TEST_ORDER.indexOf(keyOf(a)) - TEST_ORDER.indexOf(keyOf(b)));
  return name;
}

function writeEvals(skillName, journeys, files, dir, notes) {
  const evals = [];
  let composed = 0;
  let confusors = 0;
  for (const journey of journeys) {
    const known = ["mode", "request", "expected_outcome", "must_not_repeat", "prior_evidence", "confusors", "exercises_runner", "case", "method"];
    for (const key of Object.keys(journey)) if (!known.includes(key)) refuse(`operator_journeys in ${journey.case} has ${key}, which the converter doesn't know`);
    if (journey.confusors?.length) confusors += 1;
    if (journey.prior_evidence?.length || journey.mode === "composed") {
      composed += 1;
      continue;
    }
    const entry = { id: evals.length + 1, prompt: journey.request, expected_output: journey.expected_outcome, files: [] };
    if (journey.must_not_repeat?.length) entry.expectations = journey.must_not_repeat;
    const method = journey.exercises_runner ?? undefined;
    if (method) entry.method = method;
    evals.push(entry);
  }
  if (evals.length) files.set(path.join(dir, "evals", "evals.json"), `${JSON.stringify({ skill_name: skillName, evals }, null, 2)}\n`);
  if (composed) notes.push(`${composed} operator journeys build on an earlier run: each needs that run as a fixture before it's an eval (Stage 5)`);
  if (confusors) notes.push(`${confusors} journeys listed confusors, which are skill names, not queries: eval_queries.json is written fresh`);
}

// ---- Support graphs, which become fixture packages

// run.yaml admits no anchors or aliases, so a value a graph reused by alias
// is written out in full where each alias stood.
function expandAliases(doc) {
  YAML.visit(doc, {
    Alias(_, alias) {
      return alias.resolve(doc).clone();
    },
  });
  YAML.visit(doc, {
    Node(_, node) {
      if (node.anchor) node.anchor = undefined;
    },
  });
}

function convertGraph(file, into, skillName, notes) {
  const graphText = readFileSync(file, "utf8");
  const doc = YAML.parseDocument(graphText);
  expandAliases(doc);
  const root = doc.contents;
  only(root, GRAPH_KEYS, path.basename(file));
  if (has(root, "publisher")) notes.push(`${path.basename(file)}: publisher removed, as catalog.publisher is`);
  const graphName = read(root, "name");
  const steps = node(root, "steps");
  const out = new YAML.Document();
  out.contents = out.createNode({ minimum_runx: MINIMUM_RUNX, catalog: { visibility: "internal" }, methods: { run: {} } });
  const method = node(node(out.contents, "methods"), "run");
  method.items.push(new Pair(new Scalar("steps"), steps));
  const scope = { where: `${path.basename(file)}`, calls: () => undefined, requirementOperations: new Map(), tasks: new Set(), roles: new Map(), emits: new Map(), dir: into };
  for (const step of steps.items) convertStep(out, step, scope, notes);
  if (scope.tasks.size) refuse(`${path.basename(file)} has agent steps, whose fixture package needs their task sections written by hand`);
  // A process runs in its package's directory, which is now `into`, so a
  // relative path naming a file beside the graph is rewritten to name the
  // same file from there.
  const relocate = (scalar, where) => {
    if (!(scalar instanceof Scalar) || typeof scalar.value !== "string" || !/^\.\.?\//.test(scalar.value)) return;
    const target = path.resolve(path.dirname(file), scalar.value);
    if (!existsSync(target)) return;
    const moved = path.relative(into, target);
    const next = moved.startsWith(".") ? moved : `./${moved}`;
    if (next === scalar.value) return;
    notes.push(`${path.basename(file)} ${where}: ${scalar.value} is ${next} from the fixture package`);
    scalar.value = next;
  };
  for (const step of steps.items) {
    const tool = isMap(step) ? node(step, "tool") : undefined;
    if (!isMap(tool)) continue;
    const where = `step ${read(step, "id")}`;
    relocate(node(tool, "command"), where);
    relocate(node(tool, "cwd"), where);
    const args = node(tool, "args");
    if (isSeq(args)) for (const arg of args.items) relocate(arg, where);
  }
  const skill = `---\nname: ${graphName}\ndescription: A test fixture that composes ${skillName} with the packages it calls.\n---\n\nUsed only by ${skillName}'s tests.\n`;
  // A graph took whatever inputs its case passed and its steps read as
  // `$input.<name>`, and a 0.12 method refuses an input it doesn't declare,
  // so the fixture package's method declares each one, optional and of any
  // type, once its tests are known.
  const readInputs = new Set();
  YAML.visit(steps, {
    Scalar(_, scalar) {
      if (typeof scalar.value !== "string") return;
      for (const match of scalar.value.matchAll(/\$input\.([A-Za-z_][A-Za-z0-9_-]*)/g)) readInputs.add(match[1]);
    },
  });
  const finish = (passed) => {
    const names = [...new Set([...passed, ...readInputs])];
    if (names.length) {
      const inputs = new YAMLMap();
      for (const name of names) inputs.items.push(new Pair(new Scalar(name), flow(out, { optional: true })));
      method.items.unshift(new Pair(new Scalar("inputs"), inputs));
    }
    return out.toString(styleOf(graphText));
  };
  return { finish, skill, graphName, emits: scope.emits };
}


// ---- SKILL.md: one `## Agent task: <name>` section per agent task

const TASK_HEADING = /^## Agent task(?: contracts?)?(?::\s*(.+?))?\s*$/;
const unquote = (text) => text.trim().replace(/^`(.*)`$/, "$1").trim();

// Each agent step's task is a `## Agent task: <name>` section of SKILL.md,
// carrying its instructions. Today's manuals write them three ways: one
// unnamed `## Agent task contract`, a plural `## Agent task contracts` with a
// `### <task>` per task, or already `## Agent task: <name>`, some with the
// name in backticks. A `### <task>` heading elsewhere is promoted the same
// way. Each promoted task's own subheadings rise one level, and text a plural
// heading holds before its first task stays under `## Agent tasks`. A heading
// that matches no single task is a note for its owner. A task with no section
// was given the whole manual, under its step's role, so its section is added
// at the end naming that role, and says nothing of what it uses: a manual
// whose tasks say nothing is given whole, as it always was.
function agentTaskSections(markdown, tasks, roles, notes) {
  const lines = markdown.split("\n");
  let fence = null;
  const headings = [];
  lines.forEach((line, index) => {
    const marker = /^(```|~~~)/.exec(line);
    if (marker) fence = fence === null ? marker[1] : fence === marker[1] ? null : fence;
    else if (fence === null) {
      const heading = /^(#{1,6})\s+(.*)$/.exec(line);
      if (heading) headings.push({ index, level: heading[1].length, text: heading[2] });
    }
  });
  const sectioned = new Set();
  const named = new Map(); // line index -> task name
  const raise = new Set();
  const drop = new Set();
  const retitle = new Map(); // line index -> the heading it becomes
  const end = (from, level) => headings.find((heading) => heading.index > from && heading.level <= level)?.index ?? lines.length;
  const promote = (heading, task) => {
    named.set(heading.index, task);
    sectioned.add(task);
    for (const inner of headings) if (inner.index > heading.index && inner.index < end(heading.index, heading.level) && inner.level > heading.level) raise.add(inner.index);
  };
  for (const heading of headings.filter((heading) => heading.level === 2)) {
    const match = TASK_HEADING.exec(lines[heading.index]);
    if (!match) continue;
    if (match[1] !== undefined) {
      const task = unquote(match[1]);
      if (!tasks.has(task)) notes.push(`SKILL.md's "${lines[heading.index]}" names ${task}, which no agent step runs`);
      named.set(heading.index, task);
      sectioned.add(task);
      continue;
    }
    const inner = headings.filter((sub) => sub.index > heading.index && sub.index < end(heading.index, 2) && sub.level === 3 && tasks.has(unquote(sub.text)));
    if (inner.length) {
      // Text before the first task belongs to every task, so it keeps a
      // heading of its own, which names no task, where the old one stood.
      // Dropping that heading would hand the text to the section above.
      if (lines.slice(heading.index + 1, inner[0].index).some((line) => line.trim() !== "")) {
        retitle.set(heading.index, "## Agent tasks");
        notes.push(`SKILL.md's "${lines[heading.index]}" has text before its first task, kept under "## Agent tasks", which names no task`);
      } else drop.add(heading.index);
      for (const sub of inner) promote(sub, unquote(sub.text));
      continue;
    }
    const open = [...tasks].filter((task) => !sectioned.has(task));
    if (lines[heading.index].trim() === "## Agent task contract" && tasks.size === 1 && open.length === 1) {
      named.set(heading.index, open[0]);
      sectioned.add(open[0]);
    } else notes.push(`SKILL.md's "${lines[heading.index]}" matches no single agent task`);
  }
  for (const heading of headings.filter((heading) => heading.level === 3 && !named.has(heading.index))) {
    const task = unquote(heading.text);
    if (tasks.has(task) && !sectioned.has(task)) promote(heading, task);
  }
  const added = [...tasks].filter((task) => !sectioned.has(task)).map((task) => {
    notes.push(`agent task ${task} had no section of SKILL.md: its section is added at the end, and its turn is still given the whole manual`);
    return ["", `## Agent task: ${task}`, "", roles.has(task) ? `Role: ${roles.get(task)}.` : `The task this manual describes.`];
  });
  const out = [];
  lines.forEach((line, index) => {
    if (drop.has(index)) {
      if (lines[index + 1] === "") drop.add(index + 1);
      return;
    }
    if (named.has(index)) out.push(`## Agent task: ${named.get(index)}`);
    else if (retitle.has(index)) out.push(retitle.get(index));
    else if (raise.has(index)) out.push(line.slice(1));
    else out.push(line);
  });
  if (added.length) {
    while (out.length && out.at(-1) === "") out.pop();
    out.push(...added.flat(), "");
  }
  return out.join("\n");
}

// ---- A package

function skillName(dir) {
  const file = path.join(dir, "SKILL.md");
  if (!existsSync(file)) return undefined;
  const match = /^---\n([\s\S]*?)\n---/.exec(readFileSync(file, "utf8"));
  const name = match && /^name:\s*["']?([^"'\n]+?)["']?\s*$/m.exec(match[1]);
  return name ? name[1] : undefined;
}

function convertPackage(dir) {
  const notes = [];
  const files = new Map(); // path -> new content, or null to delete
  const runPath = path.join(dir, "run.yaml");
  const runText = readFileSync(runPath, "utf8");
  const style = styleOf(runText);
  const doc = YAML.parseDocument(runText);
  if (doc.errors.length) refuse(`run.yaml doesn't parse: ${doc.errors[0].message}`);
  const root = doc.contents;
  if (isMap(root) && has(root, "minimum_runx")) return settlePackage(dir, doc, runPath, style);
  only(root, ROOT_KEYS, "run.yaml");

  const declared = read(root, "skill");
  const name = skillName(dir);
  if (name === undefined) refuse("SKILL.md, which holds the package's name now, is missing or has no name");
  if (declared !== undefined && declared !== name) refuse(`run.yaml names ${declared} and SKILL.md names ${name}`);
  take(root, "skill");
  insertAt(root, has(root, "version") ? indexOf(root, "version") + 1 : 0, "minimum_runx", new Scalar(MINIMUM_RUNX));

  liftCatalog(root, [...CATALOG_KEPT, ...CATALOG_GONE]);

  const requirementOperations = new Map();
  const connectors = node(root, "connectors");
  const declaredConnectors = connectors === undefined ? [] : connectors.items.map(keyOf);
  if (connectors !== undefined) {
    for (const pair of [...connectors.items]) {
      const requirement = keyOf(pair);
      if (pair.value === null || (isScalar(pair.value) && pair.value.value === null)) {
        take(connectors, requirement);
        continue;
      }
      only(pair.value, CONNECTOR_KEYS, `connectors.${requirement}`);
      const operations = plain(take(pair.value, "operations"));
      if (operations) requirementOperations.set(requirement, operations);
      rename(pair.value, "connector_from", "choose");
      rename(pair.value, "allowed_connectors", "from");
      if (pair.value.items.length === 0) take(connectors, requirement);
    }
    if (connectors.items.length === 0) take(root, "connectors");
  }

  const marketplace = take(root, "marketplace");
  const offers = new Map();
  if (marketplace !== undefined) {
    only(marketplace, ["offers"], "marketplace");
    for (const pair of node(marketplace, "offers")?.items ?? []) {
      offers.set(keyOf(pair), convertOffer(doc, pair.value, `marketplace.offers.${keyOf(pair)}`));
    }
  }

  const shared = new Map();
  if (rename(root, "input_definitions", "shared_inputs")) {
    for (const pair of node(root, "shared_inputs").items) {
      pair.value = convertField(doc, pair.value, "input", `shared_inputs.${keyOf(pair)}`);
      shared.set(keyOf(pair), pair.value);
    }
  }

  const rootAllowance = { tools: plain(take(root, "tools")), skills: plain(take(root, "skills")), asks: plain(take(root, "asks")) };
  const harness = take(root, "harness");

  if (!rename(root, "runners", "methods")) refuse("run.yaml has no runners");
  // Which method a bare reference runs is one name at the root, so `default`
  // keeps its one JSON Schema meaning, and two methods can't both claim it.
  const defaults = [];
  for (const pair of node(root, "methods").items) {
    const flag = isMap(pair.value) ? take(pair.value, "default") : undefined;
    if (flag !== undefined && plain(flag) === true) defaults.push(keyOf(pair));
    else if (flag !== undefined && plain(flag) !== false) refuse(`methods.${keyOf(pair)}.default is ${JSON.stringify(plain(flag))}`);
  }
  if (defaults.length > 1) refuse(`methods ${defaults.join(", ")} are each marked default`);
  // With one method a bare reference runs it, so the key has no job.
  if (defaults.length === 1 && node(root, "methods").items.length > 1) {
    insertAt(root, indexOf(root, "minimum_runx") + 1, "default_method", new Scalar(defaults[0]));
  }
  const tasks = new Set();
  const roles = new Map();
  const methodEmits = new Map();
  const storeSteps = new Set();
  for (const pair of node(root, "methods").items) {
    convertMethod(doc, keyOf(pair), pair.value, { root: rootAllowance, shared, requirementOperations, tasks, roles, emits: methodEmits, dir, storeSteps }, notes);
  }
  for (const [method, offer] of offers) {
    const target = node(node(root, "methods"), method);
    if (!isMap(target)) refuse(`marketplace.offers.${method} names a method that isn't there`);
    insertAt(target, indexOf(target, "steps") >= 0 ? indexOf(target, "steps") : target.items.length, "offer", offer);
  }
  settleSharedInputs(doc, root, notes);
  const unreached = declaredConnectors.filter((name) => !reachedConnectors(root, dir).has(name));
  if (unreached.length) {
    refuse(`connectors ${unreached.join(", ")} ${unreached.length === 1 ? "is" : "are"} called by no step and named in no turn's calls. Today a connector's operations are only a ceiling, and a turn calls only the operations its own list names, so nothing here called them. In 0.12 a connector is declared where a step or a turn's calls name it: naming one on a turn would let it call what it couldn't, and dropping one drops a dependency the package declared, so its owner names it where it's called or removes it`);
  }

  // Tests: the cases in run.yaml and in fixtures/*.yaml, and support graphs.
  const evals = [];
  const tests = new Map();
  const fixtures = path.join(dir, "fixtures");
  const graphPackages = new Map();
  const packageOf = (target, where, kind = "graph") => {
    if (kind === "skill") {
      if (typeof target !== "string" || path.isAbsolute(target)) refuse(`${where} targets no relative fixture package`);
      const directory = path.resolve(fixtures, target);
      if (!existsSync(path.join(directory, "SKILL.md")) || !existsSync(path.join(directory, "run.yaml"))) refuse(`${where} targets ${target}, which is not a fixture package`);
      const relative = path.relative(realpathSync(fixtures), realpathSync(directory));
      if (relative === ".." || relative.startsWith(`..${path.sep}`) || path.isAbsolute(relative)) refuse(`${where} targets ${target}, outside fixtures/`);
      return path.posix.join("fixtures", relative.split(path.sep).join("/"));
    }
    if (typeof target !== "string" || !/^support\/[^/]+\.graph$/.test(target)) refuse(`${where} targets graph ${JSON.stringify(target)}, not a support graph`);
    const file = path.join(fixtures, target);
    if (!existsSync(file)) refuse(`${where} targets ${target}, which doesn't exist`);
    const stem = path.basename(target, ".graph");
    if (!graphPackages.has(file)) {
      const into = path.join(fixtures, stem);
      if (existsSync(into)) refuse(`fixtures/${stem} already exists, so ${target} can't become a fixture package there`);
      graphPackages.set(file, { into, ...convertGraph(file, into, name, notes) });
    }
    return `fixtures/${stem}`;
  };
  // The steps a test runs: its fixture package's, or its own method's, which
  // is the default method or the only one when it names none.
  const methodNames = node(root, "methods").items.map(keyOf);
  const emitsOf = (testCase) => {
    const fixture = read(testCase, "package");
    if (fixture !== undefined) return [...graphPackages.values()].find((graph) => `fixtures/${path.basename(graph.into)}` === fixture)?.emits
      ?? emitsOfPackage(path.join(dir, fixture), read(testCase, "method")).emits;
    const method = read(testCase, "method") ?? (methodNames.length === 1 ? methodNames[0] : defaults[0]);
    return methodEmits.get(method);
  };
  // The inputs each fixture package's tests pass it.
  const fixtureInputs = new Map();
  // A skill step's output is the result of the method it calls, so a step
  // holds what that method holds: one of this package's own, `.#name` from
  // the package or `../..#name` from a fixture package, as this conversion
  // reads it; another package's, from its run.yaml on disk.
  emitsOf.ofStep = (emits, where, seen = new Set()) => {
    const held = new Set(emits?.held ?? []);
    const call = emits?.calls;
    if (!call || typeof call.reference !== "string") return held;
    const [reference, called] = call.reference.split("#");
    const target = path.resolve(call.from, reference);
    if (target !== path.resolve(dir)) {
      for (const name of heldOfPackage(target, called)) held.add(name);
      return held;
    }
    const method = called ?? (methodNames.length === 1 ? methodNames[0] : defaults[0]);
    if (seen.has(method)) return held;
    seen.add(method);
    for (const step of methodEmits.get(method)?.values() ?? []) {
      for (const name of emitsOf.ofStep(step, where, seen)) held.add(name);
    }
    return held;
  };
  const addTest = (testDoc, where, base) => {
    const caseName = convertCase(testDoc, testDoc.contents, where, packageOf, evals, notes, dir, emitsOf);
    settleStoreExpectations(testDoc.contents, storeSteps, where, notes);
    const fixture = read(testDoc.contents, "package");
    if (fixture !== undefined) fixtureInputs.set(fixture, [...(fixtureInputs.get(fixture) ?? []), ...(node(testDoc.contents, "inputs")?.items ?? []).map(keyOf)]);
    const file = path.join(dir, "tests", `${base ?? slug(caseName)}.yaml`);
    if (tests.has(file)) {
      const { name: previousName, ...previous } = tests.get(file).toJSON();
      const { name: currentName, ...current } = testDoc.toJSON();
      if (slug(previousName) !== slug(currentName) || !isDeepStrictEqual(previous, current)) refuse(`two different tests would both be ${path.relative(dir, file)}`);
      notes.push(`${where}: the same case is already declared inline, kept once at ${path.relative(dir, file)}`);
      return;
    }
    tests.set(file, testDoc);
  };
  if (harness !== undefined) {
    only(harness, ["cases", "files"], "harness");
    for (const file of plain(node(harness, "files")) ?? []) {
      if (!String(file).startsWith("fixtures/")) notes.push(`harness.files listed ${file}, outside fixtures/, which is the only directory tests stage`);
    }
    for (const testCase of node(harness, "cases")?.items ?? []) {
      const testDoc = new YAML.Document();
      testDoc.contents = testCase;
      testDoc.style = style;
      addTest(testDoc, `harness.cases.${read(testCase, "name")}`);
    }
  }
  if (existsSync(fixtures)) {
    for (const entry of readdirSync(fixtures).sort()) {
      if (!entry.endsWith(".yaml")) continue;
      const file = path.join(fixtures, entry);
      const caseText = readFileSync(file, "utf8");
      const testDoc = YAML.parseDocument(caseText);
      testDoc.style = styleOf(caseText);
      const contents = testDoc.contents;
      if (!isMap(contents) || !has(contents, "name") || !has(contents, "expect")) continue;
      addTest(testDoc, `fixtures/${entry}`, path.basename(entry, ".yaml"));
      files.set(file, null);
    }
  }
  for (const [file, testDoc] of tests) files.set(file, testDoc.toString(testDoc.style));
  for (const [file, graph] of graphPackages) {
    files.set(file, null);
    files.set(path.join(graph.into, "run.yaml"), graph.finish(fixtureInputs.get(`fixtures/${path.basename(graph.into)}`) ?? []));
    files.set(path.join(graph.into, "SKILL.md"), graph.skill);
  }
  writeEvals(name, evals, files, dir, notes);
  files.set(runPath, doc.toString(style));
  const manualPath = path.join(dir, "SKILL.md");
  const manual = readFileSync(manualPath, "utf8");
  const sectioned = agentTaskSections(manual, tasks, roles, notes);
  if (sectioned !== manual) files.set(manualPath, sectioned);
  movePresentation(dir, files, notes);
  convertToolManifests(dir, files, notes);
  return { files, notes, tests: tests.size, graphs: graphPackages.size };
}

// A package already in the 0.12 shape: the conversion has run, so converting
// it again writes nothing but what a rule above also says in that shape: a
// test's RUNX_CWD, a worker's limit, a by_size price that still names its
// input, which the format replaced with a pointer, and run.yaml's catalog
// block, a load rule's catalog key and references/catalog.md, which an
// earlier converter left. Shared inputs are settled
// only from the old shape (settleSharedInputs).
// A package an earlier converter wrote may still hold run.yaml's `catalog:`
// block, which is lifted as the old shape's is.
const ROOT_KEYS_012 = ["version", "minimum_runx", "default_method", "visibility", "category", "tags", "catalog", "shared_inputs", "connectors", "methods"];

function settlePackage(dir, doc, runPath, style) {
  const notes = [];
  const files = new Map();
  only(doc.contents, ROOT_KEYS_012, "run.yaml, which says minimum_runx,");
  const storeSteps = new Set();
  // The rules that also hold in the 0.12 shape: a worker's limit, and a
  // by_size price's pointer.
  let changed = liftCatalog(doc.contents, CATALOG_KEPT);
  for (const method of node(doc.contents, "methods")?.items ?? []) {
    for (const id of isMap(method.value) ? portStore(method.value, `methods.${keyOf(method)}`, notes) : []) {
      storeSteps.add(id);
      changed = true;
    }
    for (const step of node(method.value, "steps")?.items ?? []) {
      const calls = isMap(step) ? node(step, "calls") : undefined;
      for (const rule of (isMap(calls) ? node(calls, "load")?.items : undefined) ?? []) changed = loadRuleRegistry(rule) || changed;
      const tool = isMap(step) ? node(step, "tool") : undefined;
      if (isMap(tool)) changed = workerLimit(tool) || changed;
    }
    const offer = isMap(method.value) ? node(method.value, "offer") : undefined;
    const price = isMap(offer) ? node(offer, "price") : undefined;
    if (isMap(price) && read(price, "basis") === "by_size" && pointArtifact(doc, price, "input")) changed = true;
  }
  if (changed) files.set(runPath, doc.toString(style));
  const testsDir = path.join(dir, "tests");
  let tests = 0;
  for (const entry of existsSync(testsDir) ? readdirSync(testsDir).sort() : []) {
    if (!/\.ya?ml$/.test(entry)) continue;
    tests += 1;
    const file = path.join(testsDir, entry);
    const text = readFileSync(file, "utf8");
    const testDoc = YAML.parseDocument(text);
    if (testDoc.errors.length) refuse(`tests/${entry} doesn't parse: ${testDoc.errors[0].message}`);
    if (!isMap(testDoc.contents)) refuse(`tests/${entry} is not a map`);
    const env = settleTestEnv(testDoc.contents, dir, `tests/${entry}`, notes);
    const answers = settleAnswers(testDoc.contents, `tests/${entry}`, notes);
    if (settleStoreExpectations(testDoc.contents, storeSteps, `tests/${entry}`, notes) || answers || env) files.set(file, testDoc.toString(styleOf(text)));
  }
  movePresentation(dir, files, notes);
  convertToolManifests(dir, files, notes);
  return { files, notes, tests, graphs: 0, settled: true };
}

// A worker's limit is the CPU time one invocation spends, `cpu_seconds`; a
// process keeps its wall-clock `timeout_seconds` (run-yaml.md, "Found while
// building"). Whether the tool's map changed.
function workerLimit(tool) {
  if (!has(tool, "module") || !has(tool, "timeout_seconds")) return false;
  rename(tool, "timeout_seconds", "cpu_seconds");
  return true;
}

// ---- How the registry presents a package

// The file a package presents itself in is references/presentation.md, under
// runx.registry-presentation.v1; it was references/catalog.md, under
// runx.catalog-presentation.v1 (surface.md, "The words").
function movePresentation(dir, files, notes) {
  const from = path.join(dir, "references", "catalog.md");
  const to = path.join(dir, "references", "presentation.md");
  if (!existsSync(from)) return;
  if (existsSync(to)) refuse("references holds both catalog.md and presentation.md");
  files.set(to, readFileSync(from, "utf8").replace(/^schema:[ \t]*runx\.catalog-presentation\.v1[ \t]*$/m, "schema: runx.registry-presentation.v1"));
  files.set(from, null);
  notes.push("references/catalog.md is references/presentation.md, under runx.registry-presentation.v1");
}

// ---- Tool manifests a package or connector owns

// A tool manifest (runx.tool.manifest.v1, run-yaml.md's "A tool manifest") is
// a named process that declares its interface the way a method does:
// `process` (today `source`, whose `input_mode` is `inputs_via` and whose
// `type` goes), inputs in a method's form, and `artifacts` as `result_as` and
// the outputs' `packet`. `scopes` and `idempotency` decided nothing and go.
// One already in the 0.12 shape, saying `process`, converts to itself.
const MANIFEST_KEYS = ["schema", "name", "version", "description", "source", "inputs", "scopes", "idempotency", "artifacts"];
const MANIFEST_KEYS_012 = ["schema", "name", "version", "description", "process", "inputs", "outputs", "result_as"];
const SOURCE_KEYS = ["command", "args", "cwd", "timeout_seconds", "input_mode", "inputs_via", "environment", "type"];

function toolManifests(dir) {
  const found = [];
  const walk = (folder) => {
    for (const entry of existsSync(folder) ? readdirSync(folder, { withFileTypes: true }) : []) {
      const full = path.join(folder, entry.name);
      if (entry.isDirectory()) walk(full);
      else if (entry.name === "manifest.json") found.push(full);
    }
  };
  walk(path.join(dir, "tools"));
  return found.sort();
}

// The converted manifest is written as its file was: on one line, or two
// spaces deep with a list of scalars kept on its own line where the file did.
function formatLike(original, value) {
  if (!original.trimEnd().includes("\n")) return `${JSON.stringify(value)}\n`;
  let text = JSON.stringify(value, null, 2);
  if (/\[\s*[^\s[\]{}][^\n[\]{}]*\]/.test(original)) {
    const scalar = String.raw`("(?:[^"\\]|\\.)*"|-?[\d.eE+-]+|true|false|null)`;
    const scalars = new RegExp(`^${scalar}(,\\n\\s*${scalar})*$`);
    text = text.replace(/\[\n\s*([^[\]{}]*?)\n\s*\]/g, (whole, items) => (scalars.test(items) ? `[${items.split(/,\n\s*/).join(", ")}]` : whole));
  }
  return `${text}\n`;
}

function convertToolManifest(text, where, notes) {
  const doc = YAML.parseDocument(text);
  if (doc.errors.length || !isMap(doc.contents)) refuse(`${where} isn't a JSON object`);
  const root = doc.contents;
  if (read(root, "schema") !== "runx.tool.manifest.v1") return undefined;
  if (has(root, "process")) {
    only(root, MANIFEST_KEYS_012, `${where}, which says process,`);
    return undefined;
  }
  only(root, MANIFEST_KEYS, where);
  const source = node(root, "source");
  if (!isMap(source)) refuse(`${where}: source is not an object`);
  only(source, SOURCE_KEYS, `${where}.source`);
  rename(root, "source", "process");
  const kind = take(source, "type");
  if (kind !== undefined) {
    // A tool has one kind, a process.
    if (plain(kind) !== "cli-tool") refuse(`${where}.source.type is ${plain(kind)}, not the cli-tool every manifest says`);
    notes.push(`${where}: source.type cli-tool goes`);
  }
  if (has(source, "input_mode")) rename(source, "input_mode", "inputs_via");
  convertFields(doc, node(root, "inputs"), "input", `${where}.inputs`);
  // An artifact contract is the manifest's outputs and its result_as, as a step's is.
  const artifacts = node(root, "artifacts");
  if (artifacts !== undefined) {
    only(artifacts, ["wrap_as", "packet"], `${where}.artifacts, which no manifest has said more than wrap_as and packet in,`);
    convertOutputs(doc, root, where);
  }
  for (const key of ["scopes", "idempotency"]) {
    if (take(root, key) !== undefined) notes.push(`${where}: ${key} goes`);
  }
  return formatLike(text, doc.toJSON());
}

function convertToolManifests(dir, files, notes) {
  for (const file of toolManifests(dir)) {
    const text = readFileSync(file, "utf8");
    const where = path.relative(dir, file);
    try {
      JSON.parse(text);
    } catch {
      refuse(`${where} isn't JSON`);
    }
    const next = convertToolManifest(text, where, notes);
    if (next !== undefined && next !== text) files.set(file, next);
  }
}

// ---- A connector (plans/0.12/contracts/connector-yaml.md)

const CONNECTOR_ROOT_KEYS = ["schema", "id", "name", "description", "category", "auth", "parameters", "placements", "operations", "references", "pays", "runtime_capability"];
// `service` names the provider service a connector speaks for (connector.rs).
const CONNECTOR_ROOT_KEYS_012 = ["schema", "name", "title", "service", "description", "category", "auth", "parameters", "placements", "operations", "references", "payment"];
const OPERATION_KEYS = ["description", "verb", "scopes", "credentials", "target", "approval", "idempotency_key_format", "guarantees", "amount", "cost", "input_schema", "result_fields", "effect", "implementation", "holds", "hosted"];
// The authority's own verbs. `delete` stays one, because a grant serving a
// delete or a revoke is a destructive one; the other kinds of write fold into
// `write`, and `scopes` says which kind it is.
const VERBS = { read: "read", write: "write", delete: "delete", execute: "execute", revoke: "revoke", create: "write", comment: "write", merge: "write", update: "write", review: "write" };
const PAGE_KEYS = ["param", "in", "cursor", "items", "limit"];

// A lease is a provider-issued credential for one resource, which Connect holds
// for its owner. Each action carries only what it needs: a take names the new
// resource, and a renew or a release acts on the operation's own target.
const LEASE_ACTIONS = { take: "take", refresh: "renew", release: "release" };

function convertLease(operation, where) {
  const holds = pairOf(operation, "holds");
  if (!holds) return;
  only(holds.value, ["action", "credential", "target", "expires_at", "fields"], `${where}.holds`);
  const action = LEASE_ACTIONS[read(holds.value, "action")];
  if (action === undefined) refuse(`${where}.holds.action is ${read(holds.value, "action")}, which the converter doesn't know`);
  const lease = new YAMLMap();
  lease.items.push(new Pair(new Scalar(action), node(holds.value, "credential")));
  if (action === "take") {
    for (const key of ["target", "expires_at", "fields"]) {
      if (!has(holds.value, key)) refuse(`${where}.holds is a take with no ${key}`);
      lease.items.push(pairOf(holds.value, key));
    }
  } else {
    const target = read(holds.value, "target");
    const own = read(node(operation, "target") ?? new YAMLMap(), "template");
    if (JSON.stringify(target) !== JSON.stringify(own)) refuse(`${where}.holds names a target other than the operation's own, which a ${action} can't say`);
    if (has(holds.value, "fields")) refuse(`${where}.holds is a ${action} with fields, which only a take fills`);
    if (action === "renew") {
      if (!has(holds.value, "expires_at")) refuse(`${where}.holds is a renew with no expires_at`);
      lease.items.push(pairOf(holds.value, "expires_at"));
    } else if (has(holds.value, "expires_at")) refuse(`${where}.holds is a release with an expires_at`);
  }
  lease.flow = holds.value.flow;
  holds.key.value = "lease";
  holds.value = lease;
}

function renameProcessScopes(process) {
  if (process === undefined || !isMap(process)) return;
  rename(process, "runtime_scopes", "requires");
}

function convertConnector(dir) {
  const notes = [];
  const file = path.join(dir, "connector.yaml");
  const text = readFileSync(file, "utf8");
  const doc = YAML.parseDocument(text);
  if (doc.errors.length) refuse(`connector.yaml doesn't parse: ${doc.errors[0].message}`);
  const root = doc.contents;
  if (read(root, "schema") !== "runx.connector.v1") refuse(`connector.yaml's schema is ${read(root, "schema")}`);
  // Today every connector says `id`, which 0.12 calls `name`, so one with no
  // `id` is already in the 0.12 shape, and nothing in it changes again.
  if (!has(root, "id")) {
    only(root, CONNECTOR_ROOT_KEYS_012, "connector.yaml, which says no id,");
    const files = new Map();
    convertToolManifests(dir, files, notes);
    return { files, notes, settled: true };
  }
  only(root, CONNECTOR_ROOT_KEYS, "connector.yaml");
  rename(root, "name", "title");
  rename(root, "id", "name");
  take(root, "runtime_capability");
  rename(root, "pays", "payment");
  // A protocol's `methods` competed with a skill's methods.
  for (const pair of node(root, "payment")?.items ?? []) if (isMap(pair.value)) rename(pair.value, "methods", "payment_methods");

  for (const pair of node(node(root, "auth") ?? new YAMLMap(), "credentials")?.items ?? []) {
    const kind = pairOf(pair.value, "kind");
    if (kind && plain(kind.value) === "purchase") kind.value = new Scalar("lease");
  }
  const session = node(node(root, "auth") ?? new YAMLMap(), "session");
  if (session !== undefined) renameProcessScopes(node(session, "process"));

  for (const pair of node(root, "operations")?.items ?? []) {
    const where = `operations.${keyOf(pair)}`;
    const operation = pair.value;
    only(operation, OPERATION_KEYS, where);
    const verb = pairOf(operation, "verb");
    if (verb) {
      const to = VERBS[plain(verb.value)];
      if (to === undefined) refuse(`${where}.verb is ${plain(verb.value)}, which the converter doesn't know`);
      verb.value = new Scalar(to);
    }
    const hosted = pairOf(operation, "hosted");
    if (hosted) {
      only(hosted.value, ["provider_scopes"], `${where}.hosted`);
      const scopes = node(hosted.value, "provider_scopes");
      const at = indexOf(operation, "hosted");
      take(operation, "hosted");
      if (scopes !== undefined) insertAt(operation, at, "provider_scopes", scopes);
    }
    convertLease(operation, where);
    const implementation = node(operation, "implementation");
    renameProcessScopes(implementation && node(implementation, "process"));
    const http = implementation && node(implementation, "http");
    const checks = ["preconditions", "readbacks"].flatMap((key) => (http && node(http, key)?.items) ?? []);
    const requests = [...((http && node(http, "requests")?.items) ?? []), ...checks.map((check) => node(check, "request")).filter(isMap)];
    for (const request of requests) {
      // `method` is a skill's method everywhere else in runx, and a check's
      // request is a request like any other.
      rename(request, "method", "http_method");
      const pages = node(request, "pages");
      if (pages === undefined) continue;
      only(pages, PAGE_KEYS, `${where}.implementation.http.requests.pages`);
      const next = new YAMLMap();
      next.flow = true;
      for (const key of ["cursor", "param", "in"]) {
        const value = take(pages, key);
        if (value !== undefined) next.items.push(new Pair(new Scalar(key), value));
      }
      if (next.items.length) pages.items.push(new Pair(new Scalar("next"), next));
    }
  }
  const files = new Map([[file, doc.toString(styleOf(text))]]);
  convertToolManifests(dir, files, notes);
  return { files, notes };
}

// ---- Command line

// A package may hold others beneath it, a workflow's stages or packages it
// incorporates, each a SKILL.md beside a run.yaml, and each converts as a
// package of its own after the one holding it. Fixture packages convert with
// the tests that run them.
function nestedPackages(dir) {
  if (!statSync(dir, { throwIfNoEntry: false })?.isDirectory() || !existsSync(path.join(dir, "run.yaml"))) return [];
  return readdirSync(dir, { recursive: true, withFileTypes: true })
    .filter((entry) => entry.isFile() && entry.name === "run.yaml")
    .map((entry) => path.relative(dir, entry.parentPath))
    .filter((relative) => relative !== "" && !/(^|[\\/])(fixtures|node_modules)([\\/]|$)/.test(relative))
    .filter((relative) => existsSync(path.join(dir, relative, "SKILL.md")))
    .sort()
    .map((relative) => path.join(dir, relative));
}

function main(argv) {
  const write = argv.includes("--write");
  const dirs = argv.filter((arg) => arg !== "--write").flatMap((dir) => [dir, ...nestedPackages(dir)]);
  if (dirs.length === 0) {
    process.stderr.write("usage: convert.mjs [--write] <package-or-connector-dir | tool manifest.json>...\n");
    return 2;
  }
  let refused = 0;
  for (const dir of dirs) {
    try {
      // A path that holds neither file, such as a namespace folder or a stray
      // match of a glob, is refused by name, and the rest still convert.
      const stat = statSync(dir, { throwIfNoEntry: false });
      if (stat === undefined) refuse("doesn't exist");
      // A workspace's own tool, outside any package, converts by its manifest's path.
      if (stat.isFile() && path.basename(dir) === "manifest.json") {
        const text = readFileSync(dir, "utf8");
        const notes = [];
        const next = convertToolManifest(text, path.basename(dir), notes);
        const changed = next !== undefined && next !== text;
        if (write && changed) writeFileSync(dir, next);
        process.stdout.write(`converted ${dir}: tool manifest${changed ? "" : ", already in the 0.12 shape"}${write ? "" : " (dry run)"}\n`);
        for (const note of notes) process.stdout.write(`  note: ${note}\n`);
        continue;
      }
      if (!stat.isDirectory()) refuse("is not a directory");
      if (!existsSync(path.join(dir, "connector.yaml")) && !existsSync(path.join(dir, "run.yaml"))) {
        refuse("holds neither a run.yaml nor a connector.yaml, so it's not a package or a connector");
      }
      const dry = write ? "" : " (dry run)";
      const settled = (files) => `already in the 0.12 shape, ${files.size} files changed${dry}`;
      if (existsSync(path.join(dir, "connector.yaml"))) {
        const { files, notes, settled: was } = convertConnector(dir);
        if (write) for (const [file, content] of files) writeFileSync(file, content);
        process.stdout.write(`converted ${dir}: connector${was ? `, ${settled(files)}` : dry}\n`);
        for (const note of notes) process.stdout.write(`  note: ${note}\n`);
        continue;
      }
      const { files, notes, tests, graphs, settled: was } = convertPackage(dir);
      if (write) {
        for (const [file, content] of files) {
          if (content === null) rmSync(file);
          else {
            mkdirSync(path.dirname(file), { recursive: true });
            writeFileSync(file, content);
          }
        }
        const support = path.join(dir, "fixtures", "support");
        if (existsSync(support) && readdirSync(support).length === 0) rmSync(support, { recursive: true });
      }
      process.stdout.write(`converted ${dir}: ${was ? `${tests} tests, ${settled(files)}` : `${tests} tests, ${graphs} fixture packages${dry}`}\n`);
      for (const note of notes) process.stdout.write(`  note: ${note}\n`);
    } catch (error) {
      if (!(error instanceof Refusal)) throw error;
      refused += 1;
      process.stdout.write(`refused ${dir}: ${error.message}\n`);
    }
  }
  return refused === 0 ? 0 : 1;
}

process.exitCode = main(process.argv.slice(2));
