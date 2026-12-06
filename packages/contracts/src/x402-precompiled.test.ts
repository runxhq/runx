import { readFileSync } from "node:fs";

import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";

import { type JsonSchema, validateContractSchema } from "./internal.js";
import {
  runxX402PurchaseExtensionInfoV1Schema,
  x402PaymentPayloadV2Schema,
  x402PaymentRequiredV2Schema,
  x402PaymentRequirementsV2Schema,
  x402ResourceInfoV2Schema,
  x402SettleResponseV2Schema,
} from "./index.js";

type Contracts = typeof import("./index.js");

const fixtureRoot = new URL("../../../fixtures/contracts/x402-v2/", import.meta.url);
const read = <T>(file: string): T => JSON.parse(readFileSync(new URL(file, fixtureRoot), "utf8")) as T;

type Validate = (value: unknown, label?: string) => unknown;

// Every x402 contract a merchant checks, by the fixtures' own names for them: its schema, and its
// validator from a copy of the package loaded apart, so nothing compiled here can serve it.
const schemas: Record<string, JsonSchema> = {
  "payment-required": x402PaymentRequiredV2Schema,
  "payment-payload": x402PaymentPayloadV2Schema,
  "settle-response": x402SettleResponseV2Schema,
  runx_purchase_extension: runxX402PurchaseExtensionInfoV1Schema,
  "payment-requirements": x402PaymentRequirementsV2Schema,
  "resource-info": x402ResourceInfoV2Schema,
};
const validators = (fresh: Contracts): Record<string, Validate> => ({
  "payment-required": fresh.validateX402PaymentRequiredContract,
  "payment-payload": fresh.validateX402PaymentPayloadContract,
  "settle-response": fresh.validateX402SettleResponseContract,
  runx_purchase_extension: fresh.validateRunxX402PurchaseExtensionInfoContract,
  "payment-requirements": fresh.validateX402PaymentRequirementsContract,
  "resource-info": fresh.validateX402ResourceInfoContract,
});

// The published vectors, and the requirements and resource a valid 402 carries, each with a value
// its contract refuses.
const { vectors } = read<{ vectors: readonly { file: string; kind: string; expectation: string }[] }>("manifest.json");
const required = read<{ payload: { accepts: readonly unknown[]; resource: unknown } }>("official-payment-required.json").payload;
const cases = [
  ...vectors.map((vector) => ({
    kind: vector.kind,
    value: read<{ payload: unknown }>(vector.file).payload,
    valid: vector.expectation === "valid",
  })),
  { kind: "payment-requirements", value: required.accepts[0], valid: true },
  { kind: "payment-requirements", value: { scheme: "exact" }, valid: false },
  { kind: "resource-info", value: required.resource, valid: true },
  { kind: "resource-info", value: { url: 7 }, valid: false },
];

type Answer = { readonly ok: true } | { readonly ok: false; readonly message: string };

function answer(check: () => unknown): Answer {
  try {
    check();
    return { ok: true };
  } catch (error) {
    return { ok: false, message: error instanceof Error ? error.message : String(error) };
  }
}

function named<T>(table: Record<string, T>, kind: string): T {
  const found = table[kind];
  if (!found) throw new Error(`no x402 contract is named ${kind}`);
  return found;
}

// What a validator compiled at runtime says of each value, read before code generation is refused.
const compiled = cases.map(({ kind, value }) => answer(() => validateContractSchema(named(schemas, kind), value, "x402")));

// As the Workers runtime runs a request: nothing may compile code from strings.
const ownFunction = globalThis.Function;
const refuse = () => {
  throw new EvalError("Code generation from strings disallowed for this context");
};

describe("x402 contracts in a runtime that refuses code generation", () => {
  let fresh: Contracts;
  beforeAll(async () => {
    vi.resetModules();
    fresh = await import("./index.js");
    globalThis.Function = new Proxy(ownFunction, { construct: refuse, apply: refuse });
  });
  afterAll(() => {
    globalThis.Function = ownFunction;
  });

  it("checks every x402 contract without compiling, as a validator compiled at runtime would", () => {
    expect(() => new Function("return 1")).toThrow(EvalError);
    const validate = validators(fresh);
    const precompiled = cases.map(({ kind, value }) => answer(() => named(validate, kind)(value, "x402")));
    expect(precompiled).toEqual(compiled);
    expect(precompiled.map((each) => each.ok)).toEqual(cases.map((each) => each.valid));
    expect(new Set(cases.map((each) => each.kind))).toEqual(new Set(Object.keys(schemas)));
  });

  it("encodes and reads the 402, the signed payment and the settled answer", () => {
    type Required = Parameters<Contracts["encodeX402PaymentRequiredHeader"]>[0];
    type Signed = Parameters<Contracts["encodeX402PaymentSignatureHeader"]>[0];
    type Settled = Parameters<Contracts["encodeX402PaymentResponseHeader"]>[0];
    const challenge = required as unknown as Required;
    const signed = read<{ payload: Signed }>("official-payment-payload.json").payload;
    const settled = read<{ payload: Settled }>("official-settle-success.json").payload;
    expect(fresh.decodeX402PaymentRequiredHeader(fresh.encodeX402PaymentRequiredHeader(challenge))).toEqual(challenge);
    expect(fresh.decodeX402PaymentSignatureHeader(fresh.encodeX402PaymentSignatureHeader(signed))).toEqual(signed);
    expect(fresh.decodeX402PaymentResponseHeader(fresh.encodeX402PaymentResponseHeader(settled))).toEqual(settled);
  });
});
