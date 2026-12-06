//! runx's control server (control §6 and §7): a host's views as MCP
//! resources and its commands as tools, served the same to every client,
//! whatever carries it: the always-on's port for an agent on this machine,
//! or the link for a linked client. Who acts is the channel's to say, so
//! each session is served as whom its channel vouches for. The host says
//! what each view and command means; this carries them, and tells whoever
//! watches a view when its store moved.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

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

use crate::control::{ControlHost, ViewMoves, Viewed};
use crate::kernel::store::{Reads, Wrote};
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

    /// Tell whoever watches a view that `moved` may have moved it, on
    /// `runtime`: each view a commit, an edit or anything moves is told
    /// without reading it, once until its client reads it; each view whose
    /// read isn't known is read again as a turn passes. A view is read again on its own for
    /// whom it's read as, however many sessions watch it, one read under way
    /// at a time: what moves it while one is has it read once more as soon
    /// as that ends. So a view slow to read holds back no other.
    fn moved(&self, moved: &Moved, runtime: &tokio::runtime::Handle) {
        let (told, begun) = self.subscribers.moved(moved);
        if !told.is_empty() {
            let subscribers = self.subscribers.clone();
            runtime.spawn(async move { subscribers.notify(told).await });
        }
        for (by, uri) in begun {
            let control = self.clone();
            runtime.spawn(async move { control.read_again(&by, &uri).await });
        }
    }

    /// Read view `uri` again as `by` reads it, on a thread apart from the
    /// server's runtime, for each session watching it that something moved
    /// it for, and tell each whose client it shows something else; and again
    /// while something moved it as it was read.
    async fn read_again(&self, by: &Arc<Answerers>, uri: &str) {
        while let Some(reading) = self.subscribers.round(by, uri) {
            let (host, as_by, at) = (Arc::clone(&self.host), Arc::clone(by), uri.to_owned());
            let viewed = apart(move || host.read(&as_by, &at))
                .await
                .unwrap_or_else(|failed| Err(failed.message.to_string()));
            let (told, again) = self.subscribers.read_again(
                by,
                uri,
                &reading,
                viewed.as_ref().map_err(String::as_str),
            );
            self.subscribers.notify(told).await;
            if !again {
                return;
            }
        }
    }

    /// One session's server, as whom its channel vouches for. What it
    /// watches is let go as its server ends, when the last of it goes.
    pub(crate) fn session(&self, by: Answerers) -> ControlSession {
        let id = SESSIONS.fetch_add(1, Ordering::Relaxed);
        ControlSession {
            id,
            by: Arc::new(by),
            control: self.clone(),
            _ends: Arc::new(SessionEnds {
                id,
                subscribers: self.subscribers.clone(),
            }),
        }
    }
}

/// A control server being served on the always-on's port.
pub struct ControlPort {
    pub(crate) port: PortServer,
    pub(crate) control: Control,
}

/// What moved, as whoever watches a view is told of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Moved {
    /// A store, by its key ([`crate::KernelStore::key`]), and the streams that
    /// moved in it: a commit to it in this process, or a driver of one of
    /// its runs that began or ended here. The views the stores move that
    /// read what those wrote are told; so is each that reads it where what
    /// it read isn't known, as [`Moved::Store`] tells it. Each is told once
    /// until its client reads it.
    Streams(String, Vec<Wrote>),
    /// A store, by its key, with what moved in it not known: a commit to it
    /// or a driver of its runs in another process. The views the stores move
    /// that read any of its streams are told; and where what a view read
    /// isn't known, each whose documents name the store, and each that names
    /// none. Each is told once until its client reads it.
    Store(String),
    /// A file a person edits in the workspace whose store has this key: a
    /// loop's file, a skill or connector package, what a registry added.
    /// Every view whose documents name that store, and every view only files
    /// move that names none, is told, once until its client reads it.
    Files(String),
    /// A turn: the clock moved. Each view the stores move whose deadline
    /// came is told, and each whose read isn't known is read again.
    Observed,
    /// A command was given: it may have changed what no store holds, as a
    /// setting, a connector or the browser does. Each view the stores don't
    /// move is told, once until its client reads it; what the command
    /// committed tells the rest, as every commit does.
    Commanded,
    /// Anything at all, runx's own state and its clock with it, which no
    /// view's documents compare: every view is told, without reading it.
    Anything,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ControlPort {
    /// Every view moved: each session is told of each it watches.
    pub fn changed(&self) {
        self.control.moved(&Moved::Anything, &self.port.handle);
    }

    /// The first instant to come, on runx's clock, at which a view a client
    /// holds shows something else with nothing moving: what's observed then
    /// tells it.
    #[must_use]
    pub fn deadline(&self) -> Option<std::time::SystemTime> {
        self.control.subscribers.deadline()
    }

    /// What tells whoever watches a view that what it shows may have moved,
    /// as something any thread may call, as often as stores move.
    pub fn teller(&self) -> impl Fn(Moved) + Send + Sync + 'static {
        let (control, runtime) = (self.control.clone(), self.port.handle.clone());
        move |moved| control.moved(&moved, &runtime)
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
    Ok(ControlPort { port, control })
}

