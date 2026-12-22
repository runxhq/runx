//! The stored runs this runx's store version keeps (run-across-upgrades §2).
//! Each is a workspace holding a run paused where runs wait, taken by the
//! build that set the version and committed under `corpus/store-<version>`.
//! Every build at that version resumes each as it was stored and must end it
//! as it ended then, so a change that would make a stored run mean something
//! else fails here until `STORE_VERSION` moves.

use std::fs;
use std::path::{Path, PathBuf};

use runx_runtime::kernel::store::STORE_VERSION;
use serde_json::{Value, json};

use crate::support::{copy_dir, temp_root, unsigned_runx_command_at};

mod acts;
mod purchases;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// A stored run: how its workspace is made and its run started, left where
/// it waits, and how it ends once every wait is answered.
struct Stored {
    name: &'static str,
    /// Make the workspace at `root` and start run `run` there.
    make: fn(&Path, &str) -> TestResult,
    /// What first takes it further: an answer to what it waits on, a resume
    /// that brings nothing to an answer already in its inbox, or, for a run
    /// a crash left under way, starting it again by its id.
    first: fn(&Path, &str) -> TestResult<Value>,
    ended: fn(&Path, &Value) -> TestResult,
}

const STORED: &[Stored] = &[
    Stored {
        name: "gate",
        make: |root, run| started(root, run, GATE, "skills/gate"),
        first: answer,
        ended: digested,
    },
    Stored {
        name: "turn",
        make: |root, run| started(root, run, TURN, "skills/intake"),
        first: answer,
        ended: reported,
    },
    Stored {
        name: "child_step",
        make: |root, run| started(root, run, CHILD_STEP, "skills/parent"),
        first: answer,
        ended: digested,
    },
    Stored {
        name: "script_call",
        make: |root, run| started(root, run, SCRIPT_CALL, "skills/caller"),
        first: answer,
        ended: confirmed,
    },
    Stored {
        name: "answer_in_inbox",
        make: answered_in_inbox,
        first: resume_with_nothing,
        ended: digested,
    },
    Stored {
        name: "child_sealed",
        make: child_sealed,
        first: |root, run| started_again(root, run, "script-demo"),
        ended: child_ran_once,
    },
];

/// Every run stored at this store version, resumed by this build, ends as
/// it ended when it was stored.
#[test]
fn every_run_stored_at_this_store_version_resumes_as_it_was_stored() -> TestResult {
    let corpus = corpus();
    assert!(
        corpus.is_dir(),
        "STORE_VERSION is {STORE_VERSION} and no runs are stored for it at {}: \
         run `cargo test -p runx-cli --test integration corpus::take -- --ignored` \
         with the build that set it",
        corpus.display()
    );
    resume_stored(&corpus, STORED)
}

fn resume_stored(corpus: &Path, specimens: &[Stored]) -> TestResult {
    for stored in specimens {
        let root = temp_root(&format!("runx-corpus-{}", stored.name));
        copy_dir(&corpus.join(stored.name), &root)?;
        private_home(&root.join("home"))?;
        store_verifies(&root)
            .map_err(|error| format!("the stored run {} as stored: {error}", stored.name))?;
        let ended = finish(stored, &root)
            .map_err(|error| format!("the stored run {}: {error}", stored.name))?;
        (stored.ended)(&root, &ended).map_err(|error| {
            format!(
                "the stored run {} ended otherwise than it did: {error}\n{ended:#}",
                stored.name
            )
        })?;
        store_verifies(&root)
            .and_then(|()| receipts_verify(&root, &run_id(stored)))
            .map_err(|error| format!("the stored run {} as resumed: {error}", stored.name))?;
    }
    Ok(())
}

