//! The link runx serves itself (`docs/link.md`, "Served by runx"): the
//! always-on listens at the address the person gave it, apart from its own
//! port, and answers a browser as a relay would, with nothing between them:
//! the app, linking by a code, each client's signed sessions, and their
//! notifications.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, Method, Request, Response, StatusCode};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, Limited, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use ring::rand::{SecureRandom as _, SystemRandom};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use super::notify::{Notifier, Refused};
use super::{
    Linked, SENDING, SESSIONS_EACH, Session, decode, digest, point, read_clients, read_link,
    verified,
};
use crate::time::{millis_of, wall_millis};

/// How long a client waits for runx's answer before it's told runx didn't
/// answer.
const ANSWER_WITHIN: Duration = Duration::from_secs(30);
/// How often a session's stream carries a heartbeat, so a client hears a
/// stream that died in a proxy as silence.
const BEAT_EVERY: Duration = Duration::from_secs(15);
/// The largest message a client may send, in bytes.
const MESSAGE_MOST: usize = 1 << 20;
/// How long a request's body may take to arrive.
const BODY_WITHIN: Duration = Duration::from_secs(30);
/// The most a link request, or anything but a client's message, holds.
const SMALL_MOST: usize = 16_384;
/// How far a request the link answers itself may be signed from runx's
/// clock.
const SIGNED_SKEW_MILLIS: i64 = 5 * 60_000;
/// What a session's stream may have waiting to be written.
const STREAM_WAITING: usize = 64;

type Body = BoxBody<Bytes, Infallible>;

/// What a client's request waits on: runx's answer, or its session closing
/// under it.
enum Answer {
    Text(String),
    Closed,
}

/// A session open at the link: what runx checks it by, the streams that
/// carry what runx sends it unasked, and the requests waiting on an answer,
/// by their JSON-RPC id.
struct Open {
    session: Session,
    streams: BTreeMap<u64, mpsc::Sender<String>>,
    waiting: BTreeMap<String, oneshot::Sender<Answer>>,
}

/// The served link: the link it serves for, the app beside runx, the
/// notifier, and its open sessions.
pub(super) struct Served {
    linked: Linked,
    home: String,
    app: Option<PathBuf>,
    notifier: Arc<Notifier>,
    open: Mutex<BTreeMap<String, Open>>,
    counted: AtomicU64,
    sends: mpsc::Sender<Value>,
}

impl Served {
    /// Serve `linked`'s home, `home` by its id, with the app at `app`: each
    /// session's server says what it sends through the channel `route`
    /// reads.
    pub(super) fn new(
        linked: Linked,
        home: String,
        app: Option<PathBuf>,
        notifier: Arc<Notifier>,
    ) -> Arc<Self> {
        let (sends, said) = mpsc::channel(SENDING);
        let served = Arc::new(Self {
            linked,
            home,
            app,
            notifier,
            open: Mutex::default(),
            counted: AtomicU64::new(0),
            sends,
        });
        tokio::spawn(route(Arc::downgrade(&served), said));
        served
    }

