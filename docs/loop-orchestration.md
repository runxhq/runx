# Loop Orchestration

Long-running agent work is a loop over governed runs. Each time a loop goes
round, one run of one skill's method runs, with its own authority, approvals
and sealed receipt. The loop decides when to go round again and when to stop.

runx keeps that line in code. Its engine, `runx-core` and the runtime that
runs a skill, learns no loops: it knows no loop noun, and a single `runx skill`
run touches no loop code. Loops are a layer above it, built only on the
runtime's public API, in two forms:

- **runx's own loops**, `loops/<name>.yaml` in a workspace, served by the
  always-on runx (`runx on`). The loop layer is `crates/runx-loops`, and the
  always-on runx is in `runx-cli`.
- **an outside host**: an app, a script, cron, Temporal, LangGraph, n8n,
  Zapier or Make. It submits runs the same way and reads the same receipts.

The words, and where each stops, are in the [glossary](glossary.md).

## Shape

- A **loop** lives outside the engine. It owns what wakes it, its durable
  state, and when it stops.
- An **iteration** is one governed run of a skill's method, the one thing a
  loop submits. It has explicit inputs, authority, the calls its steps declare,
  optional `context.skills`, approval gates, and one sealed receipt. An agent
  step inside it opens a **turn**, whose agent loop runs bounded rounds.
- A **handoff** is a receipt-backed artifact or tool-shaped result asking
  another agent, loop, or system to continue.
- A **signal** is an external event delivered to the loop: for runx's loops,
  a clock time, a connector's feed event, a webhook's payload, or the
  person's message. It may cause a new iteration, but it is not hidden model
  context.
- A **projection** is loop-readable state derived from receipts and admitted
  external events.
- A **stop condition** is checked outside the model: budget, deadline,
  approval state, failures, or a run proposing it's done.

```text
loop
  takes what woke it: a clock, a feed, a webhook, the person
  chooses the next iteration's request
  submits a run of a skill's method with authority + context
  receives sealed receipt / pause / denial
  records how it came out
  goes round again only when something wakes it and its policy allows

runx run
  parses the skill and its workflow
  loads digest-bound context_skills
  admits each call against the skill's limits
  executes bounded model and tool steps
  routes approvals for risky effects
  seals receipt before success
```

## runx's Loops

A loop file names one entry method of a skill, its brief and inputs, what
wakes it (`on`), the authority its runs act under, the memory they read and
keep, the commands they give, and its policy. `runx start <name>` starts it,
once its inputs are what the method takes.

A skill may ship one loop, `loops/<name>.yaml` in its package, naming its
own methods as `.#<method>`, as a step of its `run.yaml` does. It's checked
when the package is: inspected, checked by skill-lab, installed or
published. It calls a method of its own that runs as a loop, its goal's
check and revise are its own methods, and it names no authority, which is
the person's. `loop.new` with `from: <skill>` makes a loop from it, and so
does `runx loop new <skill> <name> [--inputs <json>]`: its file is the
skill's loop, its methods named as that skill, with the brief, wakes,
memory and each input given in place of its own, and its goal, end and
commands as the package writes them. A `memory` given is where its runs work,
said once as it's made, so a setup for one company names that company's
brand there. A run's `loop.new` from a skill waits for the person
with that whole file, and accepting it writes what they read. `loop.new`
takes no goal of its own: a loop's goal comes from a skill's loop the
person accepts, or from their own `loop.edit`.

