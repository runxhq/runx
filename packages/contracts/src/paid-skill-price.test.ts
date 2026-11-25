import { readFileSync } from "node:fs";

import { describe, expect, it } from "vitest";

import {
  PaidSkillPriceError,
  paidSkillPriceAmount,
  paidSkillPricedArtifactRef,
  paidSkillPriceProblem,
  paidSkillRequiredLeaseProblem,
} from "./paid-skill-price.js";
import type { JsonValue, PaidSkillPriceContract } from "./generated/contract-types.js";
import { paidSkillListingV1Schema } from "./schemas/purchase.js";
import { validateContractSchema } from "./internal.js";

type Expected = { readonly amount_minor?: number; readonly error?: string };

interface PriceVector {
  readonly name: string;
  readonly expectation: "valid" | "invalid";
  readonly price: PaidSkillPriceContract;
  readonly calls?: readonly {
    readonly name: string;
    readonly inputs: Readonly<Record<string, unknown>>;
    readonly artifact_size_bytes?: number;
    readonly expected: Expected;
    readonly priced_artifact_ref: string | null;
  }[];
}

const vectors = JSON.parse(readFileSync(
  new URL("../../../fixtures/contracts/paid-skill-price/paid-skill-price-v1.vectors.json", import.meta.url),
  "utf8",
)) as { readonly prices: readonly PriceVector[] };

/** A price is valid when its schema and its own invariants both accept it, as in Rust. */
function priceIsValid(price: PaidSkillPriceContract): boolean {
  const offer = {
    offer_version: {
      offer_id: "acme/skill#run",
      version: "1",
      profile_digest: `sha256:${"a".repeat(64)}`,
      input_schema_digest: `sha256:${"b".repeat(64)}`,
      output_schema_digest: `sha256:${"c".repeat(64)}`,
    },
    price,
    currency: "USD",
    accepts: ["x402"],
  };
  try {
    validateContractSchema(paidSkillListingV1Schema, {
      skill_id: "acme/skill",
      version: "1",
      skill_digest: `sha256:${"a".repeat(64)}`,
      profile_digest: `sha256:${"b".repeat(64)}`,
      bundle_digest: `sha256:${"c".repeat(64)}`,
      seller_ref: { type: "principal", uri: "runx:principal:acme" },
      offers: { run: offer },
    }, "listing");
  } catch {
    return false;
  }
  return paidSkillPriceProblem(price) === undefined;
}

function priced(vector: NonNullable<PriceVector["calls"]>[number], price: PaidSkillPriceContract): Expected {
  try {
    return { amount_minor: paidSkillPriceAmount(price, vector.inputs, vector.artifact_size_bytes) };
  } catch (error) {
    if (error instanceof PaidSkillPriceError) return { error: error.code };
    throw error;
  }
}

describe("paid skill prices agree with the Rust contract", () => {
  for (const vector of vectors.prices) {
    it(`${vector.name} is ${vector.expectation}`, () => {
      expect(priceIsValid(vector.price)).toBe(vector.expectation === "valid");
      for (const call of vector.calls ?? []) {
        expect(priced(call, vector.price), call.name).toEqual(call.expected);
        expect(paidSkillPricedArtifactRef(vector.price, call.inputs) ?? null, call.name)
          .toEqual(call.priced_artifact_ref);
      }
    });
  }
});

describe("the lease a paid method's buyer holds", () => {
  it("is named by the method's inputs alone", () => {
    const lease = (target: JsonValue) => ({ connector: "ausca/inbox", credential: "lease", target });
    expect(paidSkillRequiredLeaseProblem(lease({ $concat: ["ausca:agent-inbox/", { $argument: "/inbox_id" }] })))
      .toBeUndefined();
    for (const target of [
      "ausca:agent-inbox",
      { $result: "/inbox_id" },
      { $concat: ["ausca:agent-inbox/", { $parameter: "/inbox_id" }] },
      { $concat: [{ $argument: "/inbox_id" }, { $runx: "purchase" }] },
    ]) {
      expect(paidSkillRequiredLeaseProblem(lease(target)), JSON.stringify(target)).toBeDefined();
    }
  });
});
