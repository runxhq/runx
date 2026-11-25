# Skill Author Runtime Contract

This document defines the lower-level author-visible v1 subprocess ABI for
process tools, `tool: { command: ... }`. Use one only when a capability
genuinely needs an executable or protocol that cannot use runx's JavaScript
worker boundary. Ordinary package domain logic should declare a worker step,
`tool: { module: ... }`, export a function from a local module, accept the
resolved input object plus its frozen execution context, and return a
JSON-compatible value; runx then owns every process detail described below.

Internal receipt IDs, artifact IDs, execution-boundary metadata internals, and
temporary paths are not part of this contract unless named here.

For retained execution evidence, use native `receipt.prove` and `receipt.read`,
not a reader over private runx files. `receipt.read` selects one exact receipt's
declared claim. When that claim must belong to an original composed run, also
pass `root_receipt_id`: the native owner verifies that complete signed tree and
admits only its root or a descendant. The response preserves this root binding.
An unrelated valid receipt is insufficient. Claim access still requires
`receipt.claim.read`, `reach: inputs` and the current workspace's retained state;
it does not expose raw inputs or transport diagnostics. Membership and signatures
do not themselves establish provider truth or successful payment.

## Setup requirements

Use the normal operation, input, and environment declarations. runx
derives connector setup from the operations it can identify when the
method starts, including known child calls. It reports the connector
binding, required scopes and target when the inputs determine one.
An agent tool allowance alone does not require a connection at launch.

Use `methods.<name>.prerequisites` for required workspace state that
cannot be derived from those declarations. A `workspace_file` names a
required or defaulted string input whose value is a workspace path.
runx holds a launch when the file is missing. The method still validates
the file's contents.

```yaml
prerequisites:
  - kind: workspace_file
    input: profile_file
    guidance: Add the project's release profile at the selected path.
```

A `skill_record` names an exact key through an input, its stream and the
event type and an owned packet schema for the record head. runx checks
the writing package and validates the recorded event data. Name the separate method that
configures it and the integer input that takes the observed record
version. That method's input must also accept the string key.

```yaml
prerequisites:
  - kind: skill_record
    input: account
    stream: account
    event_type: configured
    schema: publisher/package.account.v1
    configure: configure
    version_input: expected_version
    guidance: Configure the named account.
```

A loop method can require a person-started action to be ready before
activation. Provide the action's required inputs through the loop or the
action's defaults. runx derives its prerequisites from that method.
For example, an Outreach loop can require Send to be ready before it starts.

```yaml
prerequisites:
  - kind: loop_action
    method: send
```

Use guidance for domain choices the operator needs to make. Keep provider
sign-in and secrets in the connector's setup path. A `needs_setup` result holds the exact run at launch or at the first
operation that needs a connection. Completed steps and their results are
kept. Complete the pending request and continue the same run ID. Connection
choices apply to the uses in that request or loop revision. Give accounts
that need separate choices distinct connector requirements or child calls.
A connection confirmed during a loop wake applies to future wakes of that
active revision after the wake settles. An existing
account pin must be restored if its connection stops working. Any operation
approval still applies.

Paired apps and agents use the same native requests and setup actions. In
the CLI, use `runx connector setup --json` with a pending request digest or
loop revision and the chosen use IDs. Enter credentials in the host's
secure prompt and pass only the stored secret name to the setup action.

## Shipping a loop

A skill meant to keep running ships its loop at `loops/<name>.yaml`, one per
package: what it calls, its brief, inputs and wakes, its goal and end, the
memory it reads and keeps and its policy, as any loop file writes them. It
names its own methods as `.#<method>`, and a loop made from it calls them as
the skill it's made from:

```yaml
calls: .#cycle
brief: Find people who fit our offer and follow up on replies.
on: [{at: "08:00", days: [mon, tue, wed, thu, fri], tz: Australia/Hobart}]
goal:
  says: Five positive replies a fortnight.
  evaluator: .#measure
  window: 14d
  revise: .#strategise
```

The package is refused when its loop isn't one: when it calls another
skill's method or one that doesn't run as a loop, when its goal's check or
revise isn't a method of its own, or when it names an authority, which the
person chooses. A loop that lists no commands gives those its method
declares, written into the loop made from it. Leave out the inputs only the
person can give: `loop.new` with `from` takes them, each in place of the
loop's own.

## JavaScript module boundary

A pure package module needs no manifest, wrapper, environment parsing, stdout
serialization, or package dependency:

```yaml
steps:
  - id: assess
    tool: { module: risk-model.mjs, export: assessRisk }
    outputs:
      assessment: object
```

