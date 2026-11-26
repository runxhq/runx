# runx Inside Claude Code and Codex

runx skills are governed by the runx runtime, not by a model following prose.
An agent such as Claude Code or Codex reaches them through one MCP server,
`runx mcp`: the agent brings the judgment, and runx admits each call, performs
it, records it and seals a receipt.

## Attaching runx

```bash
runx export claude              # your Claude Code, in every workspace
runx export claude --project    # this project's Claude Code config, committed with it
runx export codex               # your Codex
runx export codex --project     # this project's .codex/config.toml
```

An export does three things, and nothing else:

- **Registers runx's server**, `runx-local`, as `runx mcp`. Claude Code
  registers it through its own `claude mcp add`; Codex gets it in
  `config.toml`. If the host's CLI isn't installed, the report prints the
  command to run.
- **Approves the server's tools** in the host: `mcp__runx-local` in Claude
  Code's `permissions.allow`, and `default_tools_approval_mode = "approve"` on
  Codex's entry. That lets the agent call runx without asking at each call. It
  approves nothing runx gates: an approval runx asks for is still the person's.
  A rule you already set for runx's tools, allowing, asking or denying, stays
  as you set it.
- **Removes what an earlier export wrote**: each skill file it generated, by
  the line it marked them with, and Codex's runx rules block. A file without
  that line is someone else's, and stays.

Start a new session of the host afterwards, since a host loads its servers when
a session starts. Codex reads a project's `.codex/config.toml` only once that
project is trusted.

## The session

`runx mcp`, started by a host in a workspace, serves that host one session: one
run of runx's own agent (`runx/agent#session`), in that workspace. Its tools are
fixed for the session:

- `skill_search` finds skills, the workspace's own, runx's and the
  registry's; `skill_inspect` gives one skill's manual and a method's exact
  inputs; `skill_call` runs a method, and its result comes back in that call;
- `run_list`, `run_read`, `call_read` and `receipt_read` read what runx did;
- `runx__loop_list`, `runx__loop_read` and `runx__today_read` read the
  workspace's loops and the person's day, and `runx__loop_run_now`,
  `runx__loop_run`, `runx__loop_message`, `runx__loop_retry`,
  `runx__loop_skip` and `runx__loop_stop` act on a loop; a wake answers with
  the run it woke and what that returned, once it settles within the call;
- `runx__skill_install` and `runx__skill_remove` add and remove a skill, each
  waiting on the person;
- `turn_read` reads the rest of a long result.

The session's run starts under the workspace's standing authority, if the
person saved one, else with none; `runx mcp --authority <name>` names a saved
one. A skill the session calls runs as its child, under that authority and
never more. A term's `packages` bound every package of a call, and the
session's own, `runx/agent`, is the first of each: so an authority a session
runs under names `runx/agent` beside the skill it lets the session call, as
the person's consent that their host may call it. A call that waits on the person says so, and calling it again
changes nothing. A call that completed, sent again before the host makes
another that may change something, is that call, since a host sends one again
when it lost the reply; a repeat the host means takes other inputs. A call still running after 45 seconds is answered with how to
read it, and goes on until it settles. The session ends when the host's
process does: once its calls have settled, its run seals. One its process left
with a call still going is taken further by the always-on runx, which closes it
once its calls settle.

A skill with turns of its own, such as one whose step asks a model, has them
worked by runx's own driver only where the person said so: `runx config set
driver.skill.<package> <model>` for that skill, on `default` or a model they
named, or `runx config set driver.attached default` for every skill. With neither, its call ends saying
so, and the host can call it again once the person has set one. A model that
charges works them within the money limit of the authority the session runs
under, or, where the person set `runx config set driver.spend unbounded`,
with none.

A host program that brings its own agent, such as an app that hands an agent
one paused run, uses `runx mcp --run <run-id>` instead, and works that run's
turns with the host protocol.

## Requirements

- **The runx binary.** A user export registers this machine's runx by path. A
  project export registers `runx` on `PATH`, so it works on every machine the
  project is checked out on.
- **Receipt identity.** Local runs sign with the runx home's own key, created
  on the first run. Hosted and CI execution must configure the complete
  `RUNX_RECEIPT_SIGN_*` tuple; a partial tuple fails closed. See
  [Getting Started](./getting-started.md#production-receipt-signing).
- **Provider accounts.** Bind them once as connector instances with
  `runx connector use`. A secret never reaches the agent: a skill's call checks
  its own readiness, and a missing account is named in its refusal. See
  [Credentials](./credentials.md).
