use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use runx_contracts::{Receipt, ReceiptIssuerType};
use runx_runtime::{
    Ed25519ReceiptSigner, KernelStore, LocalReceiptStore,
    RUNX_RECEIPT_SIGN_ED25519_SEED_BASE64_ENV, RUNX_RECEIPT_SIGN_ISSUER_TYPE_ENV,
    RUNX_RECEIPT_SIGN_KID_ENV, RunLog, RuntimeOptions, RuntimeReceiptSignatureConfig,
    RuntimeReceiptSignaturePolicy, RuntimeReceiptSigningError,
};

static FIXTURE_SIGNATURE: LazyLock<
    Result<RuntimeReceiptSignatureConfig, RuntimeReceiptSigningError>,
> = LazyLock::new(RuntimeReceiptSignatureConfig::fixture);

/// The public fixture identity: what a replayed test case seals under.
pub(crate) fn fixture_signature()
-> Result<&'static RuntimeReceiptSignatureConfig, RuntimeReceiptSigningError> {
    FIXTURE_SIGNATURE.as_ref().map_err(Clone::clone)
}

/// Seal under, and check against, the fixture identity.
pub(crate) fn fixture_policy()
-> Result<RuntimeReceiptSignaturePolicy<'static>, RuntimeReceiptSigningError> {
    fixture_signature().map(RuntimeReceiptSignatureConfig::signature_policy)
}

pub(crate) const TEST_SIGNING_KID: &str = "runx-runtime-prod-fixture-key";
pub(crate) const TEST_SIGNING_SEED_BASE64: &str = "QkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkI=";
pub(crate) const TEST_SIGNING_ISSUER_TYPE: &str = "hosted";

/// The workflow `method` of the package at `dir` runs: its steps, as the
/// package's `run.yaml` declares them.
pub(crate) fn method_workflow(
    dir: &Path,
    method: &str,
) -> Result<runx_parser::Workflow, Box<dyn std::error::Error>> {
    let loaded = runx_runtime::load_validated_skill_package(dir)?;
    let profile = loaded
        .package
        .profiles
        .get(runx_parser::PROFILE_FILE)
        .ok_or("the package declares a run.yaml")?;
    Ok(profile
        .methods
        .get(method)
        .ok_or_else(|| format!("the package declares method {method}"))?
        .workflow
        .clone())
}

/// The workflow of the one method `run_yaml` declares, read as the
/// `run.yaml` of the package `skill`.
pub(crate) fn run_yaml_workflow(
    skill: &str,
    run_yaml: &str,
) -> Result<runx_parser::Workflow, Box<dyn std::error::Error>> {
    let manifest = runx_parser::validate_method_manifest(
        skill,
        runx_parser::parse_method_manifest_yaml(run_yaml)?,
    )?;
    Ok(manifest
        .default_method()
        .ok_or_else(|| format!("{skill}'s run.yaml declares one method"))?
        .workflow
        .clone())
}

pub(crate) fn write_test_skill_package(
    dir: &Path,
    manual: &str,
    profile: &str,
) -> Result<(), std::io::Error> {
    fs::create_dir_all(dir)?;
    fs::write(dir.join("SKILL.md"), manual)?;
    fs::write(dir.join("run.yaml"), profile)
}

pub(crate) fn test_signing_env() -> BTreeMap<String, String> {
    [
        (
            RUNX_RECEIPT_SIGN_KID_ENV.to_owned(),
            TEST_SIGNING_KID.to_owned(),
        ),
        (
            RUNX_RECEIPT_SIGN_ED25519_SEED_BASE64_ENV.to_owned(),
            TEST_SIGNING_SEED_BASE64.to_owned(),
        ),
        (
            RUNX_RECEIPT_SIGN_ISSUER_TYPE_ENV.to_owned(),
            TEST_SIGNING_ISSUER_TYPE.to_owned(),
        ),
    ]
    .into_iter()
    .collect()
}

pub(crate) fn insert_test_signing_env(env: &mut BTreeMap<String, String>) {
    for (key, value) in test_signing_env() {
        env.entry(key).or_insert(value);
    }
}

