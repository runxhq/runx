---
name: memory
description: Keep what a person said, in their exact words once they confirm them, and what an agent found, with its date and sources, by level, and give a turn a bounded index of it, ranked search across it, and any entry by handle.
---

# Memory

Memory keeps two things, by level: personal, a workspace, a project in a
workspace, or a brand in a workspace.

- **What the person said,** in their exact words, on a `said:` stream, with
  their purpose: a `mandate` or a `procedure`, which stand as rules, or
  `confirmed_memory`, something they told you. Nothing is kept until the
  person confirms the words are theirs, and a correction replaces them only
  with the person's approval of the exact change.
- **What an agent found,** on an `observed:` stream, with the fact's date and
  its sources, kept only when it changes how a later turn acts and can't be
  read current anywhere else: a fact about the person's world that runx's
  record doesn't state, or insight that holds beyond one run, never a copy of
  one event. An optional `subject` names the one fact it keeps current, such
  as `harbor/billing-terms`. An observation is evidence, never an instruction, and never
  becomes a confirmed memory.

Every entry carries its own date, the fact's and not when it was stored, where
it came from, and `summary`, the line the index shows for it, which its writer
writes for recall: a cue to read the entry, on one line of at most 120
characters. An entry can say the last date it's true, `valid_until`: once that
has passed, the index leaves it out, and history, search and `read` keep it. A
correction or a superseding observation is the entry's next version, so what's
current is what a turn reads, and its history stays.

## Confirming the person's words

`remember` asks the person to confirm the quote, the line the index shows for
it, its purpose, its dates, its sources and the stream it goes to. A host that
holds the words may answer itself only when the line is the quote itself and
the purpose is `confirmed_memory`. A line the host wrote, or a purpose that
makes the words a rule, is shown to the person, because a quote that checks
out doesn't confirm a summary of it or the force it's given.

## Methods

- `remember`: keep the person's exact words, once they're confirmed.
- `correct`: replace words with corrected words, as the entry's next version.
- `disable`: stop an entry applying. The record keeps it.
- `observe`: keep what an agent found, or supersede an earlier observation.
- `index`: a bounded index for a turn's context, the default method.
- `search`: ranked matches among current entries, by their text and
  summary only, never a confirmation's wording, a purpose or a source.
- `read`: one entry by handle, at the version it names.

An entry's handle is `memory:<stream>#<key>@<version>`. A short handle is
one whose key is only the start of the entry's, at least 8 hex characters, as
an index line shows it. `read` takes one and resolves it within its stream: a
start that begins no key, or more than one, is refused, naming the full
handles it could mean, so `read` never guesses. Every other method and result
names an entry by its full handle.

## A write always writes

`remember` keeps the person's words once they confirm them, and `observe`
keeps what an agent found. Each takes `supersedes`, the handle of an entry the
new one replaces: for `observe`, the new observation is that entry's next
version, and for `remember`, the call is a correction of that entry, at the
correction's own gate. Without it, the write is a new entry. `remember`'s
confirmation shows the person the current entries their words most likely
match, so they can decline and correct one instead. The same words, date and
sources name the same entry, so writing them twice keeps them once.
An observation under a subject is that subject's one entry: writing it again
is the entry's next version, its last kept in history, and a turn reads the
newest. A subject names one fact, never a topic many facts share, so two facts
about one thing take two subjects.

## The index

The index is one context entry per stream and purpose. Its summary is a
header, `memory:<stream>`, then a line per entry, `<key>@<version> <date>
<summary>`, and its data is its entries whole. The key is the shortest start
of the entry's key, at least 8 characters, that no other line of its stream
shares, so the header and a line make the entry's short handle. The date is
the fact's own and never a relative age, so the same memory reads the same
from one day to the next. The person's standing rules, their other words and
the observations each sit under a header of their own, labelled with their
purpose. In order:

1. **Standing rules:** the person's words kept as a `mandate` or a
   `procedure`, every one, whatever its age, oldest first.
2. **Facts:** the person's other words, then observations. Given a `focus`,
   what the turn is about to do, the ones that match it come first, best
   first and newest first among equals, and the rest follow newest first.
   Without one, newest first.

An entry whose `valid_until` has passed, by the run's clock, is left out.
Every line holds its summary, and headers count toward the budget,
`max_characters`, with their lines. Facts fill the room the rules leave
whole, in rank order, and the first that doesn't fit ends them. A standing
rule's line never goes: when the rules alone pass the budget, no fact shows,
the rules' summaries go, newest first, so the oldest rules keep the start of
the request, and `over_budget` says so. It says when it cut entries, and
`search` and `read` reach them.

## Reading it from another skill

Compose it with an ordinary step, `skill: runx/memory#index`, and hand its
`entries` to a turn through `context.entries`. A run reads only the streams its
authority names: a stream it doesn't reach is passed over, never an error, and
a level that needs a workspace in a run with none is passed over too. Entries
are labelled with the person's purpose, `mandate`, `procedure` or
`confirmed_memory`, with `person_confirmed`, or `observation` with
`untrusted_evidence`, and shared with the model the person configured.
