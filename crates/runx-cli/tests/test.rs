use std::fs;
use std::process::Command;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

#[test]
fn package_mode_runs_every_test_in_tests() -> TestResult {
    let root = crate::support::temp_root("runx-package-test-union");
    let skill_dir = root.join("skill");
    let receipt_dir = root.join("receipts");
    write_process_tool_skill(&skill_dir)?;
    fs::write(
        skill_dir.join("tests/conventional.yaml"),
        r#"
name: conventional
method: default
expect:
  status: sealed
  output:
    subset:
      ok: true
"#,
    )?;

    let output = unsigned_runx_command()?
        .args([
            "test",
            skill_dir.to_str().ok_or("non-utf8 skill dir")?,
            "--receipt-dir",
            receipt_dir.to_str().ok_or("non-utf8 receipt dir")?,
            "--json",
        ])
        .output()?;

    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let report = serde_json::from_slice::<serde_json::Value>(&output.stdout)?;
    assert_eq!(report["status"], "passed");
    assert_eq!(report["case_count"], 2);
    let names = report["cases"]
        .as_array()
        .ok_or("missing cases")?
        .iter()
        .map(|case| case["name"].clone())
        .collect::<Vec<_>>();
    assert!(names.contains(&serde_json::Value::String("smoke".to_owned())));
    assert!(names.contains(&serde_json::Value::String("conventional".to_owned())));
    let stored_receipts = fs::read_dir(&receipt_dir)?
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("sha256-") && name.ends_with(".json"))
        })
        .count();
    // Each case seals its workflow receipt and its one step receipt.
    assert_eq!(stored_receipts, 4, "every test's receipts persist");
    Ok(())
}

#[test]
fn package_mode_keeps_default_receipts_after_isolated_replay() -> TestResult {
    let root = crate::support::temp_root("runx-package-test-default-receipts");
    let skill_dir = root.join("skill");
    let project = root.join(".runx");
    let receipt_dir = project.join("test-receipts");
    fs::create_dir_all(&skill_dir)?;
    write_process_tool_skill(&skill_dir)?;

    let output = unsigned_runx_command()?
        .env("RUNX_CWD", &root)
        .env("RUNX_PROJECT_DIR", &project)
        .args([
            "test",
            skill_dir.to_str().ok_or("non-utf8 skill dir")?,
            "--json",
        ])
        .output()?;

    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let report = serde_json::from_slice::<serde_json::Value>(&output.stdout)?;
    let receipt_id = report["receipt_ids"]
        .as_array()
        .and_then(|ids| ids.first())
        .and_then(serde_json::Value::as_str)
        .ok_or("missing receipt id")?;
    let file_name = format!(
        "sha256-{}.json",
        receipt_id
            .strip_prefix("sha256:")
            .ok_or("invalid receipt id")?
    );

    assert!(receipt_dir.join(file_name).is_file());
    assert!(receipt_dir.join("index.jsonl").is_file());
    // A case's scratch is never the project's: nothing is left under its state.
    assert!(!root.join(".runx/test").exists());
    Ok(())
}

