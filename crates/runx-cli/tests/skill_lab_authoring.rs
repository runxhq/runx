use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

#[test]
fn skill_lab_waits_for_agent_then_applies_one_validated_package() -> TestResult {
    let repo = crate::support::repo_root()?;
    let root = crate::support::isolated_target_temp_root("skill-lab-authoring")?;
    let target = root.join("digest-note");
    let receipts = root.join("receipts");

    let pending = command(&repo, &root)
        .args([
            "skill",
            "runx/skill-lab#build",
            "-i",
            "objective=Create a bounded digest-note skill using the native digest capability",
            "-i",
            "package_name=digest-note",
            "-i",
            "project_context=Keep the package declarative and useful to a cold operator",
            "-i",
            "target_dir=digest-note",
        ])
        .arg("--receipt-dir")
        .arg(&receipts)
        .output()?;
    assert_exit(&pending, 2)?;
    let pending_text = String::from_utf8(pending.stdout)?;
    let run_id = line_value(&pending_text, "run_id: ")?;

    assert!(pending_text.contains("status: needs_agent"));
    assert!(pending_text.contains("author"));
    assert!(pending_text.contains(&format!(
        "runx resume {run_id} - --receipt-dir {}",
        receipts.display()
    )));
    assert!(
        !target.exists(),
        "skill-lab wrote before authoring completed"
    );

    // The one turn the run asks for, the author, decides and writes.
    let answers = root.join("answers.json");
    let read = command(&repo, &root)
        .args(["history", run_id, "--json"])
        .output()?;
    let history = assert_json(&read, 0)?;
    let address = history["waiting"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|waited| {
            waited["request"]["kind"] == "turn"
                && waited["request"]["invocation"]["task"] == "skill-lab-author"
        })
        .and_then(|waited| waited["address"].as_str())
        .ok_or("the native run holds no author turn")?;
    let answer = serde_json::json!({
        "answers": { (address): authoring_answers()["author"].clone() }
    });
    fs::write(
        &answers,
        crate::support::bind_resume(&history, answer)?.to_string(),
    )?;
    let resumed = command(&repo, &root)
        .arg("resume")
        .arg(run_id)
        .arg(&answers)
        .arg("--receipt-dir")
        .arg(&receipts)
        .args(["--json", "--diagnostics"])
        .output()?;
    let completed = assert_json(&resumed, 0)?;

    assert_eq!(completed["status"], "sealed");
    assert_eq!(completed["outcome"], "completed");
    assert_eq!(completed["trace"]["workflow"], "skill-lab");
    // The target holds exactly the files the author wrote, as written.
    let mut written = package_files(&target, &target)?;
    written.sort();
    let mut expected = digest_note_files()
        .iter()
        .map(|(path, contents)| ((*path).to_owned(), (*contents).to_owned()))
        .collect::<Vec<_>>();
    expected.sort();
    assert_eq!(written, expected);
    assert!(package_modules(&target)?.is_empty());

    fs::remove_dir_all(root)?;
    Ok(())
}

