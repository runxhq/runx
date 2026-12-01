// Module rationale: the native config command keeps parse,
// execute, render, and tests together for one audited CLI surface.
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::path::Path;

use crate::cli_args::{os_arg, split_flag};
use runx_runtime::settings::{EffectiveSetting, SettingSource};
use runx_runtime::{
    ConfigError, ConfigKey, EffectiveModel, EffectiveModelField, ModelReadiness, RunxConfigFile,
    RunxPaths, clear_runx_config_value, driver_skill_package, load_runx_config_file,
    lookup_runx_config_value, mask_runx_config_file, parse_config_key, update_runx_config_value,
    write_runx_config_file,
};
use serde::Serialize;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ConfigAction {
    Set,
    Get,
    List,
    Unset,
}

/// A config command. Config holds settings, never a secret: the model key
/// is a secret `runx secret` keeps, which `agent.secret` names.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfigPlan {
    pub action: ConfigAction,
    pub key: Option<String>,
    pub value: Option<String>,
    pub json: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub enum ConfigResult {
    Set {
        action: ConfigAction,
        key: String,
        value: Option<String>,
    },
    Get {
        action: ConfigAction,
        key: String,
        value: Option<String>,
    },
    /// A setting, as a run here reads it.
    Setting {
        action: ConfigAction,
        #[serde(flatten)]
        setting: EffectiveSetting,
    },
    /// A model's field, as a run here reads it.
    ModelField {
        action: ConfigAction,
        #[serde(flatten)]
        field: EffectiveModelField,
    },
    List {
        action: ConfigAction,
        values: Box<RunxConfigFile>,
        /// Every model as a run here reads it: each field and where it came
        /// from, whether it makes a drive, and the skills worked on it.
        models: Vec<EffectiveModel>,
        /// Every setting as a run here reads it, and where its value came
        /// from.
        settings: Vec<EffectiveSetting>,
    },
    Unset {
        action: ConfigAction,
        key: String,
        value: Option<String>,
    },
}

#[derive(Debug)]
pub enum ConfigCliError {
    InvalidArgs(String),
    Config(ConfigError),
    Serialize(serde_json::Error),
}

impl fmt::Display for ConfigCliError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidArgs(message) => formatter.write_str(message),
            Self::Config(error) => write!(formatter, "{error}"),
            Self::Serialize(error) => write!(formatter, "failed to serialize config: {error}"),
        }
    }
}

impl std::error::Error for ConfigCliError {}

impl From<ConfigError> for ConfigCliError {
    fn from(error: ConfigError) -> Self {
        Self::Config(error)
    }
}

impl From<serde_json::Error> for ConfigCliError {
    fn from(error: serde_json::Error) -> Self {
        Self::Serialize(error)
    }
}

/// What a model key is set with now: it is a secret, which the model names.
const MODEL_KEY_IS_A_SECRET: &str = "the model key is a secret: set it with `runx secret set <name>`, then name it with `runx config set agent.secret <name>`, or `model.<name>.secret` for a named model";

