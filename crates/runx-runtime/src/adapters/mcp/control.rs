//! runx's control server (control §6 and §7): a host's views as MCP
//! resources and its commands as tools, served the same to every client,
//! whatever carries it: the always-on's port for an agent on this machine,
//! or the link for a linked client. Who acts is the channel's to say, so
//! each session is served as whom its channel vouches for. The host says
//! what each view and command means; this carries them, and tells whoever
//! watches a view when its store moved.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
    /// A round of telling sessions their views changed is queued and hasn't
    /// begun: a change until it begins is told in it.
    queued: Arc<AtomicBool>,
}

impl ControlPort {
    /// Tell every session the views it watches changed: each reads them
    /// again at the store's new position.
    pub fn changed(&self) {
        (self.teller())();
    }

    /// `changed`, as something any thread may call, as often as stores move:
    /// changes that come while a round is queued are told in that round, so
    /// a run's burst of writes is one round, and one more for those after it
    /// began.
    pub fn teller(&self) -> impl Fn() + Send + Sync + 'static {
        let (handle, subscribers, queued) = (
            self.port.handle.clone(),
            self.control.subscribers.clone(),
            Arc::clone(&self.queued),
        );
        move || {
            if queued.swap(true, Ordering::AcqRel) {
                return;
            }
            let (subscribers, queued) = (subscribers.clone(), Arc::clone(&queued));
            handle.spawn(async move {
                queued.store(false, Ordering::Release);
                subscribers.changed().await;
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
        queued: Arc::new(AtomicBool::new(false)),
    })
}

/// Who's subscribed to which view, across every session: when a store
/// moves, each hears that the views it watches changed.
#[derive(Clone, Default)]
struct Subscribers(Arc<Mutex<BTreeMap<u64, Subscribed>>>);

/// A session's peer, and the views it watches.
type Subscribed = (Peer<RoleServer>, BTreeSet<String>);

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

    /// Tell every subscriber the views it watches changed. A session that's
    /// gone is dropped.
    async fn changed(&self) {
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
        let documents = apart(move || host.read(&by, &uri)).await?.map_err(failed)?;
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
