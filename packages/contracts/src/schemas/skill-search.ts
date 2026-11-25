import { generatedDefinition, validateContractSchema } from "../internal.js";
import type { SkillHitMethodContract } from "../generated/contract-types.js";

/** One method of a skill, as a model chooses it from an index. */
export const skillHitMethodSchema = generatedDefinition<SkillHitMethodContract>("SkillHitMethod");

/** Each method of a skill, as the native packager reports them and a registry keeps them. */
export function validateSkillHitMethods(value: unknown, label = "methods"): readonly SkillHitMethodContract[] {
  if (!Array.isArray(value)) throw new Error(`${label} must be an array.`);
  return value.map((method, index) => validateContractSchema(skillHitMethodSchema, method, `${label}[${index}]`));
}