- **Memory** a loop's runs read and keep is its file's to say:
  `memory: {read: [personal, workspace, {brand: shipwright}], keep: [said,
  observed]}`. A level is the person's own, the workspace's, or a brand's or
  a project's in the workspace, `*` naming every one. runx makes it the run's
  terms on memory's streams in this workspace alone, for the person's own code:
  runx's packages and the workspace's (`runx/*`, `project:*`) at any depth,
  the loop's own skill when another publisher's, and each package its
  `packages` name, such as `packages: [acme/*]` for every one of acme's. A
  package that names no publisher, `*/writer`, is refused. A call on memory
  from a package none of these covers is refused, and the refusal names the
  file's `packages` as the fix. A saved authority never says where runs work. The levels are where its runs work: what a read of memory
  takes when it names no level (`$run.memory`), and whose standing rules every
  turn of the run is given, beside the project's instruction files, read as
  the run starts. The person's words are kept only as memory asks them to
  confirm, and observations in the workspace's and each brand's or project's
  it reads. A file that declares more waits for a start.
- **Commands** a loop's runs give are its file's to say too:
  `commands: {give: [loop.list, loop.read, today.read, loop.message,
  loop.run_now, loop.edit, loop.new], write: [tidy]}`. They're the operations
  of runx's own `runx` connector, each its own permission, and a run gives
  each as itself through the one execute the person's CLI, MCP and app use:
  it reads the loops and the day as the app draws them, tells or wakes a
  loop, the wake saying which run asked. A run's loop edit is a
  proposal of its loop that the person accepts, unless `write` names the loop
  it edits; a new loop from a run is always one, its authority the person's.
  An answer, an accept or decline, a loop's removal, a run closed and what was
  seen are the person's, refused from a run on any channel.
- **The conversation** is the loop named `runx`, which runx makes from
  `runx/agent`'s template the first time anything is said to it: "Talk to runx"
  is a message to it. Its turn reads what was said before, every loop's state
  and the record of runs, and the person's memory; it replies, and gives the
  commands its template grants as it goes: it reads the loops' views, wakes a
  loop they ask to run, proposes a change to a loop or a new one, and builds or
  changes skills through `runx/skill-lab`, each change waiting on them.
- **A message** said to a loop wakes it only when its method declares
  `answers: messages`, and its run replies. A message to any other loop goes
  to the conversation, about that loop, so nothing said is dropped. A message
  said looking at a run carries it as `run`, one of the workspace's runs, and
  the turn that answers is given that run: how it stands, what it said or why
  it stopped, what it waits on, and what it returned where that fits.

- **What wakes it** goes into its **inbox**, each event once under its
  identity: a clock time (`every`, `at`, `cron`), a page of a connector's
  **feed**, a request on one of its **webhooks**, the person's message, or
  `runx run <name>`. A feed is read by the always-on runx with no run around
  it; a poll that finds nothing records nothing. A webhook's address comes
  from `runx loop token <name>`. A request on it is one event by its body,
  unless its trigger names the header its sender gives each delivery's id,
  `{webhook: inbound, delivery: X-GitHub-Delivery}`: then a delivery sent
  again is the same event whatever its body, and a request without that
  header is refused.
- **A wake** is one run of the method on a batch of the inbox, claimed and
  started in one commit. Ordinary loops take one batch at a time. The run
  is given the loop, its brief,
  the time and its day, and what woke it, as two context entries,
  `runx.loop.wake` and `runx.loop.batch`. What arrived from outside is
  evidence, never anyone's instruction.
- **In Talk**, a person can send another message while an earlier one waits
  for approval or input. Only consecutive messages from people can pass
  that decision. Each decision, reply and cost stays with the run that
  asked. A later message cannot approve an earlier action. The first run
  keeps its daily reservation. A new run can use only the unreserved
  balance and waits for capacity if the balance is zero.
- **A run that waits keeps its code.** Each run keeps the packages it was
  admitted with, by digest, so a skill improved while a run waits on a person
  or a time never strands it: it finishes on what it started with, and every
  new run binds the improvement. A package changed under a caller's own pin
  on a fresh run is still refused.
- **How it came out** goes in the loop's **record**. A run changes its loop
  only by proposing, in its `loop` output: a wake, a notice for the person,
  or that it's done, which runx checks, or a change to its file, which only a
  person accepts (`runx loop accept`).
