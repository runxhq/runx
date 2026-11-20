//! runx's views and commands as one MCP server (control §6 and §7): each
//! view a resource, read as a fold at its store's position, each command a
//! tool. Every client reaches the same server, whatever carries it: the
//! always-on's port for an agent on this machine, the link for the app. Who
//! acts is the channel's to say, so each session's server is made with whom
//! its channel vouches for.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, NaiveTime, Utc};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock,
    ListResourceTemplatesResult, ListResourcesResult, ListToolsResult, PaginatedRequestParams,
    ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource,
    ResourceContents, ResourceTemplate, ResourceUpdatedNotificationParam, ServerCapabilities,
    ServerConfig, SubscribeRequestParams, Tool, UnsubscribeRequestParams,
};
use rmcp::service::{Peer, RequestContext};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use runx_contracts::Answerers;
use runx_contracts::views::{
    MemoryView, MemoryViewSchema, Position, ScheduleView, ScheduleViewSchema, SkillLoop,
    SkillsView, SkillsViewSchema, TodayView, TodayViewSchema, UnreadMemory,
};
use runx_loops::{LoopName, Range, loop_view, loops_view, schedule_lanes, today_part};
use runx_runtime::WorkspaceEnv;
use serde_json::{Map, Value};

use crate::commands::{self, Executed};

/// Who's subscribed to which view, across every session: when a store moves,
/// each hears that the views it watches changed.
#[derive(Clone, Default)]
pub(crate) struct Subscribers(Arc<Mutex<BTreeMap<u64, Subscribed>>>);

/// A session's peer, and the views it watches.
type Subscribed = (Peer<RoleServer>, BTreeSet<String>);

/// What a host does with a command's answered run: drives it on apart.
pub(crate) type Drive = Arc<dyn Fn(&WorkspaceEnv, Executed) + Send + Sync>;

/// Makes a session's server for whom its channel vouches.
pub(crate) type Maker = Arc<dyn Fn(Answerers) -> Control + Send + Sync>;

impl Subscribers {
    fn add(&self, session: u64, peer: Peer<RoleServer>, uri: String) {
        if let Ok(mut held) = self.0.lock() {
            held.entry(session)
                .or_insert_with(|| (peer, BTreeSet::new()))
                .1
                .insert(uri);
        }
    }

    fn remove(&self, session: u64, uri: &str) {
        if let Ok(mut held) = self.0.lock()
            && let Some((_, uris)) = held.get_mut(&session)
        {
            uris.remove(uri);
        }
    }

    /// Tell every subscriber the views it watches changed: each reads them
    /// again at the store's new position. A session that's gone is dropped.
    pub(crate) async fn changed(&self) {
        let held = self.0.lock().map(|held| held.clone()).unwrap_or_default();
        let mut gone = Vec::new();
        for (session, (peer, uris)) in held {
            for uri in uris {
                if peer
                    .notify_resource_updated(ResourceUpdatedNotificationParam::new(uri))
                    .await
                    .is_err()
                {
                    gone.push(session);
                    break;
                }
            }
        }
        if let Ok(mut held) = self.0.lock() {
            held.retain(|session, _| !gone.contains(session));
        }
    }
}

/// The next session's id.
static SESSIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// One session's server: the home whose served workspaces it shows, and
/// whom its channel vouches for.
#[derive(Clone)]
pub(crate) struct Control {
    session: u64,
    home: WorkspaceEnv,
    by: Answerers,
    subscribers: Subscribers,
    /// What its host does with a command's answered run: drives it on apart.
    drive: Drive,
}

impl Control {
    pub(crate) fn new(
        home: WorkspaceEnv,
        by: Answerers,
        subscribers: Subscribers,
        drive: Drive,
    ) -> Self {
        Self {
            session: SESSIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            home,
            by,
            subscribers,
            drive,
        }
    }

    /// Each served workspace, by its id.
    fn workspaces(&self) -> Result<Vec<(String, WorkspaceEnv)>, String> {
        crate::always_on::served(&self.home)
            .into_iter()
            .map(|workspace| Ok((crate::workspace::id(&workspace)?, workspace)))
            .collect()
    }

    fn workspace(&self, id: &str) -> Result<WorkspaceEnv, String> {
        self.workspaces()?
            .into_iter()
            .find_map(|(known, workspace)| (known == id).then_some(workspace))
            .ok_or_else(|| format!("runx serves no workspace {id}"))
    }

