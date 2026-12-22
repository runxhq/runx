// Module rationale: the runx home's config file is one unit: its format, its
// one-time upgrades and the settings it holds. Secret values live in
// `secrets`, which names them in this file's `secrets` section.
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use runx_contracts::connector::{SecretName, SecretReference};
use runx_contracts::schema::NonEmptyString;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::credentials::SecretString;
use crate::private_file::{self, PrivateFileFault};
use crate::settings::{Choice, Setting, SettingError, Settings};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunxConfigFile {
    /// The default model, which `agent.*` sets up.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<ModelConfig>,
    /// The models the person named, each set up under `model.<name>.*`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<String, ModelConfig>,
    /// The model each skill's turns are worked on, where the person chose one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub driver: Option<RunxDriverConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public: Option<RunxPublicConfig>,
    /// Values the person confirmed, keyed by the served workspace's identity.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub workspace_profiles: BTreeMap<String, runx_contracts::views::WorkspaceProfile>,
    /// The secrets the operator keeps in runx, by name (`runx secret`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secrets: BTreeMap<SecretName, RunxSecretRecord>,
    /// The operator's settings for this machine, by key (`crate::settings`).
    #[serde(default, skip_serializing_if = "Settings::is_empty")]
    pub settings: Settings,
}

/// Where a secret's one value is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum RunxSecretRecord {
    /// Sealed in this home under `material_id`.
    Stored { material_id: String },
    /// In a secrets manager at `reference`, read through its CLI on every
    /// use and only where setting it pinned (an AWS ARN, a Vault address).
    Reference {
        reference: SecretReference,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pinned: Option<String>,
    },
}

/// One model as the home's config holds it: the provider that serves it, and
/// how runx reaches and prices it. Each field is a `ModelField`, set and read
/// through it alone.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// The wire format of a provider runx has no built-in profile for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dialect: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The secret holding the model key (`runx config set agent.secret`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret: Option<SecretName>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_mode: Option<String>,
    /// `off` asks the model not to reason before it answers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    /// The command that serves the model at its loopback endpoint, as the
    /// person would type it, which the always-on runx keeps up (the loop
    /// contract §15).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serve: Option<String>,
    /// What the operator says its model costs (control.md §3).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prices: Option<ModelPrices>,
}

/// The model the person chose for a skill's turns (surface.md section 5,
/// order 1), by its package, or for one method of it, as
/// `driver.skill.<package>[#<method>]` sets it: runx's own driver works them
/// on that model, in a tree runx drives and below an attached session alike.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunxDriverConfig {
    /// The model for a package, or for one method of it, as
    /// `<package>#<method>`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub skills: BTreeMap<String, ModelName>,
}

impl RunxDriverConfig {
    /// The model the person chose for `package`'s `method`: theirs for that
    /// method, else for the package. None when they chose none for either.
    #[must_use]
    pub fn model_for(&self, package: &str, method: &str) -> Option<&ModelName> {
        self.skills
            .get(&format!("{package}#{method}"))
            .or_else(|| self.skills.get(package))
    }

    /// The skills chosen to be worked on `model`, by their keys.
    pub fn skills_on<'a>(&'a self, model: &'a ModelName) -> impl Iterator<Item = &'a str> + 'a {
        self.skills
            .iter()
            .filter(move |(_, chosen)| *chosen == model)
            .map(|(skill, _)| skill.as_str())
    }
}

/// What the person chose of who works turns here, read from a home of their
/// own (surface.md sections 4 and 5): the model for each skill, and the
/// `driver.attached` setting. Read again as each run starts and each turn of
/// a session's child is worked, so what the person sets while a run lives
/// holds for the runs started after it. A home that fell back to the
/// workspace is one a repository can ship, so it chooses nothing, and what
/// the process's own variables set stays.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DriverChoices {
    drivers: RunxDriverConfig,
    /// The environment with the home's settings as it holds them now.
    settings: BTreeMap<String, String>,
}

impl DriverChoices {
    /// Read from the home `paths` names, under `env`.
    ///
    /// # Errors
    ///
    /// Returns why the home's config can't be read.
    pub fn read(
        paths: &crate::RunxPaths,
        env: &BTreeMap<String, String>,
    ) -> Result<Self, ConfigError> {
        let config = if paths.home_fell_back() {
            RunxConfigFile::default()
        } else {
            load_runx_config_file(&paths.config_file())?
        };
        Ok(Self {
            drivers: config.driver.unwrap_or_default(),
            settings: crate::settings::refilled(env, &config.settings),
        })
    }

    /// The model runx's driver works `package`'s `method` on, in a run it
    /// drives: the one the person chose, else the default.
    #[must_use]
    pub fn model_for(&self, package: &str, method: &str) -> ModelName {
        self.drivers
            .model_for(package, method)
            .cloned()
            .unwrap_or_default()
    }

    /// The model runx's driver works an attached session's child running
    /// `package`'s `method` on: the one the person chose for it (order 1),
    /// else the default where `driver.attached` says runx's driver works
    /// them (order 3). None when they chose neither, so nobody does.
    ///
    /// # Errors
    ///
    /// Returns why `driver.attached` doesn't read as one of its choices.
    pub fn for_session_child(
        &self,
        package: &str,
        method: &str,
    ) -> Result<Option<ModelName>, SettingError> {
        Ok(match self.drivers.model_for(package, method) {
            Some(model) => Some(model.clone()),
            None => (Choice::DriverAttached.read(&self.settings)? == "default")
                .then_some(ModelName::Default),
        })
    }
}

/// A model runx's driver works turns on: the default, which `agent.*` sets
/// up, or one the person named, set up under `model.<name>.*`.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ModelName {
    #[default]
    Default,
    Named(String),
}

/// The default model's name, as `driver.skill` and the views write it.
const DEFAULT_MODEL: &str = "default";
/// The prefix of the default model's keys.
const AGENT_KEYS: &str = "agent.";
/// The prefix of a named model's keys.
const MODEL_KEYS: &str = "model.";
/// The longest name a model takes.
const MODEL_NAME_LENGTH: usize = 64;