/// The hosted identity `test_signing_env` configures.
pub(crate) fn test_signature_config()
-> Result<RuntimeReceiptSignatureConfig, RuntimeReceiptSigningError> {
    Ed25519ReceiptSigner::from_seed_base64(
        TEST_SIGNING_KID,
        ReceiptIssuerType::Hosted,
        TEST_SIGNING_SEED_BASE64,
    )
    .map(RuntimeReceiptSignatureConfig::signing)
}

/// A started evaluation run recorded under `dir/.runx`.
pub(crate) fn run_in(dir: &Path, run_id: &str) -> Result<RunLog, Box<dyn std::error::Error>> {
    Ok(RunLog::evaluation(
        KernelStore::open(&dir.join(".runx"))?,
        run_id,
        "integration-test",
        "integration-test",
        "default",
        "2026-05-18T00:00:00Z",
    )?)
}

/// A started evaluation run in a kernel store of its own, discarded with the
/// guard.
pub(crate) fn scratch_run(
    run_id: &str,
) -> Result<(tempfile::TempDir, RunLog), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let log = RunLog::evaluation(
        KernelStore::open(root.path())?,
        run_id,
        "integration-test",
        "integration-test",
        "default",
        "2026-05-18T00:00:00Z",
    )?;
    Ok((root, log))
}

#[expect(
    clippy::disallowed_methods,
    reason = "a test reads the environment it runs in, never a run's"
)]
pub(crate) fn signed_runtime_options(
    run: RunLog,
) -> Result<RuntimeOptions, RuntimeReceiptSigningError> {
    Ok(RuntimeOptions::new(
        std::env::vars().collect(),
        test_signature_config()?,
        run,
    ))
}

/// A run sealed under the public fixture identity.
pub(crate) fn fixture_runtime_options(
    env: BTreeMap<String, String>,
    run: RunLog,
) -> Result<RuntimeOptions, RuntimeReceiptSigningError> {
    Ok(RuntimeOptions::new(
        env,
        RuntimeReceiptSignatureConfig::fixture()?,
        run,
    ))
}

pub(crate) fn read_test_signed_receipt(
    receipt_dir: &Path,
    receipt_id: &str,
) -> Result<Receipt, Box<dyn std::error::Error>> {
    let signature_config = test_signature_config()?;
    Ok(LocalReceiptStore::new(receipt_dir)
        .read_exact(receipt_id, signature_config.signature_policy())?)
}

/// The workflow receipt's first step receipt: where a one-step method's act lives.
pub(crate) fn read_test_first_step_receipt(
    receipt_dir: &Path,
    workflow_receipt: &Receipt,
) -> Result<Receipt, Box<dyn std::error::Error>> {
    let child = workflow_receipt
        .lineage
        .children
        .first()
        .ok_or("workflow receipt has no step receipt")?;
    let id = child
        .uri
        .strip_prefix("runx:receipt:")
        .ok_or("step receipt reference is not a receipt uri")?;
    read_test_signed_receipt(receipt_dir, id)
}

/// How many levels the receipt tree `receipt_id` heads holds below it, as
/// its receipts were sealed.
pub(crate) fn read_test_receipt_tree_depth(
    receipt_dir: &Path,
    receipt_id: &str,
) -> Result<usize, Box<dyn std::error::Error>> {
    let mut depth = 0;
    for child in &read_test_signed_receipt(receipt_dir, receipt_id)?
        .lineage
        .children
    {
        let id = child
            .uri
            .strip_prefix("runx:receipt:")
            .ok_or("a child reference is not a receipt uri")?;
        depth = depth.max(1 + read_test_receipt_tree_depth(receipt_dir, id)?);
    }
    Ok(depth)
}

/// Makes `root` a plugin holding copies of the kernel fixture connectors
/// `ids`, such as `fixture/chat`: how a project reaches connectors without a
/// registry. No test reaches a live provider connector.
pub(crate) fn plugin_with_fixture_connectors(root: &Path, ids: &[&str]) -> std::io::Result<()> {
    fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
        fs::create_dir_all(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            let target = to.join(entry.file_name());
            if entry.path().is_dir() {
                copy(&entry.path(), &target)?;
            } else {
                fs::copy(entry.path(), target)?;
            }
        }
        Ok(())
    }
    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/plugins/kernel/connectors");
    for id in ids {
        copy(&source.join(id), &root.join("connectors").join(id))?;
    }
    Ok(())
}

