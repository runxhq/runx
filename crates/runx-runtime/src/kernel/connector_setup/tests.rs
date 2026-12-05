#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use runx_contracts::connector::{CredentialName, SecretName};
use runx_contracts::{InstanceAuthority, JsonObject};
use serde_json::{Value, json};

use super::{ConnectorSetup, UseOptions, UseOutcome, UseRequest};
use crate::http::{HttpMethod, RuntimeHttpError, RuntimeHttpRequest, RuntimeHttpResponse};
use crate::kernel::connectors::{LoadedConnector, fixture_scope};
use crate::kernel::instances::Instances;
use crate::kernel::store::KernelStore;
use crate::services::WorkspaceEnv;

const BASE_URL: &str = "https://connect-fixture.runx.invalid";

/// A runx Connect that opens one session: `start` answers the opening,
/// `statuses` answer each status read in turn, and a credential submission is
/// answered with the session's grant. Every grant it issues is listed.
#[derive(Clone)]
struct Connect {
    start: Value,
    statuses: Arc<Mutex<VecDeque<Value>>>,
    grants: Arc<Mutex<Vec<Value>>>,
    sent: Arc<Mutex<Vec<(String, Value)>>>,
}

impl Connect {
    fn new(start: Value, statuses: &[Value]) -> Self {
        Self {
            start,
            statuses: Arc::new(Mutex::new(statuses.iter().cloned().collect())),
            grants: Arc::new(Mutex::new(Vec::new())),
            sent: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// List `grant_id` as an active grant of every scope for `connector`.
    fn issue(&self, grant_id: &str, connector: &LoadedConnector) -> Value {
        self.grants.lock().unwrap().push(json!({
            "grant_id": grant_id,
            "provider": connector.manifest.name.as_str(),
            "connector_binding": connector.binding(),
            "status": "active",
            "scopes": connector
                .manifest
                .operations
                .values()
                .flat_map(|operation| operation.scopes.iter().map(|scope| scope.as_str()))
                .collect::<Vec<_>>(),
        }));
        json!({"status": "created", "grant": {"grant_id": grant_id}})
    }

    fn sent(&self, path: &str) -> Vec<Value> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter(|(sent, _)| sent == path)
            .map(|(_, body)| body.clone())
            .collect()
    }
}

impl crate::http::RuntimeHttpTransport for Connect {
    fn send(&self, request: RuntimeHttpRequest) -> Result<RuntimeHttpResponse, RuntimeHttpError> {
        let path = request
            .url
            .strip_prefix(BASE_URL)
            .unwrap_or_default()
            .to_owned();
        let body = request
            .body_text()
            .map_or(Value::Null, |body| serde_json::from_str(body).unwrap());
        self.sent.lock().unwrap().push((path.clone(), body));
        let answer = match (request.method, path.as_str()) {
            (HttpMethod::Get, "/v1/me") => {
                json!({"status": "success", "principal": {"principal_id": "operator-1"}})
            }
            (HttpMethod::Get, "/v1/grants") => {
                json!({"status": "success", "grants": *self.grants.lock().unwrap()})
            }
            (HttpMethod::Post, "/v1/connect/sessions") => self.start.clone(),
            (HttpMethod::Post, "/v1/connect/sessions/sess_1/credentials") => {
                self.statuses.lock().unwrap().pop_front().unwrap()
            }
            (HttpMethod::Get, "/v1/connect/sessions/sess_1") => {
                self.statuses.lock().unwrap().pop_front().unwrap()
            }
            (HttpMethod::Post, "/v1/connections") => self.start.clone(),
            (HttpMethod::Post, "/v1/connections/revoke") => {
                return Ok(RuntimeHttpResponse::new(204, ""));
            }
            (HttpMethod::Post, "/v1/connections/connection_1/collect") => {
                let next = self.statuses.lock().unwrap().pop_front().unwrap();
                if next.get("tokens").is_none() {
                    return Ok(RuntimeHttpResponse::new(202, next.to_string()));
                }
                next
            }
            _ if request.url == "https://api.forge.fixture.invalid/user" => {
                json!({"id": 7, "login": "octo"})
            }
            _ if request.url == "https://openidconnect.googleapis.com/v1/userinfo" => {
                json!({"sub": "sub-1"})
            }
            _ => return Ok(RuntimeHttpResponse::new(404, r#"{"status":"error"}"#)),
        };
        Ok(RuntimeHttpResponse::new(200, answer.to_string()))
    }
}

struct Project {
    /// Held so the project outlives the test.
    _root: tempfile::TempDir,
    workspace: WorkspaceEnv,
    instances: Instances,
}

impl Project {
    fn new() -> Self {
        Self::with(&[])
    }

    /// A project whose environment also sets `variables`.
    fn with(variables: &[(&str, &str)]) -> Self {
        let root = tempfile::tempdir().unwrap();
        let mut env = BTreeMap::from([
            (
                crate::HOSTED_API_BASE_URL_ENV.to_owned(),
                BASE_URL.to_owned(),
            ),
            (
                crate::HOSTED_API_TOKEN_ENV.to_owned(),
                "rxk_test".to_owned(),
            ),
            (
                crate::paths::RUNX_HOME_ENV.to_owned(),
                root.path().join("home").to_string_lossy().into_owned(),
            ),
        ]);
        env.extend(
            variables
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
        );
        let instances = Instances::new(
            KernelStore::for_project(&crate::paths::RunxPaths::resolve(&env, root.path())).unwrap(),
        );
        let workspace = WorkspaceEnv::new(env, root.path().to_path_buf()).unwrap();
        Self {
            _root: root,
            workspace,
            instances,
        }
    }

    /// A setup reaching the hosted account and local sessions through
    /// `connect`, so the production path runs without live traffic.
    fn setup(&self, connect: &Connect) -> ConnectorSetup<'_> {
        let transport: super::Transport = Arc::new(connect.clone());
        ConnectorSetup {
            instances: &self.instances,
            workspace: &self.workspace,
            hosted: super::HostedClient::with_transport(Arc::clone(&transport)),
            transport: Some(transport),
            secrets: None,
            links: None,
        }
    }
}

fn options(wait: Duration) -> UseOptions {
    UseOptions {
        target: None,
        scopes: Vec::new(),
        parameters: JsonObject::new(),
        wait,
        new_account: false,
    }
}

fn credential_required() -> Value {
    json!({"status": "credential_required", "session_id": "sess_1"})
}

fn pending_verification() -> Value {
    json!({"status": "pending_verification", "session_id": "sess_1", "poll_after_ms": 1})
}

/// fixture/compute's stored key, as the person enters it.
fn compute_key(_wanted: &str) -> Result<String, String> {
    Ok(json!({
        "region": "us-east-1",
        "account_id": "123456789012",
        "access_key_id": "AKIAFIXTURE",
        "secret_access_key": "fixture-secret",
    })
    .to_string())
}

fn pending() -> Value {
    json!({"status": "pending", "session_id": "sess_1", "poll_after_ms": 1})
}

fn grant_of(outcome: UseOutcome) -> Result<String, String> {
    match outcome {
        UseOutcome::Selected(instance) => match instance.authority {
            InstanceAuthority::HostedGrant { grant_id } => Ok(grant_id.as_str().to_owned()),
            other => Err(format!("selected {other:?}, not a hosted grant")),
        },
        UseOutcome::Pending { finish, .. } => Err(format!("still pending: {finish}")),
    }
}

#[test]
fn scoped_finish_returns_the_wait_and_the_session_end() {
    use super::{ConnectEnd, FinishConnect};

    let compute = fixture_scope().connector("fixture/compute").unwrap();
    let mut waiting = pending();
    waiting["expires_at"] = json!("2026-11-24T00:10:00Z");
    let connect = Connect::new(
        waiting.clone(),
        &[
            waiting,
            json!({"status": "failed", "failure_code": "expired"}),
            json!({"status": "failed", "error": "the provider refused the key"}),
        ],
    );
    let project = Project::new();
    let setup = project.setup(&connect);
    let options = options(Duration::ZERO);
    let pending = setup.finish_connect(&compute, "sess_1", &options).unwrap();
    assert!(
        matches!(pending, FinishConnect::Outcome(UseOutcome::Pending {
        authorization_url: None, expires_at: Some(expiry), ..
    }) if expiry == "2026-11-24T00:10:00Z")
    );
    assert!(matches!(
        setup.finish_connect(&compute, "sess_1", &options).unwrap(),
        FinishConnect::Ended(ConnectEnd::Expired)
    ));
    assert!(matches!(
        setup.finish_connect(&compute, "sess_1", &options).unwrap(),
        FinishConnect::Ended(ConnectEnd::Failed)
    ));
    assert!(project.instances.list().unwrap().is_empty());
}

#[test]
fn a_hosted_grant_binds_once_its_key_is_verified() {
    let compute = fixture_scope().connector("fixture/compute").unwrap();
    let connect = Connect::new(credential_required(), &[pending_verification()]);
    let created = connect.issue("grant_compute_1", &compute);
    connect.statuses.lock().unwrap().push_back(created);
    let project = Project::new();

    let outcome = project
        .setup(&connect)
        .reading_secrets(&compute_key)
        .use_connector(
            &compute,
            UseRequest::Hosted {
                target: None,
                secret: None,
            },
            &options(super::HOSTED_GRANT_WAIT),
        )
        .unwrap();

    assert_eq!(grant_of(outcome).unwrap(), "grant_compute_1");
    // A new grant asks for every scope the connector's operations declare.
    let started = connect.sent("/v1/connect/sessions");
    let mut declared = compute
        .manifest
        .operations
        .values()
        .flat_map(|operation| {
            operation
                .scopes
                .iter()
                .map(|scope| scope.as_str().to_owned())
        })
        .collect::<Vec<_>>();
    declared.sort();
    declared.dedup();
    assert_eq!(
        started[0]["connector_binding"],
        serde_json::to_value(compute.binding()).unwrap(),
        "Connect is asked for the exact connector the kernel loaded"
    );
    assert!(started[0].get("provider").is_none());
    assert_eq!(started[0]["scopes"], json!(declared));
    assert_eq!(connect.sent("/v1/connect/sessions/sess_1").len(), 1);
}

#[test]
fn an_unverified_grant_names_the_command_that_finishes_it() -> Result<(), String> {
    let compute = fixture_scope().connector("fixture/compute").unwrap();
    let connect = Connect::new(credential_required(), &[pending_verification()]);
    let project = Project::new();

    let outcome = project
        .setup(&connect)
        .reading_secrets(&compute_key)
        .use_connector(
            &compute,
            UseRequest::Hosted {
                target: Some("objects://media"),
                secret: None,
            },
            &options(Duration::ZERO),
        )
        .unwrap();
    let UseOutcome::Pending {
        session_id,
        authorization_url,
        finish,
        ..
    } = outcome
    else {
        return Err("a grant not yet verified must be pending".to_owned());
    };
    assert_eq!(session_id, "sess_1");
    assert_eq!(authorization_url, None);
    assert_eq!(finish, "runx connector use fixture/compute sess_1");
    // The target goes as one locator; Connect reads it per provider.
    let started = connect.sent("/v1/connect/sessions");
    assert_eq!(started[0]["target_locator"], "objects://media");
    assert!(started[0].get("target_repo").is_none());

    // Once verified, the printed command binds the grant the session made.
    let created = connect.issue("grant_compute_1", &compute);
    connect.statuses.lock().unwrap().push_back(created);
    let finished = project
        .setup(&connect)
        .use_connector(
            &compute,
            UseRequest::Existing("sess_1"),
            &options(Duration::ZERO),
        )
        .unwrap();
    assert_eq!(grant_of(finished)?, "grant_compute_1");
    Ok(())
}

#[test]
fn a_hosted_key_the_environment_and_env_file_disagree_on_never_reaches_connect() {
    let compute = fixture_scope().connector("fixture/compute").unwrap();
    let connect = Connect::new(
        json!({"status": "credential_required", "session_id": "sess_1"}),
        &[],
    );
    let project = Project::with(&[
        ("COMPUTE_CREDENTIALS", "{}"),
        ("RUNX_ENV_FILE_DIFFERS", "COMPUTE_CREDENTIALS"),
    ]);

    let refused = project
        .setup(&connect)
        .reading_secrets(&never_asked)
        .use_connector(
            &compute,
            UseRequest::Hosted {
                target: None,
                secret: None,
            },
            &options(Duration::ZERO),
        )
        .err()
        .unwrap();

    assert!(
        refused
            .starts_with("COMPUTE_CREDENTIALS is set in the environment and in the workspace .env"),
        "{refused}"
    );
    assert!(connect.sent("/v1/connect/sessions").is_empty());
}

#[test]
fn a_plain_use_refuses_a_variable_the_env_file_disagrees_on_even_when_blank() {
    let search = fixture_scope().connector("fixture/search").unwrap();
    let connect = Connect::new(Value::Null, &[]);
    // A blank export over a `.env` value is still two values.
    let project = Project::with(&[
        ("SEARCH_API_KEY", ""),
        ("RUNX_ENV_FILE_DIFFERS", "SEARCH_API_KEY"),
    ]);

    let refused = project
        .setup(&connect)
        .reading_secrets(&never_asked)
        .use_connector(&search, UseRequest::Default, &options(Duration::ZERO))
        .err()
        .unwrap();

    assert!(
        refused.starts_with("SEARCH_API_KEY is set in the environment and in the workspace .env"),
        "{refused}"
    );
    assert!(project.instances.list().unwrap().is_empty());
}

#[test]
fn two_runx_tokens_that_differ_are_refused_not_read_as_signed_out() {
    let compute = fixture_scope().connector("fixture/compute").unwrap();
    let connect = Connect::new(Value::Null, &[]);
    let project = Project::new();
    crate::hosted_api::store_authenticated_hosted_environment(
        project.workspace.env(),
        project.workspace.cwd(),
        crate::hosted_api::HostedApiCredentialPurpose::Default,
        BASE_URL,
        "operator-1",
        "rxk_stored_other",
    )
    .unwrap();

    let refused = project
        .setup(&connect)
        .reading_secrets(&never_asked)
        .use_connector(&compute, UseRequest::Default, &options(Duration::ZERO))
        .err()
        .unwrap();

    assert!(refused.contains("differ"), "{refused}");
    assert!(!refused.contains("runx login` first"), "{refused}");
    assert!(connect.sent("/v1/connect/sessions").is_empty());
}

#[test]
fn a_hosted_credential_is_submitted_to_the_session_it_opens() {
    let compute = fixture_scope().connector("fixture/compute").unwrap();
    let connect = Connect::new(
        json!({"status": "credential_required", "session_id": "sess_1"}),
        &[],
    );
    let created = connect.issue("grant_compute_1", &compute);
    connect.statuses.lock().unwrap().push_back(created);
    let project = Project::new();
    let secret = json!({
        "region": "us-east-1",
        "account_id": "123456789012",
        "access_key_id": "AKIAFIXTURE",
        "secret_access_key": "fixture-secret",
    })
    .to_string();

    let asked = |wanted: &str| {
        assert_eq!(
            wanted,
            "fixture/compute access_key, a JSON object of region, account_id, access_key_id, secret_access_key, session_token"
        );
        Ok(secret.clone())
    };
    let outcome = project
        .setup(&connect)
        .reading_secrets(&asked)
        .use_connector(
            &compute,
            UseRequest::Hosted {
                target: None,
                secret: None,
            },
            &options(Duration::ZERO),
        )
        .unwrap();

    assert_eq!(grant_of(outcome).unwrap(), "grant_compute_1");
    let submitted = connect.sent("/v1/connect/sessions/sess_1/credentials");
    assert_eq!(submitted[0]["credentials"]["region"], "us-east-1");
    assert_eq!(
        submitted[0]["credentials"]["secret_access_key"],
        "fixture-secret"
    );
}

#[test]
fn a_connector_whose_credential_only_connect_leases_takes_its_hosted_placement() {
    let compute = fixture_scope().connector("fixture/compute").unwrap();
    let connect = Connect::new(
        json!({"status": "credential_required", "session_id": "sess_1"}),
        &[],
    );
    let created = connect.issue("grant_compute_1", &compute);
    connect.statuses.lock().unwrap().push_back(created);
    let project = Project::new();
    let secret = json!({
        "region": "us-east-1",
        "account_id": "123456789012",
        "access_key_id": "AKIAFIXTURE",
        "secret_access_key": "fixture-secret",
    })
    .to_string();

    let outcome = project
        .setup(&connect)
        .reading_secrets(&|_: &str| Ok(secret.clone()))
        .use_connector(&compute, UseRequest::Default, &options(Duration::ZERO))
        .unwrap();

    assert_eq!(grant_of(outcome).unwrap(), "grant_compute_1");
    assert_eq!(
        connect.sent("/v1/connect/sessions")[0]["connector_binding"],
        serde_json::to_value(compute.binding()).unwrap()
    );
    assert_eq!(
        connect.sent("/v1/connect/sessions/sess_1/credentials")[0]["credentials"]["access_key_id"],
        "AKIAFIXTURE"
    );
}

#[test]
fn a_connect_session_waiting_for_a_credential_names_the_form_that_sends_one() {
    let compute = fixture_scope().connector("fixture/compute").unwrap();
    let connect = Connect::new(pending(), &[credential_required()]);
    let project = Project::new();

    let refused = project
        .setup(&connect)
        .use_connector(
            &compute,
            UseRequest::Existing("sess_1"),
            &options(Duration::ZERO),
        )
        .err()
        .unwrap();

    assert!(
        refused.contains(
            "run `runx connector use fixture/compute --hosted` (reads COMPUTE_CREDENTIALS, else asks for it)"
        ),
        "{refused}"
    );
    assert!(
        connect
            .sent("/v1/connect/sessions/sess_1/credentials")
            .is_empty()
    );
}

#[test]
fn a_failed_connect_session_is_refused_with_its_reason() {
    let compute = fixture_scope().connector("fixture/compute").unwrap();
    let connect = Connect::new(
        credential_required(),
        &[
            json!({"status": "failed", "session_id": "sess_1", "error": "the provider refused the key"}),
        ],
    );
    let project = Project::new();

    let refused = project
        .setup(&connect)
        .reading_secrets(&compute_key)
        .use_connector(
            &compute,
            UseRequest::Hosted {
                target: None,
                secret: None,
            },
            &options(super::HOSTED_GRANT_WAIT),
        )
        .err()
        .unwrap();

    assert_eq!(
        refused,
        "runx Connect could not grant fixture/compute: the provider refused the key"
    );
    assert!(project.instances.list().unwrap().is_empty());
}

fn selected(outcome: UseOutcome) -> Result<runx_contracts::ConnectorInstance, String> {
    match outcome {
        UseOutcome::Selected(instance) => Ok(*instance),
        UseOutcome::Pending { finish, .. } => Err(format!("still pending: {finish}")),
    }
}

fn never_asked(wanted: &str) -> Result<String, String> {
    Err(format!("asked for {wanted}"))
}

#[test]
fn a_credential_whose_variable_is_set_is_bound_to_the_variable() -> Result<(), String> {
    let search = fixture_scope().connector("fixture/search").unwrap();
    let project = Project::with(&[("SEARCH_API_KEY", "search-fixture-key")]);
    let connect = Connect::new(Value::Null, &[]);

    let instance = selected(
        project
            .setup(&connect)
            .reading_secrets(&never_asked)
            .use_connector(&search, UseRequest::Default, &options(Duration::ZERO))?,
    )?;

    assert_eq!(
        instance.authority,
        InstanceAuthority::Environment {
            credential: CredentialName::new("api_key").unwrap(),
            variable: runx_contracts::connector::EnvName::new("SEARCH_API_KEY").unwrap(),
            scopes: vec!["search.read".into()],
        }
    );
    // The instance names the variable; the key is never copied anywhere.
    assert!(
        !serde_json::to_string(&instance)
            .unwrap()
            .contains("search-fixture-key")
    );
    assert!(
        crate::secrets::list(project.workspace.paths())
            .unwrap()
            .is_empty()
    );
    Ok(())
}

#[test]
fn a_connector_with_one_credential_asks_for_it_when_its_variable_is_not_set() -> Result<(), String>
{
    let search = fixture_scope().connector("fixture/search").unwrap();
    let project = Project::new();
    let connect = Connect::new(Value::Null, &[]);
    let asked = |wanted: &str| {
        assert_eq!(wanted, "fixture/search api_key");
        Ok("search-typed-key".to_owned())
    };

    let instance = selected(
        project
            .setup(&connect)
            .reading_secrets(&asked)
            .use_connector(&search, UseRequest::Default, &options(Duration::ZERO))?,
    )?;

    let InstanceAuthority::Secret { secret, .. } = &instance.authority else {
        return Err(format!(
            "a typed credential is kept as a secret: {:?}",
            instance.authority
        ));
    };
    assert_eq!(secret.as_str(), "fixture/search");
    let value = crate::secrets::read(
        project.workspace.env(),
        project.workspace.cwd(),
        secret,
        crate::secrets::Purpose::Call,
    )
    .map_err(|error| error.to_string())?;
    assert_eq!(value.expose(), "search-typed-key");
    Ok(())
}

#[test]
fn a_credential_with_a_local_home_stays_local_though_connect_could_lease_it() -> Result<(), String>
{
    let refs = fixture_scope().connector("fixture/refs").unwrap();
    let project = Project::new();
    let connect = Connect::new(Value::Null, &[]);

    let instance = selected(
        project
            .setup(&connect)
            .reading_secrets(&|_: &str| Ok("refs-typed-key".to_owned()))
            .use_connector(&refs, UseRequest::Default, &options(Duration::ZERO))?,
    )?;

    assert!(
        matches!(instance.authority, InstanceAuthority::Secret { .. }),
        "{:?}",
        instance.authority
    );
    assert!(connect.sent("/v1/connect/sessions").is_empty());
    Ok(())
}

#[test]
fn a_credential_that_cannot_be_asked_for_names_its_variable() {
    let search = fixture_scope().connector("fixture/search").unwrap();
    let project = Project::new();
    let connect = Connect::new(Value::Null, &[]);

    let refused = project
        .setup(&connect)
        .use_connector(&search, UseRequest::Default, &options(Duration::ZERO))
        .err()
        .unwrap();

    assert!(refused.contains("set SEARCH_API_KEY"), "{refused}");
}

#[test]
fn a_connector_with_several_credentials_names_each_and_its_variable() {
    let social = fixture_scope().connector("fixture/social").unwrap();
    let project = Project::new();
    let connect = Connect::new(Value::Null, &[]);

    let refused = project
        .setup(&connect)
        .reading_secrets(&never_asked)
        .use_connector(&social, UseRequest::Default, &options(Duration::ZERO))
        .err()
        .unwrap();

    assert!(
        refused.contains(
            "`runx connector use fixture/social --credential app` (reads SOCIAL_BEARER_TOKEN, else asks for it)"
        ),
        "{refused}"
    );
    assert!(
        refused.contains(
            "`runx connector use fixture/social --credential user` (reads SOCIAL_USER_AUTH, else asks for it)"
        ),
        "{refused}"
    );
}

#[test]
fn a_prompted_value_never_takes_a_secret_already_set_by_that_name() {
    let search = fixture_scope().connector("fixture/search").unwrap();
    let project = Project::new();
    let connect = Connect::new(Value::Null, &[]);
    let name = SecretName::new("fixture/search").unwrap();
    crate::secrets::set_value(project.workspace.paths(), &name, "kept-key").unwrap();

    let refused = project
        .setup(&connect)
        .reading_secrets(&never_asked)
        .use_connector(&search, UseRequest::Default, &options(Duration::ZERO))
        .err()
        .unwrap();

    assert_eq!(
        refused,
        "a secret named fixture/search is set; bind it with `runx connector use fixture/search --secret fixture/search`, or set SEARCH_API_KEY"
    );
}

#[test]
fn a_named_secret_binds_without_asking_or_reading_the_variable() -> Result<(), String> {
    let search = fixture_scope().connector("fixture/search").unwrap();
    // The variable is set too: naming a secret never reads it.
    let project = Project::with(&[("SEARCH_API_KEY", "search-fixture-key")]);
    let connect = Connect::new(Value::Null, &[]);
    let name = SecretName::new("search-work").unwrap();
    crate::secrets::set_value(project.workspace.paths(), &name, "work-key")
        .map_err(|error| error.to_string())?;

    let instance = selected(
        project
            .setup(&connect)
            .reading_secrets(&never_asked)
            .use_connector(
                &search,
                UseRequest::Secret {
                    credential: None,
                    secret: &name,
                },
                &options(Duration::ZERO),
            )?,
    )?;

    assert!(
        matches!(&instance.authority, InstanceAuthority::Secret { secret, .. } if *secret == name),
        "{:?}",
        instance.authority
    );
    assert!(
        !serde_json::to_string(&instance)
            .unwrap()
            .contains("work-key")
    );
    Ok(())
}

/// The secret `name`, pointed at a file holding `contents`, as a secrets
/// manager would hold it.
fn reference_secret(
    project: &Project,
    held: &std::path::Path,
    name: &str,
    contents: &str,
) -> SecretName {
    let file = held.join(format!("{name}.json"));
    std::fs::write(&file, contents).unwrap();
    let reference =
        runx_contracts::connector::SecretReference::new(format!("file://{}", file.display()))
            .unwrap();
    let name = SecretName::new(name).unwrap();
    crate::secrets::set_reference(
        project.workspace.env(),
        project.workspace.cwd(),
        &name,
        &reference,
    )
    .unwrap();
    name
}

#[test]
fn a_hosted_credential_is_seeded_from_one_secret_holding_every_field() {
    let compute = fixture_scope().connector("fixture/compute").unwrap();
    let connect = Connect::new(
        json!({"status": "credential_required", "session_id": "sess_1"}),
        &[],
    );
    let created = connect.issue("grant_compute_1", &compute);
    connect.statuses.lock().unwrap().push_back(created);
    let project = Project::new();
    let held = tempfile::tempdir().unwrap();
    let name = reference_secret(
        &project,
        held.path(),
        "compute",
        &json!({
            "region": "us-east-1",
            "account_id": "123456789012",
            "access_key_id": "AKIAFROMVAULT",
            "secret_access_key": "secret-from-vault",
        })
        .to_string(),
    );

    let outcome = project
        .setup(&connect)
        .reading_secrets(&|_: &str| Err("asked for what the secret holds".to_owned()))
        .use_connector(
            &compute,
            UseRequest::Hosted {
                target: None,
                secret: Some(&name),
            },
            &options(Duration::ZERO),
        )
        .unwrap();

    assert_eq!(grant_of(outcome).unwrap(), "grant_compute_1");
    let sent = &connect.sent("/v1/connect/sessions/sess_1/credentials")[0]["credentials"];
    assert_eq!(sent["access_key_id"], "AKIAFROMVAULT");
    assert_eq!(sent["secret_access_key"], "secret-from-vault");
}

#[test]
fn a_secret_that_cannot_be_read_sends_nothing_to_connect() {
    let compute = fixture_scope().connector("fixture/compute").unwrap();
    let connect = Connect::new(
        json!({"status": "credential_required", "session_id": "sess_1"}),
        &[],
    );
    let project = Project::new();
    let held = tempfile::tempdir().unwrap();
    let name = reference_secret(&project, held.path(), "compute", "{}");
    std::fs::remove_file(held.path().join("compute.json")).unwrap();

    let refused = project
        .setup(&connect)
        .use_connector(
            &compute,
            UseRequest::Hosted {
                target: None,
                secret: Some(&name),
            },
            &options(Duration::ZERO),
        )
        .err()
        .unwrap();

    assert!(refused.contains("cannot be read"), "{refused}");
    assert!(connect.sent("/v1/connect/sessions").is_empty());
}

fn connection_started() -> Value {
    json!({
        "connection": "connection_1",
        "authorization_url": "https://provider.invalid/authorize?state=connection_1",
        "expires_at": "2099-01-01T00:00:00Z",
    })
}

fn consented() -> Value {
    json!({
        "tokens": {"access_token": "a1", "refresh_token": "r1", "expires_in": 3600, "scope": "repo read:user"},
        "ticket": "ticket-1",
        "app": "fixture",
        "facts": {"rotates": true, "refresh_lifetime": {"kind": "fixed", "seconds": 15_897_600}},
    })
}

/// A connection started at runx.ai is collected once the person consents:
/// the verifier this home kept answers the challenge it sent, the request is
/// signed by its connect key, the account is read with the new token, and
/// the instance it selects fills the connector's token from the connection,
/// with no refresh while the token has time left.
#[test]
fn a_connection_is_kept_once_the_person_consents() -> Result<(), String> {
    use base64::Engine as _;
    let project = Project::new();
    let connector = fixture_scope().connector("fixture/forge").unwrap();
    let connect = Connect::new(
        connection_started(),
        &[json!({"poll_after_ms": 1}), consented()],
    );
    let setup = project.setup(&connect);
    let outcome = setup.use_connector(
        &connector,
        UseRequest::Connect,
        &options(Duration::from_secs(5)),
    )?;
    let instance = selected(outcome)?;
    assert_eq!(
        instance.principal_uri.as_str(),
        "runx:principal:fixture/forge:7"
    );
    assert_eq!(instance.account_id.as_deref(), Some("octo"));
    let InstanceAuthority::Connection { connection, .. } = &instance.authority else {
        return Err(format!(
            "selected {:?}, not a connection",
            instance.authority
        ));
    };
    assert_eq!(connection.as_str(), "connection_1");

    let started = connect.sent("/v1/connections");
    let collected = connect.sent("/v1/connections/connection_1/collect");
    let challenge = started[0]["code_challenge"].as_str().unwrap_or_default();
    let verifier = collected[1]["code_verifier"].as_str().unwrap_or_default();
    let answered = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()).as_ref());
    assert_eq!(answered, challenge);
    assert!(
        started[0]["key"]
            .as_str()
            .is_some_and(|key| !key.is_empty())
    );

