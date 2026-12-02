//! The link (`docs/link.md`): runx and a client, such as the app, carried
//! by a relay runx dials. A code `issue_code` makes is entered in the
//! client, which proves its key with it: runx registers the key and verifies
//! every message the client signs, so the relay can drop a message but never
//! forge one. The always-on runx holds the relay's connection while it's on
//! (`hold`), and serves each client's session its control server, as the
//! client's person.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt as _, StreamExt as _};
use ring::rand::{SecureRandom as _, SystemRandom};
use runx_contracts::views::LinkedClient;
use runx_contracts::{Actor, ActorProof, Answerers};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
use tokio::sync::{Notify, mpsc};
use tokio_tungstenite::tungstenite::Message;

use crate::WorkspaceEnv;
use crate::adapters::mcp::{Control, ControlPort};
use crate::time::{iso8601_from_unix_millis, millis_of, wall_millis};

/// How long a code waits for its client.
pub const CODE_LIVES_MINUTES: i64 = 10;
/// How far a signed message's time may be from the wall clock.
const SKEW_SECONDS: i64 = 60;
/// Crockford's base32, with no letters that read as digits.
const CODE_ALPHABET: &[u8] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
/// The most a link's own files hold.
const FILE_MOST: u64 = 1 << 20;
/// The messages one session's client may have waiting for its server: one
/// more is answered busy, never queued.
const WAITING_EACH: usize = 64;
/// The sessions one client keeps open at once, a tab each and some to
/// spare: opening another closes its oldest.
const SESSIONS_EACH: usize = 8;
/// The frames the sessions may have waiting for the relay: a session's
/// server waits for room, so none of what it says is dropped.
const SENDING: usize = 256;

/// This home's link: the relay it dials, its id there and the secret it
/// connects with, and the codes waiting for a client.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Link {
    relay: String,
    home: String,
    secret: String,
    #[serde(default)]
    codes: Vec<Code>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Code {
    code: String,
    until: String,
}

/// A client linked to this home.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Client {
    id: String,
    name: String,
    /// Its public key, base64url SPKI, ECDSA P-256.
    key: String,
    /// The home's person it acts for.
    person: String,
    linked_at: String,
}

fn link_path(home: &WorkspaceEnv) -> PathBuf {
    home.paths().home().join("link.json")
}

fn clients_path(home: &WorkspaceEnv) -> PathBuf {
    home.paths().home().join("clients.json")
}

/// The link of a home unlinked whose relay hasn't been told to forget it
/// yet: kept so `runx unlink` can tell it again, and dialed by nothing.
fn forgetting_path(home: &WorkspaceEnv) -> PathBuf {
    home.paths().home().join("link-forgetting.json")
}

fn read<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Option<T>, String> {
    let Some(bytes) = crate::private_file::read_private(path, FILE_MOST)
        .map_err(|fault| format!("reading {}: {fault}", path.display()))?
    else {
        return Ok(None);
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| format!("reading {}: {error}", path.display()))
}

/// Write `value` to `path` for its user alone, whole or not at all.
fn write<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|error| error.to_string())?;
    crate::private_file::replace_private(path, &bytes)
        .map_err(|fault| format!("writing {}: {fault}", path.display()))
}

/// This home's link, its relay an address runx reaches, as one it links
/// to is: HTTPS, or HTTP on a loopback host, since the home's secret goes
/// to it.
fn read_link(home: &WorkspaceEnv) -> Result<Option<Link>, String> {
    let link: Option<Link> = read(&link_path(home))?;
    if let Some(link) = &link {
        relay_address(&link.relay)?;
    }
    Ok(link)
}

/// `address` as a relay this home links to: what the hosted API's address
/// is held to, since the home's secret goes to it. Whether it's on a
/// loopback host too.
fn relay_address(address: &str) -> Result<(String, bool), String> {
    crate::hosted_api::hosted_address(address)
        .map_err(|why| format!("the relay {address} isn't one runx links to: {why}"))
}

