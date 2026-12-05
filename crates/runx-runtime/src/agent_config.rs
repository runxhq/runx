//! The drive's configuration, resolved for one run: each model's fields from
//! the default model's variables over the home's config file, its key from
//! the one place that holds it, the secret the model names or a variable,
//! and the drive's limits from the operator's settings. Every surface that
//! reads a model reads it here: the drive, a loop's spend check, `runx
//! config`, `runx doctor` and the views.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Serialize;

use crate::config::{
    ConfigError, DriveAuthMode, DriveConfig, DriveLimits, DriveThinking, ModelConfig, ModelDialect,
    ModelField, ModelName, RunxConfigFile, load_runx_config_file, model_provider,
    normalize_drive_provider, validate_agent_endpoint_syntax,
};
use crate::credentials::SecretString;
use crate::paths::RunxPaths;
use crate::settings::SettingSource;

/// The provider a scripted model is served as (`scripted_model`): never a
/// real model, so evidence a turn it answered gives is never counted. Only a
/// build with `scripted-model` runs it, and only at a loopback endpoint.
pub const SCRIPTED_PROVIDER: &str = "scripted";

/// Whether this build runs `provider` at `endpoint` for model `name`. Every
/// provider runs a real model but `scripted`, which a build runs only when it
/// was built with a scripted model (`scripted_model_built`), so a shipped
/// build refuses it by name.
fn accepts_provider(
    name: &ModelName,
    provider: &str,
    endpoint: Option<&str>,
    scripted_model_built: bool,
) -> Result<(), ConfigError> {
    if provider != SCRIPTED_PROVIDER {
        return Ok(());
    }
    if !scripted_model_built {
        return Err(name.invalid(
            ModelField::Provider,
            "scripted is a scripted model's provider, which only a test build runs",
        ));
    }
    match endpoint {
        Some(endpoint) if crate::http::validate_exact_loopback_agent_endpoint(endpoint).is_ok() => {
            Ok(())
        }
        _ => Err(name.invalid(
            ModelField::EndpointUrl,
            "a scripted model is served at a loopback endpoint",
        )),
    }
}

/// Whether a model costs nothing to call: one served on this machine, at a
/// loopback endpoint, or one that takes no key. Its calls are priced at
/// nothing unless the operator prices them.
#[must_use]
pub fn is_zero_price(config: &DriveConfig) -> bool {
    config.auth_mode == crate::config::DriveAuthMode::LocalNone
        || url::Url::parse(&config.endpoint_url)
            .ok()
            .and_then(|endpoint| endpoint.host_str().map(str::to_owned))
            .is_some_and(|host| {
                host == "localhost"
                    || host
                        .trim_start_matches('[')
                        .trim_end_matches(']')
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|address| address.is_loopback())
            })
}

/// The model runx works a turn on: `drive`, model `name` as it's set up now,
/// when it can work a turn of a run whose money limit, `metered` says,
/// meters it. Any model set up works a turn with no money limit; with one,
/// each call is held to the limit at its price, so the model needs one
/// (control.md §3). Why it can't, in words that name the keys to set.
///
/// # Errors
///
/// Returns why: the model isn't set up, or a metered run's has no price.
pub fn turn_model(
    name: &ModelName,
    drive: Option<DriveConfig>,
    metered: bool,
) -> Result<DriveConfig, String> {
    let drive = drive.ok_or_else(|| {
        let chosen = if name.is_default() {
            String::new()
        } else {
            format!(" on the model {name}")
        };
        format!(
            "no model is set up for runx to work its turns{chosen}: set {} and {} with `runx config set`",
            name.key(ModelField::Provider),
            name.key(ModelField::Model)
        )
    })?;
    if metered && drive.pricing.is_none() {
        return Err(format!(
            "its money limit meters its model calls, and {} on {} has no price to meter them at: set {} and {}, in US dollars per million tokens, or serve a model on this machine",
            drive.model,
            drive.provider.as_str(),
            name.key(ModelField::InputPrice),
            name.key(ModelField::OutputPrice)
        ));
    }
    Ok(drive)
}