#[test]
fn package_mode_persists_complete_nested_receipt_lineage() -> TestResult {
    let root = crate::support::temp_root("runx-package-test-nested-receipts");
    let skill_dir = root.join("parent");
    let child_dir = root.join("child");
    let receipt_dir = root.join("receipts");
    fs::create_dir_all(skill_dir.join("tests"))?;
    write_nested_test_parent(&skill_dir)?;
    write_process_tool_skill(&child_dir)?;
    fs::write(
        skill_dir.join("tests/conventional.yaml"),
        r#"
name: nested-conventional
method: default
expect:
  status: sealed
"#,
    )?;

    for _ in 0..2 {
        let output = unsigned_runx_command()?
            .args([
                "test",
                skill_dir.to_str().ok_or("non-utf8 skill dir")?,
                "--receipt-dir",
                receipt_dir.to_str().ok_or("non-utf8 receipt dir")?,
                "--json",
            ])
            .output()?;
        assert_eq!(
            output.status.code(),
            Some(0),
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    for entry in fs::read_dir(&receipt_dir)? {
        let path = entry?.path();
        if !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("sha256-") && name.ends_with(".json"))
        {
            continue;
        }
        let receipt = serde_json::from_slice::<serde_json::Value>(&fs::read(&path)?)?;
        for child in receipt["lineage"]["children"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let child_id = child["uri"]
                .as_str()
                .and_then(|uri| uri.strip_prefix("runx:receipt:"))
                .ok_or("invalid child receipt reference")?;
            let child_path = receipt_dir.join(format!(
                "sha256-{}.json",
                child_id
                    .strip_prefix("sha256:")
                    .ok_or("invalid child receipt id")?
            ));
            let stored = serde_json::from_slice::<serde_json::Value>(&fs::read(child_path)?)?;
            assert_eq!(child["locator"], stored["digest"]);
        }
    }
    Ok(())
}

#[test]
fn inline_test_rejects_receipt_expectation_drift() -> TestResult {
    assert_inline_expectation_fails(
        "receipt:\n    schema: runx.receipt.v1\n    state: deferred",
        "expect.receipt.state",
    )
}

#[test]
fn inline_test_rejects_step_expectation_drift() -> TestResult {
    assert_inline_expectation_fails("steps: [missing-step]", "expect.steps")
}

#[test]
fn inline_test_rejects_step_output_expectation_drift() -> TestResult {
    assert_inline_expectation_fails(
        "step_outputs:\n    run:\n      subset:\n        status: expected",
        "expect.step_outputs.run.subset.status",
    )
}

/// Every test seals under the fixture identity: the caller's signing
/// variables, even a partial set, never reach a case.
#[test]
fn package_test_seals_under_the_fixture_identity_whatever_the_signer_env() -> TestResult {
    let root = crate::support::temp_root("runx-inline-test-signer");
    let skill_dir = root.join("skill");
    let receipt_dir = root.join("receipts");
    fs::create_dir_all(&skill_dir)?;
    write_process_tool_skill(&skill_dir)?;

    let mut command = unsigned_runx_command()?;
    command.env("RUNX_RECEIPT_SIGN_KID", "partial-explicit-key");
    let output = command
        .args([
            "test",
            skill_dir.to_str().ok_or("non-utf8 skill dir")?,
            "--receipt-dir",
            receipt_dir.to_str().ok_or("non-utf8 receipt dir")?,
            "--json",
        ])
        .output()?;

    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = serde_json::from_slice::<serde_json::Value>(&output.stdout)?;
    assert_eq!(report["status"], "passed");

    Ok(())
}

/// A host that refuses host processes, as a registry running a publisher's
/// test does, never runs the package's process tool, and its case's own
/// environment cannot lift the refusal.
#[test]
fn a_refusing_host_never_runs_a_packages_process_tool() -> TestResult {
    let root = crate::support::temp_root("runx-run-refuses-processes");
    let skill_dir = root.join("skill");
    fs::create_dir_all(&skill_dir)?;
    write_process_tool_skill(&skill_dir)?;

    let output = unsigned_runx_command()?
        .env(
            "RUNX_HOSTED_WORKSPACE_POLICY_JSON",
            r#"{"refuseHostProcesses":true}"#,
        )
        .args([
            "test",
            skill_dir.to_str().ok_or("non-utf8 skill dir")?,
            "--receipt-dir",
            root.join("receipts")
                .to_str()
                .ok_or("non-utf8 receipt dir")?,
            "--json",
        ])
        .output()?;

    assert_eq!(output.status.code(), Some(1));
    let report = serde_json::from_slice::<serde_json::Value>(&output.stdout)?;
    assert_eq!(report["status"], "failed");
    assert!(
        report["cases"]
            .to_string()
            .contains("starts no trusted host process"),
        "{report}"
    );
    Ok(())
}

#[test]
fn standalone_fixture_persists_to_requested_store() -> TestResult {
    let root = crate::support::temp_root("runx-standalone-test-receipts");
    let skill_dir = root.join("skill");
    let receipt_dir = root.join(".runx/receipts");
    write_process_tool_skill(&skill_dir)?;
    let fixture_path = skill_dir.join("tests/standalone.yaml");
    fs::write(
        &fixture_path,
        r#"
name: standalone
method: default
expect:
  status: sealed
  output:
    subset:
      ok: true
"#,
    )?;

    let output = unsigned_runx_command()?
        .args([
            "test",
            fixture_path.to_str().ok_or("non-utf8 fixture path")?,
            "--receipt-dir",
            receipt_dir.to_str().ok_or("non-utf8 receipt dir")?,
            "--json",
        ])
        .output()?;

    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt = serde_json::from_slice::<serde_json::Value>(&output.stdout)?;
    let receipt_id = receipt["id"].as_str().ok_or("missing receipt id")?;
    let receipt_path = receipt_dir.join(format!(
        "sha256-{}.json",
        receipt_id
            .strip_prefix("sha256:")
            .ok_or("invalid receipt id")?
    ));
    assert!(receipt_path.is_file());
    assert!(receipt_dir.join("index.jsonl").is_file());
    Ok(())
}

/// A package that keeps words on `private`: every call there needs a term, so
/// only a test that states the run's authority can keep any.
const KEEPER: &str = r#"minimum_runx: 0.12.0
methods:
  keep:
    inputs:
      text: {type: string}
    steps:
      - id: before
        operation: private/key.inspect
        inputs: {stream: "said:personal", key: words}
      - id: append
        operation: private/events.append
        idempotency_key: keep-1
        inputs:
          stream: "said:personal"
          key: words
          expected_version: $steps.before.provider_operation.result.version
          type: words.kept
          data: {text: $input.text}
"#;

/// The run's authority, as a host states it: one term on `private`, reading
/// and writing the keeper's words.
const KEEPER_AUTHORITY: &str = r#"  authority:
    delegations:
      - connector: private
        terms:
          - verbs: [read, write]
            bounds:
              operations: ["private/*"]
              scopes: [store.read, store.append]
              targets: ["project:keeper/said:*"]
              packages: ["project:keeper"]
"#;

#[test]
fn a_test_that_states_the_runs_authority_runs_under_it() -> TestResult {
    let root = crate::support::temp_root("runx-package-test-authority");
    let skill_dir = root.join("keeper");
    fs::create_dir_all(skill_dir.join("tests"))?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: keeper\ndescription: Keeps words.\n---\n# Keeper\n",
    )?;
    fs::write(skill_dir.join("run.yaml"), KEEPER)?;
    // Granted a term on private, the words are kept.
    fs::write(
        skill_dir.join("tests/granted.yaml"),
        format!(
            r#"name: granted
method: keep
inputs: {{text: I take my tea black.}}
setup:
{KEEPER_AUTHORITY}expect:
  status: sealed
  step_outputs:
    append:
      subset:
        provider_operation:
          result: {{operation: events.append, status: committed, stream: "project:keeper/said:personal", version: 1}}
"#
        ),
    )?;
    // Stating none, its first private call is refused and nothing is kept.
    fs::write(
        skill_dir.join("tests/refused.yaml"),
        "name: refused\nmethod: keep\ninputs: {text: I take my tea black.}\nexpect:\n  status: policy_denied\n",
    )?;

    let output = unsigned_runx_command()?
        .args([
            "test",
            skill_dir.to_str().ok_or("non-utf8 skill dir")?,
            "--receipt-dir",
            root.join("receipts")
                .to_str()
                .ok_or("non-utf8 receipt dir")?,
            "--json",
        ])
        .output()?;
    let report = serde_json::from_slice::<serde_json::Value>(&output.stdout)?;
    assert_eq!(report["status"], "passed", "{report}");
    assert_eq!(report["case_count"], 2, "{report}");
    Ok(())
}