    /// The view at `uri`, one JSON document for each workspace it spans.
    pub(crate) fn read(&self, uri: &str, now: DateTime<Utc>) -> Result<Vec<Value>, String> {
        let rest = uri
            .strip_prefix("runx://")
            .ok_or_else(|| format!("{uri} isn't a runx view: they're runx://<view>"))?;
        let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
        let query = parse_query(query);
        let parts = path.split('/').collect::<Vec<_>>();
        let json =
            |value: Result<Value, serde_json::Error>| value.map_err(|error| error.to_string());
        match parts.as_slice() {
            ["today"] => Ok(vec![json(serde_json::to_value(self.today(&query, now)?))?]),
            ["schedule"] => Ok(vec![json(serde_json::to_value(
                self.schedule(range(&query, now)?, now)?,
            ))?]),
            ["loops"] => self
                .workspaces()?
                .into_iter()
                .map(|(id, workspace)| {
                    let loops = crate::loops::open(&workspace)?;
                    let view = loops_view(&loops, &id, &crate::always_on::host(&workspace), now)
                        .map_err(|error| error.to_string())?;
                    json(serde_json::to_value(view))
                })
                .collect(),
            ["loops", workspace, name] => {
                let at = self.workspace(workspace)?;
                let loops = crate::loops::open(&at)?;
                let name = LoopName::new(name).map_err(|error| error.to_string())?;
                let view = loop_view(&loops, workspace, &name, &crate::always_on::host(&at), now)
                    .map_err(|error| error.to_string())?;
                Ok(vec![json(serde_json::to_value(view))?])
            }
            ["settings"] => Ok(vec![json(serde_json::to_value(
                crate::settings::settings_view(&self.home)?,
            ))?]),
            ["skills"] => Ok(vec![json(serde_json::to_value(self.skills()?))?]),
            ["memory"] => Ok(vec![json(serde_json::to_value(self.memory()?))?]),
            ["runs", workspace, run] => {
                let at = self.workspace(workspace)?;
                let mut view = runx_runtime::run_record::run_view(at.env(), at.cwd(), run)
                    .map_err(|error| error.to_string())?;
                let loops = crate::loops::open(&at)?;
                view.wake = runx_loops::wake_of(&loops, workspace, run)
                    .map_err(|error| error.to_string())?;
                // What a loop's run told the person is its line.
                if let Some(told) =
                    runx_loops::told(&loops, run).map_err(|error| error.to_string())?
                {
                    view.line = Some(told);
                }
                Ok(vec![json(serde_json::to_value(view))?])
            }
            _ => Err(format!("runx has no view {uri}")),
        }
    }

    /// The person's day across every served workspace, merged.
    fn today(
        &self,
        query: &BTreeMap<String, String>,
        now: DateTime<Utc>,
    ) -> Result<TodayView, String> {
        let day = range(query, now)?;
        let mut today = TodayView {
            schema: TodayViewSchema::V1,
            at: Position::new(),
            now: runx_loops::stamp(now).into(),
            seen_through: None,
            waiting: Vec::new(),
            proposals: Vec::new(),
            unready: Vec::new(),
            failing: Vec::new(),
            overdue: Vec::new(),
            changed: Vec::new(),
            next: Vec::new(),
            tally: runx_contracts::views::DayTally::default(),
        };
        for (id, workspace) in self.workspaces()? {
            let seen = match &self.by.person {
                Some(person) => crate::seen::through(&workspace, person)?,
                None => None,
            };
            let loops = crate::loops::open(&workspace)?;
            let part = today_part(
                &loops,
                &id,
                &crate::always_on::host(&workspace),
                day,
                seen,
                now,
            )
            .map_err(|error| error.to_string())?;
            today.at.extend(part.at);
            today.seen_through = match (today.seen_through.take(), part.seen_through) {
                (Some(left), Some(right)) => Some(left.max(right)),
                (left, right) => left.or(right),
            };
            today.waiting.extend(part.waiting);
            today.proposals.extend(part.proposals);
            today.unready.extend(part.unready);
            today.failing.extend(part.failing);
            today.overdue.extend(part.overdue);
            today.changed.extend(part.changed);
            today.next.extend(part.next);
            let (sum, add) = (&mut today.tally, part.tally);
            sum.waiting += add.waiting;
            sum.running += add.running;
            sum.unready += add.unready;
            sum.failing += add.failing;
            sum.overdue += add.overdue;
            sum.ran += add.ran;
        }
        today
            .waiting
            .sort_by(|left, right| left.requests[0].since.cmp(&right.requests[0].since));
        today.changed.sort_by(|left, right| right.at.cmp(&left.at));
        today.next.sort_by(|left, right| left.at.cmp(&right.at));
        Ok(today)
    }

