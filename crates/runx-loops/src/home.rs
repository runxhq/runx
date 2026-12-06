//! The person's views across every workspace runx serves (control §6): the
//! day, the schedule, the loops, a run, the skills a loop can call, what
//! runx keeps for them, and the registry it installs from. Each is a fold
//! read at its stores' positions. A host says which workspaces it serves and
//! what it knows of each; the views are runx's, whatever hosts them.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, NaiveTime, Utc};
use runx_contracts::Actor;
use runx_contracts::schema::NonEmptyString;
use runx_contracts::views::{
    ConnectorsView, ConnectorsViewSchema, DayTally, InstalledSkill, MemoryView, MemoryViewSchema,
    Position, RegistryView, RegistryViewSchema, ScheduleView, ScheduleViewSchema, SkillLoop,
    SkillsView, SkillsViewSchema, TodayView, TodayViewSchema, UnreadMemory, Unready, UnreadyWhat,
};
use runx_runtime::control::{ViewMoves, Viewed};
use runx_runtime::{Read, WorkspaceEnv};
use serde_json::Value;

use crate::schedule::{Coming, Range, schedule_lanes};
use crate::today::today_part;
use crate::view::{loop_view, loops_view};
use crate::{Host, LoopName, Loops, stamp};

/// The home a view reads: the workspaces it serves, and for each its loops,
/// what its host can't do for it, and what the person last saw there.
pub trait Home {
    /// The home's own environment, which names the registry runx installs
    /// from.
    fn env(&self) -> &BTreeMap<String, String>;

    /// Each workspace served, by its id.
    ///
    /// # Errors
    ///
    /// Returns why the served workspaces couldn't be read.
    fn served(&self) -> Result<Vec<(String, WorkspaceEnv)>, String>;

    /// Each workspace the home serves that it can't read as a workspace,
    /// so isn't served: where it lies, and why.
    ///
    /// # Errors
    ///
    /// Returns why the served workspaces couldn't be read.
    fn unread(&self) -> Result<Vec<(String, String)>, String>;

    /// The loops of `workspace`.
    ///
    /// # Errors
    ///
    /// Returns why its store couldn't be opened.
    fn loops(&self, workspace: &WorkspaceEnv) -> Result<Loops, String>;

    /// What the host knows of `workspace`: whether it's on, and what it
    /// can't do there.
    fn host(&self, workspace: &WorkspaceEnv) -> Host;

    /// Through when `person` has seen what changed in `workspace`.
    ///
    /// # Errors
    ///
    /// Returns why their mark couldn't be read.
    fn seen(
        &self,
        read: &Read<'_>,
        workspace: &WorkspaceEnv,
        person: &Actor,
    ) -> Result<Option<DateTime<Utc>>, String>;
}

/// A view a client reads: its address, its name, and what it holds.
pub struct HomeView {
    pub uri: &'static str,
    pub name: &'static str,
    pub description: &'static str,
}

/// The views a client reads by address.
pub const VIEWS: &[HomeView] = &[
    HomeView {
        uri: "runx://today",
        name: "today",
        description: "The person's day: what waits on them, what's failing or overdue, what they decided and what came of it, what changed and what's next. Takes ?from=&until= for their day.",
    },
    HomeView {
        uri: "runx://loops",
        name: "loops",
        description: "Every loop of every served workspace, one document a workspace.",
    },
    HomeView {
        uri: "runx://schedule",
        name: "schedule",
        description: "Each loop's wakes over ?from=&until=: as they ran and as they'll come.",
    },
    HomeView {
        uri: "runx://memory",
        name: "memory",
        description: "What runx keeps for the person: their own words, kept once they confirmed them, and what agents found, by level, with each entry's date, sources and earlier versions.",
    },
    HomeView {
        uri: "runx://registry",
        name: "registry",
        description: "The registry runx installs from: one page of its skills for ?q=&cursor=&limit=, each with its publisher, how far the registry vouches for it, and the served workspaces it's installed in.",
    },
    HomeView {
        uri: "runx://connectors",
        name: "connectors",
        description: "Every connector a person can connect: its mark, its name, what a call of each operation costs, the ways it can be connected and where its calls go.",
    },
    HomeView {
        uri: "runx://skills",
        name: "skills",
        description: "Every skill a loop here can call: who made it, how far the registry vouches for it, each method's inputs, whether a run can stop for the person or move money, and the loops that call it.",
    },
];

