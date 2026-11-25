---
name: client-onboarding
description: Onboard one client from their first message to a held kickoff - ask for what onboarding needs, take in what they send, offer kickoff times from the calendar, and propose that it's done once every item is in and the kickoff was held. Sends only what the person approves.
---

# Client Onboarding

A loop per client, which ends. Each pass reads the client's mail through
`message#receive` and has `extract#extract` read each message for the items
the loop file lists, in the client's own words, and for the kickoff time they
agree to. While anything is still to come, one message asks for it: the
person's kickoff times that `google-calendar#freebusy` shows free are offered
until one is agreed, and `ghostwrite#draft` writes it from the asks, the times
and the sender's facts, answering the client's last message. The message
waits for the person's review on `send`, which goes through `message#send` once,
at its gate.

The kickoff is held when `google-calendar#events` shows an event at the
agreed time, not cancelled, that has ended; the loop doesn't book it, and
says so once it's agreed. Once every item is in and the kickoff was held, the
pass proposes `done` with why. Whether onboarding is over is the person's:
they accept the done, and the loop stops, or decline it, and it goes on.

## Composes

<!-- Generated from the native closure; run pnpm core-skills:composes:generate. -->

- `extract#extract`
- `ghostwrite#draft`
- `google-calendar#events`
- `google-calendar#freebusy`
- `message#receive`
- `message#send`

## Inputs

- `client` and `sender`: who it's for and who writes.
- `items`: what the client sends, each with an `id` and what they're asked for.
- `kickoff`: the calendar, the call's length, and the times the person offers.
- `mail`: the connector message reads and sends through.
- `facts`, optional: what the sender may say beyond the asks and times.
- `memory`, optional: the levels ghostwrite recalls standing rules, and what's
  known of the client, from.

The record is one key in the skill's own store: where the mail was read to,
each item as it came, the kickoff times offered and agreed, the message
waiting for review and what was sent. A message the client sends after the
last ask gets one answer, never more than one waiting at a time.