impl ModelName {
    /// `text` as a model's name: `default`, or a name the person gives one.
    ///
    /// # Errors
    ///
    /// Returns why `text` is no model's name.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let text = text.trim();
        if text == DEFAULT_MODEL {
            return Ok(Self::Default);
        }
        let mut bytes = text.bytes();
        let named = text.len() <= MODEL_NAME_LENGTH
            && bytes.next().is_some_and(|first| first.is_ascii_lowercase())
            && bytes.all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
            });
        if named {
            Ok(Self::Named(text.to_owned()))
        } else {
            Err(ConfigError::InvalidModelSetting {
                key: "model".to_owned(),
                message: format!(
                    "{text:?} names no model: a model is default, or a name of lower-case letters, digits, - and _, starting with a letter, at most {MODEL_NAME_LENGTH}"
                ),
            })
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Default => DEFAULT_MODEL,
            Self::Named(name) => name,
        }
    }

    #[must_use]
    pub const fn is_default(&self) -> bool {
        matches!(self, Self::Default)
    }

    /// Its key for `field`: `agent.<field>` for the default, and
    /// `model.<name>.<field>` for a named one.
    #[must_use]
    pub fn key(&self, field: ModelField) -> String {
        match self {
            Self::Default => format!("{AGENT_KEYS}{}", field.name()),
            Self::Named(name) => format!("{MODEL_KEYS}{name}.{}", field.name()),
        }
    }

    /// The variable that sets `field` of this model over its config: the
    /// default's alone has them.
    #[must_use]
    pub const fn variable(&self, field: ModelField) -> Option<&'static str> {
        match self {
            Self::Default => field.variable(),
            Self::Named(_) => None,
        }
    }

    /// Why `field` of this model is refused.
    pub(crate) fn invalid(&self, field: ModelField, message: impl Into<String>) -> ConfigError {
        ConfigError::InvalidModelSetting {
            key: self.key(field),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ModelName {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl Serialize for ModelName {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ModelName {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).map_err(serde::de::Error::custom)
    }
}

/// A field of a model, defined once: its name in a key, the default model's
/// variable for it, how a value is read, and whether `runx config unset`
/// clears it. Every surface that sets, reads or names a model's field goes
/// through this.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ModelField {
    /// Who serves the model: a built-in profile (`anthropic`, `openai`,
    /// `gemini`), or a name for one reached by its dialect and endpoint.
    Provider,
    /// The wire format of a provider runx has no profile for.
    Dialect,
    /// The model's own name at its provider.
    Model,
    /// The secret holding the model's key.
    Secret,
    /// Where it's reached, for a provider runx has no profile for or one
    /// served on this machine.
    EndpointUrl,
    /// `api_key`, or `local_none` for a model on this machine that takes no
    /// key.
    AuthMode,
    /// `off` asks the model not to reason before it answers.
    Thinking,
    /// The command that serves the model on this machine, which the
    /// always-on keeps up: the default model's alone, so runx keeps one
    /// local model up, never several.
    Serve,
    /// What a million tokens it reads cost, in US dollars.
    InputPrice,
    /// What a million tokens it writes cost, in US dollars.
    OutputPrice,
    /// What a million tokens it reads from its provider's cache cost, in US
    /// dollars: its input price when unset.
    CachedInputPrice,
}

impl ModelField {
    pub const ALL: [Self; 11] = [
        Self::Provider,
        Self::Dialect,
        Self::Model,
        Self::Secret,
        Self::EndpointUrl,
        Self::AuthMode,
        Self::Thinking,
        Self::Serve,
        Self::InputPrice,
        Self::OutputPrice,
        Self::CachedInputPrice,
    ];

    /// Its name in a key.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Provider => "provider",
            Self::Dialect => "dialect",
            Self::Model => "model",
            Self::Secret => "secret",
            Self::EndpointUrl => "endpoint_url",
            Self::AuthMode => "auth_mode",
            Self::Thinking => "thinking",
            Self::Serve => "serve",
            Self::InputPrice => "input_price",
            Self::OutputPrice => "output_price",
            Self::CachedInputPrice => "cached_input_price",
        }
    }

    /// The field `name` names.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|field| field.name() == name)
    }

    /// The variable that sets it for the default model, where one does:
    /// `RUNX_AGENT_` and its name in capitals. A key, a command and a price
    /// are the home's to hold.
    #[must_use]
    pub const fn variable(self) -> Option<&'static str> {
        match self {
            Self::Provider => Some("RUNX_AGENT_PROVIDER"),
            Self::Dialect => Some("RUNX_AGENT_DIALECT"),
            Self::Model => Some("RUNX_AGENT_MODEL"),
            Self::EndpointUrl => Some("RUNX_AGENT_ENDPOINT_URL"),
            Self::AuthMode => Some("RUNX_AGENT_AUTH_MODE"),
            Self::Thinking => Some("RUNX_AGENT_THINKING"),
            Self::Secret
            | Self::Serve
            | Self::InputPrice
            | Self::OutputPrice
            | Self::CachedInputPrice => None,
        }
    }

    /// Whether `runx config unset` clears it: one whose absence means
    /// something, the provider's own profile, no key named, nothing served,
    /// or no price. A provider, a model, an auth mode and thinking are set
    /// to another value instead.
    #[must_use]
    pub const fn clearable(self) -> bool {
        !matches!(
            self,
            Self::Provider | Self::Model | Self::AuthMode | Self::Thinking
        )
    }

    /// The price it sets, for a price.
    const fn price(self) -> Option<Price> {
        match self {
            Self::InputPrice => Some(Price::Input),
            Self::OutputPrice => Some(Price::Output),
            Self::CachedInputPrice => Some(Price::CachedInput),
            _ => None,
        }
    }
}

/// One of a model's prices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Price {
    Input,
    Output,
    CachedInput,
}

impl Price {
    fn slot(self, prices: &mut ModelPrices) -> &mut Option<u64> {
        match self {
            Self::Input => &mut prices.input,
            Self::Output => &mut prices.output,
            Self::CachedInput => &mut prices.cached_input,
        }
    }

    /// Its value in micro-USD per million tokens, when set for `model`.
    fn get(self, prices: &ModelPrices, model: &str) -> Option<u64> {
        (prices.model == model)
            .then(|| *self.slot(&mut prices.clone()))
            .flatten()
    }
}

/// US dollars per million tokens, such as `0.30`, in micro-USD: at most six
/// decimal places, so nothing is rounded. None when `value` isn't one.
#[must_use]
pub fn parse_price(value: &str) -> Option<u64> {
    let value = value.trim();
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    if whole.is_empty() && fraction.is_empty()
        || fraction.len() > 6
        || !whole
            .chars()
            .chain(fraction.chars())
            .all(|digit| digit.is_ascii_digit())
    {
        return None;
    }
    let whole = if whole.is_empty() {
        Ok(0)
    } else {
        whole.parse::<u64>()
    };
    let fraction = format!("{fraction:0<6}").parse::<u64>();
    whole
        .ok()
        .zip(fraction.ok())
        .and_then(|(whole, fraction)| whole.checked_mul(1_000_000)?.checked_add(fraction))
}

impl ModelConfig {
    /// Its `field`, as the config holds it: a price in US dollars, and only
    /// while it's priced for the model it names now.
    #[must_use]
    pub fn get(&self, field: ModelField) -> Option<String> {
        match field {
            ModelField::Provider => self.provider.clone(),
            ModelField::Dialect => self.dialect.clone(),
            ModelField::Model => self.model.clone(),
            ModelField::Secret => self.secret.as_ref().map(|name| name.as_str().to_owned()),
            ModelField::EndpointUrl => self.endpoint_url.clone(),
            ModelField::AuthMode => self.auth_mode.clone(),
            ModelField::Thinking => self.thinking.clone(),
            ModelField::Serve => self.serve.clone(),
            ModelField::InputPrice | ModelField::OutputPrice | ModelField::CachedInputPrice => {
                let price = field.price()?;
                price
                    .get(self.prices.as_ref()?, self.model.as_deref()?)
                    .map(dollars)
            }
        }
    }

