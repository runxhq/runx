//! `runx connector`: the connectors in reach (runtime capabilities, the
//! plugin's, the project's installed versions), their readiness here, and the
//! one place their authority is set up (`use`), listed (`list`) and removed
//! (`revoke`): an instance, a local session, a secret it names or a Connect
//! grant. The secrets themselves are `runx secret`'s.
//!
//! Instances live in the project's kernel store (`RUNX_PROJECT_DIR`, else the
//! workspace's `.runx`). Confirming and selecting one is setup, done once; a
//! run never chooses an identity.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::process::ExitCode;
use std::sync::Arc;

use runx_contracts::connector::{
    ConnectorManifest, CredentialName, Implementation, InstanceId, OperationName, SecretName,
};
use runx_contracts::schema::NonEmptyString;
use runx_contracts::{ConnectorInstance, InstanceAuthority, JsonObject, JsonValue, Readiness};
use runx_runtime::kernel::connector_setup::{
    AuthoritySources, ConnectorSetup, FinishConnect, HOSTED_GRANT_WAIT, Revoked, UseOptions,
    UseOutcome, UseRequest, connection_ended, setup_forms,
};
use runx_runtime::kernel::{admission, setup};
use runx_runtime::{
    ConnectorScope, HostedProviderGrant, InstanceRecord, Instances, KernelStore, LoadedConnector,
    WorkspaceEnv,
};
use serde::Serialize;

use crate::cli_args::{flag_value, os_arg, split_flag};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectorPlan {
    pub action: ConnectorAction,
    pub json: bool,
    pub skill: Option<String>,
    pub connector_digest: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectorAction {
    /// Every connector in reach, with the instances and grants that hold its
    /// authority.
    List,
    /// Apply an exact pending setup action supplied as JSON on stdin.
    Setup,
    Inspect {
        connector: String,
    },
    /// Remove one instance or grant.
    Revoke {
        name: String,
    },
    Use {
        connector: String,
        choice: UseChoice,
        scopes: Vec<String>,
        parameters: BTreeMap<String, String>,
    },
    /// The tools an MCP server serves, with the digests a manifest pins.
    ImportMcp(McpImport),
}

/// The MCP server `import-mcp` reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpImport {
    /// A server at `url`, sent the secret `secret` names as its bearer token
    /// when it needs one.
    StreamableHttp {
        url: String,
        secret: Option<SecretName>,
    },
    /// A stdio server, started with the command line after `--`.
    Stdio { command: String, args: Vec<String> },
}

/// What `runx connector use` sets up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UseChoice {
    /// No selector: the one available path.
    Default,
    /// An instance, grant or pending Connect session, by its id.
    Existing(String),
    /// The connector's local session, as signed in now.
    Session,
    /// The named credential: its variable when that is set, else asked for
    /// and kept as a new secret.
    Credential { credential: CredentialName },
    /// The named credential, or the connector's only one, bound to a secret
    /// `runx secret set` keeps.
    Secret {
        credential: Option<CredentialName>,
        secret: SecretName,
    },
    /// A new connection this runx holds, made in a browser.
    Connect,
    /// A new runx Connect grant; the credential its placement names, if any,
    /// comes from the secret, its variable or is asked for.
    Hosted {
        target: Option<String>,
        secret: Option<SecretName>,
    },
}

const USE_USAGE: &str = "runx connector use <connector> [<instance|grant|connection>] [--connect | --session | --credential <name> | [--credential <name>] --secret <name> | --hosted [--secret <name>] [--target <locator>]] [--scope <scope>...] [--parameter <name>=<value>...]";

