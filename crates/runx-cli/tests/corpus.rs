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

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// A stored run: the skills its workspace holds, how it started, and how it
/// ends once the person has answered every wait.
struct Stored {
    name: &'static str,
    skills: &'static [(&'static str, &'static str)],
    skill: &'static str,
    /// Its first answer reached its inbox while a driver held it, so the
    /// store holds an answer nothing has applied.
    answered_in_inbox: bool,
    ended: fn(&Value) -> TestResult,
}

const STORED: &[Stored] = &[
    Stored {
        name: "gate",
        skills: GATE,
        skill: "skills/gate",
        answered_in_inbox: false,
        ended: digested,
    },
    Stored {
        name: "turn",
        skills: TURN,
        skill: "skills/intake",
        answered_in_inbox: false,
        ended: reported,
    },
    Stored {
        name: "child_step",
        skills: CHILD_STEP,
        skill: "skills/parent",
        answered_in_inbox: false,
        ended: digested,
    },
    Stored {
        name: "script_call",
        skills: SCRIPT_CALL,
        skill: "skills/caller",
        answered_in_inbox: false,
        ended: confirmed,
    },
    Stored {
        name: "answer_in_inbox",
        skills: GATE,
        skill: "skills/gate",
        answered_in_inbox: true,
        ended: digested,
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
    for stored in STORED {
        let root = temp_root(&format!("runx-corpus-{}", stored.name));
        copy_dir(&corpus.join(stored.name), &root)?;
        let ended = finish(stored, &root)
            .map_err(|error| format!("the stored run {}: {error}", stored.name))?;
        (stored.ended)(&ended).map_err(|error| {
            format!(
                "the stored run {} ended otherwise than it did: {error}\n{ended:#}",
                stored.name
            )
        })?;
    }
    Ok(())
}

/// Take the runs of a new store version, each paused where it waits, into
/// the corpus. A run stored already is never taken again: the version's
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
        for (path, contents) in stored.skills {
            let path = root.join(path);
            fs::create_dir_all(path.parent().ok_or("a skill file has no directory")?)?;
            fs::write(path, contents)?;
        }
        let started = runx(&root)
            .args(["skill", stored.skill, "-i", "value=stored", "--run-id"])
            .arg(run_id(stored))
            .arg("--json")
            .output()?;
        assert_eq!(
            started.status.code(),
            Some(2),
            "{} didn't pause: {}",
            stored.name,
            String::from_utf8_lossy(&started.stdout)
        );
        if stored.answered_in_inbox {
            // A driver holds the run, so the answer is delivered to its inbox.
            let lock = root.join(".runx/drivers").join(format!(
                "{}.lock",
                &runx_contracts::sha256_hex(run_id(stored).as_bytes())[..32]
            ));
            fs::create_dir_all(lock.parent().ok_or("the driver lock has no directory")?)?;
            let held = fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&lock)?;
            held.lock()?;
            let answered = answer(stored, &root)?;
            assert_eq!(answered["status"], "accepted", "{answered}");
            fs::remove_file(root.join("answer.json"))?;
        }
        copy_dir(&root, &at)?;
    }
    Ok(())
}

/// The most times a stored run waits on the person.
const MOST_WAITS: usize = 4;

/// Drive the stored run in `root` to its end, answering every wait as the
/// person would: approving each approval and reporting each turn.
fn finish(stored: &Stored, root: &Path) -> TestResult<Value> {
    let mut last = if stored.answered_in_inbox {
        // The answer the store holds is applied, and the run goes on.
        fs::write(root.join("inbox.json"), "{}")?;
        resume(stored, root, &root.join("inbox.json"))?
    } else {
        answer(stored, root)?
    };
    for _ in 0..MOST_WAITS {
        if last["status"] == "sealed" {
            return Ok(last);
        }
        last = answer(stored, root)?;
    }
    if last["status"] == "sealed" {
        Ok(last)
    } else {
        Err(format!("it never ended: {last}").into())
    }
}

/// Answer everything the run waits on and resume it.
fn answer(stored: &Stored, root: &Path) -> TestResult<Value> {
    let history = runx(root)
        .args(["history", &run_id(stored), "--json"])
        .output()?;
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
            kind => return Err(format!("the corpus answers no {kind:?} request").into()),
        }
    }
    let bound = crate::support::bind_resume(
        &history,
        json!({"approvals": approvals, "answers": answers}),
    )?;
    let at = root.join("answer.json");
    fs::write(&at, bound.to_string())?;
    resume(stored, root, &at)
}

fn resume(stored: &Stored, root: &Path, answers: &Path) -> TestResult<Value> {
    let resumed = runx(root)
        .args(["resume", &run_id(stored)])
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
fn digested(ended: &Value) -> TestResult {
    completed(ended)?;
    let digest = &ended["result"]["digest_result"]["digest"];
    if *digest == runx_contracts::sha256_prefixed(b"stored") {
        Ok(())
    } else {
        Err(format!("it digested to {digest}").into())
    }
}

/// Its turn returned the report the person gave.
fn reported(ended: &Value) -> TestResult {
    completed(ended)?;
    if ended["result"]["intake_report"]["answer"] == "stored" {
        Ok(())
    } else {
        Err(format!("it reported {}", ended["result"]).into())
    }
}

/// Its script returned what the child it called digested.
fn confirmed(ended: &Value) -> TestResult {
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