// Function rationale: config set/get/list/unset share one small
// flag grammar and keeping it adjacent avoids divergent command parsing.
pub fn parse_config_plan(args: &[OsString]) -> Result<ConfigPlan, String> {
    let command = os_arg(args, 0, "config")?;
    if command != "config" {
        return Err("config parser requires the config command".to_owned());
    }

    let Some(subcommand) = args.get(1).and_then(|arg| arg.to_str()) else {
        return Err("runx config requires set, get, list, or unset".to_owned());
    };
    let action = match subcommand {
        "set" => ConfigAction::Set,
        "get" => ConfigAction::Get,
        "list" => ConfigAction::List,
        "unset" => ConfigAction::Unset,
        _ => return Err(format!("unknown config subcommand {subcommand}")),
    };

    let mut json = false;
    let mut positionals = Vec::new();
    for index in 2..args.len() {
        let token = os_arg(args, index, "config")?;
        if !token.starts_with('-') {
            positionals.push(token.to_owned());
            continue;
        }
        match split_flag(token) {
            ("--json" | "-j", None) => json = true,
            ("--json" | "-j", Some(_)) => return Err("--json does not take a value".to_owned()),
            (flag, _) => return Err(format!("unknown config flag {flag}")),
        }
    }

    let key = |key: &str| match normalize_config_key(key) {
        "agent.api_key" => Err(MODEL_KEY_IS_A_SECRET.to_owned()),
        key => Ok(key.to_owned()),
    };
    match action {
        ConfigAction::List => {
            if !positionals.is_empty() {
                return Err("runx config list does not accept extra arguments".to_owned());
            }
            Ok(ConfigPlan {
                action,
                key: None,
                value: None,
                json,
            })
        }
        ConfigAction::Get => {
            let [name] = positionals.as_slice() else {
                return Err("runx config get requires exactly one key".to_owned());
            };
            Ok(ConfigPlan {
                action,
                key: Some(key(name)?),
                value: None,
                json,
            })
        }
        ConfigAction::Unset => {
            let [name] = positionals.as_slice() else {
                return Err("runx config unset requires exactly one key".to_owned());
            };
            Ok(ConfigPlan {
                action,
                key: Some(key(name)?),
                value: None,
                json,
            })
        }
        ConfigAction::Set => {
            let [name, values @ ..] = positionals.as_slice() else {
                return Err("runx config set requires a key".to_owned());
            };
            if values.is_empty() {
                return Err("runx config set requires a value".to_owned());
            }
            Ok(ConfigPlan {
                action,
                key: Some(key(name)?),
                value: Some(values.join(" ")),
                json,
            })
        }
    }
}

fn normalize_config_key(key: &str) -> &str {
    match key {
        "provider" => "agent.provider",
        "dialect" => "agent.dialect",
        "model" => "agent.model",
        "secret" => "agent.secret",
        "endpoint-url" => "agent.endpoint_url",
        "serve" => "agent.serve",
        "auth-mode" => "agent.auth_mode",
        "thinking" => "agent.thinking",
        "api-key" | "agent-key" => "agent.api_key",
        _ => key,
    }
}

