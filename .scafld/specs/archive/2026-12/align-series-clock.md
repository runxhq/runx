---
spec_version: '2.0'
task_id: align-series-clock
created: '2026-12-24T07:08:25Z'
updated: '2026-12-24T07:58:56Z'
status: completed
harden_status: passed
size: medium
risk_level: medium
---

# Use the run clock to plan series reads

## Current State

Status: completed
Current phase: none
Next: none
Reason: finalization receipt passed
Blockers: none
Allowed follow-up command: `none`
Latest runner update: 2026-12-24T07:58:56Z
Review gate: not_started

## Summary

Plan the requested days of a series on the same run clock the caller reads, including during replay and read revalidation. Keep the existing UTC span limit and measured data semantics.

## Objectives

- Plan the requested days of a series on the same run clock the caller reads, including during replay and read revalidation. Keep the existing UTC span limit and measured data semantics.

## Scope

- crates/runx-runtime/src/kernel/operation.rs
- crates/runx-runtime/src/drivers/store.rs
- crates/runx-runtime/src/drivers/store/tests.rs
- crates/runx-cli/tests/store.rs

## Dependencies

The runtime supplies RunClock to script steps and operation admission. The sealed call carries the inputs a driver may use. The store driver plans the days, and the existing series code enforces the UTC bounds. No schema, environment or public API change.

## Assumptions

- none

## Touchpoints

- crates/runx-runtime/src/kernel/operation.rs
- crates/runx-runtime/src/drivers/store.rs
- crates/runx-runtime/src/drivers/store/tests.rs
- crates/runx-cli/tests/store.rs

## Risks

An ambient read can move a replay by a day, change the observations it requests or erroneously exceed the limit. A malformed fixed time must fail closed. Wall time for commits, actual measured edges and live system time remain independent of a replay.

## Acceptance

Profile: standard

## Phase 1: Use the run clock to plan series reads

Status: completed
Dependencies: none

Objective: Plan the requested days of a series on the same run clock the caller reads, including during replay and read revalidation. Keep the existing UTC span limit and measured data semantics.

Changes:
- Thread a reference to the existing clock through the sealed call in dispatch, comparison and file verification. File verification continues to examine append keys only.
- Use it when planning a series and reject a clock with no valid instant. Keep real commit timestamps, measurement cutoffs, date arithmetic, the 400-day limit and the default replay instant unchanged.
- Exercise a replay through the CLI and cover pinned UTC boundaries and invalid time through the driver. Keep all tests isolated and independent of today's date.

Acceptance:
- [x] `ac1` command - Exercise the series driver, including different fixed run dates and an invalid clock
  - Command: `cargo test --manifest-path crates/Cargo.toml -p runx-runtime --lib drivers::store::tests::a_series`
  - Expected kind: `exit_code_zero`
  - Status: pass
  - Evidence: exit code was 0
  - Source event: entry-22
- [x] `ac2` command - Run the script and read its open-ended range through the native test command
  - Command: `cargo test --manifest-path crates/Cargo.toml -p runx-cli --test integration store::a_series`
  - Expected kind: `exit_code_zero`
  - Status: pass
  - Evidence: exit code was 0
  - Source event: entry-23
- [x] `ac3` command - Check Rust formatting
  - Command: `cargo fmt --manifest-path crates/Cargo.toml --all --check`
  - Expected kind: `exit_code_zero`
  - Status: pass
  - Evidence: exit code was 0
  - Source event: entry-24

## Rollback

- Revert the clock plumbing and its regression coverage together. No data repair or state change is required.

## Review

Status: completed
Verdict: pass
Mode: discover
Provider: claude:claude-fable-5-1
Output: claude.mcp_submit_review
Summary: The change threads the run's RunClock onto the kernel-sealed AdmittedCall at all three construction sites (dispatch, read_unchanged, file_store_holds) and read_series now plans from call.clock.now_millis(), failing closed with StoreError::invalid when a pinned instant does not parse. Wall-time commit stamps (now_iso8601 at store.rs:977/989), measured edges from committed_at, series::needed/planned and the 400-day limit are unchanged. The driver test pins two UTC instants either side of midnight to show the 400/401-day boundary follows the run clock and an unparseable fixed clock is refused; the CLI test replays a 400-day span under the fixed default clock, which would fail under wall time today. No defects found after six attacks.