fn read_clients(home: &WorkspaceEnv) -> Result<Vec<Client>, String> {
    Ok(read(&clients_path(home))?.unwrap_or_default())
}

/// The clients linked to this home.
///
/// # Errors
///
/// Returns why its clients couldn't be read.
pub fn linked_clients(home: &WorkspaceEnv) -> Result<Vec<LinkedClient>, String> {
    Ok(read_clients(home)?
        .into_iter()
        .map(|client| LinkedClient {
            id: client.id.into(),
            name: client.name.into(),
            linked_at: client.linked_at.into(),
        })
        .collect())
}

/// The relay this home dials, when it's linked.
///
/// # Errors
///
/// Returns why its link couldn't be read.
pub fn relay(home: &WorkspaceEnv) -> Result<Option<String>, String> {
    Ok(read_link(home)?.map(|link| link.relay))
}

/// A code waiting for a client, and the relay the client enters it through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issued {
    pub code: String,
    pub relay: String,
}

/// Make a code for a client to enter, good for `CODE_LIVES_MINUTES`,
/// registering this home with the relay at `address` the first time, or
/// when it names another; with no `address`, the relay it dials, else runx's
/// own. The always-on runx tells the relay the code's digest.
///
/// # Errors
///
/// Returns why the relay couldn't be reached or refused, or the link's file
/// couldn't be written.
pub fn issue_code(home: &WorkspaceEnv, address: Option<&str>) -> Result<Issued, String> {
    let held = read_link(home)?;
    let relay = match (address, &held) {
        (Some(address), _) => relay_address(address)?.0,
        (None, Some(held)) => held.relay.clone(),
        (None, None) => {
            crate::HostedApiEnvironment::resolve_unauthenticated(None, home.env(), home.cwd())
                .map_err(|error| error.to_string())?
                .base_url()
                .trim_end_matches('/')
                .to_owned()
        }
    };
    let mut link = match held {
        Some(held) if held.relay == relay => held,
        _ => register(&relay)?,
    };
    let now = wall_millis();
    link.codes
        .retain(|code| millis_of(&code.until).is_some_and(|until| until > now));
    let code = mint_code()?;
    link.codes.push(Code {
        code: code.clone(),
        until: iso8601_from_unix_millis(now + CODE_LIVES_MINUTES * 60_000),
    });
    write(&link_path(home), &link)?;
    Ok(Issued { code, relay })
}

/// Register this home with the relay at `relay`.
fn register(relay: &str) -> Result<Link, String> {
    #[derive(Deserialize)]
    struct Registered {
        home: String,
        secret: String,
    }
    let (_, local) = relay_address(relay)?;
    let transport = crate::hosted_api_transport(local).map_err(|error| error.to_string())?;
    let registered: Registered = crate::hosted_api::request::send_json(
        &transport,
        relay,
        "link_register",
        crate::HttpMethod::Post,
        "/link/homes",
        None,
        Some("{}".to_owned()),
    )
    .map_err(|error| format!("registering with {relay}: {error}"))?;
    Ok(Link {
        relay: relay.to_owned(),
        home: registered.home,
        secret: registered.secret,
        codes: Vec::new(),
    })
}

/// Unlink this home: no client reaches it, nothing dials out, and its relay
/// forgets it, with what it kept of its clients for Cloud's own routes,
/// their keys among them. A relay that can't be told now is told by the
/// next `runx unlink`: why it couldn't be, if it couldn't.
///
/// # Errors
///
/// Returns why its link's files couldn't be changed.
pub fn unlink(home: &WorkspaceEnv) -> Result<Option<String>, String> {
    match std::fs::remove_file(clients_path(home)) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "removing {}: {error}",
                clients_path(home).display()
            ));
        }
    }
    // Set aside first, so nothing dials it and a relay not told now is told
    // later.
    match std::fs::rename(link_path(home), forgetting_path(home)) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "setting aside {}: {error}",
                link_path(home).display()
            ));
        }
    }
    let Some(forgetting) = read::<Link>(&forgetting_path(home))? else {
        return Ok(None);
    };
    if let Err(why) = forget(&forgetting) {
        return Ok(Some(why));
    }
    std::fs::remove_file(forgetting_path(home))
        .map(|()| None)
        .map_err(|error| format!("removing {}: {error}", forgetting_path(home).display()))
}

