//! What a run is started by: the digest of the sources each binary was built
//! from (reuse contract, `implementation`). The runtime's is made by its
//! build script. The worker's is what the worker gives in its handshake, and
//! a run has one only when its own method can run JavaScript: one whose
//! steps run it starts its worker as it starts, so a runtime built beside the
//! worker's sources refuses a worker that reports others before the run
//! begins, and one whose turn may be offered `script` is bound to the worker
//! this runtime was built beside, which the script's handshake proves. A run
//! records its implementation when it starts. A resume under another goes on
//! when the store's version is the same, which the corpus of stored runs
//! holds every build to, except while the run has an act in flight whose end
//! runx doesn't know: that goes on only under the implementation that started
//! it (run-across-upgrades §1). A run that runs no JavaScript is never tied
//! to the worker's sources.

use std::collections::BTreeMap;

use runx_contracts::RunImplementation;
use runx_contracts::schema::NonEmptyString;
use runx_parser::{StepKind, ToolTarget, Workflow};

use crate::RuntimeError;
use crate::adapters::javascript::JavaScriptAdapter;

/// How a run of `workflow` reaches the worker.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Worker {
    /// Never: nothing it runs is JavaScript. A named tool, by a step or by
    /// a call a step declares, is native or a manifest's process; an
    /// operation is its connector's; a skill step's child decides from its
    /// own method.
    None,
    /// Its own steps run JavaScript: a script step, or a tool step on the
    /// worker. Its worker starts as it starts.
    Runs,
    /// A turn of it may be offered `script`: one that may call a tool, an
    /// operation or a skill, its own or one a load binds. It's bound to the
    /// worker this runtime was built beside, which its first script's
    /// handshake proves, so a turn that writes none starts no worker; a
    /// runtime built without the worker's sources starts its worker to learn
    /// it, as a run whose steps run JavaScript does.
    Offered,
}

fn worker_of(workflow: &Workflow) -> Worker {
    let mut reach = Worker::None;
    for step in &workflow.steps {
        match &step.kind {
            StepKind::Script(_) | StepKind::Tool(ToolTarget::Worker(_)) => return Worker::Runs,
            StepKind::Agent(agent)
                if !agent.allowance.tools.is_empty()
                    || !agent.allowance.operations.is_empty()
                    || !agent.allowance.skills.is_empty() =>
            {
                reach = Worker::Offered;
            }
            _ => {}
        }
    }
    reach
}

/// How a run starts: the implementation it records, and the refusal it
/// meets before any step runs, if any.
pub(crate) struct Start {
    pub(crate) implementation: RunImplementation,
    pub(crate) refusal: Option<RuntimeError>,
}

/// How a run of `workflow` from `workflow_dir` starts on `runtime`: what
/// its steps under `effects: none` are certain to change refused first, then
/// its own scripts' declared operations admitted, as each call of them would
/// be, then its worker started if it runs JavaScript. A run refused as it
/// starts runs no step and no JavaScript, starts no worker and records none.
///
/// A child of a step already under `none` (`under_none`) isn't checked for
/// what it would change: its run's start checked it with that step's
/// unconditional closure. Conditional steps and an agent's choices are
/// decided by their own admission when selected.
pub(crate) fn start<A>(
    runtime: &crate::Runtime<A>,
    workflow_dir: &std::path::Path,
    workflow: &Workflow,
    under_none: bool,
) -> Result<Start, RuntimeError>
where
    A: crate::SkillAdapter,
{
    let changes = if under_none {
        None
    } else {
        crate::execution::engine::wall::refusal(runtime, workflow_dir, workflow)?
    };
    let refusal = match changes {
        Some(refusal) => Some(refusal),
        None => {
            crate::execution::engine::declared_operations_refusal(runtime, workflow_dir, workflow)?
        }
    };
    if let Some(refusal) = refusal {
        return Ok(Start {
            implementation: runtime_alone(),
            refusal: Some(refusal),
        });
    }
    Ok(Start {
        implementation: of_run(workflow, runtime.javascript(), &runtime.options().env)?,
        refusal: None,
    })
}

/// The implementation a run of `workflow` under `env` runs on: this runtime,
/// and the worker it runs its JavaScript on, if it runs any.
fn of_run(
    workflow: &Workflow,
    javascript: &JavaScriptAdapter,
    env: &BTreeMap<String, String>,
) -> Result<RunImplementation, RuntimeError> {
    Ok(implementation(
        worker(workflow, javascript, env)?.map(Into::into),
    ))
}

/// The digest of the worker a run of `workflow` runs its JavaScript on:
/// started now on `javascript`'s session, which keeps it for the run's first
/// call to it, when its steps run JavaScript; the one this runtime was built
/// beside when a turn may be offered `script`; none, and no worker started,
/// for a run that runs none.
fn worker(
    workflow: &Workflow,
    javascript: &JavaScriptAdapter,
    env: &BTreeMap<String, String>,
) -> Result<Option<String>, RuntimeError> {
    match (worker_of(workflow), expected_worker()) {
        (Worker::None, _) => Ok(None),
        (Worker::Offered, Some(worker)) => Ok(Some(worker.to_owned())),
        (Worker::Runs | Worker::Offered, _) => javascript.worker_digest(env).map(Some),
    }
}

