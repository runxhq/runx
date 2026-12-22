//! Being the always-on runx: one turn after another until it's asked to
//! stop, each waking for the bell, the next loop due, a view's deadline or a
//! connection to keep alive, and passing, dispatching and telling what it
//! found.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration as StdDuration;

use chrono::{DateTime, Utc};
use runx_loops::Feed;
use runx_runtime::{WorkspaceEnv, WorkspaceLocation};

use super::dispatch::{ActiveRun, PassEnd, active, dispatch_run, drain, pass};
use super::feeds::read_feed;
use super::listing::{Listings, loops_listed};
use super::port::serve_port;
use super::recovery::{recover_runs, recover_sessions};
use super::sim::{Sim, take_sim_feeds};
use super::status::{LINK, status_line};
use super::troubles::unheard;
use super::{
    Bell, Key, LOG, Ringer, Serving, dir, listen, log, off, pause, workspaces, write_atomic,
};

/// The longest it waits before reading the wall clock again.
const MOST_WAIT: StdDuration = StdDuration::from_secs(60);

/// The file it notes it's running in, at most once in each `MOST_WAIT`.
const ALIVE: &str = "alive";

/// How long since it last noted it was running before it wasn't: longer than
/// any turn of its loop takes, so only a stop or a sleeping machine is one.
const AWAY_AFTER: StdDuration = StdDuration::from_secs(180);

/// The app runx serves at `/app/`, carried in runx (`build.rs`).
static APP: runx_runtime::link::App = include!(concat!(env!("OUT_DIR"), "/app.rs"));

/// What every view was last told it all moved for: what runx kept of
/// itself, the day, when, and the loops it served.
struct Told {
    state: Vec<(std::path::PathBuf, u64, Option<std::time::SystemTime>)>,
    day: runx_loops::Range,
    at: DateTime<Utc>,
    served: BTreeSet<Key>,
}

impl Told {
    /// Whether what every view shows may have moved since without a store
    /// moving: what runx keeps of itself changed, the day turned, the loops
    /// it serves changed, or a loop's time came.
    fn stale(
        &self,
        state: &[(std::path::PathBuf, u64, Option<std::time::SystemTime>)],
        day: &runx_loops::Range,
        at: DateTime<Utc>,
        served: &BTreeMap<Key, Served>,
    ) -> bool {
        self.state != state
            || self.day != *day
            || !served.keys().eq(self.served.iter())
            || served
                .values()
                .any(|entry| entry.next > self.at && entry.next <= at)
    }
}