Attack log:
- `crates/runx-runtime/src/kernel/operation.rs:896, :1154, :2344 and AdmittedCall::for_tests at :252`: Correctness: trace every AdmittedCall construction site for a missing or wrong clock source -> clean (file_store_holds uses admitted.clock() (Admitted::clock at admission.rs:180), read_unchanged uses request.clock (effects/types.rs:246), dispatch uses admitted.clock(). No site computes time itself. for_tests is cfg(test) and defaults to System; the store harness overrides it with a Fixed instant so driver tests stay date-independent.)
- `crates/runx-runtime/src/drivers/store.rs:889-891 with RunClock::now_millis (execution/engine.rs:351) and time::millis_of (time.rs:104)`: Error path: an unparseable pinned instant must fail closed rather than fall back to wall time -> clean (Fixed("invalid") yields None from parse_rfc3339_moment, mapped to StoreError::invalid; no default or System fallback exists. Matches the same semantics the script handler uses for ctx.now() at script.rs:265.)
- `crates/runx-runtime/src/drivers/store.rs:873-882, :977, :989 and series.rs planned() :1022-1046`: Contract drift: confirm commit timestamps, measured edges and the span limit were left on their original semantics -> clean (Appends still stamp committed_at from crate::time::now_iso8601(); edge/as_of derive from stored committed_at; planned() and MOST_DAYS untouched. Only the `now` argument to series::needed changed source.)
- `crates/runx-runtime/src/drivers/store/tests.rs:1946-1975`: Boundary and testing gap: does the driver test actually distinguish run clock from wall clock at the 400-day limit -> clean (from 1999-01-26 to the day after 2000-02-29 is exactly 400 days; advancing the fixed clock one millisecond to 2000-03-01T00:00:00Z makes it 401 and the read errors. The first read with a .999Z fraction proves the instant parses, so the second failure can only come from the span check. The test cannot pass under System clock.)
- `crates/runx-cli/tests/store.rs:2400-2449 with script.rs:265 and execution/test replay fixed clock`: Regression: the CLI replay test must fail if read_series still read wall time -> clean (ctx.now() reads the run clock (Fixed 2026-05-18 in replay), so day(399) is 2025-04-14; under wall time today the span would exceed 400 days and the test would error instead of returning 400 days ending on day(0). The test is independent of the machine date as long as it differs from the fixed instant, which the fixed clock guarantees in practice.)
- `AdmittedCall (pub(crate), Sealed) and for_tests callers in drivers/http.rs, process.rs, mcp.rs, paging_cases.rs, confirm.rs`: Convention: test-only logic in production, legacy fallbacks, public API change, and the adjacent driver test harnesses that must still compile -> clean (AdmittedCall remains pub(crate) with a private marker; the new field has no default path or dual read. Other harnesses use for_tests, which supplies the clock, and ac1 compiled the whole lib test target with exit zero. confirm.rs changes are struct-update usages only, no behavior.)

Findings:
- none

## Self Eval

- none

## Deviations

- none

## Metadata

- created_by: scafld

## Origin

Created by: scafld
Source: plan

## Harden Rounds

### round-1

Status: passed
Started: 2026-12-24T07:08:53Z
Ended: 2026-12-24T07:08:53Z
Spec digest: 6ed29f39e652258bf8a7bd5560c60d563e7a2d2cbe2266a60a8447c2e18ffbe5
Verdict: pass
Provider: claude
Model: claude-fable-5-1
Output format: claude.mcp_submit_harden
Summary: Keep. The root problem is real and local: read_series in the store driver plans the requested days from ambient wall time (crate::time::now_millis at drivers/store.rs:889) while every other kernel decision for the same call is stamped from the run's RunClock (admission, purchase, approvals). Reject/no-op fails because replay under the fixed default clock (2026-05-18) and live wall time plan different day spans today. Shrink was tested: the only smaller shape is passing a bare millisecond instant onto AdmittedCall, which is no smaller than a &RunClock reference and loses the fail-closed check on an unparseable pinned instant; RunClock::now_millis already encodes that semantics, so the spec reuses it rather than adding a parallel surface. Reframe was tested: AdmittedCall is the kernel-sealed, driver-facing input struct built at exactly three sites (dispatch, read_unchanged, file_store_holds), each of which already has a &RunClock in hand, so it is the right chokepoint; moving the clock into series::needed's caller elsewhere would create a second path. Paths, commands and timing verified; two advisories recorded (test-only constructor not named in Changes; name-prefix test filters pass vacuously if the new tests are misnamed).
Shape decision: keep
True shape: Carry the run's RunClock on the kernel-sealed AdmittedCall and have the store driver plan a series read from RunClock::now_millis instead of ambient wall time, failing closed when the pinned instant has no valid millisecond value. Series bounds, measured edges, commit timestamps and the 400-day limit stay in series.rs unchanged.
Minimal plan: Add `clock: &'a crate::RunClock` to AdmittedCall (operation.rs:208); populate it at the three construction sites from context.admitted.clock(), request.clock and admitted.clock(); in read_series (store.rs:889) replace crate::time::now_millis() with call.clock.now_millis() and map None to StoreError::invalid; extend AdmittedCall::for_tests and the store test harness to accept a clock; add driver tests under the a_series prefix for pinned UTC boundaries and an invalid fixed clock, and one CLI integration test under store::a_series that replays a series read through the native test command.
Shared owner: crates/runx-runtime/src/drivers/store.rs read_series, via series::needed, reading the clock carried on kernel::operation::AdmittedCall
Adapter boundaries: kernel/operation.rs dispatch, read_unchanged and file_store_holds supply the existing &RunClock when sealing the call; they do not compute time themselves; file_holds keeps inspecting Request::Append only; the clock it carries is unused on that path; the CLI native test command supplies the fixed default clock through TestOptions; no CLI flag or output change
Required spec edits: 

