# Cold outreach

Prepare useful first contact, or a follow-up to it, for one prospect, or first
contact for each lead of a batch, never a campaign's schedule or an email
transport. Reuse
supplied prospect research, approved offer facts and `brand-voice` context. The calling application selects that workspace context; this skill never
searches global memory or a private credential database.

`prepare` checks the supplied contact-policy status and suppression state,
then has `ghostwrite#draft` write the email: ghostwrite admits the evidence and
writing context, its writer decides whether there's a credible reason to
write and what the sender needs next, its reader checks the complete subject
and body from the recipient's side, and its verifier binds a draft that
passes to the admitted evidence and adds the sign-off unchanged. A matched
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
`prepare`, and so does the brand voice context.

Lead qualification checks current evidence and contact eligibility for each
batch. The commercial assessment is reused for up to one week when its
subject, admitted facts and criteria match exactly. A revised draft or a
contact-policy change can use that assessment with current admission.

## Outreach judgment

Start with what the recipient is trying to get done and what the sender can
actually do about it. Supply evidence of both. Knowing a person's remit helps
pick the right person. A change in their work, a question they've raised or a
project the sender can bring them gives the email a reason to exist. A
product category or a generic offer of help is rarely enough on its own.

The offer determines the shape of the note. Intercom co-founder Des Traynor
showed early prospects what the product would look like in their own app.
Jason Cohen asked WordPress consultants for advice and offered to pay their
rates. Both put something concrete on the table for the person they wrote
to. [Traynor's account](https://www.intercom.com/blog/podcasts/intercom-co-founder-des-traynor-on-starting-up)
· [Cohen's account](https://longform.asmartbear.com/find-customers-to-interview/)

This draft came from `prepare` on the [foil-finishing fixture](../evals/files/foil-finishing.json).
Lee needs someone to finish cartons already printed. Jo has a press slot and
can show Lee a proof before running the job.

**Subject** Foil-stamping for Common Thread this Thursday

> Hi Lee,
>
> I can foil-stamp your cartons this Thursday on my press. I can pull a proof on one of your cartons for you to approve before running the rest.
>
> If you already have a foil die, I can check whether it fits the press from its dimensions.
>
> Are you open to sending over one carton for a proof this Thursday?
>
> Best,
> Jo

In the [wholesale-project fixture](../evals/files/wholesale-project.json),
Mae has a paid job to bring Mara. The current project and the work that
made Mara a good choice belong to separate clients. This is the draft that
`prepare` returned.

**Subject** Shopify wholesale project for North Pier Coffee

> Mara,
>
> I handle email for North Pier Coffee. They need a Shopify developer for a paid project in January.
>
> North Pier wants cafés to order by the case and on payment terms, using the same stock as its retail store. You built the wholesale ordering side of Morrow Coffee's Shopify store around the same stock as retail.
>
> I have the project brief and budget and can make the introduction.
>
> Are you available in January?
>
> Mae

Use a truthful subject and plain text. No fake `Re:` or `Fwd:`, invented familiarity,
metrics, urgency, exaggerated praise, tracking tricks or private personal details.
Keep internal citations and reasoning in the review artifact. The method
appends the caller's exact sign-off, which can be the sender's name. Supply
any notice the sending policy requires in that same field. If the evidence
does not support a worthwhile angle, return `needs_more_evidence`.

## Composition and result

Use `lead-enrichment` for missing facts and `lead-qualify` for fit;
neither is mandatory when adequate evidence is supplied. If `qualification` is
supplied, bind `prospect.id` to its exact subject; a hold or mismatched subject
stops drafting even when other contact inputs are eligible. `research` supplies a validated evidence packet when research was needed.
For known prospect/offer facts, supply `facts` instead; ghostwrite's admission binds
that source directly without a research run. Never supply both source forms.
These facts remain caller-supplied assertions, not independently verified
research or contact-policy evidence. `audience` names the reader segment the prospect
belongs to. A brand voice packet applies only when its declared scope names
that audience and the email channel, and it keeps its structured profile,
evidence bindings and stop conditions through ghostwrite's admission.

`verbatim` has the email say its facts and its offer in their own sentences,
as ghostwrite's `verbatim` does: the writer chooses which to send and words
only the greeting and a question. State it when the facts and the offer are
sentences to say as they stand, as a person's approved statements are. A
follow-up then needs a sentence its sequence hasn't sent, since one that
repeats the sequence is held.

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
that repeats an earlier email is revised once and then withheld, and one
whose words say the recipient answered, spoke or met with the sender, read
with `extract#extract` from the draft itself, is held: a cold sequence has
none of those. The writer also holds if it has no new supported detail worth
the recipient's attention. This skill owns
no timer, queue or send ledger. Each outward message still follows the
configured approval policy.

