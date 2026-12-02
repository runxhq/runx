# runx Rust Crates

This workspace contains the Rust packages that back the `runx` distribution:
contracts, kernel decisions, parser, receipts, the native runtime, loops, the
JavaScript worker and the CLI binary. Architectural authority lives in
[`docs/architecture/runx-system.md`](../docs/architecture/runx-system.md); the
language package boundary lives in
[`docs/ts-interop-boundary.md`](../docs/ts-interop-boundary.md).

## Commands

CI's full Rust checks, run here:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo nextest run --workspace --all-features --no-fail-fast
cargo test --workspace --all-features --doc
cargo deny check advisories bans licenses sources
node ../scripts/check-rust-kernel-parity.mjs
node ../scripts/check-rust-crate-graph.mjs
```

The compiler and workspace Clippy lints (see [`Cargo.toml`](Cargo.toml)) deny `unsafe_code`,
`unwrap_used`, `expect_used`, `panic`, `dbg_macro`, `print_stdout`,
`print_stderr`, `todo`, `unimplemented`, and `wildcard_imports` across every
crate. Contract fixtures are enumerated by their owning native generators and
tests; no source-text parser defines Rust semantics. Adapter-tier dependencies
(async runtimes, HTTP clients, MCP protocol crates) require an explicit spec
before they may be added to `deny.toml`.

## Layout

- `runx-cli`: the native `runx` binary: its commands, the always-on runx that
  serves a home's workspaces (`always_on`), and the control host its views
  and commands reach. Activation versus the npm CLI is documented by the
  current [TypeScript interop boundary](../docs/ts-interop-boundary.md).
- `runx-contracts`: pure public contracts for JSON, host protocol, receipts,
  registry/tool records, act assignment, run spine, generic authority, effect
  finality, and the views and commands of runx's control surface.
- `runx-contracts-derive`: the derive macros that declare each contract's
  JSON schema.
- `runx-core`: pure decisions. State-machine parity and policy parity
  (admission, authority proof, retry, workflow-step scope, generic
  authority subset).
- `runx-parser`: pure YAML → AST → IR parity for workflows, skills, methods, tool
  manifests, and skill installs. Raw object subtrees use
  `runx_contracts::JsonValue`.
- `runx-receipts`: pure receipt model, canonical hashing, and tree
  verification with an adversarial unit matrix.
- `runx-runtime`: impure runtime. Owns filesystem, exact process invocation and
  supervision, journals, the kernel store, registry clients, test replay,
  doctor, project initialization, generic authority gating, and the adapter
  set. Every runtime carries the governed HTTP client (reqwest over rustls, no
  redirect following, bounded request and connect timeouts), process tools
  and the tool listing. The opt-in features are `mcp`, `mcp-http-server`,
  `link`, `agent` and `store`; `crash-points`, `probe-fixtures` and
  `scripted-model` are for tests and benches alone.
- `runx-loops`: loops, the named continuing jobs a workspace keeps, and the
  person's views across the workspaces runx serves, built on the runtime's
  public API alone.
- `runx-js-worker`: the authority-free, deterministic JavaScript worker a
  skill's scripts run in, a process apart from runx.

Pure crates (`runx-contracts`, `runx-core`, `runx-parser` and `runx-receipts`) carry no async, HTTP, or process-spawn
dependencies. The runtime crate owns those.

No crate here is an SDK. The language clients drive the `runx` binary from
outside it: [`@runxhq/client`](../packages/client) for Node and
[`runx-py`](../packages/sdk-python) for Python.

For kernel parity, run `pnpm rust:check` from `oss/` or
`node ../scripts/check-rust-kernel-parity.mjs` from `oss/crates/`. Install
optional tools with `cargo install cargo-nextest`, `cargo install cargo-deny`
and `cargo install cargo-public-api --version 0.51.0`. The public API snapshot
is read through one pinned nightly, which the check installs on first use.

Commit the single workspace lockfile at `crates/Cargo.lock`; the workspace
contains a binary and publishable libraries.
