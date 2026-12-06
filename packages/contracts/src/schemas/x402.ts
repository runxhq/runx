import { generatedSchema, validatePrecompiledContract } from "../internal.js";
// Compiled when the package is built, never at runtime: Cloudflare Workers refuse to compile code
// inside a request, and a merchant checks these there.
import validateRunxX402PurchaseExtensionInfo from "../generated/runx-x402-purchase-extension-v1-validator.js";
import validateX402PaymentPayload from "../generated/x402-v2-payment-payload-validator.js";
import validateX402PaymentRequired from "../generated/x402-v2-payment-required-validator.js";
import validateX402PaymentRequirements from "../generated/x402-v2-payment-requirements-validator.js";
import validateX402ResourceInfo from "../generated/x402-v2-resource-info-validator.js";
import validateX402SettleResponse from "../generated/x402-v2-settle-response-validator.js";
import type {
  RunxX402PurchaseExtensionInfoContract,
  X402PaymentPayloadContract,
  X402PaymentRequiredContract,
  X402PaymentRequirementsContract,
  X402ResourceInfoContract,
  X402SettleResponseContract,
} from "../generated/contract-types.js";

/** The info an x402 discovery declares for one offer. */
export type RunxX402DiscoveryExtensionInfoContract = Extract<
  RunxX402PurchaseExtensionInfoContract,
  { readonly purpose: "discovery" }
>;

/**
 * The standard x402 extension declaration carrying runx-owned strict info.
 * The TS presentation assembles it; its `info` is the Rust-owned contract.
 */
export type RunxX402PurchaseExtensionContract = {
  readonly info: RunxX402PurchaseExtensionInfoContract;
  readonly schema: Readonly<Record<string, unknown>>;
};

export const X402_SCHEMA_IDS = {
  resourceInfo: "https://schemas.runx.ai/external/x402/v2/resource-info.schema.json",
  paymentRequirements: "https://schemas.runx.ai/external/x402/v2/payment-requirements.schema.json",
  paymentRequired: "https://schemas.runx.ai/external/x402/v2/payment-required.schema.json",
  paymentPayload: "https://schemas.runx.ai/external/x402/v2/payment-payload.schema.json",
  settleResponse: "https://schemas.runx.ai/external/x402/v2/settle-response.schema.json",
  runxPurchaseExtension: "https://schemas.runx.ai/runx/x402/purchase-extension/v1.json",
} as const;

export const x402ResourceInfoV2Schema =
  generatedSchema<X402ResourceInfoContract>("x402-v2-resource-info.schema.json");
export const x402PaymentRequirementsV2Schema =
  generatedSchema<X402PaymentRequirementsContract>("x402-v2-payment-requirements.schema.json");
export const x402PaymentRequiredV2Schema =
  generatedSchema<X402PaymentRequiredContract>("x402-v2-payment-required.schema.json");
export const x402PaymentPayloadV2Schema =
  generatedSchema<X402PaymentPayloadContract>("x402-v2-payment-payload.schema.json");
export const x402SettleResponseV2Schema =
  generatedSchema<X402SettleResponseContract>("x402-v2-settle-response.schema.json");
export const runxX402PurchaseExtensionInfoV1Schema =
  generatedSchema<RunxX402PurchaseExtensionInfoContract>("runx-x402-purchase-extension-v1.schema.json");

export function validateX402ResourceInfoContract(value: unknown, label = "x402.resource") {
  return validatePrecompiledContract(x402ResourceInfoV2Schema, value, label, validateX402ResourceInfo);
}

export function validateX402PaymentRequirementsContract(
  value: unknown,
  label = "x402.paymentRequirements",
) {
  return validatePrecompiledContract(x402PaymentRequirementsV2Schema, value, label, validateX402PaymentRequirements);
}

export function validateX402PaymentRequiredContract(value: unknown, label = "x402.paymentRequired") {
  return validatePrecompiledContract(x402PaymentRequiredV2Schema, value, label, validateX402PaymentRequired);
}

export function validateX402PaymentPayloadContract(value: unknown, label = "x402.paymentPayload") {
  return validatePrecompiledContract(x402PaymentPayloadV2Schema, value, label, validateX402PaymentPayload);
}

export function validateX402SettleResponseContract(value: unknown, label = "x402.settleResponse") {
  return validatePrecompiledContract(x402SettleResponseV2Schema, value, label, validateX402SettleResponse);
}

export function validateRunxX402PurchaseExtensionInfoContract(
  value: unknown,
  label = "runx.purchase.info",
) {
  return validatePrecompiledContract(runxX402PurchaseExtensionInfoV1Schema, value, label, validateRunxX402PurchaseExtensionInfo);
}
