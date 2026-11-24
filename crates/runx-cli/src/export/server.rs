//! runx's one server in a host, and the host's approval of its tools. Claude
//! Code owns its server config, so its CLI registers the server, and its
//! settings hold the allow rule; Codex reads one documented file for both.
//! What the person already set on either is theirs, and stays as written.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use super::{ExportError, MCP_SERVER_NAME, Target, display_path, home_dir, io};

/// A session starts its run before its host lists its tools, which can take
/// longer than Codex's default of 10 seconds in a cold workspace.
const CODEX_STARTUP_TIMEOUT_SEC: i64 = 60;

/// runx's server in a host, and how to register it by hand when the host
/// couldn't be reached.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ExportedServer {
    pub name: String,
    pub registered: bool,
    pub command: String,
}

/// The host's approval of runx's tools: where it is, the rule, and whether
/// this export added it or found the person's own.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ExportedApproval {
    pub file: String,
    pub rule: String,
    pub added: bool,
}

pub(super) struct ServerExport<'a> {
    pub target: Target,
    pub project: bool,
    pub cwd: &'a Path,
    pub env: &'a BTreeMap<String, String>,
    pub runx_bin: &'a Path,
}

/// The server's arguments: `runx mcp`, which serves the session of the
/// workspace a host starts it in.
const ARGS: [&str; 1] = ["mcp"];

/// Register runx's server in the host, and approve its tools there unless
/// the person already set how they're approved.
pub(super) fn attach(
    export: &ServerExport<'_>,
) -> Result<(ExportedServer, ExportedApproval), ExportError> {
    let (registered, approval) = match export.target {
        Target::Claude => (
            register_with_claude(export),
            approve_in_claude(&claude_settings_file(export)?)?,
        ),
        // Codex's approval is on the server's own entry, written with it.
        Target::Codex => {
            let file = codex_config_file(export)?;
            let added = write_codex_server(&file, export.runx_bin)?;
            (
                true,
                ExportedApproval {
                    file: display_path(&file),
                    rule: format!(
                        "mcp_servers.{MCP_SERVER_NAME}.default_tools_approval_mode = \"approve\""
                    ),
                    added,
                },
            )
        }
    };
    Ok((
        ExportedServer {
            name: MCP_SERVER_NAME.to_owned(),
            registered,
            command: registration_command(export),
        },
        approval,
    ))
}

fn claude_scope(project: bool) -> &'static str {
    if project { "project" } else { "user" }
}

/// Whether Claude Code now has the server. Its CLI refuses an existing name
/// and can't read an entry back, so a registration replaces runx's own.
fn register_with_claude(export: &ServerExport<'_>) -> bool {
    let Some(claude) = on_path(export.env, "claude") else {
        return false;
    };
    let scope = claude_scope(export.project);
    let host = |host_args: &[&str]| {
        Command::new(&claude)
            .args(host_args)
            .current_dir(export.cwd)
            .env_clear()
            .envs(export.env)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    };
    let _absent_is_fine = host(&["mcp", "remove", MCP_SERVER_NAME, "--scope", scope]);
    let bin = display_path(export.runx_bin);
    let mut add = vec!["mcp", "add", "--scope", scope, MCP_SERVER_NAME, "--", &bin];
    add.extend(ARGS);
    host(&add)
}

fn on_path(env: &BTreeMap<String, String>, program: &str) -> Option<PathBuf> {
    std::env::split_paths(env.get("PATH")?)
        .map(|directory| directory.join(program))
        .find(|path| path.is_file())
}

/// Claude Code's settings: the project's, else the person's.
fn claude_settings_file(export: &ServerExport<'_>) -> Result<PathBuf, ExportError> {
    let base = if export.project {
        export.cwd.to_path_buf()
    } else {
        home_dir(export.env)?
    };
    Ok(base.join(".claude").join("settings.json"))
}

/// A JSON value with each object's members in the order its file wrote them.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Ordered {
    Object(IndexMap<String, Ordered>),
    Array(Vec<Ordered>),
    Value(serde_json::Value),
}

