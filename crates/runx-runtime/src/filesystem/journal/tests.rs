use crate::kernel::store::Source as _;
use std::collections::BTreeMap;
use std::fs;

use super::{BundleEvent, Journal, Outcome, recover};
use crate::filesystem::admission::{admit_text_bundle, missing_parent_directories, snapshot_paths};
use crate::filesystem::apply::apply_admitted_bundle;
use crate::filesystem::{Expected, TextBundle, TextFileWrite, apply_text_bundle};
use crate::paths::{RUNX_CWD_ENV, RunxPaths};
use crate::workspace_lock::{LockMode, WorkspaceLock};
use runx_contracts::Reach;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn bundle() -> TextBundle {
    TextBundle {
        writes: vec![
            TextFileWrite {
                path: "kept.md".to_owned(),
                contents: "after\n".to_owned(),
            },
            TextFileWrite {
                path: "made/new.md".to_owned(),
                contents: "new\n".to_owned(),
            },
        ],
        deletes: vec!["gone.md".to_owned()],
        expected: BTreeMap::from([
            (
                "kept.md".to_owned(),
                Expected::Digest(runx_contracts::sha256_prefixed(b"before\n")),
            ),
            (
                "gone.md".to_owned(),
                Expected::Digest(runx_contracts::sha256_prefixed(b"gone\n")),
            ),
        ]),
    }
}

/// The workspace's lock, held alone as a recovery holds it.
fn lock(
    env: &BTreeMap<String, String>,
    root: &std::path::Path,
) -> Result<WorkspaceLock, crate::RuntimeError> {
    WorkspaceLock::take(&RunxPaths::resolve(env, root), env, LockMode::Alone)
}

#[test]
fn a_bundle_a_crash_left_begun_is_rolled_back_by_the_next_driver() -> TestResult {
    let workspace = tempfile::tempdir()?;
    let root = workspace.path();
    fs::write(root.join("kept.md"), "before\n")?;
    fs::write(root.join("gone.md"), "gone\n")?;
    let env = BTreeMap::from([
        (RUNX_CWD_ENV.to_owned(), root.to_string_lossy().into_owned()),
        (crate::RUNX_RUN_ID_ENV.to_owned(), "run_journal".to_owned()),
    ]);
    let journal = Journal::of_run(&env, root)?.ok_or("the run has a journal")?;

    // A driver journaled the bundle, applied it, and died before it ended.
    let admitted = admit_text_bundle("fs.apply_bundle", root, &bundle(), Reach::Workspace)?;
    let snapshots = snapshot_paths(&admitted)?;
    let created = missing_parent_directories(&admitted)?;
    journal.begin(&admitted, &snapshots, &created)?;
    apply_admitted_bundle(&admitted, &snapshots)?;
    assert!(!root.join("gone.md").exists());

    let store = crate::kernel::store::KernelStore::for_project(&RunxPaths::resolve(&env, root))?;
    recover(&store, "run_journal", root, true, || lock(&env, root))?;
    assert_eq!(fs::read_to_string(root.join("kept.md"))?, "before\n");
    assert_eq!(fs::read_to_string(root.join("gone.md"))?, "gone\n");
    assert!(!root.join("made").exists(), "a directory it made is gone");
    let events = store.read_stream::<BundleEvent>("run_journal")?;
    assert!(matches!(
        events.last().map(|recorded| &recorded.event),
        Some(BundleEvent::Ended(ended)) if ended.outcome == Outcome::RolledBack
    ));
    // Recovering again changes nothing.
    recover(&store, "run_journal", root, true, || lock(&env, root))?;
    assert_eq!(
        store.read_stream::<BundleEvent>("run_journal")?.len(),
        events.len()
    );

    // A bundle applied whole records that it ended, and names its entry.
    let report = apply_text_bundle(
        "fs.apply_bundle",
        root,
        &bundle(),
        Reach::Workspace,
        Some(&journal),
    )?;
    assert!(report.contains_key("journal"));
    recover(&store, "run_journal", root, true, || lock(&env, root))?;
    assert_eq!(fs::read_to_string(root.join("kept.md"))?, "after\n");
    Ok(())
}

