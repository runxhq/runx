---
name: reply
description: Read one incoming message as what it asks, match each ask to what the sender can already say or to what the surface does itself, and return a reply assembled from those words, the open asks held for the person, or nothing asked.
---

# Reply

Answer a message without a model writing a word of what is sent. One call
reads the message: it lists what the message asks of you, each ask quoted,
and matches each to the sources that answer it or to something your surface
does itself. Code does the rest. Every ask answered gives a reply made of the
matched sources' own words, in the order asked. Any ask nothing answers
holds the message for the person, with each open ask quoted beside what is
already answered. A message that asks nothing gets no reply.

Use it wherever a message arrives that someone has to answer: mail from a
prospect, a support request, a chat thread, an issue. The surface supplies
three things and owns the rest: what the sender can say, what the surface
does itself, and where a held message goes.

## What you supply

- `message`: the latest message, its `text` and, where it has them, its
  `subject` and when it came (`at`).
- `conversation`: what passed between the two before it, oldest first, each
  said by the `sender` or the `recipient`.
- `sender` and `recipient`: who replies and who wrote. The words are the
  writer's vocabulary: the sender is whoever the reply is said for.
- `sources`: everything the sender can say in a reply, each with an `id`,
  where it is `from` and its `text` as it will be sent: passages of their own
  documents, their own answers, the offer. An answer of theirs carries the
  question it `answered`.
- `does`: what the surface does itself when a message calls for it, each
  with an `id` and what it `does` in a sentence: stop writing to someone,
  pass a fault to engineering. One that needs something from the message
  says what it `takes`: an `address` or a `url`.
- `footer`: the sign-off an assembled reply ends with.

## What comes back

`reply_result` (`runx/reply.result.v1`):

- `outcome`: `reply` when every ask is answered, `held` when any is open,
  `nothing` when nothing was asked or everything asked was something the
  surface does.
- `asks`: each ask as it was settled, quoted from the message: `answered`
  with the ids of its sources or the person's answer, `does` with the id it
  calls for and what it took, or `open`.
- `open`: the open asks' words, for the person.
- `does`: what the message called for that the surface does, each with its
  id, the words that called for it and what it took. The surface does these
  whatever else the message holds.
- `reply`: the reply's `text` and the sources and answers it says, or null.
- `unquoted`: asks dropped because the message doesn't hold their words.

## The methods

`read` is the model's call and the code that settles it.

`compose` takes a read already settled and the person's `answers`, each the
`text` they gave and the `asks` it was given for, as the read quoted them.
It reads nothing: the answer is said as the person typed it, where its ask
stood. Whether an answer is kept as something they can always say is the
surface's to ask them.

`prepare` is for setup. A source written down as a note or a fragment isn't
fit to send as it stands. Its reader puts each such source as sentences
saying the same and no more, and the person approves each, keeps it as
written, or says it in their own words. What comes back are the sources as
they will be sent. This is the one place a model words anything, once, under
the person's eye.

## What it never does

It sends nothing and does nothing outside itself: delivery, a suppression
list, a ticket for engineering are the surface's. It never produces a day or
a time: "write to me on the 3rd" and "does Tuesday suit" are open asks. It
reads no meaning by pattern: a quotation binds by its words, an address and
a web address are checked as the forms they are, and everything else is the
read's.

## Agent task: read

Uses: nothing else of this manual.

`message` is the latest message from `recipient` to `sender`, and
`conversation` is what passed between them before it, oldest first.
`sources` is everything the sender can say in reply, each with an `id`:
passages of the sender's own documents, the sender's own answers, and the
offer. `does` is what the sender does itself when a message calls for it,
each with an `id`.

List in `asks` everything the message asks of the sender: each question,
each thing they want sent, signed, completed, arranged or done, anything
they propose that waits on the sender's agreement, such as a day or a time,
and anything they say that calls for one of `does`.
Quote each one exactly from the message, in as few words as say the whole of
it. Leave out thanks, background, and what they say they'll do themselves.
List nothing when the message asks nothing.

For each ask, give in `answered_by` the ids of the sources whose words, sent
to them, would give them what they asked for. Leave it empty when no source
does: a source on the same subject that doesn't give what was asked is no
answer, and words are no answer where they asked for something to be done,
sent or agreed.

Give in `calls_for` the id of the one thing in `does` that the ask calls
for, and in `value` what that thing takes, where it names something it
takes. Leave both null when nothing in `does` is what they asked for.

## Agent task: sendable

Uses: nothing else of this manual.

Each of `sources` is something the sender may say in a reply, as it was
written down. Read each one as it would arrive in a message from them.

One that is already sentences a person would send as they stand is left
alone. For one that isn't, a note, a fragment, a list of terms, give in
`rewrites` its `id` and, in `text`, the same facts as full sentences the
sender would send. Add nothing and leave nothing out. Keep every figure,
name and term exactly as it is written. Give no rewrite for a source that
needs none.
