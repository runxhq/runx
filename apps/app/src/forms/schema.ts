/* The JSON Schema runx's commands take (each tool's inputSchema), as forms
   read it: what a field is, what it may hold, and, when it holds something
   else, why, said for that one field. One validator, for every form. */

import { Validator, type OutputUnit, type Schema as JsonSchema } from "@cfworker/json-schema";

export type Schema = {
  readonly type?: "string" | "number" | "integer" | "boolean" | "array" | "object";
  readonly title?: string;
  readonly description?: string;
  /** What to say when a value breaks this schema's rule, as ajv-errors names it. */
  readonly errorMessage?: string;
  readonly properties?: Readonly<Record<string, Schema>>;
  readonly required?: readonly string[];
  readonly additionalProperties?: boolean | Schema;
  readonly items?: Schema;
  readonly oneOf?: readonly Schema[];
  readonly anyOf?: readonly Schema[];
  readonly allOf?: readonly Schema[];
  readonly dependentRequired?: Readonly<Record<string, readonly string[]>>;
  readonly dependentSchemas?: Readonly<Record<string, Schema | boolean>>;
  readonly not?: Schema;
  readonly if?: Schema;
  readonly then?: Schema;
  readonly else?: Schema;
  readonly enum?: readonly unknown[];
  readonly const?: unknown;
  readonly pattern?: string;
  readonly format?: string;
  readonly writeOnly?: boolean;
  readonly minLength?: number;
  readonly maxLength?: number;
  readonly minimum?: number;
  readonly maximum?: number;
  readonly minItems?: number;
  readonly maxItems?: number;
  readonly minProperties?: number;
  readonly maxProperties?: number;
  readonly uniqueItems?: boolean;
  readonly default?: unknown;
  readonly "x-runx-profile"?: string;
};

/** Why a value breaks its schema, by the JSON pointer of the field that holds it. */
export type Errors = ReadonlyMap<string, string>;

const validators = new WeakMap<Schema, Validator>();
function validate(schema: Schema, value: unknown) {
  if (value === undefined) return undefined;
  try {
    let validator = validators.get(schema);
    if (!validator) {
      validator = new Validator(structuredClone(schema) as JsonSchema, "2020-12", false);
      validators.set(schema, validator);
    }
    return validator.validate(value);
  } catch {
    // A standalone form can lack a referenced schema. Native admission still
    // validates the submission against the package's complete contract.
    return undefined;
  }
}

export const pointerPart = (key: string) => key.replaceAll("~", "~0").replaceAll("/", "~1");
export const pointerParts = (pointer: string) => pointer.split("/").slice(1).map((part) => part.replaceAll("~1", "/").replaceAll("~0", "~"));

/** Fields and labels contributed by the active constraints. Validation still uses the original schema. */
export function visibleSchema(schema: Schema, value: unknown): Schema {
  const condition = schema.if && validate(schema.if, value);
  const active = condition && (condition.valid ? schema.then : schema.else);
  const has = (field: string) => value && typeof value === "object" && Object.hasOwn(value, field);
  const required = Object.entries(schema.dependentRequired ?? {}).flatMap(([field, fields]) => has(field) ? fields : []);
  const dependencies = Object.entries(schema.dependentSchemas ?? {}).flatMap(([field, part]) =>
    typeof part === "object" && has(field) ? [part] : []);
  const base = required.length ? { ...schema, required: [...new Set([...(schema.required ?? []), ...required])] } : schema;
  return [...(schema.allOf ?? []), ...dependencies, ...(active ? [active] : [])].reduce((base, layer) => {
    const next = visibleSchema(layer, value);
    return { ...base, type: base.type ?? next.type, properties: { ...base.properties, ...next.properties }, required: [...new Set([...(base.required ?? []), ...(next.required ?? [])])] };
  }, base);
}

/** The schema at a pointer inside another, following properties, items and the branch a value takes. */
export function at(schema: Schema, pointer: string, value?: unknown): Schema | undefined {
  let here: Schema | undefined = schema, held = value;
  for (const part of pointerParts(pointer)) {
    if (!here) return undefined;
    if (here.oneOf) here = branchOf(here, held) ?? here.oneOf[0];
    here = visibleSchema(here, held);
    held = held && typeof held === "object" ? (held as Record<string, unknown>)[part] : undefined;
    here = here.type === "array" || here.items ? here.items : here.properties?.[part] ?? (typeof here.additionalProperties === "object" ? here.additionalProperties : undefined);
  }
  const offeredChoices = here?.oneOf?.every((option) => option.const !== undefined);
  return here ? visibleSchema(offeredChoices ? here : branchOf(here, held) ?? here, held) : undefined;
}

