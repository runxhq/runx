---
name: skill-review
description: Inspect, safely test, and assess one runx skill package for capability, trust, and operator readiness. Use when deciding whether to adopt, improve, reject, install, or publish a skill; its evidence-only assess method is available when native test evidence already exists.
---

# Skill Review

Evaluate whether one skill actually helps an operator. The default method passes
a local package to native `runx.skill.validate`, which parses and inspects the
exact package and safely replays eligible planning/read tests without operator
credentials. Its single assessment turn can read relevant implementation through
`fs.read_bundle`; execute-capable targets are inspected, never run automatically.
A passing authored test is mechanical evidence, not a usefulness verdict.

This skill does not mutate the package, publish a report, install a package, or
manufacture missing evidence. Use `assess` directly when a caller already has a
bounded evidence pack. That phase offers no filesystem or provider tools and does
not replay the test. Source references without their contents or meaningful
execution evidence may require more evidence; they are not permission to fetch.

## Composes

<!-- Generated from the native closure; run pnpm core-skills:composes:generate. -->

- `agent#read`

## Procedure

1. Resolve a workspace- or owning-skill-relative package path and capture its
   native capability and readiness envelope. Registry or marketplace material
   must first be installed or supplied as a bounded evidence pack; this skill
   does not fetch it implicitly.
2. Run the native test only when the skill's execution is `read` or `plan`.
3. Compare the advertised job with the actual default inputs, implementation,
   deliverable and recovery path. In the direct method, read the relevant manual,
   manifest, domain modules and contracts named by the native source closure
   through `fs.read_bundle`. Use the native resolved package path and normal
   workspace/owning-skill containment. Preserve each read digest and partial flag;
   do not read unrelated data or credentials. Reuse source already present in the
   evidence pack instead of reading it again. Skill descriptions alone do not
   establish implementation behavior.
4. Separate native test results, provider readback, supplied assertions, and
   unverified claims.
5. Start from an ordinary request. State what the caller must still supply or do,
   what useful work the skill actually finishes, and whether a downstream workflow
   can reuse its output without duplicate reads, judgment, effects or authority.
   Identify a thin wrapper, missing advertised operation, unused result or invented
   prerequisite explicitly. Assess stop behavior, authority, provenance and recovery.
   Separate declared evals and supplied fixture answers from actual
   completed jobs. Native receipts establish recorded execution, not semantic truth.
6. Return `needs_more_evidence` when the evidence cannot support a trust
   decision. Never upgrade a parse result or prose claim into execution proof.
7. Recommend `adopt`, `adopt_with_caveats`, `improve`, or `reject`,
   naming the evidence and blocking gaps behind the decision.

## Measuring a released package

`triggers` and `evals` measure a released package, named by its registry
reference, `<publisher>/<name>@<version>`, from the registry the run reaches
(`RUNX_REGISTRY_URL`). The package is read into runx's cache, never into the
workspace, and its eval queries and evals come from its inspection. The
evidence pins the package by its distribution digest, the one digest every
published, bundled or served copy of it carries, which a source directory
doesn't have: a measurement of anything but a released copy is refused.

To measure a package under development, publish it to a local registry
registry first. From a runx checkout, this publishes every package under
`<repository>/skills` as `checkout/<name>` and prints the environment a run
reaching it takes:

```sh
cargo run --manifest-path crates/Cargo.toml -p runx-runtime --example runx-checkout-registry -- --root <repository>
```

A local registry's packages are `community`, below the `verified` rule the
`agent` skill's turns load under, so a turn's load of one waits on your
trust. State it ahead, once for each package a measurement loads:

```sh
runx trust checkout/<name>@<version>
```

Then measure `checkout/<name>@<version>` with that environment.

## Measuring selection

`triggers` measures how often a host selects the package for each request in
its eval queries. Each request is worked by fresh turns of the `agent`
skill's `read` method, `repeats` of them (3 when absent), on whatever host and
model work this run's turns: run it with `--drive` and the model you name in
`runx config`, or from a host attached to the run. A turn selected the package
when the run's record shows a load in that turn that bound the package's
distribution digest, whether the load completed or waits on the person's
trust. What a turn says it did is never the evidence, and a load of another
package, or of another copy with other bytes, doesn't count.

A request passes when the package is selected at least half the time and it
should be, or less than half the time and it shouldn't. The result is each
request's rate and the totals for each kind. A rate belongs to the host and
model that produced it, and is never blended with another's. The turns compete
against everything the host sees: the workspace's packages and the
registry `RUNX_REGISTRY_URL` names. Matching by digest means a turn that loads
an older published copy of the package hasn't selected the candidate, whose
description is what's measured.

## Running evals

`evals` runs each of the package's evals, `repeats` times (once when absent).
Supply `eval_ids` to run only those exact declared cases; unknown IDs are refused.
Each attempt runs in a fresh `attempt` turn under this run's authority. It
receives the exact measured package, optional method and caller request. It
offers loading and calling that subject, with no general file or search tools
that could perform the task in its place. Selection across skills belongs
to `triggers`. Each file an eval names, such as the prior run it builds on, is
given to its attempt as a context entry, which its turn reads by locator. No eval writes to the world: a scripted model's run uses provider
fixtures, and a real model's runs under `effects: none`, with its reads live
and recorded as live, so a write is refused at any depth.

