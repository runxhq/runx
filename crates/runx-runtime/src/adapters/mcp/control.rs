//! runx's control server (control §6 and §7): a host's views as MCP
//! resources and its commands as tools, served the same to every client,
//! whatever carries it: the always-on's port for an agent on this machine,
//! or the link for a linked client. Who acts is the channel's to say, so
//! each session is served as whom its channel vouches for. The host says
//! what each view and command means; this carries them, and tells whoever
//! watches a view when its store moved.

use crate::kernel::store::Source as _;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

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

use crate::control::ControlHost;
use crate::kernel::read_model::{ReadSet, StoreRead};
use crate::kernel::store::MovedStream;
use serde_json::{Map, Value};

use super::http_server::{PlainRoutes, PortServer, serve_port};
use super::types::McpServerError;

/// A view a control server lists: its address, its name, and what it shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ControlView {
    pub uri: &'static str,
    pub name: &'static str,
    pub description: &'static str,
}

/// A command a control server lists, and the arguments it takes as a JSON
/// schema.
#[derive(Clone, Debug, PartialEq)]
pub struct ControlCommand {
    pub name: &'static str,
    pub description: &'static str,
    pub arguments: Map<String, Value>,
}

/// What a control server lists: the views a client reads, the ones it reads
/// by name, and the commands.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ControlListing {
    pub views: Vec<ControlView>,
    pub templates: Vec<ControlView>,
    pub commands: Vec<ControlCommand>,
}

/// One host's control server: what it lists, the host it serves, and who
/// watches which view across every session.
#[derive(Clone)]
pub struct Control {
    listing: Arc<ControlListing>,
    host: Arc<dyn ControlHost>,
    subscribers: Subscribers,
}

impl Control {
    #[must_use]
    pub fn new(listing: ControlListing, host: Arc<dyn ControlHost>) -> Self {
        Self {
            listing: Arc::new(listing),
            host,
            subscribers: Subscribers::default(),
        }
    }

    /// One session's server, as whom its channel vouches for.
    pub(crate) fn session(&self, by: Answerers) -> ControlSession {
        ControlSession {
            id: SESSIONS.fetch_add(1, Ordering::Relaxed),
            by: Arc::new(by),
            control: self.clone(),
        }
    }
}

/// A control server being served on the always-on's port.
pub struct ControlPort {
    pub(crate) port: PortServer,
    pub(crate) control: Control,
    /// What moved since the views were last told, while a telling is on its
    /// way: what moves until it begins is told in it.
    pending: Arc<Mutex<Pending>>,
}

/// What moved, as whoever watches a view is told of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Moved {
    /// A store, by its key ([`crate::KernelStore::key`]): told to the views
    /// whose last read read what it moved, and those whose reads aren't
    /// known.
    Store(String),
    /// What views read that no commit moves may have moved: a file, a
    /// driver's lock. Told to each view whose observations no longer stand.
    Observed,
    /// A longest wait passed: told to each view that read something only
    /// reading it again tells of, as to each whose observations don't stand.
    Polled,
    /// Anything at all: told to every view.
    Anything,
}

/// What has moved since the views were last told, and whether a telling of
/// it is on its way.
#[derive(Default)]
struct Pending {
    on_its_way: bool,
    stores: BTreeSet<String>,
    observed: bool,
    polled: bool,
    anything: bool,
}

impl ControlPort {
    /// Every view moved: each session is told of each it watches.
    pub fn changed(&self) {
        (self.teller())(Moved::Anything);
    }

    /// The first instant to come, on runx's clock, at which a view held
    /// shows something else with nothing moving: a telling of what's
    /// observed then tells it.
    #[must_use]
    pub fn deadline(&self) -> Option<std::time::SystemTime> {
        self.control.subscribers.deadline()
    }

