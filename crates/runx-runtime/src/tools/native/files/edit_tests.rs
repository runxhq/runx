#![allow(clippy::expect_used)]

use std::fs;

use super::capability::{FileApplyBundleInput, FileEditInput, FileWriteInput};
use super::test_support::{TestResult, digest, invoke, invoke_with};
use super::{apply_files, edit, write};
use runx_contracts::Reach;

#[test]
fn line_edits_require_the_exact_read_base() -> TestResult {
    let workspace = tempfile::tempdir()?;
    let root = workspace.path();
    let original = "α\r\nconst pattern = /\\d+/;\r\nω";
    fs::write(root.join("code.mjs"), original)?;
    let change = |expected: Option<serde_json::Value>| {
        let mut input = serde_json::json!({"path":"code.mjs", "edits":[
            {"start_line":2,"line_count":1,"new":"const pattern = /[0-9]+/;\r\n"}
        ]});
        if let Some(expected) = expected {
            input["expected_digest"] = expected;
        }
        invoke::<FileEditInput, _>(root, input, Reach::Workspace, edit)
    };
    assert!(
        change(None)
            .err()
            .unwrap_or_default()
            .contains("expected_digest")
    );
    assert!(
        change(Some(serde_json::json!(digest("stale"))))
            .err()
            .unwrap_or_default()
            .contains("changed since")
    );
    assert_eq!(fs::read_to_string(root.join("code.mjs"))?, original);
    let applied = change(Some(serde_json::json!(digest(original))))?;
    assert_eq!(applied.before_digest, digest(original));
    assert_eq!(
        fs::read_to_string(root.join("code.mjs"))?,
        "α\r\nconst pattern = /[0-9]+/;\r\nω"
    );
    Ok(())
}

#[test]
fn an_edit_replaces_exact_text_once_or_everywhere_and_says_why_it_cannot() -> TestResult {
    let workspace = tempfile::tempdir()?;
    let root = workspace.path();
    fs::write(root.join("lib.rs"), "fn one() {}\nfn two() {}\n")?;
    let edited = invoke::<FileEditInput, _>(
        root,
        serde_json::json!({"path": "lib.rs", "edits": [{"old": "fn one", "new": "fn first"}]}),
        Reach::Workspace,
        edit,
    )?;
    assert_eq!(edited.replacements.get(), 1);
    assert_eq!(edited.before_digest, digest("fn one() {}\nfn two() {}\n"));
    assert_eq!(
        fs::read_to_string(root.join("lib.rs"))?,
        "fn first() {}\nfn two() {}\n"
    );
    assert_eq!(
        edited.content_digest,
        digest("fn first() {}\nfn two() {}\n")
    );

    let refused = |edits: serde_json::Value| {
        invoke::<FileEditInput, _>(
            root,
            serde_json::json!({"path": "lib.rs", "edits": edits}),
            Reach::Workspace,
            edit,
        )
        .err()
        .unwrap_or_default()
    };
    assert!(refused(serde_json::json!([{"old": "fn () {}", "new": "x"}])).contains("is not in"));
    assert!(refused(serde_json::json!([{"old": "() {}", "new": "()"}])).contains("occurs 2 times"));
    assert!(refused(serde_json::json!([{"old": "fn", "new": "fn"}])).contains("changes nothing"));
    assert!(refused(serde_json::json!([])).contains("at least one"));
    assert_eq!(
        fs::read_to_string(root.join("lib.rs"))?,
        "fn first() {}\nfn two() {}\n",
        "a refused edit changes nothing"
    );

    let all = invoke::<FileEditInput, _>(
        root,
        serde_json::json!({"path": "lib.rs", "edits": [{"old": "() {}", "new": "() -> u8 { 0 }", "replace_all": true}]}),
        Reach::Workspace,
        edit,
    )?;
    assert_eq!(all.replacements.get(), 2);
    assert!(
        invoke::<FileEditInput, _>(
            root,
            serde_json::json!({"path": "missing.rs", "edits": [{"old": "a", "new": "b"}]}),
            Reach::Workspace,
            edit,
        )
        .is_err(),
        "an edit changes a file that exists"
    );
    Ok(())
}

/// An edit holds its file whole, as much of one as the operator's
/// `max.edit_mb` allows: a file past it is refused saying so, and edited once
/// it's raised.
#[test]
fn an_edit_holds_as_much_of_a_file_as_the_operator_allows() -> TestResult {
    let workspace = tempfile::tempdir()?;
    let root = workspace.path();
    let text = format!("start\n{}", "x".repeat(1024 * 1024));
    fs::write(root.join("big.txt"), &text)?;
    let change = |most: &str| {
        invoke_with::<FileEditInput, _>(
            root,
            &[("RUNX_MAX_EDIT_MB", most)],
            serde_json::json!({"path": "big.txt", "edits": [{"old": "start", "new": "begin"}]}),
            Reach::Workspace,
            edit,
        )
    };
    let refused = change("1").err().unwrap_or_default();
    assert!(refused.contains("max.edit_mb"), "{refused}");
    assert_eq!(fs::read_to_string(root.join("big.txt"))?, text);
    change("2")?;
    assert!(fs::read_to_string(root.join("big.txt"))?.starts_with("begin\n"));
    Ok(())
}

