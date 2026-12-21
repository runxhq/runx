//! The link's one handler (`docs/link.md`): what a browser asks of runx,
//! whether it reaches runx at the address runx serves or through a relay runx
//! dials, answered the same way. It serves the app, links a client by a code,
//! and holds each client's sessions, sealed between the client and runx, with
//! their notifications. A relay or a proxy between them carries sealed bytes
//! it can't read, change or replay.

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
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
use super::seal::{self, Ephemeral, Keys, Side, SigningKey};
use super::sign_in::{self, SignIn};
use super::{
    App, Client, Link, Linked, SENDING, SESSIONS_EACH, SKEW_SECONDS, WAITING_EACH, clients_path,
    digest, link_path, read_clients, read_link, write,
};
use crate::time::{iso8601_from_unix_millis, millis_of, wall_millis};

/// How long a client waits for runx's answer before it's told runx didn't
/// answer.
const ANSWER_WITHIN: Duration = Duration::from_secs(30);
/// How often a session's stream carries a heartbeat, so a client hears a
/// stream that died in a proxy as silence.
const BEAT_EVERY: Duration = Duration::from_secs(15);
/// The largest message a client may send, in bytes, before it's sealed.
const MESSAGE_MOST: usize = 1 << 20;
/// The largest sealed message: the message and its tag, in base64url.
const SEALED_MOST: usize = (MESSAGE_MOST + 16).div_ceil(3) * 4;
/// How long a request's body may take to arrive.
const BODY_WITHIN: Duration = Duration::from_secs(30);
/// The most a link request, or anything but a session's message, holds.
const SMALL_MOST: usize = 16_384;
/// What a session's stream may have waiting to be written.
const STREAM_WAITING: usize = 64;
/// The sequence numbers a session remembers its client used: one older than
/// these is refused.
const HEARD_KEPT: usize = 1_024;

pub(super) type Body = BoxBody<Bytes, Infallible>;

/// What a client's request waits on: runx's answer, or its session closing
/// under it.
enum Answer {
    Text(String),
    Closed,
}

/// The sequence numbers a session's client has sealed with: each is taken
/// once, so nothing it sent is taken again.
#[derive(Default)]
struct Heard {
    /// Every number at or below this is refused.
    floor: u64,
    used: BTreeSet<u64>,
}

impl Heard {
    /// Whether `seq` is new, taking it if it is.
    fn take(&mut self, seq: u64) -> bool {
        if seq <= self.floor || !self.used.insert(seq) {
            return false;
        }
        if self.used.len() > HEARD_KEPT
            && let Some(oldest) = self.used.pop_first()
        {
            self.floor = oldest;
        }
        true
    }
}

/// A session open at the link: its client, its keys, the numbers each end
/// sealed with, where its messages go, the streams that carry what runx sends
/// it unasked, and the requests waiting on an answer, by their JSON-RPC id.
struct Open {
    client: Client,
    keys: Keys,
    heard: Heard,
    /// The last number runx sealed with.
    said: u64,
    to_server: mpsc::Sender<(String, Option<String>)>,
    /// When it opened among this handler's sessions.
    opened: u64,
    streams: BTreeMap<u64, mpsc::Sender<(u64, String)>>,
    waiting: BTreeMap<String, oneshot::Sender<Answer>>,
}

impl Open {
    /// `plain`, sealed by runx under its next number with `words`: the
    /// number, and the sealed bytes in base64url.
    fn seal(&mut self, words: &str, plain: &[u8]) -> (u64, String) {
        self.said += 1;
        let sealed = self.keys.seal(Side::Runx, self.said, words, plain);
        (self.said, seal::encode(&sealed))
    }
}

/// The link's handler: the link it answers for, the app runx carries, the
/// notifier, runx's link key, and the sessions open.
pub(super) struct Handler {
    linked: Linked,
    bound: Link,
    /// runx's link key, which a link made before sessions were sealed lacks
    /// until `runx link` issues a code.
    key: Option<SigningKey>,
    app: App,
    sign_in: Result<Option<Arc<SignIn>>, String>,
    pub(super) notifier: Arc<Notifier>,
    open: Mutex<BTreeMap<String, Open>>,
    counted: AtomicU64,
    sends: mpsc::Sender<Value>,
}

struct StreamOwner {
    handler: Arc<Handler>,
    session: String,
    stream: u64,
}

impl Drop for StreamOwner {
    fn drop(&mut self) {
        self.handler.stream_ended(&self.session, self.stream);
    }
}

