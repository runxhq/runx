//! The link (`docs/link.md`): runx and a client, such as the app, carried
//! by a relay runx dials. `runx link` prints a one-time code, and the client
//! that enters it is linked: runx registers its key and verifies every
//! message it signs, so the relay can drop a message but never forge one.
//! The always-on runx holds the relay's connection while it's on, and serves
//! each client's session the same views and commands as its port, as the
//! client's person.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use futures_util::{SinkExt as _, StreamExt as _};
use ring::rand::{SecureRandom as _, SystemRandom};
use runx_contracts::{Actor, ActorProof, Answerers};
use runx_runtime::WorkspaceEnv;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
use tokio::sync::{Notify, mpsc};
use tokio_tungstenite::tungstenite::Message;

/// How long a code waits for its client.
const CODE_LIVES_MINUTES: i64 = 10;
/// How far a signed message's time may be from runx's clock.
const SKEW_SECONDS: i64 = 60;
/// Crockford's base32, with no letters that read as digits.
const CODE_ALPHABET: &[u8] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkPlan {
    Link { address: Option<String> },
    Unlink,
}

/// Parse `runx link [address]` and `runx unlink`.
///
/// # Errors
///
/// Returns the usage when the words don't make either.
pub fn parse_link_plan(args: &[std::ffi::OsString]) -> Result<LinkPlan, String> {
    let words = args
        .iter()
        .map(|arg| arg.to_str().ok_or("arguments must be UTF-8"))
        .collect::<Result<Vec<_>, _>>()?;
    match words.as_slice() {
        ["link"] => Ok(LinkPlan::Link { address: None }),
        ["link", address] if !address.starts_with('-') => Ok(LinkPlan::Link {
            address: Some((*address).to_owned()),
        }),
        ["unlink"] => Ok(LinkPlan::Unlink),
        _ => Err("usage: runx link [address] | runx unlink".to_owned()),
    }
}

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

fn link_path(workspace: &WorkspaceEnv) -> PathBuf {
    workspace.paths().home().join("link.json")
}

fn clients_path(workspace: &WorkspaceEnv) -> PathBuf {
    workspace.paths().home().join("clients.json")
}

fn read<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> Result<T, String> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|error| format!("reading {}: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(format!("reading {}: {error}", path.display())),
    }
}

/// Write `value` to `path` for its user alone, whole or not at all.
fn write<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|error| error.to_string())?;
    let staged = path.with_extension("tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(&staged)
        .and_then(|mut file| std::io::Write::write_all(&mut file, &bytes))
        .and_then(|()| std::fs::rename(&staged, path))
        .map_err(|error| format!("writing {}: {error}", path.display()))
}

fn read_link(workspace: &WorkspaceEnv) -> Result<Option<Link>, String> {
    let path = link_path(workspace);
    if !path.exists() {
        return Ok(None);
    }
    read::<Link>(&path).map(Some)
}

fn read_clients(workspace: &WorkspaceEnv) -> Result<Vec<Client>, String> {
    read(&clients_path(workspace))
}

/// The clients linked to this home.
pub(crate) fn linked_clients(
    workspace: &WorkspaceEnv,
) -> Result<Vec<runx_contracts::views::LinkedClient>, String> {
    Ok(read_clients(workspace)?
        .into_iter()
        .map(|client| runx_contracts::views::LinkedClient {
            id: client.id.into(),
            name: client.name.into(),
            linked_at: client.linked_at.into(),
        })
        .collect())
}

/// This home's relay, and how its connection stands, when it's linked.
pub(crate) fn link_status(
    workspace: &WorkspaceEnv,
) -> Result<Option<runx_contracts::views::LinkStatus>, String> {
    let Some(link) = read_link(workspace)? else {
        return Ok(None);
    };
    let standing = crate::always_on::link_standing(workspace);
    Ok(Some(runx_contracts::views::LinkStatus {
        relay: link.relay.into(),
        connected_since: standing.connected_since,
        why: standing.why,
    }))
}

pub fn run_native_link(plan: LinkPlan, workspace: &WorkspaceEnv) -> ExitCode {
    let said = match plan {
        LinkPlan::Link { address } => link(workspace, address),
        LinkPlan::Unlink => unlink(workspace),
    };
    match said {
        Ok(said) => crate::cli_io::write_stdout_code(&said, 0),
        Err(error) => crate::cli_io::write_stderr_code(&format!("runx: {error}\n"), 1),
    }
}

