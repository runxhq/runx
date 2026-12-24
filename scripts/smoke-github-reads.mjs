// Run only on a disposable GitHub-hosted job. Keep provider payloads and run state off the log.
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { ok } from "node:assert/strict";

const repo = "runxhq/runx";
const issue = 557;
const pull = 553;
const head = "ab0dd3a7b84467795e4c92605452cb4bf93db9f3";
const purpose = "Verify read-only GitHub skill handoffs";

function cli(args, input) {
  const child = spawnSync("runx", [...args, "--json"], {
    input: JSON.stringify(input), encoding: "utf8", maxBuffer: 16 * 1024 * 1024,
  });
  if (child.error) throw child.error;
  let doc;
  try {
    doc = JSON.parse(child.stdout);
  } catch {
    throw new Error(`No JSON for ${args[0]} (exit ${child.status})`);
  }
  if (child.status !== 0 && !(child.status === 2 && doc.status === "needs_agent")) {
    throw new Error(`${args[0]} ${args[1]} failed (${doc.status}, ${doc.seal_reason ?? doc.error?.code ?? child.status})`);
  }
  return doc;
}

function readArtifact({ path, digest }) {
  const bytes = readFileSync(path);
  ok("sha256:" + createHash("sha256").update(bytes).digest("hex") === digest, "Artifact digest mismatch");
  return JSON.parse(bytes);
}

function skill(name, input, wait = false, root = "./skills") {
  console.log(`Checking ${name}`);
  const run = cli(["skill", `${root}/${name}`, "--inputs", "-", "--act", JSON.stringify({ purpose })], input);
  if (wait) {
    ok(run.status === "needs_agent" && run.requests.length === 1, "Expected a host handoff");
    const [request] = run.requests;
    ok(request.artifact.digest === request.request_digest);
    const evidence = readArtifact(request.artifact).invocation.envelope.inputs.issue_evidence;
    ok(evidence.repository === repo && evidence.number === String(issue) && evidence.source.readback_uri);
    return;
  }
  ok(run.status === "sealed" && run.outcome === "completed", `Unexpected outcome ${run.status}`);
  ok(cli(["verify", run.receipt_id]).valid === true, "Receipt tree failed verification");
  console.log(`Verified ${run.receipt_id}`);
  // A large result moves to an artifact. A capture can also return an
  // artifact as its actual value, which the next method needs untouched.
  return run.result.schema === "runx.untyped_result.v1" && run.result.artifact
    ? readArtifact(run.result.artifact)
    : run.result;
}

ok(process.env.GITHUB_ACTIONS === "true" && process.env.GITHUB_TOKEN, "Requires a hosted Actions job");
for (const [operation, query, field, number] of [
  ["issues.read", { number: issue }, "issues", issue],
  ["issues.list", { state: "all", limit: 2 }, "issues"],
  ["pullrequests.read", { kind: "pull_requests", number: pull }, "pulls", pull],
  ["pullrequests.list", { kind: "pull_requests", state: "all", limit: 2 }, "pulls"],
  ["comments.list", { kind: "comments", number: issue, limit: 2 }, "comments"],
]) {
  const { provider_operation: read } = skill("github", { repo, ...query });
  ok(read.provider === "github" && read.operation === operation && read.target === repo);
  ok(read.access === "read" && read.status === "success" && read.finality === "confirmed" && read.readback_uri);
  const records = read.result[field];
  ok(Array.isArray(records));
  if (number) ok(records.length === 1 && records[0].number === number);
  else ok(records.length <= query.limit && (field === "comments" || records.length > 0));
  console.log(`Confirmed ${operation}`);
}

const { artifact } = skill("github-pr-review#capture", { repository: repo, number: pull, expected_head: head });
const { review_context: context } = skill("github-pr-review#select-context", { snapshot: artifact, expected_head: head });
ok(context.repository === repo && context.head_sha === head && context.decision === "ready");
ok(context.selection.selected_files > 0 && context.selection.observed_files === 2);
console.log("Confirmed pullrequest.read and commits.compare through context selection");
// Stop before any agent work. No provider text is ever sent to a model.
skill("github-issue-to-pr", { repository: repo, issue_number: String(issue) }, true);
console.log("Reached the implementation handoff after issue.read");

function inspect(method, operation, inputs) {
  const { provider_operation: read } = skill(`inspect-github#${method}`, inputs, false, "./.github/fixtures");
  ok(read.provider === "github" && read.operation === operation && read.target === repo);
  ok(read.access === "read" && read.status === "success" && read.finality === "confirmed" && read.readback_uri);
  return read.result;
}

// The public snapshot fixes the expected data. Feed only the SHAs actually returned
// to the next operation and compare the final bytes with the Git checkout.
const { checks } = inspect("checks", "checks.list", { commit: context.head_sha });
ok(checks.check_runs.length === 1 && checks.check_runs[0].head_sha === head);
console.log("Confirmed checks.list");
const { commit } = inspect("commit", "git.commit.read", { commit: context.head_sha });
ok(commit.sha === head && commit.tree.sha === "b979832c2a939cea63377ad17dad53a71945e86b");
console.log("Confirmed git.commit.read");
const { tree } = inspect("tree", "git.tree.read", { tree: commit.tree.sha });
ok(tree.sha === commit.tree.sha && tree.truncated === false);
const blob = tree.tree.find((item) => item.type === "blob" && item.path === "README.md");
ok(blob.sha === "3e1e3cfe66f24269877b000e0d2344b5b3017d06");
console.log("Confirmed git.tree.read");
const { content } = inspect("blob", "git.blob.read", { blob: blob.sha });
ok(createHash("sha256").update(content).digest("hex") === "91037b964915e491db57da0c3c0829de4ea4210a95eea53ba0dd5c0e245c4043");
console.log("Confirmed git.blob.read");
const { comment } = inspect("comment", "comment.read", {});
ok(comment.id === 7892092202 && comment.issue_url === "https://api.github.com/repos/runxhq/runx/issues/594");
console.log("Confirmed comment.read");