/// The implementation a run of `workflow` would record, decided without
/// starting anything: this runtime, and the worker its sources were built
/// beside when the run may run JavaScript. None when its steps run
/// JavaScript and this build doesn't know that worker's sources.
pub(crate) fn expected(workflow: &Workflow) -> Option<RunImplementation> {
    match worker_of(workflow) {
        Worker::None => Some(runtime_alone()),
        Worker::Runs | Worker::Offered => {
            expected_worker().map(|worker| implementation(Some(worker.into())))
        }
    }
}

/// This runtime alone: the implementation of a run that runs no JavaScript
/// now.
pub(crate) fn runtime_alone() -> RunImplementation {
    implementation(None)
}

fn implementation(worker: Option<NonEmptyString>) -> RunImplementation {
    RunImplementation {
        runtime: env!("RUNX_RUNTIME_SOURCE_DIGEST").into(),
        worker,
    }
}

/// The digest of the worker's sources this runtime was built beside; none
/// for a build without them to hand.
pub(crate) fn expected_worker() -> Option<&'static str> {
    option_env!("RUNX_JS_WORKER_SOURCE_DIGEST")
}

/// Why this runx can't go on with a run started under `started`, decided
/// from its record alone: its runtime, and the worker it was built beside
/// when the run ran JavaScript, are other than the ones that started it.
pub(crate) fn continuing(started: &RunImplementation) -> Option<String> {
    let current = implementation(
        started
            .worker
            .as_ref()
            .and(expected_worker())
            .map(Into::into),
    );
    refusal(started, &current)
}

pub(crate) const IN_FLIGHT: &str =
    "a run with an act in flight resumes only under the implementation that started it";

/// How the implementation a run started under differs from `current`, when
/// it does: a run with an act in flight resumes only under the one that
/// started it.
pub(crate) fn refusal(started: &RunImplementation, current: &RunImplementation) -> Option<String> {
    let describe = |implementation: &RunImplementation| match &implementation.worker {
        Some(worker) => format!("runtime {}, worker {worker}", implementation.runtime),
        None => format!("runtime {}, no worker", implementation.runtime),
    };
    (started != current).then(|| {
        format!(
            "the run was started by {} and this runx is {}; {IN_FLIGHT}",
            describe(started),
            describe(current)
        )
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use runx_contracts::RunImplementation;

    use super::{implementation, refusal};

    mod digest {
        include!("../source_digest.rs");
    }

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn write(path: &Path, text: &str) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, text)
    }

    /// The digest reads the crate and the workspace crates it depends on, all
    /// but what no binary is built from, so the same tree gives the same
    /// digest twice, a change to a dependency's source another, and a change
    /// to a test, or to a crate it doesn't depend on, none.
    #[test]
    fn the_same_sources_give_the_same_digest_and_a_changed_one_another() -> TestResult {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        write(&root.join("Cargo.toml"), "[workspace]\n")?;
        write(
            &root.join("runx-app/Cargo.toml"),
            "[package]\nname = \"runx-app\"\n\n[dependencies]\nrunx-lib.workspace = true\nserde = \"1\"\n\n[dev-dependencies]\nrunx-other.workspace = true\n",
        )?;
        write(&root.join("runx-app/src/main.rs"), "fn main() {}\n")?;
        write(&root.join("runx-app/assets/voice.md"), "speak\n")?;
        write(&root.join("runx-app/tests/it.rs"), "#[test] fn it() {}\n")?;
        write(
            &root.join("runx-lib/Cargo.toml"),
            "[package]\nname = \"runx-lib\"\n",
        )?;
        write(&root.join("runx-lib/src/lib.rs"), "pub fn one() {}\n")?;
        write(
            &root.join("runx-other/Cargo.toml"),
            "[package]\nname = \"runx-other\"\n",
        )?;
        write(&root.join("runx-other/src/lib.rs"), "pub fn two() {}\n")?;
        let app = root.join("runx-app");
        let (first, _) = digest::source_digest(&app)?;
        assert_eq!(
            digest::source_digest(&app)?.0,
            first,
            "the same tree, the same digest"
        );
        write(
            &root.join("runx-app/tests/it.rs"),
            "#[test] fn changed() {}\n",
        )?;
        write(&root.join("runx-other/src/lib.rs"), "pub fn three() {}\n")?;
        assert_eq!(
            digest::source_digest(&app)?.0,
            first,
            "a test, and a crate it doesn't build from, change nothing"
        );
        write(&root.join("runx-app/assets/voice.md"), "whisper\n")?;
        let embedded = digest::source_digest(&app)?.0;
        assert_ne!(embedded, first, "a file the crate embeds is its source");
        write(&root.join("runx-lib/src/lib.rs"), "pub fn changed() {}\n")?;
        assert_ne!(
            digest::source_digest(&app)?.0,
            embedded,
            "a dependency's source is the binary's"
        );
        Ok(())
    }

    #[test]
    fn a_resume_under_another_implementation_names_both() {
        let now = implementation(Some("sha256:worker".into()));
        assert_eq!(refusal(&now, &now), None);
        let earlier = RunImplementation {
            runtime: "sha256:earlier".into(),
            worker: now.worker.clone(),
        };
        let refused = refusal(&earlier, &now).unwrap_or_default();
        assert!(
            refused.contains("runtime sha256:earlier") && refused.contains(now.runtime.as_str()),
            "{refused}"
        );
    }
}
