//! The stack nested work runs on. A child run executes beneath the step
//! that called it, and the chain a run declares is walked the same way, so
//! each level of nesting takes more of its thread's stack. How deep work may
//! nest is for a run's delegation and what a receipt tree holds to say,
//! alike on every machine and every thread, never how much stack a thread
//! happened to start with: nested work that has little left goes on in more.

/// The stack a level of nesting is sure of when it starts. Through a script
/// call, the costlier way to nest, a level takes about 100 KiB of it before
/// the next starts in a release build and about 400 KiB in a debug one.
const ROOM: usize = 1024 * 1024;

/// Run `work`, one level of nesting, with at least [`ROOM`] of stack: on its
/// thread's own while that much is left, which costs reading the stack
/// pointer and one comparison, and otherwise on a new stretch twice the
/// size, freed when `work` returns.
pub(crate) fn with_room<R>(work: impl FnOnce() -> R) -> R {
    stacker::maybe_grow(ROOM, 2 * ROOM, work)
}
