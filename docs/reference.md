# runx reference

Architecture and contributor reference for the runx OSS repo: the CLI surface,
the trusted Rust local runtime, generated contracts, extension protocols, SDKs,
tests, local receipts, registry, runx-maintained skills, and packaging. For the
overview and quickstart, start at the [README](../README.md).

The npm CLI package is `@runxhq/cli` and exposes the `runx` binary.

## Your First Skill In 5 Minutes

Start with the checked-in hello-world skill:

```bash
cargo build --manifest-path crates/Cargo.toml -p runx-cli
export RUNX_RECEIPT_DIR="$(mktemp -d)"
crates/target/debug/runx skill examples/hello-world \
  -i message="hello from docs" \
  --json
```

On macOS 26, complete the
[Developer Tools permission prerequisite](../CONTRIBUTING.md#macos-developer-tools-permission)
if the initial build stalls.

When no signer is configured, local `runx skill` runs sign with the runx home's
own key. Every `runx test` test signs with the public fixture key whatever
signer is configured, so its receipts stay deterministic.
Publishing and hosted verification require a hosted issuer.

Then inspect the emitted receipt. The full walkthrough is in
[getting-started.md](getting-started.md), and the next step is
[composing-skills.md](composing-skills.md).
For governed code changes, see [github-issue-to-pr.md](github-issue-to-pr.md).

## Payment Boundary Proof

Run `runx test fixtures/skills/mock-pay` for deterministic local simulation and
`runx test skills/pay/tests/hosted-contract.yaml` for the public hosted
contract. The former always records `money_moved: false`; the latter uses
fixture provider responses and does not prove live settlement. Real rail
dogfood, credentials, ledger state, recovery, and finality live in runx Hosted.

## Requirements

Native CLI:

- Rust 1.97+
- The native Rust CLI path must stay useful without Node, pnpm, tsx, or
  TypeScript packages installed.

Workspace and npm wrapper:

- Node.js 20+
- pnpm 10+

## Install For Development

```bash
pnpm install
pnpm build
pnpm test
pnpm typecheck
pnpm verify:fast
pnpm rust:check
```

Contributor setup, test selection, and commit sign-off rules are in
[CONTRIBUTING.md](../CONTRIBUTING.md).

## Local CLI

For a live creator workflow, link the global `runx` binary to this checkout once:

```bash
pnpm cli:link-global
```

Then invoke the linked `runx` binary from anywhere. Use explicit paths outside
a runx workspace; bare skill names resolve from the current workspace's
`skills/` directory.

A reference names the method it runs after `#`, as in
`runx skill ./skills/skill-lab#design`, and `runx skill inspect` and
`runx mcp` take the same form. A reference with no `#method` runs the
package's `default_method`, or its only method. A package directory, or a file
in one, is that package: it never falls through to a registry lookup.

```bash
runx --help
runx skill /path/to/runx/oss/fixtures/skills/echo -i message=hello --json
cd /path/to/runx/oss
runx skill ./skills/skill-lab#design -i objective="build sourcey docs skill" --json
```

Recommended flows:

```bash
runx skill runx/skill-lab#build -i objective="Create a bounded documentation decision skill" -i target_dir=skills/docs-demo
runx list skills
runx registry search weather --json
runx skill acme/weather@1.0.0 --registry https://runx.example.test --json
runx registry install acme/weather@1.0.0 --registry https://runx.example.test --json
runx skill github-issue-to-pr -i repository=acme/app -i issue_number=42 -i objective="Fix the failing build"
runx resume <run-id> answers.json
runx mcp --run <run-id>
runx history
runx history <run-id> --json
runx verify <receipt-id> --json
runx mcp
runx skill ./skills/skill-lab#design -i objective="build github review skill"
runx test ./examples/hello-world
runx config set agent.provider openai
runx config set agent.model gpt-6-sol
runx secret set openai
runx config set agent.secret openai
```

`runx resume` continues a paused run from its run record. At a terminal with
no answers file, `runx resume <run-id>` shows each request the run waits on,
whole, and takes the person's answer in place: approve or decline with their
reason, an option by its number, or their own words. It builds the same
answers document a file holds. A host reads a run
with `runx history <run-id> --json` (`runx.run_read.v1`): its state, every
request it waits on with the digest an answer binds to, whether a process
drives it, and its events stream by stream. A turn call's event carries the
`call_id` its host pinned, and its outcome: a completed call's output as
project artifacts of the run (one per packet output, named, and one for the
rest, each with its digest and media type), and a refused or failed call's
reason, so a host reads every call's outcome from the run alone. A load's
event names the package it bound, `{ skill, package_digest }`, whether it
completed or waits on the person's trust, and an agent step's event names the
model its turn stated and what the turn used, the same whether it answered or
failed: its model calls and tokens and, where its driver counts them, its
rounds and each call the model made, with the rule an answer it refused broke.
For each native Drive model request, a `model_request` event gives the step
and attempt, HTTP status when available, and elapsed milliseconds measured
on a monotonic clock. The local history command includes a `request` artifact
with the exact JSON body. `run.read` gives a skill request timing and status.
Transport headers and credentials are outside the artifact.
A run's trace, which `--diagnostics` prints, shows each step with that same
record. A refusal or failure is said once, by what decided it: `{reason}
({decided_by}, at {at}). Next: {next}`, where `at` is the address from the
run down, as in `draft/0/bind`, and `Next` says what to do when there is
something. Every surface says it so: the CLI, MCP, a run's seal, `run.read`,
and a turn call's result. A skill reads the same through the `run.read` tool,
which without a `run_id` reads the run making the call, and one call whole
through `call.read`, by its address, `<step>/<index>`: its whole input, how it
ended, the turn that made it, and, for a script call, each call its script
made, a page at a time, written as a `runx.call_read.v1` artifact labelled
with everything it holds, its turn's earlier results among them, and read in
pages with `artifact.open` and `artifact.read`; a read whose script made more
names `next`, passed back as `after`. Supply a call's `receipt_id` to read the
exact completed attempt. The read's
`cursor`, passed back as `--after`, returns only what followed. A sealed run is
terminal; inspect its receipt with `runx verify <receipt-id>`. To execute
the work again, invoke the original `runx skill` command and retain both
receipts if you need to compare the outcomes. The current CLI has no standalone
`replay` or run `diff` command.

The resume document (`runx.resume.v1`) keeps agent work and human
authorization distinct, and binds every entry to the request it answers:

```json
{
  "answers": {
    "summarize": {
      "request_digest": "sha256:…",
      "value": { "result": {} }
    }
  },
  "approvals": {
    "deliver": {
      "request_digest": "sha256:…",
      "approved": true,
      "reason": "I authorize this exact provider action."
    },
    "send/retry": {
      "request_digest": "sha256:…",
      "value": { "retry": true }
    }
  }
}
```

Each `request_digest` is the one the run reported for that request: in the
paused output's `requests`, and in `runx history <run-id> --json` under
`waiting`. An entry whose address the run does not wait on, or whose digest
belongs to another request, refuses the whole resume, so a decision never
reaches a request that changed after the person saw it, and nothing answers a
request the run has not asked yet. The pending run's `answers_template` is
already bound.

`answers` is the agent's lane: turns. `approvals` is the person's: an
approval takes `approved` and `reason`, a claimed call's retry takes `value:
{"retry": true}` or `value: {"retry": false}`, and questions take `value: {<question id>: {option?: <label>,
text?: <string>}}`, each naming one of its question's options or, where it
allows free text, words of the person's own, every required question answered;
each entry is checked against the request it answers. runx records every decision it admits under `approvals` in
the run before it takes the run further (`answered` in `runx history <run-id>
--json`), so a decision admitted before a crash is used by the run's next
driver, and a resume with no entries continues such a run. The same decision
delivered again is recorded once, and a different one replaces a decision no
step has used yet. An answer delivered after its request was answered is
accepted as taken when it's exactly the answer the run took, the same request
by its digest and the same value, and changes nothing, so a host recovering an
attempt that may have reached the run can send its answers again; a different
one names no request the run waits on, and is refused. A resume of a sealed run
that brings no answer, or only answers it took, returns what it sealed, as
starting it again by its id does; one that brings any other answer is refused,
naming that it sealed. An agent's answer is checked by the
step that uses it and recorded when used, so one its step refuses is never the
run's.

A script's `ctx.wait({until})` is a request of the kind `wait`, `{kind: wait,
id, until}`, with `id` the call's address and `until` in milliseconds since
the epoch. Like a bounded retry it's runx's own and takes no answer, so an
entry naming it is refused: a resume at or after `until`, even one with no
entries (`{}`), settles it at the time runx records, which is what the wait
returns, and a resume before then settles nothing and reports the same wait
again. A run waiting only on waits lists every one, so a host can wake it at
the earliest `until`.

A script is given its inputs inline up to 64 KiB each, measured as canonical
JSON, each object in the order it was written. An
input past that reaches it as a reference to the artifact that holds it, one of
the run's, and an array input past it arrives item by item, each item a
reference, so a batch of any size reaches the script as a list it walks.
`ctx.read(value)` gives a reference's content, as it does for a reference a
call's result held, and gives any other value back as it is, so a script reads
its items the same way whatever their size: `for (const item of items) { const
lead = await ctx.read(item); ... }`. A read of a reference is a call: the run
records it, and it draws from the step's `max_calls`, which bounds everything a
script does. A read of an inline value is no call: the worker gives it back,
the run records nothing, and it draws nothing from `max_calls`. A reference
can also go straight into a call's input, where the callee is given its
content, with no read. A script's output may hold
references at any depth, each given back as the content it names; one that
names no artifact a call of the step returned, or no input of the step, fails
the step, naming where the output holds it. An output past what one answer of
the worker carries, the operator's `max.js_input_mb` (4 MiB by default), comes to runx in parts of at most 2 MiB, each ending on a
character, and the step keeps it as it keeps any output: the run's record holds
it by the digest of the step's record, and the receipt by its outcome's
digest. So a script's output has no size of its own to fit, only the worker's
heap, which holds the value, its JSON and what built them. A replay starts the script with its
inputs and the clock its record read, and gives it the rest of its record in
the frames that follow, at most 2 MiB a frame and a larger read alone, so a
record of any length replays.

Only entries under `approvals` carry host-attested human approval provenance.
The local CLI cannot authenticate a person from JSON: by placing a decision
there, the host asserts that a human approved the exact pending gate. An agent
must never author or promote that entry; it returns the pending approval to its
human or to an integrated host that authenticates the decision. Never place a
consequential decision under `answers`; that section records agent or
caller-supplied work and cannot resolve an approval gate. runx rejects an agent
response presented to an approval request.

A host ends a run instead with `{"close": {"outcome": "declined"}}`
(a person stopped it) or `"superseded"` (a new attempt replaced it). The close
comes alone. It seals any run that is not sealed and that no process drives,
whether it waits at an act or stopped between steps, from its record alone:
nothing is bound first, so a package that changed since the run started never
traps it open. The run seals with that outcome and the seal reason
`host_closed`; it is allowed while a retry waits, and an effect the run left
unconfirmed stays unconfirmed.

A driver stops gracefully on `SIGTERM` (`runx resume`, and `runx skill` while
it drives a run) and on MCP's cancellation of an in-flight call
(`notifications/cancelled` to `runx mcp`): the run admits no further step or
call, an operation already reaching its provider returns and is recorded, a
command it supervises is terminated and recorded with decision `stopped`, and
the run stays where it stopped for its next driver (`runx resume` exits 143).
A second `SIGTERM`, `SIGINT`, and the death of the driver's parent interrupt at
once.

`runx mcp`, started by a host in a workspace, serves that host one session: a
run of runx's own agent whose one turn's tools are the host's, fixed for the
session ([runx inside Claude Code and Codex](./agent-skills.md)). `runx mcp
--run <run-id>` serves the agent turns a paused run waits on as MCP tools over
stdio, scoped to that run alone, for a host program that brings its own agent.
Its tools are fixed and, but for `call_cancel`, take a turn's address: `turn_list` shows
everything the run waits on, each open turn as a line, `turn_status` reads a
turn, `turn_read` reads what a locator of it names, `turn_call` makes a call in
it and `turn_complete` ends it. `turn_status` gives the act's brief: its
instructions and inputs whole, its context as an index, each entry's locator,
type, summary, scope and size, never its data, the project's files it reads
with its job (its conventions and each `AGENTS.md` and `CLAUDE.md` from the
repository root down to the workspace), and its answer as one schema it can
read cold. The brief holds nothing runx keeps for itself: no digest, run id,
path on disk or governance text. A field of the answer that can hold one value
only is runx's to state, so it isn't offered, and runx states it before it
checks the answer. When runx drives a turn with `--drive`, it is the turn's
host, and its model reads the same brief, the project's instructions included.

A skill a session calls runs as a child run, whose turns are worked only by a
driver the person set for it, so a skill the host calls is never worked by
another model unasked. `runx config set driver.skill.<package> <model>`, or
`driver.skill.<package>#<method>` for one method, gives that skill's turns to
runx's own driver, on `default`, the model `agent.*` sets up, or on a model
the person named (see the models, below); `runx config set
driver.attached default` gives it every skill nothing names one for. Each is
read only from a home `RUNX_HOME` or the person's home directory names, never
from a workspace's `.runx`, and applies to the calls made after it: a child's
driver is fixed as it starts and recorded on it. A child no driver is set to
work, or one runx can't (no model set up, or, where a money limit meters the
session, a model with no price that isn't served on this machine), ends its
turn failed, saying what would let it, so its call ends and the host can make
it again once the person has. runx works a child's turn as it works any run:
within the session's authority, metered within the money limit of the saved
authority the session runs under, and unmetered where it states none.
The host reads such a child's open turn only as its skill and method, never its
brief. A session whose process ends with a call whose child runx works still
waiting is taken further by the always-on runx, which closes it once its calls
settle.

A step may take an output's schema from an admitted method input or an earlier
step's settled output, for example `outputs: {value: $steps.admit.schema}`.
A source step's sharing labels and provenance also apply to the resulting schema. runx resolves the whole schema before the
step executes and uses it for the turn and its answer checks. The input must
contain a self-contained JSON Schema; a missing or invalid schema fails before
the turn opens. Schema annotations cannot change whether the output is required
or declare a runx packet. A reference may also occupy a schema position, such as an item of `anyOf`.
Strings in descriptions, enums and `const` remain literal data.
Each project file is named from the workspace root, as its tools name files
(`../AGENTS.md` for a directory above it), and a file two names reach, such
as a `CLAUDE.md` linked to its `AGENTS.md`, is read once. The project's files
instruct whatever agent works in it, so they reach the configured model, as
`CLAUDE.md` reaches Claude Code's; `profile.sharing` set to `local_only`
keeps them on this machine, and a model served elsewhere is then refused by the
file's name. Beside them, every turn of a run is given the person's standing
rules where it works, their words kept as a `mandate` or a `procedure`, read
once as the run starts and held for its life, child runs included: one context
entry per stream and purpose, as memory's index gives them, for each stream of
the run's place its authority reads (a loop's file's `memory`, else the
person's own and the workspace's). A run its host gives no authority is given
none, and a stream whose rules a turn's own step recalled is given as that
recall has it. `turn_read {turn, locator, offset?, limit?}`
reads an entry by its locator (`current:<n>`, `historical:<n>`), an input of
the act as `input:<name>`, or a call of the turn as `call:<index>`: a string
as it is, anything else as JSON, a page of at most 32,000 characters with the
`next_offset` that reads on from what it delivered. A locator the turn does
not hold is refused. A turn's address is the id of the step
that asks it, as an approval's is its gate. A turn that a call opens in a child
skill is addressed by the child's place in the run, as in `answer/0#report`,
and is worked on the same connection. `turn_status` lists the calls a turn may make, one per entry of
its agent step's `calls` (`tools`, `operations`, `skills`, and `ask_human` when
the step says `ask: true`), with their input schemas. An agent step grants
direct provider calls with `calls: { operations: [posthog/insight.read] }`,
each as `<connector>/<operation>`, and the package's connector requirements
are derived from those entries and from its operation steps. Omitting the
field or listing none offers and admits no connector operation in that turn.
Namespaced connectors use the same syntax as operation steps, such as
`fixture/forge/issue.read`. This limits agent calls, as `calls.tools` and
`calls.skills` do; operation steps remain part of the method's declared steps.
Narrowing never changes a connector's credential, approval, scope or provider
semantics. The load rules a turn may load packages under are its
`calls.load`, separate authority. Writing an entry grants nothing, and a turn
is given only what its `calls` names, so a step that should only interpret
supplied inputs names no calls.
`ask_human` takes `{reason}`, a yes or no, or `{questions}`: one to three, each
`{id, prompt, options?: [{label, detail?}], free_text?, required?}` with at most
eight options, the recommended first; a question without options takes text.
`script` takes `{source, inputs?}`: one ECMAScript module, which imports
nothing, whose default export, `export default async function (ctx, inputs)`,
runs and returns the call's result, an object; one that throws or returns
anything else fails the call. It's offered wherever a turn offers a tool, an
operation or a skill, and it reaches nothing the turn doesn't.
Set `calls.script: false` on an agent step to offer its declared calls directly
without the JavaScript composition tool. A script makes
its calls by their real names, as a package's script does:
`ctx.tool("data.digest", input)`, `ctx.operation("<connector>/<operation>",
input)` and `ctx.skill("<skill>#<method>", input)`, and the `script` tool
lists each of the turn's calls by its real name beside the name the turn
offers it under. A script can call a skill or operation with
`{ receipt: true }` to get `{ output, receipt }`. It can keep a skill receipt and pass it as the
`decision` option of an operation that acts on the result. The operation's
call record keeps the link, and `call.read` resolves it.
`ctx.now()` reads the time, and `ctx.context` is the run's
context as its host gave it, `{current, historical}`, each a list of context
entries, given again on every pass. Its source and inputs are
recorded before it runs, and its calls nest under it: each is recorded at the
script call's address, `answer/0/<n>`, at its position in the script, and
admitted as the turn's own call, so a read-only turn's script writes nothing
and its writes to store are refused as the turn's are. A resumed script
matches each by its position, so a crash or a wait never makes it twice. The
script call waits on what its calls wait on, settles with what the script
returns, and seals one receipt, whatever it ends as, naming each call it made
that completed. `turn_status` lists the turn's own calls, and a run's history
every call. To bind a script's inputs from its turn, replace `inputs` with
`from: "$input"` for the full input or `from: {item: "$input.thread.item"}`
for a selection. The paths resolve against the admitted turn inputs.
A script calls a skill by its name, never by a path, so a script
kept elsewhere calls the same skill; a skill the allowance names by a path is
the turn's to call itself. `fs.inverse` names a call by its `call_id` to undo
every change made under it, in the order the run's journal holds them: its
own, the edit calls its script made, or its child run's steps' and calls'.
Each call is admitted against the turn's allowance and the run's authority,
executed, and recorded in the run; the turn's receipt names every call it made.
A host pins its own `call_id` on a call, unique within the turn: a call made
again with that id returns the recorded call rather than running twice, and one
naming another tool or input is refused. Calls made at once run at once: each
is admitted and claimed in order under the session, the run's one driver,
executes apart from it, and is recorded under it again. Where a call may reach
the workspace it takes the workspace's lock, as every step of every run on the
workspace does, in this process or another: a native tool that only reads
shares it, and so does a connector operation a process carries out that reads,
its `read` its author's promise; a command, a tool runx runs as a process, a
connector operation a process carries out that writes, and a native file change
for its digest check and its write hold it alone, inside a child run too. Two runs' commands never overlap,
and two runs' changes to one file can't both pass its check. A process runx
runs under the lock alone gets a token in `RUNX_WORKSPACE_LOCK_TOKEN`, and runx
started under it joins the lock only while that hold lasts, so it never waits
on its own command; a process the command leaves running holds nothing, and
takes the lock as any run does. A provider read or write, an agent call and a
worker take nothing. The run's record, by `call_id`, is what a host reads back,
whatever order the calls finished in. `turn_status`,
`turn_read`, `turn_list` and `turn_complete` wait until no call is executing.
`call_cancel {call}` cancels one call while it executes, a turn's or a
script's, at any depth of the run, by its address: `<step>/<n>` in its run, as
`answer/0` is a turn's first call, and below the root the child run's place
first, as in `answer/0#prepare/1`. It answers at once, while the run's other
calls go on, with how the call settles. One that hasn't started, or that only
reads, settles `cancelled`, and a read in flight is stopped; an effect in
flight runs to its end and settles as it actually ended, with the cancel
recorded beside it, so the run's record never says an effect didn't happen
when it did. A skill call's cancel reaches its child run by the same rule, at
every depth: no later step starts, and the child seals `killed` with the
reason `cancelled`. The call settles `cancelled` when its child committed no
effect, and otherwise as its child actually ended, with the cancel beside it.
A call that waits on a person isn't executing: it's answered, or declined. A completed call returns each packet
output's project artifact reference under `artifacts`, by output name; where a
tool's or skill's input is of a packet type, a call may pass a reference to any
packet the project holds in place of the packet, one an earlier call returned
or one an earlier run left. runx reads it from the project's artifact store
(the artifact an earlier call of the turn recorded, when one did), checks its
digest and the input's packet schema, gives the input its content, and names
the artifact, labeled with the input, in the call's receipt; a reference whose
digest is not its content's, or that leaves the artifact store, is refused.
An input explicitly typed `runx.artifact.v1` receives the descriptor
itself; it is not automatically dereferenced. The child can then open its exact
retained content through `artifact.open` with the required scope and bounds.
A skill call may request `reuse: {max_age_seconds: 604800}` in its call options.
An eligible managed source is reused only under the same resolved inputs and
child context. Native reads of mutable local state, including run history,
are made again and compared; a capability that only transforms supplied
evidence retains its original observation stamp. Provider reads keep the
requested age bound only when their confirmed instance binding,
implementation and presented credential match. Missing identity evidence
recomputes the result. The receipt names a reused source, and the record says
why a candidate recomputed.