/// Draft returns the proposed bytes to its caller without binding or writing them.
#[test]
fn a_draft_returns_its_changes_without_applying_them() -> TestResult {
    let repo = crate::support::repo_root()?;
    let root = crate::support::isolated_target_temp_root("skill-lab-draft")?;
    let target = root.join("digest-note");
    for (path, contents) in digest_note_files() {
        let path = target.join(path);
        fs::create_dir_all(path.parent().ok_or("fixture file parent")?)?;
        fs::write(path, contents)?;
    }
    let receipts = root.join("receipts");
    let pending = command(&repo, &root)
        .args([
            "skill",
            "runx/skill-lab#draft",
            "-i",
            "objective=Read the current price list",
            "-i",
            "target_dir=digest-note",
        ])
        .arg("--receipt-dir")
        .arg(&receipts)
        .output()?;
    assert_exit(&pending, 2)?;
    let pending_text = String::from_utf8(pending.stdout)?;
    let run_id = line_value(&pending_text, "run_id: ")?;
    let read = command(&repo, &root)
        .args(["history", run_id, "--json"])
        .output()?;
    let history = assert_json(&read, 0)?;
    let address = history["waiting"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|request| request["address"].as_str())
        .find(|address| address.ends_with("#select"))
        .ok_or("source selection must wait for an answer")?;
    let selection = serde_json::json!({ "answers": { (address): {
        "selection": {"basis": "The manifest records the method.", "methods": [], "paths": ["digest-note/run.yaml"]},
    } } });
    let answers = root.join("answers.json");
    fs::write(
        &answers,
        crate::support::bind_resume(&history, selection)?.to_string(),
    )?;
    let selected = command(&repo, &root)
        .arg("resume")
        .arg(run_id)
        .arg(&answers)
        .arg("--receipt-dir")
        .arg(&receipts)
        .output()?;
    assert_exit(&selected, 2)?;
    let read = command(&repo, &root)
        .args(["history", run_id, "--json"])
        .output()?;
    let draft = serde_json::json!({
        "decision": "write",
        "summary": "Read the current price list.",
        "edits": [],
        "writes": [{ "path": "digest-note/run.yaml", "contents": "minimum_runx: 0.12.0\n" }],
        "deletes": [],
        "regression": null,
    });
    fs::write(
        &answers,
        crate::support::bind_resume(
            &assert_json(&read, 0)?,
            serde_json::json!({ "answers": { "author": &draft } }),
        )?
        .to_string(),
    )?;
    let resumed = command(&repo, &root)
        .arg("resume")
        .arg(run_id)
        .arg(&answers)
        .arg("--receipt-dir")
        .arg(&receipts)
        .args(["--json", "--diagnostics"])
        .output()?;
    let completed = assert_json(&resumed, 0)?;
    assert_eq!(completed["outcome"], "completed");
    let change = &completed["result"]["change_draft"];
    assert_eq!(change["schema"], "runx.skill.change_draft.v1");
    for field in ["decision", "summary", "edits", "writes", "deletes"] {
        assert_eq!(change[field], draft[field]);
    }
    for (path, contents) in digest_note_files() {
        assert_eq!(fs::read_to_string(target.join(path))?, contents);
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn skill_lab_refuses_a_target_outside_the_workspace_without_writing() -> TestResult {
    let repo = crate::support::repo_root()?;
    let root = crate::support::isolated_target_temp_root("skill-lab-containment")?;
    let outside =
        std::env::temp_dir().join(format!("runx-skill-lab-outside-{}", std::process::id()));
    fs::remove_dir_all(&outside).ok();

    let output = command(&repo, &root)
        .args([
            "skill",
            "runx/skill-lab#build",
            "-i",
            "objective=Create a bounded skill",
            "-i",
        ])
        .arg(format!("target_dir={}", outside.display()))
        .arg("--json")
        .output()?;
    let output = assert_json(&output, 1)?;

    assert_eq!(output["outcome"], "failed");
    assert!(
        output["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("target_dir must stay inside the workspace"))
    );
    assert!(!outside.exists());

    fs::remove_dir_all(root)?;
    Ok(())
}

fn command(repo: &Path, runx_home: &Path) -> Command {
    let mut command = crate::support::unsigned_runx_command_at(repo);
    command.env("RUNX_HOME", runx_home.join("home"));
    // The bundled skill-lab materializes into this home, and what it
    // writes goes to the test's own project, never the repository.
    command.env("RUNX_CWD", runx_home);
    crate::support::isolate_project(&mut command);
    command
}

/// Every file under `dir`, by its path from `root`, with its contents.
fn package_files(root: &Path, dir: &Path) -> TestResult<Vec<(String, String)>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            files.extend(package_files(root, &path)?);
        } else {
            let relative = path
                .strip_prefix(root)?
                .to_string_lossy()
                .replace('\\', "/");
            files.push((relative, fs::read_to_string(&path)?));
        }
    }
    Ok(files)
}

