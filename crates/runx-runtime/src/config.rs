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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<RunxAgentConfig>,
    /// Who works the turns of an attached session's child runs.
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunxAgentConfig {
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

/// Who works the turns of an attached session's child runs where the person
/// named one for its skill (surface.md section 5, order 1): their driver for
/// a skill, or for one method of it. The session's default for every other
/// is the `driver.attached` setting (order 3). Nothing set, a child's call
/// ends saying so, so a skill the attached host calls is never worked by
/// another model unasked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunxDriverConfig {
    /// The driver for a skill, by its name, or for one method of it, as
    /// `<skill>#<method>`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub skills: BTreeMap<String, DriverName>,
}

impl RunxDriverConfig {
    /// The driver the person set for a session child running `skill`'s
    /// `method`: theirs for that method, else for the skill. None when they
    /// named none for either.
    #[must_use]
    pub fn for_child(&self, skill: &str, method: &str) -> Option<DriverName> {
        self.skills
            .get(&format!("{skill}#{method}"))
            .or_else(|| self.skills.get(skill))
            .copied()
    }
}

/// A driver the person names: `default` is runx's own, which works a turn
/// with the model `agent.*` sets up. A driver that hands the turn to an
/// agent harness joins it (D39).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverName {
    Default,
}

impl DriverName {
    fn parse(key: &'static str, value: &str) -> Result<Self, ConfigError> {
        match value.trim() {
            "default" => Ok(Self::Default),
            _ => Err(ConfigError::InvalidAgentSetting {
                key,
                message: "expected default, runx's own driver, which works a turn with the model agent.* sets up",
            }),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
        }
    }
}

/// What an attached session's children are worked under, as the person set
/// it (surface.md sections 4 and 5): their drivers for skills, and the
/// `driver.attached` and `driver.spend` settings. Read again from the home as
/// each child starts and each of its turns is worked, so what the person sets
/// while a session lives holds for the calls made after it, though the
/// session's process read its home as it began. A home that fell back to the
/// workspace is one a repository can ship, so it sets none of them, and what
/// the process's own variables set stays.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionDrivers {
    drivers: RunxDriverConfig,
    /// The environment with the home's settings as it holds them now.
    settings: BTreeMap<String, String>,
}

impl SessionDrivers {
    /// Read from the home `paths` names, under the session's `env`.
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

    /// The driver the person set for a child running `skill`'s `method`:
    /// theirs for that method, else for the skill (order 1), else runx's own
    /// where `driver.attached` says so (order 3). None when they set none.
    ///
    /// # Errors
    ///
    /// Returns why `driver.attached` doesn't read as one of its choices.
    pub fn for_child(&self, skill: &str, method: &str) -> Result<Option<DriverName>, SettingError> {
        Ok(match self.drivers.for_child(skill, method) {
            Some(driver) => Some(driver),
            None => (Choice::DriverAttached.read(&self.settings)? == "default")
                .then_some(DriverName::Default),
        })
    }

    /// Whether runx's driver may work the children on a model that charges
    /// with no money limit stated, as `driver.spend` set to `unbounded` says
    /// (D33).
    ///
    /// # Errors
    ///
    /// Returns why `driver.spend` doesn't read as one of its choices.
    pub fn spends_unbounded(&self) -> Result<bool, SettingError> {
        Ok(Choice::DriverSpend.read(&self.settings)? == "unbounded")
    }
}

/// What the operator says its model costs (control.md §3), in micro-USD per
/// million tokens, kept with the model it was set for: it holds only while
/// `agent.model` is that model, so a changed model is unpriced until it's
/// priced. runx names no model's price itself.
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

/// One of a model's prices, set in US dollars per million tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PriceSetting {
    Input,
    Output,
    CachedInput,
}

