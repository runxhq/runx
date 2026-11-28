//! The operator's settings for this machine: how much one piece of work may
//! take when it says nothing itself, and how the runs here go. Each is a key
//! `runx config set` writes to the home's config, the variable that
//! overrides it, named for its key (`max.concurrency` is
//! `RUNX_MAX_CONCURRENCY`), and the value runx takes when neither sets it.
//!
//! Only the operator sets one. The variable comes from the process
//! environment alone, since a workspace's `.env` sets no runx variable, and
//! the key from a home of the person's own, never one that fell back to the
//! workspace, which a repository can ship. A workspace's environment is
//! filled with its home's settings as it's loaded, so every read is of that
//! one snapshot.

use std::collections::BTreeMap;
use std::fmt;
use std::num::NonZeroU32;
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

/// Marks an environment as holding its home's settings, naming those it was
/// filled with from the config, comma-separated, so `runx config` can say
/// where each value came from. Set however few it filled, so a run's later
/// loads of the environment never read the config again; recomputed when a
/// workspace is loaded.
pub(crate) const RUNX_CONFIG_FILLED_ENV: &str = "RUNX_CONFIG_FILLED";

/// A size, set in MiB and read in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Size {
    /// `max.web_read_mb`: the most of one page the web driver reads.
    WebRead,
    /// `max.edit_mb`: the most of one file `fs.edit` holds, since an edit
    /// rewrites its file whole.
    Edit,
    /// `max.process_output_mb`: the most of each output stream runx keeps
    /// of a process, where its tool declares no `output_mb`. The whole stream
    /// is still read and digested.
    ProcessOutput,
    /// `max.http_response_mb`: the most of one response body runx reads
    /// whole, from a connector's provider, a registry or an MCP server.
    HttpResponse,
    /// `max.js_heap_mb`: the heap a JavaScript worker invocation holds where
    /// its tool or step declares no `memory_mb`.
    JsHeap,
    /// `max.js_stack_mb`: the stack it runs on where its tool or step
    /// declares no `stack_mb`, which sets how deep its calls may go.
    JsStack,
    /// `max.js_input_mb`: the most of its source, its inputs and its output
    /// one invocation holds, and of a value `ctx.read` reads.
    JsInput,
}

impl Size {
    pub const ALL: [Self; 7] = [
        Self::WebRead,
        Self::Edit,
        Self::ProcessOutput,
        Self::HttpResponse,
        Self::JsHeap,
        Self::JsStack,
        Self::JsInput,
    ];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::WebRead => "max.web_read_mb",
            Self::Edit => "max.edit_mb",
            Self::ProcessOutput => "max.process_output_mb",
            Self::HttpResponse => "max.http_response_mb",
            Self::JsHeap => "max.js_heap_mb",
            Self::JsStack => "max.js_stack_mb",
            Self::JsInput => "max.js_input_mb",
        }
    }

    const fn default_mib(self) -> u64 {
        match self {
            Self::WebRead => 64,
            Self::Edit | Self::ProcessOutput => 8,
            Self::HttpResponse => 32,
            Self::JsHeap => mib(runx_contracts::javascript_worker::DEFAULT_HEAP_BYTES),
            Self::JsStack => mib(runx_contracts::javascript_worker::DEFAULT_STACK_BYTES as u64),
            Self::JsInput => mib(runx_contracts::javascript_worker::DEFAULT_IO_BYTES as u64),
        }
    }

    /// The least it may be set to: what a worker needs to start, for its
    /// heap, else 1 MiB.
    const fn least_mib(self) -> u64 {
        match self {
            Self::JsHeap => mib(runx_contracts::javascript_worker::MIN_HEAP_BYTES),
            _ => 1,
        }
    }

    /// Its default, in bytes.
    #[must_use]
    pub fn default_bytes(self) -> usize {
        mib_to_bytes(self.default_mib()).unwrap_or(usize::MAX)
    }

    /// Its value in bytes.
    ///
    /// # Errors
    ///
    /// Returns why its variable doesn't read as a size.
    pub fn bytes(self, env: &BTreeMap<String, String>) -> Result<usize, SettingError> {
        let mib = Setting::Size(self)
            .read(env)?
            .map_or(self.default_mib(), |value| value.number());
        Ok(mib_to_bytes(mib).unwrap_or(usize::MAX))
    }
}

