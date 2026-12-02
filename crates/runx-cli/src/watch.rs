//! What the always-on hears from the OS's file events, so nothing a view
//! shows, and no loop's pass, waits on a clock (workspace-model.md, "Every
//! input has an owner that tells"). For each workspace it serves: the files
//! a person edits (its loops' files, its skills, its connectors, what a
//! registry added to it), its store's files, which every commit writes, the
//! locks of its runs' drivers in other processes, and the file its runs keep
//! memory in; and the home's config. A driver here tells of itself as it
//! begins and ends. One killed mid-run leaves its lock file as it was, so
//! each lock another process holds is waited on, and its release heard
//! however the driver ended.
//! What a file's event says is only where to look: what was committed is
//! read from the store itself, its position or its data version, so nothing
//! that only opens and closes a store's file tells of anything.
//!
//! One thread hears. Each burst the OS gives is taken whole, and each
//! workspace it touched observed once. The workspaces are locked before the
//! OS's watcher, and both are let go before anything heard is told. The
//! watch ends with the always-on: its thread and the OS's watcher are let go
//! as it's dropped, so nothing is heard or told after.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use notify::{
    Config, Event, EventKindMask, PathOp, RecommendedWatcher, RecursiveMode, WatchPathConfig,
    Watcher,
};
use runx_loops::LoopName;
use runx_runtime::{KernelStore, KernelStoreError, MemoryFile, WorkspaceEnv, WorkspaceLocation};

/// What the watch heard, for the always-on to tell.
pub(crate) enum Heard {
    /// A store moved with nothing in this process telling of it, by its key:
    /// another process committed to it, a driver of its runs there began or
    /// ended,
    /// or something committed to the file its runs keep memory in.
    Store(String),
    /// A file a person edits moved in the workspace at `location`, whose
    /// store has `key`, and the loops whose own files moved among them.
    Files {
        key: String,
        location: WorkspaceLocation,
        loops: BTreeSet<LoopName>,
    },
    /// Anything may have moved: the home's config, or what the OS says it
    /// couldn't give.
    Anything,
    /// `path`, for the workspace at `workspace`, is heard again, or isn't,
    /// and why: a trouble the person sees until it is.
    Watched {
        workspace: PathBuf,
        path: PathBuf,
        refused: Option<String>,
    },
}

/// What the watch's thread is given.
enum Message {
    /// What the OS gave.
    Event(notify::Result<Event>),
    /// The driver whose lock has this name let go of it, in the workspace at
    /// the location.
    Released(WorkspaceLocation, String),
    /// That lock couldn't be waited on, and why.
    Unwaited(WorkspaceLocation, String, String),
    /// A command was answered here, which may have chosen another file for
    /// a workspace's runs to keep memory in.
    Answered,
    /// What taking a workspace heard, told from the watch's thread.
    Heard(Heard),
    /// The watch ends: nothing more is heard or told.
    End,
}

/// The always-on's ears: what it serves, the OS's watcher of it, and what
/// it heard before its thread began hearing.
pub(crate) struct Watch {
    shared: Arc<Shared>,
    receiver: Mutex<Option<Receiver<Message>>>,
    /// The thread hearing, once it's begun.
    hearing: Mutex<Option<std::thread::JoinHandle<()>>>,
}

struct Shared {
    /// The OS's watcher, or why there's none.
    watcher: Mutex<Result<RecommendedWatcher, String>>,
    held: Mutex<Held>,
    sender: Sender<Message>,
    /// The home's config, and the home it's in.
    config: PathBuf,
    home: PathBuf,
}

/// Every workspace held, and what's watched for them.
#[derive(Default)]
struct Held {
    /// Whether it serves yet: nothing is watched before its first serve.
    serving: bool,
    workspaces: BTreeMap<WorkspaceLocation, Workspace>,
    /// Each path watched now, and how.
    watching: BTreeMap<PathBuf, RecursiveMode>,
    /// Each path the OS refused, until it's watched, with the workspace it's
    /// for.
    refused: BTreeMap<PathBuf, PathBuf>,
    /// The file each workspace's runs keep memory in, by its path as the
    /// memory view names it, held.
    memories: BTreeMap<PathBuf, Memory>,
}

/// A file runs keep memory in, held, with the workspace whose trouble it is
/// that it can't be read, and why, until it can.
struct Memory {
    file: MemoryFile,
    workspace: PathBuf,
    unheard: Option<String>,
}

