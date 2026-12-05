//! One place a connector's authority is set up, listed and removed:
//! `runx connector use`, `runx connector list` and `runx connector revoke`.
//!
//! Five authority sources exist: an instance confirmed earlier, a local
//! session (a signed-in tool such as `gh`, or a browser profile), the
//! variable a credential's declaration delivers it in, a secret the operator
//! keeps in runx (`runx secret`), and a runx Connect grant. Setup composes the
//! confirmations in [`super::setup`]; it never picks between accounts for the
//! operator, and a request it cannot resolve to one source is refused with
//! the exact forms that would.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use runx_contracts::admission::{
    ConnectorSetupChoice, ConnectorSetupReason, ConnectorSetupRequirement,
};
use runx_contracts::connector::{
    ConnectorOperation, CredentialName, EnvName, HostedCallers, LocalAuth, Placement, SecretName,
};
use runx_contracts::{ConnectorInstance, InstanceAuthority, JsonObject};
use runx_core::policy::{ConnectorBoundsComparator, FamilySubsetComparator};
use serde_json::Value;

use super::connectors::LoadedConnector;
use super::instances::{InstanceRecord, Instances};
use super::operation::hosted::{HostedClient, HostedSession};
use super::setup;
use crate::hosted_api::{
    ConnectSession, HostedApiEnvironment, HostedApiOperationError, HostedConnectAction,
    HostedConnectStart,
};
use crate::http::RuntimeHttpTransport;
use crate::provider_operations::HostedProviderGrant;
use crate::services::WorkspaceEnv;

type Transport = Arc<dyn RuntimeHttpTransport + Send + Sync>;

/// How often a pending Connect session is asked again when it does not say.
const DEFAULT_POLL: Duration = Duration::from_secs(2);
const MIN_POLL: Duration = Duration::from_millis(250);

/// What `runx connector use <ref>` names.
#[derive(Clone, Copy, Debug)]
pub enum UseRequest<'a> {
    /// No selector: the one available path.
    Default,
    /// An instance confirmed earlier, an active grant, or a pending Connect
    /// session, by its id.
    Existing(&'a str),
    /// The connector's local session, as signed in now.
    Session,
    /// The connector's `credential`: bound to the variable its declaration
    /// delivers it in when that is set, else read from the operator and kept
    /// as a new secret named after the connector.
    Credential { credential: &'a CredentialName },
    /// The connector's `credential`, or its only one, bound to the secret
    /// `secret` names and read from it on every call.
    Secret {
        credential: Option<&'a CredentialName>,
        secret: &'a SecretName,
    },
    /// A new connection this runx holds: the person consents in a browser
    /// at the link runx.ai gives, and runx keeps the tokens.
    Connect,
    /// A new runx Connect grant: delegated, or holding the one credential the
    /// connector's hosted placement names, read from `secret` when given,
    /// else from its variable when that is set, else from the operator.
    Hosted {
        target: Option<&'a str>,
        secret: Option<&'a SecretName>,
    },
}

/// Asks the operator for a credential whose variable is not set, given what
/// to ask for: the CLI asks on a terminal and reads stdin otherwise.
pub type SecretReader<'a> = &'a dyn Fn(&str) -> Result<String, String>;

/// Shows the operator where to authorize a new Connect grant, given the
/// connector and the link, as soon as Connect returns it: the wait for the
/// grant is only useful once the person has the link.
pub type LinkShower<'a> = &'a dyn Fn(&str, &str);

/// How long `use --hosted` waits for the person to authorize before it
/// returns the command that finishes the grant.
pub const HOSTED_GRANT_WAIT: Duration = Duration::from_secs(120);

/// What narrows the instance `use` confirms.
#[derive(Clone, Debug, Default)]
pub struct UseOptions {
    /// The scopes it serves; empty serves every scope its authority can.
    pub scopes: Vec<String>,
    /// The exact grant target a setup action must verify at readback.
    pub target: Option<runx_contracts::schema::NonEmptyString>,
    /// The parameters the instance pins.
    pub parameters: JsonObject,
    /// How long a new hosted grant is waited for before `use` returns what
    /// finishes it.
    pub wait: Duration,
    pub new_account: bool,
}

/// The outcome of `runx connector use`.
#[derive(Clone, Debug)]
pub enum UseOutcome {
    /// The confirmed instance, now the connector's selected one.
    Selected(Box<ConnectorInstance>),
    /// A hosted grant waiting on the person: authorize at
    /// `authorization_url`, then run `finish`.
    Pending {
        session_id: String,
        authorization_url: Option<String>,
        poll_after_ms: Option<u64>,
        expires_at: Option<String>,
        finish: String,
    },
}

/// The Connect session for a scoped setup action has ended.
#[derive(Clone, Copy, Debug, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectEnd {
    Expired,
    Failed,
}

pub enum FinishConnect {
    Outcome(UseOutcome),
    Ended(ConnectEnd),
}

/// Every authority source the project holds for connectors, by source. The
/// secrets they name are the home's, which `runx secret list` shows.
#[derive(Clone, Debug)]
pub struct AuthoritySources {
    pub instances: Vec<InstanceRecord>,
    /// The Connect grants the signed-in account holds, or why they could not
    /// be read (an unavailable account is never an empty list).
    pub grants: Result<Vec<HostedProviderGrant>, String>,
}

impl AuthoritySources {
    /// The instance `connector` runs under, if one is selected.
    #[must_use]
    pub fn selected(&self, connector: &LoadedConnector) -> Option<&InstanceRecord> {
        self.instances.iter().find(|record| {
            record.selected && !record.revoked && record.instance.connector == connector.name
        })
    }
}

/// Why `instance`'s connection ended, when its provider ended it: it's
/// listed so, and connected again with `runx connector use <connector>
/// --connect`.
///
/// # Errors
///
/// Returns why the connection's record couldn't be read.
pub fn connection_ended(
    paths: &crate::paths::RunxPaths,
    instance: &ConnectorInstance,
) -> Result<Option<String>, String> {
    let InstanceAuthority::Connection { connection, .. } = &instance.authority else {
        return Ok(None);
    };
    Ok(crate::connections::read(paths, connection.as_str())
        .map_err(|fault| fault.to_string())?
        .and_then(|held| held.ended)
        .map(|ended| ended.why))
}

