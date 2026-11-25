use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use runx_contracts::test_fixture::TestHost;
use runx_contracts::{
    SkillAuthoringContext, SkillChangeDecision, SkillChangeDraft, SkillFileChanges, SkillFileWrite,
    SkillReproduction, SkillTestWrite,
};

use super::path::{invalid_skill_change as invalid, normalize_package_file, package_file};
use super::snapshot::package_snapshot;
use crate::RuntimeError;

/// Materialize a draft against its inspected base, before binding. The
/// model supplies edits and test values; native code supplies unchanged bytes.
pub(crate) fn materialize_skill_draft(
    workspace: &Path,
    context: &SkillAuthoringContext,
    mut draft: SkillChangeDraft,
    reproduction: Option<(&SkillReproduction, &TestHost)>,
) -> Result<SkillChangeDraft, RuntimeError> {
    let adds_regression = draft.regression.is_some();
    bind_regression(context.target_dir.as_deref(), &mut draft, reproduction)?;
    if draft.edits.is_empty() && draft.tests.is_empty() {
        return Ok(draft);
    }
    if draft.decision != SkillChangeDecision::Write {
        return Err(invalid("only a write decision can edit files or add tests"));
    }
    let target = context
        .target_dir
        .as_deref()
        .ok_or_else(|| invalid("inspect a target package before drafting its files"))?;
    let mut source = BTreeMap::new();
    if !draft.edits.is_empty() || adds_regression {
        let snapshot = package_snapshot(&workspace.join(target))?;
        if snapshot.digest != context.base_digest {
            return Err(invalid(
                "the package changed since it was inspected; inspect and author again",
            ));
        }
        let wanted = draft
            .edits
            .iter()
            .map(|edit| package_file(target, edit.path.as_str()))
            .collect::<Result<BTreeSet<_>, _>>()?;
        let regression_path = if adds_regression {
            draft
                .tests
                .last()
                .map(|test| package_file(target, test.path.as_str()))
                .transpose()?
        } else {
            None
        };
        for file in snapshot.files {
            let path = super::path::display_relative(&file.relative);
            if regression_path.as_deref() == Some(&path) {
                return Err(invalid(format!("the regression would overwrite {path}")));
            }
            if wanted.contains(&path) {
                source.insert(
                    path.clone(),
                    String::from_utf8(file.contents)
                        .map_err(|_| invalid(format!("{path} is not text")))?,
                );
            }
        }
    }
    let expanded = materialize_changes(
        target,
        &source,
        SkillFileChanges {
            writes: draft.writes,
            deletes: draft.deletes,
            edits: draft.edits,
            tests: draft.tests,
        },
    )?;
    draft.writes = expanded.writes;
    draft.deletes = expanded.deletes;
    draft.edits = Vec::new();
    draft.tests = Vec::new();
    Ok(draft)
}

/// Bind the unchanged input independently of what the author observed or
/// proposed. The new case goes through the normal test parser and replay.
pub(super) fn bind_regression(
    target: Option<&str>,
    draft: &mut SkillChangeDraft,
    reproduction: Option<(&SkillReproduction, &TestHost)>,
) -> Result<(), RuntimeError> {
    use runx_contracts::test_fixture::{TestExpectation, TestExpectedStatus, TestJsonExpectation};

    let Some(regression) = draft.regression.take() else {
        if reproduction.is_some() && draft.decision == SkillChangeDecision::Write {
            return Err(invalid(
                "a repair with a reproduction must propose its regression",
            ));
        }
        return Ok(());
    };
    let (reproduction, host) = reproduction
        .ok_or_else(|| invalid("a regression needs caller-supplied reproduction inputs"))?;
    let target = target.ok_or_else(|| invalid("a regression needs an inspected package"))?;
    let name = regression.name.as_str();
    if !name
        .bytes()
        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Err(invalid(
            "a regression name uses lowercase letters, digits and hyphens",
        ));
    }
    let path = format!("tests/{name}.yaml");
    let path = if target == "." {
        path
    } else {
        format!("{target}/{path}")
    };
    draft.tests.push(SkillTestWrite {
        path: path.into(),
        case: runx_contracts::test_fixture::TestFixture {
            name: regression.name.to_string(),
            method: Some(reproduction.method.to_string()),
            starts_loop: false,
            inputs: reproduction.inputs.clone(),
            expect: TestExpectation {
                status: Some(TestExpectedStatus::Sealed),
                output: Some(TestJsonExpectation::Exact {
                    at: Some(regression.at),
                    exact: regression.exact,
                }),
                ..Default::default()
            },
            package: None,
            workspace: None,
            env: BTreeMap::new(),
            setup: Default::default(),
            host: host.clone(),
            providers: Default::default(),
        },
    });
    Ok(())
}