    let token = crate::kernel::operation::credentials::from_connection(
        project.workspace.env(),
        project.workspace.cwd(),
        &connector,
        &instance,
        crate::connections::Need::Fresh,
        &connect,
    )?;
    assert_eq!(token.field("token")?, "a1");
    assert!(connect.sent("/v1/connections/refresh").is_empty());
    Ok(())
}

/// A connection serves what its provider granted, never more than that: one
/// for the whole connector names no scope, and Gmail granted sending alone,
/// as runx's Google app is, serves mail.send and never mail.read.
#[test]
fn a_connection_serves_only_what_its_provider_granted() -> Result<(), String> {
    let gmail = crate::ConnectorScope::at(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../connectors/google/gmail"),
    )
    .and_then(|scope| scope.connector("google/gmail"))
    .map_err(|error| error.to_string())?;
    let mut granted = consented();
    granted["tokens"]["scope"] = json!("https://www.googleapis.com/auth/gmail.send openid");
    let connect = Connect::new(connection_started(), &[granted]);
    let project = Project::new();
    let instance = selected(project.setup(&connect).use_connector(
        &gmail,
        UseRequest::Connect,
        &options(Duration::from_secs(5)),
    )?)?;
    assert_eq!(connect.sent("/v1/connections")[0]["scopes"], json!([]));
    let InstanceAuthority::Connection { scopes, .. } = &instance.authority else {
        return Err(format!(
            "selected {:?}, not a connection",
            instance.authority
        ));
    };
    assert_eq!(
        scopes
            .iter()
            .map(|scope| scope.as_str())
            .collect::<Vec<_>>(),
        ["mail.send"]
    );
    Ok(())
}