    /// What tells whoever watches a view that what it shows moved, as
    /// something any thread may call, as often as stores move: what moves
    /// while a telling is on its way is told in it, so a run's burst of
    /// writes is one telling, and one more for those after it began.
    pub fn teller(&self) -> impl Fn(Moved) + Send + Sync + 'static {
        let (handle, subscribers, pending) = (
            self.port.handle.clone(),
            self.control.subscribers.clone(),
            Arc::clone(&self.pending),
        );
        move |moved| {
            let mut held = pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match moved {
                Moved::Store(key) => {
                    held.stores.insert(key);
                }
                Moved::Observed => held.observed = true,
                Moved::Polled => held.polled = true,
                Moved::Anything => {
                    // What any view showed before now may show what's moved.
                    subscribers.anything.fetch_add(1, Ordering::SeqCst);
                    held.anything = true;
                }
            }
            if std::mem::replace(&mut held.on_its_way, true) {
                return;
            }
            drop(held);
            let (subscribers, pending) = (subscribers.clone(), Arc::clone(&pending));
            handle.spawn(async move {
                let moved = std::mem::take(
                    &mut *pending
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                );
                subscribers.changed(&moved).await;
            });
        }
    }
}

/// Serve `control` on one port: MCP at `/mcp` to a client holding
/// `bearer_token`, each session served as `agent`, and every other path to
/// `routes`, its body no longer than `body_most` bytes. It runs until the
/// process ends.
///
/// # Errors
///
/// Returns why the listener or the port's runtime couldn't be taken.
pub fn serve_control_port(
    listener: std::net::TcpListener,
    control: Control,
    agent: Answerers,
    bearer_token: String,
    routes: PlainRoutes,
    body_most: usize,
) -> Result<ControlPort, McpServerError> {
    let sessions = control.clone();
    let port = serve_port(
        listener,
        move || Ok(sessions.session(agent.clone())),
        bearer_token,
        routes,
        body_most,
    )?;
    Ok(ControlPort {
        port,
        control,
        pending: Arc::new(Mutex::new(Pending::default())),
    })
}

/// Who's subscribed to which view, across every session: when what a view
/// shows may have moved, each session watching it hears so, and a read while
/// what it last showed stands is given that. How often it reads again is the
/// client's: a burst of commits is one telling while it's on its way.
#[derive(Clone, Default)]
struct Subscribers {
    sessions: Arc<Mutex<BTreeMap<u64, Subscribed>>>,
    /// How many times every view has been told that anything moved: what a
    /// view showed before the last of them may show what's moved since.
    anything: Arc<AtomicU64>,
}

/// A session's peer, and the views it watches.
struct Subscribed {
    peer: Peer<RoleServer>,
    watching: BTreeMap<String, Watch>,
}

/// A view a session watches: what its last read read, and the stores it
/// read or named, none until a read of it succeeded; how many reads of it
/// are on their way; how many times it's been told it moved; and what it
/// last showed, held while it stands ([`Shown`]).
#[derive(Clone, Default)]
struct Watch {
    last: Option<ReadSet>,
    stores: BTreeSet<String>,
    reading: usize,
    told: u64,
    shown: Option<Shown>,
}

/// What a view showed, held while it stands: nothing it read has moved
/// since it read it, what it read that no commit moves reads as it read,
/// and nothing told every view it moved.
#[derive(Clone)]
struct Shown {
    documents: Vec<Value>,
    anything: u64,
    /// What its read read, as the stores and its observations recorded it.
    read: ReadSet,
}

impl Shown {
    /// What `documents`, read with anything told `anything` times as `read`
    /// records, show while they stand. None unless whether they stand can
    /// be told: nothing read live; each store read at one position, in the
    /// opening of it held open now; and each store a document names, named
    /// at the position it was read at, or, for one it names and didn't
    /// read, read again each longest wait.
    fn of(documents: &[Value], anything: u64, read: ReadSet) -> Option<Self> {
        if documents.is_empty() || read.live() {
            return None;
        }
        for (path, store) in read.stores() {
            store.at()?;
            if crate::KernelStore::held_at(path)?.id() != store.opening() {
                return None;
            }
        }
        for document in documents {
            let Some(at) = document.get("at") else {
                continue;
            };
            for (key, position) in at.as_object()? {
                let position = position.as_u64()?;
                match read
                    .stores()
                    .find(|(path, _)| crate::KernelStore::key_of(path) == *key)
                {
                    Some((_, store)) if store.at() == Some(position) => {}
                    Some(_) => return None,
                    None if read.polled() => {}
                    None => return None,
                }
            }
        }
        Some(Self {
            documents: documents.to_vec(),
            anything,
            read,
        })
    }