/// Expand the same changes for binding and native candidate replay. Paths
/// are workspace-relative for authoring, package-relative for validation.
pub(super) fn materialize_changes(
    target: &str,
    source: &BTreeMap<String, String>,
    changes: SkillFileChanges,
) -> Result<SkillFileChanges, RuntimeError> {
    let relative = |path: &str| {
        if target.is_empty() {
            normalize_package_file(path.to_owned())
        } else {
            package_file(target, path)
        }
    };
    let mut seen = BTreeSet::new();
    for path in changes
        .writes
        .iter()
        .map(|write| write.path.as_str())
        .chain(changes.edits.iter().map(|edit| edit.path.as_str()))
        .chain(changes.tests.iter().map(|test| test.path.as_str()))
        .chain(changes.deletes.iter().map(|path| path.as_str()))
    {
        if !seen.insert(relative(path)?) {
            return Err(invalid(format!("the change names {path} more than once")));
        }
    }
    let mut writes = changes.writes;
    for edit in changes.edits {
        let path = relative(edit.path.as_str())?;
        let original = source
            .get(&path)
            .ok_or_else(|| invalid(format!("the package holds no text file {path}")))?;
        let (contents, _) = crate::filesystem::edit_text(edit.path.as_str(), original, &edit.edits)
            .map_err(invalid)?;
        writes.push(SkillFileWrite {
            path: edit.path,
            contents,
        });
    }
    for test in changes.tests {
        let path = relative(test.path.as_str())?;
        if !path.starts_with("tests/") || !(path.ends_with(".yaml") || path.ends_with(".yml")) {
            return Err(invalid(format!(
                "{path} is not a native tests/<name>.yaml case"
            )));
        }
        let contents = runx_parser::write_yaml_document(&test.case)
            .map_err(|error| invalid(format!("{path}: {error}")))?;
        runx_parser::parse_test_fixture(&contents)
            .map_err(|error| invalid(format!("{path}: {error}")))?;
        writes.push(SkillFileWrite {
            path: test.path,
            contents,
        });
    }
    Ok(SkillFileChanges {
        writes,
        deletes: changes.deletes,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use runx_contracts::{
        JsonValue, SkillAuthoringMode, SkillChangeDraftSchema, SkillFileEdit, SkillTestWrite,
        TextReplacement,
    };

    #[test]
    fn edits_and_structured_cases_use_the_same_native_candidate()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let target = temp.path().join("skills/demo");
        std::fs::create_dir_all(&target)?;
        std::fs::write(
            target.join("SKILL.md"),
            "---\nname: demo\ndescription: Digest the exact text supplied by the caller.\n---\n# Demo\n\nDigest the caller's text without replacing it.\n",
        )?;
        let original = "minimum_runx: 0.12.0\nmethods:\n  digest:\n    inputs:\n      value: {type: string}\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs: {value: constant, encoding: utf8_text}\n";
        std::fs::write(target.join("run.yaml"), original)?;
        let effects = crate::RuntimeEffectRegistry::default();
        let context = super::super::inspect_skill_workspace(
            temp.path(),
            Some("skills/demo"),
            &std::collections::BTreeMap::from([(
                crate::paths::RUNX_HOME_ENV.to_owned(),
                temp.path().join(".home").display().to_string(),
            )]),
            &effects,
        )?;
        let text = "quotes \"' and \\d+\nsecond line";
        let case = serde_json::from_value(serde_json::json!({
            "name": "supplied-text",
            "method": "digest",
            "inputs": {"value": text},
            "expect": {"status": "sealed", "output": {
                "at": "/digest_result/digest",
                "exact": runx_contracts::digest::sha256_prefixed(text.as_bytes())
            }}
        }))?;
        let test = SkillTestWrite {
            path: "tests/supplied-text.yaml".into(),
            case,
        };
        let edits = vec![SkillFileEdit {
            path: "run.yaml".into(),
            edits: vec![runx_contracts::TextEdit::Replace(TextReplacement {
                line: std::num::NonZeroU64::new(9),
                old: "value: constant".to_owned(),
                new: "value: $input.value".to_owned(),
                replace_all: false,
            })],
        }];
        let env = BTreeMap::new();
        let validate = |change: &SkillFileChanges| {
            super::super::validate_skill_change(temp.path(), "skills/demo", change, &env, &effects)
        };
        let before = validate(&SkillFileChanges {
            tests: vec![test.clone()],
            ..Default::default()
        })?;
        assert_eq!(
            before.test.get("status").and_then(JsonValue::as_str),
            Some("failed"),
            "{before:?}"
        );
        let after = validate(&SkillFileChanges {
            edits: edits.clone(),
            tests: vec![test.clone()],
            ..Default::default()
        })?;
        assert_eq!(
            after.test.get("status").and_then(JsonValue::as_str),
            Some("passed"),
            "{after:?}"
        );
        assert_eq!(
            std::fs::read_to_string(target.join("run.yaml"))?,
            original,
            "validation never writes the live package"
        );
        let draft = SkillChangeDraft {
            schema: SkillChangeDraftSchema::V1,
            decision: SkillChangeDecision::Write,
            summary: "Digest the caller's text.".into(),
            writes: Vec::new(),
            deletes: Vec::new(),
            edits: edits
                .into_iter()
                .map(|mut edit| {
                    edit.path = format!("skills/demo/{}", edit.path).into();
                    edit
                })
                .collect(),
            regression: None,
            tests: vec![SkillTestWrite {
                path: "skills/demo/tests/supplied-text.yaml".into(),
                ..test
            }],
        };
        let validated_draft = super::super::validate_skill_draft(
            temp.path(),
            "skills/demo",
            &draft,
            &env,
            &effects,
            None,
        )?;
        assert_eq!(
            validated_draft
                .test
                .get("status")
                .and_then(JsonValue::as_str),
            Some("passed")
        );
        let expanded = materialize_skill_draft(temp.path(), &context, draft.clone(), None)?;
        let bundle =
            super::super::bind_skill_change(&context, SkillAuthoringMode::Improve, expanded)?;
        let rendered = bundle
            .writes
            .iter()
            .find(|write| write.path.as_str() == "skills/demo/tests/supplied-text.yaml")
            .ok_or("native case was not rendered")?;
        let rendered = &rendered.contents;
        assert_eq!(
            runx_parser::parse_test_fixture(rendered)?
                .inputs
                .get("value"),
            Some(&JsonValue::String(text.to_owned()))
        );
        let mut recorded = draft.clone();
        let test = recorded.tests.pop().ok_or("the native case")?.case;
        let reproduction = SkillReproduction {
            method: "digest".into(),
            inputs: test.inputs.clone(),
        };
        recorded.regression = Some(runx_contracts::SkillRegression {
            name: "supplied-text".into(),
            at: "/digest_result/digest".to_owned(),
            exact: JsonValue::String(runx_contracts::digest::sha256_prefixed(text.as_bytes())),
        });
        assert_eq!(
            materialize_skill_draft(
                temp.path(),
                &context,
                recorded.clone(),
                Some((&reproduction, &TestHost::default()))
            )?
            .writes,
            bundle.writes,
            "the recorded input is carried byte for byte without an authored copy"
        );
        assert!(materialize_skill_draft(temp.path(), &context, recorded, None).is_err());
        let mut invalid = draft.clone();
        invalid.tests[0].case.name.clear();
        assert!(materialize_skill_draft(temp.path(), &context, invalid, None).is_err());
        std::fs::write(
            target.join("run.yaml"),
            format!("{original}\n# concurrent change\n"),
        )?;
        assert!(
            materialize_skill_draft(temp.path(), &context, draft, None).is_err(),
            "edits never bind to a newer base"
        );
        Ok(())
    }
}