/// A workspace served, by where its inputs are, and what was last observed
/// of its store.
struct Workspace {
    key: String,
    store: Arc<KernelStore>,
    env: BTreeMap<String, String>,
    root: PathBuf,
    /// Where it's run from, which holds `loops/`.
    cwd: PathBuf,
    loops: PathBuf,
    skills: PathBuf,
    connectors: Option<PathBuf>,
    project: PathBuf,
    drivers: PathBuf,
    added: [PathBuf; 2],
    /// The store's file's name, which its journal's names begin with.
    store_file: OsString,
    /// The file its runs keep memory in, as its store last said: as the
    /// memory view names it, and where it really is.
    memory: Option<(PathBuf, PathBuf)>,
    /// The store's position and the drivers in other processes holding
    /// their locks, as last observed.
    position: u64,
    driven: BTreeSet<String>,
    /// The driver locks waited on, and those that couldn't be.
    waited: BTreeSet<String>,
    unwaited: BTreeSet<String>,
    /// Why its store couldn't be observed, until it can.
    unobserved: Option<String>,
}

/// What moving `path` says of one workspace.
#[derive(Default)]
struct Hit {
    /// Its store's files or its drivers' locks: what's observed of it.
    observe: bool,
    /// A file a person edits, and the loop it's the file of.
    files: bool,
    loop_name: Option<LoopName>,
    /// A directory heard came or went.
    layout: bool,
    /// The file its runs keep memory in.
    memory: bool,
}

/// What one observation found.
#[derive(Default)]
struct Observed {
    /// The store moved with nothing here telling of it.
    moved: bool,
    /// Its runs keep memory in another file now.
    chose: bool,
}

/// What a burst of messages heard, before it's acted on.
#[derive(Default)]
struct Burst {
    anything: bool,
    answered: bool,
    observe: BTreeSet<WorkspaceLocation>,
    files: BTreeMap<WorkspaceLocation, BTreeSet<LoopName>>,
    layout: BTreeSet<WorkspaceLocation>,
    /// Each directory that came or went, heard again from where it is now.
    relaid: BTreeSet<PathBuf>,
    /// Each memory file heard, as the memory view names it.
    memory: BTreeSet<PathBuf>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where `path` really is, or `path` while it isn't there.
fn real(path: PathBuf) -> PathBuf {
    path.canonicalize().unwrap_or(path)
}

impl Watch {
    /// What will watch the home's `config`, in `home`, and each workspace
    /// it's given to serve, from its first [`Watch::serve`], so nothing is
    /// watched before runx says it's on. What it hears waits until
    /// [`Watch::hear`] tells it.
    pub(crate) fn new(config: PathBuf, home: PathBuf) -> Self {
        let (sender, receiver) = channel();
        let events = sender.clone();
        let watcher = RecommendedWatcher::new(
            move |event| {
                let _ = events.send(Message::Event(event));
            },
            // Only what changes a file: a read of one is never heard, so what
            // runx reads to tell of a change tells of nothing more.
            Config::default().with_event_kinds(EventKindMask::CORE),
        )
        .map_err(|error| error.to_string());
        let shared = Arc::new(Shared {
            watcher: Mutex::new(watcher),
            held: Mutex::default(),
            sender,
            config: real(config),
            home: real(home),
        });
        Self {
            shared,
            receiver: Mutex::new(Some(receiver)),
            hearing: Mutex::default(),
        }
    }

    /// Tell `tell` what's heard, from a thread of its own, from what was
    /// heard first: once.
    pub(crate) fn hear(&self, tell: impl FnMut(Heard) + Send + 'static) {
        if let Some(receiver) = locked(&self.receiver).take() {
            let hearing = Arc::clone(&self.shared);
            *locked(&self.hearing) = Some(std::thread::spawn(move || {
                hear(&hearing, &receiver, tell);
            }));
        }
    }