An attached call's completed result and receipt are committed durably before
the host receives its answer, even while the turn stays open.

A skill call states its `act` beside
the child's inputs, as an operation call does; it becomes the child run's act.
A write names its `idempotency_key`, which a retry reuses, and a key means one
intent. Its provider key combines the caller's key with the connector,
operation and target, so revisions of the payload and calls from another
workspace reach the provider under the same key. A provider that deduplicates
can therefore catch a second workspace's attempt too. A write under a key
whose act is already done sends nothing, and
returns what was done, its packet's `already_done` naming the receipt that
sealed the act and the `plan_digest` it was done with, which may not be the
plan the later call carries. That recorded result is returned only under the
same confirmed instance and implementation that produced it; a changed binding
is refused. An `already_done` call records zero newly settled provider charge.
A write its provider refused can be tried again
under the same key. A call whose outcome runx cannot confirm stays pending on
its own retry request, at `<step>/<n>/retry`, or a fixed step's at
`<step>/retry`, which says whether sending it
again is safe (`resend`: a free read runx carries out itself, a journaled file
change, or a call its provider deduplicates, including billed usage; a read a
process carries out, or a priced read its provider doesn't deduplicate, is
not). When the run is driven again, runx first reconciles the call from what
custody holds of its act, with nobody asked: an answer it read back, an
acknowledgement it reads back, an act already done under its key, or no
attempt at all, which never reached its provider and so runs. A write whose
answer was lost, as it was sent or by a run that stopped before recording it,
is read back by its key where its process implementation declares `readback:
{by_key: true}`: run with `phase: lookup` and the key, the tool answers the
acknowledgement the write was given, or `null` when it holds nothing under the
key. Found, that is the acknowledgement, confirmed by the readback as any is;
absent, the call goes again under its key only where its provider deduplicates
and someone asked for it to go on, and otherwise waits; unanswered, it waits.
Only when
nothing settles it does a person answer it, under `approvals`: `{"retry":
true}` runs it again with the same input, which for an unsafe one is their
saying it didn't take effect, so it goes again under the same key, and a
priced read's earlier attempt keeps what it spent while the new one counts
under the limit; `{"retry": false}` leaves it failed with `retry_declined`,
which a script catches as its `code`, and its act as custody holds it, so a
later run trying that key waits on it again. Neither closes the run, and the
run's other calls go on. A call of an act whose attempt of another intent or
mandate stands unsettled, an earlier body under the same key, is held the
same way, as a wait on its own retry while the run's other calls go on: it
goes once that attempt settles, done or refused, and a person's `{"retry":
true}` says an attempt with no evidence didn't take effect, so this call
goes instead. An attempt that read back what it did took effect, so it holds
the call until its own recovery settles it, and the act is then done. A bounded retry (one with `retry_after_seconds`) is
runx's own: the next resume after its delay runs it. A call that needs approval stays pending until `runx resume`
answers it under `approvals`, by the address the paused run lists.
`turn_complete` ends a turn with `{"output": {...}}` or takes the whole result of
a completed call in the same turn with `{"from": "call:0"}`. Both forms check the
same output contract. The turn ends once none of its calls is pending,
and the run continues; an act that cannot be done ends with
`{"failure": {"reason": ...}}` instead, which fails its step with that reason,
and a skill call whose child act failed settles failed with it. A run whose host authority sets `max_fanout` or
`max_child_depth` refuses a skill call that would start more child runs in one
turn, or nest them deeper, than it allows. Whatever its authority sets, a
run's child runs nest only as deep as its receipt tree holds (see Receipts). A host sets what the run may change
with `effects` and where its tools may go with `reach` (see Effects and reach,
below); a host whose own agent works the run sets `effects: ask` and
`reach: workspace`.

A run's authority may set `packages`, the packages every call's chain must be
covered by, on whichever connector instance the call resolves: `<publisher>/<name>`
for a registry or bundled package and `project:<name>` for one the project
authored, `*` standing for one segment, so `acme/*` covers acme's packages and
`project:*` the project's own. A call made from a child skill the list doesn't
cover is refused before anything is sent, its receipt's execution term names
the chain, and an empty list covers nothing. A delegation's terms carry the same
`packages` bound, and a delegation states its own.

A run's authority may set `delegations`, one per connector instance at most,
each naming its connector and holding one or more terms, each its own `verbs`
and `bounds`, so one delegation can read the person's words and write
observations:
`{"connector": "private", "terms": [{"verbs": ["read"], "bounds": {...}}, {"verbs": ["read", "write"], "bounds": {...}}]}`.
The root's admission resolves each connector to the instance that stands for
it, and the run keeps that instance, so nobody writes a hashed instance id.
Each term narrows a term of the link before it, the run's `packages` or the
instance's capability, the first it fits; a term that would widen it refuses
every call on the instance. A call on the instance is admitted under the first
term that covers it, and refused when none does. A plain narrowing names
nobody. A host delegating to a different actor names it as the delegation's
`principal_ref` and as the run's `actor_ref`, under the operator's
`mandate_ref`, which the call's receipt cites.

A host states the authority of the run or inspection it starts with
`--run-authority <json>`, as it states the act and the context: the caller's
own, for that invocation, so it needs no workspace and saves nothing. A person
can also give authority ahead of time by saving a preset: `runx authority save
<name> <file>` keeps it in the runx home for the workspaces it lists, by
workspace id, by default the one it's saved in, once it resolves in each.
`runx skill`, `runx skill inspect` and `runx mcp` apply it only where they name
it with `--authority <name>`, and only in a workspace it lists, because a
repository's `.mcp.json` can name one; nothing applies one unnamed, and an
explicit empty authority stays empty. A run takes one or the other, and either
goes through the same admission. `runx mcp` takes only a saved preset, because
whoever writes a launch command would otherwise hold the term. A `private` call with no term refuses and
says how to give one. A runx home that fell back to the workspace keeps none.
`runx authority list`, `show <name>` and `remove <name>` manage them.

A run's authority may set `max_concurrency`, the most calls the run, its steps
and child runs included, may have executing at once: any positive integer. The
ceiling it's narrowed to is the host's resource policy, which applies when the
authority states none: the operator's `max.concurrency` (below), 16 unless
they set another, a conservative default, not a measured limit. A step that runs calls at
once only narrows it: what runs at once is the least of the step's
`concurrency`, the authority's limit and the host's ceiling, so nesting can't
multiply it.

The always-on service (`runx on`) has at most `max.active_runs` going at
once, 4 unless the operator sets another. Across
all workspaces served by one runx home, a running loop pass or standalone
drive takes one slot. Child calls share the run's existing concurrency
budget. When all slots are busy, accepted submissions, answers, and due
loop work stay in their existing stores and are picked up when a slot
opens or the service restarts. Independently launched commands and MCP
servers have their own execution lifetimes.

A host may also hold a run to some number of receipts (see Receipts): the
operator's `max.receipts`, with no limit unless they set one.

The operator's settings for this machine are each a key `runx config set`
writes to the home's config, and a variable that overrides it, named for the
key: `max.concurrency` is `RUNX_MAX_CONCURRENCY`. A run reads the variable
from the process environment, else the key from the home's config, else
runx's default. A workspace's `.env` never sets one, and a home that fell back
to the workspace, which a repository can ship, sets none. `runx config list`
shows every setting with the value a run here reads and where it came from
(`default`, `config`, or the variable), and says when a run refuses it; a run
refuses a value that isn't its setting's kind before it starts, never partway
through. `runx config unset <key>` returns a setting to runx's default.

- the drive's settings, `agent.retries`, `agent.output_tokens`,
  `agent.max_output_tokens`, `agent.request_timeout_seconds`, `agent.rounds`
  and `agent.context_tokens` (see the drive, below);
- `max.concurrency` (16): the most calls a run's tree has executing at once,
  where its authority states no fewer;
- `max.active_runs` (4): the most runs the always-on service has going at once;
- `max.receipts` (no limit by default): the most receipts one run's tree may
  seal, when the operator holds runs to some;
- `max.script_calls` (10,000): the calls a script a turn runs may make, since
  no step states its `max_calls`; a script step's own `max_calls` is any
  count;
- `max.history_kept` (1,000): the most entries of each kind (wakes,
  proposals, answers, messages) a loop's history keeps for its views, its
  latest; a view of older ones reads them from the loop's record;
- `max.web_read_mb` (64): the most of one page the web driver reads, in MiB; a
  longer page is refused, never clipped;
- `max.http_response_mb` (32): the most of one response body runx reads whole
  from a connector's provider, a registry or an MCP server, and of one paged
  read across its pages; a longer body is refused, never clipped;
- `max.process_output_mb` (8): the most of each output stream runx keeps of a
  process whose tool declares no `output_mb`, and of a native command's; the
  whole stream is still read and digested;
- `max.edit_mb` (8): the most of one file `fs.edit` holds, since an edit
  rewrites its file whole;
- `max.js_heap_mb` (64) and `max.js_stack_mb` (4): the heap and stack a
  JavaScript worker invocation runs with where its module tool or script step
  declares no `memory_mb` or `stack_mb`; its calls go as deep as its stack
  holds them, 1,024 on the default;
- `max.js_input_mb` (4): the most of its source, its inputs and its output one
  invocation holds, and of a value `ctx.read` reads;
- `purchase.wait_seconds` (600): how long a call waits on a seller's run
  before it holds as pending, which a resume reads again;
- `profile.sharing` (`configured_model` or `local_only`, default
  `configured_model`): who a project file may be sent to;
- `driver.attached` (`none` or `default`, default `none`): who works the
  turns of an attached session's child where no `driver.skill.<package>`
  names one: nobody, so its call ends saying so, or runx's own driver on the
  default model (see an attached session, below);
- `browser.network` (`open` or `held`, default `open`): what a browser
  binding's pages may send. `open` lets them send what a person's browser
  would. `held` does too until the agent first clicks, fills or selects on a
  page; from then each request that page makes that would change something
  waits, and `browser/page.release` sends it once on the person's approval.

`driver.skill.<package>` and `driver.skill.<package>#<method>`, set to
`default` or a named model, choose the model runx's own driver works one
skill's turns on, or one method's, wherever it works them: a run it drives, a
loop's wake, the conversation, and an attached session's child, before
`driver.attached`. A skill is named by its package, `runx/<name>`,
`<publisher>/<name>` or `project:<name>`; `runx config set` takes a skill's
own name where only one skill here has it, and puts its package in its place.
A run's model is fixed as it starts and recorded on it, so a resume works it
on the same model. They're kept in the home's config alone, as the settings
are, and `runx config list` shows each one set.

A size the work states is its own, of any size: `fs.read` and
`fs.read_bundle`'s `max_bytes`, a worker's `memory_mb`, a process tool's
`output_mb`. A setting bounds only what runx holds whole when nothing states
its size. A skill package, and runx's own record of a run, hold as much as
they hold: a package bounded by one machine's setting would not verify or
install on another, and what a run records is bounded where the work entered.
A package fetched from a registry is bounded by its download, as any response
is.

A run's authority may also set `max_spend_micro_usd`, the most the run may spend in
integer micro-USD (1 = $0.000001); `runx skill --max-spend <usd>` sets it for a
local run. Every priced call's quote, and every amount a call moves in USD or
USDC, is reserved against what is left before anything is sent, so a call over
it is refused as `cost_limit_exceeded` and seals the run blocked. Child runs and
turn calls spend from the same limit, and none can widen it. A call that
proves nothing billable gives its reservation back. A payment in any other
currency is refused under a limit, since it cannot be counted. Unknown provider
prices are also refused under a money limit; missing price information is not
zero. A call whose operation quotes a charge needs a stated limit: in a run
with none it's refused as `cost_limit_exceeded`, saying how to state one. A
charge with no quote can't be counted by a limit, so with none it waits on the
person's approval of that exact call, unless a use bound on its term covers
it. Scoped use limits and charge custody hold either way. runx drives the turns of a run started with
`--drive`: `runx mcp --run` refuses it, and `--drive` cannot take
over a run its host drives. runx drives every turn the run opens
in the same drive, and the turns of calls a script runs at once are worked at
once, up to the script's and the run's concurrency.

Hosted and replay drivers may bind `runx skill` or `runx resume` with
`--package-digest` and `--closure-digest`. runx recomputes both at the
native execution boundary, persists them in pause checkpoints, and rejects a
resume whose supplied bindings disagree with that checkpoint. These flags bind
execution; they are never skill inputs. The closure digest includes the
immutable runx release identity, so a pending continuation cannot silently
cross a runtime upgrade. runx-generated run ids and durable workflow state bind
the same package and closure digests, so changing a skill, transitive
child package, or runtime closure cannot merge incompatible checkpoint history.

Execution ceilings remain owned by the capability they constrain rather than
being flattened into one misleading global number: a provider operation request
timeout, a drive request timeout, a native command argument budget, and
a file-bundle budget are different contracts. Their constants use capability-qualified names. Limits
that are selectable per invocation or materially shape a sealed execution are
typed at the invocation boundary. An invocation that hits one fails, and its
failure message names the ceiling it hit; the receipt seals the failure, not
the limits.

Credential redaction and untrusted-data admission are also distinct. Exact
values delivered by runx enter the run-scoped taint set and are scrubbed at
every output boundary. External configuration and provider output can contain
raw material runx never delivered, so those narrow boundaries additionally
reject exact secret-field names before the data can enter receipts. That check
is not a general text heuristic and never removes URLs or unrelated operator
diagnostics.

With `agent.provider`, `agent.model` and a key configured, runx can drive a
run's turns itself with `--drive`. That's the default model, `default`. The
person may set up others beside it, each with a name of lower-case letters,
digits, `-` and `_`, and every field the default has under its own keys,
`model.<name>.<field>`: `runx config set model.lite.provider gemini`, then
`model.lite.model`, `model.lite.secret` and its prices, and choose which
skills it works with `driver.skill.<package> lite`. A named model reads no
`RUNX_AGENT_*` variable, which set the default alone; it reads its provider's
own key variable as the default does. `model.<name>.serve` is refused: runx
keeps one local model up, the default's. `runx config unset model.<name>`
removes one no skill is worked on. `runx config list` shows every model, each
field with where its value came from, whether it makes a drive, and the
skills worked on it; `runx doctor` checks each. Deterministic tools, approvals, and required human
inputs keep their existing local behavior. `anthropic`, `openai` and `gemini`
are built-in providers, each reading its own key variable when `agent.secret`
is unset; `openai` speaks OpenAI's Responses API. runx names no model of its
own: every provider sets `agent.model`, and a managed run refuses without one.
Any other provider sets `agent.dialect` (`chat_completions`, `chat_completions_schema`,
`anthropic_messages` or `openai_responses`) and `agent.endpoint_url` too, and
reads only `agent.secret` or `RUNX_AGENT_API_KEY`; a local OpenAI-compatible
server is such a provider, speaking `chat_completions`. `agent.auth_mode` is
`api_key`, the default, or `local_none` for a model on this machine that
takes no key, at an exact loopback `agent.endpoint_url`. `agent.serve` is the
command that serves that model, as you'd type it: while runx is on, it keeps
it up. A provider's refusal
reaches the receipt as its status and its own error message, never its raw
body or the key.

For a chat completions server that supports JSON Schema responses, such as local
Ollama, set `agent.dialect` to `chat_completions_schema`. A turn that can only
submit its final answer receives its declared output schema as the response
format. Turns with actions, reads, or a choice of completion still use tools.
The run records the response as model text and validates it before settling
the turn. With this dialect, `agent.thinking=off` sends `reasoning_effort: none`.

runx offers a driven turn's declared result fields as the arguments to
`turn_complete`. Once a call has a completed result, `turn_forward` can
submit it by its locator under `from`. runx checks either answer against the
same output contract.

A driven turn holds up against its model as the operator sets it, each one of
the operator's settings (above), read from `RUNX_AGENT_<KEY>` over
`runx config set`:
- `agent.retries` (default 4, any number): how many more times a request the
  provider may answer later (408, 429, 5xx, 529, or no connection) is asked
  again, after its `Retry-After` or a wait doubling from two seconds, at most
  five minutes;
- `agent.output_tokens` (default 8,192) and `agent.max_output_tokens` (default
  32,768): the first ask's output cap, and the most a reply cut at its cap is
  given when it's asked again with twice the room;
- `agent.request_timeout_seconds` (no limit by default): one request's time
  limit, when the operator wants one. Without it a request waits on its model
  while the connection to it lives: a model sends nothing until it has its
  answer, so its silence is its work, and a server that dies or a network that
  drops is found by the connection's keepalive;
- `agent.rounds` (no limit by default): the rounds a driven turn may have,
  which `--drive-rounds` sets for one run. With none, a turn goes on until it
  answers, fails or is stopped; with a limit, the final round is reserved for
  completion. A turn that offers only `turn_complete` requests its result from
  the first round;
- `agent.context_tokens` (none by default): the tokens the model is served
  with, for a server that doesn't say. Ollama on its own port says what it
  loaded the model with, and Gemini and Anthropic report their models'. A
  request that wouldn't fit is never sent, and a turn's opening may take two
  thirds of the window, leaving the rest for its rounds. Where the opening's
  bytes leave unsure whether it fits, a model this machine serves at no price
  is asked to count it first; one that couldn't fit at the fewest tokens its
  bytes could be isn't counted. A turn the window can't hold waits on a model
  setup request that says what it needs and what to set, and once it's set,
  continuing the run takes the turn on from where it stood;
- `agent.thinking` accepts `on`, `low`, or `off`. The default `on` leaves the
  provider's reasoning settings in effect. `low` sends `reasoning_effort: low`
  to a Chat Completions endpoint that supports it, such as Gemini. `off` asks
  compatible chat templates such as Qwen to disable thinking through
  `chat_template_kwargs.enable_thinking`, or sends `reasoning_effort: none`
  with the `chat_completions_schema` dialect.

What the model costs is the operator's to say, since runx names no model's
price: `agent.input_price`, `agent.output_price` and, optionally,
`agent.cached_input_price`, in US dollars per million tokens, such as
`runx config set agent.input_price 0.30`. They're kept with the model they
were set for, so changing `agent.model` leaves the new model unpriced until
it's priced. A model served on this machine costs nothing. Each call to a
priced model holds the most it can cost against the run's money limit before
it's sent (every byte it sends at the input price, and its whole output cap at
the output price), and settles at what the provider counted; a call the limit
can't cover isn't sent. Every call runx's driver makes is in the run's record,
`runx history <run-id>`, with what the model wrote, its reasoning when the
provider returns it, its tokens and what it cost. A run with a money limit is
metered: each of its model calls is held against the limit at its model's
price, so its model needs one, or to be served on this machine. A run with none
runs on any model set up. A loop's `policy.spend.per_day_usd` above zero meters
its runs, each held to what's left of the day; zero, or none, meters nothing.

Prepared context never asks for performative approval: it binds the selected
skill, inputs, closure, and drift guards into the receipt. A
consequential action stops once at its owning boundary. An `operation` step
accepts an optional typed `approval` request, and an operation the connector
marks `approval: required` always needs one; the kernel then suspends the call
for one exact host-attested human decision. Otherwise the admitted grant is
sufficient and no performative gate is invented. Use an explicit workflow approval only when no
native effect owns the consequential decision. There is no persistent or
environment-based auto-approval override; development configuration must not
silently acquire live authority.

An approval shows what executes as a person reads it, drawn from the exact
payload its digest binds: an operation says how with `presents` in
`connector.yaml`, a kind (`message`, `change`, `command`, `payment`,
`document` or `table`) and each of its fields by a JSON pointer into the
operation's input, such as `{kind: message, fields: {to: /to, body: /body}}`.
runx draws its own file edits and commands the same way. Every value of the
payload no field reaches is listed with it, so nothing that executes is
hidden. An operation's `revisable` lists the fields a person may change before
approving, such as a message's `subject` and `body`. Their answer carries
`revise`, as `{"approved": true, "revise": {"body": "..."}}` under
`approvals`, and at a terminal `runx resume` offers `e` to edit them. The
revised call is admitted again, its authority, target and policy checked as
any call's, and what executes is the revision, which the person's answer
approved; its receipt names the intent they revised. A field the operation
doesn't offer is refused, saying which it does.

Provider-backed skills list the connectors they call in `run.yaml`; bind an
account with `runx connector use <connector>`: the credential's variable when it
is set, else the secret asked for or piped on stdin, or `--session` or
`--hosted`. See [Credentials](credentials.md) for the storage contract.

Ctrl-C (or the terminal's configured interrupt shortcut) interrupts the whole
active runx context, including supervised tool, JavaScript, adapter, and MCP
child process groups. runx allows a two-second cleanup window, exits with status
130, and treats a second interrupt as an immediate exit. On macOS, Cmd-C is
normally copy; Ctrl-C is the interrupt.

### Skill result JSON

`runx skill ... --json` and `runx resume ... --json` return the canonical
`runx.skill_run.v1` envelope. A sealed run has one caller-facing `result`, a compact
`trace` for workflow runs, its `outcome` (with a `seal_reason` when the outcome
alone does not say why), and the `receipt_id` needed for independent
inspection:

```json
{
  "schema": "runx.skill_run.v1",
  "status": "sealed",
  "outcome": "completed",
  "skill_name": "example",
  "run_id": "run_example_123",
  "receipt_id": "sha256:...",
  "result": {},
  "trace": {
    "workflow": "example-read",
    "status": "succeeded",
    "steps": [
      {
        "step_id": "read",
        "skill": "operation",
        "status": "success",
        "receipt_id": "sha256:..."
      }
    ]
  }
}
```

`result` is the selected method's normalized output: the values of its
successful result step's declared contract, a packet output as its data. The
envelope a run's record keeps a packet in reaches no caller; which packet an
output is, inspection of the method's declared outputs says. When a guard or
an authority refused a step, `refusal` carries why (`code` and `message`) beside what the steps
produced; a failed run's `result` is its failure. Neither is part of the signed
receipt, whose seal records the typed `outcome` and, when the outcome alone
does not say why, a `reason` from a closed vocabulary. `trace` deliberately carries
references rather than step payloads. Intermediate workflow state, child receipts,
and the full signed receipt are written to the local runx state and receipt
stores; process output identity is committed by the receipt. Inspect proof
through `runx history` and `runx verify` instead of paying to copy it through
every agent response. Paused runs keep their exact `requests` and resume
instructions.

### Structured input documents

Use `-i name=value` for small interactive calls; each value is read by the type
its method declares, a string as written and any other type as JSON. For
generated or reusable input, pass the complete method input object through one
workspace-contained JSON document:

```bash
runx skill ./skills/research#research --inputs request.json --json
cat request.json | runx skill ./skills/research#research --inputs - --json
```

`--inputs` is exclusive with `-i`. A file path is resolved
relative to the invocation workspace and must identify one contained, regular,
UTF-8 file. File and stdin input are capped at 64 MiB, must decode to exactly
one JSON object, and then enter the same selected-method defaulting and type
validation as inline inputs. runx does not echo a rejected document in its
diagnostic.

A `null` is a value where an input accepts one: a `json` input, or one whose
schema admits null, receives it as given. Where the input doesn't accept null,
a `null` gives it nothing, as an absent field does: an optional input is left
out, its default applies, and a required one is missing. So a step with
nothing to forward can hand on `null`.

This is a control-document transport, not a high-volume execution profile. Put
large immutable content behind the digest-bound artifact/page boundary and put
durable histories behind data cursors rather than carrying either through workflow
context.

`runx skill inspect` also accepts `--inputs file|-`. Inspection binds known
caller inputs to check concrete connector targets under `--run-authority` or
`--authority`;
values produced by later steps remain unknown until execution. Every actual
call rechecks its target and current grant before provider execution.
The inspection's `readiness` summarizes setup for starting the selected
method. The `connector_readiness` rows include possible child calls, even
when the current inputs skip them. A run can start and later pause for a
connection or refuse an operation. Inspect the rows before granting access.

The run's `outcome` describes execution. A method can finish successfully
and return a decision to stop. For example, when `research-brief` lacks
evidence it can return a `research_packet` with `needs_more_evidence` and
no `content_draft_packet`. Read the method result before acting on it. For
an external action also check the provider operation's finality and readback.

The global link points at `packages/cli` in this checkout. Rebuild with
`pnpm build`; do not reinstall.

## Package Topology

Rust owns the trusted local runtime path. The Rust crate graph is the enforced
boundary map:

- `runx-contracts`: domain-neutral Rust contract types plus shared schema
  emission and reconciliation; domain crates contribute the contracts they own.
- `runx-core`: pure state-machine and policy decisions.
- `runx-parser`: pure skill, method, workflow step, test, and tool manifest
  parsing.
- `runx-receipts`: canonical receipt model, hashing, signatures, and tree
  verification.
- `runx-runtime`: impure local runtime, adapters, exact process invocation and
  supervision, test replay, journals, registry clients, payment gates, MCP,
  and execution.
- `runx-cli`: native `runx` binary over the runtime.

The TypeScript package graph is the client, protocol-extension, wrapper, and
generated-contract layer:

- `@runxhq/contracts`: generated validators and TypeScript types over the
  Rust-owned schema artifacts.
- `@runxhq/cli`: npm distribution wrapper and client presentation around the
  native CLI.
- `@runxhq/client`: finite native invocation and portable response formatting
  over generated contracts.

For the generated package export index, see [docs/api-surface.md](api-surface.md).

`runx-runtime` is the canonical local runtime. It owns local skill, workflow,
test, receipt, history, policy, authority, payment, typed
execution-boundary evidence, MCP, and built-in adapter execution for the native
CLI path.

TypeScript remains for generated contracts, CLI/client wrappers,
cloud/product integrations, host adapters, and protocol helper SDKs over
language-neutral protocols. Host adapters can shape host responses over
the runx host protocol; they do not own local execution. Tool authors target
manifests and process contracts, so they do not need Rust, `runx-core`,
`runx-runtime`, or a fork of the core repository. Source-event ingress, hosted
runtime binding, and registry and read-model access are separate protocol lanes.

Command-surface ownership:

| Surface | Canonical owner | TypeScript role |
| --- | --- | --- |
| `runx skill` local execution | `runx-runtime::execution` via `runx-cli` | npm launcher/client wrapper |
| `runx test <path>` | Rust test replay | tests and wrapper views |
| receipts and history | Rust receipt store and journal | display/client views |
| policy, authority, payment, x402 | Rust core/runtime policy | published type mirrors and product UX |
| governed data operations | the store connector's native driver | generated types, helper SDKs |
| non-execution extension protocols | lane-specific Rust/cloud owners | generated types, helper SDKs, provider glue |
| skill authoring | `runx-runtime` authoring service plus `skill-lab` | npm launcher only |
| marketplace and docs projection | Rust-owned registry views and contracts | generated docs and client views |

Stateful product work should use the governed data-plane shape in
[docs/governed-data-plane.md](governed-data-plane.md): domain skills own
meaning, while the store connector keeps bounded reads, append-only event
writes and key reads.

Workflows call the store's operations, `events.append`, `events.read`,
`key.inspect` and `keys.list`, as operation steps. A step names a stream's own
name and a key, and the runtime places the stream under the package the step
runs in: a package reads and writes its own streams with no naming, and reads
another's only by naming its `package` under a term. With no store instance
confirmed, the streams live in the workspace store, a SQLite file at
`.runx/store.sqlite`; `runx connector use store --parameter url=...` moves them
to another SQLite file, Postgres or Redis. The person's own data uses the
`private` connector, its own file in the runx home, where every call needs a
term, whose events can also be standing and end on a date, which its listings
and searches select by.

Large local inputs use `artifact.admit` and `artifact.read`. Admission snapshots
one contained regular file, binds its media type, byte count, and whole-file
digest to an opaque logical-run-scoped reference, and never exposes the host
path. It gives a `runx.artifact.v1` artifact, labelled `configured_model`
unless the step gives `labels: {sharing: local_only}`. The current total admission ceiling is 512 MiB. Reads take the
artifact's `ref` and return `runx.artifact_page.v1` pages: exact offsets, the
page's `range_digest` and the whole artifact's `digest`, `next_offset`, and
`eof`, in pages of at
most 4 MiB using base64, character-safe UTF-8, or JSON-array record framing;
the default page is 1 MiB. The 4 MiB limit is a page ceiling, not a total-file
ceiling. `fs.read` and `fs.read_bundle` share the same containment and hashing
owner for bounded text; they are not alternate large-file transports.

`fs.list` and `fs.search` honour ignore files beneath their starting
directory and skip secret paths and nested Git worktrees. To inspect a
worktree, name a path inside it. When the filesystem denies access to a
file or directory, the result includes its path in `skipped` alongside the
entries or matches the tool could read. `fs.search` also searches the one
file its path names. Both take a `glob` a path must match; a listing with one
still walks every directory and lists only what matches. A listing past its
`max_entries` is `truncated`, and one given `after`, the last entry an earlier
listing returned, goes on from there in the same order, so a directory of any
size is listed whole, page by page. `git.log`,
`git.show` and `git.diff` read commits with their changed files, one commit or
one file at a revision, and patches between revisions or against the working
tree, all bounded.

`fs.edit` replaces exact text in one file, `{path, edits: [{old, new,
replace_all?, line?}]}` applied in order: each `old` occurs once, or at least once with
`replace_all`, or the call is refused with why. A replacement's `line` limits
it to one line in the file as it stands when that replacement runs and
requires the read's digest. The tool also accepts line ranges,
`{path, expected_digest, edits: [{start_line, line_count, new}]}`. Lines count
from 1 in the original file; zero `line_count` inserts before that line. Ranges
must not overlap, and `new` includes its intended line endings. A list uses
exact replacements or ranges, never both. Range edits require the read's
`content_digest` as `expected_digest`, so stale coordinates cannot write.
Every change is bound to what it
was written against: `fs.write` and each `fs.apply_bundle` write take the
`expected_digest` a read returned (`content_digest`) for the file they replace,
or `create: true` for a file that must not exist, and a delete is `{path,
expected_digest}`; `fs.edit` is bound to the content it read. A change whose
file differs from what it names is refused, naming it, and each file is checked
again immediately before its atomic rename, under the workspace's lock held
alone. A change to a file that exists must name its digest, at any reach, so
no change replaces or removes content its writer did not read: a blind
overwrite or delete is refused. A write that names nothing is a new file's,
which must not yet exist.

Every change a run makes through these tools is journaled in the run's kernel
state: before a bundle's first rename runx records what each file held and the
directories it will create, and after it, how it ended. A bundle a crash left
begun is rolled back by the run's next driver, or by its close, so a bundle is
applied whole or not at all. Each tool's output names its `journal` entry and
each file's `before_digest`.

**Effects and reach.** A run's authority says what the run may change,
`effects`, and where its tools may go, `reach`. A host sets both on a run, and a
method or step in `run.yaml` can only narrow them: `none` is narrower than
`ask`, and `ask` than `allow`; `workspace` is narrower than `inputs`. What
applies to a step is the narrowest of its host's, its method's and its own, a
turn's calls run under their agent step's, and a child run holds what the step
that started it holds. A value wider than the host's narrows nothing. With no
host, a run takes `effects: allow` and `reach: inputs`; that means only that no
host set them, never that a person ran the command.

`reach: workspace` confines native file access to the workspace.
`reach: inputs` also admits existing absolute paths supplied as run inputs.
runx records their canonical paths when the run starts and retains them on
resume. An input directory grants access beneath it. A file input grants
access to that file alone. A child run can only narrow access through its
own inputs. Both reaches allow a skill to read its own bundled files through
`$package`.

Both reaches refuse registered file-based secrets and known secret paths,
including environment files other than templates, private keys, credential
files, and files inside `.priv`, `.git` or `.runx`. Git patches omit secret
paths from their contents. runx checks the process's workspace and working
directory against the run's reach.
A process runs with its operating system user's permissions. Under
`effects: ask`, process execution, including `cli.capture_help`, uses the
normal command approval floor.

**The approval floor.** `effects` is decided on the floor, at any depth, before
a step or call is claimed, so nothing waiting on the person is ever "may have
run". Under `effects: allow` nothing waits. Under `effects: ask` every change
with no approval of its own waits on a person: a step that changes the
workspace or runs a process waits on an approval of gate type `tool` (a native
tool that changes something, `fs.edit`, `fs.write`, `fs.apply_bundle`,
`runx.skill.apply`, `command.execute` or `process.start`, a named tool runx
runs as a process, and a workflow's process step), which carries exactly what
executes: for an edit each file with its unified diff and the digests of what
it replaces and becomes, for a command its argv, directory and digest. A
connector operation that writes, whether an agent's turn call made it or a
skill's fixed step reached it, waits on its call's one gate, of gate type
`write`: admission opens it bound to the call's exact intent, carrying the
call's input, and lists every reason the call waits, so a call that may also
consume provider credits with no quote names that reason on the same gate and
the person's one approval answers both. A write that carries an approval of its
own, its operation's declared one or its step's `approval`, keeps that one and
the floor adds none. A package's own `store` state is exempt, unless its step carries an
`approval`. A person who declines it refuses the call. Under `effects: none`
every change is refused, at any depth: every local effect, every provider write
even with its own approval, every `store` write, and every purchase. Keeping
the person's exact words, an append to a `said:` stream on `private`, is no
change to the workspace or at a provider, so a read turn may keep them, and
the term its host grants on `private` decides it, as it decides every
`private` call. Anything else on `private`, an `observed:` stream included, is
refused under `none` like any other write.

A run is also checked before it starts against what's certain to change
something beneath each of its steps under `effects: none`: a fixed step that
changes something, a script's own listed tools and operations, and the same in
the closure of each method a step lists. A read a connector's process carries
out passes only from a connector that is verified or that a person trusted,
since its `read` is its author's promise. A run that reaches any of these is
refused as it starts, naming each, and runs no step. An agent's calls and
loads are its own choices, so the floor decides each one as it's made.

A turn's own call never writes to `store`, at any `effects`: a stream is
written by a package's deterministic step, and a turn's call to a `store`
write is refused saying so.

`standing_approvals` on the run's authority are a person's bounded
confirmation, each exactly one of `{"edits": {"paths": [...]}}` (changes to
files under those workspace-relative paths, by whole components; `""` is the
whole workspace), `{"commands": {"argv_prefix": [...]}}` (a command whose argv
begins with those exact tokens; argv has no shell, so a prefix admits nothing
beyond it), `{"operations": {"names": [...]}}` (a write by a connector
operation named `<connector>/<operation>`, or any operation of exactly one
connector, `<connector>/*`) and `{"local": true}` (every local effect the floor
holds). A covered step runs without pausing, and its record and receipt name
the entry that admitted it. A `runx resume` document may carry
`standing_approvals` in the person's lane: runx records the new set, runs every
later step under it, and approves each open floor approval it covers. Standing
approvals never cover a write's own approval.

**What an approval executes.** Every approval gate carries what executes once it
is approved: an operation its input, a local effect what the floor shows, an ask
its `{reason}`. `summary.payload_digest` is that value's stable digest
(`runx.stable-json.v1`); the value rides as `payload` up to 64 KiB and beyond
that as `payload_artifact`, a project artifact holding its canonical JSON. A host
recomputes the digest before it offers Approve.

**Processes that outlive a call.** `process.start {command, args, cwd, env,
tty?: {rows, cols}, max_seconds?}` starts a dev server, a watcher or an
interactive program and returns its `process_id` (`runx.process.v1`); the floor
holds it on its argv like a command. Each runs under a supervisor of its own,
the runx binary run again in its own session, which owns the child (in a
pseudo-terminal when `tty` is given, on Unix hosts), writes its output to a
bounded log in the project's runx state, stops it at `max_seconds` only when
its start asked for a bound (otherwise it runs until it exits or is stopped),
and records how it exited. It outlives the run that
started it and belongs to that run's actor: any later run of the same actor in
the project reaches it. `process.read {process_id, after?, max_bytes?}` returns
the output after a cursor (`runx.process.output.v1`: stdout and stderr tagged,
or the terminal's output, with the `next` cursor and the bytes the log no longer
keeps), and whether it still runs; `process.write {process_id, input}` types to
its stdin or terminal, control keys included, a write sent again under the same
call applied once; `process.resize {process_id, rows, cols}`; `process.stop
{process_id}` terminates it, then kills it; `process.list` lists them. A start
is recorded, keyed by its call, before its supervisor is spawned, and the
supervisor confirms it under a lock it holds for its life, so the same call
sent again returns the same process and a start no supervisor confirmed is
settled as failed once its lock is free. The person lists, reads and stops
them with `runx process list [--actor ref]`, `runx process read <id> [--after
cursor]` and `runx process stop <id>`.

A `command.execute` a run makes is followed the same way while it runs,
whichever driver runs it: it is recorded as a process of kind `command`, named
by its `call` (`<run id>#<step id>@<attempt>`), its output written to that
process's log as it is read, so `process.read` and `runx process read` follow it
by cursor, and a stop sent to it stops the command. A command takes no input,
and its call's result still carries its whole bounded output.

### Local Process Boundary

Process tools (`tool: { command: ... }`) are trusted host code.
Their exact non-secret configuration is declared through
`environment.required` and `environment.optional`; credentials use the
separate credential contract. runx controls exact argv, cwd, delivered
environment, stdin, timeouts, bounded output, process groups or Job Objects,
kill-tree behavior, and cleanup.

Receipts record `trusted_host_process`. That is an honest observation, not a
filesystem, network, or syscall-confinement claim. Capability and provider
scopes still govern the native or hosted operations runx performs on the
skill's behalf; a local subprocess cannot turn those strings into OS
permissions.

Authors declare newly required JavaScript helpers, for example
`tool: {module: inventory.mjs, requires: [parseData]}`. Unsupported declared
requirements fail workflow admission before effects. runx does not infer helper
calls or use this declaration as a permission; omitting it loses the old-runtime
guard. The baseline `parseUrl` helper predates this declaration.

JavaScript modules use a different boundary. Their worker receives no ambient
OS environment, credentials, workspace path, network API, process API, clock,
or randomness; only the validated in-memory module closure, JSON input, exact
declared non-secret environment, and fixed limits cross the worker protocol.
Native integer inputs outside JavaScript's safe integer range are refused
before module execution rather than silently rounded. Pass exact large IDs or
amounts as strings. Floating-point inputs retain IEEE 754 semantics.

`artifact.store` retains a selected canonical JSON result as a
`runx.artifact.v1` artifact. `artifact.open` checks its current-project root,
size and digest, then returns an artifact whose `ref` `artifact.read` pages,
with the label it opened.
Store and open require `reach: inputs` and `artifact.write` / `artifact.read`
scopes respectively. The existing `artifact.read` page tool requires `fs.read`;
it accepts logical-run-scoped references admitted by either source. References do not
grant permission. Use immutable result parts and a
compact continuation instead of growing history in CLI input.

## Capability Packs

runx is the generic execution engine. Product workflows stay outside the runx
CLI and ship as local skills, methods, and tools in the consuming repo.

The intended extension model is:

- `runx` owns generic runtime, thread, outbox, receipt, and handoff machinery
- service repos own their product workflows as local capability packs
- operators execute those workflows through normal skill invocation
- CLI, API, and GitHub-comment triggers all normalize into the same capability
  execution envelope, while the thread stays the review/control object

From inside a product repository, `runx skill ./skills/<workflow>#<method> -i
name=value` resolves that repository's local capability pack. A workflow is
never a privileged engine command: there is no `runx docs ...` or
`runx outreach ...` path inside the engine.

`github-issue-to-pr` follows the same boundary. runx owns the generic source-thread to
scafld to PR machinery; service repos own Slack, Sentry, owner assignment, and
publish policy. See [docs/github-issue-to-pr.md](github-issue-to-pr.md).

## Standalone Skill Packages

The `skill-lab` skill authors a package. It inspects the target and the skills it can reuse,
requests a closed architecture decision and change draft, binds both to the
inspected package digest in native code, stages the exact candidate and
replays its tests, then applies the same bytes transactionally to `target_dir`, which
must stay inside the workspace. It owns no templates and never adds a
placeholder JavaScript module. Nothing needs initializing first: a repository
or the `skills/` directory marks the project.

```bash
runx skill runx/skill-lab#build \
  -i objective="Create a bounded documentation decision skill" \
  -i target_dir=skills/docs-demo
```

Without `--drive`, the run stops at `needs_agent`, prints an answers
template and exact `runx resume` command, and leaves the target untouched. Add
`--drive` only when this run should use the configured in-process model
loop. To cold-start without installing runx first, invoke the same command
through `npx @runxhq/cli`.

Reflection uses `skill-lab#draft` to get the proposed change without writing
the package. runx can bind a new regression to the exact inputs of a recorded
invocation in the same workspace, without carrying over its authority or
effects. For effectful behavior, the draft supplies a controlled native test
case. Reflection asks for approval when a new case fails an assertion on the
inspected base and the candidate passes the full package suite. The approval
binds the exact candidate files.

Community skills should be authored and published as standalone packages
through this lane. The main `runx` repo is the lane for runx-maintained skills
and runtime code, not the registry's community packages.

Prefer declarative workflows composed from native tools and existing skills. When
irreducible deterministic domain computation needs JavaScript, declare a worker
step, `tool: { module: ... }`; the module receives resolved inputs and returns
JSON while runx owns the process protocol. A frozen second argument carries
exact manifest-declared non-secret environment values when needed. Use a
process tool, `tool: { command: ... }`, only for a real executable or protocol
boundary. See
[Skill Author Runtime Contract](skill-author-runtime-contract.md).

Registry search and install now normalize public trust into three tiers:
`first_party`, `verified`, and `community`. Richer provenance and attestation
metadata still travels with the registry row, but the user-facing install/search
surface stays readable.

`runx registry package <SKILL.md|skill-dir> --json` projects the exact
parser-owned publish artifact without writing a registry row; given a
`connector.yaml` or a directory holding one, it projects a connector instead. Hosted and
third-party publishers should consume that output instead of implementing
their own package-file discovery. A skill package carries each connector it
declares at `connectors/<name>/` (its manifest, the tools its
process operations run, and its `README.md` and `mark.svg` when present), and
its metadata binds every declared connector by `ref`, `version`,
`manifest_digest`, `connector_digest` and `runtime_capability`. Every package
carries `runx.package.json`, which marks the installed package's root.

`runx registry package <connector-dir> --json` projects a connector published
on its own: the same files at the package root, the parsed manifest,
its content digest (over every file, which names the version and which the
registry signs), and its manifest, connector and operation digests. The
connector names itself: its manifest `id` is its whole name.

Connectors are published only to a hosted registry: runx's registry unless
`--registry <url>` or `RUNX_REGISTRY_URL` names another.

- `runx registry publish <connector-dir>` sends that package; the registry
  reads it natively, publishes it only when the authenticated publisher owns
  the name's namespace, and the CLI checks the recorded ref and content digest
  are the package's. Its version is `sha-` and the first 12 hex digits of the
  content digest.
- `runx registry install <name>[@version] [--digest <content-digest>]`
  adds what is published under that name. For a connector, the version goes to
  the project's added connectors,
  `.runx/added-connectors/<name>/<version>/`. The signed manifest
  must name that connector (never a skill), version and content digest under a
  trusted key scoped to its namespace, and the staged files must load and
  repackage as exactly those files before they are renamed into place. A
  version directory is written once and never rewritten: installing it again
  is `unchanged`, and other files under the same version are refused.
- `runx registry install --records <file or -> [--registry <url>]` installs
  signed skill version records a host already holds, such as an operation's
  closure, in place of a ref: one JSON array of the records the registry
  serves at `/v1/skills/<publisher>/<name>/versions/<version>/record`, from a
  file or stdin as `--inputs` reads its document. Each is verified against the
  keys trusted for the registry `--registry` names (runx's registry unless it
  names another) and installed into the project exactly as a publish installs
  its closure's records; a record that does not verify stops the install with
  the same typed error as any install. A closure holds only skills: the
  connectors a skill binds travel inside its record's package files.

The packages you write sit beside your source; the packages runx adds sit in
the project directory, `.runx/` (or `RUNX_PROJECT_DIR`). `skills/` holds the
skills you write (`skills/<name>/`, or `skills/<publisher>/<name>/` for your own
copy of a registry skill) and `connectors/` your own connectors
(`connectors/<name>/`). `.runx/added-skills/` holds every skill added from a
registry by `runx registry install`, by running a registry ref or as a
registry step's child (`<publisher>/<name>/<version>/`), each with the
registry's signed manifest as its `signature.json`. That signature is the
package's identity: a run binds it as `<publisher>/<name>` only while it
verifies against the package's exact bytes, and refuses it otherwise, so a
committed package keeps its identity in CI and on a teammate's machine, and
nothing else in the workspace can state one. Install marks both directories
`* -text` in their `.gitattributes`, so a CRLF checkout never changes those
bytes. The core skills this release carries materialize into the runx home,
at `<home>/bundled/<name>/<version>/`, never into the project.
`.runx/added-connectors/` holds installed connectors (`<name>/<version>/`) and
the runtime capability connectors (`store`, `web`, `artifact`) a skill uses,
added from the release and checked against it on every read. Yours take
precedence: a skill or connector of the same name in `skills/` or
`connectors/` is used over what runx added, whatever version or manifest a
reference pins, so a locally edited copy composes with everything that names
it. A connector binding pins the digests it was confirmed for, so an edited
copy is bound again before it holds a credential. The runtime capabilities
are never replaced. A connector has one name, such as `github` or
`google/calendar`. Every other connector, runx-maintained ones included, is a
published package: a published skill carries the connectors it binds, and a
local skill binding a connector outside its own plugin pins that connector's
`manifest_digest` once `runx registry install` has added it. A version
directory is written once; other bytes under it are refused. The runx home
keeps keys, configuration and state, not packages.

Use [skill-discovery.md](skill-discovery.md) for the maintained category list,
registry search flow, and duplicate-check standard before proposing a new
first-party skill.

## Skill And Execution Profile

Executable skills split authored skill content from execution profiles. A
package's `run.yaml` is its execution profile:

```text
skills/github-issue-to-pr/
  SKILL.md
  run.yaml
```

Direct execution accepts the package directory or the `SKILL.md` inside it. A
lone markdown file is not a skill package.

In a workspace that owns a `skills/` directory of packages, a root `SKILL.md` is the
workspace operator manual exported to agents; it is not an executable package
boundary around the repository. Executable package discovery starts at
`skills/*/SKILL.md`. A standalone workspace root remains a package, and a root
`run.yaml` explicitly opts a workspace root of skills into package ownership.

Execution profiles use a strict YAML subset: no anchors, aliases, merge keys,
custom tags, multi-document markers, duplicate mapping keys, or unknown profile
fields. `minimum_runx` is required and read before anything else, so a package
that needs a newer runx is refused by name. Keep capability and receipt
mappings explicit in the method that uses them.

A method's result comes from its last step unless `result_from` names its
intentional public result producers. A connector requirement is derived from
the steps that call it, so this package declares no `connectors:` block:

```yaml
minimum_runx: 0.12.0
methods:
  publish:
    description: Publish one post to a submolt, once its exact text is approved.
    result_from: [publish]
    steps:
      - id: publish
        operation: moltbook/post.create
        idempotency_key: $input.idempotency_key
        approval:
          reason: Approve publishing this exact post.
          type: moltbook_post
        result:
          required: [post]
        inputs:
          submolt_name: $input.submolt
          title: $input.title
          content: $input.body
