use std::fs;

use runx_contracts::JsonValue;

use super::text_bundle_effect;
use runx_contracts::sha256_prefixed;

use crate::filesystem::{Expected, TextBundle, TextFileWrite};
use runx_contracts::Reach;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn an_edit_shows_each_file_it_changes_creates_and_deletes() -> TestResult {
    let workspace = tempfile::tempdir()?;
    let root = workspace.path();
    fs::write(root.join("kept.rs"), "one\ntwo\n")?;
    fs::write(root.join("gone.rs"), "gone\n")?;
    let effect = text_bundle_effect(
        "fs.apply_bundle",
        root,
        &TextBundle {
            writes: vec![
                TextFileWrite {
                    path: "kept.rs".to_owned(),
                    contents: "one\nthree\n".to_owned(),
                },
                TextFileWrite {
                    path: "new/made.rs".to_owned(),
                    contents: "made\n".to_owned(),
                },
            ],
            deletes: vec!["gone.rs".to_owned()],
            expected: [
                (
                    "kept.rs".to_owned(),
                    Expected::Digest(sha256_prefixed(b"one\ntwo\n")),
                ),
                (
                    "gone.rs".to_owned(),
                    Expected::Digest(sha256_prefixed(b"gone\n")),
                ),
            ]
            .into(),
        },
        Reach::Workspace,
    )?
    .ok_or("the bundle changes files")?;
    assert_eq!(effect.paths, ["kept.rs", "new/made.rs", "gone.rs"]);
    assert!(effect.argv.is_none());
    let files = effect
        .payload
        .as_object()
        .and_then(|payload| payload.get("files"))
        .and_then(JsonValue::as_array)
        .ok_or("the files changed")?;
    let file = |index: usize, field: &str| {
        files[index]
            .as_object()
            .and_then(|file| file.get(field))
            .and_then(JsonValue::as_str)
            .map(str::to_owned)
    };
    assert!(file(0, "diff").is_some_and(|diff| diff.contains("-two") && diff.contains("+three")));
    assert!(file(0, "before_digest").is_some() && file(0, "after_digest").is_some());
    assert!(
        file(1, "before_digest").is_none(),
        "a created file replaces nothing"
    );
    assert!(
        file(2, "after_digest").is_none(),
        "a deleted file becomes nothing"
    );
    assert_eq!(
        fs::read_to_string(root.join("kept.rs"))?,
        "one\ntwo\n",
        "describing an edit changes nothing"
    );

    let secret = text_bundle_effect(
        "fs.write",
        root,
        &TextBundle {
            writes: vec![TextFileWrite {
                path: ".env".to_owned(),
                contents: "TOKEN=1".to_owned(),
            }],
            deletes: Vec::new(),
            expected: Default::default(),
        },
        Reach::Workspace,
    );
    assert!(
        secret.is_err(),
        "an edit is admitted as applying it would be"
    );
    assert!(
        text_bundle_effect(
            "fs.apply_bundle",
            root,
            &TextBundle::default(),
            Reach::Workspace
        )?
        .is_none(),
        "an empty bundle changes nothing"
    );
    Ok(())
}

/// A file that would hold what it holds now is no part of the effect, and a
/// bundle that changes nothing has none, so the floor never asks the person
/// to approve it. A delete of a file that isn't there changes nothing too.
#[test]
fn a_bundle_that_changes_nothing_has_no_effect() -> TestResult {
    let workspace = tempfile::tempdir()?;
    let root = workspace.path();
    fs::write(root.join("same.md"), "told\n")?;
    fs::write(root.join("other.md"), "before\n")?;
    let unchanged = TextBundle {
        writes: vec![TextFileWrite {
            path: "same.md".to_owned(),
            contents: "told\n".to_owned(),
        }],
        deletes: Vec::new(),
        expected: Default::default(),
    };
    assert!(text_bundle_effect("fs.write", root, &unchanged, Reach::Workspace)?.is_none());

    let one_changes = TextBundle {
        writes: vec![
            TextFileWrite {
                path: "same.md".to_owned(),
                contents: "told\n".to_owned(),
            },
            TextFileWrite {
                path: "other.md".to_owned(),
                contents: "after\n".to_owned(),
            },
        ],
        deletes: Vec::new(),
        expected: [
            (
                "same.md".to_owned(),
                Expected::Digest(sha256_prefixed(b"told\n")),
            ),
            (
                "other.md".to_owned(),
                Expected::Digest(sha256_prefixed(b"before\n")),
            ),
        ]
        .into(),
    };
    let effect = text_bundle_effect("fs.apply_bundle", root, &one_changes, Reach::Workspace)?
        .ok_or("other.md changes")?;
    assert_eq!(effect.paths, ["other.md"]);
    Ok(())
}