/// A file something else changed after the crash holds neither what the
/// bundle wrote nor what it held before, and a directory that took a
/// removed file's place is no file at all: the rollback leaves each as it
/// is, so that later change survives, and the record names them; the files
/// that still hold the bundle's writes are restored.
#[test]
fn a_rollback_leaves_a_file_changed_since_the_crash_and_says_so() -> TestResult {
    let workspace = tempfile::tempdir()?;
    let root = workspace.path();
    fs::write(root.join("kept.md"), "before\n")?;
    fs::write(root.join("gone.md"), "gone\n")?;
    let env = BTreeMap::from([
        (RUNX_CWD_ENV.to_owned(), root.to_string_lossy().into_owned()),
        (crate::RUNX_RUN_ID_ENV.to_owned(), "run_journal".to_owned()),
    ]);
    let journal = Journal::of_run(&env, root)?.ok_or("the run has a journal")?;
    let admitted = admit_text_bundle("fs.apply_bundle", root, &bundle(), Reach::Workspace)?;
    let snapshots = snapshot_paths(&admitted)?;
    let created = missing_parent_directories(&admitted)?;
    journal.begin(&admitted, &snapshots, &created)?;
    apply_admitted_bundle(&admitted, &snapshots)?;

    // Another run writes the file after the crash, before any driver, and
    // makes a directory where the bundle removed one.
    fs::write(root.join("kept.md"), "the person's later edit\n")?;
    fs::create_dir(root.join("gone.md"))?;

    let store = crate::kernel::store::KernelStore::for_project(&RunxPaths::resolve(&env, root))?;
    recover(&store, "run_journal", root, true, || lock(&env, root))?;
    assert_eq!(
        fs::read_to_string(root.join("kept.md"))?,
        "the person's later edit\n"
    );
    assert!(root.join("gone.md").is_dir());
    assert!(!root.join("made/new.md").exists());
    let events = store.read_stream::<BundleEvent>("run_journal")?;
    assert!(matches!(
        events.last().map(|recorded| &recorded.event),
        Some(BundleEvent::Ended(ended))
            if ended.outcome == Outcome::RolledBack && ended.left == ["kept.md", "gone.md"]
    ));
    Ok(())
}

/// A file whose directory became a link out of the workspace after the
/// crash isn't the file the bundle wrote: the rollback leaves it, writes
/// nothing outside, and names it.
#[cfg(unix)]
#[test]
fn a_rollback_never_follows_a_directory_turned_link_out_of_the_workspace() -> TestResult {
    let workspace = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    let root = workspace.path();
    fs::write(root.join("kept.md"), "before\n")?;
    fs::write(root.join("gone.md"), "gone\n")?;
    let env = BTreeMap::from([
        (RUNX_CWD_ENV.to_owned(), root.to_string_lossy().into_owned()),
        (crate::RUNX_RUN_ID_ENV.to_owned(), "run_journal".to_owned()),
    ]);
    let journal = Journal::of_run(&env, root)?.ok_or("the run has a journal")?;
    let admitted = admit_text_bundle("fs.apply_bundle", root, &bundle(), Reach::Workspace)?;
    let snapshots = snapshot_paths(&admitted)?;
    let created = missing_parent_directories(&admitted)?;
    journal.begin(&admitted, &snapshots, &created)?;
    apply_admitted_bundle(&admitted, &snapshots)?;

    // The directory the bundle made is swapped for a link outside.
    fs::write(outside.path().join("new.md"), "new\n")?;
    fs::remove_dir_all(root.join("made"))?;
    std::os::unix::fs::symlink(outside.path(), root.join("made"))?;

    let store = crate::kernel::store::KernelStore::for_project(&RunxPaths::resolve(&env, root))?;
    recover(&store, "run_journal", root, true, || lock(&env, root))?;
    assert_eq!(fs::read_to_string(outside.path().join("new.md"))?, "new\n");
    let events = store.read_stream::<BundleEvent>("run_journal")?;
    assert!(matches!(
        events.last().map(|recorded| &recorded.event),
        Some(BundleEvent::Ended(ended)) if ended.left == ["made/new.md", "made"]
    ));
    assert_eq!(fs::read_to_string(root.join("kept.md"))?, "before\n");
    Ok(())
}