```

A `connectors:` block says only what steps can't: a pinned `manifest_digest`,
or a slot several connectors fill, which steps call by the slot's name. A slot
with only `from` is served by the first connector in that order that can serve
the call: one that's here, connected, and whose quote the run's money limit
covers. One that would need the person is passed over without asking them, and
the call's receipt names each connector passed over and why. When none can
serve and connecting one would let it, the call waits on one setup request, a
`slot` requirement listing each of the slot's connectors with why it can't
serve now, what a call costs and how it would be connected; connecting any one
answers it, and a priced one is connected with the daily limit its loop may
spend. web-search's search is such a slot, and every connector in it answers
in the same format:

```yaml
connectors:
  search:
    from: [exa, browser]
methods:
  search:
    steps:
      - id: search
        operation: search/search.query
```

`runx://connectors` lists every connector a person can connect, as every
screen draws one: its mark, its name, what a call of each operation costs, the
ways it can be connected (`nothing`, `session`, `key`, `account`) and the
hosts its calls go to. A run connects one with `runx/connector.connect`: one
not connected yet waits on the person connecting it in runx's own form, so a
key never reaches the run.

A slot with `choose: $input.<path>` as well is served by the connector the
run's input names, which must be one of `from`: a refund goes to the
payment's own provider, for example. A write's slot always names its
connector this way, since a write never moves to another connector once it
may have been sent. A turn's `calls` reach a slot runx fills in order through
the skill that holds it, not by the slot's operation.