    /// What it shows now, while it still shows what is: nothing told every
    /// view it moved, what it read that no commit moves reads as it read,
    /// unless `polled` says a longest wait passed and it read something only
    /// reading it again tells of, and no commit to a store it read, by any
    /// process, moved what it read there, as `movements` say. What it read,
    /// and each position its documents name of a store it read, then stand
    /// where each store is now. None once it may not show what is.
    fn now(&self, anything: u64, polled: bool, movements: &Movements) -> Option<Self> {
        if self.anything != anything {
            return None;
        }
        if (polled && self.read.polled()) || !self.read.observations_stand() {
            return None;
        }
        let mut read = self.read.clone();
        let mut documents = self.documents.clone();
        for (path, store) in self.read.stores() {
            let (now, moved) = movements.since(path, store)?;
            if store.moved_by(moved) {
                return None;
            }
            read.stands_at(path, now);
            let key = crate::KernelStore::key_of(path);
            for document in &mut documents {
                if let Some(positions) = document.get_mut("at").and_then(Value::as_object_mut)
                    && positions.contains_key(&key)
                {
                    positions.insert(key.clone(), Value::from(now));
                }
            }
        }
        Some(Self {
            documents,
            anything,
            read,
        })
    }
}

/// Each store `documents` name, at the position they name it at.
fn positions(documents: &[Value]) -> BTreeMap<String, u64> {
    documents
        .iter()
        .filter_map(|document| document.get("at").and_then(Value::as_object))
        .flat_map(|at| {
            at.iter()
                .filter_map(|(store, position)| Some((store.clone(), position.as_u64()?)))
        })
        .collect()
}

/// Where each store a telling looks at is now, and what moved in it after
/// the earliest position a view held of it read it at: each store read
/// once a telling, whatever views read it.
#[derive(Default)]
struct Movements(HashMap<PathBuf, Option<Movement>>);

/// Where a store is now, in the opening of it held open, and each stream
/// committed to in it after `after`.
struct Movement {
    opening: u64,
    now: u64,
    after: u64,
    moved: Vec<MovedStream>,
}

impl Movements {
    /// What moved in each store `shown` read, since the earliest position
    /// any of them read it at.
    fn of<'a>(shown: impl IntoIterator<Item = &'a Shown>) -> Self {
        let mut earliest = HashMap::<PathBuf, u64>::new();
        for shown in shown {
            for (path, store) in shown.read.stores() {
                if let Some(at) = store.at() {
                    earliest
                        .entry(path.to_path_buf())
                        .and_modify(|earliest| *earliest = (*earliest).min(at))
                        .or_insert(at);
                }
            }
        }
        Self(
            earliest
                .into_iter()
                .map(|(path, after)| {
                    let movement = Movement::read(&path, after);
                    (path, movement)
                })
                .collect(),
        )
    }

    /// Where the store at `path` is now, and each stream committed to there
    /// after where `store` read it: none when the store isn't held open in
    /// the opening `store` read, or couldn't be read.
    fn since<'a>(
        &'a self,
        path: &Path,
        store: &StoreRead,
    ) -> Option<(u64, impl Iterator<Item = &'a MovedStream>)> {
        let movement = self.0.get(path)?.as_ref()?;
        let at = store.at()?;
        if movement.opening != store.opening() || movement.now < at || movement.after > at {
            return None;
        }
        Some((
            movement.now,
            movement
                .moved
                .iter()
                .filter(move |moved| moved.sequence > at),
        ))
    }
}