/// A count of at least one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Count {
    /// `max.concurrency`: the most calls a run's tree has executing at once,
    /// where its authority states no fewer.
    Concurrency,
    /// `max.active_runs`: the most runs the always-on runx has going at once.
    ActiveRuns,
    /// `max.script_calls`: the calls a script a turn runs may make, since no
    /// step states its `max_calls`.
    ScriptCalls,
    /// `max.held_models`: the most models of history a process holds for
    /// each store and kind of model, the least recently read let go first.
    HeldModels,
    /// `max.history_kept`: the most entries of each kind a loop's history
    /// keeps, its latest; an older one is read from its record when a view
    /// asks for it.
    HistoryKept,
}

impl Count {
    pub const ALL: [Self; 5] = [
        Self::Concurrency,
        Self::ActiveRuns,
        Self::ScriptCalls,
        Self::HeldModels,
        Self::HistoryKept,
    ];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Concurrency => "max.concurrency",
            Self::ActiveRuns => "max.active_runs",
            Self::ScriptCalls => "max.script_calls",
            Self::HeldModels => "max.held_models",
            Self::HistoryKept => "max.history_kept",
        }
    }

    /// The count runx takes when nothing sets it.
    #[must_use]
    pub fn default_count(self) -> NonZeroU32 {
        let count = match self {
            Self::Concurrency => 16,
            Self::ActiveRuns => 4,
            Self::ScriptCalls => 10_000,
            Self::HeldModels => 4_096,
            Self::HistoryKept => 1_000,
        };
        NonZeroU32::new(count).unwrap_or(NonZeroU32::MIN)
    }

    /// Its value.
    ///
    /// # Errors
    ///
    /// Returns why its variable doesn't read as a count.
    pub fn read(self, env: &BTreeMap<String, String>) -> Result<NonZeroU32, SettingError> {
        Ok(Setting::Count(self)
            .read(env)?
            .and_then(|value| u32::try_from(value.number()).ok())
            .and_then(NonZeroU32::new)
            .unwrap_or_else(|| self.default_count()))
    }
}

/// A whole number from its least: how a driven turn holds up against its
/// model (contracts/driver.md), and a run's receipt budget. Where it has no
/// default, there's no limit unless the operator sets one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Number {
    /// `agent.retries`: how many more times a request the provider may
    /// answer later is asked again.
    Retries,
    /// `agent.output_tokens`: the first ask's output cap.
    OutputTokens,
    /// `agent.max_output_tokens`: the most a reply cut at its cap is given
    /// when it's asked again, and never less than `agent.output_tokens`.
    MaxOutputTokens,
    /// `agent.request_timeout_seconds`: one model request's deadline, when
    /// the operator wants one.
    RequestTimeoutSeconds,
    /// `agent.rounds`: the rounds a driven turn may have when its run names
    /// none.
    Rounds,
    /// `agent.context_tokens`: the tokens a request may take, where the
    /// model's server doesn't say.
    ContextTokens,
    /// `max.receipts`: the most receipts one run's tree may seal, when the
    /// operator holds runs to some.
    Receipts,
}

impl Number {
    pub const ALL: [Self; 7] = [
        Self::Retries,
        Self::OutputTokens,
        Self::MaxOutputTokens,
        Self::RequestTimeoutSeconds,
        Self::Rounds,
        Self::ContextTokens,
        Self::Receipts,
    ];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Retries => "agent.retries",
            Self::OutputTokens => "agent.output_tokens",
            Self::MaxOutputTokens => "agent.max_output_tokens",
            Self::RequestTimeoutSeconds => "agent.request_timeout_seconds",
            Self::Rounds => "agent.rounds",
            Self::ContextTokens => "agent.context_tokens",
            Self::Receipts => "max.receipts",
        }
    }

    const fn least(self) -> u32 {
        match self {
            Self::Retries => 0,
            Self::OutputTokens | Self::MaxOutputTokens => 256,
            Self::RequestTimeoutSeconds | Self::Rounds | Self::Receipts => 1,
            Self::ContextTokens => 1024,
        }
    }

    /// The number runx takes when nothing sets it, if any.
    #[must_use]
    pub const fn default_number(self) -> Option<u32> {
        match self {
            Self::Retries => Some(4),
            Self::OutputTokens => Some(8192),
            Self::MaxOutputTokens => Some(32_768),
            Self::RequestTimeoutSeconds | Self::Rounds | Self::ContextTokens | Self::Receipts => {
                None
            }
        }
    }

    /// What its variable sets in `env`, if anything.
    ///
    /// # Errors
    ///
    /// Returns why its variable doesn't read as its number.
    pub fn stated(self, env: &BTreeMap<String, String>) -> Result<Option<u32>, SettingError> {
        Ok(Setting::Number(self)
            .read(env)?
            .and_then(|value| u32::try_from(value.number()).ok()))
    }

    /// Its value: what its variable sets, else its default, if it has one.
    ///
    /// # Errors
    ///
    /// Returns why its variable doesn't read as its number.
    pub fn read(self, env: &BTreeMap<String, String>) -> Result<Option<u32>, SettingError> {
        Ok(self.stated(env)?.or(self.default_number()))
    }
}