Observations:
- design
  - Result: clean
  - Anchor: code:crates/runx-runtime/src/drivers/store.rs:889
  - Note: Checked the root problem and the stronger alternatives. read_series passes crate::time::now_millis() to series::needed while admission, purchase and approval stamping all read the call's RunClock (admission.rs:82, purchase.rs:424, operation.rs:3489), and replay pins RunClock::Fixed(DEFAULT_CREATED_AT) (execution/test/replay.rs:60). Reject fails: a replay today plans a different window than the recorded run. Shrink to a bare `now: i64` on AdmittedCall is not smaller and drops the fail-closed path that RunClock::now_millis (engine.rs:351) already provides. Reframe fails: AdmittedCall is built at exactly three sealed sites (operation.rs:892, 1149, 2338), each already holding a &RunClock, so it is the natural chokepoint. The check would have failed if any construction site lacked a clock or if series.rs read wall time directly; neither is the case.
- scope
  - Result: advisory
  - Anchor: code:crates/runx-runtime/src/kernel/operation.rs:243
  - Note: Claims verified: AdmittedCall is pub(crate) with a private Sealed marker, so 'no public API change' holds; file_holds matches Request::Append only (store.rs:90), so 'file verification continues to examine append keys only' holds; read_unchanged has request.clock (effects/types.rs:246) and file_store_holds has admitted.clock(). One unlisted edit: the cfg(test) constructor AdmittedCall::for_tests and the store test harness Test::call (drivers/store/tests.rs:93) must also take or default a clock, which the spec's Changes do not mention. Not blocking because the compiler forces it, but the implementer should pick a fixed clock there so driver tests stay independent of today's date as the spec requires.
  - Recommended answer: Note in Phase 1 Changes that for_tests and the store test harness take an explicit RunClock, defaulting to a fixed instant.
- path
  - Result: clean
  - Anchor: code:crates/runx-runtime/src/drivers/store/tests.rs:1944
  - Note: All four scoped paths exist: kernel/operation.rs, drivers/store.rs, drivers/store/tests.rs (holds a_series_is_plain_appends_read_over_any_span), and runx-cli/tests/store.rs (compiled as `mod store` of the integration binary, integration.rs:42). crates/Cargo.toml exists as the workspace manifest. Would have failed if series planning lived in drivers/store/series/tests.rs only or if the CLI store tests were a standalone binary.
- command
  - Result: advisory
  - Anchor: code:crates/runx-cli/Cargo.toml:78
  - Note: ac1 runs with -p runx-runtime --lib and the filter drivers::store::tests::a_series matches the existing test and any new one with that prefix. ac2's target `--test integration` is declared (autotests = false, [[test]] name = integration) and `store::a_series` is a valid module-qualified filter. ac3 is runnable from the workspace manifest. Caveat: cargo test exits zero when a filter matches no test, so if the new tests are not named with the a_series prefix both ac1 and ac2 pass vacuously. Currently no CLI test matches store::a_series.
  - Recommended answer: Name the planned tests in Phase 1 (e.g. a_series_plans_on_the_run_clock, a_series_rejects_an_invalid_clock in the driver; a_series_replays_on_the_run_clock in the CLI) so the filters are known to match.
- timing
  - Result: clean
  - Anchor: spec_gap:Phase 1
  - Note: Single phase; all three criteria run after the phase adds the clock field, the driver tests and the CLI test. ac2's filter has no current match, which is correct because the phase creates the test. Would have failed if a criterion referenced a test target that another phase was to create.
- rollback
  - Result: clean
  - Anchor: spec_gap:Rollback
  - Note: The change alters only in-memory planning input and test code; no schema, stored receipt format, migration or environment variable changes. Reverting the commit restores wall-time planning with no data repair. Checked that series.rs key format and the 400-day limit (series.rs:31) are untouched, so stored day keys stay readable either way.


## Planning Log

- none
