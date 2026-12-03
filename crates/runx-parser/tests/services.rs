//! Every service record runx ships, `services/<name>.yaml`, parses, checks,
//! and is named for its file.

use std::fs;
use std::path::{Path, PathBuf};

use runx_parser::service::{parse_service_record, validate_service_record};

fn services() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../services")
}

#[test]
fn every_service_record_runx_ships_checks() -> Result<(), String> {
    let root = services();
    let mut records = fs::read_dir(&root)
        .map_err(|error| format!("{}: {error}", root.display()))?
        .map(|entry| {
            entry
                .map(|entry| entry.path())
                .map_err(|error| error.to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    records.sort();
    let mut failures = Vec::new();
    for path in &records {
        let file = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let Some(stem) = file.strip_suffix(".yaml") else {
            failures.push(format!("{file} is not a service record"));
            continue;
        };
        let source = fs::read_to_string(path).map_err(|error| format!("{file}: {error}"))?;
        match parse_service_record(&source).map_err(|error| error.to_string()) {
            Err(error) => failures.push(format!("{file}: {error}")),
            Ok(record) => {
                if record.name.as_str() != stem {
                    failures.push(format!("{file} names the service '{}'", record.name));
                }
                if let Err(errors) = validate_service_record(record) {
                    failures.extend(errors.iter().map(|error| format!("{file}: {error}")));
                }
            }
        }
    }
    assert!(!records.is_empty(), "runx ships service records");
    assert_eq!(failures, Vec::<String>::new());
    Ok(())
}