#[expect(
    clippy::disallowed_methods,
    reason = "a test reads the environment it runs in, never a run's"
)]
fn unsigned_runx_command() -> TestResult<Command> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_runx"));
    command.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    command.env("NO_COLOR", "1");
    command.current_dir(crate::support::repo_root()?);
    crate::support::isolate_project(&mut command);
    Ok(command)
}

fn write_process_tool_skill(skill_dir: &std::path::Path) -> TestResult {
    fs::create_dir_all(skill_dir.join("tests"))?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: test-hint\ndescription: test-hint fixture.\n---\n# Test Hint\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        r#"
version: "0.1.0"
minimum_runx: 0.12.0

methods:
  default:
    steps:
      - id: default
        tool: {command: sh, args: [-c, 'printf "{\"ok\":true}"']}
        outputs:
          ok: {type: boolean}
"#,
    )?;
    fs::write(
        skill_dir.join("tests/smoke.yaml"),
        "name: smoke\nmethod: default\nexpect:\n  status: sealed\n",
    )?;
    Ok(())
}

fn write_nested_test_parent(skill_dir: &std::path::Path) -> TestResult {
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: test-parent\ndescription: test-parent fixture.\n---\n# Test Parent\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        r#"
version: "0.1.0"
minimum_runx: 0.12.0

methods:
  default:
    result_from: [nested]
    steps:
      - id: nested
        skill: ../child#default
"#,
    )?;
    Ok(())
}

