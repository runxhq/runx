//! What runx's views and commands mean (control §6 and §7): each view a
//! fold read at its store's position, each command given as whom a
//! session's channel vouches for. The runtime's control server carries them
//! to every client, whatever carries it: the always-on's port for an agent
//! on this machine, the link for the app.

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, Duration, NaiveTime, Utc};
use runx_contracts::schema::NonEmptyString;
use runx_contracts::views::{
    InstalledSkill, MemoryView, MemoryViewSchema, Position, RegistryView, RegistryViewSchema,
    ScheduleView, ScheduleViewSchema, SkillLoop, SkillsView, SkillsViewSchema, TodayView,
    TodayViewSchema, UnreadMemory,
};
use runx_contracts::{Actor, Answerers};
use runx_loops::{LoopName, Range, loop_view, loops_view, schedule_lanes, today_part};
use runx_runtime::WorkspaceEnv;
use runx_runtime::adapters::mcp::{
    ControlCatalog, ControlCommand, ControlHost, ControlRefusal, ControlView,
};
use runx_runtime::link::{Attention, NoticeKind};
use serde_json::{Map, Value};

use crate::commands::{self, Executed};

/// What a host does with a command's answered run: drives it on apart.
pub(crate) type Drive = Arc<dyn Fn(&WorkspaceEnv, Executed) + Send + Sync>;

/// What the always-on runx serves its clients: the home whose served
/// workspaces it shows, and what it does with a command's answered run.
pub(crate) struct Host {
    home: WorkspaceEnv,
    drive: Drive,
}

impl ControlHost for Host {
    fn read(&self, by: &Answerers, uri: &str) -> Result<Vec<Value>, String> {
        self.view(by, uri, Utc::now())
    }

    fn call(
        &self,
        by: &Answerers,
        tool: &str,
        arguments: Map<String, Value>,
    ) -> Result<Value, ControlRefusal> {
        self.command(by, tool, arguments)
    }
}

impl Host {
    pub(crate) fn new(home: WorkspaceEnv, drive: Drive) -> Self {
        Self { home, drive }
    }

    /// Each served workspace, by its id.
    fn workspaces(&self) -> Result<Vec<(String, WorkspaceEnv)>, String> {
        served(&self.home)
    }

    fn workspace(&self, id: &str) -> Result<WorkspaceEnv, String> {
        self.workspaces()?
            .into_iter()
            .find_map(|(known, workspace)| (known == id).then_some(workspace))
            .ok_or_else(|| format!("runx serves no workspace {id}"))
    }