/// What runx keeps of itself in `dir`, two levels deep, as its views read it:
/// each entry's path, size and when it was written, its heartbeat aside,
/// which moves as it turns and is read for its age, and its log, which no
/// view reads and which moves as it says what it does.
fn own_state(dir: &Path) -> Vec<(std::path::PathBuf, u64, Option<std::time::SystemTime>)> {
    let mut state = Vec::new();
    let list = |at: &Path, state: &mut Vec<_>| -> Vec<std::path::PathBuf> {
        let mut dirs = Vec::new();
        for entry in std::fs::read_dir(at).into_iter().flatten().flatten() {
            let path = entry.path();
            if path
                .file_name()
                .is_some_and(|name| name == ALIVE || name == LOG)
            {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if metadata.is_dir() {
                dirs.push(path.clone());
            }
            state.push((path, metadata.len(), metadata.modified().ok()));
        }
        dirs
    };
    for inner in list(dir, &mut state) {
        list(&inner, &mut state);
    }
    state.sort();
    state
}

/// When the next of this home's connections is due a refresh to keep it
/// alive, when any is.
fn keep_alive_next(workspace: &WorkspaceEnv) -> Option<DateTime<Utc>> {
    let connections = runx_runtime::connections::list(workspace.paths()).ok()?;
    let now = Utc::now().timestamp_millis();
    runx_runtime::connections::keep_alive_due(&connections, now)
        .into_values()
        .min()
        .and_then(DateTime::<Utc>::from_timestamp_millis)
}

/// Refresh each connection whose time to be kept alive came, saying any its
/// provider ended.
fn keep_connections_alive(workspace: &WorkspaceEnv) {
    use runx_runtime::connections::{ConnectionFault, keep_alive, keep_alive_due, list};
    let paths = workspace.paths();
    let Ok(connections) = list(paths) else {
        return;
    };
    let now = Utc::now().timestamp_millis();
    for (id, due) in keep_alive_due(&connections, now) {
        if due > now {
            continue;
        }
        match keep_alive(paths, workspace.env(), &id) {
            Ok(()) => {}
            Err(fault @ ConnectionFault::Ended { .. }) => log(&fault.to_string()),
            Err(fault) => log(&format!("keeping {id} alive: {fault}")),
        }
    }
}

/// Hold the store of each workspace at `locations`, and let go of those no
/// longer among them. Each store held keeps the models it's read for, swept
/// each longest wait, so every read of it in this process works out only
/// what moved.
/// A workspace held anew has the window its model reads asked of its
/// provider now, once a process, never on a turn's path. Whether what's held
/// changed.
fn hold_stores(
    stores: &mut BTreeMap<WorkspaceLocation, Arc<runx_runtime::KernelStore>>,
    locations: &[WorkspaceLocation],
) -> bool {
    let held = stores.len();
    stores.retain(|location, _| locations.contains(location));
    let mut changed = stores.len() != held;
    for location in locations {
        if !stores.contains_key(location)
            && let Ok(workspace) = WorkspaceEnv::load_located(location)
            && let Ok(store) = runx_runtime::KernelStore::for_project(
                &runx_runtime::RunxPaths::resolve(workspace.env(), workspace.cwd()),
            )
        {
            store.keep_models();
            stores.insert(location.clone(), store);
            changed = true;
            // The conversation's model: the one chosen for it, else the default.
            std::thread::spawn(move || {
                let (env, cwd) = (workspace.env(), workspace.cwd());
                let model = runx_runtime::chosen_model(env, cwd, "runx/agent", "converse")
                    .unwrap_or_default();
                let _room = runx_runtime::ConversationRoom::for_model(env, cwd, &model);
            });
        }
    }
    changed
}

/// What waits on the person, worked out on a thread of its own so no pass
/// waits on it: rung on a turn after what it read may have moved, and the
/// first instant to come at which what it read shows something else with
/// nothing moving.
struct Attention {
    ring: std::sync::mpsc::Sender<()>,
    deadline: Arc<Mutex<Option<std::time::SystemTime>>>,
}

/// Each ring, however many came while it read, has it read the day across
/// what runx serves again, and give the link what it finds while the link
/// has someone to tell: the link tells its browsers, served or relayed, only
/// when that changed. Why it couldn't is said once for each reason.
fn attender(home: WorkspaceEnv, link: runx_runtime::link::LinkHolder) -> Attention {
    let (ring, rung) = std::sync::mpsc::channel::<()>();
    let deadline = Arc::new(Mutex::new(None));
    let next = Arc::clone(&deadline);
    let attending = move || {
        let mut unattended: Option<String> = None;
        while rung.recv().is_ok() {
            while rung.try_recv().is_ok() {}
            // With no link, nothing is read, and no deadline is waited for:
            // a link made is runx's own state moving.
            if runx_runtime::link::reach(&home).ok().flatten().is_none() {
                if let Ok(mut deadline) = next.lock() {
                    *deadline = None;
                }
                continue;
            }
            let attended = crate::control::attention(&home, runx_loops::now());
            if let Ok(mut deadline) = next.lock() {
                *deadline = attended.as_ref().ok().and_then(|(_, until)| *until);
            }
            let why = attended.map(|(waiting, _)| link.attend(waiting)).err();
            if why != unattended {
                if let Some(why) = &why {
                    log(&format!("reading what waits on the person: {why}"));
                }
                unattended = why;
            }
        }
    };
    if let Err(error) = std::thread::Builder::new()
        .name("runx-attention".to_owned())
        .spawn(attending)
    {
        log(&format!("reading what waits on the person: {error}"));
    }
    Attention { ring, deadline }
}

/// Be the always-on runx, in this process, until asked to stop.
pub(super) fn serve(workspace: &WorkspaceEnv, sim: bool) -> Result<String, String> {
    let max_active = runx_runtime::settings::Count::ActiveRuns
        .read(workspace.env())
        .map(|count| usize::try_from(count.get()).unwrap_or(usize::MAX))
        .map_err(|error| error.to_string())?;
    let dir = dir(workspace);
    std::fs::create_dir_all(&dir).map_err(|error| format!("making {}: {error}", dir.display()))?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("lock"))
        .map_err(|error| format!("opening its lock: {error}"))?;
    let transition = runx_runtime::link::lock_link(workspace.paths().home())?;
    if super::service_lock_held(&lock)? {
        return Ok(status_line(workspace) + "\n");
    }
    // The transition lock serializes starters. With no existing owner,
    // wait for any brief status reads before taking the lifetime lock.
    fs2::FileExt::lock_exclusive(&lock)
        .map_err(|error| format!("taking the service lock: {error}"))?;
    super::check_predecessor(&dir)?;
    // runx says it's on once its port serves, token and all: what a runx
    // that ended without going off left says nothing until then.
    for name in ["state.json", LINK] {
        if let Err(error) = std::fs::remove_file(dir.join(name))
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(format!("clearing stale service state: {error}"));
        }
    }
    drop(transition);
    // While it serves, stores' connections are held between the calls that
    // reach them, and as it ends, however it ends, each is let go.
    let _holding = runx_runtime::Holding::begin();
    // Each served workspace's store, held open while it's served, from
    // before anything can read it: a view, a command, a pass or what waits
    // on the person never opens it again.
    let mut stores: BTreeMap<WorkspaceLocation, Arc<runx_runtime::KernelStore>> = BTreeMap::new();
    let _ = hold_stores(&mut stores, &workspaces(&dir).unwrap_or_default());
    let listener = listen(&dir)?;
    let port_number = listener
        .local_addr()
        .map_err(|error| error.to_string())?
        .port();
    let mut model = Some(crate::local_model::Keeper::start(
        &dir,
        workspace.env().clone(),
        workspace.cwd().to_path_buf(),
    ));
    let simulating = sim;
    let mut sim = sim.then(|| Sim::start(&dir)).transpose()?;
    let provider_clock = if simulating {
        runx_runtime::simulation::SimulationProvider::configured(workspace)?
    } else {
        None
    };
    let mut state = Bell {
        home: dir.clone(),
        max_active,
        ..Bell::default()
    };
    super::troubles::restore(&mut state);
    let bell = Arc::new((Mutex::new(state), Condvar::new()));
    // What another process commits, a person edits and a driver's end are
    // heard from the OS: what every served workspace's views read that
    // nothing in this process tells of.
    let watch = crate::watch::Watch::new(
        workspace.paths().config_file(),
        workspace.paths().home().to_path_buf(),
    );
    // Each served workspace's loops as last listed, listed again once its
    // store or its loops' files moved: what a turn serves, and what a
    // webhook's token is looked up in.
    let listings: Listings = Arc::default();
    let policy = runx_runtime::link::BrowserPolicy::load(workspace);
    let port = serve_port(
        workspace,
        listener,
        &bell,
        &dir,
        Arc::new(watch.answerer()),
        Arc::clone(&listings),
        policy.clone(),
    )?;
    // Whoever watches a view hears it moved as each run records what it does,
    // in any store this process writes, and as each driver here begins and
    // ends, not only as the pass driving it ends: the views that read what
    // moved, and those whose reads of that store aren't known.
    // What waits on the person is read again on the turn after.
    let stores_moved = Arc::new(AtomicBool::new(true));
    let moved_here = port.teller();
    let heard = Arc::clone(&stores_moved);
    runx_runtime::KernelStore::on_moved(move |path, wrote| {
        heard.store(true, Ordering::Relaxed);
        moved_here(runx_runtime::adapters::mcp::Moved::Streams(
            runx_runtime::KernelStore::key_of(path),
            wrote.to_vec(),
        ));
    });
    // What the OS tells of, as a commit here does, and a turn after it.
    {
        let (told, moved, ringer) = (port.teller(), Arc::clone(&stores_moved), Arc::clone(&bell));
        watch.hear(move |heard| heard_from_os(heard, &told, &moved, &ringer));
    }
    let fingerprint = policy.fingerprint();
    let serving = Serving {
        draining: false,
        link_policy_error: fingerprint.as_ref().err().cloned(),
        link_policy: fingerprint.ok(),
        pid: std::process::id(),
        port: port_number,
        started_at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        sim: simulating,
    };
    write_atomic(
        &dir.join("state.json"),
        &serde_json::to_vec_pretty(&serving).map_err(|error| error.to_string())?,
    )?;
    log(&format!("on, process {}, port {port_number}", serving.pid));
    // Heard from once it's on: watching what it serves waits on nothing of
    // its coming on.
    watch.serve(&stores);
    recover_runs(workspace, &bell);
    // The link: served, or the relay's connection, held while runx is on, and
    // a session of the port's control server for each linked client's.
    let link = {
        let home = workspace.clone();
        runx_runtime::link::hold(
            &port,
            workspace.clone(),
            dir.join(LINK),
            Arc::new(move || crate::person::actor(&home)),
            Arc::new(|line: &str| log(line)),
            APP,
            policy,
        )
    };
    // runx weighs the skills it bundles once a process; doing it now spares
    // the first read of runx://skills the wait. A failure here is the view's
    // to say when it's read.
    std::thread::spawn(|| {
        let _weighed = runx_runtime::bundled_skills();
    });
    let binary = Binary::now();
    let mut served: BTreeMap<Key, Served> = BTreeMap::new();
    runx_runtime::adapters::javascript::keep_a_spare_worker();
    let attention = attender(workspace.clone(), link.clone());
    // What every view was last told it all moved for, and what tells a store's
    // views it moved.
    let mut told: Option<Told> = None;
    let tell = port.teller();
    // When what no read asked for was last let go.
    let mut swept_at: Option<DateTime<Utc>> = None;
    // Each feed being read, by its loop, and the word that stops it.
    let mut readers: BTreeMap<(Key, Feed), Arc<AtomicBool>> = BTreeMap::new();
    // What each loop's pass found, sent before it rings the bell.
    let (found, ended) = std::sync::mpsc::channel::<(Key, PassEnd)>();
    let take_ended = |served: &mut BTreeMap<Key, Served>| {
        let now = runx_loops::now();
        for (key, next) in ended.try_iter() {
            if let Some(entry) = served.get_mut(&key) {
                entry.ended(next, now, simulating);
            }
        }
    };
    let in_pass = |served: &BTreeMap<Key, Served>| served.values().any(|entry| entry.in_pass);
    let mut rung = true;
    // When the next connection is kept alive, read as it starts and each
    // time one is made or refreshed.
    let mut connections_moved = true;
    let mut keep_alive: Option<DateTime<Utc>> = None;
    let keeping = Arc::new(AtomicBool::new(false));
    // With just one slot, a due loop and a queued run take turns.
    let mut prefer_run = false;
    // When it last ran, as the last runx here noted it, then as this one
    // turns; and when this one last noted it.
    let mut ran_at = last_alive(&dir);
    let mut noted_at: Option<DateTime<Utc>> = None;
    // When it last looked for a session whose process left it open.
    let mut sessions_at: Option<DateTime<Utc>> = None;
    let mut clock_problem: Option<String> = None;
    loop {
        let now = Utc::now();
        if let Some(from) = ran_at.filter(|ran_at| away_between(*ran_at, now)) {
            log(&format!(
                "wasn't running from {} until now",
                from.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            ));
            if let Ok(mut state) = bell.0.lock() {
                state.away = Some((from, now));
            }
        }
        ran_at = Some(now);
        if noted_at.is_none_or(|noted_at| {
            (now - noted_at)
                .to_std()
                .is_ok_and(|since| since >= MOST_WAIT)
        }) {
            let _ = std::fs::write(dir.join(ALIVE), runx_loops::stamp(now));
            noted_at = Some(now);
        }
        // A session's process can end without a word, killed or crashed, so
        // what it left open is looked for while runx is on, not only as it
        // starts (surface.md section 4).
        if sessions_at.is_none_or(|sessions_at| {
            (now - sessions_at)
                .to_std()
                .is_ok_and(|since| since >= MOST_WAIT)
        }) {
            // Initial startup already selected standalone submissions.
            // Retry transient discovery failures on the same bounded sweep.
            if sessions_at.is_some() {
                recover_runs(workspace, &bell);
            }
            recover_sessions(workspace, &bell);
            sessions_at = Some(now);
        }
        take_ended(&mut served);
        // A store this process commits to tells its views as it commits, and
        // the OS tells of the rest: what another process committed, a driver
        // that began or ended, a file a person edits. Every view is told it
        // all moved when what runx keeps of itself moved (what it serves,
        // its troubles, the link, sim mode's clock), the day turned or a
        // loop's time came; and a view whose deadline came is told as a turn
        // passes.
        let state = own_state(&dir);
        let day = runx_loops::home::day_of(now);
        let at = runx_loops::now();
        let mut attend = stores_moved.swap(false, Ordering::Relaxed);
        if told
            .as_ref()
            .is_none_or(|told| told.stale(&state, &day, at, &served))
        {
            port.changed();
            attend = true;
            told = Some(Told {
                state,
                day,
                at,
                served: served.keys().cloned().collect(),
            });
        }
        tell(runx_runtime::adapters::mcp::Moved::Observed);
        // What no read of a served store asked for in this longest wait or
        // the one before is let go, so a model nothing reads holds no memory.
        // It frees memory, and changes nothing anyone sees.
        if swept_at.is_none_or(|swept_at| {
            (now - swept_at)
                .to_std()
                .is_ok_and(|since| since >= MOST_WAIT)
        }) {
            swept_at = Some(now);
            for store in stores.values() {
                store.sweep();
            }
            runx_runtime::sweep_held();
        }
        link.kick();
        // What waits on the person is worked out again, apart, when a store
        // moved, anything did, or its deadline came.
        attend |= attention
            .deadline
            .lock()
            .ok()
            .and_then(|deadline| *deadline)
            .is_some_and(|deadline| deadline <= std::time::SystemTime::from(at));
        if attend {
            let _ = attention.ring.send(());
        }
        if !holds_home(&dir, &lock)
            && let Ok(mut state) = bell.0.lock()
        {
            log("its home is gone: going off");
            state.off = true;
            bell.1.notify_all();
        }
        if off(&bell) {
            super::retire_link(&dir)?;
            drain(&bell);
            // Each run that ends rings the bell as it lets go.
            pause(&bell, OFF_GRACE, |state| state.active == 0);
            if active(&bell) {
                log("off: a run still being driven is left for recovery");
            }
            if sim.take().is_some() {
                runx_runtime::stand_clock_at(None);
            }
            break;
        }
        // A new runx binary takes over once no pass and no answered run is
        // in hand, so nothing runs on a half-upgraded runx; a run being
        // driven stops before its next step, and it and the waiting runs are
        // records it drives on.
        let upgrading = binary.changed();
        if upgrading {
            super::retire_link(&dir)?;
        }
        if upgrading && drain(&bell) {
            log(
                "a new runx binary is in place: it starts once each run being driven ends the step it's in",
            );
        }
        if upgrading && !active(&bell) {
            super::clear_serving(&dir)?;
            log("a new runx binary is in place: starting it");
            // The model runx serves stops, and the new runx starts it.
            if let Some(model) = model.take() {
                model.stop();
            }
            drop(lock);
            return Err(binary.replace(sim.is_some()));
        }
        if prefer_run && dispatch_run(&bell) {
            prefer_run = false;
        }
        if !upgrading && let Some(listed) = loops_listed(&dir, &bell, &listings) {
            let now = runx_loops::now();
            served.retain(|key, entry| entry.in_pass || listed.contains_key(key));
            let locations = listed
                .keys()
                .map(|(location, _)| location.clone())
                .collect::<Vec<_>>();
            // Heard as what it serves changes: a turn never waits on hearing.
            if hold_stores(&mut stores, &locations) {
                watch.serve(&stores);
            }
            // Each feed a served loop takes events from is read on its own;
            // a feed no loop takes any longer stops after its read.
            let feeding = listed
                .iter()
                .flat_map(|(key, feeds)| feeds.iter().map(|feed| (key.clone(), feed.clone())))
                .collect::<BTreeSet<_>>();
            let readers_before = readers.len();
            readers.retain(|reading, stop: &mut Arc<AtomicBool>| {
                let keep = feeding.contains(reading);
                if !keep {
                    stop.store(true, Ordering::Release);
                    let ((location, name), feed) = reading;
                    super::troubles::troubled(
                        &bell,
                        location,
                        Some(name),
                        Some((feed, None)),
                        None,
                    );
                }
                keep
            });
            // A feed stopped hears it on the bell it waits on.
            if readers.len() < readers_before {
                bell.1.notify_all();
            }
            if provider_clock.is_none() {
                for reading in &feeding {
                    if !readers.contains_key(reading) {
                        let stop = Arc::new(AtomicBool::new(false));
                        readers.insert(reading.clone(), Arc::clone(&stop));
                        read_feed(reading.clone(), Arc::clone(&bell), stop);
                    }
                }
            }
            for key in listed.into_keys() {
                let entry = served.entry(key).or_insert(Served {
                    in_pass: false,
                    next: now,
                });
                if rung {
                    entry.next = entry.next.min(now);
                }
            }
            if sim.is_none() {
                let mut due: Vec<_> = served
                    .iter_mut()
                    .filter(|(_, entry)| !entry.in_pass && entry.next <= now)
                    .collect();
                due.sort_by_key(|(_, entry)| entry.next);
                for (key, entry) in due {
                    let Some(slot) = ActiveRun::start_pass(&bell) else {
                        break;
                    };
                    entry.started();
                    prefer_run = true;
                    pass(key.clone(), slot, found.clone());
                }
            }
            // Drain the simulated provider and its feed pages before jumping
            // to a later instant. A wall-time feed reader may not have taken
            // these events yet, even if the provider has delivered them.
            if let Some(sim) = sim.as_mut() {
                let held = sim.holding();
                let idle = !in_pass(&served) && (!active(&bell) || provider_clock.is_none());
                let holding = idle && sim.holds(workspace, now)?;
                if holding != held {
                    port.changed();
                }
                let mut provider_due = None;
                if let Some(provider) = &provider_clock
                    && idle
                    && !holding
                {
                    let synced = provider
                        .settle(sim.at.timestamp_millis())
                        .and_then(|due| {
                            due.map(|millis| {
                                DateTime::from_timestamp_millis(millis).ok_or_else(|| {
                                    "simulation provider returned a deadline past any time"
                                        .to_owned()
                                })
                            })
                            .transpose()
                        })
                        .and_then(|due| {
                            take_sim_feeds(&feeding, &mut served, sim.at)?;
                            Ok(due)
                        });
                    match synced {
                        Ok(due) => {
                            provider_due = due;
                            clock_problem.take();
                        }
                        Err(why) => {
                            if clock_problem.as_ref() != Some(&why) {
                                log(&format!("simulation clock held: {why}"));
                            }
                            clock_problem = Some(why);
                        }
                    }
                }
                let loop_due = served
                    .iter()
                    .filter(|(_, entry)| !entry.in_pass && entry.next < DateTime::<Utc>::MAX_UTC)
                    .min_by_key(|(_, entry)| entry.next)
                    .map(|(key, entry)| (key.clone(), entry.next));
                let next = loop_due
                    .as_ref()
                    .map(|(_, due)| *due)
                    .into_iter()
                    .chain(provider_due)
                    .min();
                sim.expect(next)?;
                // Holding, the clock stands where it is (the provider is
                // settled only while it moves), and a loop passes only when
                // it's due by then: as the person's own wake or answer makes
                // it, when they act on what holds it.
                if idle && clock_problem.is_none() {
                    if let Some(provider_time) = provider_due
                        && loop_due.as_ref().is_none_or(|(_, at)| *at >= provider_time)
                    {
                        sim.advance(provider_time)?;
                    } else if let Some((key, due)) = loop_due
                        && (!holding || due <= sim.at)
                        && let Some(slot) = ActiveRun::start_pass(&bell)
                    {
                        sim.advance(due)?;
                        if let Some(entry) = served.get_mut(&key) {
                            entry.started();
                        }
                        prefer_run = true;
                        pass(key, slot, found.clone());
                    }
                }
            }
        }
        while dispatch_run(&bell) {
            prefer_run = false;
        }
        // The next loop due, and the first instant a view held, or what
        // waits on the person, shows something else with nothing moving.
        let shown_until = port
            .deadline()
            .into_iter()
            .chain(
                attention
                    .deadline
                    .lock()
                    .ok()
                    .and_then(|deadline| *deadline),
            )
            .min()
            .map(DateTime::<Utc>::from);
        // Each connection is kept alive before its idle window closes, on a
        // thread of its own, which rings the bell as it ends.
        if std::mem::take(&mut connections_moved) {
            keep_alive = keep_alive_next(workspace);
        }
        if keep_alive.is_some_and(|at| at <= Utc::now()) && !keeping.swap(true, Ordering::AcqRel) {
            keep_alive = None;
            let (home, keeping, bell) =
                (workspace.clone(), Arc::clone(&keeping), Arc::clone(&bell));
            std::thread::spawn(move || {
                keep_connections_alive(&home);
                keeping.store(false, Ordering::Release);
                let (state, signal) = &*bell;
                if let Ok(mut state) = state.lock() {
                    state.connections = true;
                }
                signal.notify_all();
            });
        }
        let earliest = served
            .values()
            .filter(|entry| !entry.in_pass)
            .map(|entry| entry.next)
            .chain(shown_until)
            .chain(keep_alive)
            .min();
        // In sim mode nothing waits on the wall clock: the next due time is
        // taken at once, unless a pass is in hand, the person has something
        // to answer, or nothing is due, when it waits for the bell.
        let (state, signal) = &*bell;
        let held = state.lock().map_err(|_| "its bell broke".to_owned())?;
        let wait = match &sim {
            _ if !held.can_start() => MOST_WAIT,
            Some(_) if clock_problem.is_some() => StdDuration::from_secs(1),
            Some(sim)
                if !in_pass(&served)
                    && !sim.holding()
                    && sim.next.is_some()
                    && (provider_clock.is_none() || held.active == 0) =>
            {
                StdDuration::ZERO
            }
            Some(_) => MOST_WAIT,
            None => earliest
                .map(|next| (next - Utc::now()).to_std().unwrap_or(StdDuration::ZERO))
                .unwrap_or(MOST_WAIT)
                .min(MOST_WAIT),
        };
        let mut held = signal
            .wait_timeout_while(held, wait, |bell| {
                !bell.rung
                    && !bell.heard
                    && !bell.dispatch_changed
                    && !bell.connections
                    && !bell.off
                    && bell.due.is_empty()
            })
            .map_err(|_| "its bell broke".to_owned())?
            .0;
        rung = std::mem::take(&mut held.rung);
        connections_moved |= std::mem::take(&mut held.connections);
        held.heard = false;
        held.dispatch_changed = false;
        let now = runx_loops::now();
        for key in std::mem::take(&mut held.due) {
            if let Some(entry) = served.get_mut(&key) {
                entry.next = entry.next.min(now);
            }
        }
    }
    if let Some(model) = model.take() {
        model.stop();
    }
    drop(watch);
    super::clear_serving(&dir)?;
    log("off");
    Ok(String::new())
}