impl Handler {
    /// Answer for `linked`'s home, as `link` names it, serving `app`: each
    /// session's server says what it sends through the channel `route` reads.
    pub(super) fn new(linked: Linked, link: &Link, app: App, notifier: Arc<Notifier>) -> Arc<Self> {
        let (sends, said) = mpsc::channel(SENDING);
        let sign_in = linked.policy.serve(&linked.home, link).and_then(|sign_in| {
            if sign_in.is_some() && !matches!(link.carried, super::Carried::Served { .. }) {
                return Err("Browser sign-in requires a served runx home.".to_owned());
            }
            Ok(sign_in.map(Arc::new))
        });
        if let Err(why) = &sign_in {
            (linked.told)(&format!("browser sign-in is unavailable: {why}"));
        }
        notifier.bind_browser_access(sign_in.as_ref().map(|mode| mode.as_ref()).map_err(|_| ()));
        let handler = Arc::new(Self {
            sign_in,
            linked,
            bound: link.clone(),
            key: link
                .key
                .as_deref()
                .and_then(|kept| SigningKey::from_pkcs8(kept).ok()),
            app,
            notifier,
            open: Mutex::default(),
            counted: AtomicU64::new(0),
            sends,
        });
        tokio::spawn(route(Arc::downgrade(&handler), said));
        handler
    }

