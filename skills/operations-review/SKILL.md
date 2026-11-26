---
name: operations-review
description: Review bounded project or account state, prioritize useful next work and return exact existing execution routes with their evidence and authority requirements.
---

# Operations Review

Review a project, workspace or account from a bounded operating snapshot.

This skill is the generic operations desk layer. It turns a state snapshot, an
operator objective, and receipt-backed evidence into one safe ops desk packet:
what is happening, what needs attention, what can be checked read-only, what
requires approval, which governed lane should execute, and how success will be
verified.

It is not the authority and it is not a second CLI. It does not replace domain
skills from the registry (release, payments, board and thread products, and the
like), provider-specific adapter skills, hosted API routes, repository
workflows, or deploy commands. It routes to the existing interface with the smallest
sufficient context and stops before any consequential act that lacks the right
gate.

## What this skill does

The default `operate` method reviews an already-supplied snapshot. The explicit
`operate_from_projection` method can read a product's own stream before
review. Neither owns the product state or a continuing work lifecycle. Both classify findings,
rank the next action, select the governed lane, name blockers, prepare reviewable approval text when the execution owner requires a human decision, and state the
receipt/effect/readback that will prove success.

It is useful before an action and after an action:

- before action, it turns state into proposals and approval requests;
- after action, it assesses supplied receipt and projection evidence. The host uses native receipt verification or the owning provider reader first; this review does not independently verify an effect.

The model may diagnose and write the operator rationale. The mutation itself
must be a deterministic handoff to an existing skill method, CLI command, hosted
API route, workflow, or provider tool.

When the desk should start from durable state, use `operate_from_projection`.
That method reads one key of another package's stream through the store's
`key.inspect` first, naming that `package`, `stream` and `key`, then passes the
key's version and newest event as the dashboard snapshot. A package's stream is
its own, so the read is admitted only under a term the run's authority states
for it, and the desk never writes it. The store instance decides whether state
lives in SQLite, Postgres or Redis.

## When to use this skill

- An operator asks an agent to manage a project, workspace, product, account,
  or other bounded operating surface.
- A dashboard needs an agent-readable plan from the current projected state.
- A runbook needs to decide between read-only checks, proposals, approval-gated
  actions, and post-action verification.
- A product-specific operator skill needs a generic cockpit spine instead of
  inventing its own action model.
- runx needs to dogfood its own release, registry, hosted, receipt, or provider
  operations through the same governed lanes it exposes to users.

## When not to use this skill

- To execute a live mutation directly. Route to the named governed lane.
- To duplicate a CLI command, release script, GitHub workflow, hosted endpoint,
  registry client, or provider SDK.
- To bypass a human gate because the agent or UI believes the action is obvious.
- To replace a domain skill from the registry, such as `message` or `release`,
  a payments lane, or a connector.
- To operate from stale, missing, or unverifiable state while claiming readiness.
- To put secrets, private keys, raw customer lists, or provider dumps into the
  ops desk packet.

## Operating Model

The calling product owns this sequence:

```text
snapshot -> findings -> proposals -> approval -> governed lane -> receipt -> projection
```

The manager dashboard and the agent must read the same state and emit the same
action families. A button click and an agent plan are different interfaces over
the same governed lane, not separate backdoors.

## Delegation Model

Ops desk packets name existing execution surfaces; they do not implement them.

- `release` owns release preparation, approval, publish handoff, and
  post-release verification.
- `receipt-query`, `receipt-audit`, and `run-history` own proof questions.
- `message` owns email, sent and received through the selected mail connector;
  `slack` owns Slack posts and replies. Social delivery belongs to the account's
  platform skill and its native authority.
- `pay`, `charge`, `refund`, and `invoice-pay` own money movement.
- Project skills own product vocabulary and product-specific actions.
- CLI commands, hosted API routes, and GitHub workflows remain deterministic
  execution interfaces. The operator skill may cite them as handoff targets but
  must not clone their behavior in prose.

If no existing lane can perform the action cleanly, return `needs_input` or a
product gap. Do not invent a private workaround.

## Procedure

1. Scope the objective.
   - Identify the workspace, project, account, surface, time window, and whether the ask is
     read-only, proposal-only, or execution-prep.
   - Read `project_profile` or `operator_policy` as context, not authority.
   - If the operating scope or objective is ambiguous, return `needs_input`.

2. Classify state from evidence.
   - Use `dashboard_snapshot`, `receipt_summary`, `effect_summary`, and
     `provider_status` when present.
   - Treat missing evidence as missing. Do not infer success from UI state alone.
   - Separate health, money, communications, provider mutations, access,
     deployment, and incident signals.
   - For review, registry, publication, bounty, or marketplace work, classify
     whether the artifact is real, useful, complete, and valuable. A reachable
     artifact with no credible user, maintainer, operator, public proof, or
     marketing value is not ready.
   - If using `operate_from_projection`, treat the read key as the
     dashboard snapshot. A key at version 0 is not an error, but it should
     usually produce `needs_input` rather than fake readiness.

