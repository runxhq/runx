//! Everything runx ships carries its own mark: every skill under `skills/` and
//! every connector under `connectors/` has a `mark.svg` beside its manifest,
//! and runx's one mark check accepts it, so each screen that draws one draws
//! its mark, never initials standing in for it.

use std::fs;
use std::path::{Path, PathBuf};

use runx_parser::mark::{MARK_FILE, validate_mark_svg};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Each directory under `root` holding `manifest`, at any depth.
fn holding(root: &Path, manifest: &str, found: &mut Vec<PathBuf>) -> Result<(), String> {
    for entry in fs::read_dir(root).map_err(|error| format!("{}: {error}", root.display()))? {
        let path = entry.map_err(|error| error.to_string())?.path();
        if path.is_dir() {
            if path.join(manifest).is_file() {
                found.push(path.clone());
            }
            holding(&path, manifest, found)?;
        }
    }
    Ok(())
}

#[test]
fn every_skill_and_connector_runx_ships_carries_its_own_mark() -> Result<(), String> {
    let repo = repo();
    let mut packages = Vec::new();
    holding(&repo.join("skills"), "SKILL.md", &mut packages)?;
    holding(&repo.join("connectors"), "connector.yaml", &mut packages)?;
    // A skill's fixtures and a connector's tools hold no package of their own.
    packages.retain(|path| {
        !path.components().any(|part| {
            matches!(
                part.as_os_str().to_str(),
                Some("fixtures" | "tools" | "tests")
            )
        })
    });
    packages.sort();
    let mut failures = Vec::new();
    for package in &packages {
        let at = package
            .strip_prefix(&repo)
            .unwrap_or(package)
            .display()
            .to_string();
        match fs::read(package.join(MARK_FILE)) {
            Err(_) => failures.push(format!("{at} ships no {MARK_FILE}")),
            Ok(mark) => {
                if let Err(reason) = validate_mark_svg(&mark) {
                    failures.push(format!("{at}/{MARK_FILE}: {reason}"));
                }
            }
        }
    }
    assert!(
        packages.len() > 90,
        "found only {} packages",
        packages.len()
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}
