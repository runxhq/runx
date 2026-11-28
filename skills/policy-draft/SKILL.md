---
name: policy-draft
description: Draft or tighten a runx operational policy from a governance brief, then validate the exact runx.operational_policy.v1 contract with the native policy engine. Use for repository/source/automation/owner policy design, fail-closed policy linting, or authority attenuation; never use this lane to widen an existing policy.
---

# Policy Draft

Produce one reviewable operational-policy proposal. Let the agent translate
intent into policy fields; let the native `policy.lint` tool decide whether the
exact in-memory result is a valid runx policy.

## Workflow

1. Require concrete target repositories, source locators, owner routes, and an
   available automation. Return `needs_input` when any are unresolved.
2. Draft the smallest `runx.operational_policy.v1` that admits the stated work.
   Unspecified work remains denied.
3. When `existing_policy` is supplied, preserve its target/source/automation set and
   only attenuate authority. Do not add locators, actions, targets, sources, or
   automations; do not lower confidence or weaken human gates.
4. Pass the draft to the deterministic validation step. Never author or trust an
   agent-supplied lint verdict.
5. Native `data.compare` checks retained identity, provider/kind, owner routing,
   branch, dedupe and opaque adapter settings. Those settings must remain equal:
   this generic lane cannot infer whether changing them narrows authority.
6. Return `ready` only when native lint and that comparison pass. A native failure or attempted
   widening returns `reject` with structured findings.

## Native policy contract

Draft the exact contract consumed by `policy.lint` and the runx policy parser:

```yaml
schema: runx.operational_policy.v1
schema_version: runx.operational_policy.v1
policy_id: string
sources:
  - source_id: string
    provider: string
    allowed_locators: [string]
    allowed_actions: [string]
    source_thread:
      required: boolean
      publish_mode: reply | comment | none
      missing_behavior: fail_closed
    minimum_confidence: number     # optional
automations:
  - automation_id: string
    kind: string
    state: available | disabled | maintenance
    allowed_actions: [string]
    target_repos: [owner/repo]
    scafld_required: boolean
owner_routes:
  - route_id: string
    owners: [string]
    target_repos: [owner/repo]
targets:
  - repo: owner/repo
    automation_ids: [string]
    allowed_actions: [string]
    default_owner_route: string
    scafld_required: boolean
    base_branch: string            # optional
dedupe:
  strategy: source_digest
  key_fields: [string]
  on_duplicate: reuse | comment | block
outcomes:
  observe_provider: boolean
  verification_required: boolean
  close_source_issue: never | when_verified | when_terminal
  publish_final_source_thread_update: boolean
permissions:
  auto_merge: boolean
  mutate_target_repo: boolean
  require_human_merge_gate: boolean
```

## Stop conditions

- Missing repository, locator, automation, or owner evidence: `needs_input` with
  `policy: null`; native lint is not run.
- Proposed widening of an existing policy: `reject` before lint and identify the
  widened path.
- Native parse or validation failure: `reject`; never relabel it as ready.
- A request to widen authority: stop and route it to a separate explicit policy
  decision. This skill's existing-policy lane is attenuation-only.

## Output

The final `policy_proposal` contains:

```yaml
decision: ready | needs_input | reject
policy: object | null
validation:
  status: pass | fail | not_run
  engine: runx policy
  findings: [{ code, path, message }]
  readback: object | null
  reason: string
rationale: string
blockers: [string]
needs_input: [string]
success_checkpoint: object
```

The host supplies the actual current native-valid baseline; this is not authority
to replace a different installed policy. Existing sources, targets and automations
may be removed or their declared action/target sets narrowed. Confidence, required
review and verification cannot weaken, and a disabled or maintenance automation
cannot become available. Owner-route roster reordering is immaterial, but
changing its membership or unknown provider settings needs a separate explicit
policy decision.

The runtime receipt proves which draft was validated. It does not approve or
install the policy.

## Agent task: policy-draft-draft

Uses: [Workflow](#workflow), [Native policy contract](#native-policy-contract), [Stop conditions](#stop-conditions).

Draft one policy proposal using the exact runx.operational_policy.v1 contract described by the
skill. Return decision, policy, rationale, blockers, needs_input, and success_checkpoint. Do not
author a lint verdict: the next deterministic step invokes native `policy.lint`. If required
repos, source locators, owners, or automation bindings are missing, return needs_input with policy
null. When existing_policy is supplied, never add authority, targets, sources, automations,
locators, or actions; only tighten permissions, confidence, routing, and outcomes.