/// A wait, set in whole seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Wait {
    /// `purchase.wait_seconds`: how long a call waits on the seller's run
    /// before it holds as pending, which a resume reads again.
    Purchase,
}

impl Wait {
    pub const ALL: [Self; 1] = [Self::Purchase];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Purchase => "purchase.wait_seconds",
        }
    }

    const fn default_seconds(self) -> u64 {
        match self {
            Self::Purchase => 600,
        }
    }

    /// Its value.
    ///
    /// # Errors
    ///
    /// Returns why its variable doesn't read as a wait.
    pub fn duration(self, env: &BTreeMap<String, String>) -> Result<Duration, SettingError> {
        Ok(Duration::from_secs(
            Setting::Wait(self)
                .read(env)?
                .map_or(self.default_seconds(), |value| value.number()),
        ))
    }
}

/// One of a setting's named choices.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Choice {
    /// `profile.sharing`: who a project file may be sent to, the configured
    /// model (`configured_model`) or no one past this machine (`local_only`).
    ProfileSharing,
    /// `driver.attached`: who works the turns of an attached session's
    /// child where the person named no driver for its skill (surface.md
    /// section 5): nobody (`none`), so its call ends saying so, or runx's
    /// own driver (`default`), on the model `agent.*` sets up.
    DriverAttached,
    /// `driver.spend`: how runx's driver spends working an attached
    /// session's children on a model that charges: within a money limit the
    /// session states (`bounded`), or with none where it states none
    /// (`unbounded`), as the person may say (D33).
    DriverSpend,
    /// `browser.network`: what a browser binding's pages may send. As a
    /// person's browser does (`open`), or, `held`, as such until the agent
    /// first clicks, fills or selects on a page, and from then each request
    /// that would change something waits for its approved release.
    BrowserNetwork,
}

impl Choice {
    pub const ALL: [Self; 4] = [
        Self::ProfileSharing,
        Self::DriverAttached,
        Self::DriverSpend,
        Self::BrowserNetwork,
    ];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::ProfileSharing => "profile.sharing",
            Self::DriverAttached => "driver.attached",
            Self::DriverSpend => "driver.spend",
            Self::BrowserNetwork => "browser.network",
        }
    }

    /// Its choices, the default first.
    const fn choices(self) -> &'static [&'static str] {
        match self {
            Self::ProfileSharing => &["configured_model", "local_only"],
            Self::DriverAttached => &["none", "default"],
            Self::DriverSpend => &["bounded", "unbounded"],
            Self::BrowserNetwork => &["open", "held"],
        }
    }

    /// Its value, one of its choices.
    ///
    /// # Errors
    ///
    /// Returns why its variable names none of them.
    pub fn read(self, env: &BTreeMap<String, String>) -> Result<&'static str, SettingError> {
        let read = Setting::Choice(self).read(env)?;
        let named = read.as_ref().map(SettingValue::text);
        Ok(self
            .choices()
            .iter()
            .copied()
            .find(|choice| Some(*choice) == named)
            .unwrap_or(self.choices()[0]))
    }
}

/// One of the operator's settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Setting {
    Size(Size),
    Count(Count),
    Number(Number),
    Wait(Wait),
    Choice(Choice),
}

impl Setting {
    /// Every setting, in the order `runx config list` shows them.
    pub fn all() -> impl Iterator<Item = Self> {
        Number::ALL
            .into_iter()
            .map(Self::Number)
            .chain(Count::ALL.into_iter().map(Self::Count))
            .chain(Size::ALL.into_iter().map(Self::Size))
            .chain(Wait::ALL.into_iter().map(Self::Wait))
            .chain(Choice::ALL.into_iter().map(Self::Choice))
    }

