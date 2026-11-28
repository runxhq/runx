---
name: support-triage
description: Answer a customer request from supplied product evidence, as an unsent reply in the documentation's own words, or hold it for the desk that can settle it.
---

# Support Triage

Turn one customer request into a support decision: what it asks, which of
your documents answers each ask, and which team takes what the documents
don't settle. A request the documentation answers comes back as an unsent
reply made of the documentation's own sentences. Anything else is held, with
each open ask in the customer's words.

Use this after collecting a thread from your help desk, inbox or chat
provider. Pass that thread and the relevant product documentation directly;
the skill does not fetch the conversation again. With no documentation it
still says what the request asks and where it goes, and writes no answer.

## Composes

<!-- Generated from the native closure; run pnpm core-skills:composes:generate. -->

- `reply#read`

## From request to decision

1. Supply `support_request` with a stable `source`, its `body`, and an
   optional subject and customer hints. Include only the account information
   this decision needs.
2. Supply current `product_evidence` as `{source_id, text}` entries: the
   passages as you would send them, each with a unique reference.
3. `reply#read` reads the request once. It lists what the request asks, each
   ask quoted from it, and matches each to the passages that answer it or to
   one of the desks: engineering for a fault in the product, billing for a
   wrong charge, a refund or an invoice, account review for a locked or lost
   sign-in, abuse review for abuse of the service.
4. Code settles it. Every ask answered gives a reply: the matched passages,
   in the order asked, each said once as it stands. An ask nothing answers
   holds the request for a person. A desk called for holds it for that desk.
   A request that asks nothing gets no reply.

No model writes a sentence of the reply, so it can't say what your
documentation doesn't. One request can ask several things: each ask is
settled by itself, and a request with one answered question and one open
one is held with both shown.

## Inputs and useful context

`support_request` requires `source` and a nonempty `body`; `subject`,
`customer_name` and `customer_email` are optional hints, not verified
identity. `product_evidence` defaults to an empty array. `footer` is the
sign-off a reply ends with.

For example, a customer asks what to do after adding DNS records. If the
supplied guide says "Open Settings > Domains and select Verify," that
sentence is the reply. Without the guide the request is held with the
question quoted. If the same message also asks for last month's charge to be
refunded, billing is named and nothing is sent.

## Result and handoff

`support_triage_packet` uses `runx/support-triage.reply.v1`. `decision` is
`ready` when a reply is assembled, `held` when an ask is open or a desk is
called for, and `nothing` when the request asks nothing. It carries each ask
with what settled it, the open asks, the desks called for, the evidence (the
customer's quoted words and each passage the reply says), an optional
`{subject, body}` email draft, and digests of the request and the product
context.

`delivery_status` is always `not_sent`. A draft can pass to `message#send`
by email, or `slack#reply` in a Slack thread, with its intended recipient,
conversation reference and evidence. That operation owns delivery authority,
approval, retry handling and readback. Engineering work can pass to
`code-intake`; a billing or account review goes to its owner. The skill
creates none of those tasks and claims no downstream route has run.

A reply says only what the supplied passages say. It doesn't check that a
passage is current or true: review outdated documentation and consequential
advice before sending.