```js
export function assessRisk(inputs) {
  return { assessment: evaluate(inputs) };
}
```

Omit `export` to select the default export. Module paths are portable relative
`.mjs` or `.js` paths contained by the owning skill. The selected export may be
sync or async. runx owns the dedicated no-host worker, input and output framing,
CPU time enforcement, and failure semantics. The second export argument is a
frozen `{ environment }` object containing only names the worker declares:

```yaml
    tool:
      module: risk-model.mjs
      export: assessRisk
      environment:
        required: [REGION]
        optional: [TRACE_LABEL]
      cpu_seconds: 10
      memory_mb: 512
```

Required values fail before the worker starts when unavailable; absent optional
values are omitted. The worker OS environment remains empty. Use this channel
only for non-secret runtime configuration; credentials remain unavailable and
must flow through native credential or provider capabilities. `cpu_seconds` is
the worker's CPU time, not wall time, so a loaded machine doesn't cut a module
short. There is none by default: a module runs until its work ends, fails
or is stopped, and a tool that wants a bound declares one of any length, 1 or
more. A worker that exits, or spends no CPU and answers nothing for 60
seconds, is discarded as unresponsive. `memory_mb` is the heap the module may
hold: the operator's `max.js_heap_mb`, 64 MiB unless they set another, and any
size from 8 a tool declares for the data its work holds. `stack_mb` is the
stack it runs on, which sets how deep its calls may go: the operator's
`max.js_stack_mb`, 4 MiB and 1,024 calls deep unless they set another, and
any size from 1 a tool declares for a recursion that goes deeper. Its source,
input and output are held to the operator's `max.js_input_mb`, 4 MiB unless
they set another.

A script step can declare the same options with
`script: { module: batch.mjs, export: prepare, cpu_seconds: 10, memory_mb: 512, stack_mb: 16 }`.
The limit applies when the script starts and separately when runx delivers
each call result, both live and on replay. Waiting for a model, connector,
or approval does not consume the worker's CPU budget. A waiting script keeps
its worker until another JavaScript invocation needs the slot, and then
continues from its recorded calls.

A script step can read `ctx.now()` as often as it needs, apart from its
`max_calls`. A replay returns each recorded read's original time.

## Volume and artifact pages

Volume changes transport, not execution authority. `runx skill --inputs` may
read one complete control object from a contained UTF-8 JSON file or stdin, but
it does not widen workflow, deterministic-worker, output, credential, or approval
limits. Do not pass an archive, history, or growing completed-id list through
that object merely because the CLI can read it.

For one large immutable JSON-array export, declare a paged worker:

```yaml
tool:
  module: archive-selection.mjs
  export: selectPage
  paged_input:
    path: archive_file
    media_type: application/json
    framing: json_array
    page_bytes: 524288
```

The input `path` names holds the file's path from the workspace root, or
`$package/<path>` for a file the package carries. The runtime removes that
input before module invocation, admits the contained file to an immutable
snapshot, and calls the export repeatedly.
The run's `reach` bounds the read, and native admission preserves the caller's
bounds: agent-bound runs refuse secret files and runx state, including symlink
aliases.
Each call receives `runx_page` with the artifact's `ref`, `media_type`,
`digest` and `size_bytes`, the page index, exact offsets, range digest, `eof`, complete
encoded records, and the prior continuation `state`. An intermediate result may
contain only `{ runx_page: { state, done? } }`; the final call also returns the
declared domain output. A failed page reports its index and byte offset and
cannot be mistaken for an empty page.

For a retained provider array, reuse its native snapshot instead of deriving a
private artifact path. For example, after a GitHub `commits.compare` step:

```yaml
- id: files
  tool: artifact.store
  inputs: {value: $steps.compare.provider_operation.result.comparison.files}
- id: open
  tool: artifact.open
  inputs: {artifact: $steps.files.artifact}
- id: select
  inputs: {files_source: $steps.open.artifact.ref}
  tool:
    module: review.mjs
    paged_input: {artifact: files_source, framing: json_array, page_bytes: 524288}
```

`artifact` names an input containing the opaque `ref` from `artifact.admit` or
`artifact.open` in this logical run. Its media type and bytes are already bound,
so don't also declare `path` or `media_type`. The adapter looks up
that immutable snapshot and uses the same bounded page loop. It never opens a
caller-supplied reference as a path. Unknown references and references from a
different logical run or project refuse. `artifact.open` keeps its own operator,
root and descriptor checks.