    fn open(&self) -> MutexGuard<'_, BTreeMap<String, Open>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Answer browsers on `listener` until it's dropped with this task.
    pub(super) async fn accept(self: Arc<Self>, listener: tokio::net::TcpListener) {
        while let Ok((stream, _)) = listener.accept().await {
            let served = Arc::clone(&self);
            tokio::spawn(async move {
                let service = hyper::service::service_fn(move |request| {
                    let served = Arc::clone(&served);
                    async move { Ok::<_, Infallible>(served.answer(request).await) }
                });
                // A client's error ends its connection, never the link; one
                // that hasn't sent a request's headers within hyper's thirty
                // seconds is let go.
                let _ = http1::Builder::new()
                    .timer(TokioTimer::new())
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    }

    async fn answer(self: Arc<Self>, request: Request<Incoming>) -> Response<Body> {
        let path = request.uri().path().to_owned();
        // What anyone may read is answered to a probe's HEAD as to GET, its
        // body left off by hyper; a session's stream is opened by GET alone.
        match (request.method().clone(), path.as_str()) {
            (Method::GET | Method::HEAD, "/health") => json_response(
                StatusCode::OK,
                &json!({"status": "ok", "service": "runx-link"}),
            ),
            (Method::GET | Method::HEAD, "/app") => Response::builder()
                .status(StatusCode::FOUND)
                .header("location", "/app/")
                .body(empty())
                .unwrap_or_else(|_| empty_response(StatusCode::INTERNAL_SERVER_ERROR)),
            (Method::GET | Method::HEAD, path) if path.starts_with("/app/") => {
                self.app_file(path).await
            }
            (Method::POST, "/link/clients") => self.link_client(request).await,
            (Method::POST, "/link/mcp") => self.message(request).await,
            (Method::GET, "/link/mcp") => self.stream(&request),
            (Method::DELETE, "/link/mcp") => self.close_asked(&request),
            (_, path) if path == "/link/notify" || path.starts_with("/link/notify/") => {
                self.notify(request).await
            }
            _ => error_response(StatusCode::NOT_FOUND, "link_route_unknown", "no such route"),
        }
    }

    /// `POST /link/clients`: a client links with the code runx printed.
    async fn link_client(&self, request: Request<Incoming>) -> Response<Body> {
        let body = match read_body(request.into_body(), SMALL_MOST).await {
            Ok(body) => body,
            Err(refused) => return refused,
        };
        let asked: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        let text = |key: &str| asked.get(key).and_then(Value::as_str).map(str::trim);
        let (Some(code), Some(name), Some(key), Some(proof)) =
            (text("code"), text("name"), text("key"), text("proof"))
        else {
            return invalid_link();
        };
        if !is_digest(code) || name.is_empty() || key.is_empty() || proof.is_empty() {
            return invalid_link();
        }
        // A code no client may enter is unknown, as a relay says it.
        let now = wall_millis();
        let waits = read_link(&self.linked.home)
            .ok()
            .flatten()
            .is_some_and(|link| {
                link.codes.iter().any(|kept| {
                    digest(&kept.code) == code
                        && millis_of(&kept.until).is_some_and(|until| until > now)
                })
            });
        if !waits {
            return error_response(
                StatusCode::NOT_FOUND,
                "link_code_unknown",
                "no runx waits for that code; run runx link for a new one",
            );
        }
        let frame = json!({"code": code, "name": name, "key": key, "proof": proof});
        match self.linked.link_client(&frame) {
            Ok(client) => json_response(
                StatusCode::OK,
                &json!({"client": client, "home": self.home}),
            ),
            Err(why) => error_response(StatusCode::FORBIDDEN, "link_refused", why),
        }
    }

    /// `POST /link/mcp`: one signed message; runx's answer is the response.
    async fn message(&self, request: Request<Incoming>) -> Response<Body> {
        let who = match self.client_headers(request.headers()) {
            Ok(who) => who,
            Err(refused) => return refused,
        };
        let named = request
            .headers()
            .get("mcp-session-id")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let body = match read_body(request.into_body(), MESSAGE_MOST).await {
            Ok(body) => body,
            Err(refused) => return refused,
        };
        let Ok(body) = String::from_utf8(body) else {
            return invalid_message();
        };
        let Some(message) = serde_json::from_str::<Value>(&body)
            .ok()
            .filter(Value::is_object)
        else {
            return invalid_message();
        };
        let (session, signed_session, opening) = match named {
            Some(session) => {
                if let Err(refused) = self.theirs(&session, &who.client) {
                    return refused;
                }
                (session.clone(), session, false)
            }
            None => {
                if message.get("method").and_then(Value::as_str) != Some("initialize") {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        "link_session_required",
                        "a session begins with initialize",
                    );
                }
                match self.open_session(&who.client) {
                    Ok(session) => (session, String::new(), true),
                    Err(refused) => return refused,
                }
            }
        };
        let id = message
            .get("id")
            .filter(|id| !id.is_null())
            .map(Value::to_string);
        let asks = id.is_some() && message.get("method").is_some_and(Value::is_string);
        let frame =
            json!({"time": who.time, "signed_session": signed_session, "signature": who.signature});
        let answer = {
            let mut open = self.open();
            let Some(held) = open.get_mut(&session) else {
                return session_closed();
            };
            if let Err(why) = verified(&mut held.session, &session, &frame, &body) {
                drop(open);
                if opening {
                    self.close(&session);
                }
                return rpc_error(&message, &session, -32600, &why);
            }
            let answer = asks.then(|| {
                let (answered, answer) = oneshot::channel();
                if let Some(id) = &id {
                    held.waiting.insert(id.clone(), answered);
                }
                answer
            });
            match held.session.to_server.try_send(body) {
                Ok(()) => answer,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    if let Some(id) = &id {
                        held.waiting.remove(id);
                    }
                    return rpc_error(
                        &message,
                        &session,
                        -32000,
                        &format!(
                            "runx is busy with this session's {} messages before it: send it again once one is answered",
                            super::WAITING_EACH
                        ),
                    );
                }
                // Its server ended.
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    drop(open);
                    self.close(&session);
                    return session_closed();
                }
            }
        };
        let Some(answer) = answer else {
            return with_session(empty_response(StatusCode::ACCEPTED), &session);
        };
        match tokio::time::timeout(ANSWER_WITHIN, answer).await {
            Ok(Ok(Answer::Text(text))) => {
                // An initialize runx refused leaves no session open.
                if opening
                    && serde_json::from_str::<Value>(&text)
                        .is_ok_and(|answer| answer.get("error").is_some())
                {
                    self.close(&session);
                }
                with_session(
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "application/json")
                        .body(full(text))
                        .unwrap_or_else(|_| empty_response(StatusCode::INTERNAL_SERVER_ERROR)),
                    &session,
                )
            }
            Ok(Ok(Answer::Closed) | Err(_)) => session_closed(),
            Err(_) => {
                if let Some(id) = &id
                    && let Some(held) = self.open().get_mut(&session)
                {
                    held.waiting.remove(id);
                }
                if opening {
                    self.close(&session);
                }
                error_response(
                    StatusCode::GATEWAY_TIMEOUT,
                    "link_runx_silent",
                    "runx didn't answer",
                )
            }
        }
    }

    /// Open a session for `client`: its oldest closes once it holds as many
    /// as it keeps.
    fn open_session(&self, client: &str) -> Result<String, Response<Body>> {
        let Some(client) = read_clients(&self.linked.home)
            .ok()
            .and_then(|clients| clients.into_iter().find(|known| known.id == client))
        else {
            return Err(session_closed());
        };
        let oldest = {
            let open = self.open();
            let mut theirs = open
                .iter()
                .filter(|(_, held)| held.session.client.id == client.id)
                .map(|(id, held)| (held.session.opened, id.clone()))
                .collect::<Vec<_>>();
            theirs.sort();
            (theirs.len() >= SESSIONS_EACH).then(|| theirs.swap_remove(0).1)
        };
        if let Some(oldest) = oldest {
            self.close(&oldest);
        }
        let session = mint("s").map_err(|why| {
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "link_session_unopened",
                why,
            )
        })?;
        let to_server = self
            .linked
            .serve(session.clone(), &client, self.sends.clone());
        let opened = self.counted.fetch_add(1, Ordering::Relaxed) + 1;
        self.open().insert(
            session.clone(),
            Open {
                session: Session {
                    client,
                    ids: BTreeMap::new(),
                    to_server,
                    opened,
                },
                streams: BTreeMap::new(),
                waiting: BTreeMap::new(),
            },
        );
        Ok(session)
    }

    /// Whether `session` is open and `client`'s.
    fn theirs(&self, session: &str, client: &str) -> Result<(), Response<Body>> {
        match self.open().get(session) {
            Some(held) if held.session.client.id == client => Ok(()),
            _ => Err(error_response(
                StatusCode::NOT_FOUND,
                "link_session_unknown",
                "no such session; initialize again",
            )),
        }
    }

    /// `GET /link/mcp`: what runx sends the session unasked, as it sends it.
    fn stream(self: &Arc<Self>, request: &Request<Incoming>) -> Response<Body> {
        let session = match self.proven_session(request) {
            Ok(session) => session,
            Err(refused) => return refused,
        };
        let (carry, mut carried) = mpsc::channel::<String>(STREAM_WAITING);
        let stream = self.counted.fetch_add(1, Ordering::Relaxed);
        match self.open().get_mut(&session) {
            Some(held) => {
                held.streams.insert(stream, carry);
            }
            None => return session_closed(),
        }
        let (write, written) = mpsc::channel::<Result<Frame<Bytes>, Infallible>>(STREAM_WAITING);
        let served = Arc::clone(self);
        let ended = session.clone();
        tokio::spawn(async move {
            let mut beat = tokio::time::interval(BEAT_EVERY);
            beat.tick().await;
            loop {
                let frame = tokio::select! {
                    said = carried.recv() => match said {
                        Some(text) => format!("event: message\ndata: {text}\n\n"),
                        // The session closed.
                        None => break,
                    },
                    _ = beat.tick() => ": beat\n\n".to_owned(),
                    () = write.closed() => break,
                };
                if write
                    .send(Ok(Frame::data(Bytes::from(frame))))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            served.stream_ended(&ended, stream);
        });
        let mut written = written;
        let body = StreamBody::new(futures_util::stream::poll_fn(move |context| {
            written.poll_recv(context)
        }));
        with_session(
            Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "text/event-stream")
                .header("cache-control", "no-cache")
                .body(BodyExt::boxed(body))
                .unwrap_or_else(|_| empty_response(StatusCode::INTERNAL_SERVER_ERROR)),
            &session,
        )
    }

    /// A stream of `session` ended: its client went, a tab closed or a
    /// connection lost. Once its last stream is gone, the session ends with
    /// it, and a client that comes back begins another.
    fn stream_ended(&self, session: &str, stream: u64) {
        let last = {
            let mut open = self.open();
            let Some(held) = open.get_mut(session) else {
                return;
            };
            held.streams.remove(&stream);
            held.streams.is_empty()
        };
        if last {
            self.close(session);
        }
    }

    /// `DELETE /link/mcp`: the session ends.
    fn close_asked(&self, request: &Request<Incoming>) -> Response<Body> {
        match self.proven_session(request) {
            Ok(session) => {
                self.close(&session);
                empty_response(StatusCode::NO_CONTENT)
            }
            Err(refused) => refused,
        }
    }

    /// The session a request the link answers itself names, when it's its
    /// client's, signed in time with the client's key over its method, its
    /// path and the session.
    fn proven_session(&self, request: &Request<Incoming>) -> Result<String, Response<Body>> {
        let who = self.client_headers(request.headers())?;
        let session = request
            .headers()
            .get("mcp-session-id")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
            .ok_or_else(|| {
                error_response(
                    StatusCode::BAD_REQUEST,
                    "link_session_required",
                    "a request after initialize names its session in mcp-session-id",
                )
            })?;
        self.theirs(&session, &who.client)?;
        let key = self
            .open()
            .get(&session)
            .map(|held| held.session.client.key.clone())
            .ok_or_else(session_closed)?;
        if !in_time(&who.time) {
            return Err(time_off());
        }
        let words = signed_words(&who.time, request.method(), request.uri().path(), &session);
        if !signed_by(&key, &words, &who.signature) {
            return Err(error_response(
                StatusCode::UNAUTHORIZED,
                "link_signature_invalid",
                "the signature isn't this session's client's",
            ));
        }
        Ok(session)
    }

    /// End every session, as the link stops being served here.
    pub(super) fn close_all(&self) {
        let sessions = self.open().keys().cloned().collect::<Vec<_>>();
        for session in sessions {
            self.close(&session);
        }
    }

    /// End `session`: what waits on its answer is told it closed, its streams
    /// end, and its server hears its input end.
    fn close(&self, session: &str) {
        let held = self.open().remove(session);
        if let Some(held) = held {
            for (_, answered) in held.waiting {
                let _ = answered.send(Answer::Closed);
            }
        }
    }

    /// `/link/notify…`: a linked client's notifications, each request signed
    /// with its key over its method, path and body.
    async fn notify(&self, request: Request<Incoming>) -> Response<Body> {
        let (parts, body) = request.into_parts();
        let who = match self.client_headers(&parts.headers) {
            Ok(who) => who,
            Err(refused) => return refused,
        };
        if !in_time(&who.time) {
            return time_off();
        }
        let clients = read_clients(&self.linked.home).unwrap_or_default();
        let Some(client) = clients.iter().find(|client| client.id == who.client) else {
            return error_response(
                StatusCode::UNAUTHORIZED,
                "link_client_unknown",
                "runx doesn't know this client; link it again",
            );
        };
        let body = match read_body(body, SMALL_MOST).await {
            Ok(body) => String::from_utf8(body).unwrap_or_default(),
            Err(refused) => return refused,
        };
        let path = parts.uri.path();
        if !signed_by(
            &client.key,
            &signed_words(&who.time, &parts.method, path, &body),
            &who.signature,
        ) {
            return error_response(
                StatusCode::UNAUTHORIZED,
                "link_signature_invalid",
                "the signature isn't this client's",
            );
        }
        let asked: Value = if body.is_empty() {
            json!({})
        } else {
            match serde_json::from_str(&body) {
                Ok(asked) => asked,
                Err(_) => {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        "notify_body_invalid",
                        "a body is one JSON object",
                    );
                }
            }
        };
        let notifier = &self.notifier;
        let answered = match (parts.method, path) {
            (Method::GET, "/link/notify") => {
                notifier.view(&clients).await.map(|view| Ok(Some(view)))
            }
            (Method::POST, "/link/notify/push") => notifier
                .subscribe(&client.id, &asked)
                .await
                .map(|done| done.map(|()| None)),
            (Method::DELETE, "/link/notify/push") => {
                notifier.unsubscribe(&client.id).await.map(|()| Ok(None))
            }
            (Method::POST, "/link/notify/choices") => {
                notifier.choose(&asked).await.map(|done| done.map(Some))
            }
            (Method::POST, "/link/notify/shown") => {
                notifier.shown(&asked).await.map(|done| done.map(|()| None))
            }
            (Method::POST, "/link/notify/test") => notifier.test().await.map(|done| done.map(Some)),
            _ => {
                return error_response(
                    StatusCode::NOT_FOUND,
                    "link_route_unknown",
                    "no such route",
                );
            }
        };
        match answered {
            Ok(Ok(Some(answer))) => json_response(StatusCode::OK, &answer),
            Ok(Ok(None)) => empty_response(StatusCode::NO_CONTENT),
            Ok(Err(Refused {
                status,
                code,
                message,
            })) => error_response(
                StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST),
                code,
                message,
            ),
            Err(why) => error_response(StatusCode::INTERNAL_SERVER_ERROR, "notify_unkept", why),
        }
    }

    /// The headers a linked client signs its requests with, naming this home.
    fn client_headers(&self, headers: &HeaderMap) -> Result<Signer, Response<Body>> {
        let header = |name: &str| {
            headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        };
        let (Some(home), Some(client), Some(time), Some(signature)) = (
            header("runx-home"),
            header("runx-client"),
            header("runx-time"),
            header("runx-signature"),
        ) else {
            return Err(error_response(
                StatusCode::BAD_REQUEST,
                "link_headers_required",
                "a linked client sends runx-home, runx-client, runx-time and runx-signature",
            ));
        };
        if home != self.home {
            return Err(error_response(
                StatusCode::NOT_FOUND,
                "link_home_unknown",
                "this runx is another home; link again",
            ));
        }
        Ok(Signer {
            client,
            time,
            signature,
        })
    }

    /// `GET /app/…`: the app's file, from the folder beside runx.
    async fn app_file(&self, path: &str) -> Response<Body> {
        let Some(app) = &self.app else {
            return error_response(
                StatusCode::NOT_FOUND,
                "link_app_absent",
                "the app isn't beside this runx",
            );
        };
        let relative = path.trim_start_matches("/app/");
        let relative = if relative.is_empty() || relative.ends_with('/') {
            format!("{relative}index.html")
        } else {
            relative.to_owned()
        };
        // Only a plain path within the app's folder is read.
        if Path::new(&relative)
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
        {
            return error_response(
                StatusCode::NOT_FOUND,
                "link_app_unknown",
                "no such file of the app",
            );
        }
        let file = app.join(&relative);
        let Ok(bytes) = tokio::fs::read(&file).await else {
            return error_response(
                StatusCode::NOT_FOUND,
                "link_app_unknown",
                "no such file of the app",
            );
        };
        let cache = if relative.starts_with("assets/") {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        // The app writes its own content policy; no other site may frame it,
        // which a policy written in the page can't say.
        Response::builder()
            .status(StatusCode::OK)
            .header("content-type", media_type(&relative))
            .header("cache-control", cache)
            .header("x-content-type-options", "nosniff")
            .header("referrer-policy", "no-referrer")
            .header("x-frame-options", "DENY")
            .body(full(bytes))
            .unwrap_or_else(|_| empty_response(StatusCode::INTERNAL_SERVER_ERROR))
    }
}