fn assert_inline_expectation_fails(expectation: &str, expected_field: &str) -> TestResult {
    let root = crate::support::temp_root("runx-inline-test-negative");
    let skill_dir = root.join("skill");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: test-negative\ndescription: test-negative fixture.\n---\n# Test Negative\n",
    )?;
    fs::write(
        skill_dir.join("run.yaml"),
        r#"
version: "0.1.0"
minimum_runx: 0.12.0
methods:
  default:
    result_from: [run]
    steps:
      - id: run
        tool: {command: sh, args: [-c, 'printf "{\"ok\":true}"']}
        outputs:
          ok: {type: boolean}
"#,
    )?;
    fs::create_dir_all(skill_dir.join("tests"))?;
    fs::write(
        skill_dir.join("tests/rejects-drift.yaml"),
        format!("name: rejects-drift\nexpect:\n  {expectation}\n"),
    )?;

    let output = unsigned_runx_command()?
        .args([
            "test",
            skill_dir.to_str().ok_or("non-utf8 skill dir")?,
            "--json",
        ])
        .output()?;

    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let report = serde_json::from_slice::<serde_json::Value>(&output.stdout)?;
    assert_eq!(report["status"], "failed");
    assert!(
        report["cases"].as_array().is_some_and(|cases| cases
            .iter()
            .any(|case| case["failures"].to_string().contains(expected_field))),
        "missing expected assertion field {expected_field}: {report}"
    );
    Ok(())
}

/// Makes `root` a project holding `fixtures/skills/compute-job`, a
/// one-script method whose script declares `fixture/compute/jobs.start`, and
/// the kernel fixture connector it declares.
fn compute_job_project(root: &std::path::Path) -> TestResult<std::path::PathBuf> {
    crate::support::plugin_with_fixture_connectors(root, &["fixture/compute"])?;
    let skill = root.join("skills/compute-job");
    crate::support::copy_dir(
        &crate::support::repo_root()?.join("fixtures/skills/compute-job"),
        &skill,
    )?;
    fs::create_dir_all(root.join("home"))?;
    Ok(skill)
}

/// `runx test <case>` in `root`, which passes, with the receipt it sealed
/// and what the process counted.
fn tested_and_counted(
    root: &std::path::Path,
    case: &std::path::Path,
) -> TestResult<(serde_json::Value, serde_json::Value)> {
    let counts = root.join("counts.json");
    let output = crate::support::unsigned_runx_command_at(root)
        .env("RUNX_CWD", root)
        .env("RUNX_PERF_COUNTS_PATH", &counts)
        .args([
            "test",
            case.to_str().ok_or("non-utf8 case path")?,
            "--receipt-dir",
            root.join(".runx/receipts")
                .to_str()
                .ok_or("non-utf8 receipt dir")?,
            "--json",
        ])
        .output()?;
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok((
        serde_json::from_slice(&output.stdout)?,
        serde_json::from_slice(&fs::read(&counts)?)?,
    ))
}

/// A script's declared operations are admitted before it runs, as an
/// operation step's operation is: with no grant for `fixture/compute`, the
/// one-script method is refused `policy_denied`, and no worker starts.
#[test]
fn a_script_whose_declared_operation_has_no_grant_is_refused_before_its_worker_starts() -> TestResult
{
    let root = crate::support::temp_root("runx-script-operation-no-grant");
    let skill = compute_job_project(&root)?;
    let (receipt, counts) =
        tested_and_counted(&root, &skill.join("tests/needs-a-compute-grant.yaml"))?;
    // Refused as an operation step's operation is, with its reason.
    assert_eq!(receipt["seal"]["outcome"], "blocked", "{receipt}");
    assert_eq!(receipt["seal"]["reason"], "authority_denied", "{receipt}");
    assert_eq!(counts["process_spawns"], 0, "no worker started: {counts}");
    Ok(())
}

/// The same method under the case's grant runs its script, whose operation
/// is admitted as it's made.
#[test]
fn a_script_whose_declared_operation_has_a_grant_runs() -> TestResult {
    let root = crate::support::temp_root("runx-script-operation-grant");
    let skill = compute_job_project(&root)?;
    let (receipt, counts) =
        tested_and_counted(&root, &skill.join("tests/starts-under-the-case-grant.yaml"))?;
    assert_eq!(receipt["seal"]["outcome"], "completed", "{receipt}");
    assert_eq!(
        counts["process_spawns"], 1,
        "the script ran on its worker: {counts}"
    );
    Ok(())
}