The admitted snapshot survives process exit and pause/resume within the same
logical run, including moving its project state to another path. Continue with
the original reference and offset. Use the retained project artifact
for a separate run, where `artifact.open` admits that content under the new run.

The two artifact identities have different jobs. `ref` is an opaque,
logical-run-scoped reference for reading the admitted snapshot; it survives
runtime restarts and belongs in receipt provenance, not in a
domain plan or idempotency digest. `digest` is the stable content identity
to carry into deterministic domain output. Two runs over identical bytes must
produce the same semantic plan even though their `ref` values differ.

Artifact admission is capped at 512 MiB. Pages default to 1 MiB and may be
configured up to 4 MiB; continuation state is capped at 2 MiB and one execution
at 4,096 pages. The operator's `max.js_input_mb`, 4 MiB by default, still
applies to each call, so the runtime may frame fewer source bytes when JSON
encoding and page metadata would otherwise exceed the worker input boundary. A
single record that cannot fit safely is rejected. These are runtime ceilings,
not manifest profiles. Package code must keep continuation proportional to the
bounded result it is building; durable progress belongs in the store, appended
through the `store` connector's operations and resumed through `after_version` or a projection rather
than an ever-growing array.

Use `artifact.admit`/`artifact.read` directly when a workflow or tool needs exact
byte pages instead of a domain transform. Use `fs.read` and `fs.read_bundle`
only for bounded text. If a format cannot be framed safely or needs genuine
streaming protocol behavior, use one declared trusted-host process tool; never
add ambient filesystem access to a deterministic module or duplicate the
runtime's hashing and page loop in package JavaScript.

## Drive tools

An `agent` step's turn may call only what its step's `calls` names: `tools`,
`operations` as `<connector>/<operation>`, and `skills` with `#method`. Naming a
call grants nothing, because each call is still admitted under the run's
`effects` and `reach`. Before the model runs, runx resolves every tool name
through the same native and local tools used for execution. The model receives
the tool's description and exact input schema, including required fields, typed
defaults, and `additionalProperties: false`; runx does not substitute a
permissive guessed schema. An unresolved tool fails before a provider call.

Invocation then returns through that same path, so a tool cannot be
described from one implementation and executed by another. Native tools retain
their runtime effect, credential, artifact, and receipt boundaries. Local tool
manifests retain the subprocess ABI below. The owning `SKILL.md` and any
declared context-skill manuals provide operating judgment; tool schemas provide
mechanics, not duplicate instructions.

A turn calls a provider operation only when its step's `calls.operations` names
it. With none named, the turn is offered and admitted no direct provider calls.
Static `operation` steps keep their declared behavior, and every provider call
keeps its grant, credential, approval and readback requirements.

Bundled local tools use
`tools/<namespace>/<tool>/manifest.json`; the dotted manifest name must match
that path. Skill-package admission parses each manifest and binds its complete
static local source closure. Registry publication consumes that admitted set and
does not rescan or reinterpret tool source, so a missing import, uncompiled Node
TypeScript entrypoint, or path/name mismatch fails before execution or publish.

## Permission proof

What a call may do is decided by its run's authority, never by a name the
package writes: the run's `effects` say whether it may change anything and
whether a person approves first, its `reach` says where its tools may go, and
a provider operation runs under its instance's grant, whose scopes come only
from the grant's evidence. A native capability owns its effect
classification, and the production dispatcher admits a call only within those
bounds. The package test uses those same tools and dispatcher, so a path that
changes something should include an admitted case and a refused one: under
`effects: none`, outside its `reach`, or with its grant withheld. There is no
test-only permission evaluator.

This is positive enforcement evidence for native capabilities and provider
boundaries. It is not negative syscall evidence for a process tool or a process
MCP server. Those are trusted host code: runx can prove
the exact invocation and authority it delivered, but not that the process
avoided other host filesystem or network access.

## Process

The runtime starts the declared command with `shell: false` semantics. Arguments
are resolved before spawn, in one pass: `{{name}}` is the input `name` and
`{{env.NAME}}` the declared environment value `NAME`. A filled value is never
read again, and a placeholder that names neither refuses the call before spawn.
The skill process runs with piped stdin, stdout, and
stderr. Stdout and stderr are drained completely while the process runs; each
stream retains a prefix without emitting broken UTF-8: the `output_mb` the
process tool declares for what it writes, else the operator's
`max.process_output_mb`, 8 MiB unless they set another. The process
supervisor also counts and hashes the complete stream, so a digest-mode native
command can preserve evidence without retaining an unbounded body. Text and JSON
contracts fail closed when their retained body is truncated.

