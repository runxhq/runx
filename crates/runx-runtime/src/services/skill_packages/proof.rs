use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use runx_contracts::{JsonValue, SkillChangeBundle, SkillChangeDecision};
use serde::Serialize;

use super::path::{canonical_directory, invalid_skill_change as invalid, package_file};
use super::snapshot::package_snapshot;
use super::staging::InlineCandidateStage;
use super::validation::run_candidate_cases;
use crate::{PackageTestReport, RuntimeError, TestProcesses, effects::RuntimeEffectRegistry};

/// Evidence for one bound candidate. Only a real assertion mismatch in the
/// baseline can establish a regression. The candidate runs the entire suite.
#[derive(Serialize)]
pub(crate) struct SkillProof {
    pub(crate) cases: Vec<String>,
    pub(crate) before: BTreeMap<String, &'static str>,
    pub(crate) after: BTreeMap<String, &'static str>,
    pub(crate) passed: &'static str,
    pub(crate) proven: bool,
    pub(crate) reason: Option<&'static str>,
    pub(crate) before_report: PackageTestReport,
    pub(crate) after_report: Option<PackageTestReport>,
}

fn test_path(path: &str) -> bool {
    path.strip_prefix("tests/").is_some_and(|name| {
        !name.contains('/') && (name.ends_with(".yaml") || name.ends_with(".yml"))
    })
}

fn test_material(path: &str) -> bool {
    path.starts_with("tests/") || path.starts_with("fixtures/")
}

fn stage(
    workspace: &Path,
    target: &Path,
    files: BTreeMap<String, String>,
    env: &BTreeMap<String, String>,
) -> Result<InlineCandidateStage, RuntimeError> {
    let files = files
        .into_iter()
        .map(|(path, contents)| {
            JsonValue::from_serialize(&serde_json::json!({ "path": path, "contents": contents }))
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| invalid(error.to_string()))?;
    InlineCandidateStage::prepare_beside(workspace, target, &files, env)
}

pub(crate) fn prove_skill_change(
    workspace: &Path,
    target_dir: &str,
    change: &SkillChangeBundle,
    env: &BTreeMap<String, String>,
    effects: &RuntimeEffectRegistry,
) -> Result<SkillProof, RuntimeError> {
    if change.decision != SkillChangeDecision::Write {
        return Err(invalid("proof needs a bound write"));
    }
    let workspace = canonical_directory(workspace, "skill workspace")?;
    let target = canonical_directory(&workspace.join(target_dir), "proof target")?;
    if super::path::display_repo_path(&workspace, &target) != target_dir
        || !target.starts_with(&workspace)
    {
        return Err(invalid("proof needs an exact workspace package path"));
    }
    let snapshot = package_snapshot(&target)?;
    if snapshot.digest.as_str() != change.base_digest.as_str() {
        return Err(invalid("the package changed after inspection"));
    }

    let mut baseline = BTreeMap::new();
    for file in snapshot.files {
        let path = super::path::display_relative(&file.relative);
        let text =
            String::from_utf8(file.contents).map_err(|_| invalid(format!("{path} is not text")))?;
        baseline.insert(path, text);
    }
    let mut candidate = baseline.clone();
    let mut selected = BTreeSet::new();
    let mut names = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for write in &change.writes {
        let path = package_file(target_dir, write.path.as_str())?;
        if !seen.insert(path.clone()) || (test_material(&path) && baseline.contains_key(&path)) {
            return Err(invalid(format!(
                "proof cannot replace existing test material or repeat a path: {path}"
            )));
        }
        if test_path(&path) {
            let case = runx_parser::parse_test_fixture(&write.contents)
                .map_err(|error| invalid(format!("{path}: {error}")))?;
            if !names.insert(case.name) {
                return Err(invalid(format!("new test cases repeat a name at {path}")));
            }
            selected.insert(PathBuf::from(&path));
        }
        if test_material(&path) {
            baseline.insert(path.clone(), write.contents.clone());
        }
        candidate.insert(path, write.contents.clone());
    }
    for delete in &change.deletes {
        let path = package_file(target_dir, delete.as_str())?;
        if !seen.insert(path.clone()) || test_material(&path) || candidate.remove(&path).is_none() {
            return Err(invalid(format!("proof cannot delete {path}")));
        }
    }
    if selected.is_empty() {
        return Err(invalid("a proven repair adds at least one new native test"));
    }

    let before_stage = stage(&workspace, &target, baseline, env)?;
    let (before_report, mismatches) = run_candidate_cases(
        &workspace,
        &before_stage.skill_dir,
        TestProcesses::Refuse,
        env,
        effects,
        Some(&selected),
    )?;
    let outcomes = |report: &PackageTestReport| {
        names
            .iter()
            .map(|name| {
                let mut cases = report.cases.iter().filter(|case| &case.name == name);
                let status = match (cases.next(), cases.next()) {
                    (Some(case), None) => case.status,
                    _ => "inconclusive",
                };
                (name.clone(), status)
            })
            .collect::<BTreeMap<_, _>>()
    };
    let before = outcomes(&before_report);
    let reason = if before.iter().any(|(name, status)| {
        *status != "passed" && !(*status == "failed" && mismatches.contains(name))
    }) {
        Some("a baseline case did not reach an assertion verdict")
    } else if mismatches.is_empty() {
        Some("none of its new cases fail on the old revision")
    } else {
        None
    };
    if let Some(reason) = reason {
        return Ok(SkillProof {
            cases: names.into_iter().collect(),
            before,
            after: BTreeMap::new(),
            passed: "not_run",
            proven: false,
            reason: Some(reason),
            before_report,
            after_report: None,
        });
    }
    let after_stage = stage(&workspace, &target, candidate, env)?;
    let (after_report, _) = run_candidate_cases(
        &workspace,
        &after_stage.skill_dir,
        TestProcesses::Refuse,
        env,
        effects,
        None,
    )?;
    let after = outcomes(&after_report);
    let reason = (after_report.status != "passed"
        || after.values().any(|status| *status != "passed"))
    .then_some("the fix doesn't pass its cases");
    Ok(SkillProof {
        cases: names.into_iter().collect(),
        before,
        after,
        passed: after_report.status,
        proven: reason.is_none(),
        reason,
        before_report,
        after_report: Some(after_report),
    })
}