/// Tell `link`'s relay to forget its home, with the home's secret.
fn forget(link: &Link) -> Result<(), String> {
    let (_, local) = relay_address(&link.relay)?;
    let transport = crate::hosted_api_transport(local).map_err(|error| error.to_string())?;
    crate::hosted_api::request::send_json::<Value>(
        &transport,
        &link.relay,
        "link_forget",
        crate::HttpMethod::Delete,
        &format!("/link/homes/{}", link.home),
        Some(&link.secret),
        None,
    )
    .map(drop)
    .map_err(|error| format!("telling {} to forget this home: {error}", link.relay))
}

fn mint_code() -> Result<String, String> {
    let mut bytes = [0_u8; 12];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "no randomness for a code".to_owned())?;
    Ok(bytes
        .iter()
        .map(|byte| char::from(CODE_ALPHABET[usize::from(*byte) % CODE_ALPHABET.len()]))
        .collect())
}

fn digest(text: &str) -> String {
    let hash = ring::digest::digest(&ring::digest::SHA256, text.as_bytes());
    format!("sha256:{}", runx_contracts::hex_lower(hash.as_ref()))
}

fn decode(text: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(text.trim_end_matches('='))
        .ok()
}

/// The uncompressed point of a P-256 SPKI, as ring verifies with it.
fn point(spki: &[u8]) -> Option<&[u8]> {
    const PREFIX: [u8; 26] = [
        0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08,
        0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
    ];
    (spki.len() == 91 && spki[..26] == PREFIX).then(|| &spki[26..])
}

/// How the link stands now, as the always-on runx last said: connected to
/// its relay since when, or why not.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkStanding {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connected_since: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// The home's person a linked client acts for.
pub type HomePerson = Arc<dyn Fn() -> Result<Actor, String> + Send + Sync>;

/// One thing waiting on the person, as the home announces it to its relay:
/// its notice id and its kind, and nothing of what it is.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Attention {
    pub notice: String,
    pub kind: NoticeKind,
}

/// What kind of thing waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeKind {
    /// A run waits on the person's answer.
    Waits,
    /// A loop proposes something.
    Proposal,
    /// A loop fails, or runx paused it for its failures.
    Failing,
}

/// What waits on the person in `today`, as the home announces it: each
/// run's requests, each proposal, and each loop failing or paused for its
/// failures, by its notice alone.
#[must_use]
pub fn attention(today: &runx_contracts::views::TodayView) -> Vec<Attention> {
    let waits = today.waiting.iter().flat_map(|run| {
        run.requests
            .iter()
            .map(|request| (&request.notice, NoticeKind::Waits))
    });
    let proposals = today
        .proposals
        .iter()
        .map(|proposal| (&proposal.notice, NoticeKind::Proposal));
    let failing = today
        .failing
        .iter()
        .map(|failing| (&failing.notice, NoticeKind::Failing));
    waits
        .chain(proposals)
        .chain(failing)
        .map(|(notice, kind)| Attention {
            notice: notice.to_string(),
            kind,
        })
        .collect()
}

/// What waits on the person now, once the always-on has said: none until
/// then, so the relay never hears an empty set that isn't so.
type Attending = Arc<std::sync::Mutex<Option<Vec<Attention>>>>;

/// The link the always-on runx holds: one connection to its relay, and a
/// session of its control server for each client's.
#[derive(Clone)]
pub struct LinkHolder {
    kick: Arc<Notify>,
    attending: Attending,
}