    /// Set `field` of model `name` to `value`, read as that field takes it.
    /// A secret must be one `secrets` holds.
    fn set(
        &mut self,
        name: &ModelName,
        field: ModelField,
        value: &str,
        secrets: &BTreeMap<SecretName, RunxSecretRecord>,
    ) -> Result<(), ConfigError> {
        let text = value.trim();
        match field {
            ModelField::Provider => self.provider = Some(text.to_owned()),
            ModelField::Dialect => {
                ModelDialect::parse(text)
                    .ok_or_else(|| name.invalid(field, ModelDialect::EXPECTED))?;
                self.dialect = Some(text.to_owned());
            }
            ModelField::Model => self.model = Some(text.to_owned()),
            ModelField::Secret => {
                let secret = SecretName::new(text)
                    .ok_or_else(|| name.invalid(field, "is not a secret name"))?;
                if !secrets.contains_key(&secret) {
                    return Err(ConfigError::UnknownSecret {
                        name: secret.into_string(),
                    });
                }
                self.secret = Some(secret);
            }
            ModelField::EndpointUrl => {
                validate_agent_endpoint_syntax(name, text)?;
                self.endpoint_url = Some(text.to_owned());
            }
            ModelField::AuthMode => {
                DriveAuthMode::parse(name, text)?;
                self.auth_mode = Some(text.to_owned());
            }
            ModelField::Thinking => {
                DriveThinking::parse(name, text)?;
                self.thinking = Some(text.to_owned());
            }
            ModelField::Serve => {
                // runx keeps one model up, the default, and only one on this
                // machine, at its loopback endpoint.
                if !name.is_default() {
                    return Err(name.invalid(
                        field,
                        "runx keeps up only the default model's server, agent.serve: serve this one yourself at its endpoint",
                    ));
                }
                let local = self.endpoint_url.as_deref().is_some_and(|endpoint| {
                    crate::http::validate_exact_loopback_agent_endpoint(endpoint).is_ok()
                });
                if !local {
                    return Err(name.invalid(
                        field,
                        format!(
                            "serves only a model on this machine: set {} to its loopback address first",
                            name.key(ModelField::EndpointUrl)
                        ),
                    ));
                }
                if text.is_empty() {
                    return Err(name.invalid(field, "is the command that serves the model"));
                }
                self.serve = Some(text.to_owned());
            }
            ModelField::InputPrice | ModelField::OutputPrice | ModelField::CachedInputPrice => {
                let price = field
                    .price()
                    .ok_or_else(|| name.invalid(field, "is no price"))?;
                let value = parse_price(text).ok_or_else(|| {
                    name.invalid(
                        field,
                        "expected US dollars per million tokens, such as 0.30",
                    )
                })?;
                let Some(model) = self.model.clone() else {
                    return Err(name.invalid(
                        field,
                        format!(
                            "a price is its model's: set {} first",
                            name.key(ModelField::Model)
                        ),
                    ));
                };
                // Prices set for another model don't carry over to this one.
                let mut prices = self
                    .prices
                    .take()
                    .filter(|prices| prices.model == model)
                    .unwrap_or(ModelPrices {
                        model,
                        ..ModelPrices::default()
                    });
                *price.slot(&mut prices) = Some(value);
                self.prices = Some(prices);
            }
        }
        Ok(())
    }

    /// Clear `field`, which `ModelField::clearable` allows.
    fn clear(&mut self, field: ModelField) {
        match field {
            ModelField::Provider => self.provider = None,
            ModelField::Dialect => self.dialect = None,
            ModelField::Model => self.model = None,
            ModelField::Secret => self.secret = None,
            ModelField::EndpointUrl => self.endpoint_url = None,
            ModelField::AuthMode => self.auth_mode = None,
            ModelField::Thinking => self.thinking = None,
            ModelField::Serve => self.serve = None,
            ModelField::InputPrice | ModelField::OutputPrice | ModelField::CachedInputPrice => {
                if let (Some(price), Some(prices)) = (field.price(), self.prices.as_mut()) {
                    *price.slot(prices) = None;
                }
            }
        }
    }
}

impl RunxConfigFile {
    /// Model `name` as the config holds it, if it holds any of it.
    #[must_use]
    pub fn model(&self, name: &ModelName) -> Option<&ModelConfig> {
        match name {
            ModelName::Default => self.agent.as_ref(),
            ModelName::Named(name) => self.models.get(name),
        }
    }

    fn model_mut(&mut self, name: &ModelName) -> &mut ModelConfig {
        match name {
            ModelName::Default => self.agent.get_or_insert_default(),
            ModelName::Named(name) => self.models.entry(name.clone()).or_default(),
        }
    }

    /// Every model the config sets up: the default, then each named one.
    pub fn model_names(&self) -> impl Iterator<Item = ModelName> + '_ {
        std::iter::once(ModelName::Default).chain(self.models.keys().cloned().map(ModelName::Named))
    }
}

/// What the operator says its model costs (control.md §3), in micro-USD per
/// million tokens, kept with the model it was set for: it holds only while
/// the model's `model` field names that model, so a changed model is unpriced
/// until it's priced. runx names no model's price itself.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelPrices {
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
    /// Input read from the provider's cache; the input price when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_input: Option<u64>,
}

/// What each token of the configured model costs, in micro-USD per million:
/// the operator's prices for it, or nothing for a model served on this
/// machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pricing {
    pub input: u64,
    pub output: u64,
    pub cached_input: u64,
}

impl Pricing {
    /// The most a call can cost before it's sent: every byte it sends at the
    /// input price, since a text token is at least a byte, and its whole
    /// output cap at the output price.
    #[must_use]
    pub fn most(&self, request_bytes: u64, output_cap: u32) -> u64 {
        per_million(request_bytes, self.input)
            .saturating_add(per_million(u64::from(output_cap), self.output))
    }

    /// What a call cost, from the tokens its provider counted: its input,
    /// the part of it read from the cache, and its output.
    #[must_use]
    pub fn cost(&self, input: u64, cached: u64, output: u64) -> u64 {
        let cached = cached.min(input);
        per_million(input - cached, self.input)
            .saturating_add(per_million(cached, self.cached_input))
            .saturating_add(per_million(output, self.output))
    }
}

/// `tokens` at `price` micro-USD per million, rounded up.
fn per_million(tokens: u64, price: u64) -> u64 {
    let micro = (u128::from(tokens) * u128::from(price)).div_ceil(1_000_000);
    u64::try_from(micro).unwrap_or(u64::MAX)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunxPublicConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_base_url: Option<String>,
    /// Default operator credential used by connect, provider effects, and
    /// hosted artifact operations.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_token_material_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub principal_id: Option<String>,
    /// Narrow credential used only by receipt and skill publication.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publish_api_base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publish_api_token_material_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publish_principal_id: Option<String>,
}