- **The always-on runx**, one per runx home, serves every workspace with a
  started loop, each loop on its own, and sleeps until something is due. It
  serves a workspace once, as it was last set up, and a project directory
  (`RUNX_PROJECT_DIR`) for one workspace only: another folder pinned to a
  project it serves is refused, since it would list and run that workspace's
  loops as its own. A
  sleeping machine runs nothing; on waking it runs what came due, marked late.
  It notes that it's running about once a minute, so after sleep, a stop or a
  crash it knows from when it wasn't, and a clock's wake that came due in
  between carries that time (`away`, from and until) as why it's late.
  An answer the person gave while no driver took it, because runx stopped or
  replaced itself first, is driven on when it runs again: a loop's run by
  its pass, any other run as runx starts. `off` and an upgrade wait for a run
  being driven on, as they wait for a pass.

`runx loops` lists every loop, what waits on the person, and what's next.
The conversation isn't one of the person's loops, so it follows them, as
Talk to runx, only when it holds something for the person: a run of it that
waits on them, a pause, or what it proposes, each with the command that
answers it.

The always-on runx serves the same views and commands over MCP on its port,
at `http://127.0.0.1:<port>/mcp`, to a client holding the token in
`<home>/always-on/token`: each view a resource (`runx://today`,
`runx://loops`, `runx://schedule`, `runx://skills`, `runx://memory`,
`runx://registry`, `runx://settings`, `runx://loops/<workspace>/<loop>`,
`runx://runs/<workspace>/<run>`), read as a fold of the records at their
store's position and announced again when a store moves, and each command a
tool. A client there is an agent on this machine: it reads every view and
works turns, and what only a person gives, a loop act or a decision, it's
refused.

`runx://skills` weighs each skill's methods over their whole closure, child
skills included: whether a run can stop and wait on the person (it asks, its
writes wait on an approval, or it calls an operation that needs one) and
whether it can move money (it calls an operation that declares an amount).
Reading it fetches nothing and writes nowhere: the skills runx bundles are
weighed once a process, in a scratch home of runx's own.

The tools are the same commands the CLI gives, plus three for a person who
manages loops away from an editor: `loop_new` writes a new loop's file, not
started, under the checks a proposed new loop meets; `loop_edit` changes a
loop's brief, inputs or wakes, naming the revision of the file it read (the
loop view's `written.revision`), and is refused once the file has changed;
`loop_remove` stops a loop and deletes its file, and its record stays. Each
is a person's to give.

`runx://registry?q=&cursor=&limit=` is one page of the registry runx installs
from, read from it when the view is read: each skill's publisher, the tier the
registry states for it, its maturity and current version, and the served
workspaces it's installed in. Two tools, each a person's, act on it:
`skill_install` installs a registry skill in a workspace, verified as `runx
registry install` verifies it, and `skill_remove` removes one, refused while a
loop there calls it. `runx://skills` then shows the skill as runx reads it,
its tier from the registry's signed statement.

A run goes on under any runx that keeps its store's version, so an upgrade
or a rebuild leaves every waiting run answerable. The stored runs under
`crates/runx-cli/tests/corpus` hold every build to that: each must resume
and end as it did when it was stored. One exception remains, until stored
runs cover it: a run an earlier runx started while one of its acts was under
way, whose end runx doesn't know, goes on only under that runx. It is
**stranded**: runx says so from its record before anything moves, refuses
its answers rather than taking them where no driver can, and drives nothing
of it. Today lists it under `stranded`, not `waiting`, and its loop waits on
an older runx. `run_close`, a person's,
ends a run where it stands, this one or any other they're done with: what it
already changed stays changed, nothing it proposed is enacted, and its loop
wakes again.

`runx://runs/<workspace>/<run>/browser` is a run's browser tab as it is now,
the one view read live rather than folded: its address, title and an image of
it, read with `?after=<frame>` for its next repaint, or the same frame again
without its image when it hasn't repainted within the time a call is
answered in. `browser_input`, a person's, gives the tab their press, move,
release, wheel, text or key, at a point given as fractions of the image, for
a check or a sign-in the run can't do itself; the run's next step takes the
tab back.