#[test]
fn an_agents_write_names_what_it_replaces_and_a_stale_one_is_refused() -> TestResult {
    let workspace = tempfile::tempdir()?;
    let root = workspace.path();
    fs::write(root.join("notes.md"), "read\n")?;
    let write_with = |extra: serde_json::Value, reach| {
        let mut inputs = serde_json::json!({"path": "notes.md", "contents": "next\n"});
        if let (Some(inputs), Some(extra)) = (inputs.as_object_mut(), extra.as_object()) {
            inputs.extend(extra.clone());
        }
        invoke::<FileWriteInput, _>(root, inputs, reach, write)
    };

    let unnamed = write_with(serde_json::json!({}), Reach::Workspace)
        .err()
        .unwrap_or_default();
    // A change that names no digest is told so, and what to name.
    assert!(
        unnamed.contains("names no expected_digest") && unnamed.contains("content_digest"),
        "{unnamed}"
    );
    let stale = write_with(
        serde_json::json!({"expected_digest": digest("other\n")}),
        Reach::Workspace,
    )
    .err()
    .unwrap_or_default();
    assert!(stale.contains("changed since it was read"), "{stale}");
    let created = write_with(serde_json::json!({"create": true}), Reach::Workspace)
        .err()
        .unwrap_or_default();
    assert!(created.contains("exists"), "{created}");
    // An operator's write is bound the same: one that names nothing is a new
    // file's, and never overwrites one blind. Changed 11 November: an
    // operator's write named nothing and overwrote it.
    let blind = write_with(serde_json::json!({}), Reach::Inputs)
        .err()
        .unwrap_or_default();
    assert!(blind.contains("names no expected_digest"), "{blind}");
    assert_eq!(fs::read_to_string(root.join("notes.md"))?, "read\n");

    write_with(
        serde_json::json!({"expected_digest": digest("read\n")}),
        Reach::Workspace,
    )?;
    assert_eq!(fs::read_to_string(root.join("notes.md"))?, "next\n");

    let fresh = invoke::<FileWriteInput, _>(
        root,
        serde_json::json!({"path": "fresh.md", "contents": "new\n", "create": true}),
        Reach::Workspace,
        write,
    );
    assert!(fresh.is_ok(), "{fresh:?}");
    Ok(())
}

#[test]
fn a_bundle_binds_its_writes_and_deletes() -> TestResult {
    let workspace = tempfile::tempdir()?;
    let root = workspace.path();
    fs::write(root.join("keep.md"), "keep\n")?;
    fs::write(root.join("gone.md"), "gone\n")?;
    let unbound_delete = invoke::<FileApplyBundleInput, _>(
        root,
        serde_json::json!({"deletes": ["gone.md"]}),
        Reach::Workspace,
        apply_files,
    );
    assert!(unbound_delete.is_err());
    let applied = invoke::<FileApplyBundleInput, _>(
        root,
        serde_json::json!({
            "writes": [{"path": "keep.md", "contents": "kept\n", "expected_digest": digest("keep\n")}],
            "deletes": [{"path": "gone.md", "expected_digest": digest("gone\n")}],
        }),
        Reach::Workspace,
        apply_files,
    );
    assert!(applied.is_ok(), "{applied:?}");
    assert!(!root.join("gone.md").exists());
    assert_eq!(fs::read_to_string(root.join("keep.md"))?, "kept\n");
    Ok(())
}

#[test]
fn every_change_returns_the_diff_it_made() -> TestResult {
    let workspace = tempfile::tempdir()?;
    let root = workspace.path();
    fs::write(root.join("lib.rs"), "fn one() {}\n")?;
    let edited = invoke::<FileEditInput, _>(
        root,
        serde_json::json!({"path": "lib.rs", "edits": [{"old": "one", "new": "first"}]}),
        Reach::Workspace,
        edit,
    )?;
    assert_eq!(
        edited.diff,
        "--- lib.rs\n+++ lib.rs\n@@ -1 +1 @@\n-fn one() {}\n+fn first() {}\n"
    );

    let created = invoke::<FileWriteInput, _>(
        root,
        serde_json::json!({"path": "new.md", "contents": "hello\n", "create": true}),
        Reach::Workspace,
        write,
    )?;
    assert!(
        created.diff.starts_with("--- new.md\n+++ new.md\n") && created.diff.ends_with("+hello\n"),
        "{}",
        created.diff
    );

    let bundle = invoke::<FileApplyBundleInput, _>(
        root,
        serde_json::json!({
            "writes": [{"path": "new.md", "contents": "hello there\n", "expected_digest": digest("hello\n")}],
            "deletes": [{"path": "lib.rs", "expected_digest": digest("fn first() {}\n")}],
        }),
        Reach::Workspace,
        apply_files,
    )?;
    let [write] = bundle.writes.as_slice() else {
        return Err("the bundle wrote one file".into());
    };
    assert_eq!(
        write.diff,
        "--- new.md\n+++ new.md\n@@ -1 +1 @@\n-hello\n+hello there\n"
    );
    let [delete] = bundle.deletes.as_slice() else {
        return Err("the bundle deleted one file".into());
    };
    assert!(
        delete.diff.starts_with("--- lib.rs\n+++ lib.rs\n")
            && delete.diff.ends_with("-fn first() {}\n"),
        "{}",
        delete.diff
    );
    Ok(())
}
