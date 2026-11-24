use std::path::PathBuf;

use crate::RuntimeError;

use super::{NativeInvocation, invalid_input};

pub(super) fn resolve_root_for<I: ?Sized>(
    tool: &str,
    requested: &str,
    invocation: &NativeInvocation<'_, I>,
) -> Result<PathBuf, RuntimeError> {
    crate::services::resolve_scoped_root(
        requested,
        invocation.env,
        invocation.skill_directory,
        invocation.reach,
        invocation.input_paths,
    )
    .map_err(|error| invalid_input(tool, error.to_string()))
}
