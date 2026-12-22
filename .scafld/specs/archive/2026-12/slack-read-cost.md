---
spec_version: '2.0'
task_id: slack-read-cost
created: '2026-12-22T02:43:51Z'
updated: '2026-12-22T02:46:40Z'
status: completed
harden_status: passed
size: small
risk_level: low
---

# Declare request costs for ordinary Slack reads

## Current State

Status: completed
Current phase: none
Next: none
Reason: finalization receipt passed
Blockers: none
Allowed follow-up command: `none`
Latest runner update: 2026-12-22T02:46:40Z
Review gate: not_started

## Summary

Describe the observed zero per-request monetary cost of Slack message search and thread replies reads so a budgeted run can use those operations.

## Objectives

- none

## Scope

- connectors/slack/connector.yaml, skills/slack/tests/default-searches-messages.yaml and skills/slack/tests/reply-permalink.yaml

## Dependencies

- none

## Assumptions

- none

## Touchpoints

- connectors/slack/connector.yaml, skills/slack/tests/default-searches-messages.yaml and skills/slack/tests/reply-permalink.yaml

## Risks

- none

## Acceptance

Profile: standard

## Phase 1: Declare request costs for ordinary Slack reads

Status: completed
Dependencies: none

Objective: Describe the observed zero per-request monetary cost of Slack message search and thread replies reads so a budgeted run can use those operations.

Changes:
- An isolated run of a capped workflow against a Slack provider fixture was blocked with cost_limit_exceeded because neither read declares a monetary quote. Both requests are ordinary Web API reads, subject to rate limits without an incremental USD charge. Slack search.messages and conversations.replies are already exercised by the connector. Its manifest owns observed per-request cost, as in connectors/github/connector.yaml. The runtime must continue refusing unpriced calls in budgeted runs. Do not change the budget, authority or kernel. Connector::safe_read still excludes process-backed reads. The operator will need to rebind the changed digest.
- Add a small explicit max_spend_micro_usd in each of the two existing fixture setups and demonstrate both fail on the original manifest and succeed once only messages.search and thread.read declare cost with usd_micro zero, per request and source observed. Use isolated fake connections only. Run all Slack skill cases including declined and approved writes. No real messages, tokens, product-specific code, new command or registry publication. Keep files, posts, replies, credentials, rate limits, executable code and version untouched.

Acceptance:
- [x] `ac1` command - Verify budgeted reads and existing approval cases
  - Command: `runx test ./skills/slack --json`
  - Expected kind: `exit_code_zero`
  - Status: pass
  - Evidence: exit code was 0
  - Source event: entry-20

## Rollback

- Restore scoped files. Keep all existing observations, source records, clocks, grants, authority and metrics unchanged.

## Review

Status: completed
Verdict: pass
Mode: discover
Provider: claude:claude-opus-5-5[1m]
Output: claude.mcp_submit_review
Summary: Pass. connectors/slack/connector.yaml:25 and :41 add `cost: {usd_micro: 0, per: request, source: observed}` to messages.search and thread.read only. The line sits after `verb: read`, as at connectors/github/connector.yaml:35. Both fixtures add setup.authority.max_spend_micro_usd: 1 (default-searches-messages.yaml:5, reply-permalink.yaml:8), so each case runs under a budget. Declaring zero cost does not make these reads safe reads: ConnectorManifest::safe_read (crates/runx-contracts/src/connector.rs:191-195) still excludes process-backed operations, so the guarantee about recovery after a crash is unchanged. No writes, credentials, scopes, other operations or runtime code changed. thread.reply.read stays unpriced, which harden recorded as an intended scope limit. ac1 (`runx test ./skills/slack --json`) is recorded as passing. No defects found.

Attack log:
- `connectors/slack/connector.yaml:25,41 vs connectors/github/connector.yaml:35`: Contract drift / convention: compare the cost declaration's shape and position with the existing precedent -> clean (Same field, same values and same position after verb. Only the two operations named in the spec changed. thread.reply, thread.reply.read, file.read, channel.post and channel.post.read are untouched.)
- `crates/runx-contracts/src/connector.rs:191-213 safe_read / run_by_a_process`: Regression: check whether zero cost turns process-backed reads into safe reads that are rerun automatically after a crash -> clean (safe_read requires !run_by_a_process. Both operations use implementation.process (tool: slack.api), so they stay outside safe_read as the spec requires. Feed validation (crates/runx-parser/src/connector.rs:151) is not involved because the Slack manifest declares no feeds.)
- `skills/slack/tests/default-searches-messages.yaml:5, skills/slack/tests/reply-permalink.yaml:8`: Testing gap: check that the fixtures actually run under a budget, so the cost declaration is exercised rather than skipped -> clean (Both set authority.max_spend_micro_usd: 1. Under a budget, an operation with no declared cost is refused, so these cases would fail without the manifest lines and pass with a 0 quote. The fixtures use fake process providers only, with no real tokens or messages.)
- `rg connectors/slack/connector.yaml → crates/runx-runtime/src/services/skill_packages/validation.rs:544`: Regression: look for pinned digests or embedded copies of the manifest that the edit could invalidate -> clean (The only consumer embeds the file with include_str!, so it picks up the new content automatically. No lock or digest pin for the Slack manifest was found. The operator rebinding the digest is expected and documented in the spec.)