/// The client a request is signed by: its id, when it signed, and the
/// signature.
struct Signer {
    client: String,
    time: String,
    signature: String,
}

/// Carry what each session's server sends to where it's awaited: an answer
/// to the request waiting on it, anything else to the session's streams,
/// and a session's close to its end. It runs while the link is served.
async fn route(served: std::sync::Weak<Served>, mut said: mpsc::Receiver<Value>) {
    while let Some(frame) = said.recv().await {
        let Some(served) = served.upgrade() else {
            return;
        };
        if let Some(session) = frame.get("close").and_then(Value::as_str) {
            served.close(session);
            continue;
        }
        let (Some(session), Some(message)) = (
            frame.get("session").and_then(Value::as_str),
            frame.get("message"),
        ) else {
            continue;
        };
        let text = message.to_string();
        let mut open = served.open();
        let Some(held) = open.get_mut(session) else {
            continue;
        };
        let answers = message.get("method").is_none();
        let waiting = message
            .get("id")
            .map(Value::to_string)
            .filter(|_| answers)
            .and_then(|id| held.waiting.remove(&id));
        match waiting {
            Some(answered) => {
                let _ = answered.send(Answer::Text(text));
            }
            // A stream that can't take it now misses it, as a relay's would.
            None => held.streams.retain(|_, carry| {
                !matches!(
                    carry.try_send(text.clone()),
                    Err(mpsc::error::TrySendError::Closed(_))
                )
            }),
        }
    }
}