    /// Hear each of `stores`' workspaces, and no other, and the home's
    /// config. One newly held is observed as it stands, and told of only as
    /// it moves from there; its views, which may have been read before it
    /// was held, are told once as it's held.
    pub(crate) fn serve(&self, stores: &BTreeMap<WorkspaceLocation, Arc<KernelStore>>) {
        let mut held = self.shared.held();
        if held.serving && held.workspaces.keys().eq(stores.keys()) {
            return;
        }
        held.serving = true;
        held.workspaces
            .retain(|location, _| stores.contains_key(location));
        let mut heard = Vec::new();
        for (location, store) in stores {
            if held.workspaces.contains_key(location) {
                continue;
            }
            match WorkspaceEnv::load_located(location) {
                Ok(workspace) => {
                    let workspace = Workspace::of(
                        location,
                        &workspace,
                        Arc::clone(store),
                        &self.shared.sender,
                        &mut heard,
                    );
                    heard.push(Heard::Store(workspace.key.clone()));
                    heard.push(Heard::Files {
                        key: workspace.key.clone(),
                        location: location.clone(),
                        loops: BTreeSet::new(),
                    });
                    held.workspaces.insert(location.clone(), workspace);
                }
                Err(why) => heard.push(Heard::Watched {
                    workspace: location.workspace.clone(),
                    path: location.workspace.clone(),
                    refused: Some(why.to_string()),
                }),
            }
        }
        held.hold_memories(&mut heard);
        self.shared.sync(&mut held, &BTreeSet::new(), &mut heard);
        drop(held);
        self.shared.heard(heard);
    }

    /// What says a command was answered here.
    pub(crate) fn answerer(&self) -> impl Fn() + Send + Sync + 'static {
        let sender = self.shared.sender.clone();
        move || {
            let _ = sender.send(Message::Answered);
        }
    }
}

impl Drop for Watch {
    /// The thread ends before the burst in hand is acted on, then the OS's
    /// watcher is let go, and every workspace held with it.
    fn drop(&mut self) {
        let _ = self.shared.sender.send(Message::End);
        if let Some(hearing) = locked(&self.hearing).take() {
            let _ = hearing.join();
        }
        *locked(&self.shared.watcher) = Err("the watch ended".to_owned());
        *self.shared.held() = Held::default();
    }
}

impl Shared {
    fn held(&self) -> MutexGuard<'_, Held> {
        locked(&self.held)
    }

    /// Tell `heard` from the watch's thread.
    fn heard(&self, heard: Vec<Heard>) {
        for heard in heard {
            let _ = self.sender.send(Message::Heard(heard));
        }
    }

    /// Have the OS watch what every workspace held wants heard, and the
    /// home's config: each directory watched once, recursively when any
    /// wants it so, and each in `relaid` watched again where it is now.
    fn sync(&self, held: &mut Held, relaid: &BTreeSet<PathBuf>, heard: &mut Vec<Heard>) {
        let mut wanted: BTreeMap<PathBuf, (RecursiveMode, PathBuf)> = BTreeMap::new();
        if let Some(dir) = self.config.parent() {
            wanted.insert(
                dir.to_path_buf(),
                (RecursiveMode::NonRecursive, self.home.clone()),
            );
        }
        for (location, workspace) in &held.workspaces {
            for (path, mode) in workspace.wanted() {
                wanted
                    .entry(path)
                    .and_modify(|(held, _)| *held = (*held).min(mode))
                    .or_insert((mode, location.workspace.clone()));
            }
        }
        let mut watcher = locked(&self.watcher);
        match &mut *watcher {
            Ok(watcher) => {
                let mut ops = Vec::new();
                for (path, mode) in held.watching.clone() {
                    if relaid.contains(&path)
                        || wanted.get(&path).map(|(mode, _)| *mode) != Some(mode)
                    {
                        ops.push(PathOp::unwatch(path.clone()));
                        held.watching.remove(&path);
                    }
                }
                let watched = wanted
                    .iter()
                    .filter(|(path, _)| !held.watching.contains_key(*path))
                    .map(|(path, (mode, workspace))| (path.clone(), *mode, workspace.clone()))
                    .collect::<Vec<_>>();
                ops.extend(watched.iter().map(|(path, mode, _)| {
                    PathOp::Watch(path.clone(), WatchPathConfig::new(*mode))
                }));
                // One batch, which the OS's watcher applies at once: on macOS,
                // one rebuild of its stream. A path refused is said; a
                // directory that went is unwatched already.
                let mut refused: BTreeMap<PathBuf, String> = BTreeMap::new();
                while !ops.is_empty() {
                    match watcher.update_paths(ops) {
                        Ok(()) => break,
                        Err(error) => {
                            match error.origin {
                                Some(PathOp::Watch(path, _)) => {
                                    refused.insert(path, error.source.to_string());
                                }
                                Some(_) => {}
                                // Nothing it was given is heard.
                                None => {
                                    for (path, _, _) in &watched {
                                        refused.insert(path.clone(), error.source.to_string());
                                    }
                                }
                            }
                            ops = error.remaining;
                        }
                    }
                }
                for (path, mode, workspace) in watched {
                    match refused.remove(&path) {
                        None => {
                            held.watching.insert(path.clone(), mode);
                            // Said heard again for whom it was said refused.
                            if let Some(was) = held.refused.remove(&path) {
                                heard.push(Heard::Watched {
                                    workspace: was,
                                    path,
                                    refused: None,
                                });
                            }
                        }
                        Some(why) => {
                            if held
                                .refused
                                .insert(path.clone(), workspace.clone())
                                .is_none()
                            {
                                heard.push(Heard::Watched {
                                    workspace,
                                    path,
                                    refused: Some(why),
                                });
                            }
                        }
                    }
                }
            }
            Err(why) => {
                for (path, (_, workspace)) in &wanted {
                    if held
                        .refused
                        .insert(path.clone(), workspace.clone())
                        .is_none()
                    {
                        heard.push(Heard::Watched {
                            workspace: workspace.clone(),
                            path: path.clone(),
                            refused: Some(why.clone()),
                        });
                    }
                }
            }
        }
        // One refused that nothing wants any longer is no trouble.
        held.refused.retain(|path, workspace| {
            let wants = wanted.contains_key(path);
            if !wants {
                heard.push(Heard::Watched {
                    workspace: workspace.clone(),
                    path: path.clone(),
                    refused: None,
                });
            }
            wants
        });
    }
}