Each attempt is judged by `grade`, a fresh turn given the eval, the attempt as
its record holds it (its outcome, each call's final typed target and outcome,
recorded steps, verified subject output contents and their artifact and receipt
references), the original admitted source context, and the eval's criteria set: its expected output, then each of its
expectations, every one required, made by a deterministic step, never by the
attempt or the grader. The grader returns a `runx.verdict.v1`, and the runtime
names `grade` as its evaluator. The run decides each verdict by the one rule
against the package at its distribution digest and that criteria set: `met`,
`not_met`, or `inconclusive` when a required check is left unanswered. A
verdict that judges something else, answers another set, or names another
evaluator is refused, and a refused verdict answers nothing, which isn't
`inconclusive`.

Before grading, the run requires a recorded skill call bound to the measured
package's distribution digest and, when the eval names a method, that method.
A summary, a load alone, another version, or another method does not establish
that the subject was exercised. Such an attempt is reported as refused without
a grading turn; it says nothing about whether the subject would pass. A bound
call that failed or was refused still goes to the grader, since refusal may be
the expected behavior. A passing grade remains scoped to the recorded output
and calls; it cannot establish an unattempted provider effect.

## Stop conditions

- Refuse evidence containing secrets, raw credentials, private customer data,
  private inbox content, or provider dumps.
- Do not recommend provider readiness without provider readback.
- Do not recommend publication from private previews, placeholder hosts, dead
  links, or unrelated parent domains.
- Return `needs_more_evidence` when no native inspection, test, receipt, or
  equivalent bounded source evidence is supplied.
- Reject capabilities that cannot be bounded, audited, or assigned a truthful
  terminal state.

## Output

- `capability_profile`: bounded capability, execution shape, and claimed effect.
- `trust_assessment`: evidence tier, caveats, and unsupported claims.
- `test_matrix`: passed, failed, skipped, and still-required checks.
- `recommendation_report`: decision, rationale, blockers, and next action.

## Inputs

- `skill` (required): local package path for the default method; any stable
  reference may label an evidence-only `assess` run.
- `evidence_pack` (optional for the default method, required for `assess`):
  inspection, test, receipts, docs, or source evidence. References are
  preferable to copied private bodies.
- `objective` (optional): decision the evaluation should support.
- `test_constraints` (optional): time, environment, or safety limits.

## Agent task: skill-review-assess

Uses: [Procedure](#procedure), [Stop conditions](#stop-conditions), [Output](#output).

Assess only the supplied evidence for one skill. Separate declared capability, native
inspection, test evidence, provider readback, supplied assertions, and unverified claims.
Check the happy path, stop or refusal path, authority, artifact or effect, provenance, and
recovery posture appropriate to the capability. Return needs_more_evidence when the packet
cannot support a decision. Never infer provider readiness from a parse result, local supplied
answer, or prose claim. Recommend adopt, adopt_with_caveats, improve, or reject with
concrete blockers.


The assessment output makes product value explicit. `capability_profile` includes
`skill`, `summary`, `operator_job`, `default_result`, `caller_work`,
`value_judgment` (`useful`, `thin_wrapper`, `incomplete`, or `unknown`),
`value_reason` and `composition`. `trust_assessment` separates `tier`, `caveats`,
`implementation_evidence` and `product_evidence`. Each `test_matrix` entry names
a check, its `passed`, `failed`, `skipped` or `required` status, and actual evidence.
`recommendation_report` includes `recommendation`, `rationale`, `blockers` and
`next_action`; use `needs_more_evidence` when source or useful-result evidence is
missing. Copy native evidence identifiers rather than inventing them. Do not use
`adopt_with_caveats` to hide a missing advertised core capability. A useful local
draft or analysis may be a complete job without a provider write, but its value
must be visible in the artifact and caller journey.

## Agent task: attempt

Uses: nothing else of this manual.

Exercise the package named by input `skill`. Load that exact reference and the
input `method` when present, or its default method otherwise. Read its manual
and input contract, then call the selected method to perform input `request`.
Use the supplied context as evidence and preserve it for the subject's call;
set that call's act purpose to the request. When constructing inputs, preserve
complete supplied objects, including extra fields the input schema allows.
Do not perform the subject's work
yourself or substitute another skill. End with a summary of the actual call's
result. If the call is refused or cannot be constructed, report that precisely;
a summary without the measured call cannot pass the evaluation.

## Agent task: grade

Uses: nothing else of this manual.

Judge the attempt against each criterion in the criteria set, from the
original supplied source context as well as the recorded subject result.
When reuse or preservation is required, compare with that original source;
accepting reduced caller inputs does not prove the original was preserved.
Read the attempt as its record holds it: its outcome, its result or failure, and each
call it made and how that ended. Answer every criterion: `met` when the record
shows the question answered yes, `not_met` with what was expected, what
happened and where when it shows no, and `inconclusive` when the record can't
say. Never answer from what the attempt says it did where its calls say
otherwise. A skill call is not itself evidence of provider I/O; inspect its
typed target, outcome, child steps and bound implementation. The supplied
implementation closure states capability, not proof that an effect occurred.
Judge the requested deliverable from native inline call outputs or verified
`outputs` contents, preserving
artifact and receipt references. An output marked `partial` or `read_error`
cannot prove a check requiring its missing contents. The host's summary is a
claim, never a substitute for the output or an evidence reference.
Return one `verdict`: `schema` `runx.verdict.v1`, the `subject` and
`criteria_set` exactly as given, an `assessments` entry per criterion with the
attempt's receipt as its evidence when it has one, and the whole by the rule:
`not_met` if any required criterion is, `inconclusive` if any is unanswered or
inconclusive, otherwise `met`. Don't name an evaluator: runx names it.