/// The released writer stored a relative placement under the lexical
/// workspace. Exercise its actual record through a separate project root.
#[cfg(unix)]
#[test]
fn a_linked_project_keeps_its_confirmed_workspace_after_the_source_moves() -> TestResult {
    let stored = &STORED[0];
    let root = temp_root("runx-corpus-linked");
    copy_dir(&corpus().join(stored.name), &root)?;
    private_home(&root.join("home"))?;
    let home = root.join("state");
    fs::create_dir(&home)?;
    let project = home.join("project");
    fs::rename(root.join(".runx"), &project)?;
    std::os::unix::fs::symlink(project.canonicalize()?, root.join(".runx"))?;
    fs::rename(root.join("skills"), root.join("archived"))?;
    let records = project.join("kept/closures");
    let retained = fs::read_dir(&records)?
        .next()
        .ok_or("missing retained gate")??
        .path();
    let original = fs::read(&retained)?;
    let ended = finish(stored, &root)?;
    assert_eq!(
        fs::read(&retained)?,
        original,
        "a second run may require the original reader"
    );
    (stored.ended)(&root, &ended)?;
    store_verifies(&root)?;
    receipts_verify(&root, &run_id(stored))
}

#[test]
fn receipt_retention_preserves_verification_and_replay() -> TestResult {
    let stored = &STORED[0];
    let root = temp_root("runx-corpus-retention");
    copy_dir(&corpus().join(stored.name), &root)?;
    let ended = finish(stored, &root)?;
    (stored.ended)(&root, &ended)?;
    let id = run_id(stored);
    let history = || runx(&root).args(["history", &id, "--json"]).output();
    let before = history()?;
    assert!(before.status.success());
    let receipt_dir = root.join(".runx/receipts");
    let copies = || -> TestResult<Vec<PathBuf>> {
        Ok(fs::read_dir(&receipt_dir)?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "json")
                    && path.file_name().is_some_and(|name| name != "index.json")
            })
            .collect())
    };
    let initial = copies()?;
    assert!(!initial.is_empty());
    let expire = |cutoff| -> TestResult<Value> {
        let mut command = runx(&root);
        crate::support::apply_fixture_verifying(&mut command, "corpus");
        let output = command
            .args([
                "verify",
                "--expire-copies-before",
                cutoff,
                "--trust",
                "configured",
                "--json",
            ])
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    };
    assert_eq!(expire("2000-01-01T00:00:00Z")?["copies"], 0);
    let bytes: u64 = initial
        .iter()
        .map(|path| path.metadata().map(|meta| meta.len()))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .sum();
    let expired = expire("2099-01-01T00:00:00Z")?;
    assert_eq!(expired["copies"], initial.len());
    assert_eq!(expired["bytes"], bytes);
    receipts_verify(&root, &id)?;
    let after = history()?;
    assert!(after.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&before.stdout)?,
        serde_json::from_slice::<Value>(&after.stdout)?
    );
    assert!(
        copies()?.is_empty(),
        "bulk reads re-created expired receipt copies"
    );
    assert_eq!(
        expire("2099-01-01T00:00:00Z")?,
        json!({"copies": 0, "bytes": 0})
    );
    fs::rename(
        root.join(".runx/kernel-v2.sqlite"),
        root.join("retained-kernel.sqlite"),
    )?;
    let mut verify = runx(&root);
    crate::support::apply_fixture_verifying(&mut verify, "corpus");
    let missing = verify
        .args(["verify", "--trust", "configured", "--json"])
        .output()?;
    assert!(
        !missing.status.success(),
        "verification hid the missing receipts"
    );
    let report: Value = serde_json::from_slice(&missing.stdout)?;
    assert_eq!(report["valid"], false);
    assert_eq!(
        report["unreadable_files"].as_array().map(Vec::len),
        Some(initial.len())
    );
    Ok(())
}

/// Take the runs of a new store version, each where it waits, into the
/// corpus: each is made in a scratch root and its store verified before it's
/// copied in. A run stored already is never taken again: the version's
/// stores only grow.
#[test]
#[ignore = "takes the stored runs of a new store version: run it once, with --ignored, after STORE_VERSION moves"]
fn take() -> TestResult {
    for stored in STORED {
        let at = corpus().join(stored.name);
        if at.exists() {
            continue;
        }
        let root = temp_root(&format!("runx-corpus-take-{}", stored.name));
        (stored.make)(&root, &run_id(stored))?;
        store_verifies(&root)
            .map_err(|error| format!("the run {} stored nothing sound: {error}", stored.name))?;
        checkpoint(&root)?;
        copy_dir(&root, &at)?;
    }
    Ok(())
}

