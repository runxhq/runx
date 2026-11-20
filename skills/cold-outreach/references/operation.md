# Cold outreach

Prepare useful first contact, or a follow-up to it, for one prospect, or first
contact for each lead of a batch, never a campaign's schedule or an email
transport. Reuse
supplied prospect research, approved offer facts, `brand-voice` and `taste-profile`
context. The calling application selects that workspace context; this skill never
searches global memory or a private credential database.

`prepare` admits the evidence and writing context through `ghostwrite#admit` and
checks the supplied contact-policy status and suppression state. Only then
does it take one writing turn of its own, which `ghostwrite#verify` binds to the
admitted evidence before review. A matched
lead, public address or good commercial fit does not establish contact permission.
Unknown eligibility, suppression, missing policy evidence or an unsupported draft
produces a hold. No approval, delivery or provider acknowledgement is implied.

Name memory levels in `memory` to apply standing writing rules. The run reads
only the streams its authority names and entries retain their labels. Supply
recipient facts through the admitted evidence so the claim verifier can bind
them to their sources.

`batch` prepares first contact for each lead of one campaign. Each lead's
supplied sources go through `lead-enrichment#enrich`, the lead is qualified
against the criteria by `lead-qualify#qualify`, with its contact policy as its
contact eligibility, and `prepare` drafts from that qualification. Four leads
run side by side, each lane taking the next lead when its last is done, so a
batch holds at most four leads at once however many it has, and every lead's
outcome is collected in the order given: a hold or a failure is that lead's
alone, and a failure names the stage it stopped at. Reading the lead is its
first stage, and a lead past the 4 MiB a script reads is rejected there,
named by its place in the outcomes since its id was never read. Each outcome carries
the `idempotency_key` its send is made under, made from the campaign and the
recipient and never the draft, so a revised batch never sends a lead twice. The
batch runs under `effects: none` and sends nothing: a mail capability sends each
approved draft under its key. Memory levels it's given go to each lead's
`prepare`, and so do the brand and taste contexts.

Lead qualification checks current evidence and contact eligibility for each
batch. The commercial assessment is reused for up to one week when its
subject, admitted facts and criteria match exactly. A revised draft or a
contact-policy change can use that assessment with current admission.

## Outreach judgment

Find a specific, public or disclosure-approved reason this offer relates to the
recipient's work. Prefer an observed change, relevant problem or request to a
generic compliment. If the same rationale fits every company, narrow it or hold
for better evidence. An uncertain need is a question or hypothesis, not a claim
about their internal problems, budget, tools or authority.

Offer a concrete useful result or small next step. Use current supported proof;
voice and taste cannot approve factual claims. Start around 60–120 words in short
paragraphs, excluding the supplied identity and opt-out footer. Adapt that length
to the offer. Lead with relevance, explain value plainly and make one simple ask.

Use a truthful subject and plain text. No fake `Re:` or `Fwd:`, invented familiarity,
metrics, urgency, exaggerated praise, tracking tricks or private personal details.
Keep internal citations and reasoning in the review artifact. The exact footer
must appear unchanged in the body. If the evidence does not support a worthwhile
angle, return `needs_more_evidence` instead of producing generic sales copy.

## Composition and result

Use `lead-enrichment` for missing facts and `lead-qualify` for fit;
neither is mandatory when adequate evidence is supplied. If `qualification` is
supplied, bind `prospect.id` to its exact subject; a hold or mismatched subject
stops drafting even when other contact inputs are eligible. `research` supplies a validated evidence packet when research was needed.
For known prospect/offer facts, supply `facts` instead; `ghostwrite#admit` binds
that source directly without a research run. Never supply both source forms.
These facts remain caller-supplied assertions, not independently verified
research or contact-policy evidence. `audience` names the reader segment the prospect
belongs to. Brand and taste packets apply only when their declared scope names
that audience and the email channel, and they keep their structured profiles,
evidence bindings and stop conditions through ghostwrite's admission.

The result includes an `outreach_review`, a `runx/cold-outreach.review.v1`
packet, with the exact sender, recipient and draft status. A ready result
includes the exact subject/body and the native digest
of its validated ghostwrite source packet; a hold exposes no usable email payload.
Route the ready payload through a compatible mail capability. Delivery admission must bind sender,
recipient and complete content to native approval and provider execution.

The calling application retains the draft and outcomes. A follow-up is
`prepare` given the sequence it follows, `follows`: the sequence's earlier
emails, what came back since the first, this follow-up's number and the most
the user allows. The caller reads the conversation and the suppression list
fresh for it. Code holds a follow-up past the limit, or after a reply, which
ends the cold sequence, or an opt-out, complaint or invalid address, which
stops it; an away message is no answer and isn't buying interest. A follow-up
that repeats an earlier email is withheld. This skill owns no timer, queue or
send ledger. Each outward message still follows the configured approval
policy.

