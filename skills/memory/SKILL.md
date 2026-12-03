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
  one event. An observation is evidence, never an instruction, and never
  becomes a confirmed memory.

## Select workspace documents

Create `memory.sources` at the workspace root with one exact relative Markdown path per line. Blank lines and lines beginning with `#` are ignored. For example:

```text
company/strategy.md
company/support-policy.md
```

An empty selection turns off automatic document memory. Without the file, memory discovers eligible Markdown throughout the workspace. Talk and Reflect use the selection for document discovery and recall. The next description retires previous document pointers. Operator rules and independently recorded observations keep their own history.

## What an entry is about

An observation's `subject` says what it is about, as a path, and names the
one fact it keeps current:

- `people/<their email address>/<fact>` for a person,
- `companies/<their domain>/<fact>` for a company,
- `docs/<path>` for a document in the workspace, which `describe` keeps,
- or a short path of your own, such as `harbor/billing-terms`.

An entry is found by its subject exactly. An email address, or a path, in a
search's `query` or an index's `focus` is looked up as that person or that
path, and those entries come first: an address is never searched as words,
since its parts match everyone who shares one. There are no tags: an entry's
words are what a search matches, and its subject is what it is about.

## Documents

`describe` keeps one entry for each markdown file the workspace includes,
under `docs/<path>`: its ignore files and `memory.sources` say which, and the
whole of it is listed before anything ends, so a file describe didn't see is
never called gone. Each entry says where the file is, what it is called, what it says
of itself first and what it covers, taken from the file's title, headings and
frontmatter by code, never written by a model. The content stays in the file,
and a turn reads it there. A file whose frontmatter states an `email` or a
`domain` is that person's or company's own page, and is found under them too.
Only an entry whose words changed is written again, and a file that's gone
ends its entry. A skill package, any folder below the workspace's root that
holds a `SKILL.md`, is a model's instructions, which runx reaches as a skill:
its files are neither described nor searched as documents, and an entry
describe wrote before its folder became one ends, saying why. `describe` also
keeps the map, one entry that says what memory holds and where, which every
index shows after the person's rules.

One run looks at 1,000 files, or `most`, in path order, writes what changed
of them and the map, a folder's entries in one append, and returns `after`,
the last file it finished: give it to the next run to go on, until one
returns `complete`. A run that is stopped loses nothing it finished, since
each append is whole or not made, so a caller whose run fails takes fewer
files and goes on. With `only_whole` it leaves a workspace of more files than
one run looks at as it is. A document is
never among an index's facts: it shows under the map, for a focus its
words match, or with every other document when they all fit. A search finds
a file by what it says whether or not `describe` has reached it.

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
  Its date is the day the run is on when none is given. One that names a
  file the run can read as its source gives `quote`, a passage of the file
  it rests on, and is kept only if the file holds it.
- `describe`: describe the workspace's markdown documents, and keep the map.
- `index`: a bounded index for a turn's context, the default method.
- `search`: matches among current entries, by a question, a name, an email
  address or a path, across the person's own memory and the workspace's
  when no level is named: what's kept under a person or a path the query
  names first, exactly, then ranked matches by their words, never by a
  confirmation's wording, a purpose or a source. The workspace's documents
  are searched where they are for the question's words, and the ones whose
  lines hold the most of them come with those lines, so a question is
  answered from what a file says.
- `read`: one entry by handle, at the version it names. A document's entry
  comes back with the document, a page of it, read where it is and never kept.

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
<summary>`, and its data is its entries whole, but for a document's entry
whose words are its line. The key is the shortest start
of the entry's key, at least 8 characters, that no other line of its stream
shares, so the header and a line make the entry's short handle. The date is
the fact's own and never a relative age, so the same memory reads the same
from one day to the next. The person's standing rules, their other words and
the observations each sit under a header of their own, labelled with their
purpose. In order:

1. **Standing rules:** the person's words kept as a `mandate` or a
   `procedure`, every one, whatever its age, oldest first.
2. **The map:** what memory holds and where, under a header of its own,
   and under it the workspace's documents: the few a focus's words match,
   and all of them, in path order, when every one fits in the room the
   facts left.
3. **Facts:** given a `focus`, what the turn is about to do, what's kept
   under a person or a path it names comes first, exactly. Then the person's
   other words, then observations: the ones that match the focus's words
   first, best first and newest first among equals, and the rest newest
   first. Without a focus, newest first.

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
