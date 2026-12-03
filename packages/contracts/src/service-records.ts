/**
 * The service records runx ships, projected from `services/<name>.yaml` by
 * `scripts/generate-service-records.mjs`: each provider's facts, each citing
 * the page it came from. runx.ai's connections read a provider's OAuth facts
 * from here; nothing else writes them.
 */
import type { ServiceRecordContract } from "./generated/contract-types.js";
import { serviceRecords } from "./generated/service-records.js";

/** The record of the service `name`, the namespace its connectors publish under. */
export function serviceRecord(name: string): ServiceRecordContract | undefined {
  return Object.hasOwn(serviceRecords, name) ? serviceRecords[name] : undefined;
}
