---
name: cold-outreach
description: Prepare one relevant, evidence-bound cold email for an exact prospect using scoped brand and taste context, a first contact or a follow-up to its sequence, or first contact for each lead of a batch; hold unsafe or unsupported contact and leave delivery to an approved mail capability.
---

# Cold outreach

Prepare one evidence-bound first email or follow-up for human review.
`prepare` checks recipient policy and suppression, admits the source and
writing context, checks there's a reason to write, and reviews and verifies the draft.
`batch` also enriches and qualifies each lead. Both return a review or a
specific hold. Delivery belongs to the caller and requires approval of the
exact content.

See [Operating cold outreach](references/operation.md) for setup, evidence,
memory, batch reuse, and follow-up rules.

## Composes

<!-- Generated from the native closure; run pnpm core-skills:composes:generate. -->

- `ghostwrite#admit`
- `ghostwrite#verify`
- `lead-enrichment#enrich`
- `lead-qualify#qualify`
- `memory#index`

## Agent task: cold-outreach-plan

If `follows` is present, the sequence has passed the contact checks.
Look for one concrete change supported by the evidence that the earlier
emails did not tell the reader. If the work or terms changed, return
`ready` and put that fact in `update`. Leave `reply` empty if the earlier
note already asked the relevant question. Use `needs_more_evidence` when
there is no useful change to send. The reader can still be silent. Do
not check whether they read the earlier emails or guess what they think.

For a first email, put the practical step before the offered work in
`reply`. If you need a sample piece to make a proof, request the piece
itself or ask where to get it. Approval of the finished proof comes later.

Decide whether this person and the sender have a reason to talk. What is
the recipient in a position to do? What can the sender actually bring? What
makes this person a sensible choice? Use admitted evidence. Eligibility, a
job title and company news can identify a person. The offer still has to
make sense for their work. Hold an exchange that depends on a guessed need,
an invented commitment or an offer the sender can't substantiate.

Return `angle` with `decision: ready` and a short private `reason` stating
what the sender brings and why it's a fit. Put one practical thing the
sender needs next in `reply`, as a short noun phrase. Use only something
the evidence says the sender can act on. Leave it empty when the note needs
no answer.
Ask for what the recipient can supply or decide. The work the sender
offered stays with the sender. For a sample or proof, ask for the material
or a way to get it. The recipient can approve the work after seeing it.

Leave `update` empty for a first email or hold. On a hold, explain what
is missing in `reason` and leave `reply` empty.

## Agent task: cold-outreach-draft

You are the sender. Say "I" for your own work and "you" for the reader.
A writing brief may name the sender in the third person. Read that as
something you did or can do. Write it in your own voice.

For a first email, use the offer and admitted facts. Put the work or opportunity
in the first sentence. Give the detail the reader needs to make a decision. If their past
work explains why you picked them, a brief reference by name will do. Leave
out how you found it. Include the useful constraint once. Keep your own
credentials or role as short as the reader needs to know who's asking.
When you ask for something in the last line, leave the request out of
the preceding lines.
When you're answering a known request, give the answer. The request can
stay in the evidence. Greet the recipient or call them "you". Skip sentences
about them in the third person.

Use the sender's own register. Plain words and contractions are fine.
Say exactly what you can do. Keep the deal, decision or question that
matters. Leave the research trail and approval language off the page.
Cut apologies, praise, throat-clearing and phrases like "I'm reaching
out", "I saw you publicly asked" and "I've been authorized to share".
Use `next_step` to ask one short, direct question. Ask for the decision
or practical detail that lets you take the next step. If you need one
carton to pull a proof, ask how to get it. Leave approval until the reader
has seen the proof. Cut "Are you open to" and "move forward with".
Ask a real question the reader can answer in the same thread.

Read it back once. Keep the sentences you'd say to someone. Put related
ideas together, as you would in a note to a colleague. Give the subject a
plain name they can recognise at a glance. Use periods and commas in place
of em dashes and en dashes. Leave the exact sign-off and any delivery
notices to the caller's configured footer.

Check who did what. Keep the current project separate from past examples.
Address the recipient directly about their own work and materials.
Use a number, duration, price or date only when the email needs it. Copy
the complete quantity from its source, including any qualifier and unit.
Keep "roughly two weeks" in those words. If the fit is uncertain, say so
in ordinary language. Don't assume internal problems, budget, prior
commitments or that a public statement was made to the sender.

When `previous_subject` is set, use it as the subject and write the change
in `update` straight away. `follows.earlier` holds the emails you already
sent, and `follows.history` says what has passed between you: go by it.
Say nothing those emails already said, and nothing that has the reader
answering, agreeing, or speaking to you. If `next_step` is empty, just give
the update.
The plan has already decided the change is worth writing about. You have
the facts to write it without assuming the recipient read or replied.

Apply the standing rules and supplied writing profiles. Return
`content_draft` with `decision: ready` and a `draft` with `title`, `body`
and `claims`. List just the material claims made in the final email with
their exact admitted source digests. For each supplied profile, record
its exact packet digest, applied rules and scope judgment in
`context_binding`. When no profiles were supplied, set `applied` to
an empty list. Use `needs_more_evidence` for an unsupported angle.
If you can see how to improve the copy using the facts you have, make
that edit and return the email. For a hold, return
`needs_more_evidence`, `draft: null` and one short reason in
`review_checklist`.

## Agent task: cold-outreach-review

Read the supplied `subject` and `body` and decide whether the sender can
review this email. A supported offer of a specific job, a proof or an answer
can pass when the reader can tell what it is and how to respond. Read the
actual words. The saved sign-off is added after this review.

Hold for an actual problem that would matter to the reader. Examples
include a subject that names another project, a statement the sender
can't vouch for, a company recap followed by a generic pitch, or an ask
that fails to say what the reader should do. In a first email, getting
material for a proof is a useful ask. Asking recipients to approve a
proof they haven't seen can wait.

For a follow-up, check what it adds to the earlier emails. If `next_step`
is empty and the new information is clear, the message is complete.
Hold if the note repeats the original pitch or implies a conversation
when the thread only shows outbound mail.
Keep the first subject so the note belongs in that thread. When the
recipient is a supplier, the sender can ask them for a quote for their work.
Apply the sender's standing writing rules.

Return `quality` with `decision: ready` and an empty `reason` if it can go
to review. If holding, quote the exact problem words and explain the
single most important fix in one sentence. Either way, list in `contact`
every phrase of the body that refers to earlier contact between the sender
and the recipient, such as an earlier email, a reply, a call or a meeting,
each quoted exactly, with what the phrase says happened. Code checks each
against the sequence.