/// Whether `lock`, the file this runx locked, is still its home's lock: a
/// home removed, or put back new, has none of this runx's.
fn holds_home(dir: &Path, lock: &std::fs::File) -> bool {
    let Ok(there) = std::fs::metadata(dir.join("lock")) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        lock.metadata()
            .is_ok_and(|held| (held.dev(), held.ino()) == (there.dev(), there.ino()))
    }
    #[cfg(not(unix))]
    {
        // Here a file held open can't be removed or replaced, so its being
        // there is enough.
        let _ = (lock, there);
        true
    }
}

/// When the always-on runx in `dir` last noted it was running.
fn last_alive(dir: &Path) -> Option<DateTime<Utc>> {
    let noted = std::fs::read_to_string(dir.join(ALIVE)).ok()?;
    DateTime::parse_from_rfc3339(noted.trim())
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

/// Whether runx wasn't running between `ran_at`, when it last was, and `now`.
fn away_between(ran_at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    (now - ran_at)
        .to_std()
        .is_ok_and(|since| since > AWAY_AFTER)
}

/// The runx binary this process runs, as it was on disk when it started.
struct Binary {
    path: Option<PathBuf>,
    stamp: Option<(std::time::SystemTime, u64)>,
}

impl Binary {
    fn stamp(path: &Path) -> Option<(std::time::SystemTime, u64)> {
        let metadata = std::fs::metadata(path).ok()?;
        Some((metadata.modified().ok()?, metadata.len()))
    }

    fn now() -> Self {
        let path = std::env::current_exe().ok();
        let stamp = path.as_deref().and_then(Self::stamp);
        Self { path, stamp }
    }

    /// Whether the binary on disk is no longer the one this process runs.
    fn changed(&self) -> bool {
        match (&self.path, &self.stamp) {
            (Some(path), Some(stamp)) => Self::stamp(path).is_some_and(|now| now != *stamp),
            _ => false,
        }
    }

    /// Run the new binary in this process's place, as `runx on --foreground`,
    /// in sim mode when this one is. Returns only why it couldn't.
    fn replace(&self, sim: bool) -> String {
        let Some(path) = &self.path else {
            return "runx can't find its own binary to start the new one".to_owned();
        };
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            let error = std::process::Command::new(path)
                .args(["on", "--foreground"])
                .args(sim.then_some("--sim"))
                .exec();
            format!("starting the new runx: {error}")
        }
        #[cfg(not(unix))]
        {
            let _ = (path, sim);
            "runx can't take over in place here: run `runx off` and `runx on`".to_owned()
        }
    }
}