pub fn parse_connector_plan(args: &[OsString]) -> Result<ConnectorPlan, String> {
    let subcommand = args
        .get(1)
        .and_then(|value| value.to_str())
        .ok_or_else(|| {
            "runx connector requires list, inspect, use, setup, revoke, or import-mcp".to_owned()
        })?;
    let mut positionals = Vec::new();
    let mut session = false;
    let mut connect = false;
    let mut hosted = false;
    let mut credential = None;
    let mut skill = None;
    let mut connector_digest = None;
    let mut target = None;
    let mut secret = None;
    let mut scopes = Vec::new();
    let mut parameters = BTreeMap::new();
    let mut json = false;
    let mut stdio = None;
    let mut index = 2;
    while index < args.len() {
        let token = os_arg(args, index, "connector")?;
        if token == "--" {
            // Everything after `--` is a stdio server's command line.
            stdio = Some(
                (index + 1..args.len())
                    .map(|position| os_arg(args, position, "connector").map(str::to_owned))
                    .collect::<Result<Vec<_>, _>>()?,
            );
            break;
        }
        let (flag, inline) = split_flag(token);
        let mut value = |target: &mut Option<String>| -> Result<(), String> {
            let (value, next) = flag_value(args, index, flag, inline, "connector")?;
            if target.replace(value).is_some() {
                return Err(format!("runx connector {subcommand} takes {flag} once"));
            }
            index = next;
            Ok(())
        };
        match flag {
            "--json" | "-j" if inline.is_none() => json = true,
            "--session" if inline.is_none() => session = true,
            "--connect" if inline.is_none() => connect = true,
            "--hosted" if inline.is_none() => hosted = true,
            "--skill" => {
                value(&mut skill)?;
                continue;
            }
            "--connector-digest" => {
                value(&mut connector_digest)?;
                continue;
            }
            "--credential" => {
                value(&mut credential)?;
                continue;
            }
            "--target" => {
                value(&mut target)?;
                continue;
            }
            "--secret" => {
                value(&mut secret)?;
                continue;
            }
            "--parameter" => {
                let mut raw = None;
                value(&mut raw)?;
                let (name, value) = parameter(raw.as_deref().unwrap_or_default())?;
                if parameters.insert(name.clone(), value).is_some() {
                    return Err(format!("runx connector use sets parameter {name} once"));
                }
                continue;
            }
            "--scope" => {
                let mut scope = None;
                value(&mut scope)?;
                scopes.extend(scope);
                continue;
            }
            _ if token.starts_with('-') => {
                return Err(format!("unknown connector argument {token}"));
            }
            _ => positionals.push(token.to_owned()),
        }
        index += 1;
    }
    if stdio.is_some() && subcommand != "import-mcp" {
        return Err(format!("runx connector {subcommand}: unexpected arguments"));
    }
    let secret = secret
        .map(|name| {
            SecretName::new(name.as_str()).ok_or_else(|| format!("{name} is not a secret name"))
        })
        .transpose()?;
    let setup_flags = session
        || hosted
        || credential.is_some()
        || target.is_some()
        || !scopes.is_empty()
        || !parameters.is_empty();
    if (skill.is_some() || connector_digest.is_some()) && !matches!(subcommand, "use" | "inspect") {
        return Err(format!(
            "runx connector {subcommand}: unexpected connector binding"
        ));
    }
    let only_json = |action: ConnectorAction, count: usize| {
        if positionals.len() != count || setup_flags || secret.is_some() {
            return Err(format!("runx connector {subcommand}: unexpected arguments"));
        }
        Ok(ConnectorPlan {
            action,
            json,
            skill: skill.clone(),
            connector_digest: connector_digest.clone(),
        })
    };
    match subcommand {
        "list" => only_json(ConnectorAction::List, 0),
        "setup" => only_json(ConnectorAction::Setup, 0),
        "revoke" => match positionals.as_slice() {
            [name] => only_json(ConnectorAction::Revoke { name: name.clone() }, 1),
            _ => Err("runx connector revoke requires <instance|grant>".to_owned()),
        },
        "inspect" => match positionals.as_slice() {
            [connector] => only_json(
                ConnectorAction::Inspect {
                    connector: connector.clone(),
                },
                1,
            ),
            _ => Err("runx connector inspect requires <connector>".to_owned()),
        },
        "import-mcp" => match (positionals.as_slice(), setup_flags, stdio) {
            ([url], false, None) => Ok(ConnectorPlan {
                action: ConnectorAction::ImportMcp(McpImport::StreamableHttp {
                    url: url.clone(),
                    secret,
                }),
                json,
                skill: None,
                connector_digest: None,
            }),
            ([], false, Some(command_line)) if secret.is_none() => match command_line.split_first() {
                Some((command, args)) => Ok(ConnectorPlan {
                    action: ConnectorAction::ImportMcp(McpImport::Stdio {
                        command: command.clone(),
                        args: args.to_vec(),
                    }),
                    json,
                    skill: None,
                    connector_digest: None,
                }),
                None => Err("runx connector import-mcp -- requires a command".to_owned()),
            },
            _ => Err(
                "runx connector import-mcp requires <url> [--secret <name>] or -- <command> [args...]"
                    .to_owned(),
            ),
        },
        "use" => {
            if target.is_some() && !hosted {
                return Err("--target narrows a new hosted grant; it needs --hosted".to_owned());
            }
            if hosted && credential.is_some() {
                return Err("--hosted sends the one credential the connector's hosted placement names; --credential chooses a local one".to_owned());
            }
            let credential = credential
                .map(|name| {
                    CredentialName::new(name.as_str())
                        .ok_or_else(|| format!("{name} is not a credential name"))
                })
                .transpose()?;
            let plain = credential.is_none() && secret.is_none() && target.is_none();
            let choice = match (positionals.as_slice(), session, hosted) {
                ([_], false, false) if connect && plain => UseChoice::Connect,
                _ if connect => return Err(format!("usage: {USE_USAGE}")),
                ([_, existing], false, false) if credential.is_none() && secret.is_none() => UseChoice::Existing(existing.clone()),
                ([_], true, false) if credential.is_none() && secret.is_none() => UseChoice::Session,
                ([_], false, true) => UseChoice::Hosted { target, secret },
                ([_], false, false) => match (credential, secret) {
                    (credential, Some(secret)) => UseChoice::Secret { credential, secret },
                    (Some(credential), None) => UseChoice::Credential { credential },
                    (None, None) => UseChoice::Default,
                },
                _ => return Err(format!("usage: {USE_USAGE}")),
            };
            Ok(ConnectorPlan {
                action: ConnectorAction::Use {
                    connector: positionals[0].clone(),
                    choice,
                    scopes,
                    parameters,
                },
                json,
                skill,
                connector_digest,
            })
        }
        _ => Err(format!("unknown connector subcommand {subcommand}")),
    }
}