/// What the drive's calls cost: its model's prices, when the operator set
/// all it needs for this model, or nothing for a model served on this
/// machine. Otherwise it's unpriced, and a money limit can't meter it.
fn pricing(stated: Option<&ModelConfig>, drive: &DriveConfig) -> Option<crate::config::Pricing> {
    let stated = stated
        .and_then(|model| model.prices.as_ref())
        .filter(|prices| prices.model == drive.model)
        .and_then(|prices| {
            let (input, output) = (prices.input?, prices.output?);
            Some(crate::config::Pricing {
                input,
                output,
                cached_input: prices.cached_input.unwrap_or(input),
            })
        });
    stated.or_else(|| is_zero_price(drive).then(crate::config::Pricing::default))
}

/// Model `name`'s `field` as a run reads it, and where it came from: the
/// default model's variable over the model's config. None when neither sets
/// it.
fn stated_field(
    env: &BTreeMap<String, String>,
    name: &ModelName,
    stated: Option<&ModelConfig>,
    field: ModelField,
) -> Option<(String, SettingSource)> {
    name.variable(field)
        .and_then(|variable| env.get(variable))
        .map(|value| (value.clone(), SettingSource::Environment))
        .or_else(|| {
            stated
                .and_then(|model| model.get(field))
                .map(|value| (value, SettingSource::Config))
        })
}

/// The variables model `name`'s key may come from: the default model's own,
/// for the default alone, and its provider's, wherever it serves.
fn key_variables(
    name: &ModelName,
    profile: Option<&crate::config::ModelProvider>,
) -> impl Iterator<Item = &'static str> {
    name.is_default()
        .then_some("RUNX_AGENT_API_KEY")
        .into_iter()
        .chain(profile.map(|profile| profile.key_env))
}