/** Which of a oneOf's branches a value takes: the one whose required fields it holds, else the first it fits. */
export function branchOf(schema: Schema, value: unknown): Schema | undefined {
  if (!schema.oneOf) return undefined;
  const valid = schema.oneOf.find((branch) => validate(branch, value)?.valid);
  if (valid || !value || typeof value !== "object") return valid;
  // When editing an incomplete object, favor the branch with the most
  // required fields already present.
  let best: Schema | undefined;
  let most = 0;
  for (const branch of schema.oneOf) {
    const matches = branch.required?.filter((key) => Object.hasOwn(value, key)).length ?? 0;
    if (matches > most) {
      best = branch;
      most = matches;
    }
  }
  return best;
}

/** A field's name as a person reads it: its title, else its key. */
export const titleOf = (schema: Schema | undefined, key: string) => schema?.title ?? key.replace(/_/g, " ").replace(/^./, (c) => c.toUpperCase());

const summaries = new Set(["properties", "items", "allOf", "if", "dependentSchemas"]);
const types: Readonly<Record<string, string>> = {
  string: "text", integer: "a whole number", number: "a number", boolean: "yes or no",
  array: "a list", object: "a set of fields",
};
const formats: Readonly<Record<string, string>> = {
  email: "an email address", time: "a time of day, HH:MM", uri: "an address, such as https://example.com",
  date: "a calendar date", "date-time": "a date and time with a time zone",
};

function nodeAt(root: unknown, pointer: string): unknown {
  return pointerParts(pointer).reduce<unknown>((node, key) =>
    node && typeof node === "object" && Object.hasOwn(node, key) ? (node as Record<string, unknown>)[key] : undefined, root);
}

function message(error: OutputUnit, field: Schema | undefined, name: string): string {
  if (field?.errorMessage) return field.errorMessage;
  switch (error.keyword) {
    case "required": case "dependentRequired": return name + " is needed";
    case "type": return field?.type ? name + " is " + types[field.type] : error.error;
    case "pattern": return name + " doesn't match the required format";
    case "format": return field?.format && formats[field.format] ? name + " must be " + formats[field.format] : error.error;
    case "enum": return field?.enum ? name + " is one of " + field.enum.map(String).join(", ") : error.error;
    case "minLength": return field?.minLength === undefined ? error.error : field.minLength === 1 ? name + " is needed" : name + " takes at least " + field.minLength + " characters";
    case "maxLength": return field?.maxLength === undefined ? error.error : name + " takes at most " + field.maxLength + " characters";
    case "minimum": return field?.minimum === undefined ? error.error : name + " is at least " + field.minimum;
    case "maximum": return field?.maximum === undefined ? error.error : name + " is at most " + field.maximum;
    case "minItems": return field?.minItems === undefined ? error.error : field.minItems === 1 ? name + " is needed" : name + " needs at least " + field.minItems + " items";
    case "maxItems": return field?.maxItems === undefined ? error.error : name + " takes at most " + field.maxItems + " items";
    case "uniqueItems": return name + " contains a duplicate";
    case "additionalProperties": return name + " is not available here";
    case "not": return "This combination is excluded";
    default: return error.error;
  }
}

/** Validate the full input, then put actionable messages on the corresponding controls. */
export function problems(schema: Schema, value: unknown): Map<string, string> {
  const out = new Map<string, string>();
  if (value === undefined) return out;
  const result = validate(schema, value);
  if (!result || result.valid) return out;
  const branches: { path: string; instance: string; selected: string }[] = [];
  for (const error of result.errors) {
    if (error.keyword !== "oneOf") continue;
    const path = error.keywordLocation.slice(1);
    const instance = error.instanceLocation.slice(1);
    const parent = nodeAt(schema, path.slice(0, -"/oneOf".length)) as Schema | undefined;
    const held = nodeAt(value, instance);
    const options = parent?.oneOf;
    if (!parent || !options || options.some((option) => validate(option, held)?.valid)) continue;
    const selected = branchOf(parent, held);
    if (selected) branches.push({ path, instance, selected: path + "/" + options.indexOf(selected) });
  }
  for (const error of result.errors) {
    const keyword = error.keywordLocation.slice(1);
    let pointer = error.instanceLocation.slice(1);
    if (summaries.has(error.keyword) || error.keyword === "false" && error.keywordLocation === error.instanceLocation) continue;
    if (branches.some(({ path, instance, selected }) =>
      (pointer === instance || pointer.startsWith(instance + "/")) &&
      (keyword === path || keyword.startsWith(path + "/") && !keyword.startsWith(selected + "/")))) continue;
    if (error.keyword === "required" || error.keyword === "dependentRequired" || error.keyword === "additionalProperties") {
      const key = error.error.match(/"([^"]*)"/g)?.at(-1);
      if (key) pointer += "/" + pointerPart(key.slice(1, -1));
    }
    if (out.has(pointer)) continue;
    const field = at(schema, pointer, value);
    const parts = pointerParts(pointer);
    const named = parts.findLast((part) => !/^\d+$/.test(part));
    const label = field?.title ?? (named ? titleOf(undefined, named) : "This");
    out.set(pointer, message(error, field, label));
  }
  if (!out.size && result.errors[0]) out.set(result.errors[0].instanceLocation.slice(1), result.errors[0].error);
  return out;
}