A method states its purpose in `description`: what it does and when to use it
rather than the skill's other methods, in a sentence or two. A model chooses a
method by it: the tool a turn offers for the method carries it, the tool
`runx mcp` serves for it carries it, an export's method index lists each method
by it, `skill inspect` shows it, a load lists it, and `skill.search` and
`runx list skills` show it. Only a skill's one method borrows the skill's
description when it has none, so that method needs none of its own. In a skill
with several methods each is told apart by its own description, so packaging
refuses one where a method has none, naming the method: `runx registry package`
and `runx registry publish` refuse it, and the core-skills audit holds each
runx-maintained skill to it.

The verb, scopes, target and readbacks come from the connector operation, and
the kernel confirms a write by its declared readbacks before the step
succeeds. The approval request is optional unless the operation requires one.
When present, it is part of the intent digest and the kernel returns a
resumable approval request before dispatch, addressed by the step that asks,
with the gate `operation:<intent digest>`. The
runtime constructs the operator summary from the admitted connector,
operation, target, scopes, payload digest, intent digest, and amount when
present; package code cannot inject a second free-form account of the act. Do
not place an `ask` step next to the same operation; one effect has one approval
owner.

For generic native `fs.write`, `fs.apply_bundle`, and `command.execute` calls,
the tool's exact scopes and containment are sufficient by default. Add an explicit `ask` step only when the domain action
itself requires a human decision, such as publishing a release. runx does not
infer that requirement from the capability's write-shaped effect.