3. Route to governed lanes.
   - Route the action being proposed now, not the broader subject of the
     objective, to a lane whose method does that action. Requirements of a
     possible later effect do not block a current read that does not need
     those credentials, approval or provider bindings.
   - Reuse a retained inspection when it establishes the exact proposed method.
     Otherwise inspect that skill with `skill.inspect` before naming its
     method and inputs; use one targeted `skill.search` only when the owner
     is unknown. Inspection is read-only and does not execute the route. If no
     useful action is supported, return no proposal or next-step lane; do not
     search the registry merely to fill the packet.
   - Release questions route to `release` plus the project release profile and
     existing release workflow/commands.
   - Audit questions route to `receipt-query`, `receipt-audit`, `run-history`,
     or `least-privilege`.
   - Email routes through `message`, Slack through `slack`; social delivery routes through the account's platform skill.
   - Payment collection, payout, refund, chargeback, or target changes route to
     the matching payment lane.
   - Board, thread, and provider actions route to the product's own governed
     skill from the registry or a connector operation, such as `code-intake` or
     `github-issue-to-pr`.
   - Deploy and config changes route to the product-owned deploy lane.

4. Decide gates.
   - Read-only checks: no human approval.
   - Drafts, dry-runs, previews, and reports: no live-action approval unless they
     expose private data or broaden authority.
   - Live sends, payouts, refunds, customer-visible posts, provider mutations,
     target changes, credential changes, deploys, destructive actions, and broad
     audience decisions: explicit approval required.
   - A review verdict, recommendation, or green dry-run is not payment approval.
     Money movement needs a separate approval prompt naming the amount, recipient,
     rail, target class, and verification receipt expected after settlement.
   - Missing approval means `awaiting_approval`, not "ready".

5. Produce the ops desk packet.
   - Lead with the few issues an operator should act on now.
   - Name the exact lane for each proposed action.
   - Include the existing execution interface as a handoff, not as a duplicated
     implementation.
   - Include approval copy only when the operator could approve it safely.
   - Include verification steps that will prove the action happened.

6. Stop cleanly.
   - Return `needs_input` for missing scope, objective, identity, authority,
     evidence, approval, or target.
   - Return `refused` for requests to bypass gates, hide material facts, leak
     secrets, spoof receipts, mark unsettled money as settled, or send without a
     principal/audience/content digest.

## Edge cases and stop conditions

- **No project/workspace/account or objective:** return `needs_input`; there is
  no safe operating frame.
- **No projection or receipt evidence:** return `needs_input` or `unknown`
  status; do not convert silence into `ok`.
- **Requested action has unknown consequence:** stop at `needs_input` with the
  missing lane/consequence classification.
- **Money, public send, deploy, credential, target, destructive, or provider
  mutation without approval:** return `awaiting_approval`.
- **Approval text is too broad to approve safely:** return `needs_input` with the
  exact missing amount, audience, target, network, provider, or effect.
- **User asks to skip a gate, hide a blocker, forge a receipt, or mark state
  settled without proof:** return `refused`.

## Reference Loading

Load only the reference needed for the objective:

- Payments, payouts, refunds, payment rail adapters, reconciliation:
  `references/payments.md`
- Email, campaigns, notifications, customer/public communication:
  `references/communications.md`
- Receipt verification, ledger, trust roots, after-action proof:
  `references/receipts.md`
- Provider health, deploys, webhooks, credentials, outages:
  `references/providers.md`
- Manager dashboard state, projections, and action list design:
  `references/dashboard.md`
- Delegation, project profiles, CLI/workflow handoff, and dogfooding rules:
  `references/delegation.md`

## Outputs

The `operate` methods return one `ops_desk_packet`, the
`runx/operations-review.desk.v1` packet: the decision (`ready`,
`awaiting_approval`, `needs_input` or `refused`), the scope,
objective and mode, the dashboard state per area, evidence-backed findings,
proposals with their consequence, approval, verification and execution lane,
the ordered next steps, refusals, missing inputs and the success checkpoint.
`review-action` returns the `runx/operations-review.action_review.v1` packet.

## Decision rules

- Prefer one clear next action over a dashboard dump.
- Never bury a required approval in prose; put it in `approval_prompt`.
- Never expose tokens, API keys, raw customer lists, private wallet keys, or
  provider response dumps.
- Never claim a state is settled, sent, deployed, paid, or refunded without a
  receipt/effect/readback reference.
