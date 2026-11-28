//! The run reads a test makes, each as a command makes it: at one moment of
//! the workspace's store, whose dependencies no one asks for.

use std::collections::BTreeMap;

use super::{
    KernelStore, RunFilter, RunGlance, RunJudged, RunListing, RunRecordError, RunStanding,
};

/// Run `read` at one moment of the store of the workspace at `cwd`.
pub(crate) fn at_once<T>(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    read: impl FnOnce(&crate::kernel::store::Read<'_>) -> Result<T, RunRecordError>,
) -> Result<T, RunRecordError> {
    KernelStore::for_project(&crate::paths::RunxPaths::resolve(env, cwd))?.read(read)
}

pub(crate) fn read_run(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
    after: Option<&str>,
) -> Result<runx_contracts::RunRead, RunRecordError> {
    at_once(env, cwd, |read| {
        super::read_run(read, env, cwd, run_id, after)
    })
}

pub(crate) fn list_runs(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    filter: &RunFilter,
) -> Result<RunListing, RunRecordError> {
    at_once(env, cwd, |read| super::list_runs(read, env, cwd, filter))
}

pub(crate) fn glance(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
) -> Result<RunGlance, RunRecordError> {
    at_once(env, cwd, |read| super::glance(read, env, run_id))
}

pub(crate) fn run_standing(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
) -> Result<RunStanding, RunRecordError> {
    at_once(env, cwd, |read| super::run_standing(read, env, cwd, run_id))
}

pub(crate) fn run_judged(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    standing: &RunStanding,
) -> Result<RunJudged, RunRecordError> {
    at_once(env, cwd, |read| super::run_judged(read, env, standing))
}

pub(crate) fn run_view(
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
    run_id: &str,
) -> Result<runx_contracts::views::RunView, RunRecordError> {
    at_once(env, cwd, |read| super::run_view(read, env, cwd, run_id))
}
