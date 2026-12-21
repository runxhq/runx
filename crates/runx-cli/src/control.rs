//! The always-on's control host (control §6 and §7): the workspaces it
//! serves, which the person's views (`runx_loops::home`) read across, and
//! runx's own settings beside them; and each command, given as whom a
//! session's channel vouches for. The runtime's control server carries them
//! to every client, whatever carries it: the always-on's port for an agent
//! on this machine, the link for the app.

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use runx_contracts::views::Position;
use runx_contracts::{Actor, Answerers};
use runx_loops::Loops;
use runx_loops::home::{Home, HomeView};
use runx_runtime::adapters::mcp::{ControlCommand, ControlListing, ControlView};
use runx_runtime::control::{ControlHost, ControlRefusal, ViewMoves, Viewed};
use runx_runtime::link::Attention;
use runx_runtime::{Read, WorkspaceEnv};
use serde_json::{Map, Value};

use crate::commands::{self, Executed};

/// What a host does with a command's answered run: drives it on apart.
pub(crate) type Drive = Arc<dyn Fn(&WorkspaceEnv, Executed) + Send + Sync>;

/// What the always-on runx serves its clients: the home whose served
/// workspaces it shows, and what it does with a command's answered run.
pub(crate) struct Host {
    policy: runx_runtime::link::BrowserPolicy,
    home: WorkspaceEnv,
    drive: Drive,
    /// What hears that a command was answered here.
    answered: Answered,
}

/// What hears, after each command a host answers, that it was answered.
pub(crate) type Answered = std::sync::Arc<dyn Fn() + Send + Sync>;

impl ControlHost for Host {
    fn read(&self, by: &Answerers, uri: &str) -> Result<Viewed, String> {
        self.view(by, uri, runx_loops::now())
    }

    fn call(
        &self,
        by: &Answerers,
        tool: &str,
        arguments: Map<String, Value>,
    ) -> Result<Value, ControlRefusal> {
        let answer = self.command(by, tool, arguments);
        (self.answered)();
        answer
    }
}

impl Host {
    pub(crate) fn new(
        home: WorkspaceEnv,
        drive: Drive,
        answered: Answered,
        policy: runx_runtime::link::BrowserPolicy,
    ) -> Self {
        Self {
            policy,
            home,
            drive,
            answered,
        }
    }

    /// The view at `uri`, one JSON document for each workspace it spans:
    /// runx's own settings, which this host keeps, or one of the person's
    /// views across what it serves.
    fn view(&self, by: &Answerers, uri: &str, now: DateTime<Utc>) -> Result<Viewed, String> {
        let one = |view: Result<Value, serde_json::Error>, moves: ViewMoves| {
            view.map(|view| Viewed {
                documents: vec![view],
                until: None,
                moves,
                reads: std::collections::BTreeMap::new(),
            })
            .map_err(|error| error.to_string())
        };
        if uri == SETTINGS.uri {
            // Settings read the home's config, which no commit moves.
            return one(
                serde_json::to_value(crate::settings::settings_view(&self.home, &self.policy)?),
                ViewMoves::Files,
            );
        }
        let home = Served(&self.home);
        // A run's tab is read live from its browser, not folded (§12).
        if let Some((workspace, run, after)) = crate::browser::address(uri) {
            let workspace = runx_loops::home::workspace_of(&home, workspace)?;
            return one(
                serde_json::to_value(crate::browser::view(&workspace, run, after)?),
                ViewMoves::Live,
            );
        }
        runx_loops::home::read(&home, by.person.as_ref(), uri, now)?
            .ok_or_else(|| format!("runx has no view {uri}"))
    }