    fn open(&self) -> MutexGuard<'_, BTreeMap<String, Open>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Answer browsers on `listener` until it's dropped with this task.
    pub(super) async fn accept(self: Arc<Self>, listener: tokio::net::TcpListener) {
        // The listener owns the connections, including idle keep-alives.
        // Dropping this set on rebind cancels every connection it accepted.
        let mut connections = tokio::task::JoinSet::new();
        while let Ok((stream, _)) = listener.accept().await {
            while connections.try_join_next().is_some() {}
            let handler = Arc::clone(&self);
            connections.spawn(async move {
                let service = hyper::service::service_fn(move |request: Request<Incoming>| {
                    let handler = Arc::clone(&handler);
                    async move {
                        let (parts, body) = request.into_parts();
                        let most = most(&parts.method, parts.uri.path());
                        let answer = match read_body(body, most).await {
                            Ok(body) => handler.answer(Request::from_parts(parts, body)).await,
                            Err(refused) => refused,
                        };
                        Ok::<_, Infallible>(answer)
                    }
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

    pub(super) fn configuration_error(&self) -> Option<String> {
        self.sign_in.as_ref().err().cloned()
    }

    fn current(&self) -> Result<bool, String> {
        let _guard = super::lock_link(self.linked.home.paths().home())?;
        Ok(read_link(&self.linked.home)?.is_some_and(|link| self.bound.same(&link)))
    }

    /// Answer `request`, its body read whole.
    pub(super) async fn answer(self: Arc<Self>, request: Request<Bytes>) -> Response<Body> {
        let (parts, body) = request.into_parts();
        let path = parts.uri.path();
        if path.starts_with("/link/") {
            match self.current() {
                Ok(true) => (),
                Ok(false) => return sign_in::required(),
                Err(_) => return sign_in::unavailable(),
            }
        }
        let is_sign_in = path == "/link/sign-in" || path.starts_with("/link/sign-in/");
        let mut ticket = None;
        let sign_in = if is_sign_in || matches!(path, "/link/clients" | "/link/mcp") {
            match &self.sign_in {
                Ok(configured) => configured.as_ref(),
                Err(_) => return sign_in::unavailable(),
            }
        } else {
            None
        };
        if let Some(sign_in) = sign_in {
            if is_sign_in {
                let mut response = match sign_in
                    .answer(
                        parts.method,
                        parts.uri,
                        parts.headers,
                        body,
                        &self.bound.home,
                        self.key.as_ref(),
                    )
                    .await
                {
                    Ok(response) | Err(response) => response,
                };
                response.headers_mut().insert(
                    http::header::CACHE_CONTROL,
                    http::HeaderValue::from_static("no-store"),
                );
                response.headers_mut().insert(
                    http::header::REFERRER_POLICY,
                    http::HeaderValue::from_static("no-referrer"),
                );
                return response;
            }
            if path == "/link/clients" {
                return sign_in::required();
            }
            let Some(login) = sign_in.ticket(&parts.headers) else {
                return sign_in::required();
            };
            let enrolled = match sign_in.current_client(&login) {
                Ok(Some(client)) => client,
                Ok(None) => return sign_in::required(),
                Err(_) => return sign_in::unavailable(),
            };
            if let Some(session) = header(&parts.headers, "mcp-session-id") {
                let client = self.open().get(&session).map(|open| open.client.id.clone());
                if let Some(client) = client
                    && enrolled.id != client
                {
                    // Only an authorized session holder can close it. The stream observes
                    // revocation on its next beat without trusting a caller's session ID.
                    return sign_in::required();
                }
            }
            ticket = Some(login);
        }
        // Probes may read the app's shell. The link owns access to all of its data.
        match (parts.method.clone(), path) {
            (Method::GET | Method::HEAD, "/health") => json_response(
                StatusCode::OK,
                &json!({"status": "ok", "service": "runx-link"}),
            ),
            (Method::GET | Method::HEAD, "/" | "/app") => Response::builder()
                .status(StatusCode::FOUND)
                .header("location", "/app/")
                .body(empty())
                .unwrap_or_else(|_| empty_response(StatusCode::INTERNAL_SERVER_ERROR)),
            (Method::GET | Method::HEAD, path) if path.starts_with("/app/") => {
                app_file(self.app, path)
            }
            (Method::GET, "/link/sign-in") => {
                let mut response = json_response(
                    StatusCode::OK,
                    &json!({"pairing": true, "home": self.bound.home}),
                );
                response.headers_mut().insert(
                    http::header::CACHE_CONTROL,
                    http::HeaderValue::from_static("no-store"),
                );
                response
            }
            (Method::POST, "/link/clients") => self.link_client(&body),
            (Method::POST, "/link/mcp") => match header(&parts.headers, "mcp-session-id") {
                Some(session) => {
                    self.message(&parts.headers, &session, &body, ticket.as_deref())
                        .await
                }
                None => {
                    self.open_session(&parts.headers, &body, ticket.as_deref())
                        .await
                }
            },
            (Method::GET, "/link/mcp") => self.stream(&parts.headers, ticket),
            (Method::DELETE, "/link/mcp") => match self.proven(&parts.headers, &Method::DELETE) {
                Ok(session) => {
                    self.close(&session);
                    empty_response(StatusCode::NO_CONTENT)
                }
                Err(refused) => refused,
            },
            _ => error_response(StatusCode::NOT_FOUND, "link_route_unknown", "no such route"),
        }
    }

    /// `POST /link/clients`: a client links with the code runx printed, and
    /// is answered with runx's key and runx's proof, keyed by the code, that
    /// the key is this runx's.
    fn link_client(&self, body: &[u8]) -> Response<Body> {
        let asked: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let text = |key: &str| asked.get(key).and_then(Value::as_str).map(str::trim);
        let (Some(code), Some(name), Some(key), Some(proof)) =
            (text("code"), text("name"), text("key"), text("proof"))
        else {
            return invalid_link();
        };
        if !is_digest(code) || name.is_empty() || key.is_empty() || proof.is_empty() {
            return invalid_link();
        }
        let Some(runx_key) = &self.key else {
            return key_absent();
        };
        match self.link(code, name, key, proof) {
            Ok(Admitted { client, code }) => {
                let runx = runx_key.public();
                json_response(
                    StatusCode::OK,
                    &json!({
                        "client": client,
                        "home": self.bound.home,
                        "runx": runx,
                        "proof": seal::link_proof(&code, &self.bound.home, &client, &runx, key),
                    }),
                )
            }
            Err(Unlinked::Unknown) => error_response(
                StatusCode::NOT_FOUND,
                "link_code_unknown",
                "no runx waits for that code; run runx link for a new one",
            ),
            Err(Unlinked::Refused(why)) => {
                error_response(StatusCode::FORBIDDEN, "link_refused", why)
            }
        }
    }

    /// Register the client that proves the code whose digest is `asked`.
    fn link(&self, asked: &str, name: &str, key: &str, proof: &str) -> Result<Admitted, Unlinked> {
        let home = &self.linked.home;
        let refused = Unlinked::Refused;
        let _lock = super::lock_link(home.paths().home()).map_err(refused)?;
        let mut link = read_link(home)
            .map_err(refused)?
            .filter(|link| self.bound.same(link))
            .ok_or(Unlinked::Unknown)?;
        let now = wall_millis();
        let code = link
            .codes
            .iter()
            .find(|code| {
                digest(&code.code) == asked
                    && millis_of(&code.until).is_some_and(|until| until > now)
            })
            .cloned()
            .ok_or(Unlinked::Unknown)?;
        let spki = seal::decode(key).ok_or_else(|| refused("its key isn't base64url".into()))?;
        seal::point(&spki).ok_or_else(|| refused("its key isn't a P-256 key".into()))?;
        let proof =
            seal::decode(proof).ok_or_else(|| refused("its proof isn't base64url".into()))?;
        ring::hmac::verify(
            &ring::hmac::Key::new(ring::hmac::HMAC_SHA256, code.code.as_bytes()),
            &spki,
            &proof,
        )
        .map_err(|_| refused("its proof doesn't match the code".into()))?;
        let runx_contracts::Actor::Person { id: person, .. } =
            (self.linked.person)().map_err(refused)?
        else {
            return Err(refused(
                "this runx's home knows no person to link a client for".into(),
            ));
        };
        let mut bytes = [0_u8; 12];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| refused("no randomness for a client id".into()))?;
        let client = format!("client_{}", runx_contracts::hex_lower(&bytes));
        let mut clients = read_clients(home).map_err(refused)?;
        clients.push(Client {
            id: client.clone(),
            name: name.to_owned(),
            key: key.to_owned(),
            person: person.to_string(),
            linked_at: iso8601_from_unix_millis(now),
        });
        write(&clients_path(home), &clients).map_err(refused)?;
        link.codes.retain(|kept| kept.code != code.code);
        write(&link_path(home), &link).map_err(refused)?;
        Ok(Admitted {
            client,
            code: code.code,
        })
    }

    /// `POST /link/mcp` with no session: a client opens one with
    /// `initialize`, signed with the key it linked with over its session's
    /// point. runx agrees the session's keys, signs the transcript with its
    /// link key, and answers sealed.
    async fn open_session(
        self: &Arc<Self>,
        headers: &HeaderMap,
        body: &[u8],
        ticket: Option<&str>,
    ) -> Response<Body> {
        let who = match self.client_headers(headers) {
            Ok(who) => who,
            Err(refused) => return refused,
        };
        let Some(app_point) = header(headers, "runx-seal") else {
            return error_response(
                StatusCode::BAD_REQUEST,
                "link_seal_required",
                "a session opens with the client's point in runx-seal",
            );
        };
        let Some((text, message)) = json_object(body) else {
            return invalid_message();
        };
        if message.get("method").and_then(Value::as_str) != Some("initialize") {
            return error_response(
                StatusCode::BAD_REQUEST,
                "link_session_required",
                "a session begins with initialize",
            );
        }
        let Some(key) = &self.key else {
            return key_absent();
        };
        let client = if let Some(ticket) = ticket {
            let Ok(Some(sign_in)) = &self.sign_in else {
                return sign_in::required();
            };
            match sign_in.current_client(ticket) {
                Ok(Some(client)) if client.id == who.client => client,
                Ok(_) => return sign_in::required(),
                Err(_) => return sign_in::unavailable(),
            }
        } else {
            let Ok(_guard) = super::lock_link(self.linked.home.paths().home()) else {
                return session_closed();
            };
            if !matches!(read_link(&self.linked.home),Ok(Some(active)) if active.same(&self.bound))
            {
                return session_closed();
            }
            let Some(client) = read_clients(&self.linked.home)
                .ok()
                .and_then(|clients| clients.into_iter().find(|known| known.id == who.client))
            else {
                return session_closed();
            };
            client
        };
        if !in_time(&who.time) {
            return time_off();
        }
        let words = seal::opening_words(&who.time, &app_point, &text);
        if !seal::signed_by(&client.key, words.as_bytes(), &who.signature) {
            return error_response(
                StatusCode::UNAUTHORIZED,
                "link_signature_invalid",
                "the signature isn't this client's",
            );
        }
        let session = match mint("s") {
            Ok(session) => session,
            Err(why) => {
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "link_session_unopened",
                    why,
                );
            }
        };
        let opened = Ephemeral::new().and_then(|ours| {
            let runx_point = ours.point.clone();
            let said = seal::transcript(
                &self.bound.home,
                &client.id,
                &session,
                &app_point,
                &runx_point,
            );
            let keys = ours.agree(&app_point, &said)?;
            Ok((keys, runx_point, key.sign(said.as_bytes())?))
        });
        let (keys, runx_point, signature) = match opened {
            Ok(opened) => opened,
            Err(why) => return error_response(StatusCode::BAD_REQUEST, "link_seal_invalid", why),
        };
        // A client's oldest session closes once it holds as many as it keeps.
        let oldest = {
            let open = self.open();
            let mut theirs = open
                .iter()
                .filter(|(_, held)| held.client.id == client.id)
                .map(|(id, held)| (held.opened, id.clone()))
                .collect::<Vec<_>>();
            theirs.sort();
            (theirs.len() >= SESSIONS_EACH).then(|| theirs.swap_remove(0).1)
        };
        if let Some(oldest) = oldest {
            self.close(&oldest);
        }
        let to_server = self.linked.serve(
            session.clone(),
            &client,
            self.sends.clone(),
            Arc::downgrade(self),
        );
        self.open().insert(
            session.clone(),
            Open {
                client,
                keys,
                heard: Heard::default(),
                said: 0,
                to_server,
                opened: self.counted.fetch_add(1, Ordering::Relaxed) + 1,
                streams: BTreeMap::new(),
                waiting: BTreeMap::new(),
            },
        );
        let answered = self.ask(&session, &message, text, ticket).await;
        // An initialize runx refused, or didn't answer, leaves no session.
        let refused = match &answered {
            Ok(Some(answer)) => serde_json::from_str::<Value>(answer)
                .is_ok_and(|answer| answer.get("error").is_some()),
            Ok(None) | Err(_) => true,
        };
        let mut response = self.answered(&session, answered, ticket);
        if refused || response.status() == StatusCode::UNAUTHORIZED {
            self.close(&session);
        } else {
            let headers = response.headers_mut();
            for (name, value) in [
                ("runx-seal", runx_point),
                ("runx-seal-signature", seal::encode(&signature)),
            ] {
                if let Ok(value) = value.parse() {
                    headers.insert(name, value);
                }
            }
        }
        response
    }

    /// `POST /link/mcp` in `session`: one message, sealed by its client under
    /// a number it never used before.
    async fn message(
        &self,
        headers: &HeaderMap,
        session: &str,
        body: &[u8],
        ticket: Option<&str>,
    ) -> Response<Body> {
        let plain = {
            let mut open = self.open();
            match opened(&mut open, headers, session, &Method::POST, body) {
                Ok(plain) => plain,
                Err(refused) => return refused,
            }
        };
        let Some((text, message)) = json_object(&plain) else {
            return invalid_message();
        };
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        if method.starts_with("runx/notify/") {
            let answer = self.notified(session, method, &message, ticket).await;
            return self.answered(session, Ok(Some(answer.to_string())), ticket);
        }
        let answered = self.ask(session, &message, text, ticket).await;
        self.answered(session, answered, ticket)
    }

    /// Hand `message`, as `text`, to `session`'s server: its answer, if it
    /// asks for one, or a response that says why there's none.
    async fn ask(
        &self,
        session: &str,
        message: &Value,
        text: String,
        ticket: Option<&str>,
    ) -> Result<Option<String>, Response<Body>> {
        let id = message
            .get("id")
            .filter(|id| !id.is_null())
            .map(Value::to_string);
        let asks = id.is_some() && message.get("method").is_some_and(Value::is_string);
        let answer = {
            let mut open = self.open();
            let Some(held) = open.get_mut(session) else {
                return Err(session_closed());
            };
            if !self
                .admitted(ticket, &held.client.id)
                .map_err(|_| sign_in::unavailable())?
            {
                return Err(sign_in::required());
            }
            let answer = asks.then(|| {
                let (answered, answer) = oneshot::channel();
                if let Some(id) = &id {
                    held.waiting.insert(id.clone(), answered);
                }
                answer
            });
            match held.to_server.try_send((text, ticket.map(str::to_owned))) {
                Ok(()) => answer,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    if let Some(id) = &id {
                        held.waiting.remove(id);
                    }
                    return Ok(Some(rpc_error(
                        message,
                        -32000,
                        &format!(
                            "runx is busy with this session's {WAITING_EACH} messages before it: send it again once one is answered"
                        ),
                    )));
                }
                // Its server ended.
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    drop(open);
                    self.close(session);
                    return Err(session_closed());
                }
            }
        };
        let Some(answer) = answer else {
            return Ok(None);
        };
        match tokio::time::timeout(ANSWER_WITHIN, answer).await {
            Ok(Ok(Answer::Text(text))) => Ok(Some(text)),
            Ok(Ok(Answer::Closed) | Err(_)) => Err(session_closed()),
            Err(_) => {
                if let Some(id) = &id
                    && let Some(held) = self.open().get_mut(session)
                {
                    held.waiting.remove(id);
                }
                Err(error_response(
                    StatusCode::GATEWAY_TIMEOUT,
                    "link_runx_silent",
                    "runx didn't answer",
                ))
            }
        }
    }

    pub(super) fn session_admitted(&self, session: &str, ticket: Option<&str>) -> bool {
        let client = self.open().get(session).map(|held| held.client.id.clone());
        client.is_some_and(|id| self.admitted(ticket, &id).unwrap_or(false))
    }

    fn admitted(&self, ticket: Option<&str>, client: &str) -> Result<bool, String> {
        match (&self.sign_in, ticket) {
            (Ok(None), None) => self.current(),
            // Admission checks the same home generation while holding the login map.
            (Ok(Some(sign_in)), Some(ticket)) => sign_in.admits_client(ticket, client),
            (Err(why), _) => Err(why.clone()),
            _ => Ok(false),
        }
    }

    /// The response to a message in `session`: its answer sealed, nothing for
    /// a message that asks none, or why there's no answer.
    fn answered(
        &self,
        session: &str,
        answered: Result<Option<String>, Response<Body>>,
        ticket: Option<&str>,
    ) -> Response<Body> {
        // Only the live enrollment for this exact session may receive a
        // reply. Recheck after waiting for the session map and seal under it.
        let mut open = self.open();
        let Some(held) = open.get_mut(session) else {
            // A transport closure or eviction does not invalidate identity.
            if let Some(ticket) = ticket {
                let Ok(Some(access)) = &self.sign_in else {
                    return sign_in::unavailable();
                };
                match access.current_client(ticket) {
                    Ok(Some(_)) => (),
                    Ok(None) => return sign_in::required(),
                    Err(_) => return sign_in::unavailable(),
                }
            }
            return session_closed();
        };
        let admitted = self.admitted(ticket, &held.client.id);
        if !matches!(admitted, Ok(true)) {
            drop(open);
            self.close(session);
            return if admitted.is_err() {
                sign_in::unavailable()
            } else if ticket.is_some() {
                sign_in::required()
            } else {
                session_closed()
            };
        }
        let text = match answered {
            Ok(Some(text)) => text,
            Ok(None) => return with_session(empty_response(StatusCode::ACCEPTED), session),
            Err(refused) => return refused,
        };
        let (seq, sealed) = held.seal(&seal::answer_words(session), text.as_bytes());
        drop(open);
        with_session(
            Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "text/plain")
                .header("runx-seq", seq)
                .body(full(sealed))
                .unwrap_or_else(|_| empty_response(StatusCode::INTERNAL_SERVER_ERROR)),
            session,
        )
    }

    /// A notification method of `session`'s client, answered by the link
    /// before its server sees it.
    async fn notified(
        &self,
        session: &str,
        method: &str,
        message: &Value,
        ticket: Option<&str>,
    ) -> Value {
        // Notification writes serialize with background delivery. Check the
        // requester only after this wait, at the point of dispatch.
        let _working = self.notifier.working().await;
        let params = message.get("params").cloned().unwrap_or_else(|| json!({}));
        let Some(client) = self.open().get(session).map(|held| held.client.id.clone()) else {
            return rpc_value(message, -32000, "runx closed the session", None);
        };
        if !self.admitted(ticket, &client).unwrap_or(false) {
            return rpc_value(message, -32000, "runx closed the session", None);
        }
        let notifier = &self.notifier;
        let answered = match method {
            "runx/notify/read" => {
                let clients = match self.sign_in.as_ref() {
                    Ok(Some(sign_in)) => sign_in.active_clients(),
                    _ => read_clients(&self.linked.home).unwrap_or_default(),
                };
                notifier.view(&clients).await.map(Ok)
            }
            "runx/notify/push" => notifier
                .subscribe(&client, &params)
                .await
                .map(|done| done.map(|()| json!({}))),
            "runx/notify/unpush" => notifier.unsubscribe(&client).await.map(|()| Ok(json!({}))),
            "runx/notify/choices" => notifier.choose(&params).await,
            "runx/notify/shown" => notifier
                .shown(&params)
                .await
                .map(|done| done.map(|()| json!({}))),
            "runx/notify/test" => notifier.test().await,
            _ => return rpc_value(message, -32601, &format!("no method {method}"), None),
        };
        match answered {
            Ok(Ok(result)) => json!({
                "jsonrpc": "2.0",
                "id": message.get("id").cloned().unwrap_or(Value::Null),
                "result": result,
            }),
            Ok(Err(Refused { code, message: why })) => rpc_value(message, -32000, &why, Some(code)),
            Err(why) => rpc_value(message, -32603, &why, Some("notify_unkept")),
        }
    }

    /// `GET /link/mcp`: what runx sends the session unasked, each event sealed
    /// under runx's next number, which is its id.
    fn stream(self: &Arc<Self>, headers: &HeaderMap, ticket: Option<String>) -> Response<Body> {
        let session = match self.proven(headers, &Method::GET) {
            Ok(session) => session,
            Err(refused) => return refused,
        };
        let (carry, mut carried) = mpsc::channel::<(u64, String)>(STREAM_WAITING);
        let stream = self.counted.fetch_add(1, Ordering::Relaxed);
        match self.open().get_mut(&session) {
            Some(held) => {
                held.streams.insert(stream, carry);
            }
            None => return session_closed(),
        }
        // Poll the session queue directly. A slow reader can never drain
        // already buffered data after its enrollment has been withdrawn.
        let owner = StreamOwner {
            handler: Arc::clone(self),
            session: session.clone(),
            stream,
        };
        let mut beat =
            tokio::time::interval_at(tokio::time::Instant::now() + BEAT_EVERY, BEAT_EVERY);
        let body = StreamBody::new(futures_util::stream::poll_fn(move |context| {
            use std::task::Poll;
            let frame = match carried.poll_recv(context) {
                Poll::Ready(Some((seq, sealed))) => {
                    format!("id: {seq}\nevent: message\ndata: {sealed}\n\n")
                }
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Pending if beat.poll_tick(context).is_ready() => ": beat\n\n".to_owned(),
                Poll::Pending => return Poll::Pending,
            };
            if !owner
                .handler
                .session_admitted(&owner.session, ticket.as_deref())
            {
                owner.handler.close(&owner.session);
                return Poll::Ready(None);
            }
            Poll::Ready(Some(Ok::<_, Infallible>(Frame::data(Bytes::from(frame)))))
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

    /// The session a request with no body names, when its client sealed the
    /// empty body, carried in `runx-sealed`, under a number it never used.
    fn proven(&self, headers: &HeaderMap, method: &Method) -> Result<String, Response<Body>> {
        let session = header(headers, "mcp-session-id").ok_or_else(|| {
            error_response(
                StatusCode::BAD_REQUEST,
                "link_session_required",
                "a request after initialize names its session in mcp-session-id",
            )
        })?;
        let sealed = header(headers, "runx-sealed").unwrap_or_default();
        let mut open = self.open();
        opened(&mut open, headers, &session, method, sealed.as_bytes()).and_then(|plain| {
            if plain.is_empty() {
                Ok(session)
            } else {
                Err(unopened())
            }
        })
    }

    /// End every session, as the link stops being answered here.
    pub(super) fn close_all(&self) {
        let sessions = self.open().keys().cloned().collect::<Vec<_>>();
        for session in sessions {
            self.close(&session);
        }
    }

    /// End `session`: what waits on its answer is told it closed, its streams
    /// end, and its server hears its input end.
    pub(super) fn close(&self, session: &str) {
        let held = self.open().remove(session);
        if let Some(held) = held {
            for (_, answered) in held.waiting {
                let _ = answered.send(Answer::Closed);
            }
        }
    }

    /// The headers a linked client opens a session with, naming this home.
    fn client_headers(&self, headers: &HeaderMap) -> Result<Signer, Response<Body>> {
        let (Some(home), Some(client), Some(time), Some(signature)) = (
            header(headers, "runx-home"),
            header(headers, "runx-client"),
            header(headers, "runx-time"),
            header(headers, "runx-signature"),
        ) else {
            return Err(error_response(
                StatusCode::BAD_REQUEST,
                "link_headers_required",
                "a linked client opens a session with runx-home, runx-client, runx-time and runx-signature",
            ));
        };
        if home != self.bound.home {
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
}

/// A client linked: its id, and the code it proved.
struct Admitted {
    client: String,
    code: String,
}

/// Why a client wasn't linked: no code waits for it, or runx refused it.
enum Unlinked {
    Unknown,
    Refused(String),
}

/// The plain bytes of what `session`'s client sealed in `sealed`
/// (base64url), for `method`, under the number in `runx-seq`, which it
/// takes.
fn opened(
    open: &mut BTreeMap<String, Open>,
    headers: &HeaderMap,
    session: &str,
    method: &Method,
    sealed: &[u8],
) -> Result<Vec<u8>, Response<Body>> {
    let Some(held) = open.get_mut(session) else {
        return Err(error_response(
            StatusCode::NOT_FOUND,
            "link_session_unknown",
            "no such session; initialize again",
        ));
    };
    let seq = header(headers, "runx-seq")
        .and_then(|seq| seq.parse::<u64>().ok())
        .ok_or_else(|| {
            error_response(
                StatusCode::BAD_REQUEST,
                "link_seq_required",
                "a sealed request gives its number in runx-seq",
            )
        })?;
    let plain = std::str::from_utf8(sealed)
        .ok()
        .and_then(seal::decode)
        .and_then(|sealed| {
            held.keys.open(
                Side::App,
                seq,
                &seal::request_words(method.as_str(), session),
                &sealed,
            )
        })
        .ok_or_else(unopened)?;
    if !held.heard.take(seq) {
        return Err(error_response(
            StatusCode::CONFLICT,
            "link_seq_used",
            "the session sealed with that number before",
        ));
    }
    Ok(plain)
}

/// The client a session is opened by: its id, when it signed, and the
/// signature.
struct Signer {
    client: String,
    time: String,
    signature: String,
}

/// Carry what each session's server sends to where it's awaited: an answer
/// to the request waiting on it, anything else sealed to the session's
/// streams, and a session's close to its end. It runs while the handler
/// lives.
async fn route(handler: std::sync::Weak<Handler>, mut said: mpsc::Receiver<Value>) {
    while let Some(frame) = said.recv().await {
        let Some(handler) = handler.upgrade() else {
            return;
        };
        if let Some(session) = frame.get("close").and_then(Value::as_str) {
            handler.close(session);
            continue;
        }
        let (Some(session), Some(message)) = (
            frame.get("session").and_then(Value::as_str),
            frame.get("message"),
        ) else {
            continue;
        };
        let text = message.to_string();
        let mut open = handler.open();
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
            // A stream that can't take it now misses it.
            None => {
                let event = held.seal(&seal::event_words(session), text.as_bytes());
                held.streams.retain(|_, carry| {
                    !matches!(
                        carry.try_send(event.clone()),
                        Err(mpsc::error::TrySendError::Closed(_))
                    )
                });
            }
        }
    }
}

/// The most a request's body may hold: a session's sealed message, or
/// anything smaller.
pub(super) fn most(method: &Method, path: &str) -> usize {
    if method == Method::POST && path == "/link/mcp" {
        SEALED_MOST
    } else {
        SMALL_MOST
    }
}

pub(super) fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// `body` as one JSON object, and its text.
fn json_object(body: &[u8]) -> Option<(String, Value)> {
    let text = String::from_utf8(body.to_vec()).ok()?;
    let value = serde_json::from_str::<Value>(&text)
        .ok()
        .filter(Value::is_object)?;
    Some((text, value))
}

fn in_time(time: &str) -> bool {
    millis_of(time).is_some_and(|at| (wall_millis() - at).abs() <= SKEW_SECONDS * 1_000)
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

async fn read_body(body: Incoming, most: usize) -> Result<Bytes, Response<Body>> {
    let Ok(read) = tokio::time::timeout(BODY_WITHIN, Limited::new(body, most).collect()).await
    else {
        return Err(error_response(
            StatusCode::REQUEST_TIMEOUT,
            "link_body_slow",
            "the request's body didn't arrive within thirty seconds",
        ));
    };
    match read {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(error) if error.is::<http_body_util::LengthLimitError>() => Err(too_large(most)),
        Err(_) => Err(error_response(
            StatusCode::BAD_REQUEST,
            "link_body_unread",
            "the request's body couldn't be read",
        )),
    }
}

pub(super) fn too_large(most: usize) -> Response<Body> {
    error_response(
        StatusCode::PAYLOAD_TOO_LARGE,
        "link_message_too_large",
        format!("a message is at most {most} bytes"),
    )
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

/// `GET /app/…`: the file of `app` at `path`, as runx carries it.
fn app_file(app: App, path: &str) -> Response<Body> {
    if app.is_empty() {
        return error_response(
            StatusCode::NOT_FOUND,
            "link_app_absent",
            "this runx was built without its app",
        );
    }
    let relative = path.trim_start_matches("/app/");
    let relative = if relative.is_empty() || relative.ends_with('/') {
        format!("{relative}index.html")
    } else {
        relative.to_owned()
    };
    // Only a file the app holds, by its exact path.
    let Some(file) = app.iter().find(|file| file.path == relative) else {
        return error_response(
            StatusCode::NOT_FOUND,
            "link_app_unknown",
            "no such file of the app",
        );
    };
    let bytes = Bytes::from_static(file.bytes);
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

fn full(bytes: impl Into<Bytes>) -> Body {
    BodyExt::boxed(Full::new(bytes.into()))
}

fn empty() -> Body {
    full(Bytes::new())
}

pub(super) fn empty_response(status: StatusCode) -> Response<Body> {
    let mut response = Response::new(empty());
    *response.status_mut() = status;
    response
}

pub(super) fn json_response(status: StatusCode, value: &Value) -> Response<Body> {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(full(value.to_string()))
        .unwrap_or_else(|_| empty_response(StatusCode::INTERNAL_SERVER_ERROR))
}

pub(super) fn error_response(
    status: StatusCode,
    code: &str,
    error: impl Into<String>,
) -> Response<Body> {
    json_response(status, &json!({"code": code, "error": error.into()}))
}

fn with_session(mut response: Response<Body>, session: &str) -> Response<Body> {
    if let Ok(value) = session.parse() {
        response.headers_mut().insert("mcp-session-id", value);
    }
    response
}

/// A JSON-RPC error answering `message`, with the refusal's own code when
/// it has one.
fn rpc_value(message: &Value, code: i32, why: &str, refusal: Option<&str>) -> Value {
    let mut error = json!({"code": code, "message": why});
    if let Some(refusal) = refusal {
        error["data"] = json!({"code": refusal});
    }
    json!({
        "jsonrpc": "2.0",
        "id": message.get("id").cloned().unwrap_or(Value::Null),
        "error": error,
    })
}

fn rpc_error(message: &Value, code: i32, why: &str) -> String {
    rpc_value(message, code, why, None).to_string()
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

fn unopened() -> Response<Body> {
    error_response(
        StatusCode::BAD_REQUEST,
        "link_message_unopened",
        "the message isn't sealed with this session's key under its number",
    )
}

fn key_absent() -> Response<Body> {
    error_response(
        StatusCode::CONFLICT,
        "link_key_absent",
        "this runx has no link key yet; run runx link for a new code",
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
        "runx-time is more than a minute from runx's clock",
    )
}

#[cfg(test)]
mod tests {
    use http::StatusCode;

    use super::{Heard, app_file};
    use crate::link::AppFile;

    /// The app runx carries is served by each file's exact path, its index
    /// for the app's root, and nothing else; a runx built without it says so.
    #[test]
    fn the_app_runx_carries_is_served_by_each_files_path() {
        static APP: &[AppFile] = &[
            AppFile {
                path: "index.html",
                bytes: b"<!doctype html>",
            },
            AppFile {
                path: "assets/index-a1.js",
                bytes: b"run()",
            },
        ];
        let index = app_file(APP, "/app/");
        assert_eq!(index.status(), StatusCode::OK);
        assert_eq!(index.headers()["content-type"], "text/html; charset=utf-8");
        assert_eq!(index.headers()["cache-control"], "no-cache");
        assert_eq!(index.headers()["x-frame-options"], "DENY");
        let script = app_file(APP, "/app/assets/index-a1.js");
        assert_eq!(script.status(), StatusCode::OK);
        assert_eq!(
            script.headers()["cache-control"],
            "public, max-age=31536000, immutable"
        );
        for unknown in [
            "/app/assets/other.js",
            "/app/../index.html",
            "/app/assets/../index.html",
        ] {
            assert_eq!(
                app_file(APP, unknown).status(),
                StatusCode::NOT_FOUND,
                "{unknown}"
            );
        }
        assert_eq!(app_file(&[], "/app/").status(), StatusCode::NOT_FOUND);
    }

    /// A number is taken once; numbers may arrive out of order, and once more
    /// are remembered than are kept, the oldest and all below it are refused.
    #[test]
    fn a_number_is_taken_once_and_old_ones_are_refused() {
        let mut heard = Heard::default();
        assert!(!heard.take(0));
        assert!(heard.take(2));
        assert!(heard.take(1));
        assert!(!heard.take(2));
        for seq in 3..=(super::HEARD_KEPT as u64 + 2) {
            assert!(heard.take(seq));
        }
        assert!(!heard.take(1));
        assert!(!heard.take(2));
        assert!(heard.take(super::HEARD_KEPT as u64 + 3));
    }
}