/// Print a code for a client to enter, registering this home with the relay
/// the first time, and say how its links stand.
fn link(workspace: &WorkspaceEnv, address: Option<String>) -> Result<String, String> {
    let held = read_link(workspace)?;
    let relay = match (&address, &held) {
        (Some(address), _) => address.trim_end_matches('/').to_owned(),
        (None, Some(held)) => held.relay.clone(),
        (None, None) => runx_runtime::HostedApiEnvironment::resolve_unauthenticated(
            None,
            workspace.env(),
            workspace.cwd(),
        )
        .map_err(|error| error.to_string())?
        .base_url()
        .trim_end_matches('/')
        .to_owned(),
    };
    let mut link = match held {
        Some(held) if held.relay == relay => held,
        _ => register(&relay)?,
    };
    let now = Utc::now();
    link.codes
        .retain(|code| instant(&code.until).is_some_and(|until| until > now));
    let code = mint_code()?;
    link.codes.push(Code {
        code: code.clone(),
        until: runx_loops::stamp(now + Duration::minutes(CODE_LIVES_MINUTES)),
    });
    write(&link_path(workspace), &link)?;
    // The always-on runx holds the relay's connection and tells it the code.
    crate::always_on::start_for_link(workspace)?;
    let clients = read_clients(workspace)?;
    let shown = code
        .as_bytes()
        .chunks(4)
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect::<Vec<_>>()
        .join("-");
    Ok(format!(
        "Enter {shown} in the app within {CODE_LIVES_MINUTES} minutes.\n{} linked through {relay}; {}\n",
        match clients.len() {
            0 => "No client is".to_owned(),
            1 => "1 client is".to_owned(),
            n => format!("{n} clients are"),
        },
        crate::always_on::link_line(workspace),
    ))
}

/// Register this home with the relay at `relay`.
fn register(relay: &str) -> Result<Link, String> {
    use runx_runtime::RuntimeHttpTransport as _;
    let local = url::Url::parse(relay)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .is_some_and(|host| host == "localhost" || host == "127.0.0.1" || host == "[::1]");
    let transport = runx_runtime::hosted_api_transport(local).map_err(|error| error.to_string())?;
    let answered = transport
        .send(runx_runtime::RuntimeHttpRequest {
            method: runx_runtime::HttpMethod::Post,
            url: format!("{relay}/link/homes"),
            headers: vec![runx_runtime::RuntimeHttpHeader::new(
                "content-type",
                "application/json",
            )],
            body: Some("{}".to_owned()),
        })
        .map_err(|error| format!("registering with {relay}: {error}"))?;
    if !(200..300).contains(&answered.status) {
        return Err(format!(
            "{relay} refused to register this runx ({}): {}",
            answered.status,
            answered.body.trim()
        ));
    }
    #[derive(Deserialize)]
    struct Registered {
        home: String,
        secret: String,
    }
    let registered: Registered = serde_json::from_str(&answered.body)
        .map_err(|error| format!("{relay} answered its registration with {error}"))?;
    Ok(Link {
        relay: relay.to_owned(),
        home: registered.home,
        secret: registered.secret,
        codes: Vec::new(),
    })
}

fn unlink(workspace: &WorkspaceEnv) -> Result<String, String> {
    for path in [link_path(workspace), clients_path(workspace)] {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("removing {}: {error}", path.display())),
        }
    }
    crate::always_on::ring(workspace);
    Ok("runx is unlinked: no client reaches it, and nothing dials out\n".to_owned())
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

fn instant(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|at| at.with_timezone(&Utc))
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

/// How the link stands now, as the always-on runx last said.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Standing {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connected_since: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// The link the always-on runx holds: one connection to its relay, and a
/// server for each client's session.
pub(crate) struct Holder {
    pub kick: Arc<Notify>,
}

/// Hold this home's link on `handle`, its standing written to `standing`,
/// serving each session with `control` as the client's person.
pub(crate) fn hold(
    handle: &tokio::runtime::Handle,
    home: WorkspaceEnv,
    standing: PathBuf,
    control: crate::control::Maker,
) -> Holder {
    let kick = Arc::new(Notify::new());
    let woken = Arc::clone(&kick);
    handle.spawn(async move {
        let mut wait = std::time::Duration::from_secs(1);
        loop {
            let link = match read_link(&home) {
                Ok(Some(link)) => link,
                Ok(None) => {
                    let _ = std::fs::remove_file(&standing);
                    woken.notified().await;
                    continue;
                }
                Err(why) => {
                    let _ = write(
                        &standing,
                        &Standing {
                            connected_since: None,
                            why: Some(why),
                        },
                    );
                    woken.notified().await;
                    continue;
                }
            };
            match connect(&home, &link, &standing, &control, &woken).await {
                Ok(()) => wait = std::time::Duration::from_secs(1),
                Err(why) => {
                    let _ = write(
                        &standing,
                        &Standing {
                            connected_since: None,
                            why: Some(why),
                        },
                    );
                    // Tried again sooner when something changes here.
                    let _ = tokio::time::timeout(wait, woken.notified()).await;
                    wait = (wait * 2).min(std::time::Duration::from_secs(60));
                }
            }
        }
    });
    Holder { kick }
}

/// One connection to the relay, until it ends or the link changes.
async fn connect(
    home: &WorkspaceEnv,
    link: &Link,
    standing: &Path,
    control: &crate::control::Maker,
    woken: &Notify,
) -> Result<(), String> {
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
    write(
        standing,
        &Standing {
            connected_since: Some(runx_loops::stamp(Utc::now())),
            why: None,
        },
    )?;
    let (mut out, mut incoming) = socket.split();
    let (sends, mut sending) = mpsc::unbounded_channel::<Value>();
    let mut told = BTreeSet::new();
    let mut sessions: BTreeMap<String, Session> = BTreeMap::new();
    loop {
        // Every live code the relay hasn't heard of.
        if let Ok(Some(now)) = read_link(home) {
            if now != *link && (now.relay != link.relay || now.home != link.home) {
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
        } else {
            return Ok(());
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
                if let Some(answer) = take(home, &frame, &mut sessions, control, &sends)? {
                    out.send(Message::text(answer.to_string())).await.map_err(|error| error.to_string())?;
                }
            }
        }
    }
}