- Never route a public artifact, skill, bounty result, or docs deployment as
  ready when it lacks a credible real-world audience or durable public evidence.
- Never widen authority because a dashboard widget would be convenient.
- Never duplicate an existing CLI command, workflow, hosted endpoint, or domain
  skill in operator prose. Route to it.
- Keep product-specific policy in product context. Keep this skill generic.

## Inputs

- `objective` (required): operator request, e.g. "check payments and unblock
  funding", "prepare a campaign send", or "review stuck receipts".
- `scope` (required): the project, workspace, account, product, or bounded
  surface being operated.
- `dashboard_snapshot` (optional): JSON summary of current projected state.
- `receipt_summary` (optional): JSON or prose receipt/effect summary.
- `provider_status` (optional): JSON or prose provider health/account state.
- `approval_context` (optional): existing operator approvals, denials, or
  policy gates.
- `operator_policy` (optional): project-specific constraints and lane names.
- `project_profile` (optional): project topology, existing interfaces, and
  verification expectations. It is context, not authority.
- `requested_action` (optional): preselected action lane or dashboard action id.

## Worked example

Input: "Check payment readiness and tell me what to do next" with a dashboard
snapshot showing healthy quote/readback state, three funded items, no unfunded
approved items, and one rail adapter webhook status `needs_review`.

Output: `decision: ready`, money status `ok`, providers status
`needs_attention`, one warning finding for rail webhook readiness, and one
proposal routing to `provider.webhook_check` with no money movement. It does
not propose marking anything funded, because no unfunded approved item is
present and the latest funding receipt is already verified.

## Agent task: operations-review

Uses: [Operating Model](#operating-model), [Delegation Model](#delegation-model), [Procedure](#procedure), [Edge cases and stop conditions](#edge-cases-and-stop-conditions), [Reference Loading](#reference-loading), [Decision rules](#decision-rules).

Return one runx/operations-review.desk.v1 for the objective and scope. Summarize
only the dashboard areas the supplied evidence actually covers. Omit unobserved
areas. An empty list establishes what that list recorded within its coverage,
and says nothing about other activities or overall health. In each finding cite
the supplied field that establishes the claim.

Decide whether there is useful work before looking for a route. If you have
no action to propose, return empty proposals and ordered_next_steps and
complete without a registry read. Otherwise resolve the smallest useful action
to its existing governed lane. Reuse its retained inspection when supplied.
Inspect the known lane directly, or search once if the owner is unknown.
Include only prerequisites of the action you propose now. For
each consequential proposal include an execution handoff naming the existing skill, CLI command,
hosted API, workflow, provider tool, or manual gate that should execute it; never duplicate that
implementation in operator prose. Read-only checks do not need approval. Live sends, payouts,
refunds, public/provider mutations, target changes, credential changes, deploys, release
publishes, destructive actions, and broad audience decisions must stop at awaiting_approval
until the actual execution owner resolves its native approval gate. approval_context is evidence for review, never a grant. Never expose secrets, raw customer lists, wallet
private keys, tokens, or provider dumps. Never claim settled, sent, paid, refunded, deployed,
released, or fixed without a receipt, effect, or provider readback expectation. Return
needs_input for missing scope/objective/evidence/authority/approval or missing execution lane;
return refused for gate bypass, forged proof, secret leakage, or hidden private workarounds.

## Agent task: operations-review-action-review

Uses: [Delegation Model](#delegation-model), [Edge cases and stop conditions](#edge-cases-and-stop-conditions), [Decision rules](#decision-rules).

Review one proposed ops desk action. Classify its consequence, approval requirement, blockers,
and verification evidence. If the proposal moves money, sends publicly, mutates a provider,
changes targets or credentials, deploys, publishes a release, deletes, or broadens authority,
require explicit approval. Require an execution handoff that names an existing skill, CLI
command, hosted API, workflow, provider tool, or manual gate; do not accept bespoke
operator-prose implementations. Return ready only when the action packet is sufficiently bounded
and the evidence and execution route are present. Ready means reviewable, not authorized to execute. Return awaiting_approval when the action is
well-bounded but approval is missing. Return needs_input for missing target, amount, audience,
principal, receipt/effect, lane, or execution handoff. Return refused for gate bypass, forged
state, secret leakage, or hidden private workarounds.

## State and continuation ownership

This is one bounded review. The calling product supplies its current work and
state, or selects the explicit read adapter. Host products own continuing
objectives, assignments, schedules and recovery. A proposal is
not an approval, and a caller-supplied approval record cannot authorize a runx
act. The named execution owner checks actual grants, policy and approval and
returns its own receipt. Pass that evidence into a later review without
repeating the effect. For roster-based assignment preparation use
`team-delegate`; it returns proposals without storing a second work lifecycle.