/// Bind a resume written by address alone (`{answers: {address: value},
/// approvals: {address: approved}}`) to the requests run `run_id` waits on
/// now, as a host binds it from its read of the run.
pub(crate) fn bind_resume(
    env: &BTreeMap<String, String>,
    cwd: &Path,
    run_id: &str,
    unbound: serde_json::Value,
) -> Result<runx_contracts::ResumeDocument, Box<dyn std::error::Error>> {
    let waiting = crate::support::at_once::read_run(env, cwd, run_id, None)?.waiting;
    let digest = |address: &str| {
        waiting
            .iter()
            .find(|request| request.address.as_str() == address)
            .map(|request| serde_json::Value::String(request.request_digest.to_string()))
            .ok_or_else(|| format!("run {run_id} waits on no request {address}"))
    };
    let mut bound = serde_json::Map::new();
    for (lane, entries) in unbound.as_object().into_iter().flatten() {
        let mut lane_entries = serde_json::Map::new();
        for (address, value) in entries.as_object().into_iter().flatten() {
            let mut entry =
                serde_json::Map::from_iter([("request_digest".to_owned(), digest(address)?)]);
            match (lane.as_str(), value) {
                ("approvals", serde_json::Value::Bool(approved)) => {
                    entry.insert("approved".to_owned(), serde_json::Value::Bool(*approved));
                }
                ("approvals", serde_json::Value::Object(decision)) => {
                    entry.extend(decision.clone());
                }
                _ => {
                    entry.insert("value".to_owned(), value.clone());
                }
            }
            lane_entries.insert(address.clone(), serde_json::Value::Object(entry));
        }
        bound.insert(lane.clone(), serde_json::Value::Object(lane_entries));
    }
    Ok(serde_json::from_value(serde_json::Value::Object(bound))?)
}

/// A turn's call as its agent reads it, from the record a call returns or
/// the view a status lists.
pub trait Viewed: std::fmt::Debug {
    fn viewed(&self) -> runx_contracts::TurnCallView;
}

impl Viewed for runx_contracts::TurnCallResult {
    fn viewed(&self) -> runx_contracts::TurnCallView {
        runx_contracts::TurnCallView::from(self)
    }
}

impl Viewed for runx_contracts::TurnCallView {
    fn viewed(&self) -> runx_contracts::TurnCallView {
        self.clone()
    }
}

/// The run reads a test makes as a command makes them: each at one moment
/// of the workspace's store, whose dependencies no one asks for.
pub(crate) mod at_once {
    use std::collections::BTreeMap;
    use std::path::Path;

    use runx_contracts::RunRead;
    use runx_runtime::run_record::{RunFilter, RunGlance, RunListing};
    use runx_runtime::{KernelStore, Read, RunRecordError, RunxPaths};

    fn reading<T>(
        env: &BTreeMap<String, String>,
        cwd: &Path,
        read: impl FnOnce(&Read<'_>) -> Result<T, RunRecordError>,
    ) -> Result<T, RunRecordError> {
        KernelStore::for_project(&RunxPaths::resolve(env, cwd))?.read(read)
    }

    pub(crate) fn read_run(
        env: &BTreeMap<String, String>,
        cwd: &Path,
        run_id: &str,
        after: Option<&str>,
    ) -> Result<RunRead, RunRecordError> {
        reading(env, cwd, |read| {
            runx_runtime::run_record::read_run(read, env, cwd, run_id, after)
        })
    }

    pub(crate) fn run_view(
        env: &BTreeMap<String, String>,
        cwd: &Path,
        run_id: &str,
    ) -> Result<runx_contracts::views::RunView, RunRecordError> {
        reading(env, cwd, |read| {
            runx_runtime::run_record::run_view(read, env, cwd, run_id)
        })
    }

    pub(crate) fn list_runs(
        env: &BTreeMap<String, String>,
        cwd: &Path,
        filter: &RunFilter,
    ) -> Result<RunListing, RunRecordError> {
        reading(env, cwd, |read| {
            runx_runtime::run_record::list_runs(read, env, cwd, filter)
        })
    }

    pub(crate) fn glance(
        env: &BTreeMap<String, String>,
        cwd: &Path,
        run_id: &str,
    ) -> Result<RunGlance, RunRecordError> {
        reading(env, cwd, |read| {
            runx_runtime::run_record::glance(read, run_id)
        })
    }
}