/// The words a client signs for a request the link answers itself.
fn signed_words(time: &str, method: &Method, path: &str, body: &str) -> String {
    format!("runx-cloud\n{time}\n{} {path}\n{body}", method.as_str())
}

/// Whether `signature` (ECDSA P-256 with SHA-256, as r and s, base64url) is
/// `key`'s (an SPKI, base64url) over `words`.
fn signed_by(key: &str, words: &str, signature: &str) -> bool {
    let (Some(key), Some(signature)) = (decode(key), decode(signature)) else {
        return false;
    };
    point(&key).is_some_and(|point| {
        ring::signature::UnparsedPublicKey::new(&ring::signature::ECDSA_P256_SHA256_FIXED, point)
            .verify(words.as_bytes(), &signature)
            .is_ok()
    })
}

fn in_time(time: &str) -> bool {
    millis_of(time).is_some_and(|at| (wall_millis() - at).abs() <= SIGNED_SKEW_MILLIS)
}

fn is_digest(text: &str) -> bool {
    text.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// An id with `prefix`: fifteen random bytes in Crockford's base32, as a
/// relay mints its own.
pub(super) fn mint(prefix: &str) -> Result<String, String> {
    const ALPHABET: &[u8] = b"0123456789abcdefghjkmnpqrstvwxyz";
    let mut bytes = [0_u8; 15];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "no randomness for an id".to_owned())?;
    let mut out = String::with_capacity(prefix.len() + 25);
    out.push_str(prefix);
    out.push('_');
    let (mut bits, mut value) = (0_u32, 0_u32);
    for byte in bytes {
        value = (value << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            out.push(char::from(ALPHABET[((value >> (bits - 5)) & 31) as usize]));
            bits -= 5;
        }
    }
    Ok(out)
}