The host protocol represents every unresolved request with the generic
`needs_agent` run state. CLI JSON and human output normalize a request set made
only of approval or purchase requests to `needs_approval`; mixed or model-authored request
sets remain `needs_agent`. Both resume the same sealed checkpoint through
`runx resume` and neither opens an interactive prompt. Fixture `expect.status`
uses the same distinction from the recorded pending requests: an approval-only
stop cannot satisfy `needs_agent`.

The money a payment call moves is derived from its operation's inputs, which
the connector declares, so a step never states an amount. It is part of the
plan digest and appears in the operator summary. Under a money limit, `USDC`
units count as micro-USD and `USD` units as cents. The
provider operation also needs a declared USD quote, including an explicitly
documented zero when it charges no call fee. A known transfer amount does not
establish an unknown provider fee, and a missing quote is refused under the
limit rather than counted as zero.

An operation may declare what its provider charges per call:
`cost: {usd_micro, per: request | success, source: docs | rate_card | observed,
source_url}`. `per: request` is billable once the request may have left;
`per: success` only when the provider answers as the operation accepts. The
price and its basis are part of the operation digest, so a changed price is
confirmed again before it runs; where it was read is not. The quote covers the
whole operation's declared request sequence. Metered paging needs separately
accounted requests; a free reader may page. `usd_micro: 0` explicitly declares
free. Omitting `usd_micro` from a cost declaration describes metered usage whose
USD quote is unknown; omitting the declaration does not establish a free call.
A strict money limit accepts neither unknown case. Without a limit, a quoted
charge is refused, and declared unpriced metering uses bounded-use authority or
asks once for native approval of the exact call. An empty use-limit object is not a bound.