/// How long `off` lets the wake a pass is in reach a suspension or its end.
const OFF_GRACE: StdDuration = StdDuration::from_secs(30);

/// A loop the host serves: whether a pass of it is in hand, and when it's
/// next due.
pub(super) struct Served {
    in_pass: bool,
    pub(super) next: DateTime<Utc>,
}

impl Served {
    fn started(&mut self) {
        self.in_pass = true;
        // Keep any new wake signaled during the pass, even when the pass
        // had already decided when it would next need to run.
        self.next = DateTime::<Utc>::MAX_UTC;
    }

    /// Its pass ended: a failed one, or one that found nothing next, is
    /// looked at again within the longest wait. In sim mode, where time
    /// moves only to what's due, one that found nothing next is due again
    /// only when rung; a failed one is still tried again.
    fn ended(&mut self, end: PassEnd, now: DateTime<Utc>, simulating: bool) {
        self.in_pass = false;
        let again = now + chrono::Duration::from_std(MOST_WAIT).unwrap_or(chrono::Duration::MAX);
        let next = match end {
            PassEnd::Retry(Some(next)) => next.min(again),
            PassEnd::Retry(None) => again,
            PassEnd::Next(Some(next)) => next,
            PassEnd::Next(None) if simulating => DateTime::<Utc>::MAX_UTC,
            PassEnd::Next(None) => again,
        };
        self.next = self.next.min(next);
    }
}