    /// Give a tool's command in the workspace its arguments name.
    fn command(
        &self,
        by: &Answerers,
        tool: &str,
        mut arguments: Map<String, Value>,
    ) -> Result<Value, ControlRefusal> {
        let home = Served(&self.home);
        let workspace = match arguments.shift_remove("workspace") {
            Some(Value::String(id)) => {
                runx_loops::home::workspace_of(&home, &id).map_err(|why| ControlRefusal {
                    why,
                    field: Some("/workspace".to_owned()),
                })?
            }
            // What the person saw is their day, across every workspace.
            None if tool == "seen" => {
                let (mut said, mut at) = (Vec::new(), Position::new());
                for (_, workspace) in home.served()? {
                    let command = runx_contracts::control::from_tool(tool, arguments.clone())?;
                    let executed = commands::execute(&command, &workspace, by, runx_loops::now())?;
                    said.push(executed.answer());
                    at.extend(executed.at);
                }
                return Ok(serde_json::json!({ "said": said.join("; "), "at": at }));
            }
            _ => {
                return Err(ControlRefusal {
                    why: format!("{tool} names the workspace it acts in, by its id"),
                    field: Some("/workspace".to_owned()),
                });
            }
        };
        let command = runx_contracts::control::from_tool(tool, arguments)?;
        let executed = commands::execute(&command, &workspace, by, runx_loops::now())?;
        let mut answer = serde_json::json!({ "said": executed.answer(), "at": executed.at });
        if let Some(run) = &executed.run {
            answer["run"] = Value::String(run.clone());
        }
        if let Some(connection) = &executed.connection {
            answer["connection"] = connection.clone();
        }
        if let Some(revision) = &executed.setup_revision {
            answer["setup_revision"] = Value::String(revision.clone());
        }
        if !executed.setup.is_empty() {
            answer["setup"] =
                serde_json::to_value(&executed.setup).map_err(|error| error.to_string())?;
        }
        (self.drive)(&workspace, executed);
        Ok(answer)
    }
}

/// What runx lends a run of a workspace (control.md §7): the views of that
/// workspace alone, and its commands, given as the run through the same
/// execute the always-on's port and link give the person's.
pub(crate) struct RunHost {
    env: BTreeMap<String, String>,
}

impl RunHost {
    /// The host of runs in the workspace `env` names.
    pub(crate) const fn new(env: BTreeMap<String, String>) -> Self {
        Self { env }
    }

    fn workspace(&self) -> Result<WorkspaceEnv, String> {
        WorkspaceEnv::from_admitted(self.env.clone()).map_err(|error| error.to_string())
    }
}

impl ControlHost for RunHost {
    fn read(&self, by: &Answerers, uri: &str) -> Result<Viewed, String> {
        let workspace = self.workspace()?;
        runx_loops::home::read(&Own(&workspace), by.person.as_ref(), uri, runx_loops::now())?
            .ok_or_else(|| format!("runx has no view {uri}"))
    }

    fn call(
        &self,
        by: &Answerers,
        tool: &str,
        arguments: Map<String, Value>,
    ) -> Result<Value, ControlRefusal> {
        let workspace = self.workspace()?;
        let command = runx_contracts::control::from_tool(tool, arguments)?;
        // Answered once the command has done its own part: a wake put, a
        // method's run started. Nothing waits on the run it starts.
        let executed = commands::execute(&command, &workspace, by, runx_loops::now())?;
        let mut answer = serde_json::json!({ "said": executed.answer(), "at": executed.at });
        if let Some(run) = &executed.run {
            answer["run"] = Value::String(run.clone());
        }
        if let Some(connection) = &executed.connection {
            answer["connection"] = connection.clone();
        }
        if let Some(revision) = &executed.setup_revision {
            answer["setup_revision"] = Value::String(revision.clone());
        }
        if !executed.setup.is_empty() {
            answer["setup"] =
                serde_json::to_value(&executed.setup).map_err(|error| error.to_string())?;
        }
        // A run its host drives on apart is a standalone submission's: the
        // always-on is rung for it. A loop's is its loop's pass's, which
        // the command already rang.
        if let Some(run) = executed.drive {
            crate::always_on::ring_submission(&workspace, run);
        }
        Ok(answer)
    }
}

/// One workspace, as a run of it reads the views: its loops and what its
/// runx can't do for them, nothing of another workspace's.
struct Own<'a>(&'a WorkspaceEnv);

impl Home for Own<'_> {
    fn env(&self) -> &BTreeMap<String, String> {
        self.0.env()
    }

    fn served(&self) -> Result<Vec<(String, WorkspaceEnv)>, String> {
        Ok(vec![(crate::workspace::id(self.0)?, self.0.clone())])
    }

    fn unread(&self) -> Result<Vec<(String, String)>, String> {
        Ok(Vec::new())
    }

    fn loops(&self, workspace: &WorkspaceEnv) -> Result<Loops, String> {
        crate::loops::open(workspace)
    }

    fn host(&self, workspace: &WorkspaceEnv) -> runx_loops::Host {
        crate::always_on::host(workspace)
    }

    fn seen(
        &self,
        read: &Read<'_>,
        workspace: &WorkspaceEnv,
        person: &Actor,
    ) -> Result<Option<DateTime<Utc>>, String> {
        crate::seen::through(read, workspace, person)
    }
}

