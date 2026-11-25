import { branchOf, visibleSchema, type Schema } from "./schema.js";

const prefix = (scope: string) => `runx.draft.${encodeURIComponent(scope)}.`;
const keyOf = (scope: string, identity: unknown) => prefix(scope) + JSON.stringify(identity);

/** Browser-only edits and opaque authorization references. The host is authoritative for saved setup. */
export function readDraft<T>(scope: string, identity: unknown): T | undefined {
  try {
    const stored = localStorage.getItem(keyOf(scope, identity));
    return stored ? JSON.parse(stored) as T : undefined;
  } catch { return undefined; }
}

export function writeDraft<T>(scope: string, identity: unknown, value: T | undefined): boolean {
  try {
    const key = keyOf(scope, identity);
    if (value === undefined) localStorage.removeItem(key);
    else localStorage.setItem(key, JSON.stringify(value));
    return true;
  } catch { return false; }
}

/** Forget browser setup state when the operator unlinks this app. */
export function forgetDrafts(scope: string, identity?: readonly unknown[]) {
  try {
    const namespace = identity ? keyOf(scope, identity).slice(0, -1) + "," : prefix(scope);
    for (const key of Object.keys(localStorage)) if (key.startsWith(namespace)) localStorage.removeItem(key);
  } catch { /* Storage can be disabled. */ }
}

/** Forget a removed loop's setup and edit drafts, so a later loop of its name starts from none of them. */
export function forgetLoopDrafts(scope: string, workspace: string, loop: string) {
  forgetDrafts(scope, ["setup", workspace, loop]);
  forgetDrafts(scope, ["loop-edit", workspace, loop]);
}

/** Keep declared, editable fields, including invalid values a person still needs to fix. */
export function draftValue(schema: Schema | undefined, value: unknown): unknown {
  if (!schema || schema.writeOnly || schema.format === "password") return undefined;
  const branch = branchOf(schema, value);
  if (branch) return draftValue(branch, value);
  if (Array.isArray(value)) return schema.items ? value.map((item) => draftValue(schema.items, item)).filter((item) => item !== undefined) : undefined;
  if (value !== null && typeof value === "object") {
    const fields = visibleSchema(schema, value).properties ?? {};
    return Object.fromEntries(Object.entries(value).flatMap(([name, item]) => {
      const field = Object.hasOwn(fields, name) ? fields[name] : undefined;
      const kept = draftValue(field, item);
      return kept === undefined ? [] : [[name, kept]];
    }));
  }
  return value;
}