`runx://memory` reads the entries the memory runx bundles keeps, from the
private store each served workspace's runs write to, as a call there would
reach it. A store kept on a server, which only a run's call reaches with its
password, is named under `unread` with why.

## Security Gates

A loop must not be able to smuggle authority through prompts, whichever host
runs it.

Required gates:

- **Iteration budget:** a bound on how much each loop may do; inside each run,
  its steps' `max_calls`, and the rounds of each agent turn.
- **Authority budget:** spend and effect limits hold across its runs; the next
  prompt cannot mint fresh authority.
- **Context budget:** `context.skills` and prior receipt summaries are capped,
  digest-bound, and marked untrusted.
- **Tool admission:** every model-selected tool must appear in its agent step's
  `calls.tools` and pass normal runx tool-ref admission.
- **Side-effect review:** side-effecting tools may pause for human or policy
  review before execution.
- **Idempotency:** every iteration has a stable loop id and a run id the host
  chooses, so a retried submission returns what that run sealed instead of
  running again.
- **Stop policy:** loops fail closed on exhausted budget, failures, stale
  projection, or missing required receipts.
- **Replay discipline:** replay reads receipts and projections. It never treats
  hidden prompts as source of truth.

runx's loops meet them in code:

- A loop's runs act under the authority its file names, or the workspace's
  standing one. A revision that would widen what it calls, its authority or
  its policy waits for a start. A lower day limit, or one where there was
  none, takes effect at once; a higher one, or none where there was one,
  lets the loop spend more and waits.
- A loop's day limit, `policy.spend.per_day_usd`, is its switch. Above zero,
  it meters the loop's runs: each wake, check and person's run is held to
  what's left of it, and each of their model calls is held against that before
  it's sent, so the model needs a price (`agent.input_price` and
  `agent.output_price`) or to be served on this machine. Zero, or none, meters
  nothing, and any model set up works their turns. A call that quotes a
  charge, such as a priced connector's, still needs a limit that covers it.
- If a conversation run needs a retry, its attempt covers just its own
  messages. A later message cannot shorten the retry delay. A runtime
  block leaves the messages pending for a decision. Closing or declining
  the request ends it. If several batches need a decision,
  `runx loop retry` and `runx loop skip` address the earliest such batch
  first, selected when the host reads the command. A conflict that changes
  that selection requires a fresh decision. The conversation's
  `answered_through` stops before the first unresolved message.
- A timer or end time changes when the loop adopts its file revision.
  A pass that loses a concurrent write checks that revision again. An
  external file edit takes effect when runx reads and adopts the edit.
- A failed wake is tried again on a ladder (`policy.retry`), and failures in
  a row pause the loop for the person, three by default
  (`policy.on_failure.pause_after`).
- A wake takes at most `policy.batch` events and `policy.batch_bytes` of
  them.
