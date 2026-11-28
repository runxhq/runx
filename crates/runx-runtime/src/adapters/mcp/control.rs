//! runx's control server (control §6 and §7): a host's views as MCP
//! resources and its commands as tools, served the same to every client,
//! whatever carries it: the always-on's port for an agent on this machine,
//! or the link for a linked client. Who acts is the channel's to say, so
//! each session is served as whom its channel vouches for. The host says
//! what each view and command means; this carries them, and tells whoever
//! watches a view when its store moved.

use std::collections::{BTreeMap, BTreeSet};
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

/// A view a session watches: the stores its last read named, None until a
/// read of it succeeded; how many reads of it are on their way; and what it
/// last showed, held while it stands ([`Shown`]).
#[derive(Clone, Default)]
struct Watch {
    stores: Option<BTreeSet<String>>,
    reading: usize,
    shown: Option<Shown>,
}

/// What a view showed, held while it stands: nothing its read read in the
/// stores its documents name has moved since they were worked out, what it
/// read that no commit moves reads as it read, and nothing told every view
/// it moved. A view is held when its documents name the stores they show,
/// or what its read read is known.
#[derive(Clone)]
struct Shown {
    documents: Vec<Value>,
    anything: u64,
    /// What its read read, as the stores and its observations recorded it;
    /// none when that isn't known, and then any commit to a store it names
    /// may have moved it.
    read: Option<crate::kernel::read_model::ReadSet>,
    /// Where each store its read read that its documents don't name was as
    /// the read ended: any commit to one moves what it shows.
    unnamed: BTreeMap<String, u64>,
}

impl Shown {
    /// What `documents`, worked out from the stores at `before` with
    /// `anything` told, show while they stand: None unless each document
    /// names its stores, each at the position it was at as the work began.
    fn of(
        documents: &[Value],
        before: &BTreeMap<String, u64>,
        anything: u64,
        read: Option<crate::kernel::read_model::ReadSet>,
    ) -> Option<Self> {
        // A document that names its stores names each at the position it was
        // at as the work began; one that names none is held only while what
        // its read read is known.
        let held = !documents.is_empty()
            && documents.iter().all(|document| {
                match document.get("at").and_then(Value::as_object) {
                    Some(at) if !at.is_empty() => at.iter().all(|(store, position)| {
                        position.as_u64().is_some()
                            && position.as_u64() == before.get(store).copied()
                    }),
                    _ => read.is_some(),
                }
            });
        let named = positions(documents);
        let unnamed = read
            .iter()
            .flat_map(crate::kernel::read_model::ReadSet::stores)
            .map(crate::KernelStore::key_of)
            .filter(|key| !named.contains_key(key))
            .filter_map(|key| Some((key.clone(), crate::KernelStore::position_of_key(&key)?)))
            .collect();
        held.then(|| Self {
            documents: documents.to_vec(),
            anything,
            read,
            unnamed,
        })
    }

    /// Each store it shows or read, by key.
    fn stores(&self) -> BTreeSet<String> {
        positions(&self.documents)
            .into_keys()
            .chain(self.unnamed.keys().cloned())
            .collect()
    }

