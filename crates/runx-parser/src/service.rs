//! Service record parsing: `runx.service.v1` from YAML, checked whole.

use runx_contracts::service::ServiceRecord;

use crate::{ParseError, ValidationError};

pub fn parse_service_record(yaml: &str) -> Result<ServiceRecord, ParseError> {
    crate::yaml::parse_yaml_document(yaml)
}

/// A record whose facts agree: every one cites a listed page, every page is
/// cited, and every URL, origin and path is one.
///
/// # Errors
///
/// Returns every disagreement, each naming what it concerns.
pub fn validate_service_record(
    record: ServiceRecord,
) -> Result<ServiceRecord, Vec<ValidationError>> {
    match record.check() {
        Ok(()) => Ok(record),
        Err(errors) => Err(errors
            .into_iter()
            .map(|error| ValidationError::InvalidField {
                field: format!("service '{}'", record.name),
                message: error.to_string(),
            })
            .collect()),
    }
}
