#![allow(clippy::expect_used)]

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use runx_contracts::{JsonNumber, JsonObject, JsonValue};

use super::super::capability::{FileListInput, FileSearchInput};
use super::{list, search};
use crate::RuntimeEffectRegistry;
use crate::credentials::CredentialDelivery;
use crate::paths::RUNX_CWD_ENV;
use crate::tools::native::{NativeInvocation, fixture_input};
use runx_contracts::Reach;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// A project with an ignore file, a protected directory, a secret, a nested
/// worktree and a binary file.
fn project() -> TestResult<tempfile::TempDir> {
    let workspace = tempfile::tempdir()?;
    let root = workspace.path();
    fs::create_dir_all(root.join("src/deep/deeper"))?;
    fs::create_dir_all(root.join("build"))?;
    fs::create_dir_all(root.join(".git"))?;
    fs::create_dir_all(root.join(".runx"))?;
    fs::create_dir_all(root.join(".worktrees/feature/src"))?;
    fs::write(root.join(".gitignore"), "build/\n")?;
    fs::write(root.join("src/main.rs"), "fn main() {\n    run();\n}\n")?;
    fs::write(root.join("src/deep/deeper/notes.md"), "run the tests\n")?;
    fs::write(root.join("build/out.txt"), "run output\n")?;
    fs::write(root.join(".git/config"), "run = secret\n")?;
    fs::write(root.join(".runx/state"), "run state\n")?;
    fs::write(root.join(".env"), "RUN_TOKEN=1\n")?;
    fs::write(root.join(".worktrees/feature/.git"), "gitdir: ../../.git\n")?;
    fs::write(root.join(".worktrees/feature/src/main.rs"), "fn run() {}\n")?;
    fs::write(root.join("logo.bin"), b"run\0\x01\x02")?;
    Ok(workspace)
}

