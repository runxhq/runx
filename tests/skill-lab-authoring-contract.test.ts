import { readdir, readFile } from "node:fs/promises";
import path from "node:path";
import { describe, expect, it } from "vitest";

import { validateSkillChangeDraftContract } from "@runxhq/contracts";
import {
  validateTestFixtureYamlBatch,
  validateMethodManifestYaml,
} from "../scripts/lib/native-parser.mjs";

const root = process.cwd();
const canonicalPackets = [
  ["skill-change-draft.schema.json", "runx.skill.change_draft.v1"],
  ["skill-change-bundle.schema.json", "runx.skill.change_bundle.v1"],
  ["skill-validation-result.schema.json", "runx.skill.validation_result.v1"],
  ["skill-apply-result.schema.json", "runx.skill.apply_result.v1"],
] as const;

describe("Skill Lab authoring ownership", () => {
  it("retains source and contracts for a root package as for a nested one", async () => {
    const { sources } = await import("../skills/skill-lab/repair.mjs");
    const contents = "minimum_runx: 0.12.0\nmethods: {}\n";
    for (const target_dir of [".", "skills/demo"]) {
      const path = target_dir === "." ? "run.yaml" : `${target_dir}/run.yaml`;
      const methods = [{name: "digest", input_schema: {type: "object"}, output_schema: {type: "object"}}];
      const examples = [{path: "tests/digest.yaml", case: {name: "digest", method: "digest"}}];
      const brief = {target_dir, target_files: [{path, bytes: Buffer.byteLength(contents)}], target: {methods}, examples};
      const { source } = await sources({
        read: async (value: unknown) => value,
        skill: async (skill: string) => {
          expect(skill).toBe(".#select-repair-source");
          return {selection: {basis: "The digest method is the source.", methods: ["digest"], paths: [path]}};
        },
        tool: async (tool: string, input: {paths: string[]}) => {
          expect(tool).toBe("fs.read_bundle");
          expect(input.paths).toEqual([path]);
          return {file_read_bundle: {files: [{path, contents, truncated: false}]}};
        },
      }, {brief, evidence: null, objective: "Repair the digest method.", cause: "Its output misses a field."});
      expect(source.files).toEqual([{path, lines: "1: minimum_runx: 0.12.0\n2: methods: {}\n"}]);
      expect(source.methods).toEqual(methods);
      expect(source.examples).toEqual(examples);
      expect(source.paths).toEqual([path]);
    }
  });

  it("publishes every Rust-owned closed contract as one core packet", async () => {
    for (const [schemaFile, packetId] of canonicalPackets) {
      const canonical = await json(path.join(root, "schemas", schemaFile));
      assertClosedObjects(canonical, schemaFile);
      expect(canonical["x-runx-packet"]).toBe(true);
      expect(canonical["x-runx-schema"]).toBe(packetId);
    }
  });

  it("rejects unknown fields in a draft", () => {
    const draft = changeDraft();
    expect(() => validateSkillChangeDraftContract(draft)).not.toThrow();
    draft.writes[0]!.mode = "executable";
    expect(() => validateSkillChangeDraftContract(draft)).toThrow(/writes/);
  });

  it("reads selected source before authoring and binds and checks natively", async () => {
    const profile = validateMethodManifestYaml({
      skill: "skill-lab",
      yaml: await readFile(path.join(root, "skills/skill-lab/run.yaml"), "utf8"),
    }).raw.document as Record<string, any>;
    const methods = profile.methods;
    expect(stepIds(methods.design)).toEqual(["inspect", "author", "bind", "check"]);
    const repair = methods.draft;
    const authorSteps = (repair.steps as Array<Record<string, any>>)
      .filter((candidate) => candidate.agent)
      .map((candidate) => candidate.id);
    expect(authorSteps).toEqual(["author", "recorded-author"]);
    expect(step(repair, "source").calls.skills).toEqual([".#select-repair-source"]);
    expect(step(repair, "author").inputs.source).toBe("$steps.source.source");
    expect(step(methods.improve, "bind").inputs.reproduction).toBe("$steps.draft.reproduction");
    expect(step(repair, "author").inputs.failure.reproduction).toBe("$input.test_output");
    expect(step(methods.improve, "bind").tool).toBe("runx.skill.bind");
    expect(step(methods.improve, "bind").inputs.change_draft).toBe("$steps.draft.change_draft");
    expect(step(repair, "draft").outputs.change_draft.packet).toBe("runx.skill.change_draft.v1");
    expect(step(repair, "author").calls).toBeUndefined();
    expect(stepIds(repair)).toEqual(["inspect", "source", "author", "draft", "recorded-author", "recorded-draft"]);
    expect(stepIds(methods.improve)).toEqual(["draft", "bind", "apply"]);
    for (const methodName of ["build", "test"]) {
      expect(stepIds(methods[methodName])).toEqual(["inspect", "author", "bind", "apply"]);
    }
    for (const methodName of ["design", "build", "test"]) {
      const method = methods[methodName];
      expect(step(method, "bind").tool).toBe("runx.skill.bind");
      expect(step(method, "author").outputs.change_draft.packet).toBe("runx.skill.change_draft.v1");
    }
    expect(step(methods.design, "check").tool).toBe("runx.skill.apply");
    expect(step(methods.design, "check").inputs.mode).toBe("design");

    const testRoot = path.join(root, "skills/skill-lab/tests");
    const testFiles = (await readdir(testRoot)).filter((entry) => entry.endsWith(".yaml"));
    const tests = validateTestFixtureYamlBatch(
      await Promise.all(testFiles.map((file) => readFile(path.join(testRoot, file), "utf8"))),
    ) as Array<Record<string, any>>;
    expect(tests.length).toBeGreaterThan(0);
    for (const fixture of tests) {
      const answers = fixture.host?.answers ?? {};
      // A test refused before any turn answers none.
      if (Object.keys(answers).length === 0) continue;
      // One turn authors: it decides and writes, and never states a digest.
      expect(Object.keys(answers)).toEqual(["author"]);
      const draft = answers["author"].change_draft ?? answers["author"];
      expect(draft).toHaveProperty("decision");
      expect(draft).not.toHaveProperty("base_digest");
    }
  });

  it("preserves the substantive operator manual", async () => {
    const manual = (await readFile(path.join(root, "skills/skill-lab/SKILL.md"), "utf8"))
      .replace(/\s+/g, " ");
    for (const meaning of [
      "## Authoring rules",
      "## Agent task: skill-lab-author",
      "cold-operator trial",
      "bind the change to the inspected package",
      "A change to a package keeps its name",
      "Every agent turn the change writes reads the person's memory",
      "Invalid staged packages stop before the target package is touched",
    ]) {
      expect(manual).toContain(meaning);
    }
    const repair = manual.split("## Agent task: skill-lab-repair ")[1]
      ?.split("## Agent task: skill-lab-author")[0];
    expect(repair).toContain("source.methods");
    expect(repair).not.toContain("cold-operator trial");
  });
});

function stepIds(method: Record<string, any>): string[] {
  return method.steps.map((value: Record<string, any>) => value.id);
}

function step(method: Record<string, any>, id: string): Record<string, any> {
  return method.steps.find((value: Record<string, any>) => value.id === id);
}

async function json(file: string): Promise<Record<string, any>> {
  return JSON.parse(await readFile(file, "utf8")) as Record<string, any>;
}

function assertClosedObjects(value: unknown, location: string): void {
  if (Array.isArray(value)) {
    value.forEach((child, index) => assertClosedObjects(child, `${location}[${index}]`));
    return;
  }
  if (!value || typeof value !== "object") return;
  const record = value as Record<string, unknown>;
  if (record.type === "object") {
    expect(record.additionalProperties, location).toBe(false);
  }
  Object.entries(record).forEach(([key, child]) => assertClosedObjects(child, `${location}.${key}`));
}

function changeDraft(): Record<string, any> {
  return {
    schema: "runx.skill.change_draft.v1",
    decision: "write",
    summary: "Create the package.",
    writes: [{ path: "skills/demo/SKILL.md", contents: "---\nname: demo\n---\n" }],
    deletes: [],
  };
}