impl LinkHolder {
    /// Something changed here: the link reads its file again, telling the
    /// relay any new code, and a connection that failed is tried again now.
    pub fn kick(&self) {
        self.kick.notify_one();
    }

    /// What waits on the person now. The relay hears it when it changes,
    /// and again on each new connection.
    pub fn attend(&self, mut waiting: Vec<Attention>) {
        waiting.sort();
        waiting.dedup();
        let mut attending = self
            .attending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if attending.as_ref() != Some(&waiting) {
            *attending = Some(waiting);
            self.kick.notify_one();
        }
    }
}

/// Hold `home`'s link on the port's runtime, how it stands written to
/// `standing`, serving each client's session `port`'s control server as
/// `person`, the person the client acts for.
#[must_use]
pub fn hold(
    port: &ControlPort,
    home: WorkspaceEnv,
    standing: PathBuf,
    person: HomePerson,
) -> LinkHolder {
    let kick = Arc::new(Notify::new());
    let woken = Arc::clone(&kick);
    let attending = Attending::default();
    let control = port.control.clone();
    let attended = Arc::clone(&attending);
    port.port.handle.spawn(async move {
        let link = Linked {
            home,
            standing,
            person,
            control,
            attending: attended,
        };
        let mut wait = Duration::from_secs(1);
        loop {
            let held = match read_link(&link.home) {
                Ok(Some(held)) => held,
                Ok(None) => {
                    let _ = std::fs::remove_file(&link.standing);
                    woken.notified().await;
                    continue;
                }
                Err(why) => {
                    link.stands(None, Some(why));
                    woken.notified().await;
                    continue;
                }
            };
            match link.connect(&held, &woken).await {
                Ok(()) => wait = Duration::from_secs(1),
                Err(why) => {
                    link.stands(None, Some(why));
                    // Tried again sooner when something changes here.
                    let _ = tokio::time::timeout(wait, woken.notified()).await;
                    wait = (wait * 2).min(Duration::from_secs(60));
                }
            }
        }
    });
    LinkHolder { kick, attending }
}

/// The link being held: its home, where how it stands is written, the
/// person its clients act for, and the control server their sessions reach.
struct Linked {
    home: WorkspaceEnv,
    standing: PathBuf,
    person: HomePerson,
    control: Control,
    attending: Attending,
}

/// One client's session: what it may send, the requests it sent with the
/// times they were signed at, kept while a copy could still be taken as
/// new, and where its messages go.
struct Session {
    client: Client,
    ids: BTreeMap<String, i64>,
    to_server: mpsc::Sender<String>,
    /// When it opened among this connection's sessions.
    opened: u64,
}

impl Linked {
    fn stands(&self, connected_since: Option<String>, why: Option<String>) {
        let _ = write(
            &self.standing,
            &LinkStanding {
                connected_since,
                why,
            },
        );
    }