    /// The setting `key` names.
    #[must_use]
    pub fn named(key: &str) -> Option<Self> {
        Self::all().find(|setting| setting.key() == key)
    }

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Size(size) => size.key(),
            Self::Count(count) => count.key(),
            Self::Number(number) => number.key(),
            Self::Wait(wait) => wait.key(),
            Self::Choice(choice) => choice.key(),
        }
    }

    /// The variable that overrides it: `RUNX_`, then its key in capitals
    /// with its dot an underscore, as `each_setting_is_named_for_its_key`
    /// holds every row to. Written out, so a read allocates nothing.
    #[must_use]
    pub const fn variable(self) -> &'static str {
        match self {
            Self::Size(Size::WebRead) => "RUNX_MAX_WEB_READ_MB",
            Self::Size(Size::Edit) => "RUNX_MAX_EDIT_MB",
            Self::Size(Size::ProcessOutput) => "RUNX_MAX_PROCESS_OUTPUT_MB",
            Self::Size(Size::HttpResponse) => "RUNX_MAX_HTTP_RESPONSE_MB",
            Self::Size(Size::JsHeap) => "RUNX_MAX_JS_HEAP_MB",
            Self::Size(Size::JsStack) => "RUNX_MAX_JS_STACK_MB",
            Self::Size(Size::JsInput) => "RUNX_MAX_JS_INPUT_MB",
            Self::Count(Count::Concurrency) => "RUNX_MAX_CONCURRENCY",
            Self::Count(Count::ActiveRuns) => "RUNX_MAX_ACTIVE_RUNS",
            Self::Count(Count::ScriptCalls) => "RUNX_MAX_SCRIPT_CALLS",
            Self::Count(Count::HeldModels) => "RUNX_MAX_HELD_MODELS",
            Self::Count(Count::HistoryKept) => "RUNX_MAX_HISTORY_KEPT",
            Self::Number(Number::Retries) => "RUNX_AGENT_RETRIES",
            Self::Number(Number::OutputTokens) => "RUNX_AGENT_OUTPUT_TOKENS",
            Self::Number(Number::MaxOutputTokens) => "RUNX_AGENT_MAX_OUTPUT_TOKENS",
            Self::Number(Number::RequestTimeoutSeconds) => "RUNX_AGENT_REQUEST_TIMEOUT_SECONDS",
            Self::Number(Number::Rounds) => "RUNX_AGENT_ROUNDS",
            Self::Number(Number::ContextTokens) => "RUNX_AGENT_CONTEXT_TOKENS",
            Self::Number(Number::Receipts) => "RUNX_MAX_RECEIPTS",
            Self::Wait(Wait::Purchase) => "RUNX_PURCHASE_WAIT_SECONDS",
            Self::Choice(Choice::ProfileSharing) => "RUNX_PROFILE_SHARING",
            Self::Choice(Choice::DriverAttached) => "RUNX_DRIVER_ATTACHED",
            Self::Choice(Choice::DriverSpend) => "RUNX_DRIVER_SPEND",
            Self::Choice(Choice::BrowserNetwork) => "RUNX_BROWSER_NETWORK",
        }
    }

    /// The value runx takes when nothing sets it, if it takes one: a drive
    /// setting with none has no limit unless the operator sets one.
    #[must_use]
    pub fn default_value(self) -> Option<SettingValue> {
        match self {
            Self::Size(size) => Some(SettingValue::Number(size.default_mib())),
            Self::Count(count) => {
                Some(SettingValue::Number(u64::from(count.default_count().get())))
            }
            Self::Number(number) => number
                .default_number()
                .map(|number| SettingValue::Number(u64::from(number))),
            Self::Wait(wait) => Some(SettingValue::Number(wait.default_seconds())),
            Self::Choice(choice) => Some(SettingValue::Choice(choice.choices()[0].to_owned())),
        }
    }

    /// What its value is, in words.
    fn expected(self) -> String {
        match self {
            Self::Size(size) => format!("a whole number of MiB, at least {}", size.least_mib()),
            Self::Count(_) => "a whole number of at least 1".to_owned(),
            Self::Number(number) => format!("a whole number of at least {}", number.least()),
            Self::Wait(_) => "a whole number of seconds".to_owned(),
            Self::Choice(choice) => format!("one of {}", choice.choices().join(" or ")),
        }
    }

    /// `text` as its value.
    ///
    /// # Errors
    ///
    /// Returns why `text`, which `named` gave, isn't one, in `named`'s words.
    fn parse_as(self, named: &str, text: &str) -> Result<SettingValue, SettingError> {
        let refused = || SettingError {
            named: named.to_owned(),
            expected: self.expected(),
            value: text.to_owned(),
        };
        let number = || {
            (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| text.parse::<u64>().ok())
                .flatten()
        };
        let value = match self {
            Self::Size(size) => {
                number().filter(|mib| *mib >= size.least_mib() && mib_to_bytes(*mib).is_some())
            }
            Self::Count(_) => number().filter(|count| (1..=u64::from(u32::MAX)).contains(count)),
            Self::Number(row) => number()
                .filter(|value| (u64::from(row.least())..=u64::from(u32::MAX)).contains(value)),
            Self::Wait(_) => number(),
            Self::Choice(choice) => {
                return choice
                    .choices()
                    .contains(&text)
                    .then(|| SettingValue::Choice(text.to_owned()))
                    .ok_or_else(refused);
            }
        };
        value.map(SettingValue::Number).ok_or_else(refused)
    }

    /// `text`, as `runx config set` is given it, as its value.
    ///
    /// # Errors
    ///
    /// Returns why `text` isn't one.
    pub fn parse(self, text: &str) -> Result<SettingValue, SettingError> {
        self.parse_as(self.key(), text.trim())
    }

    /// What its variable sets in `env`, if anything.
    fn read(self, env: &BTreeMap<String, String>) -> Result<Option<SettingValue>, SettingError> {
        let variable = self.variable();
        env.get(variable)
            .map(|text| self.parse_as(variable, text))
            .transpose()
    }
}