/// Every receipt in the workspace at `root` verifies under the corpus's
/// signing key, and only that key.
fn receipts_verify(root: &Path, run: &str) -> TestResult {
    let mut verify = runx(root);
    crate::support::apply_fixture_verifying(&mut verify, "corpus");
    let verified = verify
        .args(["verify", "--trust", "configured", "--json"])
        .output()?;
    let report: Value = serde_json::from_slice(&verified.stdout)
        .map_err(|error| format!("{error}: {}", String::from_utf8_lossy(&verified.stderr)))?;
    let trees = report["trees"].as_array().map_or(0, Vec::len);
    if report["valid"] == true && trees > 0 && report["unreadable_files"] == json!([]) {
        Ok(())
    } else {
        Err(format!("{run}'s receipts don't verify: {report}").into())
    }
}

/// The corpus keeps a store's database alone, so everything a run left in
/// its log, as a killed one does, is checkpointed into it.
fn checkpoint(root: &Path) -> TestResult {
    let store = root.join(".runx/kernel-v2.sqlite");
    rusqlite::Connection::open(&store)?.pragma_update(None, "wal_checkpoint", "TRUNCATE")?;
    for log in ["kernel-v2.sqlite-wal", "kernel-v2.sqlite-shm"] {
        match fs::remove_file(root.join(".runx").join(log)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(error.into());
            }
            _ => {}
        }
    }
    Ok(())
}

/// The store at `root` verifies whole: each stream's events run from version
/// one with every chain link `sha256(previous || 0 || type || 0 || data)`, as
/// the store writes it; each stream's head names its last event; and each
/// blob is the bytes its digest names.
fn store_verifies(root: &Path) -> TestResult {
    let store = rusqlite::Connection::open(root.join(".runx/kernel-v2.sqlite"))?;
    let mut heads = std::collections::BTreeMap::new();
    let mut events = store.prepare(
        "SELECT stream, key, version, event_type, data, chain FROM kernel_events \
         ORDER BY stream, key, version",
    )?;
    let mut rows = events.query([])?;
    while let Some(row) = rows.next()? {
        let (stream, key) = (row.get::<_, String>(0)?, row.get::<_, String>(1)?);
        let (version, event_type) = (row.get::<_, i64>(2)?, row.get::<_, String>(3)?);
        let (data, chain) = (row.get::<_, Vec<u8>>(4)?, row.get::<_, String>(5)?);
        let (previous_version, previous_chain) = heads
            .remove(&(stream.clone(), key.clone()))
            .unwrap_or((0, String::new()));
        let mut linked = previous_chain.into_bytes();
        linked.push(0);
        linked.extend_from_slice(event_type.as_bytes());
        linked.push(0);
        linked.extend_from_slice(&data);
        if version != previous_version + 1 || runx_contracts::sha256_hex(&linked) != chain {
            return Err(format!("{stream} {key} breaks at version {version}").into());
        }
        heads.insert((stream, key), (version, chain));
    }
    let mut keys = store.prepare("SELECT stream, key, version, chain FROM kernel_keys")?;
    let mut rows = keys.query([])?;
    let mut headed = 0;
    while let Some(row) = rows.next()? {
        let (stream, key) = (row.get::<_, String>(0)?, row.get::<_, String>(1)?);
        let head = (row.get::<_, i64>(2)?, row.get::<_, String>(3)?);
        if heads.get(&(stream.clone(), key.clone())) != Some(&head) {
            return Err(format!("{stream} {key}'s head isn't its last event").into());
        }
        headed += 1;
    }
    if headed != heads.len() {
        return Err(format!("{} streams have events and {headed} heads", heads.len()).into());
    }
    let mut blobs = store.prepare("SELECT digest, data FROM kernel_blobs")?;
    let mut rows = blobs.query([])?;
    while let Some(row) = rows.next()? {
        let (digest, data) = (row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?);
        if runx_contracts::sha256_prefixed(&data) != digest {
            return Err(format!("the blob {digest} holds other bytes").into());
        }
    }
    Ok(())
}