`runx skill inspect` shows the declaration. A call's packet carries
`cost: {quoted_usd_micro?, settled_usd_micro?, payer}` when cost is declared;
unknown quotes and settlement stay absent rather than becoming fictional zeroes.
A possibly charged timeout, invalid response or partially completed read retains
its reservation and evidence use. State idempotency and duplicate-effect
tolerance do not cover another charge from the original reservation: reconcile
the result, or admit a new separately bounded call while preserving the original
uncertain attempt. A provider's enforced deduplication must cover the whole call
and its charge, and its implementation must actually send the native key.

`result_from` is not a list of workflow leaves. It returns the values of each
selected successful step's complete declared contract, each packet as its data.
Approvals and intermediate evidence remain in the separate operator context and signed
receipts. Multiple names are for mutually exclusive result branches or
deliberately combined, non-overlapping contracts; two successful producers may
not emit the same key. Preparation resolves every result producer through its
exact method, tool manifest, or nested skill and rejects a missing semantic
output contract before any step executes. Declare the step's `outputs`;
transport output is never an implicit workflow result. An output with a
`packet` is kept as an artifact of that packet, and `result_as` names the
output a step's whole result becomes, with its packet on that output.

A method's optional `outputs` narrows those producers to its declared public
fields and validates the result. Use it to exclude private control values while
returning a domain report and native operation evidence directly; a worker that
only joins those values is unnecessary. Declare a conditional operation's output
`optional: true` when its branch can be skipped.