/// Model `name`'s drive as a run here reads it: none when it isn't set up,
/// with no provider or no key; refused, naming the model's key, when what's
/// set doesn't make a drive.
///
/// # Errors
///
/// Returns why the home's config can't be read or the model's settings make
/// no drive.
pub fn load_drive_config(
    env: &BTreeMap<String, String>,
    cwd: &Path,
    name: &ModelName,
) -> Result<Option<DriveConfig>, ConfigError> {
    let paths = RunxPaths::resolve(env, cwd);
    let config = load_runx_config_file(&paths.config_file())?;
    let settings = with_home_settings(env, &paths, &config);
    let stated = config.model(name);
    let read = |field| stated_field(env, name, stated, field).map(|(value, _)| value);
    let auth_mode = read(ModelField::AuthMode).map_or(Ok(DriveAuthMode::ApiKey), |value| {
        DriveAuthMode::parse(name, &value)
    })?;
    let endpoint_url = read(ModelField::EndpointUrl)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    if let Some(endpoint) = endpoint_url.as_deref() {
        validate_agent_endpoint_syntax(name, endpoint)?;
    }
    let provider = read(ModelField::Provider).and_then(|value| normalize_drive_provider(&value));
    let Some(provider) = provider else {
        if auth_mode == DriveAuthMode::LocalNone {
            return Err(name.invalid(ModelField::Provider, "local_none requires a provider"));
        }
        return Ok(None);
    };
    accepts_provider(
        name,
        provider.as_str(),
        endpoint_url.as_deref(),
        cfg!(feature = "scripted-model"),
    )?;
    let profile = model_provider(provider.as_str());
    let dialect = match read(ModelField::Dialect) {
        Some(value) => ModelDialect::parse(&value)
            .ok_or_else(|| name.invalid(ModelField::Dialect, ModelDialect::EXPECTED))?,
        None => profile.map(|profile| profile.dialect).ok_or_else(|| {
            name.invalid(
                ModelField::Dialect,
                "a provider runx has no profile for needs a dialect and an endpoint",
            )
        })?,
    };
    if profile.is_some_and(|profile| profile.dialect != dialect) {
        return Err(name.invalid(
            ModelField::Dialect,
            "differs from the dialect the provider speaks",
        ));
    }
    let model = read(ModelField::Model)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        // runx names no model of its own: which models a provider still
        // serves is the provider's to say.
        .ok_or_else(|| {
            let variable = name
                .variable(ModelField::Model)
                .map(|variable| format!("{variable} or "))
                .unwrap_or_default();
            name.invalid(
                ModelField::Model,
                format!(
                    "a provider needs a model; set {variable}run `runx config set {} <name>`",
                    name.key(ModelField::Model)
                ),
            )
        })?;
    // Every place the key can come from, and the one value they hold: two
    // that differ could be two accounts, and runx never picks one. The
    // default model's own variable is the default's alone; the provider's
    // is its key wherever it serves.
    let mut keys = Vec::new();
    for variable in key_variables(name, profile) {
        if crate::services::env_file_differs(env, variable) {
            return Err(ConfigError::ConflictingAgentKeys {
                sources: format!("in the environment and in the workspace .env as {variable}"),
            });
        }
        if let Some(value) = env
            .get(variable)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
        {
            if crate::secrets::reference::looks_like_reference(value) {
                return Err(ConfigError::AgentKeyRead {
                    message: format!(
                        "{variable} holds a reference to a secret, not the key; set a secret to it with `runx secret set <name> --from <reference>` and name it with `runx config set {} <name>`, or run under the tool that resolves it",
                        name.key(ModelField::Secret)
                    ),
                });
            }
            keys.push((variable.to_owned(), value.to_owned()));
        }
    }
    if auth_mode == DriveAuthMode::ApiKey
        && let Some(secret) = stated.and_then(|model| model.secret.as_ref())
    {
        let value = crate::secrets::read(env, cwd, secret, crate::secrets::Purpose::Call).map_err(
            |error| ConfigError::AgentKeyRead {
                message: error.to_string(),
            },
        )?;
        keys.push((
            format!("the secret {secret}"),
            value.expose().trim().to_owned(),
        ));
    }
    let api_key = match keys.as_slice() {
        [] => String::new(),
        [(_, first), rest @ ..] if rest.iter().all(|(_, value)| value == first) => first.clone(),
        several => {
            return Err(ConfigError::ConflictingAgentKeys {
                sources: format!(
                    "by {}",
                    several
                        .iter()
                        .map(|(source, _)| source.as_str())
                        .collect::<Vec<_>>()
                        .join(" and ")
                ),
            });
        }
    };
    match auth_mode {
        DriveAuthMode::ApiKey => {
            if endpoint_url
                .as_deref()
                .is_some_and(|endpoint| !endpoint.starts_with("https://"))
            {
                return Err(
                    name.invalid(ModelField::EndpointUrl, "api_key endpoints require HTTPS")
                );
            }
            if api_key.is_empty() {
                return Ok(None);
            }
        }
        DriveAuthMode::LocalNone => {
            if !dialect.is_chat_completions() || !api_key.is_empty() {
                return Err(name.invalid(
                    ModelField::AuthMode,
                    "local_none requires the chat_completions dialect and no API key",
                ));
            }
            let Some(endpoint) = endpoint_url.as_deref() else {
                return Err(name.invalid(
                    ModelField::EndpointUrl,
                    "local_none requires an explicit loopback endpoint",
                ));
            };
            crate::http::validate_exact_loopback_agent_endpoint(endpoint).map_err(|_| {
                name.invalid(
                    ModelField::EndpointUrl,
                    "local_none requires a literal loopback chat-completions URL",
                )
            })?;
        }
    }
    let endpoint_url = endpoint_url
        .or_else(|| profile.map(|profile| profile.endpoint.to_owned()))
        .ok_or_else(|| {
            name.invalid(
                ModelField::EndpointUrl,
                "a provider runx has no profile for needs a dialect and an endpoint",
            )
        })?;
    let thinking = read(ModelField::Thinking).map_or(Ok(DriveThinking::Default), |value| {
        DriveThinking::parse(name, &value)
    })?;
    if thinking == DriveThinking::Low && !dialect.is_chat_completions() {
        return Err(name.invalid(
            ModelField::Thinking,
            "low requires a Chat Completions dialect that supports reasoning_effort",
        ));
    }
    let mut drive = DriveConfig {
        provider,
        dialect,
        model,
        api_key: (!api_key.is_empty()).then(|| SecretString::new(api_key)),
        endpoint_url,
        auth_mode,
        thinking,
        limits: drive_limits(&settings)?,
        pricing: None,
    };
    drive.pricing = pricing(stated, &drive);
    Ok(Some(drive))
}