impl Movement {
    fn read(path: &Path, after: u64) -> Option<Self> {
        let store = crate::KernelStore::held_at(path)?;
        let now = store.position().ok()?;
        let moved = if now > after {
            store.moved(after, now).ok()?
        } else {
            Vec::new()
        };
        Some(Self {
            opening: store.id(),
            now,
            after,
            moved,
        })
    }
}

impl Watch {
    /// Whether what moved is something this view shows: a store its last
    /// read read or named, what it observed, or what only reading it again
    /// tells of; for one not yet read, or one being read, anything. A live
    /// view is read again each time it's shown, so only what moved every
    /// view tells it.
    fn shows(&self, moved: &Pending) -> bool {
        if moved.anything {
            return true;
        }
        let Some(last) = self.last.as_ref().filter(|_| self.reading == 0) else {
            return moved.observed || moved.polled || !moved.stores.is_empty();
        };
        if last.live() {
            return false;
        }
        (moved.observed && last.observes())
            || (moved.polled && (last.polled() || last.observes()))
            || moved.stores.iter().any(|store| self.stores.contains(store))
    }

    /// What it showed, while that shows what is, held where its stores are
    /// now; one that no longer does is let go.
    fn held(&mut self, anything: u64) -> Option<Vec<Value>> {
        let shown = self.shown.take()?;
        let now = shown.now(anything, false, &Movements::of([&shown]))?;
        let documents = now.documents.clone();
        self.shown = Some(now);
        Some(documents)
    }

    /// A read of it begins: until it's done, any store that moves is told,
    /// since the read may read it. How many times it's been told so far.
    const fn reading(&mut self) -> u64 {
        self.reading += 1;
        self.told
    }

    /// A read of it, begun when it had been told `told` times and anything
    /// `anything` times, read `documents` as `read` records, or failed. A
    /// read told of a move while it was on its way may show what was before
    /// it: its documents aren't held, and the read it's told to make reads
    /// afresh.
    fn read(
        &mut self,
        documents: Option<&[Value]>,
        (anything, told): (u64, u64),
        read: Option<ReadSet>,
    ) {
        self.reading = self.reading.saturating_sub(1);
        let (Some(documents), Some(read)) = (documents, read) else {
            self.last = None;
            self.stores = BTreeSet::new();
            self.shown = None;
            return;
        };
        self.stores = positions(documents)
            .into_keys()
            .chain(
                read.stores()
                    .map(|(path, _)| crate::KernelStore::key_of(path)),
            )
            .collect();
        self.shown = (self.told == told)
            .then(|| Shown::of(documents, anything, read.clone()))
            .flatten();
        self.last = Some(read);
    }

    /// Whether this view is to be told of what `moved`, as `movements` say
    /// where its stores are: what it showed, if it still shows what is, is
    /// held where its stores are now, and else let go, so the read it's
    /// told to make reads afresh.
    fn told_of(&mut self, moved: &Pending, anything: u64, movements: &Movements) -> bool {
        if !self.shows(moved) {
            return false;
        }
        match self
            .shown
            .take()
            .and_then(|shown| shown.now(anything, moved.polled, movements))
        {
            Some(now) => {
                self.shown = Some(now);
                false
            }
            None => {
                self.told += 1;
                true
            }
        }
    }
}

impl Subscribers {
    fn add(&self, session: u64, peer: Peer<RoleServer>, uri: String) {
        if let Ok(mut held) = self.sessions.lock() {
            held.entry(session)
                .or_insert_with(|| Subscribed {
                    peer,
                    watching: BTreeMap::new(),
                })
                .watching
                .entry(uri)
                .or_default();
        }
    }

    fn remove(&self, session: u64, uri: &str) {
        if let Ok(mut held) = self.sessions.lock()
            && let Some(subscribed) = held.get_mut(&session)
        {
            subscribed.watching.remove(uri);
        }
    }