/// Who watches which view, across every session, and each view being read
/// again. A commit to what a view a session watches reads, or a file it
/// reads that a person edits, tells its client at once, and once until the
/// client reads it, so how often it's read is its client's; so does its
/// deadline coming. A view whose read isn't known is read again as turns
/// pass, and its client told when what it reads isn't what it showed.
#[derive(Clone, Default)]
struct Subscribers(Arc<Mutex<Watched>>);

#[derive(Default)]
struct Watched {
    sessions: BTreeMap<u64, Subscribed>,
    rereading: Vec<Reread>,
}

/// A session's peer, whom its channel vouches for, and the views it watches.
struct Subscribed {
    peer: Peer<RoleServer>,
    by: Arc<Answerers>,
    watching: BTreeMap<String, Watch>,
}

/// A view being read again, for whom it's read as, and whether something
/// moved it since that read began.
struct Reread {
    by: Arc<Answerers>,
    uri: String,
    again: bool,
}

/// A session to tell that a view it watches moved: the session, its peer,
/// and the view.
type Told = (u64, Peer<RoleServer>, String);

/// What a view showed, as a watch compares it with what a later read shows:
/// the digest of its documents ([`shown`]), or why it couldn't be read. A
/// watch never serves what a view showed, so it holds no copy of it.
type Shown = Result<[u8; 32], String>;

/// A view a session watches: what it last showed, as its client read it or
/// as reading it again found it, none while that isn't known or for a live
/// view; the stores its documents name; the streams it read of each kernel
/// store, where that's known; what moves it, none until it's read; its deadline;
/// how many times its client read it; how many times something that moves
/// it moved, so a read that a move overtook is told again; whether
/// something moved it since it was last read again; and whether its client
/// was told it moved and hasn't read it since.
#[derive(Clone, Default)]
struct Watch {
    shown: Option<Shown>,
    stores: BTreeSet<String>,
    streams: BTreeMap<String, Reads>,
    moves: Option<ViewMoves>,
    until: Option<std::time::SystemTime>,
    reads: u64,
    moved: u64,
    wanted: bool,
    told: bool,
}

/// What a move does to a view a session watches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Telling {
    /// Nothing: it doesn't move it.
    Nothing,
    /// Its client is told, without reading it again: a commit, or anything,
    /// moved it.
    Tell,
    /// It's read again, and its client told if that isn't what it showed.
    ReadAgain,
}

impl Watch {
    /// What `moved` does to this view.
    fn moved(&mut self, moved: &Moved) -> Telling {
        if !self.moved_by(moved) {
            return Telling::Nothing;
        }
        let telling = match moved {
            // Told and not read since: its client reads what it shows when
            // it reads.
            Moved::Streams(..) | Moved::Store(_) | Moved::Files(_) | Moved::Commanded
                if self.told =>
            {
                Telling::Nothing
            }
            // A commit or an edit says when what it read moved, as often as
            // a run commits: its client is told, and reads it as often as it
            // reads, never the port at the rate commits come.
            Moved::Anything
            | Moved::Streams(..)
            | Moved::Store(_)
            | Moved::Files(_)
            | Moved::Commanded => {
                self.told = true;
                Telling::Tell
            }
            // A turn reads again a view whose read isn't known, and tells
            // one whose deadline came: time alone changed what it shows.
            Moved::Observed if self.moves.is_none() => Telling::ReadAgain,
            Moved::Observed
                if !self.told && self.until.is_some_and(|until| until <= crate::time::now()) =>
            {
                self.told = true;
                Telling::Tell
            }
            Moved::Observed => return Telling::Nothing,
        };
        self.moved += 1;
        telling
    }