/// A grant that serves none of the connector's operations keeps nothing: its
/// tokens are forgotten, and revoked at the provider unless the provider keeps
/// one grant per account, whose revoking would end the account's other
/// connections. Finishing it again is told it was refused, never that its
/// time passed.
#[test]
fn a_connection_whose_grant_serves_nothing_is_not_kept() -> Result<(), String> {
    let connector = fixture_scope().connector("fixture/forge").unwrap();
    for combined in [false, true] {
        let mut granted = consented();
        granted["tokens"]["scope"] = json!("read:user");
        granted["facts"]["combined_grant"] = json!(combined);
        let connect = Connect::new(connection_started(), &[granted]);
        let project = Project::new();
        let setup = project.setup(&connect);
        let refused = setup
            .use_connector(
                &connector,
                UseRequest::Connect,
                &options(Duration::from_secs(5)),
            )
            .err()
            .unwrap_or_default();
        assert!(
            refused.contains("serves none of its operations"),
            "{refused}"
        );
        assert!(
            crate::connections::read(project.workspace.paths(), "connection_1")
                .map_err(|fault| fault.to_string())?
                .is_none()
        );
        assert_eq!(
            connect.sent("/v1/connections/revoke").len(),
            usize::from(!combined)
        );
        let again = setup
            .use_connector(
                &connector,
                UseRequest::Existing("connection_1"),
                &options(Duration::ZERO),
            )
            .err()
            .unwrap_or_default();
        assert!(!again.contains("time passed"), "{again}");
    }
    Ok(())
}