    /// The first deadline to come of any view held.
    fn deadline(&self) -> Option<std::time::SystemTime> {
        self.sessions
            .lock()
            .ok()?
            .values()
            .flat_map(|subscribed| subscribed.watching.values())
            .filter_map(|watch| watch.shown.as_ref()?.read.deadline())
            .min()
    }

    /// What session `session` holds of `uri`, while it shows what is.
    fn held(&self, session: u64, uri: &str) -> Option<Vec<Value>> {
        let anything = self.anything.load(Ordering::SeqCst);
        let mut sessions = self.sessions.lock().ok()?;
        sessions
            .get_mut(&session)?
            .watching
            .get_mut(uri)?
            .held(anything)
    }

    /// Session `session` begins to read `uri`: how many times anything has
    /// moved, and how many times the view has been told it moved.
    fn reading(&self, session: u64, uri: &str) -> (u64, u64) {
        let anything = self.anything.load(Ordering::SeqCst);
        let told = self
            .sessions
            .lock()
            .ok()
            .and_then(|mut held| {
                held.get_mut(&session)
                    .and_then(|subscribed| subscribed.watching.get_mut(uri))
                    .map(Watch::reading)
            })
            .unwrap_or_default();
        (anything, told)
    }

    /// Session `session` read `uri` as `documents`, as `read` records, begun
    /// as `began` says: the view is told again when what it read moves, and
    /// held while it stands.
    fn read(
        &self,
        session: u64,
        uri: &str,
        documents: Option<&[Value]>,
        began: (u64, u64),
        read: Option<ReadSet>,
    ) {
        if let Ok(mut held) = self.sessions.lock()
            && let Some(watch) = held
                .get_mut(&session)
                .and_then(|subscribed| subscribed.watching.get_mut(uri))
        {
            watch.read(documents, began, read);
        }
    }

    /// Tell each session of each view it watches that what `moved` may move
    /// it, unless what it last showed still shows what is, which is then
    /// held where its stores are now. Each store a held view read is read
    /// once. A session that's gone is dropped.
    async fn changed(&self, moved: &Pending) {
        let anything = self.anything.load(Ordering::SeqCst);
        let told = match self.sessions.lock() {
            Ok(mut held) => {
                let movements = Movements::of(
                    held.values()
                        .flat_map(|subscribed| subscribed.watching.values())
                        .filter(|watch| watch.shows(moved))
                        .filter_map(|watch| watch.shown.as_ref()),
                );
                held.iter_mut()
                    .map(|(session, subscribed)| {
                        let uris = subscribed
                            .watching
                            .iter_mut()
                            .filter_map(|(uri, watch)| {
                                watch
                                    .told_of(moved, anything, &movements)
                                    .then(|| uri.clone())
                            })
                            .collect::<Vec<_>>();
                        (*session, subscribed.peer.clone(), uris)
                    })
                    .filter(|(_, _, uris)| !uris.is_empty())
                    .collect::<Vec<_>>()
            }
            Err(_) => return,
        };
        let mut gone = BTreeSet::new();
        for (session, peer, uris) in told {
            for uri in uris {
                if peer
                    .notify_resource_updated(ResourceUpdatedNotificationParam::new(uri))
                    .await
                    .is_err()
                {
                    gone.insert(session);
                    break;
                }
            }
        }
        if let Ok(mut held) = self.sessions.lock() {
            held.retain(|session, _| !gone.contains(session));
        }
    }
}

/// The next session's id.
static SESSIONS: AtomicU64 = AtomicU64::new(0);

/// One session's server: its control server, and whom its channel vouches
/// for.
#[derive(Clone)]
pub(crate) struct ControlSession {
    id: u64,
    by: Arc<Answerers>,
    control: Control,
}