    fn schedule(&self, range: Range, now: DateTime<Utc>) -> Result<ScheduleView, String> {
        let mut view = ScheduleView {
            schema: ScheduleViewSchema::V1,
            at: Position::new(),
            from: runx_loops::stamp(range.from).into(),
            until: runx_loops::stamp(range.until).into(),
            now: runx_loops::stamp(now).into(),
            lanes: Vec::new(),
        };
        for (id, workspace) in self.workspaces()? {
            let loops = crate::loops::open(&workspace)?;
            let (at, lanes) =
                schedule_lanes(&loops, &id, range).map_err(|error| error.to_string())?;
            view.at.extend(at);
            view.lanes.extend(lanes);
        }
        Ok(view)
    }

    /// Every skill a served workspace can call that a person is offered or a
    /// loop calls, with the loops that call it: those runx bundles once, then
    /// each workspace's own.
    fn skills(&self) -> Result<SkillsView, String> {
        let mut at = Position::new();
        let mut held = runx_runtime::bundled_skills()?;
        let mut broken = Vec::new();
        for (id, workspace) in self.workspaces()? {
            let (mut own, unread) = runx_runtime::workspace_skills(
                workspace.env(),
                workspace.cwd(),
                &id.as_str().into(),
            )?;
            own.sort_by(|left, right| left.skill.name.cmp(&right.skill.name));
            held.extend(own);
            broken.extend(unread);
            let loops = crate::loops::open(&workspace)?;
            let (store, sequence) = loops.position().map_err(|error| error.to_string())?;
            at.insert(store, sequence);
            for name in loops.names().map_err(|error| error.to_string())? {
                let state = loops.state(&name).map_err(|error| error.to_string())?;
                // A loop whose file doesn't read calls nothing yet; its own
                // view says why.
                let Ok(Some(file)) = loops.file(&name, &state) else {
                    continue;
                };
                let Some(package) = runx_runtime::package_named(
                    workspace.env(),
                    workspace.cwd(),
                    &file.calls.skill,
                ) else {
                    continue;
                };
                if let Some(called) = held.iter_mut().find(|held| {
                    held.skill.package.as_str() == package
                        && held
                            .skill
                            .workspace
                            .as_ref()
                            .is_none_or(|holder| holder.as_str() == id)
                }) {
                    called.skill.loops.push(SkillLoop {
                        workspace: id.as_str().into(),
                        loop_name: name.as_str().into(),
                    });
                }
            }
        }
        Ok(SkillsView {
            schema: SkillsViewSchema::V1,
            at,
            skills: held
                .into_iter()
                .filter(|held| held.offered || !held.skill.loops.is_empty())
                .map(|held| held.skill)
                .collect(),
            broken,
        })
    }

    /// What runx keeps for the person, from each store a served workspace's
    /// runs keep memory in, each store read once; one that can't be read is
    /// named with why.
    fn memory(&self) -> Result<MemoryView, String> {
        let mut view = MemoryView {
            schema: MemoryViewSchema::V1,
            at: Position::new(),
            entries: Vec::new(),
            unread: Vec::new(),
        };
        for (id, workspace) in self.workspaces()? {
            match runx_runtime::workspace_memory(workspace.env(), workspace.cwd()) {
                Ok((store, position, entries)) => {
                    if view.at.insert(store, position).is_none() {
                        view.entries.extend(entries);
                    }
                }
                Err(why) => view.unread.push(UnreadMemory {
                    workspace: id.as_str().into(),
                    why: why.into(),
                }),
            }
        }
        view.entries
            .sort_by(|left, right| right.kept.cmp(&left.kept));
        Ok(view)
    }

    /// Give a tool's command in the workspace its arguments name.
    pub(crate) fn call(
        &self,
        tool: &str,
        mut arguments: Map<String, Value>,
    ) -> Result<Value, String> {
        let workspace = match arguments.remove("workspace") {
            Some(Value::String(id)) => self.workspace(&id)?,
            // What the person saw is their day, across every workspace.
            None if tool == "seen" => {
                let mut said = Vec::new();
                for (_, workspace) in self.workspaces()? {
                    let command = commands::from_tool(tool, arguments.clone())?;
                    said.push(commands::execute(&command, &workspace, &self.by, Utc::now())?.said);
                }
                return Ok(serde_json::json!({ "said": said.join("; ") }));
            }
            _ => return Err(format!("{tool} names the workspace it acts in, by its id")),
        };
        let command = commands::from_tool(tool, arguments)?;
        let executed = commands::execute(&command, &workspace, &self.by, Utc::now())?;
        let answer = serde_json::json!({ "said": executed.said, "at": executed.at });
        (self.drive)(&workspace, executed);
        Ok(answer)
    }
}