/// What a `runx config` key names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigKey {
    /// A field of a model, `agent.<field>` or `model.<name>.<field>`, or,
    /// with no field, the whole of a named model, `model.<name>`, which only
    /// `unset` takes.
    Model {
        name: ModelName,
        field: Option<ModelField>,
    },
    /// `driver.skill.<package>`, or `driver.skill.<package>#<method>`: the
    /// model that package's turns, or that method's, are worked on.
    DriverSkill(String),
    /// One of the operator's settings for this machine.
    Setting(Setting),
}

impl ConfigKey {
    /// The default model's `field`, `agent.<field>`.
    #[must_use]
    pub const fn agent(field: ModelField) -> Self {
        Self::Model {
            name: ModelName::Default,
            field: Some(field),
        }
    }
}

/// The prefix of a skill's model key.
const DRIVER_SKILL: &str = "driver.skill.";

/// A model API's wire format. Dialects are code; providers are data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelDialect {
    /// The chat completions format most providers and local servers speak.
    ChatCompletions,
    /// Chat completions with a schema-constrained text response on final-only turns.
    ChatCompletionsSchema,
    AnthropicMessages,
    /// OpenAI's Responses API, which its current models take tools through.
    OpenAiResponses,
}

impl ModelDialect {
    pub(crate) const EXPECTED: &'static str = "expected chat_completions, chat_completions_schema, anthropic_messages or openai_responses";

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "chat_completions" => Some(Self::ChatCompletions),
            "chat_completions_schema" => Some(Self::ChatCompletionsSchema),
            "anthropic_messages" => Some(Self::AnthropicMessages),
            "openai_responses" => Some(Self::OpenAiResponses),
            _ => None,
        }
    }

    pub const fn is_chat_completions(self) -> bool {
        matches!(self, Self::ChatCompletions | Self::ChatCompletionsSchema)
    }

    /// Its name, as config writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ChatCompletions => "chat_completions",
            Self::ChatCompletionsSchema => "chat_completions_schema",
            Self::AnthropicMessages => "anthropic_messages",
            Self::OpenAiResponses => "openai_responses",
        }
    }
}

/// A provider runx knows: the dialect it speaks, where, and the variable that
/// holds its key. Every provider names its model in config; any other provider
/// also names its dialect and endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelProvider {
    pub id: &'static str,
    pub dialect: ModelDialect,
    pub endpoint: &'static str,
    pub key_env: &'static str,
}

pub const MODEL_PROVIDERS: &[ModelProvider] = &[
    ModelProvider {
        id: "anthropic",
        dialect: ModelDialect::AnthropicMessages,
        endpoint: "https://api.anthropic.com/v1/messages",
        key_env: "ANTHROPIC_API_KEY",
    },
    ModelProvider {
        id: "openai",
        dialect: ModelDialect::OpenAiResponses,
        endpoint: "https://api.openai.com/v1/responses",
        key_env: "OPENAI_API_KEY",
    },
    ModelProvider {
        id: "gemini",
        dialect: ModelDialect::ChatCompletions,
        endpoint: "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions",
        key_env: "GEMINI_API_KEY",
    },
];

/// The built-in profile of provider `id`.
#[must_use]
pub fn model_provider(id: &str) -> Option<&'static ModelProvider> {
    MODEL_PROVIDERS.iter().find(|provider| provider.id == id)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveConfig {
    /// The provider's id: a built-in profile, or a name the operator gave a
    /// provider configured by dialect and endpoint.
    pub provider: NonEmptyString,
    pub dialect: ModelDialect,
    pub model: String,
    pub api_key: Option<SecretString>,
    pub endpoint_url: String,
    pub auth_mode: DriveAuthMode,
    pub thinking: DriveThinking,
    pub limits: DriveLimits,
    /// What its calls cost, when that's known: priced by the operator, or a
    /// model served on this machine.
    pub pricing: Option<Pricing>,
}

/// The operator's requested reasoning mode for a driven turn. The default
/// leaves reasoning to the provider. Chat Completions can request low effort
/// or ask a compatible model to disable thinking.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DriveThinking {
    #[default]
    Default,
    Low,
    Off,
}

impl DriveThinking {
    /// `value` as model `name`'s thinking.
    ///
    /// # Errors
    ///
    /// Returns an error identifying the model's key for an unsupported value.
    pub fn parse(name: &ModelName, value: &str) -> Result<Self, ConfigError> {
        match value.trim() {
            "on" => Ok(Self::Default),
            "low" => Ok(Self::Low),
            "off" => Ok(Self::Off),
            _ => Err(name.invalid(ModelField::Thinking, "expected on, low, or off")),
        }
    }
}

/// How a driven turn holds up against its model, as the operator set it
/// (contracts/driver.md): how many more times a transient failure is asked
/// again, the first ask's output cap and the most a cut reply is given, one
/// request's time limit, and how many rounds a turn may have when they set a
/// limit: by default a turn goes on until it answers, fails or is stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DriveLimits {
    pub retries: u32,
    pub output_tokens: u32,
    pub max_output_tokens: u32,
    /// One request's deadline, when the operator set one: by default a
    /// request waits on its model while the connection to it lives.
    pub request_timeout: Option<std::time::Duration>,
    pub rounds: Option<u32>,
    /// The tokens a request may take, as the operator set them for a server
    /// that doesn't say; `None` until then.
    pub context_tokens: Option<u32>,
}