    /// One connection to the relay, until it ends or the link changes.
    async fn connect(&self, link: &Link, woken: &Notify) -> Result<(), String> {
        let address = format!(
            "{}/link/homes/{}",
            link.relay
                .replacen("https://", "wss://", 1)
                .replacen("http://", "ws://", 1),
            link.home
        );
        let mut request =
            tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(
                address.as_str(),
            )
            .map_err(|error| format!("{address}: {error}"))?;
        request.headers_mut().insert(
            "authorization",
            format!("Bearer {}", link.secret)
                .parse()
                .map_err(|_| "its secret isn't a header".to_owned())?,
        );
        let (socket, _) = tokio_tungstenite::connect_async(request)
            .await
            .map_err(|error| format!("reaching {}: {error}", link.relay))?;
        self.stands(Some(iso8601_from_unix_millis(wall_millis())), None);
        let (mut out, mut incoming) = socket.split();
        let (sends, mut sending) = mpsc::channel::<Value>(SENDING);
        let mut told = BTreeSet::new();
        // What this connection's relay last heard waits, if anything yet.
        let mut announced: Option<Vec<Attention>> = None;
        let mut sessions: BTreeMap<String, Session> = BTreeMap::new();
        let mut opened = 0;
        loop {
            // Every live code the relay hasn't heard of.
            let Ok(Some(now)) = read_link(&self.home) else {
                return Ok(());
            };
            if now.relay != link.relay || now.home != link.home {
                return Ok(());
            }
            for code in &now.codes {
                if told.insert(code.code.clone()) {
                    out.send(Message::text(
                        json!({"code": digest(&code.code), "until": code.until}).to_string(),
                    ))
                    .await
                    .map_err(|error| error.to_string())?;
                }
            }
            let waiting = self
                .attending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if let Some(waiting) = waiting
                && announced.as_ref() != Some(&waiting)
            {
                out.send(Message::text(json!({ "attention": waiting }).to_string()))
                    .await
                    .map_err(|error| error.to_string())?;
                announced = Some(waiting);
            }
            tokio::select! {
                () = woken.notified() => {}
                sent = sending.recv() => {
                    if let Some(frame) = sent {
                        out.send(Message::text(frame.to_string())).await.map_err(|error| error.to_string())?;
                    }
                }
                frame = incoming.next() => {
                    let frame = match frame {
                        Some(Ok(Message::Text(text))) => text,
                        Some(Ok(Message::Close(_))) | None => return Err("the relay closed the connection".to_owned()),
                        Some(Ok(_)) => continue,
                        Some(Err(error)) => return Err(error.to_string()),
                    };
                    let Ok(frame) = serde_json::from_str::<Value>(&frame) else { continue };
                    if let Some(answer) = self.take(&frame, &mut sessions, &mut opened, &sends)? {
                        out.send(Message::text(answer.to_string())).await.map_err(|error| error.to_string())?;
                    }
                }
            }
        }
    }