pub fn run_native_connector(plan: ConnectorPlan, workspace: &WorkspaceEnv) -> ExitCode {
    match execute(&plan, workspace) {
        Ok(output) => crate::cli_io::write_stdout_code(&output, 0),
        Err(error) if plan.json => crate::cli_io::write_stdout_code(
            &crate::cli_error::json_failure_output(&error, "connector_failed"),
            1,
        ),
        Err(error) => crate::cli_io::write_stderr_code(&format!("runx connector: {error}\n"), 1),
    }
}

fn execute(plan: &ConnectorPlan, workspace: &WorkspaceEnv) -> Result<String, String> {
    let instances = Instances::new(
        KernelStore::for_project(workspace.paths()).map_err(|error| error.to_string())?,
    );
    let records = |instances: &Instances| instances.list().map_err(|error| error.to_string());
    match &plan.action {
        ConnectorAction::Setup => {
            use std::io::Read as _;
            let payload = std::io::stdin().lock().take(256 * 1024 + 1);
            let args = serde_json::from_reader(payload).map_err(|error| error.to_string())?;
            let command = runx_contracts::control::Command::SetupApply(args);
            let person = crate::person::answerers(workspace)?;
            let executed =
                crate::commands::execute(&command, workspace, &person, runx_loops::now())
                    .map_err(|error| error.why)?;
            let output = executed.connection.ok_or("setup returned no connection")?;
            serde_json::to_string_pretty(&output)
                .map(|output| format!("{output}\n"))
                .map_err(|error| error.to_string())
        }
        ConnectorAction::List => {
            let connectors = ConnectorScope::in_project(workspace.paths().cwd(), workspace.paths())
                .and_then(|scope| scope.reachable())
                .map_err(|error| error.to_string())?;
            let sources = ConnectorSetup::new(&instances, workspace).sources()?;
            let listed = listed(workspace, &sources.instances)?;
            if plan.json {
                let connectors = connectors
                    .iter()
                    .map(|connector| {
                        let manifest = &connector.manifest;
                        ConnectorSummary {
                            connector_binding: connector.binding(),
                            title: &manifest.title,
                            description: &manifest.description,
                            placements: placements(manifest),
                            operations: manifest.operations.keys().collect(),
                            selected_instance: sources
                                .selected(connector)
                                .map(|record| &record.instance.instance_id),
                        }
                    })
                    .collect();
                return render_json(&Output::Connectors {
                    connectors,
                    instances: listed.iter().map(InstanceView::from).collect(),
                    grants: sources.grants.as_ref().ok(),
                    grants_unavailable: sources.grants.as_ref().err(),
                });
            }
            Ok(list_text(&connectors, &sources, &listed))
        }
        ConnectorAction::Inspect { connector } => {
            let (connector, scope) = in_workspace(workspace, connector, plan)?;
            let readiness = admission::connector_readiness_at(
                &connector,
                workspace.env(),
                workspace.cwd(),
                &scope,
            )?;
            let records = records(&instances)?
                .into_iter()
                .filter(|record| record.instance.connector == connector.name)
                .collect::<Vec<_>>();
            let listed = listed(workspace, &records)?;
            if plan.json {
                return render_json(&Output::Inspect {
                    connector: &connector.manifest,
                    connector_binding: connector.binding(),
                    instances: listed.iter().map(InstanceView::from).collect(),
                    readiness: &readiness,
                });
            }
            Ok(inspect_text(&connector, &listed, &readiness))
        }
        ConnectorAction::Revoke { name } => {
            let revoked = ConnectorSetup::new(&instances, workspace).revoke(name)?;
            let (kind, name, untold, ended) = match &revoked {
                Revoked::Instance(name) => ("instance", name, None, &[][..]),
                Revoked::Grant(name) => ("grant", name, None, &[][..]),
                Revoked::Connection {
                    instance,
                    untold,
                    ended,
                } => ("connection", instance, untold.as_deref(), ended.as_slice()),
            };
            if plan.json {
                return render_json(&Output::Revoke {
                    revoked: kind,
                    name,
                    untold,
                    ended: ended
                        .iter()
                        .map(|connection| EndedView {
                            connection: &connection.id,
                            connector: &connection.connector,
                        })
                        .collect(),
                });
            }
            Ok(match (untold, ended) {
                (Some(why), _) => format!(
                    "revoked {kind} {name}; its provider wasn't told ({why}), so it may still list runx's app until you remove it there\n"
                ),
                (None, []) => format!("revoked {kind} {name}\n"),
                (None, ended) => format!(
                    "revoked {kind} {name}; {} shared its grant at the provider, so {} ended with it: connect one again with `runx connector use <connector> --connect`\n",
                    ended
                        .iter()
                        .map(|connection| connection.connector.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                    if ended.len() == 1 {
                        "its connection"
                    } else {
                        "their connections"
                    }
                ),
            })
        }
        ConnectorAction::Use {
            connector,
            choice,
            scopes,
            parameters,
        } => {
            let (connector, _) = in_workspace(workspace, connector, plan)?;
            let request = match choice {
                UseChoice::Default => UseRequest::Default,
                UseChoice::Existing(name) => UseRequest::Existing(name),
                UseChoice::Session => UseRequest::Session,
                UseChoice::Connect => UseRequest::Connect,
                UseChoice::Credential { credential } => UseRequest::Credential { credential },
                UseChoice::Secret { credential, secret } => UseRequest::Secret {
                    credential: credential.as_ref(),
                    secret,
                },
                UseChoice::Hosted { target, secret } => UseRequest::Hosted {
                    target: target.as_deref(),
                    secret: secret.as_ref(),
                },
            };
            // A person is shown the link and waited for; a program asking
            // for JSON gets the link and the command that finishes the grant
            // at once, to hand on.
            let options = UseOptions {
                new_account: false,
                target: None,
                scopes: scopes.clone(),
                parameters: instance_parameters(parameters),
                wait: if plan.json {
                    std::time::Duration::ZERO
                } else {
                    HOSTED_GRANT_WAIT
                },
            };
            // A credential whose variable is not set is asked for, never
            // taken from argv.
            let setup = ConnectorSetup::new(&instances, workspace)
                .reading_secrets(&crate::cli_io::read_secret);
            let setup = if plan.json {
                setup
            } else {
                setup.showing_links(&crate::cli_io::show_link)
            };
            match setup.use_connector(&connector, request, &options)? {
                UseOutcome::Selected(instance) => {
                    // A connection just made is kept alive by the host.
                    if matches!(
                        instance.authority,
                        runx_contracts::InstanceAuthority::Connection { .. }
                    ) {
                        crate::always_on::ring_connections(workspace);
                    }
                    if plan.json {
                        return render_json(&Output::Use {
                            selected: &instance,
                        });
                    }
                    Ok(format!(
                        "{} uses {}\n",
                        connector.name,
                        instance_summary(&instance)
                    ))
                }
                UseOutcome::Pending {
                    session_id,
                    authorization_url,
                    mut finish,
                    ..
                } => {
                    if let Some(skill) = &plan.skill {
                        finish.push_str(&format!(
                            " --skill {} --connector-digest {}",
                            crate::resume::shell_token(skill),
                            connector.connector_digest,
                        ));
                    }
                    if plan.json {
                        return render_pending(&session_id, authorization_url.as_deref(), &finish);
                    }
                    // The link was shown on stderr before the wait.
                    Ok(format!(
                        "{} is not authorized yet; once it is, run:\n  {finish}\n",
                        connector.name
                    ))
                }
            }
        }
        ConnectorAction::ImportMcp(server) => {
            let (tools, server) = match server {
                McpImport::StreamableHttp { url, secret } => (
                    setup::served_mcp_tools(
                        url,
                        secret.as_ref(),
                        workspace.env(),
                        workspace.cwd(),
                    )?,
                    url.clone(),
                ),
                McpImport::Stdio { command, args } => (
                    setup::served_stdio_mcp_tools(command, args, workspace.env())?,
                    std::iter::once(command)
                        .chain(args)
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(" "),
                ),
            };
            if plan.json {
                return render_json(&Output::ImportMcp { tools: &tools });
            }
            let mut out = format!("{server} serves {} tools\n", tools.len());
            for tool in &tools {
                out.push_str(&format!("  {}  {}\n", tool.name, tool.tool_digest));
            }
            out.push_str(
                "pin one in an operation as implementation: {mcp: {tool: <name>, tool_digest: <digest>, arguments: ...}}\n",
            );
            Ok(out)
        }
    }
}

/// A runtime capability, one of the plugin runx was invoked in, or a version
/// runx added, by name.
fn in_workspace(
    workspace: &WorkspaceEnv,
    connector: &str,
    plan: &ConnectorPlan,
) -> Result<(Arc<LoadedConnector>, std::path::PathBuf), String> {
    let skill = plan
        .skill
        .as_ref()
        .map(|skill| {
            let path = runx_runtime::registry::resolve::resolve_skill_path(
                std::path::Path::new(skill),
                workspace.cwd(),
                workspace.env(),
            )?;
            runx_runtime::load_validated_skill_package(&path).map_err(|error| error.to_string())
        })
        .transpose()?;
    let (scope, packaged) = match &skill {
        Some(skill) => (skill.directory.as_path(), true),
        None => (workspace.paths().cwd(), false),
    };
    let connector = ConnectorScope::in_project(scope, workspace.paths())
        .and_then(|scope| scope.named(connector))
        .map_err(|error| error.to_string())?;
    if (packaged
        && matches!(plan.action, ConnectorAction::Use { .. })
        && plan.connector_digest.is_none())
        || plan
            .connector_digest
            .as_ref()
            .is_some_and(|expected| expected != connector.connector_digest.as_str())
    {
        return Err("the selected connector does not match the pinned connector digest".to_owned());
    }
    Ok((connector, scope.to_path_buf()))
}

/// Apply a person's scoped setup choice without ever reading a credential
/// from the control channel. Provider consent stays in the Connect session.
pub(crate) fn apply_setup(
    workspace: &WorkspaceEnv,
    args: &runx_contracts::control::SetupApplyArgs,
    coverage: &[&runx_contracts::admission::ConnectorSetupRequirement],
) -> Result<
    (
        serde_json::Value,
        Option<runx_contracts::admission::ConnectionSelection>,
    ),
    String,
> {
    use runx_contracts::control::SetupAction;
    let plan = ConnectorPlan {
        action: ConnectorAction::Use {
            connector: args.binding.connector.to_string(),
            choice: UseChoice::Default,
            scopes: Vec::new(),
            parameters: BTreeMap::new(),
        },
        json: true,
        skill: args.skill_scope.as_ref().map(ToString::to_string),
        connector_digest: Some(args.binding.connector_digest.to_string()),
    };
    let (connector, _) = in_workspace(workspace, args.binding.connector.as_str(), &plan)?;
    if connector.binding() != args.binding {
        return Err("the selected connector binding moved; read setup again".to_owned());
    }
    if let SetupAction::OpenSecureEntry { secret, .. } = &args.action {
        open_secure_entry(workspace, secret)?;
        return Ok((serde_json::json!({ "status": "entry_opened" }), None));
    }
    if args.scopes.is_empty()
        || args.scopes.iter().any(|scope| {
            !connector
                .manifest
                .operations
                .values()
                .any(|operation| operation.scopes.iter().any(|allowed| allowed == scope))
        })
    {
        return Err(
            "setup needs explicit scopes from the connector's declared operations".to_owned(),
        );
    }
    let instances = Instances::new(
        KernelStore::for_project(workspace.paths()).map_err(|error| error.to_string())?,
    )
    .for_setup();
    let request = match &args.action {
        SetupAction::Connect => UseRequest::Connect,
        SetupAction::BeginConnect { secret } => UseRequest::Hosted {
            target: args.target.as_ref().map(|target| target.as_str()),
            secret: secret.as_ref(),
        },
        SetupAction::FinishConnect { session_id } => UseRequest::Existing(session_id.as_str()),
        SetupAction::ConfirmLocalSession => UseRequest::Session,
        SetupAction::SelectInstance { instance_id } => UseRequest::Existing(instance_id.as_str()),
        SetupAction::SelectHostedGrant { grant_id } => UseRequest::Existing(grant_id.as_str()),
        SetupAction::BindSecret {
            credential, secret, ..
        } => UseRequest::Secret {
            credential: Some(credential),
            secret,
        },
        SetupAction::OpenSecureEntry { .. } => unreachable!("secure entry was handled"),
    };
    let scopes = coverage
        .iter()
        .flat_map(|needed| needed.scopes.iter().map(ToString::to_string))
        .collect::<std::collections::BTreeSet<_>>();
    let options = UseOptions {
        scopes: scopes.into_iter().collect(),
        target: args.target.clone(),
        parameters: args.parameters.clone(),
        new_account: true,
        ..UseOptions::default()
    };
    let setup = ConnectorSetup::new(&instances, workspace);
    let outcome = match &args.action {
        SetupAction::SelectHostedGrant { grant_id } => setup
            .confirm_setup_grant(&connector, grant_id.as_str(), &options)
            .map(|instance| UseOutcome::Selected(Box::new(instance))),
        SetupAction::SelectInstance { instance_id } => setup
            .verify_selection(&connector, instance_id, &options)
            .map(|instance| UseOutcome::Selected(Box::new(instance))),
        SetupAction::FinishConnect { session_id } => {
            match setup.finish_connect(&connector, session_id.as_str(), &options)? {
                FinishConnect::Outcome(outcome) => Ok(outcome),
                FinishConnect::Ended(reason) => {
                    return Ok((
                        serde_json::json!({ "status": "ended", "reason": reason }),
                        None,
                    ));
                }
            }
        }
        _ => setup.use_connector(&connector, request, &options),
    }?;
    match outcome {
        UseOutcome::Selected(instance) => {
            let instance = setup.verify_selection(&connector, &instance.instance_id, &options)?;
            // A connection just made is kept alive by the host.
            if matches!(
                instance.authority,
                runx_contracts::InstanceAuthority::Connection { .. }
            ) {
                crate::always_on::ring_connections(workspace);
            }
            for needed in coverage.iter().skip(1) {
                let exact = UseOptions {
                    scopes: needed.scopes.iter().map(ToString::to_string).collect(),
                    target: needed.target.clone(),
                    ..options.clone()
                };
                setup.verify_selection(&connector, &instance.instance_id, &exact)?;
            }
            let selection = runx_contracts::admission::ConnectionSelection::of(&instance)
                .map_err(|error| error.to_string())?;
            Ok((
                serde_json::json!({ "status": "selected", "instance": instance.instance_id }),
                Some(selection),
            ))
        }
        UseOutcome::Pending {
            session_id,
            authorization_url,
            poll_after_ms,
            expires_at,
            ..
        } => Ok((
            serde_json::json!({
                "status": "pending", "session_id": session_id, "authorization_url": authorization_url,
                "poll_after_ms": poll_after_ms, "expires_at": expires_at,
            }),
            None,
        )),
    }
}

/// Send the operator to the existing non-echoing secret prompt. The app
/// never receives or transports the secret value.
fn open_secure_entry(workspace: &WorkspaceEnv, secret: &SecretName) -> Result<(), String> {
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let text = |path: &std::path::Path| {
        path.to_str()
            .map(crate::resume::shell_token)
            .ok_or("the runx host path is not UTF-8")
    };
    let command = format!(
        "cd {} && RUNX_HOME={} {} secret set {}",
        text(workspace.cwd())?,
        text(workspace.paths().home())?,
        text(&executable)?,
        crate::resume::shell_token(secret.as_str()),
    );
    use std::process::{Command, Stdio};
    let fallback = || format!("Open a terminal on the runx host and enter: {command}");
    if cfg!(target_os = "macos") {
        let status = Command::new("/usr/bin/osascript")
            .args([
                "-e",
                "on run argv\ntell application \"Terminal\"\nactivate\ndo script (item 1 of argv)\nend tell\nend run",
                &command,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|_| fallback())?;
        if !status.success() {
            return Err(fallback());
        }
    } else if cfg!(target_os = "linux") {
        let terminal = ["/usr/bin/xdg-terminal-exec", "/usr/bin/x-terminal-emulator"]
            .into_iter()
            .find(|path| std::path::Path::new(path).is_file())
            .ok_or_else(fallback)?;
        let mut launch = Command::new(terminal);
        if terminal.ends_with("/x-terminal-emulator") {
            launch.arg("-e");
        }
        let mut child = launch
            .args(["/bin/sh", "-c", &command])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| fallback())?;
        match child.try_wait().map_err(|_| fallback())? {
            Some(status) if !status.success() => return Err(fallback()),
            Some(_) => {}
            None => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
        }
    } else {
        return Err(fallback());
    }
    Ok(())
}

fn placements(manifest: &ConnectorManifest) -> Vec<&'static str> {
    [
        manifest.placements.hosted.as_ref().map(|_| "hosted"),
        manifest.placements.local.as_ref().map(|_| "local"),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// An instance as runx lists it: its record, and why its connection ended,
/// when its provider ended it.
struct Listed<'a> {
    record: &'a InstanceRecord,
    ended: Option<String>,
}

fn listed<'a>(
    workspace: &WorkspaceEnv,
    records: &'a [InstanceRecord],
) -> Result<Vec<Listed<'a>>, String> {
    records
        .iter()
        .map(|record| {
            Ok(Listed {
                record,
                ended: connection_ended(workspace.paths(), &record.instance)?,
            })
        })
        .collect()
}