/// One field of a model as a run here reads it: its value, and where that
/// came from, its variable, the home's config, or, with `default`, the
/// provider's own profile or nothing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EffectiveModelField {
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variable: Option<&'static str>,
    pub value: Option<String>,
    pub source: SettingSource,
}

/// Whether a model makes a drive as a run here reads it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ModelReadiness {
    Ready,
    /// No provider, or no key.
    NotSetUp,
    /// What's set makes no drive, and why.
    Refused {
        why: String,
    },
}

/// A model as a run here reads it: each field and where it came from, the
/// places its key would come from, whether it makes a drive, and the skills
/// chosen to be worked on it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EffectiveModel {
    pub name: ModelName,
    pub fields: Vec<EffectiveModelField>,
    /// Each variable that holds a key for it, and the secret it names: two
    /// that hold different keys are refused.
    pub key_from: Vec<String>,
    pub readiness: ModelReadiness,
    pub skills: Vec<String>,
}

/// Every model the home sets up, the default first, as a run here reads it.
///
/// # Errors
///
/// Returns why the home's config can't be read.
pub fn effective_models(
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Result<Vec<EffectiveModel>, ConfigError> {
    let paths = RunxPaths::resolve(env, cwd);
    let config = load_runx_config_file(&paths.config_file())?;
    Ok(config
        .model_names()
        .map(|name| effective_model(env, cwd, &config, name))
        .collect())
}

fn effective_model(
    env: &BTreeMap<String, String>,
    cwd: &Path,
    config: &RunxConfigFile,
    name: ModelName,
) -> EffectiveModel {
    let stated = config.model(&name);
    let profile = stated_field(env, &name, stated, ModelField::Provider)
        .and_then(|(provider, _)| normalize_drive_provider(&provider))
        .and_then(|provider| model_provider(provider.as_str()));
    let fields = ModelField::ALL
        .into_iter()
        .map(|field| {
            let (value, source) = match stated_field(env, &name, stated, field) {
                Some((value, source)) => (Some(value), source),
                None => (
                    profile.and_then(|profile| match field {
                        ModelField::Dialect => Some(profile.dialect.as_str().to_owned()),
                        ModelField::EndpointUrl => Some(profile.endpoint.to_owned()),
                        _ => None,
                    }),
                    SettingSource::Default,
                ),
            };
            EffectiveModelField {
                key: name.key(field),
                variable: name.variable(field),
                value,
                source,
            }
        })
        .collect();
    let key_from = key_variables(&name, profile)
        .filter(|variable| {
            env.get(*variable)
                .is_some_and(|value| !value.trim().is_empty())
        })
        .map(str::to_owned)
        .chain(
            stated
                .and_then(|model| model.secret.as_ref())
                .map(|secret| format!("the secret {secret}")),
        )
        .collect();
    let readiness = match load_drive_config(env, cwd, &name) {
        Ok(Some(_)) => ModelReadiness::Ready,
        Ok(None) => ModelReadiness::NotSetUp,
        Err(error) => ModelReadiness::Refused {
            why: error.to_string(),
        },
    };
    let skills = config
        .driver
        .as_ref()
        .map(|driver| driver.skills_on(&name).map(str::to_owned).collect())
        .unwrap_or_default();
    EffectiveModel {
        name,
        fields,
        key_from,
        readiness,
        skills,
    }
}

/// The model the person chose for `package`'s `method`, read from a home of
/// their own: theirs for the method, else for the package, else the default.
///
/// # Errors
///
/// Returns why the home's config can't be read.
pub fn chosen_model(
    env: &BTreeMap<String, String>,
    cwd: &Path,
    package: &str,
    method: &str,
) -> Result<ModelName, ConfigError> {
    let paths = RunxPaths::resolve(env, cwd);
    Ok(crate::config::DriverChoices::read(&paths, env)?.model_for(package, method))
}

/// `env` with its home's settings where its variables set none, from a home
/// of the person's own: as a workspace's environment is filled when it
/// loads, so a caller that hands the drive an environment of its own reads
/// the same settings.
fn with_home_settings<'a>(
    env: &'a BTreeMap<String, String>,
    paths: &RunxPaths,
    config: &RunxConfigFile,
) -> std::borrow::Cow<'a, BTreeMap<String, String>> {
    if crate::settings::filled(env) || paths.home_fell_back() {
        return std::borrow::Cow::Borrowed(env);
    }
    let mut settings = env.clone();
    crate::settings::fill(&mut settings, &config.settings);
    std::borrow::Cow::Owned(settings)
}