/// What `runx connector revoke` removed.
#[derive(Clone, Debug)]
pub enum Revoked {
    Instance(String),
    Grant(String),
    /// A connection's instance, its connection revoked and forgotten; why
    /// its provider wasn't told, when it wasn't; and the connections that
    /// shared its grant at the provider, ended with it.
    Connection {
        instance: String,
        untold: Option<String>,
        ended: Vec<crate::connections::Connection>,
    },
}

/// One command that sets a connector up on a placement it declares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetupForm {
    pub command: String,
    pub choice: ConnectorSetupChoice,
    /// The variable the command reads the credential from; when it is not
    /// set, the command asks for the credential.
    pub variable: Option<EnvName>,
    /// The program a session form runs for its token, as the manifest
    /// declares it.
    pub runs: Option<String>,
}

impl fmt::Display for SetupForm {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.command)?;
        if let Some(variable) = &self.variable {
            write!(formatter, " (reads {variable}, else asks for it)")?;
        }
        if let Some(runs) = &self.runs {
            write!(formatter, " (runs `{runs}`)")?;
        }
        Ok(())
    }
}

impl SetupForm {
    /// The form in a refusal: the command quoted so it can be run as given.
    fn quoted(&self) -> String {
        let mut quoted = format!("`{}`", self.command);
        if let Some(variable) = &self.variable {
            quoted.push_str(&format!(" (reads {variable}, else asks for it)"));
        }
        if let Some(runs) = &self.runs {
            quoted.push_str(&format!(" (runs `{runs}`)"));
        }
        quoted
    }
}

/// The commands that set `connector` up, one per way each placement it
/// declares authorizes it: what `runx connector inspect` lists and what an
/// ambiguous `runx connector use` offers. A public API needs none: it runs
/// under its public instance until another is selected.
#[must_use]
pub fn setup_forms(connector: &LoadedConnector) -> Vec<SetupForm> {
    let manifest = &connector.manifest;
    let use_ = format!("runx connector use {}", connector.name);
    let credential = |name: &CredentialName| {
        let variable = manifest
            .auth
            .credentials
            .get(name)
            .and_then(|declaration| declaration.env().cloned());
        SetupForm {
            command: format!("{use_} --credential {name}"),
            choice: ConnectorSetupChoice::BindCredential {
                credential: name.clone(),
                variable: variable.clone(),
            },
            variable,
            runs: None,
        }
    };
    let mut forms = Vec::new();
    if let Some(local) = &manifest.placements.local {
        for auth in local.auth.iter() {
            match auth {
                LocalAuth::None => {}
                LocalAuth::Session => {
                    let runs = super::session::CommandSession::of(manifest)
                        .map(|session| session.command_line())
                        .or_else(|| {
                            super::session::ManagedCommandSession::of(manifest)
                                .map(|session| session.command_line())
                        });
                    if let Some(runs) = runs {
                        forms.push(SetupForm {
                            command: format!("{use_} --session"),
                            choice: ConnectorSetupChoice::ConfirmLocalSession,
                            variable: None,
                            runs: Some(runs),
                        });
                    } else if let Some(runx_contracts::connector::SessionAuth::HostBrowser {
                        process,
                    }) = &manifest.auth.session
                    {
                        forms.push(SetupForm {
                            command: format!("{use_} --session"),
                            choice: ConnectorSetupChoice::ConfirmLocalSession,
                            variable: None,
                            runs: Some(process.tool.to_string()),
                        });
                    }
                }
                LocalAuth::Credentials => {
                    forms.extend(manifest.auth.credentials.keys().map(credential))
                }
                LocalAuth::Delegated => forms.push(SetupForm {
                    command: format!("{use_} --connect"),
                    choice: ConnectorSetupChoice::Connect,
                    variable: None,
                    runs: None,
                }),
            }
        }
    }
    if let Some(hosted) = manifest.placements.hosted.as_ref() {
        forms.push(SetupForm {
            command: format!("{use_} --hosted"),
            choice: ConnectorSetupChoice::BeginConnect {
                credential: Some(hosted.credential.clone()),
            },
            variable: manifest
                .auth
                .credentials
                .get(&hosted.credential)
                .and_then(|declaration| declaration.env().cloned()),
            runs: None,
        });
    }
    forms
}

/// Setup choices for an exact operation, using the same placements and
/// credential declarations as the connector command.
pub(crate) fn operation_setup(
    connector: &LoadedConnector,
    operation: &ConnectorOperation,
    reason: ConnectorSetupReason,
) -> Option<ConnectorSetupRequirement> {
    let local = connector.manifest.implements(operation, Placement::Local);
    // A hosted placement only the hosted runtime calls is served by what a
    // purchase holds: nothing a run's person connects reaches it, so a run
    // waits on no setup for it.
    let hosted = connector.manifest.implements(operation, Placement::Hosted)
        && connector
            .manifest
            .placements
            .hosted
            .as_ref()
            .is_some_and(|hosted| hosted.callers == HostedCallers::Public);
    let choices = setup_forms(connector)
        .into_iter()
        .map(|form| form.choice)
        .filter(|choice| match choice {
            ConnectorSetupChoice::RestoreHostedGrant { .. } => false,
            ConnectorSetupChoice::ConfirmLocalSession | ConnectorSetupChoice::Connect => local,
            ConnectorSetupChoice::BindCredential { credential, .. } => {
                local && operation.credentials.contains(credential)
            }
            ConnectorSetupChoice::BeginConnect { credential } => {
                hosted
                    && (operation.implementation.is_none()
                        || credential
                            .as_ref()
                            .is_none_or(|credential| operation.credentials.contains(credential)))
            }
        })
        .collect::<Vec<_>>();
    (!choices.is_empty()).then(|| ConnectorSetupRequirement {
        binding: connector.binding(),
        uses: Vec::new(),
        instances: Vec::new(),
        stored: Vec::new(),
        pinned: None,
        skill_scope: None,
        reason,
        target: None,
        parameters: connector.manifest.parameters.clone(),
        scopes: operation.scopes.iter().cloned().collect(),
        choices,
    })
}