/// The range `?from=&until=` names, by default the UTC day of `now`.
fn range(query: &BTreeMap<String, String>, now: DateTime<Utc>) -> Result<Range, String> {
    let instant = |key: &str| -> Result<Option<DateTime<Utc>>, String> {
        query
            .get(key)
            .map(|text| {
                DateTime::parse_from_rfc3339(text)
                    .map(|at| at.with_timezone(&Utc))
                    .map_err(|error| format!("{key}={text}: {error}"))
            })
            .transpose()
    };
    let midnight = now.date_naive().and_time(NaiveTime::MIN).and_utc();
    let from = instant("from")?.unwrap_or(midnight);
    let until = instant("until")?.unwrap_or(from + Duration::days(1));
    if until <= from {
        return Err("a range's until comes after its from".to_owned());
    }
    Ok(Range { from, until })
}

fn parse_query(query: &str) -> BTreeMap<String, String> {
    url::form_urlencoded::parse(query.as_bytes())
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect()
}

/// The views a client can read, and the ones it reads by name.
const VIEWS: &[(&str, &str, &str)] = &[
    (
        "runx://today",
        "today",
        "The person's day: what waits on them, what's failing or overdue, what changed and what's next. Takes ?from=&until= for their day.",
    ),
    (
        "runx://loops",
        "loops",
        "Every loop of every served workspace, one document a workspace.",
    ),
    (
        "runx://schedule",
        "schedule",
        "Each loop's wakes over ?from=&until=: as they ran and as they'll come.",
    ),
    (
        "runx://settings",
        "settings",
        "Whether runx is on, its model, its connections, the clients linked to it and its relay.",
    ),
    (
        "runx://memory",
        "memory",
        "What runx keeps for the person: their own words, kept once they confirmed them, and what agents found, by level, with each entry's date, sources and earlier versions.",
    ),
    (
        "runx://skills",
        "skills",
        "Every skill a loop here can call: who made it, how far the registry vouches for it, each method's inputs, whether a run can stop for the person or move money, and the loops that call it.",
    ),
];
const TEMPLATES: &[(&str, &str, &str)] = &[
    (
        "runx://loops/{workspace}/{loop}",
        "loop",
        "One loop in full.",
    ),
    (
        "runx://runs/{workspace}/{run}",
        "run",
        "One run: its steps, rounds and calls.",
    ),
];

fn failed(why: String) -> ErrorData {
    ErrorData::invalid_params(why, None)
}

#[allow(deprecated)]
impl ServerHandler for Control {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_resources()
                .enable_resources_subscribe()
                .enable_tools()
                .build(),
        )
        .with_protocol_version(rmcp::model::ProtocolVersion::V_2025_06_18)
        .with_server_info(rmcp::model::Implementation::new(
            "runx",
            env!("CARGO_PKG_VERSION"),
        ))
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult::with_all_items(
            VIEWS
                .iter()
                .map(|(uri, name, description)| {
                    Resource::new(*uri, *name)
                        .with_description(*description)
                        .with_mime_type("application/json")
                })
                .collect(),
        ))
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        Ok(ListResourceTemplatesResult::with_all_items(
            TEMPLATES
                .iter()
                .map(|(uri, name, description)| {
                    ResourceTemplate::new(*uri, *name)
                        .with_description(*description)
                        .with_mime_type("application/json")
                })
                .collect(),
        ))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let control = self.clone();
        let uri = request.uri.clone();
        let documents = tokio::task::spawn_blocking(move || control.read(&uri, Utc::now()))
            .await
            .map_err(|error| ErrorData::internal_error(error.to_string(), None))?
            .map_err(failed)?;
        Ok(ReadResourceResponse::from(ReadResourceResult::new(
            documents
                .into_iter()
                .map(|document| ResourceContents::TextResourceContents {
                    uri: request.uri.clone(),
                    mime_type: Some("application/json".to_owned()),
                    text: document.to_string(),
                    meta: None,
                })
                .collect(),
        )))
    }

    async fn subscribe(
        &self,
        request: SubscribeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.subscribers
            .add(self.session, context.peer, request.uri);
        Ok(())
    }

    async fn unsubscribe(
        &self,
        request: UnsubscribeRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.subscribers.remove(self.session, &request.uri);
        Ok(())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(
            commands::tools()
                .into_iter()
                .map(|(name, description, schema)| {
                    Tool::new(name, description, Arc::new(in_workspace(schema)))
                })
                .collect(),
        ))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let control = self.clone();
        let arguments = request.arguments.unwrap_or_default();
        let tool = request.name.to_string();
        let called = tokio::task::spawn_blocking(move || control.call(&tool, arguments))
            .await
            .map_err(|error| ErrorData::internal_error(error.to_string(), None))?;
        // A refusal is the tool's answer, said where the person looks, not a
        // protocol failure.
        Ok(CallToolResponse::from(match called {
            Ok(done) => CallToolResult::structured(done),
            Err(why) => CallToolResult::error(vec![ContentBlock::text(why)]),
        }))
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