    /// Take one frame from the relay, and what to answer it with, if
    /// anything. `opened` counts the sessions this connection opened.
    fn take(
        &self,
        frame: &Value,
        sessions: &mut BTreeMap<String, Session>,
        opened: &mut u64,
        sends: &mpsc::Sender<Value>,
    ) -> Result<Option<Value>, String> {
        let text = |key: &str| frame.get(key).and_then(Value::as_str).map(str::to_owned);
        if let Some(id) = text("link") {
            return Ok(Some(match self.link_client(frame) {
                Ok(client) => json!({"linked": id, "client": client}),
                Err(why) => json!({"refused": id, "why": why}),
            }));
        }
        if let (Some(session), Some(client)) = (text("open"), text("client")) {
            let Some(client) = read_clients(&self.home)?
                .into_iter()
                .find(|known| known.id == client)
            else {
                return Ok(Some(json!({"close": session})));
            };
            // A client's oldest session closes once it holds as many as
            // it keeps, and tells the relay so as it ends.
            let theirs = sessions
                .iter()
                .filter(|(_, open)| open.client.id == client.id)
                .map(|(id, open)| (open.opened, id.clone()))
                .collect::<BTreeSet<_>>();
            if theirs.len() >= SESSIONS_EACH
                && let Some((_, oldest)) = theirs.first()
            {
                sessions.remove(oldest);
            }
            *opened += 1;
            // The relay is told the key the session's client signs with, so
            // it checks what it does for the session itself: the stream it
            // opens and its close.
            let opened_with = json!({"opened": session, "key": client.key});
            let to_server = self.serve(session.clone(), &client, sends.clone());
            sessions.insert(
                session,
                Session {
                    client,
                    ids: BTreeMap::new(),
                    to_server,
                    opened: *opened,
                },
            );
            return Ok(Some(opened_with));
        }
        if let Some(session) = text("close") {
            sessions.remove(&session);
            return Ok(None);
        }
        let Some(session_id) = text("session") else {
            return Ok(None);
        };
        let Some(session) = sessions.get_mut(&session_id) else {
            return Ok(Some(json!({"close": session_id})));
        };
        let body = text("body").unwrap_or_default();
        let refused = |body: &str, code: i32, why: &str| {
            let id = serde_json::from_str::<Value>(body)
                .ok()
                .and_then(|message| message.get("id").cloned());
            id.map(|id| {
                json!({"session": session_id, "message": {
                    "jsonrpc": "2.0", "id": id,
                    "error": {"code": code, "message": why},
                }})
            })
        };
        match verified(session, &session_id, frame, &body) {
            Ok(()) => match session.to_server.try_send(body) {
                Ok(()) => Ok(None),
                Err(mpsc::error::TrySendError::Full(body)) => Ok(refused(
                    &body,
                    -32000,
                    &format!(
                        "runx is busy with this session's {WAITING_EACH} messages before it: send it again once one is answered"
                    ),
                )),
                // Its server ended, and said so to the relay as it did.
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    sessions.remove(&session_id);
                    Ok(None)
                }
            },
            Err(why) => Ok(refused(&body, -32600, &why)),
        }
    }

    /// Register the client a `link` frame asks for, by the code it proves.
    fn link_client(&self, frame: &Value) -> Result<String, String> {
        let text = |key: &str| {
            frame
                .get(key)
                .and_then(Value::as_str)
                .ok_or_else(|| format!("the request names no {key}"))
        };
        let (asked, name, key, proof) =
            (text("code")?, text("name")?, text("key")?, text("proof")?);
        let mut link = read_link(&self.home)?.ok_or("this runx isn't linking")?;
        let now = wall_millis();
        let code = link
            .codes
            .iter()
            .find(|code| {
                digest(&code.code) == asked
                    && millis_of(&code.until).is_some_and(|until| until > now)
            })
            .cloned()
            .ok_or("no code waits for that client: run `runx link` for a new one")?;
        let spki = decode(key).ok_or("its key isn't base64url")?;
        point(&spki).ok_or("its key isn't a P-256 key")?;
        let proof = decode(proof).ok_or("its proof isn't base64url")?;
        ring::hmac::verify(
            &ring::hmac::Key::new(ring::hmac::HMAC_SHA256, code.code.as_bytes()),
            &spki,
            &proof,
        )
        .map_err(|_| "its proof doesn't match the code".to_owned())?;
        let Actor::Person { id: person, .. } = (self.person)()? else {
            return Err("this runx's home knows no person to link a client for".to_owned());
        };
        let mut bytes = [0_u8; 12];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| "no randomness for a client id".to_owned())?;
        let id = format!("client_{}", runx_contracts::hex_lower(&bytes));
        let mut clients = read_clients(&self.home)?;
        clients.push(Client {
            id: id.clone(),
            name: name.to_owned(),
            key: key.to_owned(),
            person: person.to_string(),
            linked_at: iso8601_from_unix_millis(now),
        });
        write(&clients_path(&self.home), &clients)?;
        link.codes.retain(|kept| kept.code != code.code);
        write(&link_path(&self.home), &link)?;
        Ok(id)
    }

    /// Serve session `session` for `client`: its control server over an
    /// in-memory pipe, each line it writes sent to the relay as the
    /// session's.
    fn serve(
        &self,
        session: String,
        client: &Client,
        sends: mpsc::Sender<Value>,
    ) -> mpsc::Sender<String> {
        use rmcp::ServiceExt as _;
        let server = self.control.session(Answerers {
            person: Some(Actor::Person {
                id: client.person.as_str().into(),
                client: client.id.as_str().into(),
                proof: ActorProof::ClientKey,
            }),
            agent: Actor::Agent {
                client: client.id.as_str().into(),
                proof: ActorProof::ClientKey,
            },
        });
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        let (reads, mut writes) = tokio::io::split(ours);
        let (to_server, mut queued) = mpsc::channel::<String>(WAITING_EACH);
        tokio::spawn(async move {
            if let Ok(running) = server.serve(tokio::io::split(theirs)).await {
                let _ = running.waiting().await;
            }
        });
        tokio::spawn(async move {
            while let Some(body) = queued.recv().await {
                if writes
                    .write_all(format!("{body}\n").as_bytes())
                    .await
                    .is_err()
                {
                    break;
                }
            }
            // The session closed: its server hears its input end, and ends
            // with what it watched. The duplex ends only once shut, since its
            // other half reads on until the server goes.
            let _ = writes.shutdown().await;
        });
        tokio::spawn(async move {
            let mut lines = tokio::io::BufReader::new(reads).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Ok(message) = serde_json::from_str::<Value>(&line)
                    && sends
                        .send(json!({"session": session, "message": message}))
                        .await
                        .is_err()
                {
                    break;
                }
            }
            let _ = sends.send(json!({"close": session})).await;
        });
        to_server
    }
}