/// The watch's thread: each burst of messages taken whole, acted on once,
/// and what it heard told with nothing held.
fn hear(shared: &Shared, receiver: &Receiver<Message>, mut tell: impl FnMut(Heard)) {
    while let Ok(first) = receiver.recv() {
        let mut heard = Vec::new();
        {
            let mut held = shared.held();
            let mut burst = Burst::default();
            for message in std::iter::once(first).chain(receiver.try_iter()) {
                if matches!(message, Message::End) {
                    return;
                }
                burst.take(message, shared, &mut held, &mut heard);
            }
            burst.act(shared, &mut held, &mut heard);
        }
        for heard in heard {
            tell(heard);
        }
    }
}

impl Held {
    /// Hold the file each workspace's runs keep memory in, as each last
    /// said, and no other. One newly held is looked at as it stands, and
    /// told of only as it moves from there.
    fn hold_memories(&mut self, heard: &mut Vec<Heard>) {
        let named = self
            .workspaces
            .iter()
            .filter_map(|(location, workspace)| {
                Some((
                    workspace.memory.as_ref()?.0.clone(),
                    location.workspace.clone(),
                ))
            })
            .collect::<BTreeMap<_, _>>();
        self.memories.retain(|path, memory| {
            let wants = named.contains_key(path);
            if !wants && memory.unheard.is_some() {
                heard.push(Heard::Watched {
                    workspace: memory.workspace.clone(),
                    path: path.clone(),
                    refused: None,
                });
            }
            wants
        });
        for (path, workspace) in named {
            if let std::collections::btree_map::Entry::Vacant(vacant) =
                self.memories.entry(path.clone())
            {
                let memory = vacant.insert(Memory {
                    file: MemoryFile::at(path.clone()),
                    workspace,
                    unheard: None,
                });
                let _ = memory.moved(&path, heard);
            }
        }
    }
}

impl Memory {
    /// Whether the file at `path` moved since it last looked. One that
    /// can't be read is a trouble until it can, and tells of nothing.
    fn moved(&mut self, path: &Path, heard: &mut Vec<Heard>) -> bool {
        match self.file.moved() {
            Ok(moved) => {
                if self.unheard.take().is_some() {
                    heard.push(Heard::Watched {
                        workspace: self.workspace.clone(),
                        path: path.to_path_buf(),
                        refused: None,
                    });
                }
                moved
            }
            Err(why) => {
                if self.unheard.as_ref() != Some(&why) {
                    heard.push(Heard::Watched {
                        workspace: self.workspace.clone(),
                        path: path.to_path_buf(),
                        refused: Some(why.clone()),
                    });
                    self.unheard = Some(why);
                }
                false
            }
        }
    }
}