/// A rollback follows no link, even one that stays in the workspace: a
/// directory swapped for a link to another in the workspace isn't the one the
/// bundle wrote into, so what's behind it is left. And a workspace moved away
/// rolls back its own files where it is now, and nothing is made where it
/// was.
#[cfg(unix)]
#[test]
fn a_rollback_follows_no_link_and_rolls_back_a_moved_workspace_where_it_is() -> TestResult {
    let begun =
        |root: &std::path::Path| -> Result<BTreeMap<String, String>, Box<dyn std::error::Error>> {
            fs::write(root.join("kept.md"), "before\n")?;
            fs::write(root.join("gone.md"), "gone\n")?;
            let env = BTreeMap::from([
                (RUNX_CWD_ENV.to_owned(), root.to_string_lossy().into_owned()),
                (crate::RUNX_RUN_ID_ENV.to_owned(), "run_journal".to_owned()),
            ]);
            let journal = Journal::of_run(&env, root)?.ok_or("the run has a journal")?;
            let admitted = admit_text_bundle("fs.apply_bundle", root, &bundle(), Reach::Workspace)?;
            let snapshots = snapshot_paths(&admitted)?;
            let created = missing_parent_directories(&admitted)?;
            journal.begin(&admitted, &snapshots, &created)?;
            apply_admitted_bundle(&admitted, &snapshots)?;
            Ok(env)
        };
    let left = |store: &crate::kernel::store::KernelStore| -> Result<Vec<String>, Box<dyn std::error::Error>> {
        match store.read_stream::<BundleEvent>("run_journal")?.pop().map(|recorded| recorded.event) {
            Some(BundleEvent::Ended(ended)) => Ok(ended.left),
            _ => Err("the bundle didn't end".into()),
        }
    };

    let workspace = tempfile::tempdir()?;
    let root = workspace.path();
    let env = begun(root)?;
    fs::create_dir(root.join("elsewhere"))?;
    // It holds what the bundle wrote, so only the link tells it apart.
    fs::write(root.join("elsewhere/new.md"), "new\n")?;
    fs::remove_dir_all(root.join("made"))?;
    std::os::unix::fs::symlink(root.join("elsewhere"), root.join("made"))?;
    let store = crate::kernel::store::KernelStore::for_project(&RunxPaths::resolve(&env, root))?;
    recover(&store, "run_journal", root, true, || lock(&env, root))?;
    assert_eq!(fs::read_to_string(root.join("elsewhere/new.md"))?, "new\n");
    assert_eq!(left(&store)?, ["made/new.md", "made"]);
    assert_eq!(fs::read_to_string(root.join("kept.md"))?, "before\n");

    let workspace = tempfile::tempdir()?;
    let was = workspace.path().join("was");
    fs::create_dir(&was)?;
    let env = begun(&was)?;
    let moved = workspace.path().join("moved");
    fs::rename(&was, &moved)?;
    let env = BTreeMap::from([
        (
            RUNX_CWD_ENV.to_owned(),
            moved.to_string_lossy().into_owned(),
        ),
        (
            crate::RUNX_RUN_ID_ENV.to_owned(),
            env[crate::RUNX_RUN_ID_ENV].clone(),
        ),
    ]);
    let store = crate::kernel::store::KernelStore::for_project(&RunxPaths::resolve(&env, &moved))?;
    assert!(recover(&store, "run_journal", &moved, false, || lock(&env, &moved)).is_err());
    assert_ne!(fs::read_to_string(moved.join("kept.md"))?, "before\n");
    recover(&store, "run_journal", &moved, true, || lock(&env, &moved))?;
    assert!(!was.exists(), "nothing was made where the workspace was");
    assert_eq!(left(&store)?, Vec::<String>::new());
    assert_eq!(fs::read_to_string(moved.join("kept.md"))?, "before\n");
    assert_eq!(fs::read_to_string(moved.join("gone.md"))?, "gone\n");
    assert!(!moved.join("made").exists());
    Ok(())
}

