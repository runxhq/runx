# Getting Started

This walkthrough proves the local runx path with one small skill. It uses the
checked-in `examples/hello-world` package so the commands stay tied to the repo.

## Prerequisites

- Git and Node.js 20 or newer. Node supplies both npm for installing runx and
  the checked-in `hello-world` method command.
- Rust 1.97 or newer only when building the CLI from source.
- pnpm 10 or newer only when running repository checks.

Install the native CLI and check that it starts. These commands are the same in
Bash on macOS/Linux and in PowerShell on Windows:

```bash
npm install --global @runxhq/cli
runx --help
git clone --depth 1 https://github.com/runxhq/runx.git
cd runx
```

Contributors building from source can instead run
`cargo build --manifest-path crates/Cargo.toml -p runx-cli` and replace `runx`
below with `crates/target/debug/runx`. On macOS 26, complete the
[Developer Tools permission prerequisite](../CONTRIBUTING.md#macos-developer-tools-permission)
before troubleshooting a stalled Rust build.

## Run The Example

On macOS or Linux, choose a temporary receipt directory and run the skill:

```bash
export RUNX_RECEIPT_DIR="$(mktemp -d)"
runx skill ./examples/hello-world \
  -i message="hello from docs" \
  --json
```

The `runx.skill_run.v1` response should report `status: "sealed"` and include a
`receipt_id`.

runx signs every receipt. With no signer configured, it signs with this runx
home's own Ed25519 key, which it creates at `~/.runx/keys/local-receipt-ed25519.json`
on the first run, readable only by you, and never replaces. Publishing and
hosted verification still require a hosted issuer.

## Inspect The Receipt

The quickstart writes the sealed receipt and its local index inside the
directory stored in `$RUNX_RECEIPT_DIR` in Bash or
`$env:RUNX_RECEIPT_DIR` in PowerShell. Verify the receipt the previous command
printed:

```bash
runx verify <receipt-id> --json
```

Its `receipt` shows what the receipt says: its status, authority, decisions,
acts, the seal's criteria (and its reason, when the outcome alone does not say
why, and for a failed step its failure), and local issuer verification, beside whether its tree verifies. It does
not reproduce the execution input or output body.

## Verify The Receipt

Check the receipt and the step receipts beneath it against this home's key:

```bash
runx verify <receipt-id>
```

```text
receipt dir: <your RUNX_RECEIPT_DIR>
tree sha256:<receipt-id> (2 receipts): ok
verification: ok
```

With `--json` the verdict reports `"valid": true`. A receipt whose digest,
content address or signature does not check out is reported `INVALID`, and one
signed by a key this home does not trust is reported `UNTRUSTED`; both fail the
command. What a receipt records, and what a valid one does and does not
establish, is in [What a receipt proves](../README.md#what-a-receipt-proves).

## Production Receipt Signing

For receipts a hosted or CI identity signs, configure its Ed25519 signing key
before running skills, workflows or MCP server calls:

```bash
export RUNX_RECEIPT_SIGN_KID="hosted-prod-key"
export RUNX_RECEIPT_SIGN_ED25519_SEED_BASE64="<32-byte-ed25519-seed-base64>"
export RUNX_RECEIPT_SIGN_ISSUER_TYPE="hosted"
```

All three variables must be set together. `RUNX_RECEIPT_SIGN_ISSUER_TYPE` must
be `hosted` or `ci`; a local identity is only ever the home's own key. When
configured, the runtime signs each receipt body digest with Ed25519 and writes
the matching public key digest in the issuer metadata. `runx verify` trusts
this home's own key and the configured signer's public
key, so the operator that created the receipts does not configure the same key
twice.

To verify receipts another home or a hosted issuer signed, configure its public
key, named by issuer type and key id:

```bash
export RUNX_RECEIPT_VERIFY_ISSUER_TYPE="hosted"
export RUNX_RECEIPT_VERIFY_KID="hosted-prod-key"
export RUNX_RECEIPT_VERIFY_ED25519_PUBLIC_KEY_BASE64="<32-byte-ed25519-public-key-base64>"
runx verify <receipt-id> --json
```

## Next

- Use `runx skill runx/skill-lab#build -i objective="Create a bounded
  documentation decision skill" -i target_dir=skills/docs-demo` to author a
  skill. runx inspects the workspace's skills, returns an exact agent/resume handoff
  unless `--drive` was explicitly authorized, and writes only the
  validated package. It never generates a placeholder module. The `skill-lab`
  it uses is the one this release bundles, materialized into the runx home at
  `<home>/bundled/skill-lab/<version>/`, never into your project. To cold-start without installing runx
  first, use the same command through `npx @runxhq/cli`.
- Compose the example into a workflow with [Composing Skills](./composing-skills.md).
- Bind provider accounts once as described in
  [Credentials](./credentials.md); agents and MCP use the same readiness path
  automatically.
- Publish a ready skill from a public repo at https://runx.ai/x/publish, or run
  `runx login --for publish` followed by
  `runx registry publish ./skills/<name>`.
  See [Publishing](./publishing.md) for the hosted registry and naming another.
- See [API Surface](./api-surface.md) for public package exports.
