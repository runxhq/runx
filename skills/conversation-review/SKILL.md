---
name: conversation-review
description: Review one grounded provider-neutral conversation, or each conversation of a batch, and answer its latest message from what the sender can already say, as an unsent reply in those words, a hold for what nothing answers, or a coding request passed to engineering intake.
---

# Conversation Review

Review one bounded, freshly hydrated conversation for what its latest
message asks. The source-owning skill reads the thread first; this skill
answers from that supplied evidence. A message the sender can already answer
comes back as an unsent reply made of their own words. One that asks what
nothing answers is held, each open ask quoted. One that asks for a change to
the product is passed on as a coding request. It never sends, creates a work
plan, or changes a provider record.

Use this after an attention decision selects a specific conversation and its
source-owning skill supplies a normalized thread. Its message objects have
bounded `text` and optional identity, author, direction and occurrence
fields; nothing here parses a provider's payload. GitHub issues have
`github-issue-triage` for their repository-aware path. A PR discussion that
needs diff or code-review evidence must use a code-review path; this skill
alone cannot judge a diff. Keep the source locator and digest fixed. An
incomplete thread or a truncated body is held and read by nobody.

## Composes

<!-- Generated from the native closure; run pnpm core-skills:composes:generate. -->

- `reply#read`

## Procedure

1. Supply the message under review as `title` and `body`, its `thread`, the
   source binding, and whether the source reader proved the thread whole.
2. Supply `facts`: what the sender can say beyond what they already wrote in
   the thread, each as it would be sent. Their availability, a confirmed
   answer, a product fact.
3. `reply#read` reads the message once, with what passed before it. It lists
   what the message asks, each ask quoted, and matches each to a fact, to
   one of the sender's own earlier messages, or to engineering when it asks
   for a fault fixed or a change made in the product.
4. Code settles the review, first that applies. A change asked of the
   product is `coding`, with the words that ask it as `request_quote`. An
   ask nothing answers is `needs_context`, with each open ask. Every ask
   answered is `reply`: the matched facts and messages, in the order asked,
   as `draft_message`. Nothing asked is `no_action`.

No model writes a sentence of the reply. It says what the sender gave or
already said, so a call can be offered only at a time the sender's facts
name, and a status confirmed only as an earlier message of theirs put it.

`operate` composes the same review with the shared source and work
interfaces. It consumes `runx.source_packet.v1`, keeps the source binding,
and emits `runx.work_outcome.v1`. Its configured handoff routes may propose
an exact reply or a quoted coding intake; a missing route holds the
obligation. `batch` reviews each conversation of a batch on its own, and one
conversation's failure is that conversation's outcome.

The result, `conversation_packet` (`runx/conversation-review.review.v1`),
carries the status, the asks as they were settled, the open asks, the reply
or the coding quote, and the source binding it was read under.
`delivery_status` is always `not_sent`: a reply obligation stays open until
its delivery owner proves the effect.