impl Serialize for Setting {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.key())
    }
}

impl<'de> Deserialize<'de> for Setting {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let key = String::deserialize(deserializer)?;
        Self::named(&key).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "{key} is no runx setting; runx config list names them"
            ))
        })
    }
}

/// A setting's value: a number in its unit (MiB, a count, seconds), or one
/// of its choices.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SettingValue {
    Number(u64),
    Choice(String),
}

impl SettingValue {
    fn number(&self) -> u64 {
        match self {
            Self::Number(number) => *number,
            Self::Choice(_) => 0,
        }
    }

    fn text(&self) -> &str {
        match self {
            Self::Number(_) => "",
            Self::Choice(choice) => choice,
        }
    }
}

impl fmt::Display for SettingValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(number) => write!(formatter, "{number}"),
            Self::Choice(choice) => formatter.write_str(choice),
        }
    }
}

/// The settings a home's config sets, each held to its own kind of value
/// when the config is read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings(BTreeMap<Setting, SettingValue>);

impl Settings {
    #[must_use]
    pub fn get(&self, setting: Setting) -> Option<&SettingValue> {
        self.0.get(&setting)
    }

    pub fn set(&mut self, setting: Setting, value: SettingValue) {
        self.0.insert(setting, value);
    }

    pub fn remove(&mut self, setting: Setting) {
        self.0.remove(&setting);
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Serialize for Settings {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Settings {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        BTreeMap::<Setting, SettingValue>::deserialize(deserializer)?
            .into_iter()
            .map(|(setting, value)| {
                setting
                    .parse_as(setting.key(), &value.to_string())
                    .map(|value| (setting, value))
                    .map_err(serde::de::Error::custom)
            })
            .collect::<Result<_, _>>()
            .map(Self)
    }
}

/// Where a setting's value came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingSource {
    /// Nothing set it.
    Default,
    /// The home's config.
    Config,
    /// Its variable, in the process environment.
    Environment,
}

/// A setting as a run here reads it: its value, and where that came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EffectiveSetting {
    pub key: &'static str,
    pub variable: &'static str,
    /// None for a drive setting nothing set that has no default: no limit.
    pub value: Option<String>,
    pub source: SettingSource,
    /// Why a run here refuses the value, when it does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
}