impl PriceSetting {
    pub const ALL: [Self; 3] = [Self::Input, Self::Output, Self::CachedInput];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Input => "agent.input_price",
            Self::Output => "agent.output_price",
            Self::CachedInput => "agent.cached_input_price",
        }
    }

    fn slot(self, prices: &mut ModelPrices) -> &mut Option<u64> {
        match self {
            Self::Input => &mut prices.input,
            Self::Output => &mut prices.output,
            Self::CachedInput => &mut prices.cached_input,
        }
    }

    /// Its price in micro-USD per million tokens, when set for `model`.
    #[must_use]
    pub fn get(self, prices: &ModelPrices, model: &str) -> Option<u64> {
        (prices.model == model)
            .then(|| *self.slot(&mut prices.clone()))
            .flatten()
    }

    /// US dollars per million tokens, such as `0.30`, in micro-USD: at most
    /// six decimal places, so nothing is rounded.
    pub fn parse(self, value: &str) -> Result<u64, ConfigError> {
        let invalid = || ConfigError::InvalidAgentSetting {
            key: self.key(),
            message: "expected US dollars per million tokens, such as 0.30",
        };
        let value = value.trim();
        let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
        if whole.is_empty() && fraction.is_empty()
            || fraction.len() > 6
            || !whole
                .chars()
                .chain(fraction.chars())
                .all(|digit| digit.is_ascii_digit())
        {
            return Err(invalid());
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
            .ok_or_else(invalid)
    }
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigKey {
    AgentProvider,
    AgentDialect,
    AgentModel,
    AgentSecret,
    AgentEndpointUrl,
    AgentAuthMode,
    AgentThinking,
    AgentServe,
    Price(PriceSetting),
    /// `driver.skill.<skill>`, or `driver.skill.<skill>#<method>`: the
    /// driver of a session child running that skill, or that method of it.
    DriverSkill(String),
    /// One of the operator's settings for this machine.
    Setting(Setting),
}

/// The prefix of a skill's driver key.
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

/// Whether a driven turn's model reasons before it answers: as the model
/// does by default, or `off`, which a chat-completions request asks of a
/// model whose chat template takes it (Qwen's and other local models'), as
/// `chat_template_kwargs.enable_thinking`. Sent only when off, since some
/// providers refuse a field they don't know.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DriveThinking {
    #[default]
    Default,
    Off,
}