/// The views a client reads by name.
pub const TEMPLATES: &[HomeView] = &[
    HomeView {
        uri: "runx://loops/{workspace}/{loop}",
        name: "loop",
        description: "One loop in full.",
    },
    HomeView {
        uri: "runx://runs/{workspace}/{run}",
        name: "run",
        description: "One run: its steps, rounds and calls.",
    },
    HomeView {
        uri: "runx://views/{workspace}/{path}",
        name: "view",
        description: "The page a workspace's skill ships, its view.html, whole, by the skill's path in the workspace: a client frames it and hands it what the skill's methods return.",
    },
];

/// How many skills a page of the registry holds, unless it asks for another
/// count, and the most it may.
const REGISTRY_PAGE: usize = 20;
const REGISTRY_PAGE_MOST: usize = 50;

/// The first instant to come at which a view shows something else with
/// nothing else moving, across every read it made.
#[derive(Default)]
pub struct Until(std::cell::Cell<Option<std::time::SystemTime>>);

impl Until {
    /// What one of its reads noted.
    fn note(&self, at: Option<std::time::SystemTime>) {
        if let Some(at) = at {
            self.0
                .set(Some(self.0.get().map_or(at, |earliest| earliest.min(at))));
        }
    }

    /// The earliest any of its reads noted.
    #[must_use]
    pub fn at(&self) -> Option<std::time::SystemTime> {
        self.0.get()
    }
}

