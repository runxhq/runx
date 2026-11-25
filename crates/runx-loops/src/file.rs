//! A loop's file, `loops/<name>.yaml` in the workspace (the loop contract
//! §4), read by the runtime ([`runx_runtime::loop_file`]), below every door
//! that makes a loop.

pub use runx_runtime::loop_file::*;

use crate::LoopError;

impl From<LoopFileError> for LoopError {
    fn from(error: LoopFileError) -> Self {
        match error {
            LoopFileError::Invalid(why) => Self::Invalid(why),
            LoopFileError::At { field, why } => Self::At { field, why },
            LoopFileError::Time(error) => Self::Time(error),
            LoopFileError::Runtime(why) => Self::Runtime(why),
        }
    }
}
