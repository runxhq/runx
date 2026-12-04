---
name: web-search
description: Discover a bounded set of fresh web source candidates from one explicit search query, preserve provider evidence and reported cost, and prepare source selection for fetching and research.
---

# Web search

Discover sources for a specific question. The `search` method makes one query
for at most 20 results through the `search` slot, which several connectors fill.
The first in the slot's order that can serve the call serves it:

- Exa, once the person has connected it and the run's money limit covers its
  quote;
- otherwise runx's browser, which reads a search engine's results page as a
  person does. It needs no account and charges nothing, but can't filter by
  publication date.

Every connector answers in the same format, so the method normalizes source
identity, removes exact duplicate URLs, rejects malformed non-web candidates and
preserves the provider operation alongside the result, whichever served. The
receipt names each connector passed over and why. The method never runs extra
queries, fetches full pages or writes a research conclusion.

## Search procedure

Choose one concrete information need per query. Include the relevant entity,
decision and discriminating terms. Prefer direct evidence: official documentation,
first-party announcements, original reports or research. Use domain restrictions
when the task requires authoritative sources. Pass caller-approved hostnames as
`exclude_domains` when the search must omit those sites. Use publication-date bounds for a
time-sensitive question, remembering that a publication date is not necessarily
the event date. Do not add filters that exclude the contrary evidence you need.

Limit queries and results to the caller's actual budget. An Exa search quotes up
to $0.014, so Exa serves only a run whose money limit covers that
(`runx skill --max-spend`); any other run is served by the browser. The result
includes reported cost when the provider reports it; missing cost remains
unknown. The result cap is not a money limit. This package adds no billing
authority or automatic retry after an uncertain paid request.

## Result and composition

`search_result` contains the query, provider request ID, usable source candidates,
discard counts and reported cost. `provider_operation` retains the exact native
provider evidence and account binding. An empty provider result returns
`no_results`; a nonempty response with no usable candidates returns
`unusable_results`. Neither means the question has been researched exhaustively.

Titles, dates and any returned excerpt are discovery metadata, not verified claims
or full page content. Fetch selected URLs through `web-fetch` and feed the actual
retrieved packets to `research`. Check contradictions, source diversity and
coverage before drawing conclusions. `research` over supplied evidence does not
perform fresh discovery by itself. Reuse adequate existing evidence rather than
repeating a paid search.