fn inspect_text(
    connector: &LoadedConnector,
    records: &[Listed<'_>],
    readiness: &[Readiness],
) -> String {
    let manifest = &connector.manifest;
    let mut out = format!(
        "{} ({})\n{}\n",
        manifest.title, manifest.name, manifest.description
    );
    out.push_str(&format!(
        "placements: {}\n",
        placements(manifest).join(", ")
    ));
    let auth = &manifest.auth;
    let mut authorities = Vec::new();
    if auth.delegated.is_some() {
        authorities.push("delegated grant".to_owned());
    }
    for (name, declaration) in &auth.credentials {
        authorities.push(format!("credential {name} ({})", declaration.kind));
    }
    if let Some(session) = &auth.session {
        authorities.push(format!("{} session", session.kind().as_str()));
    }
    if auth.none.is_some() {
        authorities.push("public".to_owned());
    }
    out.push_str(&format!("authority: {}\n", authorities.join(", ")));
    out.push_str("operations:\n");
    for (name, operation) in &manifest.operations {
        let kind = operation.implementation.as_ref().map(Implementation::kind);
        let hosted = manifest
            .implements(operation, runx_contracts::connector::Placement::Hosted)
            .then_some("hosted");
        let implementations = [hosted, kind].into_iter().flatten().collect::<Vec<_>>();
        out.push_str(&format!(
            "  {name}  {}  [{}]  {}\n",
            operation.verb.as_str(),
            operation
                .scopes
                .iter()
                .map(|scope| scope.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            if implementations.is_empty() {
                "declared only".to_owned()
            } else {
                implementations.join(", ")
            }
        ));
    }
    if records.is_empty() {
        // How to set one up is the whole answer: each operation would only
        // repeat that it has no instance.
        out.push_str("instances: none\n");
        for form in setup_forms(connector) {
            out.push_str(&format!("  set up: {form}\n"));
        }
        return out;
    }
    out.push_str("instances:\n");
    for record in records {
        out.push_str(&format!("  {}", instance_line(record)));
    }
    for line in readiness.iter().map(crate::skill::readiness_line) {
        out.push_str(&line);
    }
    out
}

/// Each connector in reach with the instance it uses, then every instance
/// and the signed-in account's grants.
fn list_text(
    connectors: &[Arc<LoadedConnector>],
    sources: &AuthoritySources,
    listed: &[Listed<'_>],
) -> String {
    let mut out = String::new();
    for connector in connectors {
        let manifest = &connector.manifest;
        let selected = sources.selected(connector);
        let operations = manifest.operations.len();
        out.push_str(&format!(
            "{}  {}  [{}]  {operations} operation{}{}\n",
            connector.name,
            manifest.title,
            placements(manifest).join(", "),
            if operations == 1 { "" } else { "s" },
            selected
                .map(|record| format!("  using {}", record.instance.instance_id))
                .unwrap_or_default()
        ));
    }
    if !listed.is_empty() {
        out.push_str("instances:\n");
        for record in listed {
            out.push_str(&format!("  {}", instance_line(record)));
        }
    }
    match &sources.grants {
        Ok(grants) if !grants.is_empty() => {
            out.push_str("grants:\n");
            for grant in grants {
                out.push_str(&format!(
                    "  {}  {}  {}\n",
                    grant.grant_id, grant.provider, grant.status
                ));
            }
        }
        Ok(_) => {}
        Err(reason) => out.push_str(&format!("grants: unavailable ({reason})\n")),
    }
    out
}

fn instance_line(listed: &Listed<'_>) -> String {
    let record = listed.record;
    format!(
        "{}{}{}{}\n",
        instance_summary(&record.instance),
        if record.selected { ", selected" } else { "" },
        if record.revoked { ", revoked" } else { "" },
        listed
            .ended
            .as_ref()
            .map(|why| format!(
                ", ended by its provider ({why}): connect it again with `runx connector use {} --connect`",
                record.instance.connector
            ))
            .unwrap_or_default()
    )
}

fn instance_summary(instance: &ConnectorInstance) -> String {
    let source = match &instance.authority {
        InstanceAuthority::Secret { secret, .. } => format!(" from secret {secret}"),
        InstanceAuthority::Environment { variable, .. } => format!(" from {variable}"),
        _ => instance
            .account_id
            .as_ref()
            .map(|account| format!(" as {account}"))
            .unwrap_or_default(),
    };
    format!(
        "{} ({}, {} {}{source})",
        instance.instance_id,
        instance.connector,
        instance.placement.as_str(),
        instance.authority.kind(),
    )
}

#[derive(Serialize)]
#[serde(untagged)]
enum Output<'a> {
    Connectors {
        connectors: Vec<ConnectorSummary<'a>>,
        /// Every instance in the project, each naming its connector.
        instances: Vec<InstanceView<'a>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        grants: Option<&'a Vec<HostedProviderGrant>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        grants_unavailable: Option<&'a String>,
    },
    Inspect {
        connector: &'a ConnectorManifest,
        connector_binding: runx_contracts::connector::ConnectorBinding,
        instances: Vec<InstanceView<'a>>,
        readiness: &'a [Readiness],
    },
    Revoke {
        revoked: &'static str,
        name: &'a str,
        /// Why its provider wasn't told, when it wasn't.
        #[serde(skip_serializing_if = "Option::is_none")]
        untold: Option<&'a str>,
        /// The connections that shared its grant at the provider, ended with it.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        ended: Vec<EndedView<'a>>,
    },
    Use {
        selected: &'a ConnectorInstance,
    },
    ImportMcp {
        tools: &'a [setup::ServedTool],
    },
}

#[derive(Serialize)]
struct ConnectorSummary<'a> {
    connector_binding: runx_contracts::connector::ConnectorBinding,
    title: &'a NonEmptyString,
    description: &'a NonEmptyString,
    placements: Vec<&'static str>,
    operations: Vec<&'a OperationName>,
    selected_instance: Option<&'a InstanceId>,
}

#[derive(Serialize)]
struct InstanceView<'a> {
    #[serde(flatten)]
    instance: &'a ConnectorInstance,
    selected: bool,
    revoked: bool,
    /// Why its connection's provider ended it, when it did.
    #[serde(skip_serializing_if = "Option::is_none")]
    ended: Option<&'a str>,
}