/// Asked not to wait, connecting names what finishes it; finishing by the
/// connection's id collects it.
#[test]
fn a_connection_not_yet_consented_is_finished_by_its_id() -> Result<(), String> {
    let project = Project::new();
    let connector = fixture_scope().connector("fixture/forge").unwrap();
    let connect = Connect::new(
        connection_started(),
        &[json!({"poll_after_ms": 1}), consented()],
    );
    let setup = project.setup(&connect);
    match setup.use_connector(&connector, UseRequest::Connect, &options(Duration::ZERO))? {
        UseOutcome::Pending {
            finish,
            authorization_url,
            ..
        } => {
            assert_eq!(finish, "runx connector use fixture/forge connection_1");
            assert_eq!(
                authorization_url.as_deref(),
                Some("https://provider.invalid/authorize?state=connection_1")
            );
        }
        UseOutcome::Selected(instance) => {
            return Err(format!("selected {instance:?} before consent"));
        }
    }
    let instance = selected(setup.use_connector(
        &connector,
        UseRequest::Existing("connection_1"),
        &options(Duration::from_secs(5)),
    )?)?;
    assert!(matches!(
        instance.authority,
        InstanceAuthority::Connection { .. }
    ));
    Ok(())
}

/// Revoking a connection's instance revokes its grant through runx.ai, with
/// its ticket and the refresh token, then forgets the connection here.
#[test]
fn a_revoked_connection_is_revoked_at_its_provider_and_forgotten() -> Result<(), String> {
    let project = Project::new();
    let connector = fixture_scope().connector("fixture/forge").unwrap();
    let connect = Connect::new(connection_started(), &[consented()]);
    let setup = project.setup(&connect);
    let instance = selected(setup.use_connector(
        &connector,
        UseRequest::Connect,
        &options(Duration::from_secs(5)),
    )?)?;
    let revoked = setup.revoke(instance.instance_id.as_str())?;
    assert!(
        matches!(&revoked, super::Revoked::Connection { untold: None, .. }),
        "{revoked:?}"
    );
    let sent = connect.sent("/v1/connections/revoke");
    assert_eq!(sent[0]["ticket"], "ticket-1");
    assert_eq!(sent[0]["token"], "r1");
    assert!(
        crate::connections::read(project.workspace.paths(), "connection_1")
            .map_err(|fault| fault.to_string())?
            .is_none()
    );
    Ok(())
}
