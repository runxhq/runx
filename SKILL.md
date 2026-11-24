---
name: runx
description: "Run governed agent skills with runx: find a skill, run it under bounded authority, and read the signed receipt of what it did. For a host with no MCP; a host with MCP attaches runx as one server instead."
metadata:
  tags: runtime, meta
license: Apache-2.0
---

# runx

runx runs skills: packages that say what they do, what they may touch, and
what waits on a person. Every call is admitted, recorded and sealed in a
signed receipt.

## A host with MCP

Attach runx as one server, and use its tools rather than this page:

```bash
runx export claude    # or: runx export codex
```

That registers `runx mcp` as `runx-local`. Start a new session of the host
afterwards. The server's tools find, inspect and call skills, read runs and
receipts, and act on loops.

## A host with a shell and no MCP

Install runx with `brew install runxhq/tap/runx`, `npm install -g @runxhq/cli`
or `curl -fsSL https://runx.ai/install | sh`. Then:

| To | Run |
|---|---|
| Find a skill | `runx list skills --json`, then `runx registry search <words> --json` |
| See how to call one | `runx skill inspect <skill>[#<method>] --json` |
| Run it | `runx skill <skill>[#<method>] --inputs - --json`, with one JSON object of inputs on stdin |
| Answer a run that waits on you | `runx resume <run-id> -`; `runx resume --help` gives the answer's shape |
| See what ran | `runx history`, and `runx verify <receipt-id> --json` |
| Connect an account | `runx connector use <connector>` |

- Build the inputs from the person's task, matching the method's
  `input_schema`. A test's example inputs are test data, not the task.
- A run that waits on the person's approval or answer is theirs. Tell them
  what it waits on, and don't run it again: a second call changes nothing.
- Never put a secret in inputs, on the command line, or in chat. A missing
  account is named in the refusal; connect it with `runx connector use`.
- Report what ran, what it did or why it stopped, and its receipt id.

`runx --help` is the installed binary's exact syntax. Where it and this page
differ, the binary is right.

More: <https://runx.ai/spec>, the registry at <https://runx.ai/x>, and the
source at <https://github.com/runxhq/runx>.