/// One client's session: what it may send, and where its messages go.
struct Session {
    client: Client,
    ids: BTreeSet<String>,
    to_server: mpsc::UnboundedSender<String>,
}

/// Take one frame from the relay, and what to answer it with, if anything.
fn take(
    home: &WorkspaceEnv,
    frame: &Value,
    sessions: &mut BTreeMap<String, Session>,
    control: &crate::control::Maker,
    sends: &mpsc::UnboundedSender<Value>,
) -> Result<Option<Value>, String> {
    let text = |key: &str| frame.get(key).and_then(Value::as_str).map(str::to_owned);
    if let Some(id) = text("link") {
        return Ok(Some(match link_client(home, frame) {
            Ok(client) => json!({"linked": id, "client": client}),
            Err(why) => json!({"refused": id, "why": why}),
        }));
    }
    if let (Some(session), Some(client)) = (text("open"), text("client")) {
        let Some(client) = read_clients(home)?
            .into_iter()
            .find(|known| known.id == client)
        else {
            return Ok(Some(json!({"close": session})));
        };
        let to_server = serve(session.clone(), &client, control, sends.clone());
        sessions.insert(
            session,
            Session {
                client,
                ids: BTreeSet::new(),
                to_server,
            },
        );
        return Ok(None);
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
    match verified(session, &session_id, frame, &body) {
        Ok(()) => {
            let _ = session.to_server.send(body);
            Ok(None)
        }
        Err(why) => {
            let id = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|message| message.get("id").cloned());
            Ok(id.map(|id| {
                json!({"session": session_id, "message": {
                    "jsonrpc": "2.0", "id": id,
                    "error": {"code": -32600, "message": why},
                }})
            }))
        }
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
    let at = instant(time).ok_or("the message's time isn't a time")?;
    if (Utc::now() - at).num_seconds().abs() > SKEW_SECONDS {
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
    if let Some(request) = message.get("id")
        && !session.ids.insert(request.to_string())
    {
        return Err("the session sent that message before".to_owned());
    }
    Ok(())
}

/// Register the client a `link` frame asks for, by the code it proves.
fn link_client(home: &WorkspaceEnv, frame: &Value) -> Result<String, String> {
    let text = |key: &str| {
        frame
            .get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("the request names no {key}"))
    };
    let (asked, name, key, proof) = (text("code")?, text("name")?, text("key")?, text("proof")?);
    let mut link = read_link(home)?.ok_or("this runx isn't linking")?;
    let now = Utc::now();
    let code = link
        .codes
        .iter()
        .find(|code| {
            digest(&code.code) == asked && instant(&code.until).is_some_and(|until| until > now)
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
    let Actor::Person { id: person, .. } = crate::person::actor(home)? else {
        return Err("this runx's home knows no person to link a client for".to_owned());
    };
    let mut bytes = [0_u8; 12];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "no randomness for a client id".to_owned())?;
    let id = format!("client_{}", runx_contracts::hex_lower(&bytes));
    let mut clients = read_clients(home)?;
    clients.push(Client {
        id: id.clone(),
        name: name.to_owned(),
        key: key.to_owned(),
        person: person.to_string(),
        linked_at: runx_loops::stamp(now),
    });
    write(&clients_path(home), &clients)?;
    link.codes.retain(|kept| kept.code != code.code);
    write(&link_path(home), &link)?;
    Ok(id)
}

/// Serve session `session` for `client`: its MCP server over an in-memory
/// pipe, each line it writes sent to the relay as the session's.
fn serve(
    session: String,
    client: &Client,
    control: &crate::control::Maker,
    sends: mpsc::UnboundedSender<Value>,
) -> mpsc::UnboundedSender<String> {
    use rmcp::ServiceExt as _;
    let by = Answerers {
        person: Some(Actor::Person {
            id: client.person.as_str().into(),
            client: client.id.as_str().into(),
            proof: ActorProof::ClientKey,
        }),
        agent: Actor::Agent {
            client: client.id.as_str().into(),
            proof: ActorProof::ClientKey,
        },
    };
    let server = control(by);
    let (ours, theirs) = tokio::io::duplex(1 << 20);
    let (reads, mut writes) = tokio::io::split(ours);
    let (to_server, mut queued) = mpsc::unbounded_channel::<String>();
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
    });
    tokio::spawn(async move {
        let mut lines = tokio::io::BufReader::new(reads).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Ok(message) = serde_json::from_str::<Value>(&line) {
                let _ = sends.send(json!({"session": session, "message": message}));
            }
        }
        let _ = sends.send(json!({"close": session}));
    });
    to_server
}