Findings:
- none

## Self Eval

- none

## Deviations

- none

## Metadata

- created_by: scafld

## Origin

Created by: scafld
Source: plan

## Harden Rounds

### round-1

Status: passed
Started: 2026-12-22T02:44:23Z
Ended: 2026-12-22T02:44:23Z
Spec digest: 125744d051fead5f8cbf3fe23bfe0f8b1556199d2133eb1c0fe0ea81419d74ad
Verdict: pass
Provider: claude
Model: claude-opus-5-5[1m]
Output format: claude.mcp_submit_harden
Summary: Keep. The fix belongs in the Slack connector manifest. Each operation's manifest entry already holds its observed per-request cost, as in connectors/github/connector.yaml:35. The runtime refuses calls that have no price in budgeted runs (crates/runx-cli/src/command_spec/specs.rs:391), so declaring cost on messages.search and thread.read is the correct, smallest fix. The two fixtures can state a budget with setup.authority.max_spend_micro_usd, which skills/web-search/tests/bounded-discovery.yaml:7 already uses. Only advisories remain: the fail-before step is not captured by an acceptance check, and the spec says nothing about thread.reply.read, which calls the same conversations.replies API.
Shape decision: keep
True shape: Add the observed zero cost to the two Slack read operations in the connector manifest, the same field GitHub reads use: `cost: {usd_micro: 0, per: request, source: observed}` on messages.search and thread.read. Add an explicit budget to the two existing fixtures through setup.authority.max_spend_micro_usd so the suite proves that budgeted runs can make these reads.
Minimal plan: 1) In connectors/slack/connector.yaml, add the cost line to messages.search (line 22) and thread.read (line 37), placed after the verb line as in the GitHub manifest. 2) In skills/slack/tests/default-searches-messages.yaml and skills/slack/tests/reply-permalink.yaml, add setup.authority.max_spend_micro_usd with a small value. 3) Confirm both fixtures fail with cost_limit_exceeded before step 1 and pass after it. 4) Run `runx test ./skills/slack --json`.
Shared owner: connectors/slack/connector.yaml operation cost declarations, enforced by the runtime spend check (crates/runx-runtime/src/kernel/spend.rs)
Adapter boundaries: 
Required spec edits: 

Observations:
- design
  - Result: clean
  - Anchor: code:connectors/github/connector.yaml:35
  - Note: Alternatives tested. Reject/no-op fails: the runtime treats a missing quote as never free (crates/runx-cli/src/command_spec/specs.rs:391), so budgeted runs cannot make these reads without a declaration. Reframe fails: the manifest is the existing owner of per-operation cost, with precedent in the GitHub reads. Changing the runtime to default unpriced reads to free would break the stated invariant. Shrink fails: the change is already two manifest lines plus two fixture budgets. This check would have failed if cost were owned by the runtime or the kernel, or if the spec changed refusal behaviour. It does neither.
- scope
  - Result: advisory
  - Anchor: code:connectors/slack/connector.yaml:76
  - Note: thread.reply.read calls the same conversations.replies API but is deliberately left without a price. Budgeted runs that reply and then read the reply back will still be refused at the read-back step. That is acceptable given the narrow scope, but the spec could say the exclusion is intentional so a reviewer doesn't treat it as an oversight.
  - Question: Is leaving thread.reply.read unpriced intentional?
  - Recommended answer: State in Scope that thread.reply.read and the other operations stay unpriced on purpose, or include thread.reply.read because it uses the same API.
  - If unanswered: Proceed with only the two named operations.
  - Default: Proceed with only the two named operations.
- path
  - Result: clean
  - Anchor: code:skills/slack/tests/reply-permalink.yaml:7
  - Note: All three files exist. messages.search is at connector.yaml:22 and thread.read at :37, and neither has a cost line yet. The fixture setup blocks are at default-searches-messages.yaml:4 and reply-permalink.yaml:7. Fixtures can state a budget with setup.authority.max_spend_micro_usd, already used at skills/web-search/tests/bounded-discovery.yaml:7. This check would have failed if the fixture schema had no way to carry a budget.
- command
  - Result: clean
  - Anchor: code:skills/slack/tests/default-searches-messages.yaml:1
  - Note: `runx test ./skills/slack --json` runs every case in skills/slack/tests from the repository root, including the approved and declined post/reply cases, which matches the spec's demand to run all Slack cases.
- timing
  - Result: advisory
  - Anchor: spec_gap:Acceptance
  - Note: ac1 runs only after implementation, so it proves the post-change pass but not the required failure on the original manifest. That failure check is a one-time build step and should go into build evidence: run the budgeted fixtures before the manifest change and record cost_limit_exceeded.
  - Recommended answer: Record the pre-change cost_limit_exceeded output in build evidence. Do not add a permanent acceptance criterion for it.
  - If unanswered: Treat it as build evidence.
  - Default: Treat it as build evidence.
- rollback
  - Result: clean
  - Anchor: spec_gap:Rollback
  - Note: The change is declarative YAML in three files, so restoring them undoes it completely. Changing the manifest changes its digest, and the spec notes the operator must rebind it. That is the expected consequence and needs no further repair path.


## Planning Log

- none
