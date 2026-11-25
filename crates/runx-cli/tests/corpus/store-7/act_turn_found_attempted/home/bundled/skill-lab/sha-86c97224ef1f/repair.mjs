const SOURCE_BUDGET = 32 * 1024;
const INSTRUCTION_BUDGET = 12 * 1024;
const BUNDLE_LIMIT = 16;

/** Prepare source and exact native contracts; every other file stays readable. */
export async function sources(ctx, { brief, evidence: supplied, objective, cause }) {
  const { target_dir, target_files: files, target, examples } = await ctx.read(brief);
  const evidence = await ctx.read(supplied);
  const reproduction = evidence?.recorded ?? (
    typeof evidence?.method === "string" && evidence.inputs && typeof evidence.inputs === "object" && !Array.isArray(evidence.inputs)
      ? { method: evidence.method, inputs: evidence.inputs }
      : null
  );
  const methods = target?.methods ?? [];
  const methodIndex = methods.map(({ name, description, modules, result_from }) => ({ name, description, modules, result_from }));
  const events = Array.isArray(evidence?.events) ? evidence.events : [];
  const feedback = events.find((record) => record?.event?.outcome?.status === "declined")?.event.outcome.reason;
  const selected = !reproduction && files.length
    ? (await ctx.skill(".#select-repair-source", {
        objective, cause, feedback, invocation: evidence?.invocation, methods: methodIndex, paths: files.map(({ path }) => path),
      })).selection
    : null;
  const selectedNames = reproduction ? [evidence?.method] : [...new Set([...(selected?.methods ?? []), evidence?.method])];
  const cited = selectedNames.map((name) => methods.find((entry) => entry.name === name)).filter(Boolean);
  const recordedMethod = reproduction ? cited[0] : null;
  const relative = ({ path }) => path.startsWith(`${target_dir}/`) ? path.slice(target_dir.length + 1) : path;
  const modules = files.filter((file) => {
    const path = relative(file);
    return /\.(?:m?js|ts)$/.test(path) && !/\.(?:test|spec)\./.test(path) && !/^(?:fixtures|tests|evals)\//.test(path);
  });
  const local = new Set(cited.flatMap((method) => Object.values(method.modules ?? {}).map(({ path }) => path)));
  const paths = [];
  let remaining = SOURCE_BUDGET;
  // Put the observed method's modules ahead of other source files.
  const extra = new Set(selected?.paths ?? []);
  const preferred = [...modules.filter(({ path }) => local.has(path)),
    ...files.filter(({ path }) => extra.has(path))];
  for (const file of preferred) {
    if (paths.includes(file.path) || file.bytes > remaining || paths.length === BUNDLE_LIMIT) continue;
    paths.push(file.path);
    remaining -= file.bytes;
  }
  let instructionRoom = reproduction ? 0 : INSTRUCTION_BUDGET;
  for (const file of files) {
    const name = relative(file);
    if ((name !== "SKILL.md" && !/^references\/[^/]+\.md$/.test(name)) || paths.includes(file.path)
      || file.bytes > instructionRoom || paths.length === BUNDLE_LIMIT) continue;
    paths.push(file.path);
    instructionRoom -= file.bytes;
  }
  const captured = paths.length > 0
    ? await ctx.read((await ctx.tool("fs.read_bundle", {
        paths, max_bytes: SOURCE_BUDGET + (reproduction ? 0 : INSTRUCTION_BUDGET - instructionRoom), on_missing: "report",
      })).file_read_bundle)
    : { files: [] };
  const snapshots = captured.files.filter((file) => !file.truncated);
  const numbered = snapshots.map(({ path, contents }) => ({
    path,
    lines: (contents.match(/[^\n]*\n|[^\n]+$/g) ?? []).map((line, index) => `${index + 1}: ${line}`).join(""),
  }));
  const actual = evidence?.expectation?.actual;
  const literal = typeof actual === "string" ? JSON.stringify(actual) : null;
  const locations = literal === null ? [] : snapshots.flatMap(({ path, contents }) =>
    contents.split("\n").flatMap((text, index) => {
      const assignment = text.indexOf(" = ");
      return assignment >= 0 && text.slice(assignment + 3).trim().replace(/;$/, "") === literal
        ? [{ path, line: index + 1, text }]
        : [];
    }));
  const capturedPaths = new Set(snapshots.map(({ path }) => path));
  // A source file can implement several methods. Give the author the
  // contracts and cases for the code it actually has.
  const visible = recordedMethod ? [recordedMethod] : methods.filter((entry) =>
    cited.includes(entry) || Object.values(entry.modules ?? {}).some(({ path }) => capturedPaths.has(path)));
  const visibleNames = new Set(visible.map(({ name }) => name));
  const visibleExamples = (examples ?? []).filter(({ case: fixture }) => visibleNames.has(fixture.method));
  // Only show the cited root's recorded result producers. Packet names come
  // from the method inspection, so this view removes their recorded envelope
  // without guessing from the value's keys. The original events stay intact.
  const result = {};
  if (evidence?.recorded && recordedMethod) {
    for (const [name, value] of Object.entries(evidence.result ?? {})) {
      result[name] = recordedMethod.packets?.[name] ? value.data : value;
    }
    const root = `runx:run:${evidence.recorded.run_id}@`;
    for (const { address, event } of events) {
      if (!address.startsWith(root) || event.kind !== "step" || !event.succeeded || !recordedMethod.result_from?.includes(event.step_id)) continue;
      for (const [name, value] of Object.entries(event.output ?? {})) {
        if (!recordedMethod.outputs.some((output) => output.name === name)) continue;
        const observed = recordedMethod.packets?.[name] ? value?.data : value;
        if (observed !== undefined) result[name] = observed;
      }
    }
  }
  const { result: _recordedResult, correction, ...authoringEvidence } = evidence ?? {};
  if (correction) {
    const after = correction.after?.test;
    authoringEvidence.correction = {
      ...(!recordedMethod ? { candidate: correction.candidate } : {}),
      rejection: correction.rejection,
      cases: after ? after.cases.filter((entry) => entry.status !== "passed") : correction.before?.test?.cases,
      report: correction.report,
    };
  }
  const recordedEvidence = recordedMethod && evidence.expectation ? {
    input: evidence.inputs,
    feedback: evidence.events?.find((entry) => entry.event?.outcome?.status === "declined")?.event.outcome.reason,
    decision: evidence.recorded,
    correction: authoringEvidence.correction ?? null,
    expectation: evidence.expectation,
    source_location: locations.length === 1 ? locations[0] : null,
  } : null;
  return {
    source: {
      contract: cited[0] ? {
        method: cited[0].name,
        description: cited[0].description,
        ...(recordedMethod ? { output_schema: recordedMethod.output_schema } : {}),
      } : null,
      files: numbered,
      paths: (recordedMethod ? snapshots : files).map(({ path }) => path),
      methods: recordedMethod
        ? [{ name: recordedMethod.name, modules: recordedMethod.modules, result_from: recordedMethod.result_from, outputs: recordedMethod.outputs }]
        : visible.length ? visible : methodIndex,
      examples: recordedMethod
        ? visibleExamples.map(({ case: fixture }) => ({
            name: fixture.name,
            inputs: fixture.inputs,
            agent_answers: fixture.host?.answers,
            expect: fixture.expect,
          }))
        : visibleExamples,
      inspection_error: target?.error ?? null,
      recorded_method: recordedMethod?.name ?? null,
      result,
    },
    reproduction,
    evidence: authoringEvidence,
    recorded_evidence: recordedEvidence,
    bound: Boolean(recordedEvidence),
  };
}