    /// What it shows now, while it still shows what is: nothing told every
    /// view it moved, what it read that no commit moves reads as it read,
    /// unless `polled` says a longest wait passed and it read something only
    /// reading it again tells of, and no commit to a store it names, by any
    /// process, moved what it read there. Its documents are then where each
    /// store is now. None once it may not show what is.
    fn now(&self, anything: u64, polled: bool) -> Option<Self> {
        if self.anything != anything {
            return None;
        }
        if let Some(read) = &self.read
            && ((polled && read.polled()) || !read.observations_stand())
        {
            return None;
        }
        let mut documents = self.documents.clone();
        for (key, at) in positions(&self.documents) {
            let store = crate::KernelStore::held_of_key(&key)?;
            let now = store.position().ok()?;
            if now == at {
                continue;
            }
            let read = self.read.as_ref()?;
            if read.moved_by(store.path(), &store.moved(at, now).ok()?) {
                return None;
            }
            for document in &mut documents {
                if let Some(positions) = document.get_mut("at").and_then(Value::as_object_mut)
                    && positions.contains_key(&key)
                {
                    positions.insert(key.clone(), Value::from(now));
                }
            }
        }
        if self
            .unnamed
            .iter()
            .any(|(key, at)| crate::KernelStore::position_of_key(key) != Some(*at))
        {
            return None;
        }
        Some(Self {
            documents,
            anything,
            read: self.read.clone(),
            unnamed: self.unnamed.clone(),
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

/// Where each of `stores` is now.
fn now_at(stores: &BTreeSet<String>) -> BTreeMap<String, u64> {
    stores
        .iter()
        .filter_map(|store| Some((store.clone(), crate::KernelStore::position_of_key(store)?)))
        .collect()
}

impl Watch {
    /// Whether what moved is something this view shows: a store its last
    /// read named, none for a view whose documents name none; for one not yet
    /// read, or one being read, which may name another, any store.
    fn shows(&self, moved: &Pending) -> bool {
        moved.anything
            || moved.observed
            || moved.polled
            || match &self.stores {
                Some(stores) if self.reading == 0 => {
                    moved.stores.iter().any(|store| stores.contains(store))
                }
                _ => !moved.stores.is_empty(),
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

    /// What session `session` holds of `uri`, while it shows what is.
    fn held(&self, session: u64, uri: &str) -> Option<Vec<Value>> {
        let anything = self.anything.load(Ordering::SeqCst);
        let mut sessions = self.sessions.lock().ok()?;
        let watch = sessions.get_mut(&session)?.watching.get_mut(uri)?;
        let now = watch.shown.as_ref()?.now(anything, false)?;
        let documents = now.documents.clone();
        watch.shown = Some(now);
        Some(documents)
    }

    /// Session `session` begins to read `uri`: until the read is done, any
    /// store that moves is told, since the read may name it. Where the stores
    /// it last named are now, and how many times anything has moved.
    fn reading(&self, session: u64, uri: &str) -> (BTreeMap<String, u64>, u64) {
        let anything = self.anything.load(Ordering::SeqCst);
        let mut stores = BTreeSet::new();
        if let Ok(mut held) = self.sessions.lock()
            && let Some(watch) = held
                .get_mut(&session)
                .and_then(|subscribed| subscribed.watching.get_mut(uri))
        {
            watch.reading += 1;
            stores = watch.stores.clone().unwrap_or_default();
        }
        (now_at(&stores), anything)
    }

    /// Session `session` read `uri` as `documents`, begun with the stores at
    /// `before` and anything told `anything` times: the view shows what the
    /// stores their positions (`at`) name hold, is told again when one of
    /// them moves, and is held while they stand.
    fn read(
        &self,
        session: u64,
        uri: &str,
        documents: Option<&[Value]>,
        (before, anything): (BTreeMap<String, u64>, u64),
        read: Option<crate::kernel::read_model::ReadSet>,
    ) {
        if let Ok(mut held) = self.sessions.lock()
            && let Some(watch) = held
                .get_mut(&session)
                .and_then(|subscribed| subscribed.watching.get_mut(uri))
        {
            watch.reading = watch.reading.saturating_sub(1);
            if let Some(documents) = documents {
                watch.shown = Shown::of(documents, &before, anything, read);
                watch.stores = Some(
                    watch
                        .shown
                        .as_ref()
                        .map_or_else(|| positions(documents).into_keys().collect(), Shown::stores),
                );
            } else {
                watch.stores = None;
                watch.shown = None;
            }
        }
    }

    /// Tell each session of each view it watches that shows what `moved`
    /// names, unless what it last showed still shows what is, which is then
    /// held where its stores are now. A session that's gone is dropped.
    async fn changed(&self, moved: &Pending) {
        let anything = self.anything.load(Ordering::SeqCst);
        let told = match self.sessions.lock() {
            Ok(mut held) => held
                .iter_mut()
                .map(|(session, subscribed)| {
                    let uris = subscribed
                        .watching
                        .iter_mut()
                        .filter(|(_, watch)| watch.shows(moved))
                        .filter_map(|(uri, watch)| {
                            match watch
                                .shown
                                .as_ref()
                                .and_then(|shown| shown.now(anything, moved.polled))
                            {
                                Some(now) => {
                                    watch.shown = Some(now);
                                    None
                                }
                                None => Some(uri.clone()),
                            }
                        })
                        .collect::<Vec<_>>();
                    (*session, subscribed.peer.clone(), uris)
                })
                .filter(|(_, _, uris)| !uris.is_empty())
                .collect::<Vec<_>>(),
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
                let read =
                    apart(move || crate::kernel::read_model::recording(|| host.read(&by, &uri)))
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
    use serde_json::json;

    use super::Shown;
    use crate::kernel::read_model::{observe_file, recording};
    use crate::kernel::store::{Append, Expected, KernelStore};

    type Tested = Result<(), Box<dyn std::error::Error>>;

    fn append(store: &KernelStore, key: &str) -> Tested {
        let version = store.version_of("host:views", key)?;
        let expected = if version == 0 {
            Expected::Absent
        } else {
            Expected::Version(version)
        };
        store.append(vec![Append::host(
            "host:views".to_owned(),
            key.to_owned(),
            expected,
            "said".to_owned(),
            &json!({"n": version + 1}),
        )?])?;
        Ok(())
    }

    /// What a view showed is held, at where its store is now, while nothing
    /// it read moves: a commit to what it didn't read leaves it shown, one to
    /// what it read, or a file it read that changes, doesn't.
    #[test]
    fn a_view_stands_until_what_it_read_moves() -> Tested {
        let root = tempfile::tempdir()?;
        let store = KernelStore::open(root.path())?;
        let file = root.path().join("loop.yaml");
        std::fs::write(&file, "calls: ./skills/a#b\n")?;
        append(&store, "read")?;
        let (_, read) = recording(|| {
            observe_file(&file);
            store.read_rows("host:views", "read", 0, None)
        });
        let at = store.position()?;
        let shown = Shown::of(
            &[json!({"at": {store.key(): at}})],
            &std::collections::BTreeMap::from([(store.key(), at)]),
            0,
            Some(read),
        )
        .ok_or("held")?;
        append(&store, "unread")?;
        let held = shown
            .now(0, false)
            .ok_or("a commit it didn't read leaves it shown")?;
        assert_eq!(held.documents[0]["at"][store.key()], at + 1);
        append(&store, "read")?;
        assert!(
            held.now(0, false).is_none(),
            "a commit to what it read moves it"
        );
        let unmoved = Shown::of(
            &held.documents,
            &std::collections::BTreeMap::from([(store.key(), at + 1)]),
            0,
            held.read.clone(),
        )
        .ok_or("held")?;
        std::fs::write(&file, "calls: ./skills/a#c, edited by hand\n")?;
        assert!(
            unmoved.now(0, false).is_none(),
            "a file it read that changed moves it"
        );
        Ok(())
    }
}