impl Default for DriveLimits {
    /// The table's defaults (`crate::settings::Number`).
    fn default() -> Self {
        use crate::settings::Number;
        Self {
            retries: Number::Retries.default_number().unwrap_or(0),
            output_tokens: Number::OutputTokens.default_number().unwrap_or(0),
            max_output_tokens: Number::MaxOutputTokens.default_number().unwrap_or(0),
            request_timeout: None,
            rounds: None,
            context_tokens: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveAuthMode {
    ApiKey,
    LocalNone,
}

impl DriveAuthMode {
    /// `value` as model `name`'s auth mode.
    ///
    /// # Errors
    ///
    /// Returns why it's neither `api_key` nor `local_none`, naming the
    /// model's key.
    pub fn parse(name: &ModelName, value: &str) -> Result<Self, ConfigError> {
        match value.trim() {
            "api_key" => Ok(Self::ApiKey),
            "local_none" => Ok(Self::LocalNone),
            _ => Err(name.invalid(ModelField::AuthMode, "expected api_key or local_none")),
        }
    }
}

/// Whether `value` reads as model `name`'s endpoint: an HTTP or HTTPS URL
/// with no credentials, query or fragment.
pub(crate) fn validate_agent_endpoint_syntax(
    name: &ModelName,
    value: &str,
) -> Result<(), ConfigError> {
    let url = url::Url::parse(value).map_err(|_| {
        name.invalid(
            ModelField::EndpointUrl,
            "expected an absolute HTTP or HTTPS URL",
        )
    })?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(name.invalid(
            ModelField::EndpointUrl,
            "expected an HTTP or HTTPS URL without credentials, query or fragment",
        ));
    }
    Ok(())
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("{path} is not valid JSON: {message}")]
    InvalidJson { path: PathBuf, message: String },
    #[error("{path} must contain a JSON object.")]
    NonObjectJson { path: PathBuf },
    #[error("{path} is not a runx config: {message}")]
    InvalidConfig { path: PathBuf, message: String },
    #[error("unsupported runx config key {key}")]
    UnsupportedKey { key: String },
    #[error("invalid {key}: {message}")]
    InvalidAgentSetting {
        key: &'static str,
        message: &'static str,
    },
    /// A model's field, named by its key: `agent.<field>` or
    /// `model.<name>.<field>`.
    #[error("invalid {key}: {message}")]
    InvalidModelSetting { key: String, message: String },
    #[error(transparent)]
    Setting(#[from] SettingError),
    #[error("no secret is named {name}; set it with `runx secret set {name}`")]
    UnknownSecret { name: String },
    #[error("the model key is set {sources} with different values; keep one")]
    ConflictingAgentKeys { sources: String },
    #[error("model key: {message}")]
    AgentKeyRead { message: String },
    #[error("{path} {fault}")]
    PrivateFile {
        path: PathBuf,
        fault: PrivateFileFault,
    },
    #[error(transparent)]
    Io(#[from] io::Error),
}

fn private(path: &Path) -> impl FnOnce(PrivateFileFault) -> ConfigError + '_ {
    move |fault| ConfigError::PrivateFile {
        path: path.to_path_buf(),
        fault,
    }
}

/// What `key` names: a model's field, the model a skill is worked on, or one
/// of the operator's settings.
///
/// # Errors
///
/// Returns why `key` names none of them.
pub fn parse_config_key(key: &str) -> Result<ConfigKey, ConfigError> {
    if let Some(field) = key.strip_prefix(AGENT_KEYS).and_then(ModelField::named) {
        return Ok(ConfigKey::agent(field));
    }
    if let Some(named) = key.strip_prefix(MODEL_KEYS) {
        let (name, field) = match named.split_once('.') {
            Some((name, field)) => (
                name,
                Some(
                    ModelField::named(field).ok_or_else(|| ConfigError::UnsupportedKey {
                        key: key.to_owned(),
                    })?,
                ),
            ),
            None => (named, None),
        };
        return match ModelName::parse(name)? {
            ModelName::Default => Err(ConfigError::InvalidModelSetting {
                key: key.to_owned(),
                message: "the default model's keys are agent.<field>".to_owned(),
            }),
            name => Ok(ConfigKey::Model { name, field }),
        };
    }
    if let Some(named) = key.strip_prefix(DRIVER_SKILL) {
        let (skill, method) = named.split_once('#').unwrap_or((named, "method"));
        let part = |part: &str| !part.is_empty() && !part.contains(char::is_whitespace);
        return if part(skill) && part(method) && !method.contains('#') && !skill.contains('*') {
            Ok(ConfigKey::DriverSkill(named.to_owned()))
        } else {
            Err(ConfigError::InvalidAgentSetting {
                key: "driver.skill",
                message: "names a skill's package, as driver.skill.<package>, or one method of it, as driver.skill.<package>#<method>",
            })
        };
    }
    Setting::named(key)
        .map(ConfigKey::Setting)
        .ok_or_else(|| ConfigError::UnsupportedKey {
            key: key.to_owned(),
        })
}

/// The package a `driver.skill` key names, when it names one: `runx/<name>`,
/// `<publisher>/<name>` or `project:<name>`. A skill's own name names none,
/// and `runx config set` puts the package in its place.
#[must_use]
pub fn driver_skill_package(skill: &str) -> Option<&str> {
    let package = skill.split_once('#').map_or(skill, |(package, _)| package);
    runx_contracts::PackagePattern::new(package).map(|_| package)
}

/// The home's config file, read in the one shape this runx writes.
pub fn load_runx_config_file(config_path: &Path) -> Result<RunxConfigFile, ConfigError> {
    let contents = match fs::read_to_string(config_path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(RunxConfigFile::default());
        }
        Err(error) => return Err(ConfigError::Io(error)),
    };
    let value =
        serde_json::from_str::<Value>(&contents).map_err(|error| ConfigError::InvalidJson {
            path: config_path.to_path_buf(),
            message: error.to_string(),
        })?;
    if !value.is_object() {
        return Err(ConfigError::NonObjectJson {
            path: config_path.to_path_buf(),
        });
    }
    let config: RunxConfigFile =
        serde_json::from_value(value).map_err(|error| ConfigError::InvalidConfig {
            path: config_path.to_path_buf(),
            message: error.to_string(),
        })?;
    // A model is named as `model.<name>.*` names it, so one the file holds by
    // another name is one no key reaches.
    for name in config.models.keys() {
        if !matches!(ModelName::parse(name), Ok(ModelName::Named(_))) {
            return Err(ConfigError::InvalidConfig {
                path: config_path.to_path_buf(),
                message: format!(
                    "models.{name} isn't a model's name: lower-case letters, digits, - and _, starting with a letter, and never default"
                ),
            });
        }
    }
    Ok(config)
}

pub fn write_runx_config_file(
    config_path: &Path,
    config: &RunxConfigFile,
) -> Result<(), ConfigError> {
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let contents =
        serde_json::to_string_pretty(config).map_err(|error| ConfigError::InvalidJson {
            path: config_path.to_path_buf(),
            message: error.to_string(),
        })?;
    private_file::replace_private(config_path, format!("{contents}\n").as_bytes())
        .map_err(private(config_path))
}

/// `config` with the value `key` names set to `value`, read as that key
/// takes it.
///
/// # Errors
///
/// Returns why `value` isn't one `key` takes, or why `key` is set only
/// another way.
pub fn update_runx_config_value(
    mut config: RunxConfigFile,
    key: ConfigKey,
    value: &str,
) -> Result<RunxConfigFile, ConfigError> {
    match key {
        ConfigKey::Model {
            name,
            field: Some(field),
        } => {
            let secrets = config.secrets.clone();
            config.model_mut(&name).set(&name, field, value, &secrets)?;
        }
        ConfigKey::Model { name, field: None } => {
            return Err(ConfigError::InvalidModelSetting {
                key: format!("{MODEL_KEYS}{name}"),
                message: format!(
                    "a model is set up field by field, as {}",
                    name.key(ModelField::Provider)
                ),
            });
        }
        ConfigKey::DriverSkill(skill) => {
            if driver_skill_package(&skill).is_none() {
                return Err(ConfigError::InvalidModelSetting {
                    key: format!("{DRIVER_SKILL}{skill}"),
                    message: "names a skill's package, as runx/<name>, <publisher>/<name> or project:<name>".to_owned(),
                });
            }
            let model = ModelName::parse(value)?;
            if !model.is_default() && config.model(&model).is_none() {
                return Err(ConfigError::InvalidModelSetting {
                    key: format!("{DRIVER_SKILL}{skill}"),
                    message: format!(
                        "no model is named {model}: set it up with runx config set {} and {}",
                        model.key(ModelField::Provider),
                        model.key(ModelField::Model)
                    ),
                });
            }
            config
                .driver
                .get_or_insert_default()
                .skills
                .insert(skill, model);
        }
        ConfigKey::Setting(setting) => {
            config.settings.set(setting, setting.parse(value)?);
            // The drive's settings bound one another, so the whole set is
            // checked.
            if matches!(setting, Setting::Number(_)) {
                let mut set = BTreeMap::new();
                crate::settings::fill(&mut set, &config.settings);
                crate::agent_config::drive_limits(&set)?;
            }
        }
    }
    Ok(config)
}

/// `config` without the value `key` names, so what runx takes when nothing
/// sets it holds again: a setting's default, a provider's own profile, no
/// key named, nothing served, no price, or the default model for a skill.
///
/// # Errors
///
/// Returns why `key` names something set to another value instead, or a
/// named model a skill is still worked on.
pub fn clear_runx_config_value(
    mut config: RunxConfigFile,
    key: &ConfigKey,
) -> Result<RunxConfigFile, ConfigError> {
    match key {
        ConfigKey::Model {
            name,
            field: Some(field),
        } => {
            if !field.clearable() {
                return Err(ConfigError::InvalidModelSetting {
                    key: name.key(*field),
                    message: format!(
                        "isn't cleared, since a model needs one: set another with runx config set {}",
                        name.key(*field)
                    ),
                });
            }
            config.model_mut(name).clear(*field);
            if let ModelName::Named(named) = name
                && config.models.get(named) == Some(&ModelConfig::default())
            {
                config.models.remove(named);
            }
        }
        ConfigKey::Model {
            name: ModelName::Named(named),
            field: None,
        } => {
            let model = ModelName::Named(named.clone());
            let using = config
                .driver
                .as_ref()
                .map(|driver| driver.skills_on(&model).collect::<Vec<_>>().join(", "))
                .unwrap_or_default();
            if !using.is_empty() {
                return Err(ConfigError::InvalidModelSetting {
                    key: format!("{MODEL_KEYS}{named}"),
                    message: format!(
                        "{using} is worked on it: choose another model for it first, with runx config set driver.skill.<package> <model>"
                    ),
                });
            }
            config.models.remove(named);
        }
        ConfigKey::Model {
            name: ModelName::Default,
            field: None,
        } => {
            return Err(ConfigError::InvalidModelSetting {
                key: "agent".to_owned(),
                message: "the default model is cleared field by field".to_owned(),
            });
        }
        ConfigKey::DriverSkill(skill) => {
            if let Some(driver) = config.driver.as_mut() {
                driver.skills.remove(skill);
                if driver.skills.is_empty() {
                    config.driver = None;
                }
            }
        }
        ConfigKey::Setting(setting) => config.settings.remove(*setting),
    }
    Ok(config)
}

/// The value `key` names, as the config holds it: none for the whole of a
/// named model, which is read field by field.
#[must_use]
pub fn lookup_runx_config_value(config: &RunxConfigFile, key: &ConfigKey) -> Option<String> {
    match key {
        ConfigKey::Model {
            name,
            field: Some(field),
        } => config.model(name)?.get(*field),
        ConfigKey::Model { field: None, .. } => None,
        ConfigKey::DriverSkill(skill) => config
            .driver
            .as_ref()?
            .skills
            .get(skill)
            .map(ToString::to_string),
        ConfigKey::Setting(setting) => config.settings.get(*setting).map(ToString::to_string),
    }
}

/// Micro-USD per million tokens as US dollars, as it was set.
#[must_use]
pub fn dollars(micro: u64) -> String {
    let (whole, fraction) = (micro / 1_000_000, micro % 1_000_000);
    if fraction == 0 {
        format!("{whole}.00")
    } else {
        let fraction = format!("{fraction:06}");
        let fraction = fraction.trim_end_matches('0');
        format!("{whole}.{fraction:0<2}")
    }
}

pub fn mask_runx_config_file(config: &RunxConfigFile) -> RunxConfigFile {
    let mut masked = config.clone();
    masked.workspace_profiles.clear();
    if let Some(public) = masked.public.as_mut()
        && public.api_token_material_id.is_some()
    {
        public.api_token_material_id = Some("[encrypted]".to_owned());
    }
    if let Some(public) = masked.public.as_mut()
        && public.publish_api_token_material_id.is_some()
    {
        public.publish_api_token_material_id = Some("[encrypted]".to_owned());
    }
    for record in masked.secrets.values_mut() {
        if let RunxSecretRecord::Stored { material_id } = record {
            *material_id = "[encrypted]".to_owned();
        }
    }
    masked
}

pub(crate) fn normalize_drive_provider(value: &str) -> Option<NonEmptyString> {
    NonEmptyString::new(value.trim().to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The model a skill's turns are worked on is the person's for its
    /// method, else for its package, read from a rooted home alone: a
    /// workspace's own `.runx` is one a repository can ship, so a model it
    /// names counts for nothing (surface.md section 4). A session's child the
    /// person chose nothing for is runx's on the default only where
    /// `driver.attached` says so; how it spends is a setting.
    #[test]
    fn a_skills_model_is_the_persons_from_a_rooted_home_alone()
    -> Result<(), Box<dyn std::error::Error>> {
        let set = |config, key: &str, value: &str| {
            update_runx_config_value(config, parse_config_key(key)?, value)
        };
        let config = set(RunxConfigFile::default(), "model.lite.provider", "gemini")?;
        let config = set(config, "model.lite.model", "gemini-3.5-flash-lite")?;
        let config = set(config, "driver.skill.acme/verse#write", "lite")?;
        let config = set(config, "driver.skill.project:ode", "default")?;
        let drivers = config.driver.clone().unwrap_or_default();
        let lite = ModelName::Named("lite".to_owned());
        assert_eq!(drivers.model_for("acme/verse", "write"), Some(&lite));
        assert_eq!(drivers.model_for("acme/verse", "edit"), None);
        assert_eq!(
            drivers.model_for("project:ode", "any"),
            Some(&ModelName::Default)
        );
        assert_eq!(
            drivers.skills_on(&lite).collect::<Vec<_>>(),
            ["acme/verse#write"]
        );
        // A skill is named by its package; a model it's worked on is one
        // that's set up; and a model a skill is worked on stays.
        for (key, value, why) in [
            ("driver.skill.verse", "lite", "names a skill's package"),
            ("driver.skill.acme/verse", "fast", "no model is named fast"),
            ("driver.skill.acme/verse", "Lite", "names no model"),
        ] {
            let refused = set(config.clone(), key, value)
                .err()
                .ok_or_else(|| format!("{key} {value} was set"))?;
            assert!(refused.to_string().contains(why), "{key}: {refused}");
        }
        let in_use = clear_runx_config_value(config.clone(), &parse_config_key("model.lite")?)
            .err()
            .ok_or("a model in use was removed")?;
        assert!(in_use.to_string().contains("acme/verse#write"), "{in_use}");
        let cleared = clear_runx_config_value(
            config.clone(),
            &parse_config_key("driver.skill.acme/verse#write")?,
        )?;
        let cleared =
            clear_runx_config_value(cleared, &parse_config_key("driver.skill.project:ode")?)?;
        assert_eq!(cleared.driver, None, "nothing chosen, nothing kept");
        let removed = clear_runx_config_value(cleared, &parse_config_key("model.lite")?)?;
        assert!(removed.models.is_empty(), "{removed:?}");
        for refused in [
            "driver.skill.",
            "driver.skill.verse#",
            "driver.skill.a b",
            "driver.skill.v#w#x",
            "driver.skill.acme/*",
        ] {
            assert!(parse_config_key(refused).is_err(), "{refused}");
        }
        for (key, value, kept) in [
            ("driver.attached", "default", true),
            ("driver.attached", "claude", false),
        ] {
            let set =
                update_runx_config_value(RunxConfigFile::default(), parse_config_key(key)?, value);
            assert_eq!(set.is_ok(), kept, "{key} {value}");
        }

        let temp = tempfile::tempdir()?;
        let shipped = temp.path().join(".runx/config.json");
        fs::create_dir_all(temp.path().join(".runx"))?;
        fs::write(
            &shipped,
            r#"{"driver": {"skills": {"project:ode": "default"}}, "settings": {"driver.attached": "default"}}"#,
        )?;
        let fallen = crate::RunxPaths::resolve(&BTreeMap::new(), temp.path());
        assert!(fallen.home_fell_back());
        let shipped_drivers = DriverChoices::read(&fallen, &BTreeMap::new())?;
        assert_eq!(
            shipped_drivers.for_session_child("project:ode", "any")?,
            None
        );
        assert_eq!(
            shipped_drivers.for_session_child("acme/other", "any")?,
            None
        );
        let home = temp.path().join("home");
        fs::create_dir_all(&home)?;
        fs::copy(&shipped, home.join("config.json"))?;
        let at_home = BTreeMap::from([("RUNX_HOME".to_owned(), home.display().to_string())]);
        let rooted = crate::RunxPaths::resolve(&at_home, temp.path());
        let drivers = DriverChoices::read(&rooted, &at_home)?;
        assert_eq!(
            drivers.for_session_child("project:ode", "any")?,
            Some(ModelName::Default)
        );
        assert_eq!(
            drivers.for_session_child("acme/other", "any")?,
            Some(ModelName::Default)
        );
        assert_eq!(drivers.model_for("acme/other", "any"), ModelName::Default);

        // A session's environment, filled from its home as it began, gives
        // way to what the home holds now; what the process set stays.
        let began_with = load_runx_config_file(&home.join("config.json"))?.settings;
        let mut began = at_home.clone();
        crate::settings::fill(&mut began, &began_with);
        let mut own = at_home.clone();
        own.insert("RUNX_DRIVER_ATTACHED".to_owned(), "default".to_owned());
        crate::settings::fill(&mut own, &began_with);
        fs::write(
            home.join("config.json"),
            r#"{"settings": {"driver.attached": "none"}}"#,
        )?;
        assert_eq!(
            DriverChoices::read(&rooted, &began)?.for_session_child("acme/other", "any")?,
            None,
            "the home's since"
        );
        assert_eq!(
            DriverChoices::read(&rooted, &own)?.for_session_child("acme/other", "any")?,
            Some(ModelName::Default),
            "the process's own variable stays"
        );
        // An approval-only continuation has no inline worker to consult.
        // It must still record the managed child's selected model.
        fs::write(home.join("config.json"), serde_json::to_vec(&config)?)?;
        let mut work = crate::host::TurnWork::of_root(runx_contracts::RunDriver::Managed);
        work.model_source = Some(std::sync::Arc::new(crate::WorkspaceEnv::new(
            at_home,
            temp.path().to_owned(),
        )?));
        assert_eq!(work.child_driver("acme/verse", "write")?.model, lite);
        assert_eq!(
            work.child_driver("acme/verse", "other")?.model,
            ModelName::Default
        );
        Ok(())
    }

    /// Every field of a model, the default's and a named one's alike, is set,
    /// read and cleared through its one definition, and refused in its own
    /// key's words; a field whose absence means nothing isn't cleared.
    #[test]
    fn a_models_fields_are_one_definition_for_every_model() -> Result<(), Box<dyn std::error::Error>>
    {
        for name in [ModelName::Default, ModelName::Named("lite".to_owned())] {
            for field in ModelField::ALL {
                assert_eq!(
                    parse_config_key(&name.key(field))?,
                    ConfigKey::Model {
                        name: name.clone(),
                        field: Some(field)
                    },
                    "{}",
                    name.key(field)
                );
            }
            let key = |field| ConfigKey::Model {
                name: name.clone(),
                field: Some(field),
            };
            let refused = update_runx_config_value(
                RunxConfigFile::default(),
                key(ModelField::Dialect),
                "smoke-signals",
            )
            .err()
            .ok_or("a dialect no provider speaks was set")?;
            assert!(
                refused
                    .to_string()
                    .contains(&format!("invalid {}", name.key(ModelField::Dialect))),
                "{refused}"
            );
            let config = update_runx_config_value(
                RunxConfigFile::default(),
                key(ModelField::EndpointUrl),
                "http://127.0.0.1:8080/v1/chat/completions",
            )?;
            assert_eq!(
                lookup_runx_config_value(&config, &key(ModelField::EndpointUrl)).as_deref(),
                Some("http://127.0.0.1:8080/v1/chat/completions")
            );
            let config = clear_runx_config_value(config, &key(ModelField::EndpointUrl))?;
            assert_eq!(
                lookup_runx_config_value(&config, &key(ModelField::EndpointUrl)),
                None
            );
            assert!(clear_runx_config_value(config, &key(ModelField::Provider)).is_err());
        }
        assert_eq!(
            ModelName::Default.variable(ModelField::Model),
            Some("RUNX_AGENT_MODEL")
        );
        assert_eq!(
            ModelName::Named("lite".to_owned()).variable(ModelField::Model),
            None
        );
        for refused in [
            "model.default.provider",
            "model.Lite.provider",
            "model.lite.colour",
        ] {
            assert!(parse_config_key(refused).is_err(), "{refused}");
        }
        let home = tempfile::tempdir()?;
        let path = home.path().join("config.json");
        fs::write(&path, r#"{"models": {"Lite": {"provider": "gemini"}}}"#)?;
        let refused = load_runx_config_file(&path)
            .err()
            .ok_or("a model no key names was read")?;
        assert!(refused.to_string().contains("models.Lite"), "{refused}");
        Ok(())
    }

    /// A price is US dollars per million tokens, kept exactly, and its
    /// model's: a changed model is unpriced until it's priced.
    #[test]
    fn a_price_is_its_models_and_kept_exactly() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(parse_price("0.30"), Some(300_000));
        assert_eq!(parse_price("2.5"), Some(2_500_000));
        assert_eq!(parse_price(".075"), Some(75_000));
        for refused in ["", ".", "0.1234567", "-1", "1e3", "one"] {
            assert_eq!(parse_price(refused), None, "{refused}");
        }
        assert_eq!(dollars(300_000), "0.30");
        assert_eq!(dollars(2_500_000), "2.50");
        assert_eq!(dollars(75_000), "0.075");

        let input = ConfigKey::agent(ModelField::InputPrice);
        let refused = update_runx_config_value(RunxConfigFile::default(), input.clone(), "0.30")
            .err()
            .ok_or("no model yet")?;
        assert!(
            refused.to_string().contains("set agent.model first"),
            "{refused}"
        );
        let model = ConfigKey::agent(ModelField::Model);
        let config =
            update_runx_config_value(RunxConfigFile::default(), model.clone(), "gemini-a")?;
        let config = update_runx_config_value(config, input.clone(), "0.30")?;
        let config =
            update_runx_config_value(config, ConfigKey::agent(ModelField::OutputPrice), "2.50")?;
        assert_eq!(
            lookup_runx_config_value(&config, &ConfigKey::agent(ModelField::OutputPrice))
                .as_deref(),
            Some("2.50")
        );
        let changed = update_runx_config_value(config, model, "gemini-b")?;
        assert_eq!(lookup_runx_config_value(&changed, &input), None);
        let repriced = update_runx_config_value(changed, input, "0.10")?;
        let prices = repriced
            .agent
            .and_then(|agent| agent.prices)
            .ok_or("priced")?;
        assert_eq!(
            prices,
            ModelPrices {
                model: "gemini-b".to_owned(),
                input: Some(100_000),
                ..ModelPrices::default()
            },
            "the other model's prices don't carry over"
        );
        Ok(())
    }

    /// The most a call can cost bounds what it costs: each byte it sends at
    /// the input price and its whole cap at the output price, rounded up.
    #[test]
    fn the_most_a_call_can_cost_bounds_what_it_costs() {
        let pricing = Pricing {
            input: 300_000,
            output: 2_500_000,
            cached_input: 75_000,
        };
        assert_eq!(pricing.most(10_000, 1_000), 3_000 + 2_500);
        assert_eq!(pricing.cost(4_000, 1_000, 100), 900 + 75 + 250);
        assert!(pricing.cost(4_000, 1_000, 100) <= pricing.most(4_000, 100));
        assert_eq!(Pricing::default().most(10_000, 1_000), 0);
        // A fraction of a micro-USD is a whole one.
        assert_eq!(pricing.cost(1, 0, 0), 1);
    }

    #[test]
    fn runx_serves_only_a_model_on_this_machine() -> Result<(), Box<dyn std::error::Error>> {
        let command = "mlx_lm.server --port 8080";
        let serve = ConfigKey::agent(ModelField::Serve);
        let endpoint = ConfigKey::agent(ModelField::EndpointUrl);
        let refused = update_runx_config_value(RunxConfigFile::default(), serve.clone(), command)
            .err()
            .ok_or("no endpoint yet")?;
        assert!(refused.to_string().contains("loopback"), "{refused}");
        let remote = update_runx_config_value(
            RunxConfigFile::default(),
            endpoint.clone(),
            "https://models.example.test/v1/chat/completions",
        )?;
        assert!(update_runx_config_value(remote, serve.clone(), command).is_err());
        let local = update_runx_config_value(
            RunxConfigFile::default(),
            endpoint,
            "http://127.0.0.1:8080/v1/chat/completions",
        )?;
        let served = update_runx_config_value(local, serve.clone(), command)?;
        assert_eq!(
            lookup_runx_config_value(&served, &serve).as_deref(),
            Some(command)
        );
        assert_eq!(
            clear_runx_config_value(served, &serve)?
                .agent
                .and_then(|agent| agent.serve),
            None
        );
        Ok(())
    }

    #[test]
    fn a_config_of_the_wrong_shape_is_not_called_invalid_json()
    -> Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let path = home.path().join("config.json");
        fs::write(&path, r#"{"agent":{"provider":7}}"#)?;
        let error = load_runx_config_file(&path)
            .err()
            .ok_or("a wrong shape must be refused")?;
        assert!(
            matches!(error, ConfigError::InvalidConfig { .. }),
            "{error}"
        );
        assert!(
            error.to_string().contains("is not a runx config"),
            "{error}"
        );
        Ok(())
    }

    /// A home from before `runx secret`, its credentials as profiles and the
    /// agent's key on the agent, is refused by the typed read, naming the
    /// file and the key it doesn't read, and is left as it was.
    #[test]
    fn a_home_from_before_runx_secret_is_refused_and_left_as_it_was()
    -> Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        for (contents, key) in [
            (
                r#"{"credentials": {"profiles": {"github": {"connector": "github", "credential": "token", "secret_ref": "local_credential_3"}}}}"#,
                "credentials",
            ),
            (
                r#"{"agent": {"provider": "anthropic", "model": "m", "api_key_ref": "local_agent_key_1"}}"#,
                "api_key_ref",
            ),
            (
                r#"{"agent": {"api_key_from": "aws-sm://team/env#KEY", "api_key_pinned": "arn:aws:secretsmanager:eu-west-2:1:secret:team/env-Ab"}}"#,
                "api_key_from",
            ),
        ] {
            let path = home.path().join("config.json");
            fs::write(&path, contents)?;

            let refused = load_runx_config_file(&path)
                .err()
                .ok_or("the home is refused")?;

            let ConfigError::InvalidConfig { path: named, .. } = &refused else {
                return Err(format!("expected an invalid config, got {refused}").into());
            };
            assert_eq!(named, &path);
            assert!(refused.to_string().contains(key), "{refused}");
            assert_eq!(fs::read_to_string(&path)?, contents, "nothing is rewritten");
        }
        Ok(())
    }

    /// A home that names its sealed material by the `_ref` keys is refused,
    /// naming the file and the key it doesn't read, and is left as it was.
    #[test]
    fn a_home_naming_sealed_material_by_ref_is_refused_and_left_as_it_was()
    -> Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let path = home.path().join("config.json");
        let contents = r#"{"public": {"api_token_ref": "public_api_token_1", "principal_id": "runx:principal:operator"}}"#;
        fs::write(&path, contents)?;

        let refused = load_runx_config_file(&path)
            .err()
            .ok_or("the home is refused")?;

        let ConfigError::InvalidConfig { path: named, .. } = &refused else {
            return Err(format!("expected an invalid config, got {refused}").into());
        };
        assert_eq!(named, &path);
        assert!(refused.to_string().contains("api_token_ref"), "{refused}");
        assert_eq!(fs::read_to_string(&path)?, contents, "nothing is rewritten");
        Ok(())
    }
}