A package's tests live in `tests/<name>.yaml`, one test each, and the data they
read under `fixtures/`. The package should contain only the files the skill
uses at execution time: `SKILL.md`, `run.yaml`, deterministic method modules,
schemas, `tests/`, `fixtures/`, its `evals/`, and narrowly scoped `context/` or
`references/`. Do not add
README/changelog/setup docs, generated state, logs, screenshots, private
provider config, or broad project plans inside a public skill. The public docs
for the package belong in `SKILL.md`; external guides belong under `docs/`.

See [composing-skills.md](composing-skills.md) for composing skills into a workflow and
[publishing.md](publishing.md) for publishing and trust tiers.

Use `code-plan` for bounded change planning, `skill-lab` for skill-package
design and improvement, and the named downstream execution lane for mutation.

## Tool Authoring

Reusable runx mechanics and security boundaries belong in the native Rust
tools. Skills should compose those native tools instead of shipping request,
filesystem, Git, hashing, packet, approval, credential, or receipt wrappers.
Use `runx tool inspect <name> --json` to inspect the contract that both workflows
and driven turns execute.

The repository-level tool package shape remains for a genuinely separate
executable or protocol boundary that should be callable as a tool:

```text
tools/<namespace>/<tool>/
  src/index.mjs
  fixtures/*.yaml
  manifest.json
  run.mjs
```

`manifest.json` is the execution contract and sole owner of the tool name,
source, inputs, defaults, artifact projection, scopes, and governance metadata.
Process code contains only the domain behavior the native tools cannot
express.

```bash
runx test ./skills/<skill-that-calls-the-tool> --json
```

A tool is proved through the skill that calls it: that skill's tests run the
tool on the path a user runs.

When a `run.mjs` entrypoint is needed, it is a thin process shim and owns no
contract metadata. Loading the package validates the manifest and binds the
digests of its declared source files without rewriting either. Do not create one of these packages merely to
wrap a capability already owned by a native tool. The declared entrypoint
must run directly on the supported Node runtime; do not probe for build output
or import uncompiled TypeScript.

## runx-Maintained Packages

The runx-maintained skills are explicit about why each package is public:

- canonical governed skills: `charge`, `dispute-respond`,
  `skill-lab`, `skill-review`, `least-privilege`, `skill-adopt`,
  `policy-draft`, `receipt-audit`, `refund`, `operations-review`, `message`, `pay`,
  `invoice-pay`, `weather`
- context skills: `brand-voice`

Other bundled packages stay in the same `SKILL.md` + `run.yaml` shape, but are
internal, with `visibility: internal`. Owned workflow stages live below
their public skill at `skills/<skill>/workflow/<stage>/run.yaml`, not as root
packages.

For first-party skill proposal work, the core builder bar is explicit:
proposal packets should name the real pain being solved, explain fit against
runx's current skills, surface maintainer decisions cleanly, and avoid
builder residue or placeholder targets.

See `docs/operator-console.md` for the manager-dashboard model that lets agents
operate projects, workspaces, products, or accounts through the same governed
lanes as the UI.

Each ships as a portable `SKILL.md` plus a colocated execution profile at
`skills/<skill>/run.yaml` when it exposes methods, with its tests beside it in
`tests/`. Bare skill names resolve to the workspace's own skills or
to the core skills this release carries. `runx/<name>` names a core skill and
nothing else, at every depth, so no workspace copy shadows it; it materializes
into the runx home at `<home>/bundled/<name>/<version>/` when first used. Every
other package runs by its `publisher/name[@version]` ref, optionally with
`--registry` and `--digest`, unless your own copy at
`skills/<publisher>/<name>/` answers it; only a trusted, signed registry
package is added to the project, at
`.runx/added-skills/<publisher>/<name>/<version>/`. A ref without a version takes
the newest version this runx reads: when the registry's current version needs
another runx, the newest older version this one reads is used instead, and the
output's `newest_unread` names the version passed over and why. A version named
outright is used as named, or refused when this runx does not read it.

Agent steps can also demand-load skills as context instead of executing them.
Reference reusable judgement, operating procedure, or capability skills from an
`agent` step's `context.skills`:

```yaml
context:
  skills:
    - ../brand-voice
    - registry:runx/brand-voice@0.2.9
```

The runtime injects each referenced `SKILL.md` as a generic
`runx.skill.context` artifact in the agent invocation `current_context`. Local
path refs resolve relative to the package; `runx skill` fetches each registry ref
the project does not hold before the run, into the project's added skills, and
the runtime reads it from there, never from a registry during execution. A
registry skill is installed only as its registry signed it, and is read only
once its `signature.json` verifies at the version the ref pins; its provenance
is what that signature states: its skill id, version and digests. Context
skills are bounded, digest-labeled, and presented to a driven turn's model as
untrusted advisory data.

Skill steps can execute registry skills too, naming the method with `#`:

```yaml
steps:
  - id: build_docs
    skill: registry:acme/docs-build#build
```

`runx skill` fetches each one the project does not hold before the run, from
runx's registry unless `--registry <url>` or `RUNX_REGISTRY_URL` names another
hosted registry. A registry child is added to the project's
`.runx/added-skills/<publisher>/<name>/<version>/` like any other added skill,
and a package's tests read the registry children its project holds. A
child binds only after its signature verifies at the version its ref pins, so
an installed package never runs an altered or unsigned copy.

A host attached with `runx mcp` finds such a skill with `skill_search` and
runs it with `skill_call`, through the normal runx kernel path, so receipts,
policy, approvals, and resolution requests behave the same way.

## Workspace data across upgrades

The workspace kernel stores run events, inboxes, approval and effect
records, and indexed receipts together. Keep the kernel database and its
workspace files, including admitted artifacts and installed packages, in
the same backup. Include external receipt directories and configured skill
stores in the same backup if they hold evidence for those runs. A full
service backup also includes the runx home for workspace registration and
private data. Stop the service and any independent writers before copying
the state files, and
verify restored receipt trees and resumable runs before using a restored
workspace.

The open-run index is built automatically the first time this build opens
an existing version-5 kernel database. It is derived from run heads, and
keeps the database version, events, and receipts unchanged. Both older
version-5 binaries and this build can read the resulting database. A
different kernel format still requires its original reader.

Retain the entire run tree and the blobs and artifacts it references for
as long as a run can resume, reconcile an effect, or supply audit evidence.
A receipt by itself cannot reconstruct all of the run's model requests,
context, and tool results.

## Receipts

Local receipts are append-only JSON files under `.runx/receipts` unless `RUNX_RECEIPT_DIR` is set. `runx verify <receipt-id>` shows what a receipt says, with its signature's `verified`, `unverified`, or `invalid` status, and verifies the tree it belongs to. Once a skill package and method resolve, a blocked preparation also seals a `blocked` refusal receipt; the JSON failure returns its `receipt_id` and prepared-context digest so rejected input or context admission remains inspectable without echoing the rejected value.

In the default project store, `runx verify --expire-copies-before <RFC3339 timestamp> --json` removes old receipt files whose exact signed bytes the kernel already holds for a sealed run. It reports the copies and bytes removed. The default bulk audit includes sealed workspace receipts from the kernel. Preserve the kernel database when moving the receipt store. Verifying a specific receipt ID can restore its tree's files. Standalone receipts, open runs, journal events, and artifacts have no time-based expiry.

A receipt store's `index.jsonl` marks it as one this runx wrote. A receipt
directory from before runx 0.12, which holds receipts and no such index, is
refused by every read and write, saying 0.12 doesn't read it and to move it
aside to start a new store. Nothing in it is read.

Workflow receipt lineage is an immutable one-way tree. The parent commits each
child receipt ID and exact signed-body digest; a child never names its parent,
so receipt identity stays content-addressed. Every verifier applies one rule to
a tree: each receipt is committed once by its parent, and a tree holds at most
64 levels below its root. A verifier reads a tree's receipts as it walks it,
keeping only the path it is on, so a tree of any size verifies anywhere: a
script step's `max_calls` is the script's to set, and each skill call it makes
adds three receipts (its own, its child run's and that run's step). A receipt
two parents commit is refused, and two different signed bodies under the same
receipt ID are ambiguous and fail verification.

An operator who holds runs to some number of receipts sets `max.receipts`, and
a run holds its tree to it as a budget, as a script holds its calls to
`max_calls`: each step and call counts its receipt as it is admitted, at every
depth, and one that would take the tree past it is refused before it runs
(`receipt_budget_exceeded`), so a run that did its work always seals.

The tree's 64 levels are what bound how deep runs nest, alike on every
machine. A child run seals its receipt beneath the step or call that started
it, so a level of nesting takes two levels of the tree through a skill step,
three through a call a turn or a script step makes, and four through a call
a turn's script makes. A child run whose receipts would pass the tree is
refused before it starts, and a method whose declared chain of skills would
is refused before its run does. No setting raises this, since every verifier
holds a tree to it; a delegation's `max_child_depth` holds a run to fewer
levels. How deep a run nests never depends on its thread's stack: a child
run executes beneath the step that called it, and runx gives each level
the stack it needs.