/// Whether `body` is the session's client's, signed now, and new.
fn verified(session: &mut Session, id: &str, frame: &Value, body: &str) -> Result<(), String> {
    let text = |key: &str| frame.get(key).and_then(Value::as_str).unwrap_or_default();
    let (time, signed_session, signature) =
        (text("time"), text("signed_session"), text("signature"));
    let message: Value =
        serde_json::from_str(body).map_err(|error| format!("the message isn't JSON: {error}"))?;
    let initialize = message.get("method").and_then(Value::as_str) == Some("initialize");
    if signed_session != id && !(signed_session.is_empty() && initialize) {
        return Err("the message was signed for another session".to_owned());
    }
    let at = millis_of(time).ok_or("the message's time isn't a time")?;
    let now = wall_millis();
    if (now - at).abs() > SKEW_SECONDS * 1_000 {
        return Err(format!(
            "the message's time is more than {SKEW_SECONDS} seconds from runx's"
        ));
    }
    let key = decode(&session.client.key).ok_or("the client's key isn't base64url")?;
    let point = point(&key).ok_or("the client's key isn't a P-256 key")?;
    let signature = decode(signature).ok_or("the signature isn't base64url")?;
    ring::signature::UnparsedPublicKey::new(&ring::signature::ECDSA_P256_SHA256_FIXED, point)
        .verify(
            format!("{time}\n{signed_session}\n{body}").as_bytes(),
            &signature,
        )
        .map_err(|_| "the signature isn't the client's".to_owned())?;
    // A request signed further back than the skew is refused by its time,
    // so its id need be kept no longer.
    session
        .ids
        .retain(|_, signed| (now - *signed).abs() <= SKEW_SECONDS * 1_000);
    if let Some(request) = message.get("id") {
        if session.ids.contains_key(&request.to_string()) {
            return Err("the session sent that message before".to_owned());
        }
        session.ids.insert(request.to_string(), at);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use base64::Engine as _;
    use ring::rand::SystemRandom;
    use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};
    use serde_json::json;

    use super::{Client, SKEW_SECONDS, Session, relay_address, verified};
    use crate::time::{iso8601_from_unix_millis, wall_millis};

    /// Unlinking tells the relay to forget the home, with its secret, and
    /// lets go of its link once it did; a relay that can't be told keeps the
    /// link set aside, dialed by nothing, for the next unlink to tell it.
    #[test]
    fn unlinking_tells_the_relay_to_forget_the_home_until_it_did()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::io::{Read as _, Write as _};

        let root = tempfile::tempdir()?;
        let home = crate::WorkspaceEnv::from_admitted(BTreeMap::from([
            (
                "RUNX_HOME".to_owned(),
                root.path().join("home").display().to_string(),
            ),
            ("RUNX_CWD".to_owned(), root.path().display().to_string()),
        ]))?;
        std::fs::create_dir_all(home.paths().home())?;
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let relay = format!("http://{}", listener.local_addr()?);
        let link = super::Link {
            relay: relay.clone(),
            home: "h_1".to_owned(),
            secret: "secret-1".to_owned(),
            codes: Vec::new(),
        };
        super::write(&super::link_path(&home), &link)?;
        let heard = std::thread::spawn(move || -> std::io::Result<String> {
            let (mut stream, _) = listener.accept()?;
            let mut request = vec![0_u8; 4096];
            let read = stream.read(&mut request)?;
            stream.write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}",
            )?;
            Ok(String::from_utf8_lossy(&request[..read]).into_owned())
        });
        assert_eq!(super::unlink(&home)?, None);
        let request = heard.join().map_err(|_| "the relay")??;
        assert!(request.starts_with("DELETE /link/homes/h_1 "), "{request}");
        assert!(
            request
                .to_lowercase()
                .contains("authorization: bearer secret-1")
        );
        assert!(!super::link_path(&home).exists());
        assert!(!super::forgetting_path(&home).exists());

        // A relay gone: the link is set aside, and nothing dials it.
        super::write(&super::link_path(&home), &link)?;
        let untold = super::unlink(&home)?;
        assert!(untold.is_some_and(|why| why.contains(&relay)));
        assert!(!super::link_path(&home).exists());
        assert!(super::forgetting_path(&home).exists());
        assert_eq!(super::relay(&home)?, None);
        Ok(())
    }

    /// A relay is linked to only where the home's secret travels sealed:
    /// HTTPS, or HTTP on a loopback host, never plain HTTP across a network,
    /// and never an address carrying credentials.
    #[test]
    fn a_relay_is_an_https_address_or_a_loopback_one() {
        assert_eq!(
            relay_address("https://relay.example/").ok(),
            Some(("https://relay.example".to_owned(), false))
        );
        assert_eq!(
            relay_address("http://127.0.0.1:8787").ok(),
            Some(("http://127.0.0.1:8787".to_owned(), true))
        );
        for refused in [
            "http://relay.example",
            "ws://relay.example",
            "https://user:secret@relay.example",
            "relay.example",
        ] {
            assert!(relay_address(refused).is_err(), "{refused}");
        }
    }

    /// A request is taken once: a copy within the window its signature is
    /// good for is refused, and one signed further back than that window
    /// is kept no longer, since its time alone refuses it.
    #[test]
    fn a_session_refuses_a_copy_and_keeps_only_what_a_copy_could_pass_for()
    -> Result<(), Box<dyn std::error::Error>> {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .map_err(|_| "a key")?;
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .map_err(|_| "a key pair")?;
        // The client's key as it links: its P-256 point in an SPKI.
        let mut spki = vec![
            0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06,
            0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
        ];
        spki.extend_from_slice(pair.public_key().as_ref());
        let b64 = |bytes: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
        let mut session = Session {
            client: Client {
                id: "client_a".to_owned(),
                name: "Brave".to_owned(),
                key: b64(&spki),
                person: "person_a".to_owned(),
                linked_at: iso8601_from_unix_millis(0),
            },
            // A request signed twice the window back.
            ids: BTreeMap::from([("7".to_owned(), wall_millis() - 2 * SKEW_SECONDS * 1_000)]),
            to_server: tokio::sync::mpsc::channel(1).0,
            opened: 1,
        };
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string();
        let time = iso8601_from_unix_millis(wall_millis());
        let signature = pair
            .sign(&rng, format!("{time}\ns_1\n{body}").as_bytes())
            .map_err(|_| "a signature")?;
        let frame =
            json!({"time": time, "signed_session": "s_1", "signature": b64(signature.as_ref())});
        verified(&mut session, "s_1", &frame, &body)?;
        assert_eq!(session.ids.keys().collect::<Vec<_>>(), ["1"]);
        assert!(
            verified(&mut session, "s_1", &frame, &body)
                .is_err_and(|why| why.contains("sent that message before"))
        );
        Ok(())
    }
}