- Nothing a loop can't do is in a log alone. `runx loops` and `runx loop
  show` say why it couldn't run (its `state` and `why` in `--json`), and
  each feed it can't read and what the always-on runx can't do for it, with
  since when (`failing`); each clears once it works. `runx status` lists all
  the always-on runx can't do, a workspace it can't read among them.

## Upgrading a running operator

Stop admissions, let the current driver finish its step and snapshot the stopped
home and project together. Before opening traffic, compare the running loops,
waiting requests and their digests, last resolved positions and reservations
on the same snapshot. Leave approvals unanswered.

Check the original installation of each outstanding run. An earlier
writer could store a relative path in a shared project and retain only
the first placement of identical code. Even a single saved copy cannot
identify the workspace that ran it. Closing an unfinished file change
requires every open journal to name the same original workspace.
Keep any local process
files at their approved paths. A changed tool manifest cannot stand in for
the one the run admitted. The run binds the selected named tool and the
locations searched before it, including implicit workspace directories. A
new manifest in a previously empty location cannot displace the selection.
Keep the order of configured roots when restoring the workspace. A run that
shares a project outside its workspace must also keep its execution workspace.
Before rollback or continuation, restore the original workspace and skill.
A project that moved with its workspace keeps relative names.

Before continuing any earlier run without a recorded workspace, including
a bundled skill under the operator's home, check its original deployment,
run id and closure digest against the stopped snapshot. Read the digest
in `run.closure_digest` from `runx history "$run" --json`.
From the verified workspace, an operator can record that one binding.

```sh
runx resume "$run" --confirm-workspace "$(pwd -P)" --closure-digest "$closure"
```

This appends a workspace confirmation. It leaves the approval, original
start, inputs and run position untouched. Check the waiting request digests
again before starting the host. Never confirm a guessed location. A
different open journal root, a second confirmation, a driver in flight
or a different closure prevents confirmation. Reconcile a stranded provider
action on its original runtime first. When the project's directory was
linked, confirmation verifies the retained package and closure before
binding relative locations under the original workspace. It leaves shared
closures unchanged, including separately loaded packages. Reading a sealed
result uses the retained declaration and receipts without confirming a
workspace, resolving executable tools or driving steps. Earlier readers
cannot read the confirmation event. Keep the stopped snapshot for recovery.

For a completed local run, repeat the original path, method and `--run-id`
to retrieve its result. A second installation can share the same saved
code without being authorized to continue the first run. An explicit
submission still checks code present at that path and rejects changed
inputs or authority. Rust command clients can use `resolve_skill_submission`
and pass its `SkillSubmission.recorded` declaration to
`declared_inputs_from_text` after the source moves. Use
`LocalOrchestrator::prepare_submission` with that same submission so the
driver can reuse the run log. Repeating a registry name keeps its admitted
version and purchase route. A supplied registry content digest still has
to match the admitted bytes. No connector instance needs to be resolved again.
For a manual without a profile, repeat the original manual and inputs while
the manual is available. The recorded turn supplies the time and agent
installation. For a signed manual the recorded guidance identifies its
version and full content digest, including supporting files. Another
installed version cannot change the choice. If the original registry
identity is unavailable or the manual is gone, use the run ID to retrieve the result
through `resume`. A repeated asynchronous submission must carry the same
spending limit, delegations, brief and inputs as the original. A sealed
run stays closed even when its last request was for setup.

For a new loop invocation, `resolve_project_method` returns the selected
`ResolvedSkillRef`. Use its signed name for the owner when present. Pass
`entry.signed.as_ref()` as the final argument of `run_claimed` or
`submit_claimed`. A control submission uses the entry returned by
`resolve_project_submission` and passes the same argument to `submit_skill`.
An explicit local invocation supplies `None`. A registry installation must
match the verified name, version and signed bytes at admission.

The last argument of `launch_setup` is now
`(activating, entry.signed.as_ref())`. Pass the same selection to setup and
execution. A purchase runs the payment step on the buyer's side. Seller
model and tool configuration belongs to the offered method. A local
author running the method still needs that configuration. This applies to
nested calls as well. Signed references with and without a version identify
the same offer when the version matches. The provider receives the admitted
version. Recovery of a payment already in flight preserves its original
request.

Control clients use `resolve_project_submission` before
`setup_declared_inputs` to check the original input contract and apply
workspace defaults. A submission restating packet values requires retained
evidence that proves those schemas belong to the admitted closure.
New retained closures save the ordered binding data used to calculate
the existing digest. The reader checks this against the run's original
digest before accepting external input schemas. It needs no current
connector or installation of a bundled child. The package digest covers
the package's own schemas. Earlier records stay in their original format.
If external evidence is missing or inconsistent, comparison fails. Use
`resume` with the run ID and an empty answer document to read the receipt.
Older readers reject the new admission field. Restore the stopped backup
before downgrading and reconcile any work since it was taken.

After a close, a host observes the loop again even if its next timer is
in the future. A host with a failed standalone run checks its own
registration on a wake. The runtime's `restore_sealed_receipts` returns
false for an open run. It can finish writing the recorded receipts of a
sealed run without loading the skill. A failed receipt write remains
visible until the copies can be restored.

Use `available_skill_method` for read-only message routing. It looks for
a local, installed or bundled method without acquiring a package. If a loop
file cannot be read, its diagnostic stays on that loop. Talk keeps the
other conversations available and can still stop the reply in progress.

The released host wrote unprefixed provider IDs and no workspace marker.
The upgrade retains those IDs and checks commit order. Intermediate
development builds that experimented with prefixed IDs and a boolean
marker were never published. Keep their test stores isolated from
operational projects. Restore the pre-test snapshot before upgrading
any disposable project opened with those builds. Replaying a recreated
loop with unsupported provider IDs holds that lifetime before another
delivery can land. While the hold is active, the inbox also refuses manual
runs, routed messages and proposal replies. Other loops continue and retain
their run ownership. For an earlier unreadable removal identity, reconcile the file
against the stopped backup and move it aside before retrying the removal.
Wait for the removal to finish before reinstalling a verified replacement.

A dynamically loaded skill inherits its caller's tool search, without
gaining access to the caller's other methods. If two paths to one child
would select different tools, choose one common root before starting.
Different empty directories can lead to the same tool. The host checks
each path again using the retained search evidence. A script uses the
first binding of a reference. Call a later revision by its distinct
direct tool name.

Older records can contain a refusal without an inbox position or a goal marker.
runx checks whether a goal was due and which events were pending at the refusal's
commit. A refusal with one possible owner keeps that owner's deadline. When
both were possible, runx holds the loop unless the record shows both
admissions later succeeded. Review the outstanding messages, check
and any effects in history before a person retries it. A later message cannot
resolve that ambiguity. A new **Run Now** can retry a known wake after a repair.
Polling or restoring an invalid file preserves the original deadline.
Declining a done proposal leaves any other decisions and retry times in place.
Skip is available only for a known failed batch.

Removal records the decision before deleting the file. If interrupted, the
host finishes the deletion only when the original file still matches.
While removal is pending the original cannot receive work or provide a
revision for an edit. The host moves the entry into a private directory and verifies it again.
If a second save prevents restoration, reconcile both named files.
The host checks the directory change before retiring
the deletion, even if the file is already absent. Removal accepts regular
files only. Recreating a file starts a new lifetime, even with the same
contents. Where directory flushes are unavailable, the removal record
retains the original file identity. If that entry returns after a power
cut the host checks it again before accepting a replacement. On Windows,
a removal needs file and volume identity. An unreadable file or missing
identity can hold that loop while the host keeps serving other loops.

Feed and webhook deliveries are bound to the activation that received
them. A late poll cannot update a new loop's cursor or report a failure
on its behalf. After a removal, issue a fresh webhook token for the new
file. Older records cannot establish which file owned a token issued
between removal and a new revision. The operator shows a reissue notice
and the token stays disabled until replaced. A provider
delivery ID can be reused only if its last delivery preceded the removal.
This applies to deliveries accepted before the upgrade as well.

Rust callers obtain each `Feed` with its activation from `Loops::sources`.
Refresh the listing after a superseded poll. The poll reports neither a
failure nor a successful read for that retired activation. Construct `Trouble`
with `location` from `WorkspaceLocation::served(env, cwd)` in place of the workspace
path alone. Include the reader's `feed_activation` on feed failures.
The host reports outages even when a store cannot record them. The loop
view prefers the stored failure if both exist. Global status reads the
host's notices without opening another project's store. Replacing a
registration or reader retires its notices.
A turn's `LoadStep` carries `reserved_names` and `declared_connectors`.
Loading a connector with an existing requirement keeps the original
operation list. Direct calls, scripts and repeated load calls see the same
additional operations even on older runs. The original receipts stay intact.

Use the same or a newer reader once the upgraded host accepts work. Older
readers may reject the installation evidence on a new run or miss a pending
file deletion. They cannot replay the ownership of overlapping conversation
runs, targeted retries or superseded checks. Before any downgrade, reconcile those runs and reservations
with the snapshot and account for effects outside the workspace. An empty
queue alone does not establish that an older reader can replay the record.

### Rust callers

Update the runtime, loop library and host together. These Rust API changes
were approved for the recovery and retry repair.

- When matching `RecordEvent::Removed`, `Resumed` or `Couldnt`, include
  `..` if you do not consume the new fields. Historical facts without them
  still decode. `Removed.unlink` binds deletion to the original file.
  An absent write body represents that conditional removal. Use the loop
  removal operation to record it. After removing a name, the publisher calls
  `runx_runtime::durable::sync_directory` before recording completion.
- `Resumed.batch` names the first inbox position of the retry. A wake
  refusal carries `Couldnt.through`, and a goal refusal sets `Couldnt.check`.
  Use the loop view for retry timing. A single `LoopState.retry_through`
  cannot represent concurrent failures and has been removed. Count both
  `live` and `parked` when enumerating outstanding work.
- Check each package and method in `LaunchSetup.model_methods` with its own model
  selection and the applicable spending limit. A required action uses the
  loop file's explicit inputs and its own defaults. Dependencies of a
  purchased method stay with its seller.
- `RunStanding.turn_models` maps only turns ready for model work to their
  recorded models. A turn blocked on calls remains in the raw waits and
  has no entry. Never substitute the root `model` for an absent entry.
  Callers constructing a standing supply both fields.
- `Loops::pass_with_deadline` writes the next independent deadline even
  when continuation errors are reported after the pass. Retry within
  the normal interval or at that deadline, whichever comes first.
  `Loops::pass` keeps its existing result for callers without a scheduler.
- Hosts can use `Loops::observing_drives` to observe each continuation
  immediately before the attempt and record its outcome independently.
  A successful drive resolves only the diagnostic it observed before
  starting, even when it reaches another wait or a sibling later fails.
  A host reserves the workspace and run until it reports the outcome.
  Return `None` from the observer when another worker has that reservation.
  Delivery to a competing driver leaves the earlier diagnostic in place.
- Set `Trouble.run_progress` to `None` for a feed or loop-wide error.
  The host uses `runx_runtime::run_record::run_progress` for run errors.
  Use `LocalOrchestrator::resume_observing_progress` to bind that marker
  to the attempt before its driver releases the lock. The failure callback
  receives the reason and optional sequence. A host that owns a failure
  must schedule its retry. Unrelated errors stay in the pass result.
  The reader gives the last execution sequence across the run tree and
  whether the tree is waiting. A later wait can resolve an old
  diagnostic even when the host was offline. Accepting an answer alone
  leaves the sequence unchanged. Only `execution_sequence` in the
  warning cache is comparable across the tree. Older entries without a
  marker need a confirmed drive or receipt recovery to clear them.
- A direct answer interrupted before consumption is ready for recovery
  only for its original request and digest. A paused parent whose child
  already sealed can collect that result without a new human decision.
  Checking an open warning reserves no driver. Failed continuations keep
  independent schedule and end deadlines.
- Obtain a `Told` from `Loops::message_route`. Pass it to `message_on` or
  `ask_changes_on` after setup. The route carries both loop lifetimes.
  Hosts constructing `HostEvents` must set `valid_before` to the exclusive
  monotonic admission deadline, or `None` for an untimed transaction.
  An inbox-only delivery can use `HostStreams::append_if` with the
  record key and version that authorized it. A conflict invalidates
  the decision even when the destination inbox is unchanged.

### When the receipt store is busy

A sealed run stays closed even if the process exits before publishing its
receipt copies. The local store adds a pending export for each new root seal
in the same transaction. It clears that entry after verifying the copies.
The host checks for pending exports on startup and on each recovery pass.
A repair uses the normal queue and yields its slot if the store is busy.
Under the receipt lock it checks whether publication is still outstanding.
Expiration skips the whole receipt tree while a seal still needs publication.
Delayed writers and automatic resumes cannot bring back expired copies.
An explicit retrieval may restore them. Implicit proof reads give way to
a concurrent writer immediately, even across a batch. Recovery never reruns
a step or answers a request.

Keep the same workspace, project and receipt directory registration across
a restart. A one-off `--receipt-dir` is the caller's responsibility. Use
`resume` with that directory to retrieve a sealed run. The new table is
created when the project store opens. The upgrade leaves existing records
and approvals alone. Use the stopped backup for a rollback.

## What Belongs Where

The engine, for every run:

- governed runs of skills' methods;
- authority attenuation and approval gates;
- bounded model/tool execution;
- governed data operations through declared data-source adapters;
- digest-bound skill context;
- receipt sealing and verification.

The loop, runx's or an outside host's:

- what wakes it, and when;
- durable loop state and projections;
- retries across runs;
- cross-agent routing;
- product-specific stop policy;
- resident operation.

runx's loops keep their state in host streams in the workspace's store. An
outside host storing state through runx uses the provider-agnostic data plane
in [docs/governed-data-plane.md](governed-data-plane.md): the host owns
scheduling and stop policy, while runx seals each bounded read, append, or
projection operation.

## Do Not Build

- No loop noun, loop effect family or loop packet in `runx-core` or the
  engine, and no product-specific contract branch.
- No resident model daemon in `runx-core`.
- No hidden prompt-to-prompt continuation outside receipts.
- No implicit remote skill fetching during loop execution.
- No unbounded revise/improve loop.
- No product-specific backend lever in the kernel.

## Research Grounding

The design follows mature orchestration systems instead of inventing a special
loop model:

- LangGraph frames agent orchestration around durable execution, persistence,
  human-in-the-loop interrupts, and stateful workflow execution:
  `https://docs.langchain.com/oss/python/langgraph/overview`,
  `https://docs.langchain.com/oss/python/langgraph/persistence`, and
  `https://docs.langchain.com/oss/python/langchain/human-in-the-loop`.