/// The rounds a driven turn may have when its run names none: the
/// operator's `agent.rounds`, when they set one. A setting that doesn't read
/// is refused when the drive loads its config, in its own words.
pub(crate) fn configured_rounds(env: &BTreeMap<String, String>, cwd: &Path) -> Option<u32> {
    let paths = RunxPaths::resolve(env, cwd);
    load_runx_config_file(&paths.config_file())
        .ok()
        .and_then(|config| drive_limits(&with_home_settings(env, &paths, &config)).ok())
        .unwrap_or_default()
        .rounds
}

/// How a driven turn holds up, as the operator set it (contracts/driver.md):
/// each of the drive's settings as `env` reads it (`crate::settings`), and
/// the output caps checked against each other.
pub(crate) fn drive_limits(env: &BTreeMap<String, String>) -> Result<DriveLimits, ConfigError> {
    use crate::settings::Number;
    let defaults = DriveLimits::default();
    let retries = Number::Retries.read(env)?.unwrap_or(defaults.retries);
    let output_tokens = Number::OutputTokens
        .read(env)?
        .unwrap_or(defaults.output_tokens);
    let max_output_tokens = Number::MaxOutputTokens
        .stated(env)?
        .unwrap_or(defaults.max_output_tokens.max(output_tokens));
    if max_output_tokens < output_tokens {
        return Err(ConfigError::InvalidAgentSetting {
            key: "agent.max_output_tokens",
            message: "must be at least agent.output_tokens",
        });
    }
    Ok(DriveLimits {
        retries,
        output_tokens,
        max_output_tokens,
        request_timeout: Number::RequestTimeoutSeconds
            .read(env)?
            .map(|seconds| std::time::Duration::from_secs(u64::from(seconds))),
        rounds: Number::Rounds.read(env)?,
        context_tokens: Number::ContextTokens.read(env)?,
    })
}

/// The most a context entry's data may be for a turn to be given it whole
/// where its model's window isn't known; past it, the turn is given its
/// locator and reads it.
pub const INLINE_ENTRY_BYTES: usize = 2048;

/// Space for the conversation and workspace evidence a loop collects before
/// it opens a turn. The driver measures these entries with its actual tools
/// and may leave them behind locators if the whole opening is larger.
pub struct ConversationRoom {
    pub exchanges: usize,
    pub exchange_text: usize,
    pub workspace: usize,
    /// What the latest run of a loop the person's message is about returned.
    pub returned: usize,
    /// A loop the person's message is about, what it returned among it: as
    /// much as a turn is given whole.
    pub about: usize,
}

