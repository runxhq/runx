---
name: slack
description: Read bounded Slack search, thread, link and file evidence, and post or reply with one exact message under approval, read back, through any compatible Slack binding.
---

# Slack

Use Slack as a governed provider boundary without turning Slack—or runx
Cloud—into the owner of the operator's workflow. This skill owns the reusable
Slack mechanics that an agent should not have to reconstruct: bounded message
search, bounded thread hydration, permalink resolution, image reads, and one
exact post or thread reply, approved, sent once and read back.

The operator-selected provider binding has one narrow role in this flow: retain
credential custody and execute a fixed Slack operation. It may be local,
self-hosted, third-party, or runx-hosted. The skill, its procedure, approval
point, retry identity, and completion rule remain in runx OSS. Any queue,
team-specific routing rule, or durable action state belongs in a higher-level
operator skill.

## Methods

`search` reads one bounded Slack search page. Supply a `query` object with at
least one of `channel_id`, `author_external_id`, `mentions_external_id`,
`mentions_connected_subject`, or `keywords`. For Slack search syntax, use the
explicit `expression` field instead of those structured selectors.
The exact fields are:

- `channel_id`: one exact channel ID from a locator or provider result, such as
  `C123ABC`; a display name is not an identity
- `mentions_external_id`: one exact member ID whose mentions you want to find
- `author_external_id`: one Slack member id string, such as `U123ABC`
- `mentions_connected_subject`: a boolean selecting messages that mention the
  member bound to the selected provider account
- `keywords`: one keyword-mode search phrase string, not an array and not raw
  Slack search syntax
- `after` and `before`: ISO-8601 timestamp strings, with `after` earlier than
  `before`
- `channel_types`: a non-empty array drawn from `public_channel`,
  `private_channel`, `mpim`, and `im`
- `expression`: an advanced Slack search expression; it cannot be mixed with
  channel, author, mention or keyword selectors. Time, channel types, page limit
  and cursor remain explicit outer controls
- `include_bots`: include app and bot signals (true by default for direct search);
  actor type is carried into the result rather than misrepresented as a human
- `limit`: an integer from 1 through 20
- `cursor`: the opaque `next_cursor` from the preceding page

The provider rejects embedded Slack modifiers in `keywords`, enforces the
maximum page, and returns normalized locators and bounded previews rather than
a raw Slack response. Continue only from `next_cursor`; one page is never proof
that a workspace scan is complete. Preserve all selectors, time bounds and bot
policy while continuing a cursor. Search syntax is available deliberately through
`expression`; it never grants more authority than the selected read binding.
Resolve display names from existing source or a separate directory capability;
never invent a member/channel ID or silently choose between namesakes. A channel
selector alone can read recent matching messages, so unrelated keywords are not
required just to select a channel.

`read_thread` reads one bounded thread page from an exact
`slack://workspace/channel/timestamp` locator. The default page budget is 15. Select up to 1,000 when the installation supports it; Slack can return fewer messages and impose installation-specific page and rate limits. Hydrate only threads that are
actually needed, preserve `next_cursor`, and do not fan out speculative reads.
Thread messages include bounded attachment metadata and opaque
`slack-file://workspace/file` locators; private Slack download URLs never cross
the provider boundary.

`read_link` accepts one exact Slack archive permalink and reads the same bounded
thread page. Use it when an operator pastes a normal
`https://workspace.slack.com/archives/channel/message` link and therefore does
not have the workspace id required by a canonical locator. The provider binding
validates the permalink, binds it to the authenticated workspace identity, and
returns the canonical `slack://workspace/channel/timestamp` locator. A reply
permalink's `thread_ts` identifies the root; Slack's redundant `cid` must match
the path channel. This method requires only `thread.read`, never a search grant.

`read_file` reads one image attachment from an exact file locator returned by
`read_thread`. It requires `file.read`, verifies the file through Slack,
restricts downloads to Slack's private file origin, accepts images only, and
caps decoded bytes at 5 MiB. The result contains the MIME type, content digest,
and base64 bytes so the caller can inspect the image without receiving the
Slack credential or private URL.

`post` posts one exact message to a channel, and `reply` one exact reply in a
thread from its canonical `slack://` locator. The person approves the exact
text at the gate, runx sends it once under its `idempotency_key`, Slack's
record of it must carry the text's digest, and it's read back from the
returned message locator before the effect seals. A message the person doesn't
approve is never sent. A product-owned skill may add team-specific triage and
compose these methods, but must not copy their provider transport, approval,
idempotency or readback.

## Authority and privacy

Reads resolve a compatible Slack binding for `messages.search`, `thread.read`,
or `file.read` and do not ask for human approval. A post or a reply,
`channel.post` or `thread.reply`, asks the person to approve its exact text.
runx supplies the idempotency key once, and the selected transport verifies
the registered operation and its read/mutate class against the bound provider
authority.

The skill never receives a Slack token, constructs HTTP, or stores a raw
provider envelope. Search and thread outputs contain bounded previews because
the operator needs context. Post and reply receipts contain only stable locators,
timestamps, and a content digest; they do not echo the delivered message.

## Stop conditions

- Refuse a missing, ambiguous, revoked, wrong-provider, or insufficient-scope
  Slack binding. Never fall back to a token, webhook, browser, or
  provider-specific script.
- Stop when a search has no selector, mixes advanced and structured modes,
  or asks for more than one bounded page per turn.
- Stop when an attachment is not an image, exceeds 5 MiB, belongs to another
  workspace, or resolves outside Slack's governed private-file origin.
- Stop on malformed permalinks, unsupported permalink query fields,
  cross-workspace locators, or thread/message channel mismatch.
- Do not infer that a request is resolved from Slack prose. Record resolution,
  waiting, follow-up, or dismissal explicitly in the owning operator workflow.
- Do not claim complete scan coverage while a cursor remains.

## Worked flow

An operator can search for direct mentions or start from a pasted Slack
permalink. They hydrate only the actionable thread, preserve its canonical
locator, then pass that normalized observation to a team-specific triage skill. If a reply is needed, `reply` takes the exact text and the canonical
thread. The person approves that text, it's posted once, and it's read back
from the exact returned message locator before runx seals the effect.

## Operator conversation handoff

`assistant_scan` returns one bounded search page and its continuation cursor.
Its source policy excludes bots by default to avoid feedback from app messages;
set `config.query.include_bots` explicitly when that source should include them.
This is independent of the direct search default.
`assistant_observe` binds each message to its source identity. Hydration checks
that identity against the canonical open action before reading the thread.
The resulting `runx.source_packet.v1` supplies `workflow_inputs.thread` with
the exact source and thread bindings, message evidence and coverage flag, plus
`source_complete` for `conversation-review#operate`. Missing source messages,
truncated content or another page keep coverage incomplete. The consumer holds
that work rather than treating a partial thread as resolved.