/// Every setting as a run in the workspace whose environment is `env` reads
/// it.
#[must_use]
pub fn effective(env: &BTreeMap<String, String>) -> Vec<EffectiveSetting> {
    let filled = filled_names(env);
    Setting::all()
        .map(|setting| {
            let variable = setting.variable();
            let (value, source) = match env.get(variable) {
                Some(value) if filled.contains(&variable) => {
                    (Some(value.clone()), SettingSource::Config)
                }
                Some(value) => (Some(value.clone()), SettingSource::Environment),
                None => (
                    setting.default_value().map(|value| value.to_string()),
                    SettingSource::Default,
                ),
            };
            EffectiveSetting {
                key: setting.key(),
                refused: setting.read(env).err().map(|error| error.to_string()),
                variable,
                value,
                source,
            }
        })
        .collect()
}

/// Whether every setting's variable in `env` reads as its kind of value, so
/// a run refuses one that doesn't before it starts, never partway through.
///
/// # Errors
///
/// Returns why the first that doesn't read is refused.
pub(crate) fn check(env: &BTreeMap<String, String>) -> Result<(), SettingError> {
    Setting::all().try_for_each(|setting| setting.read(env).map(drop))
}

fn filled_names(env: &BTreeMap<String, String>) -> Vec<&str> {
    env.get(RUNX_CONFIG_FILLED_ENV)
        .map(|names| names.split(',').filter(|name| !name.is_empty()).collect())
        .unwrap_or_default()
}

/// Whether `env` already holds its home's settings.
pub(crate) fn filled(env: &BTreeMap<String, String>) -> bool {
    env.contains_key(RUNX_CONFIG_FILLED_ENV)
}

/// `env` with its home's settings as `settings` holds them now: what the
/// process set stays, and what the home set when `env` was filled gives way
/// to what it sets now, or to runx's default where it sets nothing now.
pub(crate) fn refilled(
    env: &BTreeMap<String, String>,
    settings: &Settings,
) -> BTreeMap<String, String> {
    let mut fresh = env.clone();
    for name in filled_names(env) {
        fresh.remove(name);
    }
    fresh.remove(RUNX_CONFIG_FILLED_ENV);
    fill(&mut fresh, settings);
    fresh
}

/// Fill `env` with each setting `settings` sets that `env`'s variables
/// don't, and mark it as holding them.
pub(crate) fn fill(env: &mut BTreeMap<String, String>, settings: &Settings) {
    let mut names = filled_names(env)
        .into_iter()
        .map(str::to_owned)
        .collect::<std::collections::BTreeSet<_>>();
    for (setting, value) in &settings.0 {
        let variable = setting.variable();
        if !env.contains_key(variable) {
            env.insert(variable.to_owned(), value.to_string());
            names.insert(variable.to_owned());
        }
    }
    env.insert(
        RUNX_CONFIG_FILLED_ENV.to_owned(),
        names.into_iter().collect::<Vec<_>>().join(","),
    );
}

/// Why a setting's value was refused, naming where it was given.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("{named} must be {expected}, not {value:?}")]
pub struct SettingError {
    /// The setting's variable, or its key.
    pub named: String,
    pub expected: String,
    pub value: String,
}

/// `bytes` in whole MiB.
const fn mib(bytes: u64) -> u64 {
    bytes / (1024 * 1024)
}

