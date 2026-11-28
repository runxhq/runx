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
    /// `runtime`: each view a commit moves, or anything, is told without
    /// reading it, once until its client reads it; each view only reading it
    /// again would tell of is read again. A view is read again on its own for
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
}

/// What moved, as whoever watches a view is told of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Moved {
    /// A store, by its key ([`crate::KernelStore::key`]): the views whose
    /// documents name it, and those that name none, are told, once until
    /// their client reads them.
    Store(String),
    /// A turn: the clock moved. Each view the stores move whose deadline
    /// came is told, and each whose read isn't known is read again. What
    /// else a turn observes moved, another process's commits or a driver
    /// that began or ended, tells as its store.
    Observed,
    /// A longest wait passed: every view the stores move, and every view
    /// only reading again tells of, is read again, and told when what it
    /// shows changed, for what nothing says moved.
    Polled,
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
/// again. A commit to what a view a session watches reads tells its client
/// at once, and once until the client reads it, so how often it's read is
/// its client's; so does a turn that observed its store moved another way,
/// or its deadline come. Each longest wait reads it again for what nothing
/// says, and tells its client when what it reads now isn't what it last
/// showed, whatever the client did.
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

/// What a view showed: its documents, or why it couldn't be read.
type Shown = Result<Vec<Value>, String>;