/** Turn the author's proposed changes into the existing native draft packet. */
export function finalizeRepair({ answer }) {
  const files = new Map();
  for (const { path, start_line, end_line, new: replacement } of answer.edits ?? []) {
    if (!files.has(path)) files.set(path, []);
    const line_count = (end_line ?? start_line) - start_line + 1;
    const text = replacement && !replacement.endsWith("\n") ? `${replacement}\n` : replacement;
    files.get(path).push({ start_line, line_count, new: text });
  }
  return {
    change_draft: {
      schema: "runx.skill.change_draft.v1",
      decision: answer.decision,
      summary: answer.summary,
      edits: [...files].map(([path, edits]) => ({ path, edits })),
      writes: answer.writes ?? [],
      deletes: answer.deletes ?? [],
      tests: answer.tests ?? [],
      ...(answer.regression ? { regression: answer.regression } : {}),
    },
  };
}

export function finalizeRecordedRepair({ answer, source, reproduction, evidence }) {
  const writes = answer.decision === "write";
  if (writes && (typeof answer.path !== "string" || !answer.line
      || typeof answer.replacement !== "string" || /[\r\n]/.test(answer.replacement))) {
    throw new Error("a recorded repair needs one replacement line at an exact path and line number");
  }
  const method = source.recorded_method.toLowerCase().replace(/[^a-z0-9]+/g, "-");
  const suffix = reproduction.receipt_id?.slice(-12);
  const name = suffix ? `${method}-repair-${suffix}` : `${method}-repair`;
  return finalizeRepair({
    answer: {
      decision: answer.decision,
      summary: answer.summary,
      edits: writes ? [{ path: answer.path, start_line: answer.line, new: answer.replacement }] : [],
      ...(writes ? {
        regression: {
          name,
          at: evidence.expectation.at,
          exact: evidence.expectation.exact,
        },
      } : {}),
    },
  });
}

/** Bind and check the exact bundle before the parent step can offer it for approval. */
export async function checkedCandidate(ctx, { mode, authoring_context, brief }) {
  const improve = mode === "improve";
  const { target_dir, script_call } = brief;
  let correction;
  for (let attempt = 0; attempt < 2; attempt += 1) {
    const candidate = improve
      ? await ctx.skill(".#draft", {
        ...brief,
        ...(correction && { evidence: { ...await ctx.read(brief.evidence), correction } }),
      })
      : await ctx.skill(".#author-candidate", { brief: { ...brief, correction } });
    const change_draft = await ctx.read(candidate.change_draft);
    try {
      const { change_bundle } = await ctx.tool("runx.skill.bind", {
        mode,
        authoring_context: await ctx.read(improve ? candidate.authoring_context : authoring_context),
        change_draft,
        ...(script_call && { script_call: await ctx.read(script_call) }),
        ...(improve && { reproduction: await ctx.read(candidate.reproduction) }),
      });
      const bundle = await ctx.read(change_bundle);
      await ctx.tool("runx.skill.check", {
        target_dir, mode, change_bundle: bundle,
      });
      return { ...candidate, change_draft, change_bundle: bundle };
    } catch (rejection) {
      if (rejection?.code !== "failed" || attempt === 1) throw rejection;
      correction = { candidate: change_draft, rejection: rejection.message };
    }
  }
}
