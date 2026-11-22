---
name: cold-outreach
description: Prepare one relevant, evidence-bound cold email for an exact prospect using scoped brand and taste context, a first contact or a follow-up to its sequence, or first contact for each lead of a batch; hold unsafe or unsupported contact and leave delivery to an approved mail capability.
---

# Cold outreach

Prepare one evidence-bound first email or follow-up for human review.
`prepare` checks recipient policy and suppression, admits the source and
writing context, and verifies the draft. `batch` also enriches and qualifies
each lead. Both return a review or a specific hold. Delivery belongs to the
caller and requires approval of the exact content.

See [Operating cold outreach](references/operation.md) for setup, evidence,
memory, batch reuse, and follow-up rules.

## Composes

<!-- Generated from the native closure; run pnpm core-skills:composes:generate. -->

- `ghostwrite#admit`
- `ghostwrite#verify`
- `lead-enrichment#enrich`
- `lead-qualify#qualify`
- `memory#index`

## Agent task: cold-outreach-draft

Write to `prospect` as `sender`. Open directly with one admitted fact that
explains why this offer fits their work. State the result plainly and make one
small ask. Leave generic greetings and company descriptions out.
Write 60–120 words. The method appends the identity and opt-out footer.
Use a number, duration, price or date only when the email needs it. Copy the
complete quantity as the source states it, including any qualifier and unit.
Keep “roughly two weeks” in those words. Omit a quantity if you cannot quote it.
Treat an unproved need as a question. Write a truthful subject. Avoid
invented familiarity, results or urgency.

For a follow-up, keep the first subject, add one useful point the earlier
emails did not make, and keep it shorter than the first.

Return `content_draft` with `decision` and `draft`. A ready draft has `title`,
`body` and `claims`. List only material claims made in the subject or body,
each once with its exact source digest. The research brief guides selection.
Apply the relevant standing rules and supplied writing profiles. For each
supplied profile, record its exact packet digest, applied rules, and scope
judgment in `context_binding`. When no profiles were supplied, the binding has an empty `applied` list.

If the evidence supports no worthwhile angle, return `needs_more_evidence`,
`draft: null`, and a short reason in `review_checklist`.
