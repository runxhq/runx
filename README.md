<h1 align="center">runx</h1>

<p align="center"><strong>The governed runtime for agent skills</strong></p>

<p align="center">
  <a href="LICENSE"><img alt="License: Apache-2.0" src="https://img.shields.io/badge/license-Apache--2.0-111111?style=flat-square"></a>
  <a href="https://www.npmjs.com/package/@runxhq/cli"><img alt="npm @runxhq/cli" src="https://img.shields.io/npm/v/@runxhq/cli?style=flat-square&color=f97316&label=%40runxhq%2Fcli"></a>
  <a href="https://github.com/runxhq/runx/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/runxhq/runx/actions/workflows/ci.yml/badge.svg"></a>
  <a href="https://runx.ai/x"><img alt="Skill registry" src="https://img.shields.io/badge/registry-runx.ai%2Fx-ff2e88?style=flat-square"></a>
  <a href="https://runx.ai/spec"><img alt="Specification" src="https://img.shields.io/badge/spec-read-7c5cff?style=flat-square"></a>
</p>

<p align="center">
  <a href="#quickstart">Quickstart</a> ·
  <a href="#skills-working-together">Workflows</a> ·
  <a href="#a-skill-carries-judgment">Write a skill</a> ·
  <a href="#what-a-receipt-proves">Receipts</a> ·
  <a href="#build-on-runx">Build on runx</a>
</p>

---

```text
A skill is a URL.
A workflow is what unfolds.
Authority narrows. It does not pass through.
Every act produces a receipt.
```

A skill is expertise published as a portable `SKILL.md`: an operating manual
that a human can understand and an agent can act from. It carries the method,
the evidence to look for, the decisions to make, and the tools the work needs.
Skills can call other skills, passing their results forward into a larger job.

runx makes that work executable. A research brief can become an outreach draft.
A product launch can connect release work, documentation, and customer updates.
Search and product analytics can inform the next change to your site. Across
those handoffs, runx admits calls under explicit authority, delivers credentials
at the tool boundary, supervises execution, and seals a verifiable record.

