//! Every service record runx ships, `services/<name>.yaml`, parses, checks,
//! and is named for its file.

use std::fs;
use std::path::{Path, PathBuf};

use runx_parser::service::{
    check_connector_against_service, parse_service_record, validate_service_record,
};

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

/// Each directory under `root` holding a `connector.yaml`, at any depth.
fn connectors(root: &Path, found: &mut Vec<PathBuf>) -> Result<(), String> {
    for entry in fs::read_dir(root).map_err(|error| format!("{}: {error}", root.display()))? {
        let path = entry.map_err(|error| error.to_string())?.path();
        if path.is_dir() && !path.ends_with("tools") {
            if path.join("connector.yaml").is_file() {
                found.push(path.clone());
            }
            connectors(&path, found)?;
        }
    }
    Ok(())
}

#[test]
fn every_connector_with_a_record_names_it_and_states_only_its_facts() -> Result<(), String> {
    let root = services().join("../connectors");
    let mut found = Vec::new();
    connectors(&root, &mut found)?;
    found.sort();
    let mut failures = Vec::new();
    let mut checked = 0;
    for directory in &found {
        let at = directory
            .strip_prefix(&root)
            .unwrap_or(directory)
            .display()
            .to_string();
        let source = fs::read_to_string(directory.join("connector.yaml"))
            .map_err(|error| format!("{at}: {error}"))?;
        let manifest = runx_parser::parse_connector_manifest(&source)
            .map_err(|error| format!("{at}: {error}"))?;
        let namespace = manifest
            .name
            .as_str()
            .split('/')
            .next()
            .unwrap_or_default()
            .to_owned();
        let record_path = services().join(format!("{namespace}.yaml"));
        let Some(service) = &manifest.service else {
            if record_path.is_file() {
                failures.push(format!(
                    "{at} names no service, though services/{namespace}.yaml is its"
                ));
            }
            continue;
        };
        let record = fs::read_to_string(services().join(format!("{service}.yaml")))
            .map_err(|error| format!("{at}: services/{service}.yaml: {error}"))?;
        let record = parse_service_record(&record).map_err(|error| format!("{at}: {error}"))?;
        if let Err(errors) = check_connector_against_service(&manifest, &record) {
            failures.extend(errors.iter().map(|error| format!("{at}: {error}")));
        }
        checked += 1;
    }
    assert!(checked > 0, "runx ships connectors with service records");
    assert_eq!(failures, Vec::<String>::new());
    Ok(())
}

#[test]
fn the_check_catches_each_fact_a_connector_gets_wrong() -> Result<(), String> {
    let read = |path: PathBuf| {
        fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))
    };
    let source = read(services().join("../connectors/github/connector.yaml"))?;
    let record = parse_service_record(&read(services().join("github.yaml"))?)
        .map_err(|error| error.to_string())?;
    let check = |source: &str| {
        let manifest =
            runx_parser::parse_connector_manifest(source).map_err(|error| error.to_string())?;
        Ok::<_, String>(
            check_connector_against_service(&manifest, &record)
                .err()
                .unwrap_or_default(),
        )
    };
    assert_eq!(check(&source)?, Vec::new());
    for (right, wrong) in [
        // A method the operation doesn't take.
        (
            "calls: issues.update\n            http_method: PATCH",
            "calls: issues.update\n            http_method: PUT",
        ),
        // A path the operation isn't on.
        (
            "\"/issues/\", {\"$argument\": \"/number\"}]}",
            "\"/issue/\", {\"$argument\": \"/number\"}]}",
        ),
        // A call the record doesn't have.
        ("calls: issues.get\n", "calls: issues.fetch\n"),
        // A host the record's APIs don't serve.
        (
            "audience: [api.github.com, github.com]",
            "audience: [api.github.com, gist.github.com]",
        ),
        // Hosts that take in the record's and others beside.
        (
            "audience: [api.github.com, github.com]",
            "audience: [\"*.github.com\", github.com]",
        ),
    ] {
        assert!(source.contains(right), "GitHub's manifest holds {right:?}");
        let broken = source.replacen(right, wrong, 1);
        assert!(!check(&broken)?.is_empty(), "{wrong:?} passed the check");
    }
    Ok(())
}