/// Re-read the proposed instance through normal capability evidence before
/// letting an operator bind it to a waiting use.
pub(crate) fn verify_for_setup(
    context: super::admission::Context<'_>,
    connector: &LoadedConnector,
    instance: &ConnectorInstance,
    options: &UseOptions,
) -> Result<(), String> {
    if connector.manifest_digest != instance.manifest_digest
        || connector.connector_digest != instance.connector_digest
    {
        return Err("the connection was confirmed for a different connector revision".to_owned());
    }
    let capability = super::capability::evidence(&super::capability::CapabilityRequest {
        connector,
        instance,
        hosted: context.hosted,
        env: context.env,
        cwd: context.cwd,
        actor_ref: None,
    })
    .map_err(|fault| fault.reason)?;
    if options
        .scopes
        .iter()
        .any(|scope| !capability.scopes.contains(scope))
    {
        return Err("the connection does not cover the requested scopes".to_owned());
    }
    if let Some(target) = &options.target {
        let mut requested = capability.term.clone();
        requested.bounds.targets = vec![target.clone()];
        if !ConnectorBoundsComparator
            .uncovered_bounds(&requested, &capability.term)
            .is_empty()
        {
            return Err("the connection does not cover the requested target".to_owned());
        }
    }
    Ok(())
}

/// One connector setup over a project's instances and its hosted account.
pub struct ConnectorSetup<'a> {
    instances: &'a Instances,
    workspace: &'a WorkspaceEnv,
    /// The hosted account, authenticated once per setup.
    hosted: HostedClient,
    /// The wire a local command session's account is read over, when an
    /// embedder gives one.
    transport: Option<Transport>,
    /// Asks for a credential whose variable is not set, when the embedder
    /// can ask anyone.
    secrets: Option<SecretReader<'a>>,
    /// Shows a new grant's authorization link, when the embedder can show
    /// anyone.
    links: Option<LinkShower<'a>>,
}

impl<'a> ConnectorSetup<'a> {
    /// Confirm an already active grant under the authenticated Connect
    /// account, then verify coverage for the waiting use.
    pub fn confirm_setup_grant(
        &self,
        connector: &LoadedConnector,
        grant_id: &str,
        options: &UseOptions,
    ) -> Result<ConnectorInstance, String> {
        let instance = setup::confirm_grant_from(
            self.instances,
            connector,
            &self.hosted,
            grant_id,
            self.workspace.env(),
            self.workspace.cwd(),
        )?;
        self.verify_selection(connector, &instance.instance_id, options)
    }
    pub fn verify_selection(
        &self,
        connector: &LoadedConnector,
        instance_id: &runx_contracts::connector::InstanceId,
        options: &UseOptions,
    ) -> Result<ConnectorInstance, String> {
        let paths = self.workspace.paths();
        let scope = super::connectors::ConnectorScope::in_project(self.workspace.cwd(), paths)
            .map_err(|error| error.to_string())?;
        let context = super::admission::Context {
            scope: &scope,
            instances: self.instances,
            hosted: &self.hosted,
            env: self.workspace.env(),
            cwd: self.workspace.cwd(),
        };
        let instance = self
            .instances
            .resolve_confirmed(connector, instance_id)
            .map_err(|error| error.to_string())?;
        verify_for_setup(context, connector, &instance, options)?;
        Ok(instance)
    }
    #[must_use]
    pub fn new(instances: &'a Instances, workspace: &'a WorkspaceEnv) -> Self {
        Self {
            instances,
            workspace,
            hosted: HostedClient::default(),
            transport: None,
            secrets: None,
            links: None,
        }
    }

    /// This setup, asking `reader` for a credential whose variable is not
    /// set. Without one, such a credential is refused with its variable.
    #[must_use]
    pub fn reading_secrets(self, reader: SecretReader<'a>) -> Self {
        Self {
            secrets: Some(reader),
            ..self
        }
    }

    /// This setup, showing a new grant's authorization link through `shower`
    /// before it waits. Without one, the link comes back only with a grant
    /// still pending.
    #[must_use]
    pub fn showing_links(self, shower: LinkShower<'a>) -> Self {
        Self {
            links: Some(shower),
            ..self
        }
    }

    /// Confirm and select the instance `request` names for `connector`.
    pub fn use_connector(
        &self,
        connector: &LoadedConnector,
        request: UseRequest<'_>,
        options: &UseOptions,
    ) -> Result<UseOutcome, String> {
        let (env, cwd) = (self.workspace.env(), self.workspace.cwd());
        let selected = |instance| UseOutcome::Selected(Box::new(instance));
        match request {
            UseRequest::Default => self.default_path(connector, options),
            UseRequest::Existing(name) => self.existing(connector, name, options),
            UseRequest::Session => match &self.transport {
                Some(transport) => setup::confirm_session_over(
                    self.instances,
                    connector,
                    &options.scopes,
                    options.parameters.clone(),
                    &setup::AccountReaders {
                        transport: transport.as_ref(),
                        tools: &setup::SetupTools { env },
                    },
                    env,
                    cwd,
                ),
                None => setup::confirm_session(
                    self.instances,
                    connector,
                    &options.scopes,
                    options.parameters.clone(),
                    env,
                    cwd,
                ),
            }
            .map(selected),
            UseRequest::Credential { credential } => self
                .credential(connector, credential, options)
                .map(selected),
            UseRequest::Secret { credential, secret } => {
                let credential = match credential {
                    Some(credential) => credential.clone(),
                    None => only_credential(connector)?,
                };
                setup::bind_secret(
                    self.instances,
                    connector,
                    &credential,
                    secret,
                    &options.scopes,
                    options.parameters.clone(),
                    self.workspace,
                )
                .map(selected)
            }
            UseRequest::Hosted { target, secret } => {
                self.hosted_grant(connector, target, secret, options)
            }
            UseRequest::Connect => self.connect(connector, options),
        }
    }

    /// The authority sources the project holds: instances, and the
    /// signed-in account's Connect grants.
    pub fn sources(&self) -> Result<AuthoritySources, String> {
        Ok(AuthoritySources {
            instances: self.instances.list().map_err(|error| error.to_string())?,
            grants: self
                .hosted
                .list_grants(self.workspace.env(), self.workspace.cwd()),
        })
    }

