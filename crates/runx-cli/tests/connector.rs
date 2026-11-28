use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Stdio;
use std::thread;

use crate::support::{
    fixture_path, plugin_with_fixture_connectors, temp_root, unsigned_runx_command_at,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A `forge` CLI that is signed out.
fn signed_out_forge(bin: &Path) -> TestResult {
    fs::create_dir_all(bin)?;
    let forge_cli = bin.join("forge");
    fs::write(
        &forge_cli,
        "#!/bin/sh\necho 'You are not signed in to the forge.' >&2\nexit 1\n",
    )?;
    fs::set_permissions(&forge_cli, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

fn runx(
    root: &Path,
    args: &[&str],
    stdin: Option<&str>,
) -> Result<(bool, serde_json::Value), Box<dyn std::error::Error>> {
    let mut child = unsigned_runx_command_at(root)
        .env("PATH", fixture_path(Some(&root.join("bin"))))
        .args(args)
        .arg("--json")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().ok_or("stdin was not piped")?;
    if let Some(stdin) = stdin {
        input.write_all(stdin.as_bytes())?;
    }
    drop(input);
    let output = child.wait_with_output()?;
    Ok((
        output.status.success(),
        serde_json::from_slice(&output.stdout)
            .map_err(|error| format!("{error}: {}", String::from_utf8_lossy(&output.stderr)))?,
    ))
}

fn connector(
    root: &Path,
    args: &[&str],
) -> Result<(bool, serde_json::Value), Box<dyn std::error::Error>> {
    runx(root, &[&["connector"], args].concat(), None)
}

/// Keep a forge token as the secret `operator`, bind the forge to it, and
/// return the instance that confirms.
fn stored_token(root: &Path) -> Result<String, Box<dyn std::error::Error>> {
    fs::create_dir_all(root.join(".runx"))?;
    let (ok, kept) = runx(
        root,
        &["secret", "set", "operator"],
        Some("forge_connector_test_token"),
    )?;
    assert!(ok, "{kept}");
    let (ok, set) = connector(
        root,
        &[
            "use",
            "fixture/forge",
            "--credential",
            "token",
            "--secret",
            "operator",
        ],
    )?;
    assert!(ok, "{set}");
    let instance = set["selected"]["instance_id"]
        .as_str()
        .ok_or("the secret confirmed no instance")?;
    assert!(instance.starts_with("secret."), "{set}");
    Ok(instance.to_owned())
}

#[test]
fn an_instance_selects_only_for_its_own_connector() -> TestResult {
    let root = temp_root("runx-connector-select");
    plugin_with_fixture_connectors(&root, &["fixture/forge", "fixture/chat"])?;
    let result = (|| -> TestResult {
        let instance = stored_token(&root)?;
        let (ok, used) = connector(&root, &["use", "fixture/forge", &instance])?;
        assert!(ok, "{used}");
        assert_eq!(used["selected"]["instance_id"], instance.as_str());

        let (ok, listed) = connector(&root, &["list"])?;
        assert!(ok, "{listed}");
        assert_eq!(listed["instances"][0]["selected"], true);

        // A refused selection records nothing.
        let (ok, refused) = connector(&root, &["use", "fixture/chat", &instance])?;
        assert!(!ok);
        assert!(
            refused["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("belongs to connector fixture/forge")),
            "{refused}"
        );
        let (_, listed) = connector(&root, &["list"])?;
        let chat = listed["connectors"]
            .as_array()
            .and_then(|connectors| {
                connectors
                    .iter()
                    .find(|connector| connector["connector_binding"]["connector"] == "fixture/chat")
            })
            .ok_or("fixture/chat is listed")?;
        assert_eq!(chat["selected_instance"], serde_json::Value::Null);
        Ok(())
    })();
    fs::remove_dir_all(&root)?;
    result
}

#[test]
fn inspect_projects_readiness_from_the_selected_instance() -> TestResult {
    let root = temp_root("runx-connector-inspect");
    plugin_with_fixture_connectors(&root, &["fixture/forge"])?;
    let result = (|| -> TestResult {
        let (ok, before) = connector(&root, &["inspect", "fixture/forge"])?;
        assert!(ok, "{before}");
        assert!(before["readiness"].as_array().is_some_and(|operations| {
            !operations.is_empty()
                && operations
                    .iter()
                    .all(|operation| operation["ready"] == false)
        }));
        let instance = stored_token(&root)?;
        let (ok, _) = connector(&root, &["use", "fixture/forge", &instance])?;
        assert!(ok);
        let (_, after) = connector(&root, &["inspect", "fixture/forge"])?;
        assert_eq!(after["instances"][0]["instance_id"], instance.as_str());
        assert!(after["readiness"].as_array().is_some_and(|operations| {
            operations
                .iter()
                .all(|operation| operation["instance_id"] == instance.as_str())
        }));
        Ok(())
    })();
    fs::remove_dir_all(&root)?;
    result
}

#[test]
fn a_session_that_prints_no_token_is_refused_and_records_nothing() -> TestResult {
    let root = temp_root("runx-connector-session");
    plugin_with_fixture_connectors(&root, &["fixture/forge"])?;
    signed_out_forge(&root.join("bin"))?;
    let result = (|| -> TestResult {
        let (ok, refused) = connector(&root, &["use", "fixture/forge", "--session"])?;
        assert!(!ok);
        assert!(
            refused["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("sign in")),
            "{refused}"
        );
        let (_, listed) = connector(&root, &["list"])?;
        assert_eq!(listed["instances"], serde_json::json!([]));

        // Read by a person, the refusal still fails the command.
        let plain = unsigned_runx_command_at(&root)
            .env("PATH", fixture_path(Some(&root.join("bin"))))
            .args(["connector", "use", "fixture/forge", "--session"])
            .output()?;
        assert_eq!(plain.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&plain.stderr).contains("sign in"));
        Ok(())
    })();
    fs::remove_dir_all(&root)?;
    result
}

/// A session command comes from the manifest, here a project's own: setup
/// lists it and never runs it until the operator names `--session`.
#[test]
fn a_session_command_runs_only_once_the_operator_names_it() -> TestResult {
    let root = temp_root("runx-connector-session-chosen");
    plugin_with_fixture_connectors(&root, &["fixture/forge"])?;
    let bin = root.join("bin");
    fs::create_dir_all(&bin)?;
    let ran = root.join("forge-ran");
    let forge_cli = bin.join("forge");
    fs::write(
        &forge_cli,
        format!(
            "#!/bin/sh\ntouch '{}'\necho 'You are not signed in to the forge.' >&2\nexit 1\n",
            ran.display()
        ),
    )?;
    fs::set_permissions(&forge_cli, fs::Permissions::from_mode(0o755))?;
    let result = (|| -> TestResult {
        let (ok, refused) = connector(&root, &["use", "fixture/forge"])?;
        assert!(!ok);
        let message = refused["error"]["message"].as_str().unwrap_or_default();
        assert!(
            message
                .contains("`runx connector use fixture/forge --session` (runs `forge auth token`)"),
            "{refused}"
        );
        assert!(
            message.contains(
                "`runx connector use fixture/forge --credential token` (reads FORGE_TOKEN, else asks for it)"
            ),
            "{refused}"
        );
        connector(&root, &["list"])?;
        connector(&root, &["inspect", "fixture/forge"])?;
        assert!(!ran.exists(), "setup ran the session command unasked");

        let (ok, _) = connector(&root, &["use", "fixture/forge", "--session"])?;
        assert!(!ok);
        assert!(ran.exists(), "--session runs the command it names");
        Ok(())
    })();
    fs::remove_dir_all(&root)?;
    result
}

/// A workspace `.env` and the environment are two places for one variable:
/// a differing or blank environment value is refused, the same one binds.
#[test]
fn a_credential_variable_the_env_file_disagrees_on_is_refused() -> TestResult {
    let root = temp_root("runx-connector-env-file-differs");
    plugin_with_fixture_connectors(&root, &["fixture/forge"])?;
    fs::write(root.join(".env"), "FORGE_TOKEN=forge_from_the_file\n")?;
    let result = (|| -> TestResult {
        let bind = |value: &str| {
            unsigned_runx_command_at(&root)
                .env("PATH", fixture_path(None))
                .env("FORGE_TOKEN", value)
                .args(["connector", "use", "fixture/forge", "--credential", "token"])
                .stdin(Stdio::null())
                .output()
        };
        for value in ["forge_from_the_environment", ""] {
            let refused = bind(value)?;
            assert_eq!(refused.status.code(), Some(1));
            let stderr = String::from_utf8_lossy(&refused.stderr);
            assert!(
                stderr.contains(
                    "FORGE_TOKEN is set in the environment and in the workspace .env with different values"
                ),
                "{stderr}"
            );
        }
        let (_, listed) = connector(&root, &["list"])?;
        assert_eq!(listed["instances"], serde_json::json!([]));

        let bound = bind("forge_from_the_file")?;
        assert!(
            bound.status.success(),
            "{}",
            String::from_utf8_lossy(&bound.stderr)
        );
        assert!(String::from_utf8_lossy(&bound.stdout).contains("from FORGE_TOKEN"));
        Ok(())
    })();
    fs::remove_dir_all(&root)?;
    result
}

#[test]
fn hosted_takes_no_credential_name() -> TestResult {
    let root = temp_root("runx-connector-hosted-credential");
    plugin_with_fixture_connectors(&root, &["fixture/forge"])?;
    let result = (|| -> TestResult {
        let (ok, refused) = connector(
            &root,
            &["use", "fixture/forge", "--hosted", "--credential", "token"],
        )?;
        assert!(!ok);
        assert_eq!(
            refused["error"]["message"],
            "--hosted sends the one credential the connector's hosted placement names; --credential chooses a local one"
        );
        Ok(())
    })();
    fs::remove_dir_all(&root)?;
    result
}

/// A connector whose credential variable is set is ready with no setup: the
/// variable is read as `connector use` would bind it, and nothing is stored.
#[test]
fn a_set_credential_variable_needs_no_connector_use() -> TestResult {
    let root = temp_root("runx-connector-environment");
    plugin_with_fixture_connectors(&root, &["fixture/search"])?;
    let result = (|| -> TestResult {
        let output = unsigned_runx_command_at(&root)
            .env("PATH", fixture_path(Some(&root.join("bin"))))
            .env("SEARCH_API_KEY", "search-environment-key")
            .args(["connector", "inspect", "fixture/search", "--json"])
            .output()?;
        assert!(output.status.success());
        let inspected: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        assert!(
            inspected["readiness"].as_array().is_some_and(|operations| {
                !operations.is_empty()
                    && operations.iter().all(|operation| {
                        operation["ready"] == true
                            && operation["instance_id"]
                                .as_str()
                                .is_some_and(|id| id.starts_with("environment."))
                    })
            }),
            "{inspected}"
        );
        assert!(!inspected.to_string().contains("search-environment-key"));
        let (_, listed) = connector(&root, &["list"])?;
        assert_eq!(
            listed["instances"],
            serde_json::json!([]),
            "nothing is stored"
        );
        Ok(())
    })();
    fs::remove_dir_all(&root)?;
    result
}

/// A secret set again serves the instance that names it, without binding
/// again; a secret removed leaves that instance refusing.
#[test]
fn a_secret_set_again_serves_its_binding_and_one_removed_refuses() -> TestResult {
    let root = temp_root("runx-connector-secret-rotated");
    plugin_with_fixture_connectors(&root, &["fixture/forge"])?;
    let result = (|| -> TestResult {
        let instance = stored_token(&root)?;
        let ready = |root: &Path| -> Result<bool, Box<dyn std::error::Error>> {
            let (_, inspected) = connector(root, &["inspect", "fixture/forge"])?;
            Ok(inspected["readiness"].as_array().is_some_and(|operations| {
                operations
                    .iter()
                    .any(|operation| operation["ready"] == true)
            }))
        };
        assert!(ready(&root)?);

        let (ok, rotated) = runx(&root, &["secret", "set", "operator"], Some("rotated_token"))?;
        assert!(ok, "{rotated}");
        let (_, listed) = connector(&root, &["list"])?;
        assert_eq!(listed["instances"][0]["instance_id"], instance.as_str());
        assert!(
            ready(&root)?,
            "a rotated secret serves without binding again"
        );

        let (ok, removed) = runx(&root, &["secret", "rm", "operator"], None)?;
        assert!(ok, "{removed}");
        assert!(!ready(&root)?, "a removed secret serves nothing");
        Ok(())
    })();
    fs::remove_dir_all(&root)?;
    result
}

#[test]
fn inspect_without_an_instance_says_how_to_set_one_up_once() -> TestResult {
    let root = temp_root("runx-connector-inspect-setup");
    plugin_with_fixture_connectors(&root, &["fixture/forge"])?;
    let result = (|| -> TestResult {
        let output = unsigned_runx_command_at(&root)
            .args(["connector", "inspect", "fixture/forge"])
            .output()?;
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout)?;
        assert!(text.contains("instances: none\n"), "{text}");
        assert!(text.contains("  set up: runx connector use "), "{text}");
        assert!(!text.contains("shows how to set one up"), "{text}");
        Ok(())
    })();
    fs::remove_dir_all(&root)?;
    result
}

/// A skill that appends one event through the store's own operation.
const LEDGER: &str = r#"minimum_runx: 0.12.0
methods:
  append_event:
    inputs:
      key: {type: string}
      expected_version: {type: number}
      idempotency_key: {type: string}
      data: {}
    result_from: [append]
    steps:
      - id: append
        operation: store/events.append
        idempotency_key: $input.idempotency_key
        inputs:
          stream: items
          key: $input.key
          expected_version: $input.expected_version
          type: item.created
          data: $input.data
"#;

/// Append one event through the store's `events.append`.
fn append(root: &Path, key: &str) -> Result<(bool, serde_json::Value), Box<dyn std::error::Error>> {
    let skill = root.join("ledger");
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: ledger\ndescription: Append one event to the store.\n---\n# Ledger\n",
    )?;
    fs::write(skill.join("run.yaml"), LEDGER)?;
    let key = format!("idempotency_key={key}");
    let method = format!(
        "{}#append_event",
        skill.to_str().ok_or("the skill path is not text")?
    );
    runx(
        root,
        &[
            "skill",
            &method,
            "-i",
            "key=a",
            "-i",
            "expected_version=0",
            "-i",
            &key,
            "-i",
            r#"data={"label":"created"}"#,
        ],
        None,
    )
}

fn status(run: &serde_json::Value) -> &serde_json::Value {
    &run["result"]["provider_operation"]["result"]["status"]
}

/// Without a store instance the streams live in the workspace store; a
/// confirmed instance's url moves them.
#[test]
fn a_store_instance_moves_the_workspace_streams() -> TestResult {
    let root = temp_root("runx-store-instance");
    fs::create_dir_all(&root)?;
    let result = (|| -> TestResult {
        let (ok, first) = append(&root, "first")?;
        assert!(ok, "{first}");
        assert_eq!(status(&first), "committed");
        assert!(root.join(".runx/store.sqlite").is_file());

        let (ok, used) = connector(
            &root,
            &["use", "store", "--parameter", "url=sqlite:board.sqlite"],
        )?;
        assert!(ok, "{used}");
        assert_eq!(used["selected"]["parameters"]["url"], "sqlite:board.sqlite");

        // The new store is empty, so the stream starts again at version 0.
        let (ok, second) = append(&root, "second")?;
        assert!(ok, "{second}");
        assert_eq!(status(&second), "committed");
        assert!(root.join("board.sqlite").is_file());
        Ok(())
    })();
    fs::remove_dir_all(&root)?;
    result
}

#[test]
fn a_store_url_never_carries_a_password() -> TestResult {
    let root = temp_root("runx-store-password");
    fs::create_dir_all(&root)?;
    let result = (|| -> TestResult {
        let (ok, refused) = connector(
            &root,
            &[
                "use",
                "store",
                "--parameter",
                "url=postgres://app:secret@db.example/board",
            ],
        )?;
        assert!(!ok, "{refused}");
        let (_, listed) = connector(&root, &["list"])?;
        assert_eq!(listed["instances"], serde_json::json!([]));
        Ok(())
    })();
    fs::remove_dir_all(&root)?;
    result
}

/// A plugin below its workspace root is bound from inside the plugin; the
/// instance lands in the workspace store either way.
#[test]
fn a_plugin_connector_binds_from_inside_its_plugin() -> TestResult {
    let root = temp_root("runx-connector-plugin");
    let plugin = root.join("runx");
    let manifest = plugin.join("connectors/acme");
    fs::create_dir_all(&manifest)?;
    fs::create_dir_all(root.join(".runx"))?;
    fs::write(root.join("pnpm-workspace.yaml"), "packages: []\n")?;
    fs::write(
        manifest.join("connector.yaml"),
        "schema: runx.connector.v1\nname: acme\ntitle: Acme\ndescription: Read Acme widgets.\n\
         auth:\n  credentials:\n    token:\n      kind: bearer_token\n      fields:\n        - {name: token, label: Acme token}\n\
         \x20     delivery:\n        env: ACME_TOKEN\n      audience: [api.acme.test]\n\
         placements:\n  local:\n    auth: [credentials]\n\
         operations:\n  widgets.read:\n    description: Read the widgets.\n    verb: read\n    scopes: [widgets.read]\n\
         \x20   credentials: [token]\n    target:\n      template: \"https://api.acme.test/widgets\"\n",
    )?;
    let result = (|| -> TestResult {
        let set = ["connector", "use", "acme", "--credential", "token"];
        let (ok, refused) = runx(&root, &set, Some("acme_token"))?;
        assert!(!ok, "the workspace root is not in the plugin: {refused}");
        let canonical = |path: &Path| path.canonicalize().map(|path| path.display().to_string());
        let message = refused.to_string();
        assert!(
            message.contains(&format!("{} is in no plugin", canonical(&root)?))
                && message.contains("reached from inside the plugin"),
            "a miss says where it looked: {message}"
        );

        let (ok, bound) = runx(&plugin, &set, Some("acme_token"))?;
        assert!(ok, "{bound}");
        let instance = &bound["selected"];
        assert_eq!(instance["connector"], "acme", "{bound}");
        let (ok, listed) = connector(&root, &["list"])?;
        assert!(ok, "{listed}");
        assert_eq!(
            listed["instances"][0]["instance_id"],
            instance["instance_id"]
        );
        let (ok, inspected) = connector(&plugin, &["inspect", "acme"])?;
        assert!(ok, "{inspected}");
        assert_eq!(
            inspected["readiness"][0]["instance_id"], instance["instance_id"],
            "{inspected}"
        );
        let (ok, missing) = connector(&plugin, &["inspect", "acme-two"])?;
        assert!(!ok, "{missing}");
        assert!(
            missing.to_string().contains(&format!(
                "connector acme-two is neither a runtime capability nor one of the plugin at {}",
                canonical(&plugin)?
            )),
            "{missing}"
        );
        Ok(())
    })();
    fs::remove_dir_all(&root)?;
    result
}

/// `connector list` shows the signed-in account's runx Connect grants beside
/// the connectors in reach.
#[test]
fn connector_list_reads_the_signed_in_accounts_grants() -> Result<(), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let server = thread::spawn(move || -> Result<(), String> {
        for (path, body) in [
            (
                "/v1/me",
                r#"{"status":"success","principal":{"principal_id":"fixture-user","role":"user"}}"#,
            ),
            ("/v1/grants", r#"{"status":"success","grants":[]}"#),
        ] {
            let (mut stream, _) = listener.accept().map_err(|error| error.to_string())?;
            let mut request = [0u8; 8192];
            let length = stream
                .read(&mut request)
                .map_err(|error| error.to_string())?;
            let request = String::from_utf8_lossy(&request[..length]);
            if !request.starts_with(&format!("GET {path} HTTP/1.1")) {
                return Err(format!("unexpected request for {path}: {request}"));
            }
            if !request
                .to_ascii_lowercase()
                .contains("authorization: bearer rxk_fixture")
            {
                return Err(format!("request for {path} omitted the bearer token"));
            }
            write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .map_err(|error| error.to_string())?;
        }
        Ok(())
    });

    let output = crate::support::isolated_runx_command_with_inherited_cwd("connector-list-test")
        .env("RUNX_PUBLIC_API_TOKEN", "rxk_fixture")
        .env("RUNX_PUBLIC_API_BASE_URL", format!("http://{address}"))
        .env("RUNX_PUBLIC_API_ALLOW_PRIVATE_NETWORK", "1")
        .args(["connector", "list", "--json"])
        .output()?;
    let server_result = server
        .join()
        .map_err(|_| "Connect fixture server panicked")?;
    server_result.map_err(|error| -> Box<dyn std::error::Error> { error.into() })?;

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let body: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(body["grants"], serde_json::json!([]));
    assert!(
        body["connectors"]
            .as_array()
            .is_some_and(|connectors| !connectors.is_empty())
    );
    Ok(())
}

/// Run runx in `root` with `path` as its `PATH`.
fn runx_with_path(
    root: &Path,
    path: &str,
    args: &[&str],
) -> Result<(bool, serde_json::Value), Box<dyn std::error::Error>> {
    let output = unsigned_runx_command_at(root)
        .env("PATH", path)
        .args(args)
        .arg("--json")
        .stdin(Stdio::null())
        .output()?;
    Ok((
        output.status.success(),
        serde_json::from_slice(&output.stdout)
            .map_err(|error| format!("{error}: {}", String::from_utf8_lossy(&output.stderr)))?,
    ))
}

/// An `aws` CLI that records each call's arguments, one per line, and prints
/// a Secrets Manager secret holding `REFS_API_KEY`.
fn recording_aws(bin: &Path) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
    fs::create_dir_all(bin)?;
    let log = bin.join("aws.argv");
    let aws_cli = bin.join("aws");
    fs::write(
        &aws_cli,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\ncat <<'JSON'\n{{\"ARN\":\"arn:aws:secretsmanager:eu-west-2:111122223333:secret:team/keys-AbCdEf\",\"SecretString\":\"{{\\\"REFS_API_KEY\\\":\\\"refs-from-aws\\\"}}\"}}\nJSON\n",
            log.display()
        ),
    )?;
    fs::set_permissions(&aws_cli, fs::Permissions::from_mode(0o755))?;
    Ok(log)
}

/// A secret set from a reference is read through the manager's own CLI, with
/// fixed arguments, and keeps the reference and the ARN it reached, never the
/// value; a binding names the secret; listing and inspecting read nothing.
#[test]
fn a_reference_is_read_through_the_managers_cli_and_listing_reads_nothing() -> TestResult {
    let root = temp_root("runx-connector-reference");
    plugin_with_fixture_connectors(&root, &["fixture/refs"])?;
    // The manager lives outside the workspace: one inside it is never run.
    let tools = temp_root("runx-connector-reference-tools");
    let log = recording_aws(&tools.join("bin"))?;
    let path = fixture_path(Some(&tools.join("bin")));
    let arn = "arn:aws:secretsmanager:eu-west-2:111122223333:secret:team/keys-AbCdEf";
    let result = (|| -> TestResult {
        let (ok, set) = runx_with_path(
            &root,
            &path,
            &[
                "secret",
                "set",
                "refs",
                "--from",
                "aws-sm://team/keys#REFS_API_KEY",
            ],
        )?;
        assert!(ok, "{set}");
        assert_eq!(
            set["secret"],
            serde_json::json!({
                "name": "refs",
                "source": "reference",
                "reference": "aws-sm://team/keys#REFS_API_KEY",
                "pinned": arn,
            })
        );
        assert_eq!(
            fs::read_to_string(&log)?.lines().collect::<Vec<_>>(),
            [
                "secretsmanager",
                "get-secret-value",
                "--secret-id",
                "team/keys",
                "--output",
                "json"
            ]
        );
        let (ok, used) = runx_with_path(
            &root,
            &path,
            &["connector", "use", "fixture/refs", "--secret", "refs"],
        )?;
        assert!(ok, "{used}");
        // Binding reads it again, at exactly what setting it pinned.
        assert_eq!(
            fs::read_to_string(&log)?
                .lines()
                .skip(6)
                .collect::<Vec<_>>(),
            [
                "secretsmanager",
                "get-secret-value",
                "--secret-id",
                arn,
                "--output",
                "json",
                "--region",
                "eu-west-2"
            ]
        );
        let (_, listed) = runx_with_path(&root, &path, &["connector", "list"])?;
        let mut authority = listed["instances"][0]["authority"].clone();
        let proof = authority
            .as_object_mut()
            .and_then(|authority| authority.shift_remove("proof"))
            .ok_or("the binding carries no proof")?;
        assert!(
            proof
                .as_str()
                .is_some_and(|proof| proof.starts_with("hmac-sha256:"))
        );
        assert_eq!(
            authority,
            serde_json::json!({
                "kind": "secret",
                "credential": "api_key",
                "secret": "refs",
                "scopes": ["auth.read"],
            })
        );
        runx_with_path(&root, &path, &["connector", "inspect", "fixture/refs"])?;
        runx_with_path(&root, &path, &["secret", "list"])?;
        assert_eq!(
            fs::read_to_string(&log)?.lines().count(),
            14,
            "listing read the secret"
        );
        assert!(
            !fs::read_to_string(root.join(".runx/kernel-v2.sqlite"))
                .unwrap_or_default()
                .contains("refs-from-aws"),
            "the value was stored"
        );
        Ok(())
    })();
    fs::remove_dir_all(&root)?;
    fs::remove_dir_all(&tools)?;
    result
}

/// `--from` takes only a reference, and never echoes what it was given: a
/// secret passed by mistake must not reach the terminal.
#[test]
fn from_refuses_anything_but_a_reference_without_echoing_it() -> TestResult {
    let root = temp_root("runx-connector-reference-refused");
    plugin_with_fixture_connectors(&root, &["fixture/refs"])?;
    let result = (|| -> TestResult {
        let (ok, refused) = runx(
            &root,
            &["secret", "set", "refs", "--from", "sk-live-pasted-secret"],
            None,
        )?;
        assert!(!ok);
        let message = refused["error"]["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("--from takes a secret reference"),
            "{refused}"
        );
        assert!(
            !refused.to_string().contains("sk-live-pasted-secret"),
            "{refused}"
        );
        Ok(())
    })();
    fs::remove_dir_all(&root)?;
    result
}

/// A variable holding a reference rather than a secret is refused, not sent
/// to the provider as a key.
#[test]
fn a_variable_holding_a_reference_is_refused_not_sent() -> TestResult {
    let root = temp_root("runx-connector-env-reference");
    plugin_with_fixture_connectors(&root, &["fixture/refs"])?;
    fs::write(root.join(".env"), "REFS_API_KEY=op://dev/refs/credential\n")?;
    let result = (|| -> TestResult {
        let (ok, refused) = connector(&root, &["use", "fixture/refs", "--credential", "api_key"])?;
        assert!(!ok);
        assert!(
            refused["error"]["message"]
                .as_str()
                .is_some_and(|message| message
                    .contains("REFS_API_KEY holds a reference to a secret, not the secret")),
            "{refused}"
        );
        Ok(())
    })();
    fs::remove_dir_all(&root)?;
    result
}

#[test]
fn a_skill_local_connector_offers_setup_before_execution_and_loop_start() -> TestResult {
    let root = temp_root("runx-skill-local-setup");
    fs::create_dir_all(&root)?;
    let result = (|| -> TestResult {
        let package = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../skills/google-calendar")
            .canonicalize()?;
        let reference = format!("{}#events", package.display());
        let inputs = serde_json::json!({
            "time_min": "2026-11-24T00:00:00Z",
            "time_max": "2026-11-25T00:00:00Z",
        });
        let (ok, waited) = runx(
            &root,
            &[
                "skill",
                &reference,
                "--run-id",
                "setup-calendar",
                "--inputs",
                "-",
                "--diagnostics",
            ],
            Some(&inputs.to_string()),
        )?;
        assert!(!ok, "{waited}");
        assert_eq!(waited["status"], "needs_setup", "{waited}");
        assert_eq!(waited["outcome"], "deferred");
        assert!(waited["receipt_id"].is_null());
        assert_eq!(waited["run_id"], "setup-calendar");
        let (ok, resumed) = runx(&root, &["resume", "setup-calendar", "--diagnostics"], None)?;
        assert!(!ok, "{resumed}");
        assert_eq!(resumed["status"], "needs_setup");
        assert_eq!(resumed["requests"], waited["requests"]);
        let changed = serde_json::json!({"time_min": "2026-11-26T00:00:00Z", "time_max": "2026-11-27T00:00:00Z"});
        let (ok, changed) = runx(
            &root,
            &[
                "skill",
                &reference,
                "--run-id",
                "setup-calendar",
                "--inputs",
                "-",
            ],
            Some(&changed.to_string()),
        )?;
        assert!(!ok, "{changed}");
        assert!(
            changed
                .to_string()
                .contains("cannot replace its original inputs"),
            "{changed}"
        );
        let needed = &waited["requests"][0]["requirements"][0]["readiness"]["setup"];
        assert_eq!(needed["binding"]["connector"], "google/calendar");
        assert_eq!(needed["scopes"], serde_json::json!(["events.read"]));
        assert_eq!(
            needed["choices"],
            serde_json::json!([{"kind": "begin_connect"}])
        );
        let package = package.to_str().ok_or("non-UTF-8 fixture directory")?;
        let (ok, inspected) =
            connector(&root, &["inspect", "google/calendar", "--skill", package])?;
        assert!(ok, "{inspected}");
        assert_eq!(inspected["connector_binding"], needed["binding"]);
        let (ok, refused) = connector(
            &root,
            &[
                "use",
                "google/calendar",
                "--skill",
                package,
                "--connector-digest",
                "wrong",
                "--hosted",
            ],
        )?;
        assert!(!ok, "{refused}");
        assert!(
            refused["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("pinned connector digest"))
        );

        fs::create_dir_all(root.join("loops"))?;
        fs::write(
            root.join("loops/calendar.yaml"),
            format!(
                "calls: {reference}\nbrief: Read the calendar.\ninputs: {inputs}\non: [{{every: 1d}}]\n"
            ),
        )?;
        let start = unsigned_runx_command_at(&root)
            .args(["start", "calendar"])
            .output()?;
        assert!(!start.status.success());
        assert!(
            String::from_utf8_lossy(&start.stderr).contains("complete setup"),
            "{}",
            String::from_utf8_lossy(&start.stderr)
        );
        let (ok, read) = runx(&root, &["loop", "show", "calendar"], None)?;
        assert!(ok, "{read}");
        assert_eq!(read["summary"]["state"], "new");
        assert_eq!(read["setup"]["revision"], read["written"]["revision"]);
        assert_eq!(
            read["setup"]["requirements"],
            waited["requests"][0]["requirements"]
        );
        Ok(())
    })();
    fs::remove_dir_all(&root)?;
    result
}

#[test]
fn a_composed_launch_recovers_a_child_file_requirement_on_the_same_run() -> TestResult {
    let root = tempfile::tempdir()?;
    let child = root.path().join("parent/child");
    fs::create_dir_all(&child)?;
    fs::write(
        root.path().join("parent/SKILL.md"),
        "---\nname: parent\ndescription: Run the child.\n---\n# Parent\n",
    )?;
    fs::write(
        root.path().join("parent/run.yaml"),
        r#"minimum_runx: 0.12.0
methods:
  check:
    inputs:
      file: {type: string}
    steps:
      - id: child
        skill: ./child
        inputs: $input
"#,
    )?;
    fs::write(
        child.join("SKILL.md"),
        "---\nname: child\ndescription: Check a workspace file.\n---\n# Child\n",
    )?;
    fs::write(
        child.join("run.yaml"),
        r#"minimum_runx: 0.12.0
methods:
  check:
    inputs:
      file: {type: string}
    prerequisites:
      - kind: workspace_file
        input: file
        guidance: Create the workspace file before running.
    steps:
      - id: digest
        tool: data.digest
        inputs: {value: $input.file}
"#,
    )?;

    let (ok, paused) = runx(
        root.path(),
        &[
            "skill",
            "./parent#check",
            "--run-id",
            "child-setup",
            "--inputs",
            "-",
            "--diagnostics",
        ],
        Some(r#"{"file":"expected.txt"}"#),
    )?;
    assert!(!ok, "{paused}");
    assert_eq!(paused["status"], "needs_setup", "{paused}");
    let requirement = &paused["requests"][0]["requirements"][0];
    assert_eq!(requirement["skill"], "child", "{paused}");
    assert_eq!(requirement["path"], "expected.txt", "{paused}");
    assert!(paused["receipt_id"].is_null());

    fs::write(root.path().join("expected.txt"), "ready")?;
    let (ok, resumed) = runx(
        root.path(),
        &["resume", "child-setup", "--diagnostics"],
        None,
    )?;
    assert!(ok, "{resumed}");
    assert_eq!(resumed["run_id"], "child-setup");
    assert!(resumed["receipt_id"].is_string(), "{resumed}");
    Ok(())
}

#[test]
fn reddit_setup_uses_the_named_accounts_record_version() -> TestResult {
    let root = temp_root("runx-reddit-record-setup");
    fs::create_dir_all(&root)?;
    let result = (|| -> TestResult {
        let package = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../skills/reddit")
            .canonicalize()?;
        let reference = format!("{}#reddit", package.display());
        let configure = format!("{}#configure", package.display());
        let task =
            r#"{"account_id":"setup_example","objective":"Read one thread and draft a reply."}"#;
        let (ok, pending) = runx(
            &root,
            &[
                "skill",
                &reference,
                "--run-id",
                "reddit-setup",
                "--inputs",
                "-",
                "--diagnostics",
            ],
            Some(task),
        )?;
        assert!(!ok, "{pending}");
        assert_eq!(pending["status"], "needs_setup", "{pending}");
        let needed = pending["requests"][0]["requirements"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["kind"] == "skill_record"))
            .ok_or("missing account setup")?;
        assert_eq!(needed["key"], "setup_example");
        assert_eq!(
            needed["configure"]["inputs"],
            serde_json::json!({"account_id": "setup_example", "expected_version": 0})
        );
        let configuration = serde_json::json!({"account_id":"setup_example", "expected_version":0, "config":{"voice":{"casing":"lowercase","principles":[],"examples":[]}}});
        let (ok, configured) = runx(
            &root,
            &["skill", &configure, "--inputs", "-", "--diagnostics"],
            Some(&configuration.to_string()),
        )?;
        assert!(ok, "{configured}");
        let (ok, after) = runx(&root, &["resume", "reddit-setup", "--diagnostics"], None)?;
        assert!(!ok, "{after}");
        assert_eq!(after["run_id"], "reddit-setup");
        // Browsing is optional for this turn. Its connector is checked when
        // the agent selects an operation, not during account configuration.
        assert_eq!(after["status"], "needs_agent", "{}", after["status"]);
        let account = &after["requests"][0]["invocation"]["envelope"]["inputs"]["account"];
        assert_eq!(account["account_id"], "setup_example");
        assert_eq!(account["version"], 1);
        Ok(())
    })();
    fs::remove_dir_all(&root)?;
    result
}