/// The home the always-on serves, as the person's views read it: the
/// workspaces it serves, their loops, what it can't do for each, and what
/// the person last saw there.
struct Served<'a>(&'a WorkspaceEnv);

impl Home for Served<'_> {
    fn env(&self) -> &BTreeMap<String, String> {
        self.0.env()
    }

    fn served(&self) -> Result<Vec<(String, WorkspaceEnv)>, String> {
        Ok(read_served(self.0)?
            .into_iter()
            .filter_map(Result::ok)
            .collect())
    }

    fn unread(&self) -> Result<Vec<(String, String)>, String> {
        Ok(read_served(self.0)?
            .into_iter()
            .filter_map(Result::err)
            .collect())
    }

    fn loops(&self, workspace: &WorkspaceEnv) -> Result<Loops, String> {
        crate::loops::open(workspace)
    }

    fn host(&self, workspace: &WorkspaceEnv) -> runx_loops::Host {
        crate::always_on::host(workspace)
    }

    fn seen(
        &self,
        read: &Read<'_>,
        workspace: &WorkspaceEnv,
        person: &Actor,
    ) -> Result<Option<DateTime<Utc>>, String> {
        crate::seen::through(read, workspace, person)
    }
}

/// A workspace `home` serves, by its id, or where it lies and why runx
/// can't read it as a workspace there: one moved or removed, or whose
/// environment doesn't load.
type ServedRead = Result<(String, WorkspaceEnv), (String, String)>;

/// Each workspace `home` serves.
fn read_served(home: &WorkspaceEnv) -> Result<Vec<ServedRead>, String> {
    Ok(crate::always_on::operator_workspaces(home)?
        .into_iter()
        .map(|(location, loaded)| {
            loaded
                .and_then(|workspace| Ok((crate::workspace::id(&workspace)?, workspace)))
                .map_err(|why| (location.display().to_string(), why))
        })
        .collect())
}

/// What waits on the person across every workspace `home` serves, as the
/// notices its link announces; and the first instant to come at which that
/// changes with nothing else moving.
pub(crate) fn attention(
    home: &WorkspaceEnv,
    now: DateTime<Utc>,
) -> Result<(Vec<Attention>, Option<std::time::SystemTime>), String> {
    let (day, until) =
        runx_loops::home::today(&Served(home), None, runx_loops::home::day_of(now), now)?;
    Ok((runx_runtime::link::attention(&day), until))
}

/// What the always-on runx lists: the views a client reads, the ones it
/// reads by name, and the commands, each in the workspace it acts in.
pub(crate) fn listing() -> ControlListing {
    ControlListing {
        views: runx_loops::home::VIEWS
            .iter()
            .chain(std::iter::once(&SETTINGS))
            .map(listed)
            .collect(),
        templates: runx_loops::home::TEMPLATES
            .iter()
            .chain(std::iter::once(&BROWSER))
            .map(listed)
            .collect(),
        commands: runx_contracts::control::tools()
            .into_iter()
            .map(|(name, description, schema)| ControlCommand {
                name,
                description,
                arguments: in_workspace(schema),
            })
            .collect(),
    }
}

/// runx's own settings, which the always-on keeps.
const SETTINGS: HomeView = HomeView {
    uri: "runx://settings",
    name: "settings",
    description: "Whether runx is on, its model, its connections, the clients linked to it and its relay.",
};

/// A run's browser tab, live (control.md §12), which the host reads from
/// its browser rather than folding.
const BROWSER: HomeView = HomeView {
    uri: "runx://runs/{workspace}/{run}/browser",
    name: "browser",
    description: "A run's browser tab as it is, for the person to work when the run needs them: read with ?after=<frame> for the next repaint. browser_input gives it their clicks and keys.",
};

/// A view as the control server lists it.
fn listed(view: &HomeView) -> ControlView {
    ControlView {
        uri: view.uri,
        name: view.name,
        description: view.description,
    }
}

/// A command's argument schema, with the workspace it acts in.
fn in_workspace(schema: Value) -> Map<String, Value> {
    let mut schema = match schema {
        Value::Object(schema) => schema,
        _ => Map::new(),
    };
    if let Some(Value::Object(properties)) = schema.get_mut("properties") {
        properties.insert(
            "workspace".to_owned(),
            serde_json::json!({"type": "string", "description": "The workspace's id."}),
        );
    }
    if let Some(Value::Array(required)) = schema.get_mut("required") {
        required.push(Value::String("workspace".to_owned()));
    } else {
        schema.insert("required".to_owned(), serde_json::json!(["workspace"]));
    }
    schema
}