    /// Remove the one instance or grant `name` names. A grant's removal also
    /// revokes the instances that stand for it. A secret is removed with
    /// `runx secret rm`, which is the home's, not a project's.
    pub fn revoke(&self, name: &str) -> Result<Revoked, String> {
        if let Some(record) = self
            .instances
            .get(name)
            .map_err(|error| error.to_string())?
        {
            // A connection's grant is revoked at its provider and its tokens
            // forgotten, before its instance goes.
            let revocation = match &record.instance.authority {
                InstanceAuthority::Connection { connection, .. } => {
                    let paths = self.workspace.paths();
                    let api = match crate::connections::read(paths, connection.as_str())
                        .map_err(|fault| fault.to_string())?
                        .map(|held| held.issuer)
                    {
                        Some(crate::connections::Issuer::RunxAi { api, .. }) => api,
                        _ => String::new(),
                    };
                    let transport = if api.is_empty() {
                        self.provider_transport()?
                    } else {
                        self.api_transport(&api)?
                    };
                    Some(
                        crate::connections::revoke(
                            paths,
                            connection.as_str(),
                            transport.as_ref(),
                            &|| crate::connections::ConnectKey::of(paths),
                        )
                        .map_err(|fault| fault.to_string())?,
                    )
                }
                _ => None,
            };
            self.instances
                .revoke(name)
                .map_err(|error| error.to_string())?;
            return Ok(match revocation {
                Some(revocation) => Revoked::Connection {
                    instance: name.to_owned(),
                    untold: revocation.untold,
                    ended: revocation.ended,
                },
                None => Revoked::Instance(name.to_owned()),
            });
        }
        self.session()?
            .connect(HostedConnectAction::Revoke { grant_id: name })
            .map_err(|error| format!("{name} is no instance or grant here: {error}"))?;
        self.revoke_lease(|instance| grant_of(instance) == Some(name))?;
        Ok(Revoked::Grant(name.to_owned()))
    }