![Northstar's team-workspaces launch connects operations-review, audience evidence from lead-enrichment, release preparation, content-package, email through message, and a Slack post. Product-analytics tracks the path from workspace creation to the first teammate invited.](docs/assets/readme/business-ops.svg)

**Your agent supplies the judgment. runx owns the execution boundary.** Use the
CLI, MCP, or a language client with the agent or orchestration framework you
already use. Execution, state, and receipt signing run locally; hosted registry,
credential custody, and notary services are optional. The runtime is written
in Rust and licensed under Apache-2.0.

## Quickstart

### With your agent

Give your agent the [runx operating manual](https://runx.ai/SKILL.md):

```text
Set up runx: https://runx.ai/SKILL.md
```

Then give it a bounded job. For example:

```text
Use runx to investigate where our organic visitors stop becoming active users.
Use Search Console, GA4, and our saved PostHog activation funnel. Compare the
last two complete 28-day periods. Bring back the evidence, three priorities,
and a proposed content or product change. Stop before publishing or sending.
```

The agent can discover skills, inspect their inputs, bind the tools you choose,
and work through the run's open turns. Missing accounts, evidence, or decisions
remain explicit requests. [`runx export`](docs/agent-skills.md) attaches runx to
Claude Code or Codex in one command.

### From your terminal

Install the native CLI through npm:

```bash
npm install --global @runxhq/cli
```

Or use the standalone installer on macOS or Linux:

```bash
curl -fsSL https://runx.ai/install | sh
```

Run the smallest complete example. This needs Git and Node.js 20 or newer;
it needs no runx account, model, or provider key.

```bash
git clone --depth 1 https://github.com/runxhq/runx.git
cd runx

runx skill ./examples/hello-world --run-id first-run \
  -i message="Hello, runx." --json
```

Selected fields from the result:

```json
{
  "status": "sealed",
  "outcome": "completed",
  "run_id": "first-run",
  "result": { "message": "Hello, runx." },
  "receipt_id": "sha256:…"
}
```

Read the run, then verify the full receipt ID returned by the command:

```bash
runx history first-run --json
runx verify <receipt-id> --json
```

The example executes a checked-in Node.js command. It exercises the same
admission, execution, and signing path used by larger skills. The npm package
distributes the native runtime; Node.js is needed here for the example script.
See [Getting started](docs/getting-started.md) for the full walkthrough and
[installation options](https://runx.ai/start) for platform packages.

Skills can come from a local directory, a URL, or the registry. Published skills
keep their `publisher/name` identity; verified publishers' skills can also hold
a short root name. Local packages take precedence when resolving a bare name.
Use an exact version and digest when you need to reproduce someone else's run.

## Skills working together

Skills pass useful work forward: matched facts, a source-backed brief, a
validated draft, an exact action to approve, or a receipt from the last run.
The next skill can use that result directly.

These are compositions you can give an agent: runx skills working with your
repositories, provider skills, and connected accounts. Your agent or a
project-owned workflow makes the handoffs, carrying the actual outputs into the
next skill's inputs.

### Business ops: get the next release into customers' hands

```text
We're launching team workspaces in Northstar. Use runx to prepare the release,
choose the customer audience, update the setup guide, draft the announcement,
and coordinate the rollout with the team. Establish the activation baseline
from workspace creation to the first teammate invited so we can measure adoption.
Bring back the launch kit, blockers, and receipts. Ask before sending,
publishing, or deploying.
```

[`operations-review`](skills/operations-review/SKILL.md) reviews the release state and proposes
the next launch actions. [`lead-enrichment`](skills/lead-enrichment/SKILL.md)
organizes supplied customer facts to inform the audience choice; the operator
supplies the actual audience and contact policy.

[`release#prepare`](skills/release/SKILL.md) checks the project's release
profile and produces the version-bound brief. The full `release` method owns
approval, publication, and verification through the project's commands.
[`content-package`](skills/content-package/SKILL.md) combines release facts
and product documentation with `research` and `ghostwrite` to prepare the setup
guide and announcement, then packages them for publication.

The customer announcement goes to [Nitrosend](https://nitrosend.com/SKILL.md)
or another email provider's skill, for its campaign review, approval and
delivery; [`message#send`](skills/message/SKILL.md) sends one exact email to one
person through the mail connector the run chooses, approved, sent once by its
key and read back. For a team update, [`slack#post`](skills/slack/SKILL.md)
posts the exact message under approval and reads it back.
[`product-analytics`](skills/product-analytics/SKILL.md) establishes the
workspace-to-invitation baseline from supplied reports and compares later
results under the same measurement definition.

**What comes back:** a launch kit with release notes, a setup guide, the customer
announcement, a team update, and an activation baseline—plus the blockers,
decisions, and receipts needed to take it live and follow adoption afterward.

### Outreach: facts → fit → a useful first contact

![Outreach composition: lead-enrichment and lead-qualify establish facts and fit; research, brand-voice, and contact eligibility feed cold-outreach. Its ghostwrite admission and verification surround the draft. message#send sends the accepted email through the chosen mail connector, under approval, once, and read back.](docs/assets/readme/outreach.svg)

[`lead-enrichment`](skills/lead-enrichment/SKILL.md) normalizes supplied facts
about a confidently matched subject.
[`lead-qualify`](skills/lead-qualify/SKILL.md) checks those facts against your
ICP and keeps commercial fit separate from contact eligibility.
[`cold-outreach`](skills/cold-outreach/SKILL.md) takes that context, supported
research, and the exact recipient's suppression state to prepare one email.

The draft can use [`brand-voice`](skills/brand-voice/SKILL.md), the brand's
`VOICE.md` and what the person approved and declined, without letting it
invent product claims. `cold-outreach` has `ghostwrite#draft` write the email:
it admits the evidence and writing context, writes, reads the draft as its
reader would, and checks its source bindings afterward. Missing eligibility,
suppression, or an unsupported claim produces a hold.

**What comes back:** the exact sender, recipient, subject, body, and a source
binding for review. [`message#send`](skills/message/SKILL.md) sends that
accepted draft through the mail connector the run chooses, Nitrosend or
another, which checks its own sender requirements; the person approves the
exact email, and the connector reads it back. Choose a provider and delivery mode that permit
the intended contact; commercial fit alone never grants that permission.

Enrichment uses the evidence you supply; a provider lookup is a separate
connector operation. The calling application retains outcomes for follow-up.
A reply, opt-out, or changed eligibility changes what the next run may do.

Try it with your agent: *“Use the supplied prospect research, our ICP, brand
voice, and contact-policy decision to prepare one useful first-contact email.
Show the facts behind it and hold any recipient with unresolved eligibility.”*

### Organic growth: connect discovery to activation

![Organic growth composition: google-search-console, google-analytics, product-analytics, and site research meet in organic-growth. Priorities feed content-package or repository work through code-plan and github-issue-to-pr. Approved changes are measured again using comparable windows and definitions.](docs/assets/readme/organic-growth.svg)

Each source answers a different question. Search Console shows how people find
you. GA4 shows acquisition and behavior under the property's measurement model.
Product analytics shows where a defined journey loses people or accounts
after signup.

[`google-search-console`](skills/google-search-console/SKILL.md) and
[`google-analytics`](skills/google-analytics/SKILL.md) return normalized
evidence with source digests and measurement caveats. The
[`PostHog connector`](connectors/posthog/README.md) reads saved insights from
your selected Cloud project and region; it preserves their query definitions
and cached-result freshness.
[`product-analytics`](skills/product-analytics/SKILL.md) consumes the supplied
aggregate reports, calculates funnel and retention rates, and checks whether
the comparison is meaningful.

[`organic-growth`](skills/organic-growth/SKILL.md) combines search, analytics,
site, and market evidence into priorities and a measurement plan. Product
findings can join that evidence. Pass both `metric_context` and
`product_analytics_review` from one product review under the same input names.
Growth checks the measurement digest and keeps the report references and
comparison limits. These aggregates alone cannot link individual visitors. For
example, a page getting more clicks while its visitors fail to activate may
need a clearer promise, a better onboarding path, or an instrumentation fix.

**What comes back:** observations, hypotheses, ranked actions, source bindings,
and a measurement plan. Content work can continue through `content-package`;
code and instrumentation work can go through
[`code-plan`](skills/code-plan/SKILL.md) and
[`github-issue-to-pr`](skills/github-issue-to-pr/SKILL.md) in the owning repository. The next
analysis reuses comparable windows and definitions. Missing or stale reports
remain measurement gaps.

### Run the local workflow proofs

From this checkout:

```bash
# Research → draft → channel package → publication handoff
runx test skills/content-package/tests/composes-in-workflow.yaml

# A specific outreach draft with supplied evidence and writing context
runx test skills/cold-outreach/tests/prepares-approved-context-email.yaml

# Search + analytics + site evidence → growth priorities
runx test skills/organic-growth/tests/composes-in-workflow.yaml

# Defined product funnel → rates and source-bound recommendations
runx test skills/product-analytics/tests/composes-in-workflow.yaml

# Exact Slack post → approval → provider response → independent readback
runx test skills/slack/tests/post-approved-posts-once-and-reads-back.yaml
```

These are fixture-backed executions, with no live account reads or sends. Live
work uses your provider bindings and actual evidence. Browse the
[registry](https://runx.ai/x) for more workflows, or the
[demo gallery](docs/demos.md) for local execution, state, and loop examples.

## A skill carries judgment

`SKILL.md` is the capability's operating manual. It explains when to use the
skill, what evidence matters, how to make the decisions, when to stop, and what
completion means. It remains readable and useful on its own.

```markdown
---
name: hello-world
description: Echo a message through a checked-in command.
---

# Hello World

Print the supplied message so the caller can inspect the local execution
and its signed receipt.
```

When the work needs executable steps, typed inputs and outputs, authority,
artifacts, or test cases, the package also carries a `run.yaml`:

```yaml
version: "0.1.1"
minimum_runx: 0.12.0

visibility: public

methods:
  default:
    inputs:
      message:
        type: string
        description: Message to print from the example skill.
    steps:
      - id: default
        tool: {command: node, args: [run.mjs]}
        inputs:
          message: $input.message
        outputs:
          message: {type: string}
```

This is the execution shape of [`examples/hello-world`](examples/hello-world).
Its checked-in package also includes the command and test case.

| Part | Responsibility |
| --- | --- |
| `SKILL.md` and references | Expertise, procedure, judgment, recovery, and completion criteria. |
| `run.yaml` | Executable methods, typed contracts, declared capabilities, authority, and test cases. |
| Domain modules | Deterministic computation specific to the skill. |
| runx | Provider transport, filesystem and process access, credential delivery, execution state, and receipts. |

runx binds the manual and closure by digest. An acting agent receives
the invoked skill's full manual; declared adjacent skills contribute bounded
summaries until invoked. A workflow can also supply a skill as explicit
`context.skills` on an agent step—for example, a writing rubric. Context informs
judgment; permission comes from admission.

## Workflows make acts composable

A method can combine five step kinds:

| Step | Use it for |
| --- | --- |
| `agent` | Judgment under the skill's manual and an explicit allowance of calls. |
| `tool` | A native capability, deterministic computation, or declared process command. |
| `operation` | A typed connector call to an external provider. |
| `ask` | A question or decision the run needs before it can continue. |
| `skill` | Another skill's method, with explicit inputs and outputs. |

A method's steps make the dataflow visible. The `hello-workflow` example's
run.yaml runs one skill twice:

```yaml
minimum_runx: 0.12.0

methods:
  default:
    steps:
      - id: first
        skill: ../hello-world
        inputs:
          message: Hello from the first skill.
      - id: second
        skill: ../hello-world
        inputs:
          message: $steps.first.message
```

The second step consumes the first step's typed output, and the method's
receipt links their receipts. The same mechanism lets `content-package` pass a
research packet into `ghostwrite`, then pass the validated draft into its
packaging and handoff methods. Inspect its
[actual methods](skills/content-package/run.yaml).

Use an agent turn for work that needs judgment. Use a workflow when phases,
branches, guards, or approval boundaries must be part of the execution
contract. Required side effects belong in explicit execution steps, where
runx can record the attempt and result. An agent's completion text cannot
substitute for a provider operation.

Workflows and agent turns can both call skills. A host can pass an existing packet
artifact into a later call; runx checks its content digest and input schema.
This is how a useful result becomes an input to more work without flattening
its provenance into prose.

[Compose skills](docs/composing-skills.md) ·
[Execution profile reference](docs/reference.md#skill-and-execution-profile)

## Work can outlive an agent turn

By default, an agent step yields work to the calling agent. runx returns the
manual, typed request, and allowed calls. Your host can work the turn through
MCP, provide its result, and continue the same run. The optional
`--drive` mode delegates those turns to a configured model provider.

```bash
# Inspect a running, paused, or completed run
runx history <run-id> --json

# Serve the paused run's agent turns over MCP
runx mcp --run <run-id>

# Continue with answers to the run's exact pending requests
runx resume <run-id> answers.json --json
```

The run records pending requests and completed calls. Independent read calls
can run concurrently; effects are serialized within the run. A retry reuses
the call's identity, and an uncertain external result remains explicit for
reconciliation. Resume checks the package and closure so a changed
skill cannot silently continue an old run.

Agent answers and human approvals have separate fields. Each decision binds to
the digest of the request it answers. The host is responsible for obtaining
the human decision; putting a JSON value in an approval field is a host
assertion, not proof of a person's identity.

For recurring operations, a loop calls one method each time something wakes
it: a clock, a connector's feed, a webhook, or you. runx's own loops live in
`loops/<name>.yaml` and run while `runx on` is on, and `runx loops` lists them;
an outside host, an app, cron or Temporal, can drive runs the same way. Each
wake is one bounded run with its own receipt, reading prior receipts and
durable state. See [Loop Orchestration](docs/loop-orchestration.md), the
[outside-host example](examples/loop-orchestration) and the
[continuation contract](docs/reference.md#local-cli).

## Connect tools without handing secrets to skills

Skills declare the connector operations they need. Connectors declare typed
requests, scopes, credential requirements, and readback behavior. You choose
the account and binding: a local credential, a supported existing session, or
an optional hosted connection.

For example, web search reads a search engine's results page in runx's own
browser, which needs no account and charges nothing. Bind the browser for
search once, then search:

```bash
runx connector use browser --session --parameter profile=default --scope browser.search
runx skill runx/web-search -i query="Agent skill interoperability" --json
```

Bind your Exa account and Exa serves instead, in any run whose money limit
covers its quote:

```bash
runx connector use exa
runx skill runx/web-search -i query="Agent skill interoperability" --max-spend 0.02 --json
```

An Exa search quotes at most $0.014, so `--max-spend 0.02` covers this run. A
call that quotes a charge runs only within a money limit its run states; in a
run without one, web-search passes Exa over and the browser serves.

If the connector's declared credential variable is set, `connector use` binds
to it; otherwise it asks for the key. For supported sessions, such as an
existing `gh` sign-in:

```bash
runx connector use github --session --scope repo.read
```

The kernel delivers credentials only at the admitted operation's transport
boundary. Skills name operations and supply typed inputs. Secret material
stays out of their instructions, model context, and receipts.

One skill can work with different compatible providers. One connector binding
can serve several skills. Using hosted credential custody leaves the calling
operator and its state local unless you explicitly select a hosted service.

Connector names identify the capability provider: `github`, `posthog`,
`google/analytics`, or `google/search-console`. A skill binding a connector
outside its own plugin pins the manifest digest; the closure binds
the operations it will actually use.

[Credential setup](docs/credentials.md) ·
[Connectors](https://runx.ai/connectors) ·
[Connector manifests](connectors/)

## Authority follows the work

Every governed execution follows the same boundary:

```text
Admit → Resolve grant → Deliver credentials → Execute → Seal
```

Authority is checked where a call executes. Child calls remain within the
parent's grant; naming another skill or describing an action in a prompt does
not create permission. An operation that requires approval pauses with the
exact request for the host to present to the human.

The execution lanes have deliberate boundaries:

- **Deterministic modules** perform JSON-to-JSON domain computation without
  ambient filesystem, network, process, environment, clock, or random access.
- **Native capabilities** own reusable runtime mechanics and their admission
  checks, including file access, processes, artifacts, and data operations.
- **Connector operations** execute declared HTTP, MCP, or Connect calls under
  typed authority and effect contracts.
- **Process tools** are trusted local executables. runx controls their argv,
  working directory, delivered environment, credentials, and supervision.
  They execute with the host's OS permissions; this is not portable OS isolation.

These guarantees cover work executed through runx. The surrounding agent or
application owns its other tools, authentication of human decisions, and host
isolation.

[Authority and security proof](docs/security-authority-proof.md) ·
[Security policy](SECURITY.md)

## What a receipt proves

A receipt answers the questions that matter after the agent has moved on:

| Question | Evidence |
| --- | --- |
| What ran? | Skill identity, source and execution digests, and method metadata. |
| Who or what admitted it? | Actor references, grant references, and execution terms. |
| What was allowed? | Scopes, resolved grants, and approval decisions. |
| What happened? | Acts, output references and how each ended. |
| How did the work connect? | Linked child receipts and artifact provenance. |
| Can I check it later? | A content-addressed ID, canonical digest, and signature. |

runx signs receipts with Ed25519. On first use, an unconfigured runx home
creates its own local signing key. `runx history` inspects the record;
`runx verify` checks its signature and linked receipt tree.

A valid signature establishes integrity against a trusted signer. Read the
receipt's outcome as well: a sealed refusal or failed run is still sealed.
A local content draft proves preparation; provider readback establishes the
external result. A receipt from another home or hosted issuer requires that
issuer's trusted public key.

Receipts carry references, decisions, hashes, and bounded observations.
Raw credentials and unchecked private provider bodies do not belong in proof.
The result payload and the signed receipt have separate jobs: the result is
what the next caller uses; the receipt records how the work was admitted and
what execution established.

Read the [receipt schema](schemas/receipt.schema.json), inspect a
[sealed fixture](fixtures/receipt-verify/valid-production/receipt.json), or
use the [standalone verifier](tools/verify/verify.mjs) to check proof outside
the execution runtime.

## Author, test, and publish

Keep a skill in your project, adapt an existing package, or publish it for
others to compose. Start an authoring run with:

```bash
runx skill runx/skill-lab#build \
  -i objective="Review a release and prepare its customer announcement" \
  -i target_dir=skills/launch-review
```

Your agent works the authoring turns; the package is written after
validation. Unless runx drives its turns (`--drive`), the run returns the pending work and
resume instructions.

A finished package should include test cases for its successful path,
refusals, and composition with other skills. The test replays declared
inputs and agent/provider responses so those contracts can be checked locally.

```bash
runx test ./skills/launch-review
runx login --for publish
runx registry publish ./skills/launch-review
```

Hosted publication reconstructs the submitted package, reruns its test,
and stores immutable package digests. Local test results prove the cases
they exercise; live integration claims need evidence from the actual provider
path too.

[Authoring reference](docs/reference.md#standalone-skill-packages) ·
[Skill quality standard](docs/skill-quality-standard.md) ·
[Publishing](docs/publishing.md)

## Build on runx

The CLI, MCP server, and language clients use the same Rust execution path.
An application can start a skill, expose its open turns to a model, route
human decisions, resume the run, and inspect its receipts.

| Surface | Entry point |
| --- | --- |
| CLI | `runx skill <skill-ref>[#<method>] -i key=value --json` — [reference](docs/reference.md#local-cli). |
| MCP | `runx mcp` serves an attached host one session, and `runx export` registers it; `runx mcp --run <run-id>` works an existing run. |
| TypeScript / Node.js | [`@runxhq/client`](packages/client/README.md), with explicit workspace and environment configuration. |
| Python | [Python SDK](packages/sdk-python/README.md). |
| Contracts | [Schemas](schemas/) and the [public specification](https://runx.ai/spec). |

MCP exposes a turn's allowed calls as typed tools. The host owns the model
conversation; runx admits and records the calls. You can integrate a single
skill or build a product around long-lived runs without introducing another
execution implementation.

<details>
<summary><strong>Inside the runtime: which layer owns what</strong></summary>

| Layer | Owner |
| --- | --- |
| Portable wire contracts | `runx-contracts` |
| Pure policy, authority, and state transitions | `runx-core` |
| Package parsing and validated package representation | `runx-parser` |
| Canonical receipts, hashing, signatures, and verification | `runx-receipts` |
| Execution, capabilities, processes, adapters, and effects | `runx-runtime` |
| Argument parsing and presentation | `runx-cli` |
| Language clients and extension protocols | `packages/` |
| Operator knowledge and domain computation | `skills/` and product-owned packages |

The [system architecture](docs/architecture/runx-system.md) defines these
ownership boundaries. SDKs, exported agent skills, schemas, and registry views
consume the same contracts.

</details>

## Contribute

runx is in active development. Start with a concrete workflow, a reproducible
execution problem, a connector contract, or a skill with useful test cases.
The [contributor guide](CONTRIBUTING.md) covers setup, focused checks, and
sign-off requirements.

Build the native CLI from this checkout:

```bash
cargo build --manifest-path crates/Cargo.toml -p runx-cli
crates/target/debug/runx test examples/hello-world
```

[Reference](docs/reference.md) · [Demos](docs/demos.md) ·
[Releases](https://github.com/runxhq/runx/releases) ·
[Open an issue](https://github.com/runxhq/runx/issues)

---

<p align="center"><sub>Built in Rust · Apache-2.0 · <a href="https://runx.ai">runx.ai</a></sub></p>