/// Make the stored home at `home` the person's own again, as runx keeps
/// it: git keeps no file's mode, and runx refuses a home others can read.
#[cfg(unix)]
fn private_home(home: &Path) -> TestResult {
    use std::os::unix::fs::PermissionsExt;

    let Ok(entries) = fs::read_dir(home) else {
        return Ok(());
    };
    fs::set_permissions(home, fs::Permissions::from_mode(0o700))?;
    for entry in entries {
        let path = entry?.path();
        if path.is_dir() {
            private_home(&path)?;
        } else {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn private_home(_home: &Path) -> TestResult {
    Ok(())
}

/// Write `skills` into `root` and start `skill` there as run `run`, which
/// pauses where it first waits.
fn started(root: &Path, run: &str, skills: &[(&str, &str)], skill: &str) -> TestResult {
    for (path, contents) in skills {
        let path = root.join(path);
        fs::create_dir_all(path.parent().ok_or("a skill file has no directory")?)?;
        fs::write(path, contents)?;
    }
    let started = runx(root)
        .args([
            "skill",
            skill,
            "-i",
            "value=stored",
            "--run-id",
            run,
            "--json",
        ])
        .output()?;
    if started.status.code() == Some(2) {
        Ok(())
    } else {
        Err(format!(
            "{run} didn't pause: {}",
            String::from_utf8_lossy(&started.stdout)
        )
        .into())
    }
}

/// The gate's run, whose approval reached its inbox while a driver held it.
fn answered_in_inbox(root: &Path, run: &str) -> TestResult {
    started(root, run, GATE, "skills/gate")?;
    let lock = root.join(".runx/drivers").join(format!(
        "{}.lock",
        &runx_contracts::sha256_hex(run.as_bytes())[..32]
    ));
    fs::create_dir_all(lock.parent().ok_or("the driver lock has no directory")?)?;
    let held = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock)?;
    held.lock()?;
    let answered = answer(root, run)?;
    fs::remove_file(root.join("answer.json"))?;
    if answered["status"] == "accepted" {
        Ok(())
    } else {
        Err(format!("its answer wasn't delivered: {answered}").into())
    }
}

/// A script whose child skill sealed, its run killed before it recorded the
/// child's result.
fn child_sealed(root: &Path, run: &str) -> TestResult {
    crate::crash_points::write_skills(
        root,
        crate::crash_points::DIGEST_THEN_CONFIRM,
        "          digested: {type: number}\n          confirmed: {type: number}\n",
    )?;
    let killed = runx(root)
        .args([
            "skill",
            "script-demo",
            "-i",
            "value=stored",
            "--run-id",
            run,
            "--json",
        ])
        .env("RUNX_CRASH_AT", "after_execution@prepare/1")
        .output()?;
    crate::crash_points::crashed(&killed);
    Ok(())
}

/// Run `run` of `skill` started again by its id, as a crash's recovery
/// starts it.
fn started_again(root: &Path, run: &str, skill: &str) -> TestResult<Value> {
    let again = runx(root)
        .args([
            "skill",
            skill,
            "-i",
            "value=stored",
            "--run-id",
            run,
            "--json",
        ])
        .output()?;
    Ok(serde_json::from_slice(&again.stdout)
        .map_err(|error| format!("{error}: {}", String::from_utf8_lossy(&again.stdout)))?)
}

/// The most times a stored run waits.
const MOST_WAITS: usize = 6;

fn confirm_restored_workspace(root: &Path, run: &str) -> TestResult {
    // These complete workspaces are restored by the test itself. The
    // original writer did not distinguish a shared project from a local
    // one. Confirm only the restored run. Its pending work must not move.
    let history = || -> TestResult<Value> {
        let output = runx(root).args(["history", run, "--json"]).output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    };
    let before = history()?;
    let digest = before["run"]["closure_digest"]
        .as_str()
        .ok_or("missing original closure")?;
    let facts = || -> TestResult<Vec<(u64, Value)>> {
        Ok(acts::events(root)?
            .into_iter()
            .filter(|e| e.stream == "run" && e.key == run)
            .map(|e| (e.version, e.data))
            .collect())
    };
    let original = facts()?;
    let bound = original
        .first()
        .ok_or("missing start")?
        .1
        .get("execution_workspace")
        .is_some();
    let stranded = runx_runtime::run_record::stranded(&Default::default(), root, run)?.is_some();
    let confirm = || {
        runx(root)
            .args(["resume", run, "--confirm-workspace"])
            .arg(root.canonicalize()?)
            .args(["--closure-digest", digest, "--json"])
            .output()
    };
    if bound || stranded {
        let refused = confirm()?;
        assert!(!refused.status.success());
        assert_eq!(facts()?, original);
    } else {
        let result = confirm()?;
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let confirmed = facts()?;
        assert_eq!(confirmed.len(), original.len() + 1);
        assert!(!confirm()?.status.success());
        assert_eq!(facts()?, confirmed);
    }
    assert_eq!(history()?["waiting"], before["waiting"]);
    Ok(())
}

/// Drive the stored run in `root` to its end, answering every wait as the
/// person would: approving each approval and reporting each turn.
fn finish(stored: &Stored, root: &Path) -> TestResult<Value> {
    let run = run_id(stored);
    confirm_restored_workspace(root, &run)?;
    let mut last = (stored.first)(root, &run)?;
    for _ in 0..MOST_WAITS {
        if last["status"] == "sealed" {
            return Ok(last);
        }
        last = answer(root, &run)?;
    }
    if last["status"] == "sealed" {
        Ok(last)
    } else {
        Err(format!("it never ended: {last}").into())
    }
}

/// Answer everything run `run` waits on, a wait by nothing, and resume it.
fn answer(root: &Path, run: &str) -> TestResult<Value> {
    let history = runx(root).args(["history", run, "--json"]).output()?;
    let history: Value = serde_json::from_slice(&history.stdout)?;
    let mut approvals = serde_json::Map::new();
    let mut answers = serde_json::Map::new();
    for waiting in history["waiting"]
        .as_array()
        .ok_or("the run waits on nothing")?
    {
        let address = waiting["address"].as_str().ok_or("a wait has no address")?;
        match waiting["request"]["kind"].as_str() {
            Some("approval") => {
                approvals.insert(address.to_owned(), Value::Bool(true));
            }
            Some("turn") => {
                answers.insert(
                    address.to_owned(),
                    json!({"intake_report": {"answer": "stored"}}),
                );
            }
            Some("wait") => {}
            kind => return Err(format!("the corpus answers no {kind:?} request").into()),
        }
    }
    if approvals.is_empty() && answers.is_empty() {
        return resume_with_nothing(root, run);
    }
    let bound = crate::support::bind_resume(
        &history,
        json!({"approvals": approvals, "answers": answers}),
    )?;
    let at = root.join("answer.json");
    fs::write(&at, bound.to_string())?;
    resume(root, run, &at)
}

fn resume_with_nothing(root: &Path, run: &str) -> TestResult<Value> {
    let nothing = root.join("nothing.json");
    fs::write(&nothing, "{}")?;
    resume(root, run, &nothing)
}

fn resume(root: &Path, run: &str, answers: &Path) -> TestResult<Value> {
    let resumed = runx(root)
        .args(["resume", run])
        .arg(answers)
        .arg("--json")
        .output()?;
    Ok(serde_json::from_slice(&resumed.stdout).map_err(|error| {
        format!(
            "{error}: {}{}",
            String::from_utf8_lossy(&resumed.stdout),
            String::from_utf8_lossy(&resumed.stderr)
        )
    })?)
}

/// runx in the stored workspace, signing with the repository's fixture key,
/// so no store keeps a key of its own.
fn runx(root: &Path) -> std::process::Command {
    let mut command = unsigned_runx_command_at(root);
    command.env("RUNX_CWD", root);
    crate::support::apply_fixture_signing(&mut command, "corpus");
    command
}

fn run_id(stored: &Stored) -> String {
    format!("run_corpus_{}", stored.name)
}

fn corpus() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/corpus")
        .join(format!("store-{STORE_VERSION}"))
}

fn completed(ended: &Value) -> TestResult {
    if ended["outcome"] == "completed" {
        Ok(())
    } else {
        Err(format!("its outcome is {}", ended["outcome"]).into())
    }
}

/// It digested the value the person let through.
fn digested(_root: &Path, ended: &Value) -> TestResult {
    completed(ended)?;
    let digest = &ended["result"]["digest_result"]["digest"];
    if *digest == runx_contracts::sha256_prefixed(b"stored") {
        Ok(())
    } else {
        Err(format!("it digested to {digest}").into())
    }
}

/// Its child, sealed before the crash, ran nothing again: its two steps are
/// the ones it ran then.
fn child_ran_once(root: &Path, ended: &Value) -> TestResult {
    completed(ended)?;
    let run = ended["run_id"].as_str().ok_or("it names no run")?;
    let history = runx(root).args(["history", run, "--json"]).output()?;
    let history: Value = serde_json::from_slice(&history.stdout)?;
    match crate::crash_points::steps(&history, &format!("{run}/prepare/1")) {
        2 => Ok(()),
        steps => Err(format!("its child ran {steps} steps").into()),
    }
}

/// Its turn returned the report the person gave.
fn reported(_root: &Path, ended: &Value) -> TestResult {
    completed(ended)?;
    if ended["result"]["intake_report"]["answer"] == "stored" {
        Ok(())
    } else {
        Err(format!("it reported {}", ended["result"]).into())
    }
}

/// Its script returned what the child it called digested.
fn confirmed(_root: &Path, ended: &Value) -> TestResult {
    completed(ended)?;
    if ended["result"]["confirmed"] == runx_contracts::sha256_prefixed(b"stored") {
        Ok(())
    } else {
        Err(format!("it confirmed {}", ended["result"]).into())
    }
}

const GATE_SKILL_MD: &str =
    "---\nname: gate\ndescription: Asks, then digests a value.\n---\n# Gate\n\nAsk, then digest.\n";
const GATE_RUN_YAML: &str = "minimum_runx: 0.12.0
methods:
  default:
    inputs:
      value: {type: string}
    result_from: [digest]
    steps:
      - id: approve
        ask: {gate: corpus.go, reason: Let it digest the value.}
      - id: digest
        tool: data.digest
        inputs: {value: $input.value, encoding: utf8_text}
";

/// A fixed step's approval gate.
const GATE: &[(&str, &str)] = &[
    ("skills/gate/SKILL.md", GATE_SKILL_MD),
    ("skills/gate/run.yaml", GATE_RUN_YAML),
];

/// A turn the person's host works.
const TURN: &[(&str, &str)] = &[
    (
        "skills/intake/SKILL.md",
        "---\nname: intake\ndescription: Turns a thread into an intake report.\n---\n# Intake\n\n## Agent task: intake\n\nTurn the thread into an intake report.\n",
    ),
    (
        "skills/intake/run.yaml",
        "minimum_runx: 0.12.0
methods:
  default:
    inputs:
      value: {type: string}
    steps:
      - id: intake
        agent: intake
        inputs: {value: $input.value}
        outputs:
          intake_report: {type: object}
",
    ),
];

/// A step that runs a child, which waits at its gate.
const CHILD_STEP: &[(&str, &str)] = &[
    ("skills/gate/SKILL.md", GATE_SKILL_MD),
    ("skills/gate/run.yaml", GATE_RUN_YAML),
    (
        "skills/parent/SKILL.md",
        "---\nname: parent\ndescription: Has its child digest a value.\n---\n# Parent\n\nRun the child.\n",
    ),
    (
        "skills/parent/run.yaml",
        "minimum_runx: 0.12.0
methods:
  default:
    inputs:
      value: {type: string}
    result_from: [child]
    steps:
      - id: child
        skill: ../gate
        inputs: {value: $input.value}
",
    ),
];

/// A script whose call to a child waits at the child's gate.
const SCRIPT_CALL: &[(&str, &str)] = &[
    ("skills/gate/SKILL.md", GATE_SKILL_MD),
    ("skills/gate/run.yaml", GATE_RUN_YAML),
    (
        "skills/caller/SKILL.md",
        "---\nname: caller\ndescription: Has a child confirm a value.\n---\n# Caller\n\nCall the child.\n",
    ),
    (
        "skills/caller/run.yaml",
        "minimum_runx: 0.12.0
methods:
  default:
    inputs:
      value: {type: string}
    steps:
      - id: call
        script: {module: call.mjs}
        inputs: {value: $input.value}
        calls:
          skills: [../gate]
        max_calls: 2
        outputs:
          confirmed: {type: string}
",
    ),
    (
        "skills/caller/call.mjs",
        "export default async function (ctx, { value }) {
  const child = await ctx.skill(\"../gate\", { value });
  return { confirmed: child.digest_result.digest };
}
",
    ),
];