Native `receipt.prove` and `receipt.query` expose redacted metadata and tree
verification. `receipt.read` additionally requires `receipt.claim.read` and
returns an exact retained declared output from the current workspace, after
verifying its receipt tree and signed output digest. An optional RFC 6901
`json_pointer` selects a value; `max_bytes` limits the complete serialized JSON
selection. An oversized selection is refused rather than truncated. The reader
does not load raw invocation inputs, transport diagnostics or credential stores.
Declared outputs can contain sensitive source data; they are returned exactly,
without a redaction that would change their signed meaning.

A workflow receipt returns `not_a_step` with its verified child references; it
does not directly sign an assembled result. A valid step receipt imported
without its matching local run record returns `not_retained`. The reader
neither replays the run nor searches another workspace. A run with
`reach: workspace` cannot access these protected claim bodies. A verified claim
establishes what its signer recorded, not independent truth about a provider
or the absence of secrets in data that was not inspected. A child receipt of
an open turn becomes readable through the receipt store when the existing turn
completion lifecycle publishes it.

Notarize a local receipt with:

```bash
runx notarize ./.runx/receipts/<receipt-id>.json
```

`runx notarize` posts the full sealed receipt to `POST /v1/receipts/notarize`.
The notary counter-seals it and publishes the record, so anyone can read it;
the command prints the public `/r` link and content hash the notary returns.
`runx verify --notary <document> --notary-key <key.pem>` checks the counter-seal. Configure the hosted API with `RUNX_PUBLIC_API_BASE_URL` (default
`https://api.runx.ai`) and authenticate with `RUNX_PUBLIC_API_TOKEN` (or run
`runx login --for publish`). The stored publish credential is separate
from the default operator credential used by Connect and provider effects. runx
requires HTTPS for non-loopback API origins so the bearer token cannot be sent
to a public plaintext endpoint.

For local hosted dogfood only, point at a loopback API and opt into the private
network escape explicitly:

```bash
RUNX_PUBLIC_API_TOKEN=dev-token runx notarize ./.runx/receipts/<receipt-id>.json \
  --api-base-url http://127.0.0.1:47882 \
  --allow-local-api
```

## Verdicts

A verdict (`runx.verdict.v1`) says whether an exact subject meets a fixed set
of checks (`runx.criteria.v1`) it didn't choose. A step that returns one, an
output whose packet is `runx.verdict.v1`, is an evaluator, and runx names it in
the verdict's `evaluator`, `{ package, method, run }`: the step needn't state
it, and a verdict that names another evaluator fails its step. `verdict.criteria`
makes a criteria set from its checks, its `revision` the digest of what it
holds. A reader decides a verdict with `verdict.decide`, against the subject
and the criteria set it expects, by one rule: any required check `not_met`
makes it `not_met`, any left unanswered or `inconclusive` makes it
`inconclusive`, and only every required check `met` makes it `met`. A verdict
that judges another subject or answers another set is refused, and a refused
verdict answers nothing, which isn't `inconclusive`.

## Tests

Run a whole skill package to execute each of its `tests/<name>.yaml`, in name
order, through the native runtime:

```bash
runx test ./skills/cve-audit --json
```

Pass a test's path instead when intentionally replaying one test:

```bash
runx test ./examples/hello-world/tests/hello-world-smoke.yaml --json
```

A test names the `method` it runs, the package's default when absent,
`package: fixtures/<dir>` when it runs a small fixture package under
`fixtures/` instead, such as one composing this skill with others, and
`workspace: fixtures/<dir>` when it runs in a staged fixture directory as its
workspace root, a workspace laid out as a project's. Everything
under `fixtures/` is staged whole into each test's workspace, with
`fixtures/bin/` executable. A test's paths are read as a run's are, from its
workspace root, so `fixtures/notes.md` in a test names the staged copy, a
file of that workspace. A file of the package the skill reads in any
workspace is `$package/<path>`, in a test and a run alike. A test resolves
the skills it composes as your workspace does: your own copy of a registry
skill at `skills/<publisher>/<name>/` answers its ref in a test as it does in
a run, though the test writes only its own workspace.

Use `expect.output` to assert the method's public result. Object subsets allow
additional fields; arrays must have the same length and order, and each object
inside can be a subset. An empty array asserts there are no items. An explicit
null requires the field to exist with that value. A field that must not be
there at all is named beside the subset in `absent`, by JSON pointer:
`absent: [/lead_qualification/contact_eligibility]`.
Choose exactly one comparison, `exact` or `subset`. An exact comparison
checks the whole result, or one field when it includes `at`, a JSON pointer.
For example, `{at: "/delivery/status", exact: "awaiting_approval"}` checks
that field. An exact null requires the selected value to exist and be null.
The root of `subset` is an object. A string containing JSON is still a string.

```yaml
expect:
  status: sealed
  receipt:
    schema: runx.receipt.v1
    child_receipt_count: 2
  output:
    subset:
      delivery:
        status: awaiting_approval
        sent: false
```

`expect.steps` and `expect.step_outputs` inspect execution details. Use them
when step order or an intermediate operation is the behavior being tested,
such as proving a refused write was never dispatched. Ordinary output tests
should not depend on internal step names.

A receipt-dependent test may seed a bounded set of existing receipts from
its own package:

```yaml
setup:
  receipts:
    - fixtures/receipt-store/sha256-example.json
```

Each path must be a normalized package-relative `.json` path. runx parses and
verifies every seeded receipt under the test's configured signature policy
before placing it in that test's isolated store. Seed data is evidence for the
test, not proof of a provider action; the test must still assert only what
the verified receipts and method output establish.

A test's `host` stands in for what answers the run:

- `act`: the act the host states for the run, which its steps read as
  `$run.act`;
- `answers`: agent turn outputs, by the id of the step that asks;
- `turns`: agent turns the host works call by call, by the id of the step
  that asks. A turn is answered or worked, not both;
- `approvals`: approval decisions, `true` or `false`, by the address of the
  request each decides: an operation step's id or an ask's gate at the root,
  and `<path>#<id>` in a child run, `<path>` being its place under the root,
  such as `send#post`.

Its `providers` stand in for what the run reaches, exactly, with anything else
refused: `http`, `mcp`, `processes` and `hosted`, described below.

An answer or a turn script keyed by an id answers that request in every run of
the test that asks it. A key may instead be an address, such as
`answer/0#answer`, which answers only the request at that place
in the run and wins over an id. An approval decides only the request it
names.

A worked turn makes each call through the turn, as an attached agent would,
then ends with its `output`. A call names a tool the turn offers, by the name
its status lists, and may say what it must return; a call that returns
something else fails the test and is named in its error:

```yaml
host:
  turns:
    answer:
      calls:
        - tool: data_digest
          input: { value: hello, encoding: utf8_text }
          expect: { subset: { outcome: { status: completed } } }
      output: { answer: digested }
```

Supplied `host.answers` are semantic oracles, not inert model stubs. Native
replay fails unless every supplied answer is observable in the root or step
output. For stateful work, use one test to prove the transition and durable
readback; do not depend on test filename order.

A test's `providers.http` can bind exact response bytes without turning a
semantic test into a live-network smoke test:

```yaml
providers:
  http:
    - request: { method: GET, url: https://fixture.runx.invalid/source, body: none }
      response:
        status: 200
        headers: { content-type: text/plain }
        body: hello world
    - request:
        method: POST
        url: https://fixture.runx.invalid/mcp
        body: { json: { operation: status } }
      response:
        status: 200
        headers: { content-type: application/json }
        body: '{"ok":true}'
```

`providers.http` is matched on the exact method, final URL, and explicit body
identity: `body: none` means no body, while `body: {json: ...}` means one
structural JSON value, including literal null. An exchange URL is
canonicalized like the native final URL and cannot contain credentials or a
fragment. A request the test declares more than once is answered by those
exchanges in the order they are declared, and the last answers every later
repeat, so one test can read a resource, change it and read it back. A test
declares only the exchanges its run makes: one no request asked for fails the
test, so a declared write is a write the run sent. Any request no exchange
matches is refused without reaching the network; a test run has no live
fallback. Use `expect.http_request_counts: [1, 1]` to require exactly one
request for each of two declared exchanges. The counts follow declaration
order and include repeats; declaring an exchange alone does not prove it
was requested only once. Connector operations still own their real admission, request
rendering, authentication, decoding, custody and readbacks; only transport
response bytes come from the test. `providers.mcp` stands in for a connector's
MCP server the same way, matched on tool, arguments and session headers, and
`setup.credentials` stores the one credential of a listed connector whose
variable the test sets. `providers.processes` stands in for a local connector's
process tool: each entry names its `tool`, exact `arguments` and `result`.
At most 32 calls are admitted, with 64 KiB arguments and 2 MiB result per call;
duplicate tool/argument tuples are refused. When these fixtures are present,
an unmatched process call fails without starting the actual tool. Admission,
credential binding and native result checks still run. This proves fixture
replay, not actual driver behavior; run provider integration checks separately.
The test does not relax the host's process policy or affect ordinary runs.
`providers.hosted` stands in for runx Connect: it
holds the test's grant, renders a hosted operation's declared requests as
Connect does, with its `purchase_id` as the purchase, and sends them
to the test's `providers.http`. Without a `purchase_id`, a request that
sends the purchase fails closed. Each of its `operations` answers one
`operation`, `target` and `access` with its `result`, and may state what the
run must send it as `input`, `exact` or a `subset` as a turn call's `expect`
is, so a payment's test proves the amount and payee it submits, not only the
result it's given. A call that sends anything else is refused, named by the
field it differs in. A test that stops on a request it did not answer names
that request in its status mismatch. No test's `host` or `providers` is
available to skill inputs, environment configuration, or ordinary live runs.

`setup.authority` is the run's authority, as a host states one with
`--run-authority`: its delegations, each naming its connector, and its
`packages`, `effects`, `reach` and limits. The test gives its run that
authority, each delegation resolved to the instance its connector stands for,
as the root's admission resolves any run's, and a test that states none
runs with none. Every `private` call needs a term, so a test of a package
that keeps the person's data states the term it's granted, and one that
states none proves the refusal.

Package replay uses a disposable project-owned workspace below `.runx/test`
and a separate receipt store for every test, then cleans that scratch state.
Tests therefore cannot satisfy each other through filename order or ambient
receipt history. Receipts produced by each test are verified and copied to the
durable `.runx/receipts` store, or to the directory selected by
`--receipt-dir`. An explicit `RUNX_CWD` identifies the owning project but does
not disable test isolation.

## Doctor And Dogfood

For the core first-party skill lane, run:

```bash
pnpm dogfood:core-skills
```

This remains a TypeScript wrapper lane. The native Rust proof for local
orchestration is the Rust CLI/runtime test and fixture suite; wrapper dogfood is
useful only after the same behavior is proven without Node, pnpm, or tsx.

For the default structural verification lane during refactors, run:

```bash
pnpm verify:fast
```

That lane keeps the cheap workspace checks together: OSS typecheck plus the
fast package test surface with the current structural budget and boundary
coverage.

## Build And Pack

```bash
pnpm test tests/cli-package.test.ts
cd packages/cli
npm pack --dry-run --json
```

The package ships only the launcher (`bin/runx`, which must be executable),
`native/supported-platforms.json` and `LICENSE`; the native binary comes from
the platform package that matches the machine.

## Boundary Rules

- `oss/` (this repository) must not import from `cloud/` (the private companion workspace, not part of this checkout).
- State-machine and policy packages remain pure.
- Rust owns trusted local runtime/execution, including exact process
  supervision, receipts, policy, authority, payment, tests, and built-in
  adapters.
- No TypeScript package is a fallback executor for trusted local behavior.
- Tools own their side effects behind language-neutral manifests and process
  contracts; non-execution extension lanes have their own protocol contracts.
- External extension authors must not need Rust, a `runx-core` or
  `runx-runtime` dependency, or a core repository fork.
- CLI, SDK, IDE plugin, host adapter, and MCP entrypoints delegate to method
  contracts or external protocols instead of duplicating the engine.

### Admitted observation time

`control.observed_at` takes no inputs and returns this native invocation's
`observed_at`. It forwards admitted execution metadata; it does not read an
ambient clock or attest to a provider event time. Deterministic JavaScript keeps
its fixed clock. Acquisition skills preserve provider times separately and may
use this native value to label when runx observed their evidence.