    fn default_path(
        &self,
        connector: &LoadedConnector,
        options: &UseOptions,
    ) -> Result<UseOutcome, String> {
        let confirmed = self
            .instances
            .list()
            .map_err(|error| error.to_string())?
            .into_iter()
            .filter(|record| !record.revoked && record.instance.connector == connector.name)
            .map(|record| record.instance.instance_id.as_str().to_owned())
            .collect::<Vec<_>>();
        match confirmed.as_slice() {
            [only] => return self.existing(connector, only, options),
            [] => {}
            several => {
                return Err(format!(
                    "{} has several instances; name one: {}",
                    connector.name,
                    several
                        .iter()
                        .map(|id| format!("`runx connector use {} {id}`", connector.name))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }
        let paths = self.new_paths(connector)?;
        match paths.as_slice() {
            [Path::Public] => {
                setup::confirm_public(self.instances, connector, options.parameters.clone())
                    .map(|instance| UseOutcome::Selected(Box::new(instance)))
            }
            [Path::Credential(credential)] => self
                .credential(connector, credential, options)
                .map(|instance| UseOutcome::Selected(Box::new(instance))),
            [Path::Hosted] => self.use_connector(
                connector,
                UseRequest::Hosted {
                    target: None,
                    secret: None,
                },
                options,
            ),
            _ => Err(self.choose_message(connector, &paths)),
        }
    }

    /// The paths that confirm a new instance from what is already here: a
    /// credential's variable, a Connect account. A public API is the floor,
    /// taken only when no account is available; past it, a connector that
    /// takes one credential asks for that credential. A secret is never taken
    /// by its name: the operator names it with `--secret`. A declared command
    /// session is a path that is never taken by default: its command comes
    /// from the manifest, so it runs only once the operator names it, and
    /// nothing runs it to find out whether it would work.
    fn new_paths(&self, connector: &LoadedConnector) -> Result<Vec<Path>, String> {
        let manifest = &connector.manifest;
        let local = manifest
            .placements
            .local
            .as_ref()
            .map(|local| local.auth.as_slice())
            .unwrap_or(&[]);
        let mut paths = Vec::new();
        if local.contains(&LocalAuth::Session) && command_session(connector) {
            paths.push(Path::Session);
        }
        if local.contains(&LocalAuth::Credentials) {
            for (name, declaration) in &manifest.auth.credentials {
                let Some(variable) = declaration.env() else {
                    continue;
                };
                if self.variable(connector, name, variable)?.is_some() {
                    paths.push(Path::Credential(name.clone()));
                }
            }
        }
        // The operator's own credential goes to Connect only when it has no
        // local home.
        let hosted =
            manifest.placements.hosted.is_some() && !local.contains(&LocalAuth::Credentials);
        if hosted && self.signed_in()? {
            paths.push(Path::Hosted);
        }
        if paths.is_empty() && local.contains(&LocalAuth::None) {
            paths.push(Path::Public);
        }
        if paths.is_empty()
            && local.contains(&LocalAuth::Credentials)
            && let [only] = manifest
                .auth
                .credentials
                .keys()
                .collect::<Vec<_>>()
                .as_slice()
        {
            paths.push(Path::Credential((*only).clone()));
        }
        Ok(paths)
    }

    /// The connector's `credential`, bound to its variable when that is set;
    /// otherwise read from the operator, kept as a new secret named after the
    /// connector, and bound to that secret. A name already set is refused,
    /// never taken: the operator binds an existing secret with `--secret`.
    fn credential(
        &self,
        connector: &LoadedConnector,
        credential: &CredentialName,
        options: &UseOptions,
    ) -> Result<ConnectorInstance, String> {
        let variable = delivered(connector, credential)?;
        if self.variable(connector, credential, variable)?.is_some() {
            return setup::bind_environment(
                self.instances,
                connector,
                credential,
                &options.scopes,
                options.parameters.clone(),
                self.workspace,
            );
        }
        let name = match connector.manifest.auth.credentials.len() {
            1 => connector.name.to_string(),
            _ => format!("{}-{credential}", connector.name),
        };
        let name =
            SecretName::new(name.clone()).ok_or_else(|| format!("{name} cannot name a secret"))?;
        let paths = self.workspace.paths();
        if crate::secrets::is_set(paths, &name).map_err(|error| error.to_string())? {
            return Err(format!(
                "a secret named {name} is set; bind it with `runx connector use {} --secret {name}`, or set {variable}",
                connector.name
            ));
        }
        let value = self.secret(connector, credential)?;
        super::operation::credentials::fields(declared(connector, credential)?, &value)
            .map_err(|reason| format!("the credential {reason}"))?;
        crate::secrets::set_value(paths, &name, &value).map_err(|error| error.to_string())?;
        setup::bind_secret(
            self.instances,
            connector,
            credential,
            &name,
            &options.scopes,
            options.parameters.clone(),
            self.workspace,
        )
    }

    /// `credential`'s value for a new secret or hosted grant: its variable
    /// when that is set, else what the operator gives.
    fn secret(
        &self,
        connector: &LoadedConnector,
        credential: &CredentialName,
    ) -> Result<String, String> {
        let declaration = declared(connector, credential)?;
        let variable = delivered(connector, credential)?;
        if let Some(value) = self.variable(connector, credential, variable)? {
            return Ok(value.to_owned());
        }
        let read = self.secrets.ok_or_else(|| {
            format!(
                "{} needs its {credential} credential: set {variable}, or run `runx connector use` where it can ask for it",
                connector.name
            )
        })?;
        let wanted = match declaration.fields.as_slice() {
            [_] => format!("{} {credential}", connector.name),
            fields => format!(
                "{} {credential}, a JSON object of {}",
                connector.name,
                fields
                    .iter()
                    .map(|field| field.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        read(&wanted).map_err(|error| format!("{error} (or set {variable})"))
    }

    /// The workspace's value for `credential`'s `variable`, when it holds one;
    /// refused when the environment and the `.env` disagree on it, whatever
    /// either holds.
    fn variable(
        &self,
        connector: &LoadedConnector,
        credential: &CredentialName,
        variable: &EnvName,
    ) -> Result<Option<&str>, String> {
        super::operation::credentials::one_value(
            self.workspace.env(),
            connector,
            credential,
            variable,
        )?;
        Ok(self
            .workspace
            .env()
            .get(variable.as_str())
            .map(String::as_str)
            .filter(|value| !value.trim().is_empty()))
    }

    /// Whether the runx account is signed in. Only a missing token is "not
    /// signed in": two tokens that differ, or a stored one that cannot be
    /// read, are refused rather than read as signed out.
    fn signed_in(&self) -> Result<bool, String> {
        let environment =
            HostedApiEnvironment::resolve(None, self.workspace.env(), self.workspace.cwd())
                .map_err(|error| error.to_string())?;
        match environment.require_token() {
            Ok(_) => Ok(true),
            Err(crate::hosted_api::HostedApiError::MissingToken) => Ok(false),
            Err(error) => Err(error.to_string()),
        }
    }

    fn choose_message(&self, connector: &LoadedConnector, paths: &[Path]) -> String {
        let reference = connector.name.as_str();
        let forms = setup_forms(connector)
            .iter()
            .map(SetupForm::quoted)
            .collect::<Vec<_>>();
        let login = match connector.manifest.placements.hosted.is_some()
            && matches!(self.signed_in(), Ok(false))
        {
            true => "; a hosted form needs `runx login` first",
            false => "",
        };
        // A declared session is offered, never already set up.
        match paths
            .iter()
            .filter(|path| !matches!(path, Path::Session))
            .count()
        {
            0 => format!(
                "{reference} needs setup; run one of: {}{login}",
                forms.join(", ")
            ),
            _ => format!(
                "{reference} can be set up more than one way; choose one: {}{login}",
                forms.join(", ")
            ),
        }
    }

    /// The instance, grant or pending Connect session `name` names.
    fn existing(
        &self,
        connector: &LoadedConnector,
        name: &str,
        options: &UseOptions,
    ) -> Result<UseOutcome, String> {
        let Some(record) = self
            .instances
            .get(name)
            .map_err(|error| error.to_string())?
        else {
            let paths = self.workspace.paths();
            if let Some(pending) = crate::connections::connect::pending(paths, name)? {
                if pending.connector != connector.name.as_str() {
                    return Err(format!(
                        "connection {name} was started for {}, not {}",
                        pending.connector, connector.name
                    ));
                }
                return self.collect(connector, &pending, options);
            }
            fixed(options, name)?;
            return self.hosted_existing(connector, name, options);
        };
        if record.instance.connector != connector.name {
            return Err(format!(
                "instance {name} belongs to connector {}, not {}",
                record.instance.connector, connector.name
            ));
        }
        fixed(options, &format!("instance {name}"))?;
        self.instances
            .select(name)
            .map(|instance| UseOutcome::Selected(Box::new(instance)))
            .map_err(|error| error.to_string())
    }

    /// An active grant by id, or a pending Connect session that has since
    /// produced one.
    fn hosted_existing(
        &self,
        connector: &LoadedConnector,
        name: &str,
        options: &UseOptions,
    ) -> Result<UseOutcome, String> {
        let (env, cwd) = (self.workspace.env(), self.workspace.cwd());
        if self
            .hosted
            .list_grants(env, cwd)?
            .iter()
            .any(|grant| grant.grant_id == name)
        {
            return setup::confirm_grant_from(
                self.instances,
                connector,
                &self.hosted,
                name,
                env,
                cwd,
            )
            .map(|instance| UseOutcome::Selected(Box::new(instance)));
        }
        let session = self
            .session()?
            .connect(HostedConnectAction::Status { session_id: name })
            .map_err(|error| {
                format!(
                    "{name} is no instance, grant or pending Connect session for {}: {error}",
                    connector.name
                )
            })?;
        self.settle(connector, ConnectSession::from_response(session)?, options)
    }

    /// Resume provider consent by session only, then check its grant before selection.
    pub fn finish_connect(
        &self,
        connector: &LoadedConnector,
        session: &str,
        options: &UseOptions,
    ) -> Result<FinishConnect, String> {
        // A connection this runx started is collected from runx.ai.
        if let Some(pending) =
            crate::connections::connect::pending(self.workspace.paths(), session)?
        {
            return self
                .collect(connector, &pending, options)
                .map(FinishConnect::Outcome);
        }
        let response = self.session()?.connect(HostedConnectAction::Status {
            session_id: session,
        });
        let response = match response {
            Ok(response) => response,
            Err(
                HostedApiOperationError::HttpStatus { status: 404, .. }
                | HostedApiOperationError::Api { status: 404, .. },
            ) => {
                return Ok(FinishConnect::Ended(ConnectEnd::Expired));
            }
            Err(error) => return Err(error.to_string()),
        };
        match ConnectSession::from_response(response)? {
            ConnectSession::Failed { failure_code, .. } => {
                let reason = match failure_code.as_deref() {
                    Some("expired") => ConnectEnd::Expired,
                    _ => ConnectEnd::Failed,
                };
                Ok(FinishConnect::Ended(reason))
            }
            ConnectSession::VerificationFailed { .. }
            | ConnectSession::CredentialRequired { .. } => {
                Ok(FinishConnect::Ended(ConnectEnd::Failed))
            }
            current => self
                .settle(connector, current, options)
                .map(FinishConnect::Outcome),
        }
    }

    fn hosted_grant(
        &self,
        connector: &LoadedConnector,
        target: Option<&str>,
        secret: Option<&SecretName>,
        options: &UseOptions,
    ) -> Result<UseOutcome, String> {
        no_parameters(options, "a hosted grant")?;
        let manifest = &connector.manifest;
        let hosted = manifest
            .placements
            .hosted
            .as_ref()
            .ok_or_else(|| format!("{} has no hosted placement", connector.name))?;
        let credential = &hosted.credential;
        let credentials = self.credential_fields(connector, credential, secret)?;
        let scopes = if options.scopes.is_empty() {
            let mut declared = manifest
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
            declared
        } else {
            options.scopes.clone()
        };
        let session = self.session()?;
        let mut opened = ConnectSession::from_response(
            session
                .connect(HostedConnectAction::Start(HostedConnectStart {
                    connector_binding: &connector.binding(),
                    scopes: &scopes,
                    target,
                    new_account: options.new_account,
                }))
                .map_err(|error| error.to_string())?,
        )?;
        if let ConnectSession::CredentialRequired { session_id } = &opened {
            opened = ConnectSession::from_response(
                session
                    .connect(HostedConnectAction::SubmitCredentials {
                        session_id,
                        credentials: &credentials,
                    })
                    .map_err(|error| error.to_string())?,
            )?;
        }
        self.settle(connector, opened, options)
    }

    /// Bind the grant a Connect session made, or wait for it within
    /// `options.wait`, then return what finishes it.
    fn settle(
        &self,
        connector: &LoadedConnector,
        mut current: ConnectSession,
        options: &UseOptions,
    ) -> Result<UseOutcome, String> {
        let deadline = Instant::now() + options.wait;
        let mut expires_at = None;
        loop {
            let (session_id, poll_after_ms) = match current {
                ConnectSession::Created { grant } | ConnectSession::Unchanged { grant } => {
                    let (env, cwd) = (self.workspace.env(), self.workspace.cwd());
                    // The grant is new: list again so it is found.
                    self.hosted.list_grants(env, cwd)?;
                    let held = self.hosted.grant(env, cwd, &grant.grant_id)?;
                    if options
                        .scopes
                        .iter()
                        .any(|scope| !held.scopes.contains(scope))
                        || options.target.as_ref().is_some_and(|target| {
                            held.target_locator.as_deref() != Some(target.as_str())
                        })
                    {
                        return Err("the completed Connect grant does not cover the requested scopes and target".to_owned());
                    }
                    return setup::confirm_grant_from(
                        self.instances,
                        connector,
                        &self.hosted,
                        &grant.grant_id,
                        env,
                        cwd,
                    )
                    .map(|instance| UseOutcome::Selected(Box::new(instance)));
                }
                ConnectSession::Pending {
                    session_id,
                    poll_after_ms,
                    expires_at: expiry,
                } => {
                    expires_at = expiry.or(expires_at);
                    (session_id, poll_after_ms)
                }
                ConnectSession::PendingVerification {
                    session_id,
                    poll_after_ms,
                } => (session_id, poll_after_ms),
                ConnectSession::CredentialRequired { .. } => {
                    return Err(needs_credential(connector));
                }
                ConnectSession::Failed { error, .. }
                | ConnectSession::VerificationFailed { error }
                | ConnectSession::ConnectUnavailable { error }
                | ConnectSession::Unsupported { error } => {
                    return Err(format!(
                        "runx Connect could not grant {}: {}",
                        connector.name,
                        error.as_deref().unwrap_or("no reason given")
                    ));
                }
            };
            if Instant::now() >= deadline {
                return Ok(UseOutcome::Pending {
                    finish: format!("runx connector use {} {session_id}", connector.name),
                    session_id,
                    authorization_url: None,
                    poll_after_ms,
                    expires_at,
                });
            }
            // The session says when to ask again; never sooner than MIN_POLL.
            let pause = poll_after_ms
                .map_or(DEFAULT_POLL, Duration::from_millis)
                .max(MIN_POLL);
            std::thread::sleep(pause.min(deadline.saturating_duration_since(Instant::now())));
            current = ConnectSession::from_response(
                self.session()?
                    .connect(HostedConnectAction::Status {
                        session_id: &session_id,
                    })
                    .map_err(|error| error.to_string())?,
            )?;
        }
    }

    /// The fields a new hosted grant is sent: a copy of `secret`'s value
    /// when one is named, read once now, else the credential's value. Connect
    /// holds the copy; the local secret stays as it is.
    fn credential_fields(
        &self,
        connector: &LoadedConnector,
        name: &CredentialName,
        secret: Option<&SecretName>,
    ) -> Result<Value, String> {
        let declaration = declared(connector, name)?;
        let fields = match secret {
            Some(secret) => {
                let value = crate::secrets::read(
                    self.workspace.env(),
                    self.workspace.cwd(),
                    secret,
                    crate::secrets::Purpose::Bind,
                )
                .map_err(|error| error.to_string())?;
                super::operation::credentials::secret_fields(declaration, secret, value.expose())?
            }
            None => {
                super::operation::credentials::fields(declaration, &self.secret(connector, name)?)
                    .map_err(|reason| format!("the credential {reason}"))?
            }
        };
        Ok(Value::Object(
            fields
                .into_iter()
                .map(|(field, value)| (field, Value::String(value)))
                .collect(),
        ))
    }

    /// The signed-in hosted account, authenticated once per setup.
    /// Start a connection at runx.ai for the account `runx login` signed in
    /// as, show the person the link, and collect it once they consent, within
    /// `options.wait`; past that, what finishes it.
    fn connect(
        &self,
        connector: &LoadedConnector,
        options: &UseOptions,
    ) -> Result<UseOutcome, String> {
        let manifest = &connector.manifest;
        if !manifest
            .placements
            .local
            .as_ref()
            .is_some_and(|local| local.auth.contains(&LocalAuth::Delegated))
        {
            return Err(format!("{} takes no connection here", connector.name));
        }
        // Named scopes are asked for as named, and runx.ai refuses those its
        // app for the provider isn't granted. None asks for the whole
        // connector as far as that app reaches; the instance then serves
        // what the provider granted.
        let scopes = options.scopes.clone();
        let paths = self.workspace.paths();
        let key = crate::connections::ConnectKey::of(paths)?;
        let (verifier, challenge) = crate::connections::connect::verifier()?;
        let session = self.session()?;
        let binding =
            serde_json::to_value(connector.binding()).map_err(|error| error.to_string())?;
        let response = session
            .exchange(
                crate::http::HttpMethod::Post,
                "/v1/connections",
                Some(crate::connections::connect::start_body(
                    &binding,
                    &scopes,
                    &challenge,
                    &key.public(),
                )),
                None,
                "application/json",
            )
            .map_err(|error| {
                format!(
                    "starting {}'s connection at runx.ai: {error}",
                    connector.name
                )
            })?;
        let answer: serde_json::Value = serde_json::from_str(&response.body).unwrap_or_default();
        if !(200..300).contains(&response.status) {
            return Err(format!(
                "runx.ai didn't start {}'s connection ({}): {}",
                connector.name,
                response.status,
                answer
                    .get("error")
                    .or_else(|| answer.get("why"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
            ));
        }
        let pending = crate::connections::connect::keep_pending(
            paths,
            connector.name.as_str(),
            scopes,
            session.api(),
            verifier,
            &answer,
        )?;
        if let Some(show) = self.links {
            show(connector.name.as_str(), &pending.authorization_url);
        }
        self.collect(connector, &pending, options)
    }

    /// Collect `pending` once the person consents, within `options.wait`:
    /// keep the connection, and confirm and select its instance.
    fn collect(
        &self,
        connector: &LoadedConnector,
        pending: &crate::connections::connect::Pending,
        options: &UseOptions,
    ) -> Result<UseOutcome, String> {
        use crate::connections::connect::Collected;
        let paths = self.workspace.paths();
        let key = crate::connections::ConnectKey::of(paths)?;
        let transport = self.api_transport(&pending.api)?;
        let deadline = Instant::now() + options.wait;
        loop {
            let poll_after_ms = match crate::connections::connect::collect(
                paths,
                transport.as_ref(),
                &key,
                pending,
            )? {
                Collected::Ready {
                    tokens,
                    ticket,
                    app,
                    facts,
                } => {
                    let issuer = crate::connections::Issuer::RunxAi {
                        api: pending.api.clone(),
                        app,
                        ticket,
                    };
                    // runx.ai answered once and holds the connection no more,
                    // so this home's pending one goes whether it's kept or not.
                    let kept =
                        self.keep_connection(connector, pending, tokens, issuer, facts, options);
                    crate::connections::connect::forget_pending(paths, &pending.id);
                    return Ok(UseOutcome::Selected(Box::new(kept?)));
                }
                Collected::Ended(why) => {
                    return Err(format!(
                        "{}'s connection ended before it was made: {why}; start it again with `runx connector use {} --connect`",
                        connector.name, connector.name
                    ));
                }
                Collected::Waiting { poll_after_ms } => poll_after_ms,
            };
            if Instant::now() >= deadline {
                return Ok(UseOutcome::Pending {
                    finish: format!("runx connector use {} {}", connector.name, pending.id),
                    session_id: pending.id.clone(),
                    authorization_url: Some(pending.authorization_url.clone()),
                    poll_after_ms,
                    expires_at: pending.expires_at.clone(),
                });
            }
            let pause = poll_after_ms
                .map_or(DEFAULT_POLL, Duration::from_millis)
                .max(MIN_POLL);
            std::thread::sleep(pause.min(deadline.saturating_duration_since(Instant::now())));
        }
    }

    /// Keep the connection runx.ai answered with, for the provider account
    /// its token belongs to, then confirm and select its instance.
    fn keep_connection(
        &self,
        connector: &LoadedConnector,
        pending: &crate::connections::connect::Pending,
        tokens: crate::connections::Tokens,
        issuer: crate::connections::Issuer,
        facts: crate::connections::Facts,
        options: &UseOptions,
    ) -> Result<ConnectorInstance, String> {
        let manifest = &connector.manifest;
        let delegated = manifest
            .auth
            .delegated
            .as_ref()
            .ok_or_else(|| format!("{} declares no delegated auth", connector.name))?;
        let account = super::session::principal_of(
            &delegated.principal,
            tokens.access_token(),
            self.provider_transport()?.as_ref(),
        )?;
        let granted = tokens.scopes().unwrap_or_default();
        let connection = crate::connections::keep(
            self.workspace.paths(),
            crate::connections::Made {
                id: pending.id.clone(),
                connector: connector.name.to_string(),
                account: crate::connections::Account {
                    id: account.id,
                    login: account.login,
                },
                scopes: granted,
                issuer,
                facts,
                tokens,
                made_at: crate::time::iso8601_from_unix_millis(crate::time::wall_millis()),
            },
        )
        .map_err(|fault| fault.to_string())?;
        setup::confirm_connection(
            self.instances,
            connector,
            &connection,
            &pending.scopes,
            options.parameters.clone(),
            self.workspace,
        )
        .map_err(|why| self.drop_connection(&connection, why))
    }

    /// A connection no instance takes isn't kept: its grant is revoked at its
    /// provider and its tokens forgotten here, as a revoked connection's are.
    /// A provider that keeps one grant per account for the app holds the
    /// account's other connections in that grant too, so there only this
    /// home's copy goes. Answers `why`, with whatever couldn't be done.
    fn drop_connection(&self, connection: &crate::connections::Connection, why: String) -> String {
        let paths = self.workspace.paths();
        let dropped = if connection.facts.combined_grant == Some(true) {
            crate::connections::forget(paths, &connection.id)
                .map(|_| None)
                .map_err(|fault| fault.to_string())
        } else {
            match &connection.issuer {
                crate::connections::Issuer::RunxAi { api, .. } => self.api_transport(api),
                crate::connections::Issuer::Direct { .. } => self.provider_transport(),
            }
            .and_then(|transport| {
                crate::connections::revoke(paths, &connection.id, transport.as_ref(), &|| {
                    crate::connections::ConnectKey::of(paths)
                })
                .map(|revocation| revocation.untold)
                .map_err(|fault| fault.to_string())
            })
        };
        match dropped {
            Ok(None) => why,
            Ok(Some(untold)) => {
                format!(
                    "{why}; its tokens are forgotten here, but its provider wasn't told: {untold}"
                )
            }
            Err(fault) => format!("{why}; its tokens couldn't be forgotten here: {fault}"),
        }
    }

    /// The wire to runx.ai's `api`: the embedder's, else one that reaches it,
    /// loopback included only where `api` is.
    fn api_transport(&self, api: &str) -> Result<Transport, String> {
        if let Some(transport) = &self.transport {
            return Ok(Arc::clone(transport));
        }
        let (_, local) =
            crate::hosted_api::hosted_address(api).map_err(|error| error.to_string())?;
        crate::hosted_api_transport(local)
            .map(|transport| Arc::new(transport) as Transport)
            .map_err(|error| error.to_string())
    }

    /// The wire to a provider: the embedder's, else the runtime's own.
    fn provider_transport(&self) -> Result<Transport, String> {
        if let Some(transport) = &self.transport {
            return Ok(Arc::clone(transport));
        }
        crate::http::ReqwestHttpTransport::for_provider_operation(
            crate::hosted_private_network_allowed(false, self.workspace.env()),
        )
        .map(|transport| Arc::new(transport) as Transport)
        .map_err(|error| error.to_string())
    }

    fn session(&self) -> Result<HostedSession, String> {
        self.hosted
            .session(self.workspace.env(), self.workspace.cwd())
    }

    fn revoke_lease(&self, holds: impl Fn(&ConnectorInstance) -> bool) -> Result<(), String> {
        for record in self.instances.list().map_err(|error| error.to_string())? {
            if !record.revoked && holds(&record.instance) {
                self.instances
                    .revoke(record.instance.instance_id.as_str())
                    .map_err(|error| error.to_string())?;
            }
        }
        Ok(())
    }
}

enum Path {
    Public,
    /// A declared command session: offered, never taken by default.
    Session,
    /// A credential, from its variable when that is set, else asked for.
    Credential(CredentialName),
    Hosted,
}

fn declared<'a>(
    connector: &'a LoadedConnector,
    credential: &CredentialName,
) -> Result<&'a runx_contracts::connector::CredentialDeclaration, String> {
    connector
        .manifest
        .auth
        .credentials
        .get(credential)
        .ok_or_else(|| format!("{} declares no credential {credential}", connector.name))
}

/// The variable a credential is delivered in. A purchase credential has
/// none: a purchase fills it and runx Connect alone holds it.
fn delivered<'a>(
    connector: &'a LoadedConnector,
    credential: &CredentialName,
) -> Result<&'a EnvName, String> {
    declared(connector, credential)?.env().ok_or_else(|| {
        format!(
            "{}'s {credential} credential is held by runx for what a purchase bought; nobody connects it",
            connector.name
        )
    })
}

/// A session the runtime confirms by running the command that prints its
/// token; a host browser session is the host's to confirm.
fn command_session(connector: &LoadedConnector) -> bool {
    connector
        .manifest
        .auth
        .session
        .as_ref()
        .is_some_and(|session| {
            matches!(
                session.kind(),
                runx_contracts::connector::SessionKind::Command
                    | runx_contracts::connector::SessionKind::ManagedCommand
            )
        })
}

/// A Connect session left waiting for a credential: a new one sends it.
fn needs_credential(connector: &LoadedConnector) -> String {
    let forms = setup_forms(connector)
        .iter()
        .filter(|form| form.command.ends_with(" --hosted"))
        .map(SetupForm::quoted)
        .collect::<Vec<_>>();
    format!(
        "{}'s Connect session waits for a credential; run {}",
        connector.name,
        forms.join(" or ")
    )
}

/// An instance, grant or session keeps the scopes and parameters it was
/// confirmed with; naming new ones is refused rather than ignored.
fn fixed(options: &UseOptions, what: &str) -> Result<(), String> {
    if options.scopes.is_empty() && options.parameters.is_empty() {
        return Ok(());
    }
    Err(format!(
        "{what} keeps the scopes and parameters it was confirmed with; --scope and --parameter apply to a new instance"
    ))
}

/// The connector's one credential, for a reference that names none.
fn only_credential(connector: &LoadedConnector) -> Result<CredentialName, String> {
    let names = connector
        .manifest
        .auth
        .credentials
        .keys()
        .collect::<Vec<_>>();
    match names.as_slice() {
        [name] => Ok((*name).clone()),
        [] => Err(format!("{} declares no credential", connector.name)),
        names => Err(format!(
            "{} declares {}; name one with --credential",
            connector.name,
            names
                .iter()
                .map(|name| name.as_str())
                .collect::<Vec<_>>()
                .join(" and ")
        )),
    }
}

fn no_parameters(options: &UseOptions, what: &str) -> Result<(), String> {
    if options.parameters.is_empty() {
        return Ok(());
    }
    Err(format!("{what} takes no --parameter"))
}

fn grant_of(instance: &ConnectorInstance) -> Option<&str> {
    match &instance.authority {
        InstanceAuthority::HostedGrant { grant_id } => Some(grant_id.as_str()),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