impl Burst {
    fn take(&mut self, message: Message, shared: &Shared, held: &mut Held, heard: &mut Vec<Heard>) {
        match message {
            Message::Event(Ok(event)) => {
                // Events the OS dropped: anything may have moved.
                self.anything |= event.need_rescan();
                for path in &event.paths {
                    self.path(path, shared, held);
                }
            }
            Message::Event(Err(error)) => {
                // What the OS couldn't give may have moved anything, and each
                // path it names is watched again.
                self.anything = true;
                let path = error.paths.first().cloned().unwrap_or_else(|| {
                    shared
                        .config
                        .parent()
                        .map_or_else(|| shared.home.clone(), Path::to_path_buf)
                });
                for path in error.paths.iter().chain([&path]) {
                    held.watching.remove(path);
                    self.relaid.insert(path.clone());
                }
                if held
                    .refused
                    .insert(path.clone(), shared.home.clone())
                    .is_none()
                {
                    heard.push(Heard::Watched {
                        workspace: shared.home.clone(),
                        path,
                        refused: Some(error.to_string()),
                    });
                }
            }
            Message::Released(location, name) => {
                if let Some(workspace) = held.workspaces.get_mut(&location) {
                    workspace.waited.remove(&name);
                }
                self.observe.insert(location);
            }
            Message::Unwaited(location, name, why) => {
                if let Some(workspace) = held.workspaces.get_mut(&location)
                    && workspace.unwaited.insert(name.clone())
                {
                    heard.push(Heard::Watched {
                        workspace: location.workspace.clone(),
                        path: workspace.drivers.join(format!("{name}.lock")),
                        refused: Some(why),
                    });
                }
            }
            Message::Answered => self.answered = true,
            Message::Heard(said) => heard.push(said),
            Message::End => {}
        }
    }

    /// What `path` moving says of the home and each workspace held.
    fn path(&mut self, path: &Path, shared: &Shared, held: &Held) {
        if path == shared.config {
            self.anything = true;
            return;
        }
        for (location, workspace) in &held.workspaces {
            let hit = workspace.hit(path);
            if hit.observe {
                self.observe.insert(location.clone());
            }
            if hit.files {
                self.files
                    .entry(location.clone())
                    .or_default()
                    .extend(hit.loop_name);
            }
            if hit.layout {
                self.layout.insert(location.clone());
                self.relaid.insert(path.to_path_buf());
            }
            if hit.memory
                && let Some((named, _)) = &workspace.memory
            {
                self.memory.insert(named.clone());
            }
        }
    }

    fn act(self, shared: &Shared, held: &mut Held, heard: &mut Vec<Heard>) {
        let mut observe = self.observe;
        if self.anything {
            heard.push(Heard::Anything);
            observe.extend(held.workspaces.keys().cloned());
        }
        let mut watch_again = self.answered || !self.layout.is_empty() || !self.relaid.is_empty();
        for location in &self.layout {
            if let Some(workspace) = held.workspaces.get_mut(location) {
                workspace.connectors = runx_runtime::workspace_connectors_dir(&workspace.cwd);
            }
        }
        if self.answered {
            for workspace in held.workspaces.values_mut() {
                workspace.memory = workspace.memory_file();
            }
        }
        for location in &observe {
            if let Some(workspace) = held.workspaces.get_mut(location) {
                let observed = workspace.observe(location, &shared.sender, heard);
                if observed.moved {
                    heard.push(Heard::Store(workspace.key.clone()));
                }
                watch_again |= observed.chose;
            }
        }
        for (location, loops) in self.files {
            if let Some(workspace) = held.workspaces.get(&location) {
                heard.push(Heard::Files {
                    key: workspace.key.clone(),
                    location,
                    loops,
                });
            }
        }
        if watch_again {
            held.hold_memories(heard);
        }
        for named in &self.memory {
            if let Some(memory) = held.memories.get_mut(named)
                && memory.moved(named, heard)
            {
                heard.push(Heard::Store(KernelStore::key_of(named)));
            }
        }
        if watch_again {
            shared.sync(held, &self.relaid, heard);
        }
    }
}

impl Workspace {
    /// The workspace `workspace` at `location`, kept in `store`, as it
    /// stands now.
    fn of(
        location: &WorkspaceLocation,
        workspace: &WorkspaceEnv,
        store: Arc<KernelStore>,
        sender: &Sender<Message>,
        heard: &mut Vec<Heard>,
    ) -> Self {
        let paths = workspace.paths();
        let root = real(paths.workspace().to_path_buf());
        let cwd = real(workspace.cwd().to_path_buf());
        let project = real(paths.project().to_path_buf());
        let mut held = Self {
            key: store.key(),
            env: workspace.env().clone(),
            loops: cwd.join(runx_loops::LOOPS_DIR),
            skills: root.join("skills"),
            connectors: runx_runtime::workspace_connectors_dir(&cwd),
            drivers: project.join("drivers"),
            added: [paths.added_skills(), paths.added_connectors()].map(real),
            store_file: store
                .path()
                .file_name()
                .map(OsStr::to_os_string)
                .unwrap_or_default(),
            root,
            cwd,
            project,
            store,
            memory: None,
            position: 0,
            driven: BTreeSet::new(),
            waited: BTreeSet::new(),
            unwaited: BTreeSet::new(),
            unobserved: None,
        };
        held.memory = held.memory_file();
        // What it holds now is what it's observed from, its drivers' locks
        // waited on: nothing of it is told until it moves from here.
        let _ = held.observe(location, sender, heard);
        held
    }