async fn read_body(body: Incoming, most: usize) -> Result<Vec<u8>, Response<Body>> {
    let Ok(read) = tokio::time::timeout(BODY_WITHIN, Limited::new(body, most).collect()).await
    else {
        return Err(error_response(
            StatusCode::REQUEST_TIMEOUT,
            "link_body_slow",
            "the request's body didn't arrive within thirty seconds",
        ));
    };
    match read {
        Ok(collected) => Ok(collected.to_bytes().to_vec()),
        Err(error) if error.is::<http_body_util::LengthLimitError>() => Err(error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            "link_message_too_large",
            format!("a message is at most {most} bytes"),
        )),
        Err(_) => Err(error_response(
            StatusCode::BAD_REQUEST,
            "link_body_unread",
            "the request's body couldn't be read",
        )),
    }
}

fn media_type(file: &str) -> &'static str {
    match file.rsplit_once('.').map(|(_, extension)| extension) {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json" | "map") => "application/json",
        Some("webmanifest") => "application/manifest+json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn full(bytes: impl Into<Bytes>) -> Body {
    BodyExt::boxed(Full::new(bytes.into()))
}

fn empty() -> Body {
    full(Bytes::new())
}

fn empty_response(status: StatusCode) -> Response<Body> {
    let mut response = Response::new(empty());
    *response.status_mut() = status;
    response
}