impl ConversationRoom {
    /// Use the served window of `model`, which the driver works the turn
    /// on, with the historical sizes when a model does not report one or the
    /// host drives the turn.
    pub fn for_model(
        env: &std::collections::BTreeMap<String, String>,
        cwd: &std::path::Path,
        model: &ModelName,
    ) -> Self {
        #[cfg(feature = "agent")]
        let bytes = load_drive_config(env, cwd, model)
            .ok()
            .flatten()
            .and_then(|config| crate::adapters::window::served_window(&config))
            .map_or(0, |window| window.opening_bytes());
        #[cfg(not(feature = "agent"))]
        let bytes = {
            let _ = (env, cwd, model);
            0
        };
        let exchange_share = bytes / 8;
        Self {
            exchanges: exchange_share.max(1_200),
            exchange_text: (exchange_share / 3).max(480),
            workspace: (bytes / 8).max(1_600),
            returned: (bytes / 8).max(1_600),
            about: (bytes / 8).max(INLINE_ENTRY_BYTES),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{ModelName, SCRIPTED_PROVIDER, accepts_provider, load_drive_config, turn_model};

    /// With no money limit, any model set up works a turn; a run its limit
    /// meters needs one with a price, as one served on this machine has;
    /// with no model set up, none works it.
    #[test]
    fn a_metered_turn_needs_a_price_and_any_other_a_model() -> Result<(), Box<dyn std::error::Error>>
    {
        let home = tempfile::tempdir()?;
        let model = |served: &[(&str, &str)]| {
            let mut env = BTreeMap::from([
                ("RUNX_HOME".to_owned(), home.path().display().to_string()),
                ("RUNX_AGENT_PROVIDER".to_owned(), "gateway".to_owned()),
                (
                    "RUNX_AGENT_DIALECT".to_owned(),
                    "chat_completions".to_owned(),
                ),
                ("RUNX_AGENT_MODEL".to_owned(), "fixture-model".to_owned()),
            ]);
            env.extend(
                served
                    .iter()
                    .map(|(key, value)| ((*key).to_owned(), (*value).to_owned())),
            );
            load_drive_config(&env, home.path(), &ModelName::Default)
        };
        let remote = model(&[
            ("RUNX_AGENT_API_KEY", "gateway-secret"),
            (
                "RUNX_AGENT_ENDPOINT_URL",
                "https://gateway.example.test/v1/chat/completions",
            ),
        ])?;
        let local = model(&[
            ("RUNX_AGENT_AUTH_MODE", "local_none"),
            (
                "RUNX_AGENT_ENDPOINT_URL",
                "http://127.0.0.1:4000/v1/chat/completions",
            ),
        ])?;
        assert!(
            turn_model(&ModelName::Default, None, false)
                .is_err_and(|why| why.contains("no model is set up"))
        );
        assert!(
            turn_model(&ModelName::Default, remote.clone(), false).is_ok(),
            "unmetered, any model"
        );
        assert!(
            turn_model(&ModelName::Default, remote, true)
                .is_err_and(|why| why.contains("has no price"))
        );
        assert!(
            turn_model(&ModelName::Default, local, true).is_ok(),
            "served here, it costs nothing"
        );
        Ok(())
    }

    /// A shipped build refuses `scripted` by name, and a build with a scripted
    /// model runs it only at a loopback endpoint. Every other provider is a
    /// real model's, whatever the build.
    #[test]
    fn only_a_scripted_model_build_runs_the_scripted_provider_and_only_at_loopback() {
        let loopback = Some("http://127.0.0.1:4000/v1/chat/completions");
        let refused = accepts_provider(&ModelName::Default, SCRIPTED_PROVIDER, loopback, false)
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(refused.contains("only a test build"), "{refused}");
        assert!(accepts_provider(&ModelName::Default, SCRIPTED_PROVIDER, loopback, true).is_ok());
        assert!(
            accepts_provider(
                &ModelName::Default,
                SCRIPTED_PROVIDER,
                Some("https://models.example.com/v1/chat/completions"),
                true
            )
            .is_err()
        );
        assert!(accepts_provider(&ModelName::Default, SCRIPTED_PROVIDER, None, true).is_err());
        for built in [false, true] {
            assert!(accepts_provider(&ModelName::Default, "ollama", loopback, built).is_ok());
            assert!(accepts_provider(&ModelName::Default, "anthropic", None, built).is_ok());
        }
    }
}
