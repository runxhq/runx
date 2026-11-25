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

  it("reads selected source before authoring, and binds and checks each candidate natively before it is offered", async () => {
    const profile = validateMethodManifestYaml({
      skill: "skill-lab",
      yaml: await readFile(path.join(root, "skills/skill-lab/run.yaml"), "utf8"),
    }).raw.document as Record<string, any>;
    const methods = profile.methods;

    // A design is bound and checked, and writes nothing.
    expect(stepIds(methods.design)).toEqual(["inspect", "author", "bind", "check"]);
    expect(step(methods.design, "author").outputs.change_draft.packet).toBe("runx.skill.change_draft.v1");
    expect(step(methods.design, "bind")).toMatchObject({
      tool: "runx.skill.bind",
      inputs: { mode: "design", change_draft: "$steps.author.change_draft" },
    });
    expect(step(methods.design, "check")).toMatchObject({
      tool: "runx.skill.check",
      inputs: { mode: "design", change_bundle: "$steps.bind.change_bundle" },
    });

    // A repair reads the source it selected before its author turn.
    const repair = methods.draft;
    const authorSteps = (repair.steps as Array<Record<string, any>>)
      .filter((candidate) => candidate.agent)
      .map((candidate) => candidate.id);
    expect(authorSteps).toEqual(["author", "recorded-author"]);
    expect(stepIds(repair)).toEqual(["inspect", "source", "author", "draft", "recorded-author", "recorded-draft"]);
    expect(step(repair, "source").calls.skills).toEqual([".#select-repair-source"]);
    expect(step(repair, "author").inputs.source).toBe("$steps.source.source");
    expect(step(repair, "author").inputs.failure.reproduction).toBe("$input.test_output");
    expect(step(repair, "author").calls).toBeUndefined();
    expect(step(repair, "draft").outputs.change_draft.packet).toBe("runx.skill.change_draft.v1");
    expect(step(methods["author-candidate"], "author").outputs.change_draft.packet).toBe("runx.skill.change_draft.v1");

    // A method that writes offers only a candidate it bound and checked: one
    // script step authors, binds and checks it, and apply takes its bundle.
    for (const [methodName, candidateStep, author, mode] of [
      ["build", "author", ".#author-candidate", "build"],
      ["save", "author", ".#author-candidate", "build"],
      ["test", "author", ".#author-candidate", "test"],
      ["improve", "draft", ".#draft", "improve"],
    ] as const) {
      const method = methods[methodName];
      const candidate = step(method, candidateStep);
      expect(candidate.script, methodName).toEqual({ module: "repair.mjs", export: "checkedCandidate" });
      expect(candidate.calls, methodName).toEqual({ tools: ["runx.skill.bind", "runx.skill.check"], skills: [author] });
      expect(candidate.inputs.mode, methodName).toBe(mode);
      expect(candidate.outputs.change_bundle.packet, methodName).toBe("runx.skill.change_bundle.v1");
      expect(stepIds(method).slice(-2), methodName).toEqual([candidateStep, "apply"]);
      expect(step(method, "apply"), methodName).toMatchObject({
        tool: "runx.skill.apply",
        inputs: { mode, change_bundle: `$steps.${candidateStep}.change_bundle` },
      });
    }

    const testRoot = path.join(root, "skills/skill-lab/tests");
    const testFiles = (await readdir(testRoot)).filter((entry) => entry.endsWith(".yaml"));
    const tests = validateTestFixtureYamlBatch(
      await Promise.all(testFiles.map((file) => readFile(path.join(testRoot, file), "utf8"))),
    ) as Array<Record<string, any>>;
    expect(tests.length).toBeGreaterThan(0);
    for (const fixture of tests) {
      // One turn authors, as its own step or inside a candidate's call
      // (`author/<call>#author`): it decides and writes, and never states a
      // digest. A test refused before any turn answers none.
      for (const [turn, answer] of Object.entries(fixture.host?.answers ?? {}) as Array<[string, Record<string, any>]>) {
        expect(turn, fixture.name).toMatch(/^(?:author|author\/\d+#author)$/u);
        const draft = answer.change_draft ?? answer;
        expect(draft, fixture.name).toHaveProperty("decision");
        expect(draft, fixture.name).not.toHaveProperty("base_digest");
      }
    }
  });

  it("binds and checks an improvement before offering it, and drafts once more with what was rejected", async () => {
    const { checkedCandidate } = await import("../skills/skill-lab/repair.mjs");
    const reproduction = { method: "digest", inputs: { value: "a" } };
    const drafts = [
      { schema: "runx.skill.change_draft.v1", decision: "write", summary: "First." },
      { schema: "runx.skill.change_draft.v1", decision: "write", summary: "Second." },
    ];
    const calls: Array<[string, Record<string, any>]> = [];
    let checks = 0;
    // As improve's step calls it: the draft brings its own authoring context.
    const result = await checkedCandidate({
      read: async (value: unknown) => value,
      skill: async (skill: string, input: Record<string, any>) => {
        calls.push([skill, input]);
        const change_draft = drafts[calls.filter(([name]) => name === ".#draft").length - 1];
        return { change_draft, authoring_context: { target_dir: "skills/demo" }, reproduction };
      },
      tool: async (tool: string, input: Record<string, any>) => {
        calls.push([tool, input]);
        if (tool === "runx.skill.bind") return { change_bundle: { bound: input.change_draft.summary } };
        checks += 1;
        if (checks === 1) throw Object.assign(new Error("a case fails"), { code: "failed" });
        return {};
      },
    }, { mode: "improve", authoring_context: undefined, brief: { target_dir: "skills/demo", evidence: { method: "digest" } } });

    expect(calls.map(([name]) => name)).toEqual([
      ".#draft", "runx.skill.bind", "runx.skill.check",
      ".#draft", "runx.skill.bind", "runx.skill.check",
    ]);
    // Bound to the draft's own context and reproduction, and checked as bound.
    expect(calls[1]![1]).toMatchObject({
      mode: "improve",
      authoring_context: { target_dir: "skills/demo" },
      change_draft: drafts[0],
      reproduction,
    });
    expect(calls[2]![1]).toEqual({ target_dir: "skills/demo", mode: "improve", change_bundle: { bound: "First." } });
    // The second draft is told which candidate was rejected and why.
    expect(calls[3]![1].evidence).toEqual({ method: "digest", correction: { candidate: drafts[0], rejection: "a case fails" } });
    expect(result).toMatchObject({ change_draft: drafts[1], change_bundle: { bound: "Second." }, reproduction });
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