## Environment

The child environment is deny-by-default. The process tool's
`environment.required` and `environment.optional` declaration admits exact
non-secret host variables. Values are resolved at execution time; a missing
required name stops before spawn and an absent optional name is omitted.
Credential delivery is a separate channel, and a credential variable may not
collide with this environment.

runx clears the inherited environment and reconstructs a documented
host-interoperability baseline from these names when present. Baseline names
match case-insensitively on Windows and case-sensitively on Unix:

- process launch and user paths: `PATH`, `HOME`, `TMPDIR`, `TMP`, `TEMP`,
  `SystemRoot`, `WINDIR`, `COMSPEC`, `PATHEXT`, `USER`, `LOGNAME`;
- certificates: `CURL_CA_BUNDLE`, `GIT_SSL_CAINFO`, `NODE_EXTRA_CA_CERTS`,
  `REQUESTS_CA_BUNDLE`, `SSL_CERT_DIR`, `SSL_CERT_FILE`;
- locale and terminal behavior: `LANG`, `LANGUAGE`, `LC_ALL`, `LC_CTYPE`,
  `LC_MESSAGES`, `TERM`, `COLORTERM`, `TZ`.

Proxy variables are not part of this baseline because proxy URLs may contain
credentials. A skill that needs a non-secret proxy setting declares its exact
name explicitly. Runtime transport may additionally include `RUNX_CWD`,
`RUNX_RECEIPT_DIR`, and the receipt-verification key id and public key. Private
receipt-signing material and other undeclared secret variables are never
admissible.

Guaranteed variables:

- `RUNX_CWD`: the workspace root, resolved as `RUNX_CWD`, else the nearest workspace root, else the current directory.
- `RUNX_INPUTS_PATH`: path to the complete UTF-8 JSON input object on every invocation.
- `RUNX_INPUTS_JSON`: convenience mirror when the full payload is at most 48 KiB.
- `RUNX_INPUT_<NAME>_PATH`: path to each complete serialized input value on every invocation.
- `RUNX_INPUT_<NAME>`: convenience mirror when that value is at most 8 KiB.

Input env names are normalized by replacing non-alphanumeric runs with `_`,
trimming separators, and uppercasing. For example, `thread.title` becomes
`RUNX_INPUT_THREAD_TITLE`.

The path variables are the stable ABI. Inline variables are optional
conveniences only; payload size never removes the complete path transport.

## Stdin

When `inputs_via` is `stdin`, stdin receives the full input object as JSON and
then closes. Otherwise stdin closes without input.

## Working directory

Relative source cwd values resolve from the skill directory; absolute values
remain absolute. runx records and supervises that exact directory but does not
claim it confines a trusted host process. Filesystem containment belongs to
native `fs.*` capabilities, not to a subprocess cwd declaration.

Use the exact `cwd: "{{env.RUNX_CWD}}"` runtime token when a subprocess must
operate on the caller's admitted workspace. No other ambient environment value
is interpolated into `cwd`; package-relative paths remain package-relative.

## Timeout

Timeout is terminal. On Unix, the runtime starts the skill in a new process
group, sends `SIGTERM` to the group, then sends `SIGKILL` after a short grace
period. On Windows, the runtime owns the process tree through a per-execution
Job Object and terminates that job on timeout or cancellation.

## Resource limits

A process tool is a trusted host process, and runx sets no CPU, file,
descriptor or memory limit of its own on it: it has what runx has, so a long
build or a large output runs to its end. A host that must cap a tool's
footprint sets that limit itself, with a container or cgroup.

## Output

A zero exit code without timeout or abort maps to a sealed/success status.
Timeout, abort, spawn failure, or non-zero exit maps to failure. Structured JSON
stdout remains author output; the step parses object stdout into its declared
outputs, but raw stdout and stderr remain visible.

Output ownership is exact. Every result-producing step declares its typed
outputs and packets. A method declares neither method-level `outputs` nor
method-level `artifacts`: the workflow receipt proves the composition, while the
method's result steps (its last step unless `result_from` names others) own the
result and its packet schema. If a method needs one reusable result, add an
explicit package/finalize step instead of wrapping the workflow trace in a second
contract.

## Fixture Gate

`pnpm fixtures:skill-author-runtime:check` runs the shared fixture entrypoint
through the Rust runtime's process tool. The gate compares only
author-visible behavior: status, stdout/stderr, exit code where relevant,
parsed stdout JSON, cwd relation, input delivery mode, output truncation, and
descendant timeout cleanup.