impl DriveThinking {
    pub fn parse(value: &str) -> Result<Self, ConfigError> {
        match value.trim() {
            "on" => Ok(Self::Default),
            "off" => Ok(Self::Off),
            _ => Err(ConfigError::InvalidAgentSetting {
                key: "agent.thinking",
                message: "expected on or off",
            }),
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
    pub fn parse(value: &str) -> Result<Self, ConfigError> {
        match value.trim() {
            "api_key" => Ok(Self::ApiKey),
            "local_none" => Ok(Self::LocalNone),
            _ => Err(ConfigError::InvalidAgentSetting {
                key: "agent.auth_mode",
                message: "expected api_key or local_none",
            }),
        }
    }
}

pub(crate) fn validate_agent_endpoint_syntax(value: &str) -> Result<(), ConfigError> {
    let url = url::Url::parse(value).map_err(|_| ConfigError::InvalidAgentSetting {
        key: "agent.endpoint_url",
        message: "expected an absolute HTTP or HTTPS URL",
    })?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(ConfigError::InvalidAgentSetting {
            key: "agent.endpoint_url",
            message: "expected an HTTP or HTTPS URL without credentials, query or fragment",
        });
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

pub fn parse_config_key(key: &str) -> Result<ConfigKey, ConfigError> {
    match key {
        "agent.provider" => Ok(ConfigKey::AgentProvider),
        "agent.dialect" => Ok(ConfigKey::AgentDialect),
        "agent.model" => Ok(ConfigKey::AgentModel),
        "agent.secret" => Ok(ConfigKey::AgentSecret),
        "agent.endpoint_url" => Ok(ConfigKey::AgentEndpointUrl),
        "agent.auth_mode" => Ok(ConfigKey::AgentAuthMode),
        "agent.thinking" => Ok(ConfigKey::AgentThinking),
        "agent.serve" => Ok(ConfigKey::AgentServe),
        key if key.starts_with(DRIVER_SKILL) => {
            let named = &key[DRIVER_SKILL.len()..];
            let (skill, method) = named.split_once('#').unwrap_or((named, "method"));
            let part = |part: &str| !part.is_empty() && !part.contains(char::is_whitespace);
            if part(skill) && part(method) && !method.contains('#') {
                Ok(ConfigKey::DriverSkill(named.to_owned()))
            } else {
                Err(ConfigError::InvalidAgentSetting {
                    key: "driver.skill",
                    message: "names a skill, as driver.skill.<skill>, or one method of it, as driver.skill.<skill>#<method>",
                })
            }
        }
        key => PriceSetting::ALL
            .into_iter()
            .find(|setting| setting.key() == key)
            .map(ConfigKey::Price)
            .or_else(|| Setting::named(key).map(ConfigKey::Setting))
            .ok_or_else(|| ConfigError::UnsupportedKey {
                key: key.to_owned(),
            }),
    }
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
    serde_json::from_value(value).map_err(|error| ConfigError::InvalidConfig {
        path: config_path.to_path_buf(),
        message: error.to_string(),
    })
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

pub fn update_runx_config_value(
    mut config: RunxConfigFile,
    key: ConfigKey,
    value: &str,
) -> Result<RunxConfigFile, ConfigError> {
    match key {
        ConfigKey::AgentProvider => {
            let mut agent = config.agent.unwrap_or_default();
            agent.provider = Some(value.to_owned());
            config.agent = Some(agent);
        }
        ConfigKey::AgentDialect => {
            ModelDialect::parse(value).ok_or(ConfigError::InvalidAgentSetting {
                key: "agent.dialect",
                message: ModelDialect::EXPECTED,
            })?;
            let mut agent = config.agent.unwrap_or_default();
            agent.dialect = Some(value.trim().to_owned());
            config.agent = Some(agent);
        }
        ConfigKey::AgentModel => {
            let mut agent = config.agent.unwrap_or_default();
            agent.model = Some(value.to_owned());
            config.agent = Some(agent);
        }
        ConfigKey::AgentSecret => {
            let name = SecretName::new(value).ok_or(ConfigError::InvalidAgentSetting {
                key: "agent.secret",
                message: "is not a secret name",
            })?;
            if !config.secrets.contains_key(&name) {
                return Err(ConfigError::UnknownSecret {
                    name: name.into_string(),
                });
            }
            let mut agent = config.agent.unwrap_or_default();
            agent.secret = Some(name);
            config.agent = Some(agent);
        }
        ConfigKey::AgentEndpointUrl => {
            validate_agent_endpoint_syntax(value)?;
            let mut agent = config.agent.unwrap_or_default();
            agent.endpoint_url = Some(value.to_owned());
            config.agent = Some(agent);
        }
        ConfigKey::AgentAuthMode => {
            DriveAuthMode::parse(value)?;
            let mut agent = config.agent.unwrap_or_default();
            agent.auth_mode = Some(value.to_owned());
            config.agent = Some(agent);
        }
        ConfigKey::AgentThinking => {
            DriveThinking::parse(value)?;
            let mut agent = config.agent.unwrap_or_default();
            agent.thinking = Some(value.trim().to_owned());
            config.agent = Some(agent);
        }
        ConfigKey::AgentServe => {
            // runx serves only a model on this machine, at its loopback endpoint.
            let local = config
                .agent
                .as_ref()
                .and_then(|agent| agent.endpoint_url.as_deref())
                .is_some_and(|endpoint| {
                    crate::http::validate_exact_loopback_agent_endpoint(endpoint).is_ok()
                });
            if !local {
                return Err(ConfigError::InvalidAgentSetting {
                    key: "agent.serve",
                    message: "serves only a model on this machine: set endpoint-url to its loopback address first",
                });
            }
            if value.trim().is_empty() {
                return Err(ConfigError::InvalidAgentSetting {
                    key: "agent.serve",
                    message: "is the command that serves the model",
                });
            }
            let mut agent = config.agent.unwrap_or_default();
            agent.serve = Some(value.trim().to_owned());
            config.agent = Some(agent);
        }
        ConfigKey::Price(setting) => {
            let price = setting.parse(value)?;
            let mut agent = config.agent.unwrap_or_default();
            let Some(model) = agent.model.clone() else {
                return Err(ConfigError::InvalidAgentSetting {
                    key: setting.key(),
                    message: "a price is its model's: set agent.model first",
                });
            };
            // Prices set for another model don't carry over to this one.
            let mut prices = agent
                .prices
                .take()
                .filter(|prices| prices.model == model)
                .unwrap_or(ModelPrices {
                    model,
                    ..ModelPrices::default()
                });
            *setting.slot(&mut prices) = Some(price);
            agent.prices = Some(prices);
            config.agent = Some(agent);
        }
        ConfigKey::DriverSkill(skill) => {
            let name = DriverName::parse("driver.skill", value)?;
            config
                .driver
                .get_or_insert_default()
                .skills
                .insert(skill, name);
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

/// The setting is runx's default again, unless its variable sets it.
pub fn clear_runx_setting(mut config: RunxConfigFile, setting: Setting) -> RunxConfigFile {
    config.settings.remove(setting);
    config
}

/// The driver named for `skill`, as `<skill>` or `<skill>#<method>`, is
/// unset, so a session child it named takes the session's default.
pub fn clear_runx_driver(mut config: RunxConfigFile, skill: &str) -> RunxConfigFile {
    if let Some(driver) = config.driver.as_mut() {
        driver.skills.remove(skill);
        if driver.skills.is_empty() {
            config.driver = None;
        }
    }
    config
}

/// The model's price is unset again.
pub fn clear_runx_price(mut config: RunxConfigFile, setting: PriceSetting) -> RunxConfigFile {
    if let Some(prices) = config
        .agent
        .as_mut()
        .and_then(|agent| agent.prices.as_mut())
    {
        *setting.slot(prices) = None;
    }
    config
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

pub fn clear_runx_agent_endpoint_url(mut config: RunxConfigFile) -> RunxConfigFile {
    if let Some(agent) = config.agent.as_mut() {
        agent.endpoint_url = None;
    }
    config
}

/// runx no longer serves the model; what serves it now is the person's.
pub fn clear_runx_agent_serve(mut config: RunxConfigFile) -> RunxConfigFile {
    if let Some(agent) = config.agent.as_mut() {
        agent.serve = None;
    }
    config
}

pub fn clear_runx_agent_dialect(mut config: RunxConfigFile) -> RunxConfigFile {
    if let Some(agent) = config.agent.as_mut() {
        agent.dialect = None;
    }
    config
}

/// The drive no longer names a secret; the secret itself stays.
pub fn clear_runx_agent_secret(mut config: RunxConfigFile) -> RunxConfigFile {
    if let Some(agent) = config.agent.as_mut() {
        agent.secret = None;
    }
    config
}

pub fn lookup_runx_config_value(config: &RunxConfigFile, key: &ConfigKey) -> Option<String> {
    match key {
        ConfigKey::DriverSkill(skill) => config
            .driver
            .as_ref()?
            .skills
            .get(skill)
            .map(|name| name.as_str().to_owned()),
        ConfigKey::AgentProvider => config.agent.as_ref()?.provider.clone(),
        ConfigKey::AgentDialect => config.agent.as_ref()?.dialect.clone(),
        ConfigKey::AgentModel => config.agent.as_ref()?.model.clone(),
        ConfigKey::AgentSecret => config
            .agent
            .as_ref()?
            .secret
            .as_ref()
            .map(|name| name.as_str().to_owned()),
        ConfigKey::AgentEndpointUrl => config.agent.as_ref()?.endpoint_url.clone(),
        ConfigKey::AgentAuthMode => config.agent.as_ref()?.auth_mode.clone(),
        ConfigKey::AgentThinking => config.agent.as_ref()?.thinking.clone(),
        ConfigKey::AgentServe => config.agent.as_ref()?.serve.clone(),
        ConfigKey::Price(setting) => {
            let agent = config.agent.as_ref()?;
            setting
                .get(agent.prices.as_ref()?, agent.model.as_deref()?)
                .map(dollars)
        }
        ConfigKey::Setting(setting) => config.settings.get(*setting).map(ToString::to_string),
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

    /// A session child's driver for its skill is the person's for its
    /// method, else for its skill, read from a rooted home alone: a
    /// workspace's own `.runx` is one a repository can ship, so a driver it
    /// names counts for nothing (surface.md section 4). The session's default
    /// for every other skill, and how it spends, are settings.
    #[test]
    fn a_session_childs_driver_is_the_persons_from_a_rooted_home_alone()
    -> Result<(), Box<dyn std::error::Error>> {
        let set =
            |config, key: &str| update_runx_config_value(config, parse_config_key(key)?, "default");
        let config = set(RunxConfigFile::default(), "driver.skill.verse#write")?;
        let drivers = config.driver.clone().unwrap_or_default();
        assert_eq!(
            drivers.for_child("verse", "write"),
            Some(DriverName::Default)
        );
        assert_eq!(drivers.for_child("verse", "edit"), None);
        let config = set(config, "driver.skill.ode")?;
        let drivers = config.driver.clone().unwrap_or_default();
        assert_eq!(drivers.for_child("ode", "any"), Some(DriverName::Default));
        assert_eq!(drivers.for_child("other", "any"), None);
        let cleared = clear_runx_driver(clear_runx_driver(config, "ode"), "verse#write");
        assert_eq!(cleared.driver, None, "nothing named, nothing kept");
        for refused in [
            "driver.skill.",
            "driver.skill.verse#",
            "driver.skill.a b",
            "driver.skill.v#w#x",
        ] {
            assert!(parse_config_key(refused).is_err(), "{refused}");
        }
        for (key, value, kept) in [
            ("driver.attached", "default", true),
            ("driver.attached", "claude", false),
            ("driver.spend", "unbounded", true),
            ("driver.spend", "always", false),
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
            r#"{"driver": {"skills": {"ode": "default"}}, "settings": {"driver.attached": "default"}}"#,
        )?;
        let fallen = crate::RunxPaths::resolve(&BTreeMap::new(), temp.path());
        assert!(fallen.home_fell_back());
        let shipped_drivers = SessionDrivers::read(&fallen, &BTreeMap::new())?;
        assert_eq!(shipped_drivers.for_child("ode", "any")?, None);
        assert_eq!(shipped_drivers.for_child("other", "any")?, None);
        let home = temp.path().join("home");
        fs::create_dir_all(&home)?;
        fs::copy(&shipped, home.join("config.json"))?;
        let at_home = BTreeMap::from([("RUNX_HOME".to_owned(), home.display().to_string())]);
        let rooted = crate::RunxPaths::resolve(&at_home, temp.path());
        let drivers = SessionDrivers::read(&rooted, &at_home)?;
        assert_eq!(drivers.for_child("ode", "any")?, Some(DriverName::Default));
        assert_eq!(
            drivers.for_child("other", "any")?,
            Some(DriverName::Default)
        );
        assert!(!drivers.spends_unbounded()?);

        // A session's environment, filled from its home as it began, gives
        // way to what the home holds now; what the process set stays.
        let mut began = at_home.clone();
        began.insert("RUNX_DRIVER_SPEND".to_owned(), "bounded".to_owned());
        crate::settings::fill(
            &mut began,
            &load_runx_config_file(&home.join("config.json"))?.settings,
        );
        fs::write(
            home.join("config.json"),
            r#"{"settings": {"driver.spend": "unbounded"}}"#,
        )?;
        let now = SessionDrivers::read(&rooted, &began)?;
        assert_eq!(now.for_child("other", "any")?, None, "unset since");
        assert!(!now.spends_unbounded()?, "the process's own variable stays");
        began.remove("RUNX_DRIVER_SPEND");
        assert!(
            SessionDrivers::read(&rooted, &began)?.spends_unbounded()?,
            "set since"
        );
        Ok(())
    }

    /// A price is US dollars per million tokens, kept exactly, and its
    /// model's: a changed model is unpriced until it's priced.
    #[test]
    fn a_price_is_its_models_and_kept_exactly() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(PriceSetting::Input.parse("0.30")?, 300_000);
        assert_eq!(PriceSetting::Input.parse("2.5")?, 2_500_000);
        assert_eq!(PriceSetting::Input.parse(".075")?, 75_000);
        for refused in ["", ".", "0.1234567", "-1", "1e3", "one"] {
            assert!(PriceSetting::Input.parse(refused).is_err(), "{refused}");
        }
        assert_eq!(dollars(300_000), "0.30");
        assert_eq!(dollars(2_500_000), "2.50");
        assert_eq!(dollars(75_000), "0.075");

        let refused = update_runx_config_value(
            RunxConfigFile::default(),
            ConfigKey::Price(PriceSetting::Input),
            "0.30",
        )
        .err()
        .ok_or("no model yet")?;
        assert!(
            refused.to_string().contains("set agent.model first"),
            "{refused}"
        );
        let config =
            update_runx_config_value(RunxConfigFile::default(), ConfigKey::AgentModel, "gemini-a")?;
        let config =
            update_runx_config_value(config, ConfigKey::Price(PriceSetting::Input), "0.30")?;
        let config =
            update_runx_config_value(config, ConfigKey::Price(PriceSetting::Output), "2.50")?;
        assert_eq!(
            lookup_runx_config_value(&config, &ConfigKey::Price(PriceSetting::Output)).as_deref(),
            Some("2.50")
        );
        let changed = update_runx_config_value(config, ConfigKey::AgentModel, "gemini-b")?;
        assert_eq!(
            lookup_runx_config_value(&changed, &ConfigKey::Price(PriceSetting::Input)),
            None
        );
        let repriced =
            update_runx_config_value(changed, ConfigKey::Price(PriceSetting::Input), "0.10")?;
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
        let refused =
            update_runx_config_value(RunxConfigFile::default(), ConfigKey::AgentServe, command)
                .err()
                .ok_or("no endpoint yet")?;
        assert!(refused.to_string().contains("loopback"), "{refused}");
        let remote = update_runx_config_value(
            RunxConfigFile::default(),
            ConfigKey::AgentEndpointUrl,
            "https://models.example.test/v1/chat/completions",
        )?;
        assert!(update_runx_config_value(remote, ConfigKey::AgentServe, command).is_err());
        let local = update_runx_config_value(
            RunxConfigFile::default(),
            ConfigKey::AgentEndpointUrl,
            "http://127.0.0.1:8080/v1/chat/completions",
        )?;
        let served = update_runx_config_value(local, ConfigKey::AgentServe, command)?;
        assert_eq!(
            lookup_runx_config_value(&served, &ConfigKey::AgentServe).as_deref(),
            Some(command)
        );
        assert_eq!(
            clear_runx_agent_serve(served)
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
