// Measurements come from a project's readback runs. Reflect owns the
// comparison, its evidence, and the approval that lets a later run use it.
const STREAM = "interventions";
const MAX_PAGES = 24;
const QUIET = { changed: false, notices: [] };

async function store(ctx, operation, inputs, options) {
  const { provider_operation } = await ctx.operation(`store/${operation}`, { stream: STREAM, ...inputs }, options);
  return (await ctx.read(provider_operation)).result;
}

async function append(ctx, key, expected_version, type, data) {
  return store(ctx, "events.append", { key, expected_version, type, data }, {
    idempotency_key: `${key}:${type}`,
  });
}

async function evidence(ctx, run_id, field) {
  let after;
  let source;
  for (let i = 0; i < MAX_PAGES; i += 1) {
    const { run_read } = await ctx.tool("run.read", { run_id, ...(after ? { after } : {}) });
    const page = await ctx.read(run_read);
    const run = page.run;
    if (run.state !== "sealed" || run.outcome !== "completed" || !run.receipt_id) {
      throw new Error(`Evidence ${run_id} must be a completed run with a receipt.`);
    }
    for (const { stream, event, committed_at } of page.events) {
      if (stream !== run_id || event.kind !== "step" || !event.succeeded ||
          !Object.hasOwn(event.output ?? {}, field)) continue;
      if (source) throw new Error(`Evidence ${run_id} returned ${field} more than once.`);
      source = {
        value: event.output[field],
        run: run_id,
        receipt: run.receipt_id,
        step_receipt: event.receipt_id,
        recorded_at: committed_at,
        evaluator: { path: run.skill_path, method: run.method, closure: run.closure_digest },
      };
    }
    if (!page.more) {
      if (source?.step_receipt) return source;
      throw new Error(`Evidence ${run_id} has no successful top-level ${field} output.`);
    }
    after = page.cursor;
  }
  throw new Error(`Evidence ${run_id} exceeds the ${MAX_PAGES}-page read limit.`);
}

function time(value) {
  return typeof value === "string" && /T.*(?:Z|[+-]\d\d:\d\d)$/.test(value) ? Date.parse(value) : NaN;
}

async function measurement(ctx, run) {
  const { value, ...source } = await evidence(ctx, run, "measurement");
  const { metric, cohort, from, until, samples, value: measured } = value ?? {};
  if (![metric, cohort].every((label) => typeof label === "string" && label.trim() && label.length <= 128) ||
      !Number.isSafeInteger(samples) || samples < 1 ||
      !Number.isFinite(measured) ||
      !(time(from) < time(until) && time(until) <= time(source.recorded_at))) {
    throw new Error(`Measurement ${run} needs a metric, cohort, finite value, sample count and complete observation window.`);
  }
  return { ...source, metric, cohort, from, until, samples, value: measured };
}

export async function track(ctx, { key, intervention, baseline_run, direction, minimum_improvement, minimum_samples }) {
  if (!Number.isFinite(minimum_improvement) || minimum_improvement <= 0) {
    throw new Error("Set a positive material improvement threshold.");
  }
  const baseline = await measurement(ctx, baseline_run);
  if (baseline.samples < minimum_samples) {
    throw new Error("The baseline does not cover the required number of samples.");
  }
  const plan = { intervention, baseline, direction, minimum_improvement, minimum_samples };
  const saved = await append(ctx, key, 0, "intervention.tracked", plan);
  if (!["committed", "replayed"].includes(saved.status)) {
    throw new Error(`An intervention already uses ${key}.`);
  }
  return { tracking: { key, plan, status: saved.status } };
}

export async function lesson(ctx, { key }) {
  const { last_event } = await store(ctx, "key.inspect", { key });
  return { lesson: lessonFrom(key, last_event) };
}

function lessonFrom(key, event) {
  if (!event) return { key, status: "untracked" };
  const { type, data, committed_at } = event;
  if (type === "intervention.approved" && data.approval?.approved === true) {
    return { ...data, key, status: "approved" };
  }
  if (type === "intervention.measured") return pendingLesson(key, data);
  if (type === "intervention.tracked") {
    return { key, status: "awaiting_measurement", plan: data, tracked_at: committed_at };
  }
  throw new Error(`Unrecognized or unapproved intervention record for ${key}.`);
}

