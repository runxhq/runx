import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { test } from "node:test";

const CONVERT = new URL("./convert.mjs", import.meta.url).pathname;

function convert(...args) {
  const run = spawnSync(process.execPath, [CONVERT, ...args], { encoding: "utf8" });
  return { status: run.status, out: run.stdout + run.stderr };
}

/** A package directory holding the given files, removed when the test ends. */
function tree(t, files) {
  const dir = mkdtempSync(path.join(tmpdir(), "runx-convert-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  for (const [file, text] of Object.entries(files)) {
    mkdirSync(path.dirname(path.join(dir, file)), { recursive: true });
    writeFileSync(path.join(dir, file), text);
  }
  return dir;
}

const manual = (name) => `---\nname: ${name}\ndescription: A test package.\n---\n\n# Demo\n`;
const read = (dir, file) => readFileSync(path.join(dir, file), "utf8");
/** Every file under a directory, by its relative path, with its text. */
const snapshot = (dir) =>
  Object.fromEntries(
    readdirSync(dir, { recursive: true, withFileTypes: true })
      .filter((entry) => entry.isFile())
      .map((entry) => path.relative(dir, path.join(entry.parentPath, entry.name)))
      .map((file) => [file, read(dir, file)]),
  );

const digestStep = "    steps:\n      - id: digest\n        tool: data.digest\n        inputs: { value: fixed }\n";

test("an identical inline and file case is kept once, while conflicting cases refuse", (t) => {
  const files = {
    "SKILL.md": manual("demo"),
    "run.yaml": `skill: demo\nversion: "0.1.0"\nrunners:\n  run:\n${digestStep}harness:\n  cases:\n    - name: digest_case\n      runner: run\n      expect: {status: sealed}\n`,
    "fixtures/digest-case.yaml": "name: digest-case\nkind: skill\ntarget: ..\nrunner: run\nexpect: {status: sealed}\nmetadata: {source: skills-fixture}\n",
  };
  const dir = tree(t, files);
  const result = convert("--write", dir);
  assert.equal(result.status, 0, result.out);
  assert.deepEqual(readdirSync(path.join(dir, "tests")), ["digest-case.yaml"]);
  assert.match(result.out, /same case is already declared inline/);
  const conflict = tree(t, { ...files, "fixtures/digest-case.yaml": files["fixtures/digest-case.yaml"].replace("status: sealed", "status: failure") });
  const before = snapshot(conflict);
  const refused = convert("--write", conflict);
  assert.equal(refused.status, 1, refused.out);
  assert.match(refused.out, /two different tests/);
  assert.deepEqual(snapshot(conflict), before);
});

test("an existing fixture package keeps its target and its called method's output data", (t) => {
  const dir = tree(t, {
    "SKILL.md": manual("demo"),
    "run.yaml": "skill: demo\nversion: \"0.1.0\"\nrunners:\n  run:\n    steps:\n      - id: answer\n        tool: { module: answer.mjs }\n        artifacts: { wrap_as: answer }\n",
    "answer.mjs": "export default () => ({ ready: true });\n",
    "fixtures/support/wrapper/SKILL.md": manual("wrapper"),
    "fixtures/support/wrapper/run.yaml": "skill: wrapper\nversion: \"0.1.0\"\nrunners:\n  test:\n    steps:\n      - id: call\n        skill: ../../..\n        runner: run\n",
    "fixtures/works.yaml": "name: works\nkind: skill\ntarget: support/wrapper\nrunner: test\nexpect:\n  status: sealed\n  step_outputs:\n    call:\n      subset:\n        answer: { data: { ready: true } }\n",
  });
  const result = convert("--write", path.join(dir, "fixtures/support/wrapper"), dir);
  assert.equal(result.status, 0, result.out);
  const fixture = read(dir, "tests/works.yaml");
  assert.match(fixture, /^package: fixtures\/support\/wrapper$/m);
  assert.match(fixture, /answer: \{ready: true\}/);
  const binary = process.env.RUNX_RUST_CLI_BIN;
  if (binary) {
    const run = spawnSync(binary, ["test", dir, "--json"], {
      encoding: "utf8",
      env: { ...process.env, HOME: path.join(dir, "home"), RUNX_HOME: path.join(dir, "home"), RUNX_PROJECT_DIR: path.join(dir, "project"), RUNX_CWD: dir },
    });
    assert.equal(run.status, 0, run.stderr + run.stdout);
  }
});

test("a name any method defines its own way isn't shared, and every method keeps exactly its source's meaning", (t) => {
  const dir = tree(t, {
    "SKILL.md": manual("demo"),
    "run.yaml": `skill: demo
version: "0.1.0"
input_definitions:
  account_id:
    type: string
    required: false
    default: ""
    description: The account, or empty to resolve it.
    schema: { pattern: "^(?:acct_[a-z]+)?$" }
  dispute_id:
    type: string
    required: true
    description: The dispute.
  repository:
    type: string
    required: true
    description: A repository as owner/name.
runners:
  run:
    default: true
    inputs:
      account_id: { definition: account_id }
      dispute_id: { definition: dispute_id }
      repo: { definition: repository }
${digestStep}  capture:
    inputs:
      account_id:
        type: string
        required: true
        description: The account.
        schema: { pattern: "^acct_[a-z]+$" }
      dispute_id:
        description: The dispute.
        required: true
        type: string
${digestStep}`,
  });
  const { status, out } = convert("--write", dir);
  assert.equal(status, 0, out);
  const run = read(dir, "run.yaml");
  assert.match(run, /^shared_inputs:\n  dispute_id:\n    type: string\n    description: The dispute\.\nmethods:\n/m);
  assert.match(run, /  run:\n    inputs:\n      account_id:\n        type: string\n        default: ""\n        description: The account, or empty to resolve it\.\n        pattern: "\^\(\?:acct_\[a-z\]\+\)\?\$"\n        optional: true\n      dispute_id: \{\}\n      repo:\n        type: string\n        description: A repository as owner\/name\.\n/);
  assert.match(run, /  capture:\n    inputs:\n      account_id:\n        type: string\n        description: The account\.\n        pattern: "\^acct_\[a-z\]\+\$"\n      dispute_id: \{\}\n/);
  assert.match(out, /shared input account_id isn't shared: capture define it their own way, so run say it inline and it leaves shared_inputs/);
  assert.match(out, /methods\.capture\.inputs\.dispute_id restates shared input dispute_id, so it takes it/);
  assert.match(out, /shared input repository is taken by no method, so it leaves shared_inputs/);
});

test("run.yaml's catalog block lifts its listing fields to the top, and a load rule says registry, from either shape", (t) => {
  const dir = tree(t, {
    "SKILL.md": manual("demo"),
    "run.yaml": `skill: demo
version: "0.1.0"
catalog:
  visibility: public
  category: growth
  tags: [crm]
  audience: operators
runners:
  run:
    default: true
    skills: [other, { catalog: { trust: verified } }]
`,
    "references/catalog.md": "---\nschema: runx.catalog-presentation.v1\ntitle: Demo\n---\n",
  });
  const { status, out } = convert("--write", dir);
  assert.equal(status, 0, out);
  assert.equal(read(dir, "references/presentation.md"), "---\nschema: runx.registry-presentation.v1\ntitle: Demo\n---\n");
  assert.equal(existsSync(path.join(dir, "references/catalog.md")), false);
  const run = read(dir, "run.yaml");
  assert.match(run, /^minimum_runx: 0\.12\.0\nvisibility: public\ncategory: growth\ntags: \[crm\]\nmethods:\n/m);
  assert.match(run, /          load: \[\{registry: \{trust: verified\}\}\]\n/);
  assert.doesNotMatch(run, /catalog/);

  // What the converter wrote before it lifted the block settles the same way.
  const earlier = tree(t, {
    "SKILL.md": manual("demo"),
    "run.yaml": `version: "0.1.0"
minimum_runx: 0.12.0
default_method: run
catalog:
  visibility: public
methods:
  run:
    steps:
      - id: run
        agent: run
        calls:
          load: [{ catalog: { trust: verified } }]
`,
    "references/catalog.md": "---\nschema: runx.catalog-presentation.v1\ntitle: Demo\n---\n",
  });
  const again = convert("--write", earlier);
  assert.equal(read(earlier, "references/presentation.md"), "---\nschema: runx.registry-presentation.v1\ntitle: Demo\n---\n");
  assert.equal(again.status, 0, again.out);
  assert.equal(read(earlier, "run.yaml"), `version: "0.1.0"
minimum_runx: 0.12.0
default_method: run
visibility: public
methods:
  run:
    steps:
      - id: run
        agent: run
        calls:
          load: [{registry: {trust: verified}}]
`);
});

test("an agent task with no section of its manual gets one naming its role, and its turn is still given the whole manual", (t) => {
  const dir = tree(t, {
    "SKILL.md": manual("demo"),
    "run.yaml": `skill: demo
version: "0.1.0"
runners:
  run:
    steps:
      - id: assess
        agent: { role: analyst, task: assess }
`,
  });
  const { status, out } = convert("--write", dir);
  assert.equal(status, 0, out);
  assert.equal(read(dir, "SKILL.md"), `${manual("demo")}\n## Agent task: assess\n\nRole: analyst.\n`);
  assert.match(out, /agent task assess had no section of SKILL\.md: its section is added at the end, and its turn is still given the whole manual/);
});

test("a package's nested packages convert with it", (t) => {
  const dir = tree(t, {
    "SKILL.md": manual("demo"),
    "run.yaml": `skill: demo
version: "0.1.0"
runners:
  run:
    steps:
      - id: stage
        skill: ./graph/stage
`,
    "graph/stage/SKILL.md": manual("demo-stage"),
    "graph/stage/run.yaml": `skill: demo-stage
version: "0.1.0"
catalog:
  visibility: internal
runners:
  run:
    steps:
      - id: assess
        agent: { role: analyst, task: assess }
`,
  });
  const { status, out } = convert("--write", dir);
  assert.equal(status, 0, out);
  assert.match(out, /converted .*graph\/stage: /);
  assert.match(read(dir, "graph/stage/run.yaml"), /^version: "0\.1\.0"\nminimum_runx: 0\.12\.0\nvisibility: internal\nmethods:\n/);
});

test("a step's act loses decision, which the 0.12 format removes, and keeps its other fields", (t) => {
  const dir = tree(t, {
    "SKILL.md": manual("demo"),
    "run.yaml": `skill: demo
version: "0.1.0"
runners:
  run:
    steps:
      - id: first
        tool: data.digest
        inputs: { value: fixed }
      - id: child
        skill: ../other
        runner: read
        act:
          purpose: Read the record the first step named.
          reason: The digest names it.
          decision: proceed
          previous: $steps.first.digest_result.digest
`,
  });
  const { status, out } = convert("--write", dir);
  assert.equal(status, 0, out);
  assert.match(read(dir, "run.yaml"), /        skill: \.\.\/other#read\n        act:\n          purpose: Read the record the first step named\.\n          reason: The digest names it\.\n          previous: \$steps\.first\.digest_result\.digest\n/);
  assert.match(out, /methods\.run\.steps\.child\.act\.decision removed: nothing in runx decides with it/);
});

test("text before a plural heading's first task stays under ## Agent tasks, where the heading was", (t) => {
  const dir = tree(t, {
    "SKILL.md": `---
name: planner
description: A test package.
---

# Planner

## Stop conditions

Stop when the plan is empty.

## Agent task contracts

Every planning act cites its source and never invents a date.

### draft

Draft the plan.

### review

Review the plan.
`,
    "run.yaml": `skill: planner
version: "0.1.0"
runners:
  draft:
    default: true
  review: {}
`,
  });
  const { status, out } = convert("--write", dir);
  assert.equal(status, 0, out);
  assert.equal(
    read(dir, "SKILL.md"),
    `---
name: planner
description: A test package.
---

# Planner

## Stop conditions

Stop when the plan is empty.

## Agent tasks

Every planning act cites its source and never invents a date.

## Agent task: draft

Draft the plan.

## Agent task: review

Review the plan.
`,
  );
  assert.match(out, /SKILL\.md's "## Agent task contracts" has text before its first task, kept under "## Agent tasks", which names no task/);
});

test("a root connector nothing calls is refused, and one a turn's list or a called package reaches stays where it's called", (t) => {
  const turn = (operations) => `skill: sync
version: "0.1.0"
connectors:
  web: {operations: [page.read]}
  acme-ops: {operations: [item.sync]}
runners:
  main:
    default: true
${operations}    steps:
      - id: plan
        agent: { role: agent, task: plan }
`;
  const plan = "---\nname: sync\ndescription: Syncs items.\n---\n\n## Agent task: plan\n\nPlan.\n";
  const unreached = tree(t, { "SKILL.md": plan, "run.yaml": turn("") });
  const refused = convert(unreached);
  assert.equal(refused.status, 1);
  assert.match(refused.out, /refused .*: connectors web, acme-ops are called by no step and named in no turn's calls\. Today a connector's operations are only a ceiling/);

  const reached = tree(t, {
    "sync/SKILL.md": plan,
    "sync/run.yaml": turn("    operations: [web/page.read]\n").replace("      - id: plan\n", "      - id: items\n        skill: ../items\n      - id: plan\n"),
    "items/SKILL.md": manual("items"),
    "items/run.yaml": "skill: items\nconnectors:\n  acme-ops: {operations: [item.sync]}\nrunners:\n  sync:\n    steps:\n      - id: sync\n        operation: acme-ops/item.sync\n",
  });
  const converted = convert("--write", path.join(reached, "sync"));
  assert.equal(converted.status, 0, converted.out);
  const run = read(reached, "sync/run.yaml");
  assert.doesNotMatch(run, /^connectors:/m);
  assert.match(run, /      - id: plan\n        agent: plan\n        calls:\n          operations: \[web\/page\.read\]\n/);
});

test("an expectation reads every emit as its data: a plain output's, a packet's and the whole result's", (t) => {
  const dir = tree(t, {
    "SKILL.md": manual("hygiene"),
    "run.yaml": `skill: hygiene
version: "0.1.0"
runners:
  review:
    steps:
      - id: finalize
        tool: { module: hygiene.mjs, export: finalize }
        outputs:
          result: { type: object }
          receipt: { type: object }
          score:
            schema:
              type: [number, 'null']
            description: A score, null when held.
        artifacts:
          named_emits: { result: result, receipt: receipt }
          packets: { receipt: hygiene/receipt.v1 }
      - id: report
        tool: { module: hygiene.mjs, export: report }
        artifacts:
          wrap_as: report
harness:
  cases:
    - name: suppresses-hard-bounce
      expect:
        status: sealed
        step_outputs:
          finalize:
            subset:
              result: { data: { decision: { state: suppressed } } }
              receipt: { data: { recorded: true } }
          report:
            subset:
              report: { data: { lines: 1 } }
        output:
          subset:
            result: { data: { decision: { state: suppressed } } }
`,
  });
  const { status, out } = convert("--write", dir);
  assert.equal(status, 0, out);
  // A type the schema gives as a list, a field that may be null, stays one.
  assert.match(read(dir, "run.yaml"), /          score:\n            type: \[number, 'null'\]\n            description: A score, null when held\.\n/);
  assert.equal(
    read(dir, "tests/suppresses-hard-bounce.yaml"),
    `name: suppresses-hard-bounce
expect:
  status: sealed
  step_outputs:
    finalize:
      subset:
        result: {decision: {state: suppressed}}
        receipt: {recorded: true}
    report:
      subset:
        report: {lines: 1}
  output:
    subset:
      result: {decision: {state: suppressed}}
`,
  );
  assert.match(out, /harness\.cases\.suppresses-hard-bounce\.expect\.step_outputs\.finalize\.subset\.result\.data: the envelope's level goes/);
});

test("an expectation of a method's result reads each packet as its data, an operation's included", (t) => {
  const dir = tree(t, {
    "SKILL.md": manual("analysis"),
    "run.yaml": `skill: analysis
version: "0.1.0"
connectors:
  acme-ops: {operations: [job.read]}
runners:
  continue:
    default: true
    steps:
      - id: advance
        tool: { module: analysis.mjs, export: advance }
        outputs: { stage_result: object }
        artifacts:
          named_emits: { stage_result: stage_result }
          packets: { stage_result: runx.external_job_stage.result.v1 }
  read:
    steps:
      - id: read
        operation: acme-ops/job.read
`,
    "fixtures/continue-ready.yaml": "name: continue-ready\nexpect:\n  status: sealed\n  output:\n    subset:\n      stage_result:\n        data:\n          status: ready\n",
    "fixtures/reads-the-job.yaml": "name: reads-the-job\nrunner: read\nexpect:\n  status: sealed\n  output:\n    subset:\n      provider_operation: { data: { result: { status: done } } }\n",
  });
  const { status, out } = convert("--write", dir);
  assert.equal(status, 0, out);
  assert.match(read(dir, "tests/continue-ready.yaml"), /  output:\n    subset:\n      stage_result:\n        status: ready\n/);
  assert.match(read(dir, "tests/reads-the-job.yaml"), /      provider_operation: \{result: \{status: done\}\}\n/);
});

test("a step calling another package holds what that package's method emits, converted before it or after", (t) => {
  const child = `skill: provider-operation
version: "0.1.0"
runners:
  read:
    steps:
      - id: normalize
        tool: { module: operation.mjs, export: normalize }
        outputs: { provider_evidence: object }
        artifacts:
          named_emits: { provider_evidence: provider_evidence }
          packets: { provider_evidence: acme/operator.provider_evidence.v1 }
`;
  const parent = `skill: operator
version: "0.1.0"
runners:
  inbox:
    steps:
      - id: inbox
        skill: graph/provider-operation
        runner: read
`;
  const fixture = "name: inbox-ready\nexpect:\n  status: sealed\n  step_outputs:\n    inbox:\n      subset:\n        provider_evidence:\n          data:\n            decision: ready\n";
  for (const childFirst of [true, false]) {
    const dir = tree(t, {
      "SKILL.md": manual("operator"),
      "run.yaml": parent,
      "fixtures/inbox-ready.yaml": fixture,
      "graph/provider-operation/SKILL.md": manual("provider-operation"),
      "graph/provider-operation/run.yaml": child,
    });
    const dirs = childFirst ? [path.join(dir, "graph/provider-operation"), dir] : [dir, path.join(dir, "graph/provider-operation")];
    const { status, out } = convert("--write", ...dirs);
    assert.equal(status, 0, out);
    assert.match(read(dir, "tests/inbox-ready.yaml"), /    inbox:\n      subset:\n        provider_evidence:\n          decision: ready\n/, childFirst ? "child converted first" : "child converted after");
  }
});

test("a step's act reads the invoking act as $run.act", (t) => {
  const dir = tree(t, {
    "SKILL.md": manual("demo"),
    "run.yaml": `skill: demo
version: "0.1.0"
runners:
  run:
    steps:
      - id: child
        skill: ../other
        runner: read
        act:
          purpose: Read what the invoking act names.
          reason: $act.reason
          target: $act
          form: $$act
`,
  });
  const { status, out } = convert("--write", dir);
  assert.equal(status, 0, out);
  assert.match(read(dir, "run.yaml"), /        act:\n          purpose: Read what the invoking act names\.\n          reason: \$run\.act\.reason\n          target: \$run\.act\n          form: \$\$act\n/);
});

test("a step that forwards the invoking act whole, or a field of it, reads it as $run.act", (t) => {
  const dir = tree(t, {
    "SKILL.md": manual("demo"),
    "run.yaml": `skill: demo
version: "0.1.0"
runners:
  run:
    steps:
      - id: whole
        skill: ../other
        runner: read
        act: $act
      - id: field
        skill: ../other
        runner: read
        act: $act.previous
`,
  });
  const { status, out } = convert("--write", dir);
  assert.equal(status, 0, out);
  assert.match(read(dir, "run.yaml"), /      - id: whole\n        skill: \.\.\/other#read\n        act: \$run\.act\n/);
  assert.match(read(dir, "run.yaml"), /      - id: field\n        skill: \.\.\/other#read\n        act: \$run\.act\.previous\n/);
});

test("a tool manifest a package or connector owns declares its process and its interface as a method does", (t) => {
  const manifest = `{
  "schema": "runx.tool.manifest.v1",
  "name": "demo.echo",
  "source": {"command": "node", "args": ["./echo.mjs"], "input_mode": "stdin", "type": "cli-tool"},
  "inputs": {
    "text": {"type": "string", "required": true},
    "note": {"type": "json"},
    "count": {"schema": {"type": "integer"}}
  },
  "artifacts": {"wrap_as": "echo", "packet": "demo.echo.v1"},
  "scopes": ["demo.echo"]
}
`;
  const converted = `{
  "schema": "runx.tool.manifest.v1",
  "name": "demo.echo",
  "process": {
    "command": "node",
    "args": ["./echo.mjs"],
    "inputs_via": "stdin"
  },
  "inputs": {
    "text": {
      "type": "string"
    },
    "note": {
      "optional": true
    },
    "count": {
      "type": "integer",
      "optional": true
    }
  },
  "outputs": {
    "echo": {
      "packet": "demo.echo.v1"
    }
  },
  "result_as": "echo"
}
`;
  const dir = tree(t, {
    "SKILL.md": manual("demo"),
    "run.yaml": "skill: demo\nversion: \"0.1.0\"\nrunners:\n  run:\n    steps:\n      - id: echo\n        tool: demo.echo\n",
    "tools/demo/echo/manifest.json": manifest,
  });
  const connector = tree(t, {
    "connector.yaml": "schema: runx.connector.v1\nname: demo\ntitle: Demo\ndescription: A test connector.\noperations:\n  thing.read:\n    description: Read a thing.\n    verb: read\n",
    "tools/demo/echo/manifest.json": manifest,
  });
  const { status, out } = convert("--write", dir, connector);
  assert.equal(status, 0, out);
  assert.equal(read(dir, "tools/demo/echo/manifest.json"), converted);
  assert.equal(read(connector, "tools/demo/echo/manifest.json"), converted);
  assert.match(out, /tools\/demo\/echo\/manifest\.json: scopes goes/);
  assert.match(out, new RegExp(`converted ${connector}: connector, already in the 0\\.12 shape, 1 files changed`));
  // A manifest that says process is in the 0.12 shape, and converts to itself.
  const again = convert("--write", connector);
  assert.equal(again.status, 0, again.out);
  assert.match(again.out, new RegExp(`converted ${connector}: connector, already in the 0\\.12 shape, 0 files changed`));
  assert.equal(read(connector, "tools/demo/echo/manifest.json"), converted);
  // A workspace's own tool, outside any package, converts by its path.
  const workspace = tree(t, { "tools/demo/echo/manifest.json": manifest });
  const standalone = convert("--write", path.join(workspace, "tools/demo/echo/manifest.json"));
  assert.equal(standalone.status, 0, standalone.out);
  assert.equal(read(workspace, "tools/demo/echo/manifest.json"), converted);
});

test("a fixture package declares the inputs its tests pass and its steps read, each optional", (t) => {
  const dir = tree(t, {
    "SKILL.md": manual("demo"),
    "run.yaml": "skill: demo\nversion: \"0.1.0\"\nrunners:\n  run:\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs: { value: fixed }\n",
    "fixtures/support/session.graph": "name: demo-session\nsteps:\n  - id: draft\n    skill: ../..\n    runner: run\n    inputs: { account: $input.account_id }\n",
    "fixtures/drafts.yaml": "name: drafts\nkind: graph\ntarget: support/session.graph\ninputs:\n  action: { kind: comment }\nexpect:\n  status: sealed\n",
  });
  const { status, out } = convert("--write", dir);
  assert.equal(status, 0, out);
  assert.match(read(dir, "fixtures/session/run.yaml"), /^methods:\n  run:\n    inputs:\n      action: \{optional: true\}\n      account_id: \{optional: true\}\n    steps:\n/m);
});

test("a step calling one of its package's methods holds that method's emits, so its expectation loses their envelope too", (t) => {
  const dir = tree(t, {
    "SKILL.md": manual("review"),
    "run.yaml": [
      "skill: review",
      "version: \"0.1.0\"",
      "runners:",
      "  review:",
      "    default: true",
      "    steps:",
      "      - id: assess",
      "        skill: .",
      "        runner: assess",
      "  assess:",
      "    steps:",
      "      - id: finalize",
      "        tool: { module: review.mjs, export: finalize }",
      "        artifacts:",
      "          named_emits: { pr_review: pr_review }",
      "harness:",
      "  cases:",
      "    - name: reviews-exact-head",
      "      expect:",
      "        step_outputs:",
      "          assess:",
      "            subset:",
      "              pr_review: { data: { decision: draft_ready } }",
      "",
    ].join("\n"),
  });
  const { status, out } = convert("--write", dir);
  assert.equal(status, 0, out);
  assert.match(read(dir, "tests/reviews-exact-head.yaml"), /    assess:\n      subset:\n        pr_review: \{decision: draft_ready\}\n/);
});

const invoiceCase = (env, path) => `name: reads-invoice
runner: pay
env:
${env}
inputs:
  path: ${path}
expect:
  status: sealed
`;

const payPackage = (cases) => ({
  "SKILL.md": manual("payer"),
  "fixtures/support/invoice.txt": "INV-1 USD 42.00\n",
  "run.yaml": `skill: payer
version: "0.1.0"
runners:
  pay:
    inputs:
      path: { type: string, required: true }
${digestStep}`,
  ...cases,
});

test("a test that ran in its package's directory and read only fixtures/ loses RUNX_CWD, which the runtime owns", (t) => {
  const dir = tree(t, payPackage({ "fixtures/reads-invoice.yaml": invoiceCase("  RUNX_CWD: .\n  PAYEE: acme", "fixtures/support/invoice.txt") }));
  const { status, out } = convert("--write", dir);
  assert.equal(status, 0, out);
  assert.equal(read(dir, "tests/reads-invoice.yaml"), "name: reads-invoice\nmethod: pay\ninputs:\n  path: fixtures/support/invoice.txt\nenv:\n  PAYEE: acme\nexpect:\n  status: sealed\n");
  assert.match(out, /RUNX_CWD removed: the test's workspace holds the fixtures\/ it read from its package's directory/);
  assert.equal(read(dir, "fixtures/support/invoice.txt"), "INV-1 USD 42.00\n");
});

test("a test whose RUNX_CWD reached more than fixtures/ is refused", (t) => {
  const outside = tree(t, payPackage({ "fixtures/reads-invoice.yaml": invoiceCase("  RUNX_CWD: .", "SKILL.md") }));
  const refusedOutside = convert(outside);
  assert.equal(refusedOutside.status, 1);
  assert.match(refusedOutside.out, /its inputs read SKILL\.md, which a test's workspace doesn't hold: only fixtures\/ is staged/);

  const elsewhere = tree(t, payPackage({ "fixtures/reads-invoice.yaml": invoiceCase("  RUNX_CWD: ../..", "fixtures/support/invoice.txt") }));
  const refusedElsewhere = convert(elsewhere);
  assert.equal(refusedElsewhere.status, 1);
  assert.match(refusedElsewhere.out, /env\.RUNX_CWD is "\.\.\/\.\.": a test runs in the workspace the runtime makes/);
});

test("a by_size price names its artifact by a pointer at the reference its input held", (t) => {
  const offer = (price) => `    offer:
      price: ${price}
      currency: USD
      accepts: [x402]
`;
  const old = tree(t, {
    "SKILL.md": manual("sizer"),
    "run.yaml": `skill: sizer
version: "0.1.0"
runners:
  transcribe:
    inputs:
      document: { type: json, required: true }
${digestStep}marketplace:
  offers:
    transcribe:
      price: { model: artifact_bytes, artifact_input: document, base_amount_minor: 25, unit_bytes: 1048576, unit_amount_minor: 5, max_bytes: 104857600 }
      currency: USD
      accepted_settlement_families: [x402]
`,
  });
  const current = tree(t, {
    "SKILL.md": manual("sizer"),
    "run.yaml": `minimum_runx: 0.12.0
methods:
  transcribe:
    inputs:
      document: {}
${digestStep}${offer("{ basis: by_size, input: document, base_amount_minor: 25, unit_bytes: 1048576, unit_amount_minor: 5, max_bytes: 104857600 }")}`,
  });
  const pointed = /price: \{basis: by_size, artifact: \{\$argument: \/document\/artifact_uri\}, base_amount_minor: 25,/;
  for (const dir of [old, current]) {
    const { status, out } = convert("--write", dir);
    assert.equal(status, 0, out);
    assert.match(read(dir, "run.yaml"), pointed);
    assert.doesNotMatch(read(dir, "run.yaml"), /input: document|artifact_input/);
    const again = convert("--write", dir);
    assert.equal(again.status, 0, again.out);
    assert.match(again.out, /already in the 0\.12 shape, 0 files changed/);
  }
});

test("a converted package and connector convert again to themselves", (t) => {
  const dir = tree(t, payPackage({ "fixtures/reads-invoice.yaml": invoiceCase("  RUNX_CWD: .", "fixtures/support/invoice.txt") }));
  const connector = tree(t, {
    "connector.yaml": "schema: runx.connector.v1\nid: demo\nname: Demo\ndescription: A test connector.\noperations:\n  thing.read:\n    description: Read a thing.\n    verb: read\n",
  });
  assert.equal(convert("--write", dir, connector).status, 0);
  const converted = { package: snapshot(dir), connector: snapshot(connector) };
  assert.match(converted.connector["connector.yaml"], /^schema: runx\.connector\.v1\nname: demo\ntitle: Demo\n/);

  const again = convert("--write", dir, connector);
  assert.equal(again.status, 0, again.out);
  assert.match(again.out, new RegExp(`converted ${dir}: 1 tests, already in the 0\\.12 shape, 0 files changed`));
  assert.match(again.out, new RegExp(`converted ${connector}: connector, already in the 0\\.12 shape, 0 files changed`));
  assert.deepEqual({ package: snapshot(dir), connector: snapshot(connector) }, converted);
});

test("a connector's delete stays a verb of its own, and the other kinds of write fold into write", (t) => {
  const connector = tree(t, {
    "connector.yaml": "schema: runx.connector.v1\nid: demo\nname: Demo\ndescription: A test connector.\noperations:\n  thing.delete:\n    description: Delete a thing.\n    verb: delete\n  thing.comment:\n    description: Comment on a thing.\n    verb: comment\n",
  });
  const { status, out } = convert("--write", connector);
  assert.equal(status, 0, out);
  assert.match(read(connector, "connector.yaml"), /\n  thing\.delete:\n    description: Delete a thing\.\n    verb: delete\n  thing\.comment:\n    description: Comment on a thing\.\n    verb: write\n/);
});

test("a converted package's test still loses RUNX_CWD, as converting it from the old shape does", (t) => {
  const dir = tree(t, payPackage({}));
  assert.equal(convert("--write", dir).status, 0);
  mkdirSync(path.join(dir, "tests"));
  writeFileSync(path.join(dir, "tests/reads-invoice.yaml"), "name: reads-invoice\nmethod: pay\ninputs:\n  path: fixtures/support/invoice.txt\nenv:\n  RUNX_CWD: .\nexpect:\n  status: sealed\n");
  const { status, out } = convert("--write", dir);
  assert.equal(status, 0, out);
  assert.match(out, /already in the 0\.12 shape, 1 files changed/);
  assert.equal(read(dir, "tests/reads-invoice.yaml"), "name: reads-invoice\nmethod: pay\ninputs:\n  path: fixtures/support/invoice.txt\nexpect:\n  status: sealed\n");
});

test("a worker's limit is its cpu_seconds in either shape, and a process keeps timeout_seconds", (t) => {
  const old = tree(t, {
    "SKILL.md": manual("demo"),
    "run.yaml": `skill: demo
version: "0.1.0"
runners:
  run:
    steps:
      - id: compute
        tool: { module: compute.mjs, timeout_seconds: 5 }
      - id: shell
        tool: { command: sh, args: [-c, "true"], timeout_seconds: 5 }
`,
  });
  const settled = tree(t, {
    "SKILL.md": manual("demo"),
    "run.yaml": `minimum_runx: 0.12.0
methods:
  run:
    steps:
      # The worker's limit.
      - id: compute
        tool:
          module: compute.mjs
          timeout_seconds: 5
      - id: shell
        tool: {command: sh, args: [-c, "true"], timeout_seconds: 5}
`,
  });
  const { status, out } = convert("--write", old, settled);
  assert.equal(status, 0, out);
  assert.match(read(old, "run.yaml"), /- id: compute\n        tool: \{module: compute\.mjs, cpu_seconds: 5\}\n/);
  assert.match(read(old, "run.yaml"), /- id: shell\n        tool: \{command: sh, args: \[-c, "true"\], timeout_seconds: 5\}\n/);
  assert.equal(read(settled, "run.yaml"), `minimum_runx: 0.12.0
methods:
  run:
    steps:
      # The worker's limit.
      - id: compute
        tool:
          module: compute.mjs
          cpu_seconds: 5
      - id: shell
        tool: {command: sh, args: [-c, "true"], timeout_seconds: 5}
`);
  const again = snapshot(settled);
  assert.equal(convert("--write", settled).status, 0);
  assert.deepEqual(snapshot(settled), again);
});

test("a 0.11 store call is a call on the package's own stream, its event the data under the event's type, and what it answered is read where 0.12 holds it", (t) => {
  const dir = tree(t, {
    "SKILL.md": manual("ledger"),
    "run.yaml": [
      "version: 0.1.0",
      "minimum_runx: 0.12.0",
      "methods:",
      "  record:",
      "    steps:",
      "      - id: read",
      "        operation: store/projection.read",
      "        inputs: { data_source_uri: $input.source, resource: accounts, aggregate_id: $input.account }",
      "      - id: judge",
      "        agent: judge",
      "        inputs: { prior: $steps.read.provider_operation.result.projection }",
      "      - id: append",
      "        operation: store/events.append",
      "        inputs:",
      "          data_source_uri: $input.source",
      "          resource: accounts",
      "          aggregate_id: $input.account",
      "          expected_version: $steps.read.provider_operation.result.projection.version",
      "          event: $steps.judge.verdict.event",
      "      - id: settle",
      "        tool: data.digest",
      "        inputs: { value: $steps.append.provider_operation.result.after_version }",
      "",
    ].join("\n"),
    "tests/records.yaml": "name: records\nenv:\n  RUNX_DATA_SOURCES: '{}'\nexpect:\n  status: sealed\n  step_outputs:\n    append:\n      subset:\n        provider_operation:\n          result:\n            data_source_uri: local://ledger\n            aggregate_id: acct-1\n            after_version: 1\n",
  });
  const { status, out } = convert("--write", dir);
  assert.equal(status, 0, out);
  const run = read(dir, "run.yaml");
  assert.match(run, /operation: store\/key\.inspect\n        inputs: \{stream: accounts, key: \$input\.account\}/);
  assert.match(run, /prior: \$steps\.read\.provider_operation\.result\}/);
  assert.match(run, /expected_version: \$steps\.read\.provider_operation\.result\.version\n          type: \$steps\.judge\.verdict\.event\.type\n          data: \$steps\.judge\.verdict\.event\n/);
  assert.match(run, /value: \$steps\.append\.provider_operation\.result\.version\}/);
  assert.doesNotMatch(run, /data_source_uri/);
  assert.equal(read(dir, "tests/records.yaml"), "name: records\nexpect:\n  status: sealed\n  step_outputs:\n    append:\n      subset:\n        provider_operation:\n          result:\n            key: acct-1\n            version: 1\n");
  assert.equal(convert("--write", dir).out.includes("0 files changed"), true);
});

test("an answer's closure is its ending at the answer's top level, its reason the ending_reason", (t) => {
  const dir = tree(t, {
    "SKILL.md": manual("review"),
    "run.yaml": "version: 0.1.0\nminimum_runx: 0.12.0\nmethods:\n  review:\n    steps:\n      - id: review\n        agent: review\n",
    "tests/defers.yaml": "name: defers\nhost:\n  answers:\n    review:\n      schema: demo.v1\n      closure:\n        outcome: deferred\n        reason: a person decides\n      verdict: hold\nexpect:\n  status: needs_agent\n",
  });
  const { status, out } = convert("--write", dir);
  assert.equal(status, 0, out);
  assert.equal(read(dir, "tests/defers.yaml"), "name: defers\nhost:\n  answers:\n    review:\n      schema: demo.v1\n      ending: deferred\n      ending_reason: a person decides\n      verdict: hold\nexpect:\n  status: needs_agent\n");
});
