export function indexIssues(inputs) {
  const snapshots = inputs.issue_snapshots;
  const seen = new Set();
  const issues = snapshots.map((value) => {
    const issue = normalizeIssue(value);
    if (seen.has(issue.id)) throw new Error(`duplicate issue id: ${issue.id}`);
    seen.add(issue.id);
    return issue;
  });
  const query = inputs.query.trim();
  const snapshotDigest = requiredDigest(
    inputs.snapshot_digest,
    "snapshot_digest",
  );
  return {
    issue_index: {
      query,
      issues,
      source_count: issues.length,
      snapshot_digest: snapshotDigest,
    },
  };
}

export function finalizeDiscovery(inputs) {
  const index = object(inputs.issue_index);
  const known = new Map(
    (Array.isArray(index.issues) ? index.issues : []).map((issue) => [
      text(issue.id),
      issue,
    ]),
  );
  const candidates = Array.isArray(inputs.issue_candidates)
    ? inputs.issue_candidates
    : [];
  if (candidates.length === 0 || candidates.length > known.size) {
    throw new Error("issue_candidates must select a bounded non-empty subset");
  }
  const seen = new Set();
  const selected = candidates.map((value) => {
    const candidate = object(value);
    const id = text(candidate.id);
    if (!known.has(id)) throw new Error(`unknown issue candidate: ${id}`);
    if (seen.has(id)) throw new Error(`duplicate issue candidate: ${id}`);
    seen.add(id);
    return {
      id,
      reason: required(candidate.reason, `candidate ${id} reason`),
      source_locator: id,
    };
  });
  return {
    issue_triage_queue: {
      schema: "runx/github-issue-triage.queue.v1",
      decision: "ready",
      query: index.query,
      issue_candidates: selected,
      selection_rationale: object(inputs.selection_rationale),
      evidence_digests: [
        requiredDigest(index.snapshot_digest, "issue_index.snapshot_digest"),
      ],
      provider_status: "supplied_snapshot",
    },
  };
}

export function admitIssue(inputs) {
  const issue = object(inputs.issue_snapshot);
  const providerOperation = object(inputs.provider_operation);
  const repository = text(inputs.repository) || text(issue.repository);
  const number = text(issue.number || issue.id);
  const title = text(issue.title);
  const state = text(issue.state);
  const body = issueBody(issue.body);
  if (!repository || !number || !title || !state)
    throw new Error("issue_snapshot is incomplete");
  if ([...body].length > 65_536)
    throw new Error(
      "issue_snapshot.body exceeds GitHub’s 65536-character contract",
    );
  const evidence = { repository, number, title, state, body };
  const snapshotDigest = requiredDigest(
    inputs.snapshot_digest,
    "snapshot_digest",
  );
  return {
    issue_evidence: {
      ...evidence,
      source_locator:
        text(issue.source_locator) ||
        text(providerOperation.readback_uri) ||
        text(providerOperation.operation_id) ||
        "supplied:issue_snapshot",
      digest: snapshotDigest,
      provider_status:
        providerOperation.status === "success"
          ? "readback"
          : "supplied_snapshot",
    },
  };
}

/**
 * The issue as `reply#read` takes it: its title and body as the message, and
 * the maintainer's facts as what they can say. An issue with no body asks
 * what its title says.
 */
export function asked({ issue_evidence, facts }) {
  const issue = object(issue_evidence);
  const given = Array.isArray(facts) ? facts : [];
  return {
    sender: { name: `the maintainers of ${issue.repository}` },
    recipient: { name: "the issue's reporter" },
    message: { subject: issue.title, text: issue.body.trim() === "" ? issue.title : issue.body },
    sources: given.map((fact, index) => ({ id: index + 1, from: "what the maintainer can say", text: fact })),
  };
}

/**
 * The triage, from the read as `reply` settled it: a comment ready when
 * every ask is answered from the maintainer's facts, in their own words;
 * held when an ask is open, each quoted for the maintainer; nothing when the
 * issue asks nothing.
 */
export function finalizeResponse({ issue_evidence, read }) {
  const evidence = object(issue_evidence);
  const channel = "github_issue_comment";
  const body = read.outcome === "reply" ? read.reply.text : "";
  const findings = [];
  if (body.length > 10_000) {
    findings.push({
      code: "issue_triage.body_too_large",
      field: "response_draft.body",
      message: "response_draft.body exceeds 10000 characters",
    });
  }
  const passed = findings.length === 0;
  return {
    issue_triage_packet: {
      schema: "runx/github-issue-triage.triage.v1",
      decision: !passed || read.outcome === "held" ? "held" : read.outcome === "reply" ? "draft_ready" : "nothing",
      issue_profile: {
        repository: evidence.repository,
        number: evidence.number,
        title: evidence.title,
        state: evidence.state,
      },
      asks: read.asks,
      open: read.open,
      response_draft: { channel, body: passed ? body : "" },
      evidence_digests: text(evidence.digest) ? [evidence.digest] : [],
      delivery_status: "not_sent",
      provider_status: text(evidence.provider_status) || "supplied_snapshot",
      validation: { status: passed ? "pass" : "fail", findings },
    },
  };
}

function normalizeIssue(value) {
  const issue = object(value);
  const repository = text(issue.repository);
  const number = text(issue.number);
  const title = text(issue.title);
  const state = text(issue.state);
  const body = issueBody(issue.body);
  const id = `${repository}#${number}`;
  return { id, repository, number, title, state, body };
}

function object(value) {
  return value && typeof value === "object" && !Array.isArray(value)
    ? value
    : {};
}

function text(value) {
  return typeof value === "string" || typeof value === "number"
    ? String(value).trim()
    : "";
}

function required(value, label) {
  const result = text(value);
  if (!result) throw new Error(`${label} is required`);
  return result;
}

function requiredDigest(value, label) {
  const result = text(value);
  if (!/^sha256:[0-9a-f]{64}$/u.test(result))
    throw new Error(`${label} must be a native sha256 digest`);
  return result;
}

function issueBody(value) {
  if (value === null || value === undefined) return "";
  if (typeof value !== "string")
    throw new Error(
      "Issue body must be text or the provider’s empty null value.",
    );
  return value;
}