fn mib_to_bytes(mib: u64) -> Option<usize> {
    mib.checked_mul(1024 * 1024)
        .and_then(|bytes| usize::try_from(bytes).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    /// Each setting's variable is named for its key, and its key names it
    /// again, so the table can't name one variable for two settings.
    #[test]
    fn each_setting_is_named_for_its_key() {
        let mut variables = std::collections::BTreeSet::new();
        for setting in Setting::all() {
            assert_eq!(Setting::named(setting.key()), Some(setting));
            assert!(variables.insert(setting.variable()), "{}", setting.key());
            assert_eq!(
                setting.variable(),
                format!(
                    "RUNX_{}",
                    setting.key().to_ascii_uppercase().replace('.', "_")
                ),
                "{}'s variable is named for its key",
                setting.key()
            );
            if let Some(default) = setting.default_value() {
                assert!(
                    setting.parse(&default.to_string()).is_ok(),
                    "{}'s default reads as its value",
                    setting.key()
                );
            }
        }
        assert_eq!(
            Setting::Count(Count::Concurrency).variable(),
            "RUNX_MAX_CONCURRENCY"
        );
        assert_eq!(
            Setting::Wait(Wait::Purchase).variable(),
            "RUNX_PURCHASE_WAIT_SECONDS"
        );
    }

    /// A variable is read as its setting's kind of value, and one that
    /// isn't one is refused in its own name, never read as the default.
    #[test]
    fn a_variable_reads_as_its_kind_or_is_refused_by_name() {
        assert_eq!(
            Count::Concurrency.read(&env(&[])).map(NonZeroU32::get),
            Ok(16)
        );
        assert_eq!(
            Count::Concurrency
                .read(&env(&[("RUNX_MAX_CONCURRENCY", "32")]))
                .map(NonZeroU32::get),
            Ok(32)
        );
        for refused in ["0", "x", "-1", "", "1.5", " 4", "4294967296"] {
            let refusal = Count::Concurrency
                .read(&env(&[("RUNX_MAX_CONCURRENCY", refused)]))
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default();
            assert!(
                refusal.starts_with("RUNX_MAX_CONCURRENCY must be"),
                "{refused:?}: {refusal}"
            );
        }
        assert_eq!(
            Size::WebRead.bytes(&env(&[("RUNX_MAX_WEB_READ_MB", "2")])),
            Ok(2 * 1024 * 1024)
        );
        assert!(
            Size::WebRead
                .bytes(&env(&[("RUNX_MAX_WEB_READ_MB", "0")]))
                .is_err()
        );
        assert_eq!(
            Wait::Purchase.duration(&env(&[("RUNX_PURCHASE_WAIT_SECONDS", "0")])),
            Ok(Duration::ZERO)
        );
        assert!(
            Wait::Purchase
                .duration(&env(&[("RUNX_PURCHASE_WAIT_SECONDS", "soon")]))
                .is_err()
        );
        assert_eq!(
            Choice::ProfileSharing.read(&env(&[])),
            Ok("configured_model")
        );
        assert_eq!(
            Choice::ProfileSharing.read(&env(&[("RUNX_PROFILE_SHARING", "local_only")])),
            Ok("local_only")
        );
        assert!(
            Choice::ProfileSharing
                .read(&env(&[("RUNX_PROFILE_SHARING", "everyone")]))
                .is_err()
        );
    }

    /// The config fills only what the environment doesn't set, and says
    /// which it filled, so each value's source is known.
    #[test]
    fn the_config_fills_what_the_environment_leaves_and_each_source_is_known()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut settings = Settings::default();
        settings.set(
            Setting::Count(Count::Concurrency),
            Setting::Count(Count::Concurrency).parse("8")?,
        );
        settings.set(
            Setting::Size(Size::WebRead),
            Setting::Size(Size::WebRead).parse(" 128 ")?,
        );
        let mut env = env(&[("RUNX_MAX_WEB_READ_MB", "16")]);
        fill(&mut env, &settings);
        assert_eq!(Count::Concurrency.read(&env).map(NonZeroU32::get), Ok(8));
        assert_eq!(Size::WebRead.bytes(&env), Ok(16 * 1024 * 1024));
        let sources = effective(&env)
            .into_iter()
            .map(|setting| (setting.key, (setting.value, setting.source)))
            .collect::<BTreeMap<_, _>>();
        let shown = |value: &str, source| Some((Some(value.to_owned()), source));
        assert_eq!(
            sources.get("max.concurrency").cloned(),
            shown("8", SettingSource::Config)
        );
        assert_eq!(
            sources.get("max.web_read_mb").cloned(),
            shown("16", SettingSource::Environment)
        );
        assert_eq!(
            sources.get("max.active_runs").cloned(),
            shown("4", SettingSource::Default)
        );
        // A drive setting nothing set that has no default has no limit.
        assert_eq!(
            sources.get("agent.rounds").cloned(),
            Some((None, SettingSource::Default))
        );
        Ok(())
    }

    /// A config holds each setting to its kind, and names none that isn't
    /// one.
    #[test]
    fn a_config_holds_each_setting_to_its_kind() {
        let read =
            |json: &str| serde_json::from_str::<Settings>(json).map_err(|error| error.to_string());
        assert!(read(r#"{"max.concurrency": 8, "profile.sharing": "local_only"}"#).is_ok());
        for (json, named) in [
            (r#"{"max.concurrency": 0}"#, "max.concurrency must be"),
            (
                r#"{"profile.sharing": "everyone"}"#,
                "profile.sharing must be",
            ),
            (
                r#"{"max.everything": 1}"#,
                "max.everything is no runx setting",
            ),
        ] {
            let refused = read(json).err().unwrap_or_default();
            assert!(refused.contains(named), "{json}: {refused}");
        }
    }
}
