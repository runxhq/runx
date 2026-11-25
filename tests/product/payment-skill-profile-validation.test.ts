import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { readFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";

import { describe, expect, it } from "vitest";

import { resolveNativeRunxBinary, validateMethodManifestYaml } from "../../scripts/lib/native-parser.mjs";

type Slots = Record<string, { readonly from?: readonly string[] }>;

/**
 * Whether a step on a connector slot is read back: every connector the slot
 * may choose declares the operation a write its readbacks confirm, never one
 * only acknowledged, and an HTTP one names the reads it confirms it by.
 */
function slotReadsBack(slots: Slots | undefined, operation: string): boolean {
  const split = operation.indexOf("/");
  const choices = split < 0 ? undefined : slots?.[operation.slice(0, split)]?.from;
  if (!choices?.length) return false;
  const name = operation.slice(split + 1);
  const home = mkdtempSync(path.join(os.tmpdir(), "runx-payment-slot-"));
  try {
    return choices.every((connector) => {
      const inspected = JSON.parse(execFileSync(
        resolveNativeRunxBinary(),
        ["connector", "inspect", connector, "--json"],
        { encoding: "utf8", env: { ...process.env, RUNX_HOME: home } },
      )) as {
        readonly connector?: {
          readonly operations?: Record<string, {
            readonly verb?: string;
            readonly guarantees?: { readonly readback?: string };
            readonly implementation?: { readonly http?: { readonly readbacks?: readonly unknown[] } };
          }>;
        };
      };
      const declared = inspected.connector?.operations?.[name];
      const http = declared?.implementation?.http;
      return declared?.verb === "write"
        && declared.guarantees?.readback !== "unavailable"
        && (http === undefined || (http.readbacks?.length ?? 0) > 0);
    });
  } finally {
    rmSync(home, { recursive: true, force: true });
  }
}

const hostedPaymentSkills = [
  "charge",
  "pay",
  "refund",
  "invoice-pay",
] as const;

const localPaymentSimulators = ["mock-charge", "mock-pay", "mock-refund"] as const;

describe("payment ownership boundary", () => {
  it("keeps the private payment runtime out of OSS", async () => {
    expect(existsSync(path.resolve("crates/runx-pay"))).toBe(false);

    const runtime = await readFile(path.resolve("crates/runx-cli/src/runtime.rs"), "utf8");
    expect(runtime).not.toMatch(/PaymentEffect|PaymentFinality|EffectState|runx_pay/);
  });

  it("keeps real payment effects behind hosted provider contracts", async () => {
    for (const skill of hostedPaymentSkills) {
      const source = await readFile(path.resolve("skills", skill, "run.yaml"), "utf8");
      const manifest = validateMethodManifestYaml({ skill, yaml: source }).raw.document as {
        readonly connectors?: Slots;
        readonly methods: Record<string, {
          readonly steps: readonly {
            readonly tool?: string | { readonly module?: string; readonly command?: string };
            readonly operation?: string | Record<string, unknown>;
            readonly idempotency_key?: unknown;
            readonly approval?: unknown;
            readonly result?: { readonly equals?: unknown };
          }[];
        }>;
      };

      expect(Object.keys(manifest.methods).length, `${skill} methods`).toBeGreaterThan(0);
      let approved = 0;
      let readbacks = 0;
      for (const [name, method] of Object.entries(manifest.methods)) {
        for (const step of method.steps) {
          // Pure preparation/readback computation can accompany provider calls.
          // It must use the isolated worker lane, never a host process.
          if (typeof step.tool === "object") {
            expect(step.tool.command, `${skill}/${name} local computation`).toBeUndefined();
            expect(step.tool.module, `${skill}/${name} local computation`).toBeTypeOf("string");
          }
          if (!step.operation) continue;
          // The payment itself is approved as the exact act and carries its
          // retry identity; its readback states what it must read back, in
          // the step, or on a slot in each connector the slot may choose. The
          // kernel refuses a write without a key and a read with an approval.
          if (step.approval !== undefined) {
            approved += 1;
            expect(step.idempotency_key, `${skill}/${name} retry identity`).toBeTypeOf("string");
            expect(step.approval, `${skill}/${name} exact-act approval`).toMatchObject({
              type: expect.any(String), reason: expect.any(String),
            });
          }
          if (
            step.result?.equals !== undefined
            || (typeof step.operation === "string" && slotReadsBack(manifest.connectors, step.operation))
          ) readbacks += 1;
        }
      }
      if (skill === "invoice-pay") {
        // It checks the invoice, then pays it through `pay`.
        expect(source, `${skill} pays through pay`).toContain("skill: ../pay");
      } else {
        expect(approved, `${skill} approved hosted mutation`).toBeGreaterThan(0);
        expect(readbacks, `${skill} hosted readback`).toBeGreaterThan(0);
      }
      expect(source, `${skill} retired native planner`).not.toMatch(/tool: payment\.(?:quote|reserve|fulfill|recover|charge_|refund_plan|invoice_plan)/);
    }
  });

  it("keeps deterministic mocks local, explicit, and incapable of moving money", async () => {
    for (const skill of localPaymentSimulators) {
      const profile = await readFile(path.resolve("fixtures/skills", skill, "run.yaml"), "utf8");
      const implementation = await readFile(path.resolve("fixtures/skills", skill, `${skill}.mjs`), "utf8");
      const manifest = validateMethodManifestYaml({ skill, yaml: profile }).raw.document as {
        readonly visibility?: string;
      };

      expect(manifest.visibility, `${skill} visibility`).toBe("internal");
      expect(profile, `${skill} local JavaScript`).toMatch(/tool: \{ ?module: /);
      expect(profile, `${skill} provider access`).not.toMatch(/provider\.(?:mutate|read)/);
      expect(implementation, `${skill} simulated result`).toContain('status: "simulated"');
      expect(implementation, `${skill} no money movement`).toContain("money_moved: false");
    }
  });
});