fn invoke<I, O>(
    workspace: &Path,
    inputs: JsonObject,
    reach: Reach,
    handler: fn(&NativeInvocation<'_, I>) -> Result<O, crate::RuntimeError>,
) -> TestResult<JsonObject>
where
    I: crate::CapabilityInput,
    O: serde::Serialize,
{
    let env = BTreeMap::from([(
        RUNX_CWD_ENV.to_owned(),
        workspace.to_string_lossy().into_owned(),
    )]);
    let inputs = fixture_input::<I>(inputs)?;
    let delivery = CredentialDelivery::none();
    let effects = RuntimeEffectRegistry::default();
    let output = handler(&NativeInvocation {
        inputs: &inputs,
        observed_at: "2026-01-01T00:00:00Z",
        env: &env,
        skill_directory: workspace,
        credential_delivery: &delivery,
        local_artifacts: crate::tools::native::fixture_local_artifacts(),
        effects: &effects,
        reach,
        input_paths: &crate::services::InputPaths::default(),
        call: None,
    })?;
    let value: JsonValue = serde_json::from_value(serde_json::to_value(output)?)?;
    Ok(value.as_object().ok_or("an object output")?.clone())
}

fn paths(output: &JsonObject, list: &str, field: &str) -> Vec<String> {
    output
        .get(list)
        .and_then(JsonValue::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    item.as_object()
                        .and_then(|item| item.get(field))
                        .and_then(JsonValue::as_str)
                })
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn number(value: u64) -> JsonValue {
    JsonValue::Number(JsonNumber::U64(value))
}

#[test]
fn a_listing_honours_ignore_files_and_skips_protected_directories_and_worktrees() -> TestResult {
    let workspace = project()?;
    let output = invoke::<FileListInput, _>(
        workspace.path(),
        JsonObject::from([("depth".to_owned(), number(16))]),
        Reach::Inputs,
        list,
    )?;
    let listed = paths(&output, "entries", "path");
    assert!(listed.contains(&"src/main.rs".to_owned()));
    assert!(listed.contains(&"src/deep/deeper/notes.md".to_owned()));
    assert!(listed.contains(&".gitignore".to_owned()));
    for absent in [
        "build",
        "build/out.txt",
        ".git",
        ".runx",
        ".worktrees/feature",
    ] {
        assert!(
            !listed.contains(&absent.to_owned()),
            "{absent} is not listed"
        );
    }
    assert!(!listed.contains(&".env".to_owned()));
    let bounded = invoke::<FileListInput, _>(
        workspace.path(),
        JsonObject::from([("depth".to_owned(), number(16))]),
        Reach::Workspace,
        list,
    )?;
    assert!(!paths(&bounded, "entries", "path").contains(&".env".to_owned()));
    Ok(())
}

#[test]
fn a_listing_is_bounded_by_depth_and_count() -> TestResult {
    let workspace = project()?;
    let shallow = invoke::<FileListInput, _>(
        workspace.path(),
        JsonObject::from([("depth".to_owned(), number(1))]),
        Reach::Inputs,
        list,
    )?;
    let listed = paths(&shallow, "entries", "path");
    assert!(listed.contains(&"src".to_owned()));
    assert!(!listed.contains(&"src/main.rs".to_owned()));
    let capped = invoke::<FileListInput, _>(
        workspace.path(),
        JsonObject::from([
            ("depth".to_owned(), number(16)),
            ("max_entries".to_owned(), number(2)),
        ]),
        Reach::Inputs,
        list,
    )?;
    assert_eq!(paths(&capped, "entries", "path").len(), 2);
    assert_eq!(capped.get("truncated"), Some(&JsonValue::Bool(true)));
    Ok(())
}

#[test]
fn a_listing_taken_page_by_page_after_its_last_entry_lists_everything_once_in_order() -> TestResult
{
    let workspace = project()?;
    let root = workspace.path();
    // `a-z` sorts before `a/…` as text, and after it as a path.
    fs::create_dir_all(root.join("a/b"))?;
    for file in ["a/b/one.md", "a/two.md", "a-z.md", "a/b/three.txt", "zz.md"] {
        fs::write(root.join(file), "x\n")?;
    }
    let listing = |max: u64, glob: Option<&str>, after: Option<&str>| {
        let mut inputs = JsonObject::from([
            ("depth".to_owned(), number(16)),
            ("max_entries".to_owned(), number(max)),
        ]);
        if let Some(glob) = glob {
            inputs.insert("glob".to_owned(), JsonValue::String(glob.to_owned()));
        }
        if let Some(after) = after {
            inputs.insert("after".to_owned(), JsonValue::String(after.to_owned()));
        }
        invoke::<FileListInput, _>(root, inputs, Reach::Inputs, list)
    };
    for glob in [None, Some("**/*.md")] {
        let whole = paths(&listing(5000, glob, None)?, "entries", "path");
        let mut paged = Vec::new();
        loop {
            let page = listing(2, glob, paged.last().map(String::as_str))?;
            paged.extend(paths(&page, "entries", "path"));
            if page.get("truncated") != Some(&JsonValue::Bool(true)) {
                break;
            }
        }
        assert_eq!(
            paged, whole,
            "pages of {glob:?} list the whole once, in order"
        );
    }
    assert_eq!(
        paths(&listing(5000, Some("**/*.md"), None)?, "entries", "path"),
        [
            "a/b/one.md",
            "a/two.md",
            "a-z.md",
            "src/deep/deeper/notes.md",
            "zz.md"
        ],
        "a glob lists only what matches, and the walk is still whole"
    );
    Ok(())
}

#[test]
fn a_listing_inside_a_worktree_lists_it() -> TestResult {
    let workspace = project()?;
    let output = invoke::<FileListInput, _>(
        workspace.path(),
        JsonObject::from([
            (
                "path".to_owned(),
                JsonValue::String(".worktrees/feature".to_owned()),
            ),
            ("depth".to_owned(), number(4)),
        ]),
        Reach::Workspace,
        list,
    )?;
    assert!(
        paths(&output, "entries", "path").contains(&".worktrees/feature/src/main.rs".to_owned())
    );
    Ok(())
}

#[test]
fn a_search_finds_text_with_context_and_digests_and_skips_what_a_listing_skips() -> TestResult {
    let workspace = project()?;
    let output = invoke::<FileSearchInput, _>(
        workspace.path(),
        JsonObject::from([("pattern".to_owned(), JsonValue::String("run".to_owned()))]),
        Reach::Inputs,
        search,
    )?;
    let found = paths(&output, "matches", "path");
    assert!(found.contains(&"src/main.rs".to_owned()));
    assert!(found.contains(&"src/deep/deeper/notes.md".to_owned()));
    for absent in [
        "build/out.txt",
        ".git/config",
        ".runx/state",
        ".env",
        ".worktrees/feature/src/main.rs",
        "logo.bin",
    ] {
        assert!(
            !found.contains(&absent.to_owned()),
            "{absent} is not searched"
        );
    }
    let first = output
        .get("matches")
        .and_then(JsonValue::as_array)
        .and_then(|matches| {
            matches
                .iter()
                .filter_map(JsonValue::as_object)
                .find(|item| item.get("path") == Some(&JsonValue::String("src/main.rs".to_owned())))
        })
        .ok_or("src/main.rs matched")?;
    assert_eq!(first.get("line"), Some(&number(2)));
    assert_eq!(
        first.get("before"),
        Some(&JsonValue::Array(vec![JsonValue::String(
            "fn main() {".to_owned()
        )]))
    );
    assert!(
        first
            .get("content_digest")
            .and_then(JsonValue::as_str)
            .is_some_and(|digest| digest.starts_with("sha256:"))
    );
    Ok(())
}

#[test]
fn a_search_takes_a_regex_a_glob_and_a_limit() -> TestResult {
    let workspace = project()?;
    let regex = invoke::<FileSearchInput, _>(
        workspace.path(),
        JsonObject::from([
            (
                "pattern".to_owned(),
                JsonValue::String(r"^fn \w+\(\)".to_owned()),
            ),
            ("regex".to_owned(), JsonValue::Bool(true)),
            ("glob".to_owned(), JsonValue::String("**/*.rs".to_owned())),
        ]),
        Reach::Inputs,
        search,
    )?;
    assert_eq!(
        paths(&regex, "matches", "path"),
        vec!["src/main.rs".to_owned()]
    );
    let limited = invoke::<FileSearchInput, _>(
        workspace.path(),
        JsonObject::from([
            ("pattern".to_owned(), JsonValue::String("RUN".to_owned())),
            ("case_sensitive".to_owned(), JsonValue::Bool(false)),
            ("max_results".to_owned(), number(1)),
        ]),
        Reach::Inputs,
        search,
    )?;
    assert_eq!(paths(&limited, "matches", "path").len(), 1);
    assert_eq!(limited.get("truncated"), Some(&JsonValue::Bool(true)));
    Ok(())
}

#[test]
fn a_search_of_one_file_finds_its_lines_and_a_listing_of_one_is_refused() -> TestResult {
    let workspace = project()?;
    let output = invoke::<FileSearchInput, _>(
        workspace.path(),
        JsonObject::from([
            ("pattern".to_owned(), JsonValue::String("run".to_owned())),
            (
                "path".to_owned(),
                JsonValue::String("src/main.rs".to_owned()),
            ),
        ]),
        Reach::Workspace,
        search,
    )?;
    assert_eq!(
        paths(&output, "matches", "path"),
        vec!["src/main.rs".to_owned()]
    );
    assert_eq!(output.get("files_searched"), Some(&number(1)));
    let listed = invoke::<FileListInput, _>(
        workspace.path(),
        JsonObject::from([(
            "path".to_owned(),
            JsonValue::String("src/main.rs".to_owned()),
        )]),
        Reach::Inputs,
        list,
    );
    assert!(listed.is_err(), "a listing names a directory");
    Ok(())
}

#[test]
fn reach_workspace_refuses_a_secret_file_named_or_reached_through_a_link() -> TestResult {
    let workspace = project()?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(".env", workspace.path().join("settings"))?;
    let refused: &[&str] = if cfg!(unix) {
        &[".env", "settings"]
    } else {
        &[".env"]
    };
    for &path in refused {
        let searched = invoke::<FileSearchInput, _>(
            workspace.path(),
            JsonObject::from([
                ("pattern".to_owned(), JsonValue::String("RUN".to_owned())),
                ("path".to_owned(), JsonValue::String(path.to_owned())),
            ]),
            Reach::Workspace,
            search,
        );
        assert!(searched.is_err(), "{path} is refused");
    }
    Ok(())
}

#[test]
fn reach_workspace_refuses_a_start_outside_or_protected() -> TestResult {
    let workspace = project()?;
    for path in ["..", ".git", ".runx"] {
        let refused = invoke::<FileListInput, _>(
            workspace.path(),
            JsonObject::from([("path".to_owned(), JsonValue::String(path.to_owned()))]),
            Reach::Workspace,
            list,
        );
        assert!(refused.is_err(), "{path} is refused");
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_walk_reports_an_unreadable_directory_and_keeps_readable_matches() -> TestResult {
    use std::os::unix::fs::PermissionsExt;

    let workspace = project()?;
    let blocked = workspace.path().join("unreadable");
    fs::create_dir(&blocked)?;
    fs::write(blocked.join("hidden.txt"), "run private fixture")?;
    fs::set_permissions(&blocked, fs::Permissions::from_mode(0o000))?;
    let denied = fs::read_dir(&blocked)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied);
    let result = invoke::<FileSearchInput, _>(
        workspace.path(),
        JsonObject::from([("pattern".to_owned(), JsonValue::String("run".to_owned()))]),
        Reach::Inputs,
        search,
    );
    fs::set_permissions(&blocked, fs::Permissions::from_mode(0o700))?;
    let output = result?;
    let matched = paths(&output, "matches", "path");
    assert!(matched.contains(&"src/main.rs".to_owned()));
    if denied {
        assert!(!matched.contains(&"unreadable/hidden.txt".to_owned()));
        assert_eq!(
            output.get("skipped"),
            Some(&JsonValue::Array(vec![JsonValue::String(
                "unreadable".to_owned()
            )]))
        );
    }
    Ok(())
}