- Temporal separates durable workflow/event history from activities, and treats
  messages such as signals, updates, and queries as the right way to interact
  with long-running workflows: `https://docs.temporal.io/workflow-execution`,
  `https://docs.temporal.io/child-workflows`, and
  `https://docs.temporal.io/sending-messages`.
- OpenAI Agents SDK separates agents, handoffs, guardrails, human review,
  run state, and tracing. Handoffs are represented as tools, which maps cleanly
  to runx's governed tool boundary:
  `https://developers.openai.com/api/docs/guides/agents`,
  `https://developers.openai.com/api/docs/guides/agents/guardrails-approvals`,
  `https://openai.github.io/openai-agents-python/handoffs/`, and
  `https://openai.github.io/openai-agents-python/tracing/`.
- MCP standardizes external tools, resources, prompts, and workflows:
  `https://modelcontextprotocol.io/docs/getting-started/intro`. For runx, MCP
  is a front or transport; it is not the loop model itself.

## Examples

`examples/loop-orchestration` is an outside host: a local fixture loop that
submits bounded runx runs, prints each receipt id and the reason for or
against another iteration, demonstrates `context.skills`, includes a refusal
path, and runs without provider keys.

```sh
sh examples/loop-orchestration/run.sh
```

Its package is `examples/loop-orchestration/skill`, and the loop host,
`loop-host.mjs`, sits beside it. For a repeatable check of the package's
tests, use a clean receipt directory:

```sh
tmpdir="$(mktemp -d)"
"${RUNX_BIN:-crates/target/debug/runx}" test examples/loop-orchestration/skill \
  --receipt-dir "$tmpdir" \
  --json
```