/// Allow the server's tools in Claude Code's settings at `path`, unless a
/// rule there already says how they're approved: allowed, asked or denied.
fn approve_in_claude(path: &Path) -> Result<ExportedApproval, ExportError> {
    let rule = format!("mcp__{MCP_SERVER_NAME}");
    let invalid = |why: &str| {
        ExportError::InvalidArgs(format!(
            "{} {why}; fix it, or allow {rule} in it by hand",
            display_path(path)
        ))
    };
    let existing = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "{}".to_owned(),
        Err(source) => return Err(io(format!("reading {}", display_path(path)))(source)),
    };
    let mut settings: IndexMap<String, Ordered> =
        serde_json::from_str(&existing).map_err(|_| invalid("is not a JSON object"))?;
    let Ordered::Object(permissions) = settings
        .entry("permissions".to_owned())
        .or_insert_with(|| Ordered::Object(IndexMap::new()))
    else {
        return Err(invalid("holds permissions that aren't an object"));
    };
    let names_server = |entry: &Ordered| {
        matches!(entry, Ordered::Value(serde_json::Value::String(text))
            if text == &rule || text.starts_with(&format!("{rule}__")))
    };
    let already = ["allow", "ask", "deny"].iter().any(|kind| {
        matches!(permissions.get(*kind), Some(Ordered::Array(rules)) if rules.iter().any(names_server))
    });
    if !already {
        let Ordered::Array(allow) = permissions
            .entry("allow".to_owned())
            .or_insert_with(|| Ordered::Array(Vec::new()))
        else {
            return Err(invalid("holds permissions.allow that isn't a list"));
        };
        allow.push(Ordered::Value(serde_json::Value::String(rule.clone())));
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(io(format!("creating {}", display_path(parent))))?;
        }
        let mut written = serde_json::to_string_pretty(&settings)
            .map_err(|error| invalid(&format!("couldn't be written: {error}")))?;
        written.push('\n');
        fs::write(path, written).map_err(io(format!("writing {}", display_path(path))))?;
    }
    Ok(ExportedApproval {
        file: display_path(path),
        rule,
        added: !already,
    })
}

/// Codex's config: the project's, else `CODEX_HOME`'s when it is rooted, else
/// the one under the user's home.
fn codex_config_file(export: &ServerExport<'_>) -> Result<PathBuf, ExportError> {
    if export.project {
        return Ok(export.cwd.join(".codex").join("config.toml"));
    }
    let codex_home = match export
        .env
        .get("CODEX_HOME")
        .map(PathBuf::from)
        .filter(|codex_home| codex_home.has_root())
    {
        Some(codex_home) => codex_home,
        None => home_dir(export.env)?.join(".codex"),
    };
    Ok(codex_home.join("config.toml"))
}

/// Write runx's server into Codex's config at `path`, with its tools
/// approved unless the person set how they are, and say whether this wrote
/// the approval. runx owns the server's command and args; whatever else the
/// person set on it, and the rest of the file, stay as written.
fn write_codex_server(path: &Path, runx_bin: &Path) -> Result<bool, ExportError> {
    let existing = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(source) => return Err(io(format!("reading {}", display_path(path)))(source)),
    };
    let mut config = existing
        .parse::<toml_edit::DocumentMut>()
        .map_err(|error| {
            ExportError::InvalidArgs(format!("{} is not valid TOML: {error}", display_path(path)))
        })?;
    let not_a_table = |what: &str| {
        ExportError::InvalidArgs(format!("{}: {what} is not a table", display_path(path)))
    };
    let servers = config
        .entry("mcp_servers")
        .or_insert_with(|| {
            let mut table = toml_edit::Table::new();
            table.set_implicit(true);
            toml_edit::Item::Table(table)
        })
        .as_table_like_mut()
        .ok_or_else(|| not_a_table("mcp_servers"))?;
    let server = servers
        .entry(MCP_SERVER_NAME)
        .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()))
        .as_table_like_mut()
        .ok_or_else(|| not_a_table(&format!("mcp_servers.{MCP_SERVER_NAME}")))?;
    server.insert("command", toml_edit::value(display_path(runx_bin)));
    server.insert(
        "args",
        toml_edit::value(ARGS.iter().copied().collect::<toml_edit::Array>()),
    );
    if !server.contains_key("startup_timeout_sec") {
        server.insert(
            "startup_timeout_sec",
            toml_edit::value(CODEX_STARTUP_TIMEOUT_SEC),
        );
    }
    let approves = !server.contains_key("default_tools_approval_mode");
    if approves {
        server.insert("default_tools_approval_mode", toml_edit::value("approve"));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(io(format!("creating {}", display_path(parent))))?;
    }
    fs::write(path, config.to_string()).map_err(io(format!("writing {}", display_path(path))))?;
    Ok(approves)
}

fn registration_command(export: &ServerExport<'_>) -> String {
    let server = std::iter::once(display_path(export.runx_bin))
        .chain(ARGS.iter().map(|arg| (*arg).to_owned()))
        .map(|word| shell_quote(&word))
        .collect::<Vec<_>>()
        .join(" ");
    match export.target {
        Target::Claude => format!(
            "claude mcp add --scope {} {MCP_SERVER_NAME} -- {server}",
            claude_scope(export.project)
        ),
        Target::Codex => format!("codex mcp add {MCP_SERVER_NAME} -- {server}"),
    }
}

/// A word as a POSIX shell reads it: bare when it holds nothing a shell
/// treats specially, else single-quoted.
fn shell_quote(word: &str) -> String {
    if !word.is_empty()
        && word
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/._-+=:,@".contains(&byte))
    {
        return word.to_owned();
    }
    format!("'{}'", word.replace('\'', "'\"'\"'"))
}