/// A connector of a search slot, by name: priced or free, needing a key or
/// none, answering on its own fixture host.
fn slot_connector(name: &str, priced: bool, keyed: bool) -> String {
    let host = format!("{name}.fixture.invalid");
    let (auth, placement, credentials, bearer) = if keyed {
        (
            format!(
                "  credentials:\n    api_key:\n      kind: api_key\n      fields: [{{name: api_key, label: key}}]\n      delivery: {{env: {}_API_KEY}}\n      audience: [{host}]\n",
                name.to_uppercase()
            ),
            "credentials",
            "    credentials: [api_key]\n",
            "        auth: {api_key: {type: bearer, field: api_key}}\n",
        )
    } else {
        ("  none: {}\n".to_owned(), "none", "", "")
    };
    let cost = if priced {
        format!(
            "    cost: {{usd_micro: 14000, per: request, source: docs, source_url: 'https://{host}/pricing'}}\n"
        )
    } else {
        "    cost: {usd_micro: 0, per: request, source: observed}\n".to_owned()
    };
    format!(
        "schema: runx.connector.v1\nname: {name}\ntitle: {name}\ndescription: Search one fixture.\nauth:\n{auth}placements:\n  local:\n    auth: [{placement}]\noperations:\n  search.query:\n    description: Search one fixture.\n    verb: read\n    scopes: [search.read]\n{credentials}{cost}    target: {{template: 'https://{host}/search'}}\n    input_schema: {{type: object, additionalProperties: false, required: [query], properties: {{query: {{type: string, minLength: 1}}}}}}\n    result_fields: [search]\n    implementation:\n      http:\n        allowed_hosts: [{host}]\n{bearer}        requests:\n          - http_method: GET\n            url: https://{host}/search\n            query: {{q: {{$argument: /query}}}}\n"
    )
}

/// A recorded answer from the connector `name`'s host, in the slot's format.
fn slot_answer(name: &str) -> String {
    format!(
        "providers:\n  http:\n  - request: {{method: GET, url: 'https://{name}.fixture.invalid/search?q=rust', body: none}}\n    response:\n      status: 200\n      headers: {{content-type: application/json}}\n      body: '{{\"results\":[{{\"url\":\"https://{name}.test/a\",\"title\":\"From {name}\"}}]}}'\n"
    )
}