impl<'a> From<&'a Listed<'a>> for InstanceView<'a> {
    fn from(listed: &'a Listed<'a>) -> Self {
        Self {
            instance: &listed.record.instance,
            selected: listed.record.selected,
            revoked: listed.record.revoked,
            ended: listed.ended.as_deref(),
        }
    }
}

#[derive(Serialize)]
struct EndedView<'a> {
    connection: &'a str,
    connector: &'a str,
}

/// A hosted grant waiting on the person: the session and what finishes it.
fn render_pending(
    session_id: &str,
    authorization_url: Option<&str>,
    finish: &str,
) -> Result<String, String> {
    serde_json::to_string_pretty(&serde_json::json!({
        "status": "pending",
        "session_id": session_id,
        "authorization_url": authorization_url,
        "finish": finish,
    }))
    .map(|value| format!("{value}\n"))
    .map_err(|error| error.to_string())
}

fn render_json(output: &Output<'_>) -> Result<String, String> {
    #[derive(Serialize)]
    struct Envelope<'a> {
        status: &'static str,
        #[serde(flatten)]
        output: &'a Output<'a>,
    }
    serde_json::to_string_pretty(&Envelope {
        status: "success",
        output,
    })
    .map(|value| format!("{value}\n"))
    .map_err(|error| error.to_string())
}