    /// The paths heard for it, and how: each directory there now.
    fn wanted(&self) -> Vec<(PathBuf, RecursiveMode)> {
        let mut wanted = vec![
            (self.root.clone(), RecursiveMode::NonRecursive),
            (self.project.clone(), RecursiveMode::NonRecursive),
        ];
        if self.cwd != self.root {
            wanted.push((self.cwd.clone(), RecursiveMode::NonRecursive));
        }
        let memory = self
            .memory
            .as_ref()
            .and_then(|(_, real)| real.parent())
            .map(Path::to_path_buf);
        let directories = [
            (Some(self.loops.clone()), RecursiveMode::NonRecursive),
            (Some(self.skills.clone()), RecursiveMode::Recursive),
            (self.connectors.clone(), RecursiveMode::Recursive),
            (Some(self.drivers.clone()), RecursiveMode::NonRecursive),
            (Some(self.added[0].clone()), RecursiveMode::Recursive),
            (Some(self.added[1].clone()), RecursiveMode::Recursive),
            (memory, RecursiveMode::NonRecursive),
        ];
        for (path, mode) in directories {
            if let Some(path) = path
                && path.is_dir()
            {
                wanted.push((path, mode));
            }
        }
        wanted
    }

    /// What `path` moving says of it.
    fn hit(&self, path: &Path) -> Hit {
        let mut hit = Hit::default();
        let name = path.file_name().unwrap_or_default();
        let parent = path.parent();
        // A store's file or its write-ahead log moving says to look at the
        // store, which says itself whether anything committed. The OS's
        // events don't say whether a file was written: macOS gives each
        // event every kind its path took lately, and opening and closing a
        // store makes and removes its log. Its shared memory, which reads
        // move, holds nothing committed.
        let journal = |file: &OsStr| {
            name == file || {
                let mut log = file.to_os_string();
                log.push("-wal");
                name == log
            }
        };
        if parent == Some(self.project.as_path()) {
            hit.observe |= journal(&self.store_file) || name == "drivers";
        }
        hit.observe |= parent == Some(self.drivers.as_path()) || path == self.drivers;
        let edited = [&self.skills, &self.added[0], &self.added[1]]
            .into_iter()
            .chain(self.connectors.as_ref());
        for dir in edited {
            if path.starts_with(dir) {
                hit.files = true;
                hit.layout |= path == dir;
            }
        }
        if parent == Some(self.loops.as_path()) {
            hit.files = true;
            hit.loop_name = path
                .extension()
                .filter(|extension| *extension == "yaml")
                .and(path.file_stem())
                .and_then(OsStr::to_str)
                .and_then(|stem| LoopName::new(stem).ok());
        }
        if path == self.loops || path == self.drivers {
            hit.files |= path == self.loops;
            hit.layout = true;
        }
        if (parent == Some(self.root.as_path()) || parent == Some(self.cwd.as_path()))
            && [
                "loops",
                "skills",
                "connectors",
                "SKILL.md",
                runx_parser::PROFILE_FILE,
            ]
            .iter()
            .any(|marks| name == *marks)
        {
            hit.files = true;
            hit.layout = true;
        }
        if let Some((_, real)) = &self.memory
            && parent == real.parent()
            && real.file_name().is_some_and(journal)
        {
            hit.memory = true;
        }
        hit
    }

    /// The file its runs keep memory in, as its store says now: none where
    /// it isn't a file.
    fn memory_file(&self) -> Option<(PathBuf, PathBuf)> {
        self.store
            .read(|read| Ok::<_, KernelStoreError>(runx_runtime::memory_store(read, &self.env)))
            .ok()
            .and_then(Result::ok)
            .map(|named| (named.clone(), real(named)))
    }