fn package_modules(target: &Path) -> TestResult<Vec<PathBuf>> {
    Ok(fs::read_dir(target)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|value| value.to_str()) == Some("mjs"))
        .collect())
}

fn line_value<'a>(text: &'a str, prefix: &str) -> TestResult<&'a str> {
    text.lines()
        .find_map(|line| line.strip_prefix(prefix))
        .ok_or_else(|| format!("output is missing {prefix:?}").into())
}

fn assert_exit(output: &Output, expected: i32) -> TestResult {
    if output.status.code() != Some(expected) {
        return Err(format!(
            "expected exit {expected}, got {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(())
}

fn assert_json(output: &Output, expected: i32) -> TestResult<Value> {
    assert_exit(output, expected)?;
    serde_json::from_slice(&output.stdout).map_err(Into::into)
}

/// What the author answers: its decision and the package it writes, each
/// file named from the workspace root.
fn authoring_answers() -> Value {
    serde_json::json!({
        "author": {
            "change_draft": {
                "decision": "write",
                "summary": "Create one manual and one declarative native digest workflow.",
                "writes": digest_note_files()
                    .iter()
                    .map(|(path, contents)| {
                        serde_json::json!({ "path": format!("digest-note/{path}"), "contents": contents })
                    })
                    .collect::<Vec<_>>(),
                "deletes": []
            }
        }
    })
}

pub(crate) fn digest_note_manual() -> &'static str {
    r#"---
name: digest-note
description: Compute a stable SHA-256 digest for one operator-supplied note.
---

# Digest Note

Use this skill when an operator needs a stable identity for an exact note and
does not need storage, publication, or a provider action. The result can bind a
later comparison to the same text, but it does not prove who authored the note
or that anyone acted on it.

Supply the complete note as `note`. The workflow passes that value to Runx's
native `data.digest` capability using UTF-8 text encoding. Runx computes the
digest, seals the local execution receipt, and returns `digest_result` with the
algorithm and digest. No package JavaScript, network access, credentials, or
subprocess is involved.

An empty or missing note is not useful evidence; stop and ask for the exact
text. If a downstream operation needs to compare two values, route the sealed
value to the capability that owns that comparison instead of treating the
digest itself as authorization.

The terminal result proves only that Runx hashed the supplied bytes during this
run. It does not store the note, publish it, sign it for another party, or
claim an external effect.
"#
}

/// The digest-note package, by path: its manual, its `run.yaml`, the one test
/// that proves its method, and the eval its operator journey became.
pub(crate) fn digest_note_files() -> [(&'static str, &'static str); 4] {
    [
        ("SKILL.md", digest_note_manual()),
        ("run.yaml", DIGEST_NOTE_MANIFEST),
        ("tests/digest-note-ready.yaml", DIGEST_NOTE_TEST),
        ("evals/evals.json", DIGEST_NOTE_EVALS),
    ]
}

const DIGEST_NOTE_MANIFEST: &str = r#"version: "0.1.0"
minimum_runx: 0.12.0

catalog:
  visibility: public

methods:
  digest:
    inputs:
      note:
        type: string
        description: Exact UTF-8 note to digest.
    result_from:
      - digest
    steps:
      - id: digest
        tool: data.digest
        inputs:
          value: $input.note
          encoding: utf8_text
"#;

const DIGEST_NOTE_TEST: &str = r#"name: digest-note-ready
method: digest
inputs:
  note: one bounded note
expect:
  status: sealed
  receipt:
    schema: runx.receipt.v1
"#;

const DIGEST_NOTE_EVALS: &str = r#"{
  "skill_name": "digest-note",
  "evals": [
    {
      "id": 1,
      "prompt": "Digest this exact note into one reusable content identity.",
      "expected_output": "Hash the supplied note once and return its canonical digest in a sealed receipt.",
      "files": []
    }
  ]
}
"#;