#[test]
fn only_the_original_workspace_may_recover_or_close_a_begun_bundle() -> TestResult {
    use crate::execution::orchestrator::{
        Answers, DrivePolicy, LocalOrchestrator, ResumeRequest, SkillRunRequest,
    };
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let owner = root.join("owner");
    let competitor = root.join("competitor");
    let skill = owner.join("skill");
    fs::create_dir_all(&skill)?;
    fs::create_dir(&competitor)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: skill\ndescription: Reviews a change.\n---\n# Review\n\n## Agent task: review\n\nReview.\n",
    )?;
    fs::write(
        skill.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  main:\n    steps:\n      - id: review\n        agent: review\n        outputs:\n          result: {type: object}\n",
    )?;
    let run = "run_shared_journal";
    let project = competitor.join(".runx");
    let env_for = |dir: &std::path::Path| {
        BTreeMap::from([
            ("RUNX_HOME".into(), root.join("home").display().to_string()),
            ("RUNX_PROJECT_DIR".into(), project.display().to_string()),
            (RUNX_CWD_ENV.into(), dir.display().to_string()),
        ])
    };
    let orchestrator = LocalOrchestrator::default();
    let request = SkillRunRequest {
        current_context: vec![],
        historical_context: vec![],
        run_authority: None,
        act: None,
        skill_path: skill,
        receipt_dir: None,
        run_id: Some(run.into()),
        answers: None,
        inputs: Default::default(),
        env: env_for(&owner),
        cwd: owner.clone(),
        drive: DrivePolicy::HostDriven,
    };
    orchestrator.run_skill_with_binding(&request, None, None, None)?;
    let mut env = env_for(&owner);
    env.insert(crate::RUNX_RUN_ID_ENV.into(), run.into());
    let journal = Journal::of_run(&env, &owner)?.ok_or("no journal")?;
    fs::write(owner.join("kept.md"), "before\n")?;
    fs::write(owner.join("gone.md"), "gone\n")?;
    let admitted = admit_text_bundle("fs.apply_bundle", &owner, &bundle(), Reach::Workspace)?;
    let snapshots = snapshot_paths(&admitted)?;
    journal.begin(
        &admitted,
        &snapshots,
        &missing_parent_directories(&admitted)?,
    )?;
    apply_admitted_bundle(&admitted, &snapshots)?;
    fs::write(competitor.join("kept.md"), "after\n")?;
    let resume = |dir: &std::path::Path,
                  document: serde_json::Value|
     -> Result<ResumeRequest, serde_json::Error> {
        Ok(ResumeRequest {
            run_id: run.into(),
            answers: Answers {
                document: serde_json::from_value(document)?,
                by: runx_contracts::Answerers::terminal("person".into()),
            },
            receipt_dir: None,
            env: env_for(dir),
            cwd: dir.to_path_buf(),
            drive: DrivePolicy::HostDriven,
            package_digest: None,
            closure_digest: None,
        })
    };
    let close = serde_json::json!({"close":{"outcome":"superseded"}});
    for document in [serde_json::json!({}), close.clone()] {
        assert!(
            orchestrator
                .resume(&resume(&competitor, document)?)
                .is_err()
        );
        assert_eq!(fs::read_to_string(owner.join("kept.md"))?, "after\n");
        assert_eq!(fs::read_to_string(competitor.join("kept.md"))?, "after\n");
        assert_eq!(journal.store.read_stream::<BundleEvent>(run)?.len(), 1);
    }
    orchestrator.resume(&resume(&owner, close)?)?;
    assert_eq!(fs::read_to_string(owner.join("kept.md"))?, "before\n");
    assert_eq!(fs::read_to_string(competitor.join("kept.md"))?, "after\n");
    let events = journal.store.read_stream::<BundleEvent>(run)?;
    assert!(
        matches!(events.last().map(|r|&r.event), Some(BundleEvent::Ended(e)) if e.outcome==Outcome::RolledBack)
    );
    Ok(())
}