/// A slot several connectors fill, with no choice, is served by the first in
/// its order that can serve the call: one that isn't connected, or whose quote
/// the run's money limit doesn't cover, is passed over without asking the
/// person anything, and the receipt says why. With none able to serve, the
/// call waits on connecting the first that charges nothing, never on a paid
/// one's key.
#[test]
fn a_slot_is_served_by_its_first_connector_that_can_serve() -> TestResult {
    let root = crate::support::temp_root("runx-slot-order");
    for (name, priced, keyed) in [
        ("paid", true, true),
        ("free", false, false),
        ("nearby", false, true),
    ] {
        fs::create_dir_all(root.join("connectors").join(name))?;
        fs::write(
            root.join("connectors").join(name).join("connector.yaml"),
            slot_connector(name, priced, keyed),
        )?;
    }
    fs::create_dir_all(root.join("home"))?;
    let skill = |name: &str,
                 from: &str,
                 cases: &[(&str, String)]|
     -> TestResult<std::path::PathBuf> {
        let dir = root.join("skills").join(name);
        fs::create_dir_all(dir.join("tests"))?;
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Finds things.\n---\n# Finder\n"),
        )?;
        fs::write(
            dir.join("run.yaml"),
            format!(
                "version: \"0.1.0\"\nminimum_runx: 0.12.0\nconnectors:\n  find:\n    from: [{from}]\nmethods:\n  find:\n    inputs:\n      query: {{type: string}}\n    result_from: [find]\n    steps:\n      - id: find\n        operation: find/search.query\n        inputs:\n          query: $input.query\n"
            ),
        )?;
        for (case, body) in cases {
            fs::write(dir.join("tests").join(format!("{case}.yaml")), body)?;
        }
        Ok(dir)
    };
    let served_by = |name: &str| {
        format!(
            "  status: sealed\n  step_outputs:\n    find:\n      subset:\n        provider_operation:\n          result:\n            search: {{results: [{{url: 'https://{name}.test/a', title: From {name}}}]}}\n"
        )
    };
    let finder = skill(
        "finder",
        "paid, free",
        &[
            (
                "unconnected",
                format!(
                    "name: unconnected\nmethod: find\ninputs: {{query: rust}}\n{}expect:\n{}",
                    slot_answer("free"),
                    served_by("free")
                ),
            ),
            (
                "no-limit",
                format!(
                    "name: no-limit\nmethod: find\ninputs: {{query: rust}}\nsetup:\n  credentials: [paid]\nenv:\n  PAID_API_KEY: fixture-key\n{}expect:\n{}",
                    slot_answer("free"),
                    served_by("free")
                ),
            ),
            (
                "covered",
                format!(
                    "name: covered\nmethod: find\ninputs: {{query: rust}}\nsetup:\n  credentials: [paid]\n  authority:\n    max_spend_micro_usd: 14000\nenv:\n  PAID_API_KEY: fixture-key\n{}expect:\n{}",
                    slot_answer("paid"),
                    served_by("paid")
                ),
            ),
        ],
    )?;
    let keyed = skill(
        "keyed-finder",
        "paid, nearby",
        &[(
            "none-can-serve",
            "name: none-can-serve\nmethod: find\ninputs: {query: rust}\nexpect:\n  status: needs_setup\n".to_owned(),
        )],
    )?;
    for (dir, cases) in [(&finder, 3), (&keyed, 1)] {
        let receipts = root
            .join("receipts")
            .join(dir.file_name().ok_or("no skill name")?);
        let output = crate::support::unsigned_runx_command_at(&root)
            .env("RUNX_CWD", &root)
            .args([
                "test",
                dir.to_str().ok_or("non-utf8 skill dir")?,
                "--receipt-dir",
                receipts.to_str().ok_or("non-utf8 receipt dir")?,
                "--json",
            ])
            .output()?;
        let report =
            serde_json::from_slice::<serde_json::Value>(&output.stdout).map_err(|error| {
                format!(
                    "{error}\nstdout:\n{}\nstderr:\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                )
            })?;
        assert_eq!(report["status"], "passed", "{report:#}");
        assert_eq!(report["case_count"], cases, "{report}");
    }
    // With none able to serve, the run waits on the person connecting any
    // one of the slot's connectors, each in its order, with what it costs and
    // how it would be connected.
    let output = crate::support::unsigned_runx_command_at(&root)
        .env("RUNX_CWD", &root)
        .args([
            "skill",
            keyed.to_str().ok_or("non-utf8 skill dir")?,
            "--input",
            "query=rust",
            "--json",
        ])
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let run = serde_json::from_str::<serde_json::Value>(
        stdout
            .get(stdout.find('{').ok_or("no run json")?..)
            .ok_or("no run json")?,
    )?;
    let request = serde_json::from_slice::<serde_json::Value>(&fs::read(
        run["requests"][0]["artifact"]["path"]
            .as_str()
            .ok_or("the run waits on no request")?,
    )?)?;
    assert_eq!(request["kind"], "setup", "{request:#}");
    let slot = &request["requirements"][0];
    assert_eq!(slot["kind"], "slot", "{request:#}");
    assert_eq!(slot["slot"], "find", "{request:#}");
    assert_eq!(slot["choices"][0]["connector"], "paid", "{request:#}");
    assert_eq!(
        slot["choices"][0]["cost"]["usd_micro"], 14000,
        "{request:#}"
    );
    assert_eq!(slot["choices"][1]["connector"], "nearby", "{request:#}");
    for choice in slot["choices"].as_array().ok_or("no choices")? {
        assert!(
            choice["setup"]["binding"].is_object(),
            "each is connectable: {choice:#}"
        );
    }
    // The receipts say which connector each search passed over, and why.
    let mut said = String::new();
    for entry in walk(&root.join("receipts").join("finder"))? {
        said.push_str(&fs::read_to_string(entry)?);
    }
    assert!(
        said.contains("runx:connector_operation:paid/search.query"),
        "paid is named as passed over"
    );
    assert!(said.contains("passed over:"), "with why: {said}");
    Ok(())
}

fn walk(dir: &std::path::Path) -> TestResult<Vec<std::path::PathBuf>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            files.extend(walk(&path)?);
        } else {
            files.push(path);
        }
    }
    Ok(files)
}