function pendingLesson(key, { decision, ...evidence }) {
  return { ...evidence, key, status: "awaiting_approval", recommendation: decision };
}

export function quietLesson({ lesson }) {
  return { lesson, loop: QUIET };
}

export async function learn(ctx, { key, intervention_run, followup_run }) {
  const { last_event, version } = await store(ctx, "key.inspect", { key });
  const current = lessonFrom(key, last_event);
  if (current.status === "untracked") throw new Error(`Track ${key} before applying its intervention.`);
  if (current.status === "approved") return { lesson: current, proposal: null };
  if (current.status === "awaiting_approval") {
    if (current.intervention.run !== intervention_run || current.followup.run !== followup_run) {
      throw new Error(`Approval for ${key} must use its recorded intervention and follow-up runs.`);
    }
    return { lesson: current, proposal: { version, evidence: last_event.data } };
  }

  const action = await evidence(ctx, intervention_run, "intervention");
  const { value, evaluator: actor, ...actionSource } = action;
  const appliedAt = time(value?.applied_at);
  if (value?.key !== key || value?.status !== "applied" ||
      !(time(current.tracked_at) <= appliedAt && appliedAt <= time(action.recorded_at))) {
    throw new Error(`Intervention ${intervention_run} must confirm application of ${key} after it was tracked.`);
  }

  const { plan } = current;
  const { baseline } = plan;
  if (actor.path === baseline.evaluator.path && actor.method === baseline.evaluator.method) {
    throw new Error("An intervention must be measured by a separate method.");
  }
  const followup = await measurement(ctx, followup_run);
  const sameEvaluator = Object.keys(baseline.evaluator).every((field) => baseline.evaluator[field] === followup.evaluator[field]);
  if (!sameEvaluator || baseline.metric !== followup.metric || baseline.cohort !== followup.cohort) {
    throw new Error("Baseline and follow-up must use the same evaluator revision, metric and cohort definition.");
  }
  if (time(followup.from) < appliedAt || time(followup.from) < time(baseline.until) ||
      time(followup.until) - time(followup.from) !== time(baseline.until) - time(baseline.from)) {
    throw new Error("Read the same length of exposure after application as in the completed baseline.");
  }
  if (followup.samples < plan.minimum_samples) {
    return { lesson: { ...current, status: "inconclusive", reason: "insufficient_samples", followup }, proposal: null };
  }

  const difference = followup.value - baseline.value;
  if (!Number.isFinite(difference)) throw new Error("The metric difference must be finite.");
  const benefit = plan.direction === "increase" ? difference : -difference;
  const outcome = benefit >= plan.minimum_improvement ? "improved"
    : benefit <= -plan.minimum_improvement ? "regressed" : "no_material_improvement";
  const decision = outcome === "improved" ? "reuse_in_cohort" : "avoid_repeating";
  const measured = { plan, intervention: { ...actionSource, applied_at: value.applied_at }, followup, difference, outcome, decision };
  return { lesson: pendingLesson(key, measured), proposal: { version, evidence: measured } };
}

export async function approve(ctx, { key, proposal, approval }) {
  const { version, evidence } = proposal;
  const { plan: { baseline }, followup, decision } = evidence;
  const saved = await append(ctx, key, version, "intervention.approved", { ...evidence, approval });
  const latest = (await lesson(ctx, { key })).lesson;
  if (latest.status !== "approved") {
    throw new Error(`The approval for ${key} could not be recorded: ${saved.status}.`);
  }
  if (saved.status !== "committed") {
    return { lesson: latest, loop: QUIET };
  }

  return {
    lesson: latest,
    loop: {
      changed: true,
      notices: [{
        text: `Approved ${key}. ${baseline.metric} went from ${baseline.value} to ${followup.value} in ${baseline.cohort}. ${decision === "reuse_in_cohort" ? "Reuse in this cohort." : "Avoid repeating this intervention in this cohort."}`,
      }],
    },
  };
}
