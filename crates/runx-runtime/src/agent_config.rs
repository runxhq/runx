//! The drive's configuration, resolved for one run: its settings
//! from the environment over the home's config file, and its key from the
//! one place that holds it, the secret `agent.secret` names or a variable.

use std::collections::BTreeMap;
use std::path::Path;

use crate::config::{
    ConfigError, DriveAuthMode, DriveConfig, DriveLimits, DriveThinking, ModelDialect,
    RunxConfigFile, load_runx_config_file, model_provider, normalize_drive_provider,
    validate_agent_endpoint_syntax,
};
use crate::credentials::SecretString;
use crate::paths::RunxPaths;

/// The provider a scripted model is served as (`scripted_model`): never a
/// real model, so evidence a turn it answered gives is never counted. Only a
/// build with `scripted-model` runs it, and only at a loopback endpoint.
pub const SCRIPTED_PROVIDER: &str = "scripted";

/// Whether this build runs `provider` at `endpoint`. Every provider runs a
/// real model but `scripted`, which a build runs only when it was built with
/// a scripted model (`scripted_model_built`), so a shipped build refuses it
/// by name.
fn accepts_provider(
    provider: &str,
    endpoint: Option<&str>,
    scripted_model_built: bool,
) -> Result<(), ConfigError> {
    if provider != SCRIPTED_PROVIDER {
        return Ok(());
    }
    if !scripted_model_built {
        return Err(ConfigError::InvalidAgentSetting {
            key: "agent.provider",
            message: "scripted is a scripted model's provider, which only a test build runs",
        });
    }
    match endpoint {
        Some(endpoint) if crate::http::validate_exact_loopback_agent_endpoint(endpoint).is_ok() => {
            Ok(())
        }
        _ => Err(ConfigError::InvalidAgentSetting {
            key: "agent.endpoint_url",
            message: "a scripted model is served at a loopback endpoint",
        }),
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

/// The model runx works a turn on: `drive`, the one set up now, when it can
/// work a turn of a run whose money limit, `metered` says, meters it. Any
/// model set up works a turn with no money limit; with one, each call is
/// held to the limit at its price, so the model needs one (control.md §3).
/// Why it can't, in words that say what to set.
///
/// # Errors
///
/// Returns why: no model is set up, or a metered run's has no price.
pub fn turn_model(drive: Option<DriveConfig>, metered: bool) -> Result<DriveConfig, String> {
    let drive = drive.ok_or_else(|| {
        "no model is set up for runx to work its turns: set agent.provider and agent.model with `runx config set`"
            .to_owned()
    })?;
    if metered && drive.pricing.is_none() {
        return Err(format!(
            "its money limit meters its model calls, and {} on {} has no price to meter them at: set agent.input_price and agent.output_price, in US dollars per million tokens, or serve a model on this machine",
            drive.model,
            drive.provider.as_str()
        ));
    }
    Ok(drive)
}

/// What the drive's calls cost: its model's prices, when the operator set
/// all it needs for this model, or nothing for a model served on this
/// machine. Otherwise it's unpriced, and a money limit can't meter it.
fn pricing(
    agent: Option<&crate::config::RunxAgentConfig>,
    drive: &DriveConfig,
) -> Option<crate::config::Pricing> {
    let stated = agent
        .and_then(|agent| agent.prices.as_ref())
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

pub fn load_drive_config(
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Result<Option<DriveConfig>, ConfigError> {
    let paths = RunxPaths::resolve(env, cwd);
    let config = load_runx_config_file(&paths.config_file())?;
    let settings = with_home_settings(env, &paths, &config);
    let auth_mode = env
        .get("RUNX_AGENT_AUTH_MODE")
        .or_else(|| {
            config
                .agent
                .as_ref()
                .and_then(|agent| agent.auth_mode.as_ref())
        })
        .map_or(Ok(DriveAuthMode::ApiKey), |value| {
            DriveAuthMode::parse(value)
        })?;
    let endpoint_url = env
        .get("RUNX_AGENT_ENDPOINT_URL")
        .or_else(|| {
            config
                .agent
                .as_ref()
                .and_then(|agent| agent.endpoint_url.as_ref())
        })
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    if let Some(endpoint) = endpoint_url.as_deref() {
        validate_agent_endpoint_syntax(endpoint)?;
    }
    let provider = env
        .get("RUNX_AGENT_PROVIDER")
        .or_else(|| {
            config
                .agent
                .as_ref()
                .and_then(|agent| agent.provider.as_ref())
        })
        .and_then(|value| normalize_drive_provider(value));
    let Some(provider) = provider else {
        if auth_mode == DriveAuthMode::LocalNone {
            return Err(ConfigError::InvalidAgentSetting {
                key: "agent.provider",
                message: "local_none requires a provider",
            });
        }
        return Ok(None);
    };
    accepts_provider(
        provider.as_str(),
        endpoint_url.as_deref(),
        cfg!(feature = "scripted-model"),
    )?;
    let profile = model_provider(provider.as_str());
    let dialect = match env.get("RUNX_AGENT_DIALECT").or_else(|| {
        config
            .agent
            .as_ref()
            .and_then(|agent| agent.dialect.as_ref())
    }) {
        Some(value) => ModelDialect::parse(value).ok_or(ConfigError::InvalidAgentSetting {
            key: "agent.dialect",
            message: ModelDialect::EXPECTED,
        })?,
        None => profile
            .map(|profile| profile.dialect)
            .ok_or(ConfigError::InvalidAgentSetting {
                key: "agent.dialect",
                message: "a provider runx has no profile for needs a dialect and an endpoint",
            })?,
    };
    if profile.is_some_and(|profile| profile.dialect != dialect) {
        return Err(ConfigError::InvalidAgentSetting {
            key: "agent.dialect",
            message: "differs from the dialect the provider speaks",
        });
    }
    let model = env
        .get("RUNX_AGENT_MODEL")
        .or_else(|| config.agent.as_ref().and_then(|agent| agent.model.as_ref()))
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        // runx names no model of its own: which models a provider still
        // serves is the provider's to say.
        .ok_or(ConfigError::InvalidAgentSetting {
            key: "agent.model",
            message: "a provider needs a model; set RUNX_AGENT_MODEL or run `runx config set model <name>`",
        })?;
    // Every place the key can come from, and the one value they hold: two
    // that differ could be two accounts, and runx never picks one.
    let mut keys = Vec::new();
    for name in std::iter::once("RUNX_AGENT_API_KEY").chain(profile.map(|profile| profile.key_env))
    {
        if crate::services::env_file_differs(env, name) {
            return Err(ConfigError::ConflictingAgentKeys {
                sources: format!("in the environment and in the workspace .env as {name}"),
            });
        }
        if let Some(value) = env
            .get(name)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
        {
            if crate::secrets::reference::looks_like_reference(value) {
                return Err(ConfigError::AgentKeyRead {
                    message: format!(
                        "{name} holds a reference to a secret, not the key; set a secret to it with `runx secret set <name> --from <reference>` and name it with `runx config set agent.secret <name>`, or run under the tool that resolves it"
                    ),
                });
            }
            keys.push((name.to_owned(), value.to_owned()));
        }
    }
    if auth_mode == DriveAuthMode::ApiKey
        && let Some(secret) = config
            .agent
            .as_ref()
            .and_then(|agent| agent.secret.as_ref())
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
                return Err(ConfigError::InvalidAgentSetting {
                    key: "agent.endpoint_url",
                    message: "api_key endpoints require HTTPS",
                });
            }
            if api_key.is_empty() {
                return Ok(None);
            }
        }
        DriveAuthMode::LocalNone => {
            if !dialect.is_chat_completions() || !api_key.is_empty() {
                return Err(ConfigError::InvalidAgentSetting {
                    key: "agent.auth_mode",
                    message: "local_none requires the chat_completions dialect and no API key",
                });
            }
            let Some(endpoint) = endpoint_url.as_deref() else {
                return Err(ConfigError::InvalidAgentSetting {
                    key: "agent.endpoint_url",
                    message: "local_none requires an explicit loopback endpoint",
                });
            };
            crate::http::validate_exact_loopback_agent_endpoint(endpoint).map_err(|_| {
                ConfigError::InvalidAgentSetting {
                    key: "agent.endpoint_url",
                    message: "local_none requires a literal loopback chat-completions URL",
                }
            })?;
        }
    }
    let endpoint_url = endpoint_url
        .or_else(|| profile.map(|profile| profile.endpoint.to_owned()))
        .ok_or(ConfigError::InvalidAgentSetting {
            key: "agent.endpoint_url",
            message: "a provider runx has no profile for needs a dialect and an endpoint",
        })?;
    Ok(Some(DriveConfig {
        provider,
        dialect,
        model,
        api_key: (!api_key.is_empty()).then(|| SecretString::new(api_key)),
        endpoint_url,
        auth_mode,
        thinking: env
            .get("RUNX_AGENT_THINKING")
            .or_else(|| {
                config
                    .agent
                    .as_ref()
                    .and_then(|agent| agent.thinking.as_ref())
            })
            .map_or(Ok(DriveThinking::Default), |value| {
                DriveThinking::parse(value)
            })?,
        limits: drive_limits(&settings)?,
        pricing: None,
    })
    .map(|mut drive| {
        drive.pricing = pricing(config.agent.as_ref(), &drive);
        drive
    }))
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
    /// Use the same served window as the driver, with the historical sizes
    /// when a model does not report one or the host drives the turn.
    pub fn for_model(
        env: &std::collections::BTreeMap<String, String>,
        cwd: &std::path::Path,
    ) -> Self {
        #[cfg(feature = "agent")]
        let bytes = load_drive_config(env, cwd)
            .ok()
            .flatten()
            .and_then(|config| crate::adapters::window::served_window(&config))
            .map_or(0, |window| window.opening_bytes());
        #[cfg(not(feature = "agent"))]
        let bytes = {
            let _ = (env, cwd);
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

    use super::{SCRIPTED_PROVIDER, accepts_provider, load_drive_config, turn_model};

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
            load_drive_config(&env, home.path())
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
        assert!(turn_model(None, false).is_err_and(|why| why.contains("no model is set up")));
        assert!(
            turn_model(remote.clone(), false).is_ok(),
            "unmetered, any model"
        );
        assert!(turn_model(remote, true).is_err_and(|why| why.contains("has no price")));
        assert!(
            turn_model(local, true).is_ok(),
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
        let refused = accepts_provider(SCRIPTED_PROVIDER, loopback, false)
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(refused.contains("only a test build"), "{refused}");
        assert!(accepts_provider(SCRIPTED_PROVIDER, loopback, true).is_ok());
        assert!(
            accepts_provider(
                SCRIPTED_PROVIDER,
                Some("https://models.example.com/v1/chat/completions"),
                true
            )
            .is_err()
        );
        assert!(accepts_provider(SCRIPTED_PROVIDER, None, true).is_err());
        for built in [false, true] {
            assert!(accepts_provider("ollama", loopback, built).is_ok());
            assert!(accepts_provider("anthropic", None, built).is_ok());
        }
    }
}