pub fn run_config_command(
    plan: &ConfigPlan,
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Result<String, ConfigCliError> {
    let result = execute_config_plan(plan, env, cwd)?;
    if plan.json {
        return Ok(format!(
            "{}\n",
            serde_json::to_string_pretty(&ConfigJsonResult {
                status: "success",
                config: &result,
            })?
        ));
    }
    Ok(render_config_result(&result))
}

fn execute_config_plan(
    plan: &ConfigPlan,
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Result<ConfigResult, ConfigCliError> {
    let config_path = RunxPaths::resolve(env, cwd).config_file();
    let config = load_runx_config_file(&config_path)?;
    if plan.key.as_deref() == Some("workspace.profile") {
        return workspace_profile(plan, env, cwd, &config_path, config);
    }

    match plan.action {
        ConfigAction::List => Ok(ConfigResult::List {
            action: ConfigAction::List,
            values: Box::new(mask_runx_config_file(&config)),
            models: runx_runtime::effective_models(env, cwd)?,
            settings: runx_runtime::settings::effective(env),
        }),
        ConfigAction::Get => {
            let key = skill_package_key(required_key(plan)?, env, cwd)?;
            let parsed_key = parse_config_key(&key)?;
            // A setting and a model's field read as a run here reads them,
            // wherever they were set.
            if let ConfigKey::Setting(setting) = parsed_key
                && let Some(effective) = runx_runtime::settings::effective(env)
                    .into_iter()
                    .find(|effective| effective.key == setting.key())
            {
                return Ok(ConfigResult::Setting {
                    action: ConfigAction::Get,
                    setting: effective,
                });
            }
            if let ConfigKey::Model { field: Some(_), .. } = parsed_key
                && let Some(field) = runx_runtime::effective_models(env, cwd)?
                    .into_iter()
                    .flat_map(|model| model.fields)
                    .find(|field| field.key == key)
            {
                return Ok(ConfigResult::ModelField {
                    action: ConfigAction::Get,
                    field,
                });
            }
            Ok(ConfigResult::Get {
                action: ConfigAction::Get,
                value: lookup_runx_config_value(&config, &parsed_key),
                key,
            })
        }
        ConfigAction::Set => {
            let key = skill_package_key(required_key(plan)?, env, cwd)?;
            let value = plan.value.as_deref().ok_or_else(|| {
                ConfigCliError::InvalidArgs("config value is required.".to_owned())
            })?;
            let parsed_key = parse_config_key(&key)?;
            let next = update_runx_config_value(config, parsed_key.clone(), value)?;
            write_runx_config_file(&config_path, &next)?;
            Ok(ConfigResult::Set {
                action: ConfigAction::Set,
                value: lookup_runx_config_value(&next, &parsed_key),
                key,
            })
        }
        ConfigAction::Unset => {
            let key = skill_package_key(required_key(plan)?, env, cwd)?;
            let next = clear_runx_config_value(config, &parse_config_key(&key)?)?;
            write_runx_config_file(&config_path, &next)?;
            Ok(ConfigResult::Unset {
                action: ConfigAction::Unset,
                key,
                value: None,
            })
        }
    }
}

/// `key`, with a skill's own name in a `driver.skill` key put as the
/// package it names, where exactly one skill runx bundles or the workspace
/// holds has that name; refused where none does, or several, naming them.
fn skill_package_key(
    key: &str,
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Result<String, ConfigCliError> {
    let Some(skill) = key.strip_prefix("driver.skill.") else {
        return Ok(key.to_owned());
    };
    if driver_skill_package(skill).is_some() {
        return Ok(key.to_owned());
    }
    let (name, method) = match skill.split_once('#') {
        Some((name, method)) => (name, Some(method)),
        None => (skill, None),
    };
    let mut admitted = env.clone();
    admitted.insert("RUNX_CWD".to_owned(), cwd.to_string_lossy().into_owned());
    let workspace = runx_runtime::WorkspaceEnv::from_admitted(admitted)
        .map_err(|error| ConfigCliError::InvalidArgs(error.to_string()))?;
    let id = crate::workspace::id(&workspace).map_err(ConfigCliError::InvalidArgs)?;
    let id = runx_contracts::schema::NonEmptyString::new(id)
        .ok_or_else(|| ConfigCliError::InvalidArgs("the workspace has no id".to_owned()))?;
    let packages =
        runx_runtime::packages_named(env, cwd, &id, name).map_err(ConfigCliError::InvalidArgs)?;
    let package = match packages.as_slice() {
        [package] => package,
        [] => {
            return Err(ConfigCliError::InvalidArgs(format!(
                "no skill here is named {name}: name its package, as driver.skill.<publisher>/<name> or driver.skill.project:<name>"
            )));
        }
        several => {
            return Err(ConfigCliError::InvalidArgs(format!(
                "{} skills here are named {name}, {}: name the one you mean by its package, as driver.skill.<package>",
                several.len(),
                several.join(" and ")
            )));
        }
    };
    Ok(match method {
        Some(method) => format!("driver.skill.{package}#{method}"),
        None => format!("driver.skill.{package}"),
    })
}

/// Read or explicitly replace this workspace's profile in the private config.
fn workspace_profile(
    plan: &ConfigPlan,
    env: &BTreeMap<String, String>,
    cwd: &Path,
    path: &Path,
    mut config: RunxConfigFile,
) -> Result<ConfigResult, ConfigCliError> {
    let mut admitted = env.clone();
    admitted.insert("RUNX_CWD".to_owned(), cwd.to_string_lossy().into_owned());
    let workspace = runx_runtime::WorkspaceEnv::from_admitted(admitted)
        .map_err(|error| ConfigCliError::InvalidArgs(error.to_string()))?;
    let id = crate::workspace::id(&workspace).map_err(ConfigCliError::InvalidArgs)?;
    let key = "workspace.profile".to_owned();
    match plan.action {
        ConfigAction::Set => {
            let text = plan.value.as_deref().unwrap_or_default();
            if text.len() > 8_192 {
                return Err(ConfigCliError::InvalidArgs(
                    "workspace.profile takes at most 8,192 bytes".into(),
                ));
            }
            let profile: runx_contracts::views::WorkspaceProfile = serde_json::from_str(text)
                .map_err(|_| {
                    ConfigCliError::InvalidArgs(
                        "workspace.profile needs a JSON object with person or company fields"
                            .into(),
                    )
                })?;
            config.workspace_profiles.insert(id, profile);
            write_runx_config_file(path, &config)?;
            Ok(ConfigResult::Set {
                action: plan.action,
                key,
                value: None,
            })
        }
        ConfigAction::Get => {
            let value = config
                .workspace_profiles
                .get(&id)
                .map(serde_json::to_string)
                .transpose()?;
            Ok(ConfigResult::Get {
                action: plan.action,
                key,
                value,
            })
        }
        ConfigAction::Unset => {
            config.workspace_profiles.remove(&id);
            write_runx_config_file(path, &config)?;
            Ok(ConfigResult::Unset {
                action: plan.action,
                key,
                value: None,
            })
        }
        ConfigAction::List => Err(ConfigCliError::InvalidArgs(
            "use config get workspace.profile".into(),
        )),
    }
}

fn required_key(plan: &ConfigPlan) -> Result<&str, ConfigCliError> {
    plan.key
        .as_deref()
        .ok_or_else(|| ConfigCliError::InvalidArgs("config key is required.".to_owned()))
}

fn render_config_result(result: &ConfigResult) -> String {
    match result {
        ConfigResult::List {
            values,
            models,
            settings,
            ..
        } => {
            let entries = models
                .iter()
                .flat_map(modelled)
                .chain(flatten_config(values))
                .chain(
                    settings
                        .iter()
                        .map(|setting| (setting.key.to_owned(), sourced(setting))),
                )
                .collect::<Vec<_>>();
            let rows = entries
                .iter()
                .map(|(key, value)| (key.as_str(), Some(value.as_str())))
                .collect::<Vec<_>>();
            render_key_value("config", "success", &rows)
        }
        ConfigResult::Setting { setting, .. } => render_key_value(
            "config",
            "success",
            &[(setting.key, Some(sourced(setting).as_str()))],
        ),
        ConfigResult::ModelField { field, .. } => render_key_value(
            "config",
            "success",
            &[(field.key.as_str(), field_sourced(field).as_deref())],
        ),
        ConfigResult::Get { key, value, .. }
        | ConfigResult::Set { key, value, .. }
        | ConfigResult::Unset { key, value, .. } => {
            render_key_value("config", "success", &[(key.as_str(), value.as_deref())])
        }
    }
}

/// A model as rows: whether it makes a drive and the skills worked on it,
/// then each field set, with where it came from.
fn modelled(model: &EffectiveModel) -> Vec<(String, String)> {
    let name = match &model.name {
        runx_runtime::ModelName::Default => "agent".to_owned(),
        named => format!("model.{named}"),
    };
    let readiness = match &model.readiness {
        ModelReadiness::Ready => "ready".to_owned(),
        ModelReadiness::NotSetUp => "not set up".to_owned(),
        ModelReadiness::Refused { why } => format!("refused: {why}"),
    };
    let state = if model.skills.is_empty() {
        readiness
    } else {
        format!("{readiness}, working {}", model.skills.join(", "))
    };
    std::iter::once((name, state))
        .chain(
            model
                .fields
                .iter()
                .filter_map(|field| field_sourced(field).map(|value| (field.key.clone(), value))),
        )
        .collect()
}

/// A model's field's value and where it came from: its variable, the
/// config, or the provider's own profile. None when nothing sets it.
fn field_sourced(field: &EffectiveModelField) -> Option<String> {
    let value = field.value.as_deref()?;
    Some(match field.source {
        SettingSource::Default => format!("{value}  provider"),
        SettingSource::Config => format!("{value}  config"),
        SettingSource::Environment => {
            format!("{value}  {}", field.variable.unwrap_or("environment"))
        }
    })
}

/// A setting's value, where it came from (runx's default, the config, or
/// the variable that set it), and why a run here refuses it, when it does.
fn sourced(setting: &EffectiveSetting) -> String {
    // A drive setting nothing set that has no default has no limit.
    let value = setting.value.as_deref().unwrap_or("none");
    let shown = match setting.source {
        SettingSource::Default => format!("{value}  default"),
        SettingSource::Config => format!("{value}  config"),
        SettingSource::Environment => format!("{value}  {}", setting.variable),
    };
    match &setting.refused {
        Some(refused) => format!("{shown}, refused: {refused}"),
        None => shown,
    }
}

/// What the config holds that's neither a model nor a setting: the model
/// each skill is worked on, and the credentials it names. The secrets are
/// `runx secret list`'s to show.
fn flatten_config(config: &RunxConfigFile) -> Vec<(String, String)> {
    let skills = config
        .driver
        .iter()
        .flat_map(|driver| &driver.skills)
        .map(|(skill, model)| (format!("driver.skill.{skill}"), model.to_string()));
    let public = config.public.iter().flat_map(|public| {
        [
            ("public.api_token", public.api_token_material_id.as_deref()),
            (
                "public.publish_api_token",
                public.publish_api_token_material_id.as_deref(),
            ),
        ]
        .into_iter()
        .filter_map(|(key, value)| value.map(|value| (key.to_owned(), value.to_owned())))
    });
    skills.chain(public).collect()
}

fn render_key_value(title: &str, status: &str, rows: &[(&str, Option<&str>)]) -> String {
    let visible = rows
        .iter()
        .filter(|(_label, value)| value.is_some_and(|value| !value.is_empty()))
        .collect::<Vec<_>>();
    let width = visible
        .iter()
        .map(|(label, _value)| label.len())
        .max()
        .unwrap_or(0);
    let mut lines = vec![String::new(), format!("  ✓  {title}  {status}")];
    lines.extend(
        visible
            .into_iter()
            .map(|(label, value)| format!("  {label:<width$}  {}", value.unwrap_or_default())),
    );
    lines.push(String::new());
    lines.join("\n")
}

#[derive(Serialize)]
struct ConfigJsonResult<'a> {
    status: &'static str,
    config: &'a ConfigResult,
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    fn plan(args: &[&str]) -> Result<ConfigPlan, String> {
        parse_config_plan(&args.iter().map(OsString::from).collect::<Vec<_>>())
    }

    /// Every key runx has is in the reference, and every key the docs or
    /// `runx config`'s help names is one runx takes: the words can't drift
    /// from the definitions, `ModelField` and the settings table.
    #[test]
    fn the_reference_and_the_help_name_every_key_and_only_keys_runx_has() {
        let reference = include_str!("../../../docs/reference.md");
        let help = crate::command_spec::COMMAND_SPECS
            .iter()
            .find(|spec| spec.name == "config")
            .map(|spec| {
                spec.top_level_usage
                    .iter()
                    .chain(spec.usage)
                    .chain(spec.notes)
                    .copied()
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        let named = runx_runtime::ModelName::Named("lite".to_owned());
        let mut missing = runx_runtime::ModelField::ALL
            .into_iter()
            .map(|field| runx_runtime::ModelName::Default.key(field))
            .chain(runx_runtime::settings::Setting::all().map(|setting| setting.key().to_owned()))
            .chain([
                "model.<name>.<field>".to_owned(),
                "driver.skill.<package>".to_owned(),
            ])
            .filter(|key| !reference.contains(&format!("`{key}")))
            .collect::<Vec<_>>();
        missing.sort();
        assert!(missing.is_empty(), "the reference leaves out {missing:?}");
        // A key as a sentence writes it: a placeholder for a name, a package
        // or a method, and nothing after the key itself.
        let as_key = |token: &str| {
            token
                .replace("<name>", "lite")
                .replace("<package>", "runx/extract")
                .replace("<method>", "extract")
                .replace("<field>", "provider")
                .replace("<model>", "lite")
        };
        let mut unknown = Vec::new();
        let others = [
            ("credentials", include_str!("../../../docs/credentials.md")),
            ("glossary", include_str!("../../../docs/glossary.md")),
            (
                "agent skills",
                include_str!("../../../docs/agent-skills.md"),
            ),
            (
                "loop orchestration",
                include_str!("../../../docs/loop-orchestration.md"),
            ),
        ];
        for (source, text) in [("reference", reference), ("help", help.as_str())]
            .into_iter()
            .chain(others)
        {
            for (start, _) in text.match_indices(['a', 'm', 'd', 'p', 'b']) {
                let rest = &text[start..];
                let before = text[..start].chars().next_back();
                if before.is_some_and(|before| {
                    before.is_ascii_alphanumeric()
                        || before == '_'
                        || before == '.'
                        || before == '/'
                }) {
                    continue;
                }
                let prefix = [
                    "agent.",
                    "model.",
                    "driver.",
                    "max.",
                    "profile.",
                    "purchase.",
                    "browser.",
                ]
                .into_iter()
                .find(|prefix| rest.starts_with(prefix));
                let Some(prefix) = prefix else { continue };
                let token = rest
                    .split(|c: char| !(c.is_ascii_alphanumeric() || "._<>#:/-".contains(c)))
                    .next()
                    .unwrap_or_default()
                    .trim_end_matches(['.', ':']);
                // A family of keys (`agent.*`) and a word that starts like one
                // (`model.json`, `browser.network=held`'s value) aren't keys.
                if token.len() <= prefix.len()
                    || token.ends_with('*')
                    || rest[token.len()..].starts_with('*')
                {
                    continue;
                }
                let key = as_key(token);
                if runx_runtime::parse_config_key(&key).is_err() {
                    unknown.push(format!("{source}: {token}"));
                }
            }
        }
        unknown.sort();
        unknown.dedup();
        assert!(unknown.is_empty(), "names no key runx has: {unknown:?}");
        assert!(
            runx_runtime::parse_config_key(&named.key(runx_runtime::ModelField::Model)).is_ok()
        );
    }

    #[test]
    fn parses_config_set_with_multi_word_value() {
        assert_eq!(
            plan(&["config", "set", "model", "gpt", "test", "-j"]),
            Ok(ConfigPlan {
                action: ConfigAction::Set,
                key: Some("agent.model".to_owned()),
                value: Some("gpt test".to_owned()),
                json: true,
            })
        );
    }

    #[test]
    fn a_model_key_is_never_config_and_says_what_sets_it() {
        for args in [
            &["config", "set", "api-key", "secret-on-argv"][..],
            &["config", "get", "agent-key"][..],
            &["config", "unset", "agent.api_key"][..],
        ] {
            assert_eq!(plan(args), Err(MODEL_KEY_IS_A_SECRET.to_owned()));
        }
        assert_eq!(
            plan(&["config", "set", "api-key", "--from-stdin"]),
            Err("unknown config flag --from-stdin".to_owned())
        );
    }

    #[test]
    // Function rationale: one temp config lifecycle proves set/get/list and
    // unset of the agent's secret against the same local state.
    fn the_agent_names_a_set_secret_and_config_never_holds_its_value() -> Result<(), ConfigTestError>
    {
        let temp = tempfile_dir()?;
        let runx_home = temp.join(".runx");
        let env = BTreeMap::from([(
            "RUNX_HOME".to_owned(),
            runx_home.to_string_lossy().to_string(),
        )]);
        let run = |args: &[&str]| -> Result<String, ConfigTestError> {
            Ok(run_config_command(
                &plan(args).map_err(io::Error::other)?,
                &env,
                &temp,
            )?)
        };

        assert!(
            run(&["config", "set", "secret", "anthropic"]).is_err(),
            "an unset secret is named"
        );
        let name = runx_contracts::connector::SecretName::new("anthropic")
            .ok_or_else(|| io::Error::other("a secret name"))?;
        runx_runtime::secrets::set_value(&RunxPaths::resolve(&env, &temp), &name, "sk-secret-test")
            .map_err(|error| io::Error::other(error.to_string()))?;
        run(&["config", "set", "provider", "anthropic"])?;
        let set = run(&["config", "set", "secret", "anthropic", "-j"])?;
        assert!(set.contains("\"value\": \"anthropic\""), "{set}");

        let list = run(&["config", "list"])?;
        assert!(list.contains("agent.secret"), "{list}");
        assert!(!list.contains("sk-secret-test"), "{list}");
        let config_contents = fs::read_to_string(runx_home.join("config.json"))?;
        assert!(!config_contents.contains("sk-secret-test"));

        run(&["config", "unset", "secret"])?;
        assert!(!run(&["config", "list"])?.contains("agent.secret"));
        fs::remove_dir_all(temp)?;
        Ok(())
    }

    #[test]
    fn local_model_settings_round_trip_and_invalid_mode_remains_repairable()
    -> Result<(), ConfigTestError> {
        let temp = tempfile_dir()?;
        let runx_home = temp.join(".runx");
        let env = BTreeMap::from([(
            "RUNX_HOME".to_owned(),
            runx_home.to_string_lossy().into_owned(),
        )]);
        let set = |key: &str, value: &str| {
            run_config_command(
                &ConfigPlan {
                    action: ConfigAction::Set,
                    key: Some(key.to_owned()),
                    value: Some(value.to_owned()),
                    json: false,
                },
                &env,
                &temp,
            )
        };
        for (key, value) in [
            ("agent.provider", "openai"),
            ("agent.model", "fixture-model"),
            ("agent.auth_mode", "local_none"),
            (
                "agent.endpoint_url",
                "http://127.0.0.1:18081/v1/chat/completions",
            ),
        ] {
            set(key, value)?;
        }
        let list = run_config_command(
            &ConfigPlan {
                action: ConfigAction::List,
                key: None,
                value: None,
                json: true,
            },
            &env,
            &temp,
        )?;
        let listed: serde_json::Value =
            serde_json::from_str(&list).map_err(|error| io::Error::other(error.to_string()))?;
        assert_eq!(
            listed["config"]["values"]["agent"]["auth_mode"],
            "local_none"
        );
        assert_eq!(
            listed["config"]["values"]["agent"]["endpoint_url"],
            "http://127.0.0.1:18081/v1/chat/completions"
        );

        let path = runx_home.join("config.json");
        let mut raw: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path)?)
            .map_err(|error| io::Error::other(error.to_string()))?;
        raw["agent"]["auth_mode"] = serde_json::Value::String("bad_mode".to_owned());
        fs::write(
            &path,
            serde_json::to_vec(&raw).map_err(|error| io::Error::other(error.to_string()))?,
        )?;
        let get = run_config_command(
            &ConfigPlan {
                action: ConfigAction::Get,
                key: Some("agent.auth_mode".to_owned()),
                value: None,
                json: false,
            },
            &env,
            &temp,
        )?;
        assert!(get.contains("bad_mode"));
        assert!(set("agent.auth_mode", "bad_mode").is_err());
        set("agent.auth_mode", "local_none")?;
        fs::remove_dir_all(temp)?;
        Ok(())
    }

    #[derive(Debug)]
    enum ConfigTestError {
        Io(io::Error),
        Cli(ConfigCliError),
    }

    impl std::fmt::Display for ConfigTestError {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Self::Io(error) => write!(formatter, "{error}"),
                Self::Cli(error) => write!(formatter, "{error}"),
            }
        }
    }

    impl std::error::Error for ConfigTestError {}

    impl From<io::Error> for ConfigTestError {
        fn from(error: io::Error) -> Self {
            Self::Io(error)
        }
    }

    impl From<ConfigCliError> for ConfigTestError {
        fn from(error: ConfigCliError) -> Self {
            Self::Cli(error)
        }
    }

    fn tempfile_dir() -> Result<PathBuf, io::Error> {
        static NEXT_TEST_DIR: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "runx-cli-config-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path)?;
        Ok(path)
    }
}