fn json_response(status: StatusCode, value: &Value) -> Response<Body> {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(full(value.to_string()))
        .unwrap_or_else(|_| empty_response(StatusCode::INTERNAL_SERVER_ERROR))
}

fn error_response(status: StatusCode, code: &str, error: impl Into<String>) -> Response<Body> {
    json_response(status, &json!({"code": code, "error": error.into()}))
}

fn with_session(mut response: Response<Body>, session: &str) -> Response<Body> {
    if let Ok(value) = session.parse() {
        response.headers_mut().insert("mcp-session-id", value);
    }
    response
}

/// A JSON-RPC error answering `message` in `session`.
fn rpc_error(message: &Value, session: &str, code: i32, why: &str) -> Response<Body> {
    let id = message.get("id").cloned().unwrap_or(Value::Null);
    with_session(
        json_response(
            StatusCode::OK,
            &json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": why}}),
        ),
        session,
    )
}

fn invalid_link() -> Response<Body> {
    error_response(
        StatusCode::BAD_REQUEST,
        "link_request_invalid",
        "a link names the code's sha256, the client's name, its key and its proof",
    )
}

fn invalid_message() -> Response<Body> {
    error_response(
        StatusCode::BAD_REQUEST,
        "link_message_invalid",
        "a message is one JSON-RPC object",
    )
}

fn session_closed() -> Response<Body> {
    error_response(
        StatusCode::GONE,
        "link_session_closed",
        "runx closed the session: it doesn't know this client, or this session",
    )
}

fn time_off() -> Response<Body> {
    error_response(
        StatusCode::UNAUTHORIZED,
        "link_time_off",
        "runx-time is more than five minutes from runx's clock",
    )
}