    /// The view at `uri`, one JSON document for each workspace it spans.
    fn view(&self, by: &Answerers, uri: &str, now: DateTime<Utc>) -> Result<Vec<Value>, String> {
        let rest = uri
            .strip_prefix("runx://")
            .ok_or_else(|| format!("{uri} isn't a runx view: they're runx://<view>"))?;
        let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
        let query = parse_query(query);
        let parts = path.split('/').collect::<Vec<_>>();
        let json =
            |value: Result<Value, serde_json::Error>| value.map_err(|error| error.to_string());
        match parts.as_slice() {
            ["today"] => Ok(vec![json(serde_json::to_value(today(
                &self.home,
                by.person.as_ref(),
                range(&query, now)?,
                now,
            )?))?]),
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
            ["registry"] => Ok(vec![json(serde_json::to_value(self.registry(&query)?))?]),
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

    /// One page of the registry runx installs from, for `?q=&cursor=&limit=`,
    /// with each served workspace a skill is installed in.
    fn registry(&self, query: &BTreeMap<String, String>) -> Result<RegistryView, String> {
        let env = self.home.env();
        let target = runx_runtime::registry::resolve::resolve_registry_target(None, env)
            .map_err(|error| error.to_string())?;
        let limit = match query.get("limit") {
            Some(text) => text
                .parse::<usize>()
                .ok()
                .filter(|limit| (1..=REGISTRY_PAGE_MOST).contains(limit))
                .ok_or_else(|| format!("limit={text}: a count from 1 to {REGISTRY_PAGE_MOST}"))?,
            None => REGISTRY_PAGE,
        };
        let q = query.get("q").cloned().unwrap_or_default();
        let (mut skills, next) = runx_runtime::registry::resolve::catalog(
            &q,
            query.get("cursor").map(String::as_str),
            limit,
            &target,
            env,
        )
        .map_err(|error| error.to_string())?;
        for (id, workspace) in self.workspaces()? {
            for held in
                runx_runtime::registry::installed_registry_skills(workspace.env(), workspace.cwd())?
            {
                if let Some(skill) = skills
                    .iter_mut()
                    .find(|skill| skill.package.as_str() == held.package)
                {
                    skill.installed.push(InstalledSkill {
                        workspace: id.as_str().into(),
                        version: held.version.as_str().into(),
                    });
                }
            }
        }
        Ok(RegistryView {
            schema: RegistryViewSchema::V1,
            registry: target.registry_url.as_str().into(),
            q,
            skills,
            next: next.and_then(NonEmptyString::new),
        })
    }

    /// Give a tool's command in the workspace its arguments name.
    fn command(
        &self,
        by: &Answerers,
        tool: &str,
        mut arguments: Map<String, Value>,
    ) -> Result<Value, ControlRefusal> {
        let workspace = match arguments.remove("workspace") {
            Some(Value::String(id)) => self.workspace(&id).map_err(|why| ControlRefusal {
                why,
                field: Some("/workspace".to_owned()),
            })?,
            // What the person saw is their day, across every workspace.
            None if tool == "seen" => {
                let (mut said, mut at) = (Vec::new(), Position::new());
                for (_, workspace) in self.workspaces()? {
                    let command = commands::from_tool(tool, arguments.clone())?;
                    let executed = commands::execute(&command, &workspace, by, Utc::now())?;
                    said.push(executed.said);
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
        let command = commands::from_tool(tool, arguments)?;
        let executed = commands::execute(&command, &workspace, by, Utc::now())?;
        let answer = serde_json::json!({ "said": executed.said, "at": executed.at });
        (self.drive)(&workspace, executed);
        Ok(answer)
    }
}

/// How many skills a page of the registry holds, unless it asks for another
/// count, and the most it may.
const REGISTRY_PAGE: usize = 20;
const REGISTRY_PAGE_MOST: usize = 50;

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

/// The person's day across every served workspace of `home`, merged:
/// what changed counted from what `person` last saw.
fn today(
    home: &WorkspaceEnv,
    person: Option<&Actor>,
    day: Range,
    now: DateTime<Utc>,
) -> Result<TodayView, String> {
    let mut today = TodayView {
        schema: TodayViewSchema::V1,
        at: Position::new(),
        now: runx_loops::stamp(now).into(),
        seen_through: None,
        waiting: Vec::new(),
        stranded: Vec::new(),
        proposals: Vec::new(),
        unready: Vec::new(),
        failing: Vec::new(),
        overdue: Vec::new(),
        changed: Vec::new(),
        next: Vec::new(),
        tally: runx_contracts::views::DayTally::default(),
    };
    for (id, workspace) in served(home)? {
        let seen = match person {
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
        today.stranded.extend(part.stranded);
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

/// Each workspace `home` serves, by its id.
fn served(home: &WorkspaceEnv) -> Result<Vec<(String, WorkspaceEnv)>, String> {
    crate::always_on::served(home)
        .into_iter()
        .map(|workspace| Ok((crate::workspace::id(&workspace)?, workspace)))
        .collect()
}

/// What waits on the person across every workspace `home` serves, as the
/// notices its link announces: each run's requests, each proposal, and
/// each loop failing or paused for its failures.
pub(crate) fn attention(home: &WorkspaceEnv, now: DateTime<Utc>) -> Result<Vec<Attention>, String> {
    let day = today(home, None, range(&BTreeMap::new(), now)?, now)?;
    let waits = day.waiting.iter().flat_map(|run| {
        run.requests
            .iter()
            .map(|request| (&request.notice, NoticeKind::Waits))
    });
    let proposals = day
        .proposals
        .iter()
        .map(|proposal| (&proposal.notice, NoticeKind::Proposal));
    let failing = day
        .failing
        .iter()
        .map(|failing| (&failing.notice, NoticeKind::Failing));
    Ok(waits
        .chain(proposals)
        .chain(failing)
        .map(|(notice, kind)| Attention {
            notice: notice.to_string(),
            kind,
        })
        .collect())
}

/// What the always-on runx lists: the views a client reads, the ones it
/// reads by name, and the commands, each in the workspace it acts in.
pub(crate) fn catalog() -> ControlCatalog {
    ControlCatalog {
        views: VIEWS.to_vec(),
        templates: TEMPLATES.to_vec(),
        commands: commands::tools()
            .into_iter()
            .map(|(name, description, schema)| ControlCommand {
                name,
                description,
                arguments: in_workspace(schema),
            })
            .collect(),
    }
}

/// The views a client can read, and the ones it reads by name.
const VIEWS: &[ControlView] = &[
    ControlView {
        uri: "runx://today",
        name: "today",
        description: "The person's day: what waits on them, what's failing or overdue, what changed and what's next. Takes ?from=&until= for their day.",
    },
    ControlView {
        uri: "runx://loops",
        name: "loops",
        description: "Every loop of every served workspace, one document a workspace.",
    },
    ControlView {
        uri: "runx://schedule",
        name: "schedule",
        description: "Each loop's wakes over ?from=&until=: as they ran and as they'll come.",
    },
    ControlView {
        uri: "runx://settings",
        name: "settings",
        description: "Whether runx is on, its model, its connections, the clients linked to it and its relay.",
    },
    ControlView {
        uri: "runx://memory",
        name: "memory",
        description: "What runx keeps for the person: their own words, kept once they confirmed them, and what agents found, by level, with each entry's date, sources and earlier versions.",
    },
    ControlView {
        uri: "runx://registry",
        name: "registry",
        description: "The registry runx installs from: one page of its skills for ?q=&cursor=&limit=, each with its publisher, how far the registry vouches for it, and the served workspaces it's installed in.",
    },
    ControlView {
        uri: "runx://skills",
        name: "skills",
        description: "Every skill a loop here can call: who made it, how far the registry vouches for it, each method's inputs, whether a run can stop for the person or move money, and the loops that call it.",
    },
];
const TEMPLATES: &[ControlView] = &[
    ControlView {
        uri: "runx://loops/{workspace}/{loop}",
        name: "loop",
        description: "One loop in full.",
    },
    ControlView {
        uri: "runx://runs/{workspace}/{run}",
        name: "run",
        description: "One run: its steps, rounds and calls.",
    },
];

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