/// A view a session watches: what it last showed, as its client read it or
/// as reading it again found it, none while that isn't known or for a live
/// view; the stores its documents name; what moves it, none until it's
/// read; its deadline; how many times its client read it; how many times
/// something that moves it moved, so a read that a move overtook is told
/// again; whether something moved it since it was last read again; and
/// whether its client was told it moved and hasn't read it since.
#[derive(Clone, Default)]
struct Watch {
    shown: Option<Shown>,
    stores: BTreeSet<String>,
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
            Moved::Store(_) if self.told => Telling::Nothing,
            // A commit says when what it read moved, as often as a run
            // commits: its client is told, and reads it as often as it
            // reads, never the port at the rate commits come.
            Moved::Anything | Moved::Store(_) => {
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
            // Anything else a turn observes moved tells as its store.
            Moved::Observed => return Telling::Nothing,
            // What nothing says moved, a file a person edits that no pass
            // records among it, each longest wait finds by reading again.
            Moved::Polled => Telling::ReadAgain,
        };
        self.moved += 1;
        telling
    }

    /// Whether `moved` may move this view: for one the stores move, a commit
    /// to a store it names, or to any when it names none, and what runx
    /// observes; for one only reading again tells of, a longest wait; for a
    /// live one, only anything at all; and for one not read yet, or whose
    /// last read failed, whatever moved.
    fn moved_by(&self, moved: &Moved) -> bool {
        match (moved, self.moves) {
            (Moved::Anything, _) | (_, None) => true,
            (_, Some(ViewMoves::Live)) => false,
            (Moved::Polled, Some(_)) | (Moved::Observed, Some(ViewMoves::Stores)) => true,
            (Moved::Store(key), Some(ViewMoves::Stores)) => {
                self.stores.is_empty() || self.stores.contains(key)
            }
            (Moved::Store(_) | Moved::Observed, Some(ViewMoves::Polled)) => false,
        }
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
            (Some(Ok(shown)), Ok(viewed)) => !same(shown, &viewed.documents),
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
                self.moves = Some(viewed.moves);
                self.until = viewed.until;
                self.shown =
                    (viewed.moves != ViewMoves::Live).then(|| Ok(viewed.documents.clone()));
            }
            Err(why) => {
                self.stores.clear();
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

/// Whether two reads of a view show the same, the moment each document was
/// read at aside.
fn same(left: &[Value], right: &[Value]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).all(
            |(left, right)| match (left.as_object(), right.as_object()) {
                (Some(left), Some(right)) => {
                    let shown = |document: &'_ Map<String, Value>| {
                        document.len()
                            - MOMENT
                                .iter()
                                .filter(|key| document.contains_key(**key))
                                .count()
                    };
                    shown(left) == shown(right)
                        && left
                            .iter()
                            .filter(|(key, _)| !MOMENT.contains(&key.as_str()))
                            .all(|(key, value)| right.get(key) == Some(value))
                }
                _ => left == right,
            },
        )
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

    /// The first deadline to come of any view watched.
    fn deadline(&self) -> Option<std::time::SystemTime> {
        self.held()
            .sessions
            .values()
            .flat_map(|subscribed| subscribed.watching.values())
            .filter_map(|watch| watch.until)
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
        // a setting or a connector does: every view is told it may have, on
        // the port's runtime, which serves every session.
        self.control
            .moved(&Moved::Anything, &tokio::runtime::Handle::current());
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

    use super::{Moved, Telling, Watch, same};
    use crate::control::{ViewMoves, Viewed};

    fn viewed(n: u64, at: u64, moves: ViewMoves) -> Viewed {
        Viewed {
            documents: vec![json!({"n": n, "at": {"store_a": at}})],
            until: None,
            moves,
        }
    }

    fn store(key: &str) -> Moved {
        Moved::Store(key.to_owned())
    }

    #[test]
    fn two_reads_show_the_same_whatever_moment_they_were_read_at() {
        let left: Vec<Value> = vec![json!({"n": 1, "at": {"store_a": 3}, "now": "10:00"})];
        assert!(same(
            &left,
            &[json!({"n": 1, "at": {"store_a": 9}, "now": "11:00"})]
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
    }

    /// What nothing says moved, each longest wait reads again: it's told
    /// only when what it reads now isn't what it showed, whether or not its
    /// client read it since it was told.
    #[test]
    fn a_longest_wait_tells_a_view_only_when_what_it_reads_now_isnt_what_it_showed() {
        let mut watch = Watch::default();
        assert!(!watch.read(Ok(&viewed(1, 3, ViewMoves::Stores)), 0));
        // The same, at a later position, isn't told.
        assert_eq!(watch.moved(&Moved::Polled), Telling::ReadAgain);
        assert!(!watch.read_again(1, Ok(&viewed(1, 4, ViewMoves::Stores))));
        // What changed is told once: the next read again compares with what
        // told it.
        assert_eq!(watch.moved(&Moved::Polled), Telling::ReadAgain);
        assert!(watch.read_again(1, Ok(&viewed(2, 4, ViewMoves::Stores))));
        assert_eq!(watch.moved(&Moved::Polled), Telling::ReadAgain);
        assert!(!watch.read_again(1, Ok(&viewed(2, 5, ViewMoves::Stores))));
        // Told by a commit once its client read it, and not read since, a
        // longest wait still reads it again.
        assert!(!watch.read(Ok(&viewed(2, 5, ViewMoves::Stores)), watch.moved));
        assert_eq!(watch.moved(&store("store_a")), Telling::Tell);
        assert_eq!(watch.moved(&Moved::Polled), Telling::ReadAgain);
        assert!(watch.read_again(2, Ok(&viewed(3, 6, ViewMoves::Stores))));
    }

    /// A client may watch a view and never read it: it's told as commits
    /// move it, read again on the turn after, as its read isn't known, then
    /// each longest wait as what it shows changes.
    #[test]
    fn a_view_never_read_is_told_as_what_it_shows_changes() {
        let mut watch = Watch::default();
        assert_eq!(watch.moved(&store("store_b")), Telling::Tell);
        assert_eq!(watch.moved(&Moved::Observed), Telling::ReadAgain);
        assert!(watch.read_again(0, Ok(&viewed(1, 3, ViewMoves::Stores))));
        assert_eq!(watch.moved(&Moved::Observed), Telling::Nothing);
        assert_eq!(watch.moved(&Moved::Polled), Telling::ReadAgain);
        assert!(!watch.read_again(0, Ok(&viewed(1, 3, ViewMoves::Stores))));
        assert_eq!(watch.moved(&Moved::Polled), Telling::ReadAgain);
        assert!(watch.read_again(0, Ok(&viewed(2, 4, ViewMoves::Stores))));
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
        assert!(!watch.read(Ok(&viewed(1, 3, ViewMoves::Stores)), 0));
        assert_eq!(watch.moved(&Moved::Polled), Telling::ReadAgain);
        // The client read it while it was read again.
        assert!(!watch.read(Ok(&viewed(2, 4, ViewMoves::Stores)), watch.moved));
        assert!(!watch.read_again(1, Ok(&viewed(2, 4, ViewMoves::Stores))));
        assert_eq!(
            watch.shown,
            Some(Ok(viewed(2, 4, ViewMoves::Stores).documents))
        );
    }

    #[test]
    fn a_polled_view_is_read_again_each_longest_wait_and_a_live_one_never_held() {
        let mut polled = Watch::default();
        assert!(!polled.read(Ok(&viewed(1, 3, ViewMoves::Polled)), 0));
        assert_eq!(polled.moved(&Moved::Observed), Telling::Nothing);
        assert_eq!(polled.moved(&Moved::Polled), Telling::ReadAgain);
        // A longest wait reads every view the stores move again too.
        let mut stores = Watch::default();
        assert!(!stores.read(Ok(&viewed(1, 3, ViewMoves::Stores)), 0));
        assert_eq!(stores.moved(&Moved::Polled), Telling::ReadAgain);
        let mut live = Watch::default();
        assert!(!live.read(Ok(&viewed(1, 3, ViewMoves::Live)), 0));
        assert!(live.shown.is_none(), "a live view is never held");
        assert_eq!(live.moved(&store("store_a")), Telling::Nothing);
        assert_eq!(live.moved(&Moved::Anything), Telling::Tell);
    }

    #[test]
    fn a_view_whose_read_fails_is_told_as_why_changes() {
        let mut watch = Watch::default();
        assert!(!watch.read(Ok(&viewed(1, 3, ViewMoves::Stores)), 0));
        assert_eq!(watch.moved(&Moved::Polled), Telling::ReadAgain);
        assert!(watch.read_again(1, Err("locked")));
        // Read again each turn until it reads: the same failure isn't told
        // again.
        assert_eq!(watch.moved(&Moved::Observed), Telling::ReadAgain);
        assert!(!watch.read_again(1, Err("locked")));
        assert!(watch.read_again(1, Ok(&viewed(1, 4, ViewMoves::Stores))));
    }
}