/// Tell what the OS heard: whoever watches a view it moves, and a turn
/// after, so what waits on the person is read again on it. A loop whose own
/// file moved is passed; anything moving passes every loop. A path that
/// can't be heard is a trouble until it can.
fn heard_from_os(
    heard: crate::watch::Heard,
    tell: &impl Fn(runx_runtime::adapters::mcp::Moved),
    moved: &AtomicBool,
    bell: &Ringer,
) {
    use crate::watch::Heard;
    use runx_runtime::adapters::mcp::Moved;
    let (state, signal) = &**bell;
    match heard {
        Heard::Store(key) => tell(Moved::Store(key)),
        Heard::Files {
            key,
            location,
            loops,
        } => {
            tell(Moved::Files(key));
            if let Ok(mut state) = state.lock() {
                state
                    .due
                    .extend(loops.into_iter().map(|name| (location.clone(), name)));
            }
        }
        Heard::Anything => {
            tell(Moved::Anything);
            if let Ok(mut state) = state.lock() {
                state.rung = true;
            }
        }
        Heard::Watched {
            workspace,
            path,
            refused,
        } => {
            if let Some(why) = &refused {
                log(&format!("can't hear {} change: {why}", path.display()));
            }
            unheard(bell, &workspace, &path, refused);
            return;
        }
    }
    moved.store(true, Ordering::Relaxed);
    if let Ok(mut state) = state.lock() {
        state.heard = true;
    }
    signal.notify_all();
}

#[cfg(test)]
mod tests {
    use super::away_between;

    #[test]
    fn a_continuation_retry_keeps_an_earlier_independent_deadline() {
        let now = chrono::Utc::now();
        let sooner = now + chrono::Duration::seconds(1);
        let mut served = super::Served {
            in_pass: false,
            next: now,
        };
        served.started();
        served.ended(super::PassEnd::Retry(Some(sooner)), now, false);
        assert_eq!(served.next, sooner);
        served.started();
        served.ended(super::PassEnd::Retry(None), now, true);
        assert!(served.next > now && served.next <= now + chrono::Duration::seconds(60));
    }

    #[test]
    fn it_wasnt_running_once_its_last_note_is_older_than_any_turn_of_its_loop() {
        let now = chrono::Utc::now();
        assert!(!away_between(now - chrono::Duration::seconds(170), now));
        assert!(away_between(now - chrono::Duration::seconds(181), now));
        // A clock set back never reads as time away.
        assert!(!away_between(now + chrono::Duration::hours(1), now));
    }
}