    /// Observe its store: its position and the drivers in other processes
    /// holding their locks. A store that moved by a sequence this process
    /// didn't commit holds another process's commit, which nothing here
    /// told of; and each lock newly held is waited on.
    fn observe(
        &mut self,
        location: &WorkspaceLocation,
        sender: &Sender<Message>,
        heard: &mut Vec<Heard>,
    ) -> Observed {
        let read = self
            .store
            .position()
            .map_err(|error| error.to_string())
            .and_then(|position| {
                runx_runtime::run_record::drivers_elsewhere(&self.store)
                    .map(|driven| (position, driven))
                    .map_err(|error| error.to_string())
            });
        let (position, driven) = match read {
            Ok(read) => {
                if self.unobserved.take().is_some() {
                    heard.push(Heard::Watched {
                        workspace: location.workspace.clone(),
                        path: self.store.path().to_path_buf(),
                        refused: None,
                    });
                }
                read
            }
            Err(why) => {
                if self.unobserved.as_ref() != Some(&why) {
                    heard.push(Heard::Watched {
                        workspace: location.workspace.clone(),
                        path: self.store.path().to_path_buf(),
                        refused: Some(why.clone()),
                    });
                    self.unobserved = Some(why);
                }
                return Observed::default();
            }
        };
        let mut observed = Observed::default();
        if position != self.position {
            if self.store.moved_elsewhere(self.position, position) {
                observed.moved = true;
                // Another process may have chosen another file for memory.
                let memory = self.memory_file();
                observed.chose = memory != self.memory;
                self.memory = memory;
            }
            self.position = position;
        }
        if driven != self.driven {
            observed.moved = true;
            for name in &self.unwaited {
                if !driven.contains(name) {
                    heard.push(Heard::Watched {
                        workspace: location.workspace.clone(),
                        path: self.drivers.join(format!("{name}.lock")),
                        refused: None,
                    });
                }
            }
            self.unwaited.retain(|name| driven.contains(name));
            self.waited.retain(|name| driven.contains(name));
        }
        // Each lock held that nothing waits on is waited on, the set moved or
        // not: one driver's end and the next's taking the same run between
        // two looks leave it as it was.
        for name in &driven {
            if self.waited.insert(name.clone()) {
                wait_on(&self.store, location, name, sender);
            }
        }
        self.driven = driven;
        observed
    }
}

