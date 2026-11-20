mod change;
mod draft;
mod path;
mod proof;
mod snapshot;
mod staging;
mod validation;
mod workspace;

pub(crate) use change::{apply_skill_change, bind_skill_change, skill_change_effect};
pub(crate) use draft::materialize_skill_draft;
pub(crate) use proof::prove_skill_change;
pub(crate) use validation::{
    validate_registry_package, validate_skill_change, validate_skill_draft, validate_skill_package,
};
pub(crate) use workspace::inspect_skill_workspace;

use crate::skill_package::{MAX_PACKAGE_BYTES, MAX_PACKAGE_FILES};

#[cfg(test)]
use path::assert_mode_path;
#[cfg(test)]
use snapshot::package_snapshot;
#[cfg(test)]
use staging::CandidateStage;
#[cfg(test)]
mod tests;