/// Run `read` at one moment of the store `loops` are kept in, as a view
/// reads it, with the deadline it notes kept in `until`.
fn read_in<T>(
    loops: &Loops,
    until: &Until,
    read: impl FnOnce(&Read<'_>) -> Result<T, crate::LoopError>,
) -> Result<T, crate::LoopError> {
    loops.moment(|at| {
        let read = read(at)?;
        until.note(at.deadline());
        Ok(read)
    })
}

/// The view at `uri` as it reads now, one JSON document for each workspace
/// it spans, read for `person` when a person reads it, and what moves it:
/// what it read of each store, so a commit tells it only when it wrote
/// there; none for an address these views don't hold.
///
/// # Errors
///
/// Returns why the view couldn't be read, or that it isn't one runx has.
pub fn read(
    home: &dyn Home,
    person: Option<&Actor>,
    uri: &str,
    now: DateTime<Utc>,
) -> Result<Option<Viewed>, String> {
    let until = Until::default();
    let (documents, read) = runx_runtime::noting(|| documents(home, person, uri, now, &until));
    let documents = documents?;
    let moves = match uri
        .strip_prefix("runx://")
        .map(|rest| rest.split(['?', '/']).next().unwrap_or(rest))
    {
        // Connectors read packages on disk and the registry what it added,
        // and a skill's page is its package's file: only files move them.
        // Skills and memory name the stores they read too, the private store
        // memory lives in among them.
        Some("connectors" | "registry" | "views") => ViewMoves::Files,
        _ => ViewMoves::Stores,
    };
    Ok(documents.map(|documents| Viewed {
        documents,
        until: until.at(),
        moves,
        reads: read.by_store(),
    }))
}

/// The documents of the view at `uri`, with each read's deadline in `until`.
fn documents(
    home: &dyn Home,
    person: Option<&Actor>,
    uri: &str,
    now: DateTime<Utc>,
    until: &Until,
) -> Result<Option<Vec<Value>>, String> {
    let rest = uri
        .strip_prefix("runx://")
        .ok_or_else(|| format!("{uri} isn't a runx view: they're runx://<view>"))?;
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let query = parse_query(query);
    let parts = path.split('/').collect::<Vec<_>>();
    let one = |value: Result<Value, serde_json::Error>| {
        value
            .map(|value| Some(vec![value]))
            .map_err(|error| error.to_string())
    };
    match parts.as_slice() {
        ["today"] => one(serde_json::to_value(today_until(
            home,
            person,
            range(&query, now)?,
            now,
            until,
        )?)),
        ["schedule"] => one(serde_json::to_value(schedule(
            home,
            range(&query, now)?,
            now,
            until,
        )?)),
        ["loops"] => home
            .served()?
            .into_iter()
            .map(|(id, workspace)| {
                let loops = home.loops(&workspace)?;
                let view = read_in(&loops, until, |read| {
                    loops_view(&loops, read, &id, &home.host(&workspace), now)
                })
                .map_err(|error| error.to_string())?;
                serde_json::to_value(view).map_err(|error| error.to_string())
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        ["loops", workspace, name] => {
            let at = workspace_of(home, workspace)?;
            let loops = home.loops(&at)?;
            let name = LoopName::new(name).map_err(|error| error.to_string())?;
            one(serde_json::to_value(
                read_in(&loops, until, |read| {
                    loop_view(&loops, read, workspace, &name, &home.host(&at), now)
                })
                .map_err(|error| error.to_string())?,
            ))
        }
        ["skills"] => one(serde_json::to_value(skills(home)?)),
        ["views", workspace, path @ ..] if !path.is_empty() => {
            let at = workspace_of(home, workspace)?;
            runx_runtime::skill_page(at.env(), at.cwd(), &(*workspace).into(), &path.join("/"))?
                .map(|page| serde_json::to_value(page).map_err(|error| error.to_string()))
                .transpose()
                .map(|page| page.map(|page| vec![page]))
        }
        ["connectors"] => one(serde_json::to_value(connectors(home)?)),
        ["memory"] => one(serde_json::to_value(memory(home)?)),
        ["registry"] => one(serde_json::to_value(registry(home, &query)?)),
        ["runs", workspace, run] => {
            let at = workspace_of(home, workspace)?;
            let loops = home.loops(&at)?;
            let view = read_in(&loops, until, |read| {
                let mut view = runx_runtime::run_record::run_view(read, at.env(), at.cwd(), run)
                    .map_err(|error| crate::LoopError::Runtime(error.to_string()))?;
                let started = view.run.created_at.to_string();
                (view.wake, view.line) =
                    crate::run_wake(&loops, read, workspace, run, &started, view.line.take())?;
                Ok(view)
            })
            .map_err(|error| error.to_string())?;
            one(serde_json::to_value(view))
        }
        _ => Ok(None),
    }
}

/// The served workspace `id`.
///
/// # Errors
///
/// Returns that the home serves no such workspace.
pub fn workspace_of(home: &dyn Home, id: &str) -> Result<WorkspaceEnv, String> {
    home.served()?
        .into_iter()
        .find_map(|(known, workspace)| (known == id).then_some(workspace))
        .ok_or_else(|| format!("runx serves no workspace {id}"))
}

/// The person's day across every served workspace, merged: what changed
/// counted from what `person` last saw, when a person reads it; and the
/// first instant to come at which it shows something else with nothing
/// else moving.
///
/// # Errors
///
/// Returns why the served workspaces couldn't be listed. A workspace whose
/// own day can't be read is Not ready in it, and the rest are read.
pub fn today(
    home: &dyn Home,
    person: Option<&Actor>,
    day: Range,
    now: DateTime<Utc>,
) -> Result<(TodayView, Option<std::time::SystemTime>), String> {
    let until = Until::default();
    let today = today_until(home, person, day, now, &until)?;
    Ok((today, until.at()))
}

/// The person's day across every served workspace, with each read's
/// deadline in `until`.
fn today_until(
    home: &dyn Home,
    person: Option<&Actor>,
    day: Range,
    now: DateTime<Utc>,
    until: &Until,
) -> Result<TodayView, String> {
    let mut today = TodayView {
        schema: TodayViewSchema::V1,
        at: Position::new(),
        now: stamp(now).into(),
        seen_through: None,
        waiting: Vec::new(),
        stranded: Vec::new(),
        proposals: Vec::new(),
        unready: Vec::new(),
        failing: Vec::new(),
        overdue: Vec::new(),
        decided: Vec::new(),
        changed: Vec::new(),
        next: Vec::new(),
        tally: DayTally::default(),
    };
    for (id, workspace) in home.served()? {
        let part = match workspace_today(home, &id, &workspace, person, day, now, until) {
            Ok(part) => part,
            Err(why) => {
                today
                    .unready
                    .push(unreadable(UnreadyWhat::Store, &id, why, now));
                today.tally.unready += 1;
                continue;
            }
        };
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
        today.decided.extend(part.decided);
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
    for (location, why) in home.unread()? {
        today
            .unready
            .push(unreadable(UnreadyWhat::Workspace, &location, why, now));
        today.tally.unready += 1;
    }
    today
        .waiting
        .sort_by(|left, right| left.requests[0].since.cmp(&right.requests[0].since));
    today
        .stranded
        .sort_by(|left, right| left.since.cmp(&right.since));
    today.decided.sort_by(|left, right| right.at.cmp(&left.at));
    today.changed.sort_by(|left, right| right.at.cmp(&left.at));
    today.next.sort_by(|left, right| left.at.cmp(&right.at));
    Ok(today)
}

/// The part of the day the served workspace `id` holds.
fn workspace_today(
    home: &dyn Home,
    id: &str,
    workspace: &WorkspaceEnv,
    person: Option<&Actor>,
    day: Range,
    now: DateTime<Utc>,
    until: &Until,
) -> Result<TodayView, String> {
    let loops = home.loops(workspace)?;
    read_in(&loops, until, |read| {
        // What the person last saw is read at the day's one moment.
        let seen = match person {
            Some(person) => home
                .seen(read, workspace, person)
                .map_err(crate::LoopError::Runtime)?,
            None => None,
        };
        today_part(&loops, read, id, &home.host(workspace), day, seen, now)
    })
    .map_err(|error| error.to_string())
}

/// A served workspace this read couldn't read, as that workspace's trouble
/// alone, and the day goes on with every other workspace. A store, by the
/// workspace's id, names no loop, since its loops are in it; a workspace
/// that doesn't load where it lies, by where it lies, names each loop whose
/// file is still there.
fn unreadable(what: UnreadyWhat, name: &str, why: String, now: DateTime<Utc>) -> Unready {
    let (loops, why) = match what {
        // A `loops/` that can't be read names no loop, and says so with why.
        UnreadyWhat::Workspace => match crate::written_names(std::path::Path::new(name)) {
            Ok(names) => (
                names
                    .into_iter()
                    .map(|loop_name| format!("{name}/{loop_name}").into())
                    .collect(),
                why,
            ),
            Err(error) => (
                Vec::new(),
                format!("{why}; and its loops can't be named: {error}"),
            ),
        },
        UnreadyWhat::Model | UnreadyWhat::Connection | UnreadyWhat::Store => (Vec::new(), why),
    };
    Unready {
        what,
        name: name.into(),
        why: why.into(),
        since: stamp(now).into(),
        loops,
    }
}

/// The UTC day of `now`, as Today reads it unless asked for another.
#[must_use]
pub fn day_of(now: DateTime<Utc>) -> Range {
    let from = now.date_naive().and_time(NaiveTime::MIN).and_utc();
    Range {
        from,
        until: from + Duration::days(1),
    }
}

/// Each loop's wakes across every served workspace over `range`.
fn schedule(
    home: &dyn Home,
    range: Range,
    now: DateTime<Utc>,
    until: &Until,
) -> Result<ScheduleView, String> {
    let mut view = ScheduleView {
        schema: ScheduleViewSchema::V1,
        at: Position::new(),
        from: stamp(range.from).into(),
        until: stamp(range.until).into(),
        now: stamp(now).into(),
        lanes: Vec::new(),
    };
    for (id, workspace) in home.served()? {
        let loops = home.loops(&workspace)?;
        let (at, lanes) = read_in(&loops, until, |read| {
            schedule_lanes(&loops, read, &id, range, Coming::InRange)
        })
        .map_err(|error| error.to_string())?;
        view.at.extend(at);
        view.lanes.extend(lanes);
    }
    Ok(view)
}

/// Every skill a served workspace can call that a person is offered or a
/// loop calls, with the loops that call it: those runx bundles once, then
/// each workspace's own.
fn skills(home: &dyn Home) -> Result<SkillsView, String> {
    let mut at = Position::new();
    let mut held = runx_runtime::bundled_skills()?;
    let mut broken = Vec::new();
    for (id, workspace) in home.served()? {
        let loops = home.loops(&workspace)?;
        // Each workspace's skills and the loops calling them are read at one
        // moment of its store.
        read_in(&loops, &Until::default(), |read| {
            let (mut own, unread) = runx_runtime::workspace_skills(
                workspace.env(),
                workspace.cwd(),
                &id.as_str().into(),
            )
            .map_err(crate::LoopError::Runtime)?;
            own.sort_by(|left, right| left.skill.name.cmp(&right.skill.name));
            held.extend(own);
            broken.extend(unread);
            let (store, sequence) = loops.position(read)?;
            at.insert(store, sequence);
            for name in loops.names(read)? {
                // The conversation isn't one of the person's loops, so no
                // skill is called by it here.
                if loops.conversation() == Some(&name) {
                    continue;
                }
                let state = loops.state(read, &name)?;
                // A loop whose file doesn't read calls nothing yet; its
                // own view says why.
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
            Ok(())
        })
        .map_err(|error| error.to_string())?;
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

/// Every connector a person can connect, as every screen draws one: those
/// runx carries once, then each served workspace's own, a name listed once.
fn connectors(home: &dyn Home) -> Result<ConnectorsView, String> {
    let mut connectors = runx_runtime::carried_connectors()?;
    for (id, workspace) in home.served()? {
        for entry in runx_runtime::workspace_connectors(workspace.env(), workspace.cwd(), &id)? {
            if !connectors.iter().any(|known| known.name == entry.name) {
                connectors.push(entry);
            }
        }
    }
    Ok(ConnectorsView {
        schema: ConnectorsViewSchema::V1,
        connectors,
    })
}

/// What runx keeps for the person, from each store a served workspace's runs
/// keep memory in, each store read once; one that can't be read is named
/// with why.
fn memory(home: &dyn Home) -> Result<MemoryView, String> {
    let mut view = MemoryView {
        schema: MemoryViewSchema::V1,
        at: Position::new(),
        entries: Vec::new(),
        unread: Vec::new(),
    };
    for (id, workspace) in home.served()? {
        let store = runx_runtime::KernelStore::for_project(workspace.paths())
            .map_err(|error| error.to_string())?;
        let (at, memory) = store
            .read(|read| {
                Ok::<_, runx_runtime::KernelStoreError>((
                    read.at(),
                    runx_runtime::workspace_memory(read, workspace.env()),
                ))
            })
            .map_err(|error| error.to_string())?;
        // Which private store its runs keep memory in is the workspace's
        // store's to say: a commit there moves the view as the memory does.
        view.at.insert(store.key(), at);
        match memory {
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
fn registry(home: &dyn Home, query: &BTreeMap<String, String>) -> Result<RegistryView, String> {
    let env = home.env();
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
    let (mut skills, next) = runx_runtime::registry::resolve::registry_page(
        &q,
        query.get("cursor").map(String::as_str),
        limit,
        &target,
        env,
    )
    .map_err(|error| error.to_string())?;
    for (id, workspace) in home.served()? {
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
    let from = instant("from")?.unwrap_or(day_of(now).from);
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