    /// Whether `moved` may move this view: for one the stores move, a commit
    /// to what it read of a store, or where what it read there isn't known,
    /// a commit to a store it names, or to any when it names none; a file of
    /// such a store's workspace; and a turn. For one only files move, a file
    /// of a store it names, or of any when it names none, and a command; for
    /// a live one, a command and anything at all; and for one not read yet,
    /// or whose last read failed, whatever moved.
    fn moved_by(&self, moved: &Moved) -> bool {
        let names = |key: &String| self.stores.is_empty() || self.stores.contains(key);
        match (moved, self.moves) {
            (Moved::Anything, _) | (_, None) => true,
            (Moved::Commanded, Some(moves)) => moves != ViewMoves::Stores,
            (_, Some(ViewMoves::Live))
            | (Moved::Streams(..) | Moved::Store(_), Some(ViewMoves::Files)) => false,
            (Moved::Observed, Some(_)) => true,
            (Moved::Streams(key, wrote), Some(ViewMoves::Stores)) => self
                .streams
                .get(key)
                .map_or_else(|| names(key), |reads| reads.moved_by(wrote)),
            (Moved::Store(key), Some(ViewMoves::Stores)) => self
                .streams
                .get(key)
                .map_or_else(|| names(key), |reads| !reads.is_empty()),
            (Moved::Files(key), Some(ViewMoves::Stores | ViewMoves::Files)) => names(key),
        }
    }

    /// When time alone changes what it shows, while its client hasn't been
    /// told it moved: once told, nothing more is due of it until its client
    /// reads it.
    fn deadline(&self) -> Option<std::time::SystemTime> {
        self.until.filter(|_| !self.told)
    }

    /// Its client read it as `viewed`, begun when it had moved `began` times.
    /// Whether the read was overtaken by a move, and is told again.
    fn read(&mut self, viewed: Result<&Viewed, &str>, began: u64) -> bool {
        self.reads += 1;
        self.told = false;
        self.show(viewed);
        self.moved != began
    }

    /// It was read again, for its client having read it `reads` times, as
    /// `viewed`. Whether its client is to be told it moved: what it reads
    /// now isn't what it last showed, or what that was isn't known, and the
    /// client hasn't read it since, which would have shown it something
    /// newer. What it reads now is what it shows from here.
    fn read_again(&mut self, reads: u64, viewed: Result<&Viewed, &str>) -> bool {
        if self.reads != reads {
            return false;
        }
        let moved = match (&self.shown, viewed) {
            (Some(Ok(was)), Ok(viewed)) => *was != shown(&viewed.documents),
            (Some(Err(was)), Err(why)) => was != why,
            _ => true,
        };
        self.told |= moved;
        self.show(viewed);
        moved
    }

    /// What it shows from here, as `viewed` read it: a live view is never
    /// held, and one whose read failed is read again whatever moves.
    fn show(&mut self, viewed: Result<&Viewed, &str>) {
        match viewed {
            Ok(viewed) => {
                self.stores = stores(&viewed.documents);
                self.streams.clone_from(&viewed.reads);
                self.moves = Some(viewed.moves);
                self.until = viewed.until;
                self.shown =
                    (viewed.moves != ViewMoves::Live).then(|| Ok(shown(&viewed.documents)));
            }
            Err(why) => {
                self.stores.clear();
                self.streams.clear();
                self.moves = None;
                self.until = None;
                self.shown = Some(Err(why.to_owned()));
            }
        }
    }
}

/// The stores `documents` name, by key, in their `at`.
fn stores(documents: &[Value]) -> BTreeSet<String> {
    documents
        .iter()
        .filter_map(|document| document.get("at").and_then(Value::as_object))
        .flat_map(|at| at.keys().cloned())
        .collect()
}

/// What says when a document was read, not what it shows: the positions of
/// the stores it read, and the instant it was read at. A view's deadline
/// tells it when time alone changes what it shows.
const MOMENT: [&str; 2] = ["at", "now"];

