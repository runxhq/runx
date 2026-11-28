---
name: github-issue-triage
description: Read GitHub issues from bounded provider evidence, rank a queue, and answer what an issue asks from what the maintainer can say, as an unsent comment in those words or a hold, without silently mutating the repository.
---

# GitHub Issue Triage

Turn a noisy issue queue into one evidence-backed next action. The skill helps a
maintainer decide which thread deserves attention and how to respond without
silently mutating a repository or inventing state that is not present in the
thread snapshot.

Discovery and response are separate jobs. The default `provider-respond` method
reads one issue through the GitHub instance selected here, the signed-in `gh`
session or a stored token, binds the returned snapshot and readback into the
receipt, and answers what it asks from what the maintainer can say: an
unsent comment in those words, or the open asks held for the maintainer. `discover` and `respond`
remain explicit supplied-evidence lanes for offline queues and replay. Every
analysis lane stops at a draft. Select `post` explicitly to consume that exact
packet under a scoped comment grant and require provider readback without
repeating triage.

## Composes

<!-- Generated from the native closure; run pnpm core-skills:composes:generate. -->

- `reply#read`

## When to use it

Use the default method when the operator has a repository and issue number and
wants current provider-grounded evidence. Use `discover` for a supplied issue
queue and `respond` when an exact snapshot is already available or a receipt is
being replayed. Use `code-intake` when the material must first become an
engineering change request, and `github-issue-to-pr` only after explicit promotion to
implementation.

Do not use the analysis methods to close, label, assign, comment on, or promise
work in a repository. They prepare the maintainer decision and draft only; the
explicit `post` method performs only the exact accepted comment.

## Evidence and provider boundary

Every candidate and response is bound through runx's native data digest to the
exact issue snapshot or bounded snapshot set. `provider-respond` obtains that
snapshot through `github/issue.read` with `repo.read`, and the provider
operation remains in the sealed run alongside the draft. `post` comments
through `github/comments.create`, which completes only when the read-back
comment matches the exact accepted body. Supplied snapshots are labelled as
such rather than promoted to provider readback.

A comment is never written by a model. `reply#read` reads the issue once: it
lists what the issue asks, each ask quoted, and matches each to the `facts`
the maintainer supplied. Every ask answered gives a comment made of those
facts' own words, in the order asked. An ask none of them answers holds the
issue for the maintainer, with the open ask quoted. So a comment can't claim
a fix, a release or an investigation the maintainer didn't state.

## Inputs and result

`discover` accepts a bounded `issue_snapshots` set, a selection `query`, and
optional maintainer constraints. It returns a ranked triage queue whose ids and
rationales bind to the admitted snapshot index.

`provider-respond` accepts `owner/name`, an issue number, and `facts`: what
the maintainer can say, each as it would be posted, such as a confirmed
cause, a fix, a release or a passage of the project's docs. `respond` accepts
the same facts with one already obtained `issue_snapshot`. Both return the
issue's profile, each ask as it was settled, the open asks and the unsent
comment, with `delivery_status: not_sent`. `decision` is `draft_ready` when
every ask is answered, `held` when one is open, and `nothing` when the issue
asks nothing. The provider status distinguishes live readback from supplied
evidence.

## Stop conditions

- An issue that asks what no supplied fact answers is `held`: the maintainer
  answers it, and nothing is drafted in their place.
- Reject issue ids, repository state, labels, commitments, or completed work not
  present in the admitted snapshot.
- Refuse when no GitHub instance is selected, or the selected one cannot read
  the issue; the skill never handles a raw token.
- Keep mutation out of the analysis lanes. An accepted draft moves explicitly
  to `post`, which requires scoped GitHub comment authority and provider
  readback.

## Example

A queue contains a reproducible regression, a broad feature request, and a stale
question. Discovery can prioritize the regression and explain why. Given the
fact "Fixed in 2.3.1: upgrade, or restart the agent", a response to "is this
known?" is that sentence. With no such fact the issue is held with the
question quoted: it can't say "fixed in the next release" unless the
maintainer supplied it. Posting requires the separate `post` invocation and
its comment-scoped grant.

## Agent task: github-issue-triage-discover

Uses: nothing else of this manual.

Rank only issues in the supplied index. Return bounded candidates and the
selection rationale an operator needs to review the ranking. Never invent issue
ids, provider state, promises, or completed work.