/// Run a host's `work` on a thread of its own, outside the server's
/// runtime: a view or command may block, on a store's lock or on a call to
/// the registry, which runx's HTTP transport never makes inside a runtime.
async fn apart<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ErrorData> {
    let (answer, answered) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("runx-control".to_owned())
        .spawn(move || {
            let _ = answer.send(work());
        })
        .map_err(|error| ErrorData::internal_error(error.to_string(), None))?;
    answered
        .await
        .map_err(|_| ErrorData::internal_error("the host's work ended without an answer", None))
}

fn failed(why: String) -> ErrorData {
    ErrorData::invalid_params(why, None)
}

#[allow(deprecated)]
impl ServerHandler for ControlSession {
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
            self.control
                .listing
                .views
                .iter()
                .map(|view| {
                    Resource::new(view.uri, view.name)
                        .with_description(view.description)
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
            self.control
                .listing
                .templates
                .iter()
                .map(|view| {
                    ResourceTemplate::new(view.uri, view.name)
                        .with_description(view.description)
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
        let (host, by, uri) = (
            Arc::clone(&self.control.host),
            Arc::clone(&self.by),
            request.uri.clone(),
        );
        // What the port holds of the view, while it stands, is what it shows.
        let documents = match self.control.subscribers.held(self.id, &request.uri) {
            Some(documents) => documents,
            None => {
                let began = self.control.subscribers.reading(self.id, &request.uri);
                // What the read reads is recorded, so the view is told only
                // when that moves.
                let read = apart(move || {
                    let reading = crate::kernel::read_model::Reading::new();
                    let read = host.read(&by, &uri, &reading);
                    (read, reading.finish())
                })
                .await;
                let (read, recorded) = match read {
                    Ok((read, recorded)) => (Ok(read), Some(recorded)),
                    Err(error) => (Err(error), None),
                };
                let documents = read.as_ref().ok().and_then(|read| read.as_ref().ok());
                self.control.subscribers.read(
                    self.id,
                    &request.uri,
                    documents.map(Vec::as_slice),
                    began,
                    recorded,
                );
                read?.map_err(failed)?
            }
        };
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
        self.control
            .subscribers
            .add(self.id, context.peer, request.uri);
        Ok(())
    }

    async fn unsubscribe(
        &self,
        request: UnsubscribeRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.control.subscribers.remove(self.id, &request.uri);
        Ok(())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(
            self.control
                .listing
                .commands
                .iter()
                .map(|command| {
                    Tool::new(
                        command.name,
                        command.description,
                        Arc::new(command.arguments.clone()),
                    )
                })
                .collect(),
        ))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let (host, by) = (Arc::clone(&self.control.host), Arc::clone(&self.by));
        let arguments = request.arguments.unwrap_or_default();
        let tool = request.name.to_string();
        let called = apart(move || host.call(&by, &tool, arguments)).await?;
        // A command may change what a view shows without a store moving, as
        // a setting or a connector does: every view is told it may have.
        let subscribers = self.control.subscribers.clone();
        subscribers.anything.fetch_add(1, Ordering::SeqCst);
        tokio::spawn(async move {
            subscribers
                .changed(&Pending {
                    anything: true,
                    ..Pending::default()
                })
                .await;
        });
        // A refusal is the tool's answer, said where the person looks, not a
        // protocol failure, with the field it's about.
        Ok(CallToolResponse::from(match called {
            Ok(done) => CallToolResult::structured(done),
            Err(refused) => {
                let mut answer = serde_json::Map::new();
                answer.insert("why".to_owned(), Value::String(refused.why.clone()));
                if let Some(field) = refused.field {
                    answer.insert("field".to_owned(), Value::String(field));
                }
                let mut result = CallToolResult::error(vec![ContentBlock::text(refused.why)]);
                result.structured_content = Some(Value::Object(answer));
                result
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use serde_json::{Value, json};

    use super::{Movements, Pending, Shown, Watch};
    use crate::kernel::read_model::{ReadSet, Reading};
    use crate::kernel::store::Source as _;
    use crate::kernel::store::{Append, Expected, KernelStore, KernelStoreError};

    type Tested = Result<(), Box<dyn std::error::Error>>;

    const KIND: &str = "host:views";

    fn append(store: &KernelStore, key: &str) -> Tested {
        let version = store.version_of(KIND, key)?;
        let expected = if version == 0 {
            Expected::Absent
        } else {
            Expected::Version(version)
        };
        store.append(vec![Append::host(
            KIND.to_owned(),
            key.to_owned(),
            expected,
            "said".to_owned(),
            &json!({"n": version + 1}),
        )?])?;
        Ok(())
    }

    /// A view's read of `key`, in one snapshot of `store`, the file at
    /// `file` read with it: where it read the store, and what it read.
    fn read_in(
        store: &Arc<KernelStore>,
        key: &str,
        file: Option<&Path>,
    ) -> Result<(u64, ReadSet), KernelStoreError> {
        let reading = Reading::new();
        let at = reading.read(store, |read| {
            if let Some(file) = file {
                read.observe_file(file);
            }
            read.read_rows(KIND, key, 0, None)?;
            Ok::<_, KernelStoreError>(read.at())
        })?;
        Ok((at, reading.finish()))
    }

    /// A document naming `store` at `at`.
    fn named(store: &KernelStore, at: u64) -> Vec<Value> {
        vec![json!({"at": {store.key(): at}})]
    }

    fn now(shown: &Shown) -> Option<Shown> {
        shown.now(0, false, &Movements::of([shown]))
    }

    /// What a view showed is held, at where its store is now, while nothing
    /// it read moves: a commit to what it didn't read leaves it shown, one to
    /// what it read doesn't.
    #[test]
    fn a_view_stands_until_what_it_read_moves() -> Tested {
        let root = tempfile::tempdir()?;
        let store = KernelStore::open(root.path())?;
        append(&store, "read")?;
        let (at, read) = read_in(&store, "read", None)?;
        let shown = Shown::of(&named(&store, at), 0, read).ok_or("held")?;
        append(&store, "unread")?;
        let held = now(&shown).ok_or("a commit it didn't read leaves it shown")?;
        assert_eq!(held.documents[0]["at"][store.key()], at + 1);
        append(&store, "read")?;
        assert!(now(&held).is_none(), "a commit to what it read moves it");
        Ok(())
    }

    /// A held view read again with nothing moved reads the store's position
    /// alone, however much the view read.
    #[test]
    fn a_held_view_read_again_with_nothing_moved_reads_the_position_alone() -> Tested {
        let reads = crate::work_counts::alone(
            concat!(
                module_path!(),
                "::a_held_view_read_again_with_nothing_moved_reads_the_position_alone"
            ),
            || -> Result<u64, String> {
                let root = tempfile::tempdir().map_err(|error| error.to_string())?;
                let store = KernelStore::open(root.path()).map_err(|error| error.to_string())?;
                for key in ["read", "also", "more"] {
                    append(&store, key).map_err(|error| error.to_string())?;
                }
                let reading = Reading::new();
                let at = reading
                    .read(&store, |read| {
                        for key in ["read", "also", "more"] {
                            read.read_rows(KIND, key, 0, None)?;
                        }
                        Ok::<_, KernelStoreError>(read.at())
                    })
                    .map_err(|error| error.to_string())?;
                let mut watch = Watch::default();
                let began = (0, watch.reading());
                watch.read(Some(&named(&store, at)), began, Some(reading.finish()));
                let before = crate::work_counts::snapshot().store_reads;
                watch.held(0).ok_or("held")?;
                Ok(crate::work_counts::snapshot().store_reads - before)
            },
        )?;
        assert_eq!(reads, 1, "the store's position alone");
        Ok(())
    }

    /// A file a view read that changes moves it, with no store moving.
    #[test]
    fn a_view_whose_file_changed_moved_with_no_store_moving() -> Tested {
        let root = tempfile::tempdir()?;
        let store = KernelStore::open(root.path())?;
        let file = root.path().join("loop.yaml");
        std::fs::write(&file, "calls: ./skills/a#b\n")?;
        append(&store, "read")?;
        let (at, read) = read_in(&store, "read", Some(&file))?;
        let shown = Shown::of(&named(&store, at), 0, read).ok_or("held")?;
        assert!(now(&shown).is_some(), "nothing moved");
        std::fs::write(&file, "calls: ./skills/a#c, edited by hand\n")?;
        assert_eq!(store.position()?, at, "no store moved");
        assert!(
            now(&shown).is_none(),
            "a file it read that changed moves it"
        );
        Ok(())
    }

    /// A view told it moved isn't served what it showed: the read it's told
    /// to make reads afresh. A read on its way when it was told isn't held,
    /// since it may show what was before; the next one is.
    #[test]
    fn a_view_told_it_moved_is_read_afresh() -> Tested {
        let root = tempfile::tempdir()?;
        let store = KernelStore::open(root.path())?;
        append(&store, "read")?;
        let polled_read = || {
            let reading = Reading::new();
            reading.polled();
            let at = reading.read(&store, |read| {
                read.read_rows(KIND, "read", 0, None)?;
                Ok::<_, KernelStoreError>(read.at())
            });
            (at, reading.finish())
        };
        let a_wait_passed = Pending {
            polled: true,
            ..Pending::default()
        };
        let mut watch = Watch::default();
        let (at, read) = polled_read();
        let began = (0, watch.reading());
        watch.read(Some(&named(&store, at?)), began, Some(read));
        assert!(watch.held(0).is_some(), "it's held while it stands");
        let movements = Movements::of(watch.shown.as_ref());
        assert!(watch.told_of(&a_wait_passed, 0, &movements), "told");
        assert!(watch.held(0).is_none(), "what it showed isn't served again");

        // A read begins, the view is told, and then the read ends.
        let began = (0, watch.reading());
        let (at, read) = polled_read();
        assert!(watch.told_of(&a_wait_passed, 0, &Movements::default()));
        watch.read(Some(&named(&store, at?)), began, Some(read));
        assert!(watch.held(0).is_none(), "a read told of a move on its way");
        let began = (0, watch.reading());
        let (at, read) = polled_read();
        watch.read(Some(&named(&store, at?)), began, Some(read));
        assert!(watch.held(0).is_some(), "the next read is held");
        Ok(())
    }

    /// A view is held only where whether it stands can be told: a store
    /// named at a position it didn't read it at, a live read, or a store
    /// opened again where the one it read was, isn't. A store it read and
    /// doesn't name stands at where it read it, so a commit made while it
    /// was shown moves it.
    #[test]
    fn a_view_is_held_only_where_whether_it_stands_can_be_told() -> Tested {
        let root = tempfile::tempdir()?;
        let store = KernelStore::open(root.path())?;
        append(&store, "read")?;

        let (at, read) = read_in(&store, "read", None)?;
        append(&store, "unread")?;
        assert!(
            Shown::of(&named(&store, at + 1), 0, read.clone()).is_none(),
            "named past where it read"
        );

        // Committed to what it read as it was shown, naming no store.
        let unnamed = Shown::of(&[json!({"view": "unnamed"})], 0, read).ok_or("held")?;
        append(&store, "read")?;
        assert!(
            now(&unnamed).is_none(),
            "an unnamed store moved after it read"
        );

        let live_read = {
            let reading = Reading::new();
            reading.live();
            reading.read(&store, |read| read.read_rows(KIND, "read", 0, None))?;
            reading.finish()
        };
        assert!(
            Shown::of(&[json!({"view": "live"})], 0, live_read).is_none(),
            "read live"
        );

        let (at, read) = read_in(&store, "read", None)?;
        let shown = Shown::of(&named(&store, at), 0, read.clone()).ok_or("held")?;
        drop(store);
        let again = KernelStore::open(root.path())?;
        assert!(now(&shown).is_none(), "the store opened again is another");
        assert!(
            Shown::of(&named(&again, at), 0, read).is_none(),
            "read in another opening"
        );
        Ok(())
    }
}