/// What `documents` show, the moment each was read at aside: a digest of
/// each document's JSON, its keys in order and without [`MOMENT`]'s, so two
/// reads show the same exactly when their digests are equal.
fn shown(documents: &[Value]) -> [u8; 32] {
    use sha2::Digest as _;
    /// The hasher, written to as JSON is, so no document is copied to digest it.
    struct Hashing(sha2::Sha256);
    impl std::io::Write for Hashing {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut hashing = Hashing(sha2::Sha256::new());
    for document in documents {
        let written = match document.as_object() {
            Some(object) => serde_json::to_writer(
                &mut hashing,
                &object
                    .iter()
                    .filter(|(key, _)| !MOMENT.contains(&key.as_str()))
                    .collect::<BTreeMap<_, _>>(),
            ),
            None => serde_json::to_writer(&mut hashing, document),
        };
        // A value serializes to JSON whatever it holds; the separator keeps
        // two documents from reading as one.
        debug_assert!(written.is_ok());
        hashing.0.update([0]);
    }
    hashing.0.finalize().into()
}

impl Subscribers {
    fn held(&self) -> MutexGuard<'_, Watched> {
        lock(&self.0)
    }

    fn add(&self, session: u64, peer: Peer<RoleServer>, by: Arc<Answerers>, uri: String) {
        self.held()
            .sessions
            .entry(session)
            .or_insert_with(|| Subscribed {
                peer,
                by,
                watching: BTreeMap::new(),
            })
            .watching
            .entry(uri)
            .or_default();
    }

    fn remove(&self, session: u64, uri: &str) {
        if let Some(subscribed) = self.held().sessions.get_mut(&session) {
            subscribed.watching.remove(uri);
        }
    }

    /// The first deadline to come of any view watched that its client
    /// hasn't been told of: one told waits on its client's read, which a
    /// client gone never makes.
    fn deadline(&self) -> Option<std::time::SystemTime> {
        self.held()
            .sessions
            .values()
            .flat_map(|subscribed| subscribed.watching.values())
            .filter_map(Watch::deadline)
            .min()
    }

    /// Session `session` begins to read `uri`: how many times it's moved.
    fn reading(&self, session: u64, uri: &str) -> u64 {
        self.held()
            .sessions
            .get(&session)
            .and_then(|subscribed| subscribed.watching.get(uri))
            .map_or(0, |watch| watch.moved)
    }

    /// Session `session` read `uri` as `viewed`, begun as `began` says.
    /// Its peer, when a move overtook the read and it's to be told again.
    fn read(
        &self,
        session: u64,
        uri: &str,
        viewed: Result<&Viewed, &str>,
        began: u64,
    ) -> Option<Peer<RoleServer>> {
        let mut held = self.held();
        let subscribed = held.sessions.get_mut(&session)?;
        let overtaken = subscribed.watching.get_mut(uri)?.read(viewed, began);
        overtaken.then(|| subscribed.peer.clone())
    }

    /// What `moved` does to every view watched: those to tell without
    /// reading, and each view, for whom it's read as, whose reading again
    /// begins. A view being read again already is read once more after.
    fn moved(&self, moved: &Moved) -> (Vec<Told>, Vec<(Arc<Answerers>, String)>) {
        let mut held = self.held();
        let Watched {
            sessions,
            rereading,
        } = &mut *held;
        let (mut told, mut begun) = (Vec::new(), Vec::new());
        for (session, subscribed) in sessions.iter_mut() {
            for (uri, watch) in &mut subscribed.watching {
                match watch.moved(moved) {
                    Telling::Nothing => {}
                    Telling::Tell => told.push((*session, subscribed.peer.clone(), uri.clone())),
                    Telling::ReadAgain => {
                        watch.wanted = true;
                        if let Some(reread) = rereading
                            .iter_mut()
                            .find(|reread| *reread.by == *subscribed.by && reread.uri == *uri)
                        {
                            reread.again = true;
                        } else {
                            rereading.push(Reread {
                                by: Arc::clone(&subscribed.by),
                                uri: uri.clone(),
                                again: false,
                            });
                            begun.push((Arc::clone(&subscribed.by), uri.clone()));
                        }
                    }
                }
            }
        }
        (told, begun)
    }

    /// A read of view `uri` again, as `by` reads it, begins: for each session
    /// watching it that something moved it for, with how many times its
    /// client had read it. None when there's none, and it's no longer read
    /// again.
    fn round(&self, by: &Answerers, uri: &str) -> Option<Vec<(u64, u64)>> {
        let mut held = self.held();
        let Watched {
            sessions,
            rereading,
        } = &mut *held;
        let at = rereading
            .iter()
            .position(|reread| *reread.by == *by && reread.uri == uri)?;
        let reading = sessions
            .iter_mut()
            .filter(|(_, subscribed)| *subscribed.by == *by)
            .filter_map(|(session, subscribed)| {
                let watch = subscribed.watching.get_mut(uri)?;
                std::mem::take(&mut watch.wanted).then_some((*session, watch.reads))
            })
            .collect::<Vec<_>>();
        if reading.is_empty() {
            rereading.swap_remove(at);
            return None;
        }
        rereading[at].again = false;
        Some(reading)
    }

    /// View `uri`, read again as `by` reads it for each of `reading`, read
    /// as `viewed`: the sessions to tell, and whether something moved it as
    /// it was read, to read it once more. Else it's no longer read again.
    fn read_again(
        &self,
        by: &Answerers,
        uri: &str,
        reading: &[(u64, u64)],
        viewed: Result<&Viewed, &str>,
    ) -> (Vec<Told>, bool) {
        let mut held = self.held();
        let Watched {
            sessions,
            rereading,
        } = &mut *held;
        let mut told = Vec::new();
        for (session, reads) in reading {
            let Some(subscribed) = sessions.get_mut(session) else {
                continue;
            };
            let Some(watch) = subscribed.watching.get_mut(uri) else {
                continue;
            };
            if watch.read_again(*reads, viewed) {
                told.push((*session, subscribed.peer.clone(), uri.to_owned()));
            }
        }
        let at = rereading
            .iter()
            .position(|reread| *reread.by == *by && reread.uri == uri);
        let again = at.is_some_and(|at| rereading[at].again);
        if let Some(at) = at.filter(|_| !again) {
            rereading.swap_remove(at);
        }
        (told, again)
    }

    /// Tell each of `told` its view moved. A session that's gone is dropped.
    async fn notify(&self, told: Vec<Told>) {
        let mut gone = BTreeSet::new();
        for (session, peer, uri) in told {
            if gone.contains(&session) {
                continue;
            }
            if peer
                .notify_resource_updated(ResourceUpdatedNotificationParam::new(uri))
                .await
                .is_err()
            {
                gone.insert(session);
            }
        }
        if !gone.is_empty() {
            self.held()
                .sessions
                .retain(|session, _| !gone.contains(session));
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
    _ends: Arc<SessionEnds>,
}

/// A session's end: as the last of its server goes, what it watched is let
/// go, so a session that ended holds nothing and is told nothing.
struct SessionEnds {
    id: u64,
    subscribers: Subscribers,
}

impl Drop for SessionEnds {
    fn drop(&mut self) {
        self.subscribers.held().sessions.remove(&self.id);
    }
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
        // A view is read as it is now: what the client reads is what it's
        // told moved from.
        let began = self.control.subscribers.reading(self.id, &request.uri);
        let read = apart(move || host.read(&by, &uri)).await?;
        let overtaken = self.control.subscribers.read(
            self.id,
            &request.uri,
            read.as_ref().map_err(String::as_str),
            began,
        );
        let viewed = read.map_err(failed)?;
        // A move that came while it was read may not be in it: the client is
        // told to read it again.
        if let Some(peer) = overtaken {
            let uri = request.uri.clone();
            tokio::spawn(async move {
                let _ = peer
                    .notify_resource_updated(ResourceUpdatedNotificationParam::new(uri))
                    .await;
            });
        }
        Ok(ReadResourceResponse::from(ReadResourceResult::new(
            viewed
                .documents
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
            .add(self.id, context.peer, Arc::clone(&self.by), request.uri);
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
        // a setting or a connector does: each view no store moves is told it
        // may have, on the port's runtime, which serves every session. What
        // it committed tells the views it moved, as every commit does.
        self.control
            .moved(&Moved::Commanded, &tokio::runtime::Handle::current());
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
    use serde_json::{Value, json};

    use super::{Moved, Telling, Watch, shown};
    use crate::control::{ViewMoves, Viewed};

    fn viewed(n: u64, at: u64, moves: ViewMoves) -> Viewed {
        Viewed {
            moves,
            ..Viewed::of(vec![json!({"n": n, "at": {"store_a": at}})], None)
        }
    }

    fn store(key: &str) -> Moved {
        Moved::Store(key.to_owned())
    }

    /// A session's watches go as its server ends: a client gone holds
    /// nothing here, and no deadline of a view it watched is waited on.
    #[test]
    #[expect(
        deprecated,
        reason = "the server serves protocol 2025-06-18, whose clients subscribe so"
    )]
    fn a_session_that_ends_lets_go_of_what_it_watched() -> Result<(), Box<dyn std::error::Error>> {
        use rmcp::ServiceExt as _;
        use std::sync::Arc;

        struct Host;
        impl crate::control::ControlHost for Host {
            fn read(&self, _: &runx_contracts::Answerers, _: &str) -> Result<Viewed, String> {
                Ok(viewed(1, 1, ViewMoves::Stores))
            }
            fn call(
                &self,
                _: &runx_contracts::Answerers,
                _: &str,
                _: serde_json::Map<String, Value>,
            ) -> Result<Value, crate::control::ControlRefusal> {
                Err("nothing to call".to_owned().into())
            }
        }
        let control = super::Control::new(
            super::ControlListing {
                views: Vec::new(),
                templates: Vec::new(),
                commands: Vec::new(),
            },
            Arc::new(Host),
        );
        let watching = || control.subscribers.held().sessions.len();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(async {
                let (theirs, ours) = tokio::io::duplex(64 * 1024);
                let session = control.session(runx_contracts::Answerers::terminal("ada".into()));
                let served = tokio::spawn(async move {
                    if let Ok(running) = session.serve(theirs).await {
                        let _ = running.waiting().await;
                    }
                });
                let client = ().serve(ours).await?;
                client
                    .subscribe(rmcp::model::SubscribeRequestParams::new("runx://today"))
                    .await?;
                assert_eq!(watching(), 1);
                client.cancel().await?;
                served.await?;
                assert_eq!(watching(), 0);
                Ok::<_, Box<dyn std::error::Error>>(())
            })
    }

    #[test]
    fn two_reads_show_the_same_whatever_moment_they_were_read_at() {
        let same = |left: &[Value], right: &[Value]| shown(left) == shown(right);
        let left: Vec<Value> = vec![json!({"n": 1, "at": {"store_a": 3}, "now": "10:00"})];
        assert!(same(
            &left,
            &[json!({"now": "11:00", "n": 1, "at": {"store_a": 9}})]
        ));
        assert!(!same(
            &left,
            &[json!({"n": 2, "at": {"store_a": 3}, "now": "10:00"})]
        ));
        assert!(
            same(&left, &[json!({"n": 1})]),
            "when each was read is aside"
        );
        assert!(!same(&left, &[json!({"n": 1, "m": 1})]));
        assert!(!same(&left, &[]));
        assert!(
            !same(
                &[json!({"n": 1}), json!({"m": 2})],
                &[json!({"n": 1, "m": 2})]
            ),
            "two documents never read as one"
        );
    }

    /// A commit to what a view reads tells its client without reading it,
    /// once until its client reads it, however many commits come.
    #[test]
    fn a_commit_tells_a_view_it_moves_once_until_its_client_reads_it() {
        let mut watch = Watch::default();
        assert!(!watch.read(Ok(&viewed(1, 3, ViewMoves::Stores)), 0));
        // A commit to another store moves nothing it shows.
        assert_eq!(watch.moved(&store("store_b")), Telling::Nothing);
        assert_eq!(watch.moved(&store("store_a")), Telling::Tell);
        assert_eq!(watch.moved(&store("store_a")), Telling::Nothing);
        assert!(!watch.read(Ok(&viewed(2, 5, ViewMoves::Stores)), watch.moved));
        assert_eq!(watch.moved(&store("store_a")), Telling::Tell);
        // Anything at all tells it without reading it, told or not.
        assert_eq!(watch.moved(&Moved::Anything), Telling::Tell);
    }

    /// What a view read of a store says which commits to it move it: one to
    /// a tree it read, or opening a stream its listing lists; and, as what
    /// another process wrote isn't known, any to a store it read anything of.
    #[test]
    fn a_commit_tells_a_view_only_when_it_wrote_to_what_the_view_read() {
        use crate::kernel::store::{Reading, Reads, Wrote};
        let mut reads = Reads::default();
        reads.note(Reading::Tree("run", "run_a"));
        reads.note(Reading::Keys("host:loops", Some("record")));
        let read = Viewed {
            reads: [("store_a".to_owned(), reads)].into(),
            ..viewed(1, 3, ViewMoves::Stores)
        };
        let wrote = |kind: &str, key: &str, opened| {
            Moved::Streams(
                "store_a".to_owned(),
                vec![Wrote {
                    kind: kind.to_owned(),
                    key: key.to_owned(),
                    opened,
                }],
            )
        };
        let mut watch = Watch::default();
        assert!(!watch.read(Ok(&read), 0));
        // Another run's tree, a record it lists appended to, and a stream
        // opened that it doesn't list move nothing it shows.
        assert_eq!(watch.moved(&wrote("run", "run_b", true)), Telling::Nothing);
        assert_eq!(
            watch.moved(&wrote("host:loops", "runx/record", false)),
            Telling::Nothing
        );
        assert_eq!(
            watch.moved(&wrote("host:loops", "runx/seen/1", true)),
            Telling::Nothing
        );
        assert_eq!(
            watch.moved(&wrote("run", "run_a/converse@1", false)),
            Telling::Tell
        );
        assert!(!watch.read(Ok(&read), watch.moved));
        assert_eq!(
            watch.moved(&wrote("host:loops", "triage/record", true)),
            Telling::Tell
        );
        assert!(!watch.read(Ok(&read), watch.moved));
        // A command tells it nothing: what the command committed does.
        assert_eq!(watch.moved(&Moved::Commanded), Telling::Nothing);
        assert_eq!(watch.moved(&store("store_a")), Telling::Tell);
        // A view that read only where the store stands is moved by none.
        let mut placed = Watch::default();
        let only = Viewed {
            reads: [("store_a".to_owned(), Reads::default())].into(),
            ..viewed(1, 3, ViewMoves::Stores)
        };
        assert!(!placed.read(Ok(&only), 0));
        assert_eq!(placed.moved(&store("store_a")), Telling::Nothing);
        assert_eq!(placed.moved(&wrote("run", "run_a", true)), Telling::Nothing);
    }

    /// A turn reads nothing again that it knows, and tells a view whose
    /// deadline came, once until its client reads it: time alone changed
    /// what it shows.
    #[test]
    fn a_turn_tells_a_view_whose_deadline_came() {
        let until = |until| Viewed {
            until: Some(until),
            ..viewed(1, 3, ViewMoves::Stores)
        };
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
        let mut watch = Watch::default();
        assert!(!watch.read(Ok(&until(later)), 0));
        assert_eq!(watch.moved(&Moved::Observed), Telling::Nothing);
        assert!(
            !watch.read(Ok(&until(std::time::SystemTime::UNIX_EPOCH)), watch.moved),
            "a turn that moved nothing overtakes no read"
        );
        assert_eq!(watch.moved(&Moved::Observed), Telling::Tell);
        assert_eq!(watch.moved(&Moved::Observed), Telling::Nothing);
        // Told, its deadline is spent: a host waiting on deadlines waits on
        // the next, not on one a client gone will never read past.
        assert_eq!(watch.deadline(), None);
        assert!(!watch.read(Ok(&until(later)), watch.moved));
        assert_eq!(watch.deadline(), Some(later));
    }

    /// A file a person edits tells a view whose documents name its store,
    /// and one only files move that names none, once until its client reads
    /// it; a commit never tells a view only files move.
    #[test]
    fn an_edit_tells_the_views_it_moves() {
        let edit = |key: &str| Moved::Files(key.to_owned());
        let mut stores = Watch::default();
        assert!(!stores.read(Ok(&viewed(1, 3, ViewMoves::Stores)), 0));
        assert_eq!(stores.moved(&edit("store_b")), Telling::Nothing);
        assert_eq!(stores.moved(&edit("store_a")), Telling::Tell);
        assert_eq!(stores.moved(&edit("store_a")), Telling::Nothing);
        let files = Viewed {
            documents: vec![json!({"n": 1})],
            moves: ViewMoves::Files,
            ..Viewed::of(Vec::new(), None)
        };
        let mut watch = Watch::default();
        assert!(!watch.read(Ok(&files), 0));
        assert_eq!(watch.moved(&store("store_a")), Telling::Nothing);
        assert_eq!(watch.moved(&Moved::Observed), Telling::Nothing);
        assert_eq!(watch.moved(&edit("store_b")), Telling::Tell);
        assert_eq!(watch.moved(&edit("store_b")), Telling::Nothing);
    }

    /// A client may watch a view and never read it: it's told as anything
    /// moves it, and read again on the turn after, as its read isn't known.
    /// Once known, it's told as what it reads moves.
    #[test]
    fn a_view_never_read_is_read_again_until_its_read_is_known() {
        let mut watch = Watch::default();
        assert_eq!(watch.moved(&store("store_b")), Telling::Tell);
        assert_eq!(watch.moved(&Moved::Observed), Telling::ReadAgain);
        assert!(watch.read_again(0, Ok(&viewed(1, 3, ViewMoves::Stores))));
        assert_eq!(watch.moved(&Moved::Observed), Telling::Nothing);
        assert_eq!(
            watch.moved(&store("store_a")),
            Telling::Nothing,
            "told, and its client hasn't read it since"
        );
    }

    #[test]
    fn a_read_overtaken_by_a_move_is_told_again() {
        let mut watch = Watch::default();
        let began = watch.moved;
        assert_eq!(watch.moved(&store("store_a")), Telling::Tell);
        assert!(
            watch.read(Ok(&viewed(1, 3, ViewMoves::Stores)), began),
            "it may not hold what moved"
        );
    }

    #[test]
    fn a_read_again_that_a_read_overtook_tells_nothing() {
        let mut watch = Watch::default();
        assert!(!watch.read(Err("locked"), 0));
        assert_eq!(watch.moved(&Moved::Observed), Telling::ReadAgain);
        // The client read it while it was read again.
        assert!(!watch.read(Ok(&viewed(2, 4, ViewMoves::Stores)), watch.moved));
        assert!(!watch.read_again(1, Ok(&viewed(2, 4, ViewMoves::Stores))));
        assert_eq!(
            watch.shown,
            Some(Ok(shown(&viewed(2, 4, ViewMoves::Stores).documents)))
        );
    }

    #[test]
    fn a_view_only_files_move_is_never_read_again_and_a_live_one_never_held() {
        let mut files = Watch::default();
        assert!(!files.read(Ok(&viewed(1, 3, ViewMoves::Files)), 0));
        assert_eq!(files.moved(&Moved::Observed), Telling::Nothing);
        assert_eq!(files.moved(&store("store_a")), Telling::Nothing);
        // A command may change what it shows, as a setting does.
        assert_eq!(files.moved(&Moved::Commanded), Telling::Tell);
        let mut live = Watch::default();
        assert!(!live.read(Ok(&viewed(1, 3, ViewMoves::Live)), 0));
        assert!(live.shown.is_none(), "a live view is never held");
        assert_eq!(live.moved(&store("store_a")), Telling::Nothing);
        assert_eq!(
            live.moved(&Moved::Files("store_a".to_owned())),
            Telling::Nothing
        );
        assert_eq!(live.moved(&Moved::Commanded), Telling::Tell);
        assert_eq!(live.moved(&Moved::Anything), Telling::Tell);
    }

    #[test]
    fn a_view_whose_read_fails_is_told_as_why_changes() {
        let mut watch = Watch::default();
        assert!(!watch.read(Err("locked"), 0));
        // Read again each turn until it reads: the same failure isn't told
        // again.
        assert_eq!(watch.moved(&Moved::Observed), Telling::ReadAgain);
        assert!(!watch.read_again(1, Err("locked")));
        assert_eq!(watch.moved(&Moved::Observed), Telling::ReadAgain);
        assert!(watch.read_again(1, Err("gone")));
        assert_eq!(watch.moved(&Moved::Observed), Telling::ReadAgain);
        assert!(watch.read_again(1, Ok(&viewed(1, 4, ViewMoves::Stores))));
    }
}