/// The parameters an instance pins, from `--parameter` flags.
pub(crate) fn instance_parameters(parameters: &BTreeMap<String, String>) -> JsonObject {
    parameters
        .iter()
        .map(|(name, value)| (name.clone(), JsonValue::String(value.clone())))
        .collect()
}

/// `<name>=<value>` from a `--parameter` flag.
pub(crate) fn parameter(value: &str) -> Result<(String, String), String> {
    match value.split_once('=') {
        Some((name, value)) if !name.is_empty() && !value.is_empty() => {
            Ok((name.to_owned(), value.to_owned()))
        }
        _ => Err(format!("--parameter takes <name>=<value>, not {value}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(args: &[&str]) -> Result<ConnectorPlan, String> {
        parse_connector_plan(&args.iter().map(OsString::from).collect::<Vec<_>>())
    }

    #[test]
    fn session_parameters_reach_native_confirmation() -> Result<(), String> {
        let parsed = plan(&[
            "connector",
            "use",
            "reddit",
            "--session",
            "--parameter",
            "account=example_builder",
        ])?;
        let ConnectorAction::Use {
            choice, parameters, ..
        } = parsed.action
        else {
            return Err("expected connector setup".to_owned());
        };
        assert_eq!(choice, UseChoice::Session);
        assert_eq!(
            parameters.get("account").map(String::as_str),
            Some("example_builder")
        );
        Ok(())
    }

    #[test]
    fn a_secret_is_bound_by_name_and_the_flags_it_replaced_are_gone() -> Result<(), String> {
        let ConnectorAction::Use { choice, .. } = plan(&[
            "connector",
            "use",
            "sentry",
            "--credential",
            "token",
            "--secret",
            "sentry-work",
        ])?
        .action
        else {
            return Err("expected connector setup".to_owned());
        };
        assert_eq!(
            choice,
            UseChoice::Secret {
                credential: CredentialName::new("token"),
                secret: SecretName::new("sentry-work").ok_or("a secret name")?,
            }
        );
        let ConnectorAction::Use { choice, .. } = plan(&[
            "connector",
            "use",
            "ausca/inbox",
            "--hosted",
            "--secret",
            "inbox",
        ])?
        .action
        else {
            return Err("expected connector setup".to_owned());
        };
        assert_eq!(
            choice,
            UseChoice::Hosted {
                target: None,
                secret: SecretName::new("inbox"),
            }
        );
        for removed in [
            &["connector", "use", "sentry", "--profile", "work"][..],
            &["connector", "use", "sentry", "--from", "op://a/b/c"][..],
            &[
                "connector",
                "import-mcp",
                "https://a.example",
                "--bearer-stdin",
            ][..],
        ] {
            let refused = plan(removed).err().ok_or("a removed flag parsed")?;
            assert!(
                refused.starts_with("unknown connector argument"),
                "{refused}"
            );
        }
        assert!(plan(&["connector", "use", "sentry", "existing", "--secret", "x"]).is_err());
        assert!(plan(&["connector", "use", "github", "--session", "--secret", "x"]).is_err());
        assert!(plan(&["connector", "list", "--secret", "x"]).is_err());
        Ok(())
    }

    #[test]
    fn import_mcp_takes_one_url_and_its_token_from_a_secret_only() {
        assert_eq!(
            plan(&[
                "connector",
                "import-mcp",
                "https://mcp.example.com/mcp",
                "--secret",
                "mcp-example",
                "-j"
            ]),
            Ok(ConnectorPlan {
                action: ConnectorAction::ImportMcp(McpImport::StreamableHttp {
                    url: "https://mcp.example.com/mcp".to_owned(),
                    secret: SecretName::new("mcp-example"),
                }),
                json: true,
                skill: None,
                connector_digest: None,
            })
        );
        assert_eq!(
            plan(&[
                "connector",
                "import-mcp",
                "-j",
                "--",
                "npx",
                "-y",
                "server",
                "--flag"
            ]),
            Ok(ConnectorPlan {
                action: ConnectorAction::ImportMcp(McpImport::Stdio {
                    command: "npx".to_owned(),
                    args: vec!["-y".to_owned(), "server".to_owned(), "--flag".to_owned()],
                }),
                json: true,
                skill: None,
                connector_digest: None,
            })
        );
        assert!(plan(&["connector", "import-mcp", "--"]).is_err());
        assert!(plan(&["connector", "import-mcp", "https://a.example", "--", "npx"]).is_err());
        assert!(plan(&["connector", "import-mcp", "--secret", "x", "--", "npx"]).is_err());
        assert!(plan(&["connector", "list", "--", "npx"]).is_err());
        assert!(plan(&["connector", "import-mcp"]).is_err());
        assert!(plan(&["connector", "import-mcp", "https://a.example", "--session"]).is_err());
    }
}