/// Wait, on a thread of its own, for the driver holding lock `name` of the
/// store's project to let go of it, and say so.
fn wait_on(
    store: &Arc<KernelStore>,
    location: &WorkspaceLocation,
    name: &str,
    sender: &Sender<Message>,
) {
    let (store, location, name, sender) = (
        Arc::clone(store),
        location.clone(),
        name.to_owned(),
        sender.clone(),
    );
    std::thread::spawn(move || {
        let said = match runx_runtime::run_record::released(&store, &name) {
            Ok(()) => Message::Released(location, name),
            Err(error) => Message::Unwaited(location, name, error.to_string()),
        };
        let _ = sender.send(said);
    });
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::mpsc::channel;

    use runx_loops::LoopName;
    use runx_runtime::{KernelStore, WorkspaceEnv, WorkspaceLocation};

    use super::{Heard, Message, Watch, Workspace};

    type Tested<T = ()> = Result<T, Box<dyn std::error::Error>>;

    /// A workspace at `root`, its home apart, with its loops and skills.
    fn workspace(root: &Path) -> Tested<(WorkspaceLocation, WorkspaceEnv, Arc<KernelStore>)> {
        let root = root.canonicalize()?;
        fs::create_dir_all(root.join("ws/loops"))?;
        fs::create_dir_all(root.join("ws/skills"))?;
        fs::create_dir_all(root.join("home"))?;
        let workspace = WorkspaceEnv::from_admitted(BTreeMap::from([
            ("RUNX_CWD".to_owned(), root.join("ws").display().to_string()),
            (
                "RUNX_HOME".to_owned(),
                root.join("home").display().to_string(),
            ),
        ]))?;
        let store = KernelStore::for_project(workspace.paths())?;
        let location = WorkspaceLocation {
            workspace: root.join("ws"),
            project: None,
            receipts: None,
        };
        Ok((location, workspace, store))
    }

    /// A store's file or its log says to look at the store, whatever the
    /// OS calls the change, and its shared memory says nothing. A loop's
    /// file names its loop, a skill's tells of files, and a directory heard
    /// coming is heard from there.
    #[test]
    fn a_file_heard_says_what_to_look_at() -> Tested {
        let temp = tempfile::tempdir()?;
        let (location, env, store) = workspace(temp.path())?;
        let (sender, _receiver) = channel();
        let held = Workspace::of(
            &location,
            &env,
            Arc::clone(&store),
            &sender,
            &mut Vec::new(),
        );
        let project = store.path().parent().ok_or("a project")?.to_path_buf();
        let file = store
            .path()
            .file_name()
            .and_then(|file| file.to_str())
            .ok_or("a store file")?;
        assert!(held.hit(&project.join(format!("{file}-wal"))).observe);
        assert!(held.hit(store.path()).observe);
        let shared = held.hit(&project.join(format!("{file}-shm")));
        assert!(!shared.observe && !shared.files);
        let loop_file = held.hit(&held.loops.join("acme.yaml"));
        assert!(loop_file.files);
        assert_eq!(loop_file.loop_name, Some(LoopName::new("acme")?));
        let skill = held.hit(&held.skills.join("counter/SKILL.md"));
        assert!(skill.files && !skill.layout && skill.loop_name.is_none());
        let made = held.hit(&held.root.join("connectors"));
        assert!(made.files && made.layout);
        Ok(())
    }

    /// A loop's file a person edits is heard at once, with its loop, which
    /// its host passes.
    #[test]
    fn a_loop_file_a_person_edits_is_heard_with_its_loop() -> Tested {
        let temp = tempfile::tempdir()?;
        let (location, _, store) = workspace(temp.path())?;
        let watch = Watch::new(
            temp.path().join("home/config.json"),
            temp.path().join("home"),
        );
        let (sender, receiver) = channel();
        watch.hear(move |heard| {
            let _ = sender.send(heard);
        });
        watch.serve(&BTreeMap::from([(location.clone(), Arc::clone(&store))]));
        fs::write(
            location.workspace.join("loops/acme.yaml"),
            "calls: ./skills/counter#tick\nbrief: Count.\n",
        )?;
        let acme = LoopName::new("acme")?;
        loop {
            if let Heard::Files { key, loops, .. } = receiver.recv()?
                && loops.contains(&acme)
            {
                assert_eq!(key, store.key());
                return Ok(());
            }
        }
    }

    /// A driver that takes a run another let go of between two looks is
    /// waited on all the same, though the drivers held look as they were.
    #[test]
    fn a_driver_taking_a_run_another_let_go_of_is_waited_on() -> Tested {
        let temp = tempfile::tempdir()?;
        let (location, env, store) = workspace(temp.path())?;
        let drivers = store.path().parent().ok_or("a project")?.join("drivers");
        fs::create_dir_all(&drivers)?;
        let path = drivers.join("run.lock");
        let first = fs::File::create(&path)?;
        first.lock()?;
        let (sender, receiver) = channel();
        let mut held = Workspace::of(
            &location,
            &env,
            Arc::clone(&store),
            &sender,
            &mut Vec::new(),
        );
        drop(first);
        let Message::Released(_, name) = receiver.recv()? else {
            return Err("the first driver's release".into());
        };
        let next = fs::File::open(&path)?;
        next.lock()?;
        // As the watch's thread takes a release: no longer waited on, and
        // looked at again.
        held.waited.remove(&name);
        let _ = held.observe(&location, &sender, &mut Vec::new());
        assert!(held.waited.contains(&name), "the next driver is waited on");
        drop(next);
        assert!(matches!(receiver.recv()?, Message::Released(..)));
        Ok(())
    }

    /// A driver killed mid-run removes nothing: the release of its lock is
    /// heard as its store moving, however it ended.
    #[test]
    fn a_driver_killed_mid_run_is_heard_as_it_lets_go() -> Tested {
        let temp = tempfile::tempdir()?;
        let (location, _, store) = workspace(temp.path())?;
        let drivers = store.path().parent().ok_or("a project")?.join("drivers");
        fs::create_dir_all(&drivers)?;
        let killed = fs::File::create(drivers.join("run.lock"))?;
        killed.lock()?;
        let watch = Watch::new(
            temp.path().join("home/config.json"),
            temp.path().join("home"),
        );
        let (sender, receiver) = channel();
        watch.hear(move |heard| {
            let _ = sender.send(heard);
        });
        watch.serve(&BTreeMap::from([(location, Arc::clone(&store))]));
        drop(killed);
        loop {
            if let Heard::Store(key) = receiver.recv()?
                && key == store.key()
            {
                return Ok(());
            }
        }
    }
}
